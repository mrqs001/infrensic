"""A kill after moving the original configuration aside can leave only the data at its usual path."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import lifecycle
import server


class DispatchBoundary(unittest.TestCase):
    def test_matching_restore_reaches_recovery_between_config_renames(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            etc, data, opt = (root/name for name in ("etc", "data", "opt"))
            opt.mkdir()
            data.mkdir()
            op = opt/"operation.json"
            dest = root/"backup"
            saved = dict(command="restore", restore_format=2, phase="trees", dest=str(dest),
                         seal="a"*64, original={}, candidate={})
            op.write_text(json.dumps(saved))
            with patch.object(server, "ETC", etc), patch.object(server, "DATA", data), patch.object(server, "OPT", opt), \
                 patch.object(server, "INVENTORY", etc/"inventory.json"), patch.object(lifecycle, "OP", op), \
                 patch.object(server, "checked", side_effect=lambda path:path.read_bytes()), \
                 patch.object(sys, "argv", ["restore", str(dest), "--expect-sha256", saved["seal"]]), \
                 patch.object(lifecycle, "main") as recovery:
                server.dispatch("restore")
                recovery.assert_called_once_with("restore")
                # Before its switch, after its commit, and for any other command, the steady checks still decide.
                for phase, role in (("stage", "restore"), ("committed", "restore"), ("trees", "backup")):
                    recovery.reset_mock()
                    op.write_text(json.dumps(dict(saved, phase=phase)))
                    with self.subTest(phase=phase, role=role), self.assertRaisesRegex(SystemExit, "Missing install inventory"):
                        server.dispatch(role)
                    recovery.assert_not_called()


if __name__ == "__main__":
    unittest.main()
