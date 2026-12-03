"""The owner's config directory may be group-writable only through the owner's own private group."""
import grp
import os
import pwd
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import owner  # noqa: E402

ME = pwd.struct_passwd(("me", "x", 1000, 1000, "", "/home/me", "/bin/bash"))
OTHER = pwd.struct_passwd(("other", "x", 1001, 1000, "", "/home/other", "/bin/bash"))


class Info:
    st_gid = 1000


def write(group, users=(ME,)):
    with patch.object(os, "getuid", return_value=1000), patch.object(grp, "getgrgid", return_value=group), \
         patch.object(pwd, "getpwuid", return_value=ME), patch.object(pwd, "getpwall", return_value=list(users)):
        return owner.private_group_write(Info())


class PrivateGroup(unittest.TestCase):
    def test_the_owners_own_group_may_write(self):
        self.assertEqual(write(grp.struct_group(("me", "x", 1000, []))), 0o020)

    def test_a_shared_group_may_not(self):
        self.assertEqual(write(grp.struct_group(("me", "x", 1000, ["other"]))), 0)
        self.assertEqual(write(grp.struct_group(("me", "x", 1000, []))), 0o020)
        self.assertEqual(write(grp.struct_group(("me", "x", 1000, [])), users=(ME, OTHER)), 0)
        self.assertEqual(write(grp.struct_group(("staff", "x", 1000, []))), 0)


if __name__ == "__main__":
    unittest.main()
