"""The guest scanner has a positive control for each additional exposure surface."""
import importlib
import os
from pathlib import Path
import tempfile
import unittest


class GateTests(unittest.TestCase):
    def test_scanner_catches_environment_and_temporary_mode_without_printing_values(self):
        gate = importlib.import_module("collector_gate")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            proc = root/"proc/244"
            proc.mkdir(parents=True)
            private = b"fixture-second-sender"
            needles = {private: "/root/held/sender"}
            (proc/"environ").write_bytes(b"NAME="+private+b"\0")
            (proc/"comm").write_text("psql\n")
            with self.assertRaisesRegex(ValueError, r"/root/held/sender is in the environment of PID 244 \(psql\)") as caught:
                gate.environments(root/"proc", needles)
            self.assertNotIn(private.decode(), str(caught.exception))
            path = root/"temporary"
            path.mkdir()
            # A copy split across two reads is still found.
            (path/"copy").write_bytes(b"x" * (65536 - 5) + private)
            for mode in (0o644, 0o600):
                (path/"copy").chmod(mode)
                if mode == 0o644:
                    with self.assertRaisesRegex(ValueError, "A copy of /root/held/sender .* mode 0644") as caught:
                        gate.temp_files(path, needles)
                    self.assertNotIn(private.decode(), str(caught.exception))
                else:
                    gate.temp_files(path, needles)

    def test_every_fixture_credential_is_named(self):
        gate = importlib.import_module("collector_gate")
        # The recovery fixture's second sender and both fault fixtures, beside the installed set.
        self.assertEqual(set(gate.FIXTURES), {"/root/held/sender", "/root/wrong.token", "/root/other-key.pem"})
        self.assertEqual(len(gate.CREDENTIALS), 8)

    def test_packaged_pod_fragment_merges_with_the_lab_deployment(self):
        gate = importlib.import_module("collector_gate")
        tree = Path(__file__).resolve().parents[2]
        gate.pod(tree/"lab/targets/app/manifests.yaml", tree/"packaging/collector/pod.yaml")
