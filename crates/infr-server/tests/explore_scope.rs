//! Explore's routes by project: `/v1/producers`, `/v1/metrics/host`,
//! `/v1/metrics/overview`, `/v1/listeners`, `/v1/listeners/diff`, `/v1/diff/at`, `/v1/diff` and
//! `/v1/workload` take `project` and `project_version`. Each reads the map with the project's
//! clusters, as `/v1/graph?project=` does, keeps what is the project's, and names the version it
//! used. A workload is the project's when it is one of its workload parts at that version.
//!
//! The same cases run against the memory store and configured SQL databases.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ask, make_project, projects_seed, put, wall};
use infr_model::v2::{Body as RecordBody, Id128, Object, Record, Samples, Subject, Tick, V2};
use infr_resolve::testkit::{Host, S, cid};
use infr_server::questions::{HOSTS_UNCLAIMED, NOT_UNCLAIMED, UNCLAIMED_ALONE};
use infr_server::store::{Registry, Store, Stream};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

const MIB: f64 = 1024.0 * 1024.0;

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    infr_server::api::router(Arc::clone(store), tenant.into(), "t".into())
}

/// The answer to a GET that is answered 200.
async fn get(app: &Router, uri: &str) -> Value {
    let a = ask(app, "GET", uri, &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{uri}: {}", a.text);
    a.json()
}

/// The words of a GET that is refused with this status.
async fn refused(app: &Router, uri: &str, status: StatusCode) -> String {
    let a = ask(app, "GET", uri, &[BEARER], "").await;
    assert_eq!(a.status, status, "{uri}: {}", a.text);
    a.json()["error"].as_str().unwrap_or_default().to_string()
}

// ---- Host fixtures. ----

/// Host 2, scanned every 10 s to 160 s, its samples read at each scan:
/// - a.service, b.service, and user@1000.service, a user's service manager, whose cgroup holds
///   foo.service, a unit of its own: the two share a cgroup parent;
/// - b holds 7001 and 7004, a holds 7005; at 100 s b hands 7001 to a;
/// - c.service and d.service start at 110 s, c listening on 7007 and d on 7006; c connects to b's
///   7004 at 125 s.
fn host_two() -> Host {
    let mut two = Host::new(2);
    let (a, b, c, d) = (two.pkey(100, 1), two.pkey(200, 1), two.pkey(300, 110), two.pkey(400, 110));
    let shared = two.listener(11, "0.0.0.0:7001", &["10.77.0.42:7001"], std::slice::from_ref(&b));
    for scan in 0..=16 {
        let t = scan as f64 * 10.0;
        if t == 130.0 {
            two.at(125.0).opened(1, Some(c.clone()), "10.77.0.42:40002", "10.77.0.42:7004");
        }
        two.at(t).scan();
        match scan {
            0 => {
                two.see(two.process(100, 1, "/usr/bin/a", "/system.slice/a.service"));
                two.see(two.process(200, 1, "/usr/bin/b", "/system.slice/b.service"));
                two.see(two.process(500, 1, "/usr/lib/systemd/systemd", "/user.slice/user-1000.slice/user@1000.service/init.scope"));
                two.see(two.process(600, 1, "/usr/bin/foo", "/user.slice/user-1000.slice/user@1000.service/app.slice/foo.service"));
                two.see(shared.clone());
                two.see(two.listener(14, "0.0.0.0:7004", &["10.77.0.42:7004"], std::slice::from_ref(&b)));
                two.see(two.listener(15, "0.0.0.0:7005", &["10.77.0.42:7005"], std::slice::from_ref(&a)));
            }
            10 => {
                let Object::Listener(mut handed) = shared.clone() else { unreachable!() };
                handed.holders = vec![a.clone()];
                two.see(Object::Listener(handed));
            }
            11 => {
                two.see(two.process(300, 110, "/usr/bin/c", "/system.slice/c.service"));
                two.see(two.process(400, 110, "/usr/bin/d", "/system.slice/d.service"));
                two.see(two.listener(16, "0.0.0.0:7006", &["10.77.0.42:7006"], std::slice::from_ref(&d)));
                two.see(two.listener(17, "0.0.0.0:7007", &["10.77.0.42:7007"], std::slice::from_ref(&c)));
            }
            _ => {}
        }
    }
    two
}

fn cgroup(path: &str, inode: u64) -> Subject {
    Subject::Cgroup { path: path.to_string(), inode }
}

/// Host 2's samples: the user manager's own process uses 0.2 cores, its cgroup 0.9 (foo's 0.7
/// with it), and a.service's cgroup 0.1.
fn samples_of_two(h: &Host) -> Vec<Record> {
    let mut lines = Vec::new();
    let mut seq = 0;
    for i in 0..=16u64 {
        let t = (i * 10) as f64;
        let mut line = |body: RecordBody| {
            lines.push(Record { v: V2, producer: h.producer, epoch: h.epoch, seq, boot_id: h.boot_id.clone(), boot_ns: i * 10 * S, wall_ns: h.wall(t), body });
            seq += 1;
        };
        let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>();
        let mut samples = |subject: Subject, pairs: &[(&str, f64)]| line(RecordBody::Samples(Samples { subject, values: values(pairs) }));
        samples(Subject::Process { key: h.pkey(500, 1) }, &[("cpu_seconds", 0.2 * t), ("memory_rss_bytes", 50.0 * MIB)]);
        samples(cgroup("/user.slice/user-1000.slice/user@1000.service", 51), &[("cpu_seconds", 0.9 * t), ("memory_working_set_bytes", 300.0 * MIB)]);
        samples(cgroup("/user.slice/user-1000.slice/user@1000.service/app.slice/foo.service", 52), &[("cpu_seconds", 0.7 * t), ("memory_working_set_bytes", 250.0 * MIB)]);
        samples(Subject::Process { key: h.pkey(600, 1) }, &[("cpu_seconds", 0.7 * t), ("memory_rss_bytes", 200.0 * MIB)]);
        samples(cgroup("/system.slice/a.service", 53), &[("cpu_seconds", 0.1 * t), ("memory_working_set_bytes", 20.0 * MIB)]);
        samples(cgroup("/system.slice/b.service", 54), &[("cpu_seconds", 0.3 * t), ("memory_working_set_bytes", 30.0 * MIB)]);
        samples(Subject::Host, &[("cpu_user_seconds", 0.6 * t), ("cpu_idle_seconds", 1.4 * t), ("cpus", 2.0)]);
        line(RecordBody::Tick(Tick { id: i + 1, interval_s: 10, late_s: 0.0, scopes: vec![] }));
    }
    lines
}

/// Host 3, outside every project: e.service, listening on 9000, scanned every 10 s to 160 s.
fn host_three() -> Host {
    let mut three = Host::new(3);
    let e = three.pkey(100, 1);
    for scan in 0..=16 {
        three.at(scan as f64 * 10.0).scan();
        if scan == 0 {
            three.see(three.process(100, 1, "/usr/bin/e", "/system.slice/e.service"));
            three.see(three.listener(21, "0.0.0.0:9000", &["10.77.0.43:9000"], std::slice::from_ref(&e)));
        }
    }
    three
}

/// Host 6, in the cluster lab: the pod web-1 of shop/web, listening on 5000, scanned every 10 s
/// to 160 s. Of everything its socket's holder is named by its host; of the project, by its cluster.
fn host_six() -> Host {
    let mut six = Host::new(6);
    let web = six.pkey(100, 1);
    for scan in 0..=16 {
        six.at(scan as f64 * 10.0).scan();
        if scan == 0 {
            six.see(six.pod_container(&cid('f'), "web-1", "shop", "web"));
            six.see(six.contained(100, 1, "/app/web", &cid('f'), true));
            six.see(six.listener(61, "0.0.0.0:5000", &["10.77.0.46:5000"], std::slice::from_ref(&web)));
        }
    }
    six
}

/// Project `e`: the cluster lab of hosts 1, 4 and 6, and its parts backend (shop/backend of
/// cluster lab), web (shop/web of cluster lab), a (a.service of host 2), c and user, the user's
/// service manager. Without `a`, its version 2.
fn project_e(seed: &Seed, with_a: bool) -> String {
    let unit = |name: &str| json!({ "authority": format!("host:{}", seed.h2), "kind": "Unit", "namespace": "-", "name": name });
    let pod = |name: &str| json!({ "authority": "cluster:lab", "kind": "K8s", "namespace": "shop", "name": name });
    let mut parts = vec![json!({ "id": "backend", "workload": pod("backend") }), json!({ "id": "web", "workload": pod("web") })];
    if with_a {
        parts.push(json!({ "id": "a", "workload": unit("a.service") }));
    }
    parts.push(json!({ "id": "c", "workload": unit("c.service") }));
    parts.push(json!({ "id": "user", "workload": unit("user@1000.service") }));
    json!({ "schema": "infrensic.project/1", "name": "e", "title": "E", "clusters": [{ "name": "lab", "producers": [seed.h1.to_string(), seed.h4.to_string(), seed.h6.to_string()] }], "parts": parts, "landing": "overview" }).to_string()
}

/// The shared fixture includes hosts 1, 2, 3 and 6, plus host 4,
/// enrolled and silent, as host 3 is enrolled.
struct Seed {
    h1: Id128,
    h2: Id128,
    h3: Id128,
    h4: Id128,
    h6: Id128,
}

/// Host 1 runs shop/backend through 300 s. The fixture also includes hosts 2, 3 and 6, host 4 enrolled
/// with nothing sent; project `e` at version 1; and project `silent`, whose only host is host 4.
async fn seed<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Seed {
    let base = projects_seed(store, tenant).await;
    let (mut two, mut three, mut six) = (host_two(), host_three(), host_six());
    put(&**store, tenant, Stream::Records, two.records()).await;
    put(&**store, tenant, Stream::Samples, samples_of_two(&two)).await;
    put(&**store, tenant, Stream::Records, three.records()).await;
    put(&**store, tenant, Stream::Records, six.records()).await;
    let h4 = Id128(4);
    for p in [three.producer, h4] {
        store.producer_bind(tenant, p, &format!("key-{p}"), 0).await.unwrap();
    }
    let seed = Seed { h1: base.host, h2: two.producer, h3: three.producer, h4, h6: six.producer };
    let app = app(store, tenant);
    make_project(&app, &project_e(&seed, true)).await;
    let silent = json!({ "schema": "infrensic.project/1", "name": "silent", "title": "Silent", "clusters": [{ "name": "far", "producers": [h4.to_string()] }], "parts": [
        { "id": "x", "workload": { "authority": "cluster:far", "kind": "K8s", "namespace": "x", "name": "x" } } ], "landing": "overview" });
    make_project(&app, &silent.to_string()).await;
    seed
}

/// Project `e`'s version 2: part a dropped.
async fn drop_a(app: &Router, seed: &Seed) {
    let put = ask(app, "PUT", "/v1/projects/e", &[BEARER, ("if-match", "\"1\"")], project_e(seed, false)).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
}

/// V: every host was scanned then, and c and d had started.
fn v() -> u64 {
    wall(150)
}

/// The window the diffs and charts are of: before c and d started, to V.
fn window() -> String {
    format!("from={}&to={}", wall(40), v())
}

fn unit(h: Id128, name: &str) -> String {
    format!("authority=host:{h}&kind=Unit&namespace=-&name={name}")
}

fn names(list: &Value, at: &str) -> BTreeSet<String> {
    list.as_array().unwrap_or_else(|| panic!("not a list: {list}")).iter().map(|w| w.pointer(at).and_then(Value::as_str).unwrap_or_else(|| panic!("no {at} in {w}")).to_string()).collect()
}

fn ports(list: &Value, at: &str) -> BTreeSet<u64> {
    list.as_array().unwrap_or_else(|| panic!("not a list: {list}")).iter().map(|s| s.pointer(at).and_then(Value::as_u64).unwrap_or_else(|| panic!("no {at} in {s}"))).collect()
}

fn set<T: Ord + Clone>(items: &[T]) -> BTreeSet<T> {
    items.iter().cloned().collect()
}

fn strings(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// The project an answer says it used.
fn version_of(a: &Value) -> (String, u64) {
    (a["project"]["name"].as_str().unwrap_or_else(|| panic!("no project in {a}")).to_string(), a["project"]["version"].as_u64().unwrap())
}

// ---- The hosts: a project's are its clusters' rosters and its host parts' hosts. ----

async fn hosts_of_a_project<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    let a = get(&app, &format!("/v1/producers?at={}&project=e", v())).await;
    assert_eq!(version_of(&a), ("e".into(), 1));
    let by: BTreeMap<String, &Value> = a["producers"].as_array().unwrap().iter().map(|p| (p["producer"].as_str().unwrap().to_string(), p)).collect();
    assert_eq!(by.keys().cloned().collect::<BTreeSet<_>>(), set(&[seed.h1, seed.h2, seed.h4, seed.h6].map(|h| h.to_string())), "the roster's hosts and the host part's host, and not host 3: {a}");
    assert_eq!((&by[&seed.h1.to_string()]["records"], &by[&seed.h2.to_string()]["records"]), (&json!(true), &json!(true)), "{a}");
    assert_eq!((&by[&seed.h4.to_string()]["records"], &by[&seed.h4.to_string()]["enrolled"]), (&json!(false), &json!(true)), "the roster's silent enrolled host, said to have sent nothing: {a}");
    // Of everything, every host and every enrolled one.
    let all = get(&app, &format!("/v1/producers?at={}", v())).await;
    assert!(all.get("project").is_none(), "{all}");
    assert_eq!(names(&all["producers"], "/producer"), set(&[seed.h1, seed.h2, seed.h3, seed.h4, seed.h6].map(|h| h.to_string())));
    // A project whose one host has sent nothing, with no time given: listed, and no time.
    let silent = get(&app, "/v1/producers?project=silent").await;
    assert_eq!(silent["at"], Value::Null, "{silent}");
    assert_eq!(silent["producers"], json!([{ "producer": seed.h4.to_string(), "records": false, "enrolled": true }]), "{silent}");
    // A project of sources names no host, and lists none: nothing is read.
    let sources = get(&app, &format!("/v1/producers?at={}&project=p", v())).await;
    assert_eq!((version_of(&sources), &sources["producers"]), (("p".into(), 1), &json!([])), "{sources}");
}

#[tokio::test]
async fn a_projects_hosts_are_its_clusters_and_host_parts() {
    hosts_of_a_project(Arc::new(MemoryStore::default()), &tenant("t-hosts")).await;
}

#[tokio::test]
async fn sql_a_projects_hosts_are_its_clusters_and_host_parts() {
    let Some(store) = common::sql_store().await else { return };
    hosts_of_a_project(Arc::new(store), &tenant("t-hosts")).await;
}

async fn host_outside<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    let w = format!("from={}&to={}", wall(20), wall(160));
    let why = refused(&app, &format!("/v1/metrics/host?producers={}&{w}&project=e", seed.h3), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, format!("host {} is not one of project e's hosts at version 1", seed.h3));
    // One of its hosts is the host's own charts, as of everything, and says the project.
    let scoped = get(&app, &format!("/v1/metrics/host?producers={}&{w}&project=e", seed.h2)).await;
    let all = get(&app, &format!("/v1/metrics/host?producers={}&{w}", seed.h2)).await;
    assert_eq!(version_of(&scoped), ("e".into(), 1));
    assert!(scoped["series"]["cpu_busy_cores"].as_array().is_some_and(|s| !s.is_empty()), "{scoped}");
    assert_eq!(scoped["series"], all["series"]);
    // The roster's silent host is the project's: answered, with nothing to chart.
    let silent = get(&app, &format!("/v1/metrics/host?producers={}&{w}&project=e", seed.h4)).await;
    assert_eq!(silent["state"], "none", "{silent}");
    // Of everything, host 3 is answered.
    get(&app, &format!("/v1/metrics/host?producers={}&{w}", seed.h3)).await;
}

