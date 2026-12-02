//! Source attribution for SDK, filelog and scrape records from the orchard cluster.

use std::collections::BTreeMap;

use infr_model::v2::{Id128, ProcessKey};
use infr_resolve::tie::{Source, Tie, hosts_of, tie};
use infr_resolve::testkit::sa;
use infr_resolve::{Association, Certainty, Covered, Graph, Holder, ListenerView, Listening, Member, Presence, ProducerView, Rules, Workload, WorkloadKey, WorkloadKind};

const SCOPE: &str = "cluster:lab";

fn key(namespace: &str, name: &str) -> WorkloadKey {
    WorkloadKey { authority: SCOPE.into(), kind: WorkloadKind::K8s, namespace: namespace.into(), name: name.into() }
}

fn pkey(pid: u32) -> ProcessKey {
    ProcessKey { boot_id: "b".into(), pid, start_ticks: u64::from(pid) }
}

/// A member in a pod: its UID in its cgroup path, as the kubelet names it.
fn member(pid: u32, pod: &str, uid: &str, container: &str, container_id: &str) -> Member {
    Member {
        producer: Id128(1),
        process: pkey(pid),
        presence: Presence::Present,
        container: Some(container.into()),
        pod: Some(pod.into()),
        cgroup: format!("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{}.slice/cri-containerd-{container_id}.scope", uid.replace('-', "_")),
        container_id: Some(container_id.into()),
        certainty: Certainty::Exact,
        basis: "test".into(),
    }
}

fn workload(k: WorkloadKey, members: Vec<Member>) -> Workload {
    Workload { key: k, certainty: Certainty::Exact, basis: "test".into(), members }
}

fn graph(workloads: Vec<Workload>) -> Graph {
    Graph { resolver: 1, rules: Rules::default(), workloads, edges: vec![], producers: vec![], flags: vec![] }
}

fn listener(bind: &str, addresses: &[&str], holder: Option<(u32, WorkloadKey)>, presence: Presence, complete: bool) -> ListenerView {
    ListenerView {
        producer: Id128(1),
        id: Id128(7),
        netns: 4026532000,
        bind: sa(bind),
        addresses: addresses.iter().map(|a| sa(a)).collect(),
        presence,
        holders: holder.into_iter().map(|(pid, w)| Holder { process: pkey(pid), workload: Some(w) }).collect(),
        holders_complete: complete,
        socket_unit: None,
    }
}

fn src(attrs: &[(&str, &str)], path: Option<&str>) -> Source {
    Source { attributes: attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>(), log_path: path.map(str::to_string) }
}

const UID_A: &str = "0a1b2c3d-1111-2222-3333-444455556666";
const UID_B: &str = "9f8e7d6c-1111-2222-3333-444455556666";
const CID_A: &str = "aaaaaaaaaaaa1111111111111111111111111111111111111111111111111111";
const CID_B: &str = "aaaaaaaaaaaa2222222222222222222222222222222222222222222222222222";

/// Two namespaces share a backend pod name. Only one contains the metrics StatefulSet.
fn cluster() -> (Graph, Listening) {
    let backend = key("orchard", "backend");
    let vm = key("orchard", "victoria-metrics");
    let other = key("other", "backend");
    let g = graph(vec![
        workload(backend.clone(), vec![member(10, "backend-7d9f-abcde", UID_A, "backend", CID_A)]),
        workload(vm.clone(), vec![member(20, "victoria-metrics-0", UID_B, "vm", CID_B)]),
        workload(other.clone(), vec![member(30, "backend-7d9f-abcde", "11111111-2222-3333-4444-555555555555", "backend", "cccccccccccc3333333333333333333333333333333333333333333333333333")]),
    ]);
    let l = Listening { listeners: vec![listener("0.0.0.0:9464", &["10.42.0.15:9464"], Some((10, backend)), Presence::Present, true)], producers: vec![] };
    (g, l)
}

fn tied(t: &Tie) -> (&str, &str) {
    match t {
        Tie::Tied { workload, rule } => (workload.name.as_str(), *rule),
        Tie::Untied { why } => panic!("untied: {why}"),
    }
}

