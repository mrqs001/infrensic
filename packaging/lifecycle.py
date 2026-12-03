"""One install lock, one cold recovery point, one selected gateway."""
import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import http.client
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import shlex
import shutil
import stat
import subprocess
import tarfile
import tempfile
import time

import doctor
import runtime
import inventory
import server as s
import snapshot

OP = s.OPT / "operation.json"
FENCE = s.OPT / "maintenance"
GATEWAY = s.SERVICES[2]
AGENT = s.SERVICES[3]
DATABASES = s.SERVICES[:2]
PG_MARKER = ("SELECT coalesce(obj_description(p.oid,'pg_proc'), 'unmarked function '||p.pronargs) "
             "FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace "
             "WHERE n.nspname=current_schema() AND p.proname='infr_claim_receipt';")
CH_MARKER = ("SELECT concat(toString(count()), ':', anyIf(comment,name='infrensic_records')) FROM system.tables WHERE database=currentDatabase() "
             "AND name IN ('infrensic_records','metric_samples','app_points','app_logs','app_spans')")


def record(path, value):
    s.write(path, json.dumps(value, indent=2) + "\n", replace=True)


def state_at(path):
    state = json.loads(s.checked(path))
    inventory.validate(state)
    if not state["complete"]:
        raise ValueError("Finish the interrupted install before operating on its data.")
    return state


def supported(pg, ch):
    if pg not in ["unmarked legacy receipts", "unmarked function 8", "infrensic receipt layout 2 with log time",
                  *(f"infrensic receipt layout {n}" for n in range(2, 5))]:
        raise ValueError("PostgreSQL has a newer or unrecognised receipt layout. Use its matching release.")
    if ch not in ["unmarked legacy records", "infrensic store schema 4 tenant marks",
                  "infrensic store schema 4 receipt timestamp and tenant marks",
                  *(f"infrensic store schema {n}" for n in range(2, 7))]:
        raise ValueError("ClickHouse has a newer or unrecognised store schema. Use its matching release.")


def markers():
    pg = doctor.sql(PG_MARKER)
    if not pg and doctor.sql("SELECT string_agg(column_name, ',' ORDER BY ordinal_position) "
                             "FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='app_receipt';"
                             ) == "tenant,sender,stream,digest,seq,rejected,why,at_ns":
        pg = "unmarked legacy receipts"
    count, ch = doctor.ch(CH_MARKER).split(":", 1)
    if int(count) != 5:
        raise ValueError(f"ClickHouse has {count} of the five installed tables. Restore a matched backup.")
    if not ch and doctor.ch("SELECT sorting_key FROM system.tables WHERE database=currentDatabase() "
                            "AND name='infrensic_records'") == "tenant, producer, epoch, seq, k":
        ch = "unmarked legacy records"
    supported(pg, ch)
    return dict(postgres=pg, clickhouse=ch)


def unit(unit, prop):
    return doctor.unit_value(unit, prop)


def live(state):
    return [n for n in services(state) if unit(n, "ActiveState") in ("active", "activating")]


def services(state):
    return [AGENT] if state.get("role") == "agent" else list(s.SERVICES)


def service_states(state):
    running, enabled = [], []
    for name in services(state):
        active, boot = unit(name, "ActiveState"), unit(name, "UnitFileState")
        if active not in ("active", "inactive", "failed") or boot not in ("enabled", "disabled"):
            raise ValueError(f"{name} has state {active!r}, enablement {boot!r}. Finish the service change first.")
        if active == "active":
            running.append(name)
        if boot == "enabled":
            enabled.append(name)
    return dict(running=running, enabled=enabled)


def resume_services(state, op):
    names = services(state)
    for name in names:
        action = "enable" if name in op["enabled"] else "disable"
        s.run("systemctl", action, name)
    # Starting the gateway may pull in a wanted database. Apply stopped states last.
    if op["running"]:
        s.run("systemctl", "start", *op["running"])
    for name in reversed(names):
        if name not in op["running"] and unit(name, "ActiveState") not in ("inactive", "failed"):
            stop(name)


def stop(*names, clean=True):
    s.run("systemctl", "stop", *names)
    for name in names:
        active = unit(name, "ActiveState")
        if name in DATABASES and clean:
            stopped = active == "inactive" and unit(name, "Result") == "success"
        else:
            # A failed start can leave a retained exit status after its writer has exited.
            stopped = active in ("inactive", "failed") and unit(name, "MainPID") == "0"
        if not stopped:
            raise ValueError(f"{name} did not stop cleanly. Check its journal before copying any data.")


def no_writer():
    if doctor.sql("SELECT pg_try_advisory_lock(4703102);") != "t":
        raise ValueError("The previous gateway still owns these databases. Stop that service and retry.")


@contextmanager
def writer_claim(state):
    # Keep the advisory lock from sampling K until the postmaster itself stops.
    # A probe on a short-lived connection would leave a gap for another writer.
    cid = doctor.database_container("postgres")["Id"]
    cmd = runtime.command(state, "exec", "-i", "-u", "postgres", cid, "psql", "-XqAt",
           "-v", "ON_ERROR_STOP=1", "-d", "infrensic")
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
        try:
            proc.stdin.write("SELECT pg_try_advisory_lock(4703102);\n")
            proc.stdin.flush()
            if proc.stdout.readline().strip() != "t":
                raise ValueError("The previous gateway still owns these databases. Stop that service and retry.")
            yield
        finally:
            proc.stdin.close()


def destination(path, state=None):
    path = path.absolute()
    if path == Path("/") or path.resolve() != path:
        raise ValueError("Give an absolute backup directory without symbolic links.")
    for parent in path.parents:
        info = parent.stat()
        if info.st_uid != 0 or info.st_mode & 0o022:
            raise ValueError(f"Use a backup destination beneath root-owned, non-writable parents. Check {parent}.")
    if s.exists(path):
        s.directory(path, 0o700)
    forbidden = [s.OPT, s.ETC, s.RUN, s.DATA]
    if state and "owner_dir" in state:
        forbidden.append(Path(state["owner_dir"]))
    if any(path.is_relative_to(p) or p.is_relative_to(path) for p in forbidden):
        raise ValueError("Choose a backup directory outside the installation and the owner's login.")
    return path


def size(*paths):
    # du counts a database part's hard links once, as the archive does.
    return sum(int(line.split(maxsplit=1)[0]) for line in subprocess.check_output(
        ["du", "-s", "-B1", "--apparent-size", "--", *paths], text=True).splitlines())


def space(path, need):
    free = shutil.disk_usage(path).free
    if free < need:
        raise ValueError(f"Too little space at {path}: {need:,} bytes required, {free:,} free.")


def verify_release(path):
    # Installed releases and separately supplied bundles must be under the administrator's control.
    if path.resolve() != path:
        raise ValueError(f"The release directory {path} points elsewhere.")
    members = set()
    for item in [path, *path.rglob("*")]:
        info = item.lstat()
        if info.st_uid != os.geteuid() or info.st_mode & 0o7022:
            raise ValueError(f"Check the release owner and permissions at {item}.")
        if stat.S_ISREG(info.st_mode):
            members.add(item.relative_to(path).as_posix())
        elif not stat.S_ISDIR(info.st_mode):
            raise ValueError(f"Unexpected release member at {item}.")
    members.remove("SHA256SUMS")
    for line in (path/"SHA256SUMS").read_text().splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  \./([A-Za-z0-9._/@+-]+)", line)
        if not match or match[2] not in members:
            raise ValueError("Unexpected or repeated release manifest entry.")
        members.remove(match[2])
        if snapshot.digest(path/match[2]) != match[1]:
            raise ValueError(f"Release checksum differs for {match[2]}.")
    if members:
        raise ValueError("The release contains files outside its manifest.")
    return path


def known_release(build):
    # A newer release can carry schema markers this installer recognises and still need what it does not know.
    own = (s.STAGE/"BUILD").read_text().strip()
    if inventory.build_id(build) != own and build.rstrip("+") not in (s.STAGE/"ancestors").read_text().splitlines():
        raise ValueError(f"The backup is of release {build}, which this installer does not descend from. "
                         "Restore it with the installer of that release or a newer one.")