#[tokio::test]
async fn a_host_outside_the_project_is_refused() {
    host_outside(Arc::new(MemoryStore::default()), &tenant("t-host-out")).await;
}

#[tokio::test]
async fn sql_a_host_outside_the_project_is_refused() {
    let Some(store) = common::sql_store().await else { return };
    host_outside(Arc::new(store), &tenant("t-host-out")).await;
}

// ---- The overview: ownership made of the whole map, then cut to the parts. ----

fn workload<'a>(a: &'a Value, name: &str) -> &'a Value {
    a["workloads"].as_array().unwrap().iter().find(|w| w["workload"]["name"] == name).unwrap_or_else(|| panic!("{name} is not in {a}"))
}

async fn overview_cut<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    seed(&store, tenant).await;
    let app = app(&store, tenant);
    let uri = format!("/v1/metrics/overview?from={}&to={}&step_s=10&members_at={}", wall(20), wall(160), v());
    let all = get(&app, &uri).await;
    let scoped = get(&app, &format!("{uri}&project=e")).await;
    assert_eq!(version_of(&scoped), ("e".into(), 1));
    assert_eq!(names(&scoped["workloads"], "/workload/name"), strings(&["backend", "web", "a.service", "c.service", "user@1000.service"]), "the parts alone: {scoped}");
    assert_eq!(workload(&scoped, "backend")["workload"]["authority"], "cluster:lab", "named by the project's clusters");
    assert!(names(&all["workloads"], "/workload/name").is_superset(&strings(&["b.service", "d.service", "foo.service", "e.service"])), "{all}");
    // The user manager's cgroup holds foo.service too: of everything it is charted by its
    // process, and so it is under the project, though foo is not asked.
    let (mine, everyone) = (workload(&scoped, "user@1000.service"), workload(&all, "user@1000.service"));
    assert_eq!(everyone["contributors"][0]["kind"], "process", "{everyone}");
    for field in ["contributors", "cpu_cores", "memory_bytes", "of"] {
        assert_eq!(mine[field], everyone[field], "{field}");
    }
    let cpu: Vec<f64> = mine["cpu_cores"]["values"].as_array().unwrap().iter().filter_map(Value::as_f64).collect();
    assert!(!cpu.is_empty() && cpu.iter().all(|c| (c - 0.2).abs() < 1e-9), "its process's 0.2 cores, not its cgroup's 0.9: {cpu:?}");
    assert_eq!(workload(&scoped, "a.service")["cpu_cores"], workload(&all, "a.service")["cpu_cores"]);
    // Only the parts' samples are read.
    assert!(scoped["samples_read"].as_u64() < all["samples_read"].as_u64(), "{} of {}", scoped["samples_read"], all["samples_read"]);
}

