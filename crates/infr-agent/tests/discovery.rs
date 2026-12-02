mod common;

use common::*;
use infr_agent::discovery::*;
use infr_model::{NameRule, SockAddr};

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

/// The fixture fleet used by every test.
fn tree() -> Tree {
    let t = Tree::new();
    t.add(&Proc::new(101, "/usr/bin/java", "/system.slice/billing-app.service")
        .env("OTEL_SERVICE_NAME", "billing")
        .sock(listen("::", 9000, 1101)));
    t.add(&Proc::new(102, "/usr/sbin/nginx", "/system.slice/nginx.service")
        .sock(listen("0.0.0.0", 80, 1102))
        .sock(established("10.77.0.12:80", "10.77.0.11:40000", 1202)));
    t.add(&Proc::new(103, "/app/server", "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod1234.slice/cri-containerd-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope")
        .env("HOSTNAME", "checkout-7d9f8b6c5d-x2x4q")
        .k8s("shop")
        .netns(4026532001)
        .sock(listen("0.0.0.0", 7000, 1103)));
    t.add(&Proc::new(104, "/usr/bin/redis-server", "/user.slice/user-0.slice/session-3.scope")
        .sock(listen("127.0.0.1", 6379, 1104))
        .sock(established("10.77.0.12:51234", "10.77.0.13:7003", 1204)));
    t.add_vanished(105);
    t.add(&Proc::new(106, "/usr/bin/secretd", "/system.slice/secretd.service").netns(4026532999).sock(listen("0.0.0.0", 9100, 1106)));
    t.add(&Proc::new(107, "/root/infr-lab", "/system.slice/front.service").sock(listen("10.77.0.12", 7001, 1107)));
    t.add(&Proc::new(108, "/root/infr-lab", "/system.slice/mid.service").sock(listen("10.77.0.12", 7002, 1108)));
    t.add(&Proc::new(109, "/root/infr-lab", "/system.slice/driver.service")
        .sock(established("10.77.0.12:40100", "10.77.0.12:7001", 1109)));
    t.deny(106, "net/tcp");
    t
}

fn assert_named(pid: u32, name: &str, namespace: &str, rule: NameRule, source: &str) {
    let t = tree();
    let p = read_proc(&t.root(), pid).unwrap();
    assert_eq!(name_service(&p), (name.to_string(), namespace.to_string(), rule, source.to_string()));
}

fn find(scan: Scan, pid: u32) -> infr_model::ServiceRecord {
    scan.services.into_iter().find(|r| r.pid == pid).unwrap_or_else(|| panic!("pid {pid} not in scan"))
}

#[test]
fn otel_env_wins_over_unit() {
    assert_named(101, "billing", "-", NameRule::AppPublished, "env:OTEL_SERVICE_NAME");
}

#[test]
fn otel_resource_attributes_name_the_service() {
    let t = Tree::new();
    t.add(&Proc::new(201, "/usr/bin/java", "/system.slice/x.service")
        .env("OTEL_RESOURCE_ATTRIBUTES", "deployment.environment=prod,service.name=ledger,team=pay"));
    let p = read_proc(&t.root(), 201).unwrap();
    assert_eq!(name_service(&p), ("ledger".into(), "-".into(), NameRule::AppPublished, "env:OTEL_RESOURCE_ATTRIBUTES".into()));
}

#[test]
fn systemd_unit_names_service() {
    assert_named(102, "nginx", "-", NameRule::Workload, "systemd:unit");
}

#[test]
fn deployment_pod_suffix_stripped() {
    assert_named(103, "checkout", "shop", NameRule::Workload, "k8s:hostname");
}

#[test]
fn daemonset_and_statefulset_suffixes_are_stripped_and_plain_words_are_kept() {
    assert_eq!(strip_pod_suffix("node-exporter-x7k2q"), "node-exporter");
    assert_eq!(strip_pod_suffix("postgres-0"), "postgres");
    assert_eq!(strip_pod_suffix("redis-cache"), "redis-cache");
    assert_eq!(strip_pod_suffix("checkout-7d9f8b6c5d-x2x4q"), "checkout");
}

#[test]
fn falls_back_to_executable() {
    assert_named(104, "redis-server", "-", NameRule::Executable, "proc:exe");
}

