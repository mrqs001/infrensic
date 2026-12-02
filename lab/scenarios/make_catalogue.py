# Writes the catalogue's scenario files. The files are what the lab reads. This script exists so
# that a change to one kind of fault reaches every scenario that uses it.
# usage: python3 -I lab/scenarios/make_catalogue.py lab/scenarios/systemd-shop
import sys, os, json
out = sys.argv[1]
HOST = {"front": "shop-front", "mid": "shop-mid", "back": "shop-back"}
EXEC = {
    "front": "/usr/local/bin/infr-lab traffic serve --name front --instance front-1 --listen 0.0.0.0:7001 --upstream http://10.77.0.32:7002 --access-log /var/log/shop/front.access.log",
    "mid": "/usr/local/bin/infr-lab traffic serve --name mid --instance mid-1 --listen 10.77.0.32:7002 --upstream http://10.77.0.33:7003",
    "back": "/usr/local/bin/infr-lab traffic serve --name back --instance back-1 --listen 10.77.0.33:7003 --access-log /srv/back/access.log",
}
NIC = 'dev=$(ip -o route get 10.77.0.1 | sed "s/.* dev \\([^ ]*\\).*/\\1/")'

def s(text):
    return "'" + text + "'" if "'" not in text and "\n" not in text else json.dumps(text)
def arr(items):
    return "[" + ", ".join(s(i) for i in items) + "]"
def sh(script):
    return ["sh", "-c", script]

def action(table, entity, host, start, stop, probe, comment, expires=900):
    lines = [f"[[{table}]]", f'entity = "{entity}"', f"probe = {arr(probe)}", f"expires_s = {expires}", "", f"[{table}.mechanism]", 'kind = "node-shell"', f'host = "{host}"']
    if comment:
        lines.append(f"# {comment}")
    lines += [f"start = {arr(start)}", f"stop = {arr(stop)}", ""]
    return "\n".join(lines)

def dropin_dir(unit):
    return f"/etc/systemd/system/{unit}.service.d"

def kill(svc, table="faults"):
    d = dropin_dir(svc)
    return action(table, svc, HOST[svc],
        sh(f'mkdir -p {d} && printf "[Service]\\nRestart=no\\n" > {d}/10-restart.conf && systemctl daemon-reload && systemctl kill --signal=KILL {svc}'),
        sh(f"rm -rf {d} && systemctl daemon-reload && systemctl reset-failed {svc}; systemctl start {svc}"),
        sh(f"systemctl is-active {svc}; true"),
        "A drop-in turns restarts off, so the kill holds for the whole fault window.")

def release(svc, command, comment, table="faults"):
    d = dropin_dir(svc)
    return action(table, svc, HOST[svc],
        sh(f'mkdir -p {d} && printf "[Service]\\nExecStart=\\nExecStart={command}\\n" > {d}/20-release.conf && systemctl daemon-reload && systemctl restart {svc}'),
        sh(f"rm -rf {d} && systemctl daemon-reload && systemctl restart {svc}"),
        sh(f"systemctl cat {svc} | sha256sum"), comment)

def netem(svc, what, table="faults"):
    host = HOST[svc]
    return action(table, f"node/{host}", host,
        sh(f'{NIC}; tc qdisc add dev "$dev" root netem {what}'),
        sh(f'{NIC}; tc qdisc del dev "$dev" root'),
        sh("tc qdisc show | grep -c netem; true"),
        "On the lab network's interface only. The guest's management interface is untouched.")

def cpu(svc, table="faults"):
    host = HOST[svc]
    return action(table, f"node/{host}", host,
        sh('for i in 1 2 3 4 5 6 7 8; do systemd-run -q --unit=reindex-$i --nice=-10 sh -c "while :; do :; done"; done'),
        sh('systemctl stop "reindex-*.service"; true'),
        # Counts every loop, so one left running after the stop is seen.
        sh('systemctl list-units --no-legend --state=active "reindex-*.service" | wc -l'),
        "Eight busy loops at a higher priority than the service, on a guest with two CPUs.")

def disk_full(table="faults"):
    return action(table, "back", "shop-back",
        sh("mountpoint -q /srv/back || exit 1; dd if=/dev/zero of=/srv/back/.cache.bin bs=1M 2>/dev/null; true"),
        ["rm", "-f", "/srv/back/.cache.bin"],
        sh('if [ -e /srv/back/.cache.bin ] && [ "$(df --output=avail /srv/back | tail -1)" -lt 64 ]; then echo full; else echo free; fi'),
        "Fills the 64 MB filesystem that holds back's access log, and refuses when that filesystem is not mounted: the same path would then be the guest's root disk. The probe reads full only when no space is left.")

def benign(entity, host, unit, restart, comment):
    d = dropin_dir(unit)
    again = f" && systemctl restart {unit}" if restart else ""
    return action("distractors", entity, host,
        sh(f'mkdir -p {d} && printf "[Service]\\nEnvironment=TZ=UTC\\n" > {d}/30-env.conf && systemctl daemon-reload{again}'),
        sh(f"rm -rf {d} && systemctl daemon-reload{again}"),
        sh(f"systemctl cat {unit} | sha256sum"), comment)

