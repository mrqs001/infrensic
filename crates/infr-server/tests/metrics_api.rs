//! `/v1/metrics`: what a workload and its hosts used over a window ending at V, by K, from the
//! samples stream, through the gateway and the API on the store in memory.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infr_model::v2::{Body as RecordBody, CapState, ProcessKey, Record, Samples, Subject, Tick, V2};
use infr_resolve::testkit::{Host, S};
use infr_server::api;
use infr_server::gateway::{Identity, router};
use infr_server::store_memory::MemoryStore;
use serde_json::Value;
use tower::ServiceExt;

const TENANT: &str = "default";
const TOKEN: &str = "test-token";
const MIB: f64 = 1024.0 * 1024.0;

async fn send(store: &Arc<MemoryStore>, stream: Option<&str>, lines: &[Record]) {
    let text: String = lines.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    let (first, last) = (lines.first().unwrap(), lines.last().unwrap());
    let mut request = Request::post("/v1/batches").header("x-infr-producer", first.producer.to_string()).header("x-infr-epoch", first.epoch.to_string()).header("x-infr-first-seq", first.seq).header("x-infr-last-seq", last.seq).header("x-infr-count", lines.len());
    if let Some(s) = stream {
        request = request.header("x-infr-stream", s);
    }
    let mut request = request.body(Body::from(zstd::encode_all(text.as_bytes(), 3).unwrap())).unwrap();
    request.extensions_mut().insert(Identity { tenant: TENANT.into(), producer: first.producer });
    assert_eq!(router(Arc::clone(store)).oneshot(request).await.unwrap().status(), StatusCode::OK);
}

