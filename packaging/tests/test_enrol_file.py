"""Only a successful enrolment can consume the supplied private ticket."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import agent
import server as s


class EnrolFileTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        for name in ("ETC", "DATA", "AGENT", "OPT", "STAGE", "UNITS", "CURRENT", "BIN"):
            path = root/name
            path.mkdir()
            stack.enter_context(patch.object(s, name, path))
        self.state = dict(role="agent", build="a"*40, server="https://localhost:7443", complete=True,
                          producer="1"*32, units=["infrensic.slice", "infrensic-agent.service"])
        stack.enter_context(patch.object(s, "INVENTORY", s.ETC/"inventory.json"))
        (s.STAGE/"BUILD").write_text(self.state["build"])
        (s.CURRENT/"units").mkdir()
        for name in self.state["units"]:
            (s.CURRENT/"units"/name).write_text("installed")
        (s.AGENT/"identity").mkdir()
        self.cert = s.AGENT/"identity/certificate.json"
        self.cert.write_bytes(b"first certificate")
        (self.cert.parent/"producer-id").write_text(self.state["producer"])
        self.ticket = root/"owner-file"
        self.ticket.write_bytes(b"infr1-"+b"a"*64+b"-"+b"b"*64+b"\n")
        self.ticket.chmod(0o600)
        self.save()
        stack.enter_context(patch.object(s, "checked", side_effect=lambda path, *a, **kw: path.read_bytes()))
        stack.enter_context(patch.object(s, "write", side_effect=lambda path, data, *a, **kw:
                                         path.write_bytes(data.encode() if isinstance(data, str) else data)))
        for fn in ("directory", "enable", "release"):
            stack.enter_context(patch.object(s, fn))
        stack.enter_context(patch.object(agent, "ticket_path"))
        stack.enter_context(patch.object(Path, "is_dir", return_value=True))
        stack.enter_context(patch.object(agent.platform, "freedesktop_os_release", return_value=dict(ID="ubuntu", VERSION_ID="24.04")))
        stack.enter_context(patch.object(sys, "argv", ["agent", "--server", self.state["server"], "--join-file", str(self.ticket)]))
        self.run = stack.enter_context(patch.object(s, "run"))
        # Exercise root's ownership policy on fixtures owned by the test user.
        self.uid = stack.enter_context(patch.object(agent.os, "geteuid", return_value=os.getuid()))

    def save(self):
        s.INVENTORY.write_text(json.dumps(self.state))

    def test_bad_file_and_renewed_certificate_do_not_count_as_enrolment(self):
        self.ticket.write_bytes(b"another root-private file")
        def refused(*args, **kwargs):
            raise subprocess.CalledProcessError(1, args)
        self.run.side_effect = refused
        for cert in (b"original", b"renewed elsewhere"):
            self.cert.write_bytes(cert)
            with self.assertRaises((ValueError, SystemExit, subprocess.CalledProcessError)):
                agent.install()
            self.assertTrue(self.ticket.exists())
            self.assertNotIn("enrolling", json.loads(s.INVENTORY.read_bytes()))
        self.run.assert_not_called()

    def test_success_only_removes_the_verified_inode(self):
        contents = self.ticket.read_bytes()
        def replace(*args, **kwargs):
            if "enrol" in args:
                staged = args[args.index("--token-file")+1]
                self.assertEqual(staged.read_bytes(), contents)
                self.assertNotEqual(staged, self.ticket)
                neighbor = self.ticket.with_suffix(".new")
                neighbor.write_bytes(contents)
                neighbor.replace(self.ticket)
        self.run.side_effect = replace
        with self.assertRaisesRegex((ValueError, SystemExit), "replaced|changed"):
            agent.install()
        self.assertEqual(self.ticket.read_bytes(), contents)

    def test_retry_after_an_interrupted_success_consumes_without_enrolling_again(self):
        unlink = Path.unlink
        def interrupted(path, *args, **kwargs):
            if path == self.ticket:
                raise OSError("interrupted before the ticket was removed")
            return unlink(path, *args, **kwargs)
        with patch.object(Path, "unlink", interrupted), self.assertRaisesRegex(OSError, "interrupted"):
            agent.install()
        self.assertEqual(sum("enrol" in c.args for c in self.run.call_args_list), 1)
        # The gateway refuses a spent ticket. A second enrol would fail and keep the file forever.
        self.run.reset_mock()
        self.run.side_effect = lambda *args, **kwargs: self.fail("enrolled again") if "enrol" in args else None
        agent.install()
        self.assertFalse(self.ticket.exists())
        self.assertNotIn("enrolled_ticket", json.loads(s.INVENTORY.read_bytes()))

    def test_a_new_ticket_after_an_interrupted_success_is_enrolled(self):
        state = dict(self.state, enrolled_ticket="0"*64)
        s.INVENTORY.write_text(json.dumps(state))
        agent.install()
        self.assertEqual(sum("enrol" in c.args for c in self.run.call_args_list), 1)
        self.assertFalse(self.ticket.exists())

    def test_same_valid_file_is_consumed_on_success(self):
        agent.install()
        self.assertFalse(self.ticket.exists())
