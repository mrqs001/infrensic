"""Diagnoses are tied to the observation that can actually distinguish them."""
import errno
import json
import sys
import unittest
from pathlib import Path
from unittest.mock import patch
import http.server
import threading

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import doctor


class DiagnosisTests(unittest.TestCase):
    def test_collector_outcomes_are_distinct_and_actionable(self):
        for result, words in [(0, "accepted"), (11, "trust"), (12, "certificate name"),
                              (13, "wrong or revoked"), (14, "cannot reach"), (15, "permission")]:
            with self.subTest(result=result):
                report = doctor.Report()
                doctor.collector_result(report, result)
                self.assertIn(words, report.rows[0]["message"])
                self.assertEqual(report.status, 0 if not result else 5 if result == 15 else 1)

    def test_collector_without_a_route_reports_reachability(self):
        error = OSError(errno.ENETUNREACH, "no route")
        with patch.object(doctor.mirror.ssl, "create_default_context"), patch.object(
                doctor.mirror.http.client.HTTPSConnection, "request", side_effect=error):
            self.assertEqual(doctor.mirror.probe("https://127.0.0.1:4318", "ca"), 14)

    def test_disk_boundary(self):
        for used, free, status in [(79, 200, 0), (80, 200, 1), (102, 200, 1), (12, 0, 1)]:
            report = doctor.Report()
            doctor.disk_result(report, used, free, 100)
            self.assertEqual(report.status, status)
            self.assertEqual(len(report.rows), 1)

    def test_oom_is_distinct_from_an_ordinary_restart(self):
        for count, killed, status in [(0, 0, 0), (3, 0, 0), (1, 1, 0)]:
            report = doctor.Report()
            doctor.restart_result(report, count, killed)
            self.assertEqual(report.status, status)
            self.assertEqual("memory limit" in report.rows[0]["message"], bool(killed))

    def test_stopped_database_skips_its_dependent_reads(self):
        report = doctor.Report()
        with patch.object(doctor, "unit_state", return_value="inactive"), patch.object(doctor, "tcp") as tcp:
            self.assertFalse(doctor.store_running(report, "postgres", "PostgreSQL", 15432))
            tcp.assert_not_called()
        self.assertEqual(report.status, 1)
        self.assertEqual(len(report.rows), 1)
        self.assertIn("PostgreSQL is stopped", report.rows[0]["message"])

    def test_api_read_uses_the_named_loopback_port(self):
        class Page(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"page")

            def log_message(self, *args):
                pass

        with http.server.HTTPServer(("127.0.0.1", 0), Page) as local:
            worker = threading.Thread(target=local.handle_request, daemon=True)
            worker.start()
            self.assertEqual(doctor.http_read(local.server_port, "GET", "/"), (200, b"page"))
            worker.join(2)

    def test_missing_signals_and_known_broken_delivery(self):
        ident = "1" * 32
        def api(path):
            if path.endswith("/state"):
                value = dict(tokens=1, version=1, landing="overview", starter=None)
            elif path.startswith("/v1/now?"):
                value = dict(project=dict(version=1), k=7, v=10**14)
            else:
                value = dict(sources=[])
            return 200, json.dumps(value).encode()

        for delivery, expected in [(True, 3), (False, 0)]:
            report = doctor.Report()
            with patch.object(doctor, "ch", return_value="0"), patch.object(
                    doctor, "sql", side_effect=[f"{ident}|orchard||f", ""]):
                doctor.project_read(report, "orchard", api, delivery)
            problems = [r for r in report.rows if r["status"]]
            self.assertEqual(len(problems), expected)
            self.assertIn("does not own", report.rows[0]["message"])

    def test_credential_in_an_app_supplied_name_is_redacted(self):
        report = doctor.Report()
        secret = "deadbeef" * 8
        report.say("Source " + secret + "\n")
        self.assertNotIn(secret, report.rows[0]["message"])


if __name__ == "__main__":
    unittest.main()
