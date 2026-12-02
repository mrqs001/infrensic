//! Processes retain their workload identity across scans, renames and replacements.

use infr_model::v2::*;
use infr_resolve::testkit::*;
use infr_resolve::*;
use infr_resolve::testkit::graph;

fn at(stored: &[Stored], v: u64, k: u64) -> Graph {
    graph(&Evidence { records: stored, associations: &[] }, v, k, &Rules::default())
}

fn now(stored: &[Stored], v: u64) -> Graph {
    at(stored, v, u64::MAX)
}

fn names(g: &Graph) -> Vec<(WorkloadKind, String, String)> {
    g.workloads.iter().map(|w| (w.key.kind, w.key.namespace.clone(), w.key.name.clone())).collect()
}

fn pids(w: &Workload) -> Vec<(u32, Presence)> {
    w.members.iter().map(|m| (m.process.pid, m.presence)).collect()
}

#[test]
fn a_replaced_pod_is_the_same_workload_with_an_overlap_a_proven_gap_or_an_unseen_handoff() {
    // Overlap: the new pod is up before the old one goes.
    let mut h = Host::new(1);
    let old = h.contained(100, 1, "/app/server", &cid('a'), true);
    let new = h.contained(200, 15, "/app/server", &cid('b'), true);
    h.at(10.0).scan();
    h.see(h.pod_container(&cid('a'), "backend-674bd58cc-h7q2p", "orchard", "backend"));
    h.see(old.clone());
    h.at(20.0).scan();
    h.see(h.pod_container(&cid('b'), "backend-674bd58cc-m9w4r", "orchard", "backend"));
    h.see(new.clone());
    h.at(30.0).scan();
    h.unsee(&old, 2);
    h.at(40.0).scan();
    let stored = deliver(h.records());
    let g = now(&stored, h.wall(18.0));
    assert_eq!(names(&g), vec![(WorkloadKind::K8s, "orchard".to_string(), "backend".to_string())]);
    assert_eq!(pids(&g.workloads[0]), vec![(100, Presence::Present), (200, Presence::Present)]);
    assert_eq!((g.workloads[0].certainty, &*g.workloads[0].basis), (Certainty::Inferred, "pod-name"));
    assert_eq!(pids(&now(&stored, h.wall(35.0)).workloads[0]), vec![(200, Presence::Present)]);

    // A gap that complete scans prove: the old pod is gone at 20 s, the new one starts at 25 s.
    let mut h = Host::new(1);
    let old = h.contained(100, 1, "/app/server", &cid('a'), true);
    h.at(10.0).scan();
    h.see(h.pod_container(&cid('a'), "backend-674bd58cc-h7q2p", "orchard", "backend"));
    h.see(old.clone());
    h.at(20.0).scan();
    h.unsee(&old, 1);
    h.at(30.0).scan();
    h.see(h.pod_container(&cid('b'), "backend-674bd58cc-m9w4r", "orchard", "backend"));
    h.see(h.contained(200, 25, "/app/server", &cid('b'), true));
    h.at(40.0).scan();
    let stored = deliver(h.records());
    assert!(now(&stored, h.wall(22.0)).workloads.is_empty(), "between the scan that missed the old pod and the start of the new one, nothing ran");
    assert_eq!(pids(&now(&stored, h.wall(27.0)).workloads[0]), vec![(200, Presence::Present)]);

    // A handoff no scan saw: one scan has the old pod, the next has the new one.
    let mut h = Host::new(1);
    let old = h.contained(100, 1, "/app/server", &cid('a'), true);
    h.at(10.0).scan();
    h.see(h.pod_container(&cid('a'), "backend-674bd58cc-h7q2p", "orchard", "backend"));
    h.see(old.clone());
    h.at(20.0).scan();
    h.unsee(&old, 1);
    h.see(h.pod_container(&cid('b'), "backend-674bd58cc-m9w4r", "orchard", "backend"));
    h.see(h.contained(200, 15, "/app/server", &cid('b'), true));
    h.at(30.0).scan();
    let stored = deliver(h.records());
    assert_eq!(pids(&now(&stored, h.wall(12.0)).workloads[0]), vec![(100, Presence::Maybe)], "the old pod ended somewhere before the second scan");
    assert_eq!(pids(&now(&stored, h.wall(17.0)).workloads[0]), vec![(100, Presence::Maybe), (200, Presence::Present)]);
}