async fn get(store: &Arc<MemoryStore>, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::get(uri);
    if let Some(t) = token {
        request = request.header("authorization", format!("Bearer {t}"));
    }
    let answer = api::router(Arc::clone(store), TENANT.to_string(), TOKEN.to_string()).oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = answer.status();
    let bytes = answer.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A host whose agent reads metrics (or not): web.service's process is in a cgroup the unit
/// made below its own, and db.service has no CPU accounting, as units on AlmaLinux 8 have not.
fn host(n: u8, metrics: CapState) -> (Host, ProcessKey, ProcessKey) {
    let mut h = Host::new(n);
    h.coverage(&[("metrics", metrics)]);
    let (web, db) = (h.pkey(100, 1), h.pkey(200, 1));
    for i in 0..=20 {
        h.at(i as f64 * 15.0).scan();
        if i == 0 {
            h.see(h.process(100, 1, "/usr/bin/web", "/system.slice/web.service/worker"));
            h.see(h.process(200, 1, "/usr/bin/db", "/system.slice/db.service"));
        }
    }
    (h, web, db)
}

fn cgroup(path: &str, inode: u64) -> Subject {
    Subject::Cgroup { path: path.into(), inode }
}

/// Tick `i` of the samples stream, at `15 i` seconds: the lines, numbered from `seq`.
fn tick(h: &Host, i: u64, seq: &mut u64, web: &ProcessKey, db: &ProcessKey, web_inode: u64) -> Vec<Record> {
    let t = (i * 15) as f64;
    let mut lines = Vec::new();
    let mut line = |body: RecordBody| {
        lines.push(Record { v: V2, producer: h.producer, epoch: h.epoch, seq: *seq, boot_id: h.boot_id.clone(), boot_ns: i * 15 * S, wall_ns: h.wall(i as f64 * 15.0), body });
        *seq += 1;
    };
    let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>();
    // The unit: half a CPU, 200 MiB of a 256 MiB limit, one kill between 135 s and 150 s.
    line(RecordBody::Samples(Samples { subject: cgroup("/system.slice/web.service", web_inode), values: values(&[("cpu_seconds", 0.5 * t), ("memory_working_set_bytes", 200.0 * MIB), ("memory_limit_bytes", 256.0 * MIB), ("oom_kills", if i >= 10 { 1.0 } else { 0.0 })]) }));
    // The cgroup it made: part of the unit's own counters, never added to them.
    line(RecordBody::Samples(Samples { subject: cgroup("/system.slice/web.service/worker", 900 + web_inode), values: values(&[("cpu_seconds", 0.3 * t)]) }));
    line(RecordBody::Samples(Samples { subject: Subject::Process { key: web.clone() }, values: values(&[("cpu_seconds", 0.3 * t), ("memory_rss_bytes", 150.0 * MIB)]) }));
    // No CPU of its own: only its process says.
    line(RecordBody::Samples(Samples { subject: cgroup("/system.slice/db.service", 21), values: values(&[("memory_working_set_bytes", 64.0 * MIB)]) }));
    line(RecordBody::Samples(Samples { subject: Subject::Process { key: db.clone() }, values: values(&[("cpu_seconds", 0.25 * t), ("memory_rss_bytes", 60.0 * MIB)]) }));
    line(RecordBody::Samples(Samples { subject: Subject::Host, values: values(&[("cpu_user_seconds", 0.6 * t), ("cpu_system_seconds", 0.2 * t), ("cpu_idle_seconds", 1.2 * t), ("load1", 0.8), ("memory_total_bytes", 4096.0 * MIB), ("memory_available_bytes", 3000.0 * MIB)]) }));
    line(RecordBody::Tick(Tick { id: i + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }));
    lines
}

fn uri(h: &Host, name: &str, from_s: f64, to_s: f64, k: Option<u64>) -> String {
    let k = k.map(|k| format!("&k={k}")).unwrap_or_default();
    format!("/v1/metrics?authority=host:{}&kind=Unit&namespace=-&name={name}&from={}&to={}{k}", h.producer, h.wall(from_s), h.wall(to_s))
}

/// The known values of one series, rounded.
fn known(chart: &Value, incarnation: usize, series: &str) -> Vec<f64> {
    chart["incarnations"][incarnation]["series"][series].as_array().unwrap_or(&vec![]).iter().filter_map(|p| p["value"].as_f64()).map(|v| (v * 1000.0).round() / 1000.0).collect()
}

async fn loaded(metrics: CapState) -> (Arc<MemoryStore>, Host) {
    let store = Arc::new(MemoryStore::default());
    let (mut h, web, db) = host(1, metrics);
    send(&store, None, &h.records()).await;
    let mut seq = 0;
    let lines: Vec<Record> = (0..=20).flat_map(|i| tick(&h, i, &mut seq, &web, &db, 11)).collect();
    send(&store, Some("samples"), &lines).await;
    (store, h)
}

#[tokio::test]
async fn a_unit_is_charted_by_its_own_cgroup_and_never_with_the_ones_it_made_added() {
    let (store, h) = loaded(CapState::Ok).await;
    let (status, answer) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let charts = answer["charts"].as_array().unwrap();
    assert_eq!(charts.len(), 1);
    let chart = &charts[0];
    assert_eq!(chart["path"], "/system.slice/web.service");
    assert_eq!(chart["state"], "ok");
    let cpu = known(chart, 0, "cpu_cores");
    assert!(!cpu.is_empty() && cpu.iter().all(|c| *c == 0.5), "the unit's half CPU, not 0.8 with its child added: {cpu:?}");
    assert!(known(chart, 0, "memory_working_set_bytes").iter().all(|m| *m == 200.0 * MIB));
    assert!(known(chart, 0, "memory_limit_bytes").iter().all(|m| *m == 256.0 * MIB));
    assert_eq!(known(chart, 0, "oom_kills").iter().sum::<f64>(), 1.0, "one kill, counted once");
    assert_eq!(chart["incarnations"][0]["cpu_from_processes"], false);
    // Its host: the busy CPU, every mode but idle.
    let host = &answer["hosts"][0];
    let busy: Vec<f64> = host["series"]["cpu_busy_cores"].as_array().unwrap().iter().filter_map(|p| p["value"].as_f64()).collect();
    assert!(!busy.is_empty() && busy.iter().all(|b| (b - 0.8).abs() < 1e-9), "{busy:?}");
}

#[tokio::test]
async fn a_unit_whose_cpu_its_cgroup_does_not_account_is_charted_from_its_processes_and_says_so() {
    let (store, h) = loaded(CapState::Ok).await;
    let (_, answer) = get(&store, &uri(&h, "db.service", 30.0, 300.0, None), Some(TOKEN)).await;
    let chart = &answer["charts"][0];
    assert_eq!(chart["incarnations"][0]["cpu_from_processes"], true);
    assert!(known(chart, 0, "cpu_cores").iter().all(|c| *c == 0.25));
    assert!(known(chart, 0, "memory_working_set_bytes").iter().all(|m| *m == 64.0 * MIB));
}

#[tokio::test]
async fn a_cgroup_made_again_under_its_path_is_two_lines_and_said_to_be() {
    let store = Arc::new(MemoryStore::default());
    let (mut h, web, db) = host(1, CapState::Ok);
    send(&store, None, &h.records()).await;
    let mut seq = 0;
    // The unit's cgroup is made again at 150 s: a new inode, its counters from zero.
    let lines: Vec<Record> = (0..=20).flat_map(|i| tick(&h, i, &mut seq, &web, &db, if i < 10 { 11 } else { 12 })).collect();
    send(&store, Some("samples"), &lines).await;
    let (_, answer) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), Some(TOKEN)).await;
    let chart = &answer["charts"][0];
    assert_eq!(chart["made_again"], 1);
    assert_eq!(chart["incarnations"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn samples_not_yet_arrived_by_k_are_a_gap_and_arrive_by_a_later_k() {
    let store = Arc::new(MemoryStore::default());
    let (mut h, web, db) = host(1, CapState::Ok);
    send(&store, None, &h.records()).await;
    let mut seq = 0;
    let lines: Vec<Record> = (0..=20).flat_map(|i| tick(&h, i, &mut seq, &web, &db, 11)).collect();
    let half = lines.iter().position(|l| l.boot_ns >= 150 * S).unwrap();
    send(&store, Some("samples"), &lines[..half]).await;
    let (_, early) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), Some(TOKEN)).await;
    let k = early["k"].as_u64().unwrap();
    send(&store, Some("samples"), &lines[half..]).await;
    let (_, again) = get(&store, &uri(&h, "web.service", 30.0, 300.0, Some(k)), Some(TOKEN)).await;
    assert_eq!(again["charts"], early["charts"], "asked by the same K, the same chart");
    let (_, later) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), Some(TOKEN)).await;
    assert!(known(&later["charts"][0], 0, "cpu_cores").len() > known(&early["charts"][0], 0, "cpu_cores").len(), "the late samples, by the later K");
}