def recovery_release(build, supplied):
    if (s.STAGE/"BUILD").read_text().strip() == build:
        source = s.STAGE
    else:
        source = supplied or s.OPT/"releases"/build
        if not source.is_dir():
            raise ValueError("Supply the independently verified predecessor with --release-dir.")
        if supplied:
            for parent in source.parents:
                if parent.stat().st_uid != 0 or parent.stat().st_mode & 0o022:
                    raise ValueError("Keep the separately verified release below root-controlled parents.")
    verify_release(source)
    if (source/"BUILD").read_text().strip() != build:
        raise ValueError("The independently supplied release has a different build.")
    return source


def selected(state):
    release = s.OPT / "releases" / inventory.build(state)
    if not s.CURRENT.is_symlink() or s.CURRENT.readlink() != release:
        raise ValueError("The selected release differs from the inventory. Finish the interrupted operation.")
    return verify_release(release)


def sources(state):
    trees = dict(config=s.ETC, data=s.DATA, release=selected(state))
    for file in state.get("owner_files", []):
        path = Path(file)
        if path.resolve() != path or stat.S_IMODE(path.stat().st_mode) != 0o600 or path.stat().st_uid != state["settings"]["owner_uid"]:
            raise ValueError(f"The owner login at {path} changed. Check its owner and mode.")
        trees[path.name] = path
    return trees


def identity(path):
    info = path.lstat()
    return [info.st_dev, info.st_ino]


def workdir(op, key, parent):
    path = parent/(".infrensic-"+key+"-"+op["id"])
    owned = op.setdefault("work", {})
    if key not in owned:
        if s.exists(path):
            raise ValueError(f"Staging path {path} is already occupied.")
        owned[key] = dict(path=str(path))
        record(OP, op)
    item = owned[key]
    if item["path"] != str(path):
        raise ValueError(f"The recorded staging path differs from {path}. Keep it for inspection.")
    if "identity" not in item and not s.exists(path):
        path.mkdir(mode=0o700)
        s.sync_dir(parent)
        item["identity"] = identity(path)
        record(OP, op)
    check_work(path, item)
    return path


def check_work(path, item):
    if "identity" not in item:
        raise ValueError(f"Staging stopped before the identity of {path} was recorded. "
                         f"Move {path} aside on the same disk, keep it for inspection and rerun the original command.")
    if path.is_symlink() or not path.is_dir() or identity(path) != item["identity"]:
        raise ValueError(f"Staging directory {path} changed. Kept it for inspection.")


def clean_work(op):
    for item in op.get("work", {}).values():
        path = Path(item["path"])
        if s.exists(path):
            check_work(path, item)
            inventory.no_mounts([path])
    for item in op.get("work", {}).values():
        path = Path(item["path"])
        if s.exists(path):
            shutil.rmtree(path)
            s.sync_dir(path.parent)


@contextmanager
def archive_reader(archive, meta):
    with tarfile.open(archive, "r:") as tar:
        def read(name):
            if meta["files"].get(name, {}).get("type") != "file":
                raise ValueError(f"The backup lacks the required file {name}.")
            if meta["files"][name]["size"] > 4 << 20:
                raise ValueError(f"Unexpected size for backup settings at {name}.")
            with tar.extractfile(name) as file:
                return file.read()
        yield read


def reserve(state, op, dest):
    if dest.exists() and any(dest.iterdir()):
        raise ValueError("Choose a new, empty backup directory.")
    trees = sources(state)
    filesystem = dest if dest.exists() else dest.parent
    space(filesystem, size(*trees.values()) + (64 << 20))
    if op["command"] == "upgrade":
        space(s.OPT, size(s.STAGE) + (64 << 20))
        # The store can temporarily hold old parts and their replacements.
        space(s.DATA, size(s.DATA) + size(s.STAGE) +
              (size(*trees.values()) if s.DATA.stat().st_dev == filesystem.stat().st_dev else 0) + (64 << 20))
    dest.mkdir(mode=0o700, exist_ok=True)
    s.sync_dir(dest.parent)
    op["destination"] = identity(dest)
    op["began"] = time.time()
    record(OP, op)


def inhibit(state, names, on):
    # A persistent start condition also applies to dependency starts and survives a reboot.
    for name in names:
        folder = s.UNITS/(name+".service.d")
        path = folder/"90-infrensic-maintenance.conf"
        body = f"[Unit]\nConditionPathExists=!{OP}\n"
        if on:
            if not folder.exists():
                folder.mkdir(mode=0o755)
            if folder.resolve() != folder or folder.stat().st_uid != os.geteuid() or folder.stat().st_mode & 0o022:
                raise ValueError(f"Check the owner of the systemd drop-in directory {folder}.")
            s.write(path, body, 0o644)
        elif s.exists(path):
            if s.checked(path, 0o644) != body.encode():
                raise ValueError(f"The maintenance condition at {path} changed.")
            path.unlink()
            if not any(folder.iterdir()):
                folder.rmdir()
        s.sync_dir(s.UNITS)
    s.run("systemctl", "daemon-reload")
    if on:
        for name in names:
            expected = s.UNITS/(name+".service.d/90-infrensic-maintenance.conf")
            if str(expected) not in unit(name, "DropInPaths").split():
                raise ValueError(f"systemd did not load the start condition for {name}.")


def pauses_writes(release):
    unit_file = release/"units"/(GATEWAY+".service")
    return f"Environment=INFR_MAINTENANCE_FILE={FENCE}" in unit_file.read_text().splitlines()


def add_tree(archive, source, arcname, state, meta):
    links = {}
    def visit(parent, name, label, mount):
        fd = os.open(name, os.O_PATH | os.O_NOFOLLOW, dir_fd=parent)
        try:
            handle = Path(f"/proc/self/fd/{fd}")
            mount_id = next(line for line in Path(f"/proc/self/fdinfo/{fd}").read_text().splitlines()
                            if line.startswith("mnt_id:"))
            if mount is not None and mount_id != mount:
                raise ValueError(f"A filesystem is mounted inside the backup at {label}.")
            st = os.fstat(fd)
            member = tarfile.TarInfo(label)
            member.uid, member.gid, member.mode = st.st_uid, st.st_gid, stat.S_IMODE(st.st_mode)
            member.mtime = int(st.st_mtime)
            if stat.S_ISDIR(st.st_mode):
                member.type = tarfile.DIRTYPE
            elif stat.S_ISLNK(st.st_mode):
                member.type = tarfile.SYMTYPE
                member.linkname = os.readlink("", dir_fd=fd)
            elif stat.S_ISREG(st.st_mode):
                key = st.st_dev, st.st_ino
                if st.st_nlink > 1 and key in links:
                    member.type, member.linkname = tarfile.LNKTYPE, links[key]
                elif st.st_nlink > 1:
                    links[key] = label
                member.size = st.st_size if member.isreg() else 0
            else:
                raise ValueError(f"Special file at {label}. Stop the installation and inspect its data.")
            info = dict(type="directory" if member.isdir() else "symlink" if member.issym() else
                        "hardlink" if member.islnk() else "file", mode=member.mode,
                        uid=member.uid, gid=member.gid, target=member.linkname)
            layout(label, info, state, meta.get("service_gid"))
            if member.isreg():
                with handle.open("rb") as reader:
                    archive.addfile(member, reader)
            else:
                archive.addfile(member)
            if member.isdir():
                for child in sorted(os.listdir(handle)):
                    visit(fd, child, label+"/"+child, mount_id)
            if os.fstat(fd).st_ctime_ns != st.st_ctime_ns:
                raise ValueError(f"{label} changed while the backup was being copied.")
        finally:
            os.close(fd)
    visit(None, source, arcname, None)


def seal(dest, trees, meta, state):
    archive = dest/"files.tar"
    inventory.no_mounts(trees.values())
    with tarfile.open(archive, "x:") as tar:
        for name, tree in trees.items():
            add_tree(tar, tree, name, state, meta)
    meta.update(version=1, maintenance_format=2, files=snapshot.scan(archive), archive_sha256=snapshot.digest(archive))
    with archive_reader(archive, meta) as read:
        if json.loads(read("config/inventory.json")) != state:
            raise ValueError("The installed inventory changed during the cold copy.")
        match_backup(meta, state, read)
    if any(n in live(state) for n in services(state)) or any(kind == "container" for kind, _ in inventory.docker_objects(state)):
        raise ValueError("A service or database container was present at the end of the cold copy.")
    with archive.open("rb") as file:
        os.fsync(file.fileno())
    raw = json.dumps(meta, sort_keys=True).encode()
    s.write(dest/"manifest.json", raw)
    s.write(dest/"complete", hashlib.sha256(raw).hexdigest())


