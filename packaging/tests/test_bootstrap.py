"""Run the guide's initial commands in an ordinary shell beside a disposable archive."""
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest


class BootstrapTests(unittest.TestCase):
    def test_only_authenticated_copy_can_reach_install(self):
        guide = (Path(__file__).resolve().parents[2]/"docs/install.md").read_text()
        commands = guide.split("```sh\n", 1)[1].split("```", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root/"infrensic-linux-x86_64.tar.gz"
            with tarfile.open(archive, "w:gz") as tar:
                script = b'#!/bin/sh\npwd -P >>"$CALLS"\n'
                member = tarfile.TarInfo("infrensic/install")
                member.size, member.mode = len(script), 0o755
                tar.addfile(member, io.BytesIO(script))
            (root/"infr").write_text("#!/bin/sh\nexit 0\n")
            (root/"sudo").write_text('#!/bin/sh\nexec "$@"\n')
            for name in ("infr", "sudo"):
                (root/name).chmod(0o755)
            for good in (False, True):
                digest = hashlib.sha256(archive.read_bytes()).hexdigest() if good else "0"*64
                (root/(archive.name+".sha256")).write_text(f"{digest}  {archive.name}\n")
                # Substitute only the authenticated publisher value and the scratch parent.
                cmd = commands.replace("PUBLISHER_SHA256", digest).replace("/var/tmp/", tmp+"/")
                calls = root/"calls"
                result = subprocess.run(["sh", "-c", cmd], cwd=root, capture_output=True,
                                        env=dict(os.environ, PATH=tmp+":"+os.environ["PATH"], CALLS=str(calls)))
                if good:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertTrue(calls.exists())
                    self.assertNotIn(str(root/"infrensic"), calls.read_text().splitlines())
                else:
                    self.assertFalse(calls.exists(), "A checksum mismatch still executed the extracted installer")
                    self.assertNotEqual(result.returncode, 0)
