"""Run the guide's own collector commands against a fake root. Nothing that was there before is lost."""
from pathlib import Path
import os
import re
import subprocess
import tempfile
import unittest

TREE = Path(__file__).resolve().parents[2]
GUIDE = (TREE/"docs/install.md").read_text()


def section(heading):
    return GUIDE.split("## " + heading, 1)[1].split("\n## ", 1)[0]


def block_after(text, marker):
    return re.search(r"```sh\n(.*?)```", text.split(marker, 1)[1], re.S)[1]


def inline(text, start):
    return next(code for code in re.findall(r"`([^`\n]+)`", text) if code.startswith(start))


EXPORTER = section("Add the exporter")
DROPIN = "/etc/systemd/system/otelcol-contrib.service.d"


class GuideTests(unittest.TestCase):
    def run_sh(self, script, root, **env):
        return subprocess.run(["sh", "-c", script], cwd=root, capture_output=True, text=True,
                              env=dict(os.environ, **{k: str(v) for k, v in env.items()}))

    def publish(self, root, saved):
        script = block_after(EXPORTER, "**Systemd.**")
        script = script.replace(DROPIN, str(root/"unit.d"))
        script = script.replace("/opt/infrensic/current/collector/systemd.conf", str(TREE/"packaging/collector/systemd.conf"))
        return self.run_sh(script, root, saved=saved)

    def test_publication_refuses_every_occupied_name_and_changes_nothing(self):
        for case in ("file", "link", "dangling", "linked-directory"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                saved = root/"saved"
                saved.mkdir()
                (root/"owner.conf").write_text("owner settings")
                if case == "linked-directory":
                    (root/"elsewhere").mkdir()
                    (root/"unit.d").symlink_to(root/"elsewhere")
                else:
                    (root/"unit.d").mkdir()
                    drop = root/"unit.d/infrensic.conf"
                    if case == "file":
                        drop.write_text("owner settings")
                    else:
                        drop.symlink_to(root/("owner.conf" if case == "link" else "missing"))
                before = sorted((str(p), p.is_symlink() and os.readlink(p)) for p in root.rglob("*"))
                run = self.publish(root, saved)
                self.assertNotEqual(run.returncode, 0, run.stdout)
                self.assertEqual(sorted((str(p), p.is_symlink() and os.readlink(p)) for p in root.rglob("*")), before)
                self.assertEqual((root/"owner.conf").read_text(), "owner settings")

    def test_publication_and_its_inverse_leave_the_host_as_found(self):
        undo = EXPORTER.split("**Undo the mirror.**", 1)[1]
        owned = inline(undo, '[ "$(readlink')
        for existing_dir in (False, True):
            with self.subTest(existing_dir=existing_dir), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                saved = root/"saved"
                saved.mkdir()
                if existing_dir:
                    (root/"unit.d").mkdir()
                    (root/"unit.d/app.conf").write_text("owner drop-in")
                run = self.publish(root, saved)
                self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
                drop = root/"unit.d/infrensic.conf"
                self.assertEqual(drop.read_bytes(), (TREE/"packaging/collector/systemd.conf").read_bytes())
                self.assertEqual((saved/"created-dir").exists(), not existing_dir)
                inverse = (f'dir={root/"unit.d"}; drop=$dir/infrensic.conf; '
                           f'if {owned}; then rm -- "$drop"; fi; '
                           f'if [ -e "$saved/created-dir" ]; then rmdir -- "$dir"; fi')
                self.assertEqual(self.run_sh(inverse, root, saved=saved).returncode, 0)
                self.assertEqual((root/"unit.d").exists(), existing_dir)
                if existing_dir:
                    self.assertEqual(os.listdir(root/"unit.d"), ["app.conf"])

    def test_inverse_keeps_a_drop_in_someone_else_put_at_the_name(self):
        undo = EXPORTER.split("**Undo the mirror.**", 1)[1]
        owned = inline(undo, '[ "$(readlink')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"unit.d").mkdir()
            drop = root/"unit.d/infrensic.conf"
            drop.write_text("replaced by the owner later")
            inverse = f'drop={drop}; if {owned}; then rm -- "$drop"; fi'
            self.assertEqual(self.run_sh(inverse, root, saved=root/"saved").returncode, 0)
            self.assertEqual(drop.read_text(), "replaced by the owner later")

    def test_saved_configuration_restores_its_bytes_and_mode(self):
        save = block_after(EXPORTER, "Before editing, save the exact current collector configuration")
        undo = EXPORTER.split("**Undo the mirror.**", 1)[1]
        restore = next(code for code in re.findall(r"`([^`\n]+)`", undo) if "cp -a --remove-destination" in code)
        for link in (False, True):
            with self.subTest(link=link), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                config = root/"collector.yaml"
                target = root/"owner yaml" if link else config
                if link:
                    config.symlink_to(target.name)
                target.write_text("receivers: {}\n")
                target.chmod(0o640)
                script = save.replace("/root/collector-before-mirror.", str(root) + "/before.")
                run = self.run_sh(script.rstrip() + ' && printf %s "$saved" >where', root, config=config)
                self.assertEqual(run.returncode, 0, run.stderr)
                saved = (root/"where").read_text()
                config.write_text("receivers: {}\nexporters: {mirror: {}}\n")
                config.chmod(0o644)
                self.assertEqual(self.run_sh(restore, root, config=config, saved=saved).returncode, 0)
                self.assertEqual(target.read_text(), "receivers: {}\n")
                self.assertEqual(target.stat().st_mode & 0o777, 0o640)
                if link:
                    self.assertEqual(os.readlink(config), target.name)
                    config.unlink()
                    other = root/"other"
                    other.write_text("someone else's configuration")
                    config.symlink_to(other)
                    self.assertNotEqual(self.run_sh(restore, root, config=config, saved=saved).returncode, 0)
                    self.assertEqual(other.read_text(), "someone else's configuration")

    def test_kubernetes_inverse_deletes_only_the_objects_it_created(self):
        undo = block_after(EXPORTER, "From the trusted machine set `saved`")
        self.assertIn('"preconditions":{"uid":"%s"}', undo)
        create = block_after(EXPORTER, "**Kubernetes.**")
        # A name already in use stops the procedure before any creation is recorded.
        self.assertLess(create.index("Mirror name already in use"), create.index("create secret"))
        for name in ("secret.uid", "ca.uid"):
            self.assertIn(name, create)
            self.assertIn(name, undo)

    def test_no_root_command_runs_a_relative_or_collector_supplied_program(self):
        # The collector, doctor and data-leaving parts of the guide.
        text = EXPORTER + section("Read doctor") + section("Observe a second host").split("The agent sends", 1)[1]
        for command in re.findall(r"sudo\s+([^\s`'\"]+)", text):
            with self.subTest(command=command):
                # A bare name is found on sudo's secure path; a relative path is not.
                self.assertTrue(command.startswith("/") or "/" not in command, command)
                self.assertNotIn("/proc/", command)
                self.assertNotIn(Path(command).name, ("python3", "nsenter"))
        self.assertNotIn("/proc/$pid/root", text)


if __name__ == "__main__":
    unittest.main()