#[test]
fn a_reused_pid_is_two_processes_within_a_boot_and_across_one() {
    let mut h = Host::new(1);
    let first = h.process(100, 1, "/usr/bin/alpha", "/system.slice/alpha.service");
    h.at(10.0).scan();
    h.see(first.clone());
    h.at(20.0).scan();
    h.unsee(&first, 1);
    // The same PID again, for another program, started at 25 s.
    h.at(30.0).scan();
    h.see(h.process(100, 25, "/usr/bin/beta", "/system.slice/beta.service"));
    h.at(40.0).scan();
    let stored = deliver(h.records());
    assert_eq!(names(&now(&stored, h.wall(5.0))), vec![(WorkloadKind::Unit, "-".to_string(), "alpha.service".to_string())]);
    assert!(now(&stored, h.wall(22.0)).workloads.is_empty());
    assert_eq!(names(&now(&stored, h.wall(35.0))), vec![(WorkloadKind::Unit, "-".to_string(), "beta.service".to_string())]);

    // After a reboot the same PID and the same start tick are still another process.
    let mut h = Host::new(1);
    let before = h.process(100, 1, "/usr/bin/alpha", "/system.slice/alpha.service");
    h.at(10.0).scan();
    h.see(before.clone());
    h.at(20.0).scan();
    h.reboot(100.0);
    let after = h.process(100, 1, "/usr/bin/alpha", "/system.slice/alpha.service");
    assert_ne!(before.id(h.producer, h.epoch), after.id(h.producer, h.epoch));
    h.at(10.0).scan();
    h.see(after);
    h.at(20.0).scan();
    let stored = deliver(h.records());
    let g = now(&stored, T0 + 115 * S);
    assert_eq!(g.workloads.len(), 1);
    assert_eq!(g.workloads[0].members.len(), 1, "one process, the one of the second boot");
    assert_eq!(g.workloads[0].members[0].process.boot_id, "boot-1-2");
}

/// Two hosts, each with a kubelet and a `backend` pod.
fn two_nodes() -> (Host, Host, Vec<Stored>) {
    let (mut a, mut b) = (Host::new(1), Host::new(2));
    for (h, pid, id, pod) in [(&mut a, 100, 'a', "backend-674bd58cc-h7q2p"), (&mut b, 200, 'b', "backend-674bd58cc-m9w4r")] {
        h.at(10.0).scan();
        h.see(h.pod_container(&cid(id), pod, "shop", "backend"));
        h.see(h.contained(pid, 1, "/app/server", &cid(id), true));
        h.at(20.0).scan();
    }
    let mut records = a.records();
    records.extend(b.records());
    let stored = deliver(records);
    (a, b, stored)
}

#[test]
fn two_kubelets_with_a_backend_each_are_two_workloads_until_the_server_is_told_they_are_one_cluster() {
    let (a, b, stored) = two_nodes();
    let v = a.wall(15.0);
    let apart = now(&stored, v);
    assert_eq!(apart.workloads.len(), 2);
    assert_eq!(apart.workloads.iter().map(|w| w.key.authority.clone()).collect::<Vec<_>>(), vec![format!("host:{}", a.producer), format!("host:{}", b.producer)]);

    // Stored later, as evidence of its own: these two producers are one cluster.
    let told_at = stored.len() as u64 + 1;
    let association = [Association { k: told_at, cluster: "lab".into(), producers: vec![a.producer, b.producer] }];
    let with = |k: u64| graph(&Evidence { records: &stored, associations: &association }, v, k, &Rules::default());
    let joined = with(told_at);
    assert_eq!(joined.workloads.len(), 1);
    assert_eq!((joined.workloads[0].key.authority.as_str(), joined.workloads[0].members.len()), ("cluster:lab", 2));
    assert_eq!(with(told_at - 1), apart, "what was known before the association is unchanged by it");
}

