//! The API: the resolver's answer to "what was there at V, by what the server held at K".

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infr_model::v2::{Id128, Record};
use infr_resolve::testkit::Host;
use infr_resolve::{Association, Evidence, Graph, Rules, graph, last_scan};
use infr_server::api;
use infr_server::store::Stream;
use infr_server::store::{Registry, Store, row};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

/// A reservation's journal entry, for tests that take the gateway's steps one at a time.
fn intent() -> infr_server::store::Intent {
    infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::Records, producer: Id128(1), epoch: Id128(1), first_seq: 0, last_seq: 0, rows: 0 }
}

const TENANT: &str = "default";
const TOKEN: &str = "test-token";

fn host(n: u8, until: f64) -> Host {
    let mut h = Host::new(n);
    h.see(h.process(100, 1, "/usr/sbin/nginx", "/system.slice/nginx.service"));
    let mut t = 0.0;
    while t <= until {
        h.at(t).scan();
        t += 5.0;
    }
    h
}

/// Stores records as the gateway would: each at the next place in the log.
async fn store(store: &MemoryStore, records: Vec<Record>) {
    let i = intent();
    let first = store.reserve(TENANT, records.len() as u64, &i).await.unwrap();
    let rows: Vec<_> = records.into_iter().enumerate().map(|(i, record)| row(first + i as u64, record)).collect();
    store.insert(TENANT, &i.query_id, &rows).await.unwrap();
    let through = rows.last().map_or(0, |r| r.stored.k);
    let run = &rows[0].stored.record;
    store.acknowledge(TENANT, Stream::Records, run.producer, run.epoch, &[], through, Some(&i.query_id)).await.unwrap();
}

async fn get(store: &Arc<MemoryStore>, uri: &str) -> (StatusCode, String) {
    get_as(store, uri, Some(TOKEN)).await
}

