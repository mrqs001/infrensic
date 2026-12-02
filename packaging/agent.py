"""Issue a private ticket on the server or install just the observer on the next host."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import stat
import secrets
import tempfile
from urllib.parse import urlsplit

import server as s


def url(name, port):
    name = name.removeprefix("[").removesuffix("]")
    return f"https://[{name}]:{port}" if ":" in name else f"https://{name}:{port}"


def gateway(value):
    # This address also goes into a systemd environment file.
    if not re.fullmatch(r"https://[a-zA-Z0-9.\[\]:-]+", value):
        raise ValueError("Give the gateway as https://HOST:PORT.")
    parts = urlsplit(value)
    if not parts.hostname or parts.port is None:
        raise ValueError("Give the gateway as https://HOST:PORT.")
    s.listener(f"127.0.0.1:{parts.port}", parts.hostname, "gateway")
    return url(parts.hostname, parts.port)


def ticket_path(path):
    if not path.is_absolute() or path.parent.resolve() != path.parent:
        s.fail("Give an absolute join file path in a private directory without symbolic links.")
    if path.parent == s.RUN:
        s.directory(s.RUN, 0o700)
    for folder in (path.parent, *path.parent.parents):
        info = folder.stat()
        if info.st_uid != 0 or info.st_mode & (0o077 if folder == path.parent else 0o022):
            s.fail("Keep the ticket in a root-only directory such as /run/infrensic.")


def join():
    parser = argparse.ArgumentParser(prog="install join")
    parser.add_argument("--to", required=True, type=Path)
    parser.add_argument("--minutes", type=int, default=10)
    args = parser.parse_args()
    state = json.loads(s.checked(s.INVENTORY))
    if not state["complete"] or state.get("role") == "agent":
        s.fail("Issue the join ticket on the installed server.")
    if not 0 <= args.minutes <= 10:
        s.fail("Choose a ticket lifetime from zero to ten minutes.")
    ticket_path(args.to)
    if s.exists(args.to):
        s.fail("The destination already exists. Choose a new join file.")
    with tempfile.TemporaryDirectory(dir=args.to.parent) as tmp:
        staged = Path(tmp) / "ticket"
        s.run(s.BIN / "infr-server", "token", "--data", s.SERVER, "--minutes", str(args.minutes),
              "--to", staged, env=s.database_env())
        os.link(staged, args.to)
        s.sync_dir(args.to.parent)
    print(f"One-use join ticket at {args.to}, valid for {args.minutes} minutes. Transfer it over authenticated SSH.")


@contextmanager
def supplied_ticket(path):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        yield None
        return
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid()
                or stat.S_IMODE(info.st_mode) != 0o600):
            s.fail("The join ticket must be a root-owned regular file with mode 0600.")
        content = source.read(256)
        if not re.fullmatch(rb"infr1-[a-f0-9]{64}-[a-f0-9]{64}\n?", content):
            s.fail("The supplied file does not contain a join ticket. Kept the file.")
        yield source, content


def install():
    parser = argparse.ArgumentParser(prog="install agent")
    parser.add_argument("--server", required=True)
    parser.add_argument("--join-file", required=True, type=Path)
    args = parser.parse_args()
    args.server = gateway(args.server)
    if not Path("/run/systemd/system").is_dir():
        s.fail("Boot this agent host with systemd as PID 1.")
    distro = platform.freedesktop_os_release()
    if (platform.machine(), distro.get("ID"), distro.get("VERSION_ID")) != ("x86_64", "ubuntu", "24.04"):
        s.fail("Use this release on x86-64 Ubuntu 24.04.")
    build = s.release_build()
    ticket_path(args.join_file)
    with supplied_ticket(args.join_file) as ticket:
        install_agent(args, build, ticket)


def install_agent(args, build, ticket):
    units = ["infrensic.slice", "infrensic-agent.service"]
    identity = s.AGENT / "identity"
    certificate = identity / "certificate.json"
    if s.exists(s.INVENTORY):
        state = json.loads(s.checked(s.INVENTORY))
        if (state.get("role"), state.get("build")) != ("agent", build):
            s.fail("This host has a different installation. Check its inventory.")
        if state["server"] != args.server:
            if state["complete"] or s.exists(certificate):
                s.fail("This agent was enrolled at another gateway. Check its inventory and the address.")
            state["server"] = args.server
            s.write(s.INVENTORY, json.dumps(state, indent=2) + "\n", replace=True)
    else:
        for path in (s.ETC, s.DATA, s.OPT, s.CLI, *(s.UNITS / n for n in units)):
            if s.exists(path):
                s.fail(f"{path} belongs to another installation. Check it before installing.")
        if ticket is None:
            s.fail("Supply a one-use ticket from install join on the server.")
        state = dict(role="agent", install_id=secrets.token_hex(16), identity_version=1, build=build, server=args.server, complete=False, units=units,
                     owned_trees=list(map(str, (s.ETC, s.DATA, s.OPT))), paths=[str(s.CLI), "/run/infrensic-install.lock"],
                     enabled_units=["multi-user.target.wants/infrensic-agent.service"],
                     release_manifest=str(s.CURRENT / "SHA256SUMS"))
        with tempfile.TemporaryDirectory(dir=s.ETC.parent) as tmp:
            seed = Path(tmp) / "infrensic"
            seed.mkdir(mode=0o700)
            s.write(seed / s.INVENTORY.name, json.dumps(state, indent=2) + "\n")
            seed.rename(s.ETC)
            s.sync_dir(s.ETC.parent)
    s.release(build)
    s.data_directory(state, 0o700)
    s.directory(s.AGENT, 0o700)
    replacing = state["complete"] and (ticket is not None or "enrolling" in state)
    if ticket is not None:
        source, content = ticket
        # Only this installer's own record of a successful enrolment lets a retry consume the file
        # without spending it again. A renewed certificate proves nothing about the ticket.
        spent = hashlib.sha256(content.strip()).hexdigest()
        if state.get("enrolled_ticket") != spent:
            with tempfile.TemporaryDirectory(dir=s.ETC) as tmp:
                imported = Path(tmp) / "ticket"
                s.write(imported, content)
                s.run(s.BIN / "infr-agent", "enrol", "--server", args.server, "--token-file", imported,
                      "--identity", identity)
            state["enrolled_ticket"] = spent
            s.write(s.INVENTORY, json.dumps(state, indent=2) + "\n", replace=True)
        source.seek(0)
        if not os.path.samestat(os.fstat(source.fileno()), args.join_file.lstat()) or source.read(256) != content:
            s.fail("Enrolment succeeded but the supplied ticket file changed. Kept the replacement.")
        args.join_file.unlink()
        s.sync_dir(args.join_file.parent)
    elif not s.exists(certificate):
        s.fail("Supply a new one-use ticket from install join on the server.")
    s.write(s.ETC / "install.env", f"AGENT_SERVER={args.server}\n")
    state.pop("enrolling", None)
    state.pop("enrolled_ticket", None)
    for name in units:
        s.write(s.UNITS / name, (s.CURRENT / "units" / name).read_bytes(), 0o644)
    s.run("systemctl", "daemon-reload")
    if replacing:
        s.run("systemctl", "restart", "infrensic-agent")
    s.enable("infrensic-agent")
    state.update(complete=True, producer=s.checked(identity / "producer-id").decode().strip())
    s.write(s.INVENTORY, json.dumps(state, indent=2) + "\n", replace=True)
    print(f"Host agent {state['producer']} sends to {args.server}. Stop observation with systemctl disable --now infrensic-agent.")
