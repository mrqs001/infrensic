//! What no project claims, on both stores: every source of the window that no
//! project places in itself, with a part or without one, by that project's own placement; the
//! map's workloads that are no project's part, with their edges and the parts at their other ends;
//! each answer made from one moment of the registry and listing the versions it was made at; pages
//! that keep their K and refuse a changed project; and each bound refused in words.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ProjectsSeed, ask, projects_seed, send};
use infr_model::v2::{CapState, Id128};
use infr_resolve::testkit::{Host, S, cid};
use infr_server::otlp::Signal;
use infr_server::store::{Registry, Store, Stream};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    infr_server::api::router(Arc::clone(store), tenant.into(), "t".into())
}

async fn get(app: &Router, uri: &str) -> Value {
    let a = ask(app, "GET", uri, &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{uri}: {}", a.text);
    a.json()
}

async fn refused(app: &Router, uri: &str, status: StatusCode) -> String {
    let a = ask(app, "GET", uri, &[BEARER], "").await;
    assert_eq!(a.status, status, "{uri}: {}", a.text);
    a.json()["error"].as_str().unwrap_or_default().to_string()
}

fn window(seed: &ProjectsSeed) -> String {
    format!("from={}&to={}", seed.from, seed.to)
}

/// Each source of a sources answer as its service and its sender's name.
fn named(a: &Value) -> BTreeSet<(String, String)> {
    a["sources"].as_array().unwrap_or_else(|| panic!("no sources: {a}")).iter().map(|s| (s["source"]["service"].as_str().unwrap().to_string(), s["source"]["sender"].as_str().unwrap().to_string())).collect()
}

fn pair(service: &str, sender: &str) -> (String, String) {
    (service.to_string(), sender.to_string())
}

/// Log counts by service.
async fn counts(app: &Router, seed: &ProjectsSeed, rest: &str) -> BTreeMap<String, u64> {
    let a = get(app, &format!("/v1/app/logs/stats?by=service&{}{rest}", window(seed))).await;
    a["groups"].as_array().unwrap().iter().map(|g| (g["by"]["service"].as_str().unwrap().to_string(), g["values"]["count"].as_u64().unwrap())).collect()
}

async fn put_version(app: &Router, name: &str, version: u64, text: &str) {
    let put = ask(app, "PUT", &format!("/v1/projects/{name}"), &[BEARER, ("if-match", &format!("\"{version}\""))], text).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
}

/// `q` with a second part that takes `loose` from any sender, titled so each version is new.
fn q_takes_loose(title: &str) -> String {
    json!({ "schema": "infrensic.project/1", "name": "q", "title": title, "parts": [
        { "id": "pg", "source": { "service.name": "postgres" }, "from_any_sender": true },
        { "id": "loose", "source": { "service.name": "loose" }, "from_any_sender": true } ], "landing": "overview" })
    .to_string()
}

// ---- The sources no project claims. ----

/// P's own sources (web, store and jobs, which no part of P claims), Q's `other`, and `postgres`,
/// which both take from any sender, are claimed; `loose`'s `web` and `loose` are not.
async fn the_complement<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let a = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes", window(&seed))).await;
    assert_eq!(named(&a), BTreeSet::from([pair("web", "loose"), pair("loose", "loose")]), "{a}");
    assert_eq!(a["projects"], json!([{ "name": "p", "version": 1 }, { "name": "q", "version": 1 }]), "{a}");
    assert_eq!((a["total"].clone(), a["next"].clone()), (json!(2), Value::Null), "{a}");
    assert!(a.get("project").is_none(), "an answer of no project names none: {a}");
    // Ordered by source ID, then sender.
    let ids: Vec<u64> = a["sources"].as_array().unwrap().iter().map(|s| s["source"]["source_id"].as_str().unwrap().parse().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] <= w[1]), "{ids:?}");
    // Everything has them all: the complement is of the same read.
    let everything = get(&app, &format!("/v1/app/sources?{}", window(&seed))).await;
    assert_eq!(named(&everything).len(), 7, "{everything}");
    // Q without its part: postgres is still P's. P with no project: every source of p-web is still
    // claimed by none, and is unclaimed.
    put_version(&app, "q", 1, r#"{ "schema": "infrensic.project/1", "name": "q", "title": "Q 2", "parts": [], "landing": "overview" }"#).await;
    let a = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes", window(&seed))).await;
    assert_eq!(named(&a), BTreeSet::from([pair("web", "loose"), pair("loose", "loose")]), "Q's own token still claims other: {a}");
    assert_eq!(a["projects"][1], json!({ "name": "q", "version": 2 }), "{a}");
    // The API removes no project; the store does, as a version of its own.
    let change = infr_server::store::Change { author: "test".into(), note: String::new(), at_ns: 1 };
    let removed = infr_server::store::Documents::doc_remove(&*store, tenant, &infr_server::store::DocKey::project("p"), 1, &change).await.unwrap();
    assert!(matches!(removed, infr_server::store::Put::Stored(_)), "{removed:?}");
    let a = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes", window(&seed))).await;
    assert_eq!(a["projects"], json!([{ "name": "q", "version": 2 }]), "a removed project claims nothing: {a}");
    assert_eq!(named(&a), BTreeSet::from([pair("web", "loose"), pair("loose", "loose"), pair("postgres", "loose"), pair("web", "p-web"), pair("store", "p-web"), pair("jobs", "p-web")]), "{a}");
}

#[tokio::test]
async fn the_complement_of_every_project() {
    the_complement(Arc::new(MemoryStore::default()), &tenant("t-else")).await;
}

#[tokio::test]
async fn sql_the_complement_of_every_project() {
    let Some(store) = common::sql_store().await else { return };
    the_complement(Arc::new(store), &tenant("t-else")).await;
}

async fn paged_ties<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let host = common::pod_host(&*store, tenant, 2, "api-1", "api", 'd').await;
    let app = app(&store, tenant);
    common::make_project(&app, &project("p", json!([{ "name": "c", "producers": [host.to_string()] }]), json!([]))).await;
    for (name, id, scope, owner) in [("tied", 801, "cluster:c", None), ("loose", 802, "", None), ("owned", 803, "cluster:c", Some("p"))] {
        let sender = common::sender_of(&*store, tenant, name, id, scope, owner).await;
        send(&*store, &sender, Signal::Logs, common::pod_lines("api-1", "web", 3)).await;
    }
    let uri = format!("/v1/app/sources?unclaimed=yes&limit=1&from={}&to={}", common::wall(0), common::wall(120));
    let first = get(&app, &uri).await;
    let next = get(&app, &format!("{uri}&after={}", first["next"].as_str().unwrap())).await;
    assert_eq!((first["total"].clone(), next["next"].clone()), (json!(2), Value::Null));
    for answer in [&first, &next] {
        let row = &answer["sources"][0];
        match row["source"]["sender"].as_str().unwrap() {
            "tied" => {
                assert_eq!(row["tie"]["Tied"]["workload"]["authority"], "cluster:c", "{row}");
                assert!(row["tie"]["Tied"]["rule"].is_string());
            }
            "loose" => assert!(row["tie"]["Untied"]["why"].as_str().is_some_and(|s| s.contains("no scope")), "{row}"),
            other => panic!("unexpected sender {other}"),
        }
        assert_eq!(answer["moment"], first["moment"]);
        assert_eq!(answer["tied_at_window_ends"], false);
    }
    common::make_project(&app, &project("q", json!([{ "name": "other", "producers": [host.to_string()] }]), json!([]))).await;
    assert_eq!(refused(&app, &uri, StatusCode::CONFLICT).await, format!("p puts host {host} in its cluster c and q in its cluster other: what no project claims is drawn on one map, so it cannot be drawn until they agree"));
}

#[tokio::test]
async fn every_unclaimed_sources_page_gives_each_senders_tie() {
    paged_ties(Arc::new(MemoryStore::default()), &tenant("t-page-ties")).await;
}

#[tokio::test]
async fn sql_every_unclaimed_sources_page_gives_each_senders_tie() {
    let Some(store) = common::sql_store().await else { return };
    paged_ties(Arc::new(store), &tenant("t-page-ties")).await;
}

