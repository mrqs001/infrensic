"""A backup is one sealed filesystem image, including link targets and file metadata."""
import os
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import snapshot


class BackupTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.source = self.root / "source"
        self.source.mkdir()
        (self.source / "row").write_bytes(b"first reply")
        (self.source / "row").chmod(0o640)
        os.link(self.source / "row", self.source / "part")
        (self.source / "pointer").symlink_to("row")
        self.dest = self.root / "backup"
        self.dest.mkdir()
        self.meta = {"release": "a" * 40, "published_k": 42}
        snapshot.save(self.dest, {"data": self.source}, self.meta)

    def test_round_trip(self):
        out = self.root / "stage"
        out.mkdir()
        manifest = snapshot.verify(self.dest, out)
        self.assertEqual(manifest["published_k"], 42)
        self.assertEqual((out / "data/row").read_bytes(), b"first reply")
        self.assertEqual((out / "data/row").stat().st_mode & 0o777, 0o640)
        self.assertEqual((out / "data/pointer").readlink(), Path("row"))
        self.assertTrue((out / "data/part").samefile(out / "data/row"))

    def test_missing_seal_changed_manifest_truncated_or_mixed_archive(self):
        for name in ("complete", "manifest.json", "files.tar"):
            with self.subTest(name=name):
                path = self.dest / name
                original = path.read_bytes()
                if name == "complete":
                    path.unlink()
                elif name == "manifest.json":
                    path.write_bytes(original.replace(b'42', b'43'))
                else:
                    path.write_bytes(original[:len(original)//2])
                with self.assertRaises((ValueError, OSError)):
                    snapshot.verify(self.dest)
                path.write_bytes(original)
        (self.source / "row").write_bytes(b"other saved")
        other = self.root / "second"
        other.mkdir()
        snapshot.save(other, {"data": self.source}, self.meta)
        (other / "files.tar").replace(self.dest / "files.tar")
        with self.assertRaisesRegex(ValueError, "checksum|match"):
            snapshot.verify(self.dest)

    def test_no_archive_path_can_escape_staging(self):
        for name, kind, target in [("../escape", tarfile.REGTYPE, ""),
                                   ("data/link", tarfile.LNKTYPE, "../elsewhere"),
                                   ("data/link/child", tarfile.REGTYPE, "")]:
            member = tarfile.TarInfo(name)
            member.type, member.linkname = kind, target
            with self.subTest(name=name), self.assertRaises(ValueError):
                snapshot.entry(member, {"data": {"type": "directory"}, "data/link": {"type": "symlink"}})