def cold(state, op, dest):
    trees = sources(state)
    server = state.get("role") != "agent"
    observers = [AGENT, GATEWAY] if server else [AGENT]
    inhibit(state, observers, True)
    stop(*observers)
    meta = dict(release=inventory.build(state), installation=state.get("install_id", state["producer"]),
                role=state.get("role", "server"), images=state.get("images", {}), operation=op["id"],
                created=datetime.now(timezone.utc).isoformat(), running=op["running"], enabled=op["enabled"])
    if not server:
        meta["machine"] = Path("/etc/machine-id").read_text().strip()
    if server:
        meta["service_gid"] = pwd.getpwnam("infrensic").pw_gid
        s.run("systemctl", "start", *DATABASES)
        with writer_claim(state):
            inhibit(state, DATABASES, True)
            meta["markers"] = markers()
            meta["published_k"] = int(doctor.sql("SELECT coalesce((SELECT published_k FROM log_position WHERE tenant='default'),0);"))
            stop(*DATABASES)
        if any(kind == "container" for kind, _ in inventory.docker_objects(state)):
            raise ValueError("A database container is still present after shutdown. Check its owner and state.")
    for name in ("manifest.json", "files.tar"):
        (dest / name).unlink(missing_ok=True)
    with tempfile.TemporaryDirectory(dir=dest) as tmp:
        if server:
            owner = pwd.getpwnam(state["settings"]["owner"])
            for name in ("infr.toml", "console.token"):
                # The owner controls the ancestors in their home. Resolve and open those
                # files as that user, never traverse them as root while copying data.
                saved = json.loads(subprocess.check_output(
                    ["/usr/bin/python3", "-I", "-c", (s.STAGE/"owner.py").read_text(), "--export", name],
                    **s.as_user(owner)))
                file = Path(tmp)/name
                s.write(file, bytes.fromhex(saved["content"]), uid=owner.pw_uid)
                os.chown(file, owner.pw_uid, saved["gid"])
                trees[name] = file
        seal(dest, trees, meta, state)
    return meta


def prepare_backup(state, op, dest):
    if not dest.is_dir() or identity(dest) != op.get("destination"):
        raise ValueError("The backup destination changed. Remount the original disk before resuming.")
    work = workdir(op, "backup", dest)
    try:
        return publish_backup(state, op, dest, work)
    except BaseException:
        inhibit(state, services(state), False)
        resume_services(state, op)
        raise


def publish_backup(state, op, dest, work):
    complete = (work/"complete").exists()
    if complete:
        meta = snapshot.verify(work)
        if meta["operation"] != op["id"] or meta["installation"] != state.get("install_id", state["producer"]):
            raise ValueError("The completed backup belongs to a different operation.")
    if not complete or op["command"] == "upgrade":
        # Only the operation's private, inode-checked directory can contain a partial copy.
        inventory.no_mounts([work])
        # A failed publication can have resumed writers. A retried upgrade needs a fresh recovery point.
        for name in ("complete", "manifest.json", "files.tar"):
            published = dest/name
            if s.exists(published):
                if not s.exists(work/name) or identity(work/name) != identity(published):
                    raise ValueError(f"Another file occupies {published}. Kept both copies.")
                published.unlink()
                s.sync_dir(dest)
        for child in work.iterdir():
            if child.is_dir() and not child.is_symlink():
                shutil.rmtree(child)
            else:
                child.unlink()
        if op["command"] == "upgrade":
            s.run("systemctl", "disable", *services(state))
        meta = cold(state, op, work)
    for name in ("files.tar", "manifest.json", "complete"):
        source, published = work/name, dest/name
        if not s.exists(published):
            os.link(source, published)
        elif identity(source) != identity(published):
            raise ValueError(f"Another file occupies {published}. Kept both copies.")
        s.sync_dir(dest)
    return meta


def progress(state, release):
    pid = unit(GATEWAY, "MainPID")
    invocation = unit(GATEWAY, "InvocationID")
    if pid == "0" or not re.fullmatch("[a-f0-9]{32}", invocation):
        raise ValueError("The gateway exited before readiness. Check journalctl -u infrensic-server.")
    stage, seen = "opening storage", 0
    update = time.monotonic() + 10
    idle = time.monotonic() + 150
    converting = False
    while unit(GATEWAY, "MainPID") == pid and unit(GATEWAY, "InvocationID") == invocation:
        lines = subprocess.check_output(["journalctl", "--quiet", "-b", "-o", "cat", "--no-pager",
                                        "_SYSTEMD_INVOCATION_ID="+invocation, "_PID="+pid], text=True).splitlines()
        for line in lines[seen:]:
            if line.startswith(("infr-server: storage upgrade:", "infr-server: storage upgrade complete:")):
                print(line, flush=True)
                converting = line.startswith("infr-server: storage upgrade:")
                stage = line.split(": ", 2)[-1]
                idle = time.monotonic() + 150
            if line.startswith("infr-server: agents on "):
                stage = "checking this gateway's authenticated listener"
        seen = len(lines)
        if stage == "checking this gateway's authenticated listener":
            try:
                token = s.checked(s.SERVER/"api-token", uid=state["service_uid"]).decode().strip()
                if (Path(f"/proc/{pid}/exe").samefile(release/"bin/infr-server")
                        and s.api("GET", "/v1/records?k=0", token) == 200 and unit(GATEWAY, "MainPID") == pid):
                    print(f"Gateway PID {pid} served the authenticated records read.", flush=True)
                    return pid, invocation
            except (OSError, http.client.HTTPException):
                pass
        now = time.monotonic()
        if not converting and now >= idle:
            raise ValueError(f"Gateway PID {pid} did not finish {stage}. Check its unit journal.")
        if now >= update:
            print(f"Gateway PID {pid} is still {stage}.", flush=True)
            update = now + 10
        time.sleep(0.25)
    raise ValueError("The gateway process exited during startup. Check its journal and the previous writer.")


def switch(release):
    # A single rename selects all three binaries, the page and the measured store settings.
    with tempfile.TemporaryDirectory(dir=s.OPT) as tmp:
        link = Path(tmp)/"current"
        link.symlink_to(release)
        os.replace(link, s.CURRENT)
    s.sync_dir(s.OPT)
    s.link(s.CLI, s.BIN/"infr")


def units(state, release):
    for name in state["units"]:
        s.write(s.UNITS/name, runtime.unit_file(release, state, name).read_bytes(), 0o644, replace=True)
    s.run("systemctl", "daemon-reload")


def checked_start(state, release, running):
    if state.get("role") == "agent":
        if AGENT not in running:
            return
        s.run("systemctl", "start", AGENT)
        pid = unit(AGENT, "MainPID")
        if not Path(f"/proc/{pid}/exe").samefile(release/"bin/infr-agent"):
            raise ValueError("The selected host agent did not start.")
        return
    s.run("systemctl", "start", *DATABASES)
    active = unit(GATEWAY, "ActiveState")
    if active not in ("active", "activating"):
        no_writer()
        markers()
        # Clears an earlier start's failed state and its start-rate count. A unit that has not failed,
        # or is not loaded while its file is being switched, has nothing to clear: that is no error.
        subprocess.run(["systemctl", "reset-failed", GATEWAY], capture_output=True)
    if active != "active":
        s.run("systemctl", "start", GATEWAY)
    pid, invocation = progress(state, release)
    if AGENT in running:
        s.run("systemctl", "start", AGENT)
    # Old bundles have no doctor, and their matching schemas can predate its markers.
    if (release/"doctor.py").exists():
        result = subprocess.run([s.CLI, "doctor", "--json"], capture_output=True)
        checks = json.loads(result.stdout)["checks"]
        for check in checks:
            if check["status"] and not (AGENT not in running and check["message"].startswith("Host observation is stopped.")):
                raise ValueError(f"Readiness check failed: {check['message']}")
        if not checks:
            raise ValueError("Doctor returned no readiness checks.")
    else:
        owner = pwd.getpwnam(state["settings"]["owner"])
        s.run(s.CLI, "projects", **s.as_user(owner), stdout=subprocess.DEVNULL)
        print("The restored predecessor served the authenticated records and owner project reads.", flush=True)
    if (unit(GATEWAY, "MainPID"), unit(GATEWAY, "InvocationID")) != (pid, invocation):
        raise ValueError("The gateway restarted during doctor. Rerun the same command to check the new process.")