fn untied(t: &Tie) -> &str {
    match t {
        Tie::Untied { why } => why,
        Tie::Tied { workload, rule } => panic!("tied to {workload:?} by {rule}"),
    }
}

#[test]
fn each_rule_ties_on_its_own() {
    let (g, l) = cluster();
    assert_eq!(tied(&tie(&src(&[("container.id", CID_A)], None), &g, &l, SCOPE, None)), ("backend", "container-id"));
    assert_eq!(tied(&tie(&src(&[("container.id", &CID_A[..14])], None), &g, &l, SCOPE, None)), ("backend", "container-id"), "a prefix of 14 that only one has");
    assert_eq!(tied(&tie(&src(&[("k8s.pod.uid", UID_A)], None), &g, &l, SCOPE, None)), ("backend", "pod-uid"));
    assert_eq!(tied(&tie(&src(&[("k8s.pod.name", "backend-7d9f-abcde"), ("k8s.namespace.name", "orchard")], None), &g, &l, SCOPE, None)), ("backend", "pod-name"));
    assert_eq!(tied(&tie(&src(&[("service.instance.id", "10.42.0.15:9464")], None), &g, &l, SCOPE, None)), ("backend", "scrape-address"));
    assert_eq!(tied(&tie(&src(&[("service.instance.id", "10-42-0-15.backend-pods.orchard.svc.cluster.local:9464")], None), &g, &l, SCOPE, None)), ("backend", "scrape-address"));
    let path = format!("/var/log/pods/orchard_backend-7d9f-abcde_{UID_A}/backend/0.log");
    assert_eq!(tied(&tie(&src(&[("service.name", "orchard-api")], Some(&path)), &g, &l, SCOPE, None)), ("backend", "pod-uid"));
}

#[test]
fn the_first_rule_names_the_tie_when_several_agree() {
    let (g, l) = cluster();
    let t = tie(&src(&[("container.id", CID_A), ("service.instance.id", "10.42.0.15:9464")], None), &g, &l, SCOPE, None);
    assert_eq!(tied(&t), ("backend", "container-id"));
}

#[test]
fn nothing_ties_to_the_wrong_workload() {
    let (g, l) = cluster();
    // A late line from a StatefulSet pod since replaced under its name: its UID is not the new pod's.
    let old = "/var/log/pods/orchard_victoria-metrics-0_deadbeef-0000-0000-0000-000000000000/vm/0.log";
    assert!(untied(&tie(&src(&[], Some(old)), &g, &l, SCOPE, None)).contains("names no workload"));
    // Two pods of one name in two namespaces, and the source does not say which.
    let g2 = graph(vec![workload(key("a", "x"), vec![member(1, "same", UID_A, "c", CID_A)]), workload(key("b", "x"), vec![member(2, "same", UID_B, "c", CID_B)])]);
    assert!(untied(&tie(&src(&[("container.id", "aaaaaaaaaaaa")], None), &g2, &l, SCOPE, None)).contains("matches"), "a 12-digit prefix two containers share");
    // The name in the right namespace ties; in neither, nothing.
    assert_eq!(tied(&tie(&src(&[("k8s.pod.name", "same"), ("k8s.namespace.name", "a")], None), &g2, &l, SCOPE, None)), ("x", "pod-name"));
    // A loopback scrape: any pod's own.
    assert!(untied(&tie(&src(&[("service.instance.id", "127.0.0.1:8888")], None), &g, &l, SCOPE, None)).contains("loopback"));
    // A listener seen only in part.
    for (presence, complete) in [(Presence::Maybe, true), (Presence::Present, false)] {
        let half = Listening { listeners: vec![listener("0.0.0.0:9464", &["10.42.0.15:9464"], Some((10, key("orchard", "backend"))), presence, complete)], producers: vec![] };
        assert!(untied(&tie(&src(&[("service.instance.id", "10.42.0.15:9464")], None), &g, &half, SCOPE, None)).contains("not seen whole"));
    }
    // A UID that disagrees with the pod name.
    let t = tie(&src(&[("k8s.pod.uid", UID_B), ("k8s.pod.name", "backend-7d9f-abcde"), ("k8s.namespace.name", "orchard")], None), &g, &l, SCOPE, None);
    assert!(untied(&t).contains("disagree"));
    // Another cluster's sender: even a unique match is not a candidate.
    assert!(untied(&tie(&src(&[("container.id", CID_A)], None), &g, &l, "cluster:other", None)).contains("names no workload"));
}

