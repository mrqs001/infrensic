"""Read the installed host. Every probe reports only the fields it set out to inspect."""
import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import pwd
import shutil
import socket
import ssl
import stat
import subprocess
import sys
import time
from urllib.parse import urlencode

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import runtime
sys.path.insert(0, str(HERE / "collector"))
import check as mirror
from files import read_at

ETC = Path("/etc/infrensic")
DATA = Path("/var/lib/infrensic")
CURRENT = Path("/opt/infrensic/current")
GIB = 1024**3


class Report:
    def __init__(self):
        self.rows = []
        self.status = 0

    def say(self, message, status=0):
        message = re.sub(r"infr1-\S+|[a-fA-F0-9]{64,}", "[private]", message)
        message = "".join(c if c.isprintable() else " " for c in message)
        self.rows.append(dict(status=status, message=message))
        # A known failure is actionable even when another check could not run.
        if self.status != 1 and status:
            self.status = status

    def check(self, what, probe, *args):
        try:
            return probe(*args)
        except (OSError, ValueError, TypeError, KeyError, IndexError, subprocess.SubprocessError,
                http.client.HTTPException):
            self.say(f"Could not check {what}. Check its files, permissions and service journal, then retry.", 5)
            return None


def output(*args, data=None, timeout=12):
    return subprocess.run(args, input=data, capture_output=True, check=True, timeout=timeout).stdout.decode().strip()