def already_complete(state, command, seal, target=None):
    for receipt in state.get("completed_operations", []):
        if (receipt["command"], receipt["seal"], receipt.get("target")) == (command, seal, target):
            print(f"{command.capitalize()} {receipt['id']} is already complete. Backup SHA-256 {seal}.")
            return True
    return False


def finish(op, dest):
    if op["phase"] != "finished":
        op["phase"] = "finished"
        record(OP, op)
    state = state_at(s.INVENTORY)
    receipts = state.setdefault("completed_operations", [])
    if not any(r["id"] == op["id"] for r in receipts):
        receipt = dict(command=op["command"], id=op["id"], seal=op["seal"])
        if op["command"] != "restore":
            receipt["target"] = op["target"]
        receipts.append(receipt)
        record(s.INVENTORY, state)
    clean_work(op)
    OP.unlink()
    s.sync_dir(s.OPT)
    print(f"{op['command'].capitalize()} complete. Pause {max(0,time.time()-op['began']):.1f} seconds. Backup {dest}.")


def backup_or_upgrade(command, dest):
    state = state_at(s.INVENTORY)
    dest = destination(dest, state)
    target = inventory.build_id((s.STAGE/"BUILD").read_text().strip())
    if OP.exists():
        op = json.loads(s.checked(OP))
        if (op["command"], op["dest"], op.get("target")) != (command, str(dest), target):
            raise ValueError(f"Resume the unfinished {op['command']} using its original bundle and destination {op['dest']}.")
        if op["phase"] == "finished":
            return finish(op, dest)
    else:
        if s.exists(dest/"complete") and already_complete(state, command, s.checked(dest/"complete").decode(), target):
            return
        old = selected(state)
        inventory.files(state, [old])
        inventory.docker_objects(state)
        if "images" in state and all(unit(n,"ActiveState") == "active" for n in DATABASES):
            markers()
        if command == "upgrade":
            if inventory.build(state) == target:
                if "completed_operations" not in state and state.get("last_upgrade") == str(dest):
                    print("This upgrade is already complete.")
                    return
                raise ValueError("Run upgrade from a newer release.")
            if inventory.build(state).rstrip("+") not in (s.STAGE/"ancestors").read_text().splitlines():
                raise ValueError("This release does not descend from the installed build. To go back, restore its backup.")
            if "images" in state and s.image_pins() != state["images"]:
                raise ValueError("Database image digests changed. A binary upgrade keeps the installed images pinned.")
        op = dict(command=command, dest=str(dest), target=target, old=old.name, phase="backup", id=secrets.token_hex(16),
                  began=time.time(), **service_states(state))
        reserve(state, op, dest)
    if op["phase"] == "backup":
        meta = prepare_backup(state, op, dest)
        print(f"Completed cold copy of {meta['release']} at {meta['created']}, published K {meta.get('published_k','(agent only)')}.", flush=True)
        op["seal"] = (dest/"complete").read_text()
        print(f"Keep this backup SHA-256 separately: {op['seal']}", flush=True)
        if command == "backup":
            inhibit(state, services(state), False)
            resume_services(state, op)
            if GATEWAY in op["running"]:
                progress(state, s.CURRENT.resolve())
            finish(op, dest)
            return
        op["phase"] = "switch"
        record(OP, op)
    rollback = s.OPT/"releases"/target/"install"
    release = s.release(target, select=False)
    if state.get("role") != "agent" and not pauses_writes(s.OPT/"releases"/op["old"]):
        print("The predecessor has no write pause. Returning to it requires an offline host snapshot.", flush=True)
    else:
        print(f"To return to the whole backup: sudo {shlex.quote(str(rollback))} restore {shlex.quote(str(dest))} --expect-sha256 {(dest/'complete').read_text()}", flush=True)
    if op["phase"] == "switch":
        if GATEWAY in live(state):
            raise ValueError("The old gateway is still writing. Stop its service before continuing this upgrade.")
        s.write(FENCE, "Writes paused for storage checks.\n", 0o644)
        inventory.files(state, [s.OPT/"releases"/op["old"], release])
        switch(release)
        if state.get("role") == "agent":
            state["build"] = target
        else:
            settings = state["settings"]
            settings.update(build=target)
            for key, value in [("gateway_ip","127.0.0.1"), ("gateway_name","127.0.0.1"), ("gateway_listen","127.0.0.1:7443")]:
                settings.setdefault(key, value)
            s.stores(state, state["images"], changing=True)
        state["releases"] = sorted(set([*state.get("releases", []), op["old"], target]))
        state["last_upgrade"] = str(dest)
        record(s.INVENTORY, state)
        units(state, release)
        op["phase"] = "check"
        record(OP, op)
    inhibit(state, services(state), False)
    checked_start(state, release, op["running"])
    resume_services(state, op)
    FENCE.unlink(missing_ok=True)
    finish(op, dest)


def layout(name, info, state, service_gid=None, service=None):
    """Return publication metadata from the installer, independently of the tar header."""
    server = state.get("role") != "agent"
    parts = Path(name).parts
    folder = info["type"] == "directory"
    uid = gid = 0
    mode = 0o700 if folder else 0o600
    private = True
    if parts[0] == "release":
        private = False
        mode = 0o755 if folder or parts[1:2] == ("bin",) or name == "release/install" else 0o644
    elif name in ("infr.toml", "console.token") and server:
        owner = pwd.getpwnam(state["settings"]["owner"])
        uid, gid = owner.pw_uid, info["gid"]
        if gid not in os.getgrouplist(owner.pw_name, owner.pw_gid):
            raise ValueError(f"The saved login group at {name} is outside the owner's groups.")
    elif name == "data" and server:
        gid, mode = service_gid, 0o710
    elif name in ("config", "config/install.env", "config/inventory.json", "data") or parts[:2] == ("data", "agent"):
        private = len(parts) < 3 or parts[:3] == ("data", "agent", "identity")
    elif server and name in ("config/pg_hba.conf", "config/http.xml"):
        mode = 0o644
    elif server and name in ("config/credentials", *("config/credentials/"+n for n in
             ("postgres", "postgres-bootstrap", "ingest.token", "clickhouse", "clickhouse-user.xml"))):
        if name.endswith("/clickhouse-user.xml"):
            uid = 101
    elif server and parts[:2] in (("data", "server"), ("data", "clickhouse"), ("data", "postgres")):
        uid = gid = {"server":state["service_uid"], "postgres":70, "clickhouse":101}[parts[1]]
        if parts[1] == "server":
            gid = service_gid
        private = len(parts) == 2 or parts[1] == "server"
        if name == "data/server/ca.pem":
            mode = 0o644
    elif name == "data/.infrensic-id":
        pass
    else:
        raise ValueError(f"Unexpected backup path {name}; check its owner and layout.")
    if info["type"] in ("symlink", "hardlink"):
        if not server or parts[:2] != ("data", "clickhouse"):
            raise ValueError(f"Unexpected link at {name}.")
        if info["type"] == "symlink":
            target = Path(info["target"])
            resolved = Path(os.path.normpath(Path(name).parent/target))
            if target.is_absolute() or not resolved.is_relative_to("data/clickhouse"):
                raise ValueError(f"ClickHouse link at {name} leaves its data directory.")
        elif Path(info["target"]).parts[:2] != parts[:2]:
            raise ValueError(f"Cross-tree hard link at {name}.")
    if info["uid"] != uid or info["gid"] != gid:
        raise ValueError(f"Unexpected backup owner at {name}.")
    if info["mode"] & 0o7000 or (private and info["mode"] != mode) or (
            info["type"] != "symlink" and info["mode"] & 0o002):
        raise ValueError(f"Unexpected backup mode at {name}.")
    if not private and parts[:2] in (("data", "postgres"), ("data", "clickhouse")):
        mode = info["mode"]
    if service and server:
        if parts[:2] == ("data", "server"):
            uid, gid = service.pw_uid, service.pw_gid
        elif name == "data":
            gid = service.pw_gid
    return uid, gid, mode