#[test]
fn a_container_described_one_scan_late_groups_the_process_then_and_not_in_what_was_known_before() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.contained(100, 1, "/usr/sbin/nginx", &cid('a'), true));
    h.at(20.0).scan();
    h.see(h.pod_container(&cid('a'), "web-ui-5c8bb4d77-r8q2j", "orchard", "static"));
    h.at(30.0).scan();
    let stored = deliver(h.records());
    let v = h.wall(15.0);

    // The process and its scan's record have arrived. The container's description has not.
    let before = at(&stored, h.wall(10.02), 2);
    assert_eq!(names(&before), vec![(WorkloadKind::Unidentified, "-".to_string(), format!("container:{}", cid('a')))], "known by its whole ID, which a display may shorten");
    assert_eq!((before.workloads[0].certainty, pids(&before.workloads[0])), (Certainty::Unknown, vec![(100, Presence::Present)]));

    let after = now(&stored, v);
    assert_eq!(names(&after), vec![(WorkloadKind::K8s, "orchard".to_string(), "web-ui".to_string())]);
    assert_eq!(pids(&after.workloads[0]), vec![(100, Presence::Present)], "one process throughout");
}

#[test]
fn a_second_container_in_a_pod_changes_nothing_about_the_workload() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.pod_container(&cid('a'), "web-ui-5c8bb4d77-r8q2j", "orchard", "frontend"));
    h.see(h.contained(100, 1, "/usr/bin/node", &cid('a'), true));
    h.at(20.0).scan();
    let alone = now(&deliver(h.records()), h.wall(15.0));
    // A sidecar is added to the same pod.
    h.at(30.0).scan();
    h.see(h.pod_container(&cid('b'), "web-ui-5c8bb4d77-r8q2j", "orchard", "static"));
    h.see(h.contained(200, 25, "/usr/sbin/nginx", &cid('b'), true));
    h.at(40.0).scan();
    let both = now(&deliver(h.records()), h.wall(35.0));
    assert_eq!(both.workloads.len(), 1);
    assert_eq!(both.workloads[0].key, alone.workloads[0].key);
    assert_eq!(both.workloads[0].members.iter().map(|m| m.container.as_deref()).collect::<Vec<_>>(), vec![Some("frontend"), Some("static")]);
}

#[test]
fn units_are_told_apart_by_their_full_name_and_their_manager() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/postgres", "/system.slice/system-db.slice/db@blue.service"));
    h.see(h.process(200, 1, "/usr/bin/postgres", "/system.slice/system-db.slice/db@green.service"));
    h.see(h.process(300, 1, "/usr/bin/worker", "/system.slice/worker.service"));
    h.see(h.process(400, 1, "/usr/bin/worker", "/user.slice/user-1000.slice/user@1000.service/app.slice/worker.service"));
    // A child the service put in a cgroup of its own, under its unit.
    h.see(h.process(500, 2, "/usr/bin/worker", "/system.slice/worker.service/workers/a"));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(
        names(&g),
        vec![
            (WorkloadKind::Unit, "-".to_string(), "db@blue.service".to_string()),
            (WorkloadKind::Unit, "-".to_string(), "db@green.service".to_string()),
            (WorkloadKind::Unit, "-".to_string(), "worker.service".to_string()),
            (WorkloadKind::Unit, "user:1000".to_string(), "worker.service".to_string()),
        ]
    );
    assert_eq!(pids(&g.workloads[2]).iter().map(|(pid, _)| *pid).collect::<Vec<_>>(), vec![300, 500]);
    assert!(g.workloads.iter().all(|w| w.certainty == Certainty::Exact));
}

#[test]
fn a_units_redis_and_a_pods_redis_are_two_workloads() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/redis-server", "/system.slice/redis-server.service"));
    h.see(h.pod_container(&cid('a'), "worker-cache-84bdc5576b-p4q8m", "jobs", "redis"));
    h.see(h.contained(200, 1, "/usr/local/bin/redis-server", &cid('a'), true));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::K8s, "jobs".to_string(), "worker-cache".to_string()), (WorkloadKind::Unit, "-".to_string(), "redis-server.service".to_string())]);
}