#[tokio::test]
async fn overview_cuts_to_parts_after_ownership() {
    overview_cut(Arc::new(MemoryStore::default()), &tenant("t-overview")).await;
}

#[tokio::test]
async fn sql_overview_cuts_to_parts_after_ownership() {
    let Some(store) = common::sql_store().await else { return };
    overview_cut(Arc::new(store), &tenant("t-overview")).await;
}

/// 1,500 units on host 5, more than the overview answers at 240 steps, and a project of one of
/// them: the cut is made before the answer is sized.
async fn one_of_many<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let mut h = Host::new(5);
    h.at(0.0).scan();
    for i in 0..1_500u32 {
        h.see(h.process(1_000 + i, 1, "/usr/bin/w", &format!("/system.slice/w{i}.service")));
    }
    for i in 1..=20 {
        h.at(i as f64 * 15.0).scan();
    }
    put(&*store, tenant, Stream::Records, h.records()).await;
    let app = app(&store, tenant);
    let one = json!({ "schema": "infrensic.project/1", "name": "one", "title": "One", "parts": [
        { "id": "w7", "workload": { "authority": format!("host:{}", h.producer), "kind": "Unit", "namespace": "-", "name": "w7.service" } } ], "landing": "overview" });
    make_project(&app, &one.to_string()).await;
    let to = h.wall(300.0);
    let uri = format!("/v1/metrics/overview?from={}&to={to}&step_s=15", to - 3600 * S);
    let why = refused(&app, &uri, StatusCode::BAD_REQUEST).await;
    assert!(why.contains("1500 workloads of 240 steps"), "{why}");
    let scoped = get(&app, &format!("{uri}&project=one")).await;
    assert_eq!(names(&scoped["workloads"], "/workload/name"), strings(&["w7.service"]), "{scoped}");
}