/// The logs and traces routes read only what no project claims: web's 6 lines and loose's 4, and
/// loose's trace alone.
async fn logs_of_the_complement<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    assert_eq!(counts(&app, &seed, "&unclaimed=yes").await, BTreeMap::from([("web".to_string(), 6), ("loose".to_string(), 4)]));
    let lines = get(&app, &format!("/v1/app/logs?{}&unclaimed=yes&limit=100", window(&seed))).await;
    assert_eq!(lines["lines"].as_array().unwrap().len(), 10, "{lines}");
    assert!(lines.get("project").is_none(), "{lines}");
    let values = get(&app, &format!("/v1/app/logs/values?{}&unclaimed=yes&field=service", window(&seed))).await;
    let services: BTreeSet<&str> = values["values"].as_array().unwrap().iter().map(|v| v["value"].as_str().unwrap()).collect();
    assert_eq!(services, BTreeSet::from(["loose", "web"]), "{values}");
    let traces = get(&app, &format!("/v1/app/traces?{}&unclaimed=yes", window(&seed))).await;
    let ids: Vec<&str> = traces["traces"].as_array().unwrap().iter().map(|t| t["trace_id"].as_str().unwrap()).collect();
    assert_eq!(ids, [seed.loose_trace.as_str()], "{traces}");
    // A trace by its ID is asked of everything: unclaimed=yes is refused there, in words.
    let why = refused(&app, &format!("/v1/app/traces/{}?unclaimed=yes", seed.loose_trace), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, infr_server::questions::NOT_UNCLAIMED);
    // With a workload: those of the unclaimed sources tied to it, as everything ties them.
    // loose's sender is scoped cluster:lab, and no cluster lab is asked: none is tied.
    let tied = get(&app, &format!("/v1/app/logs?{}&unclaimed=yes&workload=cluster:lab,K8s,lab,web", window(&seed))).await;
    assert_eq!(tied["lines"].as_array().unwrap().len(), 0, "{tied}");
    let ties = tied["ties"].as_array().unwrap();
    let tied_services: BTreeSet<&str> = ties.iter().map(|t| t["source"]["service"].as_str().unwrap()).collect();
    assert_eq!(tied_services, BTreeSet::from(["loose", "web"]), "only the unclaimed sources' ties: {tied}");
}

/// A trace of two unclaimed sources: its root, of `early`, began 5 minutes before the window, and
/// its child, of `late`, is inside it. The trace is picked by its child and read whole, root and
/// all: what no project claims is chosen over the window the route reads, its margin included. A
/// source of P's own token in that margin is still P's, and its span is not read.
async fn traces_over_their_margin<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let (root, child) = (seed.from + 1_000 * S, seed.from + 1_300 * S);
    let trace = format!("{:032x}", 0xb1);
    send(&*store, &seed.loose, Signal::Traces, common::spans_request(&[("service.name", "early")], &trace, &[(1, None, root, 400 * S)])).await;
    send(&*store, &seed.loose, Signal::Traces, common::spans_request(&[("service.name", "late")], &trace, &[(2, Some(1), child, 10_000_000)])).await;
    send(&*store, &seed.p_web, Signal::Traces, common::spans_request(&[("service.name", "own")], &trace, &[(3, Some(1), root + S, 10_000_000)])).await;
    let a = get(&app, &format!("/v1/app/traces?from={}&to={}&unclaimed=yes", seed.from + 1_200 * S, seed.from + 1_500 * S)).await;
    let t = a["traces"].as_array().unwrap().iter().find(|t| t["trace_id"] == trace.as_str()).unwrap_or_else(|| panic!("{a}"));
    assert_eq!((t["missing_root"].clone(), t["root_service"].clone(), t["spans"].clone()), (json!(false), json!("early"), json!(2)), "{a}");
}

#[tokio::test]
async fn a_trace_no_project_claims_is_read_with_the_spans_of_its_margin() {
    traces_over_their_margin(Arc::new(MemoryStore::default()), &tenant("t-else-margin")).await;
}

#[tokio::test]
async fn sql_a_trace_no_project_claims_is_read_with_the_spans_of_its_margin() {
    let Some(store) = common::sql_store().await else { return };
    traces_over_their_margin(Arc::new(store), &tenant("t-else-margin")).await;
}

#[tokio::test]
async fn logs_read_only_the_complement() {
    logs_of_the_complement(Arc::new(MemoryStore::default()), &tenant("t-else-logs")).await;
}

#[tokio::test]
async fn sql_logs_read_only_the_complement() {
    let Some(store) = common::sql_store().await else { return };
    logs_of_the_complement(Arc::new(store), &tenant("t-else-logs")).await;
}

// ---- The workloads no project claims. ----

fn unit(host: Id128, name: &str) -> Value {
    json!({ "authority": format!("host:{host}"), "kind": "Unit", "namespace": "-", "name": name })
}

fn project(name: &str, clusters: Value, parts: Value) -> String {
    json!({ "schema": "infrensic.project/1", "name": name, "title": name, "clusters": clusters, "parts": parts, "landing": "overview" }).to_string()
}

/// A host that sees connections, running the pod `pod` of shop/api.
fn pod_host(n: u8, pod: &str, container: char) -> Host {
    let mut h = Host::new(n);
    h.coverage(&[("connections", CapState::Ok)]);
    let process = h.contained(100, 1, "/app/api", &cid(container), true);
    let described = h.pod_container(&cid(container), pod, "shop", "api");
    for i in 0..=6u64 {
        h.at(i as f64 * 10.0).scan();
        if i == 0 {
            h.see(described.clone());
            h.see(process.clone());
        }
    }
    h
}

/// Host 1: nginx connects to postgres, and cron to redis. Host 4 runs shop/api. Projects: `e`
/// claims nginx, `f` claims shop/api of its cluster y (host 4). V is 35 s.
async fn two_hosts<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> (Host, Host, u64) {
    let ip = "10.77.0.31";
    let mut h = Host::new(1);
    h.coverage(&[("connections", CapState::Ok)]);
    h.at(10.0).scan();
    let (nginx, postgres, cron, redis) = (h.pkey(100, 1), h.pkey(200, 1), h.pkey(500, 1), h.pkey(600, 1));
    for (pid, name) in [(100, "nginx"), (200, "postgres"), (500, "cron"), (600, "redis")] {
        let p = h.process(pid, 1, &format!("/usr/bin/{name}"), &format!("/system.slice/{name}.service"));
        h.see(p);
    }
    h.see(h.listener(21, "0.0.0.0:5432", &[&format!("{ip}:5432")], &[postgres]));
    h.see(h.listener(22, "0.0.0.0:6379", &[&format!("{ip}:6379")], &[redis]));
    h.at(12.0).opened(1, Some(nginx), &format!("{ip}:40001"), &format!("{ip}:5432"));
    h.at(13.0).opened(2, Some(cron), &format!("{ip}:40002"), &format!("{ip}:6379"));
    for t in [30.0, 40.0, 50.0] {
        h.at(t).scan();
    }
    let v = h.wall(35.0);
    common::put(&**store, tenant, Stream::Records, h.records()).await;
    let mut four = pod_host(4, "api-1", 'e');
    common::put(&**store, tenant, Stream::Records, four.records()).await;
    let app = app(store, tenant);
    common::make_project(&app, &project("e", json!([]), json!([{ "id": "web", "workload": unit(h.producer, "nginx.service") }]))).await;
    common::make_project(&app, &project("f", json!([{ "name": "y", "producers": [four.producer.to_string()] }]), json!([{ "id": "api", "workload": { "authority": "cluster:y", "kind": "K8s", "namespace": "shop", "name": "api" } }]))).await;
    (h, four, v)
}

fn workload_names(a: &Value) -> BTreeSet<String> {
    a["graph"]["workloads"].as_array().unwrap_or_else(|| panic!("no workloads: {a}")).iter().map(|w| w["key"]["name"].as_str().unwrap().to_string()).collect()
}