#[test]
fn a_renamed_container_keeps_its_process_and_a_recreated_one_keeps_its_name() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.docker_container(&cid('a'), "web", None));
    h.see(h.contained(100, 1, "/usr/bin/caddy", &cid('a'), false));
    // Renamed while running: the same container ID, another name.
    h.at(20.0).scan();
    h.see(h.docker_container(&cid('a'), "web-old", None));
    h.at(30.0).scan();
    let stored = deliver(h.records());
    let (before, after) = (now(&stored, h.wall(15.0)), now(&stored, h.wall(25.0)));
    assert_eq!(names(&before), vec![(WorkloadKind::Container, "-".to_string(), "web".to_string())]);
    assert_eq!(names(&after), vec![(WorkloadKind::Container, "-".to_string(), "web-old".to_string())]);
    assert_eq!(before.workloads[0].members[0].process, after.workloads[0].members[0].process, "the process did not restart");
    // Renamed somewhere between the scan at 10 s and the one at 20 s. At 15 s it was one name
    // or the other, and the answer says it is giving the last one seen.
    assert_eq!(before.workloads[0].certainty, Certainty::Inferred);
    assert_eq!(after.workloads[0].certainty, Certainty::Exact, "seen with this name at 20 s and nothing different at 30 s");

    // Removed and created again with the same name: another container, the same workload.
    let mut h = Host::new(1);
    let first = h.contained(100, 1, "/usr/bin/caddy", &cid('a'), false);
    h.at(10.0).scan();
    h.see(h.docker_container(&cid('a'), "web", None));
    h.see(first.clone());
    h.at(20.0).scan();
    h.unsee(&first, 1);
    h.see(h.docker_container(&cid('b'), "web", None));
    h.see(h.contained(200, 18, "/usr/bin/caddy", &cid('b'), false));
    h.at(30.0).scan();
    let stored = deliver(h.records());
    let (one, two) = (now(&stored, h.wall(5.0)), now(&stored, h.wall(25.0)));
    assert_eq!(one.workloads[0].key, two.workloads[0].key);
    assert_eq!((pids(&one.workloads[0]), pids(&two.workloads[0])), (vec![(100, Presence::Present)], vec![(200, Presence::Present)]));
}

#[test]
fn compose_replicas_are_one_workload_named_by_their_service() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.docker_container(&cid('a'), "shop-web-1", Some(("shop", "web"))));
    h.see(h.contained(100, 1, "/usr/bin/caddy", &cid('a'), false));
    h.see(h.docker_container(&cid('b'), "shop-web-2", Some(("shop", "web"))));
    h.see(h.contained(200, 1, "/usr/bin/caddy", &cid('b'), false));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::Compose, "shop".to_string(), "web".to_string())]);
    assert_eq!(g.workloads[0].members.iter().map(|m| m.container.as_deref()).collect::<Vec<_>>(), vec![Some("shop-web-1"), Some("shop-web-2")]);
}

#[test]
fn two_scripts_under_one_interpreter_are_one_workload_and_the_answer_says_how_weak_that_is() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/python3", "/"));
    h.see(h.process(200, 2, "/usr/bin/python3", "/"));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::Process, "-".to_string(), "python3".to_string())]);
    assert_eq!((g.workloads[0].certainty, &*g.workloads[0].basis, g.workloads[0].members.len()), (Certainty::Inferred, "executable-name", 2));
}

#[test]
fn a_name_a_process_publishes_never_changes_which_workload_it_is() {
    let mut h = Host::new(1);
    let Object::Process(mut p) = h.process(100, 1, "/usr/bin/worker", "/system.slice/worker.service") else { unreachable!() };
    p.published = vec![Published { source: "env:OTEL_SERVICE_NAME".into(), name: "checkout".into() }];
    h.at(10.0).scan();
    h.see(Object::Process(p));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::Unit, "-".to_string(), "worker.service".to_string())]);
}