def utc(seconds):
    return datetime.fromtimestamp(seconds, timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")


def tcp(host, port):
    with socket.create_connection((host, port), timeout=3):
        pass


def checked_file(root, name, uid, mode, limit=1 << 20):
    directory = os.open(root, os.O_PATH | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        if uid == os.geteuid():
            return read_at(directory, name, {uid}, {mode}, limit)
        if os.geteuid() != 0:
            raise PermissionError("Cannot read as the installed account.")
        account = pwd.getpwuid(uid)
        return subprocess.run(
            ["/usr/bin/python3", "-IB", "-", str(directory), name,
             str(uid), str(mode), str(limit)], user=uid, group=account.pw_gid, extra_groups=[],
            input=(HERE/"collector/files.py").read_bytes(), pass_fds=(directory,), env={}, cwd="/",
            capture_output=True, check=True, timeout=5).stdout
    finally:
        os.close(directory)


def database_container(short):
    state = json.loads(checked_file(ETC, "inventory.json", 0, 0o600))
    unit = "infrensic-" + short
    main = int(unit_value(unit, "MainPID"))
    obj = runtime.inspect(state, "container", unit)
    if obj is None:
        raise ValueError(f"Check the missing database container {unit}.")
    ident = obj["Id"]
    image = "postgres" if short == "postgres" else "clickhouse/clickhouse-server"
    if (main <= 0 or not re.fullmatch("[0-9a-f]{64}", ident)
            or not Path(f"/proc/{main}/exe").samefile(runtime.prefix(runtime.recorded(state))[0])
            or runtime.labels(obj, "container").get("org.infrensic.install") != state["install_id"]
            or not runtime.pinned(state, obj, state["images"][image])
            or not obj["State"]["Running"] or obj["HostConfig"]["CgroupParent"] != "infrensic.slice"):
        raise ValueError(f"Check the PID, image and installation label of {unit}.")
    obj["runtime"] = runtime.recorded(state)
    return obj


def socket_address(addr, ipv6):
    ip = ipaddress.IPv4Address(addr[0])
    raw = (ipaddress.IPv6Address("::ffff:" + str(ip)) if ipv6 else ip).packed
    # Linux tcp and tcp6 print each native 32-bit word separately.
    return "".join(f"{int.from_bytes(raw[i:i+4], sys.byteorder):08X}" for i in range(0, len(raw), 4)) + f":{addr[1]:04X}"


def owns_connection(proc, sock):
    for table in ("tcp", "tcp6"):
        peer = socket_address(sock.getpeername(), table == "tcp6")
        client = socket_address(sock.getsockname(), table == "tcp6")
        rows = (proc/"net"/table).read_text().splitlines()[1:]
        inodes = {"socket:[" + fields[9] + "]" for fields in map(str.split, rows)
                  if fields[1:4] == [peer, client, "01"] and fields[9] != "0"}
        if inodes:
            for fd in (proc/"fd").iterdir():
                try:
                    if os.readlink(fd) in inodes:
                        return True
                except FileNotFoundError:
                    continue
    return False


def database_group(database):
    pid = int(database["State"]["Pid"])
    group = (Path("/proc")/str(pid)/"cgroup").read_text().strip()
    scope = "/infrensic.slice/" + runtime.scope(database, database["Id"])
    if not group.startswith("0::"):
        raise PermissionError("The database PID is outside the installed cgroup.")
    path = Path(group[3:])
    if not path.is_relative_to(scope):
        raise PermissionError("The database PID is outside the installed cgroup.")
    return Path("/sys/fs/cgroup") / path.relative_to("/")


def identify_peer(sock, database=None):
    if database:
        group = database_group(database)
        processes = [Path("/proc")/str(int(pid)) for pid in (group/"cgroup.procs").read_text().split()]
        processes = [p for p in processes if (p/"exe").readlink().name == "clickhouse"]
    else:
        pid = int(unit_value("infrensic-server.service", "MainPID"))
        proc = Path("/proc")/str(pid)
        processes = [proc] if pid > 0 and (proc/"exe").samefile(CURRENT/"bin/infr-server") else []
    # The handshake can complete a moment before accept(). Check the reciprocal
    # established socket, including its ephemeral port, on this very connection.
    deadline = time.monotonic() + 1
    while processes:
        for proc in processes:
            if owns_connection(proc, sock):
                if database:
                    if (proc/"cgroup").read_text().strip() == "0::/" + str(group.relative_to("/sys/fs/cgroup")):
                        return
                elif unit_value("infrensic-server.service", "MainPID") == str(pid):
                    return
        if time.monotonic() >= deadline:
            break
        time.sleep(.01)
    raise PermissionError("The expected service PID does not own this connection. Check the unit and listener.")


def http_read(port, method, path, headers=None, body=None, database=None):
    host = database["NetworkSettings"]["Networks"]["infrensic"]["IPAddress"] if database else "127.0.0.1"
    if database:
        host = str(ipaddress.IPv4Address(host))
    con = http.client.HTTPConnection(host, port, timeout=12)
    try:
        if headers:
            con.connect()
            con.auto_open = False
            identify_peer(con.sock, database)
        con.request(method, path, body=body, headers=headers or {})
        response = con.getresponse()
        return response.status, response.read()
    finally:
        con.close()


def sql(query):
    # The socket authenticates the image's postgres UID. Run the query with
    # application privileges. No password crosses the container boundary.
    obj = database_container("postgres")
    return output(*runtime.command(obj, "exec", "-i", "-u", "postgres", obj["Id"], "psql", "-XqAt",
                  "-v", "ON_ERROR_STOP=1", "-h", "/var/run/postgresql", "-d", "infrensic"),
                  data=b"SET ROLE infrensic;\n" + query.encode() + b"\n")


def ch(query):
    key = checked_file(ETC, "credentials/clickhouse", 0, 0o600, 128).decode().strip()
    status, body = http_read(19124, "POST", "/", {"X-ClickHouse-Key": key},
                             query + " SETTINGS readonly=1, max_threads=1, max_execution_time=10",
                             database=database_container("clickhouse"))
    if status != 200:
        raise ValueError("ClickHouse read refused")
    return body.decode().strip()


def unit_value(name, prop):
    return output("systemctl", "show", "-p", prop, "--value", name)


def unit_state(name):
    return unit_value(name, "ActiveState")


def store_running(report, short, name, port):
    unit = "infrensic-" + short
    state = unit_state(unit)
    if state != "active":
        report.say(f"{name} is stopped ({state}). Run sudo systemctl start {unit}.", 1)
        return False
    try:
        tcp("127.0.0.1", port)
    except OSError:
        report.say(f"{name} does not answer on 127.0.0.1:{port}. Check the unit's published port.", 1)
        return False
    report.say(f"{name} listens on 127.0.0.1:{port}.")
    return True


def schema(report, short):
    if short == "postgres":
        name = "PostgreSQL"
        expected = "infrensic receipt layout 4"
        observed = sql("SELECT obj_description(to_regprocedure('infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint,bigint)'), 'pg_proc');")
    else:
        name = "ClickHouse"
        expected = "5\tinfrensic store schema 6"
        observed = ch("SELECT count(),anyIf(comment,name='infrensic_records') FROM system.tables "
                      "WHERE database=currentDatabase() AND name IN ('infrensic_records','metric_samples','app_points','app_logs','app_spans')")
    if observed != expected:
        report.say(f"{name} schema differs from this release. Check the server's storage startup log before restoring.", 1)
        return False
    report.say(f"{name} authenticated. Schema {observed.replace(chr(9), ' tables, ')}.")
    return True


def disk_result(report, used, free, budget):
    problem = used * 5 >= budget * 4 or free <= 0
    words = f"Data occupies {used:,} bytes of its {budget:,}-byte budget. The filesystem has {free:,} bytes free."
    report.say(words + (" Free space or extend the data disk." if problem else ""), int(problem))


def restart_result(report, restarts, killed, failed=False):
    if failed:
        report.say(f"The server's last invocation failed at its memory limit ({restarts} restarts). "
                   "Check journalctl -u infrensic-server and start the unit.", 1)
    elif killed:
        report.say(f"Earlier this boot the server hit its memory limit ({killed} OOM events, {restarts} restarts).")
    else:
        report.say(f"Server restarts {restarts}. No server OOM kill recorded this boot.")


def restarts(report):
    name = "infrensic-server.service"
    events = output("journalctl", "-b", "--quiet", "-o", "cat",
                    "MESSAGE_ID=fe6faa94e7774663a0da52717891d8ef", "UNIT=" + name)
    oom = unit_value(name, "Result") == "oom-kill"
    restart_result(report, int(unit_value(name, "NRestarts")), max(len(events.splitlines()), int(oom)),
                   oom and unit_state(name) != "active")


def limits(report, short):
    name = "infrensic-" + short
    expected_mem, expected_cpu = {"agent": (256 << 20, .25), "server": (2 * GIB, 1),
                                  "clickhouse": (2 * GIB, 2), "postgres": (512 << 20, 1)}[short]
    if short in ("postgres", "clickhouse"):
        group = database_group(database_container(short))
    else:
        pid = unit_value(name, "MainPID")
        group = Path("/sys/fs/cgroup") / (Path("/proc") / str(int(pid)) / "cgroup").read_text().split("0::")[1].strip().lstrip("/")
    quota, period = (group / "cpu.max").read_text().split()
    cpu = "unlimited" if quota == "max" else float(quota) / int(period)
    mem = (group / "memory.max").read_text().strip()
    ok = mem == str(expected_mem) and cpu == expected_cpu and Path("/sys/fs/cgroup/infrensic.slice") in group.parents
    msg = f"{short} memory.max {mem} bytes (plan {expected_mem}), CPU {cpu} (plan {expected_cpu})."
    if short == "server":
        high = (group / "memory.high").read_text().strip()
        ok &= high == str(1536 << 20)
        msg += f" memory.high {high} (plan {1536 << 20})."
    report.say(msg + ("" if ok else f" Restore the installed {name} resource settings."), int(not ok))


def slice_limits(report):
    path = Path("/sys/fs/cgroup/infrensic.slice")
    cpu, period = (path / "cpu.max").read_text().split()
    swap = (path / "memory.swap.max").read_text().strip()
    ok = cpu != "max" and int(cpu) == 3 * int(period) and swap == "0"
    report.say(f"Shared slice CPU {cpu}/{period} (plan 3 cores), swap {swap} (plan 0)." +
               ("" if ok else " Restore the installed infrensic.slice."), int(not ok))


def tls_listener(report, role, address, name):
    host, port = address.rsplit(":", 1)
    ca = checked_file(DATA, "server/ca.pem", pwd.getpwnam("infrensic").pw_uid, 0o644)
    ctx = ssl.create_default_context(cadata=ca.decode("ascii"))
    try:
        with socket.create_connection((host.strip("[]"), int(port)), timeout=3) as sock:
            with ctx.wrap_socket(sock, server_hostname=name) as tls:
                cert = tls.getpeercert()
    except ssl.SSLCertVerificationError:
        report.say(f"{role} certificate failed verification for {name}. Check its name, CA and expiry.", 1)
        return False
    except OSError:
        report.say(f"{role} listener {address} cannot be reached. Check the server unit and its listen address.", 1)
        return False
    names = ", ".join(dict.fromkeys(v for _, v in cert["subjectAltName"]))
    report.say(f"{role} listens on {address}. Certificate names {names}, expires {cert['notAfter']}.")
    return True


def collector_result(report, result):
    report.say(mirror.MESSAGES.get(result, "Could not run the collector-side check. Check its unit and credentials."),
               0 if result == 0 else 5 if result == 15 or result not in mirror.MESSAGES else 1)
    return result == 0


def systemd_collector(report, unit, project):
    # Only the published example identifies these two files and this endpoint. For
    # a container or pod the collector-side probe is run in its namespace by its owner.
    pid = int(unit_value(unit, "MainPID") or 0)
    if not pid:
        if unit_value(unit, "LoadState") != "not-found":
            report.say(f"The collector unit {unit} is stopped. Start it and send a request.", 1)
            return False
        report.say("Could not check the collector path on this host. Give --collector-pid for a local container or pod, or run collector/check.py on its host.", 5)
        return True
    creds = "/run/credentials/" + unit
    return collector_process(report, project, pid, [(creds + "/infr-ca", creds + "/infr-token")])


def collector_process(report, project, pid, mounted):
    # procfs directory handles stay with the sampled process across PID reuse.
    with ExitStack() as opened:
        def pin(path):
            fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
            opened.callback(os.close, fd)
            return fd
        proc = Path("/proc/self/fd") / str(pin(Path("/proc")/str(pid)))
        root = os.open(proc/"root", os.O_PATH | os.O_DIRECTORY)
        opened.callback(os.close, root)
        net = os.open(proc/"ns/net", os.O_RDONLY)
        opened.callback(os.close, net)
        env = dict(item.split(b"=", 1) for item in (proc/"environ").read_bytes().split(b"\0") if b"=" in item)
        paths = (env.get(b"INFR_CA_FILE", b"").decode(), env.get(b"INFR_TOKEN_FILE", b"").decode())
        if paths not in mounted:
            return collector_result(report, 15)
        endpoint = env.get(b"INFR_OTLP_ENDPOINT", b"").decode()
        if not re.fullmatch(r"https://[A-Za-z0-9.\[\]:-]+", endpoint):
            return collector_result(report, 16)
        status = dict(row.split(":", 1) for row in (proc/"status").read_text().splitlines() if ":" in row)
        uid, gid = (int(status[k].split()[3]) for k in ("Uid", "Gid"))
        if uid == 0:
            report.say("The collector runs as root. Use an unprivileged collector account for a mounted credential check.", 5)
            return False
        groups = [int(g) for g in status["Groups"].split()]
        result = subprocess.run(["/usr/bin/python3", "-IB", HERE/"collector/files.py", "--collector",
                                 str(root), *(p.lstrip("/") for p in paths)], pass_fds=(root,),
                                user=uid, group=gid, extra_groups=groups, cwd="/", env={},
                                capture_output=True, timeout=5)
        if result.returncode:
            return collector_result(report, 15)
        ca_hash, digest = result.stdout.decode("ascii").split()
        authority = checked_file(DATA, "server/ca.pem", pwd.getpwnam("infrensic").pw_uid, 0o644)
        if ca_hash != hashlib.sha256(authority).hexdigest():
            return collector_result(report, 11)
        command = ["/usr/bin/python3", "-IB", HERE/"collector/check.py", "--listener", endpoint, "-"]
        run_as = dict(user=uid, group=gid, extra_groups=groups)
        if not os.path.samestat(os.fstat(net), os.stat("/proc/self/ns/net")):
            command = ["/usr/bin/nsenter", "--net=/proc/self/fd/" + str(net), "--setgid", str(gid),
                       "--setuid", str(uid), "--", *command]
            run_as = {}
        result = subprocess.run(command, input=authority, pass_fds=(net,), cwd="/", env={},
                                capture_output=True, timeout=10, **run_as)
        if result.returncode:
            return collector_result(report, result.returncode)
    if not re.fullmatch("[a-f0-9]{64}", digest):
        return collector_result(report, 15)
    live = sql(f"SELECT hash FROM ingest_token WHERE tenant='default' AND project='{project}' AND NOT revoked;")
    if digest not in live.splitlines():
        return collector_result(report, 13)
    report.say("The collector can reach the verified OTLP listener. Its mounted token is live for this project.")
    return True


def agent_identity(report, state):
    producer = state["producer"]
    if not re.fullmatch("[0-9a-f]{32}", producer):
        raise ValueError("invalid inventory producer")
    identity = DATA / "agent/identity"
    cert = json.loads((identity / "certificate.json").read_bytes())
    registered = sql(f"SELECT cert_ends_s FROM producer WHERE tenant='default' AND producer='{producer}';")
    if (not registered or int(registered) < time.time() or cert["ends_s"] < time.time() or cert["producer"] != producer
            or (identity / "producer-id").read_text().strip() != producer):
        report.say("The host agent identity is missing, expired or differs from its enrolment. Re-enrol with its key and a new ticket.", 1)
        return
    report.say(f"Host agent {producer} enrolled, certificate expires {utc(cert['ends_s'])}.")


def reading(report, label, observed, now, action, stale=1):
    if not observed:
        report.say(f"{label} time is unknown. {action}", 5)
    elif observed > now:
        report.say(f"{label} is dated in the future at {utc(observed / 1e9)}. Check the host clock.", 5)
    elif now - observed > 300 * 10**9:
        report.say(f"{label} was {utc(observed / 1e9)}, over five minutes ago. {action}", stale)
    else:
        report.say(f"{label} was {utc(observed / 1e9)}.")


def acknowledgements(report, producer):
    if not re.fullmatch("[0-9a-f]{32}", producer):
        raise ValueError("Invalid producer ID.")
    rows = sql(f"""SELECT r.epoch,s.stream,max(s.last_seq) FROM
        (SELECT * FROM run_roster WHERE tenant='default' AND producer='{producer}' ORDER BY first_k DESC LIMIT 1) r
        JOIN stored_range s USING(tenant,producer,epoch) GROUP BY r.epoch,s.stream ORDER BY s.stream;""")
    tables = {"records": "infrensic_records", "samples": "metric_samples"}
    seen = set()
    for line in rows.splitlines():
        epoch, stream, seq = line.split("|")
        if not re.fullmatch("[0-9a-f]{32}", epoch) or stream not in tables:
            raise ValueError("Unrecognised run or stream.")
        seen.add(stream)
        # Match the acknowledged sequence itself. A more recent unacknowledged
        # insert, or a fresh sample from another run, cannot establish progress.
        wall = int(ch(f"SELECT max(wall_ns) FROM {tables[stream]} WHERE tenant='default' AND "
                      f"producer='{producer}' AND epoch='{epoch}' AND seq={int(seq)}"))
        reading(report, f"Last acknowledged {stream} sequence {int(seq)} in run {epoch} for {producer}",
                wall, time.time_ns(), "Check the agent journal and spools.")
    for stream in sorted(tables.keys() - seen):
        report.say(f"No {stream} acknowledgement reading for {producer} in its latest run. Check its spools.", 5)


def observation(report, producer, api):
    status, body = api("/v1/producers")
    if status != 200:
        raise ValueError("coverage read refused")
    answer = json.loads(body)
    host = next((h for h in answer["producers"] if h["producer"] == producer), None)
    if not host or not host.get("records"):
        report.say(f"Coverage of {producer} is unknown at V {answer['at']}, K {answer['k']}. Check agent delivery.", 5)
        return
    caps = host["capabilities"]
    incomplete = [c["name"] for c in caps if c["state"] in ("degraded", "expected_missing")]
    denied = [c["name"] for c in caps if c["state"] == "degraded" and
              any(w in (c["reason"] or "").lower() for w in ("permission denied", "operation not permitted"))]
    words = f"Agent coverage at V {answer['at']}, K {answer['k']}: {host['coverage']}."
    if incomplete:
        words += " Partial observation of " + ", ".join(incomplete) + "."
    if denied:
        words += " Permission denied for " + ", ".join(denied) + ". Check the agent unit privileges and kernel journal."
    elif host["coverage"] != "Yes":
        words += " Check the agent journal and its delivery to the gateway."
    report.say(words, int(bool(denied) or host["coverage"] != "Yes"))
    spools = [DATA / "agent" / n for n in ("spool", "spool-samples")]
    used = sum(int(row.split()[0]) for row in output("du", "-s", "-B1", *spools).splitlines())
    budget = 256 << 20
    full = used >= budget * .8
    report.say(f"Agent spools occupy {used:,} bytes of {budget:,}." +
               (" Check delivery to the gateway before the spool fills." if full else ""), int(full))


def project_read(report, project, api, delivery):
    path = "/v1/projects/" + project
    status, body = api(path + "/state")
    if status == 404:
        report.say(f"No project named {project}. Check its name with infr projects.", 1)
        return
    if status != 200:
        raise ValueError("project state unavailable")
    state = json.loads(body)
    version = int(state["version"])
    starter = state["starter"]
    report.say(f"Project {project} version {version}, landing {state['landing']}. " +
               (f"The generator owns it ({starter['made']})." if starter else "The generator does not own it."))
    def get(route):
        status, body = api(route)
        if status != 200:
            raise ValueError("project read unavailable")
        return json.loads(body)
    clock = get("/v1/now?" + urlencode({"project": project}))
    if clock["project"]["version"] != version:
        raise ValueError("project changed during the read")
    v, k = int(clock["v"]), int(clock["k"])
    query = urlencode(dict(project=project, project_version=version, k=k, to=v, **{"from": max(0, v-3600*10**9)}))
    placed = get("/v1/app/sources?" + query)["sources"]
    report.say(f"Sources in the hour ending {utc(v / 1e9)}, V {v}, K {k}, project version {version}.")
    for item in placed:
        source = item["source"]
        report.say(f"{source['service']} from sender {source['sender_id']}, source {source['source_id']}, "
                   f"part {item['part'] or '(unclaimed)'} ({', '.join(source['signals'])}).")
    rows = sql(f"SELECT DISTINCT ON (sender) sender,name,scope,revoked FROM ingest_token WHERE tenant='default' AND project='{project}' ORDER BY sender,revoked;")
    senders = []
    for row in rows.splitlines():
        ident, name, scope, revoked = row.split("|")
        if not re.fullmatch("[0-9a-f]{32}", ident):
            raise ValueError("invalid sender")
        if revoked == "f":
            senders.append("'" + ident + "'")
        report.say(f"Sender {name} ({ident}), scope {scope or 'project only'}, token {'revoked' if revoked == 't' else 'live'}.")
    if not state["tokens"]:
        if delivery:
            report.say("This project has no live ingest token. Issue a project token and reload the collector.", 1)
        return
    if not senders:
        raise ValueError("sender directory changed")
    # Use receive time, independent of the app clock. Respect the published cut
    # and the positions the writer made void during recovery.
    void = sql(f"SELECT first_k,last_k FROM void_range WHERE tenant='default' AND first_k <= {k};")
    visible = "".join(f" AND NOT (k BETWEEN {int(a)} AND {int(b)})" for a, b in (r.split("|") for r in void.splitlines()))
    any_received = False
    for signal, table in (("metrics", "app_points"), ("logs", "app_logs"), ("traces", "app_spans")):
        received = int(ch(f"SELECT max(received_ns) FROM {table} WHERE tenant='default' AND "
                          f"producer IN ({','.join(senders)}) AND k<={k}" + visible))
        if received:
            any_received = True
            if delivery:
                # The agent sends all the time; an app may be idle. An old arrival leaves
                # current delivery not known rather than failed.
                reading(report, f"Last {signal} arrival for {project}", received, time.time_ns(),
                        f"Whether {signal} still arrive is not known. Send a known request and rerun.", 5)
            else:
                report.say(f"Last {signal} arrival for {project} was {utc(received / 1e9)}.")
        elif delivery:
            report.say(f"No {signal} have arrived for {project}. Add otlphttp/infrensic to the {signal} pipeline and send a request.", 1)
    if not placed and delivery and any_received:
        report.say("Telemetry arrived but no source is visible in the project window. Check the app timestamps and service.name.", 1)
    if placed and all(item["part"] is None for item in placed):
        report.say("No source matched a project part. Use the service.name shown by infr discover in the project settings.", 1)


def owner_config_sha256(state):
    # Releases before the receipt recorded this hash wrote exactly this configuration.
    login = Path(state["owner_dir"])/"console.token"
    config = f'url = "http://127.0.0.1:7480"\ntoken_file = "{login}"\n'
    return state.get("owner_config_sha256", hashlib.sha256(config.encode()).hexdigest())


def installed(report, args):
    state = json.loads(checked_file(ETC, "inventory.json", 0, 0o600))
    if not state["complete"] or state.get("role") == "agent":
        report.say("Run doctor on the server after install server completes.", 5)
        return
    settings = state["settings"]
    build = (CURRENT / "BUILD").read_text().strip()
    report.say(f"Installed release {build}.")
    used = report.check("allocated data bytes", lambda: int(output("du", "-sx", "-B1", DATA, timeout=60).split()[0]))
    if used is not None:
        disk_result(report, used, shutil.disk_usage(DATA).free, int(state["data_budget_bytes"]))
    report.check("the shared slice", slice_limits, report)
    stores = {}
    for short, label, port in (("postgres", "PostgreSQL", 15432), ("clickhouse", "ClickHouse", 19124)):
        running = report.check(label, store_running, report, short, label, port)
        if running:
            report.check(label + " limits", limits, report, short)
        stores[short] = running and report.check(label + " authentication and schema", schema, report, short)
    report.check("server restarts", restarts, report)
    maintenance = (CURRENT.parent/"maintenance").is_file() and not args.project
    if maintenance:
        report.say("Storage maintenance has paused writes. Checking server readiness. "
                   "Run doctor after reopening to measure current agent delivery and coverage.")
    active_agent = unit_state("infrensic-agent") == "active"
    if not active_agent and not maintenance:
        report.say("Host observation is stopped. To resume, run sudo systemctl enable --now infrensic-agent.", 1)
    elif active_agent:
        report.check("the agent limits", limits, report, "agent")
        if stores["postgres"]:
            report.check("the enrolled producer", agent_identity, report, state)
            if stores["clickhouse"] and not maintenance:
                report.check("recent host acknowledgements", acknowledgements, report, state["producer"])
    if unit_state("infrensic-server") != "active":
        report.say("The server is stopped. Check journalctl -u infrensic-server and start its unit.", 1)
        return
    report.check("server limits", limits, report, "server")
    otlp = None
    for role, default in (("gateway", 7443), ("otlp", 4318)):
        healthy = report.check(role, tls_listener, report, role.upper(), settings.get(role+"_listen", f"127.0.0.1:{default}"),
                               settings.get(role+"_name", "127.0.0.1"))
        if role == "otlp":
            otlp = healthy
    try:
        status, page = http_read(7480, "GET", "/")
    except OSError:
        report.say("Page and API listener 127.0.0.1:7480 is unreachable. Check the server unit.", 1)
        return
    good = status == 200 and f'data-build="{build}"'.encode() in page and build == settings["build"]
    report.say(f"Page and API listen on 127.0.0.1:7480. " +
               (f"Page build {build} matches." if good else "Page build differs. Restore the matching release and page."), int(not good))
    if not all(stores.values()):
        return
    # Use the named login on the pinned API connection for every read.
    owner = pwd.getpwnam(settings["owner"])
    if owner.pw_uid != settings["owner_uid"] or owner.pw_dir != settings["home"]:
        raise ValueError("Check the installed owner account against the inventory.")
    folder = Path(owner.pw_dir.lstrip("/")) / ".config/infrensic"
    config = checked_file("/", folder/"infr.toml", owner.pw_uid, 0o600)
    if hashlib.sha256(config).hexdigest() != owner_config_sha256(state):
        report.say("The owner CLI configuration differs from the install receipt. Check its URL and token file.", 1)
        return
    api_token = checked_file("/", folder/"console.token", owner.pw_uid, 0o600, 1024).decode().strip()
    def api(path):
        return http_read(7480, "GET", path, {"Authorization": "Bearer " + api_token})
    if api("/v1/projects")[0] != 200:
        report.say("The installed owner's authenticated API read failed. Check the console token file.", 1)
        return
    report.say("The owner's login authenticated a project list.")
    if active_agent and not maintenance:
        report.check("agent coverage and spools", observation, report, state["producer"], api)
    if args.project:
        delivery = otlp
        if otlp and args.collector_pid is not None:
            mounts = [("/infrensic/ca.pem", "/infrensic/ingest.token"), ("/infrensic-mirror/ca.pem", "/infrensic-mirror/ingest.token")]
            delivery = report.check("the collector namespace", collector_process, report, args.project, args.collector_pid, mounts)
        elif otlp and args.project == state["project"]:
            delivery = report.check("the collector's mounted files and network", systemd_collector, report, args.collector_unit, args.project)
        report.check("project senders, arrivals and sources", project_read, report, args.project, api, delivery)


def main():
    parser = argparse.ArgumentParser(prog="infr doctor")
    parser.add_argument("--project")
    parser.add_argument("--collector-unit", default="otelcol-contrib.service")
    parser.add_argument("--collector-pid", type=int)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    report = Report()
    if args.project and not re.fullmatch("[a-z0-9][a-z0-9-]{0,62}", args.project):
        report.say("Use the project name listed by infr projects.", 1)
    elif not re.fullmatch(r"[a-zA-Z0-9@_.-]+\.service", args.collector_unit):
        report.say("Give the systemd collector's service unit name.", 1)
    elif os.geteuid() != 0:
        report.say("Permission needed to check the installed credentials, stores and service limits. Run sudo infr doctor on the server.", 5)
    else:
        os.environ.update(PATH="/usr/sbin:/usr/bin:/sbin:/bin", DOCKER_HOST="unix:///run/docker.sock", LC_ALL="C")
        report.check("the server installation", installed, report, args)
    if args.json:
        print(json.dumps(dict(exit=report.status, checks=report.rows)))
    else:
        for row in report.rows:
            print({0: "OK", 1: "Problem", 5: "Unknown"}[row["status"]], row["message"])
    return report.status


if __name__ == "__main__":
    sys.exit(main())
