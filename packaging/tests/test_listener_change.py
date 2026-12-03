"""Reconfigure an installed server with injected bind and service readiness results."""
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import server as s


class ListenerChangeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for key in ("ETC", "DATA", "SERVER", "AGENT", "STAGE", "CURRENT", "UNITS"):
            path = root/key
            path.mkdir()
            self.enterContext(patch.object(s, key, path))
        self.enterContext(patch.object(s, "INVENTORY", s.ETC/"inventory.json"))
        for path in [s.DATA/"postgres", s.DATA/"clickhouse/store", s.CURRENT/"units"]:
            path.mkdir(parents=True)
        (s.DATA/"postgres/PG_VERSION").touch()
        owner = SimpleNamespace(pw_name="owner", pw_uid=1000, pw_gid=1000, pw_dir=str(root))
        self.enterContext(patch.dict(s.os.environ, SUDO_USER="owner"))
        self.enterContext(patch.object(s.pwd, "getpwnam", return_value=owner))
        pin = "a"*40
        (s.STAGE/"BUILD").write_text(pin)
        self.old = dict(build=pin, owner="owner", owner_uid=1000, home=str(root), otlp_listen="127.0.0.1:4318",
                        otlp_name="localhost", gateway_listen="127.0.0.1:7443", gateway_name="localhost",
                        gateway_ip="127.0.0.1", project="orchard")
        self.state = dict(settings=self.old, units=[], complete=True, service_uid=123, producer="producer",
                          images={"postgres":"postgres@test", "clickhouse/clickhouse-server":"clickhouse@test"}, install_id="1"*32)
        s.INVENTORY.write_text(json.dumps(self.state))
        self.env = s.ETC/"install.env"
        self.env.write_text("original")
        self.enterContext(patch.object(s, "arguments", return_value=SimpleNamespace(
            project="orchard", otlp_listen="127.0.0.1:14318", otlp_name="localhost", gateway_listen=None, gateway_name=None)))
        self.enterContext(patch.object(s, "checked", side_effect=lambda path, *args, **kw: path.read_bytes()
                                     if path in (s.INVENTORY, self.env) else b"producer"))
        def write(path, data, *args, **kw):
            path.write_bytes(data.encode() if isinstance(data, str) else data)
        self.enterContext(patch.object(s, "write", side_effect=write))
        self.enterContext(patch.object(s, "account", return_value=owner))
        self.enterContext(patch.object(s, "image_pins", return_value=self.state["images"]))
        for fn in ("directory", "data_directory", "secret", "enable", "release", "preflight", "shed_bootstrap", "run"):
            self.enterContext(patch.object(s, fn))
        self.enterContext(patch.object(s, "stores", side_effect=lambda state, images, changing:
                                     self.env.write_text(str(state["settings"])) if changing else None))
        self.ready = self.enterContext(patch.object(s, "ready", side_effect=ValueError("candidate failed")))
        self.probe = self.enterContext(patch.object(s, "probe_bind", create=True))

    def test_occupied_changed_listener_never_publishes_or_restarts(self):
        self.probe.side_effect = ValueError("occupied")
        with self.assertRaisesRegex(ValueError, "occupied"):
            s.main()
        self.assertEqual(self.env.read_text(), "original")
        self.assertEqual(json.loads(s.INVENTORY.read_text()), self.state)
        s.run.assert_not_called()
        self.probe.assert_called_once_with(("127.0.0.1", 14318))

    def start_limited(self, failed):
        def systemctl(*args, **kw):
            nonlocal failed
            if args == ("systemctl", "reset-failed", s.SERVICES[2]):
                self.assertEqual(self.env.read_text(), "original")
                failed = False
            if args == ("systemctl", "restart", s.SERVICES[2]):
                if self.env.read_text() != "original":
                    failed = True
                    raise ValueError("candidate failed")
                if failed:
                    raise RuntimeError("start limit reached")
        s.run.side_effect = systemctl

    def test_failed_candidate_restores_the_original_environment(self):
        self.start_limited(False)
        self.ready.side_effect = None
        with patch.object(s, "verify_listeners", create=True), self.assertRaisesRegex(ValueError, "candidate failed"):
            s.main()
        self.assertEqual(self.env.read_text(), "original")
        self.assertEqual(json.loads(s.INVENTORY.read_text()), self.state)
        s.run.assert_any_call("systemctl", "restart", s.SERVICES[2])

    def test_rerun_after_interruption_restores_the_original_before_anything_else(self):
        self.state["listener_rollback"] = "original"
        s.INVENTORY.write_text(json.dumps(self.state))
        self.env.write_text("candidate")
        self.start_limited(True)
        self.ready.side_effect = None
        s.release.side_effect = RuntimeError("reached the install")
        with patch.object(s, "verify_listeners", create=True) as verified, self.assertRaisesRegex(RuntimeError, "reached"):
            s.main()
        self.assertEqual(self.env.read_text(), "original")
        verified.assert_called_once_with(self.old)
        self.assertNotIn("listener_rollback", json.loads(s.INVENTORY.read_text()))
        s.run.assert_any_call("systemctl", "restart", s.SERVICES[2])

    def test_other_commands_wait_for_the_interrupted_change(self):
        pending = dict(self.state, listener_rollback="original")
        import lifecycle
        with patch.object(s, "installed_state", return_value=pending), patch.object(s, "check_units"), \
                patch.object(lifecycle, "main") as operation:
            for role in ("backup", "upgrade", "uninstall", "agent", "join"):
                with self.subTest(role=role), self.assertRaisesRegex(SystemExit, "listener"):
                    s.dispatch(role)
            operation.assert_not_called()
