#!/usr/bin/env bash
# Install only the release on a fresh Noble guest. No lab gateway or host database is used.
set -euo pipefail
if [[ $# != 1 || ! ${1:-} =~ ^(clean|podman|telemetry|upgrade|restore|uninstall)$ ]]; then echo 'usage: lab/tests/install.sh clean|podman|telemetry|upgrade|restore|uninstall' >&2; exit 2; fi
mode=$1
tree=$(cd "$(dirname "$0")/../.." && pwd)
main=$(git -C "$tree" rev-parse --path-format=absolute --git-common-dir)
packaging_release=622c96dfe83cbb801a36b555b26ac9d5e915cf9a
conversion_release=49916623eec8264acb558c33503f656d82344afd
predecessors=("$packaging_release" 34df884710a9aef4ee86023561cf236c28f691c5 "$conversion_release")

if [[ $mode == upgrade || $mode == restore ]]; then
  if [[ $mode == restore ]]; then INSTALL_PREDECESSOR=$conversion_release; fi
  selected=()
  for pin in "${predecessors[@]}"; do
    case ${INSTALL_PREDECESSOR:-} in
      ""|"$pin"|"${pin:0:7}") selected+=("$pin") ;;
    esac
  done
  if (( ${#selected[@]} == 0 )); then echo "Unknown predecessor $INSTALL_PREDECESSOR." >&2; exit 1; fi
  # The older layouts also use the installer from the packaging release.
  for pin in "$packaging_release" "${selected[@]}"; do
    if ! git -C "$tree" merge-base --is-ancestor "$pin" HEAD 2>/dev/null; then
      echo "The upgrade and restore gates need the predecessor releases, so use a checkout with $pin in its history (loading prebuilt bundles is unsupported)." >&2
      exit 1
    fi
  done
  if (( ${#selected[@]} > 1 )); then
    for pin in "${selected[@]}"; do INSTALL_PREDECESSOR=$pin "$0" upgrade; done
    exit 0
  fi
  INSTALL_PREDECESSOR=${selected[0]}
fi
# The VM images, lifecycle locks and keys belong to the common checkout.
# shellcheck source=/dev/null
. "${main%/.git}/lab/vm/lib.sh"
vm=install-i1
forwards=(--fwd 29743:7443 --fwd 29318:4318 --fwd 29480:7480 --fwd 29124:19124 --fwd 29432:15432)
octet=71
bundle="$tree/dist/infrensic-linux-x86_64.tar.gz"
if [ ! -f "$bundle" ]; then "$tree/packaging/release.sh"; fi
(cd "$tree/dist" && sha256sum --strict -c "$(basename "$bundle").sha256")
work=$(mktemp -d)
began=$SECONDS
ours=false
peer=''
cleanup() {
  if [ -n "$peer" ]; then "$VM_DIR/down.sh" "$peer"; fi
  if "$ours"; then "$VM_DIR/down.sh" "$vm"; fi
  rm -rf "$work"
  echo "Elapsed $(( (SECONDS - began) / 60 ))m $(( (SECONDS - began) % 60 ))s"
}
trap cleanup EXIT
tar -C "$work" -xzf "$bundle"
"$work/infrensic/install" verify
expected=$(git -C "$tree" rev-parse HEAD)
build=$(cat "$work/infrensic/BUILD")
# The release under test is this checkout's clean commit, never a dirty build of it.
if [ "$build" != "$expected" ]; then
  "$tree/packaging/release.sh"
  (cd "$tree/dist" && sha256sum --strict -c "$(basename "$bundle").sha256")
  rm -rf "$work/infrensic"
  tar -C "$work" -xzf "$bundle"
  "$work/infrensic/install" verify
  build=$(cat "$work/infrensic/BUILD")
  [ "$build" = "$expected" ] || die "The release names $build, not this checkout's commit $expected."
fi
# Independent evidence for the guest: the commit, and the database pins of this checkout's own lock files.
pins=$(cat "$tree/bench/engine/images.lock" "$tree/lab/server/images.lock" | awk '{sub(/:.*/,"",$1); print $1"@"$2}' | tr '\n' ' ')
mkdir -p "$STATE/locks"
exec 9>"$STATE/locks/install-i1-gate.lock"
flock -n 9 || die "Another install gate owns the guest."
[ ! -e "$STATE/vms/$vm" ] || die "A guest named $vm already exists. Check it before running the gate."
ours=true
"$VM_DIR/up.sh" "$vm" noble "$octet" --cpus 4 --mem-mb 7168 --disk-gb 80 "${forwards[@]}"
guest() { vm_ssh "$vm" "$@"; }
"$VM_DIR/push.sh" "$vm" "$bundle" /tmp/infrensic.tar.gz
prepare_guest() {
  vm_ssh "$1" bash -se -- "${2:-docker}" <<'SETUP'
  set -eu
  cd /tmp; tar xzf infrensic.tar.gz
  # shellcheck source=/dev/null
  . /etc/os-release; test "$ID-$VERSION_ID" = ubuntu-24.04
  if command -v docker >/dev/null; then echo "Fresh guest already has Docker"; exit 1; fi
  cd infrensic
  cp BUILD /tmp/build-good; echo changed >>BUILD
  if ./install server --project orchard > /tmp/tamper.out 2>&1; then exit 1; fi
  grep -q "failed its SHA-256" /tmp/tamper.out; mv /tmp/build-good BUILD
  if ./install server --project orchard > /tmp/engine.out 2>&1; then exit 1; fi
  grep -q "install docker.io" /tmp/engine.out
  test ! -e /etc/infrensic; test ! -e /var/lib/infrensic
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq >/dev/null
  if [ "$1" = podman ]; then
    apt-get install -y podman podman-docker auditd >/tmp/gate-packages.log 2>&1
    test "$(systemctl show -p LoadState --value docker.service)" = not-found
  else
    apt-get install -y -qq docker.io auditd >/tmp/gate-packages.log 2>&1
    systemctl enable --now docker
  fi
  systemctl enable --now auditd
  useradd -m -s /bin/bash install-owner
  echo "install-owner ALL=(root) NOPASSWD: ALL" >/etc/sudoers.d/install-owner
  chmod 440 /etc/sudoers.d/install-owner
  printf "%s\n" "-b 16384" "-a always,exit -F arch=b64 -S execve,execveat -k infr_install" >/etc/audit/rules.d/60-install-gate.rules
  augenrules --load >/dev/null
  auditctl -l | grep -q infr_install
SETUP
echo 'PASS a changed member and a missing engine were refused before installation'
}
engine=docker
if [[ $mode == podman ]]; then engine=podman; fi
prepare_guest "$vm" "$engine"

rootless() {
  guest runuser -u install-owner -- env -C /tmp "XDG_RUNTIME_DIR=/run/user/$owner_uid" /usr/bin/podman "$@"
}
rootless_identity() {
  rootless container inspect infrensic-postgres | python3 -c '
import hashlib, json, sys
obj, = json.load(sys.stdin)
assert obj["State"]["Running"] is False
stable = [obj[key] for key in ("Id", "Created", "Image", "Name", "Config", "Mounts")]
print(hashlib.sha256(json.dumps(stable, sort_keys=True).encode()).hexdigest())'
}
if [[ $mode == podman ]]; then
  owner_uid=$(guest id -u install-owner)
  guest loginctl enable-linger install-owner
  guest systemctl start "user@$owner_uid.service"
  # A same-named container lives in the owner's independent rootless store.
  pg_pin=$(awk '$1 ~ /^postgres:/ {print "docker.io/library/postgres@"$2}' "$tree/lab/server/images.lock")
  rootless create --name infrensic-postgres --network none "$pg_pin" true >/dev/null
  sentinel=$(rootless_identity)
fi

install_guest() {
  step "$vm" "$1" <<'INSTALL'
cd /tmp/infrensic || exit
set -o pipefail
runuser -u install-owner -- sudo ./install server --project orchard | tee /root/install-summary.out
# The summary names the OTLP listener by its certificate name, not by anything else in scope.
grep -qx 'OTLP/HTTP  https://127.0.0.1:4318 (listening on 127.0.0.1:4318)' /root/install-summary.out || { echo 'The summary misnames the OTLP listener'; grep OTLP/HTTP /root/install-summary.out; exit 1; }
INSTALL
}

# Assertions run through SSH stdin. Only the verified product archive is copied to the guest.
check_guest() {
  # shellcheck disable=SC2086 # Each pin is one word: REPO@sha256:DIGEST.
  guest python3 -I - "$1" "$expected" "$engine" $pins <<'PY'
import hashlib, http.client, json, pwd, stat, subprocess, sys, time
from pathlib import Path

phase, commit, engine = sys.argv[1:4]
# The checkout's own pins, by repository: the guest's bundle and inventory are not evidence of themselves.
pins = {ref.split("@")[0]: ref for ref in sys.argv[4:]}
state = Path("/var/lib/infrensic")
creds = Path("/etc/infrensic/credentials")
owner = Path("~install-owner/.config/infrensic").expanduser()
identity = state / "agent/identity"
producer = (identity / "producer-id").read_text().strip()
units = ["infrensic-" + n for n in ("server", "agent", "clickhouse", "postgres")]
def output(*args):
    return subprocess.check_output(args)

def read(path, token=None):
    con = http.client.HTTPConnection("127.0.0.1", 7480, timeout=4)
    try:
        con.request("GET", path, headers={"Authorization":"Bearer " + token} if token else {})
        answer = con.getresponse()
        return answer.status, answer.read()
    finally:
        con.close()

def cgroup(pid):
    line = Path(f"/proc/{pid}/cgroup").read_text().split("0::")[1].strip()
    return Path("/sys/fs/cgroup") / line.lstrip("/")

def checks(path, minimum):
    limit, cpus = minimum
    assert (path/"memory.max").read_text().strip() == str(limit), str(path)
    maximum, period = map(int,(path/"cpu.max").read_text().split())
    assert maximum / period == cpus, str(path)
    return limit

login = (owner/"console.token").read_text().strip()
snapshot = {}
for path in [owner/"console.token", owner/"infr.toml", state/"server/api-token", state/"server/api-tokens",
             state/"server/ca-key.pem", state/"server/ca.pem", *identity.iterdir(), *creds.iterdir(),
             Path("/etc/infrensic/inventory.json"), Path("/etc/infrensic/install.env")]:
    info = path.lstat()
    assert stat.S_ISREG(info.st_mode), str(path)
    if path.name != "ca.pem":
        assert stat.S_IMODE(info.st_mode) == 0o600, str(path)
    snapshot[str(path)] = [hashlib.sha256(path.read_bytes()).hexdigest(), info.st_uid, info.st_ino, info.st_mtime_ns]
for path, user in [(owner/"console.token","install-owner"), (owner/"infr.toml","install-owner"),
                   (state/"server/api-token","infrensic"), (state/"server/ca-key.pem","infrensic"),
                   (identity/"key.pem","root"), *((creds/n, "root") for n in ("postgres","postgres-bootstrap","clickhouse","ingest.token"))]:
    assert path.stat().st_uid == pwd.getpwnam(user).pw_uid, str(path)
for private in (owner, creds, state/"server", state/"agent", identity, creds.parent):
    assert stat.S_IMODE(private.stat().st_mode) == 0o700, str(private)
assert not Path("/run/infrensic/host.join").exists()
assert (state/"server/api-token").read_text().strip() != login
assert f"console admin {hashlib.sha256(login.encode()).hexdigest()}" in (state/"server/api-tokens").read_text()
inventory = json.loads(Path("/etc/infrensic/inventory.json").read_text())
assert inventory["producer"] == producer and inventory["runtime"] == engine
if engine == "podman":
    unit = subprocess.run(["systemctl", "show", "-p", "LoadState", "--value", "docker.service"], capture_output=True)
    assert unit.returncode in (0, 4) and unit.stdout.strip() == b"not-found"
    net, = json.loads(output(engine, "network", "inspect", "infrensic"))
    assert net["labels"]["org.infrensic.install"] == inventory["install_id"]
build = Path("/opt/infrensic/current/BUILD").read_text().strip().encode()
release = Path("/opt/infrensic/current").resolve()
if build != commit.encode() or release != Path("/opt/infrensic/releases") / commit:
    sys.exit(f"The guest selected {release} named {build.decode()}, not the checkout's commit {commit}.")
# Each executable carries its commit as the GNU build ID that release.sh linked into it.
note = b"\x04\x00\x00\x00\x14\x00\x00\x00\x03\x00\x00\x00GNU\x00"
for name in ("infr-server", "infr-agent", "infr"):
    binary = (release / "bin" / name).read_bytes()
    at = binary.find(note)
    found = binary[at + len(note):at + len(note) + 20].hex() if at >= 0 else "no build ID"
    if found != commit:
        sys.exit(f"{name} carries {found}, not the checkout's commit {commit}.")
for unit, name in (("infrensic-server", "infr-server"), ("infrensic-agent", "infr-agent")):
    # After a boot the unit may not have started yet: wait for it, then judge what it runs.
    until = time.monotonic() + 150
    # systemd's executor holds the PID until it execs the service's binary.
    def running_exe():
        pid = output("systemctl", "show", "-p", "MainPID", "--value", unit).decode().strip()
        try:
            return Path(f"/proc/{pid}/exe").resolve() if pid != "0" else "nothing"
        except OSError:
            return "nothing"
    while (running := running_exe()) != release / "bin" / name and time.monotonic() < until:
        time.sleep(0.5)
    if running != release / "bin" / name:
        sys.exit(f"{unit} runs {running}, not {release / 'bin' / name}.")
if json.loads(Path("/etc/infrensic/inventory.json").read_text())["images"] != pins:
    sys.exit(f"The inventory's images differ from the checkout's pins {sorted(pins.values())}.")
print(f"PASS each executable, the running server and agent and the selected release are commit {commit}")
deadline = time.monotonic() + 150
before = int(Path("/root/install-k").read_text()) if phase == "boot" else 0
while time.monotonic() < deadline:
    try:
        status, content = read("/v1/graph", login)
        if status == 200:
            graph = json.loads(content)
            names = {w["key"]["name"] for w in graph["graph"]["workloads"] if w["key"]["authority"] == "host:" + producer}
            if int(graph["k"]) > before and {"infrensic-agent.service", "infrensic-server.service"} <= names:
                boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
                status, records = read("/v1/records?producer="+producer, login)
                if status == 200 and any(json.loads(row)["boot_id"] == boot for row in records.splitlines()):
                    break
    except (OSError, http.client.HTTPException):
        pass
    time.sleep(0.25)
else:
    sys.exit("The guest's enrolled producer did not publish its own services to the map.")
if phase == "second":
    Path("/root/install-k").write_text(str(graph["k"]))
assert read("/v1/projects")[0] == 401
status, project = read("/v1/projects/orchard", login)
assert status == 200 and json.loads(project)["name"] == "orchard"
snapshot["project"] = hashlib.sha256(project).hexdigest()
status, page = read("/")
assert status == 200 and b'data-build="' + build + b'"' in page
assert any(json.loads(row)["producer"] == producer for row in records.splitlines())
print("PASS authenticated project, matching page build, enrolled records and guest services on the map")

services = {}
aggregate = Path("/sys/fs/cgroup/infrensic.slice")
maximum, period = map(int,(aggregate/"cpu.max").read_text().split())
assert maximum == 3 * period
for name, limits in zip(units, [(2**31,1), (2**28,.25), (2**31,2), (2**29,1)]):
    subprocess.run(["systemctl","is-active","--quiet",name],check=True)
    subprocess.run(["systemctl","is-enabled","--quiet",name],check=True)
    pid = output("systemctl","show","-p","MainPID","--value",name).decode().strip()
    services[name] = pid
    if name in units[2:]:
        data = json.loads(output(engine, "container", "inspect", name))[0]
        assert Path(f"/proc/{pid}/exe").samefile("/usr/bin/"+engine)
        assert data["Config"]["Labels"]["org.infrensic.install"] == inventory["install_id"]
        assert data["HostConfig"]["CgroupParent"] == "infrensic.slice"
        image_key = "postgres" if name.endswith("postgres") else "clickhouse/clickhouse-server"
        ref = pins[image_key]
        if engine == "podman":
            ref = ("docker.io/" if "/" in image_key else "docker.io/library/") + ref
        else:
            assert data["Config"]["Image"] == ref
        image, = json.loads(output(engine, "image", "inspect", ref))
        assert image["Id"].removeprefix("sha256:") == data["Image"].removeprefix("sha256:")
        assert ref in image["RepoDigests"], f"{name} lacks the pinned repository digest"
        network = data["NetworkSettings"]["Networks"]
        assert set(network) == {"infrensic"}
        published = [address for bindings in data["NetworkSettings"]["Ports"].values() for address in bindings or []]
        assert published == [{"HostIp":"127.0.0.1","HostPort":"19124" if name.endswith("clickhouse") else "15432"}]
        path = cgroup(data["State"]["Pid"])
        # No swap for the container: by its own limit, or by the slice's that holds it.
        swap = [(p/"memory.swap.max").read_text().strip() for p in (path, *path.parents) if (p/"memory.swap.max").exists()]
        assert "0" in swap, f"{name}: memory.swap.max is {swap} from {path} up"
        services[name] += "-" + data["Id"]
    else:
        path = cgroup(pid)
    assert aggregate in path.parents, str(path)
    cap = checks(path, limits)
    if name.endswith("server"):
        assert int((path/"memory.high").read_text()) == 1536 * 2**20
    if name.endswith("clickhouse"):
        ch = http.client.HTTPConnection("127.0.0.1",19124,timeout=5)
        ch.request("POST","/","SELECT name,value FROM system.server_settings WHERE name IN "
                   "('max_server_memory_usage','max_server_memory_usage_to_ram_ratio','memory_worker_dynamic_hard_limit',"
                   "'memory_worker_use_cgroup','memory_worker_correct_memory_tracker')",
                   {"X-ClickHouse-Key":(creds/"clickhouse").read_text().strip()})
        reply = ch.getresponse()
        assert reply.status == 200
        values = dict(row.split("\t") for row in reply.read().decode().splitlines())
        assert float(values["max_server_memory_usage_to_ram_ratio"]) == .9
        assert int(values["max_server_memory_usage"]) == int(cap * .9)
        assert [values[k] for k in ("memory_worker_dynamic_hard_limit","memory_worker_use_cgroup","memory_worker_correct_memory_tracker")] == ["0","1","1"]
        ch.close()
print("PASS live service and database cgroups, ClickHouse settings and container port bindings")
ports = {"7443","4318","7480","15432","19124"}
listeners = [r.split()[3].rsplit(":",1) for r in output("ss","-Hltn").decode().splitlines()]
assert all(ip == "127.0.0.1" for ip, port in listeners if port in ports)
assert {"7443","4318","7480"} <= {port for ip,port in listeners if ip == "127.0.0.1"}

# The files below contain only fingerprints, file metadata and process/container IDs.
# Ingest credentials are always verified against the live sender, even after reboot.
pg = [engine,"exec","-u","postgres","infrensic-postgres","psql","-XqAt","-d","infrensic","-c"]
row = output(*pg,"SELECT sender,hash FROM ingest_token WHERE project='orchard' AND NOT revoked").decode().strip().split("|")
assert len(row) == 2 and row[1] == hashlib.sha256((creds/"ingest.token").read_bytes().strip()).hexdigest()
snapshot["sender"] = row[0]
saved = Path("/root/install-snapshot")
if phase == "first":
    saved.write_text(json.dumps([snapshot,services]))
else:
    old, running = json.loads(saved.read_text())
    assert old == snapshot, "A credential, identity, sender or inventory changed."
    if phase == "second":
        assert running == services, "The repeated install restarted a service or replaced a database."
PY
}

off_loopback() {
  local dest="10.77.0.$octet"
  # A host-initiated SSH direct TCP channel reports the guest kernel's connect result.
  # The positive control proves this is the guest's other address and the channel works.
  local opts=()
  read -ra opts <<<"$(ssh_opts)"
  ssh "${opts[@]}" -p "$(vm_port "$vm")" -W "$dest:22" root@127.0.0.1 </dev/null >"$work/banner" || true
  grep -q '^SSH-' "$work/banner" || die "Cannot reach the guest's SSH listener on $dest"
  # The guest's kernel answers a connection to its other address as it would one from outside:
  # a listener bound to loopback alone refuses it. (The SSH channel's own words for a refused
  # connection are not shown at every log level, so the guest's kernel is asked directly.)
  guest python3 -I - "$dest" <<'PY' || die "A listener answered on the guest's other address, or its refusal could not be shown"
import socket, sys
dest = sys.argv[1]
for port in (7443, 4318, 7480, 19124, 15432):
    try:
        with socket.create_connection((dest, port), timeout=3):
            sys.exit(f"{dest}:{port} accepted a connection")
    except ConnectionRefusedError:
        pass
    except OSError as e:
        sys.exit(f"{dest}:{port}: {e!r}, not a refusal")
PY
  # Exercise the external path as well. QEMU accepts the host TCP handshake itself.
  # A bound HTTP, TLS or PostgreSQL listener would answer its protocol or keep the socket open.
  python3 - <<'PYCODE'
import socket, ssl, struct
for port in [29743,29318,29480,29124,29432]:
    try:
        with socket.create_connection(("127.0.0.1",port),timeout=3) as sock:
            if port in (29743,29318):
                with ssl._create_unverified_context().wrap_socket(sock,server_hostname="localhost"):
                    raise SystemExit(f"A guest TLS listener answered QEMU forward {port}")
            request = struct.pack("!II",8,80877103) if port == 29432 else b"GET / HTTP/1.0\r\n\r\n"
            sock.sendall(request)
            if sock.recv(1):
                raise SystemExit(f"A guest listener answered QEMU forward {port}")
    except (ConnectionResetError,BrokenPipeError,ssl.SSLEOFError):
        pass
PYCODE
  echo "PASS host probes through all five QEMU forwards and connection refusals at $dest"
}

secrets() {
  vm_ssh "${1:-$vm}" python3 -I - "$engine" <<'PY'
import pwd, re, subprocess, sys
engine = sys.argv[1]
from pathlib import Path
data = Path("/var/lib/infrensic")
paths = [data/"server/api-token", data/"server/ca-key.pem", data/"agent/identity/key.pem"]
# The owner's login exists only on the server's host; an agent host has no such account.
try:
    paths.append(Path(pwd.getpwnam("install-owner").pw_dir)/".config/infrensic/console.token")
except KeyError:
    pass
paths += [Path("/etc/infrensic/credentials")/n for n in ("postgres","postgres-bootstrap","clickhouse","ingest.token")]
paths += list(Path("/run/infrensic").glob("*.join"))
paths += [Path("/root/wrong.token"),Path("/root/other-key.pem"),Path("/root/held/sender")]
needles = [line for p in paths if p.is_file() for line in p.read_bytes().strip().splitlines() if not line.startswith(b"-----")]
def check(name, text):
    if any(secret in text for secret in needles) or re.search(rb"infr1-[0-9a-f]{64}-",text):
        raise SystemExit("A private credential was found in "+name+".")
for path in Path("/root").glob("install-*.out"):
    check("installer output",path.read_bytes())
for cmd in [["journalctl","--no-pager","-o","cat"],[engine,"container","inspect","infrensic-clickhouse","infrensic-postgres"],
            [engine,"logs","infrensic-postgres"],[engine,"logs","infrensic-clickhouse"]]:
    if cmd[0] == engine and not (data/"server").is_dir(): continue
    check(cmd[0],subprocess.check_output(cmd,stderr=subprocess.STDOUT))
# The kernel's exec audit covers short-lived arguments during setup, including container entrypoints.
audit = subprocess.check_output(["ausearch", "--input-logs", "-k", "infr_install", "-i"])
binary=b"infr-server" if (data/"server").is_dir() else b"infr-agent"
assert b"execve" in audit and binary in audit, f"No exec audit evidence for {binary.decode()}"
check("audited process arguments",audit)
for path in Path("/proc").glob("[0-9]*/cmdline"):
    try: check("running process arguments",path.read_bytes())
    except (FileNotFoundError,ProcessLookupError): pass
for base in ["/etc/systemd/system","/run/systemd/system","/usr/lib/systemd/system"]:
    for path in Path(base).rglob("*"):
        if path.is_file(): check("unit file",path.read_bytes())
print("PASS credentials absent from output, journals, process arguments, units and container inspection")
PY
}

# A failed step keeps its private output on the disposable guest. Only sanitized
# words leave it, including on the INSTALL_SHOW path.
step() {
  local host=$1 name=$2 lines=5 status
  [ "${INSTALL_SHOW:-0}" != 1 ] || lines=60
  if vm_ssh "$host" "umask 077; bash -se >/root/install-$name.out 2>&1"; then
    echo "PASS $name"
  else
    status=$?
    vm_ssh "$host" python3 -I - "$name" "$lines" <<'SHOW'
import re, subprocess, sys
from pathlib import Path
lines = Path("/root/install-" + sys.argv[1] + ".out").read_bytes().splitlines()[-int(sys.argv[2]):]
if int(sys.argv[2]) == 60:
    lines += subprocess.run(["journalctl", "-b", "--no-pager", "-o", "cat", "-n", "20",
                             "-u", "infrensic-*", "-u", "otelcol-contrib"], capture_output=True).stdout.splitlines()
text = b"\n".join(lines)
paths = [Path("~install-owner/.config/infrensic/console.token").expanduser(), Path("/var/lib/infrensic/server/api-token")]
paths += list(Path("/etc/infrensic/credentials").glob("*"))
paths += list(Path("/var/lib/infrensic").rglob("*key.pem"))
paths += list(Path("/run/infrensic").glob("*.join")) + [Path("/root/wrong.token"), Path("/root/other-key.pem")]
for p in paths:
    if p.is_file():
        for value in p.read_bytes().strip().splitlines():
            if value and not value.startswith(b"-----"):
                text = text.replace(value, b"[private]")
text = re.sub(rb"infr1-\S+|[a-fA-F0-9]{64,}|-----BEGIN.*PRIVATE KEY.*", b"[private]", text)
sys.stderr.buffer.write(text+b"\n")
SHOW
    die "$name on $host exited $status (INSTALL_SHOW=1 shows the last 60 lines)."
  fi
}

orchard() {
  local col=otel/opentelemetry-collector-contrib@sha256:e40d61f10c9a617cca1ffd1be4d7e2b3a4b0f0001798ff07e58cabe82e618cea
  local app=infr-lab-app:d8b12fbb7d7f made file
  # The lab built its scratch app from a content-named binary. Neither image runs on the host.
  for file in "$col" "$app"; do
    docker image inspect "$file" >/dev/null || die "Missing lab image $file"
  done
  made=$(docker create "$col" --version)
  docker cp "$made:/otelcol-contrib" "$work/otelcol-contrib"
  docker rm "$made" >/dev/null
  made=$(docker create "$app" /infr-lab --version)
  docker cp "$made:/infr-lab" "$work/infr-lab"
  docker rm "$made" >/dev/null
  (cd "$work" && echo 'd8b12fbb7d7feac67a1450c06f55a20b38a5b9e33804be05d6745eacfac4adfe  infr-lab' | sha256sum -c -)
  for file in infr-lab otelcol-contrib; do "$VM_DIR/push.sh" "$vm" "$work/$file" "/usr/local/bin/$file"; done
  step "$vm" configure-collector <<'COLLECTOR'
set -eu
mkdir -p /etc/otelcol /etc/systemd/system/otelcol-contrib.service.d /var/log/orchard
examples=/tmp/infrensic/collector
install -d -m755 /etc/otelcol/infrensic
install -m644 "$examples/mirror.yaml" /etc/otelcol/infrensic/mirror.yaml
cp "$examples/systemd.conf" /etc/systemd/system/otelcol-contrib.service.d/infrensic.conf
cat >/etc/otelcol/collector.yaml <<'YAML'
receivers:
  otlp:
    protocols:
      http: {endpoint: 127.0.0.1:14317}
  filelog:
    include: [/var/log/orchard/requests.jsonl]
    start_at: beginning
    operators:
      # The log pipeline indexes the two fields this dashboard needs. The full
      # request stays in the body and in the app's independent truth file.
      - {type: json_parser, parse_to: attributes.request}
      - {type: copy, from: attributes.request.service, to: 'resource["service.name"]'}
      - {type: copy, from: attributes.request.route, to: attributes.route}
      - {type: remove, field: attributes.request}
  prometheus:
    config:
      scrape_configs:
        - job_name: orchard
          scrape_interval: 1s
          static_configs: [{targets: ['127.0.0.1:9464']}]
          metric_relabel_configs:
            - {source_labels: [__name__], regex: orchard_active_snapshot_ready, action: keep}
exporters:
  debug: {verbosity: basic}
service:
  extensions: [bearertokenauth/infrensic]
  telemetry:
    metrics: {level: none}
  pipelines:
    metrics: {receivers: [prometheus], exporters: [debug, otlphttp/infrensic]}
    logs: {receivers: [filelog], exporters: [debug, otlphttp/infrensic]}
    traces: {receivers: [otlp], exporters: [debug, otlphttp/infrensic]}
YAML
cat >/etc/systemd/system/otelcol-contrib.service <<'UNIT'
[Unit]
# Fault injections restart this one test collector several times in quick succession.
StartLimitIntervalSec=0

[Service]
DynamicUser=yes
ExecStartPre=/usr/local/bin/otelcol-contrib validate --config=/etc/otelcol/collector.yaml --config=/etc/otelcol/infrensic/mirror.yaml
ExecStart=/usr/local/bin/otelcol-contrib --config=/etc/otelcol/collector.yaml --config=/etc/otelcol/infrensic/mirror.yaml
UNIT
chmod 755 /var/log/orchard /etc/otelcol /etc/systemd/system/otelcol-contrib.service.d
chmod 644 /etc/otelcol/collector.yaml /etc/systemd/system/otelcol-contrib.service{,.d/infrensic.conf}
systemctl daemon-reload
systemctl start otelcol-contrib || { journalctl -u otelcol-contrib -n 12 --no-pager -o cat; exit 1; }
end=$((SECONDS+20))
until python3 -c 'import socket; socket.create_connection(("127.0.0.1",14317),1).close()' 2>/dev/null; do
  [ "$SECONDS" -lt "$end" ] || { echo "Collector receiver 127.0.0.1:14317 did not open"; journalctl -u otelcol-contrib -n 12 --no-pager -o cat; exit 1; }
  sleep .25
done
COLLECTOR
  step "$vm" orchard-requests <<'ORCHARD'
set -eu
# The app makes one request on the first tick and two a second for eight seconds.
# Leave its final scrape available. Every request has its own JSON log line.
touch /var/log/orchard/requests.jsonl
chmod 644 /var/log/orchard/requests.jsonl
systemd-run --quiet --unit=orchard -p StandardOutput=append:/var/log/orchard/requests.jsonl \
    /usr/local/bin/infr-lab app --mode backend --service orchard --rate 2 --duration-s 8 --seed 11 \
    --listen 127.0.0.1:9464 --otlp http://127.0.0.1:14317 --truth /root/orchard-truth.jsonl
python3 -I - <<'PY'
import json, time
from pathlib import Path
p = Path("/root/orchard-truth.jsonl")
deadline = time.monotonic() + 60
rows = []
while time.monotonic() < deadline:
    if p.exists():
        rows = [json.loads(r) for r in p.read_bytes().split(b"\n")[:-1]]
        if any(r["kind"] == "done" for r in rows):
            break
    time.sleep(.25)
requests = [r for r in rows if r["kind"] == "request"]
done = [r["requests"] for r in rows if r["kind"] == "done"]
codes = [r["status"] for r in rows if r["kind"] == "spans_sent"]
if len(requests) != 17 or done != [17] or set(codes) != {200}:
    raise SystemExit(f"App recorded {len(requests)} requests, done={done}, spans HTTP={codes}; wanted 17 and HTTP 200.")
PY
ORCHARD
  step "$vm" first-dashboard <<'BOARD'
set -eu
deadline=$((SECONDS+120))
check_doctor() {
  if [ -f /opt/infrensic/current/doctor.py ]; then infr doctor --project orchard; else
    # The unmarked fixture predates doctor and both current schema markers.
    runuser -u install-owner -- infr projects
  fi
}
until check_doctor >/root/install-doctor.out; do
  [ "$SECONDS" -lt "$deadline" ] || { cat /root/install-doctor.out; exit 1; }
  sleep .5
done
owner() {
  # The candidate CLI understands the predecessor API and explicitly chooses the
  # latest evidence when generating over I1's starter dashboard.
  runuser -u install-owner -- /tmp/infrensic/bin/infr "$@"
}
until owner discover orchard >/root/install-discover.out && grep -Fq '17 lines in the window' /root/install-discover.out; do
  [ "$SECONDS" -lt "$deadline" ] || { echo 'Wanted all 17 request lines at project V and K'; cat /root/install-discover.out; exit 1; }
  sleep .25
done
grep -Fq 'orchard from orchard' /root/install-discover.out || { echo 'Missing orchard source; discovery gave'; head -30 /root/install-discover.out; exit 1; }
owner generate orchard >/root/install-generate.out || { cat /root/install-generate.out; exit 1; }
owner --json dashboard verify orchard overview >/root/install-board.out || {
  python3 -c 'import json; d=json.load(open("/root/install-board.out")); print([(p["id"],p["state"],p["words"]) for p in d.get("panels",[])],d.get("error",""))'; exit 1; }
python3 -I - <<'PY'
from collections import Counter
import json, re
from pathlib import Path
rows = map(json.loads, Path("/root/orchard-truth.jsonl").read_bytes().splitlines())
truth = Counter(r["request"]["route"] for r in rows if r["kind"] == "request")
panels = json.loads(Path("/root/install-board.out").read_bytes())["panels"]
panel = next((p for p in panels if p["id"] == "routes"), {})
counts = {r: int(n) for r, n in re.findall(r"attr\.route=(\S+) (\d+)(?:,|$)", panel.get("words", ""))}
if counts != truth or sum(counts.values()) != 17:
    raise SystemExit(f"Verified routes {panel.get('words')!r}; app counted {dict(truth)}.")
print(f"Verified {sum(counts.values())} requests across {len(counts)} routes, equal to the app's own counts.")
PY
if [ -f /opt/infrensic/current/doctor.py ]; then
  infr doctor --project orchard | grep -F 'from evidence' || { echo "Landing did not become the generator's"; cat /root/install-generate.out; exit 1; }
fi
BOARD
  guest "python3 -c 'import json;d=json.load(open(\"/root/install-board.out\"));print(next(p[\"words\"] for p in d[\"panels\"] if p[\"id\"]==\"routes\"))'"
}
telemetry() {
  orchard
  step "$vm" diagnose-faults <<'FAULTS'
set -eu
drop=/etc/systemd/system/otelcol-contrib.service.d/zz-fault.conf
restart_collector() { systemctl daemon-reload; systemctl restart otelcol-contrib; }
diagnosis() {
  local label=$1 expected=$2 rc=0 file="/root/install-fault-$1.out"
  infr doctor --json --project orchard >"$file" || rc=$?
  python3 -I - "$file" "$rc" "$expected" "$label" <<'PY'
import json,sys
path,code,expected,label=sys.argv[1:]
report=json.load(open(path))
faults=[r["message"] for r in report["checks"] if r["status"]]
if code!="1" or report["exit"]!=1 or len(faults)!=1 or expected not in faults[0]:
    import subprocess
    said=[(r.get("status"), r.get("message","")[:110]) for r in report["checks"]]
    unit=subprocess.run("systemctl show otelcol-contrib -p MainPID -p LoadCredential -p ActiveState; ls -la /run/credentials/otelcol-contrib.service/ 2>&1; for f in /run/credentials/otelcol-contrib.service/infr-ca /root/other-ca.pem /var/lib/infrensic/server/ca.pem; do sha256sum $f | cut -c1-16; done", shell=True, capture_output=True, text=True).stdout
    raise SystemExit(f"{label}: doctor exited {code}, faults {faults}, wanted exactly one containing {expected!r}.\nchecks: {said}\n{unit}")
print(f"{label}: exit {code}, {faults[0]}")
PY
}
# Doctor measures delivery now: an arrival over five minutes old is not known. The app's
# scrape stays up; one more log line and one span make the other two signals current.
fresh() {
  printf '{"service":"orchard","route":"/gate","status":200,"msg":"doctor freshness"}\n' >>/var/log/orchard/requests.jsonl
  python3 -I - <<'PY'
import http.client, json, os, time
now = time.time_ns()
span = dict(traceId=os.urandom(16).hex(), spanId=os.urandom(8).hex(), name="GET /gate", kind=2,
            startTimeUnixNano=str(now - 10**6), endTimeUnixNano=str(now))
body = dict(resourceSpans=[dict(resource=dict(attributes=[dict(key="service.name", value=dict(stringValue="orchard"))]),
                                scopeSpans=[dict(spans=[span])])])
# A collector just restarted may not be listening yet: only a refused connection is tried again.
end = time.monotonic() + 30
while True:
    con = http.client.HTTPConnection("127.0.0.1", 14317, timeout=4)
    try:
        con.request("POST", "/v1/traces", json.dumps(body), {"Content-Type": "application/json"})
        break
    except ConnectionRefusedError:
        if time.monotonic() > end:
            raise SystemExit("The collector's OTLP receiver refused connections for 30 seconds after its restart.")
        time.sleep(0.25)
status = con.getresponse().status
if status != 200:
    raise SystemExit(f"The collector's OTLP receiver answered a span with HTTP {status}.")
PY
}
healthy() {
  local end=$((SECONDS+60))
  fresh
  until infr doctor --project orchard >/root/install-repaired.out; do
    [ "$SECONDS" -lt "$end" ] || { cat /root/install-repaired.out; exit 1; }
    sleep .25
  done
}
# Change the file systemd actually loads. Each new service invocation gets fresh credentials.
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=other -keyout /root/other-key.pem -out /root/other-ca.pem 2>/dev/null
fault_credential() {
  local ca=$1 token=$2
  cat >"$drop" <<EOF
[Service]
LoadCredential=
LoadCredential=infr-ca:$ca
LoadCredential=infr-token:$token
EOF
  restart_collector
}
trust=/var/lib/infrensic/server/ca.pem
key=/etc/infrensic/credentials/ingest.token
fault_credential /root/other-ca.pem "$key"
diagnosis ca 'does not trust'
rm "$drop"; restart_collector; healthy
openssl rand -hex 32 >/root/wrong.token
fault_credential "$trust" /root/wrong.token
diagnosis token 'wrong or revoked'
rm "$drop"; restart_collector; healthy
systemctl stop infrensic-postgres
diagnosis postgres 'PostgreSQL is stopped'
systemctl start infrensic-postgres; healthy
# The collector's namespace still has a route to the host, but no service on this port.
echo -e '[Service]\nEnvironment=INFR_OTLP_ENDPOINT=https://127.0.0.1:17418' >"$drop"
restart_collector
diagnosis route 'cannot reach'
rm "$drop"; restart_collector; healthy
FAULTS
  container_collector
  pod_example
  containment
  second_host
  secrets
  echo 'PASS install telemetry'
}

# The guide's standalone container procedure, run as written beside the systemd collector:
# a new listener on the Docker bridge, files staged for the image's UID, and doctor reading
# them as that UID in the container's own mount and network namespaces.
container_collector() {
  local col=otel/opentelemetry-collector-contrib@sha256:e40d61f10c9a617cca1ffd1be4d7e2b3a4b0f0001798ff07e58cabe82e618cea
  docker save "$col" | gzip -1 >"$work/collector-image.tar.gz"
  "$VM_DIR/push.sh" "$vm" "$work/collector-image.tar.gz" /root/collector-image.tar.gz
  step "$vm" container-collector <<'CONTAINER'
set -eu
image=$(docker load -qi /root/collector-image.tar.gz | sed -n 's/^Loaded image ID: //p')
rm /root/collector-image.tar.gz
[ -n "$image" ] || { echo "The collector image did not load by ID"; exit 1; }
runuser -u install-owner -- sudo /opt/infrensic/current/install server --project orchard --otlp-listen 172.17.0.1:4318 --otlp-name 172.17.0.1
staged=$(mktemp -d /etc/otelcol/mirror.XXXXXXXX)
install -m 0600 -o 10001 -g 10001 /etc/infrensic/credentials/ingest.token "$staged/ingest.token"
install -m 0644 /var/lib/infrensic/server/ca.pem "$staged/ca.pem"
install -m 0644 /tmp/infrensic/collector/mirror.yaml "$staged/mirror.yaml"
cat >"$staged/collector.yaml" <<'YAML'
receivers:
  otlp: {protocols: {http: {endpoint: 0.0.0.0:4318}}}
exporters:
  debug: {verbosity: basic}
service:
  extensions: [bearertokenauth/infrensic]
  pipelines:
    traces: {receivers: [otlp], exporters: [debug, otlphttp/infrensic]}
YAML
chmod 0644 "$staged/collector.yaml"
collector() {
  local name=$1 user=$2
  docker run -d --name "$name" --user "$user" \
    --mount type=bind,src="$staged"/ingest.token,dst=/infrensic/ingest.token,readonly \
    --mount type=bind,src="$staged"/ca.pem,dst=/infrensic/ca.pem,readonly \
    --mount type=bind,src="$staged"/collector.yaml,dst=/etc/otelcol/collector.yaml,readonly \
    --mount type=bind,src="$staged"/mirror.yaml,dst=/etc/otelcol/mirror.yaml,readonly \
    -e INFR_TOKEN_FILE=/infrensic/ingest.token -e INFR_CA_FILE=/infrensic/ca.pem \
    -e INFR_OTLP_ENDPOINT=https://172.17.0.1:4318 \
    "$image" --config=/etc/otelcol/collector.yaml --config=/etc/otelcol/mirror.yaml >/dev/null
  local end=$((SECONDS+30))
  until [ "$(docker inspect -f '{{.State.Running}}' "$name")" = true ] && docker logs "$name" 2>&1 | grep -q 'Everything is ready'; do
    [ "$SECONDS" -lt "$end" ] || { echo "Collector container $name did not become ready"; docker logs --tail 12 "$name" 2>&1 | cut -c1-200; exit 1; }
    sleep .25
  done
}
# Doctor names each finding; the check is one row with its words and status, and no other fault.
expect() {
  local label=$1 name=$2 words=$3 status=$4 rc=0 file="/root/install-container-$1.out"
  infr doctor --json --project orchard --collector-pid "$(docker inspect -f '{{.State.Pid}}' "$name")" >"$file" || rc=$?
  python3 -I - "$file" "$rc" "$words" "$status" "$label" <<'PY'
import json, sys
path, code, words, status, label = sys.argv[1:]
report = json.load(open(path))
rows = [r for r in report["checks"] if words in r["message"]]
faults = [r["message"] for r in report["checks"] if r["status"] == 1]
if len(rows) != 1 or rows[0]["status"] != int(status) or faults or code not in ("0", "5"):
    said = [(r["status"], r["message"][:110]) for r in report["checks"]]
    raise SystemExit(f"{label}: doctor exited {code}; wanted one row {words!r} with status {status} and no fault.\nchecks: {said}")
print(f"{label}: exit {code}, {rows[0]['message']}")
PY
}
collector otel-collector 10001:10001
expect container otel-collector 'Its mounted token is live for this project.' 0
# Readable by root, not by the collector: doctor must not vouch for it.
chown 0:0 "$staged/ingest.token"
expect unreadable otel-collector 'could not be read' 5
chown 10001:10001 "$staged/ingest.token"
expect readable-again otel-collector 'Its mounted token is live for this project.' 0
collector otel-collector-root 0:0
expect root otel-collector-root 'runs as root' 5
docker rm -f otel-collector-root >/dev/null
# The secret scan samples this container's /tmp while it runs; it leaves in the guide's inverse.
docker rm -f otel-collector >/dev/null
rm -- "$staged/collector.yaml" "$staged/mirror.yaml"
rm -- "$staged/ingest.token" "$staged/ca.pem" && rmdir -- "$staged"
docker image rm "$image" >/dev/null
runuser -u install-owner -- sudo /opt/infrensic/current/install server --project orchard --otlp-listen 127.0.0.1:4318 --otlp-name 127.0.0.1
systemctl restart otelcol-contrib
CONTAINER
}

# A cluster cannot run in this guest. The pod fragment is checked against the lab's k3s
# Deployment it is written for: names, mounts, modes and endpoint (manifest only).
pod_example() {
  python3 "$tree/packaging/tests/collector_gate.py" pod "$tree/lab/targets/app/manifests.yaml" "$tree/packaging/collector/pod.yaml" ||
    die 'The pod example does not merge with the lab k3s collector Deployment.'
}

# What an unrelated UID, the database image UIDs and the collector UID can read, and what
# reaches a process environment or a temporary file, sampled through doctor, a restart of
# every Infrensic service and a database failure. The scanner comes from this tree on stdin.
containment() {
  local scanner="$tree/packaging/tests/collector_gate.py"
  vm_ssh "$vm" "python3 -I - scan sh -c 'infr doctor --project orchard >/dev/null; [ \$? != 1 ]'" <"$scanner" ||
    die 'A credential was exposed while doctor ran.'
  vm_ssh "$vm" python3 -I - scan systemctl restart infrensic-postgres infrensic-clickhouse infrensic-server infrensic-agent <"$scanner" ||
    die 'A credential was exposed while the services started.'
  vm_ssh "$vm" "python3 -I - scan sh -c 'systemctl stop infrensic-clickhouse; infr doctor --project orchard >/dev/null; rc=\$?; systemctl start infrensic-clickhouse; [ \$rc = 1 ]'" <"$scanner" ||
    die 'A credential was exposed while ClickHouse was down, or doctor did not report it.'
}

second_host() {
  local other=install-i2-agent dest=10.77.0.71:7443
  step "$vm" open-gateway <<'OPEN'
cd /tmp/infrensic || exit
runuser -u install-owner -- sudo ./install server --project orchard --gateway-listen 10.77.0.71:7443 --gateway-name 10.77.0.71
./install join --to /run/infrensic/remote.join
./install join --to /run/infrensic/expired.join --minutes 0
OPEN
  [ ! -e "$STATE/vms/$other" ] || die "A guest named $other already exists. Check it before running the gate."
  peer=$other
  "$VM_DIR/up.sh" "$peer" noble 72 --cpus 2 --mem-mb 1536 --disk-gb 12
  "$VM_DIR/push.sh" "$peer" "$bundle" /tmp/infrensic.tar.gz
  step "$peer" prepare-agent <<'PREPARE'
set -eu
cd /tmp
tar xzf infrensic.tar.gz
infrensic/install verify
install -d -m 700 /run/infrensic
apt-get update -qq >/dev/null
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq auditd >/root/packages.out 2>&1
systemctl enable --now auditd
auditctl -b 16384
auditctl -a always,exit -F arch=b64 -S execve,execveat -k infr_install
# The other TLS server gives its own CA. Count any ticket it receives.
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=other -keyout /root/other-key.pem -out /root/ca.pem 2>/dev/null
cat >/root/other.py <<'PY'
import http.server, ssl
from pathlib import Path
class CA(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(Path("/root/ca.pem").read_bytes())
    def do_POST(self):
        Path("/root/ticket-was-sent").touch()
        self.send_error(403)
server=http.server.HTTPServer(("127.0.0.1",17444),CA)
tls=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain("/root/ca.pem","/root/other-key.pem")
server.socket=tls.wrap_socket(server.socket,server_side=True)
server.serve_forever()
PY
systemd-run --quiet --unit=other-authority /usr/bin/python3 -I /root/other.py
PREPARE
  for ticket in remote expired; do
    guest "cat /run/infrensic/$ticket.join" | vm_ssh "$peer" "umask 077; cat > /run/infrensic/$ticket.join"
  done
  step "$peer" enrol-agent <<'ENROL'
cd /tmp/infrensic || exit
dest=https://10.77.0.71:7443
refuse() {
  local name=$1 expect=$2 rc=0
  shift 2
  ./install agent "$@" >"/root/install-$name.out" 2>&1 || rc=$?
  if [ "$rc" != 1 ] || ! grep -Fq "$expect" "/root/install-$name.out"; then
    echo "$name exited $rc; wanted 1 and '$expect'. Observed:"
    tail -4 "/root/install-$name.out"; echo "bytes: $(wc -c <"/root/install-$name.out")"; find /run/infrensic /etc/infrensic -maxdepth 1 -ls 2>&1 | head -20; journalctl -b --no-pager -n 15 | cut -c1-200; exit 1
  fi
}
end=$((SECONDS+20))
until curl --silent --fail --cacert /root/ca.pem --resolve other:17444:127.0.0.1 --noproxy '*' https://other:17444/v1/ca >/dev/null; do
  [ "$SECONDS" -lt "$end" ] || { echo 'Second authority did not serve its CA'; exit 1; }; sleep .25
done
refuse other-ca 'The token was not sent' --server https://127.0.0.1:17444 --join-file /run/infrensic/remote.join
[ ! -e /root/ticket-was-sent ] || { echo 'Other authority received a POST before its fingerprint matched'; exit 1; }
refuse expired 'past its time' --server "$dest" --join-file /run/infrensic/expired.join
cp /run/infrensic/{remote,spent}.join
./install agent --server "$dest" --join-file /run/infrensic/remote.join
[ ! -e /run/infrensic/remote.join ] || { echo 'Consumed join file still exists'; exit 1; }
refuse spent 'is spent' --server "$dest" --join-file /run/infrensic/spent.join
python3 -I - <<'PY'
import subprocess
from pathlib import Path
unit="infrensic-agent"
pid=subprocess.check_output(["systemctl","show","-p","MainPID","--value",unit],text=True).strip()
group=Path("/sys/fs/cgroup") / Path(f"/proc/{pid}/cgroup").read_text().split("0::")[1].strip().lstrip("/")
mem=(group/"memory.max").read_text().strip()
cpu=(group/"cpu.max").read_text().split()
enabled=subprocess.check_output(["systemctl","is-enabled",unit],text=True).strip()
if mem!=str(256<<20) or cpu[0]=="max" or int(cpu[0])*4!=int(cpu[1]) or enabled!="enabled":
    raise SystemExit(f"Agent PID {pid} memory.max={mem}, cpu.max={cpu}, enabled={enabled}.")
PY
ENROL
  local id
  id=$(vm_ssh "$peer" cat /var/lib/infrensic/agent/identity/producer-id)
  [[ $id =~ ^[a-f0-9]{32}$ ]] || die 'Second host did not report a 32-digit producer ID.'
  guest python3 -I - "$id" "$dest" <<'MAP'
from pathlib import Path
import http.client,json,sys,time
ident,addr=sys.argv[1:]
if ident==Path("/var/lib/infrensic/agent/identity/producer-id").read_text().strip():
    sys.exit(f"Both guests have producer {ident}.")
auth={"Authorization":"Bearer "+Path("/var/lib/infrensic/server/api-token").read_text().strip()}
end=time.monotonic()+120
names=set()
while time.monotonic()<end:
    con=http.client.HTTPConnection("127.0.0.1",7480,timeout=4)
    con.request("GET","/v1/graph",headers=auth)
    r=con.getresponse()
    if r.status==200:
        names={w["key"]["name"] for w in json.load(r)["graph"]["workloads"] if w["key"]["authority"]=="host:"+ident}
    con.close()
    if "infrensic-agent.service" in names and len(names)>1:
        print(f"PASS {ident} through {addr}, {len(names)} services including infrensic-agent.service")
        break
    time.sleep(.25)
else:
    sys.exit(f"Producer {ident} had workloads {sorted(names)}; wanted the second agent's own services.")
MAP
  secrets "$peer"
}

predecessor() {
  local pin=$1 src=$work/previous
  git clone --quiet --shared --no-checkout "$tree" "$src"
  git -C "$src" checkout --quiet --detach "$pin"
  # A real directory keeps both git status and the build ID clean in the packaged predecessor.
  git clone -q --shared "$tree/third_party/obi" "$src/third_party/obi"
  local obi
  obi=$(awk '$1=="obi"{print $3}' "$src/third_party/PINS")
  git -C "$src/third_party/obi" checkout -q --detach "$obi"
  if [[ $pin != "$packaging_release" ]]; then
    git -C "$tree" archive "$packaging_release" packaging | tar -C "$src" -xf -
    python3 "$tree/packaging/tests/predecessor.py" "$src"
  fi
  # A commit from before ClickHouse's fixed memory ceiling carries a settings file the install's own
  # readiness check refuses. The settings are the machine's, not the data's: give it today's.
  grep -q memory_worker_dynamic_hard_limit "$src/lab/server/clickhouse-lab.xml" || cp "$tree/lab/server/clickhouse-lab.xml" "$src/lab/server/clickhouse-lab.xml"
  # A predecessor's own release script stops on pnpm's status 1 for a declined build script: install
  # its page's packages first, so it finds them whole.
  (cd "$src/ui" && { pnpm install --frozen-lockfile >/dev/null 2>&1 || cmp -s pnpm-lock.yaml node_modules/.pnpm/lock.yaml; })
  # A target directory of its own: built into the shared one, a predecessor leaves its binaries where
  # the release under test takes its own from, and cargo calls them fresh.
  (cd "$src" && INFR_FIXTURE_ENROL="$work/infrensic/bin/infr-agent" \
    CARGO_HOME="${CARGO_HOME:-${main%/.git}/target/cargo-home}" \
    CARGO_TARGET_DIR="${main%/.git}/target/predecessor" packaging/release.sh)
  "$VM_DIR/push.sh" "$vm" "$src/dist/infrensic-linux-x86_64.tar.gz" /root/previous.tar.gz
  step "$vm" predecessor-install <<'OLD'
set -eu
install -d -m755 /tmp/predecessor
tar -C /tmp/predecessor -xzf /root/previous.tar.gz
cd /tmp/predecessor/infrensic
runuser -u install-owner -- sudo ./install server --project orchard
test "$(cat BUILD)" = "$(cat /opt/infrensic/current/BUILD)" || { echo "Wrong predecessor selected"; exit 1; }
OLD
}

save_questions() {
  orchard
  "$VM_DIR/push.sh" "$vm" "$tree/packaging/tests/held.py" /root/held.py
  step "$vm" hold-questions <<'HOLD'
set -eu
systemctl stop otelcol-contrib
python3 -I /root/held.py save
HOLD
}

upgrade_gate() {
  predecessor "$INSTALL_PREDECESSOR"
  save_questions
  if [[ $INSTALL_PREDECESSOR == "$conversion_release" ]]; then
    step "$vm" interrupted-conversion <<'INTERRUPT'
set -eu
# Hold the gateway's start job, then the actual PostgreSQL migration transaction.
# The installer refuses a unit it did not write to change its gateway, so the hold is a unit of
# the gate's own: systemd orders the gateway's start job behind its still running start job.
unit=infrensic-server.service
mkfifo -m 600 /root/gate-start
systemd-run --quiet --no-block --unit=gate-hold --service-type=oneshot --property=Before=$unit \
  /bin/sh -c 'read line </root/gate-start'
upgrade() { /tmp/infrensic/install upgrade --backup-to /root/old-state; }
systemd-run --quiet --unit=gate-upgrade /tmp/infrensic/install upgrade --backup-to /root/old-state
end=$((SECONDS+400))
until systemctl list-jobs --no-legend | grep -Eq "$unit +start +waiting"; do
  if ((SECONDS >= end)) || ! systemctl is-active --quiet gate-upgrade; then journalctl -u gate-upgrade -n 15 --no-pager -o cat; exit 1; fi
done
if [[ ! -f /root/old-state/complete || $(systemctl show -p MainPID --value "$unit") != 0 ]]; then echo "Expected a sealed backup and no new gateway PID"; exit 1; fi
systemctl kill -s KILL gate-upgrade
pg() { docker exec -u postgres infrensic-postgres psql -XqAt -v ON_ERROR_STOP=1 -d infrensic -c "$1"; }
# Hold the actual legacy receipt table while the new gateway executes its conversion.
mkfifo /root/pg-hold
exec 8<>/root/pg-hold
docker exec -i -u postgres infrensic-postgres psql -XqAt -v ON_ERROR_STOP=1 -d infrensic </root/pg-hold >/root/lock-held &
locker=$!
echo "BEGIN; LOCK TABLE app_receipt IN ACCESS EXCLUSIVE MODE; SELECT 'held';" >&8
until grep -qx held /root/lock-held; do
  if ((SECONDS >= end)) || ! kill -0 "$locker"; then echo 'Postgres did not lock the legacy receipts'; exit 1; fi
done
# This start job is owned by systemd and survived the installer. Resume while
# ExecStartPre still holds it, then observe the new writer waiting in pg_locks.
systemd-run --quiet --unit=gate-resume /tmp/infrensic/install upgrade --backup-to /root/old-state
echo open >/root/gate-start
until [ "$(pg "SELECT count(DISTINCT pid) FROM pg_locks WHERE relation='app_receipt'::regclass AND NOT granted")" = 1 ]; do
  [ "$SECONDS" -lt "$end" ] || { echo 'Conversion did not reach the locked receipt table'; journalctl -u "$unit" -n 8 --no-pager -o cat; exit 1; }
done
until journalctl -u gate-resume --no-pager -o cat | grep -q '^infr-server: storage upgrade: preparing the journal'; do
  if ((SECONDS >= end)) || ! systemctl is-active --quiet gate-resume; then echo 'Resumed installer did not report the blocked gateway conversion'; journalctl -u gate-resume -n 12 -o cat; exit 1; fi
done
# Now the writer itself dies inside the journal conversion, as on a crash: its waiting statement
# goes with it, and systemd's own restart is cancelled, so only the next installer starts it again.
writer() { systemctl show -p MainPID --value "$unit"; }
crash() {
  systemctl kill -s KILL --kill-whom=main "$unit"
  systemctl stop "$unit"
  until ! systemctl is-active --quiet "$1"; do
    ((SECONDS < end)) || { echo "The installer $1 went on after its gateway was killed"; exit 1; }
  done
  if [ "$(systemctl show -p Result --value "$1")" = success ]; then echo "The installer $1 reported success after its gateway was killed"; exit 1; fi
  journalctl -u "$1" --no-pager -o cat | grep -q 'exited' || { echo "The installer $1 did not say its gateway exited"; journalctl -u "$1" -n 8 --no-pager -o cat; exit 1; }
  test -e /opt/infrensic/maintenance || { echo "Writes were reopened after the gateway died in $1"; exit 1; }
}
marker() { pg "SELECT coalesce(obj_description(p.oid,'pg_proc'),'unmarked function '||p.pronargs) FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace WHERE n.nspname=current_schema() AND p.proname='infr_claim_receipt'"; }
before=$(marker)
[ "$(writer)" != 0 ] || { echo 'No gateway was converting the journal'; exit 1; }
crash gate-resume
pg "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE relation='app_receipt'::regclass AND NOT granted" >/dev/null
rm /root/gate-start
echo '\q' >&8
wait "$locker"
after=$(marker)
[ "$after" = "$before" ] || { echo "The killed writer's journal conversion changed the PostgreSQL marker from '$before' to '$after'"; exit 1; }
echo "PASS the gateway killed in the journal conversion left PostgreSQL at '$after' behind the write fence"
# The second boundary: PostgreSQL converted, ClickHouse not. Merges stopped hold the writer at its
# first backfill, a mutation that cannot run, and it is killed there.
chq() { python3 -IB - "$1" <<'PY'
import sys
sys.path.insert(0, "/tmp/infrensic")
import doctor
key = (doctor.ETC/"credentials/clickhouse").read_text().strip()
status, body = doctor.http_read(19124, "POST", "/", {"X-ClickHouse-Key": key}, sys.argv[1],
                                database=doctor.database_container("clickhouse"))
if status != 200:
    sys.exit(f"ClickHouse refused {sys.argv[1]!r} with HTTP {status}")
print(body.decode().strip())
PY
}
chq "SYSTEM STOP MERGES"
end=$((SECONDS+400))
systemd-run --quiet --unit=gate-third /tmp/infrensic/install upgrade --backup-to /root/old-state
until [ "$(chq "SELECT count() FROM system.mutations WHERE database=currentDatabase() AND NOT is_done")" -gt 0 ] && \
      journalctl -u "$unit" --no-pager -o cat -n 50 | grep -q 'storage upgrade: preparing tables'; do
  if ((SECONDS >= end)) || ! systemctl is-active --quiet gate-third; then echo 'The gateway did not reach the held ClickHouse backfill'; journalctl -u gate-third -n 12 --no-pager -o cat; exit 1; fi
done
[ "$(marker)" = 'infrensic receipt layout 4' ] || { echo "PostgreSQL has '$(marker)' with ClickHouse unconverted; wanted layout 4"; exit 1; }
crash gate-third
chq "SYSTEM START MERGES"
schema=$(chq "SELECT comment FROM system.tables WHERE database=currentDatabase() AND name='infrensic_records'")
[ "$schema" != 'infrensic store schema 6' ] || { echo 'The killed writer marked ClickHouse converted'; exit 1; }
echo "PASS the gateway killed in the ClickHouse backfill left '$schema' behind the write fence"
upgrade
INTERRUPT
  else
    step "$vm" binary-upgrade <<'UPGRADE'
/tmp/infrensic/install upgrade --backup-to /root/old-state
UPGRADE
  fi
  step "$vm" verify-upgrade <<'CHECK'
set -eu
test "$(cat /tmp/infrensic/BUILD)" = "$(cat /opt/infrensic/current/BUILD)" || { echo 'Candidate build not selected'; exit 1; }
python3 -I /root/held.py check
infr doctor
systemctl restart infrensic-server
python3 -IB - <<'PY'
import json,sys,subprocess
from pathlib import Path
sys.path.insert(0,"/tmp/infrensic")
import lifecycle as l
s=l.state_at(l.s.INVENTORY)
l.progress(s,l.s.CURRENT.resolve())
unit=l.unit(l.GATEWAY,"InvocationID")
log=subprocess.check_output(["journalctl","-b","--no-pager","-o","cat","_SYSTEMD_INVOCATION_ID="+unit],text=True)
if "infr-server: storage upgrade:" in log:
    sys.exit("A second start ran conversion again on the current markers.")
print("PASS current markers skipped conversion in invocation",unit)
PY
CHECK
  secrets
  echo "PASS upgrade from $INSTALL_PREDECESSOR"
}

restore_gate() {
  predecessor "$conversion_release"
  save_questions
  step "$vm" cold-backup <<'BACKUP'
set -euo pipefail
/tmp/infrensic/install upgrade --backup-to /root/legacy | tee /root/legacy.out
/tmp/infrensic/install backup --to /root/cold | tee /root/cold.out
# A second independently sealed backup supplies the wrong archive for the mixed-pair test.
/tmp/infrensic/install backup --to /root/other-cold | tee /root/other-cold.out
# The owner keeps each printed seal apart from its backup. Restore takes nothing else as proof.
for name in legacy cold other-cold; do
  sed -n 's/^Keep this backup SHA-256 separately: //p' "/root/$name.out" >"/root/$name.sha256"
  [ "$(wc -c <"/root/$name.sha256")" = 65 ] || { echo "The $name backup printed no seal to keep"; exit 1; }
done
for unit in infrensic-clickhouse infrensic-postgres infrensic-server infrensic-agent; do
  systemctl is-active --quiet "$unit" || { echo "$unit is $(systemctl is-active "$unit") after the backups"; exit 1; }
done
BACKUP
  "$VM_DIR/push.sh" "$vm" "$tree/packaging/tests/reseal.py" /root/reseal.py
  step "$vm" failed-restore-keeps-live <<'LIVE'
set -eu
build=$(readlink /opt/infrensic/current)
# Sealed, with every owner, mode and setting the installer's own: only PostgreSQL finds it damaged.
forged=$(python3 -IB /root/reseal.py /root/cold /root/broken-pg pg-control)
if /tmp/infrensic/install restore /root/broken-pg --expect-sha256 "$forged" >/root/install-broken-pg.out 2>&1; then
  echo 'A backup whose PostgreSQL cannot start was restored'; exit 1
fi
[ "$(readlink /opt/infrensic/current)" = "$build" ] || { echo "The failed restore left $(readlink /opt/infrensic/current) selected"; exit 1; }
for path in /opt/infrensic/operation.json /opt/infrensic/maintenance /etc/systemd/system/infrensic-server.service.d; do
  [ ! -e "$path" ] || { echo "The failed restore left $path"; exit 1; }
done
if compgen -G '/var/lib/.infrensic-*' >/dev/null || compgen -G '/etc/.infrensic-*' >/dev/null; then echo 'The failed restore left its staging'; exit 1; fi
for unit in infrensic-clickhouse infrensic-postgres infrensic-server infrensic-agent; do
  systemctl is-active --quiet "$unit" || { echo "$unit is $(systemctl is-active "$unit") after the failed restore"; exit 1; }
  systemctl is-enabled --quiet "$unit" || { echo "$unit is $(systemctl is-enabled "$unit") after the failed restore"; exit 1; }
done
python3 -IB - <<'PY'
import sys
sys.path.insert(0, "/tmp/infrensic")
import lifecycle as l
l.progress(l.state_at(l.s.INVENTORY), l.s.CURRENT.resolve())
PY
infr doctor
runuser -u install-owner -- infr projects | grep -q orchard
echo 'PASS a restore that failed over the live installation left it selected, running and answering'
LIVE
  step "$vm" go-back-refused <<'BACK'
set -eu
# The predecessor cannot hold its write paths closed while a restore checks it. The upgrade says
# so and prints no command to go back, and a restore of its backup is refused with nothing changed.
grep -qx 'The predecessor has no write pause. Returning to it requires an offline host snapshot.' /root/legacy.out || { echo 'The upgrade did not say that the predecessor has no write pause'; exit 1; }
if grep -q '^To return to the whole backup' /root/legacy.out; then echo 'The upgrade printed a command to go back to a release without the write pause'; exit 1; fi
build=$(readlink /opt/infrensic/current)
pids=$(for unit in infrensic-clickhouse infrensic-postgres infrensic-server infrensic-agent; do systemctl show -p MainPID --value "$unit"; done)
if /tmp/infrensic/install restore /root/legacy --expect-sha256 "$(cat /root/legacy/complete)" --replace-installation >/root/install-back.out 2>&1; then echo 'A restore to a release without the write pause was accepted'; exit 1; fi
grep -q 'cannot pause telemetry, agent records and dashboard edits' /root/install-back.out || { echo 'The restore was refused, but not for the missing write pause:'; cat /root/install-back.out; exit 1; }
[ "$(readlink /opt/infrensic/current)" = "$build" ] || { echo "The refused restore left $(readlink /opt/infrensic/current) selected"; exit 1; }
for path in /opt/infrensic/operation.json /opt/infrensic/maintenance /etc/systemd/system/infrensic-server.service.d; do
  [ ! -e "$path" ] || { echo "The refused restore left $path"; exit 1; }
done
if compgen -G '/var/lib/.infrensic-*' >/dev/null || compgen -G '/etc/.infrensic-*' >/dev/null; then echo 'The refused restore left its staging'; exit 1; fi
now=$(for unit in infrensic-clickhouse infrensic-postgres infrensic-server infrensic-agent; do systemctl show -p MainPID --value "$unit"; done)
[ "$now" = "$pids" ] || { echo 'The refused restore restarted a service'; exit 1; }
python3 -I /root/held.py check
echo 'PASS a restore to a release without the write pause was refused in words, with every service left running as it was'
BACK
  # The source guest goes away before its identity or stores are started elsewhere.
  guest tar -C /root -cf - cold cold.sha256 other-cold/files.tar held held.py reseal.py >"$work/recovery.tar"
  "$VM_DIR/down.sh" "$vm"
  ours=false
  local other=install-i3-restore
  [ ! -e "$STATE/vms/$other" ] || die "Guest $other already exists."
  peer=$other
  "$VM_DIR/up.sh" "$peer" noble 72 --cpus 4 --mem-mb 7168 --disk-gb 80
  "$VM_DIR/push.sh" "$peer" "$bundle" /tmp/infrensic.tar.gz
  prepare_guest "$peer"
  vm_ssh "$peer" tar -C /root -xf - <"$work/recovery.tar"
  step "$peer" reject-damaged <<'DAMAGE'
set -eu
cd /root
seal=$(cat cold.sha256)
refuse() {
  if /tmp/infrensic/install restore "$2" --expect-sha256 "$3" >/root/install-refused.out 2>&1; then echo "Damaged backup $2 accepted"; exit 1; fi
  grep -Ei "$1" /root/install-refused.out || { echo "Backup $2 was refused, but not for: $1"; cat /root/install-refused.out; exit 1; }
  for p in /etc/infrensic /var/lib/infrensic /opt/infrensic /usr/local/bin/infr; do [ ! -e "$p" ] || { echo "Refusal of $2 changed $p"; exit 1; }; done
  if compgen -G '/var/lib/.infrensic-*' >/dev/null; then echo "Refusal of $2 left staging under /var/lib"; exit 1; fi
  if getent passwd infrensic >/dev/null; then echo "Refusal of $2 left a service account"; exit 1; fi
}
cp -al cold damaged
rm damaged/complete
refuse incomplete /root/damaged "$seal"
cp cold/complete damaged/complete
refuse 'retained independently' /root/damaged "$(printf '%064d' 0)"
rm damaged/files.tar
head -c 2048 cold/files.tar >damaged/files.tar
refuse checksum /root/damaged "$seal"
cp other-cold/files.tar damaged/files.tar
refuse checksum /root/damaged "$seal"
# Consistently sealed copies, each with one unsafe owner, mode, link, setting or release.
for change in setuid key-owner key-mode link image newer; do
  case $change in
    setuid) words='mode at data/postgres/PG_VERSION' ;;
    key-owner) words='owner at data/server/ca-key.pem' ;;
    key-mode) words='mode at data/server/ca-key.pem' ;;
    link) words='leaves its data directory' ;;
    image) words='install.env differs' ;;
    newer) words='does not descend' ;;
  esac
  refuse "$words" "/root/forged-$change" "$(python3 -IB /root/reseal.py /root/cold "/root/forged-$change" "$change")"
done
DAMAGE
  step "$peer" restore-on-empty <<'RESTORE'
set -eu
/tmp/infrensic/install restore /root/cold --expect-sha256 "$(cat /root/cold.sha256)"
python3 -I /root/held.py check
infr doctor
RESTORE
  echo 'PASS cold restore on a second fresh guest'
}

uninstall_gate() {
  step "$vm" unrelated-workloads <<'OTHER'
set -eu
# Pre-existing images and objects belong to the gate. The unrelated container
# writes to its own volume and keeps the same PID and start instant throughout.
pg=$(awk '$1~/^postgres:/{sub(/:.*/,"",$1); print $1"@"$2}' /tmp/infrensic/images.lock)
docker pull "$pg" >/dev/null
# An unused image the installation also pins: it was here first, so purge must leave it.
ch=$(awk '$1~/^clickhouse\//{sub(/:.*/,"",$1); print $1"@"$2}' /tmp/infrensic/images.lock)
docker pull "$ch" >/dev/null
docker network create orchard-other
docker volume create orchard-volume
docker run -d --name orchard-other --network orchard-other -v orchard-volume:/orchard --entrypoint sh "$pg" -c 'echo orchard >/orchard/owner; exec tail -f /dev/null'
cat >/etc/systemd/system/orchard-other.service <<'UNIT'
[Service]
ExecStart=/usr/bin/python3 -m http.server 19464 --bind 127.0.0.1
UNIT
systemctl daemon-reload
systemctl start orchard-other
OTHER
  "$VM_DIR/push.sh" "$vm" "$tree/packaging/tests/host_state.py" /root/host_state.py
  step "$vm" before-install <<'BASE'
python3 -I /root/host_state.py save
BASE
  install_guest first
  check_guest first
  step "$vm" uninstall-keep <<'KEEP'
set -eu
python3 -IB - <<'PYHOLD'
import sys,json
from pathlib import Path
sys.path.insert(0,"/tmp/infrensic")
import doctor
login=Path("~install-owner/.config/infrensic/console.token").expanduser().read_text().strip()
headers={"Authorization":"Bearer "+login}
status,raw=doctor.http_read(7480,"GET","/v1/graph",headers)
k=json.loads(raw)["k"]
path=f"/v1/records?k={k}"
status,data=doctor.http_read(7480,"GET",path,headers)
if status!=200 or not data.strip(): sys.exit(f"Records at K {k} returned HTTP {status}, {len(data)} bytes.")
Path("/root/retained.records").write_bytes(data)
Path("/root/retained.path").write_text(path)
PYHOLD
/tmp/infrensic/install uninstall
if [[ ! -s /etc/infrensic/credentials/ingest.token || ! -s /var/lib/infrensic/postgres/PG_VERSION ]]; then echo "Data or credentials were removed"; exit 1; fi
for unit in infrensic-{agent,server,clickhouse,postgres}; do
  state=$(systemctl show -p LoadState --value "$unit")
  [ "$state" = not-found ] || { echo "$unit still has load state $state"; exit 1; }
done
if [ -e /sys/fs/cgroup/infrensic.slice ]; then echo "infrensic.slice still holds: $(ls /sys/fs/cgroup/infrensic.slice | grep -E '\.(service|scope)$' | tr '\n' ' ')"; exit 1; fi
for object in container/infrensic-clickhouse container/infrensic-postgres network/infrensic; do
  if found=$(docker "${object%/*}" inspect -f '{{.Id}}' "${object#*/}" 2>/dev/null); then echo "Docker $object $found was kept"; exit 1; fi
done
KEEP
  install_guest again
  step "$vm" verify-reinstall <<'REINSTALL'
set -eu
python3 -I - <<'PY'
import hashlib,json
from pathlib import Path
old=json.loads(Path("/root/install-snapshot").read_bytes())[0]
for path, fields in old.items():
    if path.startswith("/") and hashlib.sha256(Path(path).read_bytes()).hexdigest()!=fields[0]:
        raise SystemExit(f"Reinstall changed saved file {path}.")
PY
python3 -IB - <<'PYKEPT'
import sys
from pathlib import Path
sys.path.insert(0,"/tmp/infrensic")
import doctor
path=Path("/root/retained.path").read_text()
login=Path("~install-owner/.config/infrensic/console.token").expanduser().read_text().strip()
status,data=doctor.http_read(7480,"GET",path,{"Authorization":"Bearer "+login})
if status!=200 or data!=Path("/root/retained.records").read_bytes(): sys.exit(f"Retained answer to {path} changed, HTTP {status}.")
PYKEPT
runuser -u install-owner -- infr projects | grep orchard
infr doctor
echo wrong | /tmp/infrensic/install uninstall --purge > /root/install-wrong-name.out 2>&1 && { echo "Wrong name allowed purge"; exit 1; }
systemctl is-active infrensic-server
# Purged with the installed release, as an owner would after the bundle is gone.
echo orchard | /opt/infrensic/current/install uninstall --purge
python3 -I /root/host_state.py compare
REINSTALL
  echo 'PASS uninstall, reinstall and purge beside unrelated workloads'
}

case "$mode" in
  upgrade) upgrade_gate; exit 0 ;;
  restore) restore_gate; exit 0 ;;
  uninstall) uninstall_gate; exit 0 ;;
