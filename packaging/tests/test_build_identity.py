"""Both install roles take only a release that names one clean commit."""
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import server as s


class BuildIdentityTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.enterContext(patch.object(s, "STAGE", Path(tmp.name)))

    def test_dirty_or_short_build_is_refused(self):
        for build in ("a"*40 + "+", "a"*39, "A"*40, ""):
            (s.STAGE/"BUILD").write_text(build + "\n")
            with self.subTest(build=build), self.assertRaisesRegex(SystemExit, "clean"):
                s.release_build()

    def test_clean_commit_is_the_build(self):
        (s.STAGE/"BUILD").write_text("0123456789abcdef"*2 + "01234567\n")
        self.assertEqual(s.release_build(), "0123456789abcdef"*2 + "01234567")


if __name__ == "__main__":
    unittest.main()