VERSIONS = {"disk-full": 2, "compound-b": 2, "cpu-back": 2, "cpu-front": 2}

def scenario(sid, split, about, causes, body, control=False, observed=True):
    lines = [f"# {about}", f'id = "{sid}"', f"version = {VERSIONS.get(sid, 1)}", 'target = "systemd-shop"', f'split = "{split}"']
    if control:
        lines.append("is_control = true")
    if not observed:
        lines.append("observed = false")
    lines.append("")
    for entity, cause_type in causes:
        lines += ["[[causes]]", f'entity = "{entity}"', f'cause_type = "{cause_type}"', ""]
    text = "\n".join(lines) + "\n" + "\n".join(body)
    open(os.path.join(out, sid + ".toml"), "w").write(text.rstrip("\n") + "\n")

slow = lambda svc: release(svc, EXEC[svc] + " --latency-ms 400", "A new release of the same service that answers 400 ms slower.")
flaky = lambda svc: release(svc, EXEC[svc] + " --fail-rate 0.3", "A setting that makes three requests in ten fail.")
node = lambda svc: f"node/{HOST[svc]}"

for svc, split in [("back", "dev"), ("front", "sealed"), ("mid", "dev")]:
    scenario(f"kill-{svc}", split, f"The {svc} service is killed and kept from restarting.", [(svc, "process-killed")], [kill(svc)])
for svc, split in [("back", "dev"), ("mid", "sealed")]:
    scenario(f"net-delay-{svc}", split, f"Every packet {svc}'s host sends on the lab network is held for 200 ms.", [(node(svc), "network-delay")], [netem(svc, "delay 200ms")])
scenario("net-loss-mid", "sealed", "mid's host drops three packets in ten on the lab network.", [(node("mid"), "network-loss")], [netem("mid", "loss 30%")])
for svc, split in [("back", "dev"), ("front", "sealed")]:
    scenario(f"cpu-{svc}", split, f"Runaway processes take the CPUs of {svc}'s host.", [(node(svc), "resource-cpu")], [cpu(svc)])
scenario("disk-full", "dev", "The filesystem back writes to is full.", [("back", "resource-disk")], [disk_full()])
for svc, split in [("back", "dev"), ("mid", "sealed")]:
    scenario(f"bad-deploy-{svc}", split, f"A slow release of {svc} is rolled out.", [(svc, "bad-deploy")], [slow(svc)])
for svc, split in [("front", "dev"), ("mid", "sealed")]:
    scenario(f"bad-config-{svc}", split, f"{svc} is restarted with a setting that makes it fail some requests.", [(svc, "bad-config")], [flaky(svc)])
scenario("bad-upstream", "sealed", "front is restarted with its upstream address pointing at a port nothing listens on.", [("front", "bad-config")],
    [release("front", EXEC["front"].replace("http://10.77.0.32:7002", "http://10.77.0.32:7999"), "The upstream port is one nothing listens on.")])
scenario("compound-a", "dev", "Two things at once on different hosts: a slow release of mid, and front failing some requests.",
    [("mid", "bad-deploy"), ("front", "bad-config")], [slow("mid"), flaky("front")])
scenario("compound-b", "sealed", "Two things at once on different hosts: back's disk is full, and mid's host drops packets.",
    [("back", "resource-disk"), (node("mid"), "network-loss")], [disk_full(), netem("mid", "loss 30%")])
scenario("distract-a", "dev", "mid fails some requests. Around the same time back gets a harmless setting and a restart.",
    [("mid", "bad-config")], [flaky("mid"), benign("back", "shop-back", "back", True, "A setting that changes nothing, and a restart. Not the cause.")])
scenario("distract-b", "sealed", "back's host delays its packets. Around the same time front gets a harmless setting and a restart.",
    [(node("back"), "network-delay")], [netem("back", "delay 200ms"), benign("front", "shop-front", "front", True, "A setting that changes nothing, and a restart. Not the cause.")])
scenario("unobserved-mid", "dev", "mid is killed on a host whose agent, scraper and watcher are down. Nothing on that host reports.",
    [("mid", "process-killed")], [kill("mid")], observed=False)
scenario("control-quiet-1", "dev", "Nothing is injected.", [], [], control=True)
scenario("control-quiet-2", "sealed", "Nothing is injected.", [], [], control=True)
scenario("control-benign-cron", "dev", "Nothing goes wrong. The job scheduler on mid's host gets a harmless setting and a restart.", [],
    [benign("node/shop-mid", "shop-mid", "cron", True, "A setting that changes nothing, and a restart of a unit no request depends on.")], control=True)
scenario("control-benign-dropin", "sealed", "Nothing goes wrong. front gets a harmless setting that takes effect at its next restart.", [],
    [benign("front", "shop-front", "front", False, "A drop-in the service has not picked up. The change watcher sees it.")], control=True)