#[test]
fn the_log_path_and_the_resource_are_two_witnesses_that_must_agree() {
    let (g, l) = cluster();
    // A late line from victoria-metrics-0 before it was replaced, its resource naming the pod that
    // replaced it under the same name: the path's UID is the old pod's, and the line is not the new one's.
    let old = "/var/log/pods/orchard_victoria-metrics-0_deadbeef-0000-0000-0000-000000000000/vm/0.log";
    let t = tie(&src(&[("k8s.pod.uid", UID_B), ("k8s.pod.name", "victoria-metrics-0"), ("k8s.namespace.name", "orchard")], Some(old)), &g, &l, SCOPE, None);
    assert!(untied(&t).contains("log path"), "{t:?}");
    // The path's container against the resource's.
    let path = format!("/var/log/pods/orchard_backend-7d9f-abcde_{UID_A}/backend/0.log");
    assert!(untied(&tie(&src(&[("k8s.container.name", "sidecar")], Some(&path)), &g, &l, SCOPE, None)).contains("log path"));
    // Agreeing, they tie.
    assert_eq!(tied(&tie(&src(&[("k8s.pod.uid", &UID_A.to_ascii_uppercase()), ("k8s.container.name", "backend")], Some(&path)), &g, &l, SCOPE, None)), ("backend", "pod-uid"));
}

#[test]
fn rules_agree_only_when_they_name_one_pod() {
    // Two replicas of one Deployment: a container of the first and the pod UID of the second.
    const UID_C: &str = "cccccccc-1111-2222-3333-444455556666";
    const CID_C: &str = "cccccccccccc4444444444444444444444444444444444444444444444444444";
    let backend = key("orchard", "backend");
    let g = graph(vec![workload(backend.clone(), vec![member(10, "backend-7d9f-abcde", UID_A, "backend", CID_A), member(11, "backend-7d9f-fghij", UID_C, "backend", CID_C)])]);
    let l = Listening { listeners: vec![listener("0.0.0.0:9464", &["10.42.0.15:9464"], Some((10, backend)), Presence::Present, true)], producers: vec![] };
    let t = tie(&src(&[("container.id", CID_A), ("k8s.pod.uid", UID_C)], None), &g, &l, SCOPE, None);
    assert!(untied(&t).contains("disagree"), "{t:?}");
    // The listener is the first replica's, and so is its container: one pod.
    assert_eq!(tied(&tie(&src(&[("container.id", CID_A), ("service.instance.id", "10.42.0.15:9464")], None), &g, &l, SCOPE, None)), ("backend", "container-id"));
    assert!(untied(&tie(&src(&[("container.id", CID_C), ("service.instance.id", "10.42.0.15:9464")], None), &g, &l, SCOPE, None)).contains("disagree"));
}