// What a process is in was seen at certain moments. Its key proves it was alive before that,
// and proves nothing about where.
#[test]
fn where_a_process_was_is_known_from_when_it_was_seen_there_and_no_earlier() {
    let mut h = Host::new(1);
    let Object::Process(moved) = h.process(100, 1, "/usr/bin/worker", "/system.slice/b.service") else { unreachable!() };
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/worker", "/system.slice/a.service"));
    h.at(20.0).scan();
    h.at(30.0).scan();
    h.see(Object::Process(moved));
    h.at(40.0).scan();
    h.at(50.0).scan();
    let stored = deliver(h.records());
    let placed = |v: f64| {
        let g = now(&stored, h.wall(v));
        (g.workloads[0].key.name.clone(), g.workloads[0].certainty, g.workloads[0].members[0].presence)
    };
    assert_eq!(placed(5.0), ("a.service".to_string(), Certainty::Inferred, Presence::Present), "alive since 1 s, and first looked at at 10 s");
    assert_eq!(placed(15.0), ("a.service".to_string(), Certainty::Exact, Presence::Present), "in a.service at 10 s and still at 20 s");
    assert_eq!(placed(25.0), ("a.service".to_string(), Certainty::Inferred, Presence::Present), "it moved somewhere between 20 s and 30 s");
    assert_eq!(placed(45.0), ("b.service".to_string(), Certainty::Exact, Presence::Present));
}

#[test]
fn a_later_run_with_a_smaller_epoch_id_does_not_rewrite_what_an_earlier_run_saw() {
    let mut h = Host::new(1);
    h.epoch = Id128(9);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/worker", "/system.slice/a.service"));
    h.at(20.0).scan();
    h.at(21.0).heartbeat();
    h.restart();
    h.epoch = Id128(1);
    h.at(40.0).scan();
    h.see(h.process(100, 1, "/usr/bin/worker", "/system.slice/b.service"));
    h.at(50.0).scan();
    let stored = deliver(h.records());
    let placed = |v: f64| now(&stored, h.wall(v)).workloads.iter().map(|w| (w.key.name.clone(), w.certainty)).collect::<Vec<_>>();
    assert_eq!(placed(15.0), vec![("a.service".to_string(), Certainty::Exact)], "the first run saw it in a.service then");
    assert_eq!(placed(30.0), vec![("a.service".to_string(), Certainty::Inferred)], "nobody was watching: the last place it was seen");
    assert_eq!(placed(45.0), vec![("b.service".to_string(), Certainty::Exact)]);
}

#[test]
fn a_cgroup_a_service_made_under_its_unit_is_that_service_whatever_it_is_called() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/worker", "/system.slice/real.service/workers/fake.service"));
    h.see(h.process(200, 1, "/usr/bin/worker", "/user.slice/user-1000.slice/user@1000.service/app.slice/real.service/fake.scope"));
    // The user's service manager itself is a unit of the system's: systemd calls this process
    // the main process of `user@1000.service`, though it sits in a scope of its own below it.
    h.see(h.process(300, 1, "/usr/lib/systemd/systemd", "/user.slice/user-1000.slice/user@1000.service/init.scope"));
    h.see(h.process(400, 1, "/usr/bin/pipewire", "/user.slice/user-1000.slice/user@1000.service"));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(
        names(&g),
        vec![
            (WorkloadKind::Unit, "-".to_string(), "real.service".to_string()),
            (WorkloadKind::Unit, "-".to_string(), "user@1000.service".to_string()),
            (WorkloadKind::Unit, "user:1000".to_string(), "real.service".to_string()),
        ]
    );
}

#[test]
fn one_container_id_in_two_stores_places_a_process_in_neither() {
    let build = || {
        let mut h = Host::new(1);
        let Object::Container(mut copy) = h.docker_container(&cid('a'), "test", None) else { unreachable!() };
        copy.key.store = "/srv/docker-copy".into();
        h.at(10.0).scan();
        h.see(h.docker_container(&cid('a'), "payments", None));
        h.see(Object::Container(copy));
        h.see(h.contained(100, 1, "/usr/bin/caddy", &cid('a'), false));
        h.at(20.0).scan();
        let v = h.wall(15.0);
        now(&deliver(h.records()), v)
    };
    let g = build();
    assert_eq!(names(&g), vec![(WorkloadKind::Unidentified, "-".to_string(), format!("container:{}", cid('a')))]);
    assert_eq!((g.workloads[0].certainty, &*g.workloads[0].basis), (Certainty::Unknown, "container-described-twice"));
    for _ in 0..20 {
        assert_eq!(build(), g, "and it is the same answer every time");
    }
}

#[test]
fn a_kubelets_container_that_docker_also_describes_is_the_pods() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.pod_container(&cid('a'), "backend-674bd58cc-h7q2p", "shop", "backend"));
    h.see(h.docker_container(&cid('a'), "k8s_backend_backend-674bd58cc-h7q2p_shop_5abc_0", None));
    h.see(h.contained(100, 1, "/app/server", &cid('a'), true));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::K8s, "shop".to_string(), "backend".to_string())]);
}