async fn workloads_of_none<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (h, four, v) = two_hosts(&store, tenant).await;
    let app = app(&store, tenant);
    let a = get(&app, &format!("/v1/graph?unclaimed=yes&at={v}")).await;
    let names = workload_names(&a);
    assert!(names.contains("postgres.service") && names.contains("cron.service") && names.contains("redis.service"), "{a}");
    assert!(!names.contains("nginx.service"), "e's part: {a}");
    assert!(!names.contains("api"), "f's part, named by its cluster y on a map made with f's clusters: {a}");
    let party = |p: &Value, name: &str| p["Workload"]["name"] == name;
    let edges = a["graph"]["edges"].as_array().unwrap();
    assert!(edges.iter().any(|e| party(&e["client"], "nginx.service") && party(&e["server"], "postgres.service")), "postgres's edge to the part: {a}");
    assert!(edges.iter().any(|e| party(&e["client"], "cron.service") && party(&e["server"], "redis.service")), "{a}");
    let outside: Vec<&Value> = a["outside"].as_array().unwrap().iter().collect();
    assert_eq!(outside.len(), 1, "{a}");
    assert_eq!((outside[0]["workload"]["name"].clone(), outside[0]["present"].clone()), (json!("nginx.service"), json!(true)), "{a}");
    assert_eq!(outside[0]["in_everything"], json!([outside[0]["workload"]]), "a host unit keeps its key in Everything");
    assert_eq!(a["projects"], json!([{ "name": "e", "version": 1 }, { "name": "f", "version": 1 }]), "{a}");
    let hosts: Vec<&str> = a["graph"]["producers"].as_array().unwrap().iter().map(|p| p["producer"].as_str().unwrap()).collect();
    assert_eq!(hosts, [h.producer.to_string()], "the hosts of the unclaimed workloads: {a}");
    for key in ["at", "k", "records", "read_ms", "took_ms"] {
        assert!(a[key].is_u64(), "{key}: {a}");
    }
    // Everything's map has them all: nginx and the cluster's api among them, with f's cluster asked.
    let everything = get(&app, &format!("/v1/graph?at={v}&cluster=y&producers={}", four.producer)).await;
    assert!(workload_names(&everything).is_superset(&BTreeSet::from(["nginx.service".to_string(), "api".to_string()])), "{everything}");
    // A cluster the question asks is one more, held to the same agreement.
    let why = refused(&app, &format!("/v1/graph?unclaimed=yes&at={v}&cluster=y&producers={}", h.producer), StatusCode::CONFLICT).await;
    assert_eq!(why, "f and the question each name a cluster y with other hosts: what no project claims is drawn on one map, so it cannot be drawn until they agree");
    // Two projects that name one host's cluster apart cannot be drawn on one map.
    common::make_project(&app, &project("g", json!([{ "name": "z", "producers": [four.producer.to_string()] }]), json!([{ "id": "api", "workload": { "authority": "cluster:z", "kind": "K8s", "namespace": "shop", "name": "api" } }]))).await;
    let why = refused(&app, &format!("/v1/graph?unclaimed=yes&at={v}"), StatusCode::CONFLICT).await;
    assert_eq!(why, format!("f puts host {} in its cluster y and g in its cluster z: what no project claims is drawn on one map, so it cannot be drawn until they agree", four.producer));
}

#[tokio::test]
async fn workloads_in_no_project() {
    workloads_of_none(Arc::new(MemoryStore::default()), &tenant("t-else-map")).await;
}

#[tokio::test]
async fn sql_workloads_in_no_project() {
    let Some(store) = common::sql_store().await else { return };
    workloads_of_none(Arc::new(store), &tenant("t-else-map")).await;
}

/// Q names the pod shop/api of host 4 by its host and has no cluster; P puts host 4 in its cluster
/// c. Q's own map holds api as its part, so what no project claims has it not, although the map of
/// every project's clusters keys it by c. Then Q puts host 4 in c too: its own map keys the pod by
/// c, so its part by host is nothing on it, and api is no project's.
async fn claimed_by_its_host<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let mut four = pod_host(4, "api-1", 'e');
    common::put(&*store, tenant, Stream::Records, four.records()).await;
    let app = app(&store, tenant);
    let v = four.wall(35.0);
    let c = json!([{ "name": "c", "producers": [four.producer.to_string()] }]);
    let by_host = json!([{ "id": "api", "workload": { "authority": format!("host:{}", four.producer), "kind": "K8s", "namespace": "shop", "name": "api" } }]);
    common::make_project(&app, &project("q", json!([]), by_host.clone())).await;
    common::make_project(&app, &project("p", c.clone(), json!([]))).await;
    assert!(workload_names(&get(&app, &format!("/v1/graph?project=q&at={v}")).await).contains("api"), "Q's own map holds its part");
    let a = get(&app, &format!("/v1/graph?unclaimed=yes&at={v}")).await;
    assert!(!workload_names(&a).contains("api"), "Q's part, by its host: {a}");
    put_version(&app, "q", 1, &project("q", c, by_host)).await;
    assert!(!workload_names(&get(&app, &format!("/v1/graph?project=q&at={v}")).await).contains("api"), "Q's own map keys it by c now");
    let a = get(&app, &format!("/v1/graph?unclaimed=yes&at={v}")).await;
    let api = a["graph"]["workloads"].as_array().unwrap().iter().find(|w| w["key"]["name"] == "api").unwrap_or_else(|| panic!("no project's now: {a}"));
    assert_eq!(api["key"]["authority"], "cluster:c", "{a}");
}

#[tokio::test]
async fn a_part_named_by_its_host_is_claimed_where_another_project_clusters_the_host() {
    claimed_by_its_host(Arc::new(MemoryStore::default()), &tenant("t-else-host")).await;
}

#[tokio::test]
async fn sql_a_part_named_by_its_host_is_claimed_where_another_project_clusters_the_host() {
    let Some(store) = common::sql_store().await else { return };
    claimed_by_its_host(Arc::new(store), &tenant("t-else-host")).await;
}

async fn claims_at_v<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    let host = common::pod_host(&*store, tenant, 2, "api-2", "api", 'b').await;
    let one = Id128(1);
    let parts = json!([{ "id": "api-one", "workload": { "authority": format!("host:{one}"), "kind": "K8s", "namespace": "shop", "name": "api" } }]);
    let cluster = json!([{ "name": "c", "producers": [one.to_string(), host.to_string()] }]);
    common::make_project(&app, &project("p", json!([]), parts)).await;
    common::make_project(&app, &project("c", cluster, json!([]))).await;
    let (from, to) = (common::wall(0), common::wall(120));
    let graph = format!("/v1/graph?at={to}&unclaimed=yes");
    let key = "authority=cluster:c&kind=K8s&namespace=shop&name=api";
    let workload = format!("/v1/workload?{key}&at={to}&unclaimed=yes");
    let metrics = format!("/v1/metrics?{key}&from={from}&to={to}&unclaimed=yes");
    let service = format!("/v1/service?workload=cluster:c,K8s,shop,api&from={from}&to={to}&unclaimed=yes");
    assert!(workload_names(&get(&app, &graph).await).contains("api"), "only host 2 runs api");
    for uri in [&workload, &metrics, &service] { get(&app, uri).await; }
    let old_k = store.published(tenant).await.unwrap();
    common::pod_host(&*store, tenant, 1, "api-1", "api", 'a').await;
    assert!(!workload_names(&get(&app, &graph).await).contains("api"), "the cluster workload now includes p's part");
    for uri in [&workload, &metrics, &service] {
        assert!(refused(&app, uri, StatusCode::NOT_FOUND).await.contains("part api-one of project p"));
        get(&app, &format!("{uri}&k={old_k}")).await;
    }
}

#[tokio::test]
async fn claims_follow_member_producers_at_v_and_k() {
    claims_at_v(Arc::new(MemoryStore::default()), &tenant("t-claims-v")).await;
}

#[tokio::test]
async fn sql_claims_follow_member_producers_at_v_and_k() {
    let Some(store) = common::sql_store().await else { return };
    claims_at_v(Arc::new(store), &tenant("t-claims-v")).await;
}