def runtime_files(state):
    if state.get("role") == "agent":
        import agent
        return {"config/install.env": f"AGENT_SERVER={agent.gateway(state['server'])}\n"}
    settings = state["settings"]
    otlp = settings["otlp_listen"]
    s.listener(otlp, settings["otlp_name"], "otlp")
    images = {repo: runtime.image(state, pin) for repo, pin in state["images"].items()}
    env = (f"CLICKHOUSE_IMAGE={images['clickhouse/clickhouse-server']}\nPOSTGRES_IMAGE={images['postgres']}\n"
           f"INSTALL_ID={state['install_id']}\nOTLP_NAME={settings['otlp_name']}\nOTLP_LISTEN={otlp}\n")
    if "gateway_listen" in settings:
        gw = settings["gateway_listen"]
        ip, port = s.listener(gw, settings["gateway_name"], "gateway")
        if ip != settings["gateway_ip"] or port == s.listener(otlp, settings["otlp_name"], "otlp")[1]:
            raise ValueError("The saved gateway and OTLP listener settings disagree.")
        env += (f"GATEWAY_LISTEN={gw}\nGATEWAY_NAME={settings['gateway_name']}\n"
                f"GATEWAY_IP={ip}\nAGENT_SERVER=https://{gw}\n")
    return {"config/install.env": env, "config/http.xml": "<clickhouse><http_port>19124</http_port></clickhouse>\n",
            "config/pg_hba.conf":"local all postgres peer\nhost infrensic infrensic all scram-sha-256\n",
            "infr.toml": f'url = "http://127.0.0.1:7480"\ntoken_file = "{state["owner_dir"]}/console.token"\n'}


def unpack(dest, meta, staged):
    # The outer archive has been verified. Create only private files, never apply a tar header.
    with tarfile.open(dest/"files.tar", "r:") as archive:
        for member in archive:
            path = staged/member.name
            info = meta["files"][member.name]
            if info["type"] == "directory":
                path.mkdir(mode=0o700)
            elif info["type"] == "file":
                with archive.extractfile(member) as reader, path.open("xb") as file:
                    shutil.copyfileobj(reader, file)
                path.chmod(0o600)
            # Links are published only after the entire layout has been checked.


def publish_metadata(staged, meta, state, service):
    for name, value in runtime_files(state).items():
        (staged/name).write_bytes(value.encode())
    for name, info in meta["files"].items():
        if name.split("/")[0] == "release":
            continue
        path = staged/name
        uid, gid, mode = layout(name, info, state, meta.get("service_gid"), service)
        if info["type"] == "symlink":
            path.symlink_to(info["target"])
        elif info["type"] == "hardlink":
            os.link(staged/info["target"], path)
        os.chown(path, uid, gid, follow_symlinks=False)
        if info["type"] != "symlink":
            path.chmod(mode)
    for name, info in meta["files"].items():
        if info["type"] == "symlink":
            try:
                target = (staged/name).resolve(strict=True)
            except (OSError, RuntimeError) as error:
                raise ValueError(f"Unresolved ClickHouse link at {name}.") from error
            if not target.is_relative_to(staged/"data/clickhouse"):
                raise ValueError(f"ClickHouse link at {name} leaves its data directory.")
    if service:
        # The pinned alpine image initializes these under PGDATA. PostgreSQL reads
        # them at startup, including command hooks. Supply the install's own settings.
        pg = staged/"data/postgres"
        for name, content in (("postgresql.conf", "listen_addresses = '*'\n"), ("postgresql.auto.conf", ""),
                              ("pg_ident.conf", "")):
            s.write(pg/name, content, uid=70, replace=True)
            os.chown(pg/name, 70, 70)


def match_backup(meta, state, read):
    for name, info in meta["files"].items():
        layout(name, info, state, meta.get("service_gid"))
        if info["type"] == "hardlink" and meta["files"][info["target"]]["mode"] != info["mode"]:
            raise ValueError(f"Different modes for a hard link and its target at {name}.")
        if info["type"] == "symlink":
            target = Path(os.path.normpath(Path(name).parent/info["target"]))
            if meta["files"].get(str(target), {}).get("type") not in ("directory", "file"):
                raise ValueError(f"ClickHouse link at {name} has no confined file or directory target.")
    for name, value in runtime_files(state).items():
        if read(name) != value.encode():
            raise ValueError(f"Saved {name} differs from installer settings.")
    expected = (inventory.build(state), state.get("install_id", state["producer"]), state.get("images", {}),
                state.get("role", "server"))
    if expected != (meta["release"], meta["installation"], meta["images"], meta["role"]):
        raise ValueError("The manifest and inventory describe different installations or releases.")
    marker = "data/.infrensic-id"
    if state.get("identity_version") or marker in meta["files"]:
        if meta["files"].get(marker, {}).get("type") != "file" or read(marker) != (expected[1]+"\n").encode():
            raise ValueError("The saved installation identity differs from the inventory. Recover the matching data.")
    if read("release/BUILD").decode().strip() != meta["release"]:
        raise ValueError("The saved page and binaries belong to another release.")
    required = ["data/agent/identity/" + x for x in ("key.pem", "producer-id", "certificate.json")]
    if meta["role"] == "agent" and meta.get("machine") != Path("/etc/machine-id").read_text().strip():
        raise ValueError("Restore an agent identity and its spools only on their original host.")
    if meta["role"] == "server":
        for name in ("recovery.signal", "standby.signal", "backup_label"):
            if "data/postgres/"+name in meta["files"]:
                raise ValueError(f"Unexpected PostgreSQL recovery state {name} in a cold backup.")
        pins = {}
        for line in read("release/images.lock").decode().splitlines():
            tag, digest = line.split()
            repo = tag.split(":")[0]
            pins[repo] = repo+"@"+digest
        if pins != meta["images"] or pins != s.image_pins():
            raise ValueError("The archived release and the database image digests do not match.")
        uid = state["service_uid"]
        if type(uid) != int or uid <= 0 or uid >= 65534:
            raise ValueError("Unexpected service owner in the backup.")
        secret = read("config/credentials/clickhouse")
        if not re.fullmatch(b"[0-9a-f]{64}", secret):
            raise ValueError("The saved ClickHouse credential is invalid.")
        xml = f"""<clickhouse><users><default replace="1">
<password_sha256_hex>{hashlib.sha256(secret).hexdigest()}</password_sha256_hex><networks><ip>::/0</ip></networks>
<profile>default</profile><quota>default</quota></default></users></clickhouse>
"""
        if read("config/credentials/clickhouse-user.xml") != xml.encode():
            raise ValueError("Saved ClickHouse user settings differ from the installed credential.")
        supported(meta["markers"]["postgres"], meta["markers"]["clickhouse"])
        if type(meta["published_k"]) is not int or meta["published_k"] < 0:
            raise ValueError("The backup has no valid published K.")
        required += ["data/server/" + n for n in ("ca.pem", "ca-key.pem", "api-token", "api-tokens")]
        required += ["data/postgres/PG_VERSION", "data/postgres/global/pg_control", "config/install.env", "infr.toml", "console.token"]
        required += ["config/credentials/" + n for n in ("clickhouse", "postgres", "postgres-bootstrap", "ingest.token")]
        if meta["files"].get("data/clickhouse/store", {}).get("type") != "directory":
            raise ValueError("The ClickHouse data tree is missing from the backup.")
    for name in required:
        if meta["files"].get(name, {}).get("type") != "file":
            raise ValueError(f"The backup lacks the required file {name}.")
        if meta["files"][name]["size"] == 0:
            raise ValueError(f"The backup contains an empty required file {name}.")
    if read("data/agent/identity/producer-id").decode().strip() != state["producer"]:
        raise ValueError("The agent identity belongs to a different inventory.")



def restore_login(state, saved, meta=None):
    owner = pwd.getpwnam(state["settings"]["owner"])
    if meta is None:
        files = json.loads(s.checked(saved))
    else:
        files = {name: dict(content=(saved/name).read_bytes().hex(), gid=meta["files"][name]["gid"])
                 for name in ("infr.toml", "console.token")}
    groups = {file["gid"] for file in files.values()}
    if not groups <= set(os.getgrouplist(owner.pw_name, owner.pw_gid)):
        raise ValueError("Provide the original owner's login groups before restoring.")
    user = s.as_user(owner)
    user["extra_groups"] = sorted(groups - {owner.pw_gid})
    s.run("/usr/bin/python3", "-I", "-c", (s.STAGE/"owner.py").read_text(), "--restore",
          input=json.dumps(files).encode(), **user)


