"""Install and retry using a private filesystem and canned local engine observations."""
import json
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
import runtime
import server as s


class RuntimeInstallTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for key in ("ETC", "DATA", "OPT", "RUN", "CLI", "UNITS"):
            self.enterContext(patch.object(s, key, self.root/key))
        self.enterContext(patch.object(s, "INVENTORY", s.ETC/"inventory.json"))
        self.enterContext(patch.object(s, "CREDS", s.ETC/"credentials"))
        self.pins = {repo: repo+"@sha256:"+"a"*64 for repo in ("postgres", "clickhouse/clickhouse-server")}
        self.owner = SimpleNamespace(pw_dir=str(self.root/"home"), pw_name="owner", pw_uid=1000)
        self.settings = dict(project="orchard", owner="owner", owner_uid=1000, home=self.owner.pw_dir,
                             build="e"*40, otlp_name="localhost", otlp_listen="127.0.0.1:4318",
                             gateway_name="localhost", gateway_listen="127.0.0.1:7443", gateway_ip="127.0.0.1")
        self.enterContext(patch.object(s, "write", side_effect=lambda path, value, *a, **kw: path.write_text(value)))

    def install(self, engine):
        calls = []
        prefix = runtime.prefix(engine)
        def run(cmd, **kw):
            if cmd[0] == "getent":
                return subprocess.CompletedProcess(cmd, 2)
            self.assertEqual(list(cmd[:len(prefix)]), prefix)
            cmd = list(cmd[len(prefix):])
            calls.append(cmd)
            if cmd[1:2] == ["inspect"]:
                return subprocess.CompletedProcess(cmd, 1, "", "No such "+cmd[0]+": "+cmd[-1])
            return subprocess.CompletedProcess(cmd, int("exists" in cmd), "", "")

        with patch.object(subprocess, "run", side_effect=run), patch.object(runtime, "require"):
            state = s.initial_inventory(self.settings, self.owner, self.pins, engine)
            self.assertEqual(json.loads(s.INVENTORY.read_text()), state)
            self.assertEqual(state["runtime"], engine)
            self.assertCountEqual(state["pulled_images"], self.pins.values())
            with patch.object(s.pwd, "getpwnam", return_value=self.owner):
                inventory.validate(state)
            s.CREDS.mkdir()
            (s.CREDS/"clickhouse").write_bytes(b"fixture")
            with patch.object(s, "directory"), patch.object(s, "secret"), patch.object(s, "checked", side_effect=lambda p:p.read_bytes()):
                s.stores(state, self.pins, changing=False)
            for repo, pin in self.pins.items():
                ref = pin
                if engine == "podman":
                    ref = ("docker.io/" if "/" in repo else "docker.io/library/") + pin
                self.assertIn(["image", "inspect", ref], calls)
                self.assertIn(["pull", ref], calls)
                self.assertIn("="+ref+"\n", (s.ETC/"install.env").read_text())
            self.assertEqual((s.ETC/"install.env").read_text(), lifecycle.runtime_files(state)["config/install.env"])
            self.assertIn(["network", "create", "--driver", "bridge", "--label", s.LABEL+"="+state["install_id"], "infrensic"], calls)

    def test_docker_install_records_and_pulls_the_locked_images(self):
        self.install("docker")

    def test_podman_install_records_and_pulls_the_locked_images(self):
        self.install("podman")

    def test_existing_unlabelled_network_refuses_fresh_inventory_and_resume(self):
        for engine in ("docker", "podman"):
            state = dict(runtime=engine, install_id="f"*32)
            def existing(st, kind, name):
                self.assertIsNotNone(st)
                return dict(Id="foreign", Labels={}) if kind == "network" else dict(Id="image")
            with self.subTest(engine=engine), patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 2)), \
                 patch.object(runtime, "inspect", side_effect=existing), patch.object(s, "run") as change:
                with self.assertRaisesRegex(SystemExit, "outside an install inventory"):
                    s.initial_inventory(self.settings, self.owner, self.pins, engine)
                self.assertFalse(s.INVENTORY.exists())
                with self.assertRaisesRegex(SystemExit, "another installation"):
                    s.stores(state, self.pins, False)
                change.assert_not_called()

    def test_legacy_inventory_stays_on_docker_and_missing_podman_never_switches(self):
        runtime.require.cache_clear()
        self.addCleanup(runtime.require.cache_clear)
        for recorded, expected in (({}, "docker"), ({"runtime": "podman"}, "podman")):
            with patch.object(runtime, "available", side_effect=lambda name: name != expected) as available:
                with self.assertRaisesRegex(ValueError, "recorded "+expected):
                    runtime.choose(recorded)
                available.assert_called_once_with(expected)

    def test_bootstrap_restart_checks_the_label_and_rechecks_the_environment(self):
        s.ETC.mkdir()
        (s.DATA/"postgres").mkdir(parents=True)
        (s.DATA/"postgres/PG_VERSION").touch()
        name = "infrensic-postgres"
        cid = "c"*64
        (s.ETC/(name+".cid")).write_text(cid)
        for engine in ("docker", "podman"):
            state = dict(runtime=engine, install_id="f"*32)
            with self.subTest(engine=engine), patch.object(s, "checked", side_effect=lambda p:p.read_bytes()), \
                 patch.object(runtime, "inspect") as inspect, patch.object(s, "run") as restart:
                before = {"Config": {"Env":["POSTGRES_PASSWORD_FILE="+s.BOOTSTRAP], "Labels": {}}}
                inspect.return_value = before
                with self.assertRaisesRegex(SystemExit, "label"):
                    s.shed_bootstrap(state)
                restart.assert_not_called()
                before["Config"]["Labels"][s.LABEL] = state["install_id"]
                inspect.side_effect = [before, {"Config":{"Env":[], "Labels":{s.LABEL:state["install_id"]}}}]
                s.shed_bootstrap(state)
                restart.assert_called_once_with("systemctl", "restart", name)
                self.assertEqual([call.args for call in inspect.call_args_list[-2:]], [(state,"container",cid), (state,"container",name)])

    def test_restore_records_the_pin_before_pulling_and_uses_the_same_runtime_for_cleanup(self):
        s.OPT.mkdir()
        class Cut(Exception):
            pass
        for engine in ("docker", "podman"):
            state = dict(runtime=engine, images=self.pins, install_id="f"*32)
            work = self.root/engine
            work.mkdir()
            op = dict(phase="stage", original=None, candidate=state)
            with self.subTest(engine=engine), patch.object(lifecycle, "workdir", return_value=work), \
                 patch.object(lifecycle, "unpack"), patch.object(lifecycle, "publish_metadata"), \
                 patch.object(lifecycle, "record"), patch.object(lifecycle, "clean_work"), patch.object(lifecycle, "OP", work/"op"), \
                 patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0)), \
                 patch.object(s, "account", return_value=self.owner), patch.object(runtime, "require"), \
                 patch.object(runtime, "inspect", return_value=None) as inspect, patch.object(s, "run", side_effect=Cut) as pull:
                with self.assertRaises(Cut):
                    lifecycle.restore_checked(op, self.root, state, dict(role="server", release="e"*40), self.root)
                pin = self.pins["postgres"]
                self.assertEqual(op["made"], [["image", pin]])
                ref = runtime.image(state, pin)
                inspect.assert_called_once_with(state, "image", ref)
                pull.assert_called_once_with(*runtime.prefix(engine), "pull", ref)
                with patch.object(inventory, "remove_image") as cleanup:
                    lifecycle.abandon(op)
                    cleanup.assert_called_once_with(state, pin)

    def test_the_shim_is_never_an_engine_even_with_a_loaded_docker_unit(self):
        bin_dir = self.root/"bin"
        bin_dir.mkdir()
        docker, podman = bin_dir/"docker", bin_dir/"podman"
        podman.write_bytes(b"\x7fELF")
        with patch.object(runtime, "Path", side_effect=lambda path: bin_dir/Path(path).name):
            docker.write_text("#!/bin/sh\nexec /usr/bin/podman \"$@\"\n")
            self.assertFalse(runtime.docker_cli())
            docker.unlink()
            docker.symlink_to(podman)
            self.assertFalse(runtime.docker_cli())
            with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "loaded", "")) as run:
                self.assertFalse(runtime.available("docker"))
                self.assertEqual([call.args[0][0] for call in run.call_args_list], ["systemctl"])
            docker.unlink()
            docker.write_bytes(b"\x7fELF")
            self.assertTrue(runtime.docker_cli())
        with patch.object(runtime.os, "geteuid", return_value=1000), patch.object(subprocess, "run") as run:
            self.assertFalse(runtime.available("podman"))
            run.assert_not_called()

    def test_interrupted_empty_host_restore_checks_the_recorded_engine_first(self):
        for engine in ("docker", "podman"):
            candidate = dict(runtime=engine, role="server")
            op = dict(phase="trees", original=None, candidate=candidate)
            with self.subTest(engine=engine), patch.object(runtime, "require", side_effect=ValueError("unavailable")) as require, \
                 patch.object(inventory, "files") as files, self.assertRaisesRegex(ValueError, "unavailable"):
                lifecycle.restore_resources(op)
            require.assert_called_once_with(engine)
            files.assert_not_called()