#[tokio::test]
async fn a_project_of_one_workload_among_more_than_an_overview_takes_is_answered() {
    one_of_many(Arc::new(MemoryStore::default()), &tenant("t-one")).await;
}

#[tokio::test]
async fn sql_a_project_of_one_workload_among_more_than_an_overview_takes_is_answered() {
    let Some(store) = common::sql_store().await else { return };
    one_of_many(Arc::new(store), &tenant("t-one")).await;
}

// ---- Sockets: those the project's workloads hold, and those handed to or from them. ----

fn host_entry(a: &Value, h: Id128) -> &Value {
    a["hosts"].as_array().unwrap().iter().find(|x| x["producer"] == h.to_string()).unwrap_or_else(|| panic!("{h} is not among {a}"))
}

async fn sockets<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    let scoped = get(&app, &format!("/v1/listeners?at={}&project=e", v())).await;
    let all = get(&app, &format!("/v1/listeners?at={}", v())).await;
    assert_eq!(version_of(&scoped), ("e".into(), 1));
    assert_eq!(ports(&scoped["listeners"], "/bind/port"), set(&[5000, 7001, 7005, 7007]), "web's, a's, the one b handed to a, and c's: {scoped}");
    assert_eq!(ports(&all["listeners"], "/bind/port"), set(&[5000, 7001, 7004, 7005, 7006, 7007, 9000]), "{all}");
    assert_eq!(names(&scoped["producers"], "/producer"), set(&[seed.h1, seed.h2, seed.h6].map(|h| h.to_string())), "the coverage of its hosts that sent records: {scoped}");
    // The pod's holder is named by the project's cluster, and of everything by its host.
    let holder = |a: &Value| a["listeners"].as_array().unwrap().iter().find(|l| l["bind"]["port"] == 5000).map(|l| l["holders"][0]["workload"]["authority"].clone()).unwrap();
    assert_eq!((holder(&scoped), holder(&all)), (json!("cluster:lab"), json!(format!("host:{}", seed.h6))));
    // Between two times: c's socket came and d's is not said; b's 7001 changed hands to a,
    // naming b, the workload outside.
    let changes = get(&app, &format!("/v1/listeners/diff?{}&project=e", window())).await;
    assert_eq!(version_of(&changes), ("e".into(), 1));
    let two = host_entry(&changes, seed.h2);
    assert_eq!(ports(&two["came"], "/bind/port"), set(&[7007]), "{two}");
    assert_eq!(ports(&two["holders_changed"], "/socket/bind/port"), set(&[7001]), "{two}");
    assert_eq!(names(&two["holders_changed"][0]["outside"], "/name"), strings(&["b.service"]), "{two}");
    assert!(changes["hosts"].as_array().unwrap().iter().all(|h| h["producer"] != seed.h3.to_string()), "{changes}");
    let everything = get(&app, &format!("/v1/listeners/diff?{}", window())).await;
    let two = host_entry(&everything, seed.h2);
    assert_eq!(ports(&two["came"], "/bind/port"), set(&[7006, 7007]), "{two}");
    assert!(two["holders_changed"][0].get("outside").is_none(), "of everything, nothing is outside: {two}");
}