#[test]
fn collector_sources_tie_only_when_their_attributes_identify_a_pod() {
    let (g, l) = cluster();
    // The backend's SDK: pod name, namespace, cluster, and the pod name as its instance.
    let sdk = src(&[("service.name", "orchard-api"), ("service.instance.id", "backend-7d9f-abcde"), ("k8s.pod.name", "backend-7d9f-abcde"), ("k8s.namespace.name", "orchard"), ("k8s.cluster.name", "lab")], None);
    assert_eq!(tied(&tie(&sdk, &g, &l, SCOPE, None)), ("backend", "pod-name"));
    // filelog with the container operator: pod, UID, container and namespace from the path.
    let path = format!("/var/log/pods/orchard_backend-7d9f-abcde_{UID_A}/backend/0.log");
    let filelog = src(&[("service.name", "orchard-api"), ("k8s.pod.name", "backend-7d9f-abcde"), ("k8s.pod.uid", UID_A), ("k8s.container.name", "backend"), ("k8s.namespace.name", "orchard")], Some(&path));
    assert_eq!(tied(&tie(&filelog, &g, &l, SCOPE, None)), ("backend", "pod-uid"));
    // The backend's scrape through SRV.
    let srv = src(&[("service.name", "backend"), ("service.instance.id", "10-42-0-15.backend-pods.orchard.svc.cluster.local:9464"), ("server.port", "9464")], None);
    assert_eq!(tied(&tie(&srv, &g, &l, SCOPE, None)), ("backend", "scrape-address"));
    // Scraped by a Service name, the collector's own loopback, and cAdvisor by node name.
    assert!(untied(&tie(&src(&[("service.name", "postgres-exporter"), ("service.instance.id", "postgres-exporter:9187")], None), &g, &l, SCOPE, None)).contains("Service name"));
    assert!(untied(&tie(&src(&[("service.name", "otel-collector"), ("service.instance.id", "127.0.0.1:8888")], None), &g, &l, SCOPE, None)).contains("loopback"));
    assert!(untied(&tie(&src(&[("service.name", "kubernetes-cadvisor"), ("service.instance.id", "k3s-1")], None), &g, &l, SCOPE, None)).contains("name no container"));
    // A service's name alone.
    assert!(untied(&tie(&src(&[("service.name", "orchard-api")], None), &g, &l, SCOPE, None)).contains("name no container"));
}

#[test]
fn a_source_that_changed_hands_in_a_window_is_untied_for_it() {
    use infr_resolve::tie::over_window;
    let (a, b) = (key("orchard", "backend"), key("orchard", "worker"));
    let t = |w: &WorkloadKey| Tie::Tied { workload: w.clone(), rule: "scrape-address" };
    assert_eq!(over_window(t(&a), t(&a)), t(&a));
    assert!(untied(&over_window(t(&a), t(&b))).contains("ask a shorter window"));
    assert!(untied(&over_window(t(&a), Tie::Untied { why: "gone".into() })).contains("one end"));
}

/// A host whose agent's records for the moment have not arrived says nothing by its silence: a
/// source whose evidence names nothing there is untied as not seen, not as naming no workload.
#[test]
fn silence_from_a_host_not_covered_is_not_evidence() {
    let unseen = |id: u128| ProducerView { producer: Id128(id), coverage: Covered::No("no agent run covers this time".into()), capabilities: vec![], pending: 0, lost: 0 };
    let g = Graph { producers: vec![unseen(1)], ..graph(vec![]) };
    let l = Listening { listeners: vec![], producers: vec![unseen(1)] };
    for attrs in [vec![("service.instance.id", "10-42-0-15.backend-pods.orchard.svc.cluster.local:9464")], vec![("k8s.pod.uid", UID_A)], vec![("k8s.pod.name", "backend-7d9f-abcde"), ("k8s.namespace.name", "orchard")]] {
        let why = untied(&tie(&src(&attrs, None), &g, &l, SCOPE, None)).to_string();
        assert!(why.contains("was not covered at the time") && why.contains("no agent run covers this time"), "{attrs:?}: {why}");
        assert!(!why.contains("names no workload"), "{attrs:?}: {why}");
    }
    // A host outside the scope does not excuse it: its records could not tie to this scope.
    let covered = ProducerView { producer: Id128(2), coverage: Covered::Yes, ..unseen(2) };
    let (g2, l2) = (Graph { producers: vec![unseen(1), covered.clone()], ..graph(vec![]) }, Listening { listeners: vec![], producers: vec![unseen(1), covered] });
    let host = format!("host:{}", Id128(2));
    let why = untied(&tie(&src(&[("k8s.pod.uid", UID_A)], None), &g2, &l2, &host, None)).to_string();
    assert!(why.contains("names no workload"), "{why}");
    // Covered, the same silence is evidence.
    let seen = ProducerView { coverage: Covered::Yes, ..unseen(1) };
    let g = Graph { producers: vec![seen.clone()], ..graph(vec![]) };
    let l = Listening { listeners: vec![], producers: vec![seen] };
    assert!(untied(&tie(&src(&[("k8s.pod.uid", UID_A)], None), &g, &l, SCOPE, None)).contains("names no workload"));
}

