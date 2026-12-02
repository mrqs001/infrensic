//! `infr-agent observe`, run as a program against a host built by hand.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::observe::{Sink, Writer, producer_id};
use infr_model::v2::Id128;
use infr_model::v2::{Body, Object, Record};
use infr_resolve::{Evidence, Presence, Rules, Stored, WorkloadKind};
use infr_resolve::testkit::graph;

const HOST_NETNS: u64 = 4_026_531_840;

fn add_process(proc_root: &Path, pid: u32, exe: &str, cgroup: &str, args: &[&str]) {
    let dir = proc_root.join(pid.to_string());
    fs::create_dir_all(dir.join("ns")).unwrap();
    fs::create_dir_all(dir.join("fd")).unwrap();
    fs::create_dir_all(dir.join("net")).unwrap();
    let comm = exe.rsplit('/').next().unwrap();
    fs::write(dir.join("stat"), format!("{pid} ({comm}) S 1 {pid} {pid} 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 100 1000 100 0\n")).unwrap();
    symlink(exe, dir.join("exe")).unwrap();
    fs::write(dir.join("cgroup"), format!("0::{cgroup}\n")).unwrap();
    symlink(format!("net:[{HOST_NETNS}]"), dir.join("ns/net")).unwrap();
    fs::write(dir.join("cmdline"), args.iter().map(|a| format!("{a}\0")).collect::<String>()).unwrap();
    fs::write(dir.join("net/tcp"), "header\n").unwrap();
}

#[test]
fn the_producer_id_is_made_once_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let first = producer_id(dir.path()).unwrap();
    assert_eq!(producer_id(dir.path()).unwrap(), first);
    assert_ne!(producer_id(tempfile::tempdir().unwrap().path()).unwrap(), first, "another installation is another producer");
    assert_eq!(fs::read_to_string(dir.path().join("producer-id")).unwrap().trim().len(), 32);
}

#[test]
fn observe_writes_records_the_resolver_turns_into_the_hosts_workloads() {
    let host = tempfile::tempdir().unwrap();
    let (proc_root, state) = (host.path().join("proc"), host.path().join("state"));
    fs::create_dir_all(proc_root.join("sys/kernel/random")).unwrap();
    fs::write(proc_root.join("sys/kernel/random/boot_id"), "0b0b0b0b-test\n").unwrap();
    add_process(&proc_root, 1, "/usr/lib/systemd/systemd", "/init.scope", &["/sbin/init"]);
    add_process(&proc_root, 700, "/usr/bin/caddy", "/system.slice/caddy.service", &["caddy", "run"]);
    let id = "c".repeat(64);
    add_process(&proc_root, 900, "/usr/local/bin/redis-server", &format!("/system.slice/docker-{id}.scope"), &["redis-server"]);
    add_process(&proc_root, 950, "/usr/bin/python3", "/", &["python3", "/srv/worker.py"]);
    let docker = host.path().join("var/lib/docker/containers").join(&id);
    fs::create_dir_all(&docker).unwrap();
    fs::write(docker.join("config.v2.json"), r#"{"Name":"/cache","Config":{"Env":["REDIS_PASSWORD=hunter2"],"Labels":{}}}"#).unwrap();

    let run = Command::new(env!("CARGO_BIN_EXE_infr-agent"))
        .args(["observe", "--out", state.to_str().unwrap(), "--scan-interval-s", "1", "--exit-after-s", "3"])
        .args(["--proc-root", proc_root.to_str().unwrap(), "--host-root", host.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));

    // The agent closed its last segment when it stopped. Everything it wrote is in the spool, in order.
    let segments = infr_agent::v2::spool::sealed(&state.join("spool")).unwrap();
    let text: String = segments.iter().map(|s| fs::read_to_string(&s.path).unwrap()).collect();
    assert!(!text.contains("hunter2"));
    let records: Vec<Record> = text.lines().map(|l| Record::parse(l).unwrap()).collect();
    assert!(matches!(records.first().map(|r| &r.body), Some(Body::Producer(_))));
    assert!(matches!(records.last().map(|r| &r.body), Some(Body::Stopped)), "it stopped in good order");
    assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), (0..records.len() as u64).collect::<Vec<_>>());
    let scans = records.iter().filter(|r| matches!(r.body, Body::Scan(_))).count();
    assert!(scans >= 2, "{scans} scans in three seconds");
    let stated = records.iter().filter(|r| matches!(&r.body, Body::Seen(s) if matches!(&s.object, Object::Process(p) if p.key.pid == 700))).count();
    assert_eq!(stated, 1, "a process that does not change is stated once, however many scans see it");

    // As the server will read it: at the start of the last scan.
    let Some((last, at)) = records.iter().rev().find_map(|r| if let Body::Scan(s) = &r.body { Some((s.id, r.wall_ns - (r.boot_ns - s.started_boot_ns))) } else { None }) else { panic!() };
    assert!(last >= 2);
    let stored: Vec<Stored> = records.into_iter().enumerate().map(|(i, record)| Stored { k: i as u64 + 1, record }).collect();
    let g = graph(&Evidence { records: &stored, associations: &[] }, at, u64::MAX, &Rules::default());
    let workloads: Vec<(WorkloadKind, &str, Vec<(u32, Presence)>)> = g.workloads.iter().map(|w| (w.key.kind, w.key.name.as_str(), w.members.iter().map(|m| (m.process.pid, m.presence)).collect())).collect();
    assert_eq!(
        workloads,
        vec![
            (WorkloadKind::Container, "cache", vec![(900, Presence::Present)]),
            (WorkloadKind::Unit, "caddy.service", vec![(700, Presence::Present)]),
            (WorkloadKind::Unit, "init.scope", vec![(1, Presence::Present)]),
            (WorkloadKind::Process, "worker.py", vec![(950, Presence::Present)]),
        ]
    );
    let view = &g.producers[0];
    assert_eq!(view.coverage, infr_resolve::Covered::Yes);
    let states: Vec<(&str, infr_model::v2::CapState)> = view.capabilities.iter().map(|c| (c.name.as_str(), c.state)).collect();
    assert!(states.contains(&("containers:docker", infr_model::v2::CapState::Ok)) && states.contains(&("containers:podman", infr_model::v2::CapState::Absent)) && states.contains(&("open-files", infr_model::v2::CapState::Ok)) && states.contains(&("connections", infr_model::v2::CapState::Absent)), "{states:?}");
}

