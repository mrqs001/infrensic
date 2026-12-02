//! `/v1/diff/at`: the map and the listening sockets at two times by one K, compared, with each
//! host's coverage at both, against both stores. The SQL tests say SKIPPED without the databases.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infr_model::v2::{Object, Record};
use infr_resolve::testkit::{Host, S};
use infr_server::api;
use infr_server::store::{Registry, Store, Stream};
use infr_server::store_memory::MemoryStore;
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "test-token";

async fn put<S: Store>(store: &S, tenant: &str, lines: Vec<Record>) {
    let (producer, epoch, last) = (lines[0].producer, lines[0].epoch, lines.last().unwrap().seq);
    let text: Vec<String> = lines.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
    let batch = lines.into_iter().zip(text.iter().map(String::as_str)).collect();
    infr_server::gateway::store(store, tenant, Stream::Records, producer, epoch, batch, last).await.unwrap();
}

async fn ask<S: Store + Registry>(store: &Arc<S>, tenant: &str, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::get(uri);
    if let Some(t) = token {
        request = request.header("authorization", format!("Bearer {t}"));
    }
    let answer = api::router(Arc::clone(store), tenant.to_string(), TOKEN.to_string()).oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = answer.status();
    (status, serde_json::from_slice(&answer.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
}

/// Host 1, scanned every 10 s to 160 s: a.service and b.service, with b's socket 7004 and two
/// sockets of a's, 7001 held with b and 7002. a connects to b at 25 s and closes at 30 s. b
/// listens on 7003 from 60 s to 80 s only. At 100 s a gives 7001 up to b and closes 7002.
/// c.service starts at 110 s and connects to b at 125 s.
///
/// Host 2: d.service, listening on 5432; its agent scans to 50 s and falls silent.
fn hosts() -> (Host, Host) {
    let mut one = Host::new(1);
    let (a, b, c) = (one.pkey(100, 1), one.pkey(200, 1), one.pkey(300, 110));
    let shared = one.listener(11, "0.0.0.0:7001", &["10.77.0.31:7001"], &[a.clone(), b.clone()]);
    let seven_two = one.listener(12, "0.0.0.0:7002", &["10.77.0.31:7002"], std::slice::from_ref(&a));
    let mut brief = None;
    for scan in 0..=16 {
        let t = scan as f64 * 10.0;
        if t == 30.0 {
            one.at(25.0).opened(1, Some(a.clone()), "10.77.0.31:40001", "10.77.0.31:7004");
            one.at(30.0).closed(1, "10.77.0.31:40001", "10.77.0.31:7004");
        }
        if t == 130.0 {
            one.at(125.0).opened(2, Some(c.clone()), "10.77.0.31:40002", "10.77.0.31:7004");
        }
        one.at(t).scan();
        match scan {
            0 => {
                one.see(one.process(100, 1, "/usr/bin/a", "/system.slice/a.service"));
                one.see(one.process(200, 1, "/usr/bin/b", "/system.slice/b.service"));
                one.see(shared.clone());
                one.see(seven_two.clone());
                one.see(one.listener(14, "0.0.0.0:7004", &["10.77.0.31:7004"], std::slice::from_ref(&b)));
            }
            6 => {
                let l = one.listener(13, "0.0.0.0:7003", &["10.77.0.31:7003"], std::slice::from_ref(&b));
                one.see(l.clone());
                brief = Some(l);
            }
            8 => {
                one.unsee(brief.as_ref().unwrap(), 8);
            }
            10 => {
                let Object::Listener(mut handed) = shared.clone() else { unreachable!() };
                handed.holders = vec![b.clone()];
                one.see(Object::Listener(handed));
                one.unsee(&seven_two, 10);
            }
            11 => {
                one.see(one.process(300, 110, "/usr/bin/c", "/system.slice/c.service"));
            }
            _ => {}
        }
    }
    let mut two = Host::new(2);
    let d = two.pkey(100, 1);
    for scan in 0..=5 {
        two.at(scan as f64 * 10.0).scan();
        if scan == 0 {
            two.see(two.process(100, 1, "/usr/lib/postgresql/bin/postgres", "/system.slice/d.service"));
            two.see(two.listener(21, "0.0.0.0:5432", &["10.77.0.32:5432"], std::slice::from_ref(&d)));
        }
    }
    (one, two)
}

async fn stored<S: Store>(store: &S, tenant: &str) -> (Host, Host) {
    let (mut one, mut two) = hosts();
    put(store, tenant, one.records()).await;
    put(store, tenant, two.records()).await;
    (one, two)
}

fn names(list: &Value) -> Vec<String> {
    let mut out: Vec<String> = list.as_array().unwrap_or_else(|| panic!("not a list: {list}")).iter().map(|w| w["workload"]["name"].as_str().unwrap().to_string()).collect();
    out.sort();
    out
}

fn ports(list: &Value) -> Vec<u64> {
    let mut out: Vec<u64> = list.as_array().unwrap_or_else(|| panic!("not a list: {list}")).iter().map(|s| s["socket"]["bind"]["port"].as_u64().unwrap()).collect();
    out.sort();
    out
}

fn holders(list: &Value) -> Vec<String> {
    let mut out: Vec<String> = list.as_array().unwrap().iter().filter_map(|h| h["workload"]["name"].as_str().map(str::to_string)).collect();
    out.sort();
    out
}

async fn what_differs_between_two_times<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (one, two) = stored(&*store, tenant).await;
    let uri = format!("/v1/diff/at?from={}&to={}&lookback_s=30", one.wall(40.0), one.wall(150.0));
    let (status, d) = ask(&store, tenant, &uri, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["no_data"], false);
    // Each host's coverage at both times: host 2 fell silent after 50 s, so what it ran at 150 s
    // is not known, and nothing of it is said to have stopped.
    let host = |h: &Host| d["hosts"].as_array().unwrap().iter().find(|x| x["producer"] == h.producer.to_string()).unwrap_or_else(|| panic!("{} is not among {d}", h.producer)).clone();
    assert_eq!(host(&one)["changes"], "known", "{d}");
    assert_eq!(host(&one)["from"], "Yes");
    assert_eq!(host(&two)["changes"], "unknown", "{d}");
    assert_eq!(host(&two)["from"], "Yes");
    assert!(host(&two)["to"]["No"].is_string(), "{d}");
    // A workload started between the two times.
    assert_eq!(names(&d["workloads"]["appeared"]), vec!["c.service"], "{d}");
    assert_eq!(names(&d["workloads"]["gone"]), Vec::<String>::new(), "d.service's host was silent: not gone, {d}");
    assert_eq!(names(&d["workloads"]["unknown"]), vec!["d.service"], "seen at the first time, on a host not watched at the second: {d}");
    assert_eq!(d["workloads"]["unknown"][0]["seen_at"], "from");
    // A socket closed, and one that changed hands; one that opened and closed between the two
    // times is in neither, nor anywhere.
    assert_eq!(ports(&d["sockets"]["closed"]), vec![7002], "{d}");
    assert_eq!(ports(&d["sockets"]["opened"]), Vec::<u64>::new(), "{d}");
    let handed = d["sockets"]["changed_hands"].as_array().unwrap();
    assert_eq!(handed.len(), 1, "{d}");
    assert_eq!(handed[0]["socket"]["bind"]["port"], 7001);
    assert_eq!(holders(&handed[0]["holders_before"]), vec!["a.service", "b.service"]);
    assert_eq!(holders(&handed[0]["holders_after"]), vec!["b.service"]);
    assert!(!d.to_string().contains("\"port\":7003"), "7003 came and went between the two times: {d}");
    assert_eq!(ports(&d["sockets"]["unknown"]), vec![5432], "d's socket: not closed, unknown, {d}");
    // Per workload, the peers gained and lost.
    let peers = |name: &str| d["peers"].as_array().unwrap().iter().find(|p| p["workload"]["name"] == name).map(|p| (p["gained"].as_u64().unwrap(), p["lost"].as_u64().unwrap()));
    assert_eq!(peers("a.service"), Some((0, 1)), "a's connection to b closed before the second time's look-back: {d}");
    assert_eq!(peers("b.service"), Some((1, 1)), "{d}");
    assert_eq!(peers("c.service"), Some((1, 0)), "{d}");
    let says = d["says"].to_string();
    assert!(says.contains("came and went"), "it says what it cannot see: {says}");
    // The same time twice: nothing differs.
    let (_, same) = ask(&store, tenant, &format!("/v1/diff/at?from={0}&to={0}&lookback_s=30", one.wall(40.0)), Some(TOKEN)).await;
    for list in [&same["workloads"]["appeared"], &same["workloads"]["gone"], &same["sockets"]["opened"], &same["sockets"]["closed"], &same["sockets"]["changed_hands"], &same["peers"]] {
        assert_eq!(list.as_array().map(Vec::len), Some(0), "{same}");
    }
}

async fn a_range_with_no_data_says_so<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (one, _) = stored(&*store, tenant).await;
    // Two hours and one hour before the first record: no host was watched at either time.
    let (status, d) = ask(&store, tenant, &format!("/v1/diff/at?from={}&to={}", one.wall(0.0) - 7200 * S, one.wall(0.0) - 3600 * S), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["no_data"], true, "{d}");
    assert!(d["says"].to_string().contains("no host was watched"), "{d}");
    assert!(d["hosts"].as_array().unwrap().iter().all(|h| h["changes"] == "unknown"), "{d}");
    assert_eq!(d["workloads"]["gone"].as_array().map(Vec::len), Some(0));
    // An empty store too.
    let (status, empty) = ask(&store, &format!("{tenant}-empty"), &format!("/v1/diff/at?from={}&to={}", one.wall(10.0), one.wall(20.0)), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["no_data"], true, "{empty}");
}

