"""Address only the local engine selected for this installation."""
from functools import lru_cache
import json
import os
from pathlib import Path
import re
import subprocess
import time


def recorded(state):
    name = state.get("runtime", "docker")
    if name not in ("docker", "podman"):
        raise ValueError("Unrecognised container runtime in the inventory.")
    return name


def prefix(name):
    if name == "docker":
        return ["/usr/bin/docker", "--host=unix:///run/docker.sock"]
    return ["/usr/bin/podman", "--remote=false", "--cgroup-manager", "systemd"]


def docker_cli():
    # Ubuntu's podman-docker installs a shell wrapper. Also exclude a symlink to Podman.
    docker, podman = Path("/usr/bin/docker"), Path("/usr/bin/podman")
    if podman.exists() and docker.samefile(podman):
        return False
    with docker.open("rb") as binary:
        return binary.read(4) == b"\x7fELF"


def available(name):
    def probe(*args):
        p = subprocess.run(list(args), capture_output=True, text=True, timeout=12)
        return p.stdout.strip() if p.returncode == 0 else ""
    try:
        if name == "docker":
            if probe("systemctl", "show", "-p", "LoadState", "--value", "docker.service") != "loaded" or not docker_cli():
                return False
            # Engine API /version identifies Docker by its Engine component even on unbranded builds.
            components = probe(*prefix(name), "version", "--format", "{{range .Server.Components}}{{println .Name}}{{end}}")
            return "Engine" in components.splitlines()
        return (os.geteuid() == 0 and
                probe(*prefix(name), "info", "--format", "{{.Host.Security.Rootless}}") == "false")
    except (OSError, subprocess.TimeoutExpired):
        return False


@lru_cache(maxsize=2)
def require(name):
    if not available(name):
        raise ValueError(f"The recorded {name} runtime is unavailable. Restore the local engine and retry.")


def choose(state=None):
    if state is not None:
        name = recorded(state)
        require(name)
        return name
    for name in ("docker", "podman"):
        if available(name):
            return name
    raise ValueError("Install Docker Engine (sudo apt-get install docker.io) or rootful Podman (sudo apt-get install podman).")


def command(state, *args):
    name = recorded(state)
    require(name)
    return [*prefix(name), *args]


def image(state, pin):
    if recorded(state) == "podman":
        repo = pin.split("@")[0]
        return ("docker.io/" if "/" in repo else "docker.io/library/") + pin
    return pin


def scope(state, ident):
    return ("libpod-" if recorded(state) == "podman" else "docker-") + ident + ".scope"


def inspect(state, kind, name):
    args = command(state, kind, "inspect", name)
    result = subprocess.run(args, capture_output=True, text=True, timeout=12)
    if result.returncode:
        if recorded(state) == "podman":
            # 'exists' distinguishes absence (1) from storage/permission failures (125).
            if subprocess.run(command(state, kind, "exists", name), capture_output=True).returncode == 1:
                return None
        elif re.search(r"no such (?:object|network|container|image)\b|network .+ not found", result.stderr, re.I):
            return None
        raise ValueError(f"Cannot establish whether {recorded(state)} {kind} {name} exists.")
    obj, = json.loads(result.stdout)
    if recorded(state) == "podman":
        if kind == "network":
            obj["Id"] = obj["id"]
            obj["Labels"] = obj.get("labels")
        elif kind == "image":
            obj["Id"] = "sha256:" + obj["Id"].removeprefix("sha256:")
    return obj


def labels(obj, kind):
    return (obj["Config"] if kind == "container" else obj).get("Labels") or {}


def pinned(state, obj, pin):
    if recorded(state) == "docker":
        return obj["Config"]["Image"] == pin
    # Podman records its resolved local name. Match the actual image ID to the locked digest.
    locked = inspect(state, "image", image(state, pin))
    return locked is not None and locked["Id"] == "sha256:" + obj["Image"].removeprefix("sha256:")


def members(state, network):
    if recorded(state) == "docker":
        return [v["Name"] for v in network["Containers"].values()]
    # Netavark network inspect has no Containers field in Podman 4.9.
    return subprocess.check_output(command(state, "ps", "-a", "--filter", "network=" + network["Id"],
                                           "--format", "{{.Names}}"), text=True).splitlines()


def previous_id(state, name, cidfile, read):
    try:
        cid = read(cidfile).decode().strip()
    except FileNotFoundError:
        if recorded(state) != "podman":
            raise
        cid = ""
    if not cid and recorded(state) == "podman" and inspect(state, "container", name) is None:
        # Podman deletes the record on auto-removal. A failed create can leave an empty one.
        return None
    if not re.fullmatch("[0-9a-f]{64}", cid):
        raise SystemExit(f"Invalid or missing container ID in {cidfile}. Check the running database before stopping.")
    return cid


def start(state, name, cidfile, network, label, args):
    cmd = command(state, "run", "--rm", "--cidfile", str(cidfile), "--name", name,
                  "--network", network, "--label", label, "--cgroup-parent", "infrensic.slice")
    if recorded(state) == "podman":
        # Podman 4.9 resets its umask to 022 and opens this file with O_TRUNC.
        # Docker requires the file to be absent and respects the service's 077 umask.
        cidfile.touch(mode=0o600, exist_ok=False)
        # crun normally adds a child beneath the systemd scope. ClickHouse reads
        # memory.max inside its own namespace, so start it directly in the capped scope.
        cmd.append("--annotation=run.oci.systemd.subgroup=")
    os.execv(cmd[0], [*cmd, *args])


def stop(state, cid):
    args = command(state, "stop", "--time", "60")
    if recorded(state) == "docker":
        subprocess.run([*args, cid], check=True)
        return
    subprocess.run([*args, "--ignore", cid], check=True)
    # The foreground run client finishes --rm after stop. Let it finish before
    # systemd terminates the remaining processes in the unit.
    deadline = time.monotonic() + 10
    while True:
        status = subprocess.run(command(state, "container", "exists", cid), capture_output=True).returncode
        if status == 1:
            return
        if status != 0 or time.monotonic() >= deadline:
            raise ValueError(f"Check Podman cleanup of container {cid} before restarting.")
        time.sleep(0.1)


def unit_file(release, state, name):
    folder = release / "units"
    if recorded(state) == "podman" and name in ("infrensic-clickhouse.service", "infrensic-postgres.service"):
        folder /= "podman"
    return folder / name