#[tokio::test]
async fn a_host_that_reads_no_metrics_says_so_and_draws_no_zero() {
    let store = Arc::new(MemoryStore::default());
    let (mut h, _, _) = host(1, CapState::Absent);
    send(&store, None, &h.records()).await;
    let (status, answer) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["charts"][0]["state"], "off");
    assert_eq!(answer["hosts"][0]["state"], "off");
    assert!(answer["charts"][0]["incarnations"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_window_over_its_bounds_or_without_the_token_is_refused() {
    let (store, h) = loaded(CapState::Ok).await;
    let (status, _) = get(&store, &uri(&h, "web.service", 0.0, 31.0 * 24.0 * 3600.0, None), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a window over 30 days");
    let (status, _) = get(&store, &uri(&h, "web.service", 300.0, 30.0, None), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a window that ends before it begins");
    let (status, _) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), Some("wrong")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = get(&store, &format!("/v1/metrics/host?producers={}&from={}&to={}", h.producer, h.wall(30.0), h.wall(300.0)), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_workload_of_the_same_name_on_another_host_is_another_chart() {
    let store = Arc::new(MemoryStore::default());
    for n in [1, 2] {
        let (mut h, web, db) = host(n, CapState::Ok);
        send(&store, None, &h.records()).await;
        let mut seq = 0;
        let lines: Vec<Record> = (0..=20).flat_map(|i| tick(&h, i, &mut seq, &web, &db, 11)).collect();
        send(&store, Some("samples"), &lines).await;
    }
    let (one, _, _) = host(1, CapState::Ok);
    let (_, answer) = get(&store, &uri(&one, "web.service", 30.0, 300.0, None), Some(TOKEN)).await;
    let charts = answer["charts"].as_array().unwrap();
    assert_eq!(charts.len(), 1);
    assert_eq!(charts[0]["producer"], one.producer.to_string());
    assert_eq!(answer["hosts"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_cgroup_the_agent_could_not_read_says_why_and_draws_nothing() {
    use infr_model::v2::{Scope, ScopeResult};
    let store = Arc::new(MemoryStore::default());
    let (mut h, _, _) = host(1, CapState::Ok);
    send(&store, None, &h.records()).await;
    let reason = "/system.slice/web.service: nothing accounts it";
    let lines: Vec<Record> = (0..=20u64)
        .map(|i| Record {
            v: V2,
            producer: h.producer,
            epoch: h.epoch,
            seq: i,
            boot_id: h.boot_id.clone(),
            boot_ns: i * 15 * S,
            wall_ns: h.wall(i as f64 * 15.0),
            body: RecordBody::Tick(Tick { id: i + 1, interval_s: 15, late_s: 0.0, scopes: vec![ScopeResult { scope: Scope::Metrics { what: "cgroups".into() }, complete: false, reason: Some(reason.into()) }] }),
        })
        .collect();
    send(&store, Some("samples"), &lines).await;
    let (_, answer) = get(&store, &uri(&h, "web.service", 30.0, 300.0, None), Some(TOKEN)).await;
    assert_eq!(answer["charts"][0]["state"]["failed"], reason);
    assert!(answer["charts"][0]["incarnations"].as_array().unwrap().is_empty());
}

// Host charts, workload membership at `members_at` and the overview are checked on both stores.

use infr_resolve::testkit::cid;
use infr_server::store::{Registry, Store, Stream};

/// Lines stored as the gateway stores a batch of them.
async fn put<S: Store>(store: &S, tenant: &str, stream: Stream, lines: Vec<Record>) {
    let (producer, epoch, last) = (lines[0].producer, lines[0].epoch, lines.last().unwrap().seq);
    let text: Vec<String> = lines.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
    let batch = lines.into_iter().zip(text.iter().map(String::as_str)).collect();
    infr_server::gateway::store(store, tenant, stream, producer, epoch, batch, last).await.unwrap();
}

async fn ask<S: Store + Registry>(store: &Arc<S>, tenant: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::get(uri).header("authorization", format!("Bearer {TOKEN}")).body(Body::empty()).unwrap();
    let answer = api::router(Arc::clone(store), tenant.to_string(), TOKEN.to_string()).oneshot(request).await.unwrap();
    let status = answer.status();
    let bytes = answer.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn sql_store() -> Option<Arc<infr_server::store_sql::SqlStore>> {
    common::sql_store().await.map(Arc::new)
}

fn sql_tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

const POD: &str = "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod5abc.slice";

/// Two hosts, scanned and sampled every 15 s to 300 s.
///
/// Host 1: web.service, whose process is in a cgroup the unit made below its own, and whose
/// own cgroup is made again at 165 s; db.service, whose cgroup has no CPU of its own; the
/// program backup.sh, in a session's cgroup; job.service, which exits at 150 s; and one pod of
/// the Kubernetes workload shop/api. Host 2: api's other pod, whose samples stop at 150 s. The
/// first host has a disk, an interface and a mount.
fn scene() -> (Host, Host) {
    let mut one = Host::new(1);
    one.coverage(&[("metrics", CapState::Ok)]);
    let mut two = Host::new(2);
    two.coverage(&[("metrics", CapState::Ok)]);
    for i in 0..=20 {
        let t = i as f64 * 15.0;
        one.at(t).scan();
        two.at(t).scan();
        if i == 0 {
            one.see(one.process(100, 1, "/usr/bin/web", "/system.slice/web.service/worker"));
            one.see(one.process(200, 1, "/usr/bin/db", "/system.slice/db.service"));
            one.see(one.process(300, 1, "/usr/bin/backup.sh", "/user.slice/user-1000.slice"));
            one.see(one.process(500, 1, "/usr/bin/job", "/system.slice/job.service"));
            one.see(one.contained(400, 1, "/app/api", &cid('a'), true));
            one.see(one.pod_container(&cid('a'), "api-6b485bd647-f8k9q", "shop", "api"));
            two.see(two.contained(400, 1, "/app/api", &cid('b'), true));
            two.see(two.pod_container(&cid('b'), "api-6b485bd647-v2n6p", "shop", "api"));
        }
        if i == 10 {
            let job = one.process(500, 1, "/usr/bin/job", "/system.slice/job.service");
            one.unsee(&job, 10);
        }
    }
    (one, two)
}

/// The samples of tick `i`, at `15 i` seconds, of host `n` of the scene.
fn scene_tick(h: &Host, n: u8, i: u64, seq: &mut u64) -> Vec<Record> {
    let t = (i * 15) as f64;
    let mut lines = Vec::new();
    let mut line = |body: RecordBody| {
        lines.push(Record { v: V2, producer: h.producer, epoch: h.epoch, seq: *seq, boot_id: h.boot_id.clone(), boot_ns: i * 15 * S, wall_ns: h.wall(t), body });
        *seq += 1;
    };
    let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>();
    let mut samples = |subject: Subject, pairs: &[(&str, f64)]| line(RecordBody::Samples(Samples { subject, values: values(pairs) }));
    if n == 1 {
        let web = if i < 11 { 11 } else { 12 };
        // Made again at 165 s: its counters start from zero.
        let since = if i < 11 { t } else { t - 165.0 };
        samples(cgroup("/system.slice/web.service", web), &[("cpu_seconds", 0.5 * since), ("cpu_limit_cores", 2.0), ("memory_working_set_bytes", 200.0 * MIB), ("memory_limit_bytes", 256.0 * MIB)]);
        samples(cgroup("/system.slice/web.service/worker", 900), &[("cpu_seconds", 0.3 * t)]);
        samples(Subject::Process { key: h.pkey(100, 1) }, &[("cpu_seconds", 0.3 * t), ("memory_rss_bytes", 150.0 * MIB)]);
        samples(cgroup("/system.slice/db.service", 21), &[("memory_working_set_bytes", 64.0 * MIB)]);
        samples(Subject::Process { key: h.pkey(200, 1) }, &[("cpu_seconds", 0.25 * t), ("memory_rss_bytes", 60.0 * MIB)]);
        samples(Subject::Process { key: h.pkey(300, 1) }, &[("cpu_seconds", 0.1 * t), ("memory_rss_bytes", 30.0 * MIB)]);
        samples(cgroup(POD, 41), &[("cpu_seconds", 0.4 * t), ("cpu_limit_cores", 1.0), ("memory_working_set_bytes", 100.0 * MIB)]);
        if i <= 10 {
            samples(cgroup("/system.slice/job.service", 31), &[("cpu_seconds", 0.25 * t), ("memory_working_set_bytes", 10.0 * MIB)]);
        }
        samples(Subject::Disk { device: "sda".into() }, &[("read_bytes", 1000.0 * t), ("write_bytes", 500.0 * t), ("io_seconds", 0.1 * t)]);
        samples(Subject::Interface { name: "eth0".into(), index: 2 }, &[("rx_bytes", 2000.0 * t), ("tx_bytes", 3000.0 * t), ("rx_errors", 0.0), ("tx_errors", 0.0), ("rx_dropped", 0.0), ("tx_dropped", 0.0)]);
        samples(Subject::Mount { path: "/".into(), device: "sda1".into() }, &[("available_bytes", 10_000.0 * MIB), ("size_bytes", 20_000.0 * MIB), ("inodes_free", 1e6)]);
    } else if i <= 10 {
        samples(cgroup(POD, 42), &[("cpu_seconds", 0.2 * t), ("cpu_limit_cores", 1.0), ("memory_working_set_bytes", 80.0 * MIB)]);
    }
    samples(Subject::Host, &[("cpu_user_seconds", 0.6 * t), ("cpu_system_seconds", 0.2 * t), ("cpu_idle_seconds", 1.2 * t), ("cpus", 2.0), ("load1", 0.8), ("memory_total_bytes", 4096.0 * MIB), ("memory_available_bytes", 3000.0 * MIB)]);
    line(RecordBody::Tick(Tick { id: i + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }));
    lines
}

/// The scene stored, and its two hosts to ask by.
async fn scene_stored<S: Store>(store: &S, tenant: &str) -> (Host, Host) {
    let (mut one, mut two) = scene();
    for (n, h) in [(1u8, &mut one), (2, &mut two)] {
        put(store, tenant, Stream::Records, h.records()).await;
        let mut seq = 0;
        let lines: Vec<Record> = (0..=20).flat_map(|i| scene_tick(h, n, i, &mut seq)).collect();
        put(store, tenant, Stream::Samples, lines).await;
    }
    (one, two)
}

fn cluster(one: &Host, two: &Host) -> String {
    format!("cluster=lab&producers={},{}", one.producer, two.producer)
}

/// The service page's host part and the host route are one answer.
async fn the_host_route_is_the_workload_routes_host_part<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (one, _) = scene_stored(&*store, tenant).await;
    let (from, to) = (one.wall(30.0), one.wall(300.0));
    let (status, workload) = ask(&store, tenant, &format!("/v1/metrics?authority=host:{}&kind=Unit&namespace=-&name=web.service&from={from}&to={to}", one.producer)).await;
    assert_eq!(status, StatusCode::OK, "{workload}");
    let (status, host) = ask(&store, tenant, &format!("/v1/metrics/host?producers={}&from={from}&to={to}", one.producer)).await;
    assert_eq!(status, StatusCode::OK, "{host}");
    let part = &workload["hosts"][0];
    assert_eq!(host["series"], part["series"], "the same series");
    assert_eq!(host["devices"], part["devices"], "the same devices");
    assert_eq!(host["state"], part["state"]);
    assert_eq!(host["interval_ns"], workload["interval_ns"]);
    let busy: Vec<f64> = host["series"]["cpu_busy_cores"].as_array().unwrap().iter().filter_map(|p| p["value"].as_f64()).collect();
    assert!(!busy.is_empty() && busy.iter().all(|b| (b - 0.8).abs() < 1e-9), "every mode but idle: {busy:?}");
    let devices = host["devices"].as_array().unwrap();
    let subjects: Vec<&str> = devices.iter().map(|d| d["subject"].as_str().unwrap()).collect();
    assert_eq!(subjects.len(), 3, "a disk, an interface and a mount: {subjects:?}");
    assert!(subjects.iter().any(|s| s.starts_with("{\"disk\"")) && subjects.iter().any(|s| s.starts_with("{\"interface\"")) && subjects.iter().any(|s| s.starts_with("{\"mount\"")));
    let disk = devices.iter().find(|d| d["subject"].as_str().unwrap().starts_with("{\"disk\"")).unwrap();
    assert!(disk["series"]["read_bytes"].as_array().unwrap().iter().filter_map(|p| p["value"].as_f64()).all(|v| (v - 1000.0).abs() < 1e-6));
}

/// A service that exits between V and the window's end is charted by its members at V.
async fn members_are_chosen_at_members_at<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (one, _) = scene_stored(&*store, tenant).await;
    let (from, to) = (one.wall(30.0), one.wall(300.0));
    let base = format!("/v1/metrics?authority=host:{}&kind=Unit&namespace=-&name=job.service&from={from}&to={to}", one.producer);
    let (status, gone) = ask(&store, tenant, &base).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "chosen at the window's end, job.service had exited: {gone}");
    let v = one.wall(100.0);
    let (status, answer) = ask(&store, tenant, &format!("{base}&members_at={v}")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["members_at"].as_u64(), Some(v));
    assert_eq!(answer["at"].as_u64(), Some(v));
    assert_eq!(answer["to"].as_u64(), Some(to), "the window is as asked");
    let chart = &answer["charts"][0];
    assert_eq!(chart["path"], "/system.slice/job.service");
    let cpu: Vec<Option<f64>> = chart["incarnations"][0]["series"]["cpu_cores"].as_array().unwrap().iter().map(|p| p["value"].as_f64().map(|v| (v * 1000.0).round() / 1000.0)).collect();
    assert_eq!(cpu.len(), 18);
    assert_eq!(cpu[..8], [Some(0.25); 8], "its CPU while it ran: {cpu:?}");
    assert!(cpu[8..].iter().all(Option::is_none), "and a gap after it exited, not a zero: {cpu:?}");
    // Outside the window, or not a time: refused, with the reason.
    let (status, why) = ask(&store, tenant, &format!("{base}&members_at={}", one.wall(301.0))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(why["error"].as_str().unwrap().contains("members_at"), "{why}");
    assert_eq!(ask(&store, tenant, &format!("{base}&members_at=soon")).await.0, StatusCode::BAD_REQUEST);
}

/// Values rounded to a thousandth, absent kept absent.
fn rounded(series: &Value) -> Vec<Option<f64>> {
    series["values"].as_array().unwrap_or_else(|| panic!("no values: {series}")).iter().map(|v| v.as_f64().map(|v| (v * 1000.0).round() / 1000.0)).collect()
}

fn reporting(series: &Value) -> Vec<u64> {
    series["reporting"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect()
}

fn one_workload<'a>(answer: &'a Value, name: &str) -> &'a Value {
    answer["workloads"].as_array().unwrap().iter().find(|w| w["workload"]["name"] == name).unwrap_or_else(|| panic!("{name} is not in {answer}"))
}

/// The overview, against totals worked out by hand.
async fn the_overview_adds_what_each_workload_used<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (one, two) = scene_stored(&*store, tenant).await;
    let (from, to) = (one.wall(30.0), one.wall(300.0));
    let (status, a) = ask(&store, tenant, &format!("/v1/metrics/overview?from={from}&to={to}&step_s=15&{}", cluster(&one, &two))).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["step_ns"].as_u64(), Some(15 * S));
    let steps = a["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 18);
    assert_eq!(steps[0].as_u64(), Some(from));
    let mib = |n: f64| Some(n * MIB);
    // A unit's own cgroup, never with the one it made below it added; a gap where its cgroup was
    // made again and neither incarnation has two readings.
    let web = one_workload(&a, "web.service");
    assert_eq!(web["of"], 1);
    let mut cpu = vec![Some(0.5); 18];
    cpu[8] = None;
    assert_eq!(rounded(&web["cpu_cores"]), cpu, "{web}");
    assert_eq!(rounded(&web["cpu_limit_cores"]), vec![Some(2.0); 18]);
    assert_eq!(rounded(&web["memory_bytes"]), vec![mib(200.0); 18]);
    assert_eq!(web["contributors"][0]["memory"], "working_set");
    assert_eq!(web["contributors"][0]["made_again"], 1);
    // A cgroup with no CPU of its own: its processes' CPU, and the cgroup's memory.
    let db = one_workload(&a, "db.service");
    assert_eq!(rounded(&db["cpu_cores"]), vec![Some(0.25); 18]);
    assert_eq!(rounded(&db["memory_bytes"]), vec![mib(64.0); 18]);
    assert_eq!(db["contributors"][0]["cpu_from_processes"], true);
    // A program in no cgroup of its own: its process, and its resident memory.
    let backup = one_workload(&a, "backup.sh");
    assert_eq!(rounded(&backup["cpu_cores"]), vec![Some(0.1); 18]);
    assert_eq!(rounded(&backup["memory_bytes"]), vec![mib(30.0); 18]);
    assert_eq!(backup["contributors"][0]["memory"], "rss");
    assert!(rounded(&backup["cpu_limit_cores"]).iter().all(Option::is_none), "no limit is not a limit of zero");
    // Two pods on two hosts, added; the second's samples stop at 150 s, and the total says so.
    let api = one_workload(&a, "api");
    assert_eq!(api["workload"]["authority"], "cluster:lab");
    assert_eq!(api["of"], 2);
    let mut cpu = vec![Some(0.6); 8];
    cpu.extend([Some(0.4); 10]);
    assert_eq!(rounded(&api["cpu_cores"]), cpu, "{api}");
    let mut seen = vec![2; 8];
    seen.extend([1; 10]);
    assert_eq!(reporting(&api["cpu_cores"]), seen, "a total from fewer contributors says how many");
    let mut memory = vec![mib(180.0); 9];
    memory.extend([mib(100.0); 9]);
    assert_eq!(rounded(&api["memory_bytes"]), memory);
    assert_eq!(rounded(&api["cpu_limit_cores"])[..8], [Some(2.0); 8]);
    // Each pod with its name and its own values, before the two are added: the Cluster
    // Resources leaders are pods, not workloads.
    let pod = |producer: infr_model::v2::Id128| api["contributors"].as_array().unwrap().iter().find(|c| c["producer"] == producer.to_string()).unwrap_or_else(|| panic!("no contributor on {producer}: {api}"));
    let own = |values: &Value| rounded(&serde_json::json!({ "values": values }));
    let (first, second) = (pod(one.producer), pod(two.producer));
    assert_eq!((&first["kind"], &first["pod"]), (&serde_json::json!("pod"), &serde_json::json!("api-6b485bd647-f8k9q")), "{first}");
    assert_eq!(own(&first["cpu_cores"]), vec![Some(0.4); 18]);
    assert_eq!(own(&first["memory_bytes"]), vec![mib(100.0); 18]);
    assert_eq!(second["pod"], "api-6b485bd647-v2n6p");
    let mut cpu = vec![Some(0.2); 8];
    cpu.extend([None; 10]);
    assert_eq!(own(&second["cpu_cores"]), cpu, "its samples stop at 150 s: a gap, not a zero");
    let mut memory = vec![mib(80.0); 9];
    memory.extend([None; 9]);
    assert_eq!(own(&second["memory_bytes"]), memory);
    // A unit is in no pod, and its own values are its workload's.
    assert_eq!(web["contributors"][0]["pod"], Value::Null);
    assert_eq!(own(&web["contributors"][0]["cpu_cores"]), rounded(&web["cpu_cores"]));
    // job.service had exited by the window's end: not a member there.
    assert!(a["workloads"].as_array().unwrap().iter().all(|w| w["workload"]["name"] != "job.service"));
    let (_, at_v) = ask(&store, tenant, &format!("/v1/metrics/overview?from={from}&to={to}&step_s=15&members_at={}&{}", one.wall(100.0), cluster(&one, &two))).await;
    let job = one_workload(&at_v, "job.service");
    assert_eq!(rounded(&job["cpu_cores"])[..8], [Some(0.25); 8]);
    // A coarser step: the two incarnations of web.service's cgroup are joined over the time
    // each covers, not added.
    let (_, coarse) = ask(&store, tenant, &format!("/v1/metrics/overview?from={}&to={to}&step_s=60&{}", one.wall(60.0), cluster(&one, &two))).await;
    let web = one_workload(&coarse, "web.service");
    assert_eq!(rounded(&web["cpu_cores"]), vec![Some(0.5); 4], "{web}");
    assert_eq!(rounded(&web["memory_bytes"]), vec![mib(200.0); 4]);
    assert_eq!(web["cpu_cores"]["covered"][1].as_f64(), Some(0.75), "45 s of the bucket from 120 s are covered");
}

/// What `/v1/metrics` gives for one workload, added as the overview adds it: each chart's
/// incarnations joined over the time each covers, and the charts added.
fn added(charts: &Value, cpu: &str, memory: (&str, &str)) -> (Vec<Option<f64>>, Vec<Option<f64>>, Vec<u64>) {
    let charts = charts.as_array().unwrap();
    let n = charts.iter().flat_map(|c| c["incarnations"].as_array().unwrap()).filter_map(|i| i["series"][cpu].as_array().map(Vec::len)).max().unwrap_or(0);
    let joined = |c: &Value, metric: &str, i: usize| -> Option<f64> {
        let (mut sum, mut weight) = (0.0, 0.0);
        for inc in c["incarnations"].as_array().unwrap() {
            if let Some(p) = inc["series"][metric].as_array().and_then(|s| s.get(i))
                && let Some(v) = p["value"].as_f64()
            {
                let w = p["covered"].as_f64().unwrap().max(1e-9);
                sum += v * w;
                weight += w;
            }
        }
        (weight > 0.0).then(|| sum / weight)
    };
    let (mut cpus, mut mems, mut seen) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..n {
        let per: Vec<Option<f64>> = charts.iter().map(|c| joined(c, cpu, i)).collect();
        let mem: Vec<Option<f64>> = charts.iter().map(|c| joined(c, if c["kind"] == "process" { memory.1 } else { memory.0 }, i)).collect();
        let total = |v: &[Option<f64>]| if v.iter().all(Option::is_none) { None } else { Some((v.iter().flatten().sum::<f64>() * 1000.0).round() / 1000.0) };
        cpus.push(total(&per));
        mems.push(total(&mem));
        seen.push(per.iter().filter(|v| v.is_some()).count() as u64);
    }
    (cpus, mems, seen)
}

/// At 240 steps the overview is `/v1/metrics` for each workload, added; at more it is refused.
async fn the_overview_is_the_metrics_route_per_workload<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (one, two) = scene_stored(&*store, tenant).await;
    // An hour of 15 s, ending at 300 s: the 240 buckets `/v1/metrics` makes of it.
    let to = one.wall(300.0);
    let from = to - 3600 * S;
    let (status, a) = ask(&store, tenant, &format!("/v1/metrics/overview?from={from}&to={to}&step_s=15&{}", cluster(&one, &two))).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["steps"].as_array().unwrap().len(), 240);
    let workloads = a["workloads"].as_array().unwrap();
    assert_eq!(workloads.len(), 4, "{a}");
    for w in workloads {
        let key = &w["workload"];
        let uri = format!("/v1/metrics?authority={}&kind={}&namespace={}&name={}&from={from}&to={to}&{}", key["authority"].as_str().unwrap(), key["kind"].as_str().unwrap(), key["namespace"].as_str().unwrap(), key["name"].as_str().unwrap(), cluster(&one, &two));
        let (status, per) = ask(&store, tenant, &uri).await;
        assert_eq!(status, StatusCode::OK, "{per}");
        assert_eq!(per["charts"][0]["incarnations"][0]["series"]["cpu_cores"].as_array().map(Vec::len), Some(240), "{per}");
        let (cpu, memory, seen) = added(&per["charts"], "cpu_cores", ("memory_working_set_bytes", "memory_rss_bytes"));
        assert_eq!(rounded(&w["cpu_cores"]), cpu, "{}", key["name"]);
        assert_eq!(rounded(&w["memory_bytes"]), memory, "{}", key["name"]);
        assert_eq!(reporting(&w["cpu_cores"]), seen, "{}", key["name"]);
        assert_eq!(w["of"].as_u64(), Some(per["charts"].as_array().unwrap().len() as u64));
    }
    // One step more than 240: refused, with the reason.
    for uri in [format!("/v1/metrics/overview?from={from}&to={}&step_s=15", to + 15 * S), format!("/v1/metrics/overview?from={from}&to={to}&step_s=14")] {
        let (status, why) = ask(&store, tenant, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert!(why["error"].as_str().unwrap().contains("240"), "{why}");
    }
    // A window over 30 days, one that ends before it begins, and a step under a second.
    for uri in [format!("/v1/metrics/overview?from={from}&to={}&step_s=86400", from + 31 * 24 * 3600 * S), format!("/v1/metrics/overview?from={to}&to={from}&step_s=15"), format!("/v1/metrics/overview?from={from}&to={to}&step_s=0.5")] {
        assert_eq!(ask(&store, tenant, &uri).await.0, StatusCode::BAD_REQUEST, "{uri}");
    }
}

/// The pair of samples that crosses the window's end gives the last bucket its share. Host 1 is
/// read at 0, 15, 30 and 45 s, then a second late at 61 s, and at 75 s: half a CPU busy all along.
/// Its load is 0.8 until 60 s and 5 after, and a disk is first read at 61 s.
async fn the_last_bucket_has_its_share_of_the_pair_that_crosses_the_end<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let mut h = Host::new(1);
    h.coverage(&[("metrics", CapState::Ok)]);
    for t in [0.0, 15.0, 30.0, 45.0, 60.0, 75.0] {
        h.at(t).scan();
    }
    put(&*store, tenant, Stream::Records, h.records()).await;
    let mut lines = Vec::new();
    for (i, t) in [0u64, 15, 30, 45, 61, 75].into_iter().enumerate() {
        let record = |seq: u64, body: RecordBody| Record { v: V2, producer: h.producer, epoch: h.epoch, seq, boot_id: h.boot_id.clone(), boot_ns: t * S, wall_ns: h.wall(t as f64), body };
        let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>();
        let load = if t <= 60 { 0.8 } else { 5.0 };
        let seq = lines.len() as u64;
        lines.push(record(seq, RecordBody::Samples(Samples { subject: Subject::Host, values: values(&[("cpu_user_seconds", 0.5 * t as f64), ("cpu_idle_seconds", 1.5 * t as f64), ("load1", load)]) })));
        if t > 60 {
            lines.push(record(seq + 1, RecordBody::Samples(Samples { subject: Subject::Disk { device: "sdb".into() }, values: values(&[("read_bytes", 1000.0 * t as f64)]) })));
        }
        let seq = lines.len() as u64;
        lines.push(record(seq, RecordBody::Tick(Tick { id: i as u64 + 1, interval_s: 15, late_s: 0.0, scopes: vec![] })));
    }
    put(&*store, tenant, Stream::Samples, lines).await;
    let (status, host) = ask(&store, tenant, &format!("/v1/metrics/host?producers={}&from={}&to={}", h.producer, h.wall(0.0), h.wall(60.0))).await;
    assert_eq!(status, StatusCode::OK, "{host}");
    let points = |name: &str| host["series"][name].as_array().unwrap_or_else(|| panic!("no {name}: {host}")).clone();
    let busy = points("cpu_busy_cores");
    assert_eq!(busy.len(), 4, "{host}");
    let values: Vec<Option<f64>> = busy.iter().map(|p| p["value"].as_f64().map(|v| (v * 1000.0).round() / 1000.0)).collect();
    assert_eq!(values, vec![Some(0.5); 4], "the bucket from 45 s has its share of the 45 s to 61 s difference: {busy:?}");
    assert_eq!(busy[3]["covered"].as_f64(), Some(1.0), "{busy:?}");
    // What was read after the end is no reading in the window.
    assert!(points("load1").iter().filter_map(|p| p["value"].as_f64()).all(|v| v == 0.8), "{host}");
    assert!(host["devices"].as_array().unwrap().is_empty(), "a disk first read after the end: {host}");
}

/// With 1,500 units and no samples, the figures alone exceed 8 MiB at 240 steps.
/// At 180 steps the figures fit, but the complete response exceeds the limit.
async fn many_units() -> (Arc<MemoryStore>, u64, u64) {
    let store = Arc::new(MemoryStore::default());
    let mut h = Host::new(1);
    h.coverage(&[("metrics", CapState::Ok)]);
    h.at(0.0).scan();
    for i in 0..1_500u32 {
        h.see(h.process(1_000 + i, 1, "/usr/bin/w", &format!("/system.slice/w{i}.service")));
    }
    for i in 1..=20 {
        h.at(i as f64 * 15.0).scan();
    }
    put(&*store, TENANT, Stream::Records, h.records()).await;
    let to = h.wall(300.0);
    (store, to - 3600 * S, to)
}

#[tokio::test]
async fn an_overview_that_cannot_fit_is_refused_by_its_workloads_and_steps_before_it_is_built() {
    let (store, from, to) = many_units().await;
    let (status, why) = ask(&store, TENANT, &format!("/v1/metrics/overview?from={from}&to={to}&step_s=15")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
    let why = why["error"].as_str().unwrap().to_string();
    assert!(why.contains("1500 workloads of 240 steps"), "refused by its workloads and steps, before anything was built: {why}");
}

#[tokio::test]
async fn an_overview_past_its_bytes_is_stopped_where_it_passes_them() {
    let (store, from, to) = many_units().await;
    let (status, why) = ask(&store, TENANT, &format!("/v1/metrics/overview?from={from}&to={to}&step_s=20")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
    let why = why["error"].as_str().unwrap().to_string();
    assert!(why.contains("8388608"), "{why}");
    // "... at workload I of N."
    let at: Vec<u64> = why.split("at workload ").nth(1).and_then(|rest| rest.split('.').next()).unwrap_or_else(|| panic!("where it stopped: {why}")).split(" of ").map(|n| n.parse().unwrap()).collect();
    assert!(at.len() == 2 && at[0] < at[1], "stopped where it passed the bytes, before the last workload was built: {why}");
}

#[tokio::test]
async fn the_last_bucket_has_its_share_of_the_pair_that_crosses_the_end_in_memory() {
    the_last_bucket_has_its_share_of_the_pair_that_crosses_the_end(Arc::new(MemoryStore::default()), TENANT).await;
}

#[tokio::test]
async fn sql_the_last_bucket_has_its_share_of_the_pair_that_crosses_the_end() {
    let Some(store) = sql_store().await else { return };
    the_last_bucket_has_its_share_of_the_pair_that_crosses_the_end(store, &sql_tenant("t-last-bucket")).await;
}

#[tokio::test]
async fn the_host_route_is_the_workload_routes_host_part_in_memory() {
    the_host_route_is_the_workload_routes_host_part(Arc::new(MemoryStore::default()), TENANT).await;
}

#[tokio::test]
async fn sql_the_host_route_is_the_workload_routes_host_part() {
    let Some(store) = sql_store().await else { return };
    the_host_route_is_the_workload_routes_host_part(store, &sql_tenant("t-host-route")).await;
}

#[tokio::test]
async fn members_are_chosen_at_members_at_in_memory() {
    members_are_chosen_at_members_at(Arc::new(MemoryStore::default()), TENANT).await;
}

#[tokio::test]
async fn sql_members_are_chosen_at_members_at() {
    let Some(store) = sql_store().await else { return };
    members_are_chosen_at_members_at(store, &sql_tenant("t-members-at")).await;
}

#[tokio::test]
async fn the_overview_adds_what_each_workload_used_in_memory() {
    the_overview_adds_what_each_workload_used(Arc::new(MemoryStore::default()), TENANT).await;
}

#[tokio::test]
async fn sql_the_overview_adds_what_each_workload_used() {
    let Some(store) = sql_store().await else { return };
    the_overview_adds_what_each_workload_used(store, &sql_tenant("t-overview")).await;
}

#[tokio::test]
async fn the_overview_is_the_metrics_route_per_workload_in_memory() {
    the_overview_is_the_metrics_route_per_workload(Arc::new(MemoryStore::default()), TENANT).await;
}

#[tokio::test]
async fn sql_the_overview_is_the_metrics_route_per_workload() {
    let Some(store) = sql_store().await else { return };
    the_overview_is_the_metrics_route_per_workload(store, &sql_tenant("t-overview-parity")).await;
}

/// The samples of a host's last scans arrive after the scans. The newest moment, where a following
/// page asks, waits for them: a host is never said to have no reading only because its readings
/// are on their way. A host whose samples stopped long before its scans does not hold it back.
#[tokio::test]
async fn the_newest_moment_waits_for_each_hosts_samples() {
    let newest = async |samples_to: u64| {
        let store = Arc::new(MemoryStore::default());
        let (mut h, web, db) = host(1, CapState::Ok);
        send(&store, None, &h.records()).await;
        let mut seq = 0;
        let lines: Vec<Record> = (0..=samples_to / 15).flat_map(|i| tick(&h, i, &mut seq, &web, &db, 11)).collect();
        send(&store, Some("samples"), &lines).await;
        let (status, answer) = get(&store, "/v1/graph?at=newest", Some(TOKEN)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        (answer["at"].as_u64(), h)
    };
    // Scans to 300 s, samples to 270 s.
    let (at, h) = newest(270).await;
    assert_eq!(at, Some(h.wall(270.0)));
    // Samples that stopped at 30 s, four minutes before the last scan: the scans alone.
    let (at, h) = newest(30).await;
    assert_eq!(at, Some(h.wall(300.0)));
}

/// Reads of samples past the server's bound wait their turn at the server, not at the database:
/// each may take its part of the database's memory, and a page asks for every host's at once.
#[tokio::test]
async fn reads_of_samples_past_the_bound_wait_their_turn() {
    use std::time::Duration;
    let (store, h) = loaded(CapState::Ok).await;
    let held = store.hold_sample_reads();
    let bound = api::SAMPLE_READS;
    let uri = format!("/v1/metrics/host?producers={}&from={}&to={}", h.producer, h.wall(30.0), h.wall(300.0));
    let asked: Vec<_> = (0..2 * bound)
        .map(|_| {
            let (store, uri) = (Arc::clone(&store), uri.clone());
            tokio::spawn(async move { get(&store, &uri, Some(TOKEN)).await })
        })
        .collect();
    let reached = async {
        while held.now() < bound {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), reached).await.expect("the bound's worth of reads reach the store");
    // Time for the rest to reach it too, were they let.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!((held.now(), held.most()), (bound, bound), "as many reads at once as the bound, and no more");
    held.open();
    for answer in asked {
        let (status, answer) = answer.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    assert_eq!(held.most(), bound, "the rest, each in its turn");
}

#[tokio::test]
async fn devices_no_and_hosts_no_omit_unused_payloads() {
    let store = Arc::new(MemoryStore::default());
    let (one, _) = scene_stored(&*store, TENANT).await;
    let (from, to) = (one.wall(30.0), one.wall(300.0));
    let (status, host_slim) = ask(&store, TENANT, &format!("/v1/metrics/host?producers={}&from={from}&to={to}&devices=no", one.producer)).await;
    assert_eq!(status, StatusCode::OK, "{host_slim}");
    assert!(host_slim["devices"].as_array().unwrap().is_empty(), "devices=no omits devices: {host_slim}");
    assert!(host_slim["series"]["cpu_busy_cores"].is_array(), "host CPU series still present");

    let (status, wk_slim) = ask(&store, TENANT, &format!("/v1/metrics?authority=host:{}&kind=Unit&namespace=-&name=web.service&from={from}&to={to}&hosts=no&devices=no", one.producer)).await;
    assert_eq!(status, StatusCode::OK, "{wk_slim}");
    assert!(wk_slim["hosts"].as_array().unwrap().is_empty(), "hosts=no omits hosts: {wk_slim}");
    assert!(!wk_slim["charts"].as_array().unwrap().is_empty(), "workload charts still present");
}