/// Host 2 runs backend-1 of shop/backend, which a sender scoped to the cluster lab sends 3 lines
/// of; project `o` puts host 2 in its cluster lab and claims nothing there, and `n` claims a unit
/// of host 2. What no project claims keys backend by lab, and the workload is asked again by that
/// key: `/v1/workload`, the logs' `workload=` and `/v1/service`, each under `unclaimed=yes`, use
/// the associations of the map that listed it. A workload a project claims is refused there in
/// words.
async fn asked_again<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let h2 = common::pod_host(&*store, tenant, 2, "backend-1", "backend", 'd').await;
    let lab = common::sender_of(&*store, tenant, "lab", 0x9401, "cluster:lab", None).await;
    send(&*store, &lab, Signal::Logs, common::pod_lines("backend-1", "api", 3)).await;
    let app = app(&store, tenant);
    common::make_project(&app, &project("o", json!([{ "name": "lab", "producers": [h2.to_string()] }]), json!([]))).await;
    common::make_project(&app, &project("n", json!([]), json!([{ "id": "init", "workload": unit(h2, "kubelet.service") }]))).await;
    let (from, to, v) = (common::wall(0), common::wall(300), common::wall(120));
    let listed = get(&app, &format!("/v1/graph?unclaimed=yes&at={v}")).await;
    let backend = listed["graph"]["workloads"].as_array().unwrap().iter().find(|w| w["key"]["name"] == "backend").unwrap_or_else(|| panic!("{listed}"))["key"].clone();
    assert_eq!(backend["authority"], "cluster:lab", "{listed}");
    let projects = json!([{ "name": "n", "version": 1 }, { "name": "o", "version": 1 }]);
    // Its workload, on the map that listed it.
    let one = get(&app, &format!("/v1/workload?unclaimed=yes&at={v}&authority=cluster:lab&kind=K8s&namespace=shop&name=backend")).await;
    assert_eq!((one["workload"]["key"].clone(), one["projects"].clone()), (backend.clone(), projects.clone()), "{one}");
    // Its lines, tied with the clusters of that map.
    let lines = get(&app, &format!("/v1/app/logs?from={from}&to={to}&unclaimed=yes&workload=cluster:lab,K8s,shop,backend")).await;
    assert_eq!((lines["lines"].as_array().unwrap().len(), lines["projects"].clone()), (3, projects.clone()), "{lines}");
    // Its page: running, and its source used.
    let page = get(&app, &format!("/v1/service?unclaimed=yes&workload=cluster:lab,K8s,shop,backend&from={from}&to={to}")).await;
    assert_eq!((page["evidence"]["parts"][0]["state"].as_str(), page["evidence"]["complete"].as_bool()), (Some("running"), Some(true)), "{page}");
    assert_eq!((page["in_projects"].clone(), page["projects"].clone()), (json!([]), projects.clone()), "{page}");
    assert_eq!(page["evidence"]["parts"][0]["logs"]["lines"], 3, "{page}");
    // What its members used, and its metric names: of the same map, and the same moment.
    let used = get(&app, &format!("/v1/metrics?unclaimed=yes&from={from}&to={to}&authority=cluster:lab&kind=K8s&namespace=shop&name=backend")).await;
    assert_eq!((used["workload"].clone(), used["projects"].clone()), (backend.clone(), projects.clone()), "{used}");
    let names = get(&app, &format!("/v1/app/metrics?from={from}&to={to}&unclaimed=yes&workload=cluster:lab,K8s,shop,backend")).await;
    assert_eq!(names["projects"], projects, "{names}");
    // Asked of everything, with no cluster, the key is not on its map: said so, never shown empty.
    let why = refused(&app, &format!("/v1/workload?at={v}&authority=cluster:lab&kind=K8s&namespace=shop&name=backend"), StatusCode::NOT_FOUND).await;
    assert!(why.starts_with("backend is not found at"), "{why}");
    // A workload a project claims is not what no project claims: refused in words, on both routes.
    let claimed = format!("host:{h2}");
    let why = refused(&app, &format!("/v1/workload?unclaimed=yes&at={v}&authority={claimed}&kind=Unit&namespace=-&name=kubelet.service"), StatusCode::NOT_FOUND).await;
    assert_eq!(why, "kubelet.service is part init of project n at version 1, so not what no project claims: open it in that project");
    let why = refused(&app, &format!("/v1/service?unclaimed=yes&workload={claimed},Unit,-,kubelet.service&from={from}&to={to}"), StatusCode::NOT_FOUND).await;
    assert_eq!(why, "kubelet.service is part init of project n at version 1, so not what no project claims: open it in that project");
    // With a project, refused as every route of what no project claims refuses it.
    let why = refused(&app, &format!("/v1/service?unclaimed=yes&project=o&workload=cluster:lab,K8s,shop,backend&from={from}&to={to}"), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, infr_server::questions::UNCLAIMED_ALONE);
}

#[tokio::test]
async fn a_workload_no_project_claims_is_asked_again_by_the_key_it_was_listed_by() {
    asked_again(Arc::new(MemoryStore::default()), &tenant("t-else-again")).await;
}

#[tokio::test]
async fn sql_a_workload_no_project_claims_is_asked_again_by_the_key_it_was_listed_by() {
    let Some(store) = common::sql_store().await else { return };
    asked_again(Arc::new(store), &tenant("t-else-again")).await;
}

async fn service_routes<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let host = common::pod_host(&*store, tenant, 2, "api-1", "api", 'd').await;
    let app = app(&store, tenant);
    common::make_project(&app, &project("p", json!([]), json!([]))).await;
    let authority = format!("host:{host}");
    let free = common::sender_of(&*store, tenant, "free", 0x9421, &authority, None).await;
    let own = common::sender_of(&*store, tenant, "own", 0x9422, &authority, Some("p")).await;
    let resource = [("service.name", "web"), ("k8s.namespace.name", "shop"), ("k8s.pod.name", "api-1")];
    for (sender, route) in [(&free, "/free"), (&own, "/owned")] {
        let points = [(common::wall(40), 1.0), (common::wall(80), 3.0)];
        let counter = common::counter_request(&resource, "http_requests_total", &[("route", route), ("status_code", "200")], common::wall(30), &points);
        send(&*store, sender, Signal::Metrics, counter).await;
    }
    let page = |authority: &str| format!("/v1/service?unclaimed=yes&workload={authority},K8s,shop,api&from={}&to={}", common::wall(0), common::wall(120));
    let before = get(&app, &page(&authority)).await;
    assert_eq!(before["evidence"]["parts"][0]["counters"][0]["routes"], json!(["/free"]), "{}", before["evidence"]);
    put_version(&app, "p", 1, &project("p", json!([{ "name": "c", "producers": [host.to_string()] }]), json!([]))).await;
    let after = get(&app, &page("cluster:c")).await;
    assert_eq!(after["evidence"]["parts"][0]["counters"][0]["routes"], json!(["/free"]), "{}", after["evidence"]);
}

#[tokio::test]
async fn service_counter_routes_come_from_the_unclaimed_workloads_senders() {
    service_routes(Arc::new(MemoryStore::default()), &tenant("t-free-routes")).await;
}

#[tokio::test]
async fn sql_service_counter_routes_come_from_the_unclaimed_workloads_senders() {
    let Some(store) = common::sql_store().await else { return };
    service_routes(Arc::new(store), &tenant("t-free-routes")).await;
}

// ---- Pages. ----

/// A page of one source, then the next by its cursor: a line sent between the pages does not move
/// page 2, which is read at page 1's K. An edit to Q between the pages refuses page 2 in words.
async fn pages<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let first = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes&limit=1", window(&seed))).await;
    assert_eq!((first["sources"].as_array().unwrap().len(), first["total"].clone()), (1, json!(2)), "{first}");
    let next = first["next"].as_str().unwrap_or_else(|| panic!("a next page: {first}")).to_string();
    // A late source of no project, inside the window.
    send(&*store, &seed.loose, Signal::Logs, common::lines_request(&[("service.name", "late")], &[(seed.from + 60 * S, vec![])])).await;
    let second = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes&limit=1&after={next}", window(&seed))).await;
    assert_eq!((second["k"].clone(), second["total"].clone(), second["next"].clone()), (first["k"].clone(), json!(2), Value::Null), "at page 1's K: {second}");
    let both: BTreeSet<(String, String)> = named(&first).union(&named(&second)).cloned().collect();
    assert_eq!(both, BTreeSet::from([pair("web", "loose"), pair("loose", "loose")]), "{second}");
    // The page's length is not the question: a longer page 2 is the same question.
    let longer = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes&limit=50&after={next}", window(&seed))).await;
    assert_eq!(named(&longer), named(&second), "{longer}");
    // From the start again: the late source is there at the K of now.
    let now = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes", window(&seed))).await;
    assert!(named(&now).contains(&pair("late", "loose")), "{now}");
    // Another question, a cursor that is none, and a page too long.
    let why = refused(&app, &format!("/v1/app/sources?from={}&to={}&unclaimed=yes&after={next}", seed.from, seed.to - 1), StatusCode::BAD_REQUEST).await;
    assert!(why.starts_with("the cursor after is of another question"), "{why}");
    let why = refused(&app, &format!("/v1/app/sources?{}&unclaimed=yes&after=nope", window(&seed)), StatusCode::BAD_REQUEST).await;
    assert!(why.starts_with("after is the cursor"), "{why}");
    let why = refused(&app, &format!("/v1/app/sources?{}&unclaimed=yes&limit=501", window(&seed)), StatusCode::BAD_REQUEST).await;
    assert!(why.starts_with("limit takes a whole number from 1 to 500"), "{why}");
    // Q changes: page 2 of the first page is refused.
    put_version(&app, "q", 1, &q_takes_loose("Q 2")).await;
    let why = refused(&app, &format!("/v1/app/sources?{}&unclaimed=yes&limit=1&after={next}", window(&seed)), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, "a project changed since the first page: ask again from the start");
    // A token made since: the same, in its words.
    let first = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes&limit=1", window(&seed))).await;
    let next = first["next"].as_str().unwrap_or_else(|| panic!("a next page: {first}")).to_string();
    common::sender_of(&*store, tenant, "late-token", 0x9e01, "", Some("q")).await;
    let why = refused(&app, &format!("/v1/app/sources?{}&unclaimed=yes&limit=1&after={next}", window(&seed)), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, "a token changed since the first page: ask again from the start");
}