async fn questions_it_cannot_answer_are_refused<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (one, _) = stored(&*store, tenant).await;
    let uri = format!("/v1/diff/at?from={}&to={}", one.wall(40.0), one.wall(150.0));
    assert_eq!(ask(&store, tenant, &uri, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(ask(&store, tenant, &uri, Some("wrong")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(ask(&store, tenant, &format!("/v1/diff/at?from={}", one.wall(40.0)), Some(TOKEN)).await.0, StatusCode::BAD_REQUEST, "two times");
    assert_eq!(ask(&store, tenant, &format!("/v1/diff/at?from={}&to={}", one.wall(150.0), one.wall(40.0)), Some(TOKEN)).await.0, StatusCode::BAD_REQUEST, "from before to");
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

async fn a_socket_changed_hands_only_when_other_processes_hold_it_and_every_holder_was_known<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    // The same process still holds the socket when its workload becomes known or a scan misses other holders.
    let mut h = handed_or_not();
    put(&*store, tenant, h.records()).await;
    // 7001's one holder is the same process at both times, in another workload.
    let holder = async |t: f64| {
        let (_, at) = ask(&store, tenant, &format!("/v1/listeners?at={}", h.wall(t)), Some(TOKEN)).await;
        let l = at["listeners"].as_array().unwrap().iter().find(|l| l["bind"]["port"] == 7001).unwrap().clone();
        (l["holders"][0]["process"].clone(), l["holders"][0]["workload"]["name"].clone())
    };
    let (before, after) = (holder(15.0).await, holder(85.0).await);
    assert_eq!(before.0, after.0);
    assert_ne!(before.1, after.1, "{before:?} {after:?}");
    let (status, d) = ask(&store, tenant, &format!("/v1/diff/at?from={}&to={}", h.wall(15.0), h.wall(85.0)), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["hosts"][0]["changes"], "known", "{d}");
    assert_eq!(ports(&d["sockets"]["changed_hands"]), vec![7003], "only the socket other processes took: {d}");
    assert_eq!(holders(&d["sockets"]["changed_hands"][0]["holders_before"]), vec!["b.service"]);
    assert_eq!(holders(&d["sockets"]["changed_hands"][0]["holders_after"]), vec!["a.service"]);
    // The holders not all known at 85 s: whether 7002 changed hands is not known, and says why.
    assert_eq!(ports(&d["sockets"]["holders_unknown"]), vec![7002], "{d}");
    assert!(d["sockets"]["holders_unknown"][0]["why"].as_str().unwrap().contains("holder"), "{d}");
}

#[tokio::test]
async fn a_socket_changed_hands_only_when_other_processes_hold_it_and_every_holder_was_known_in_memory() {
    a_socket_changed_hands_only_when_other_processes_hold_it_and_every_holder_was_known(Arc::new(MemoryStore::default()), "t-diff-handed").await;
}

#[tokio::test]
async fn sql_a_socket_changed_hands_only_when_other_processes_hold_it_and_every_holder_was_known() {
    let Some(store) = sql_store().await else { return };
    a_socket_changed_hands_only_when_other_processes_hold_it_and_every_holder_was_known(store, &sql_tenant("t-diff-handed")).await;
}

async fn sql_store() -> Option<Arc<infr_server::store_sql::SqlStore>> {
    common::sql_store().await.map(Arc::new)
}

fn sql_tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

#[tokio::test]
async fn what_differs_between_two_times_in_memory() {
    what_differs_between_two_times(Arc::new(MemoryStore::default()), "t-diff").await;
}

#[tokio::test]
async fn sql_what_differs_between_two_times() {
    let Some(store) = sql_store().await else { return };
    what_differs_between_two_times(store, &sql_tenant("t-diff")).await;
}

#[tokio::test]
async fn a_range_with_no_data_says_so_in_memory() {
    a_range_with_no_data_says_so(Arc::new(MemoryStore::default()), "t-diff-none").await;
}

#[tokio::test]
async fn sql_a_range_with_no_data_says_so() {
    let Some(store) = sql_store().await else { return };
    a_range_with_no_data_says_so(store, &sql_tenant("t-diff-none")).await;
}

#[tokio::test]
async fn questions_it_cannot_answer_are_refused_in_memory() {
    questions_it_cannot_answer_are_refused(Arc::new(MemoryStore::default()), "t-diff-refused").await;
}

#[tokio::test]
async fn sql_questions_it_cannot_answer_are_refused() {
    let Some(store) = sql_store().await else { return };
    questions_it_cannot_answer_are_refused(store, &sql_tenant("t-diff-refused")).await;
}
