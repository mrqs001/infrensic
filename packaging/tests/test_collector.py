"""A collector reading is bounded by the deployed process's own access."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import doctor


class CollectorTests(unittest.TestCase):
    def test_root_cannot_run_the_mounted_bearer_check(self):
        with patch.object(os, "geteuid", return_value=0), patch.object(doctor.mirror.ssl, "create_default_context"):
            self.assertEqual(doctor.mirror.probe("https://127.0.0.1:4318", "ca", "fixture"), 15)

    def test_mount_reader_checks_the_real_access_and_refuses_links(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"token").write_bytes(b"fixture")
            (root/"token").chmod(0o600)
            (root/"ca").write_bytes(b"public")
            (root/"ca").chmod(0o644)
            (root/"link").symlink_to("token")
            fd = os.open(root, os.O_DIRECTORY)
            self.addCleanup(os.close, fd)
            for filename, mode, ok in [("token", 0o600, True), ("link", 0o600, False),
                                       ("token", 0o644, False), ("token", 0, False)]:
                (root/"token").chmod(mode)
                with self.subTest(filename=filename, mode=mode):
                    result = subprocess.run([sys.executable, "-IB", doctor.HERE/"collector/files.py",
                                             "--collector", str(fd), "ca", filename],
                                            pass_fds=(fd,), capture_output=True)
                    self.assertEqual(result.returncode == 0, ok and os.getuid() != 0)
                    self.assertNotIn(b"fixture", result.stdout + result.stderr)
                    if result.returncode == 0:
                        self.assertEqual(len(result.stdout.split()), 2)

    def test_guide_uses_the_installed_doctor_for_a_minimal_container(self):
        guide = (doctor.HERE.parent/"docs/install.md").read_text()
        self.assertNotIn("sudo nsenter", guide)