#[tokio::test]
async fn listeners_of_parts_and_changed_hands() {
    sockets(Arc::new(MemoryStore::default()), &tenant("t-sockets")).await;
}

#[tokio::test]
async fn sql_listeners_of_parts_and_changed_hands() {
    let Some(store) = common::sql_store().await else { return };
    sockets(Arc::new(store), &tenant("t-sockets")).await;
}

// ---- What changed: the parts that came or went, and their edges, the other end named. ----

async fn diffs<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    let at = format!("/v1/diff/at?{}&lookback_s=30", window());
    let scoped = get(&app, &format!("{at}&project=e")).await;
    let all = get(&app, &at).await;
    assert_eq!(version_of(&scoped), ("e".into(), 1));
    assert_eq!(names(&scoped["workloads"]["appeared"], "/workload/name"), strings(&["c.service"]), "c started; d is not the project's: {scoped}");
    assert_eq!(names(&all["workloads"]["appeared"], "/workload/name"), strings(&["c.service", "d.service"]), "{all}");
    assert_eq!(ports(&scoped["sockets"]["opened"], "/socket/bind/port"), set(&[7007]), "{scoped}");
    assert_eq!(ports(&all["sockets"]["opened"], "/socket/bind/port"), set(&[7006, 7007]), "{all}");
    assert_eq!(ports(&scoped["sockets"]["changed_hands"], "/socket/bind/port"), set(&[7001]), "{scoped}");
    assert_eq!(names(&scoped["sockets"]["changed_hands"][0]["outside"], "/name"), strings(&["b.service"]), "{scoped}");
    // c's edge to b: c's peer, b named; b, outside, has no peers of its own here.
    let peers = names(&scoped["peers"], "/workload/name");
    assert!(peers.contains("c.service") && !peers.contains("b.service"), "{scoped}");
    let c = scoped["peers"].as_array().unwrap().iter().find(|p| p["workload"]["name"] == "c.service").unwrap();
    assert!(c["gained_peers"].to_string().contains("b.service"), "{c}");
    assert!(names(&all["peers"], "/workload/name").contains("b.service"), "{all}");
    let hosts = names(&scoped["hosts"], "/producer");
    assert!(hosts.contains(&seed.h2.to_string()) && !hosts.contains(&seed.h3.to_string()), "{hosts:?}");
    // The plain diff: the same parts and edges.
    let plain = get(&app, &format!("/v1/diff?{}&lookback_s=30&project=e", window())).await;
    assert_eq!(version_of(&plain), ("e".into(), 1));
    assert_eq!(names(&plain["workloads"]["appeared"], "/name"), strings(&["c.service"]), "{plain}");
    let edges = plain["edges"]["appeared"].as_array().unwrap();
    assert!(edges.iter().any(|e| e["client"].to_string().contains("c.service") && e["server"].to_string().contains("b.service")), "an edge from a part, its other end named: {plain}");
    assert!(edges.iter().all(|e| e.to_string().contains("c.service") || e.to_string().contains("a.service") || e.to_string().contains("backend") || e.to_string().contains("user@1000")), "{plain}");
    let plain_all = get(&app, &format!("/v1/diff?{}&lookback_s=30", window())).await;
    assert_eq!(names(&plain_all["workloads"]["appeared"], "/name"), strings(&["c.service", "d.service"]), "{plain_all}");
}

