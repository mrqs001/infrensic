"""Constrain the inventory to the resources that the two installers can own."""
import fcntl
import grp
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import shutil
import stat
import subprocess

import runtime
import server as s


def same(values, expected, what):
    if sorted(values) != sorted(map(str, expected)):
        raise ValueError(f"The {what} in the inventory differ from the installed layout. Check ownership before continuing.")


def build_id(value):
    if not re.fullmatch(r"[a-f0-9]{40}\+?", value):
        raise ValueError("Invalid release build in the inventory.")
    return value


def build(state):
    return build_id(state["build"] if state.get("role") == "agent" else state["settings"]["build"])


def validate(state):
    agent = state.get("role") == "agent"
    build(state)
    for old in state.get("releases", []):
        build_id(old)
    services = s.SERVICES[3:] if agent else s.SERVICES
    same(state["units"], ["infrensic.slice", *(n+".service" for n in services)], "units")
    same(state["enabled_units"], ["multi-user.target.wants/"+n+".service" for n in services], "enabled units")
    same(state["owned_trees"], [s.ETC, s.DATA, s.OPT] + ([] if agent else [s.RUN]), "trees")
    same(state["paths"], [s.CLI, "/run/infrensic-install.lock"], "paths")
    same([state["release_manifest"]], [s.CURRENT / "SHA256SUMS"], "release manifest")
    if agent:
        if set(state) & {"runtime", "account", "group", "network", "containers", "images", "owner_files", "owner_dir"}:
            raise ValueError("An agent inventory claims server resources.")
        return
    runtime.recorded(state)
    if not re.fullmatch("[0-9a-f]{32}", state["install_id"]):
        raise ValueError("Invalid installation ID.")
    if state["account"] != "infrensic" or state["group"] != "infrensic" or state["network"] != "infrensic":
        raise ValueError("The service account, group or network differs from the installation.")
    same(state["containers"], services[:2], "containers")
    owner = pwd.getpwnam(state["settings"]["owner"])
    login = Path(owner.pw_dir) / ".config/infrensic"
    if (str(login), owner.pw_uid, owner.pw_dir) != (state["owner_dir"], state["settings"]["owner_uid"], state["settings"]["home"]):
        raise ValueError("Provide the original owner's login, numeric UID and home before restoring.")
    same(state["owner_files"], [login/"infr.toml", login/"console.token"], "owner login files")
    same(state["images"], ["clickhouse/clickhouse-server", "postgres"], "database images")
    for repo, image in state["images"].items():
        if not re.fullmatch(re.escape(repo) + "@sha256:[0-9a-f]{64}", image):
            raise ValueError("An inventory image has no matching digest.")
    if not set(state["pulled_images"]) <= set(state["images"].values()):
        raise ValueError("The inventory claims another database image.")


def files(state, releases):
    for name in state["units"]:
        path = s.UNITS / name
        if s.exists(path) and (not stat.S_ISREG(path.lstat().st_mode) or not any(
                source.is_file() and source.read_bytes() == path.read_bytes()
                for source in (runtime.unit_file(r, state, name) for r in releases))):
            raise ValueError(f"The unit at {path} has changed. Check its owner before continuing.")
    for name in state["enabled_units"]:
        path = s.UNITS / name
        if s.exists(path) and (not path.is_symlink() or path.resolve() != s.UNITS / path.name):
            raise ValueError(f"The enabled unit at {path} points elsewhere.")
    if s.exists(s.CLI) and (not s.CLI.is_symlink() or s.CLI.readlink() != s.BIN / "infr"):
        raise ValueError(f"{s.CLI} points elsewhere.")