def compatible(current, state, meta, replace):
    agent = meta["role"] == "agent"
    if current.get("role", "server") != meta["role"]:
        raise ValueError("The backup and installation have different roles.")
    foreign = current.get("install_id", current["producer"]) != meta["installation"]
    if foreign and not replace:
        raise ValueError("Backup of another installation. To replace this one explicitly use --replace-installation.")
    if not agent and runtime.recorded(current) != runtime.recorded(state):
        raise ValueError("The backup uses a different container runtime. Restore onto a host with its recorded runtime.")
    if not agent and current["owner_dir"] != state["owner_dir"]:
        raise ValueError("The installed accounts differ. Restore onto an empty host with the saved owner.")


def quiet(state, clean=True):
    names = services(state)
    inhibit(state, names, True)
    for name in reversed(names):
        fragment = unit(name, "FragmentPath")
        if fragment and fragment != str(s.UNITS/(name+".service")):
            raise ValueError(f"{name} has a different effective fragment at {fragment}.")
        if not fragment:
            if unit(name, "MainPID") != "0" or unit(name, "ActiveState") not in ("inactive", "failed"):
                raise ValueError(f"{name} still has a process or active job without its installed fragment.")
            continue
        if name == s.SERVICES[1] and unit(name, "ActiveState") == "active":
            with writer_claim(state):
                stop(name, clean=clean)
        else:
            stop(name, clean=clean)
    if any(kind == "container" for kind, _ in inventory.docker_objects(state)):
        raise ValueError("A database container remains after stopping the installed writers.")


def tree_switch(op, key, dst, undo=False):
    scratch = workdir(op, key, dst.parent)
    incoming, previous = scratch/"incoming", scratch/"previous"
    old, new = op["trees"][key]
    here = identity(dst) if s.exists(dst) else None
    if here not in (None, old, new):
        raise ValueError(f"The tree at {dst} changed since restore began. Kept both copies.")
    if undo:
        if here == new:
            dst.rename(incoming)
        if old is not None and here != old:
            if not previous.exists() or identity(previous) != old:
                raise ValueError(f"Cannot find the recorded previous tree for {dst}.")
            previous.rename(dst)
    elif here != new:
        if here is not None:
            dst.rename(previous)
        if identity(incoming) != new:
            raise ValueError(f"The staged tree for {dst} changed.")
        incoming.rename(dst)
    s.sync_dir(scratch)
    s.sync_dir(dst.parent)


def network_id(state):
    return next((ident for kind, ident in inventory.docker_objects(state) if kind == "network"), None)


def check_network(op, state, key, ident, retained):
    if ident is None:
        return
    if key in op:
        matches = ident == op[key]
    else:
        # Docker may have created it just before the journal could record its ID.
        obj = runtime.inspect(state, "network", ident)
        matches = obj is not None and (ident == retained or runtime.labels(obj, "network").get(s.LABEL+".operation") == op["id"])
    if not matches:
        raise ValueError(f"The database network {state['network']} changed during restore. Keep it for inspection.")


def network(op, state, key, retained=None):
    ident = network_id(state)
    if ident is None:
        if key in op:
            raise ValueError(f"The recorded database network {op[key]} is missing. Check the interrupted restore.")
        s.run(*runtime.command(state, "network", "create", "--label", s.LABEL+"="+state["install_id"],
              "--label", s.LABEL+".operation="+op["id"], state["network"]))
        ident = network_id(state)
        if ident is None:
            raise ValueError("The runtime did not publish the restored network.")
    check_network(op, state, key, ident, retained)
    op[key] = ident
    record(OP, op)


def rollback(op):
    original, candidate = op["original"], op["candidate"]
    if not op["phase"].startswith("rollback"):
        op["rollback_from"] = op["phase"]
        op["phase"] = "rollback"
        record(OP, op)
    if op["phase"] == "rollback":
        publishing = op["rollback_from"] in ("network", "units", "check")
        owner = candidate if publishing else original
        if owner:
            foreign = "network" in owner and candidate["install_id"] != original["install_id"]
            if "network" in owner:
                ident = network_id(owner)
                if publishing:
                    check_network(op, owner, "candidate_network", ident, None if foreign else op.get("source_network"))
                elif ident is not None and ident != op.get("source_network"):
                    raise ValueError("The original database network changed. Keep it for inspection.")
            quiet(owner, clean=False)
            if publishing and foreign and ident is not None:
                s.run(*runtime.command(owner, "network", "rm", ident))
        for key, dst in (("data", s.DATA), ("config", s.ETC)):
            if key in op.get("trees", {}):
                tree_switch(op, key, dst, undo=True)
        op["phase"] = "rollback-original"
        record(OP, op)
    if original and op["phase"] == "rollback-original":
        old = s.OPT/"releases"/inventory.build(original)
        switch(old)
        units(original, old)
        # The candidate's failed starts can leave a unit at its start limit, which refuses the original.
        subprocess.run(["systemctl", "reset-failed", *services(original)], capture_output=True)
        if "network" in original:
            if op.get("source_network") is not None:
                network(op, original, "returned_network", op["source_network"])
            saved = Path(op["work"]["restore"]["path"])/"login"
            if saved.exists():
                restore_login(original, saved)
        inhibit(original, services(original), False)
        if not op.get("previous_fence"):
            FENCE.unlink(missing_ok=True)
        resume_services(original, op)
        op["phase"] = "rollback-clean"
        record(OP, op)
    abandon(op)


def stage_trees(op, staged):
    op["trees"] = {}
    for key, dst in (("config", s.ETC), ("data", s.DATA)):
        src = staged/key
        scratch = workdir(op, key, dst.parent)
        incoming = scratch/"incoming"
        if incoming.exists():
            inventory.no_mounts([incoming])
            shutil.rmtree(incoming)
        if src.stat().st_dev == dst.parent.stat().st_dev:
            src.rename(incoming)
        else:
            s.run("cp", "-a", "--", src, incoming)
        s.run("sync", "-f", incoming)
        op["trees"][key] = [identity(dst) if s.exists(dst) else None, identity(incoming)]
    op["phase"] = "switch"
    record(OP, op)


def save_login(state, folder):
    owner = pwd.getpwnam(state["settings"]["owner"])
    files = {}
    for name in ("infr.toml", "console.token"):
        files[name] = json.loads(subprocess.check_output(
            ["/usr/bin/python3", "-I", "-c", (s.STAGE/"owner.py").read_text(), "--export", name],
            **s.as_user(owner)))
        if files[name]["gid"] not in os.getgrouplist(owner.pw_name, owner.pw_gid):
            raise ValueError(f"Check the owner's login group on {name} before restoring.")
    record(folder, files)