#[test]
fn two_containers_whose_ids_begin_alike_are_two() {
    let (one, two) = (format!("{}{}", "ab".repeat(8), "1".repeat(48)), format!("{}{}", "ab".repeat(8), "2".repeat(48)));
    let mut h = Host::new(1);
    let Object::Container(mut nameless) = h.docker_container(&two, "", None) else { unreachable!() };
    nameless.name = None;
    h.at(10.0).scan();
    h.see(h.contained(100, 1, "/usr/bin/a", &one, false));
    h.see(Object::Container(nameless));
    h.see(h.contained(200, 1, "/usr/bin/b", &two, false));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(g.workloads.iter().map(|w| (&*w.basis, w.members.len())).collect::<Vec<_>>(), vec![("container-not-described", 1), ("container-has-no-name", 1)]);
}

// The rule that removes a pod's generated suffix is a guess, and this is where it guesses wrong.
#[test]
fn two_deployments_whose_pod_names_reduce_to_one_are_one_workload_and_the_pods_still_tell_them_apart() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.pod_container(&cid('a'), "api-bcdfg", "shop", "api"));
    h.see(h.contained(100, 1, "/app/api", &cid('a'), true));
    // A Deployment really named `api-zzzzzzzz`.
    h.see(h.pod_container(&cid('b'), "api-zzzzzzzz-r8q2j", "shop", "api"));
    h.see(h.contained(200, 1, "/app/api", &cid('b'), true));
    h.see(h.pod_container(&cid('c'), "cache-1", "shop", "cache"));
    h.see(h.contained(300, 1, "/app/cache", &cid('c'), true));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::K8s, "shop".to_string(), "api".to_string()), (WorkloadKind::K8s, "shop".to_string(), "cache".to_string())]);
    assert!(g.workloads.iter().all(|w| w.certainty == Certainty::Inferred && w.basis == "pod-name"), "the answer says the name was derived");
    assert_eq!(g.workloads[0].members.iter().map(|m| m.pod.as_deref()).collect::<Vec<_>>(), vec![Some("api-bcdfg"), Some("api-zzzzzzzz-r8q2j")]);
}

#[test]
fn two_scripts_whose_names_the_agent_could_read_are_two_workloads() {
    let mut h = Host::new(1);
    let script = |h: &Host, pid: u32, name: &str| {
        let Object::Process(mut p) = h.process(pid, 1, "/usr/bin/python3.12", "/") else { unreachable!() };
        p.published = vec![Published { source: "argv:script".into(), name: name.into() }];
        Object::Process(p)
    };
    h.at(10.0).scan();
    h.see(script(&h, 100, "ingest.py"));
    h.see(script(&h, 200, "report.py"));
    h.see(script(&h, 300, "report.py"));
    // In a unit, the unit still names it.
    let Object::Process(mut in_unit) = h.process(400, 1, "/usr/bin/python3.12", "/system.slice/jobs.service") else { unreachable!() };
    in_unit.published = vec![Published { source: "argv:script".into(), name: "ingest.py".into() }];
    h.see(Object::Process(in_unit));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::Unit, "-".to_string(), "jobs.service".to_string()), (WorkloadKind::Process, "-".to_string(), "ingest.py".to_string()), (WorkloadKind::Process, "-".to_string(), "report.py".to_string())]);
    assert_eq!((&*g.workloads[2].basis, g.workloads[2].certainty, g.workloads[2].members.len()), ("script-name", Certainty::Inferred, 2));
}

