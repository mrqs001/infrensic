"""The inventory cannot authorize work on another host's retained data."""
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import inventory
import lifecycle
import server as s


class IdentityTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        root = Path(work.name)
        for name, path in dict(ETC=root/"etc", INVENTORY=root/"etc/inventory.json",
                               DATA=root/"data", AGENT=root/"data/agent", OPT=root/"opt").items():
            self.enterContext(patch.object(s, name, path))
        s.ETC.mkdir(mode=0o700)
        (s.AGENT/"identity").mkdir(parents=True, mode=0o700)
        self.ident = "1"*32
        self.producer = "2"*32
        self.private(s.DATA/".infrensic-id", self.ident+"\n")
        self.private(s.AGENT/"identity/producer-id", self.producer)
        self.state = dict(complete=True, role="agent", build="a"*40, install_id=self.ident, producer=self.producer,
                          identity_version=1)
        self.enterContext(patch.object(inventory, "validate"))
        checked = s.checked
        self.enterContext(patch.object(s, "checked", side_effect=lambda path, mode=0o600, uid=0:
                                       checked(path, mode, os.getuid())))
        self.enterContext(patch.object(s, "check_units"))
        self.operation = self.enterContext(patch.object(lifecycle, "main"))

    def private(self, path, text):
        path.write_text(text)
        path.chmod(0o600)

    def test_purge_must_match_the_retained_data_and_enrolled_producer(self):
        for role, key in [("agent", "producer"), ("agent", "install_id"), ("server", "install_id")]:
            with self.subTest(role=role, key=key):
                self.private(s.INVENTORY, json.dumps(dict(self.state, role=role, **{key:"3"*32})))
                with self.assertRaisesRegex((ValueError, SystemExit), "identity|producer|installation ID"):
                    s.dispatch("uninstall")
                self.operation.assert_not_called()

    def test_missing_marker_or_inventory_refuses_before_operation(self):
        self.private(s.INVENTORY, json.dumps(self.state))
        (s.DATA/".infrensic-id").unlink()
        for missing in ("identity", "inventory"):
            with self.subTest(missing=missing), self.assertRaisesRegex((ValueError, SystemExit), missing):
                s.dispatch("backup")
            s.INVENTORY.unlink(missing_ok=True)
        self.operation.assert_not_called()

    def test_predecessor_server_without_marker_must_match_its_configuration(self):
        # A release from before the marker has only install.env to say which installation it is.
        (s.DATA/".infrensic-id").unlink()
        state = {k: v for k, v in self.state.items() if k != "identity_version"}
        self.private(s.INVENTORY, json.dumps(dict(state, role="server")))
        for ident, refused in (("3"*32, True), (self.ident, False)):
            self.private(s.ETC/"install.env", f"CLICKHOUSE_IMAGE=x\nINSTALL_ID={ident}\n")
            with self.subTest(ident=ident):
                if refused:
                    with self.assertRaisesRegex(SystemExit, "installation ID"):
                        s.dispatch("uninstall")
                    self.operation.assert_not_called()
                else:
                    s.dispatch("uninstall")
                    self.operation.assert_called_once_with("uninstall")

    def test_intact_pair_can_proceed(self):
        self.private(s.INVENTORY, json.dumps(self.state))
        s.dispatch("backup")
        self.operation.assert_called_once_with("backup")
