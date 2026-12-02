//! Resource counters, read from trees built by hand: `/proc`, `/sys` and the cgroup files of a
//! cgroup v2 host, a v1 host, and a hybrid one.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use infr_agent::v2::metrics::{Collector, Reading, Roots};
use infr_model::v2::{ProcessKey, ProcessState, Scope, Subject};

struct Tree(tempfile::TempDir);

impl Tree {
    fn new() -> Tree {
        let t = Tree(tempfile::tempdir().unwrap());
        fs::create_dir_all(t.proc().join("1")).unwrap();
        t
    }

    fn proc(&self) -> PathBuf {
        self.0.path().join("proc")
    }

    fn host(&self) -> PathBuf {
        self.0.path().join("host")
    }

    fn roots(&self) -> Roots {
        Roots {
            proc: self.proc(),
            host: self.host(),
            ticks_per_second: 100,
            page_size: 4096,
        }
    }

    fn write(&self, path: impl AsRef<Path>, text: &str) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// PID 1's mount table, one line per (mount point, filesystem type, source, super options).
    fn mounts(&self, mounts: &[(&str, &str, &str, &str)]) {
        let text: String = mounts
            .iter()
            .enumerate()
            .map(|(i, (at, fstype, source, options))| {
                format!(
                    "{} 1 0:{} / {at} rw,relatime shared:1 - {fstype} {source} {options}\n",
                    20 + i,
                    30 + i
                )
            })
            .collect();
        self.write(self.proc().join("1/mountinfo"), &text);
    }

    fn cgroup_dir(&self, mount: &str, path: &str) -> PathBuf {
        let d = self
            .host()
            .join(mount.trim_start_matches('/'))
            .join(path.trim_start_matches('/'));
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A process: its stat, an empty fd directory and its cgroup file.
    fn process(&self, pid: u32, start_ticks: u64, cgroup_file: &str) -> ProcessState {
        let dir = self.proc().join(pid.to_string());
        // utime 300, stime 100 ticks; 7 threads; 2,500 resident pages.
        self.write(dir.join("stat"), &format!("{pid} (serve) S 1 {pid} {pid} 0 -1 4194560 0 0 0 0 300 100 0 0 20 0 7 0 {start_ticks} 100000000 2500 18446744073709551615\n"));
        fs::create_dir_all(dir.join("fd")).unwrap();
        for fd in 0..3 {
            fs::write(dir.join("fd").join(fd.to_string()), "").unwrap();
        }
        self.write(dir.join("cgroup"), cgroup_file);
        let main = cgroup_file
            .lines()
            .find(|l| l.starts_with("0::"))
            .or_else(|| cgroup_file.lines().find(|l| l.contains(":name=systemd:")))
            .unwrap()
            .splitn(3, ':')
            .nth(2)
            .unwrap()
            .to_string();
        ProcessState {
            key: ProcessKey {
                boot_id: "boot".into(),
                pid,
                start_ticks,
            },
            start_boot_ns: start_ticks * 10_000_000,
            start_uncertain: false,
            exe: "/usr/bin/serve".into(),
            comm: "serve".into(),
            uid: 0,
            cgroup: main,
            netns: 1,
            host_netns: true,
            container_id: None,
            published: vec![],
        }
    }
}

fn cgroup<'a>(
    r: &'a Reading,
    path: &str,
) -> Option<(&'a Subject, &'a std::collections::BTreeMap<String, f64>)> {
    r.samples
        .iter()
        .find(|s| matches!(&s.subject, Subject::Cgroup { path: p, .. } if p == path))
        .map(|s| (&s.subject, &s.values))
}

fn scope<'a>(r: &'a Reading, what: &str) -> &'a infr_model::v2::ScopeResult {
    r.scopes
        .iter()
        .find(|s| s.scope == Scope::Metrics { what: what.into() })
        .unwrap()
}

const MIB: f64 = 1024.0 * 1024.0;

