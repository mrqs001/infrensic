"""Release builds must reject source drift before running a compiler."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class ReleaseTests(unittest.TestCase):
    def test_refuses_modified_main_and_pinned_bpf_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"packaging").mkdir()
            (root/"third_party/obi").mkdir(parents=True)
            shutil.copy(Path(__file__).resolve().parents[1]/"release.sh", root/"packaging")
            for repo in [root/"third_party/obi", root]:
                subprocess.run(["git", "init", "-q", repo], check=True)
                if repo == root:
                    pin = subprocess.check_output(["git", "-C", root/"third_party/obi", "rev-parse", "HEAD"], text=True).strip()
                    (root/"third_party/PINS").write_text(f"obi example {pin}\n")
                    (root/".gitignore").write_text("third_party/obi/\n")
                (repo/"input").write_text("committed")
                subprocess.run(["git", "-C", repo, "add", "."], check=True)
                subprocess.run(["git", "-C", repo, "-c", "user.name=Test", "-c", "user.email=t@example.org",
                                "commit", "-qm", "source"], check=True)
            fake = root/"fake-bin"
            fake.mkdir()
            (root/".git/info/exclude").write_text("fake-bin/\n")
            (fake/"cargo").write_text("#!/bin/sh\necho 'compiler reached' >&2\nexit 85\n")
            (fake/"cargo").chmod(0o755)
            for path, why in [(root/"input", "release checkout"), (root/"third_party/obi/extra.h", "BPF checkout")]:
                with self.subTest(path=path):
                    path.write_text("changed")
                    result = subprocess.run([root/"packaging/release.sh"], cwd=root, text=True, capture_output=True,
                                            env=dict(os.environ, PATH=str(fake)+":"+os.environ["PATH"]))
                    self.assertIn(why, result.stderr)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertNotIn("compiler reached", result.stderr)
                    path.write_text("committed")
