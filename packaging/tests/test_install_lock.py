"""Exercise the installer entry point with a real lock inode in a temporary /run."""
import os
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import lifecycle
import server


class LockTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.lock = root/"install.lock"
        paths = {"/etc/infrensic": root/"etc", "/var/lib/infrensic": root/"data",
                 "/opt/infrensic": root/"opt", "/etc/systemd/system": root/"system",
                 "/run/infrensic-install.lock": self.lock}
        self.enterContext(patch("pathlib.Path", side_effect=lambda *a: paths.get(str(Path(*a)), Path(*a))))
        self.enterContext(patch.object(server.subprocess, "run", return_value=server.subprocess.CompletedProcess(
            [], 4, "LoadState=not-found\nActiveState=inactive\nNeedDaemonReload=no\n", "")))
        self.refusal = self.enterContext(patch.object(lifecycle, "main", side_effect=ValueError("restore refused")))
        old_mask = os.umask(0o077)
        self.addCleanup(os.umask, old_mask)

    def invoke(self):
        with patch.object(sys, "argv", ["server.py", "restore"]):
            runpy.run_path(server.__file__, run_name="__main__")

    def test_refusal_removes_only_the_lock_created_by_this_operation(self):
        for present in (False, True):
            with self.subTest(present=present):
                if present:
                    self.lock.touch(mode=0o600)
                    inode = self.lock.stat().st_ino
                with self.assertRaisesRegex(SystemExit, "restore refused"):
                    self.invoke()
                self.assertEqual(self.lock.exists(), present)
                if present:
                    self.assertEqual(self.lock.stat().st_ino, inode)

    def test_checks_the_open_file_type_owner_and_permissions_before_dispatch(self):
        for kind in ("fifo", "mode", "owner"):
            with self.subTest(kind=kind):
                if kind == "fifo":
                    os.mkfifo(self.lock, 0o600)
                else:
                    self.lock.touch(mode=0o600)
                if kind == "mode":
                    self.lock.chmod(0o640)
                uid = os.geteuid() + 1 if kind == "owner" else os.geteuid()
                with patch.object(os, "geteuid", return_value=uid), self.assertRaisesRegex(SystemExit, "lock.*0600"):
                    self.invoke()
                self.refusal.assert_not_called()
                self.lock.unlink()
