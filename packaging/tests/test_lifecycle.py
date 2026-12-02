"""Destructive operations validate the installed names before looking up or removing objects."""
import sys
import tempfile
import unittest
from pathlib import Path
import unittest.mock
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import inventory
import server as s


class InventoryTests(unittest.TestCase):
    def setUp(self):
        self.state = dict(role="agent", build="a"*40, server="https://localhost:7443", producer="1"*32,
                          complete=True, units=["infrensic.slice", "infrensic-agent.service"],
                          owned_trees=list(map(str, (s.ETC, s.DATA, s.OPT))),
                          paths=[str(s.CLI), "/run/infrensic-install.lock"],
                          release_manifest=str(s.CURRENT / "SHA256SUMS"),
                          enabled_units=["multi-user.target.wants/infrensic-agent.service"])

    def test_agent_has_no_database_or_account(self):
        inventory.validate(self.state)
        for key, value in [("containers", ["postgres"]), ("account", "nobody"),
                           ("units", ["other.service"]), ("owned_trees", ["/var/lib"]),
                           ("paths", ["/usr/local/bin"]), ("build", "../../other")]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                inventory.validate(dict(self.state, **{key: value}))

    def test_changed_unit_or_cli_is_refused_before_removal(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            units, release = root/"system", root/"release"
            units.mkdir()
            (release/"units").mkdir(parents=True)
            name = self.state["units"][0]
            (units/name).write_text("another service")
            (release/"units"/name).write_text("ours")
            cli = root/"infr"
            with patch.object(s, "UNITS", units), patch.object(s, "CLI", cli):
                with self.assertRaisesRegex(ValueError, "changed"):
                    inventory.files(self.state, [release])
                self.assertEqual((units/name).read_text(), "another service")
                (units/name).unlink()
                cli.symlink_to(root/"other")
                with self.assertRaisesRegex(ValueError, "points elsewhere"):
                    inventory.files(self.state, [release])
                self.assertTrue(cli.is_symlink())


class RecoveryTests(unittest.TestCase):
    def test_historical_branch_markers_are_known(self):
        import lifecycle as life
        for ch in ("infrensic store schema 4 tenant marks", "infrensic store schema 4 receipt timestamp and tenant marks"):
            life.supported("infrensic receipt layout 2 with log time", ch)
        with self.assertRaisesRegex(ValueError, "unrecognised"):
            life.supported("infrensic receipt layout 2 with log time", ch+" extra")

    def test_failed_gateway_can_be_replaced_only_after_its_process_exits(self):
        import lifecycle as life
        for name, state, pid, clean in [(life.GATEWAY, "failed", "0", True),
                                       (life.GATEWAY, "active", "19", False),
                                       (life.DATABASES[0], "failed", "0", False)]:
            values = dict(ActiveState=state, MainPID=pid, Result="exit-code")
            with self.subTest(name=name, state=state), patch.object(s, "run"), \
                 patch.object(life, "unit", side_effect=lambda n, p: values[p]):
                if clean:
                    life.stop(name)
                else:
                    with self.assertRaisesRegex(ValueError, "did not stop"):
                        life.stop(name)

    def test_future_and_unrecognised_markers_on_either_store(self):
        import lifecycle as life
        pg, ch = "infrensic receipt layout 4", "infrensic store schema 6"
        life.supported(pg, ch)
        for observed in [(pg+"0", ch), (pg, ch+"0"), ("", ch), (pg, "unknown")]:
            with self.subTest(observed=observed), self.assertRaisesRegex(ValueError, "unrecognised"):
                life.supported(*observed)

    def test_writer_and_space_refusals(self):
        import lifecycle as life
        with patch.object(life.doctor, "sql", return_value="f"), self.assertRaisesRegex(ValueError, "previous gateway"):
            life.no_writer()
        with self.assertRaisesRegex(ValueError, "Too little space"):
            life.space(Path("/"), 2**70)

    def test_refuse_wrong_installation_before_switch(self):
        import lifecycle as life
        state = dict(role="agent", build="c"*40, producer="1"*32)
        meta = dict(role="agent", installation="2"*32)
        with self.assertRaisesRegex(ValueError, "another installation"):
            life.compatible(state, dict(state, producer=meta["installation"]), meta, False)
        life.compatible(state, dict(state, producer=meta["installation"]), meta, True)
        with self.assertRaisesRegex(ValueError, "different roles"):
            life.compatible(state, state, dict(meta, role="server"), True)


class ReadinessTests(unittest.TestCase):
    def test_ten_second_update_and_pid_change_refusal(self):
        import contextlib
        import io
        import lifecycle as life
        invocation = "a"*32
        output = io.StringIO()
        with patch.object(life, "unit", side_effect=["17", invocation, "17", invocation, "18"]), \
             patch.object(life.subprocess, "check_output", return_value="infr-server: storage upgrade: preparing tables\n") as journal, \
             patch.object(life.time, "monotonic", side_effect=[0, 0, 0, 10]), patch.object(life.time, "sleep"), \
             patch.object(s, "api") as api, contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(ValueError, "exited"):
                life.progress({}, Path("/absent"))
        self.assertIn("Gateway PID 17 is still preparing tables", output.getvalue())
        self.assertIn("_PID=17", journal.call_args.args[0])
        self.assertIn("_SYSTEMD_INVOCATION_ID="+invocation, journal.call_args.args[0])
        api.assert_not_called()