def docker_objects(state):
    if "network" not in state:
        return []
    found = []
    for kind, name in [("network", state["network"]), *(("container", n) for n in state["containers"])]:
        item = runtime.inspect(state, kind, name)
        if item is None:
            continue
        if runtime.labels(item, kind).get(s.LABEL) != state["install_id"]:
            raise ValueError(f"{kind.capitalize()} {name} belongs to another installation.")
        if kind == "container":
            short = name.removeprefix("infrensic-")
            repo = "postgres" if short == "postgres" else "clickhouse/clickhouse-server"
            if not runtime.pinned(state, item, state["images"][repo]) or not any(
                    mount["Type"] == "bind" and mount["Source"] == str(s.DATA/short) for mount in item["Mounts"]):
                raise ValueError(f"Database container {name} has a different image or data directory.")
        if kind == "network" and any(member not in state["containers"] for member in runtime.members(state, item)):
            raise ValueError(f"Another container is attached to network {name}.")
        found.append((kind, item["Id"]))
    return found


def remove_image(state, pin):
    ref = runtime.image(state, pin)
    obj = runtime.inspect(state, "image", ref)
    if obj is None:
        return
    # Podman shares immutable registry images. A pull alone does not label one as ours.
    options = []
    if runtime.recorded(state) == "podman":
        if runtime.labels(obj, "image").get(s.LABEL) != state["install_id"]:
            return
        options = ["--no-prune"]
    if not subprocess.check_output(runtime.command(state, "ps", "-aq", "--filter", "ancestor="+ref)).strip():
        s.run(*runtime.command(state, "image", "rm", *options, ref))


def no_mounts(trees):
    # st_dev also matches a bind mount of another directory on the same filesystem.
    for row in Path("/proc/self/mountinfo").read_text().splitlines():
        path = Path(re.sub(r"\\([0-7]{3})", lambda m: chr(int(m[1], 8)), row.split()[4]))
        if any(path.is_relative_to(tree) for tree in trees):
            raise ValueError(f"A filesystem is mounted at {path}. Unmount it before removing its parent.")


def removal_file():
    return s.ETC.with_name(".infrensic-uninstall.json")


def save_removal(op, phase):
    op["phase"] = phase
    s.write(removal_file(), json.dumps(op) + "\n", replace=True)


def remaining_tree(path, saved):
    import lifecycle
    aside = path.with_name(".infrensic-remove-" + path.name)
    if path.parent.resolve() != path.parent:
        raise ValueError(f"The parent of {path} changed. Check its ownership before continuing.")
    if s.exists(path) and (saved is None or saved.get("detached") or lifecycle.identity(path) != saved["identity"] or s.exists(aside)):
        raise ValueError(f"The removal directory {path} changed. Kept it for inspection.")
    if s.exists(aside) and (saved is None or lifecycle.identity(aside) != saved["identity"]):
        raise ValueError(f"The staged removal at {aside} changed. Kept it for inspection.")
    if saved and not saved.get("detached") and not s.exists(path) and not s.exists(aside) and path != s.RUN:
        raise ValueError(f"The recorded removal directory {path} is missing. Recover the matching tree.")
    return aside


def erase_tree(path, op):
    import lifecycle
    saved = op["trees"][str(path)]
    aside = remaining_tree(path, saved)
    no_mounts([path, aside])
    if s.exists(path):
        if path.parent == s.OPT/"releases":
            lifecycle.verify_release(path)
        path.rename(aside)
        s.sync_dir(path.parent)
    if s.exists(aside):
        if not saved.get("detached"):
            saved["detached"] = True
            save_removal(op, op["phase"])
        shutil.rmtree(aside)
        s.sync_dir(aside.parent)


