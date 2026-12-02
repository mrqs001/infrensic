mod common;

use std::fs;

use common::*;
use infr_agent::conn_table::ConnTable;
use infr_agent::existing::existing_connections;
use infr_agent::output::Output;
use infr_model::*;

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn conn(event: ConnEvent, local: &str, remote: &str) -> ConnRecord {
    ConnRecord {
        ts_ns: 1,
        host: EntityId(1),
        instance: EntityId(2),
        pid: 10,
        comm: "x".into(),
        netns: HOST_NETNS,
        sock_id: 0,
        role: Role::Client,
        event,
        local: sa(local),
        remote: sa(remote),
        requested: None,
        resolved: None,
        resolved_by: None,
        bytes_sent: 0,
        bytes_recv: 0,
        retransmits: 0,
        srtt_us: 0,
    }
}

fn tree() -> Tree {
    let t = Tree::new();
    // 102 listens on :80 and holds one accepted connection. 104 holds one outbound connection.
    t.add(&Proc::new(102, "/usr/sbin/nginx", "/system.slice/nginx.service")
        .sock(listen("0.0.0.0", 80, 1102))
        .sock(established("10.77.0.12:80", "10.77.0.11:40000", 1202)));
    t.add(&Proc::new(104, "/usr/bin/worker", "/system.slice/worker.service")
        .sock(established("10.77.0.12:51234", "10.77.0.13:7003", 1204)));
    t.add(&Proc::new(105, "/usr/bin/idle", "/system.slice/idle.service"));
    t
}

#[test]
fn established_rows_become_existing_records_with_roles() {
    let t = tree();
    let (services, conns) = existing_connections(&t.root(), &host(), 7);
    assert_eq!(conns.len(), 2);
    assert!(conns.iter().all(|r| r.event == ConnEvent::Existing && r.sock_id == 0 && r.ts_ns == 7));
    let server = conns.iter().find(|r| r.pid == 102).unwrap();
    assert_eq!((server.role, server.local, server.remote), (Role::Server, sa("10.77.0.12:80"), sa("10.77.0.11:40000")));
    let client = conns.iter().find(|r| r.pid == 104).unwrap();
    assert_eq!((client.role, client.remote), (Role::Client, sa("10.77.0.13:7003")));
    // every endpoint is described, including the client that listens on nothing
    let mut names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
    names.sort();
    assert_eq!(names, vec!["nginx", "worker"]);
    assert_eq!(client.instance, services.iter().find(|s| s.name == "worker").unwrap().instance);
}

#[test]
fn second_poll_of_the_same_connection_is_not_emitted() {
    let mut t = ConnTable::default();
    assert!(t.observe(&conn(ConnEvent::Existing, "10.0.0.1:51234", "10.0.0.2:80")));
    assert!(!t.observe(&conn(ConnEvent::Existing, "10.0.0.1:51234", "10.0.0.2:80")));
}

