"""Freshness is measured on the server clock even when the observation cut is old."""
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import doctor


class HealthTests(unittest.TestCase):
    def test_an_old_arrival_and_an_old_cut_do_not_establish_delivery(self):
        now = 1000 * 10**9
        source = dict(part="orchard", source=dict(service="orchard", sender_id="id", source_id="src", signals=[]))
        def api(path):
            if path.endswith("/state"):
                data = dict(version=1, starter=None, landing="overview", tokens=1)
            elif path.startswith("/v1/now?"):
                data = dict(k=4, v=10**9, project=dict(version=1))
            else:
                data = dict(sources=[source])
            return 200, json.dumps(data)
        # An idle app and a stopped pipeline look alike from the server: an old arrival
        # establishes neither, so it is not known, never OK and never a claimed fault.
        for seconds, status in [(699, 5), (700, 0), (1001, 5)]:
            report = doctor.Report()
            with patch.object(doctor.time, "time_ns", return_value=now), patch.object(
                    doctor, "ch", return_value=str(seconds * 10**9)), patch.object(
                    doctor, "sql", side_effect=["1"*32+"|orchard||f", ""]):
                doctor.project_read(report, "orchard", api, True)
                self.assertEqual(report.status, status)

    def test_missing_producer_and_recordless_producer_are_unknown(self):
        for hosts in ([], [dict(producer="here", records=False)]):
            report = doctor.Report()
            doctor.observation(report, "here", lambda _: (200, json.dumps(dict(producers=hosts, at=3, k=7))))
            self.assertEqual(report.status, 5)

    def test_oom_before_successful_restart_is_history(self):
        for active, result, status in [("active", "success", 0), ("failed", "oom-kill", 1)]:
            report = doctor.Report()
            with patch.object(doctor, "output", return_value="previous OOM"), patch.object(
                    doctor, "unit_value", side_effect=lambda n,p: dict(Result=result, ActiveState=active, NRestarts="1")[p]):
                doctor.restarts(report)
            self.assertEqual(report.status, status)
            self.assertIn("memory limit", report.rows[0]["message"])
    def test_owner_configuration_of_an_installation_from_before_its_recorded_hash(self):
        # Releases before the receipt recorded the hash wrote this one configuration; an
        # upgrade from them runs this doctor over their inventory.
        login = "/home/install-owner/.config/infrensic"
        config = f'url = "http://127.0.0.1:7480"\ntoken_file = "{login}/console.token"\n'.encode()
        import hashlib
        self.assertEqual(doctor.owner_config_sha256(dict(owner_dir=login)), hashlib.sha256(config).hexdigest())
        self.assertEqual(doctor.owner_config_sha256(dict(owner_dir=login, owner_config_sha256="a"*64)), "a"*64)

    def test_an_old_ack_or_missing_stream_is_never_green(self):
        producer, epoch = "a"*32, "b"*32
        for rows, seconds, status in [(f"{epoch}|records|9\n{epoch}|samples|3", 990, 0),
                                      (f"{epoch}|records|9\n{epoch}|samples|3", 100, 1),
                                      (f"{epoch}|records|9", 990, 5)]:
            report = doctor.Report()
            with patch.object(doctor.time, "time_ns", return_value=1000 * 10**9), patch.object(
                    doctor, "sql", return_value=rows), patch.object(doctor, "ch", return_value=str(seconds * 10**9)):
                doctor.acknowledgements(report, producer)
            self.assertEqual(report.status, status)