def uninstall(purge):
    import lifecycle
    journal = removal_file()
    op = json.loads(s.checked(journal)) if s.exists(journal) else None
    state = op["state"] if op is not None else json.loads(s.checked(s.INVENTORY))
    validate(state)
    if op and op["purge"] != purge:
        raise ValueError("Rerun the same uninstall command, with the original keep-data or purge choice.")
    agent = state.get("role") == "agent"
    releases = [s.OPT/"releases"/b for b in set([build(state), *state.get("releases", [])])]
    print("Remove otlphttp/infrensic from the collector pipelines and bearertokenauth/infrensic from extensions. "
          "Remove its mounts or drop-in, reload the collector and undo its firewall rule.", flush=True)
    name = state.get("project", state.get("producer"))
    if purge:
        print("Permanently erase " + ", ".join([*state["owned_trees"], *state.get("owner_files", [])]) +
              f". Type the installation name {name} to purge:", flush=True)
        if not name or input() != name:
            raise ValueError("Name did not match. Kept the installation.")
    no_mounts(state["owned_trees"])
    if op and op["phase"] not in ("units", "files", "accounts", "erase"):
        raise ValueError("Unrecognised removal phase. Keep the journal and recover from a matched backup.")
    if op:
        for path, saved in op["trees"].items():
            remaining_tree(Path(path), saved)
        if op["phase"] in ("accounts", "erase") and any(s.exists(path) for path in (s.OPT, s.CLI)):
            raise ValueError("A removed release or CLI appeared again. Check its ownership before continuing.")
    if op and (op["phase"] != "erase" or s.exists(s.DATA)) and s.installed_state() != state:
        raise ValueError("The inventory changed during removal. Recover the matching installation.")
    if op and op["phase"] == "erase" and s.exists(s.ETC) and json.loads(s.checked(s.INVENTORY)) != state:
        raise ValueError("The configuration inventory changed during removal. Recover the matching installation.")
    if not op or op["phase"] == "units":
        for release in releases:
            if s.exists(release):
                lifecycle.verify_release(release)
        files(state, releases)
        if s.exists(s.CURRENT) and (not s.CURRENT.is_symlink() or s.CURRENT.readlink() not in releases):
            raise ValueError("The current release points outside the inventory.")
    if op:
        s.check_units("uninstall", state, removal=op["phase"])
    service = None if agent or subprocess.run(["getent", "passwd", state["account"]], stdout=subprocess.DEVNULL).returncode else pwd.getpwnam(state["account"])
    group = None if agent or subprocess.run(["getent", "group", state["group"]], stdout=subprocess.DEVNULL).returncode else grp.getgrnam(state["group"]).gr_gid
    if service and (service.pw_uid != state.get("service_uid", service.pw_uid) or service.pw_dir != str(s.SERVER)
                    or service.pw_gid != group or service.pw_shell != "/usr/sbin/nologin"):
        raise ValueError("The installed service account has changed.")
    if not op:
        trees = [*releases, s.DATA, s.ETC] + ([] if agent else [s.RUN])
        for path in trees:
            if (s.exists(path) and (not path.is_dir() or path.resolve() != path)
                    or s.exists(path.with_name(".infrensic-remove-" + path.name))):
                raise ValueError(f"Check the removal directory and its staging name beside {path}.")
        parents = [s.OPT, s.OPT/"releases"]
        op = dict(state=state, purge=purge, uid=service.pw_uid if service else None, gid=group,
                  parents={str(p): lifecycle.identity(p) if s.exists(p) else None for p in parents},
                  trees={str(p): {"identity": lifecycle.identity(p)} if s.exists(p) else None for p in trees})
        save_removal(op, "units")
    if (service and service.pw_uid != op["uid"]) or (group is not None and group != op["gid"]):
        raise ValueError("The service account or group changed during removal. Kept it for inspection.")
    if op["phase"] == "erase" and (service or group is not None):
        raise ValueError("The service account or group reappeared after removal. Check its ownership.")
    if op["phase"] == "units":
        remove_units(state, agent)
        save_removal(op, "files")
    if op["phase"] == "files":
        for path in (s.OPT, s.OPT/"releases"):
            if s.exists(path) and lifecycle.identity(path) != op["parents"][str(path)]:
                raise ValueError(f"The release directory {path} changed. Kept it for inspection.")
        s.CLI.unlink(missing_ok=True)
        s.CURRENT.unlink(missing_ok=True)
        for release in releases:
            erase_tree(release, op)
        for path in (s.OPT/"releases", s.OPT):
            if path.exists():
                path.rmdir()
        if not agent:
            erase_tree(s.RUN, op)
        save_removal(op, "accounts")
    if not purge:
        print("Kept " + ", ".join([str(s.DATA), str(s.ETC), *state.get("owner_files", [])]) +
              ("" if agent else ", and the infrensic service account and group."))
        journal.unlink()
        s.sync_dir(journal.parent)
        return
    if op["phase"] == "accounts":
        if not agent:
            if s.exists(s.SERVER/"api-tokens"):
                remove_login(state, pwd.getpwnam(state["settings"]["owner"]))
            for image in state["pulled_images"]:
                remove_image(state, image)
            if service:
                s.run("userdel", state["account"])
            if subprocess.run(["getent", "group", state["group"]], stdout=subprocess.DEVNULL).returncode == 0:
                s.run("groupdel", state["group"])
        save_removal(op, "erase")
    erase_tree(s.DATA, op)
    erase_tree(s.ETC, op)
    # A new caller can take a new lock as soon as the old one is unlinked.
    # Only the holder of this last journal inode may finish its removal.
    try:
        last = journal.open("rb")
    except FileNotFoundError:
        return
    with last:
        fcntl.flock(last, fcntl.LOCK_EX)
        if s.exists(journal) and os.path.samestat(os.fstat(last.fileno()), journal.lstat()):
            Path("/run/infrensic-install.lock").unlink(missing_ok=True)
            journal.unlink()
            s.sync_dir(journal.parent)
    print(f"Purged {name}. External backups stay at their chosen destinations.")