/// Every answer made from what no project claims names its moment, and a later page of lines is
/// of its first page's moment: once Q changes, or a token is made, it is refused in the sources'
/// words.
async fn lines_of_one_moment<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let at_1 = json!([{ "name": "p", "version": 1 }, { "name": "q", "version": 1 }]);
    for uri in [
        format!("/v1/app/logs?{}&unclaimed=yes", window(&seed)),
        format!("/v1/app/logs/stats?{}&unclaimed=yes&by=service", window(&seed)),
        format!("/v1/app/logs/values?{}&unclaimed=yes&field=service", window(&seed)),
        format!("/v1/app/traces?{}&unclaimed=yes", window(&seed)),
        format!("/v1/app/series?{}&unclaimed=yes&name=outsider_total&fn=rate&step_s=60", window(&seed)),
        format!("/v1/app/metrics?{}&unclaimed=yes", window(&seed)),
        format!("/v1/app/metrics/values?{}&unclaimed=yes&metric=outsider_total&label=zone", window(&seed)),
    ] {
        assert_eq!(get(&app, &uri).await["projects"], at_1, "{uri}");
    }
    // A cursor issued before unclaimed moments were recorded still decodes as a logs cursor.
    let legacy = |a: &Value| {
        let hex = a["cursor"].as_str().unwrap();
        let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i+2], 16).unwrap()).collect();
        let mut cursor: Value = serde_json::from_slice(&bytes).unwrap();
        cursor.as_object_mut().unwrap().remove("m");
        infr_server::otlp::hex(&serde_json::to_vec(&cursor).unwrap())
    };
    let page = |cursor: &str| format!("/v1/app/logs?{}&unclaimed=yes&limit=1{cursor}", window(&seed));
    let first = get(&app, &page("")).await;
    let next = |a: &Value| format!("&cursor={}", a["cursor"].as_str().unwrap_or_else(|| panic!("a next page: {a}")));
    // The same moment: page 2 is given.
    let second = get(&app, &page(&next(&first))).await;
    assert_eq!(second["projects"], at_1, "{second}");
    let old = legacy(&first);
    assert_eq!(refused(&app, &page(&format!("&cursor={old}")), StatusCode::BAD_REQUEST).await, "the cursor has no moment for what no project claims: ask again from the start");
    let all = format!("/v1/app/logs?{}&limit=1", window(&seed));
    let old_all = legacy(&get(&app, &all).await);
    assert_eq!(get(&app, &format!("{all}&cursor={old_all}")).await["lines"].as_array().unwrap().len(), 1);
    put_version(&app, "q", 1, &q_takes_loose("Q 2")).await;
    assert_eq!(refused(&app, &page(&next(&first)), StatusCode::BAD_REQUEST).await, "a project changed since the first page: ask again from the start");
    let first = get(&app, &page("")).await;
    common::sender_of(&*store, tenant, "late-token", 0x9e02, "", Some("q")).await;
    assert_eq!(refused(&app, &page(&next(&first)), StatusCode::BAD_REQUEST).await, "a token changed since the first page: ask again from the start");
}

#[tokio::test]
async fn a_page_of_lines_no_project_claims_is_of_its_first_pages_moment() {
    lines_of_one_moment(Arc::new(MemoryStore::default()), &tenant("t-else-lines")).await;
}

#[tokio::test]
async fn sql_a_page_of_lines_no_project_claims_is_of_its_first_pages_moment() {
    let Some(store) = common::sql_store().await else { return };
    lines_of_one_moment(Arc::new(store), &tenant("t-else-lines")).await;
}

#[tokio::test]
async fn a_page_keeps_its_k_and_versions() {
    pages(Arc::new(MemoryStore::default()), &tenant("t-else-pages")).await;
}

#[tokio::test]
async fn sql_a_page_keeps_its_k_and_versions() {
    let Some(store) = common::sql_store().await else { return };
    pages(Arc::new(store), &tenant("t-else-pages")).await;
}

// ---- Bounds and refusals. ----

