"""Both engines must identify the same pinned, locally owned database resources."""
import json
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))


class RuntimeTests(unittest.TestCase):
    def test_choice_is_local_and_sticky(self):
        import runtime
        for loaded, engine, rootful, chosen in (
                (True, True, True, "docker"), (False, False, True, "podman"),
                (True, False, True, "podman"), (False, False, False, None)):
            calls = []
            def run(args, **kw):
                calls.append(args)
                if args[0] == "systemctl":
                    value = "loaded" if loaded else "not-found"
                elif args[0] == "/usr/bin/docker":
                    value = "Engine" if engine else "Podman Engine"
                else:
                    value = "false" if rootful else "true"
                return subprocess.CompletedProcess(args, 0, value, "")
            with self.subTest(chosen=chosen), patch.object(runtime, "docker_cli", return_value=True), \
                 patch.object(subprocess, "run", side_effect=run), patch.object(runtime.os, "geteuid", return_value=0):
                if chosen:
                    self.assertEqual(runtime.choose(), chosen)
                else:
                    with self.assertRaisesRegex(ValueError, "Docker Engine.*rootful Podman"):
                        runtime.choose()
                if not loaded:
                    self.assertNotIn("/usr/bin/docker", [c[0] for c in calls])
                if not engine:
                    with self.assertRaisesRegex(ValueError, "recorded docker"):
                        runtime.choose({})
        self.assertEqual(runtime.recorded({}), "docker")
        with self.assertRaises(ValueError):
            runtime.recorded({"runtime": "containerd"})

    def test_inventory_accepts_only_the_recorded_label_pin_and_mount_on_both_engines(self):
        import inventory
        import runtime
        import server as s
        pin = "postgres@sha256:" + "a"*64
        cid, nid, iid = "1"*64, "2"*64, "3"*64
        for engine in ("docker", "podman"):
            state = dict(runtime=engine, network="infrensic", install_id="f"*32,
                         images={"postgres": pin}, containers=["infrensic-postgres"])
            labels = {s.LABEL: state["install_id"]}
            net = (dict(Id=nid, Labels=labels, Containers={}) if engine == "docker" else
                   dict(id=nid, labels=labels))
            ctr = dict(Id=cid, Image=iid, Config=dict(Labels=labels, Image=pin),
                       Mounts=[dict(Type="bind", Source=str(s.DATA/"postgres"))])
            objects = {"network": net, "container": ctr, "image": dict(Id=iid)}
            def run(args, **kw):
                self.assertEqual(list(args[:len(runtime.prefix(engine))]), runtime.prefix(engine))
                obj = objects[args[-3]] if "inspect" in args else None
                return subprocess.CompletedProcess(args, 0, json.dumps([obj]), "")
            with self.subTest(engine=engine), patch.object(runtime, "require"), \
                 patch.object(subprocess, "run", side_effect=run), \
                 patch.object(subprocess, "check_output", return_value="infrensic-postgres\n") as members:
                self.assertEqual(inventory.docker_objects(state), [("network", nid), ("container", cid)])
                if engine == "podman":
                    self.assertIn("network="+nid, members.call_args.args[0])
                    members.return_value = "orchard-other\n"
                else:
                    net["Containers"][cid] = {"Name": "orchard-other"}
                with self.assertRaisesRegex(ValueError, "attached"):
                    inventory.docker_objects(state)
                members.return_value = ""
                net["Containers"] = {}
                ctr["Config"]["Labels"] = {}
                with self.assertRaisesRegex(ValueError, "another installation"):
                    inventory.docker_objects(state)
                ctr["Config"]["Labels"] = labels
                ctr["Mounts"] = []
                with self.assertRaisesRegex(ValueError, "data directory"):
                    inventory.docker_objects(state)

    def test_authenticated_probe_uses_the_container_pid_image_and_netavark_address(self):
        import doctor
        import ready
        import runtime
        cid, iid = "1"*64, "2"*64
        pin = "postgres@sha256:" + "3"*64
        for engine in ("docker", "podman"):
            state = dict(runtime=engine, install_id="f"*32, images={"postgres": pin})
            obj = dict(Id=cid, Image=iid, Config=dict(Labels={"org.infrensic.install": state["install_id"]}, Image=pin),
                       State=dict(Pid=232, Running=True), HostConfig=dict(CgroupParent="infrensic.slice"),
                       NetworkSettings=dict(Networks=dict(infrensic=dict(IPAddress="10.89.0.4"))))
            def run(args, **kw):
                self.assertEqual(list(args[:len(runtime.prefix(engine))]), runtime.prefix(engine))
                data = [dict(Id=iid) if "image" in args else obj]
                return subprocess.CompletedProcess(args, 0, json.dumps(data), "")
            with self.subTest(engine=engine), patch.object(runtime, "require"), \
                 patch.object(doctor, "checked_file", return_value=json.dumps(state).encode()), \
                 patch.object(doctor, "unit_value", return_value="21"), patch.object(Path, "samefile", return_value=True) as exe, \
                 patch.object(subprocess, "run", side_effect=run), patch.object(doctor, "output", return_value="1") as sql:
                db = doctor.database_container("postgres")
                exe.assert_called_with("/usr/bin/"+engine)
                self.assertEqual(doctor.sql("SELECT 1"), "1")
                self.assertEqual(list(sql.call_args.args[:len(runtime.prefix(engine))]), runtime.prefix(engine))
                self.assertTrue(ready.postgres())
                scoped = "/infrensic.slice/"+runtime.scope(state, cid)
                with patch.object(Path, "read_text", return_value="0::"+scoped+"\n"):
                    self.assertEqual(doctor.database_group(db), Path("/sys/fs/cgroup"+scoped))
                with patch.object(Path, "read_text", return_value="0::/user.slice/foreign.scope\n"), \
                     self.assertRaises(PermissionError):
                    doctor.database_group(db)
                with patch.object(doctor.http.client, "HTTPConnection") as conn, patch.object(doctor, "identify_peer") as peer:
                    doctor.http_read(19124, "POST", "/", {"X-ClickHouse-Key": "fixture"}, database=db)
                    conn.assert_called_once_with("10.89.0.4", 19124, timeout=12)
                    peer.assert_called_once_with(conn.return_value.sock, db)

    def test_start_keeps_cid_private_and_stop_recovers_only_an_absent_container(self):
        import inventory
        import runtime
        import server as s
        import tempfile
        for engine in ("docker", "podman"):
            for name in s.SERVICES[:2]:
                with self.subTest(engine=engine, name=name), tempfile.TemporaryDirectory() as tmp:
                    state = dict(runtime=engine, containers=list(s.SERVICES[:2]), install_id="f"*32)
                    cid = Path(tmp)/(name+".cid")
                    unit = runtime.unit_file(s.STAGE, state, name+".service").read_text()
                    args = unit.split("start-container "+name, 1)[1].split("ExecStartPost=", 1)[0].replace("\\\n", "").split()
                    self.assertEqual("Requires=docker.service" in unit, engine == "docker")
                    self.assertNotIn("podman.service", unit)
                    self.assertNotIn("podman.socket", unit)
                    with patch.object(s, "ETC", Path(tmp)), patch.object(s, "installed_state", return_value=state), \
                         patch.object(runtime, "require"), patch.object(inventory, "docker_objects", return_value=[("network", "abc")]), \
                         patch.object(s.os, "execv") as start, patch.object(s, "checked", side_effect=lambda p:p.read_bytes()):
                        s.database_container("start-container", name, args)
                        scope_args = ["--annotation=run.oci.systemd.subgroup="] if engine == "podman" else []
                        start.assert_called_once_with("/usr/bin/"+engine, [*runtime.prefix(engine),
                            "run", "--rm", "--cidfile", str(cid), "--name", name, "--network", "abc",
                            "--label", s.LABEL+"="+state["install_id"], "--cgroup-parent", "infrensic.slice", *scope_args, *args])
                        if engine == "docker":
                            self.assertFalse(cid.exists())
                            continue
                        self.assertEqual(cid.stat().st_mode & 0o777, 0o600)
                        for present in (True, False):
                            if not present:
                                cid.unlink()
                            with patch.object(runtime, "inspect", return_value={"Id":"foreign"}), self.assertRaisesRegex(SystemExit, "ID"):
                                s.database_container("stop-container", name, [])
                        with patch.object(runtime, "inspect", return_value=None):
                            s.database_container("stop-container", name, [])
                            cid.touch(mode=0o600)
                            s.database_container("start-container", name, args)

    def test_stop_waits_for_podman_auto_removal_before_systemd_can_kill_the_client(self):
        import runtime
        cid = "b"*64
        for engine in ("docker", "podman"):
            results = []
            def run(args, **kw):
                results.append(args)
                return subprocess.CompletedProcess(args, int("exists" in args and len(results) == 3))
            with self.subTest(engine=engine), patch.object(runtime, "require"), \
                 patch.object(subprocess, "run", side_effect=run), patch("time.sleep"):
                runtime.stop({"runtime": engine}, cid)
                stop = [*runtime.prefix(engine), "stop", "--time", "60"]
                if engine == "podman":
                    exists = [*runtime.prefix(engine), "container", "exists", cid]
                    self.assertEqual(results, [stop+["--ignore", cid], exists, exists])
                else:
                    self.assertEqual(results, [stop+[cid]])

    def test_psql_role_setup_and_cold_copy_lock_address_the_verified_id(self):
        import doctor
        import lifecycle
        import runtime
        import server as s
        cid = "b"*64
        for engine in ("docker", "podman"):
            state = {"runtime": engine}
            with self.subTest(engine=engine), patch.object(runtime, "require"), \
                 patch.object(doctor, "database_container", return_value=dict(Id=cid, runtime=engine)), \
                 patch.object(subprocess, "check_output", return_value=b"1") as role, patch.object(subprocess, "Popen") as claim:
                claim.return_value.__enter__.return_value.stdout.readline.return_value = "t\n"
                s.postgres_role(state)
                with lifecycle.writer_claim(state):
                    pass
                for run in (role, claim):
                    self.assertEqual(run.call_args.args[0][:len(runtime.prefix(engine))+6],
                                     [*runtime.prefix(engine), "exec", "-i", "-u", "postgres", cid, "psql"])

    def test_engine_api_component_identifies_an_unbranded_docker_build(self):
        import runtime
        def version(args, **kw):
            if args[0] == "systemctl":
                value = "loaded"
            elif "Components" in args[-1]:
                value = "Engine\ncontainerd\nrunc"
            else:
                value = ""
            return subprocess.CompletedProcess(args, 0, value, "")
        with patch.object(runtime, "docker_cli", return_value=True), patch.object(subprocess, "run", side_effect=version):
            self.assertTrue(runtime.available("docker"))

    def test_image_removal_preserves_foreign_labels_users_and_dangling_parents(self):
        import inventory
        import runtime
        import server as s
        pin = "postgres@sha256:" + "1"*64
        for engine in ("docker", "podman"):
            state = dict(runtime=engine, install_id="f"*32)
            local = runtime.image(state, pin)
            image = {"Labels": {}}
            with self.subTest(engine=engine), patch.object(runtime, "require"), patch.object(runtime, "inspect", return_value=image), \
                 patch.object(subprocess, "check_output", return_value=b"other"), patch.object(s, "run") as remove:
                inventory.remove_image(state, pin)
                remove.assert_not_called()
                with patch.object(subprocess, "check_output", return_value=b""):
                    if engine == "podman":
                        inventory.remove_image(state, pin)
                        remove.assert_not_called()
                    image["Labels"][s.LABEL] = state["install_id"]
                    inventory.remove_image(state, pin)
                    opts = ["--no-prune"] if engine == "podman" else []
                    remove.assert_called_once_with(*runtime.prefix(engine), "image", "rm", *opts, local)

    def test_absence_is_distinct_from_a_broken_store(self):
        import runtime
        for engine in ("docker", "podman"):
            state = dict(runtime=engine)
            for kind in ("image", "container", "network"):
                for missing in (True, False):
                    def run(cmd, **kw):
                        if cmd[-2] == "exists":
                            return subprocess.CompletedProcess(cmd, 1 if missing else 125)
                        words = "image not known" if engine == "podman" else "No such "+kind
                        return subprocess.CompletedProcess(cmd, 125, "", words if missing else "storage directory not found")
                    with self.subTest(engine=engine, kind=kind, missing=missing), patch.object(runtime, "require"), \
                         patch.object(subprocess, "run", side_effect=run):
                        if missing:
                            self.assertIsNone(runtime.inspect(state, kind, "fixture"))
                        else:
                            with self.assertRaisesRegex(ValueError, "establish"):
                                runtime.inspect(state, kind, "fixture")

    def test_peer_socket_and_limits_use_the_database_process_cgroup(self):
        import doctor
        cid = "b"*64
        for engine, prefix in (("docker", "docker-"), ("podman", "libpod-")):
            state = dict(runtime=engine, Id=cid, State={"Pid": 21})
            group = "/infrensic.slice/"+prefix+cid+".scope"
            files = {"/proc/21/cgroup": "0::"+group, "/proc/22/cgroup":"0::"+group,
                     "/sys/fs/cgroup"+group+"/cgroup.procs":"21\n22\n",
                     "/sys/fs/cgroup"+group+"/memory.max":str(2**31),
                     "/sys/fs/cgroup"+group+"/cpu.max":"200000 100000"}
            with self.subTest(engine=engine), patch.object(Path, "read_text", lambda p:files[str(p)]), \
                 patch.object(Path, "readlink", lambda p:Path("clickhouse" if str(p) == "/proc/22/exe" else "init")), \
                 patch.object(doctor, "owns_connection", return_value=True) as owns, \
                 patch.object(doctor, "database_container", return_value=state):
                sock = object()
                doctor.identify_peer(sock, state)
                owns.assert_called_once_with(Path("/proc/22"), sock)
                report = doctor.Report()
                doctor.limits(report, "clickhouse")
                self.assertEqual(report.status, 0)
                files["/proc/22/cgroup"] = "0::/user.slice"
                with patch.object(doctor.time, "monotonic", side_effect=[0, 2]), self.assertRaises(PermissionError):
                    doctor.identify_peer(sock, state)
                files["/sys/fs/cgroup"+group+"/cpu.max"] = "max 100000"
                doctor.limits(report, "clickhouse")
                self.assertEqual(report.status, 1)

    def test_resolved_podman_image_name_cannot_substitute_another_image_id(self):
        import runtime
        state = {"runtime": "podman"}
        pin = "postgres@sha256:"+"a"*64
        with patch.object(runtime, "require"), patch.object(subprocess, "run",
                return_value=subprocess.CompletedProcess([], 0, json.dumps([{"Id": "b"*64}]), "")) as run:
            for image_id in ("b"*64, "sha256:"+"b"*64, "c"*64):
                obj = {"Config":{"Image":"docker.io/library/postgres:local"}, "Image":image_id}
                self.assertEqual(runtime.pinned(state, obj, pin), image_id != "c"*64)
                self.assertEqual(run.call_args.args[0], [*runtime.prefix("podman"), "image", "inspect", "docker.io/library/"+pin])