def restore_checked(op, dest, state, meta, source):
    current = op["original"]
    agent = meta["role"] == "agent"
    work = workdir(op, "restore", s.DATA.parent)
    staged = work/"staged"
    if op["phase"] == "stage":
        if staged.exists():
            inventory.no_mounts([staged])
            shutil.rmtree(staged)
        staged.mkdir(mode=0o700)
        unpack(dest, meta, staged)
        if current and not agent:
            save_login(current, work/"login")
        if not agent and subprocess.run(["getent", "passwd", "infrensic"], stdout=subprocess.DEVNULL).returncode:
            made(op, "account", "infrensic")
        service = None if agent else s.account()
        publish_metadata(staged, meta, state, service)
        if service:
            state["service_uid"] = service.pw_uid
        state["releases"] = sorted(set([meta["release"], *(current.get("releases", []) if current else []),
                                        *([inventory.build(current)] if current else [])]))
        # Receipts describe operations performed on this host. Keep them across a tree replacement.
        state["completed_operations"] = current.get("completed_operations", []) if current else []
        op["candidate"] = state
        record(staged/"config/inventory.json", state)
        for image in state.get("images", {}).values():
            ref = runtime.image(state, image)
            if runtime.inspect(state, "image", ref) is None:
                made(op, "image", image)
                s.run(*runtime.command(state, "pull", ref))
        if not s.exists(s.OPT/"releases"/meta["release"]):
            made(op, "release", meta["release"])
        s.release(meta["release"], source=source, select=False)
        stage_trees(op, staged)
    state = op["candidate"]
    release = s.OPT/"releases"/meta["release"]
    if op["phase"] == "switch":
        if current:
            if not agent:
                ident = network_id(current)
                if "source_network" not in op:
                    op["source_network"] = ident
                    record(OP, op)
                elif ident is not None and ident != op["source_network"]:
                    raise ValueError("The original database network changed. Keep it for inspection.")
            quiet(current)
            if not agent and current["install_id"] != state["install_id"] and ident is not None:
                s.run(*runtime.command(current, "network", "rm", ident))
        op["phase"] = "trees"
        record(OP, op)
    if op["phase"] == "trees":
        if not agent:
            s.write(FENCE, "Writes paused for storage checks.\n", 0o644)
        for key, dst in (("config", s.ETC), ("data", s.DATA)):
            tree_switch(op, key, dst)
        switch(release)
        if not agent:
            restore_login(state, staged, meta)
            s.directory(s.RUN, 0o700)
        op["phase"] = "network"
        record(OP, op)
    if op["phase"] == "network":
        if not agent:
            retained = op.get("source_network") if current and current["install_id"] == state["install_id"] else None
            network(op, state, "candidate_network", retained)
        op["phase"] = "units"
        record(OP, op)
    if op["phase"] == "units":
        units(state, release)
        op["phase"] = "check"
        record(OP, op)
    if op["phase"] == "check":
        inhibit(state, services(state), False)
        if not agent:
            s.run("systemctl", "start", *DATABASES)
            no_writer()
            if markers() != meta["markers"] or int(doctor.sql("SELECT coalesce((SELECT published_k FROM log_position WHERE tenant='default'),0);")) != meta["published_k"]:
                raise ValueError("Restored database markers or published K differ from the cold manifest.")
        checked_start(state, release, op["running"])
        # Committed before any write is admitted: a retry from here neither copies the backup again
        # nor puts the previous stores back, so a write acknowledged after this point is kept.
        op["phase"] = "committed"
        record(OP, op)
    resume_services(state, op)
    FENCE.unlink(missing_ok=True)
    finish(op, dest)


def made(op, kind, name):
    # Journalled before it is made: a stage that fails removes exactly what this restore added.
    op.setdefault("made", []).append([kind, name])
    record(OP, op)


def abandon(op):
    # The original trees are in place. The private staging holds keys and stores: it goes first.
    clean_work(op)
    for kind, name in reversed(op.get("made", [])):
        if kind == "image":
            inventory.remove_image(op["candidate"], name)
        elif kind == "release":
            path = s.OPT/"releases"/inventory.build_id(name)
            if s.exists(path) and not (s.CURRENT.is_symlink() and s.CURRENT.readlink() == path):
                shutil.rmtree(path)
        elif kind == "account" and subprocess.run(["getent", "passwd", name], stdout=subprocess.DEVNULL).returncode == 0:
            s.run("userdel", name)
    if op.get("prior"):
        record(OP, op["prior"])
    else:
        OP.unlink(missing_ok=True)
        s.sync_dir(s.OPT)
    if ["directory", str(s.OPT)] in op.get("made", []):
        for path in (s.OPT/"releases", s.OPT):
            if path.is_dir() and not any(path.iterdir()):
                path.rmdir()
    print("Removed the staged copy of the backup. The installation is as it was before this restore.", flush=True)


def restore_resources(op):
    original, candidate = op["original"], op["candidate"]
    if candidate.get("role") != "agent":
        runtime.choose(candidate)
    phase = op["phase"]
    if phase == "stage" and s.installed_state() != original:
        raise ValueError("The live inventory changed during restore staging. Keep both copies for inspection.")
    releases = []
    for state in (original, candidate):
        if state:
            inventory.validate(state)
            release = s.OPT/"releases"/inventory.build(state)
            if release not in releases and (state is original or phase not in ("stage", "rollback-clean") or s.exists(release)):
                releases.append(verify_release(release))
    selected_releases = releases
    if phase in ("stage", "switch", "rollback-clean"):
        selected_releases = [s.OPT/"releases"/inventory.build(original)] if original else []
    elif phase in ("network", "units", "check", "committed", "finished"):
        selected_releases = [s.OPT/"releases"/inventory.build(candidate)]
    if s.exists(s.CURRENT):
        if not s.CURRENT.is_symlink() or s.CURRENT.readlink() not in selected_releases:
            raise ValueError("The selected release differs from both restore inventories. Keep it for inspection.")
    elif original or phase in ("network", "units", "check", "committed", "finished"):
        raise ValueError("The selected release disappeared during restore. Recover the recorded release link.")
    inventory.files(candidate, releases)
    for name in candidate["units"]:
        path = s.UNITS/name
        fragment = unit(name, "FragmentPath")
        if fragment and (fragment != str(path) or not path.is_file()):
            raise ValueError(f"The effective fragment for {name} changed during restore.")
        folder = s.UNITS/(name+".d")
        drops = set(map(Path, unit(name, "DropInPaths").split()))
        if s.exists(folder):
            if folder.resolve() != folder or folder.stat().st_uid != os.geteuid() or folder.stat().st_mode & 0o022:
                raise ValueError(f"Check the owner of the systemd drop-in directory {folder}.")
            drops.update(folder.iterdir())
        for drop in drops:
            if (name == "infrensic.slice" or drop != folder/"90-infrensic-maintenance.conf"
                    or s.checked(drop, 0o644) != f"[Unit]\nConditionPathExists=!{OP}\n".encode()):
                raise ValueError(f"Unexpected restore drop-in {drop}. Check the effective unit before retrying.")
    for item in op.get("work", {}).values():
        path = Path(item["path"])
        if s.exists(path):
            check_work(path, item)
            inventory.no_mounts([path])
    for key, dst in (("data", s.DATA), ("config", s.ETC)):
        if key not in op.get("trees", {}):
            continue
        old, new = op["trees"][key]
        here = identity(dst) if s.exists(dst) else None
        allowed = (old, new, None) if phase in ("trees", "rollback") else (
            (old,) if phase in ("switch", "rollback-original", "rollback-clean") else (new,))
        if here not in allowed:
            raise ValueError(f"The tree at {dst} changed since restore began. Kept both copies.")
        scratch = Path(op["work"][key]["path"])
        for name, expected in (("previous", old), ("incoming", new)):
            path = scratch/name
            if s.exists(path) and identity(path) != expected:
                raise ValueError(f"The staged tree at {path} changed. Kept both copies.")
    step = op["rollback_from"] if phase == "rollback" else phase
    before_network = step.startswith("rollback-") or step in ("stage", "switch", "trees")
    owner = original if before_network else candidate
    objects = inventory.docker_objects(owner) if owner else []
    groups = {*candidate["units"], *(runtime.scope(owner, ident) for kind, ident in objects if kind == "container")}
    events = s.SLICE_GROUP/"cgroup.events"
    if events.exists() and "populated 1" in events.read_text().splitlines():
        if (s.SLICE_GROUP/"cgroup.procs").read_text().strip() or any(
                p.is_dir() and p.name not in groups for p in s.SLICE_GROUP.iterdir()):
            raise ValueError("Another process is using infrensic.slice. Check it before retrying restore.")
    if "network" not in candidate:
        return
    ident = next((ident for kind, ident in objects if kind == "network"), None)
    if step.startswith("rollback-"):
        check_network(op, original, "returned_network", ident, op.get("source_network"))
    elif before_network:
        if "source_network" in op and ident is not None and ident != op["source_network"]:
            raise ValueError("The original database network changed. Keep it for inspection.")
    else:
        retained = op.get("source_network") if original and original["install_id"] == candidate["install_id"] else None
        check_network(op, candidate, "candidate_network", ident, retained)
        if ident is None and phase not in ("network", "rollback"):
            raise ValueError("The candidate database network is missing. Check the interrupted restore.")