#[tokio::test]
async fn diff_of_parts() {
    diffs(Arc::new(MemoryStore::default()), &tenant("t-diff")).await;
}

#[tokio::test]
async fn sql_diff_of_parts() {
    let Some(store) = common::sql_store().await else { return };
    diffs(Arc::new(store), &tenant("t-diff")).await;
}

// ---- One workload: a part, or not looked for. ----

async fn one_workload<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    let at = format!("at={}", v());
    let why = refused(&app, &format!("/v1/workload?{at}&{}&project=e", unit(seed.h2, "b.service")), StatusCode::NOT_FOUND).await;
    assert_eq!(why, "b.service is not a part of project e at version 1: open it in Everything");
    get(&app, &format!("/v1/workload?{at}&{}", unit(seed.h2, "b.service"))).await;
    let c = get(&app, &format!("/v1/workload?{at}&{}&project=e", unit(seed.h2, "c.service"))).await;
    assert_eq!(version_of(&c), ("e".into(), 1));
    assert!(c["edges"].to_string().contains("b.service"), "its edge to b, the other end named: {c}");
    // Everything's key on H1 reaches the same part, including its edges and coverage.
    let backend = get(&app, &format!("/v1/workload?{at}&authority=cluster:lab&kind=K8s&namespace=shop&name=backend&project=e")).await;
    assert_eq!(backend["workload"]["key"]["authority"], "cluster:lab", "{backend}");
    let from_host = get(&app, &format!("/v1/workload?{at}&authority=host:{}&kind=K8s&namespace=shop&name=backend&project=e", seed.h1)).await;
    assert_eq!(from_host, backend);
    let why = refused(&app, &format!("/v1/workload?{at}&authority=host:{}&kind=K8s&namespace=shop&name=backend&project=e", seed.h4), StatusCode::NOT_FOUND).await;
    assert_eq!(why, "backend is not a part of project e at version 1: open it in Everything");
}

#[tokio::test]
async fn workload_outside_the_project_is_404() {
    one_workload(Arc::new(MemoryStore::default()), &tenant("t-workload")).await;
}

#[tokio::test]
async fn sql_workload_outside_the_project_is_404() {
    let Some(store) = common::sql_store().await else { return };
    one_workload(Arc::new(store), &tenant("t-workload")).await;
}

async fn workload_charts<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    let uri = format!("/v1/metrics?{}&{}", window(), unit(seed.h2, "a.service"));
    let mine = get(&app, &format!("{uri}&project=e")).await;
    assert_eq!(mine["hosts"][0]["producer"], seed.h2.to_string());
    let why = refused(&app, &format!("{uri}&project=q"), StatusCode::NOT_FOUND).await;
    assert_eq!(why, "a.service is not a part of project q at version 1: open it in Everything");
    drop_a(&app, &seed).await;
    let why = refused(&app, &format!("{uri}&project=e"), StatusCode::NOT_FOUND).await;
    assert_eq!(why, "a.service is not a part of project e at version 2: open it in Everything");
    assert_eq!(get(&app, &format!("{uri}&project=e&project_version=1")).await["charts"], mine["charts"]);
}

#[tokio::test]
async fn workload_metrics_require_a_part_at_the_asked_version() {
    workload_charts(Arc::new(MemoryStore::default()), &tenant("t-charts")).await;
}

#[tokio::test]
async fn sql_workload_metrics_require_a_part_at_the_asked_version() {
    let Some(store) = common::sql_store().await else { return };
    workload_charts(Arc::new(store), &tenant("t-charts")).await;
}

async fn scoped_flags<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    for n in [1, 2] {
        let mut h = Host::new(n);
        h.at(10.0).scan();
        for (pid, unit) in [(100, "own"), (200, "other")] {
            h.see(h.process(pid, 30, "/app/api", &format!("/system.slice/{unit}.service")));
        }
        h.at(20.0).scan();
        common::put(&*store, tenant, Stream::Records, h.records()).await;
    }
    let own = json!({"authority": format!("host:{}", Id128(1)), "kind":"Unit", "namespace":"-", "name":"own.service"});
    for (name, parts) in [("p", json!([{ "id":"own", "workload":own }])), ("empty", json!([]))] {
        make_project(&app, &json!({"schema":"infrensic.project/1","name":name,"title":name,"parts":parts,"landing":"overview"}).to_string()).await;
    }
    let flags = |a: &Value| -> BTreeSet<(String,u64)> {
        a["graph"]["flags"].as_array().unwrap().iter().filter_map(|f| Some((f["ImpossibleStart"]["producer"].as_str()?.to_string(), f["ImpossibleStart"]["pid"].as_u64()?))).collect()
    };
    let graph = format!("/v1/graph?at={}", wall(18));
    let all = flags(&get(&app, &graph).await);
    assert_eq!(all.len(), 4, "one impossible start for each process");
    let mine = flags(&get(&app, &format!("{graph}&project=p")).await);
    assert_eq!(mine, [(Id128(1).to_string(),100)].into());
    assert!(flags(&get(&app, &format!("{graph}&project=empty")).await).is_empty());
    assert_eq!(flags(&get(&app, &format!("{graph}&unclaimed=yes")).await), all.difference(&mine).cloned().collect());
}

