//! `/v1/listeners` and `/v1/listeners/diff`: what listened where at V by K, and what changed
//! between two times, from the listening sockets every scan records.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infr_model::v2::{Object, ProcessKey};
use infr_resolve::testkit::Host;
use infr_server::api;
use infr_server::store::{Intent, Store, Stream, query_id, row};
use infr_server::store_memory::MemoryStore;
use serde_json::Value;
use tower::ServiceExt;

const TENANT: &str = "default";
const TOKEN: &str = "test-token";

async fn store(store: &MemoryStore, mut h: Host) {
    let records = h.records();
    let i = Intent { query_id: query_id(), stream: Stream::Records, producer: records[0].producer, epoch: records[0].epoch, first_seq: 0, last_seq: records.len() as u64 - 1, rows: 0 };
    let first = store.reserve(TENANT, records.len() as u64, &i).await.unwrap();
    let rows: Vec<_> = records.into_iter().enumerate().map(|(n, r)| row(first + n as u64, r)).collect();
    store.insert(TENANT, &i.query_id, &rows).await.unwrap();
    let last = rows.last().unwrap().stored.k;
    store.acknowledge(TENANT, Stream::Records, i.producer, i.epoch, &[(0, i.last_seq)], last, Some(&i.query_id)).await.unwrap();
}

async fn get(store: &Arc<MemoryStore>, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::get(uri);
    if let Some(t) = token {
        request = request.header("authorization", format!("Bearer {t}"));
    }
    let answer = api::router(Arc::clone(store), TENANT.to_string(), TOKEN.to_string()).oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = answer.status();
    (status, serde_json::from_slice(&answer.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
}

fn names(holders: &Value) -> Vec<String> {
    let mut n: Vec<String> = holders.as_array().unwrap().iter().filter_map(|h| h["workload"]["name"].as_str().map(str::to_string)).collect();
    n.sort();
    n
}

/// a.service and b.service. Until 30 s a holds 7001 with b; then a gives it up and b keeps it
/// (the same socket, handed on). At 40 s a binds 127.0.0.1:7002, which at 60 s it gives up for
/// 0.0.0.0:7002. A socket unit lists 7001.
fn host() -> (Host, ProcessKey, ProcessKey) {
    let mut h = Host::new(1);
    h.at(0.0).scan();
    h.see(h.process(100, 1, "/usr/bin/a", "/system.slice/a.service"));
    h.see(h.process(200, 1, "/usr/bin/b", "/system.slice/b.service"));
    let (a, b) = (h.pkey(100, 1), h.pkey(200, 1));
    h.see(h.socket_unit("/etc/systemd/system/a.socket", &["0.0.0.0:7001"], Some("a.service"), false));
    let shared = h.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], &[a.clone(), b.clone()]);
    h.see(shared.clone());
    for t in [10.0, 20.0, 30.0] {
        h.at(t).scan();
    }
    let Object::Listener(mut handed) = shared else { unreachable!() };
    handed.holders = vec![b.clone()];
    h.see(Object::Listener(handed));
    h.at(40.0).scan();
    let local = h.listener(12, "127.0.0.1:7002", &["127.0.0.1:7002"], std::slice::from_ref(&a));
    h.see(local.clone());
    h.at(50.0).scan();
    h.at(60.0).scan();
    h.unsee(&local, 5);
    h.see(h.listener(13, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&a)));
    for t in [70.0, 80.0, 90.0] {
        h.at(t).scan();
    }
    (h, a, b)
}

/// The store, and the host's clock to ask by.
async fn loaded() -> (Arc<MemoryStore>, Host) {
    let memory = Arc::new(MemoryStore::default());
    store(&memory, host().0).await;
    (memory, host().0)
}