def restore(dest, replace, supplied=None, expected=None):
    previous = json.loads(s.checked(OP)) if OP.exists() else {}
    retry = previous.get("command") == "restore"
    current = previous["original"] if retry else (state_at(s.INVENTORY) if s.INVENTORY.exists() else None)
    if previous and not retry and (previous["command"] != "upgrade" or previous["dest"] != str(dest)):
        raise ValueError("Finish the pending lifecycle operation using its original destination.")
    if retry and (previous["seal"] != expected or previous["dest"] != str(dest.absolute())):
        raise ValueError(f"Finish the interrupted restore from {previous['dest']} with its original seal.")
    if retry:
        if previous.get("restore_format") != 2:
            raise ValueError("An earlier installer started this restore. Keep the host isolated and finish recovery "
                             "with the verified installer that started it.")
        restore_resources(previous)
    if retry and previous["phase"] == "finished":
        return finish(previous, dest)
    if retry and previous["phase"].startswith("rollback"):
        rollback(previous)
        raise ValueError("Recovered the previous installation. Check the failed restore before trying again.")
    dest = destination(dest, current)
    # Verify everything in private staging before stopping a service or touching its files.
    for name in ("complete", "manifest.json", "files.tar"):
        path = dest/name
        if not path.exists():
            raise ValueError(f"Backup is incomplete: missing {name}.")
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o077:
            raise ValueError(f"Keep backup {name} in a root-only regular file.")
    if not expected or expected != (dest/"complete").read_text():
        raise ValueError("Supply the backup SHA-256 retained independently when the cold copy finished.")
    if not previous and current and already_complete(current, "restore", expected):
        return
    space(s.DATA.parent, (dest/"files.tar").stat().st_size)
    meta = snapshot.verify(dest)
    if "maintenance_format" not in meta:
        reader = "67c00ae" if "enabled" in meta else "7d22a2b"
        raise ValueError(f"This backup uses an earlier manifest. Use the verified installer from {reader} "
                         "on an isolated recovery host with the original backup.")
    if meta["maintenance_format"] != 2:
        raise ValueError("Unrecognised backup manifest. Use the installer that made this backup.")
    known_release(meta["release"])
    with archive_reader(dest/"files.tar", meta) as read:
        state = json.loads(read("config/inventory.json"))
        inventory.validate(state)
        if state.get("complete") is not True:
            raise ValueError("Restore requires a backup of a completed installation.")
        match_backup(meta, state, read)
        source = recovery_release(meta["release"], supplied)
        if (source/"SHA256SUMS").read_bytes() != read("release/SHA256SUMS"):
            raise ValueError("The archived release differs from the independent release.")
        agent = meta["role"] == "agent"
        if not agent and not pauses_writes(source):
            raise ValueError(f"Release {meta['release']} cannot pause telemetry, agent records and dashboard edits "
                             "during restore. Keep this backup and recover from an offline host snapshot "
                             "or use a backup of a release with the write pause.")
        if current and not retry:
            compatible(current, state, meta, replace)
            releases = {inventory.build(current), *current.get("releases", []), meta["release"]}
            selected(current)
            inventory.files(state, [s.OPT/"releases"/b for b in releases] + [source])
            if previous.get("command") != "restore":
                inventory.docker_objects(current)
        elif previous.get("command") != "restore":
            login_dirs = [] if agent else [state["owner_dir"]]
            for path in [*state["owned_trees"], s.CLI, *login_dirs, *(s.UNITS/n for n in state["units"])]:
                if s.exists(path):
                    raise ValueError(f"{path} exists outside an inventory. Restore onto an empty installation.")
            for name in state["units"]:
                if unit(name, "FragmentPath"):
                    raise ValueError(f"A unit file for {name} already exists outside an inventory.")
            if not agent:
                settings = state["settings"]
                gw = s.listener(settings.get("gateway_listen", "127.0.0.1:7443"), settings.get("gateway_name","127.0.0.1"), "gateway")
                s.preflight(False, s.listener(settings["otlp_listen"], settings["otlp_name"], "otlp"), gw, state)
                if any(subprocess.run(["getent", db, "infrensic"], stdout=subprocess.DEVNULL).returncode == 0
                       for db in ("passwd", "group")):
                    raise ValueError("The service account or group already exists outside this installation.")
                for kind, name in [("network",state["network"]), *(("container",n) for n in state["containers"])]:
                    if runtime.inspect(state, kind, name) is not None:
                        raise ValueError(f"{kind.capitalize()} {name} exists outside an install inventory.")
        loss = ("This replaces the agent identity and observations spooled since the backup." if agent else
                f"All writes and acknowledgements after published K {meta['published_k']} will be lost.")
        print(f"Restoring {meta['release']} from {meta['created']}. {loss}", flush=True)
        inventory.no_mounts(state["owned_trees"])
        fresh = [] if s.exists(s.OPT) else [["directory", str(s.OPT)]]
        s.directory(s.OPT, 0o755)
        op = previous if previous.get("command") == "restore" else dict(command="restore", restore_format=2, original=current,
                dest=str(dest), began=time.time(), seal=expected, id=secrets.token_hex(16), phase="stage",
                candidate=state, previous_fence=FENCE.exists(), prior=previous or None, made=fresh)
        if not agent:
            if previous.get("command") == "restore":
                ownership = previous["ownership"]
            else:
                introduced = set(current["pulled_images"] if current else [])
                introduced.update(image for image in state["images"].values() if runtime.inspect(state, "image", runtime.image(state, image)) is None)
                ownership = dict(pulled_images=sorted(introduced.intersection(state["images"].values())),
                                 created_config_dir=current["created_config_dir"] if current else not Path(state["owner_dir"]).parent.exists())
            op["ownership"] = ownership
            state.update(ownership)
        saved = previous or (service_states(current) if current else meta)
        for key in ("running", "enabled"):
            if key not in saved or not set(saved[key]) <= set(services(state)):
                raise ValueError(f"Restore needs the saved {key} services from a maintenance backup.")
            op[key] = saved[key]
        record(OP, op)
        try:
            restore_checked(op, dest, state, meta, source)
        except (Exception, SystemExit):
            if retry and op["phase"] == "stage":
                abandon(op)
            if current and op["phase"] in ("switch", "trees", "network", "units", "check"):
                rollback(op)
            raise


def same_installation(state):
    # Purge erases only the installation its inventory names. A copied or stale inventory is refused by
    # what the retained trees say: the enrolled producer in the data and the installation ID the units read.
    if state.get("purging"):
        # The attempt that set this checked both before its first removal. Its data can be gone by now.
        return
    words = "Kept everything. Rerun an interrupted install to finish it, or put back this installation's own inventory."
    producer = s.AGENT/"identity/producer-id"
    found = s.checked(producer).decode().strip() if s.exists(producer) else None
    if found != state.get("producer"):
        raise ValueError(f"{s.DATA} holds producer {found or 'none'}, the inventory names {state.get('producer') or 'none'}. {words}")
    env = s.ETC/"install.env"
    if state.get("role") != "agent" and s.exists(env) and f"\nINSTALL_ID={state['install_id']}\n" not in "\n"+s.checked(env).decode():
        raise ValueError(f"{env} belongs to another installation than the inventory's {state['install_id']}. {words}")


def main(role):
    parser = argparse.ArgumentParser(prog="install "+role)
    if role == "backup":
        parser.add_argument("--to", required=True, type=Path)
        backup_or_upgrade(role, parser.parse_args().to)
    elif role == "upgrade":
        parser.add_argument("--backup-to", required=True, type=Path)
        backup_or_upgrade(role, parser.parse_args().backup_to)
    elif role == "restore":
        parser.add_argument("dir", type=Path)
        parser.add_argument("--replace-installation", action="store_true")
        parser.add_argument("--release-dir", type=Path)
        parser.add_argument("--expect-sha256")
        args = parser.parse_args()
        before = json.loads(s.checked(OP)) if OP.exists() else {}
        try:
            restore(args.dir, args.replace_installation, args.release_dir, args.expect_sha256)
        except (Exception, SystemExit):
            # Every restore path ends here. One that failed before its switch leaves nothing behind.
            pending = json.loads(s.checked(OP)) if OP.exists() else {}
            if before.get("command") != "restore" and pending.get("command") == "restore" and pending["phase"] == "stage":
                abandon(pending)
            raise
    elif role == "uninstall":
        parser.add_argument("--purge", action="store_true")
        if OP.exists():
            raise ValueError("Finish the pending lifecycle operation before uninstalling.")
        purge = parser.parse_args().purge
        if purge:
            state = json.loads(s.checked(s.INVENTORY))
            inventory.validate(state)
            same_installation(state)
        inventory.uninstall(purge)
