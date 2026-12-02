"""Disposable telemetry guest checks. Diagnostics identify the exposure, never its value."""
import os
from pathlib import Path
import stat
import subprocess
import sys


def environments(proc, needles):
    # needles maps each credential's bytes to the name of the file it came from.
    for directory in proc.glob("[0-9]*"):
        try:
            env = (directory/"environ").read_bytes()
            name = (directory/"comm").read_text().strip()
        except (FileNotFoundError, ProcessLookupError):
            continue
        for value, source in needles.items():
            if value in env:
                raise ValueError(f"The credential from {source} is in the environment of PID {directory.name} ({name}).")


def temp_files(root, needles):
    overlap = max(map(len, needles)) - 1
    for _, _, names, directory in os.fwalk(root, follow_symlinks=False):
        for name in names:
            try:
                if not stat.S_ISREG(os.stat(name, dir_fd=directory, follow_symlinks=False).st_mode):
                    continue
                fd = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory)
            except FileNotFoundError:
                continue
            with os.fdopen(fd, "rb") as file:
                st = os.fstat(fd)
                mode = stat.S_IMODE(st.st_mode)
                if not stat.S_ISREG(st.st_mode) or st.st_size == 0:
                    continue
                # A root-private regular temporary file is permitted.
                if mode in (0o400, 0o600) and st.st_uid == os.geteuid():
                    continue
                tail = b""
                while chunk := file.read(65536):
                    block = tail + chunk
                    for value, source in needles.items():
                        if value in block:
                            raise ValueError(f"A copy of {source} under {root} has UID {st.st_uid}, mode {mode:04o}.")
                    tail = block[-overlap:]


# Every credential the install and the gate's fixtures make, including the recovery
# fixture's second sender. A file the gate did not make in this mode is absent.
CREDENTIALS = ["/home/install-owner/.config/infrensic/console.token", "/var/lib/infrensic/agent/identity/key.pem",
               "/var/lib/infrensic/server/api-token", "/var/lib/infrensic/server/ca-key.pem",
               *(f"/etc/infrensic/credentials/{n}" for n in ("clickhouse", "postgres", "postgres-bootstrap", "ingest.token"))]
FIXTURES = ["/root/held/sender", "/root/wrong.token", "/root/other-key.pem"]


def credentials():
    paths = [Path(p) for p in CREDENTIALS] + sorted(Path("/run/infrensic").glob("*.join"))
    paths += [Path(p) for p in FIXTURES if Path(p).exists()]
    needles = {}
    for path in paths:
        # The gate runs as root on a disposable guest. It reads its fixtures directly,
        # refusing a link, and names any it cannot find.
        try:
            with open(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as file:
                content = file.read()
        except FileNotFoundError:
            raise ValueError(f"The installed credential {path} is missing.") from None
        for line in content.strip().splitlines():
            if line.strip() and not line.startswith(b"-----"):
                needles[line.strip()] = str(path)
    return needles, paths


def denied(paths):
    # The kernel's access decision for an unrelated UID, the two database image UIDs
    # and the container collector's UID.
    for uid in (65534, 70, 101, 10001):
        result = subprocess.run([sys.executable, "-I", "-c",
                                 "import os,sys; sys.exit(next((i for i,p in enumerate(sys.argv[1:], 1) "
                                 "if os.access(p, os.R_OK)), 0))", *map(str, paths)],
                                user=uid, group=uid, extra_groups=[], cwd="/", env={})
        if result.returncode:
            raise ValueError(f"UID {uid} can read {paths[result.returncode - 1]}.")


def scan(command):
    needles, paths = credentials()
    denied(paths)
    proc = Path("/proc")
    def inspect():
        environments(proc, needles)
        for root in ("/tmp", "/var/tmp", "/dev/shm", "/run/infrensic"):
            temp_files(root, needles)
        # Container /tmp can be absent while the unit is restarting.
        for unit in ("infrensic-clickhouse", "infrensic-postgres", "otel-collector"):
            pid = subprocess.run(["docker", "inspect", "-f", "{{.State.Pid}}", unit],
                                 capture_output=True, text=True)
            if pid.returncode == 0 and pid.stdout.strip() not in ("", "0"):
                try:
                    temp_files(proc/str(int(pid.stdout))/"root/tmp", needles)
                except (FileNotFoundError, ProcessLookupError):
                    pass
    inspect()
    rounds = 1
    if command:
        # Sample for as long as the command runs, so startup and failure paths are seen.
        with subprocess.Popen(command) as process:
            while process.poll() is None:
                inspect()
                rounds += 1
            if process.returncode:
                raise ValueError(f"Monitored {Path(command[0]).name} exited {process.returncode}.")
    inspect()
    denied(paths)
    print(f"PASS {len(paths)} credentials: {rounds + 1} samples of process environments and temporary "
          "file modes, and no read access for UIDs 65534, 70, 101 and 10001")


def pod(manifests, example):
    import yaml
    deployment, = [d for d in yaml.safe_load_all(manifests.read_text()) if d["kind"] == "Deployment"
                   and d["metadata"] == dict(name="otel-collector", namespace="orchard")]
    spec = deployment["spec"]["template"]["spec"]
    fragment = yaml.safe_load(example.read_text())
    add, = fragment["containers"]
    existing, = [c for c in spec["containers"] if c["name"] == add["name"]]
    for old, new in [(spec["volumes"], fragment["volumes"]), (existing["env"], add["env"]),
                     (existing["volumeMounts"], add["volumeMounts"])]:
        names = [e["name"] for e in old + new]
        if len(set(names)) != len(names):
            raise ValueError(f"Pod example collides with existing names: {names}.")
    env = {e["name"]: e["value"] for e in add["env"]}
    volumes = {v["name"]: v for v in fragment["volumes"]}
    for m in add["volumeMounts"]:
        if any(Path(m["mountPath"]).is_relative_to(o["mountPath"]) or
               Path(o["mountPath"]).is_relative_to(m["mountPath"]) for o in existing["volumeMounts"]):
            raise ValueError(f"Pod mount overlaps an existing mount at {m['mountPath']}.")
        token = m["name"] == "infr-token"
        source = volumes[m["name"]]["secret" if token else "configMap"]
        expected = env["INFR_TOKEN_FILE" if token else "INFR_CA_FILE"]
        if (m["mountPath"] != expected or not m["readOnly"] or m["subPath"] != Path(expected).name
                or source["secretName" if token else "name"] != m["name"] or (token and source["defaultMode"] != 0o440)):
            raise ValueError(f"Pod credential {m['name']} has inconsistent source, mode or mount: {m}.")
    if len(add["volumeMounts"]) != 2 or not env["INFR_OTLP_ENDPOINT"].startswith("https://"):
        raise ValueError("Pod example needs both credential mounts and a TLS endpoint.")
    print("PASS pod fragment checked against the lab k3s Deployment (manifest only)")


if __name__ == "__main__":
    try:
        if sys.argv[1] == "pod":
            pod(*map(Path, sys.argv[2:]))
        else:
            scan(sys.argv[2:])
    except (OSError, ValueError, KeyError) as error:
        sys.exit(str(error))