/// Keeps what it is given, except the sequence numbers it is told to fail on.
#[derive(Default)]
struct Flaky {
    kept: Vec<Record>,
    fail: Vec<u64>,
}

impl Sink for Flaky {
    fn write(&mut self, record: &Record) -> bool {
        if self.fail.contains(&record.seq) {
            return false;
        }
        self.kept.push(record.clone());
        true
    }

    fn flush(&mut self) -> bool {
        true
    }
}

#[test]
fn a_record_that_could_not_be_written_becomes_a_gap_in_sequence_order() {
    let at = Clock { boot_ns: 1, wall_ns: 1 };
    let mut ledger = Ledger::new(Id128(1), Id128(2), "boot-a");
    let mut writer = Writer::new(Flaky { kept: Vec::new(), fail: vec![1, 4] });
    let batch = |ledger: &mut Ledger, n: usize| (0..n).map(|_| ledger.heartbeat(at)).collect::<Vec<_>>();

    // 0, 1 and 2 are made. Writing 1 fails, so 2 is given up with it.
    let first = batch(&mut ledger, 3);
    assert!(!writer.write(&first));
    assert!(writer.recovering);
    // Before anything more is made, the gap is tried. It gets number 3 and covers 1 to 2.
    writer.settle(&mut ledger, at);
    // The next batch is 4 and 5, and 4 fails: lost with 5. The gap for them is 6.
    let second = batch(&mut ledger, 2);
    assert!(!writer.write(&second));
    writer.settle(&mut ledger, at);
    let third = batch(&mut ledger, 1);
    assert!(writer.write(&third));

    let seqs: Vec<u64> = writer.out.kept.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![0, 3, 6, 7], "what is in the file is in the order of its numbers");
    let gaps: Vec<(u64, u64, u64)> = writer.out.kept.iter().filter_map(|r| if let Body::Gap(g) = &r.body { Some((r.seq, g.from_seq, g.to_seq)) } else { None }).collect();
    assert_eq!(gaps, vec![(3, 1, 2), (6, 4, 5)], "each gap names exactly the numbers that were spent and not written");

    // A gap record that cannot be written is itself covered by the next one.
    let mut ledger = Ledger::new(Id128(1), Id128(2), "boot-a");
    let mut writer = Writer::new(Flaky { kept: Vec::new(), fail: vec![0, 1] });
    let first = batch(&mut ledger, 1);
    writer.write(&first);
    writer.settle(&mut ledger, at);
    assert!(writer.has_lost());
    writer.settle(&mut ledger, at);
    assert!(!writer.has_lost());
    let gaps: Vec<(u64, u64, u64)> = writer.out.kept.iter().filter_map(|r| if let Body::Gap(g) = &r.body { Some((r.seq, g.from_seq, g.to_seq)) } else { None }).collect();
    assert_eq!(gaps, vec![(2, 0, 1)]);
}

#[test]
fn a_producer_id_file_that_is_not_a_plain_file_with_an_id_is_refused_and_an_empty_one_replaced() {
    let dir = tempfile::tempdir().unwrap();
    // What a crash between creating the file and writing it would have left.
    fs::write(dir.path().join("producer-id"), "").unwrap();
    let id = producer_id(dir.path()).unwrap();
    assert_eq!(producer_id(dir.path()).unwrap(), id);

    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("producer-id"), "not an id at all, and somebody's file").unwrap();
    assert!(producer_id(dir.path()).is_err());
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("id"), format!("{:032x}\n", 7)).unwrap();
    symlink(elsewhere.path().join("id"), dir.path().join("producer-id")).unwrap();
    assert!(producer_id(dir.path()).is_err(), "a link is not followed");
}