esac


install_guest first
if [ "$mode" = telemetry ]; then telemetry; exit 0; fi
check_guest first
if [[ $mode == podman ]]; then test "$(rootless_identity)" = "$sentinel"; fi
off_loopback
secrets
guest cat /root/install-first.out
install_guest second
check_guest second
secrets
echo 'PASS second install preserved credentials, project, sender, producer, service PIDs and container IDs'
old_boot=$(guest cat /proc/sys/kernel/random/boot_id)
guest systemctl reboot || true
deadline=$((SECONDS+180))
until boot=$(guest cat /proc/sys/kernel/random/boot_id 2>/dev/null) && [ "$boot" != "$old_boot" ]; do
  [ "$SECONDS" -lt "$deadline" ] || die "The guest did not return after reboot"
  sleep 1
done
check_guest boot
off_loopback
secrets
echo 'PASS install clean after reboot with fresh records'

if [[ $mode == podman ]]; then
  test "$(rootless_identity)" = "$sentinel"
  step "$vm" podman-purge <<'PURGE'
set -eu
label=$(python3 -c 'import json; print("org.infrensic.install="+json.load(open("/etc/infrensic/inventory.json"))["install_id"])')
# The unpacked bundle in /tmp does not outlive the reboot: purge with the installed release.
echo orchard | /opt/infrensic/current/install uninstall --purge
for list in 'ps -a' 'network ls' 'images -a' 'volume ls' 'pod ps'; do
  found=$(podman $list -q --filter "label=$label")
  test -z "$found"
done
test "$(systemctl show -p LoadState --value docker.service)" = not-found
PURGE
  test "$(rootless_identity)" = "$sentinel"
  echo 'PASS purge removed labelled Podman objects and preserved the rootless container'
fi