/// Two nodes of one cluster, the second not covered at the time. A name, an address or a
/// shortened container ID that one pod on the first has may be another pod's on the second, so it
/// does not tie; a pod's UID or a full container ID names one pod wherever it is, and does.
#[test]
fn a_coverage_gap_does_not_make_an_identity_unique() {
    let view = |id: u128, coverage: Covered| ProducerView { producer: Id128(id), coverage, capabilities: vec![], pending: 0, lost: 0 };
    let hosts = vec![view(1, Covered::Yes), view(2, Covered::No("no agent run covers this time".into()))];
    let (g, l) = cluster();
    let (g, l) = (Graph { producers: hosts.clone(), ..g }, Listening { producers: hosts, ..l });
    for attrs in [vec![("container.id", &CID_A[..14])], vec![("k8s.pod.name", "backend-7d9f-abcde"), ("k8s.namespace.name", "orchard")], vec![("service.instance.id", "10.42.0.15:9464")]] {
        let why = untied(&tie(&src(&attrs, None), &g, &l, SCOPE, None)).to_string();
        assert!(why.contains("was not covered at the time") && why.contains("no agent run covers this time"), "{attrs:?}: {why}");
    }
    assert_eq!(tied(&tie(&src(&[("k8s.pod.uid", UID_A)], None), &g, &l, SCOPE, None)), ("backend", "pod-uid"));
    assert_eq!(tied(&tie(&src(&[("container.id", CID_A)], None), &g, &l, SCOPE, None)), ("backend", "container-id"));
    // A shortened ID that agrees with the pod's UID: the UID is what ties.
    assert_eq!(tied(&tie(&src(&[("container.id", &CID_A[..14]), ("k8s.pod.uid", UID_A)], None), &g, &l, SCOPE, None)), ("backend", "pod-uid"));
    // A host's own scope, its host missing from the map altogether: not seen, so not evidence.
    let host = format!("host:{}", Id128(3));
    let why = untied(&tie(&src(&[("k8s.pod.uid", UID_A)], None), &g, &l, &host, None)).to_string();
    assert!(why.contains(&format!("host {} was not covered", Id128(3))), "{why}");
}

/// The hosts of a cluster are the producers its association names: a silent host outside it does
/// not excuse a source that names nothing on its nodes.
#[test]
fn a_silent_host_outside_the_cluster_is_not_among_its_hosts() {
    let view = |id: u128, coverage: Covered| ProducerView { producer: Id128(id), coverage, capabilities: vec![], pending: 0, lost: 0 };
    let hosts = vec![view(1, Covered::Yes), view(3, Covered::No("no agent run covers this time".into()))];
    let (g, l) = (Graph { producers: hosts.clone(), ..graph(vec![]) }, Listening { listeners: vec![], producers: hosts });
    let lab = Association { k: 0, cluster: "lab".into(), producers: vec![Id128(1)] };
    let why = untied(&tie(&src(&[("k8s.pod.uid", UID_A)], None), &g, &l, SCOPE, Some(&lab))).to_string();
    assert!(why.contains("names no workload"), "{why}");
    // A node the association names and the map has no view of was not seen.
    let lab = Association { producers: vec![Id128(1), Id128(4)], ..lab };
    let why = untied(&tie(&src(&[("k8s.pod.uid", UID_A)], None), &g, &l, SCOPE, Some(&lab))).to_string();
    assert!(why.contains(&format!("host {} was not covered", Id128(4))), "{why}");
    // With no association, every producer in the map may hold the cluster's pods.
    assert_eq!(hosts_of(SCOPE, &g, &l, &[]), vec![Id128(1), Id128(3)]);
    assert_eq!(hosts_of(&format!("host:{}", Id128(5)), &g, &l, std::slice::from_ref(&lab)), vec![Id128(5)]);
}