async fn get_as(store: &Arc<MemoryStore>, uri: &str, token: Option<&str>) -> (StatusCode, String) {
    let mut request = Request::get(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let answer = api::router(Arc::clone(store), TENANT.to_string(), TOKEN.to_string()).oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = answer.status();
    (status, String::from_utf8(answer.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
}

async fn ask(store: &Arc<MemoryStore>, uri: &str) -> Value {
    let (status, text) = get(store, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {text}");
    serde_json::from_str(&text).unwrap()
}

fn graph_of(answer: &Value) -> Graph {
    serde_json::from_value(answer["graph"].clone()).unwrap()
}

#[tokio::test]
async fn the_answer_is_the_resolvers_over_what_was_stored() {
    let memory = Arc::new(MemoryStore::default());
    let mut a = host(1, 30.0);
    store(&memory, a.records()).await;
    let stored = memory.read(TENANT, None).await.unwrap();

    // Asked at no time in particular: at the start of the last scan, as infr-graph does with a file.
    let answer = ask(&memory, "/v1/graph").await;
    let at = last_scan(&stored).unwrap();
    assert_eq!(answer["at"].as_u64(), Some(at));
    assert_eq!(answer["k"].as_u64(), Some(stored.last().unwrap().k), "by everything stored so far");
    assert_eq!(answer["records"].as_u64(), Some(stored.len() as u64));
    assert!(answer["took_ms"].is_u64());
    let direct = graph(&Evidence { records: &stored, associations: &[] }, at, u64::MAX, &Rules::default());
    assert_eq!(graph_of(&answer), direct);
    assert_eq!(graph_of(&answer).workloads.len(), 1);

    // At a time of the caller's, with a window of the caller's.
    let earlier = a.wall(12.0);
    let answer = ask(&memory, &format!("/v1/graph?at={earlier}&lookback_s=60")).await;
    let rules = Rules { lookback_ns: 60_000_000_000, ..Rules::default() };
    assert_eq!(graph_of(&answer), graph(&Evidence { records: &stored, associations: &[] }, earlier, u64::MAX, &rules));
}

#[tokio::test]
async fn the_same_k_gives_the_same_answer_after_more_records_have_arrived() {
    let memory = Arc::new(MemoryStore::default());
    let mut a = host(1, 30.0);
    store(&memory, a.records()).await;
    let first = ask(&memory, "/v1/graph").await;
    let (k, at) = (first["k"].as_u64().unwrap(), first["at"].as_u64().unwrap());

    // The process stops, a second host arrives, and the first host scans on.
    let mut b = host(2, 30.0);
    store(&memory, b.records()).await;
    let mut more = Host::new(1);
    more.at(35.0).scan();
    store(&memory, more.records()).await;

    let again = ask(&memory, &format!("/v1/graph?at={at}&k={k}")).await;
    assert_eq!(again["k"].as_u64(), Some(k));
    assert_eq!(again["records"], first["records"], "and is made from the records up to K alone");
    assert_eq!(graph_of(&again), graph_of(&first), "an answer by K does not change as the log grows");
    let now = ask(&memory, &format!("/v1/graph?at={at}")).await;
    assert!(now["k"].as_u64().unwrap() > k);
    assert_eq!(graph_of(&now).producers.len(), 2, "and the answer by the whole log has the second host");
}

#[tokio::test]
async fn a_cluster_named_in_the_question_is_evidence_for_that_answer() {
    let memory = Arc::new(MemoryStore::default());
    store(&memory, host(1, 20.0).records()).await;
    store(&memory, host(2, 20.0).records()).await;
    let stored = memory.read(TENANT, None).await.unwrap();
    let producers = { let mut p: Vec<_> = stored.iter().map(|s| s.record.producer).collect(); p.sort(); p.dedup(); p };
    // Cluster membership is limited to the producers named in the question.
    assert_eq!(get(&memory, "/v1/graph?cluster=lab").await.0, StatusCode::BAD_REQUEST, "a cluster without its producers");
    let answer = ask(&memory, &format!("/v1/graph?cluster=lab&producers={},{}", producers[0], producers[1])).await;
    let at = answer["at"].as_u64().unwrap();
    let associations = [Association { k: 0, cluster: "lab".into(), producers }];
    assert_eq!(graph_of(&answer), graph(&Evidence { records: &stored, associations: &associations }, at, u64::MAX, &Rules::default()));
}

#[tokio::test]
async fn records_come_back_as_lines_in_the_order_of_the_log_one_producer_or_all() {
    let memory = Arc::new(MemoryStore::default());
    let (mut a, mut b) = (host(1, 10.0), host(2, 10.0));
    let (ra, rb) = (a.records(), b.records());
    store(&memory, ra.clone()).await;
    store(&memory, rb.clone()).await;

    let (status, text) = get(&memory, "/v1/records").await;
    assert_eq!(status, StatusCode::OK);
    let all: Vec<Record> = text.lines().map(|l| Record::parse(l).unwrap()).collect();
    assert_eq!(all, [ra.clone(), rb.clone()].concat(), "unchanged, and in the order stored");
    let (_, text) = get(&memory, &format!("/v1/records?producer={}", rb[0].producer)).await;
    assert_eq!(text.lines().map(|l| Record::parse(l).unwrap()).collect::<Vec<_>>(), rb);
    let (_, text) = get(&memory, "/v1/records?k=3").await;
    assert_eq!(text.lines().count(), 3);
}

#[tokio::test]
async fn a_question_that_is_not_one_is_refused_and_an_empty_log_says_so() {
    let memory = Arc::new(MemoryStore::default());
    assert_eq!(get(&memory, "/v1/graph").await.0, StatusCode::NOT_FOUND, "nothing stored, so no scan to ask at");
    store(&memory, host(1, 10.0).records()).await;
    for bad in ["/v1/graph?at=soon", "/v1/graph?k=-1", "/v1/records?producer=nobody", "/v1/graph?lookback_s=x"] {
        assert_eq!(get(&memory, bad).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn a_k_past_the_end_of_the_log_is_answered_as_the_end() {
    // K is capped at the published end of the log, so replaying the answer remains stable.
    let memory = Arc::new(MemoryStore::default());
    store(&memory, host(1, 10.0).records()).await;
    let end = memory.read(TENANT, None).await.unwrap().last().unwrap().k;
    let answer = ask(&memory, &format!("/v1/graph?k={}", end + 1_000)).await;
    assert_eq!(answer["k"].as_u64(), Some(end), "{answer}");
    assert_eq!(answer["k_asked"].as_u64(), Some(end + 1_000));
}

#[tokio::test]
async fn the_api_answers_only_with_its_token() {
    // Local requests require the API token.
    let memory = Arc::new(MemoryStore::default());
    store(&memory, host(1, 10.0).records()).await;
    for uri in ["/v1/graph", "/v1/records"] {
        assert_eq!(get_as(&memory, uri, None).await.0, StatusCode::UNAUTHORIZED, "{uri} without a token");
        assert_eq!(get_as(&memory, uri, Some("wrong")).await.0, StatusCode::UNAUTHORIZED, "{uri} with another");
        assert_eq!(get_as(&memory, uri, Some(TOKEN)).await.0, StatusCode::OK);
    }
}

/// A host that says who it is, as an agent's first record does.
fn named_host(n: u8, hostname: &str) -> Host {
    let mut h = Host::new(n);
    h.producer_info(hostname, "0.5.0");
    h
}

#[tokio::test]
async fn the_producers_answer_says_each_agents_coverage_and_when_it_last_spoke() {
    let memory = Arc::new(MemoryStore::default());
    // A live host whose Docker view is degraded.
    let mut live = named_host(1, "k3s-1");
    live.at(0.0).coverage(&[("containers:docker", infr_model::v2::CapState::Degraded)]);
    for i in 0..30 {
        live.at(i as f64 * 10.0).scan();
        live.at(i as f64 * 10.0 + 5.0).heartbeat();
    }
    // A host whose agent fell silent two minutes in.
    let mut quiet = named_host(2, "laptop");
    for i in 0..12 {
        quiet.at(i as f64 * 10.0).scan();
    }
    store(&memory, live.records()).await;
    store(&memory, quiet.records()).await;
    // A producer enrolled that has sent nothing yet.
    memory.producer_bind(TENANT, Id128(9), "key", 0).await.unwrap();

    let at = live.wall(280.0);
    let answer = ask(&memory, &format!("/v1/producers?at={at}")).await;
    let by = |id: u128| answer["producers"].as_array().unwrap().iter().find(|p| p["producer"] == Id128(id).to_string()).cloned().unwrap_or_else(|| panic!("{id} is missing: {answer}"));
    let (a, b, c) = (by(1), by(2), by(9));
    assert_eq!((a["hostname"].as_str(), a["agent_version"].as_str()), (Some("k3s-1"), Some("0.5.0")));
    assert_eq!(a["coverage"], json!("Yes"));
    assert_eq!(a["capabilities"][0]["state"], json!("degraded"), "{a}");
    assert_eq!(a["last_scan"].as_u64(), Some(live.wall(280.0)));
    assert_eq!(a["last_heartbeat"].as_u64(), Some(live.wall(275.0)));
    assert_eq!(b["hostname"].as_str(), Some("laptop"));
    assert!(b["coverage"]["No"].as_str().is_some(), "the quiet host covers nothing at 280 s: {b}");
    assert_eq!(b["last_scan"].as_u64(), Some(quiet.wall(110.0)), "and says when it last looked");
    assert_eq!(c["records"], json!(false), "enrolled, and nothing from it yet: {c}");
}

/// A host running web.service with front connecting to it, and a node agent's health check.
fn served_host(n: u8) -> Host {
    let mut h = named_host(n, &format!("host-{n}"));
    h.at(10.0).scan();
    let web = h.pkey(200, 1);
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(200, 1, "/usr/bin/web", "/system.slice/web.service"));
    h.see(h.process(50, 1, "/usr/local/bin/k3s", "/system.slice/k3s.service"));
    h.see(h.listener(11, "0.0.0.0:7001", &[&format!("10.77.0.3{n}:7001")], &[web]));
    h
}

#[tokio::test]
async fn a_service_is_answered_with_its_members_its_edges_both_ways_and_its_hosts_coverage() {
    let memory = Arc::new(MemoryStore::default());
    let (mut a, mut b) = (served_host(1), served_host(2));
    for h in [&mut a, &mut b] {
        let (front, k3s, ip) = (h.pkey(100, 1), h.pkey(50, 1), format!("10.77.0.3{}", h.producer.0));
        h.at(15.0).opened(1, Some(front), &format!("{ip}:40001"), &format!("{ip}:7001"));
        h.at(16.0).opened(2, Some(k3s), &format!("{ip}:40002"), &format!("{ip}:7001"));
        h.at(20.0).scan();
        h.at(30.0).scan();
    }
    store(&memory, a.records()).await;
    store(&memory, b.records()).await;
    let at = a.wall(25.0);
    let key = |h: &Host| format!("authority=host:{}&kind=Unit&namespace=-&name=web.service", h.producer);
    let answer = ask(&memory, &format!("/v1/workload?{}&at={at}&lookback_s=60", key(&a))).await;
    assert_eq!(answer["workload"]["key"]["authority"].as_str(), Some(format!("host:{}", a.producer).as_str()), "the one on host 1, not its namesake: {answer}");
    assert_eq!(answer["workload"]["members"].as_array().unwrap().len(), 1);
    let edges = answer["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 2, "{answer}");
    let classes: Vec<&str> = edges.iter().map(|e| e["class"].as_str().unwrap()).collect();
    assert!(classes.contains(&"NodeAgent") && classes.contains(&"Ordinary"), "the node agent's check is there, as a class apart: {classes:?}");
    assert!(edges.iter().all(|e| e["connections"].as_u64() == Some(1) && e["direction_known"] == json!(true) && e["basis"].is_string()));
    assert_eq!(answer["coverage"][0]["producer"].as_str(), Some(a.producer.to_string().as_str()));
    let other = ask(&memory, &format!("/v1/workload?{}&at={at}&lookback_s=60", key(&b))).await;
    assert_eq!(other["workload"]["key"]["authority"].as_str(), Some(format!("host:{}", b.producer).as_str()), "and the one on host 2 when that is asked for");
    assert_eq!(other["coverage"][0]["producer"].as_str(), Some(b.producer.to_string().as_str()));

    let gone = get(&memory, &format!("/v1/workload?authority=host:{}&kind=Unit&namespace=-&name=nothing.service&at={at}", a.producer)).await;
    assert_eq!(gone.0, StatusCode::NOT_FOUND, "{}", gone.1);
    assert!(gone.1.contains("not found at"), "{}", gone.1);
    assert_eq!(get(&memory, &format!("/v1/workload?kind=Unit&name=web.service&at={at}")).await.0, StatusCode::BAD_REQUEST, "a key is all four parts");
}

#[tokio::test]
async fn a_diff_says_what_appeared_went_and_changed_between_two_times() {
    let memory = Arc::new(MemoryStore::default());
    let mut h = served_host(1);
    // front connects to web at 15 s, and again at 30 s.
    let front = h.pkey(100, 1);
    h.at(15.0).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.31:7001");
    h.at(20.0).scan();
    h.at(30.0).opened(2, Some(front), "10.77.0.31:40002", "10.77.0.31:7001");
    // At 40 s a new service is there and front is gone.
    h.at(40.0).scan();
    h.see(h.process(300, 40, "/usr/bin/cache", "/system.slice/cache.service"));
    let gone = h.process(100, 1, "/usr/bin/front", "/system.slice/front.service");
    h.unsee(&gone, 2);
    h.at(50.0).scan();
    store(&memory, h.records()).await;

    let d = ask(&memory, &format!("/v1/diff?from={}&to={}&lookback_s=60", h.wall(25.0), h.wall(45.0))).await;
    let names = |list: &Value| list.as_array().unwrap().iter().map(|w| w["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(names(&d["workloads"]["appeared"]), vec!["cache.service"], "{d}");
    assert_eq!(names(&d["workloads"]["gone"]), vec!["front.service"], "{d}");

    let c = ask(&memory, &format!("/v1/diff?from={}&to={}&lookback_s=60", h.wall(20.0), h.wall(35.0))).await;
    let changed = c["edges"]["changed"].as_array().unwrap();
    assert_eq!(changed.len(), 1, "{c}");
    assert_eq!((changed[0]["before"]["connections"].as_u64(), changed[0]["after"]["connections"].as_u64()), (Some(1), Some(2)), "{c}");
    assert!(c["edges"]["appeared"].as_array().unwrap().is_empty() && c["edges"]["gone"].as_array().unwrap().is_empty());

    let same = ask(&memory, &format!("/v1/diff?from={0}&to={0}&lookback_s=60", h.wall(25.0))).await;
    assert!(same["workloads"]["appeared"].as_array().unwrap().is_empty() && same["edges"]["changed"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn every_route_wants_the_token() {
    let memory = Arc::new(MemoryStore::default());
    store(&memory, served_host(1).records()).await;
    for uri in ["/v1/producers", "/v1/workload?authority=a&kind=Unit&namespace=-&name=x", "/v1/diff?from=1&to=2"] {
        assert_eq!(get_as(&memory, uri, None).await.0, StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(get_as(&memory, uri, Some("wrong")).await.0, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn the_newest_is_where_every_live_host_had_looked_and_a_silent_host_shows_there() {
    let memory = Arc::new(MemoryStore::default());
    let mut live = Host::new(1);
    for i in 0..30 {
        live.at(i as f64 * 10.0).scan();
    }
    // A second live host, scanning between the first one's scans.
    let mut other = Host::new(3);
    for i in 0..29 {
        other.at(5.0 + i as f64 * 10.0).scan();
    }
    let mut silent = Host::new(2);
    for i in 0..7 {
        silent.at(i as f64 * 10.0).scan();
    }
    store(&memory, live.records()).await;
    store(&memory, other.records()).await;
    store(&memory, silent.records()).await;
    // With no time, the latest moment all three had looked.
    assert_eq!(ask(&memory, "/v1/graph").await["at"].as_u64(), Some(silent.wall(60.0)));
    // The newest: the latest moment both live hosts had looked, where both are covered and the
    // silent one is not. At the newest scan of either alone, the other has not yet looked again.
    let newest = ask(&memory, "/v1/graph?at=newest").await;
    assert_eq!(newest["at"].as_u64(), Some(other.wall(285.0)));
    let coverage = |n: u128| newest["graph"]["producers"].as_array().unwrap().iter().find(|p| p["producer"] == Id128(n).to_string()).unwrap()["coverage"].clone();
    assert_eq!(coverage(1), json!("Yes"), "{newest}");
    assert_eq!(coverage(3), json!("Yes"), "{newest}");
    assert!(coverage(2)["No"].is_string(), "{newest}");
}

#[tokio::test]
async fn the_host_name_shown_at_v_is_the_one_of_a_run_begun_by_v() {
    let memory = Arc::new(MemoryStore::default());
    let mut first = named_host(1, "old-name");
    for i in 0..10 {
        first.at(i as f64 * 10.0).scan();
    }
    let mut records = first.records();
    let mut second = Host::new(1);
    second.epoch = infr_model::v2::Id128(1_002);
    second.at(100.0).producer_info("new-name", "0.6.0");
    for i in 10..20 {
        second.at(i as f64 * 10.0).scan();
    }
    records.extend(second.records());
    store(&memory, records).await;
    let answer = ask(&memory, &format!("/v1/producers?at={}", first.wall(50.0))).await;
    assert_eq!(answer["producers"][0]["hostname"].as_str(), Some("old-name"), "{answer}");
}

#[tokio::test]
async fn a_lookback_past_the_bound_is_refused_on_every_route_that_takes_one() {
    // The lookback bound applies to each graph read, including both ends of a diff.
    let memory = Arc::new(MemoryStore::default());
    let mut h = served_host(1);
    h.at(20.0).scan();
    h.at(30.0).scan();
    store(&memory, h.records()).await;
    let (at, from, to) = (h.wall(25.0), h.wall(20.0), h.wall(30.0));
    let workload = format!("authority=host:{}&kind=Unit&namespace=-&name=web.service", h.producer);
    let routes = [
        format!("/v1/graph?at={at}"),
        format!("/v1/producers?at={at}"),
        format!("/v1/workload?{workload}&at={at}"),
        format!("/v1/diff?from={from}&to={to}"),
        format!("/v1/diff/at?from={from}&to={to}"),
        format!("/v1/metrics?{workload}&from={from}&to={to}"),
        format!("/v1/metrics/overview?from={from}&to={to}&step_s=15"),
        format!("/v1/listeners?at={at}"),
        format!("/v1/listeners/diff?from={from}&to={to}"),
    ];
    for route in &routes {
        // The longest the page offers is answered.
        let (status, text) = get(&memory, &format!("{route}&lookback_s=900")).await;
        assert_eq!(status, StatusCode::OK, "{route}: {text}");
        for lookback in [901, 86_400 * 365] {
            let (status, text) = get(&memory, &format!("{route}&lookback_s={lookback}")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route} with lookback_s={lookback}: {text}");
            assert!(text.contains("lookback_s") && text.contains("900"), "{route}: the reason, with the bound: {text}");
        }
    }
}
