"""Retry the public uninstall command in a fake installed root after filesystem changes."""
from contextlib import ExitStack, redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import inventory
import lifecycle
import server as s


class Interrupted(Exception):
    pass


class UninstallTests(unittest.TestCase):
    def install(self, stack, root, changed=lambda step: None, engine="docker"):
        stack.enter_context(patch.object(s.runtime, "require"))
        prefix = s.runtime.prefix(engine)
        for key, rel in dict(ETC="etc/infrensic", DATA="var/lib/infrensic", RUN="run/infrensic", SERVER="var/lib/infrensic/server",
                             AGENT="var/lib/infrensic/agent", OPT="opt/infrensic", CURRENT="opt/infrensic/current",
                             UNITS="system", CLI="bin/infr", SLICE_GROUP="cgroup/infrensic.slice").items():
            stack.enter_context(patch.object(s, key, root/rel))
        stack.enter_context(patch.object(s, "BIN", s.CURRENT/"bin"))
        stack.enter_context(patch.object(s, "INVENTORY", s.ETC/"inventory.json"))
        stack.enter_context(patch.object(lifecycle, "OP", s.OPT/"operation.json"))
        lock = root/"run/install.lock"
        stack.enter_context(patch.object(inventory, "Path", side_effect=lambda p: lock if p == "/run/infrensic-install.lock" else Path(p)))
        release = s.OPT/"releases"/("a"*40)
        for folder in (s.ETC, s.AGENT/"identity", s.RUN, release/"units", s.UNITS/"multi-user.target.wants", s.CLI.parent):
            folder.mkdir(parents=True)
        s.CURRENT.symlink_to(release)
        s.CLI.symlink_to(s.BIN/"infr")
        lock.touch()
        service = SimpleNamespace(pw_uid=123, pw_gid=123, pw_dir=str(s.SERVER), pw_shell="/usr/sbin/nologin")
        owner = SimpleNamespace(pw_uid=456, pw_dir=str(root/"home"))
        accounts = {"infrensic": service, "owner": owner}
        groups = {"infrensic": SimpleNamespace(gr_gid=123)}
        stack.enter_context(patch.object(s.pwd, "getpwnam", side_effect=accounts.__getitem__))
        stack.enter_context(patch.object(inventory.grp, "getgrnam", side_effect=groups.__getitem__))
        images = {repo: repo+"@sha256:"+"c"*64 for repo in ["postgres", "clickhouse/clickhouse-server"]}
        units = ["infrensic.slice", *(n+".service" for n in s.SERVICES)]
        enabled = ["multi-user.target.wants/"+n+".service" for n in s.SERVICES]
        login = Path(owner.pw_dir)/".config/infrensic"
        state = dict(complete=True, install_id="1"*32, producer="2"*32, identity_version=1, project="orchard",
                     settings=dict(owner="owner", owner_uid=456, home=owner.pw_dir, build=release.name),
                     account="infrensic", group="infrensic", network="infrensic", containers=list(s.SERVICES[:2]),
                     images=images, pulled_images=[images["postgres"]], created_config_dir=True, owner_dir=str(login), owner_files=[str(login/n) for n in ("infr.toml","console.token")],
                     units=units, enabled_units=enabled, owned_trees=list(map(str, (s.ETC,s.DATA,s.OPT,s.RUN))),
                     paths=[str(s.CLI), "/run/infrensic-install.lock"], release_manifest=str(s.CURRENT/"SHA256SUMS"))
        if engine == "podman":
            state["runtime"] = engine
        login.mkdir(parents=True)
        s.SERVER.mkdir()
        (login/"console.token").write_text("fixture")
        (login/"infr.toml").write_text(f'url = "http://127.0.0.1:7480"\ntoken_file = "{login}/console.token"\n')
        (s.SERVER/"api-tokens").write_text("console admin " + hashlib.sha256(b"fixture").hexdigest())
        stack.enter_context(patch.object(s, "as_user", return_value={"env": dict(os.environ, HOME=owner.pw_dir)}))
        for path, data in [(s.INVENTORY, json.dumps(state)), (s.DATA/".infrensic-id", state["install_id"]+"\n"),
                           (s.AGENT/"identity/producer-id", state["producer"]), (s.ETC/"install.env", "INSTALL_ID="+state["install_id"]+"\n")]:
            path.write_text(data)
            path.chmod(0o600)
        manifest = []
        for name in units:
            source = s.runtime.unit_file(release, state, name)
            source.parent.mkdir(exist_ok=True)
            source.write_text("our "+name)
            manifest.append(hashlib.sha256(source.read_bytes()).hexdigest()+"  ./"+str(source.relative_to(release)))
            (s.UNITS/name).write_bytes(source.read_bytes())
        (release/"SHA256SUMS").write_text("\n".join(manifest)+"\n")
        for name in enabled:
            (s.UNITS/name).symlink_to(s.UNITS/Path(name).name)
        read, write = s.checked, s.write
        stack.enter_context(patch.object(s, "checked", side_effect=lambda path, mode=0o600: read(path, mode, os.getuid())))
        stack.enter_context(patch.object(s, "write", side_effect=lambda path, data, **kw: write(path, data, uid=os.getuid(), **kw)))
        loaded = set(units)
        labels = {s.LABEL: state["install_id"]}
        objects = {"infrensic": dict(Id="net", Labels=labels, Containers={})}
        for name, repo in zip(s.SERVICES[:2], ("clickhouse/clickhouse-server", "postgres")):
            objects[name] = dict(Id="id-"+name, Config=dict(Image=images[repo], Labels=labels),
                                 Mounts=[dict(Type="bind", Source=str(s.DATA/name.removeprefix("infrensic-")))])

        if engine == "podman":
            objects["infrensic"] = dict(id="net", labels=labels)
            for name in s.SERVICES[:2]:
                objects[name]["Image"] = "test"
        pulled = {s.runtime.image(state, pin) for pin in state["pulled_images"]}
        real_run = subprocess.run
        def run(args, **kw):
            code, out, err = 0, "", ""
            if list(args[:len(prefix)]) == prefix:
                args = list(args[len(prefix):])
            if args[:2] == ["systemctl","show"]:
                unit = args[-1]
                fragment = str(s.UNITS/unit) if unit in loaded else ""
                out = (f"LoadState={'loaded' if fragment else 'not-found'}\nActiveState=inactive\n"
                       f"FragmentPath={fragment}\nDropInPaths=\nNeedDaemonReload={'yes' if fragment and not Path(fragment).exists() else 'no'}\n")
            elif args[:1] == ["getent"]:
                code = 0 if args[2] in (accounts if args[1] == "passwd" else groups) else 2
            elif args[:2] == ["image", "inspect"]:
                code, out, err = (0, json.dumps([dict(Id="test", Labels=labels)]), "") if args[-1] in pulled or "clickhouse" in args[-1] else (1, "", "No such image")
            elif args[:2] == ["image", "rm"]:
                pulled.remove(args[-1])
                changed("image")
            elif args[0] == "/usr/bin/python3":
                real_run(args, **kw)
                changed("login")
            elif "exists" in args:
                code = 1
            elif "inspect" in args:
                if args[-1] in objects:
                    out = json.dumps([objects[args[-1]]])
                else:
                    code, err = 1, "No such object"
            elif args[1:2] == ["rm"]:
                name, = [name for name, obj in objects.items() if obj.get("Id", obj.get("id")) == args[2]]
                del objects[name]
                changed(("remove", name))
            elif list(args) == ["systemctl", "daemon-reload"]:
                loaded.intersection_update(n for n in units if (s.UNITS/n).exists())
            elif args[0] == "userdel":
                del accounts[args[1]]
                changed("userdel")
            elif args[0] == "groupdel":
                del groups[args[1]]
                changed("groupdel")
            elif args[:2] == ("systemctl", "stop"):
                changed(("stop", args[-1]))
            else:
                raise AssertionError(args)
            return subprocess.CompletedProcess(args, code, out, err)
        stack.enter_context(patch.object(subprocess, "run", side_effect=run))
        def fragment(args, **kw):
            if args[:len(prefix)+1] == [*prefix, "ps"]:
                return "" if kw.get("text") else b""
            unit = args[-1] if args[-1].endswith(".slice") else args[-1]+".service"
            return str(s.UNITS/unit) if unit in loaded else ""
        stack.enter_context(patch.object(subprocess, "check_output", side_effect=fragment))
        stack.enter_context(patch("builtins.input", return_value="orchard"))
        stack.enter_context(redirect_stdout(io.StringIO()))
        return release, accounts, groups, lock

    def test_removal_retries_through_dispatch_after_each_step(self):
        for engine, purge in ((e, p) for e in ("docker", "podman") for p in (False, True)):
            with self.subTest(engine=engine, purge=purge), tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
                cuts = set()
                def interrupt(step):
                    if step in wanted and step not in cuts:
                        cuts.add(step)
                        raise Interrupted
                release, accounts, groups, lock = self.install(stack, Path(tmp), interrupt, engine)
                wanted = {s.CLI, s.CURRENT, s.OPT, s.OPT/"releases", release, s.RUN, inventory.removal_file(),
                          *s.UNITS.rglob("*.service"), s.UNITS/"infrensic.slice",
                          *(("stop", name) for name in (*s.SERVICES, "infrensic.slice")),
                          *(("remove", name) for name in ("infrensic", *s.SERVICES[:2]))}
                if purge:
                    wanted.update((s.DATA, s.ETC, lock, "userdel", "groupdel", "image", "login"))
                moved = {}
                rename = Path.rename
                def renamed(path, target):
                    result = rename(path, target)
                    moved[target] = path
                    interrupt(("moved", path))
                    return result
                unlink, rmdir, rmtree = Path.unlink, Path.rmdir, inventory.shutil.rmtree
                wanted.update(("moved", path) for path in ([release, s.RUN, s.DATA, s.ETC] if purge else [release, s.RUN]))
                def unlinked(path, *args, **kw):
                    unlink(path, *args, **kw)
                    interrupt(path)
                def removed(path):
                    rmdir(path)
                    interrupt(path)
                def tree(path, *args, **kw):
                    # Interrupt recursive deletion with only part of the tree left.
                    original = moved.get(path, path)
                    if original == release and original not in cuts:
                        (path/"SHA256SUMS").unlink()
                        interrupt(original)
                    rmtree(path, *args, **kw)
                    interrupt(original)
                stack.enter_context(patch.object(Path, "rename", renamed))
                stack.enter_context(patch.object(Path, "unlink", unlinked))
                stack.enter_context(patch.object(Path, "rmdir", removed))
                stack.enter_context(patch.object(inventory.shutil, "rmtree", tree))
                stack.enter_context(patch.object(sys, "argv", ["install uninstall"] + (["--purge"] if purge else [])))
                while True:
                    try:
                        s.dispatch("uninstall")
                        break
                    except Interrupted:
                        pass
                self.assertEqual(cuts, wanted)
                self.assertFalse(s.OPT.exists())
                self.assertEqual(s.INVENTORY.exists(), not purge)
                self.assertEqual((s.DATA/".infrensic-id").exists(), not purge)
                self.assertEqual("infrensic" in accounts and "infrensic" in groups, not purge)
                self.assertEqual(lock.exists(), not purge)
                self.assertEqual((Path(tmp)/"home/.config").exists(), not purge)


    def test_purge_retry_refuses_a_replacement_data_tree_and_a_different_command(self):
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            self.install(stack, Path(tmp))
            rename = Path.rename
            def replaced(path, target):
                result = rename(path, target)
                if path == s.DATA:
                    s.DATA.mkdir()
                    (s.DATA/"owner").write_text("keep")
                    raise Interrupted
                return result
            with patch.object(sys, "argv", ["install uninstall", "--purge"]), patch.object(Path, "rename", replaced), self.assertRaises(Interrupted):
                s.dispatch("uninstall")
            for role, args, words in [("server", [], "unfinished"), ("uninstall", [], "original"),
                                      ("uninstall", ["--purge"], "identity|producer|directory")]:
                with self.subTest(role=role, args=args), patch.object(sys, "argv", ["install", *args]), self.assertRaisesRegex((SystemExit, ValueError), words):
                    s.dispatch(role)
                self.assertEqual((s.DATA/"owner").read_text(), "keep")
