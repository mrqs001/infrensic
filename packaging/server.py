"""Install the verified release on one Ubuntu server."""
import argparse
import fcntl
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import platform
import pwd
import re
import secrets
import shutil
import socket
import ssl
import stat
import subprocess
import sys
import tempfile
import time

ETC = Path("/etc/infrensic")
CREDS = ETC / "credentials"
DATA = Path("/var/lib/infrensic")
SERVER = DATA / "server"
AGENT = DATA / "agent"
RUN = Path("/run/infrensic")
OPT = Path("/opt/infrensic")
CURRENT = OPT / "current"
BIN = CURRENT / "bin"
CLI = Path("/usr/local/bin/infr")
UNITS = Path("/etc/systemd/system")
INVENTORY = ETC / "inventory.json"
STAGE = Path(__file__).parent
SERVICES = ("infrensic-clickhouse", "infrensic-postgres", "infrensic-server", "infrensic-agent")
LABEL = "org.infrensic.install"
SLICE_GROUP = Path("/sys/fs/cgroup/infrensic.slice")


def fail(words):
    sys.exit(words)


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def exists(path):
    return os.path.lexists(path)


def sync_dir(path):
    fd = os.open(path, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write(path, data, mode=0o600, uid=0, replace=False):
    """Publish a complete file. Existing credentials and configuration must agree."""
    if isinstance(data, str):
        data = data.encode()
    if exists(path) and not replace:
        if checked(path, mode, uid) != data:
            fail(f"{path} differs from the install settings. Check the existing installation.")
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as staged:
        try:
            staged.write(data)
            staged.flush()
            os.fchown(staged.fileno(), uid, -1)
            os.fchmod(staged.fileno(), mode)
            os.fsync(staged.fileno())
            if replace:
                os.replace(staged.name, path)
            else:
                os.link(staged.name, path)
        finally:
            Path(staged.name).unlink(missing_ok=True)
    sync_dir(path.parent)


def checked(path, mode=0o600, uid=0):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != uid or stat.S_IMODE(info.st_mode) != mode:
            fail(f"{path} must be a regular file owned by UID {uid} with mode {mode:04o}.")
        return file.read()


def directory(path, mode, uid=0, gid=0):
    if not exists(path):
        path.mkdir(mode=mode)
        path.chmod(mode)
        os.chown(path, uid, gid)
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or (info.st_uid, info.st_gid) != (uid, gid) or stat.S_IMODE(info.st_mode) != mode:
        fail(f"{path} must be a directory owned by UID {uid} with mode {mode:04o}.")


def secret(path, required):
    if not exists(path) and not required:
        write(path, secrets.token_hex(32))
    value = checked(path)
    if not re.fullmatch(b"[a-f0-9]{64}", value):
        fail(f"{path} does not contain its installed credential. Restore it from backup.")
    return value


def link(path, target):
    if not exists(path):
        path.symlink_to(target)
    if not path.is_symlink() or path.readlink() != target:
        fail(f"{path} already points elsewhere. Check the existing installation.")


def arguments():
    parser = argparse.ArgumentParser(prog="install server")
    parser.add_argument("--project", required=True)
    for role in ("gateway", "otlp"):
        parser.add_argument(f"--{role}-listen")
        parser.add_argument(f"--{role}-name")
    args = parser.parse_args()
    if not re.fullmatch("[a-z0-9][a-z0-9-]{0,62}", args.project):
        parser.error("use a project name of 1 to 63 lowercase letters, digits and hyphens, beginning with a letter or digit")
    return args


def listener(address, name, role):
    match = re.fullmatch(r"(?:\[([a-fA-F0-9:]+)\]|([0-9.]+)):([0-9]{1,5})", address)
    if not match:
        raise ValueError(f"--{role}-listen takes an IPv4 address and port, or [IPv6]:port")
    ip = ipaddress.ip_address(match[1] or match[2])
    port = int(match[3])
    if ip.is_unspecified or not 1 <= port <= 65535 or port in (7480, 15432, 19124) or 8000 <= port <= 8999:
        raise ValueError(f"Choose a specific interface address and a free {role} port outside 8000 to 8999 and the other Infrensic listeners.")
    if "%" in name:
        raise ValueError(f"--{role}-name takes the certificate name without an IPv6 zone identifier")
    try:
        ipaddress.ip_address(name)
    except ValueError:
        if len(name) > 253 or not all(re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", part) for part in name.split(".")):
            raise ValueError(f"--{role}-name must be a DNS name or IP address for the certificate")
    return str(ip), port


def preflight(fresh, otlp, gateway):
    distro = platform.freedesktop_os_release()
    if (distro.get("ID"), distro.get("VERSION_ID"), platform.machine()) != ("ubuntu", "24.04", "x86_64"):
        fail("Use the x86-64 Ubuntu 24.04 release on an x86-64 Ubuntu 24.04 host.")
    if not Path("/run/systemd/system").is_dir():
        fail("Boot the host with systemd as PID 1, then rerun the install.")
    controllers = Path("/sys/fs/cgroup/cgroup.controllers")
    if not controllers.exists() or not {"memory", "cpu"} <= set(controllers.read_text().split()):
        fail("Enable unified cgroup v2 with CPU and memory controllers, then reboot.")
    if not shutil.which("docker"):
        fail("Docker is missing. Run sudo apt-get update and sudo apt-get install docker.io, then rerun the install.")
    driver = subprocess.run(["docker", "info", "-f", "{{.CgroupDriver}} {{.CgroupVersion}}"], capture_output=True, text=True)
    if driver.returncode:
        fail("Start the local Docker engine with sudo systemctl enable --now docker.")
    if driver.stdout.strip() != "systemd 2":
        fail("Configure the local Docker daemon to use the systemd cgroup driver on cgroup v2.")
    if fresh:
        kib = int(re.search(r"^MemAvailable:\s+(\d+)", Path("/proc/meminfo").read_text(), re.M)[1])
        if kib < 5 * 1024**2:
            fail("Free at least 5 GiB of available memory for the four services before installing.")
        if shutil.disk_usage(DATA.parent).free < 64 * 1024**3:
            fail("Free at least 64 GiB on the filesystem for /var/lib/infrensic before installing.")
        for address in [("127.0.0.1", n) for n in (7480, 15432, 19124)] + [otlp, gateway]:
            probe_bind(address)


def probe_bind(address):
    host, port = address
    try:
        with socket.socket(socket.AF_INET6 if ":" in host else socket.AF_INET) as probe:
            probe.bind(address)
    except OSError as error:
        fail(f"Cannot bind {host}:{port}: {error.strerror}. Check the address and its listener with ss -ltn.")



def inspect(kind, name, fmt):
    result = subprocess.run(["docker", kind, "inspect", "-f", fmt, name], capture_output=True, text=True)
    if result.returncode == 0:
        return result.stdout.strip()
    if "no such" in result.stderr.lower() or "not found" in result.stderr.lower():
        return None
    fail(f"Cannot establish whether Docker {kind} {name} exists.")


def image_pins():
    pins = {}
    for line in (STAGE / "images.lock").read_text().splitlines():
        tag, digest = line.split()
        if not re.fullmatch("sha256:[0-9a-f]{64}", digest):
            fail("The release needs a pinned digest for each database.")
        repo = tag.split(":")[0]
        pins[repo] = repo + "@" + digest
    return pins


def data_directory(state, mode, gid=0):
    # Publish the directory with its identity. An interrupted install never adopts an empty namesake.
    if not exists(DATA):
        with tempfile.TemporaryDirectory(dir=DATA.parent) as tmp:
            seed = Path(tmp) / "data"
            directory(seed, mode, gid=gid)
            write(seed / ".infrensic-id", state["install_id"] + "\n")
            seed.rename(DATA)
            sync_dir(DATA.parent)
    directory(DATA, mode, gid=gid)


def installed_state():
    import inventory
    if not exists(INVENTORY):
        if exists(ETC) or exists(DATA):
            fail("Missing install inventory beside retained files. Restore its matching root-owned copy from backup.")
        return None
    if ETC.resolve() != ETC or DATA.resolve() != DATA:
        fail("The installation directory points elsewhere. Check its identity before continuing.")
    try:
        state = json.loads(checked(INVENTORY))
        inventory.validate(state)
        if type(state["complete"]) != bool or state.get("role", "server") not in ("server", "agent"):
            raise ValueError("unrecognised role or completion state")
    except (ValueError, KeyError, TypeError) as error:
        raise ValueError("Invalid install inventory. Recover the matching inventory from backup.") from error
    marker = DATA / ".infrensic-id"
    if exists(marker):
        ident = state.get("install_id", state.get("producer", ""))
        if not re.fullmatch("[0-9a-f]{32}", ident) or checked(marker) != (ident + "\n").encode():
            fail("The installation ID differs from the identity on disk. Recover the matching inventory.")
    elif state.get("identity_version") or not state["complete"]:
        if exists(DATA) or state["complete"]:
            fail("The retained data lacks its installation identity. Recover the matching data and inventory.")
    if state["complete"]:
        producer = AGENT / "identity/producer-id"
        if producer.parent.resolve() != producer.parent or not exists(producer) or (
                checked(producer).decode().strip() != state["producer"]):
            fail("The enrolled producer differs from the inventory. Recover the matching identity.")
        # Older server releases already recorded their installation ID independently in install.env.
        if state.get("role") != "agent" and (b"INSTALL_ID=" + state["install_id"].encode()
                not in checked(ETC / "install.env").splitlines()):
            fail("The configuration has a different installation ID. Recover the matching inventory.")
    return state


def maintenance_dropins(role, name, paths):
    import lifecycle
    if role not in ("backup", "upgrade", "restore") or not exists(lifecycle.OP):
        return False
    if json.loads(checked(lifecycle.OP)).get("command") != role or name not in [n+".service" for n in SERVICES]:
        return False
    folder = UNITS / (name+".d")
    if folder.resolve() != folder or folder.stat().st_uid != os.geteuid() or folder.stat().st_mode & 0o022:
        return False
    expected = {folder/"90-infrensic-maintenance.conf": f"[Unit]\nConditionPathExists=!{lifecycle.OP}\n"}
    return all(path in expected and checked(path, 0o644) == expected[path].encode()
               for path in map(Path, paths.split()))


def check_units(role, state, removal=None):
    import inventory
    if state:
        names = state["units"]
        selected = OPT / "releases" / inventory.build(state)
        if exists(CURRENT) and (not CURRENT.is_symlink() or CURRENT.readlink() != selected):
            fail("The selected release differs from the inventory. Check the unfinished operation.")
        installed = exists(CURRENT)
        releases = [selected] if installed else []
        inventory.files(state, releases)
        objects = inventory.docker_objects(state)
        if removal and removal != "units" and (objects or any(exists(UNITS/name) for name in names)):
            fail("A unit or Docker object appeared after its removal. Check its ownership before continuing.")
    else:
        names = ["infrensic.slice", *(n + ".service" for n in (SERVICES[3:] if role == "agent" else SERVICES))]
        installed, objects = False, []
    occupants = {"docker-" + ident + ".scope" for kind, ident in objects if kind == "container"}
    for name in names:
        path = UNITS / name
        present = exists(path)
        result = subprocess.run(["systemctl", "show", "-p", "LoadState,ActiveState,FragmentPath,DropInPaths,NeedDaemonReload",
                                 name], capture_output=True, text=True)
        props = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
        if result.returncode not in (0, 4) or not props.get("LoadState"):
            fail(f"Cannot establish the effective systemd unit for {name}.")
        drops = props.get("DropInPaths")
        fragment = props.get("FragmentPath")
        removed = (removal == "units" and not present and props.get("ActiveState") == "inactive"
                   and fragment == str(path))
        if (drops and not maintenance_dropins(role, name, drops)) or (props.get("NeedDaemonReload") != "no" and not removed):
            fail(f"Check the drop-ins or pending daemon reload for {name}: {props.get('DropInPaths') or 'unit changed'}.")
        if removed:
            continue
        if fragment and (not installed or not present or fragment != str(path)):
            fail(f"The unit {name} is supplied by {fragment}. Check it before continuing.")
        if present:
            if not installed or (not fragment and state["complete"]):
                fail(f"The effective fragment for {name} does not match {path}.")
            occupants.add(name)
        elif installed and state["complete"] and not removal:
            fail(f"The installed unit at {path} is missing. Recover its release fragment before continuing.")
        elif (props.get("ActiveState") != "inactive" or props["LoadState"] != "not-found") and name != "infrensic.slice":
            fail(f"The existing unit {name} has load state {props['LoadState']} and activity {props.get('ActiveState')}.")
    events = SLICE_GROUP / "cgroup.events"
    if events.exists() and "populated 1" in events.read_text().splitlines():
        if not installed or (SLICE_GROUP/"cgroup.procs").read_text().strip():
            fail("The existing infrensic.slice is populated. Move its occupants before installation.")
        for group in SLICE_GROUP.iterdir():
            if group.is_dir() and group.name not in occupants:
                fail(f"The existing infrensic.slice contains another cgroup {group.name}.")


BOOTSTRAP = "/run/secrets/bootstrap"


def without_bootstrap(name, args, initialised):
    """The image's entrypoint keeps the administrator's first password in the database
    process's environment. Only an empty data directory needs it: an initialised one is
    started without the password file and without its mount."""
    if name != SERVICES[1] or not initialised:
        return list(args)
    kept, skip = [], False
    for at, arg in enumerate(args):
        if skip:
            skip = False
        elif arg in ("--env", "--volume") and at + 1 < len(args) and BOOTSTRAP in args[at + 1]:
            skip = True
        else:
            kept.append(arg)
    return kept


def shed_bootstrap():
    """A database process that initialised its directory still carries the first password.
    Start it again, now initialised, so that nothing running holds it."""
    cid = checked(ETC / (SERVICES[1] + ".cid")).decode().strip() if exists(ETC / (SERVICES[1] + ".cid")) else SERVICES[1]
    env = inspect("container", cid, "{{json .Config.Env}}")
    if env is not None and BOOTSTRAP in env and (DATA / "postgres/PG_VERSION").is_file():
        run("systemctl", "restart", SERVICES[1])
        if BOOTSTRAP in (inspect("container", SERVICES[1], "{{json .Config.Env}}") or ""):
            fail("PostgreSQL still runs with its first password file. Check infrensic-postgres before continuing.")


def database_container(action, name, args):
    import inventory
    state = installed_state()
    if not state or name not in state.get("containers", []):
        fail(f"The inventory does not own database container {name}.")
    cidfile = ETC / (name + ".cid")
    if action == "stop-container" or exists(cidfile):
        cid = checked(cidfile).decode().strip()
        if not re.fullmatch("[0-9a-f]{64}", cid):
            fail(f"Invalid container ID in {cidfile}. Check the running database before stopping.")
        label = inspect("container", cid, '{{index .Config.Labels "' + LABEL + '"}}')
        if label is not None:
            if label != state["install_id"]:
                fail(f"Container {cid} does not have the installed database label.")
            if action != "stop-container":
                fail(f"The previously recorded container {cid} still exists. Check it before restarting.")
            run("docker", "stop", "--time", "60", cid)
        cidfile.unlink()
        sync_dir(ETC)
        if action == "stop-container":
            return
    args = without_bootstrap(name, args, (DATA / "postgres/PG_VERSION").is_file())
    objects = inventory.docker_objects(state)
    networks = [ident for kind, ident in objects if kind == "network"]
    if len(networks) != 1:
        fail("The installed Docker network is missing. Recover it before starting the database.")
    # Each systemd service has a single start job and its own private cidfile.
    os.execvp("docker", ["docker", "run", "--rm", "--cidfile", str(cidfile), "--name", name,
                        "--network", networks[0], "--label", LABEL + "=" + state["install_id"],
                        "--cgroup-parent", "infrensic.slice", *args])


def initial_inventory(settings, owner, images):
    login = Path(owner.pw_dir) / ".config/infrensic"
    paths = [ETC, DATA, OPT, RUN, CLI, login, *(UNITS / u.name for u in (STAGE / "units").iterdir())]
    for path in paths:
        if exists(path):
            fail(f"{path} already exists outside an install inventory. Move it aside before installing.")
    if subprocess.run(["getent", "passwd", "infrensic"], stdout=subprocess.DEVNULL).returncode == 0 or subprocess.run(["getent", "group", "infrensic"], stdout=subprocess.DEVNULL).returncode == 0:
        fail("The infrensic account or group already exists outside an install inventory.")
    for kind, name in [("network", "infrensic"), *(("container", n) for n in SERVICES[:2])]:
        if inspect(kind, name, "{{.Id}}") is not None:
            fail(f"Docker {kind} {name} already exists outside an install inventory.")
    state = dict(settings=settings, install_id=secrets.token_hex(16), identity_version=1, complete=False,
                 account="infrensic", group="infrensic", project=settings["project"], sender=settings["project"],
                 named_admin="console", network="infrensic", containers=list(SERVICES[:2]),
                 images=images, pulled_images=[i for i in images.values() if inspect("image", i, "{{.Id}}") is None],
                 owned_trees=list(map(str, [ETC, DATA, OPT, RUN])), paths=[str(CLI), "/run/infrensic-install.lock"],
                 owner_dir=str(login), owner_files=[str(login / filename) for filename in ("infr.toml", "console.token")],
                 release_manifest=str(CURRENT / "SHA256SUMS"), data_budget_bytes=64 * 1024**3,
                 created_config_dir=not exists(login.parent), units=sorted(u.name for u in (STAGE / "units").iterdir()),
                 enabled_units=[f"multi-user.target.wants/{name}.service" for name in SERVICES])
    # Publish the inventory together with its directory. From here on a retry knows what it owns.
    with tempfile.TemporaryDirectory(dir=ETC.parent) as tmp:
        seed = Path(tmp) / "infrensic"
        seed.mkdir(mode=0o700)
        write(seed / INVENTORY.name, json.dumps(state, indent=2) + "\n")
        seed.rename(ETC)
        sync_dir(ETC.parent)
    return state


def release_build():
    # release.sh builds only a clean commit and proves each binary carries it. A suffix marks a dirty tree.
    build = (STAGE / "BUILD").read_text().strip()
    if not re.fullmatch(r"[0-9a-f]{40}", build):
        fail("The release does not name one clean Git commit. Build it with packaging/release.sh from a clean checkout.")
    return build


def release(build, source=STAGE, select=True):
    directory(OPT, 0o755)
    releases = OPT / "releases"
    directory(releases, 0o755)
    dest = releases / build
    work = releases / (".install-" + build)
    if not exists(dest):
        # Under the install lock, the next attempt owns this build's unfinished copy.
        directory(work, 0o700)
        tree = work / "bundle"
        try:
            if tree.exists():
                shutil.rmtree(tree)
            shutil.copytree(source, tree)
            # The verified staging directory was private. Services can traverse the installed copy.
            for path in [tree, *(p for p in tree.rglob("*") if p.is_dir())]:
                path.chmod(0o755)
            for path in tree.rglob("*"):
                if path.is_file():
                    path.chmod(0o755 if path.parent.name == "bin" or path.name == "install" else 0o644)
            run("sync", "-f", tree)
            tree.rename(dest)
        finally:
            if tree.exists():
                shutil.rmtree(tree)
            work.rmdir()
        sync_dir(releases)
    elif exists(work):
        directory(work, 0o700)
        work.rmdir()
    if (dest / "SHA256SUMS").read_bytes() != (source / "SHA256SUMS").read_bytes():
        fail("There is already a different release with this build ID.")
    run(source / "install", "verify", dest)
    if select:
        link(CURRENT, dest)
        link(CLI, BIN / "infr")
    return dest


def account():
    try:
        service = pwd.getpwnam("infrensic")
    except KeyError:
        run("useradd", "--system", "--user-group", "--no-create-home", "--home-dir", SERVER,
            "--shell", "/usr/sbin/nologin", "infrensic")
        service = pwd.getpwnam("infrensic")
    if service.pw_uid == 0 or service.pw_dir != str(SERVER) or service.pw_shell != "/usr/sbin/nologin":
        fail("The infrensic service account differs from the install inventory.")
    return service


def as_user(user):
    return dict(user=user.pw_uid, group=user.pw_gid, extra_groups=[], cwd="/",
                env={"PATH": os.environ["PATH"], "HOME": user.pw_dir, "LC_ALL": "C"})


def first_login(service, owner):
    # Publish the registry and its secret together, before the service sees either.
    if not exists(SERVER):
        with tempfile.TemporaryDirectory(dir=DATA) as tmp:
            seed = Path(tmp) / "server"
            directory(seed, 0o700, service.pw_uid, service.pw_gid)
            Path(tmp).chmod(0o711)
            run(BIN / "infr-server", "api-token", "--data", seed, "--name", "console",
                "--scope", "admin", "--to", seed / "console.token", **as_user(service), stdout=subprocess.DEVNULL)
            seed.rename(SERVER)
            sync_dir(DATA)
    directory(SERVER, 0o700, service.pw_uid, service.pw_gid)
    staged = SERVER / "console.token"
    if exists(staged):
        token = checked(staged, uid=service.pw_uid)
        run("/usr/bin/python3", "-I", CURRENT / "owner.py", input=token, **as_user(owner))
        staged.unlink()
        sync_dir(SERVER)


def stores(state, images, changing):
    for image in images.values():
        if inspect("image", image, "{{.Id}}") is None:
            run("docker", "pull", image)
    label = state["install_id"]
    for kind, name in [("network", "infrensic"), *(("container", n) for n in SERVICES[:2])]:
        labels = ".Labels" if kind == "network" else ".Config.Labels"
        observed = inspect(kind, name, '{{index ' + labels + ' "' + LABEL + '"}}')
        if observed is not None and observed != label:
            fail(f"Docker {kind} {name} belongs to another installation.")
        if kind == "network" and observed is None:
            run("docker", "network", "create", "--driver", "bridge", "--label", LABEL + "=" + label, name)
    # Numeric owners of the locked images (clickhouse and postgres respectively).
    directory(DATA / "clickhouse", 0o700, 101, 101)
    directory(DATA / "postgres", 0o700, 70, 70)
    directory(CREDS, 0o700)
    for name in ("clickhouse", "postgres", "postgres-bootstrap"):
        secret(CREDS / name, state["complete"] or exists(ETC / "install.env"))
    ch_hash = hashlib.sha256(checked(CREDS / "clickhouse")).hexdigest()
    write(CREDS / "clickhouse-user.xml", f"""<clickhouse><users><default replace="1">
<password_sha256_hex>{ch_hash}</password_sha256_hex><networks><ip>::/0</ip></networks>
<profile>default</profile><quota>default</quota></default></users></clickhouse>
""", uid=101)
    write(ETC / "pg_hba.conf", "local all postgres peer\nhost infrensic infrensic all scram-sha-256\n", 0o644)
    write(ETC / "http.xml", "<clickhouse><http_port>19124</http_port></clickhouse>\n", 0o644)
    write_environment(state, images, changing)


def write_environment(state, images, changing):
    label = state["install_id"]
    settings = state["settings"]
    write(ETC / "install.env", f"CLICKHOUSE_IMAGE={images['clickhouse/clickhouse-server']}\n"
          f"POSTGRES_IMAGE={images['postgres']}\nINSTALL_ID={label}\n"
          f"OTLP_NAME={settings['otlp_name']}\nOTLP_LISTEN={settings['otlp_listen']}\n"
          f"GATEWAY_LISTEN={settings['gateway_listen']}\nGATEWAY_NAME={settings['gateway_name']}\n"
          f"GATEWAY_IP={settings['gateway_ip']}\nAGENT_SERVER=https://{settings['gateway_listen']}\n", replace=changing)


def enable(*names):
    for name in names:
        if subprocess.run(["systemctl", "is-enabled", "--quiet", name]).returncode != 0:
            run("systemctl", "enable", name)
    run("systemctl", "start", *names)


def postgres_role():
    # Use the local peer-authenticated administrator. The application owns only its database.
    psql = ["docker", "exec", "-i", "-u", "postgres", SERVICES[1], "psql", "-XqAt",
            "--set=ON_ERROR_STOP=1", "-d", "infrensic"]
    if subprocess.check_output(psql, input=b"SELECT 1 FROM pg_roles WHERE rolname='infrensic';").strip() == b"1":
        return
    password = checked(CREDS / "postgres")
    # psql's password prompt reads stdin in this non-TTY exec and sends a SCRAM verifier.
    run(*psql, input=b"BEGIN;\nCREATE ROLE infrensic LOGIN;\n\\password infrensic\n" + password +
        b"\n" + password + b"\nALTER DATABASE infrensic OWNER TO infrensic;\nCOMMIT;\n",
        stdout=subprocess.DEVNULL)


def api(method, path, token, body=None):
    import doctor
    connection = http.client.HTTPConnection("127.0.0.1", 7480, timeout=3)
    try:
        # Any local account can bind the port while the server restarts. The bearer
        # goes only to the server unit's own process, identified on this connection.
        connection.connect()
        connection.auto_open = False
        doctor.identify_peer(connection.sock)
        headers = {"Authorization": "Bearer " + token}
        if body is not None:
            headers.update({"Content-Type": "application/json", "If-None-Match": "*"})
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        response.read()
        return response.status
    finally:
        connection.close()


def ready(service):
    deadline = time.monotonic() + 150
    while time.monotonic() < deadline:
        try:
            token = checked(SERVER / "api-token", uid=service.pw_uid).decode().strip()
            if api("GET", "/v1/projects", token) == 200:
                return token
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.25)
    fail("The authenticated API did not become ready. Check journalctl -u infrensic-server.service.")


def verify_listeners(settings):
    # This copy of the authority came with the local agent's enrolment and is held by root.
    ca = json.loads(checked(AGENT / "identity/certificate.json"))["ca"]
    trust = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    trust.load_verify_locations(cadata=ca)
    for role in ("gateway", "otlp"):
        name = settings[role+"_name"]
        host, port = listener(settings[role+"_listen"], name, role)
        con = http.client.HTTPConnection(host, port, timeout=4)
        try:
            with socket.create_connection((host, port), timeout=4) as sock:
                con.sock = trust.wrap_socket(sock, server_hostname=name)
                if role == "gateway":
                    con.request("GET", "/v1/ca")
                    response = con.getresponse()
                    passed = response.status == 200 and response.read(65536).strip() == ca.encode().strip()
                else:
                    bearer = checked(CREDS / "ingest.token").decode().strip()
                    con.request("POST", "/v1/metrics", b"", {"Authorization": "Bearer " + bearer,
                                                           "Content-Type": "text/plain"})
                    response = con.getresponse()
                    passed = response.status == 415
                if not passed:
                    fail(f"The {role} listener at {host}:{port} failed its authenticated check (HTTP {response.status}).")
        finally:
            con.close()


def restart_listeners(service, settings):
    run("systemctl", "restart", SERVICES[2])
    ready(service)
    verify_listeners(settings)
    run("systemctl", "try-restart", SERVICES[3])


def rollback_listeners(state, service):
    write(ETC / "install.env", state["listener_rollback"], replace=True)
    run("systemctl", "reset-failed", SERVICES[2])
    restart_listeners(service, state["settings"])
    del state["listener_rollback"]
    write(INVENTORY, json.dumps(state, indent=2) + "\n", replace=True)


def change_listeners(state, settings, service):
    state["listener_rollback"] = checked(ETC / "install.env").decode()
    write(INVENTORY, json.dumps(state, indent=2) + "\n", replace=True)
    try:
        write_environment(dict(state, settings=settings), state["images"], changing=True)
        restart_listeners(service, settings)
    except (OSError, ValueError, http.client.HTTPException, subprocess.CalledProcessError, SystemExit):
        rollback_listeners(state, service)
        raise
    state.update(settings=settings)
    del state["listener_rollback"]
    write(INVENTORY, json.dumps(state, indent=2) + "\n", replace=True)


def database_env():
    return dict(os.environ, INFR_SERVER_UID=str(pwd.getpwnam("infrensic").pw_uid), INFR_POSTGRES_PASSWORD_FILE=str(CREDS / "postgres"),
               INFR_CLICKHOUSE_PASSWORD_FILE=str(CREDS / "clickhouse"), INFR_CLICKHOUSE_URL="http://127.0.0.1:19124")


def provision(project, token, gateway):
    env = database_env()
    identity = AGENT / "identity"
    ticket = RUN / "host.join"
    if not (identity / "certificate.json").exists():
        for attempt in range(2):
            if not exists(ticket):
                with tempfile.TemporaryDirectory(dir=RUN) as tmp:
                    staged = Path(tmp) / "ticket"
                    run(BIN / "infr-server", "token", "--data", SERVER, "--minutes", "10", "--to", staged, env=env)
                    os.link(staged, ticket)
                    sync_dir(RUN)
            result = subprocess.run([BIN / "infr-agent", "enrol", "--server", gateway,
                                     "--token-file", ticket, "--identity", identity], capture_output=True)
            if result.returncode == 0:
                break
            if attempt or b"the join token is not known, is spent, or is past its time" not in result.stderr:
                said = result.stderr.decode(errors="replace").strip().splitlines()
                # The agent's own words say which of the three it was; it never prints the ticket.
                fail("Host enrolment failed: " + (said[-1][:300] if said else "the agent said nothing") + ". Check the gateway, CA and agent identity before rerunning.")
            ticket.unlink()
    ticket.unlink(missing_ok=True)
    enable(SERVICES[3])
    path = "/v1/projects/" + project
    status = api("GET", path, token)
    if status == 404:
        doc = dict(schema="infrensic.project/1", name=project, title=project, landing="overview",
                   parts=[{"id": project, "source": {"service.name": project}}])
        status = api("PUT", path, token, json.dumps(doc))
    if status not in (200, 201):
        fail(f"The API refused project {project} (HTTP {status}).")
    ingest = CREDS / "ingest.token"
    secret(ingest, False)
    run(BIN / "infr-server", "ingest-token", "--project", project, "--name", project,
        "--token-file", ingest, env=env)


def main():
    args = arguments()
    project = args.project
    owner = pwd.getpwnam(os.environ["SUDO_USER"])
    build = release_build()
    if exists(ETC):
        directory(ETC, 0o700)
    fresh = not exists(INVENTORY)
    state = {} if fresh else json.loads(checked(INVENTORY))
    if state.get("role") == "agent":
        fail("This host has an agent-only installation. Run install server on the server host.")
    previous = state.get("settings", {})
    endpoints = {}
    for role, port in (("gateway", 7443), ("otlp", 4318)):
        addr = getattr(args, role + "_listen")
        name = getattr(args, role + "_name")
        if (addr is None) != (name is None):
            fail(f"Give both --{role}-listen and --{role}-name.")
        addr = addr or previous.get(role + "_listen", f"127.0.0.1:{port}")
        name = name or previous.get(role + "_name", "127.0.0.1")
        endpoints[role] = (addr, name, listener(addr, name, role))
    gateway, gateway_name, gw = endpoints["gateway"]
    listen, name, otlp = endpoints["otlp"]
    if gw[1] == otlp[1]:
        fail("Choose different ports for the agent gateway and the OTLP listener.")
    preflight(fresh, otlp, gw)
    settings = dict(build=build, owner=owner.pw_name, owner_uid=owner.pw_uid, home=owner.pw_dir,
                    otlp_listen=listen, otlp_name=name, project=project,
                    gateway_listen=gateway, gateway_name=gateway_name, gateway_ip=gw[0])
    images = image_pins()
    if fresh:
        state = initial_inventory(settings, owner, images)
    if any(state["settings"].get(k) != settings[k] for k in ("owner", "owner_uid", "home", "build", "project")):
        fail("The install inventory has a different release, owner, project or listener. Rerun with its original settings.")
    if state["complete"]:
        # Refuse a damaged data tree before starting anything that bootstraps an empty one.
        for path in [SERVER / n for n in ("ca-key.pem", "ca.pem", "api-token", "api-tokens")]:
            checked(path, 0o644 if path.name == "ca.pem" else 0o600, state["service_uid"])
        for filename in ("producer-id", "certificate.json", "key.pem"):
            checked(AGENT / "identity" / filename)
        if checked(AGENT / "identity/producer-id").decode().strip() != state["producer"]:
            fail("The local producer differs from the inventory. Restore its enrolled identity.")
        if not (DATA / "postgres/PG_VERSION").is_file() or not (DATA / "clickhouse/store").is_dir():
            fail("The installed database files are missing. Restore their data before starting.")
        secret(CREDS / "ingest.token", True)
    if state.get("changing_listeners"):
        fail("An older installer left an unfinished listener change. Recover the previous settings from backup.")
    if "listener_rollback" in state:
        rollback_listeners(state, account())
    changing = state["settings"] != settings
    if changing:
        if not state["complete"]:
            fail("Finish the initial installation with its original listeners before changing them.")
        for role, (_, _, address) in endpoints.items():
            previous_address = listener(previous[role+"_listen"], previous[role+"_name"], role)
            if address != previous_address:
                probe_bind(address)
    release(build)
    service = account()
    data_directory(state, 0o710, gid=service.pw_gid)
    directory(RUN, 0o700)
    directory(AGENT, 0o700)
    if not state["complete"]:
        first_login(service, owner)
    stores(state, images, changing=False)
    changed = False
    for unit in (CURRENT / "units").iterdir():
        dest = UNITS / unit.name
        changed |= not exists(dest)
        write(dest, unit.read_bytes(), 0o644)
    if changed or not state["complete"]:
        run("systemctl", "daemon-reload")
    enable(*SERVICES[:2])
    if not state["complete"]:
        postgres_role()
    shed_bootstrap()
    if changing:
        change_listeners(state, settings, service)
    else:
        enable(SERVICES[2])
        token = ready(service)
    if not state["complete"]:
        provision(project, token, "https://" + gateway)
        login_config = Path(state["owner_dir"]) / "infr.toml"
        state["owner_config_sha256"] = subprocess.check_output(["sha256sum", login_config], **as_user(owner)).decode().split()[0]
        state.update(complete=True, service_uid=service.pw_uid, database_uids={"clickhouse": 101, "postgres": 70},
                     producer=(AGENT / "identity/producer-id").read_text().strip())
        write(INVENTORY, json.dumps(state, indent=2) + "\n", replace=True)
    elif not changing:
        enable(SERVICES[3])
    run(CLI, "projects", **as_user(owner), stdout=subprocess.DEVNULL)
    page = subprocess.check_output([BIN / "infr-server", "ui-link", "--token-file",
                                    Path(owner.pw_dir) / ".config/infrensic/console.token"], text=True, **as_user(owner)).strip()
    collector_host = f"[{name}]" if ":" in name else name
    print(f"Project {project}\nPage and API  {page}\nAgent gateway  {agent.url(gateway_name, gw[1])} (listening on {gateway})\n"
          f"OTLP/HTTP  https://{collector_host}:{otlp[1]} (listening on {listen})\nClickHouse  127.0.0.1:19124\nPostgreSQL  127.0.0.1:15432\n"
          f"Login file  {owner.pw_dir}/.config/infrensic/console.token\nCLI config  {owner.pw_dir}/.config/infrensic/infr.toml\n"
          f"Collector token  {CREDS}/ingest.token\nCollector CA  {SERVER}/ca.pem\nInstall inventory  {INVENTORY}")

    examples = STAGE / "collector"
    print("\nAppend otlphttp/infrensic beside the app's exporters on metrics, logs and traces, "
          "and bearertokenauth/infrensic to service.extensions. Merge these definitions from collector/mirror.yaml:")
    print((examples / "mirror.yaml").read_text().rstrip())
    for filename, words in [
        ("systemd.conf", "Systemd on this host: install as the collector's infrensic.conf drop-in. Loopback works for the default listener."),
        ("container.yaml", "Standalone container: merge into the collector's Compose service. Choose the host gateway of its bridge."),
        ("pod.yaml", "Kubernetes: create the infr-token Secret from ingest.token and the infr-ca ConfigMap from ca.pem. "
                    "Merge into the pod template. Choose a node or pod-bridge address routed from that pod."),
    ]:
        print(f"\n{words} Example from collector/{filename}:")
        print((examples / filename).read_text().rstrip())
    print(f"\nThe current OTLP URL is https://{collector_host}:{otlp[1]}. Set INFR_OTLP_ENDPOINT to the URL reachable from that collector. "
          "For a container or pod, set --otlp-listen ADDR and --otlp-name NAME on the server first.\n"
          f"Check from its network with python3 collector/check.py https://{collector_host}:{otlp[1]} CA_FILE TOKEN_FILE\n"
          f"Undo the mirror by restoring the collector config, removing its added mounts or drop-in and restarting it. "
          f"The guide at {CURRENT}/install.md has the commands for each case.\n"
          f"After a request: sudo infr doctor --project {project}, then infr discover {project} and infr generate {project}.")


def dispatch(role):
    import agent
    import lifecycle
    import inventory
    pending = exists(inventory.removal_file())
    if pending and role != "uninstall":
        fail("A removal is unfinished. Rerun its original install uninstall command.")
    # A restore between its switch and its commit has its trees part way, and only its own journal
    # describes them: its retry goes to the recovery that reads that journal, before any check of
    # a steady installation. The recovery itself refuses another destination or seal.
    if role == "restore" and not pending and exists(lifecycle.OP):
        op = json.loads(checked(lifecycle.OP))
        if op.get("command") == "restore" and op.get("phase") not in ("stage", "committed", "finished"):
            return lifecycle.main(role)
    state = None if pending else installed_state()
    if role == "uninstall" and (pending or state is None):
        parser = argparse.ArgumentParser(prog="install uninstall")
        parser.add_argument("--purge", action="store_true")
        purge = parser.parse_args().purge
        if lifecycle.OP.exists():
            fail("Finish the pending lifecycle operation before uninstalling.")
        if pending:
            return inventory.uninstall(purge)
        check_units(role, None)
        if any(exists(path) for path in (OPT, CLI, RUN)):
            fail("Missing removal journal beside installation files. Recover the matching inventory.")
        print("No installed inventory or pending removal.")
        return
    if state and "listener_rollback" in state and role != "server":
        fail("Finish the interrupted listener change with the original install server command.")
    check_units(role, state)
    if role in ("server", "agent", "join"):
        if lifecycle.OP.exists():
            fail("A lifecycle operation is unfinished. Rerun its backup, upgrade or restore command.")
        {"server": main, "agent": agent.install, "join": agent.join}[role]()
    else:
        lifecycle.main(role)


def locked_dispatch(role):
    path = Path("/run/infrensic-install.lock")
    flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
    while True:
        try:
            fd = os.open(path, flags | os.O_CREAT | os.O_EXCL, 0o600)
            created = True
        except FileExistsError:
            try:
                fd = os.open(path, flags)
            except FileNotFoundError:
                continue
            created = False
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o600:
                fail(f"The installer lock {path} must be a root-owned regular file with mode 0600.")
            fcntl.flock(fd, fcntl.LOCK_EX)
            if not exists(path) or not os.path.samestat(info, path.lstat()):
                continue
            try:
                return dispatch(role)
            finally:
                if created and role in ("restore", "uninstall") and not exists(ETC) and not exists(OPT):
                    if exists(path) and os.path.samestat(info, path.lstat()):
                        path.unlink()
        finally:
            os.close(fd)


if __name__ == "__main__":
    sys.path.insert(0, str(STAGE))
    import agent
    import lifecycle
    try:
        role = sys.argv.pop(1)
        os.umask(0o077)
        if role in ("start-container", "stop-container"):
            database_container(role, sys.argv[1], sys.argv[2:])
            sys.exit(0)
        locked_dispatch(role)
    except subprocess.CalledProcessError as error:
        sys.exit(f"{Path(error.cmd[0]).name} failed (exit {error.returncode}). Correct the reported problem and rerun the same install command.")
    except (OSError, KeyError, ValueError, http.client.HTTPException) as error:
        # Never an empty line for a failure: name the error's kind where it has no words of its own.
        sys.exit(str(error) or f"The install stopped on {type(error).__name__} with no message, at {Path(error.__traceback__.tb_frame.f_code.co_filename).name} line {error.__traceback__.tb_lineno}; the deepest frame was {__import__('traceback').extract_tb(error.__traceback__)[-1].name} line {__import__('traceback').extract_tb(error.__traceback__)[-1].lineno}.")