#[test]
fn existing_after_open_is_suppressed_and_close_frees_the_tuple() {
    let mut t = ConnTable::default();
    assert!(t.observe(&conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80")));
    assert!(!t.observe(&conn(ConnEvent::Existing, "10.0.0.1:51234", "10.0.0.2:80")));
    assert!(t.observe(&conn(ConnEvent::Close, "10.0.0.1:51234", "10.0.0.2:80")));
    assert!(t.observe(&conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80"))); // address reuse after close
}

#[test]
fn same_addresses_in_two_namespaces_are_two_connections() {
    let mut t = ConnTable::default();
    let a = conn(ConnEvent::Existing, "10.0.0.1:51234", "10.0.0.2:80");
    let mut b = a.clone();
    b.netns = 4026532001;
    assert!(t.observe(&a) && t.observe(&b));
}

#[test]
fn failed_events_always_pass_and_hold_nothing() {
    let mut t = ConnTable::default();
    assert!(t.observe(&conn(ConnEvent::Failed, "10.0.0.1:51234", "10.0.0.2:80")));
    assert!(t.observe(&conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80")));
    assert_eq!(t.len(), 1);
}

#[test]
fn connections_that_vanished_between_polls_are_forgotten() {
    let mut t = ConnTable::default();
    let a = conn(ConnEvent::Existing, "10.0.0.1:51234", "10.0.0.2:80");
    let b = conn(ConnEvent::Existing, "10.0.0.1:51235", "10.0.0.2:80");
    t.observe(&a);
    t.observe(&b);
    t.retain_polled(std::slice::from_ref(&a)); // b is gone from /proc
    assert_eq!(t.len(), 1);
    assert!(t.observe(&b));
}

#[test]
fn output_rotates_at_the_size_cap_and_keeps_one_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut out = Output::open(dir.path(), 1024 * 1024).unwrap();
    let record = Record::Conn(conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80"));
    let line_len = serde_json::to_string(&record).unwrap().len() + 1;
    for _ in 0..(5 * 1024 * 1024 / line_len / 2) {
        out.write(&record); // about 2.5 MB in total
    }
    out.flush();
    let mut names: Vec<String> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, vec!["records.jsonl", "records.jsonl.1"]);
    assert!(fs::metadata(dir.path().join("records.jsonl.1")).unwrap().len() <= 1024 * 1024 + line_len as u64);
    assert_eq!(out.dropped(), 0);
}

#[test]
fn failed_write_is_counted_not_fatal() {
    // /dev/full accepts the open and fails every write
    let mut out = Output::to_file(fs::OpenOptions::new().write(true).open("/dev/full").unwrap());
    let record = Record::Conn(conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80"));
    for _ in 0..3 {
        out.write(&record);
        out.flush();
    }
    assert!(out.dropped() >= 3, "dropped {}", out.dropped());
}

#[test]
fn written_lines_parse_back_as_records() {
    let dir = tempfile::tempdir().unwrap();
    let mut out = Output::open(dir.path(), 1024 * 1024).unwrap();
    out.write(&Record::Conn(conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80")));
    out.flush();
    let text = fs::read_to_string(dir.path().join("records.jsonl")).unwrap();
    assert!(matches!(serde_json::from_str::<Record>(text.trim()).unwrap(), Record::Conn(c) if c.event == ConnEvent::Open));
}

mod hold {
    use super::{conn, sa};
    use infr_agent::existing::Hold;
    use infr_model::{ConnEvent, ResolvedBy};

    #[test]
    fn record_resolved_on_a_later_attempt_is_released_once_with_its_backend() {
        let mut hold = Hold::new(8, 3);
        assert!(hold.push(conn(ConnEvent::Existing, "10.42.0.5:40000", "10.43.0.10:80")).is_none());
        // first retry: still unknown
        assert!(hold.retry(|_| false).is_empty());
        // second retry: the translation is now known
        let out = hold.retry(|r| {
            r.resolved = Some(sa("10.42.1.7:7000"));
            r.resolved_by = Some(ResolvedBy::ConntrackSeed);
            true
        });
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].resolved, Some(sa("10.42.1.7:7000")));
        assert!(hold.is_empty());
        assert!(hold.retry(|_| true).is_empty(), "a released record is not released again");
    }

    #[test]
    fn record_that_never_resolves_is_released_unresolved_after_the_last_attempt() {
        let mut hold = Hold::new(8, 3);
        hold.push(conn(ConnEvent::Existing, "10.42.0.5:40000", "10.0.0.9:443"));
        assert!(hold.retry(|_| false).is_empty());
        assert!(hold.retry(|_| false).is_empty());
        let out = hold.retry(|_| false);
        assert_eq!((out.len(), out[0].resolved), (1, None));
    }

    #[test]
    fn a_full_hold_passes_the_record_straight_through() {
        let mut hold = Hold::new(1, 3);
        assert!(hold.push(conn(ConnEvent::Existing, "10.42.0.5:40000", "10.43.0.10:80")).is_none());
        let passed = hold.push(conn(ConnEvent::Existing, "10.42.0.5:40001", "10.43.0.10:80"));
        assert_eq!(passed.unwrap().local, sa("10.42.0.5:40001"));
    }

    #[test]
    fn drain_releases_everything_at_shutdown() {
        let mut hold = Hold::new(8, 3);
        hold.push(conn(ConnEvent::Existing, "10.42.0.5:40000", "10.43.0.10:80"));
        assert_eq!(hold.drain().len(), 1);
        assert!(hold.is_empty());
    }
}

#[test]
fn seed_can_be_refreshed_in_place() {
    use infr_agent::resolve::{ConnKey, PeerResolver, SeedResolver};
    let seed = SeedResolver::from_text("");
    let key = ConnKey { netns: 1, local: sa("10.42.0.5:40000"), remote: sa("10.43.0.10:80"), requested: None };
    assert!(seed.resolve(&key).is_empty());
    seed.replace_from_text("ipv4     2 tcp      6 86399 ESTABLISHED src=10.42.0.5 dst=10.43.0.10 sport=40000 dport=80 src=10.42.1.7 dst=10.42.0.5 sport=7000 dport=40000 [ASSURED] mark=0 zone=0 use=2\n");
    assert_eq!(seed.resolve(&key)[0].backend, sa("10.42.1.7:7000"));
}

mod output_safety {
    use super::*;
    use infr_agent::output::write_new_file;
    use std::os::unix::fs::symlink;

    #[test]
    fn record_file_that_is_a_symlink_is_refused_and_its_target_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let victim = tmp.path().join("victim.log");
        fs::write(&victim, "keep me\n").unwrap();
        symlink(&victim, state.join("records.jsonl")).unwrap();
        assert!(Output::open(&state, 1024).is_err(), "a symlinked record file must not be opened");
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
    }

    #[test]
    fn record_file_that_is_a_fifo_is_refused_without_hanging() {
        let tmp = tempfile::tempdir().unwrap();
        let c = std::ffi::CString::new(tmp.path().join("records.jsonl").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        assert!(Output::open(tmp.path(), 1024).is_err());
    }

    #[test]
    fn dump_file_is_never_written_through_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        fs::write(&victim, "keep me").unwrap();
        let dir = tmp.path().join("raw");
        fs::create_dir_all(&dir).unwrap();
        symlink(&victim, dir.join("000001-type6.bin")).unwrap();
        assert!(write_new_file(&dir, "000001-type6.bin", b"event").is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me");
        write_new_file(&dir, "000002-type6.bin", b"event").unwrap();
        assert_eq!(fs::read(dir.join("000002-type6.bin")).unwrap(), b"event");
    }

    #[test]
    fn when_rotation_fails_the_file_stays_under_its_cap_and_records_are_counted_as_dropped() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("records.jsonl.1/occupied")).unwrap(); // a rename onto this fails
        let record = Record::Conn(conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80"));
        let line_len = serde_json::to_string(&record).unwrap().len() as u64 + 1;
        let cap = line_len * 4;
        let mut out = Output::open(dir.path(), cap).unwrap();
        for _ in 0..10 {
            out.write(&record);
        }
        out.flush();
        assert!(fs::metadata(dir.path().join("records.jsonl")).unwrap().len() <= cap);
        assert_eq!(out.dropped(), 6);
    }
}

mod inherited_sockets {
    use super::*;

    #[test]
    fn accepted_socket_held_by_a_process_without_the_listener_is_still_a_server_side() {
        // A session process keeps the accepted connection and has closed its copy of the listener,
        // as sshd's per-session children do. The listener lives in another process of the namespace.
        let t = Tree::new();
        t.add(&Proc::new(201, "/usr/sbin/sshd", "/system.slice/ssh.service").sock(listen("0.0.0.0", 22, 2201)));
        t.add(&Proc::new(202, "/usr/sbin/sshd", "/system.slice/ssh.service").sock(established("10.77.0.12:22", "10.77.0.50:50000", 2202)));
        let (_, conns) = existing_connections(&t.root(), &host(), 7);
        let session = conns.iter().find(|r| r.pid == 202).unwrap();
        assert_eq!(session.role, Role::Server, "an inbound connection must not be turned around");
    }

    #[test]
    fn listener_in_another_network_namespace_does_not_make_a_connection_inbound() {
        let t = Tree::new();
        t.add(&Proc::new(201, "/usr/sbin/sshd", "/system.slice/ssh.service").sock(listen("0.0.0.0", 22, 2201)));
        t.add(&Proc::new(203, "/usr/bin/worker", "/kubepods.slice/pod1/cri-containerd-abc.scope").netns(4026532999).sock(established("10.77.0.12:22", "10.77.0.50:50000", 2203)));
        let (_, conns) = existing_connections(&t.root(), &host(), 7);
        assert_eq!(conns.iter().find(|r| r.pid == 203).unwrap().role, Role::Client);
    }
}

mod process_cache {
    use infr_agent::proc_cache::ProcCache;

    #[test]
    fn first_sight_of_an_incarnation_is_reported_once() {
        let mut c = ProcCache::new(8);
        assert!(c.note(10, 111));
        assert!(!c.note(10, 111));
        assert!(c.note(10, 222), "the same PID with a new start time is a new process");
        assert_eq!(c.start_of(10), Some(222));
    }

    #[test]
    fn cache_never_grows_past_its_limit_whatever_path_fills_it() {
        let mut c = ProcCache::new(4);
        for pid in 0..100 {
            c.note(pid, 1);
            assert!(c.len() <= 4, "{} entries", c.len());
        }
        assert_eq!(c.start_of(99), Some(1));
    }
}

mod state_files_and_connection_tracking {
    use super::*;
    use infr_agent::output::dir_inside;
    use std::os::unix::fs::symlink;

    #[test]
    fn record_file_with_a_second_name_elsewhere_is_refused() {
        // A hard link gives a file outside the state directory the same contents as the record file.
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let victim = tmp.path().join("victim.log");
        fs::write(&victim, "keep me\n").unwrap();
        fs::hard_link(&victim, state.join("records.jsonl")).unwrap();
        assert!(Output::open(&state, 1024).is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
    }

    #[test]
    fn a_directory_for_dumps_is_made_inside_the_state_directory_or_not_at_all() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        // A symlink planted under the name the agent is about to use.
        symlink(&elsewhere, state.join("undecoded")).unwrap();
        assert!(dir_inside(&state, "undecoded").is_err());
        let made = dir_inside(&state, "raw").unwrap();
        assert!(made.is_dir() && made.starts_with(&state));
        assert_eq!(dir_inside(&state, "raw").unwrap(), made, "an existing real directory is fine");
        assert!(dir_inside(&state, "../escape").is_err());
    }

    #[test]
    fn a_connection_found_at_startup_and_then_announced_by_the_kernel_is_written_once() {
        // The handshake finished after the programs attached and before the first scan of /proc.
        // The scan reports it as existing, and its queued open arrives right after.
        let mut t = ConnTable::default();
        assert!(t.observe(&conn(ConnEvent::Existing, "10.0.0.1:51234", "10.0.0.2:80")));
        assert!(!t.observe(&conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80")), "the same connection, reported a second time");
        // A second open on the same addresses with no close between is a new connection whose
        // predecessor's close was lost. It is written.
        assert!(t.observe(&conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80")));
        assert!(t.observe(&conn(ConnEvent::Close, "10.0.0.1:51234", "10.0.0.2:80")));
        assert!(t.observe(&conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80")));
    }

    #[test]
    fn the_table_of_open_connections_is_bounded() {
        // Closes can be lost, and nothing else removes an entry while the kernel programs run.
        let mut t = ConnTable::with_limit(100);
        for port in 0..1_000u16 {
            t.observe(&conn(ConnEvent::Open, &format!("10.0.0.1:{}", 10_000 + port), "10.0.0.2:80"));
            assert!(t.len() <= 100);
        }
        assert!(t.forgotten() > 0);
    }
}

#[test]
fn a_second_bounded_file_can_sit_beside_the_record_file() {
    use infr_agent::output::STATS_FILE_NAME;
    let dir = tempfile::tempdir().unwrap();
    let record = Record::Conn(conn(ConnEvent::Open, "10.0.0.1:51234", "10.0.0.2:80"));
    let line_len = serde_json::to_string(&record).unwrap().len() as u64 + 1;
    let mut records = Output::open(dir.path(), 1024 * 1024).unwrap();
    let mut stats = Output::open_named(dir.path(), STATS_FILE_NAME, line_len * 3).unwrap();
    records.write(&record);
    for _ in 0..7 {
        stats.write(&record);
    }
    records.flush();
    stats.flush();
    // Each file rotates under its own name and its own cap, and neither touches the other.
    assert_eq!(fs::metadata(dir.path().join("records.jsonl")).unwrap().len(), line_len);
    assert!(fs::metadata(dir.path().join("stats.jsonl")).unwrap().len() <= line_len * 3);
    assert!(dir.path().join("stats.jsonl.1").exists() && !dir.path().join("records.jsonl.1").exists());
    assert_eq!((records.dropped(), stats.dropped()), (0, 0));
}