#[test]
fn same_executable_in_two_units_gets_two_names() {
    assert_named(107, "front", "-", NameRule::Workload, "systemd:unit");
    assert_named(108, "mid", "-", NameRule::Workload, "systemd:unit");
}

#[test]
fn vanished_process_is_skipped() {
    let t = tree();
    assert!(matches!(read_proc(&t.root(), 105), Err(ProcError::Vanished)));
    assert!(scan(&t.root(), &host(), 0).services.iter().all(|r| r.pid != 105));
}

#[test]
fn unreadable_net_namespace_is_counted_not_fatal() {
    if is_root() {
        return; // root reads through file modes, so the fixture cannot deny it
    }
    let t = tree();
    let s = scan(&t.root(), &host(), 0);
    assert_eq!(s.denied, 1);
    assert!(s.services.iter().all(|r| r.pid != 106));
    assert!(matches!(read_proc(&t.root(), 106), Err(ProcError::Denied(_))));
}

#[test]
fn scan_returns_exactly_the_readable_listeners() {
    let t = tree();
    let mut pids: Vec<u32> = scan(&t.root(), &host(), 0).services.iter().map(|r| r.pid).collect();
    pids.sort();
    assert_eq!(pids, vec![101, 102, 103, 104, 107, 108]);
}

#[test]
fn wildcard_ipv4_listen_expands_to_local_addresses() {
    let t = tree();
    let r = find(scan(&t.root(), &host(), 0), 102);
    assert_eq!(r.listen, vec![sa("10.77.0.12:80"), sa("127.0.0.1:80")]);
}

#[test]
fn wildcard_ipv6_listen_expands_to_both_families() {
    let t = tree();
    let r = find(scan(&t.root(), &host(), 0), 101);
    assert!(r.listen.contains(&sa("10.77.0.12:9000")));
    assert!(r.listen.contains(&sa("[fd77::12]:9000")));
    assert!(r.listen.iter().all(|a| !a.ip.to_string().starts_with("fe80")), "link-local addresses are not join keys");
}

#[test]
fn specific_listen_address_is_kept_as_is() {
    let t = tree();
    assert_eq!(find(scan(&t.root(), &host(), 0), 104).listen, vec![sa("127.0.0.1:6379")]);
}

#[test]
fn established_sockets_are_not_listeners() {
    let t = tree();
    let p = read_proc(&t.root(), 102).unwrap();
    assert_eq!(p.listen.len(), 2);
    assert_eq!(p.established, vec![(sa("10.77.0.12:80"), sa("10.77.0.11:40000"))]);
}