// Podman runs a monitor process beside each container, in a scope named after the container.
#[test]
fn podmans_monitor_belongs_with_the_container_it_watches() {
    let mut h = Host::new(1);
    let id = cid('a');
    let Object::Container(mut queue) = h.docker_container(&id, "queue", None) else { unreachable!() };
    (queue.key.runtime, queue.key.store) = (Runtime::Podman, "/var/lib/containers/storage/overlay-containers".into());
    h.at(10.0).scan();
    h.see(Object::Container(queue));
    h.see(h.contained(100, 1, "/app/queue", &id, false));
    h.see(h.process(101, 1, "/usr/bin/conmon", &format!("/machine.slice/libpod-conmon-{id}.scope")));
    // A monitor whose container nothing describes is left as the scope it is in.
    h.see(h.process(102, 1, "/usr/bin/conmon", &format!("/machine.slice/libpod-conmon-{}.scope", cid('b'))));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g), vec![(WorkloadKind::Container, "-".to_string(), "queue".to_string()), (WorkloadKind::Unit, "-".to_string(), format!("libpod-conmon-{}.scope", cid('b')))]);
    assert_eq!(g.workloads[0].members.iter().map(|m| (m.process.pid, m.container.as_deref())).collect::<Vec<_>>(), vec![(100, Some("queue")), (101, None)], "the monitor is with the container and not in it");
}

// Every pod has a sandbox process that is in no container the kubelet's logs name. Its cgroup
// names the pod, and the kubelet's pod directory names that pod.
#[test]
fn a_pods_sandbox_process_is_part_of_the_pod_though_no_container_describes_it() {
    let uid = "5abc1234-5678-4abc-8123-456789abcdef";
    for cgroup in [format!("/kubepods/burstable/pod{uid}/{}", cid('e')), format!("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{}.slice/cri-containerd-{}.scope", uid.replace('-', "_"), cid('e'))] {
        let mut h = Host::new(1);
        let Object::Process(mut pause) = h.contained(100, 1, "/pause", &cid('e'), true) else { unreachable!() };
        pause.cgroup = cgroup.clone();
        h.at(10.0).scan();
        h.see(Object::Process(pause));
        h.at(20.0).scan();
        let before = now(&deliver(h.records()), h.wall(15.0));
        assert_eq!(before.workloads[0].key.kind, WorkloadKind::Unidentified, "nothing names the pod yet");
        h.see(h.pod(uid, "backend-674bd58cc-h7q2p", "orchard"));
        h.at(30.0).scan();
        let g = now(&deliver(h.records()), h.wall(25.0));
        assert_eq!(names(&g), vec![(WorkloadKind::K8s, "orchard".to_string(), "backend".to_string())], "{cgroup}");
        let m = &g.workloads[0].members[0];
        assert_eq!((&*g.workloads[0].basis, m.container.as_deref(), m.pod.as_deref()), ("pod-uid", None, Some("backend-674bd58cc-h7q2p")));
    }
    // A service may call a cgroup of its own `pod` and a UID. That is not the kubelet's.
    let mut h = Host::new(1);
    let Object::Process(mut odd) = h.contained(100, 1, "/usr/bin/x", &cid('e'), true) else { unreachable!() };
    odd.cgroup = format!("/system.slice/odd.service/pod{uid}/{}", cid('e'));
    h.at(10.0).scan();
    h.see(h.pod(uid, "backend-674bd58cc-h7q2p", "orchard"));
    h.see(Object::Process(odd));
    h.at(20.0).scan();
    assert_eq!(now(&deliver(h.records()), h.wall(15.0)).workloads[0].key.kind, WorkloadKind::Unidentified);
}

