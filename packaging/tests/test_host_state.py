"""Measure the post-login host with canned systemd output and kernel BPF link information."""
import ctypes
import errno
import json
from pathlib import Path
import runpy
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch


class HostStateTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.rows = ["session-10.scope loaded active running Login"]
        def output(args, **kw):
            if args[:2] == ("docker", "inspect"):
                return json.dumps([dict(State={}, NetworkSettings={"Networks": {}}, Mounts=[])])
            if args[1] in ("list-units", "list-unit-files"):
                return "\n".join(self.rows)
            return ""
        self.enterContext(patch("subprocess.check_output", side_effect=output))
        con = self.enterContext(patch("http.client.HTTPConnection"))
        con.return_value.getresponse.return_value.status = 200
        fragment = root/"orchard-other.service"
        fragment.write_text("owner unit")
        group = root/"cgroup"
        group.write_text("0::/user.slice/user-0.slice/session-10.scope\n")
        paths = {"/etc/systemd/system/orchard-other.service": fragment, "/root/before-install.json": root/"saved",
                 "/proc/self/cgroup": group}
        self.enterContext(patch("pathlib.Path", side_effect=lambda *a: paths.get(str(Path(*a)), root/"absent")))
        self.enterContext(patch.object(sys, "argv", ["host_state.py", "save"]))
        lib = self.enterContext(patch.object(ctypes, "CDLL"))
        lib.return_value.syscall.side_effect = lambda *a: (ctypes.set_errno(errno.ENOENT), -1)[1]
        self.host = runpy.run_path(str(Path(__file__).with_name("host_state.py")))

    def test_only_the_sampling_login_is_excluded(self):
        self.rows.append("session-11.scope loaded active running Login")
        state = self.host["sample"]()
        for name in ("active", "units"):
            self.assertIn(self.rows[1], state[name])
            self.assertNotIn(self.rows[0], state[name])

    def test_same_type_and_program_cannot_hide_a_replacement_link(self):
        raw = lambda ident: struct.pack("<III", 7, ident, 19) + bytes(244)
        probe = self.host["probes"]
        ident = 21
        def objects(cmd, fd, describe):
            return [describe(raw(ident))] if cmd == 31 else []
        with patch.dict(probe.__globals__, bpf_objects=objects):
            original = probe()["links"]
            ident += 1
            self.assertNotEqual(probe()["links"], original)