#[test]
fn record_carries_identity_and_provenance() {
    let t = tree();
    let r = find(scan(&t.root(), &host(), 42), 103);
    assert_eq!((r.ts_ns, r.scope.as_str(), r.namespace.as_str(), r.name.as_str()), (42, "default", "shop", "checkout"));
    assert_eq!((r.start_ticks, r.netns, r.boot_id.as_str()), (1103, 4026532001, BOOT_ID));
    assert_eq!(r.container_id.as_deref(), Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"));
    assert_eq!(r.service, infr_model::EntityId::from_key(infr_model::EntityKind::Service, &infr_model::service_key("default", "shop", "checkout")));
    assert_eq!(r.instance, infr_model::EntityId::from_key(infr_model::EntityKind::Instance, &infr_model::instance_key(MACHINE_ID, BOOT_ID, 103, 1103)));
    assert_eq!(r.exited_ts_ns, None);
}

#[test]
fn comm_with_spaces_and_parentheses_does_not_break_the_start_time() {
    let t = Tree::new();
    t.add(&Proc::new(301, "/usr/bin/weird", "/system.slice/weird.service").comm("we (ir) d"));
    assert_eq!(read_proc(&t.root(), 301).unwrap().start_ticks, 1301);
}

#[test]
fn process_without_listener_is_described_but_not_scanned() {
    let t = tree();
    assert!(scan(&t.root(), &host(), 0).services.iter().all(|r| r.pid != 109));
    let r = describe(&t.root(), &host(), 109, 0).unwrap();
    assert_eq!((r.name.as_str(), r.listen.len()), ("driver", 0));
}

#[test]
fn gone_process_is_named_from_kernel_comm() {
    let r = describe_from_kernel(&host(), 4242, 918273, HOST_NETNS, "curl", 7);
    assert_eq!((r.name.as_str(), r.name_source.as_str(), r.name_rule), ("curl", "kernel:comm", NameRule::Executable));
    assert_eq!(r.instance, infr_model::EntityId::from_key(infr_model::EntityKind::Instance, &infr_model::instance_key(MACHINE_ID, BOOT_ID, 4242, 918273)));
    assert!(r.listen.is_empty());
}

mod hostile_container {
    use super::*;
    use std::fs;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::fs::symlink;

    const NS_FILE: &str = "root/var/run/secrets/kubernetes.io/serviceaccount/namespace";

    /// A pod process whose service-account directory exists and whose namespace file is absent, for a test to plant.
    fn pod(t: &Tree) -> std::path::PathBuf {
        t.add(&Proc::new(501, "/app/server", "/kubepods.slice/pod9/cri-containerd-abc.scope").env("HOSTNAME", "api-0").k8s("shop").sock(listen("0.0.0.0", 7000, 1501)));
        let file = t.path(501).join(NS_FILE);
        fs::remove_file(&file).unwrap();
        file
    }

    #[test]
    fn namespace_symlink_pointing_out_of_the_container_is_not_followed() {
        // The container controls this path. An absolute symlink in it must not be resolved against the agent's own root.
        let t = Tree::new();
        let file = pod(&t);
        let host_file = t.path(501).parent().unwrap().join("host-secret");
        fs::write(&host_file, "stolen").unwrap();
        symlink(&host_file, &file).unwrap();
        let p = read_proc(&t.root(), 501).unwrap();
        assert_eq!(p.k8s_namespace, None, "host file contents must not become the namespace");
    }

    #[test]
    fn namespace_symlink_that_stays_inside_the_container_still_works() {
        let t = Tree::new();
        let file = pod(&t);
        fs::write(t.path(501).join("root/real-namespace"), "shop").unwrap();
        symlink("/real-namespace", &file).unwrap(); // absolute inside the container's own root
        assert_eq!(read_proc(&t.root(), 501).unwrap().k8s_namespace.as_deref(), Some("shop"));
    }

    #[test]
    fn oversized_namespace_file_is_ignored() {
        let t = Tree::new();
        let file = pod(&t);
        fs::write(&file, "x".repeat(10_000)).unwrap();
        assert_eq!(read_proc(&t.root(), 501).unwrap().k8s_namespace, None);
    }

    #[test]
    fn fifo_in_place_of_the_namespace_file_does_not_hang_the_agent() {
        let t = Tree::new();
        let file = pod(&t);
        let c = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        // Reaching the assertion at all is the point: a blocking open of a FIFO never returns.
        assert_eq!(read_proc(&t.root(), 501).unwrap().k8s_namespace, None);
    }

    #[test]
    fn fifo_in_place_of_the_namespace_file_is_never_opened() {
        // Opening a FIFO or a device is itself an action: it wakes a writer, or allocates a terminal.
        // A writer blocked in open() stays blocked for as long as nobody opens the other end.
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let t = Tree::new();
        let file = pod(&t);
        let c = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        let woken = Arc::new(AtomicBool::new(false));
        let (flag, path) = (Arc::clone(&woken), file.clone());
        let writer = std::thread::spawn(move || {
            let _ = fs::OpenOptions::new().write(true).open(&path); // blocks until a reader opens
            flag.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(100)); // let the writer reach open()
        assert_eq!(read_proc(&t.root(), 501).unwrap().k8s_namespace, None);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let opened = woken.load(Ordering::SeqCst);
        // Release the writer whatever happened, so the test never leaves a thread behind.
        let _reader = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&file);
        writer.join().unwrap();
        assert!(!opened, "the agent opened the FIFO");
    }

    #[test]
    fn ordinary_namespace_file_is_read() {
        let t = Tree::new();
        let file = pod(&t);
        fs::write(&file, "shop\n").unwrap();
        assert_eq!(read_proc(&t.root(), 501).unwrap().k8s_namespace.as_deref(), Some("shop"));
    }
}