/// 10,001 sources of the window, and then 101 projects, are each refused in words.
async fn bounds<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let many: Vec<(Vec<(String, String)>, u64)> = (0..10_001u64).map(|i| (vec![("service.name".to_string(), format!("m-{i}"))], seed.from + 50 * S)).collect();
    send(&*store, &seed.loose, Signal::Logs, common::many_sources_request(&many)).await;
    let why = refused(&app, &format!("/v1/app/sources?{}&unclaimed=yes", window(&seed)), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, "there are more than 10000 sources in this window, and what no project claims is found among at most 10000: ask a shorter window");
    let why = refused(&app, &format!("/v1/app/logs?{}&unclaimed=yes", window(&seed)), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, "there are more than 10000 sources in this window, and what no project claims is found among at most 10000: ask a shorter window");
    // A window before them all is answered.
    let before = format!("from={}&to={}", seed.from, seed.from + 49 * S);
    assert!(get(&app, &format!("/v1/app/sources?{before}&unclaimed=yes")).await["sources"].is_array());
    // p and q, and 98 more: 100 are answered.
    for i in 0..98 {
        common::make_project(&app, &format!(r#"{{ "schema": "infrensic.project/1", "name": "n{i:03}", "title": "N", "parts": [], "landing": "overview" }}"#)).await;
    }
    let a = get(&app, &format!("/v1/app/sources?{before}&unclaimed=yes")).await;
    assert_eq!(a["projects"].as_array().unwrap().len(), 100, "100 projects are answered: {}", a["projects"]);
    common::make_project(&app, r#"{ "schema": "infrensic.project/1", "name": "z-last", "title": "Z", "parts": [], "landing": "overview" }"#).await;
    let more = "there are more than 100 projects, and what no project claims is answered over at most 100: ask a project's own questions";
    assert_eq!(refused(&app, &format!("/v1/app/sources?{before}&unclaimed=yes"), StatusCode::BAD_REQUEST).await, more);
    assert_eq!(refused(&app, "/v1/graph?unclaimed=yes", StatusCode::BAD_REQUEST).await, more);
    assert_eq!(refused(&app, &format!("/v1/app/logs/stats?{before}&unclaimed=yes"), StatusCode::BAD_REQUEST).await, more);
}

#[tokio::test]
async fn bounded() {
    bounds(Arc::new(MemoryStore::default()), &tenant("t-else-bounds")).await;
}

#[tokio::test]
async fn sql_bounded() {
    let Some(store) = common::sql_store().await else { return };
    bounds(Arc::new(store), &tenant("t-else-bounds")).await;
}

#[tokio::test]
async fn unclaimed_with_a_project_is_refused() {
    let store = Arc::new(MemoryStore::default());
    let tenant = tenant("t-else-alone");
    let seed = projects_seed(&store, &tenant).await;
    let app = app(&store, &tenant);
    for uri in [
        format!("/v1/app/sources?{}&unclaimed=yes&project=p", window(&seed)),
        format!("/v1/app/logs?{}&unclaimed=yes&project=p", window(&seed)),
        format!("/v1/app/logs/stats?{}&unclaimed=yes&part=web", window(&seed)),
        format!("/v1/app/traces?{}&unclaimed=yes&project=p&part=web", window(&seed)),
        "/v1/graph?unclaimed=yes&project=p".to_string(),
    ] {
        assert_eq!(refused(&app, &uri, StatusCode::BAD_REQUEST).await, infr_server::questions::UNCLAIMED_ALONE, "{uri}");
    }
    let why = refused(&app, &format!("/v1/app/sources?{}&unclaimed=yes&all=yes", window(&seed)), StatusCode::BAD_REQUEST).await;
    assert!(why.starts_with("all=yes says why each source is in a project"), "{why}");
    assert_eq!(refused(&app, &format!("/v1/app/sources?{}&unclaimed=maybe", window(&seed)), StatusCode::BAD_REQUEST).await, "unclaimed is yes or no, not maybe");
    // The list's ties are on the projects' combined map.
    let why = refused(&app, &format!("/v1/app/sources?{}&unclaimed=yes&cluster=lab&producers={}", window(&seed), seed.host), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, "the sources no project claims are tied with the projects' clusters: ask them without cluster and producers");
}

// ---- One moment of the registry, and what one question costs. ----

mod moving {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ::infr_server::store::*;
    use infr_model::v2::Id128;
    use infr_resolve::window::{Marks, Range};
    use infr_resolve::{Rules, Stored};

    /// Edits made between two reads.
    pub type Edit = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

    /// A store as it is, but for its reads of a version of the projects watched: once such a
    /// version is read, and before its reader reads on, the edit is made, `edits` times in all.
    /// And it counts its reads of sources and of the registry's lists.
    pub struct Moving<S> {
        pub inner: S,
        pub watched: Vec<String>,
        pub edit: std::sync::Mutex<Option<Edit>>,
        pub edits: AtomicUsize,
        editing: std::sync::atomic::AtomicBool,
        pub on_sources: std::sync::Mutex<Option<Edit>>,
        pub fail_map: std::sync::atomic::AtomicBool,
        pub sources_reads: AtomicUsize,
        pub list_reads: AtomicUsize,
    }

    impl<S> Moving<S> {
        pub fn new(inner: S, watched: &[&str]) -> Moving<S> {
            Moving { inner, watched: watched.iter().map(|p| p.to_string()).collect(), edit: Default::default(), edits: AtomicUsize::new(0), editing: Default::default(), on_sources: Default::default(), fail_map: Default::default(), sources_reads: AtomicUsize::new(0), list_reads: AtomicUsize::new(0) }
        }

        /// The edit made at the next `times` reads of a watched project's version.
        pub fn edit_at(&self, times: usize, edit: Edit) {
            *self.edit.lock().unwrap() = Some(edit);
            self.edits.store(times, Ordering::SeqCst);
        }

        pub fn left(&self) -> usize {
            self.edits.load(Ordering::SeqCst)
        }

        /// The reads of sources and of the lists of projects and senders, since the last call.
        pub fn reads(&self) -> (usize, usize) {
            (self.sources_reads.swap(0, Ordering::SeqCst), self.list_reads.swap(0, Ordering::SeqCst))
        }
    }

    impl<S: Documents> Documents for Moving<S> {
        async fn doc_put(&self, tenant: &str, key: &DocKey, base: Base, text: &str, info: &HeadInfo, guard: &Guard, change: &Change) -> Result<Put, StoreError> {
            self.inner.doc_put(tenant, key, base, text, info, guard, change).await
        }
        async fn doc_make_project(&self, tenant: &str, name: &str, text: &str, info: &HeadInfo, starter: Option<(&str, &HeadInfo)>, change: &Change) -> Result<Put, StoreError> {
            self.inner.doc_make_project(tenant, name, text, info, starter, change).await
        }
        async fn doc_remove(&self, tenant: &str, key: &DocKey, base: u64, change: &Change) -> Result<Put, StoreError> {
            self.inner.doc_remove(tenant, key, base, change).await
        }
        async fn doc_head(&self, tenant: &str, key: &DocKey) -> Result<Head, StoreError> {
            self.inner.doc_head(tenant, key).await
        }
        async fn doc_get(&self, tenant: &str, key: &DocKey, version: u64) -> Result<Option<KeptDoc>, StoreError> {
            let got = self.inner.doc_get(tenant, key, version).await;
            // The edits, let in once this version is read and before the reader reads on.
            let edit = if key.kind == DocKind::Project && self.watched.contains(&key.project) && self.edits.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() { self.edit.lock().unwrap().clone() } else { None };
            if let Some(edit) = edit
                && !self.editing.swap(true, Ordering::SeqCst)
            {
                edit().await;
                self.editing.store(false, Ordering::SeqCst);
            }
            got
        }
        async fn doc_versions(&self, tenant: &str, key: &DocKey, before: Option<u64>, limit: usize) -> Result<Vec<VersionMeta>, StoreError> {
            self.inner.doc_versions(tenant, key, before, limit).await
        }
        async fn doc_list(&self, tenant: &str, kind: DocKind, project: Option<&str>, after: Option<&str>, limit: usize) -> Result<Vec<(DocKey, VersionMeta, HeadInfo)>, StoreError> {
            self.list_reads.fetch_add(1, Ordering::SeqCst);
            self.inner.doc_list(tenant, kind, project, after, limit).await
        }
        async fn doc_dashboards(&self, tenant: &str, project: &str, after: Option<&str>, limit: usize) -> Result<Option<DashboardPage>, StoreError> {
            self.inner.doc_dashboards(tenant, project, after, limit).await
        }
    }

    impl<S: Registry> Registry for Moving<S> {
        async fn token_add(&self, tenant: &str, hash: &str, expires_s: u64) -> Result<(), StoreError> {
            self.inner.token_add(tenant, hash, expires_s).await
        }
        async fn token_take(&self, hash: &str, now_s: u64) -> Result<Option<String>, StoreError> {
            self.inner.token_take(hash, now_s).await
        }
        async fn producer_bind(&self, tenant: &str, producer: Id128, key_hash: &str, cert_ends_s: u64) -> Result<Bound, StoreError> {
            self.inner.producer_bind(tenant, producer, key_hash, cert_ends_s).await
        }
        async fn producers(&self, tenant: &str) -> Result<Vec<Id128>, StoreError> {
            self.inner.producers(tenant).await
        }
        async fn producer_key(&self, tenant: &str, producer: Id128) -> Result<Option<String>, StoreError> {
            self.inner.producer_key(tenant, producer).await
        }
        async fn ingest_token_make(&self, sender: &Sender, hash: &str) -> Result<Made, StoreError> {
            self.inner.ingest_token_make(sender, hash).await
        }
        async fn ingest_token_rotate(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, hash: &str) -> Result<Rotate, StoreError> {
            self.inner.ingest_token_rotate(tenant, project, name, sender, hash).await
        }
        async fn ingest_token_revoke(&self, tenant: &str, project: Option<&str>, name: &str, sender: Id128, last: bool) -> Result<Revoke, StoreError> {
            self.inner.ingest_token_revoke(tenant, project, name, sender, last).await
        }
        async fn ingest_sender(&self, hash: &str) -> Result<Option<Sender>, StoreError> {
            self.inner.ingest_sender(hash).await
        }
        async fn ingest_senders(&self, tenant: &str) -> Result<Vec<SenderRow>, StoreError> {
            self.list_reads.fetch_add(1, Ordering::SeqCst);
            self.inner.ingest_senders(tenant).await
        }
        async fn ingest_senders_for(&self, tenant: &str, project: &str, scopes: &[String]) -> Result<Vec<SenderRow>, StoreError> {
            self.inner.ingest_senders_for(tenant, project, scopes).await
        }
        async fn ingest_senders_by_id(&self, tenant: &str, ids: &[Id128]) -> Result<Vec<SenderRow>, StoreError> {
            self.inner.ingest_senders_by_id(tenant, ids).await
        }
        async fn project_tokens(&self, tenant: &str, project: &str, after: Option<Id128>, limit: usize) -> Result<Vec<SenderRow>, StoreError> {
            self.inner.project_tokens(tenant, project, after, limit).await
        }
        async fn project_state(&self, tenant: &str, project: &str) -> Result<Option<ProjectState>, StoreError> {
            self.inner.project_state(tenant, project).await
        }
        async fn ingest_senders_keep(&self, senders: &[Sender]) -> Result<Option<(Sender, String)>, StoreError> {
            self.inner.ingest_senders_keep(senders).await
        }
    }

    impl<S: Store> Store for Moving<S> {
        async fn stored_runs(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, first: u64, last: u64) -> Result<Vec<(u64, u64)>, StoreError> {
            self.inner.stored_runs(tenant, stream, producer, epoch, first, last).await
        }
        async fn reserve(&self, tenant: &str, n: u64, intent: &Intent) -> Result<u64, StoreError> {
            self.inner.reserve(tenant, n, intent).await
        }
        async fn reserve_app(&self, tenant: &str, intent: &Intent, pending: &::infr_server::enrich::Tally) -> Result<u64, StoreError> {
            self.inner.reserve_app(tenant, intent, pending).await
        }
        async fn enrich_counts(&self, tenant: &str) -> Result<::infr_server::enrich::Tally, StoreError> {
            self.inner.enrich_counts(tenant).await
        }
        async fn insert(&self, tenant: &str, query_id: &str, rows: &[Row]) -> Result<(), StoreError> {
            self.inner.insert(tenant, query_id, rows).await
        }
        async fn insert_samples(&self, tenant: &str, query_id: &str, rows: &[Row]) -> Result<(), StoreError> {
            self.inner.insert_samples(tenant, query_id, rows).await
        }
        async fn app_receipt(&self, tenant: &str, sender: Id128, stream: Stream, digest: &str, rejected: u64, why: &str, now_ns: u64, accepted: u64, log_received_ns: Option<u64>) -> Result<Receipt, StoreError> {
            self.inner.app_receipt(tenant, sender, stream, digest, rejected, why, now_ns, accepted, log_received_ns).await
        }
        async fn insert_app(&self, tenant: &str, query_id: &str, sender: &Sender, seq: u64, k: u64, received_ns: u64, rows: &::infr_server::otlp::AppRows) -> Result<(), StoreError> {
            self.inner.insert_app(tenant, query_id, sender, seq, k, received_ns, rows).await
        }
        fn app_retention(&self) -> Retention {
            self.inner.app_retention()
        }
        async fn app_sources(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64) -> Result<Result<Vec<SourceSeen>, String>, StoreError> {
            self.sources_reads.fetch_add(1, Ordering::SeqCst);
            self.inner.app_sources(tenant, from_ns, to_ns, k).await
        }
        async fn app_sources_for(&self, tenant: &str, q: &SourcesRead) -> Result<Result<SourcesFound, String>, StoreError> {
            self.sources_reads.fetch_add(1, Ordering::SeqCst);
            let edit = self.on_sources.lock().unwrap().take();
            if let Some(edit) = edit { edit().await; }
            self.inner.app_sources_for(tenant, q).await
        }
        async fn app_label_values(&self, tenant: &str, q: &LabelValuesRead) -> Result<Result<LabelValues, String>, StoreError> {
            self.inner.app_label_values(tenant, q).await
        }
        async fn app_metric_names(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64, sources: Option<&[::infr_server::store::SourceKey]>) -> Result<Result<Vec<MetricName>, String>, StoreError> {
            self.inner.app_metric_names(tenant, from_ns, to_ns, k, sources).await
        }
        async fn read_points(&self, tenant: &str, q: &PointsRead) -> Result<Result<Vec<::infr_server::app_metrics::Stream>, String>, StoreError> {
            self.inner.read_points(tenant, q).await
        }
        async fn read_logs(&self, tenant: &str, q: &::infr_server::app_logs::LogsRead) -> Result<Result<Vec<::infr_server::app_logs::LogLine>, String>, StoreError> {
            self.inner.read_logs(tenant, q).await
        }
        async fn log_stats(&self, tenant: &str, q: &::infr_server::app_logs::StatsRead) -> Result<Result<::infr_server::app_logs::Stats, String>, StoreError> {
            self.inner.log_stats(tenant, q).await
        }
        async fn log_values(&self, tenant: &str, q: &::infr_server::app_logs::ValuesRead) -> Result<Result<::infr_server::app_logs::Values, String>, StoreError> {
            self.inner.log_values(tenant, q).await
        }
        async fn read_traces(&self, tenant: &str, q: &::infr_server::app_logs::TracesRead) -> Result<Result<::infr_server::app_logs::Traces, String>, StoreError> {
            self.inner.read_traces(tenant, q).await
        }
        async fn read_trace(&self, tenant: &str, q: &::infr_server::app_logs::TraceRead) -> Result<Result<Vec<::infr_server::app_logs::SpanLine>, String>, StoreError> {
            self.inner.read_trace(tenant, q).await
        }
        async fn read_app(&self, tenant: &str, stream: Stream, k: u64, from_ns: u64, to_ns: u64) -> Result<::infr_server::otlp::AppRows, StoreError> {
            self.inner.read_app(tenant, stream, k, from_ns, to_ns).await
        }
        async fn read_samples(&self, tenant: &str, query: &SampleQuery) -> Result<Vec<SampleRow>, StoreError> {
            self.inner.read_samples(tenant, query).await
        }
        async fn present(&self, tenant: &str, producer: Id128, epoch: Id128, first: u64, last: u64) -> Result<BTreeMap<u64, u64>, StoreError> {
            self.inner.present(tenant, producer, epoch, first, last).await
        }
        async fn enlist(&self, tenant: &str, producer: Id128, epoch: Id128, first_k: u64) -> Result<(), StoreError> {
            self.inner.enlist(tenant, producer, epoch, first_k).await
        }
        async fn acknowledge(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, runs: &[(u64, u64)], through_k: u64, query_id: Option<&str>) -> Result<(), StoreError> {
            self.inner.acknowledge(tenant, stream, producer, epoch, runs, through_k, query_id).await
        }
        async fn settle(&self, tenant: &str) -> Result<(), StoreError> {
            self.inner.settle(tenant).await
        }
        async fn published(&self, tenant: &str) -> Result<u64, StoreError> {
            self.inner.published(tenant).await
        }
        async fn marks(&self, tenant: &str, k: u64, v: u64, rules: &Rules) -> Result<Marks, StoreError> {
            if self.fail_map.load(Ordering::SeqCst) {
                return Err(StoreError::Unavailable("test map unavailable".into()));
            }
            self.inner.marks(tenant, k, v, rules).await
        }
        async fn latest_scans(&self, tenant: &str, k: u64) -> Result<BTreeMap<Id128, u64>, StoreError> {
            self.inner.latest_scans(tenant, k).await
        }
        async fn latest_host_samples(&self, tenant: &str, k: u64, from_ns: u64) -> Result<BTreeMap<Id128, u64>, StoreError> {
            self.inner.latest_host_samples(tenant, k, from_ns).await
        }
        async fn read_ranges(&self, tenant: &str, ranges: &BTreeMap<(Id128, Id128), Range>, k: u64) -> Result<Vec<Stored>, StoreError> {
            self.inner.read_ranges(tenant, ranges, k).await
        }
        async fn read_lines(&self, tenant: &str, up_to_k: Option<u64>) -> Result<Vec<Row>, StoreError> {
            self.inner.read_lines(tenant, up_to_k).await
        }
    }
}

/// Edits of one project, each its next version of `text` titled by its number, through the API at
/// the version counted in `version`: what `Moving` makes between two reads.
fn edits(app: &Router, version: &Arc<std::sync::atomic::AtomicU64>, name: &'static str, text: String) -> moving::Edit {
    let (app, version) = (app.clone(), version.clone());
    Arc::new(move || {
        let (app, version, text) = (app.clone(), version.clone(), text.clone());
        Box::pin(async move {
            let at = version.load(std::sync::atomic::Ordering::SeqCst);
            let mut doc: Value = serde_json::from_str(&text).unwrap();
            doc["title"] = json!(format!("{} {}", doc["title"].as_str().unwrap(), at + 1));
            put_version(&app, name, at, &doc.to_string()).await;
            version.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    })
}

async fn service_moment<S: Store + Registry>(inner: S, tenant: &str) {
    let store = Arc::new(moving::Moving::new(inner, &[]));
    let host = common::pod_host(&*store, tenant, 2, "api-1", "api", 'd').await;
    let app = app(&store, tenant);
    let cluster = json!([{ "name": "c", "producers": [host.to_string()] }]);
    let claim = json!([{ "id": "lines", "source": { "service.name": "web" }, "from_any_sender": true }]);
    common::make_project(&app, &project("p", cluster.clone(), claim)).await;
    let sender = common::sender_of(&*store, tenant, "free", 0x9423, "cluster:c", None).await;
    send(&*store, &sender, Signal::Logs, common::pod_lines("api-1", "web", 3)).await;
    let version = Arc::new(std::sync::atomic::AtomicU64::new(1));
    *store.on_sources.lock().unwrap() = Some(edits(&app, &version, "p", project("p", cluster, json!([]))));
    let w = format!("unclaimed=yes&from={}&to={}", common::wall(0), common::wall(120));
    let page = get(&app, &format!("/v1/service?{w}&workload=cluster:c,K8s,shop,api")).await;
    assert_eq!(page["evidence"]["parts"][0]["logs"]["lines"], 3);
    assert_eq!(page["projects"], json!([{ "name": "p", "version": 2 }]), "the project released those three lines at version 2");
    let stamp = page["moment"].as_str().expect("the token and project moment");
    for path in ["/v1/app/sources", "/v1/app/logs", "/v1/graph"] {
        let uri = if path == "/v1/graph" { format!("{path}?unclaimed=yes&at={}", common::wall(120)) } else { format!("{path}?{w}") };
        assert_eq!(get(&app, &uri).await["moment"], stamp, "{path}");
    }
    common::sender_of(&*store, tenant, "another", 0x9424, "cluster:c", None).await;
    let next = get(&app, &format!("/v1/app/logs?{w}")).await;
    assert_eq!(next["projects"], page["projects"]);
    assert_ne!(next["moment"], stamp);
    // If we cannot establish membership at V, do not start the telemetry read.
    store.fail_map.store(true, std::sync::atomic::Ordering::SeqCst);
    store.reads();
    let unavailable = ask(&app, "GET", &format!("/v1/service?unclaimed=yes&from={}&to={}&workload=cluster:c,K8s,shop,api", common::wall(1), common::wall(120)), &[BEARER], "").await;
    assert_eq!((unavailable.status, store.reads().0), (StatusCode::SERVICE_UNAVAILABLE, 0));
}

#[tokio::test]
async fn service_evidence_and_membership_share_the_projects_and_tokens_moment() {
    service_moment(MemoryStore::default(), &tenant("t-page-moment")).await;
}

#[tokio::test]
async fn sql_service_evidence_and_membership_share_the_projects_and_tokens_moment() {
    let Some(store) = common::sql_store().await else { return };
    service_moment(store, &tenant("t-page-moment")).await;
}

/// Once what no project claims has read one project's version, that project changes, before the
/// rest is read. The answer lists the versions that stood when it was given, and is theirs: Q
/// takes loose, so loose is not in it. A complement whose projects move every time it is made is
/// refused in words, and answered once they stand. The map's the same: e's next version claims
/// postgres while the map is made.
async fn one_moment<S: Store + Registry>(inner: S, tenant: &str) {
    let store = Arc::new(moving::Moving::new(inner, &["q", "e"]));
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let q_version = Arc::new(std::sync::atomic::AtomicU64::new(1));

    store.edit_at(1, edits(&app, &q_version, "q", q_takes_loose("Q")));
    let a = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes", window(&seed))).await;
    assert_eq!(store.left(), 0, "the edit was made while what no project claims was made");
    assert_eq!(a["projects"], json!([{ "name": "p", "version": 1 }, { "name": "q", "version": 2 }]), "the versions that stood when it was given: {a}");
    assert_eq!(named(&a), BTreeSet::from([pair("web", "loose")]), "Q's version 2 takes loose: {a}");

    // Logs, in a window of their own, as Q moves once more.
    store.edit_at(1, edits(&app, &q_version, "q", common::PROJECT_Q.to_string()));
    let w = format!("from={}&to={}", seed.from + S, seed.to);
    let got = get(&app, &format!("/v1/app/logs/stats?by=service&{w}&unclaimed=yes")).await;
    assert_eq!(store.left(), 0);
    let services: BTreeSet<&str> = got["groups"].as_array().unwrap().iter().map(|g| g["by"]["service"].as_str().unwrap()).collect();
    assert_eq!(services, BTreeSet::from(["loose", "web"]), "Q's version 3 takes loose no more: {got}");

    // Every time it is made, a project moves: refused in words, then answered once they stand.
    let w2 = format!("from={}&to={}", seed.from + 2 * S, seed.to);
    store.edit_at(usize::MAX, edits(&app, &q_version, "q", common::PROJECT_Q.to_string()));
    let why = refused(&app, &format!("/v1/app/sources?{w2}&unclaimed=yes"), StatusCode::SERVICE_UNAVAILABLE).await;
    assert_eq!(why, "the projects or their tokens changed while what no project claims was found, 3 times: ask again");
    store.edit_at(0, edits(&app, &q_version, "q", common::PROJECT_Q.to_string()));
    let a = get(&app, &format!("/v1/app/sources?{w2}&unclaimed=yes")).await;
    assert_eq!(a["projects"][1]["version"], json!(q_version.load(std::sync::atomic::Ordering::SeqCst)), "{a}");

    // The map, of a tenant of its own: e claims nginx, and its next version postgres too, made
    // while the map is.
    let map_tenant = format!("{tenant}-map");
    let (h, _, v) = two_hosts(&store, &map_tenant).await;
    let app = self::app(&store, &map_tenant);
    let e_version = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let e2 = project("e", json!([]), json!([{ "id": "web", "workload": unit(h.producer, "nginx.service") }, { "id": "db", "workload": unit(h.producer, "postgres.service") }]));
    store.edit_at(1, edits(&app, &e_version, "e", e2));
    let a = get(&app, &format!("/v1/graph?unclaimed=yes&at={v}")).await;
    assert_eq!(store.left(), 0);
    let e = a["projects"].as_array().unwrap().iter().find(|p| p["name"] == "e").unwrap_or_else(|| panic!("{a}")).clone();
    assert_eq!(e["version"], 2, "{a}");
    assert!(!workload_names(&a).contains("postgres.service"), "e's version 2 claims postgres: {a}");
}

/// Once what no project claims has read p's version, q is removed, before q is read: the moment
/// moved, so the answer is made again, of p alone, for the sources; and r, for the map. A
/// removed project's versions are still read, so its read is no refusal.
async fn removed_while_read<S: Store + Registry>(inner: S, tenant: &str) {
    let store = Arc::new(moving::Moving::new(inner, &["p"]));
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let remove = |store: &Arc<moving::Moving<S>>, name: &'static str| -> moving::Edit {
        let (store, tenant) = (store.clone(), tenant.to_string());
        Arc::new(move || {
            let (store, tenant) = (store.clone(), tenant.clone());
            Box::pin(async move {
                let change = infr_server::store::Change { author: "test".into(), note: String::new(), at_ns: 1 };
                let removed = infr_server::store::Documents::doc_remove(&*store, &tenant, &infr_server::store::DocKey::project(name), 1, &change).await.unwrap();
                assert!(matches!(removed, infr_server::store::Put::Stored(_)), "{removed:?}");
            })
        })
    };
    store.edit_at(1, remove(&store, "q"));
    let a = get(&app, &format!("/v1/app/sources?{}&unclaimed=yes", window(&seed))).await;
    assert_eq!((store.left(), a["projects"].clone()), (0, json!([{ "name": "p", "version": 1 }])), "made again without q: {a}");
    common::make_project(&app, &project("r", json!([]), json!([]))).await;
    store.edit_at(1, remove(&store, "r"));
    let a = get(&app, "/v1/graph?unclaimed=yes").await;
    assert_eq!((store.left(), a["projects"].clone()), (0, json!([{ "name": "p", "version": 1 }])), "{a}");
}

#[tokio::test]
async fn a_project_removed_while_it_is_read_makes_the_answer_again() {
    removed_while_read(MemoryStore::default(), &tenant("t-else-removed")).await;
}

#[tokio::test]
async fn sql_a_project_removed_while_it_is_read_makes_the_answer_again() {
    let Some(store) = common::sql_store().await else { return };
    removed_while_read(store, &tenant("t-else-removed")).await;
}

#[tokio::test]
async fn what_no_project_claims_is_made_from_one_moment_of_the_registry() {
    one_moment(MemoryStore::default(), &tenant("t-else-moment")).await;
}

#[tokio::test]
async fn sql_what_no_project_claims_is_made_from_one_moment_of_the_registry() {
    let Some(store) = common::sql_store().await else { return };
    one_moment(store, &tenant("t-else-moment")).await;
}

/// The questions of one refresh, at one window and K, read the sources once: the first makes
/// what no project claims (every source, and each project's placement), and the next read only
/// the registry's two lists. A project's change makes it again. What one question costs is said.
async fn kept_for_a_refresh<S: Store + Registry>(inner: S, tenant: &str) {
    let store = Arc::new(moving::Moving::new(inner, &[]));
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let k = get(&app, "/v1/now").await["k"].as_u64().unwrap();
    let w = format!("{}&k={k}&unclaimed=yes", window(&seed));
    store.reads();
    let began = std::time::Instant::now();
    get(&app, &format!("/v1/app/sources?{w}")).await;
    let first = (store.reads(), began.elapsed());
    assert_eq!(first.0, (3, 6), "every source, p's placement and q's; both lists before and after placement, and after tying");
    let began = std::time::Instant::now();
    get(&app, &format!("/v1/app/logs/stats?by=service&{w}")).await;
    get(&app, &format!("/v1/app/logs?{w}")).await;
    get(&app, &format!("/v1/app/logs/values?field=service&{w}")).await;
    let next = (store.reads(), began.elapsed());
    assert_eq!(next.0, (0, 6), "three questions, each the two lists alone");
    eprintln!("what no project claims, on the seed: the first question {:?} ({} reads of sources, {} of the lists); three more {:?}", first.1, first.0.0, first.0.1, next.1);
    put_version(&app, "q", 1, &q_takes_loose("Q 2")).await;
    get(&app, &format!("/v1/app/sources?{w}")).await;
    assert_eq!(store.reads(), (2, 6), "made and tied again for q's version 2: every source and q's placement, p's kept");
}

#[tokio::test]
async fn what_no_project_claims_is_kept_for_a_refresh() {
    kept_for_a_refresh(MemoryStore::default(), &tenant("t-else-kept")).await;
}

#[tokio::test]
async fn sql_what_no_project_claims_is_kept_for_a_refresh() {
    let Some(store) = common::sql_store().await else { return };
    kept_for_a_refresh(store, &tenant("t-else-kept")).await;
}