/// A cgroup v2 unit with a CPU quota and a memory limit.
fn v2_unit(t: &Tree, path: &str) {
    let d = t.cgroup_dir("/sys/fs/cgroup", path);
    t.write(d.join("cpu.stat"), "usage_usec 4500000\nuser_usec 4000000\nsystem_usec 500000\nnr_periods 90\nnr_throttled 30\nthrottled_usec 2000000\n");
    t.write(d.join("cpu.max"), "20000 100000\n");
    t.write(
        d.join("memory.current"),
        &format!("{}\n", 300 * 1024 * 1024),
    );
    t.write(d.join("memory.max"), &format!("{}\n", 512 * 1024 * 1024));
    t.write(
        d.join("memory.stat"),
        &format!(
            "anon {}\nfile {}\ninactive_file {}\nactive_file 0\n",
            200 * 1024 * 1024,
            100 * 1024 * 1024,
            64 * 1024 * 1024
        ),
    );
    t.write(
        d.join("memory.events"),
        "low 0\nhigh 0\nmax 4\noom 1\noom_kill 1\n",
    );
    t.write(d.join("pids.current"), "7\n");
}

#[test]
fn a_cgroup_v2_unit_is_read_with_its_quota_its_limit_and_its_working_set() {
    let t = Tree::new();
    t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
    v2_unit(&t, "/system.slice/web.service");
    let p = t.process(200, 5000, "0::/system.slice/web.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    let (subject, v) = cgroup(&r, "/system.slice/web.service").expect("the unit's cgroup");
    let inode = fs::metadata(t.host().join("sys/fs/cgroup/system.slice/web.service")).unwrap().ino();
    assert_eq!(subject, &Subject::Cgroup { path: "/system.slice/web.service".into(), inode });
    assert_eq!(v["cpu_seconds"], 4.5);
    assert_eq!(v["cpu_throttled_seconds"], 2.0);
    assert_eq!(v["cpu_throttled_periods"], 30.0);
    assert_eq!(v["cpu_limit_cores"], 0.2);
    assert_eq!(v["memory_bytes"], 300.0 * MIB);
    assert_eq!(v["memory_limit_bytes"], 512.0 * MIB);
    assert_eq!(
        v["memory_working_set_bytes"],
        236.0 * MIB,
        "in use less inactive file pages"
    );
    assert_eq!(v["oom_kills"], 1.0);
    assert_eq!(v["tasks"], 7.0);
    assert!(scope(&r, "cgroups").complete, "{:?}", scope(&r, "cgroups"));
}

#[test]
fn no_limit_is_no_value_not_a_huge_one() {
    let t = Tree::new();
    t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
    v2_unit(&t, "/system.slice/web.service");
    let d = t.cgroup_dir("/sys/fs/cgroup", "/system.slice/web.service");
    t.write(d.join("memory.max"), "max\n");
    t.write(d.join("cpu.max"), "max 100000\n");
    let p = t.process(200, 5000, "0::/system.slice/web.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    let (_, v) = cgroup(&r, "/system.slice/web.service").unwrap();
    assert!(
        !v.contains_key("memory_limit_bytes") && !v.contains_key("cpu_limit_cores"),
        "{v:?}"
    );
}

#[test]
fn a_service_s_own_child_cgroup_is_read_and_so_is_its_unit() {
    let t = Tree::new();
    t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
    v2_unit(&t, "/system.slice/docker.service");
    v2_unit(&t, "/system.slice/docker.service/supervisor");
    let p = t.process(300, 6000, "0::/system.slice/docker.service/supervisor\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    assert!(cgroup(&r, "/system.slice/docker.service/supervisor").is_some());
    assert!(
        cgroup(&r, "/system.slice/docker.service").is_some(),
        "the unit above the child"
    );
    assert!(
        cgroup(&r, "/system.slice").is_none(),
        "a slice is not a unit a workload is"
    );
}

/// A v1 host where the CPU and memory controllers are mounted apart, as systemd mounts them.
fn v1_mounts(t: &Tree) {
    t.mounts(&[
        (
            "/sys/fs/cgroup/systemd",
            "cgroup",
            "cgroup",
            "rw,xattr,name=systemd",
        ),
        (
            "/sys/fs/cgroup/cpu,cpuacct",
            "cgroup",
            "cgroup",
            "rw,cpu,cpuacct",
        ),
        ("/sys/fs/cgroup/memory", "cgroup", "cgroup", "rw,memory"),
        ("/sys/fs/cgroup/pids", "cgroup", "cgroup", "rw,pids"),
    ]);
}

fn v1_unit(t: &Tree, path: &str) {
    let cpu = t.cgroup_dir("/sys/fs/cgroup/cpu,cpuacct", path);
    t.write(cpu.join("cpuacct.usage"), "4500000000\n");
    t.write(cpu.join("cpuacct.stat"), "user 400\nsystem 50\n");
    t.write(
        cpu.join("cpu.stat"),
        "nr_periods 90\nnr_throttled 30\nthrottled_time 2000000000\n",
    );
    t.write(cpu.join("cpu.cfs_quota_us"), "20000\n");
    t.write(cpu.join("cpu.cfs_period_us"), "100000\n");
    let mem = t.cgroup_dir("/sys/fs/cgroup/memory", path);
    t.write(
        mem.join("memory.usage_in_bytes"),
        &format!("{}\n", 300 * 1024 * 1024),
    );
    t.write(mem.join("memory.limit_in_bytes"), "9223372036854771712\n");
    t.write(
        mem.join("memory.stat"),
        &format!(
            "cache 0\nrss 0\ntotal_cache {}\ntotal_rss {}\ntotal_inactive_file {}\n",
            100 * 1024 * 1024,
            200 * 1024 * 1024,
            64 * 1024 * 1024
        ),
    );
    t.write(
        mem.join("memory.oom_control"),
        "oom_kill_disable 0\nunder_oom 0\noom_kill 2\n",
    );
    let pids = t.cgroup_dir("/sys/fs/cgroup/pids", path);
    t.write(pids.join("pids.current"), "7\n");
}

#[test]
fn a_cgroup_v1_unit_is_read_from_each_controller_s_own_hierarchy() {
    let t = Tree::new();
    v1_mounts(&t);
    v1_unit(&t, "/system.slice/web.service");
    let p = t.process(200, 5000, "11:pids:/system.slice/web.service\n4:memory:/system.slice/web.service\n3:cpu,cpuacct:/system.slice/web.service\n1:name=systemd:/system.slice/web.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    let (_, v) = cgroup(&r, "/system.slice/web.service").expect("the unit");
    assert_eq!(v["cpu_seconds"], 4.5);
    assert_eq!(v["cpu_user_seconds"], 4.0);
    assert_eq!(v["cpu_throttled_seconds"], 2.0);
    assert_eq!(v["cpu_limit_cores"], 0.2);
    assert_eq!(v["memory_working_set_bytes"], 236.0 * MIB);
    assert!(
        !v.contains_key("memory_limit_bytes"),
        "the kernel's unlimited is no limit"
    );
    assert_eq!(v["oom_kills"], 2.0);
    assert_eq!(v["tasks"], 7.0);
}

#[test]
fn a_v1_controller_that_does_not_keep_the_unit_apart_is_not_read_for_it() {
    // CPU accounting is off for this unit: its processes are in the root of the CPU hierarchy,
    // whose counters are the whole host's. They must not be given as the unit's.
    let t = Tree::new();
    v1_mounts(&t);
    v1_unit(&t, "/system.slice/web.service");
    let root = t.cgroup_dir("/sys/fs/cgroup/cpu,cpuacct", "/");
    t.write(root.join("cpuacct.usage"), "999000000000000\n");
    let p = t.process(200, 5000, "11:pids:/system.slice/web.service\n4:memory:/system.slice/web.service\n3:cpu,cpuacct:/\n1:name=systemd:/system.slice/web.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    let (_, v) = cgroup(&r, "/system.slice/web.service").expect("the unit, with its memory");
    assert!(
        !v.contains_key("cpu_seconds"),
        "the host's CPU given as the unit's: {v:?}"
    );
    assert_eq!(v["memory_working_set_bytes"], 236.0 * MIB);
    let s = scope(&r, "cgroups");
    assert!(
        !s.complete && s.reason.as_deref().unwrap().contains("web.service: no CPU"),
        "{s:?}"
    );
}

#[test]
fn a_hybrid_host_reads_memory_from_v1_and_cpu_from_v2_when_only_memory_is_on_v1() {
    let t = Tree::new();
    t.mounts(&[
        ("/sys/fs/cgroup/unified", "cgroup2", "cgroup2", "rw"),
        (
            "/sys/fs/cgroup/systemd",
            "cgroup",
            "cgroup",
            "rw,xattr,name=systemd",
        ),
        ("/sys/fs/cgroup/memory", "cgroup", "cgroup", "rw,memory"),
    ]);
    let unified = t.cgroup_dir("/sys/fs/cgroup/unified", "/system.slice/web.service");
    t.write(
        unified.join("cpu.stat"),
        "usage_usec 1500000\nuser_usec 1000000\nsystem_usec 500000\n",
    );
    v1_unit(&t, "/system.slice/web.service");
    let p = t.process(200, 5000, "0::/system.slice/web.service\n4:memory:/system.slice/web.service\n1:name=systemd:/system.slice/web.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    let (_, v) = cgroup(&r, "/system.slice/web.service").unwrap();
    assert_eq!(v["cpu_seconds"], 1.5, "CPU from the unified hierarchy");
    assert_eq!(v["memory_working_set_bytes"], 236.0 * MIB, "memory from v1");
}

#[test]
fn a_cgroup_with_no_memory_controller_says_so_and_gives_no_memory() {
    let t = Tree::new();
    t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
    let d = t.cgroup_dir("/sys/fs/cgroup", "/system.slice/web.service");
    t.write(d.join("cpu.stat"), "usage_usec 1500000\n");
    let p = t.process(200, 5000, "0::/system.slice/web.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    let (_, v) = cgroup(&r, "/system.slice/web.service").unwrap();
    assert!(!v.contains_key("memory_bytes") && !v.contains_key("memory_working_set_bytes"));
    let s = scope(&r, "cgroups");
    assert!(
        !s.complete && s.reason.as_deref().unwrap().contains("no memory"),
        "{s:?}"
    );
}

#[test]
fn a_cgroup_made_again_under_its_path_is_another_subject_and_one_kept_is_the_same_after_an_agent_restart() {
    let t = Tree::new();
    t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
    v2_unit(&t, "/system.slice/web.service");
    // A second unit that lives through everything below.
    v2_unit(&t, "/system.slice/db.service");
    let p = t.process(200, 5000, "0::/system.slice/web.service\n");
    let db = t.process(300, 5100, "0::/system.slice/db.service\n");
    let first = Collector::new().read(&t.roots(), &[p.clone(), db.clone()]);
    // The agent restarts: a new collector, the same cgroups.
    let after_restart = Collector::new().read(&t.roots(), &[p.clone(), db.clone()]);
    assert_eq!(cgroup(&first, "/system.slice/web.service").unwrap().0, cgroup(&after_restart, "/system.slice/web.service").unwrap().0, "the same directory is the same subject, whichever run reads it");
    // The unit restarts: systemd removes its cgroup and makes a new one under the same path.
    // The old directory is kept elsewhere so its inode is not given to the new one.
    fs::rename(t.host().join("sys/fs/cgroup/system.slice/web.service"), t.host().join("old-web")).unwrap();
    v2_unit(&t, "/system.slice/web.service");
    let p2 = t.process(201, 7000, "0::/system.slice/web.service\n");
    let later = Collector::new().read(&t.roots(), &[p2, db]);
    assert_ne!(cgroup(&later, "/system.slice/web.service").unwrap().0, cgroup(&first, "/system.slice/web.service").unwrap().0, "made again: another subject");
    assert_eq!(cgroup(&later, "/system.slice/db.service").unwrap().0, cgroup(&first, "/system.slice/db.service").unwrap().0);
}

#[test]
fn an_interface_made_again_under_its_name_is_another_subject() {
    let t = Tree::new();
    t.mounts(&[]);
    host_files(&t, true);
    let r = Collector::new().read(&t.roots(), &[]);
    assert!(r.samples.iter().any(|s| s.subject == Subject::Interface { name: "eth0".into(), index: 2 }));
    t.write(t.host().join("sys/class/net/eth0/ifindex"), "9\n");
    let r = Collector::new().read(&t.roots(), &[]);
    assert!(r.samples.iter().any(|s| s.subject == Subject::Interface { name: "eth0".into(), index: 9 }));
}

#[test]
fn an_agent_in_a_cgroup_namespace_reads_no_cgroup_and_says_why() {
    let t = Tree::new();
    v2_unit(&t, "/system.slice/web.service");
    // The mount's root is the agent's own cgroup, not the hierarchy's.
    t.write(t.proc().join("1/mountinfo"), "30 1 0:26 /system.slice/agent.service /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n");
    let p = t.process(200, 5000, "0::/web.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    assert!(!r.samples.iter().any(|s| matches!(s.subject, Subject::Cgroup { .. })));
    let s = scope(&r, "cgroups");
    assert!(!s.complete && s.reason.as_deref().unwrap().contains("cgroup namespace"), "{s:?}");
}

#[test]
fn the_limit_that_binds_is_the_lowest_on_the_path() {
    let t = Tree::new();
    t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
    v2_unit(&t, "/workers.slice/job.service");
    let unit = t.cgroup_dir("/sys/fs/cgroup", "/workers.slice/job.service");
    t.write(unit.join("memory.max"), &format!("{}\n", 512 * 1024 * 1024));
    let slice = t.cgroup_dir("/sys/fs/cgroup", "/workers.slice");
    t.write(slice.join("memory.max"), &format!("{}\n", 128 * 1024 * 1024));
    let p = t.process(200, 5000, "0::/workers.slice/job.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    let (_, v) = cgroup(&r, "/workers.slice/job.service").unwrap();
    assert_eq!(v["memory_limit_bytes"], 512.0 * MIB, "its own");
    assert_eq!(v["memory_effective_limit_bytes"], 128.0 * MIB, "the slice's binds");
}

/// The cgroups read for the ways runtimes lay out a container, under both cgroup drivers.
/// A runtime's layout: a process's cgroup, and the cgroups read for it.
type Layout<'a> = (&'a str, &'a [(&'a str, &'a [&'a str])]);

#[test]
fn containers_are_read_by_their_own_cgroup_and_pods_by_theirs() {
    let layouts: [Layout; 5] = [
        ("Docker, systemd driver", &[("/system.slice/docker-abc123.scope", &["/system.slice/docker-abc123.scope"])]),
        ("Docker, cgroupfs driver", &[("/docker/abc123", &["/docker/abc123"])]),
        // Podman's monitor has a scope of its own, apart from the container it watches.
        ("Podman", &[("/machine.slice/libpod-abc123.scope", &["/machine.slice/libpod-abc123.scope"]), ("/machine.slice/libpod-conmon-abc123.scope", &["/machine.slice/libpod-conmon-abc123.scope"])]),
        (
            "a two-container k3s pod, systemd driver",
            &[
                ("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod11.slice/cri-containerd-aaa.scope", &["/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod11.slice/cri-containerd-aaa.scope", "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod11.slice"]),
                ("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod11.slice/cri-containerd-bbb.scope", &["/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod11.slice/cri-containerd-bbb.scope"]),
            ],
        ),
        ("a two-container k3s pod, cgroupfs driver", &[("/kubepods/burstable/pod11/aaa", &["/kubepods/burstable/pod11/aaa", "/kubepods/burstable/pod11"]), ("/kubepods/burstable/pod11/bbb", &["/kubepods/burstable/pod11/bbb"])]),
    ];
    for (name, members) in layouts {
        let t = Tree::new();
        t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
        let mut processes = Vec::new();
        let mut expected: Vec<String> = Vec::new();
        for (i, (path, read)) in members.iter().enumerate() {
            for r in *read {
                v2_unit(&t, r);
                expected.push(r.to_string());
            }
            processes.push(t.process(200 + i as u32, 5000, &format!("0::{path}\n")));
        }
        let r = Collector::new().read(&t.roots(), &processes);
        let mut got: Vec<String> = r.samples.iter().filter_map(|s| if let Subject::Cgroup { path, .. } = &s.subject { Some(path.clone()) } else { None }).collect();
        got.sort();
        expected.sort();
        assert_eq!(got, expected, "{name}");
    }
}

#[test]
fn a_process_is_read_by_its_key_and_one_gone_or_replaced_is_skipped_and_counted() {
    let t = Tree::new();
    t.mounts(&[]);
    let alive = t.process(200, 5000, "0::/system.slice/web.service\n");
    let gone = t.process(300, 6000, "0::/system.slice/db.service\n");
    fs::remove_dir_all(t.proc().join("300")).unwrap();
    // PID 400 was listed with one start time and has another now: another process has the PID.
    let mut replaced = t.process(400, 7000, "0::/system.slice/db.service\n");
    replaced.key.start_ticks = 6500;
    let r = Collector::new().read(&t.roots(), &[alive.clone(), gone, replaced]);
    let procs: Vec<_> = r
        .samples
        .iter()
        .filter(|s| matches!(s.subject, Subject::Process { .. }))
        .collect();
    assert_eq!(procs.len(), 1);
    assert_eq!(procs[0].subject, Subject::Process { key: alive.key });
    let v = &procs[0].values;
    assert_eq!(v["cpu_seconds"], 4.0);
    assert_eq!(v["threads"], 7.0);
    assert_eq!(v["memory_rss_bytes"], 2500.0 * 4096.0);
    assert_eq!(v["open_files"], 3.0);
    let s = scope(&r, "processes");
    assert!(s.complete, "churn is not a failure: {s:?}");
    assert!(s.reason.as_deref().unwrap().contains("2 gone"), "{s:?}");
}

#[test]
fn a_cgroup_gone_before_it_is_read_is_counted_and_not_given_as_zero() {
    let t = Tree::new();
    t.mounts(&[("/sys/fs/cgroup", "cgroup2", "cgroup2", "rw")]);
    let p = t.process(200, 5000, "0::/system.slice/oneshot.service\n");
    let r = Collector::new().read(&t.roots(), &[p]);
    assert!(cgroup(&r, "/system.slice/oneshot.service").is_none());
    assert!(
        scope(&r, "cgroups")
            .reason
            .as_deref()
            .unwrap()
            .contains("1 gone"),
        "{:?}",
        scope(&r, "cgroups")
    );
}

fn host_files(t: &Tree, pressure: bool) {
    t.write(t.host().join("sys/class/net/lo/ifindex"), "1\n");
    t.write(t.host().join("sys/class/net/eth0/ifindex"), "2\n");
    t.write(t.proc().join("stat"), "cpu  1000 10 300 5000 40 0 6 0 0 0\ncpu0 500 5 150 2500 20 0 3 0 0 0\ncpu1 500 5 150 2500 20 0 3 0 0 0\nintr 1\n");
    t.write(t.proc().join("loadavg"), "0.50 0.40 0.30 2/300 4000\n");
    if pressure {
        t.write(t.proc().join("pressure/cpu"), "some avg10=0.00 avg60=0.00 avg300=0.00 total=2000000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n");
        t.write(t.proc().join("pressure/memory"), "some avg10=0.00 avg60=0.00 avg300=0.00 total=300000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=100000\n");
        t.write(t.proc().join("pressure/io"), "some avg10=0.00 avg60=0.00 avg300=0.00 total=500000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=400000\n");
    }
    t.write(t.proc().join("meminfo"), "MemTotal:        8000000 kB\nMemFree:         1000000 kB\nMemAvailable:    5000000 kB\nBuffers:          100000 kB\nCached:          2000000 kB\nSwapTotal:       1000000 kB\nSwapFree:         900000 kB\n");
    t.write(t.proc().join("vmstat"), "nr_free_pages 1\noom_kill 3\n");
    t.write(
        t.proc().join("sys/fs/file-nr"),
        "4096\t0\t9223372036854775807\n",
    );
    t.write(t.proc().join("1/net/snmp"), "Tcp: RtoAlgorithm RtoMin RtoMax MaxConn ActiveOpens PassiveOpens AttemptFails EstabResets CurrEstab InSegs OutSegs RetransSegs InErrs OutRsts InCsumErrors\nTcp: 1 200 120000 -1 10 20 0 0 12 1000 2000 17 0 3 0\n");
    t.write(t.proc().join("1/net/dev"), "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 52428800 100 0 0 0 0 0 0 52428800 100 0 0 0 0 0 0\n  eth0: 1000 10 1 2 0 0 0 0 2000 20 3 4 0 0 0 0\n");
    t.write(t.proc().join("diskstats"), "   8       0 sda 100 0 2048 50 200 0 204800 400 0 300 450 0 0 0 0\n   8       1 sda1 90 0 2000 40 190 0 204000 390 0 290 430 0 0 0 0\n   7       0 loop0 5 0 10 1 0 0 0 0 0 1 1 0 0 0 0\n");
    fs::create_dir_all(t.host().join("sys/block/sda")).unwrap();
    fs::create_dir_all(t.host().join("sys/block/loop0")).unwrap();
}

#[test]
fn the_host_is_read_from_proc_with_its_pressure_and_its_interfaces_and_whole_disks() {
    let t = Tree::new();
    t.mounts(&[]);
    host_files(&t, true);
    let r = Collector::new().read(&t.roots(), &[]);
    let host = &r
        .samples
        .iter()
        .find(|s| s.subject == Subject::Host)
        .unwrap()
        .values;
    assert_eq!(host["cpu_user_seconds"], 10.0);
    assert_eq!(host["cpu_idle_seconds"], 50.0);
    assert_eq!(host["cpus"], 2.0);
    assert_eq!(host["load1"], 0.5);
    assert_eq!(host["pressure_cpu_some_seconds"], 2.0);
    assert_eq!(host["pressure_io_full_seconds"], 0.4);
    assert_eq!(host["memory_available_bytes"], 5_000_000.0 * 1024.0);
    assert_eq!(host["oom_kills"], 3.0);
    assert_eq!(host["file_descriptors_open"], 4096.0);
    assert_eq!(host["tcp_retransmitted_segments"], 17.0);
    assert_eq!(host["tcp_established"], 12.0);
    assert!(scope(&r, "host").complete, "{:?}", scope(&r, "host"));
    let lo = r
        .samples
        .iter()
        .find(|s| s.subject == Subject::Interface { name: "lo".into(), index: 1 })
        .unwrap();
    assert_eq!(lo.values["tx_bytes"], 50.0 * MIB);
    let eth = r
        .samples
        .iter()
        .find(|s| {
            s.subject
                == Subject::Interface {
                    name: "eth0".into(),
                    index: 2,
                }
        })
        .unwrap();
    assert_eq!(
        (
            eth.values["rx_errors"],
            eth.values["rx_dropped"],
            eth.values["tx_errors"],
            eth.values["tx_dropped"]
        ),
        (1.0, 2.0, 3.0, 4.0)
    );
    let disks: Vec<&Subject> = r
        .samples
        .iter()
        .map(|s| &s.subject)
        .filter(|s| matches!(s, Subject::Disk { .. }))
        .collect();
    assert_eq!(
        disks,
        vec![&Subject::Disk {
            device: "sda".into()
        }],
        "whole disks only, no partitions, no loop devices"
    );
    let sda = r
        .samples
        .iter()
        .find(|s| {
            s.subject
                == Subject::Disk {
                    device: "sda".into(),
                }
        })
        .unwrap();
    assert_eq!(sda.values["write_bytes"], 100.0 * MIB);
    assert_eq!(sda.values["io_seconds"], 0.3);
}

#[test]
fn a_kernel_without_pressure_information_says_so() {
    let t = Tree::new();
    t.mounts(&[]);
    host_files(&t, false);
    let r = Collector::new().read(&t.roots(), &[]);
    let host = &r
        .samples
        .iter()
        .find(|s| s.subject == Subject::Host)
        .unwrap()
        .values;
    assert!(!host.keys().any(|k| k.starts_with("pressure_")));
    assert!(
        host.contains_key("cpu_user_seconds"),
        "the rest is still read"
    );
    let s = scope(&r, "host");
    assert!(
        !s.complete
            && s.reason
                .as_deref()
                .unwrap()
                .contains("pressure stall information"),
        "{s:?}"
    );
}

#[test]
fn a_filesystem_mounted_in_many_places_is_one_mount_and_network_filesystems_are_left_out() {
    let t = Tree::new();
    fs::create_dir_all(t.host().join("var/lib/kubelet/pods/x")).unwrap();
    fs::create_dir_all(t.host().join("mnt/share")).unwrap();
    // The same device (0:30 in the fixture's numbering is per line, so give the bind mount the root's device by hand).
    t.write(
        t.proc().join("1/mountinfo"),
        "20 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n21 20 8:1 /var/lib/kubelet /var/lib/kubelet/pods/x rw,relatime shared:1 - ext4 /dev/sda1 rw\n22 20 0:40 / /mnt/share rw,relatime shared:2 - nfs4 server:/share rw\n23 20 0:22 / /proc rw - proc proc rw\n",
    );
    let r = Collector::new().read(&t.roots(), &[]);
    let mounts: Vec<&Subject> = r
        .samples
        .iter()
        .map(|s| &s.subject)
        .filter(|s| matches!(s, Subject::Mount { .. }))
        .collect();
    assert_eq!(
        mounts,
        vec![&Subject::Mount {
            path: "/".into(),
            device: "/dev/sda1".into()
        }]
    );
    let m = r
        .samples
        .iter()
        .find(|s| matches!(s.subject, Subject::Mount { .. }))
        .unwrap();
    assert!(
        m.values["size_bytes"] > 0.0 && m.values["inodes"] > 0.0,
        "{:?}",
        m.values
    );
}
