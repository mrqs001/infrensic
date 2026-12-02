"""Compare the guest's owned resources and the unrelated workloads across uninstall."""
import ctypes
import errno
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys

# The kernel mounts tracefs here by itself the first time a program opens the directory, and it stays
# for the boot. The guide says so. Only this exact mount is expected; any other at that target is residue.
TRACEFS = "/sys/kernel/debug/tracing tracefs tracefs"
TRACEFS_UNIT = "sys-kernel-debug-tracing.mount"


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def listing(*args):
    return sorted(output(*args).splitlines())


def bpf(command, attr, size=128):
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    buffer = ctypes.create_string_buffer(attr, size)
    result = libc.syscall(ctypes.c_long(321), ctypes.c_int(command), buffer, ctypes.c_uint(size))
    return result, buffer.raw, ctypes.get_errno()


def bpf_objects(next_id, fd_by_id, describe):
    """Every loaded object of one kind, by what it is: IDs are new on each load, kinds and names are not."""
    found, start = [], 0
    while True:
        result, raw, error = bpf(next_id, struct.pack("<I", start))
        if result < 0:
            if error == errno.ENOENT:
                return sorted(found)
            raise SystemExit(f"Cannot list BPF objects (command {next_id}): {os.strerror(error)}.")
        start, = struct.unpack_from("<I", raw, 4)
        fd, _, error = bpf(fd_by_id, struct.pack("<I", start))
        if fd < 0:
            if error == errno.ENOENT:
                continue
            raise SystemExit(f"Cannot open BPF object {start}: {os.strerror(error)}.")
        try:
            info = ctypes.create_string_buffer(256)
            result, _, error = bpf(15, struct.pack("<IIQ", fd, 256, ctypes.addressof(info)))
            if result < 0:
                raise SystemExit(f"Cannot read BPF object {start}: {os.strerror(error)}.")
            found.append(describe(info.raw))
        finally:
            os.close(fd)


def probes():
    # Programs by type and name (bpf_prog_info.name is at byte 64), links by type, link ID and attached program ID.
    programs = bpf_objects(11, 13, lambda raw: f"{struct.unpack_from('<I', raw)[0]} {raw[64:80].rstrip(bytes(1)).decode(errors='replace')}")
    links = bpf_objects(31, 30, lambda raw: "%d %d %d" % struct.unpack_from("<III", raw))
    pins = sorted(str(p) for p in Path("/sys/fs/bpf").rglob("*"))
    events = []
    for name in ("kprobe_events", "uprobe_events", "dynamic_events"):
        path = Path("/sys/kernel/tracing", name)
        if path.exists():
            events += [f"{name}: {line}" for line in path.read_text().splitlines()]
    return dict(programs=programs, links=links, pins=pins, events=events)


def sample():
    other, = json.loads(output("docker", "inspect", "orchard-other"))
    peer = "orchard-other.service"
    con = http.client.HTTPConnection("127.0.0.1",19464,timeout=3)
    con.request("GET","/")
    answer = con.getresponse()
    if answer.status != 200:
        raise SystemExit(f"The unrelated service returned HTTP {answer.status}.")
    con.close()
    # Only the SSH login taking this sample comes and goes between the measurements.
    session = next((part for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::/")
                    for part in line.split("/") if re.fullmatch(r"session-[0-9]+\.scope", part)), None)
    return dict(listeners=sorted(row.split()[3] for row in listing("ss","-Hltn")),
                units=[u for u in listing("systemctl","list-unit-files","--no-legend","--no-pager","--plain")
                       if u.split()[0] != session],
                # Devices come and go with hardware and are left out. Every other active unit stays as it was.
                active=[u for u in listing("systemctl","list-units","--state=active","--no-legend","--no-pager","--plain")
                        if u.split()[0] != session and u.split()[0] != TRACEFS_UNIT
                        and not u.split()[0].endswith(".device")],
                images=listing("docker","images","--all","--digests","--no-trunc","--format","{{.Repository}}@{{.Digest}} {{.ID}}"),
                containers=listing("docker","ps","-aq","--no-trunc"),
                networks=listing("docker","network","ls","--no-trunc","--format","{{.ID}} {{.Name}}"),
                volumes=listing("docker","volume","ls","-q"),
                mounts=[m for m in listing("findmnt","-rn","-o","TARGET,SOURCE,FSTYPE") if m != TRACEFS],
                **probes(),
                passwd=listing("getent","passwd"), groups=listing("getent","group"),
                service=output("systemctl","show",peer,"-p","MainPID","-p","InvocationID","-p","ActiveState"),
                fragment=hashlib.sha256(Path("/etc/systemd/system",peer).read_bytes()).hexdigest(),
                unrelated=[other["State"],other["NetworkSettings"]["Networks"],other["Mounts"],
                           output("docker","exec","orchard-other","cat","/orchard/owner")])


saved = Path("/root/before-install.json")
state = sample()
if sys.argv[1] == "save":
    saved.write_text(json.dumps(state))
else:
    old = json.loads(saved.read_bytes())
    for name in old:
        if old[name] != state[name]:
            if isinstance(old[name], list) and all(isinstance(x,str) for x in old[name]+state[name]):
                print("Removed", sorted(set(old[name])-set(state[name])))
                print("Added", sorted(set(state[name])-set(old[name])))
            raise SystemExit(f"Host {name} differs from its preinstallation state.")
    for path in ("/etc/infrensic","/var/lib/infrensic","/opt/infrensic","/run/infrensic","/run/infrensic-install.lock",
                 "/usr/local/bin/infr","/home/install-owner/.config/infrensic"):
        if Path(path).exists() or Path(path).is_symlink():
            raise SystemExit(f"Purged installation still owns {path}.")
    print("PASS listeners, unit files, active units, Docker objects and images, mounts, BPF programs, links, pins "
          "and trace events, accounts and unrelated workloads match.")
