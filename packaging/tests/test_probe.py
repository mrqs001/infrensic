"""Privileged diagnostics send credentials only over the connection they identified."""
from pathlib import Path
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import doctor


class ProbeTests(unittest.TestCase):
    def test_api_identifies_connected_peer_before_first_request(self):
        for owned in (False, True):
            with self.subTest(owned=owned), patch.object(doctor.http.client, "HTTPConnection") as make:
                conn = make.return_value
                conn.getresponse.return_value.status = 200
                with patch.object(doctor, "identify_peer", create=True,
                                  side_effect=None if owned else PermissionError("listener differs")) as identify:
                    if owned:
                        doctor.http_read(7480, "GET", "/v1/projects", {"Authorization": "Bearer fixture"})
                        identify.assert_called_once()
                        conn.request.assert_called_once()
                    else:
                        with self.assertRaises(PermissionError):
                            doctor.http_read(7480, "GET", "/v1/projects", {"Authorization": "Bearer fixture"})
                        conn.request.assert_not_called()
                    conn.connect.assert_called_once()
                    conn.close.assert_called_once()

    def test_installer_readiness_identifies_the_listener_before_its_credential(self):
        # The installer's API probe and the ClickHouse start check send a bearer and a password.
        sys.path.insert(0, str(doctor.HERE))
        import ready
        import server
        probes = [lambda: server.api("GET", "/v1/projects", "fixture"),
                  lambda: ready.clickhouse()]
        for (number, probe), owned in [(p, o) for p in enumerate(probes) for o in (False, True)]:
            with self.subTest(probe=number, owned=owned), patch.object(doctor.http.client, "HTTPConnection") as make, \
                 patch.object(server.http.client, "HTTPConnection", make), \
                 patch.object(ready.http.client, "HTTPConnection", make), \
                 patch.object(doctor, "checked_file", return_value=b"fixture"), \
                 patch.object(doctor, "database_container", return_value={"Id": "f"*64, "NetworkSettings": {
                     "Networks": {"infrensic": {"IPAddress": "172.18.0.2"}}}}), \
                 patch.object(doctor, "identify_peer",
                              side_effect=None if owned else PermissionError("listener differs")) as identify:
                make.return_value.getresponse.return_value.status = 200
                make.return_value.getresponse.return_value.read.return_value = b""
                if owned:
                    probe()
                    make.return_value.request.assert_called_once()
                else:
                    with self.assertRaises(PermissionError):
                        probe()
                    make.return_value.request.assert_not_called()
                identify.assert_called_once()

    def test_readiness_check_writes_nothing_beside_the_installed_release(self):
        # Install verify refuses any member outside the manifest, so a bytecode cache
        # written by the unit's start check would break every later verify of the release.
        import shutil
        import subprocess
        with tempfile.TemporaryDirectory() as tmp:
            release = Path(tmp)
            for name in ("ready.py", "runtime.py", "doctor.py", "collector/check.py", "collector/files.py"):
                (release/name).parent.mkdir(exist_ok=True)
                shutil.copy(doctor.HERE/name, release/name)
            env = {k: v for k, v in os.environ.items() if k != "PYTHONDONTWRITEBYTECODE"}
            run = subprocess.run([sys.executable, "-I", release/"ready.py", "nothing"], env=env, capture_output=True)
            self.assertIn(b"KeyError", run.stderr)
            self.assertEqual(sorted(p.name for p in release.rglob("__pycache__")), [])

    def test_private_read_checks_parents_leaf_and_open_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"server").mkdir()
            path = root/"server/api-token"
            path.write_bytes(b"fixture")
            path.chmod(0o600)
            (root/"other").symlink_to(root/"server")
            (root/"server/link").symlink_to(path)
            uid = os.getuid()
            self.assertEqual(doctor.checked_file(root, "server/api-token", uid, 0o600), b"fixture")
            for name, owner, mode in [("other/api-token", uid, 0o600), ("server/link", uid, 0o600),
                                      ("server/api-token", uid + 1, 0o600), ("server/api-token", uid, 0o644)]:
                with self.subTest(name=name, owner=owner, mode=mode), self.assertRaises((OSError, ValueError)):
                    doctor.checked_file(root, name, owner, mode)
            # The opened file's owner is checked itself, not only the account doctor reads as.
            anchor = os.open(root, os.O_DIRECTORY)
            self.addCleanup(os.close, anchor)
            with self.assertRaisesRegex(ValueError, "owner"):
                doctor.read_at(anchor, "server/api-token", {uid + 1}, {0o600}, 1024)

    def test_postgres_does_not_export_password(self):
        with tempfile.TemporaryDirectory() as tmp:
            etc = Path(tmp)
            (etc/"credentials").mkdir()
            (etc/"credentials/postgres").write_bytes(b"fixture")
            with patch.object(doctor, "ETC", etc), patch.object(doctor, "output") as run, patch.object(doctor.runtime, "require"), \
                 patch.object(doctor, "database_container", create=True, return_value={"Id": "f"*64}):
                doctor.sql("SELECT 1")
            args = run.call_args.args
            self.assertNotIn("PGPASSWORD", " ".join(args))
            self.assertIn("f"*64, args)

    def test_only_the_reverse_established_socket_held_by_the_pid_counts(self):
        from unittest.mock import Mock
        sock = Mock()
        sock.getpeername.return_value = ("127.0.0.1", 7480)
        sock.getsockname.return_value = ("127.0.0.1", 12345)
        with tempfile.TemporaryDirectory() as tmp:
            proc = Path(tmp)
            (proc/"net").mkdir()
            (proc/"fd").mkdir()
            (proc/"net/tcp6").write_text("header\n")
            (proc/"net/tcp").write_text("header\n0: 0100007F:1D38 0100007F:3039 01 0 0 0 0 0 123\n")
            for inode, right in [(124, False), (123, True)]:
                (proc/"fd/7").symlink_to(f"socket:[{inode}]")
                self.assertEqual(doctor.owns_connection(proc, sock), right)
                (proc/"fd/7").unlink()
            (proc/"fd/7").symlink_to("socket:[123]")
            sock.getsockname.return_value = ("127.0.0.1", 12346)
            self.assertFalse(doctor.owns_connection(proc, sock))