#[tokio::test]
async fn what_listened_at_v_with_its_holders_their_workloads_and_a_socket_units_hint() {
    let (memory, h) = loaded().await;
    let (status, answer) = get(&memory, &format!("/v1/listeners?at={}", h.wall(15.0)), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let l = answer["listeners"].as_array().unwrap();
    assert_eq!(l.len(), 1);
    assert_eq!(l[0]["bind"]["port"], 7001);
    assert_eq!(names(&l[0]["holders"]), vec!["a.service", "b.service"], "a socket held by two workloads");
    assert_eq!(l[0]["socket_unit"], "a.service", "a hint, not a holder");
    assert!(answer["says"].as_str().unwrap().contains("TCP listening sockets"));
}

#[tokio::test]
async fn a_socket_handed_on_is_one_whose_holders_changed_and_a_rebind_is_one_went_and_one_came() {
    let (memory, h) = loaded().await;
    let (_, diff) = get(&memory, &format!("/v1/listeners/diff?from={}&to={}", h.wall(15.0), h.wall(85.0)), Some(TOKEN)).await;
    let host = &diff["hosts"][0];
    assert_eq!(host["known"], true);
    let handed = host["holders_changed"].as_array().unwrap();
    assert_eq!(handed.len(), 1, "{diff}");
    assert_eq!(names(&handed[0]["holders_before"]), vec!["a.service", "b.service"]);
    assert_eq!(names(&handed[0]["holders_after"]), vec!["b.service"]);
    assert_eq!(host["went"].as_array().unwrap().len(), 0);
    let came: Vec<String> = host["came"].as_array().unwrap().iter().map(|l| format!("{}:{}", l["bind"]["ip"].as_str().unwrap(), l["bind"]["port"])).collect();
    assert_eq!(came, vec!["0.0.0.0:7002"]);
    // Between 45 s and 85 s: the bind changed, which is one socket gone and another come.
    let (_, rebind) = get(&memory, &format!("/v1/listeners/diff?from={}&to={}", h.wall(45.0), h.wall(85.0)), Some(TOKEN)).await;
    let host = &rebind["hosts"][0];
    assert_eq!(host["went"][0]["bind"]["ip"], "127.0.0.1");
    assert_eq!(host["came"][0]["bind"]["ip"], "0.0.0.0");
}

#[tokio::test]
async fn a_time_with_no_coverage_makes_the_changes_unknown_and_a_time_with_itself_has_none() {
    let (memory, h) = loaded().await;
    // An hour before the first scan, nothing watched the host.
    let (_, diff) = get(&memory, &format!("/v1/listeners/diff?from={}&to={}", h.wall(0.0) - 3_600_000_000_000, h.wall(15.0)), Some(TOKEN)).await;
    assert_eq!(diff["hosts"][0]["known"], false, "{diff}");
    let (_, same) = get(&memory, &format!("/v1/listeners/diff?from={}&to={}", h.wall(15.0), h.wall(15.0)), Some(TOKEN)).await;
    assert_eq!(same["hosts"], serde_json::json!([]));
}

/// Three sockets, scanned every 10 s to 90 s. 7001 is held by PID 100 throughout, which is in a
/// login session's cgroup until 40 s and in a.service's after: one process, its workload
/// known only then. 7002 is b's, and the scan at 40 s could not read every holder and found
/// none. 7003 is b's until 40 s and PID 100's after: handed on.
fn handed_or_not() -> Host {
    let mut h = Host::new(1);
    h.at(0.0).scan();
    let (a, b) = (h.pkey(100, 1), h.pkey(200, 1));
    h.see(h.process(100, 1, "/usr/bin/a", "/user.slice/user-1000.slice/session-2.scope"));
    h.see(h.process(200, 1, "/usr/bin/b", "/system.slice/b.service"));
    let named_later = h.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], std::slice::from_ref(&a));
    let half_read = h.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&b));
    let handed = h.listener(13, "0.0.0.0:7003", &["10.77.0.31:7003"], std::slice::from_ref(&b));
    h.see(named_later);
    h.see(half_read.clone());
    h.see(handed.clone());
    for t in [10.0, 20.0, 30.0, 40.0] {
        h.at(t).scan();
    }
    h.see(h.process(100, 1, "/usr/bin/a", "/system.slice/a.service"));
    let (Object::Listener(mut half_read), Object::Listener(mut handed)) = (half_read, handed) else { unreachable!() };
    half_read.holders = vec![];
    half_read.holders_complete = false;
    h.see(Object::Listener(half_read));
    handed.holders = vec![a];
    h.see(Object::Listener(handed));
    for t in [50.0, 60.0, 70.0, 80.0, 90.0] {
        h.at(t).scan();
    }
    h
}

#[tokio::test]
async fn a_socket_changed_hands_only_when_other_processes_hold_it_and_every_holder_was_known_at_both_times() {
    // The same process still holds the socket when its workload becomes known or a scan misses other holders.
    let memory = Arc::new(MemoryStore::default());
    store(&memory, handed_or_not()).await;
    let h = handed_or_not();
    // 7001's one holder is the same process at both times, in another workload.
    let holder = async |t: f64| {
        let (_, at) = get(&memory, &format!("/v1/listeners?at={}", h.wall(t)), Some(TOKEN)).await;
        let l = at["listeners"].as_array().unwrap().iter().find(|l| l["bind"]["port"] == 7001).unwrap().clone();
        (l["holders"][0]["process"].clone(), l["holders"][0]["workload"]["name"].clone())
    };
    let (before, after) = (holder(15.0).await, holder(85.0).await);
    assert_eq!(before.0, after.0);
    assert_ne!(before.1, after.1, "{before:?} {after:?}");
    let (status, diff) = get(&memory, &format!("/v1/listeners/diff?from={}&to={}", h.wall(15.0), h.wall(85.0)), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{diff}");
    let host = &diff["hosts"][0];
    assert_eq!(host["known"], true, "{diff}");
    let ports = |list: &Value| list.as_array().unwrap_or_else(|| panic!("not a list: {list}")).iter().map(|c| c["socket"]["bind"]["port"].as_u64().unwrap()).collect::<Vec<_>>();
    assert_eq!(ports(&host["holders_changed"]), vec![7003], "only the socket other processes took: {diff}");
    assert_eq!(names(&host["holders_changed"][0]["holders_before"]), vec!["b.service"]);
    assert_eq!(names(&host["holders_changed"][0]["holders_after"]), vec!["a.service"]);
    // The holders not all known at 85 s: whether 7002 changed hands is not known, and says why.
    assert_eq!(ports(&host["holders_unknown"]), vec![7002], "{diff}");
    assert!(host["holders_unknown"][0]["why"].as_str().unwrap().contains("holder"), "{diff}");
}

#[tokio::test]
async fn both_routes_need_the_token() {
    let (memory, h) = loaded().await;
    assert_eq!(get(&memory, &format!("/v1/listeners?at={}", h.wall(15.0)), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(get(&memory, &format!("/v1/listeners/diff?from={}&to={}", h.wall(15.0), h.wall(85.0)), Some("wrong")).await.0, StatusCode::UNAUTHORIZED);
}