#[test]
fn descriptions_that_disagree_or_come_from_the_wrong_runtime_place_nothing() {
    let podman = |h: &Host, id: &str, name: Option<&str>| {
        let Object::Container(mut c) = h.docker_container(id, name.unwrap_or(""), None) else { unreachable!() };
        (c.key.runtime, c.key.store, c.name) = (Runtime::Podman, "/var/lib/containers/storage/overlay-containers".into(), name.map(str::to_string));
        Object::Container(c)
    };
    let story = |descriptions: &dyn Fn(&Host) -> Vec<Object>, cgroup: Option<String>| {
        let mut h = Host::new(1);
        h.at(10.0).scan();
        for d in descriptions(&h) {
            h.see(d);
        }
        match cgroup {
            Some(cgroup) => h.see(h.process(100, 1, "/usr/bin/x", &cgroup)),
            None => h.see(h.contained(100, 1, "/usr/bin/x", &cid('a'), false)),
        };
        h.at(20.0).scan();
        let g = now(&deliver(h.records()), h.wall(15.0));
        (g.workloads[0].key.kind, g.workloads[0].basis.clone())
    };
    // One store names it and another has it with no name: which one the process is in, nothing
    // says. Whichever of the two descriptions happens to be read first.
    for id in ['1', '2', '3', '4', '5', '6', '7', '8'] {
        let mut h = Host::new(1);
        h.at(10.0).scan();
        h.see(h.docker_container(&cid(id), "payments", None));
        h.see(podman(&h, &cid(id), None));
        h.see(h.contained(100, 1, "/usr/bin/x", &cid(id), false));
        h.at(20.0).scan();
        let g = now(&deliver(h.records()), h.wall(15.0));
        assert_eq!((g.workloads[0].key.kind, &*g.workloads[0].basis), (WorkloadKind::Unidentified, "container-described-twice"), "container {id}");
    }
    // A kubelet's description and Podman's: the kubelet never runs its containers through Podman.
    assert_eq!(story(&|h| vec![h.pod_container(&cid('a'), "backend-674bd58cc-h7q2p", "shop", "backend"), podman(h, &cid('a'), Some("queue"))], None), (WorkloadKind::Unidentified, "container-described-twice".into()));
    // A scope named like Podman's monitor, for a container that only Docker describes.
    let monitor = format!("/machine.slice/libpod-conmon-{}.scope", cid('a'));
    assert_eq!(story(&|h| vec![h.docker_container(&cid('a'), "payments", None)], Some(monitor.clone())), (WorkloadKind::Unit, "systemd-unit".into()));
    assert_eq!(story(&|h| vec![podman(h, &cid('a'), Some("queue"))], Some(monitor)), (WorkloadKind::Container, "podman-monitor".into()));
}

#[test]
fn each_member_says_how_it_was_placed() {
    let mut h = Host::new(1);
    let uid = "5abc1234-5678-4abc-8123-456789abcdef";
    let Object::Process(mut pause) = h.contained(101, 1, "/pause", &cid('e'), true) else { unreachable!() };
    pause.cgroup = format!("/kubepods/burstable/pod{uid}/{}", cid('e'));
    h.at(10.0).scan();
    h.see(h.pod(uid, "backend-674bd58cc-h7q2p", "shop"));
    h.see(h.pod_container(&cid('a'), "backend-674bd58cc-h7q2p", "shop", "backend"));
    h.see(h.contained(100, 1, "/app/server", &cid('a'), true));
    h.see(Object::Process(pause));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(g.workloads.len(), 1);
    assert_eq!(g.workloads[0].members.iter().map(|m| (m.process.pid, &*m.basis, m.certainty)).collect::<Vec<_>>(), vec![(100, "pod-name", Certainty::Inferred), (101, "pod-uid", Certainty::Inferred)]);
}

// A socket unit with Accept=yes starts one instance of its template per connection, named
// after the connection. Each instance is the same service.
#[test]
fn the_instances_a_socket_unit_starts_per_connection_are_one_workload() {
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.socket_unit("/etc/systemd/system/echo.socket", &["[::]:7030"], None, true));
    h.see(h.process(100, 1, "/bin/cat", "/system.slice/system-echo.slice/echo@1-10.77.0.15:7030-10.77.0.15:53368.service"));
    h.see(h.process(101, 2, "/bin/cat", "/system.slice/system-echo.slice/echo@2-10.77.0.15:7030-10.77.0.15:53370.service"));
    // A template whose instances somebody named, with no socket unit that accepts: they stay apart.
    h.see(h.process(200, 1, "/usr/bin/postgres", "/system.slice/system-db.slice/db@blue.service"));
    h.see(h.socket_unit("/etc/systemd/system/web.socket", &["[::]:80"], None, false));
    h.see(h.process(300, 1, "/usr/bin/web", "/system.slice/system-web.slice/web@a.service"));
    h.at(20.0).scan();
    let g = now(&deliver(h.records()), h.wall(15.0));
    assert_eq!(names(&g).into_iter().map(|(_, _, name)| name).collect::<Vec<_>>(), vec!["db@blue.service", "echo@.service", "web@a.service"]);
    let echo = g.workload("echo@.service").unwrap();
    assert_eq!((echo.members.len(), &*echo.basis, echo.certainty), (2, "socket-unit-template", Certainty::Inferred));
}