#[tokio::test]
async fn graph_flags_belong_to_the_hosts_and_processes_shown() {
    scoped_flags(Arc::new(MemoryStore::default()), &tenant("t-scoped-flags")).await;
}

#[tokio::test]
async fn sql_graph_flags_belong_to_the_hosts_and_processes_shown() {
    let Some(store) = common::sql_store().await else { return };
    scoped_flags(Arc::new(store), &tenant("t-scoped-flags")).await;
}

// ---- Each route names the version it used, and reads the project at it. ----

/// Each route, asked of project `e` with `rest`: its answer, by the route's path.
async fn every_route(app: &Router, seed: &Seed, rest: &str) -> BTreeMap<&'static str, Value> {
    let (v, w) = (v(), window());
    let uris = [
        ("/v1/producers", format!("at={v}")),
        ("/v1/metrics/host", format!("producers={}&from={}&to={}", seed.h2, wall(20), wall(160))),
        ("/v1/metrics/overview", format!("from={}&to={}&step_s=10&members_at={v}", wall(20), wall(160))),
        ("/v1/listeners", format!("at={v}")),
        ("/v1/listeners/diff", w.clone()),
        ("/v1/diff/at", format!("{w}&lookback_s=30")),
        ("/v1/diff", format!("{w}&lookback_s=30")),
        ("/v1/workload", format!("at={v}&{}", unit(seed.h2, "c.service"))),
    ];
    let mut out = BTreeMap::new();
    for (path, q) in uris {
        out.insert(path, get(app, &format!("{path}?{q}&project=e{rest}")).await);
    }
    out
}

async fn versions<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    drop_a(&app, &seed).await;
    let now = every_route(&app, &seed, "").await;
    let then = every_route(&app, &seed, "&project_version=1").await;
    let doc: Value = serde_json::from_str(infr_server::api_doc::DOCUMENT).unwrap();
    for (path, a) in &now {
        let operation = &doc["paths"][*path]["get"];
        let params = operation["parameters"].as_array().unwrap();
        for field in ["project", "project_version"] {
            assert!(params.iter().any(|p| p["in"] == "query" && p["name"] == field), "{path} must document {field}");
        }
        assert_eq!(version_of(a), ("e".into(), 2), "{path}");
        assert_eq!(version_of(&then[path]), ("e".into(), 1), "{path}");
    }
    // Version 2 has no part a: its workload, its sockets and its handed socket are not the project's.
    let a = format!("/v1/workload?at={}&{}&project=e", v(), unit(seed.h2, "a.service"));
    assert_eq!(refused(&app, &a, StatusCode::NOT_FOUND).await, "a.service is not a part of project e at version 2: open it in Everything");
    assert_eq!(version_of(&get(&app, &format!("{a}&project_version=1")).await), ("e".into(), 1));
    assert_eq!(ports(&now["/v1/listeners"]["listeners"], "/bind/port"), set(&[5000, 7007]));
    assert_eq!(ports(&then["/v1/listeners"]["listeners"], "/bind/port"), set(&[5000, 7001, 7005, 7007]));
    assert!(!names(&now["/v1/metrics/overview"]["workloads"], "/workload/name").contains("a.service"));
    assert!(names(&then["/v1/metrics/overview"]["workloads"], "/workload/name").contains("a.service"));
    assert!(host_entry(&now["/v1/listeners/diff"], seed.h2)["holders_changed"].as_array().unwrap().is_empty(), "{}", now["/v1/listeners/diff"]);
    assert_eq!(ports(&host_entry(&then["/v1/listeners/diff"], seed.h2)["holders_changed"], "/socket/bind/port"), set(&[7001]));
    assert!(now["/v1/diff/at"]["sockets"]["changed_hands"].as_array().unwrap().is_empty(), "{}", now["/v1/diff/at"]);
}

#[tokio::test]
async fn each_route_names_its_version() {
    versions(Arc::new(MemoryStore::default()), &tenant("t-versions")).await;
}

#[tokio::test]
async fn sql_each_route_names_its_version() {
    let Some(store) = common::sql_store().await else { return };
    versions(Arc::new(store), &tenant("t-versions")).await;
}

// ---- No route ignores a project it was given. ----

/// The routes that answer what no project claims: `NOT_UNCLAIMED` names them, the last four as
/// "the logs and traces routes".
const TAKE_UNCLAIMED: [&str; 12] = ["/v1/graph", "/v1/workload", "/v1/metrics", "/v1/service", "/v1/app/sources", "/v1/app/series", "/v1/app/metrics", "/v1/app/metrics/values", "/v1/app/logs", "/v1/app/logs/stats", "/v1/app/logs/values", "/v1/app/traces"];

