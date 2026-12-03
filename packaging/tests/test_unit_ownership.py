"""Refuse foreign systemd resources before any install or lifecycle operation."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import inventory
import lifecycle
import server as s


class UnitOwnershipTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for key in ("OPT", "UNITS", "ETC", "CLI", "CURRENT", "STAGE"):
            self.enterContext(patch.object(s, key, root/key))
        s.UNITS.mkdir()
        (s.STAGE/"units").mkdir(parents=True)
        self.names = ["infrensic.slice", "infrensic-agent.service"]
        for name in self.names:
            (s.STAGE/"units"/name).write_text("our fragment")
        self.state = dict(role="agent", build="a"*40, complete=True, units=self.names,
                          enabled_units=["multi-user.target.wants/infrensic-agent.service"])
        self.enterContext(patch.object(s, "installed_state", return_value=self.state))
        self.op = self.enterContext(patch.object(lifecycle, "main"))
        self.props = dict(LoadState="not-found", ActiveState="inactive", FragmentPath="", DropInPaths="", NeedDaemonReload="no")
        self.enterContext(patch.object(subprocess, "run", side_effect=self.show))
        self.slice = root/"cgroup/infrensic.slice"
        self.enterContext(patch.object(s, "SLICE_GROUP", self.slice, create=True))
        self.enterContext(patch.object(inventory, "docker_objects", return_value=[]))

    def show(self, argv, **kw):
        props = self.props if argv[-1] == self.names[0] else dict(self.props, FragmentPath="", DropInPaths="")
        return subprocess.CompletedProcess(argv, 0, "\n".join(f"{k}={v}" for k,v in props.items()), "")

    def test_retained_install_rejects_vendor_slice_or_dropin(self):
        for key in ("FragmentPath", "DropInPaths"):
            self.props[key] = "/usr/lib/systemd/system/foreign"
            with self.subTest(key=key), self.assertRaisesRegex((ValueError, SystemExit), "foreign"):
                s.dispatch("uninstall")
            self.op.assert_not_called()
            self.props[key] = ""

    def test_populated_implicit_slice_cannot_be_claimed(self):
        self.slice.mkdir(parents=True)
        (self.slice/"cgroup.events").write_text("populated 1\n")
        with self.assertRaisesRegex((ValueError, SystemExit), "populated|occup"):
            s.dispatch("uninstall")
        self.op.assert_not_called()

    def test_backup_cannot_stop_a_service_with_a_missing_fragment(self):
        dest = s.OPT/"releases"/self.state["build"]
        (dest/"units").mkdir(parents=True)
        s.CURRENT.symlink_to(dest)
        for name in self.names:
            (dest/"units"/name).write_text("ours")
        with self.assertRaisesRegex((ValueError, SystemExit), "missing"):
            s.dispatch("backup")
        self.op.assert_not_called()

    def test_recovery_accepts_only_the_loaded_maintenance_files(self):
        import json
        root = s.OPT.parent
        name = lifecycle.GATEWAY + ".service"
        release = s.OPT/"releases"/self.state["build"]
        (release/"units").mkdir(parents=True)
        s.CURRENT.symlink_to(release)
        self.state["units"] = [name]
        (release/"units"/name).write_text("our gateway")
        (s.UNITS/name).write_text("our gateway")
        self.names = [name]
        self.props.update(LoadState="loaded", FragmentPath=str(s.UNITS/name))
        self.enterContext(patch.object(lifecycle, "OP", s.OPT/"operation.json"))
        self.enterContext(patch.object(s, "RUN", root/"run"))
        read = s.checked
        self.enterContext(patch.object(s, "checked", side_effect=lambda path, mode=0o600: read(path, mode, s.os.getuid())))
        write = s.write
        self.enterContext(patch.object(s, "write", side_effect=lambda path, data, mode=0o600, **kw:
                                     write(path, data, mode, uid=s.os.getuid(), **kw)))
        self.enterContext(patch.object(s, "directory", side_effect=lambda path, mode: path.mkdir(mode=mode)))
        paths = [s.UNITS/(name+".d/90-infrensic-maintenance.conf")]
        self.props["DropInPaths"] = " ".join(map(str, paths))
        with patch.object(lifecycle, "unit", return_value=self.props["DropInPaths"]), patch.object(s, "run"):
            lifecycle.inhibit(self.state, [lifecycle.GATEWAY], True)
        for command in ("restore", "upgrade", "backup"):
            s.write(lifecycle.OP, json.dumps(dict(command=command)), replace=True)
            with self.subTest(command=command):
                s.dispatch(command)
                self.op.assert_called_with(command)
        self.op.reset_mock()
        with self.assertRaisesRegex(SystemExit, "drop-in"):
            s.dispatch("uninstall")
        for path in paths:
            original = path.read_bytes()
            path.write_bytes(original + b"# changed")
            with self.subTest(changed=path), self.assertRaisesRegex(SystemExit, "drop-in"):
                s.dispatch("backup")
            path.write_bytes(original)
        self.props["DropInPaths"] += " " + str(s.UNITS/(name+".d/owner.conf"))
        with self.assertRaisesRegex(SystemExit, "drop-in"):
            s.dispatch("backup")
        self.op.assert_not_called()

    def test_database_units_record_and_stop_only_the_created_id(self):
        for service in s.SERVICES[:2]:
            path = Path(__file__).resolve().parents[1]/"units"/(service+".service")
            lines = path.read_text().splitlines()
            start = next(l for l in lines if l.startswith("ExecStart="))
            stop = next(l for l in lines if l.startswith("ExecStop="))
            self.assertIn("start-container", start)
            self.assertIn("stop-container", stop)

    def test_an_initialised_postgres_is_started_without_its_first_password(self):
        unit = (Path(__file__).resolve().parents[1]/"units/infrensic-postgres.service").read_text()
        args = unit.split("start-container infrensic-postgres", 1)[1].split("ExecStartPost", 1)[0].replace("\\\n", " ").split()
        self.assertIn("POSTGRES_PASSWORD_FILE=/run/secrets/bootstrap", args)
        # An empty directory needs the password; ClickHouse's arguments are never touched.
        self.assertEqual(s.without_bootstrap("infrensic-postgres", args, False), args)
        self.assertEqual(s.without_bootstrap("infrensic-clickhouse", args, True), args)
        kept = s.without_bootstrap("infrensic-postgres", args, True)
        self.assertFalse([a for a in kept if "bootstrap" in a])
        self.assertEqual(len(args) - len(kept), 4)
        self.assertEqual(kept.count("--env"), 1)
        self.assertIn("POSTGRES_DB=infrensic", kept)
        self.assertEqual(kept[-4:], args[-4:])

    def test_stop_inspects_and_addresses_same_id_after_name_reuse(self):
        cid = "d"*64
        unit = "infrensic-postgres"
        self.state.update(containers=[unit], install_id="1"*32)
        s.ETC.mkdir()
        record = s.ETC/(unit+".cid")
        self.enterContext(patch.object(s, "checked", side_effect=lambda path: path.read_bytes()))
        self.enterContext(patch.object(s.runtime, "require"))
        for engine in ("docker", "podman"):
            self.state["runtime"] = engine
            for label in ("other", self.state["install_id"]):
                record.write_text(cid)
                obj = {"Config": {"Labels": {s.LABEL: label}}}
                with patch.object(s.runtime, "inspect", return_value=obj) as inspect, patch.object(s.runtime, "stop") as stop:
                    if label == "other":
                        with self.assertRaisesRegex(SystemExit, "label"):
                            s.database_container("stop-container", unit, [])
                        stop.assert_not_called()
                        self.assertTrue(record.exists())
                    else:
                        s.database_container("stop-container", unit, [])
                        stop.assert_called_once_with(self.state, cid)
                        self.assertFalse(record.exists())
                    self.assertEqual(inspect.call_args.args[1:], ("container", cid))