def remove_units(state, agent):
    to_stop = []
    for unit in [*reversed(s.SERVICES[3:] if agent else s.SERVICES), "infrensic.slice"]:
        filename = s.UNITS / (unit if unit.endswith(".slice") else unit + ".service")
        fragment = subprocess.check_output(["systemctl", "show", "-p", "FragmentPath", "--value", unit], text=True).strip()
        if fragment and fragment != str(filename):
            raise ValueError(f"{unit} is now supplied by {fragment}.")
        if filename.exists():
            to_stop.append(unit)
    for unit in to_stop:
        if unit == "infrensic.slice":
            events = Path("/sys/fs/cgroup/infrensic.slice/cgroup.events")
            if events.exists() and "populated 1" in events.read_text().splitlines():
                raise ValueError("Another process is using infrensic.slice. Move its service before removing the slice.")
        s.run("systemctl", "stop", unit)
    for enabled in state["enabled_units"]:
        (s.UNITS / enabled).unlink(missing_ok=True)
    for kind, ident in reversed(docker_objects(state)):
        s.run(*runtime.command(state, kind, "rm", ident), stdout=subprocess.DEVNULL)
    for unit in state["units"]:
        (s.UNITS / unit).unlink(missing_ok=True)
    s.run("systemctl", "daemon-reload")


def remove_login(state, owner):
    # Match the generated login, including on installations that predate lifecycle commands.
    # A user can keep other configurations and tokens in the same login directory.
    names = (s.SERVER/"api-tokens").read_text().splitlines()
    hashes = [row.split()[2] for row in names if row.startswith("console admin ") and len(row.split()) == 3]
    login = Path(state["owner_dir"])/"console.token"
    config = f'url = "http://127.0.0.1:7480"\ntoken_file = "{login}"\n'
    expected = {"infr.toml": state.get("owner_config_sha256", hashlib.sha256(config.encode()).hexdigest()),
                "console.token": hashes[0] if len(hashes) == 1 else None}
    s.run("/usr/bin/python3", "-I", "-c", (s.STAGE / "owner.py").read_text(), "--remove", *state["owner_files"],
          *(["--config"] if state["created_config_dir"] else []),
          input=json.dumps(expected).encode(), **s.as_user(owner))