/// Each GET the API document lists, its path's and its required query's examples filled in, asked
/// once more with each of a scope's keys: it reads them, or refuses them in words. Never answered
/// as if they were not there: a project that is none, a version or a part with no project, are
/// refused on every route, and `unclaimed=yes` on every route but those that answer it.
#[tokio::test]
async fn no_route_ignores_a_project_it_was_given() {
    for path in &TAKE_UNCLAIMED[..8] {
        assert!(NOT_UNCLAIMED.contains(&format!("{path},")), "{path}");
    }
    assert!(NOT_UNCLAIMED.ends_with("and the logs and traces routes"));
    let store = Arc::new(MemoryStore::default());
    let tenant = tenant("t-every-route");
    let seed = projects_seed(&store, &tenant).await;
    let app = app(&store, &tenant);
    let doc: Value = serde_json::from_str(infr_server::api_doc::DOCUMENT).unwrap();
    let resolve = |p: &Value| -> Value {
        match p["$ref"].as_str() {
            Some(r) => doc.pointer(&r.trim_start_matches('#').to_string()).unwrap().clone(),
            None => p.clone(),
        }
    };
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let mut ignored = Vec::new();
    for (path, ops) in doc["paths"].as_object().unwrap() {
        let Some(op) = ops.get("get") else { continue };
        let params: Vec<Value> = op["parameters"].as_array().into_iter().flatten().map(resolve).collect();
        let mut uri = path.clone();
        let mut query: Vec<(String, String)> = Vec::new();
        for p in &params {
            let example = p.get("example").map(text).unwrap_or_else(|| "x".into());
            match p["in"].as_str() {
                Some("path") => uri = uri.replace(&format!("{{{}}}", p["name"].as_str().unwrap()), &example),
                Some("query") if p["required"] == true => query.push((p["name"].as_str().unwrap().to_string(), example)),
                _ => {}
            }
        }
        // The seed's window, for a route that reads one.
        for (key, value) in query.iter_mut() {
            match key.as_str() {
                "from" => *value = seed.from.to_string(),
                "to" => *value = seed.to.to_string(),
                _ => {}
            }
        }
        for given in [("project", "nowhere"), ("project_version", "1"), ("part", "web"), ("unclaimed", "yes")] {
            if given.0 == "unclaimed" && TAKE_UNCLAIMED.contains(&path.as_str()) {
                continue;
            }
            let mut q = query.clone();
            q.push((given.0.into(), given.1.into()));
            let asked = format!("{uri}?{}", form_urlencoded::Serializer::new(String::new()).extend_pairs(&q).finish());
            let a = ask(&app, "GET", &asked, &[BEARER], "").await;
            if a.status.is_success() {
                ignored.push(format!("{asked}: {}", a.status));
            }
        }
    }
    assert!(ignored.is_empty(), "answered as if not given:\n{}", ignored.join("\n"));
}

// ---- What a scoped question cannot be. ----

async fn cannot_be<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seed(&store, tenant).await;
    let app = app(&store, tenant);
    let (v, w) = (v(), window());
    // Each route, whether it is a route of hosts and sockets, and whether it takes a cluster.
    // `/v1/workload` takes unclaimed=yes: a workload is asked again on the map that listed it
    // (`tests/unclaimed.rs`).
    let routes = [
        (format!("/v1/producers?at={v}"), true, true),
        (format!("/v1/metrics/host?producers={}&{w}", seed.h2), true, false),
        (format!("/v1/metrics/overview?{w}&step_s=10"), false, true),
        (format!("/v1/listeners?at={v}"), true, true),
        (format!("/v1/listeners/diff?{w}"), true, true),
        (format!("/v1/diff/at?{w}"), false, true),
        (format!("/v1/diff?{w}"), false, true),
        (format!("/v1/workload?at={v}&{}", unit(seed.h2, "c.service")), false, true),
    ];
    for (uri, of_hosts, takes_cluster) in routes {
        let takes_unclaimed = uri.starts_with("/v1/workload?");
        let mut cases = vec![
            ("&project=e&part=c", StatusCode::BAD_REQUEST, "this route answers for a whole project, not for a part: ask it without part".to_string()),
            ("&part=c", StatusCode::BAD_REQUEST, "this route answers for a whole project, not for a part: ask it without part".to_string()),
            ("&project_version=1", StatusCode::BAD_REQUEST, "project_version is a version of a project: give project=NAME with it".to_string()),
            ("&project=e&project_version=x", StatusCode::BAD_REQUEST, "project_version takes a whole number, not x".to_string()),
            ("&project=nope", StatusCode::NOT_FOUND, "no project named nope".to_string()),
            ("&project=e&project_version=9", StatusCode::NOT_FOUND, "the project e has no version 9".to_string()),
            ("&unclaimed=yes", StatusCode::BAD_REQUEST, if of_hosts { HOSTS_UNCLAIMED } else { NOT_UNCLAIMED }.to_string()),
            ("&unclaimed=yes&project=e", StatusCode::BAD_REQUEST, UNCLAIMED_ALONE.to_string()),
            ("&unclaimed=maybe", StatusCode::BAD_REQUEST, "unclaimed is yes or no, not maybe".to_string()),
        ];
        if takes_cluster {
            cases.push(("&project=e&cluster=lab&producers=00000000000000000000000000000001", StatusCode::BAD_REQUEST, "the project names its clusters: ask it without cluster and producers".to_string()));
        }
        for (rest, status, words) in cases {
            if takes_unclaimed && rest == "&unclaimed=yes" {
                continue;
            }
            let asked = format!("{uri}{rest}");
            assert_eq!(refused(&app, &asked, status).await, words, "{asked}");
        }
        // unclaimed=no is everything.
        let everything = get(&app, &format!("{uri}&unclaimed=no")).await;
        assert!(everything.get("project").is_none(), "{uri}: {everything}");
    }
}

#[tokio::test]
async fn cluster_or_part_with_a_project_is_refused() {
    cannot_be(Arc::new(MemoryStore::default()), &tenant("t-refused")).await;
}

#[tokio::test]
async fn sql_cluster_or_part_with_a_project_is_refused() {
    let Some(store) = common::sql_store().await else { return };
    cannot_be(Arc::new(store), &tenant("t-refused")).await;
}
