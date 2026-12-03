"""Lifecycle operations use a private fake root and canned service observations."""
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
import unittest.mock
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import lifecycle as life
import server as s


class MaintenanceTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(s.runtime, "require"))
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)

    def test_selected_never_invokes_an_installed_program(self):
        release = self.root/"releases"/("a"*40)
        release.mkdir(parents=True)
        (release/"BUILD").write_text(release.name)
        digest = hashlib.sha256(release.name.encode()).hexdigest()
        (release/"SHA256SUMS").write_text(f"{digest}  ./BUILD\n")
        current = self.root/"current"
        current.symlink_to(release)
        with patch.object(s, "OPT", self.root), patch.object(s, "CURRENT", current), patch.object(s, "run") as run:
            self.assertEqual(life.selected(dict(role="agent", build=release.name)), release)
            run.assert_not_called()
            (release/"BUILD").write_text("another release")
            with self.assertRaisesRegex(ValueError, "checksum"):
                life.selected(dict(role="agent", build=release.name))

    def test_agent_archive_rejects_unsafe_metadata_and_runtime(self):
        build, producer = "a"*40, "1"*32
        state = dict(role="agent", build=build, producer=producer, server="https://localhost:7443")
        staged = self.root
        files = {}
        for name, value in {"release/BUILD":build, "config/install.env":"AGENT_SERVER=https://localhost:7443\n",
                            "data/agent/identity/producer-id":producer, "data/agent/identity/key.pem":"key",
                            "data/agent/identity/certificate.json":"certificate"}.items():
            path = staged/name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(value)
            files[name] = dict(type="file", uid=0, gid=0, mode=0o600)
        meta = dict(role="agent", images={}, release=build, installation=producer, files=files,
                    machine=Path("/etc/machine-id").read_text().strip())
        for change in (dict(mode=0o644), dict(mode=0o4600), dict(uid=17), dict(gid=17)):
            key = "data/agent/identity/key.pem"
            with self.subTest(change=change), patch.dict(files, {key:dict(files[key], **change)}):
                with self.assertRaisesRegex(ValueError, "owner|mode"):
                    life.match_backup(meta, state, lambda n: (staged/n).read_bytes())
        with patch.dict(files, {"data/clickhouse/link":dict(type="symlink", target="../../outside", mode=0o777, uid=101, gid=101)}):
            with self.assertRaisesRegex(ValueError, "link|unexpected"):
                life.match_backup(meta, state, lambda n: (staged/n).read_bytes())
        (staged/"config/install.env").write_text("different settings\n")
        with self.assertRaisesRegex(ValueError, "install.env"):
            life.match_backup(meta, state, lambda n: (staged/n).read_bytes())

    def test_check_does_not_enable_a_disabled_agent(self):
        agent = self.root/"bin/infr-agent"
        agent.parent.mkdir()
        agent.symlink_to(Path(sys.executable).resolve())
        with patch.object(life, "unit", return_value=str(os.getpid())), patch.object(s, "enable") as enable, patch.object(s, "run") as run:
            life.checked_start(dict(role="agent"), self.root, [life.AGENT])
            enable.assert_not_called()
            run.assert_called_once_with("systemctl", "start", life.AGENT)
            run.reset_mock()
            life.checked_start(dict(role="agent"), self.root, [])
            run.assert_not_called()

    def test_running_and_enabled_are_independent(self):
        names = list(s.SERVICES)
        states = dict(zip(names, [("active", "disabled"), ("inactive", "enabled"),
                                  ("active", "enabled"), ("inactive", "disabled")]))
        with patch.object(life, "unit", side_effect=lambda n,p: states[n][p == "UnitFileState"]):
            observed = life.service_states({})
            self.assertEqual(observed, dict(running=[names[0], names[2]], enabled=names[1:3]))
            with patch.object(s, "run") as run:
                life.resume_services({}, observed)
            self.assertEqual([c.args for c in run.call_args_list], [
                ("systemctl", "disable", names[0]), ("systemctl", "enable", names[1]),
                ("systemctl", "enable", names[2]), ("systemctl", "disable", names[3]),
                ("systemctl", "start", names[0], names[2])])

    def test_backup_cannot_seal_without_the_agent_key(self):
        tree = self.root/"data"
        tree.mkdir()
        dest = self.root/"backup"
        dest.mkdir()
        state = dict(role="agent", build="a"*40, producer="1"*32, images={})
        config, release = self.root/"config", self.root/"release"
        config.mkdir()
        release.mkdir()
        state["server"] = "https://localhost:7443"
        (config/"inventory.json").write_text(json.dumps(state))
        (config/"install.env").write_text("AGENT_SERVER=https://localhost:7443\n")
        (release/"BUILD").write_text(state["build"])
        trees = dict(config=config, data=tree, release=release)
        op = dict(command="backup", running=[], enabled=[], id="a"*32)
        with patch.object(life, "sources", return_value=trees), patch.object(life, "inhibit"), patch.object(life, "stop"), \
             patch.object(s, "run"), patch.object(life, "layout"), patch.object(life, "unit", return_value="inactive"):
            with self.assertRaisesRegex(ValueError, "required file data/agent/identity/key.pem"):
                life.cold(state, op, dest)
        self.assertFalse((dest/"complete").exists())


    def test_pinned_copy_refuses_special_files_before_opening_contents(self):
        import tarfile
        fifo = self.root/"fifo"
        os.mkfifo(fifo)
        with tarfile.open(self.root/"backup.tar", "w") as archive, self.assertRaisesRegex(ValueError, "Special file"):
            life.add_tree(archive, fifo, "data/agent/sample", dict(role="agent"), {})

    def test_publication_failure_resumes_services_and_upgrade_recopies_new_writes(self):
        import errno
        state = dict(role="agent", producer="1"*32)
        row = self.root/"row"
        link = os.link
        for command, fail_at in (("backup", "files.tar"), ("upgrade", "complete")):
            dest = self.root/command
            dest.mkdir()
            op = dict(command=command, running=[life.AGENT], enabled=[], id="a"*32, destination=life.identity(dest))
            units = self.root/(command+"-units")
            units.mkdir()
            active = {life.AGENT}
            enabled = set()
            def systemctl(tool, action, *names, **kwargs):
                if action == "start":
                    active.update(names)
                elif action == "stop":
                    active.difference_update(names)
                elif action == "enable":
                    enabled.update(names)
                elif action == "disable":
                    enabled.difference_update(names)
            def unit(name, prop):
                if prop == "DropInPaths":
                    return " ".join(str(p) for p in units.rglob("*.conf"))
                return ("active" if name in active else "inactive") if prop == "ActiveState" else "0"
            def cold(st, op, work):
                life.inhibit(st, [life.AGENT], True)
                life.stop(life.AGENT)
                meta = dict(operation=op["id"], installation=st["producer"])
                life.snapshot.save(work, {"row":row}, meta)
                return meta
            def full(src, dst, **kw):
                if Path(dst) == dest/fail_at:
                    raise OSError(errno.ENOSPC, "disk full")
                return link(src, dst, **kw)
            def write(path, data, mode=0o600, **kw):
                path.write_bytes(data.encode() if isinstance(data, str) else data)
                path.chmod(mode)
            row.write_bytes(b"before")
            with self.subTest(command=command), patch.object(life, "OP", self.root/"op"), patch.object(s, "UNITS", units), \
                 patch.object(s, "write", side_effect=write), patch.object(s, "checked", side_effect=lambda p,m:p.read_bytes()), \
                 patch.object(s, "run", side_effect=systemctl), patch.object(life, "unit", side_effect=unit), patch.object(life, "cold", side_effect=cold):
                with patch.object(os, "link", side_effect=full), self.assertRaisesRegex(OSError, "disk full"):
                    life.prepare_backup(state, op, dest)
                self.assertEqual(list(units.iterdir()), [])
                self.assertEqual((active, enabled), ({life.AGENT}, set()))
                row.write_bytes(b"acknowledged since failure")
                life.prepare_backup(state, op, dest)
                manifest = life.snapshot.verify(dest)
                expected = row.read_bytes() if command == "upgrade" else b"before"
                self.assertEqual(manifest["files"]["row"]["sha256"], hashlib.sha256(expected).hexdigest())

    def test_interrupted_staging_mkdir_refuses_before_cleaning_any_tree(self):
        journal = self.root/"operation.json"
        op = dict(id="a"*32)
        with patch.object(life, "OP", journal), patch.object(life, "record", side_effect=lambda p,v:p.write_text(json.dumps(v))):
            earlier = life.workdir(op, "config", self.root)
            with patch.object(s, "sync_dir", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
                life.workdir(op, "data", self.root)
            saved = json.loads(journal.read_text())
            unknown = Path(saved["work"]["data"]["path"])
            self.assertTrue(unknown.is_dir())
            for action in (lambda:life.workdir(saved, "data", self.root), lambda:life.clean_work(saved)):
                with self.subTest(action=action), self.assertRaisesRegex(ValueError, "Move .* aside.*rerun"):
                    action()
                self.assertTrue(earlier.is_dir())
                self.assertTrue(unknown.is_dir())
            unknown.rename(self.root/"kept")
            self.assertEqual(life.workdir(saved, "data", self.root), unknown)
            life.clean_work(saved)
            self.assertTrue((self.root/"kept").is_dir())
            self.assertFalse(unknown.exists())

    def test_backup_resume_refuses_a_replacement_disk(self):
        dest = self.root/"backup"
        dest.mkdir()
        state = dict(role="agent", producer="1"*32)
        st = dest.stat()
        op = dict(command="backup", running=[], enabled=[], id="a"*32,
                  destination=[st.st_dev, st.st_ino])
        dest.rename(self.root/"unmounted")
        dest.mkdir()
        (dest/"files.tar").write_bytes(b"belongs to the second disk")
        with patch.object(life, "cold") as cold, self.assertRaisesRegex(ValueError, "destination"):
            life.prepare_backup(state, op, dest)
        cold.assert_not_called()
        self.assertEqual((dest/"files.tar").read_bytes(), b"belongs to the second disk")

    def test_failed_live_restore_puts_original_trees_and_release_back(self):
        from contextlib import ExitStack, contextmanager
        from types import SimpleNamespace
        opt, config, data = [self.root/n for n in ("opt", "etc", "data")]
        for path in (opt, config, data):
            path.mkdir()
        (config/"inventory.json").write_text("{}")
        (data/"held").write_text("original answer")
        releases = opt/"releases"
        old, candidate = [releases/(n*40) for n in ("a", "b")]
        for release in (old, candidate):
            release.mkdir(parents=True)
            (release/"SHA256SUMS").write_bytes(b"manifest")
        current = opt/"current"
        current.symlink_to(old)
        state = dict(role="agent", build=old.name, producer="1"*32, complete=True, units=[], owned_trees=[])
        restored = dict(state, build=candidate.name)
        dest = self.root/"backup"
        dest.mkdir()
        for name in ("complete", "manifest.json", "files.tar"):
            (dest/name).write_text("seal")
        meta = dict(maintenance_format=2, role="agent", release=candidate.name, installation=state["producer"], created="then",
                    enabled=[], running=[], files={})

        @contextmanager
        def reader(path, manifest):
            yield lambda name: b"manifest" if name.endswith("SHA256SUMS") else json.dumps(restored).encode()

        def unpack(path, manifest, stage):
            (stage/"config").mkdir()
            (stage/"data").mkdir()
            (stage/"data/held").write_text("replacement")

        original_stat = Path.lstat
        def private(path):
            if path.parent == dest:
                return SimpleNamespace(st_mode=0o100600, st_uid=0)
            return original_stat(path)

        with ExitStack() as stack:
            def mock(obj, name, **kwargs):
                return stack.enter_context(patch.object(obj, name, **kwargs))
            for name, value in dict(OPT=opt, CURRENT=current, INVENTORY=config/"inventory.json", ETC=config,
                                    DATA=data, CLI=self.root/"cli", UNITS=self.root/"units").items():
                stack.enter_context(patch.object(s, name, value))
            stack.enter_context(patch.object(life, "OP", opt/"operation.json"))
            stack.enter_context(patch.object(life, "FENCE", opt/"maintenance"))
            stack.enter_context(patch.object(Path, "lstat", private))
            mock(life, "record", side_effect=lambda path, value: path.write_text(json.dumps(value)))
            mock(life, "state_at", side_effect=lambda path:json.loads(path.read_bytes()) or state)
            mock(s, "checked", side_effect=lambda path:path.read_bytes())
            mock(life, "destination", return_value=dest)
            mock(life.snapshot, "verify", return_value=meta)
            mock(life, "archive_reader", side_effect=reader)
            mock(life, "unpack", side_effect=unpack)
            mock(life, "recovery_release", return_value=candidate)
            mock(life, "selected", return_value=old)
            mock(life, "match_backup")
            mock(life, "known_release")
            mock(life, "publish_metadata")
            mock(life.inventory, "validate")
            mock(life.inventory, "files")
            mock(life, "service_states", return_value=dict(running=[], enabled=[]))
            mock(life, "unit", return_value="inactive")
            mock(life, "quiet")
            mock(life, "stop")
            mock(life, "inhibit")
            mock(s, "directory")
            mock(s, "release", return_value=candidate)
            mock(s, "run")
            mock(life, "units")
            mock(life, "switch", side_effect=lambda r: (current.unlink(), current.symlink_to(r)))
            check = mock(life, "checked_start", side_effect=ValueError("candidate failed its check"))
            with self.assertRaisesRegex(ValueError, "candidate failed"):
                life.restore(dest, False, expected="seal")
            self.assertEqual((data/"held").read_text(), "original answer")
            self.assertEqual((config/"inventory.json").read_text(), "{}")
            self.assertEqual(current.readlink(), old)
            check.side_effect = None
            life.restore(dest, False, expected="seal")
            self.assertEqual((data/"held").read_text(), "replacement")
            (data/"held").write_text("acknowledged since restore")
            life.restore(dest, False, expected="seal")
            self.assertEqual((data/"held").read_text(), "acknowledged since restore")
            self.assertEqual(check.call_count, 2)

    def test_replace_restore_rolls_back_after_network_creation_and_partial_unit_publication(self):
        self.replace_restore(False)

    def test_interrupted_rollback_resumes_with_the_original_network(self):
        self.replace_restore(True)

    def test_podman_replace_restore_puts_back_the_previous_network_and_units(self):
        self.replace_restore(False, "podman")

    def test_podman_rollback_retry_refuses_a_replaced_network(self):
        self.replace_restore(True, "podman")

    def replace_restore(self, interrupt, engine="docker"):
        prefix = s.runtime.prefix(engine)
        from contextlib import contextmanager
        from types import SimpleNamespace
        opt, config, data, units = (self.root/n for n in ("opt", "etc", "data", "units"))
        for path in (opt, config, data, units):
            path.mkdir()
        for attr, value in dict(OPT=opt, CURRENT=opt/"current", ETC=config, DATA=data, UNITS=units, CLI=self.root/"cli",
                                INVENTORY=config/"inventory.json", RUN=self.root/"run", BIN=opt/"current/bin").items():
            self.enterContext(patch.object(s, attr, value))
        self.enterContext(patch.object(life, "OP", opt/"operation.json"))
        self.enterContext(patch.object(life, "FENCE", opt/"maintenance"))
        installed, candidate = [self.server_backup()[0] for _ in range(2)]
        names = [name+".service" for name in s.SERVICES]
        for st, digit in ((installed,"a"), (candidate,"b")):
            st.update(runtime=engine, install_id=digit*32, units=names, enabled_units=[], network="infrensic", containers=list(life.DATABASES),
                      complete=True, owned_trees=[str(config), str(data)], pulled_images=[], created_config_dir=False)
            st["settings"]["build"] = digit*40
            rel = opt/"releases"/(digit*40)
            (rel/"units").mkdir(parents=True)
            for name in names:
                source = s.runtime.unit_file(rel, st, name)
                source.parent.mkdir(exist_ok=True)
                source.write_text(f"[Service]\nEnvironment=INFR_MAINTENANCE_FILE={life.FENCE}\n# {digit}\n")
            (rel/"SHA256SUMS").write_text("".join(
                f"{life.snapshot.digest(p)}  ./{p.relative_to(rel)}\n" for p in (rel/"units").rglob("*") if p.is_file()))
        old, new = (opt/"releases"/(k*40) for k in ("a", "b"))
        s.CURRENT.symlink_to(old)
        for name in names:
            (units/name).write_bytes(s.runtime.unit_file(old, installed, name).read_bytes())
        dest = self.root/"backup"
        dest.mkdir()
        for name in ("manifest.json", "complete", "files.tar"):
            (dest/name).write_text("seal")
        def original_write(path, data, mode=0o600, **kw):
            if path == units/names[1] and data == s.runtime.unit_file(new, candidate, names[1]).read_bytes():
                self.assertEqual(network["Labels"][s.LABEL], candidate["install_id"])
                raise OSError("candidate unit publication failed")
            path.write_bytes(data.encode() if isinstance(data,str) else data)
            path.chmod(mode)
        self.enterContext(patch.object(s, "write", side_effect=original_write))
        self.enterContext(patch.object(s, "checked", side_effect=lambda p,*args:p.read_bytes()))
        self.enterContext(patch.object(s, "directory", side_effect=lambda p,m:p.mkdir(exist_ok=True)))
        network = dict(Labels={s.LABEL:installed["install_id"]}, Id="1"*64, Containers={})
        active = set()
        def docker_systemd(*cmd, **kw):
            if cmd[:len(prefix)+2] == (*prefix,"network","create"):
                labels = dict(cmd[i+1].split("=",1) for i in range(len(cmd)) if cmd[i] == "--label")
                network.update(Labels=labels, Id=("2" if labels[s.LABEL] == candidate["install_id"] else "3")*64, Containers={})
            if cmd[:len(prefix)+2] == (*prefix,"network","rm"):
                self.assertEqual(network["Id"], cmd[-1])
                network.clear()
            if cmd[:2] == ("systemctl","start"):
                nonlocal interrupt
                if interrupt:
                    interrupt = False
                    raise KeyboardInterrupt
                active.update(cmd[2:])
            if cmd[:2] == ("systemctl","stop"):
                active.difference_update(cmd[2:])
        def inspect(args, **kw):
            if args[:len(prefix)+1] == [*prefix, "network"] and network:
                obj = network if engine == "docker" else dict(id=network["Id"], labels=network["Labels"])
                return life.subprocess.CompletedProcess(args, 0, json.dumps([obj]), "")
            if args[:len(prefix)+1] == [*prefix, "ps"]:
                return life.subprocess.CompletedProcess(args, 0, "", "")
            return life.subprocess.CompletedProcess(args, 1, "", "No such object")
        def unit(name, prop):
            name = name.removesuffix(".service")
            return dict(FragmentPath=str(units/(name+".service")), DropInPaths=" ".join(
                str(p) for p in (units/(name+".service.d")).glob("*.conf")), ActiveState="active" if name in active else "inactive",
                Result="success", MainPID="0")[prop]
        self.enterContext(patch.object(s, "run", side_effect=docker_systemd))
        self.enterContext(patch.object(life.subprocess, "run", side_effect=inspect))
        self.enterContext(patch.object(life, "unit", side_effect=unit))
        op = dict(command="restore", restore_format=2, id="d"*32, dest=str(dest), seal="seal", phase="stage", original=installed,
                  candidate=candidate, ownership={}, running=[life.AGENT], enabled=[], began=0, made=[["release", new.name]])
        work = life.workdir(op, "restore", data.parent)
        staged = work/"staged"
        for st, cfg, db in ((installed, config, data), (candidate, staged/"config", staged/"data")):
            cfg.mkdir(parents=True, exist_ok=True)
            db.mkdir(exist_ok=True)
            (cfg/"inventory.json").write_text(json.dumps(st))
            (db/"answer").write_text(st["install_id"])
        life.stage_trees(op, staged)
        meta = dict(maintenance_format=2, role="server", release=new.name, created="then", published_k=7)
        @contextmanager
        def reader(*args):
            yield lambda n: (new/"SHA256SUMS").read_bytes() if n.endswith("SHA256SUMS") else json.dumps(candidate).encode()
        original = Path.lstat
        private = lambda path: SimpleNamespace(st_mode=0o100600, st_uid=0) if path.parent == dest else original(path)
        with patch.object(Path, "lstat", private), patch.object(life, "destination", return_value=dest), \
             patch.object(life.snapshot, "verify", return_value=meta), patch.object(life, "archive_reader", reader), \
             patch.object(life.inventory, "validate"), patch.object(life, "known_release"), patch.object(life, "match_backup"), \
             patch.object(life, "recovery_release", return_value=new), patch.object(life, "restore_login"):
            if interrupt:
                with self.assertRaises(KeyboardInterrupt):
                    life.restore(dest, True, expected="seal")
                with self.assertRaisesRegex(ValueError, "original seal"):
                    life.restore(dest, True, expected="wrong")
                journal = life.OP.read_bytes()
                drop = units/(names[0]+".d")/"owner.conf"
                drop.parent.mkdir(exist_ok=True)
                drop.write_text("[Service]")
                with self.assertRaisesRegex(ValueError, "drop-in"):
                    life.restore(dest, True, expected="seal")
                self.assertEqual(life.OP.read_bytes(), journal)
                drop.unlink()
                drop.parent.rmdir()
                foreign = self.root/"foreign"
                s.CURRENT.unlink()
                s.CURRENT.symlink_to(foreign)
                with self.assertRaisesRegex(ValueError, "selected release"):
                    life.restore(dest, True, expected="seal")
                self.assertEqual(s.CURRENT.readlink(), foreign)
                self.assertEqual(life.OP.read_bytes(), journal)
                s.CURRENT.unlink()
                s.CURRENT.symlink_to(old)
                with patch.dict(network, Id="9"*64), self.assertRaisesRegex(ValueError, "network.*changed"):
                    life.restore(dest, True, expected="seal")
                self.assertEqual(life.OP.read_bytes(), journal)
                with self.assertRaisesRegex(ValueError, "Recovered the previous installation"):
                    life.restore(dest, True, expected="seal")
            else:
                with self.assertRaisesRegex(OSError, "candidate unit publication failed"):
                    life.restore(dest, True, expected="seal")
        self.assertEqual(network["Labels"][s.LABEL], installed["install_id"])
        self.assertEqual(s.CURRENT.readlink(), old)
        self.assertEqual((data/"answer").read_text(), installed["install_id"])
        self.assertEqual(json.loads(s.INVENTORY.read_text()), installed)
        self.assertEqual(active, {life.AGENT})
        self.assertFalse(new.exists(), "a release installed solely for the failed replacement")
        self.assertFalse(life.OP.exists())
        for name in names:
            self.assertEqual((units/name).read_bytes(), s.runtime.unit_file(old, installed, name).read_bytes())

    def test_restore_runs_only_its_own_release_or_an_ancestor(self):
        own, older, newer = "c"*40, "a"*40, "b"*40
        (self.root/"BUILD").write_text(own+"\n")
        (self.root/"ancestors").write_text(f"{own}\n{older}\n")
        with patch.object(s, "STAGE", self.root):
            for build in (own, older, older+"+"):
                life.known_release(build)
            for build in (newer, newer+"+", "../"+older):
                with self.subTest(build=build), self.assertRaisesRegex(ValueError, "release"):
                    life.known_release(build)

    def test_restore_refuses_a_predecessor_before_touching_the_host(self):
        from contextlib import contextmanager
        from types import SimpleNamespace
        state, meta, content = self.server_backup()
        dest = self.root/"backup"
        dest.mkdir()
        for name in ("files.tar", "manifest.json", "complete"):
            (dest/name).write_text("seal")
        state.update(complete=True, owned_trees=[str(dest)], units=[])
        meta.update(maintenance_format=2)
        content["config/inventory.json"] = json.dumps(state).encode()
        @contextmanager
        def reader(*args):
            yield content.__getitem__
        original = Path.lstat
        private = lambda path: SimpleNamespace(st_mode=0o100600, st_uid=0) if path.parent == dest else original(path)
        with patch.object(s, "INVENTORY", self.root/"inventory.json"), patch.object(life, "OP", self.root/"operation.json"), \
             patch.object(Path, "lstat", private), patch.object(life, "destination", return_value=dest), \
             patch.object(life.snapshot, "verify", return_value=meta), patch.object(life, "archive_reader", reader), \
             patch.object(life.inventory, "validate"), patch.object(life, "match_backup"), patch.object(s, "run") as run:
            for ref in ("622c96d", "34df884", "4991662", "current"):
                release = self.root/ref
                (release/"units").mkdir(parents=True)
                gateway = release/"units"/(life.GATEWAY+".service")
                directive = "Environment=INFR_MAINTENANCE_FILE="+str(life.FENCE)
                gateway.write_text("[Service]\n"+(directive if ref == "current" else "# "+directive)+
                                   "\nExecStart=/gateway --listen 127.0.0.1:7443 --api 127.0.0.1:7480\n")
                (release/"BUILD").write_text(meta["release"])
                (release/"SHA256SUMS").write_text("".join(
                    f"{life.snapshot.digest(path)}  ./{path.relative_to(release)}\n" for path in (gateway, release/"BUILD")))
                content["release/SHA256SUMS"] = (release/"SHA256SUMS").read_bytes()
                words = "exists outside" if ref == "current" else "cannot pause.*agent.*dashboard"
                with self.subTest(ref=ref), patch.object(s, "STAGE", release), self.assertRaisesRegex(ValueError, words):
                    life.restore(dest, False, expected="seal")
                run.assert_not_called()
                self.assertFalse(life.OP.exists())

    def test_a_restore_retried_after_commit_keeps_the_restored_stores(self):
        opt = self.root/"opt"
        opt.mkdir()
        op_path, fence = opt/"operation.json", opt/"maintenance"
        fence.write_text("paused")
        state = dict(role="agent", build="a"*40, producer="1"*32)
        op = dict(command="restore", phase="check", candidate=state, original=None, running=[life.AGENT],
                  enabled=[life.AGENT], id="d"*32, began=0, work={})
        meta = dict(role="agent", release="a"*40)
        with patch.object(life, "OP", op_path), patch.object(life, "FENCE", fence), \
             patch.object(life, "workdir", return_value=self.root), \
             patch.object(life, "record", side_effect=lambda path, value: path.write_text(json.dumps(value))), \
             patch.object(life, "inhibit"), patch.object(life, "tree_switch") as switch, \
             patch.object(life, "checked_start") as check, \
             patch.object(life, "finish") as finish:
            with patch.object(life, "resume_services", side_effect=KeyboardInterrupt), self.assertRaises(KeyboardInterrupt):
                life.restore_checked(op, self.root, state, meta, None)
            check.assert_called_once()
            saved = json.loads(op_path.read_text())
            self.assertEqual(saved["phase"], "committed")
            self.assertTrue(fence.exists())
            with patch.object(life, "resume_services") as resume:
                life.restore_checked(saved, self.root, state, meta, None)
            check.assert_called_once()
            switch.assert_not_called()
            resume.assert_called_once()
            finish.assert_called_once()
            self.assertFalse(fence.exists())

    def test_finished_commands_have_a_receipt_after_the_journal_is_gone(self):
        import contextlib
        import io
        opt, config = self.root/"opt", self.root/"etc"
        opt.mkdir()
        config.mkdir()
        inv = config/"inventory.json"
        state = dict(role="agent", build="a"*40, producer="1"*32, complete=True)
        inv.write_text(json.dumps(state))
        row = self.root/"last-write"
        row.write_text("acknowledged")
        (opt/"BUILD").write_text(state["build"])
        original = Path.lstat
        from types import SimpleNamespace
        def private(path):
            if path.name in ("complete", "manifest.json", "files.tar"):
                return SimpleNamespace(st_mode=0o100600, st_uid=0)
            return original(path)
        with patch.object(s, "INVENTORY", inv), patch.object(s, "OPT", opt), patch.object(s, "STAGE", opt), \
             patch.object(life, "OP", opt/"operation.json"), patch.object(Path, "lstat", private), \
             patch.object(life, "destination", side_effect=lambda d,st:d), patch.object(life.inventory, "validate"), \
             patch.object(s, "checked", side_effect=lambda p:p.read_bytes()), \
             patch.object(life, "record", side_effect=lambda p,v:p.write_text(json.dumps(v))):
            for i, command in enumerate(("backup", "upgrade", "restore")):
                dest = self.root/command
                dest.mkdir()
                seal = str(i+1)*64
                for name in ("complete", "manifest.json", "files.tar"):
                    (dest/name).write_text(seal)
                op = dict(command=command, dest=str(dest), phase="committed", target=state["build"],
                          seal=seal, id=str(i+1)*32, began=0)
                life.record(life.OP, op)
                life.finish(op, dest)
                self.assertFalse(life.OP.exists())
                with self.subTest(command=command), contextlib.redirect_stdout(io.StringIO()) as output:
                    if command == "restore":
                        life.restore(dest, False, expected=seal)
                    else:
                        life.backup_or_upgrade(command, dest)
                    self.assertIn("already complete", output.getvalue())
                    self.assertIn(op["id"], output.getvalue())
                    self.assertIn(seal, inv.read_text())
                self.assertEqual(row.read_text(), "acknowledged")
            with self.assertRaisesRegex(ValueError, "SHA-256 retained independently"):
                life.restore(dest, False, expected="wrong")

    def test_wrong_retry_keeps_a_pending_stage(self):
        inv = self.root/"operation.json"
        op = dict(command="restore", phase="stage", dest="/backups/mine", seal="a"*64, original=None, work={})
        inv.write_text(json.dumps(op))
        with patch.object(life, "OP", inv), patch.object(s, "checked", side_effect=lambda p:p.read_bytes()), \
             patch.object(sys, "argv", ["restore", "/backups/other", "--expect-sha256", "b"*64]):
            with self.assertRaisesRegex(ValueError, "original seal"):
                life.main("restore")
            self.assertEqual(json.loads(inv.read_text()), op)

    def test_a_restore_that_fails_before_its_switch_removes_what_it_made(self):
        opt, var = self.root/"opt", self.root/"var"
        var.mkdir()
        release = opt/"releases"/("b"*40)
        release.mkdir(parents=True)
        staging = var/(".infrensic-restore-"+"d"*32)
        (staging/"staged/data/server").mkdir(parents=True)
        (staging/"staged/data/server/ca-key.pem").write_text("key")
        st = staging.stat()
        op = dict(command="restore", phase="stage", id="d"*32, prior=None, candidate={},
                  work=dict(restore=dict(path=str(staging), identity=[st.st_dev, st.st_ino])),
                  made=[["directory", str(opt)], ["account", "infrensic"], ["image", "postgres@sha256:"+"e"*64],
                        ["release", release.name]])
        calls = []
        def run(*args, **kwargs):
            calls.append(args)
        def failing(*args):
            (opt/"operation.json").write_text(json.dumps(op))
            raise ValueError("docker pull failed")
        with patch.object(s, "OPT", opt), patch.object(s, "CURRENT", opt/"current"), \
             patch.object(life, "OP", opt/"operation.json"), patch.object(life, "restore", side_effect=failing), \
             patch.object(s, "checked", side_effect=lambda p: p.read_bytes()), patch.object(s, "run", side_effect=run), \
             patch.object(s.runtime, "inspect", return_value={"Id": "sha256:image"}), patch.object(life.inventory, "no_mounts"), \
             patch.object(life.subprocess, "check_output", return_value=b""), \
             patch.object(life.subprocess, "run", return_value=unittest.mock.Mock(returncode=0)), \
             patch.object(sys, "argv", ["restore", "/backups/one", "--expect-sha256", "f"*64]):
            with self.assertRaisesRegex(ValueError, "docker pull"):
                life.main("restore")
        self.assertFalse(staging.exists())
        self.assertFalse(opt.exists())
        self.assertIn(("userdel", "infrensic"), calls)
        self.assertIn((*s.runtime.prefix("docker"), "image", "rm", "postgres@sha256:"+"e"*64), calls)

    def test_a_failed_restore_on_a_live_host_keeps_what_it_did_not_make(self):
        opt = self.root/"opt"
        (opt/"releases"/("a"*40)).mkdir(parents=True)
        prior = dict(command="upgrade", phase="check", dest="/backups/one")
        op = dict(command="restore", phase="stage", id="d"*32, prior=prior, work={}, made=[])
        def failing(*args):
            (opt/"operation.json").write_text(json.dumps(op))
            raise ValueError("refused")
        with patch.object(s, "OPT", opt), patch.object(life, "OP", opt/"operation.json"), \
             patch.object(life, "restore", side_effect=failing), patch.object(s, "run") as run, \
             patch.object(s, "checked", side_effect=lambda p: p.read_bytes()), \
             patch.object(life, "record", side_effect=lambda path, value: path.write_text(json.dumps(value))), \
             patch.object(sys, "argv", ["restore", "/backups/one", "--expect-sha256", "f"*64]):
            with self.assertRaisesRegex(ValueError, "refused"):
                life.main("restore")
        run.assert_not_called()
        self.assertTrue((opt/"releases"/("a"*40)).is_dir())
        self.assertEqual(json.loads((opt/"operation.json").read_text()), prior)

    def test_purge_refuses_an_inventory_of_another_installation(self):
        data, etc = self.root/"data", self.root/"etc"
        (data/"agent/identity").mkdir(parents=True)
        etc.mkdir()
        (data/"agent/identity/producer-id").write_text("2"*32+"\n")
        (etc/"install.env").write_text(f"POSTGRES_IMAGE=x\nINSTALL_ID={'3'*32}\nOTLP_NAME=y\n")
        agent = dict(role="agent", producer="1"*32)
        server = dict(producer="2"*32, install_id="4"*32)
        with patch.object(s, "AGENT", data/"agent"), patch.object(s, "DATA", data), patch.object(s, "ETC", etc), \
             patch.object(s, "checked", side_effect=lambda p: p.read_bytes()):
            for state in (agent, server, dict(agent, producer=None), dict(role="agent")):
                with self.subTest(state=state), self.assertRaisesRegex(ValueError, "Kept everything"):
                    life.same_installation(state)
            life.same_installation(dict(agent, producer="2"*32))
            life.same_installation(dict(server, install_id="3"*32))
            # The first attempt checked both before it removed anything. Its retry finds the data gone.
            (data/"agent/identity/producer-id").unlink()
            life.same_installation(dict(agent, purging=True))
            with self.assertRaisesRegex(ValueError, "Kept everything"):
                life.same_installation(agent)

    def test_purge_checks_the_installation_before_any_removal(self):
        opt = self.root/"opt"
        opt.mkdir()
        with patch.object(life, "OP", opt/"operation.json"), patch.object(s, "checked", return_value=b"{}"), \
             patch.object(life.inventory, "validate"), patch.object(life.inventory, "uninstall") as uninstall, \
             patch.object(life, "same_installation", side_effect=ValueError("Kept everything.")) as same:
            with patch.object(sys, "argv", ["uninstall", "--purge"]), self.assertRaisesRegex(ValueError, "Kept"):
                life.main("uninstall")
            uninstall.assert_not_called()
            same.reset_mock()
            with patch.object(sys, "argv", ["uninstall"]):
                life.main("uninstall")
            same.assert_not_called()
            uninstall.assert_called_once_with(False)

    def server_backup(self):
        import pwd
        owner = pwd.getpwuid(os.getuid())
        service, gid = 4242, 4343
        pins = {"clickhouse/clickhouse-server": "clickhouse/clickhouse-server@sha256:"+"1"*64,
                "postgres": "postgres@sha256:"+"2"*64}
        state = dict(build="a"*40, install_id="3"*32, producer="4"*32, images=pins, service_uid=service,
                     owner_dir=owner.pw_dir+"/.config/infrensic",
                     settings=dict(build="a"*40, owner=owner.pw_name, otlp_listen="127.0.0.1:4318", otlp_name="127.0.0.1",
                                   gateway_listen="127.0.0.1:7443", gateway_name="127.0.0.1", gateway_ip="127.0.0.1"))
        secret = b"5"*64
        content = {"release/BUILD": state["build"].encode(),
                   "release/images.lock": f"clickhouse/clickhouse-server:24 sha256:{'1'*64}\npostgres:16 sha256:{'2'*64}\n".encode(),
                   "config/credentials/clickhouse": secret,
                   "data/agent/identity/producer-id": state["producer"].encode()}
        content.update({k: v.encode() for k, v in life.runtime_files(state).items()})
        content["config/credentials/clickhouse-user.xml"] = (
            '<clickhouse><users><default replace="1">\n<password_sha256_hex>'+hashlib.sha256(secret).hexdigest()+
            '</password_sha256_hex><networks><ip>::/0</ip></networks>\n<profile>default</profile><quota>default</quota>'
            '</default></users></clickhouse>\n').encode()
        def entry(kind, uid=0, group=0, mode=None, **more):
            return dict(type=kind, uid=uid, gid=group, size=1, mode=mode or (0o700 if kind == "directory" else 0o600), **more)
        files = {"release": entry("directory", mode=0o755), "release/BUILD": entry("file", mode=0o644),
                 "release/images.lock": entry("file", mode=0o644), "config": entry("directory"),
                 "config/inventory.json": entry("file"), "config/install.env": entry("file"),
                 "config/http.xml": entry("file", mode=0o644), "config/pg_hba.conf": entry("file", mode=0o644),
                 "config/credentials": entry("directory"),
                 "config/credentials/clickhouse-user.xml": entry("file", uid=101),
                 "data": entry("directory", group=gid, mode=0o710), "data/agent": entry("directory"),
                 "data/agent/identity": entry("directory"), "data/server": entry("directory", service, gid),
                 "data/server/ca.pem": entry("file", service, gid, 0o644),
                 "data/postgres": entry("directory", 70, 70), "data/postgres/global": entry("directory", 70, 70),
                 "data/postgres/PG_VERSION": entry("file", 70, 70), "data/postgres/global/pg_control": entry("file", 70, 70),
                 "data/clickhouse": entry("directory", 101, 101), "data/clickhouse/store": entry("directory", 101, 101),
                 "data/clickhouse/store/part": entry("file", 101, 101, 0o640),
                 "data/clickhouse/data": entry("symlink", 101, 101, 0o777, target="store"),
                 "infr.toml": entry("file", owner.pw_uid, owner.pw_gid),
                 "console.token": entry("file", owner.pw_uid, owner.pw_gid)}
        for name in ("postgres", "postgres-bootstrap", "ingest.token", "clickhouse"):
            files["config/credentials/"+name] = entry("file")
        for name in ("key.pem", "producer-id", "certificate.json"):
            files["data/agent/identity/"+name] = entry("file")
        for name in ("ca-key.pem", "api-token", "api-tokens"):
            files["data/server/"+name] = entry("file", service, gid)
        meta = dict(role="server", release=state["build"], installation=state["install_id"], images=pins, files=files,
                    service_gid=gid, published_k=7, markers=dict(postgres="infrensic receipt layout 4",
                                                                 clickhouse="infrensic store schema 6"))
        return state, meta, content

    def test_cold_archive_requires_nonempty_files_and_a_standalone_postgres(self):
        state, meta, content = self.server_backup()
        files = meta["files"]
        with patch.object(s, "image_pins", return_value=state["images"]):
            for name in ("data/agent/identity/key.pem", "data/postgres/global/pg_control"):
                with self.subTest(name=name), patch.dict(files, {name:dict(files[name], size=0)}):
                    with self.assertRaisesRegex(ValueError, "empty.*"+name):
                        life.match_backup(meta, state, content.__getitem__)
            for name in ("standby.signal", "recovery.signal", "backup_label"):
                path = "data/postgres/"+name
                with self.subTest(name=name), patch.dict(files, {path:dict(files["data/postgres/PG_VERSION"], size=0)}):
                    with self.assertRaisesRegex(ValueError, "recovery state "+name):
                        life.match_backup(meta, state, content.__getitem__)
            life.match_backup(meta, state, content.__getitem__)

    def test_backup_installation_marker_matches_the_inventory(self):
        state, meta, content = self.server_backup()
        marker = "data/.infrensic-id"
        with patch.object(s, "image_pins", return_value=state["images"]):
            # A predecessor with no marker can still be backed up for upgrade.
            life.match_backup(meta, state, content.__getitem__)
            state["identity_version"] = 1
            with self.assertRaisesRegex(ValueError, "installation identity"):
                life.match_backup(meta, state, content.__getitem__)
            meta["files"][marker] = dict(type="file", uid=0, gid=0, mode=0o600)
            content[marker] = b"wrong"
            with self.assertRaisesRegex(ValueError, "installation identity"):
                life.match_backup(meta, state, content.__getitem__)
            content[marker] = (state["install_id"] + "\n").encode()
            life.match_backup(meta, state, content.__getitem__)

    def test_owner_login_allows_only_the_owners_groups(self):
        state, meta, content = self.server_backup()
        gid = meta["files"]["infr.toml"]["gid"]
        with patch.object(os, "getgrouplist", return_value=[gid, gid+1]), patch.object(s, "image_pins", return_value=state["images"]):
            meta["files"]["console.token"]["gid"] = gid+1
            life.match_backup(meta, state, content.__getitem__)
            meta["files"]["console.token"]["gid"] = gid+2
            with self.assertRaisesRegex(ValueError, "group|owner"):
                life.match_backup(meta, state, content.__getitem__)

    def test_rollback_login_preserves_each_exported_group(self):
        from types import SimpleNamespace
        state = dict(settings=dict(owner="installer"))
        owner = SimpleNamespace(pw_name="installer", pw_uid=os.getuid(), pw_gid=41)
        saved = self.root/"login"
        groups = {"console.token":42, "infr.toml":41}
        def export(args, **kw):
            name = args[-1]
            return json.dumps(dict(content=name.encode().hex(), gid=groups[name]))
        with patch.object(s, "STAGE", Path(life.__file__).parent), patch.object(life.pwd, "getpwnam", return_value=owner), \
             patch.object(s, "as_user", return_value=dict(extra_groups=[])), patch.object(os, "getgrouplist", return_value=[41,42]), \
             patch.object(s, "checked", side_effect=lambda p:p.read_bytes()), \
             patch.object(life.subprocess, "check_output", side_effect=export), patch.object(s, "run") as publish, \
             patch.object(s, "write", side_effect=lambda p,d,**kw: p.write_bytes(d.encode() if isinstance(d,str) else d)):
            life.save_login(state, saved)
            life.restore_login(state, saved)
            values = json.loads(publish.call_args.kwargs["input"])
            self.assertEqual({k:v["gid"] for k,v in values.items()}, groups)
            self.assertIn(42, publish.call_args.kwargs["extra_groups"])
            self.assertEqual(bytes.fromhex(values["console.token"]["content"]), b"console.token")

    def test_database_files_keep_the_validated_modes_on_disk(self):
        state, meta, content = self.server_backup()
        part, pg = "data/clickhouse/store/part", "data/postgres/global/pg_control"
        alias = "data/clickhouse/second-part"
        meta["files"][part]["mode"] = 0o440
        meta["files"][pg]["mode"] = 0o640
        meta["files"][alias] = dict(meta["files"][part], type="hardlink", target=part)
        for name, info in meta["files"].items():
            path = self.root/name
            if info["type"] == "directory":
                path.mkdir()
            elif info["type"] == "file":
                path.write_bytes(content.get(name, b"saved"))
        with patch.object(s, "image_pins", return_value=state["images"]), patch.object(os, "chown"):
            life.match_backup(meta, state, content.__getitem__)
            life.publish_metadata(self.root, meta, state, None)
            for name, mode in ((part, 0o440), (pg, 0o640), (alias, 0o440)):
                with self.subTest(name=name):
                    self.assertEqual((self.root/name).stat().st_mode & 0o777, mode)
            self.assertTrue((self.root/alias).samefile(self.root/part))
            meta["files"][alias]["mode"] = 0o600
            with self.assertRaisesRegex(ValueError, "hard link"):
                life.match_backup(meta, state, content.__getitem__)

    def test_server_archive_metadata_comes_from_the_installer_table(self):
        state, meta, content = self.server_backup()
        read = lambda name: content[name]
        with patch.object(s, "image_pins", return_value=state["images"]):
            life.match_backup(meta, state, read)
            changes = {"data/server/ca-key.pem": dict(mode=0o640), "data/server/api-token": dict(uid=0),
                       "config/credentials/ingest.token": dict(mode=0o644), "data/postgres/PG_VERSION": dict(mode=0o4600),
                       "data/clickhouse/store/part": dict(mode=0o666), "config/credentials/clickhouse-user.xml": dict(uid=0),
                       "console.token": dict(mode=0o640), "data": dict(mode=0o711)}
            for name, change in changes.items():
                with self.subTest(name=name), patch.dict(meta["files"], {name: dict(meta["files"][name], **change)}):
                    with self.assertRaisesRegex(ValueError, "owner|mode"):
                        life.match_backup(meta, state, read)
            for name, target in (("data/clickhouse/data", "/etc"), ("data/clickhouse/data", "../server"),
                                 ("data/clickhouse/chain", "data"), ("data/server/link", "ca.pem")):
                link = dict(type="symlink", uid=101, gid=101, mode=0o777, target=target)
                with self.subTest(link=name+" -> "+target), patch.dict(meta["files"], {name: link}):
                    with self.assertRaisesRegex(ValueError, "link"):
                        life.match_backup(meta, state, read)
            with patch.dict(meta["files"], {"data/server/extra": dict(type="file", uid=0, gid=0, mode=0o600)}), \
                 self.assertRaisesRegex(ValueError, "owner"):
                life.match_backup(meta, state, read)
            with patch.dict(meta["files"], {"config/other.env": dict(type="file", uid=0, gid=0, mode=0o600)}), \
                 self.assertRaisesRegex(ValueError, "Unexpected backup path"):
                life.match_backup(meta, state, read)
            env = content["config/install.env"].replace(state["images"]["postgres"].encode(), b"postgres@sha256:"+b"9"*64)
            with patch.dict(content, {"config/install.env": env}), self.assertRaisesRegex(ValueError, "install.env"):
                life.match_backup(meta, state, read)
            with patch.dict(content, {"release/images.lock": b"postgres:16 sha256:"+b"9"*64+b"\n"}), \
                 self.assertRaisesRegex(ValueError, "image digests"):
                life.match_backup(meta, state, read)

    def test_restore_runs_only_independently_verified_release_code(self):
        own, saved = "c"*40, "a"*40
        stage, opt = self.root/"stage", self.root/"opt"
        stage.mkdir()
        (stage/"BUILD").write_text(own)
        kept = opt/"releases"/saved
        kept.mkdir(parents=True)
        def release(path, build, program=b"#!/bin/sh\nexit 0\n"):
            (path/"BUILD").write_text(build)
            (path/"install").write_bytes(program)
            (path/"SHA256SUMS").write_text("".join(f"{hashlib.sha256((path/n).read_bytes()).hexdigest()}  ./{n}\n"
                                                   for n in ("BUILD", "install")))
        release(kept, saved)
        with patch.object(s, "STAGE", stage), patch.object(s, "OPT", opt), patch.object(s, "run") as run:
            self.assertEqual(life.recovery_release(saved, None), kept)
            with self.assertRaisesRegex(ValueError, "--release-dir"):
                life.recovery_release("b"*40, None)
            # A program changed after its manifest, or a manifest rewritten to match it, is refused or
            # differs from the archived manifest that the independently kept seal covers.
            (kept/"install").write_bytes(b"#!/bin/sh\nrm -rf /\n")
            with self.assertRaisesRegex(ValueError, "checksum"):
                life.recovery_release(saved, None)
            release(kept, "b"*40)
            with self.assertRaisesRegex(ValueError, "different build"):
                life.recovery_release(saved, None)
            run.assert_not_called()

    def test_restore_names_the_reader_for_a_legacy_backup_before_staging(self):
        from types import SimpleNamespace
        import io
        import tarfile
        state, manifest, content = self.server_backup()
        state["complete"] = True
        content["config/inventory.json"] = json.dumps(state).encode()
        for writer, fields in (("7d22a2b", {}), ("67c00ae", dict(service_gid=manifest["service_gid"], running=[], enabled=[]))):
            dest = self.root/writer
            dest.mkdir()
            archive = dest/"files.tar"
            with tarfile.open(archive, "w") as tar:
                for name, info in manifest["files"].items():
                    member = tarfile.TarInfo(name)
                    member.uid, member.gid, member.mode = info["uid"], info["gid"], info["mode"]
                    if info["type"] == "file":
                        data = content.get(name, b"saved")
                        member.size = len(data)
                        tar.addfile(member, io.BytesIO(data))
                    else:
                        member.type = tarfile.DIRTYPE if info["type"] == "directory" else tarfile.SYMTYPE
                        member.linkname = info.get("target", "")
                        tar.addfile(member)
            meta = dict(manifest, files=life.snapshot.scan(archive), archive_sha256=life.snapshot.digest(archive), version=1)
            del meta["service_gid"]
            meta.update(fields)
            (dest/"manifest.json").write_text(json.dumps(meta))
            (dest/"complete").write_text(life.snapshot.digest(dest/"manifest.json"))
            original = Path.lstat
            def private(path):
                return SimpleNamespace(st_mode=0o100600, st_uid=0) if path.parent == dest else original(path)
            with self.subTest(writer=writer), patch.object(life, "OP", self.root/"operation.json"), \
                 patch.object(s, "INVENTORY", self.root/"inventory.json"), patch.object(life, "destination", return_value=dest), \
                 patch.object(Path, "lstat", private), patch.object(life, "known_release"), patch.object(life.inventory, "validate"), \
                 patch.object(s, "image_pins", return_value=state["images"]), patch.object(s, "run") as run:
                with self.assertRaisesRegex(ValueError, "installer.*"+writer):
                    life.restore(dest, False, expected=(dest/"complete").read_text())
                self.assertFalse(life.OP.exists())
                run.assert_not_called()

    def test_restore_refuses_without_the_independently_kept_seal(self):
        from types import SimpleNamespace
        dest = self.root/"backup"
        dest.mkdir()
        for name in ("complete", "manifest.json", "files.tar"):
            (dest/name).write_text("a"*64 if name == "complete" else "{}")
        original = Path.lstat
        private = lambda path: SimpleNamespace(st_mode=0o100600, st_uid=0) if path.parent == dest else original(path)
        with patch.object(life, "OP", self.root/"operation.json"), patch.object(s, "INVENTORY", self.root/"inventory.json"), \
             patch.object(life, "destination", return_value=dest), patch.object(Path, "lstat", private), \
             patch.object(life.snapshot, "verify") as verify, patch.object(s, "run") as run:
            for expected in (None, "", "b"*64):
                with self.subTest(expected=expected), self.assertRaisesRegex(ValueError, "SHA-256 retained independently"):
                    life.restore(dest, False, expected=expected)
            verify.assert_not_called()
            run.assert_not_called()

    def test_restore_stops_writers_whose_unit_file_is_gone_or_refuses(self):
        state = dict(role="agent")
        for values, refused in [(dict(FragmentPath="", MainPID="917", ActiveState="active"), "process"),
                                (dict(FragmentPath="", MainPID="0", ActiveState="deactivating"), "process"),
                                (dict(FragmentPath="/usr/lib/systemd/system/infrensic-agent.service"), "fragment"),
                                (dict(FragmentPath="", MainPID="0", ActiveState="inactive"), None)]:
            with self.subTest(values=values), patch.object(life, "inhibit"), patch.object(life, "stop") as stop, \
                 patch.object(life, "unit", side_effect=lambda n, p: values[p]), \
                 patch.object(life.inventory, "docker_objects", return_value=[]):
                if refused:
                    with self.assertRaisesRegex(ValueError, refused):
                        life.quiet(state)
                else:
                    life.quiet(state)
                stop.assert_not_called()
        server = dict(network="infrensic")
        with patch.object(life, "inhibit"), patch.object(life, "stop"), patch.object(life, "services", return_value=[]), \
             patch.object(life.inventory, "docker_objects", return_value=[("container", "9"*64)]), \
             self.assertRaisesRegex(ValueError, "container remains"):
            life.quiet(server)

    def test_no_service_can_start_while_a_cold_copy_is_taken(self):
        units = self.root/"units"
        units.mkdir()
        names = list(life.DATABASES)
        drop = lambda n: units/(n+".service.d")/"90-infrensic-maintenance.conf"
        loaded = lambda n, p: str(drop(n)) if drop(n).exists() else ""
        with patch.object(s, "UNITS", units), patch.object(s, "run") as run, patch.object(life, "unit", side_effect=loaded), \
             patch.object(s, "write", side_effect=lambda p, d, m: (p.write_text(d), p.chmod(m))), \
             patch.object(s, "checked", side_effect=lambda p, m: p.read_bytes()):
            life.inhibit({}, names, True)
            for name in names:
                self.assertEqual(drop(name).read_text(), f"[Unit]\nConditionPathExists=!{life.OP}\n")
            run.assert_called_with("systemctl", "daemon-reload")
            drop(names[0]).write_text("[Unit]\nConditionPathExists=/elsewhere\n")
            with self.assertRaisesRegex(ValueError, "changed"):
                life.inhibit({}, names, False)
            drop(names[0]).write_text(f"[Unit]\nConditionPathExists=!{life.OP}\n")
            life.inhibit({}, names, False)
            self.assertEqual(list(units.iterdir()), [])
        with patch.object(s, "UNITS", units), patch.object(s, "run"), patch.object(life, "unit", return_value=""), \
             patch.object(s, "write"), self.assertRaisesRegex(ValueError, "did not load"):
            life.inhibit({}, names, True)

    def test_rollback_stops_a_candidate_database_that_failed_and_lets_the_original_start_again(self):
        # A candidate PostgreSQL that cannot start ends failed after systemd's restarts. Its copy is
        # discarded, so it need not have stopped cleanly: only no process and no container may remain.
        values = dict(FragmentPath=None, ActiveState="failed", Result="exit-code", MainPID="0")
        state = dict(network="infrensic")
        def show(name, prop):
            return str(s.UNITS/(name+".service")) if prop == "FragmentPath" else values[prop]
        with patch.object(life, "inhibit"), patch.object(s, "run"), patch.object(life, "unit", side_effect=show), \
             patch.object(life.inventory, "docker_objects", return_value=[("network", "1"*64)]):
            with self.assertRaisesRegex(ValueError, "did not stop cleanly"):
                life.quiet(state)
            life.quiet(state, clean=False)
            with patch.dict(values, MainPID="77", ActiveState="deactivating"), self.assertRaisesRegex(ValueError, "did not stop"):
                life.quiet(state, clean=False)
        opt = self.root/"opt"
        (opt/"releases"/("a"*40)).mkdir(parents=True)
        original = dict(role="agent", build="a"*40, producer="1"*32)
        op = dict(original=original, candidate=dict(original, build="b"*40), phase="check", work={},
                  running=[], enabled=[life.AGENT])
        calls = []
        with patch.object(s, "OPT", opt), patch.object(life, "OP", opt/"operation.json"), \
             patch.object(life, "record"), patch.object(life, "quiet") as quiet, patch.object(life, "switch"), \
             patch.object(life, "units"), patch.object(life, "inhibit"), \
             patch.object(life, "resume_services", side_effect=lambda st, o: calls.append("resume")), \
             patch.object(life.subprocess, "run", side_effect=lambda args, **kw: calls.append(args[:2])):
            (opt/"operation.json").write_text("{}")
            life.rollback(op)
        quiet.assert_called_once_with(op["candidate"], clean=False)
        self.assertEqual(calls, [["systemctl", "reset-failed"], "resume"])
