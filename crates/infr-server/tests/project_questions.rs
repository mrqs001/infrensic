//! Questions asked of a project: each app question reads only the project's sources, or one
//! part's, placed in the store's own read within counted bounds, and says the version of the
//! project it used. A workload question ties even in a project of sources; a host-scoped sender
//! reaches its cluster's workloads on its host; a page of logs keeps the version and K it began
//! at; and a following page has a clock without agents.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ProjectsSeed, ask, pod_host, pod_lines, projects_seed, send, two_clusters, wall};
use infr_model::v2::{CapState, Id128};
use infr_resolve::testkit::{Host, S, T0};
use infr_server::otlp::Signal;
use infr_server::schema::{Page, Schemas, request_of};
use infr_server::store::{Registry, SourcesRead, Store, Stream};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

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

fn window(seed: &ProjectsSeed) -> String {
    format!("from={}&to={}", seed.from, seed.to)
}

/// Each source's ID, by its service and its sender's name, from an unscoped list.
async fn source_ids(app: &Router, seed: &ProjectsSeed) -> BTreeMap<(String, String), String> {
    let a = get(app, &format!("/v1/app/sources?{}", window(seed))).await;
    a["sources"].as_array().unwrap().iter().map(|s| ((s["source"]["service"].as_str().unwrap().to_string(), s["source"]["sender"].as_str().unwrap().to_string()), s["source"]["source_id"].as_str().unwrap().to_string())).collect()
}

/// Log counts by service.
async fn counts(app: &Router, seed: &ProjectsSeed, rest: &str) -> BTreeMap<String, u64> {
    let a = get(app, &format!("/v1/app/logs/stats?by=service&{}{rest}", window(seed))).await;
    a["groups"].as_array().unwrap().iter().map(|g| (g["by"]["service"].as_str().unwrap().to_string(), g["values"]["count"].as_u64().unwrap())).collect()
}

fn counted(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

/// The last step's value of each series, by its labels' values.
fn last_values(a: &Value) -> BTreeMap<String, f64> {
    a["series"].as_array().unwrap().iter().map(|s| (s["labels"].as_object().unwrap().values().filter_map(Value::as_str).collect::<Vec<_>>().join(","), s["values"].as_array().unwrap().iter().rev().find_map(Value::as_f64).unwrap_or(f64::NAN))).collect()
}

/// A series question of one step at the window's end, over the whole window.
fn at_end(seed: &ProjectsSeed, rest: &str) -> String {
    format!("/v1/app/series?from={}&to={}&step_s=60&window_s=300&{rest}", seed.to, seed.to)
}

fn near(got: f64, want: f64, by: f64) -> bool {
    (got - want).abs() <= by
}

// ---- A project reads its own rows and no others. ----

async fn own_rows<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let id = source_ids(&app, &seed).await;
    let of = |service: &str, sender: &str| id.get(&(service.to_string(), sender.to_string())).unwrap_or_else(|| panic!("{service} of {sender} in {id:?}")).clone();

    assert_eq!(counts(&app, &seed, "&project=p").await, counted(&[("web", 7), ("store", 5), ("jobs", 3), ("postgres", 2)]), "the unrelated web is left out");
    assert_eq!(counts(&app, &seed, "&project=q").await, counted(&[("other", 3), ("postgres", 2)]));
    assert_eq!(counts(&app, &seed, "").await.get("web"), Some(&13), "without a project, both webs");
    assert_eq!(counts(&app, &seed, "&project=p&part=web").await, counted(&[("web", 7)]));
    assert_eq!(counts(&app, &seed, "&project=p&part=all").await, counted(&[("store", 5)]), "web is the first part's");

    let by_part = last_values(&get(&app, &at_end(&seed, "name=requests_total&fn=increase&by=part&project=p")).await);
    assert!(near(by_part["web"], 7.0, 1e-9) && near(by_part["all"], 5.0, 1e-9), "{by_part:?}");
    let whole = last_values(&get(&app, &at_end(&seed, "name=requests_total&fn=increase&project=p")).await);
    assert!(near(whole[""], by_part["web"] + by_part["all"], 1e-9) && near(whole[""], 12.0, 1e-9), "the parts add up to the project's: {whole:?}");

    let p95 = |rest: &str| at_end(&seed, &format!("name=duration_seconds&fn=quantile&q=0.95&project=p{rest}"));
    let by_part = last_values(&get(&app, &p95("&by=part")).await);
    assert!(near(by_part["web"], 0.5, 1e-9) && near(by_part["all"], 2.0, 1e-9), "{by_part:?}");
    for part in ["web", "all"] {
        let alone = last_values(&get(&app, &p95(&format!("&part={part}"))).await);
        assert!(near(alone[""], by_part[part], 1e-9), "{part} asked alone: {alone:?}, by part {by_part:?}");
    }
    let whole = last_values(&get(&app, &p95("")).await);
    assert!(near(whole[""], 1.947368, 1e-6), "{whole:?}");

    let a = get(&app, &format!("/v1/app/sources?{}&project=p", window(&seed))).await;
    assert_eq!(a["project"]["version"], 1, "{a}");
    let parts: BTreeMap<String, Value> = a["sources"].as_array().unwrap().iter().map(|s| (s["source"]["source_id"].as_str().unwrap().to_string(), s["part"].clone())).collect();
    let want: BTreeMap<String, Value> = [(of("web", "p-web"), json!("web")), (of("store", "p-web"), json!("all")), (of("jobs", "p-web"), Value::Null), (of("postgres", "loose"), json!("pg"))].into_iter().collect();
    assert_eq!(parts, want, "{a}");
    assert!(a["sources"].as_array().unwrap().iter().all(|s| s["in_project"] == true), "{a}");

    let a = get(&app, &format!("/v1/app/sources?{}&project=p&all=yes", window(&seed))).await;
    let all = a["sources"].as_array().unwrap();
    assert_eq!(all.len(), 7, "{a}");
    let unrelated = all.iter().find(|s| s["source"]["source_id"] == of("web", "loose")).unwrap();
    assert_eq!(unrelated["in_project"], false, "{a}");
    assert!(unrelated["why"].as_str().unwrap().starts_with("sent by loose, not one of the project's tokens"), "{unrelated}");
    assert_eq!(all.iter().filter(|s| s["in_project"] == true).count(), 4, "{a}");

    let a = get(&app, &format!("/v1/app/metrics?{}&project=p", window(&seed))).await;
    let names: BTreeMap<&str, u64> = a["metrics"].as_array().unwrap().iter().map(|m| (m["name"].as_str().unwrap(), m["streams"].as_u64().unwrap())).collect();
    assert_eq!(names.get("requests_total"), Some(&2), "{a}");
    assert!(names.contains_key("duration_seconds") && !names.contains_key("outsider_total"), "{a}");

    let a = get(&app, &format!("/v1/app/metrics/values?metric=outsider_total&label=zone&{}&project=p", window(&seed))).await;
    assert_eq!(a["values"], json!([]), "an outsider's label is not the project's: {a}");
    let a = get(&app, &format!("/v1/app/metrics/values?metric=requests_total&label=route&{}&project=p", window(&seed))).await;
    assert_eq!((a["values"].clone(), a["truncated"].clone()), (json!([{ "value": "/a", "streams": 1 }, { "value": "/b", "streams": 1 }]), json!(false)), "{a}");
    let a = get(&app, &format!("/v1/app/metrics/values?metric=requests_total&label=route&limit=1&{}&project=p", window(&seed))).await;
    assert_eq!((a["values"].as_array().unwrap().len(), a["truncated"].clone()), (1, json!(true)), "{a}");

    let a = get(&app, &format!("/v1/app/traces?{}&project=p", window(&seed))).await;
    let traces: BTreeSet<&str> = a["traces"].as_array().unwrap().iter().map(|t| t["trace_id"].as_str().unwrap()).collect();
    assert_eq!(traces, [seed.web_trace.as_str(), seed.store_trace.as_str()].into_iter().collect(), "{a}");
    refused(&app, &format!("/v1/app/traces/{}?project=p", seed.loose_trace), StatusCode::NOT_FOUND).await;
    get(&app, &format!("/v1/app/traces/{}", seed.loose_trace)).await;
}

#[tokio::test]
async fn a_project_reads_its_own_rows_and_no_others() {
    own_rows(Arc::new(MemoryStore::default()), &tenant("t-own")).await;
}

#[tokio::test]
async fn sql_a_project_reads_its_own_rows_and_no_others() {
    let Some(store) = common::sql_store().await else { return };
    own_rows(Arc::new(store), &tenant("t-own")).await;
}

// ---- Each kind, asked of a project through its binding. ----

async fn every_kind<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let schemas = Schemas::embedded();
    let version = "infrensic.dashboard/1";
    // H1 runs backend at both versions. Only p's second version holds it as a workload part.
    let backend = json!({ "authority": format!("host:{}", seed.host), "kind": "K8s", "namespace": "shop", "name": "backend" });
    let mut project: Value = serde_json::from_str(common::PROJECT_P).unwrap();
    project["parts"].as_array_mut().unwrap().push(json!({ "id": "backend", "workload": backend }));
    put_version(&app, "p", 1, &project.to_string()).await;
    let page = Page { from: seed.from, to: seed.to, v: seed.from + 120 * S, k: u64::MAX, step_s: Some(60.0), over_time: false, project: Some("p".into()), project_version: Some(2) };
    let mut answers = BTreeMap::new();
    for kind in ["app-series", "app-logs", "log-stats", "log-values", "label-values", "traces", "trace", "workload-metrics", "host-metrics", "map", "sources"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../schema/dashboard/1/queries/{kind}.schema.json"));
        let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut query = file["examples"][0].clone();
        // The seed's names and IDs for the example's.
        match kind {
            "app-series" => query["name"] = json!("requests_total"),
            "label-values" => query["metric"] = json!("requests_total"),
            "trace" => query["trace_id"] = json!(seed.web_trace),
            "host-metrics" => query["host"] = json!(seed.host.to_string()),
            "workload-metrics" => {
                query["workload"] = backend.clone();
                let before = Page { project_version: Some(1), ..page.clone() };
                let uri = request_of(schemas.binding(version, kind).unwrap(), &query, &before).unwrap();
                assert_eq!(refused(&app, &uri, StatusCode::NOT_FOUND).await, "backend is not a part of project p at version 1: open it in Everything");
            }
            _ => {}
        }
        let uri = request_of(schemas.binding(version, kind).unwrap(), &query, &page).unwrap();
        let a = get(&app, &uri).await;
        // A host's charts are of the host, and its binding sends no project.
        if kind != "host-metrics" {
            assert_eq!(a["project"]["version"], 2, "{kind}: {uri}: {a}");
        }
        answers.insert(kind, a);
    }
    let rates: Vec<f64> = answers["app-series"]["series"][0]["values"].as_array().unwrap().iter().filter_map(Value::as_f64).collect();
    assert!(!rates.is_empty() && rates.iter().all(|r| near(*r, 0.05, 1e-9)), "/a rises by 1 every 20 s: {}", answers["app-series"]);
    assert_eq!(answers["app-logs"]["lines"].as_array().unwrap().len(), 7, "the project's /a lines, and not the outsider's: {}", answers["app-logs"]);
    let groups: BTreeMap<String, u64> = answers["log-stats"]["groups"].as_array().unwrap().iter().map(|g| (g["by"]["attr.route"].as_str().unwrap_or_default().to_string(), g["values"]["count"].as_u64().unwrap())).collect();
    assert_eq!((groups.get("/a"), groups.get("/b")), (Some(&7), Some(&5)), "{groups:?}");
    assert!(answers["log-values"]["values"].as_array().unwrap().contains(&json!({ "value": "/a", "count": 7 })), "{}", answers["log-values"]);
    assert_eq!(answers["label-values"]["values"], json!([{ "value": "/a", "streams": 1 }, { "value": "/b", "streams": 1 }]), "{}", answers["label-values"]);
    let wide = get(&app, &format!("/v1/app/metrics/values?project=p&metric=requests_total&label=route&from={}&to={}", seed.from + 150 * S, seed.to + 3600 * S)).await;
    assert_eq!(wide["values"], json!([{ "value": "/a", "streams": 1 }]), "the last /b point is before the wide window");
    assert_eq!(answers["traces"]["traces"].as_array().unwrap().len(), 2, "{}", answers["traces"]);
    assert_eq!(answers["trace"]["spans"].as_array().unwrap().len(), 2, "{}", answers["trace"]);
    assert_eq!(answers["workload-metrics"]["workload"], backend);
    assert_eq!(answers["workload-metrics"]["hosts"][0]["producer"], seed.host.to_string());
    assert!(answers["map"]["graph"].is_object(), "{}", answers["map"]);
    assert_eq!(answers["sources"]["sources"].as_array().unwrap().len(), 4, "{}", answers["sources"]);
}

#[tokio::test]
async fn every_kind_asks_for_a_project_through_its_binding() {
    every_kind(Arc::new(MemoryStore::default()), &tenant("t-kinds")).await;
}

#[tokio::test]
async fn sql_every_kind_asks_for_a_project_through_its_binding() {
    let Some(store) = common::sql_store().await else { return };
    every_kind(Arc::new(store), &tenant("t-kinds")).await;
}

// ---- Ties: a workload question in a project of sources, hosts in a cluster, two clusters. ----

async fn workload_ties<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let host = common::host_one(&*store, tenant).await.producer;
    let first = app(&store, tenant);
    common::make_project(&first, r#"{ "schema": "infrensic.project/1", "name": "s", "title": "S", "parts": [{ "id": "api", "source": { "service.name": "api" } }], "landing": "overview" }"#).await;
    let own = common::sender_of(&*store, tenant, "s-api", 0x9101, &format!("host:{host}"), Some("s")).await;
    let outsider = common::sender_of(&*store, tenant, "o", 0x9102, &format!("host:{host}"), None).await;
    send(&*store, &own, Signal::Logs, pod_lines("backend-1", "api", 4)).await;
    send(&*store, &own, Signal::Logs, common::lines_request(&[("service.name", "cron")], &[(wall(50), vec![]), (wall(60), vec![])])).await;
    send(&*store, &outsider, Signal::Logs, pod_lines("backend-1", "api", 3)).await;
    let w = format!("from={}&to={}&project=s", wall(0), wall(300));
    let ordinary = format!("/v1/app/logs?{w}");
    let pods = format!("/v1/app/logs?{w}&workload=host:{host},K8s,shop,backend");

    let a = get(&first, &ordinary).await;
    assert_eq!(a["lines"].as_array().unwrap().len(), 6, "api and cron of s-api: {a}");
    let b = get(&first, &pods).await;
    let lines = b["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 4, "the pod's lines of the project alone, not the outsider's: {b}");
    assert!(lines.iter().all(|l| l["service"] == "api"), "{b}");
    let ties = b["ties"].as_array().unwrap();
    assert_eq!(ties.len(), 2, "the project's two sources: {b}");
    assert!(ties.iter().any(|t| t["used"] == true && t["tie"]["Tied"]["workload"]["name"] == "backend"), "{b}");
    assert!(ties.iter().any(|t| t["used"] == false && t["tie"]["Untied"].is_object()), "{b}");

    // The other way round, on a server that has kept nothing yet. Where retention begins is by
    // the server's clock, and is left out.
    let second = app(&store, tenant);
    let b2 = get(&second, &pods).await;
    let a2 = get(&second, &ordinary).await;
    let unclocked = |mut v: Value| {
        v.as_object_mut().unwrap().remove("available_from");
        v
    };
    assert_eq!((unclocked(a2), unclocked(b2)), (unclocked(a), unclocked(b)), "the same answers whichever is asked first");
}

#[tokio::test]
async fn a_workload_question_ties_even_in_a_project_of_sources() {
    workload_ties(Arc::new(MemoryStore::default()), &tenant("t-wties")).await;
}

#[tokio::test]
async fn sql_a_workload_question_ties_even_in_a_project_of_sources() {
    let Some(store) = common::sql_store().await else { return };
    workload_ties(Arc::new(store), &tenant("t-wties")).await;
}

/// A part of workloads whose sources cannot be tied over the window, because the window reaches
/// before host H1's agent records begin: its series answer says so, naming the host and the
/// stretch of the window its map is missing, never an empty chart with nothing said. Over a
/// window the map covers, the same part answers its series and says nothing more.
async fn untied_part<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let h1 = common::host_one(&*store, tenant).await.producer;
    let app = app(&store, tenant);
    let project = json!({ "schema": "infrensic.project/1", "name": "u", "title": "U", "clusters": [{ "name": "a", "producers": [h1.to_string()] }], "parts": [
        { "id": "backend", "workload": { "authority": "cluster:a", "kind": "K8s", "namespace": "shop", "name": "backend" } }, { "id": "empty", "workload": { "authority": "cluster:a", "kind": "K8s", "namespace": "shop", "name": "empty" } } ], "landing": "overview" });
    common::make_project(&app, &project.to_string()).await;
    let sender = common::sender_of(&*store, tenant, "h1", 0x9301, &format!("host:{h1}"), None).await;
    let pod = [("service.name", "api"), ("k8s.namespace.name", "shop"), ("k8s.pod.name", "backend-1")];
    let inside: Vec<(u64, f64)> = (0..=19).map(|i| (wall(5 + i * 10), i as f64)).collect();
    send(&*store, &sender, Signal::Metrics, common::gauge_request(&pod, "depth", &inside)).await;
    let series = |from: u64| format!("/v1/app/series?name=depth&fn=last&from={from}&to={}&step_s=60&project=u&part=backend", wall(180));
    let a = get(&app, &series(wall(120))).await;
    assert_eq!((a["series"].as_array().unwrap().len(), a["refused"].as_array().unwrap().len()), (1, 0), "within the map: {a}");
    // The same pod, half an hour before H1's records begin.
    let before: Vec<(u64, f64)> = (1..=30).map(|i| (wall(0) - i * 60 * S, 0.0)).collect();
    send(&*store, &sender, Signal::Metrics, common::gauge_request(&pod, "depth", &before)).await;
    let from = wall(0) - 20 * 60 * S;
    let a = get(&app, &series(from)).await;
    assert!(a["series"].as_array().unwrap().is_empty(), "{a}");
    let refused = a["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{a}");
    assert_eq!(refused[0]["labels"], json!({ "part": "backend" }), "{a}");
    let why = refused[0]["why"].as_str().unwrap();
    assert!(why.starts_with(&format!("no source of part backend could be tied to its workload shop/backend: the map of host {h1} is missing from ")), "{why}");
    assert!(why.ends_with("which no agent run of that host covers, so what was sent then cannot be placed in the part"), "{why}");
    // Its lines, asked as a table, a list and the values of a field: the same words.
    send(&*store, &sender, Signal::Logs, common::lines_request(&pod, &[(wall(0) - 10 * 60 * S, vec![]), (wall(30), vec![])])).await;
    let w = format!("from={from}&to={}&project=u&part=backend", wall(180));
    for uri in [format!("/v1/app/logs/stats?{w}&agg=count"), format!("/v1/app/logs?{w}"), format!("/v1/app/logs/values?{w}&field=service")] {
        let a = get(&app, &uri).await;
        assert_eq!(a["refused"][0]["labels"], json!({ "part": "backend" }), "{uri}: {a}");
        assert!(a["refused"][0]["why"].as_str().unwrap().starts_with("no source of part backend could be tied to its workload shop/backend: the map of host"), "{uri}: {a}");
    }
    // Within the map, nothing more is said.
    let a = get(&app, &format!("/v1/app/logs/stats?from={}&to={}&project=u&part=backend&agg=count", wall(10), wall(180))).await;
    assert!(a.get("refused").is_none(), "{a}");
    let foreign = common::sender_of(&*store, tenant, "elsewhere", 0x9302, &format!("host:{h1}"), Some("other")).await;
    let private = [("k8s.namespace.name", "elsewhere"), ("k8s.pod.name", "private-pod")];
    send(&*store, &foreign, Signal::Logs, common::lines_request(&private, &[(wall(30), vec![])])).await;
    let uri = format!("/v1/app/logs/stats?from={}&to={}&project=u&part=empty&agg=count", wall(10), wall(180));
    let a = get(&app, &uri).await;
    assert!(!a.to_string().contains("private-pod") && !a.to_string().contains("of the project's sources"), "{a}");
    let own = common::sender_of(&*store, tenant, "own", 0x9303, &format!("host:{h1}"), Some("u")).await;
    send(&*store, &own, Signal::Logs, common::lines_request(&[("k8s.namespace.name", "shop"), ("k8s.pod.name", "own-pod")], &[(wall(30), vec![])])).await;
    let a = get(&app, &uri).await;
    assert!(a.to_string().contains("own-pod") && !a.to_string().contains("private-pod"), "{a}");
}

#[tokio::test]
async fn a_part_whose_sources_cannot_be_tied_says_where_the_map_is_missing() {
    untied_part(Arc::new(MemoryStore::default()), &tenant("t-untied")).await;
}

#[tokio::test]
async fn sql_a_part_whose_sources_cannot_be_tied_says_where_the_map_is_missing() {
    let Some(store) = common::sql_store().await else { return };
    untied_part(Arc::new(store), &tenant("t-untied")).await;
}

async fn host_in_cluster<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let h1 = common::host_one(&*store, tenant).await.producer;
    let h2 = pod_host(&*store, tenant, 2, "worker-1", "worker", 'c').await;
    let app = app(&store, tenant);
    let project = json!({ "schema": "infrensic.project/1", "name": "h", "title": "H", "clusters": [{ "name": "a", "producers": [h1.to_string(), h2.to_string()] }], "parts": [
        { "id": "backend", "workload": { "authority": "cluster:a", "kind": "K8s", "namespace": "shop", "name": "backend" } },
        { "id": "worker", "workload": { "authority": "cluster:a", "kind": "K8s", "namespace": "shop", "name": "worker" } } ], "landing": "overview" });
    common::make_project(&app, &project.to_string()).await;
    let sender = common::sender_of(&*store, tenant, "h1", 0x9201, &format!("host:{h1}"), None).await;
    send(&*store, &sender, Signal::Logs, pod_lines("backend-1", "api", 3)).await;
    send(&*store, &sender, Signal::Logs, pod_lines("worker-1", "wk", 2)).await;
    let a = get(&app, &format!("/v1/app/sources?from={}&to={}&project=h&all=yes", wall(0), wall(300))).await;
    let of = |service: &str| a["sources"].as_array().unwrap().iter().find(|s| s["source"]["service"] == service).unwrap_or_else(|| panic!("{service}: {a}")).clone();
    let api = of("api");
    assert_eq!((api["part"].clone(), api["in_project"].clone()), (json!("backend"), json!(true)), "host H1's sender reaches cluster a's backend, which has a member on H1: {api}");
    assert_eq!(api["tie"]["Tied"]["workload"]["authority"], "cluster:a", "{api}");
    let wk = of("wk");
    assert_eq!(wk["in_project"], false, "worker runs only on H2: {wk}");
    assert!(wk["tie"]["Untied"].is_object(), "{wk}");
    let a = get(&app, &format!("/v1/app/logs?from={}&to={}&project=h&part=backend", wall(0), wall(300))).await;
    assert_eq!(a["lines"].as_array().unwrap().len(), 3, "{a}");
}

#[tokio::test]
async fn a_host_scoped_sender_in_a_cluster() {
    host_in_cluster(Arc::new(MemoryStore::default()), &tenant("t-hosts")).await;
}

#[tokio::test]
async fn sql_a_host_scoped_sender_in_a_cluster() {
    let Some(store) = common::sql_store().await else { return };
    host_in_cluster(Arc::new(store), &tenant("t-hosts")).await;
}

async fn same_names<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    two_clusters(&store, tenant).await;
    let app = app(&store, tenant);
    let w = format!("from={}&to={}", wall(0), wall(300));
    for project in ["c", "d"] {
        let a = get(&app, &format!("/v1/app/logs?{w}&project={project}")).await;
        assert_eq!(a["lines"].as_array().unwrap().len(), 3, "{project} reads cluster a's sender only: {a}");
        let a = get(&app, &format!("/v1/app/sources?{w}&project={project}")).await;
        let sources = a["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 1, "{a}");
        assert_eq!((sources[0]["source"]["sender"].clone(), sources[0]["part"].clone()), (json!("ca"), json!("backend")), "{a}");
    }
}

#[tokio::test]
async fn two_clusters_with_the_same_names() {
    same_names(Arc::new(MemoryStore::default()), &tenant("t-names")).await;
}

#[tokio::test]
async fn sql_two_clusters_with_the_same_names() {
    let Some(store) = common::sql_store().await else { return };
    same_names(Arc::new(store), &tenant("t-names")).await;
}

/// Projects p and r name cluster prod with host 1, and q names a cluster prod of host 2: two
/// clusters with one name. Each host runs backend-1 of shop, and each project's token scoped
/// cluster:prod sends lines naming the pod without its UID.
async fn one_name_two_clusters<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let h1 = common::host_one(&*store, tenant).await.producer;
    let h2 = pod_host(&*store, tenant, 2, "backend-1", "backend", 'd').await;
    let app = app(&store, tenant);
    for (name, host) in [("p", h1), ("q", h2), ("r", h1)] {
        let project = json!({ "schema": "infrensic.project/1", "name": name, "title": name, "clusters": [{ "name": "prod", "producers": [host.to_string()] }], "parts": [
            { "id": "backend", "workload": { "authority": "cluster:prod", "kind": "K8s", "namespace": "shop", "name": "backend" } } ], "landing": "overview" });
        common::make_project(&app, &project.to_string()).await;
    }
    let p = common::sender_of(&*store, tenant, "p-prod", 0x9401, "cluster:prod", Some("p")).await;
    let q = common::sender_of(&*store, tenant, "q-prod", 0x9402, "cluster:prod", Some("q")).await;
    send(&*store, &p, Signal::Logs, pod_lines("backend-1", "api", 3)).await;
    send(&*store, &q, Signal::Logs, pod_lines("backend-1", "api", 4)).await;
    let w = format!("from={}&to={}", wall(0), wall(300));
    let senders = |a: &Value| a["sources"].as_array().unwrap().iter().map(|s| (s["source"]["sender"].as_str().unwrap().to_string(), s["part"].clone())).collect::<Vec<_>>();
    for (project, lines, sender) in [("p", 3, "p-prod"), ("q", 4, "q-prod"), ("r", 3, "p-prod")] {
        let a = get(&app, &format!("/v1/app/logs?{w}&project={project}&part=backend")).await;
        assert_eq!(a["lines"].as_array().unwrap().len(), lines, "{project}'s backend is its own cluster prod's: {a}");
        let a = get(&app, &format!("/v1/app/sources?{w}&project={project}")).await;
        assert_eq!(senders(&a), [(sender.to_string(), json!("backend"))], "{project}: {a}");
    }
    // q's view of p's sender: outside, and tied to none of q's workloads.
    let a = get(&app, &format!("/v1/app/sources?{w}&project=q&all=yes")).await;
    let of_p = a["sources"].as_array().unwrap().iter().find(|s| s["source"]["sender"] == "p-prod").unwrap_or_else(|| panic!("{a}")).clone();
    assert_eq!(of_p["in_project"], false, "{of_p}");
    // Asked with cluster prod of host 2, p's sender is not of that cluster either.
    let a = get(&app, &format!("/v1/app/logs?{w}&cluster=prod&producers={h2}&workload=cluster:prod,K8s,shop,backend")).await;
    assert_eq!(a["lines"].as_array().unwrap().len(), 4, "cluster prod of host 2 is q's: {a}");
}

#[tokio::test]
async fn one_name_given_to_two_clusters() {
    one_name_two_clusters(Arc::new(MemoryStore::default()), &tenant("t-prod")).await;
}

#[tokio::test]
async fn sql_one_name_given_to_two_clusters() {
    let Some(store) = common::sql_store().await else { return };
    one_name_two_clusters(Arc::new(store), &tenant("t-prod")).await;
}

// ---- A source is its sender and its ID. ----

/// One request of a sender, stored as the listener stored it before a sender was part of its
/// sources and streams: two senders of one resource send one source ID, and one stream ID.
async fn send_legacy<S: Store>(store: &S, sender: &infr_server::store::Sender, signal: Signal, body: Vec<u8>) {
    let decoded = infr_server::otlp::decode(signal, &body).unwrap();
    let stream = Stream::of_signal(signal);
    let tenant = &sender.tenant;
    store.settle(tenant).await.unwrap();
    let receipt = store.app_receipt(tenant, sender.id, stream, &infr_server::otlp::digest(signal, &body), 0, "", infr_server::otlp_http::now_ns(), 1, None).await.unwrap();
    let intent = infr_server::store::Intent { query_id: infr_server::store::query_id(), stream, producer: sender.id, epoch: sender.id, first_seq: receipt.seq, last_seq: receipt.seq, rows: decoded.rows.len() as u64 };
    let k = store.reserve_app(tenant, &intent, &Default::default()).await.unwrap();
    store.insert_app(tenant, &intent.query_id, sender, receipt.seq, k, infr_server::otlp_http::now_ns(), &decoded.rows).await.unwrap();
    store.acknowledge(tenant, stream, sender.id, sender.id, &[(receipt.seq, receipt.seq)], k, Some(&intent.query_id)).await.unwrap();
}

/// Projects a and b each have a part api of `service.name=api`, from their own tokens, scoped to
/// hosts 1 and 2. Both tokens sent the same resource before a sender was part of a source, so
/// their rows carry one source ID, and their counters of one route one stream ID. Every question
/// of a reads a's rows alone, and of b, b's: a's counter rises by 10 and b's by 100 at other
/// times, a sends 3 lines on /a and b 5 on /b, b sends a span into a's trace, a counter of
/// route /b and a metric of its own.
async fn shared_legacy_source<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let h1 = common::host_one(&*store, tenant).await.producer;
    let h2 = pod_host(&*store, tenant, 2, "backend-1", "backend", 'd').await;
    let app = app(&store, tenant);
    for name in ["a", "b"] {
        let project = json!({ "schema": "infrensic.project/1", "name": name, "title": name, "parts": [{ "id": "api", "source": { "service.name": "api" } }], "landing": "overview" });
        common::make_project(&app, &project.to_string()).await;
    }
    let a = common::sender_of(&*store, tenant, "a-h1", 0x9e01, &format!("host:{h1}"), Some("a")).await;
    let b = common::sender_of(&*store, tenant, "b-h2", 0x9e02, &format!("host:{h2}"), Some("b")).await;
    let api = [("service.name", "api")];
    let counter = "http_server_requests_total";
    let labels = |route: &'static str| [("http.route", route), ("http.response.status_code", "200")];
    let rising = |first: u64, by: f64| (0..=8u64).map(|i| (wall(first + i * 20), i as f64 * by / 8.0)).collect::<Vec<_>>();
    send_legacy(&*store, &a, Signal::Metrics, common::counter_request(&api, counter, &labels("/a"), wall(30), &rising(40, 10.0))).await;
    send_legacy(&*store, &b, Signal::Metrics, common::counter_request(&api, counter, &labels("/a"), wall(30), &rising(45, 100.0))).await;
    send_legacy(&*store, &b, Signal::Metrics, common::counter_request(&api, counter, &labels("/b"), wall(30), &rising(45, 100.0))).await;
    send_legacy(&*store, &b, Signal::Metrics, common::gauge_request(&api, "b_only", &[(wall(50), 1.0)])).await;
    let lines = |first: u64, n: u64, route: &'static str| (0..n).map(|i| (wall(first + i * 10), vec![("route", route)])).collect::<Vec<_>>();
    send_legacy(&*store, &a, Signal::Logs, common::lines_request(&api, &lines(40, 3, "/a"))).await;
    send_legacy(&*store, &b, Signal::Logs, common::lines_request(&api, &lines(41, 5, "/b"))).await;
    let (ta, tb) = (format!("{:032x}", 0xe1), format!("{:032x}", 0xe2));
    send_legacy(&*store, &a, Signal::Traces, common::spans_request(&api, &ta, &[(1, None, wall(60), 30_000_000), (2, Some(1), wall(60) + 1_000_000, 10_000_000)])).await;
    send_legacy(&*store, &b, Signal::Traces, common::spans_request(&api, &ta, &[(3, Some(2), wall(60) + 2_000_000, 5_000_000)])).await;
    send_legacy(&*store, &b, Signal::Traces, common::spans_request(&api, &tb, &[(1, None, wall(70), 20_000_000)])).await;

    let w = format!("from={}&to={}", wall(0), wall(300));
    // One source ID, two sources: each project lists its own.
    let all = get(&app, &format!("/v1/app/sources?{w}")).await;
    let ids: BTreeSet<&str> = all["sources"].as_array().unwrap().iter().map(|s| s["source"]["source_id"].as_str().unwrap()).collect();
    assert_eq!((all["sources"].as_array().unwrap().len(), ids.len()), (2, 1), "two senders of one legacy source ID: {all}");
    for (project, sender, increase, lines, route, traces) in [("a", "a-h1", 10.0, 3, "/a", BTreeSet::from([(ta.as_str(), 2)])), ("b", "b-h2", 100.0, 5, "/b", BTreeSet::from([(ta.as_str(), 1), (tb.as_str(), 1)]))] {
        let at = |q: &str| format!("{q}&project={project}");
        let a = get(&app, &at(&format!("/v1/app/sources?{w}"))).await;
        let senders: Vec<&str> = a["sources"].as_array().unwrap().iter().map(|s| s["source"]["sender"].as_str().unwrap()).collect();
        assert_eq!(senders, [sender], "{project}: {a}");
        // a's one stream of /a, b's of /a and /b.
        let want = if project == "a" { increase } else { 2.0 * increase };
        let series = |rest: &str| at(&format!("/v1/app/series?name={counter}&fn=increase&from={}&to={}&step_s=300&window_s=300{rest}", wall(300), wall(300)));
        let whole = last_values(&get(&app, &series("")).await);
        assert!(whole.len() == 1 && near(whole[""], want, 1e-9), "{project}'s counters alone: {whole:?}");
        // Over a long read the ID selector must still distinguish both senders of /a.
        let wide = series("").replace("window_s=300", "window_s=3600");
        let values = last_values(&get(&app, &wide).await);
        assert!(near(values[""], want, 1e-9), "{project}'s own copy of the legacy ID: {values:?}");
        let parts = last_values(&get(&app, &series("&by=part")).await);
        assert!(parts.len() == 1 && near(parts["api"], want, 1e-9), "{project}'s streams are of its part api: {parts:?}");
        let l = get(&app, &at(&format!("/v1/app/logs?{w}"))).await;
        assert_eq!(l["lines"].as_array().unwrap().len(), lines, "{project}: {l}");
        let stats = get(&app, &at(&format!("/v1/app/logs/stats?{w}&by=attr.route"))).await;
        assert_eq!(stats["groups"].as_array().unwrap().iter().map(|g| (g["by"]["attr.route"].as_str().unwrap(), g["values"]["count"].as_u64().unwrap())).collect::<Vec<_>>(), [(route, lines as u64)], "{project}: {stats}");
        let wide = get(&app, &at(&format!("/v1/app/logs/stats?from={}&to={}&by=attr.route", wall(0) - 3600 * S, wall(300)))).await;
        assert_eq!(wide["groups"], stats["groups"], "the hourly source proof keeps the sender of the shared ID");
        let v = get(&app, &at(&format!("/v1/app/logs/values?{w}&field=attr.route"))).await;
        assert_eq!(v["values"], json!([{ "value": route, "count": lines }]), "{project}: {v}");
        let t = get(&app, &at(&format!("/v1/app/traces?{w}"))).await;
        let listed: BTreeSet<(&str, u64)> = t["traces"].as_array().unwrap().iter().map(|t| (t["trace_id"].as_str().unwrap(), t["spans"].as_u64().unwrap())).collect();
        assert_eq!(listed, traces, "{project}'s traces, of its own spans: {t}");
        let names = get(&app, &at(&format!("/v1/app/metrics?{w}"))).await;
        let names: BTreeMap<&str, u64> = names["metrics"].as_array().unwrap().iter().map(|m| (m["name"].as_str().unwrap(), m["streams"].as_u64().unwrap())).collect();
        let want: BTreeMap<&str, u64> = if project == "a" { [(counter, 1)].into() } else { [(counter, 2), ("b_only", 1)].into() };
        assert_eq!(names, want, "{project}'s metric names");
        let values = get(&app, &at(&format!("/v1/app/metrics/values?metric={counter}&label=http.route&{w}"))).await;
        let want = if project == "a" { json!([{ "value": "/a", "streams": 1 }]) } else { json!([{ "value": "/a", "streams": 1 }, { "value": "/b", "streams": 1 }]) };
        assert_eq!(values["values"], want, "{project}: {values}");
        let wide = get(&app, &at(&format!("/v1/app/metrics/values?metric={counter}&label=http.route&from={}&to={}", wall(0) - 3600 * S, wall(300)))).await;
        assert_eq!(wide["values"], want, "a wide label read still counts each selected sender's streams");
    }
    // a's trace, asked of a: its own two spans, not b's span in it.
    let detail = get(&app, &format!("/v1/app/traces/{ta}?project=a")).await;
    let spans: Vec<&str> = detail["spans"].as_array().unwrap().iter().map(|s| s["span_id"].as_str().unwrap()).collect();
    assert_eq!(spans.len(), 2, "a's spans of its trace alone: {detail}");
    let detail = get(&app, &format!("/v1/app/traces/{ta}?project=b")).await;
    assert_eq!(detail["spans"].as_array().unwrap().len(), 1, "b's span of a's trace alone: {detail}");
    // The generator's evidence reads the same rows.
    let e = get(&app, &format!("/v1/projects/a/generated?{w}")).await;
    let part = e["evidence"]["parts"].as_array().unwrap().iter().find(|p| p["id"] == "api").unwrap_or_else(|| panic!("{e}")).clone();
    assert_eq!(part["logs"]["lines"], 3, "a's lines alone: {part}");
    let increases: Vec<f64> = part["counters"].as_array().unwrap().iter().map(|c| c["increase"].as_f64().unwrap()).collect();
    assert!(increases.iter().all(|i| near(*i, 10.0, 1e-9)), "a's counter alone: {part}");
    assert_eq!(part["spans"]["traces"], 1, "{part}");
}

#[tokio::test]
async fn two_senders_of_one_legacy_source_id_are_two_sources() {
    shared_legacy_source(Arc::new(MemoryStore::default()), &tenant("t-legacy")).await;
}

#[tokio::test]
async fn sql_two_senders_of_one_legacy_source_id_are_two_sources() {
    let Some(store) = common::sql_store().await else { return };
    shared_legacy_source(Arc::new(store), &tenant("t-legacy")).await;
}

// ---- A placement is made from one moment of the registry. ----

mod moving {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use infr_model::v2::Id128;
    use infr_resolve::window::{Marks, Range};
    use infr_resolve::{Rules, Stored};
    use ::infr_server::store::*;

    /// Edits made between two reads.
    pub type Edit = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

    /// A store as it is, but for its reads of the heads of the projects watched: once such a head
    /// is read, and before its reader reads on, the edit is made, `edits` times in all.
    pub struct Moving<S> {
        pub inner: S,
        pub watched: Vec<String>,
        pub edit: std::sync::Mutex<Option<Edit>>,
        pub edits: AtomicUsize,
        /// An edit's own reads of a head make no edit.
        editing: std::sync::atomic::AtomicBool,
    }

    impl<S> Moving<S> {
        pub fn new(inner: S, watched: &[&str]) -> Moving<S> {
            Moving { inner, watched: watched.iter().map(|p| p.to_string()).collect(), edit: Default::default(), edits: AtomicUsize::new(0), editing: Default::default() }
        }

        /// The edit made at the next `times` reads of a watched head.
        pub fn edit_at(&self, times: usize, edit: Edit) {
            *self.edit.lock().unwrap() = Some(edit);
            self.edits.store(times, Ordering::SeqCst);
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
            let head = self.inner.doc_head(tenant, key).await;
            // The edits, let in once this head is read and before the reader reads on.
            let edit = if key.kind == DocKind::Project && self.watched.iter().any(|p| *p == key.project) && self.edits.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() { self.edit.lock().unwrap().clone() } else { None };
            if let Some(edit) = edit
                && !self.editing.swap(true, Ordering::SeqCst)
            {
                edit().await;
                self.editing.store(false, Ordering::SeqCst);
            }
            head
        }
        async fn doc_get(&self, tenant: &str, key: &DocKey, version: u64) -> Result<Option<KeptDoc>, StoreError> {
            self.inner.doc_get(tenant, key, version).await
        }
        async fn doc_versions(&self, tenant: &str, key: &DocKey, before: Option<u64>, limit: usize) -> Result<Vec<VersionMeta>, StoreError> {
            self.inner.doc_versions(tenant, key, before, limit).await
        }
        async fn doc_list(&self, tenant: &str, kind: DocKind, project: Option<&str>, after: Option<&str>, limit: usize) -> Result<Vec<(DocKey, VersionMeta, HeadInfo)>, StoreError> {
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
            self.inner.app_sources(tenant, from_ns, to_ns, k).await
        }
        async fn app_sources_for(&self, tenant: &str, q: &SourcesRead) -> Result<Result<SourcesFound, String>, StoreError> {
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

/// Edits of projects, each its name and text, put through the API at the versions counted in
/// `versions`, each version titled by its number: what `Moving` makes between two reads.
fn edits(app: &Router, versions: &Arc<std::sync::Mutex<BTreeMap<String, u64>>>, texts: Vec<(&'static str, String)>) -> moving::Edit {
    let (app, versions) = (app.clone(), versions.clone());
    Arc::new(move || {
        let (app, versions, texts) = (app.clone(), versions.clone(), texts.clone());
        Box::pin(async move {
            for (name, text) in texts {
                let version = *versions.lock().unwrap().get(name).unwrap();
                // Each version its own title: a document put again as it is is no new version.
                let mut doc: Value = serde_json::from_str(&text).unwrap();
                doc["title"] = json!(format!("{} {}", doc["title"].as_str().unwrap(), version + 1));
                put_version(&app, name, version, &doc.to_string()).await;
                *versions.lock().unwrap().get_mut(name).unwrap() += 1;
            }
        })
    })
}

/// Projects p and a name cluster prod with host 1, b with host 2; a's and b's tokens, scoped
/// cluster:prod, send 3 and 4 lines of backend-1. Once a placement of p has read one of a's or
/// b's documents, a moves to host 2 and then b onto host 1: before the edits p's backend has a's
/// 3 lines, after them b's 4, and at no moment both, or neither. The same for a question of
/// cluster prod of host 1 asked without a project, as the edits go back. A placement whose
/// rosters move every time it is made is refused in words, and answered once they stand.
async fn one_moment<S: Store + Registry>(inner: S, tenant: &str) {
    let store = Arc::new(moving::Moving::new(inner, &["a", "b"]));
    let h1 = common::host_one(&*store, tenant).await.producer;
    let h2 = pod_host(&*store, tenant, 2, "backend-1", "backend", 'd').await;
    let server = app(&store, tenant);
    for (name, host) in [("p", h1), ("a", h1), ("b", h2)] {
        common::make_project(&server, &prod_project(name, name, host)).await;
    }
    let versions = Arc::new(std::sync::Mutex::new(BTreeMap::from([("a".to_string(), 1u64), ("b".to_string(), 1)])));
    let a = common::sender_of(&*store, tenant, "a-prod", 0x9f01, "cluster:prod", Some("a")).await;
    let b = common::sender_of(&*store, tenant, "b-prod", 0x9f02, "cluster:prod", Some("b")).await;
    send(&*store, &a, Signal::Logs, pod_lines("backend-1", "api", 3)).await;
    send(&*store, &b, Signal::Logs, pod_lines("backend-1", "api", 4)).await;
    let w = format!("from={}&to={}", wall(0), wall(300));
    let count = |a: &Value| a["groups"].as_array().unwrap().first().map_or(0, |g| g["values"]["count"].as_u64().unwrap());
    let left = || store.edits.load(std::sync::atomic::Ordering::SeqCst);

    store.edit_at(1, edits(&server, &versions, vec![("a", prod_project("a", "a", h2)), ("b", prod_project("b", "b", h1))]));
    let got = get(&server, &format!("/v1/app/logs/stats?{w}&project=p&part=backend")).await;
    assert_eq!(left(), 0, "the edits were made while p's placement was made");
    assert!([3, 4].contains(&count(&got)), "a's lines before the edits or b's after them, not {}: {got}", count(&got));
    assert_eq!(count(&get(&app(&store, tenant), &format!("/v1/app/logs/stats?{w}&project=p&part=backend")).await), 4, "after the edits, b's");

    store.edit_at(1, edits(&server, &versions, vec![("a", prod_project("a", "a", h1)), ("b", prod_project("b", "b", h2))]));
    let got = get(&server, &format!("/v1/app/logs?{w}&cluster=prod&producers={h1}&workload=cluster:prod,K8s,shop,backend")).await;
    let lines = got["lines"].as_array().unwrap().len();
    assert_eq!(left(), 0, "the edits were made while the ties were made");
    assert!([3, 4].contains(&lines), "b's lines before the edits or a's after them, not {lines}: {got}");

    // Every time a placement is made, its rosters move.
    let w2 = format!("from={}&to={}", wall(1), wall(300));
    store.edit_at(usize::MAX, edits(&server, &versions, vec![("a", prod_project("a", "a again", h1))]));
    let why = refused(&server, &format!("/v1/app/logs/stats?{w2}&project=p&part=backend"), StatusCode::SERVICE_UNAVAILABLE).await;
    assert!(why.contains("changed while it was made"), "{why}");
    store.edit_at(0, edits(&server, &versions, vec![]));
    assert_eq!(count(&get(&server, &format!("/v1/app/logs/stats?{w2}&project=p&part=backend")).await), 3, "once they stand, a's");
}

#[tokio::test]
async fn a_placement_is_made_from_one_moment_of_the_registry() {
    one_moment(MemoryStore::default(), &tenant("t-moment")).await;
}

#[tokio::test]
async fn sql_a_placement_is_made_from_one_moment_of_the_registry() {
    let Some(store) = common::sql_store().await else { return };
    one_moment(store, &tenant("t-moment")).await;
}

// ---- A metric name's units. ----

/// The catalogue of metric names says every unit a name's streams report in the window, in order:
/// `latency` of api in seconds and of web in milliseconds is one name of two units; its `unit` is
/// one of them, as before.
async fn units_of<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let sender = common::sender_of(&*store, tenant, "u", 0x9f31, "", None).await;
    for (service, name, unit) in [("api", "latency", "s"), ("web", "latency", "ms"), ("web", "depth", "")] {
        let body = common::gauge_request(&[("service.name", service)], name, &[(wall(50), 1.0)]);
        let mut decoded = infr_server::otlp::decode(Signal::Metrics, &body).unwrap();
        if let infr_server::otlp::AppRows::Points(rows) = &mut decoded.rows {
            rows.iter_mut().for_each(|r| r.unit = unit.into());
        }
        infr_server::otlp_http::ingest(&*store, &sender, Signal::Metrics, &body, decoded, infr_server::otlp_http::now_ns()).await.unwrap();
    }
    let a = get(&app(&store, tenant), &format!("/v1/app/metrics?from={}&to={}", wall(0), wall(300))).await;
    let of = |name: &str| a["metrics"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap_or_else(|| panic!("{name}: {a}")).clone();
    let latency = of("latency");
    assert_eq!((latency["units"].clone(), latency["streams"].clone()), (json!(["ms", "s"]), json!(2)), "{a}");
    assert!(["ms", "s"].contains(&latency["unit"].as_str().unwrap()), "{a}");
    assert_eq!((of("depth")["units"].clone(), of("depth")["unit"].clone()), (json!([""]), json!("")), "{a}");
}

#[tokio::test]
async fn a_metric_names_units_are_each_its_streams() {
    units_of(Arc::new(MemoryStore::default()), &tenant("t-units")).await;
}

#[tokio::test]
async fn sql_a_metric_names_units_are_each_its_streams() {
    let Some(store) = common::sql_store().await else { return };
    units_of(Arc::new(store), &tenant("t-units")).await;
}

// ---- Versions, refusals and pages. ----

/// `p` again without its part pg, as version 2.
async fn without_pg(app: &Router) {
    let mut doc: Value = serde_json::from_str(common::PROJECT_P).unwrap();
    doc["parts"].as_array_mut().unwrap().retain(|p| p["id"] != "pg");
    let put = ask(app, "PUT", "/v1/projects/p", &[BEARER, ("if-match", "\"1\"")], doc.to_string()).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
}

async fn versions<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    without_pg(&app).await;
    let services = |a: &Value| a["sources"].as_array().unwrap().iter().map(|s| s["source"]["service"].as_str().unwrap().to_string()).collect::<BTreeSet<_>>();
    let a = get(&app, &format!("/v1/app/sources?{}&project=p", window(&seed))).await;
    assert_eq!(a["project"]["version"], 2, "{a}");
    assert!(!services(&a).contains("postgres"), "version 2 has no pg: {a}");
    let a = get(&app, &format!("/v1/app/sources?{}&project=p&project_version=1", window(&seed))).await;
    assert_eq!(a["project"]["version"], 1, "{a}");
    assert!(services(&a).contains("postgres"), "{a}");
    assert_eq!(counts(&app, &seed, "&project=p&project_version=1").await.get("postgres"), Some(&2));
    let why = refused(&app, &format!("/v1/app/logs?{}&project=p&project_version=9", window(&seed)), StatusCode::NOT_FOUND).await;
    assert!(why.contains("the project p has no version 9"), "{why}");
}

#[tokio::test]
async fn the_answer_names_the_version_it_used() {
    versions(Arc::new(MemoryStore::default()), &tenant("t-versions")).await;
}

#[tokio::test]
async fn sql_the_answer_names_the_version_it_used() {
    let Some(store) = common::sql_store().await else { return };
    versions(Arc::new(store), &tenant("t-versions")).await;
}

async fn cannot_be<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let w = window(&seed);
    let series = format!("name=requests_total&step_s=60&{w}");
    let cases: Vec<(String, &str)> = vec![
        (format!("/v1/app/logs?{w}&part=web"), "a part is of a project"),
        (format!("/v1/app/logs?{w}&project=p&part=nope"), "no part nope in project p at version 1"),
        (format!("/v1/app/logs?{w}&project=p&part=stage"), "reads no rows by itself"),
        (format!("/v1/app/logs?{w}&project=p&part=web&workload=host:{},K8s,shop,backend", seed.host), "workload or part"),
        (format!("/v1/app/series?{series}&by=part"), "by=part groups by the project's parts"),
        (format!("/v1/app/logs/stats?{w}&project=p&by=part"), "by=part is answered by /v1/app/series alone"),
        (format!("/v1/app/logs?{w}&project_version=1"), "project_version is a version of a project"),
        (format!("/v1/app/logs?{w}&project=p&project_version=x"), "project_version takes a whole number, not x"),
        (format!("/v1/app/sources?{w}&k=abc"), "k takes a whole number, not abc"),
        (format!("/v1/app/metrics?{w}&k=abc"), "k takes a whole number, not abc"),
        // A route that answers for the whole project refuses a part, never answering for the
        // project instead; the clock is read at the current K, and refuses another.
        ("/v1/graph?project=p&part=web".to_string(), "not for a part: ask it without part"),
        (format!("/v1/metrics?authority=host:{}&kind=K8s&namespace=shop&name=backend&{w}&project=p&part=web", seed.host), "not for a part: ask it without part"),
        ("/v1/now?project=p&part=web".to_string(), "not for a part: ask it without part"),
        ("/v1/now?k=abc".to_string(), "the clock is read at the current K: ask it without k"),
        ("/v1/now?project=p&k=1".to_string(), "the clock is read at the current K: ask it without k"),
    ];
    for (uri, words) in cases {
        let why = refused(&app, &uri, StatusCode::BAD_REQUEST).await;
        assert!(why.contains(words), "{uri}: {why:?} does not say {words:?}");
    }
    // Explore's routes accept a whole project (see `tests/explore_scope.rs`), and only a whole
    // one: a part, with its project or alone, is refused, never answered for the project.
    let h = seed.host;
    let explore = [
        "/v1/producers?project=p&part=web".to_string(),
        format!("/v1/metrics/host?producers={h}&{w}&project=p&part=web"),
        format!("/v1/metrics/overview?{w}&step_s=60&project=p&part=web"),
        "/v1/listeners?project=p&part=web".to_string(),
        format!("/v1/listeners/diff?{w}&project=p&part=web"),
        format!("/v1/diff/at?{w}&project=p&part=web"),
        format!("/v1/diff?{w}&project=p&part=web"),
        format!("/v1/workload?authority=host:{h}&kind=K8s&namespace=shop&name=backend&project=p&part=web"),
        format!("/v1/metrics/host?producers={h}&{w}&part=web"),
        format!("/v1/workload?authority=host:{h}&kind=K8s&namespace=shop&name=backend&part=web"),
    ];
    for uri in explore {
        let why = refused(&app, &uri, StatusCode::BAD_REQUEST).await;
        assert_eq!(why, "this route answers for a whole project, not for a part: ask it without part", "{uri}");
    }
}

#[tokio::test]
async fn what_a_project_question_cannot_be() {
    cannot_be(Arc::new(MemoryStore::default()), &tenant("t-cannot")).await;
}

#[tokio::test]
async fn sql_what_a_project_question_cannot_be() {
    let Some(store) = common::sql_store().await else { return };
    cannot_be(Arc::new(store), &tenant("t-cannot")).await;
}

/// Each line's K and place in its request, page by page from a first page's cursor, each
/// continuation asked as `base` with the cursor.
async fn pages(app: &Router, first: &Value, base: &str) -> Vec<(u64, u64)> {
    let place = |l: &Value| (l["k"].as_u64().unwrap(), l["ordinal"].as_u64().unwrap());
    let mut out: Vec<(u64, u64)> = first["lines"].as_array().unwrap().iter().map(place).collect();
    let mut cursor = first["cursor"].as_str().map(str::to_string);
    while let Some(c) = cursor {
        let a = get(app, &format!("{base}&cursor={c}")).await;
        out.extend(a["lines"].as_array().unwrap().iter().map(place));
        cursor = a["cursor"].as_str().map(str::to_string);
    }
    out
}

async fn paging<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    let base = format!("/v1/app/logs?{}&project=p&limit=5", window(&seed));
    let first = get(&app, &base).await;
    assert_eq!((first["project"]["version"].clone(), first["lines"].as_array().unwrap().len()), (json!(1), 5), "{first}");
    let k = first["k"].as_u64().unwrap();
    // The project changes and a line arrives late, inside the window.
    without_pg(&app).await;
    send(&*store, &seed.p_web, Signal::Logs, common::lines_request(&[("service.name", "web"), ("k8s.namespace.name", "lab")], &[(seed.from + 150 * S, vec![("late", "yes")])])).await;
    let paged = pages(&app, &first, &base).await;
    assert_eq!(paged.len(), 17, "the first page's version and K: {paged:?}");
    let whole = get(&app, &format!("/v1/app/logs?{}&project=p&project_version=1&k={k}&limit=100", window(&seed))).await;
    let whole_places: BTreeSet<(u64, u64)> = whole["lines"].as_array().unwrap().iter().map(|l| (l["k"].as_u64().unwrap(), l["ordinal"].as_u64().unwrap())).collect();
    assert_eq!(paged.iter().copied().collect::<BTreeSet<_>>(), whole_places);
    assert!(paged.iter().all(|(line_k, _)| *line_k <= k), "no line stored after the first page: {paged:?}");
    let c = first["cursor"].as_str().unwrap();
    let why = refused(&app, &format!("{base}&project_version=2&cursor={c}"), StatusCode::BAD_REQUEST).await;
    assert!(why.contains("version 1"), "{why}");
}

#[tokio::test]
async fn a_page_of_logs_keeps_its_version_and_k() {
    paging(Arc::new(MemoryStore::default()), &tenant("t-pages")).await;
}

#[tokio::test]
async fn sql_a_page_of_logs_keeps_its_version_and_k() {
    let Some(store) = common::sql_store().await else { return };
    paging(Arc::new(store), &tenant("t-pages")).await;
}

// ---- What membership is chosen over. ----

async fn chosen_over<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    // A source of p whose last point is 2 minutes before the window.
    let before = |secs: u64| seed.from - secs * S;
    send(&*store, &seed.p_web, Signal::Metrics, common::gauge_request(&[("service.name", "batcher")], "queue_depth", &[(before(300), 4.0), (before(240), 5.0), (before(180), 6.0), (before(120), 7.0)])).await;
    let a = get(&app, &format!("/v1/app/series?name=queue_depth&fn=last&from={}&to={}&step_s=300&project=p", seed.from, seed.from)).await;
    assert_eq!(last_values(&a).values().copied().collect::<Vec<_>>(), [7.0], "an instant series sees its lookbehind: {a}");
    // A trace whose root comes from a source that sends nothing else in the window, a minute
    // before it, its child from store inside it, and a span of it from the unrelated web.
    let trace = format!("{:032x}", 0xb1);
    send(&*store, &seed.p_web, Signal::Traces, common::spans_request(&[("service.name", "early")], &trace, &[(1, None, before(60), 90 * S)])).await;
    send(&*store, &seed.p_web, Signal::Traces, common::spans_request(&[("service.name", "store"), ("k8s.namespace.name", "lab")], &trace, &[(2, Some(1), seed.from + 10 * S, S)])).await;
    send(&*store, &seed.loose, Signal::Traces, common::spans_request(&[("service.name", "web"), ("k8s.namespace.name", "lab")], &trace, &[(3, Some(2), seed.from + 11 * S, S / 2)])).await;
    let a = get(&app, &format!("/v1/app/traces?{}&project=p", window(&seed))).await;
    let found = a["traces"].as_array().unwrap().iter().find(|t| t["trace_id"] == trace.as_str()).unwrap_or_else(|| panic!("{a}"));
    assert_eq!((found["root_service"].clone(), found["root_duration_ns"].clone(), found["spans"].clone()), (json!("early"), json!(90 * S), json!(2)), "{found}");
    let a = get(&app, &format!("/v1/app/traces/{trace}?project=p")).await;
    let services: Vec<&str> = a["spans"].as_array().unwrap().iter().map(|s| s["service"].as_str().unwrap()).collect();
    assert_eq!(services, ["early", "store"], "not the unrelated web's span: {a}");
}

#[tokio::test]
async fn membership_is_chosen_over_what_is_read() {
    chosen_over(Arc::new(MemoryStore::default()), &tenant("t-chosen")).await;
}

#[tokio::test]
async fn sql_membership_is_chosen_over_what_is_read() {
    let Some(store) = common::sql_store().await else { return };
    chosen_over(Arc::new(store), &tenant("t-chosen")).await;
}

async fn trace_by_id<S: Store + Registry>(store: Arc<S>, tenant: &str, reads: &dyn Fn() -> usize) {
    let seed = projects_seed(&store, tenant).await;
    let app = app(&store, tenant);
    // 10,001 other sources of p's own token, over the week before.
    let others: Vec<(Vec<(String, String)>, u64)> = (0..10_001u64).map(|i| (vec![("service.name".to_string(), format!("filler-{i}"))], seed.from - (i % 10_000) * 60 * S)).collect();
    send(&*store, &seed.p_web, Signal::Logs, common::many_sources_request(&others)).await;
    let week = format!("from={}&to={}", seed.from - 7 * 86_400 * S, seed.to);
    let why = refused(&app, &format!("/v1/app/logs?{week}&project=p"), StatusCode::BAD_REQUEST).await;
    assert!(why.contains("more than 10000 sources"), "a placement over the week is refused: {why}");
    let before = reads();
    let a = get(&app, &format!("/v1/app/traces/{}?project=p", seed.web_trace)).await;
    assert_eq!(a["spans"].as_array().unwrap().len(), 2, "{a}");
    assert_eq!(a["project"]["version"], 1, "{a}");
    assert_eq!(reads(), before, "a trace by its ID is placed from its own spans");
}

#[tokio::test]
async fn a_trace_by_id_is_placed_from_its_spans() {
    let store = Arc::new(MemoryStore::default());
    let reads = { let s = store.clone(); move || s.sources_read() };
    trace_by_id(store, &tenant("t-byid"), &reads).await;
}

#[tokio::test]
async fn sql_a_trace_by_id_is_placed_from_its_spans() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let reads = { let s = store.clone(); move || s.sources_read() };
    trace_by_id(store, &tenant("t-byid"), &reads).await;
}

// ---- What a placement reads, and its bounds. ----

/// 3,000 unrelated senders, each sending `lines` lines of its own service in the window.
async fn crowd<S: Store>(store: &S, tenant: &str, seed: &ProjectsSeed, lines: u64) {
    for i in 0..3_000u64 {
        let sender = infr_server::store::Sender { tenant: tenant.into(), name: format!("u-{i}"), id: Id128(0x10_0000 + u128::from(i)), scope: "cluster:lab".into(), project: None };
        let lines: Vec<(u64, Vec<(&str, &str)>)> = (0..lines).map(|j| (seed.from + 40 * S + j * S / 2, vec![])).collect();
        send(store, &sender, Signal::Logs, common::lines_request(&[("service.name", &format!("u-{i}"))], &lines)).await;
    }
}

async fn candidates<S: Store + Registry>(store: Arc<S>, tenant: &str, reads: &dyn Fn() -> usize, lines: u64) {
    let seed = projects_seed(&store, tenant).await;
    crowd(&*store, tenant, &seed, lines).await;
    let server = app(&store, tenant);
    let w = window(&seed);
    let mine = get(&server, &format!("/v1/app/sources?{w}&project=p")).await;
    let everything = get(&server, &format!("/v1/app/sources?{w}&project=p&all=yes")).await;
    // The window's rows as its sources count them: in ClickHouse, the read of every source
    // examines their summary, not each row.
    let examined = mine["examined_rows"].as_u64().unwrap();
    let all: u64 = everything["sources"].as_array().unwrap().iter().map(|s| s["source"]["rows"].as_u64().unwrap()).sum();
    assert!(all >= 3_000 * lines, "every row of the window: {all}");
    assert!(examined * 10 < all, "the project's read examined {examined} rows of the window's {all}");
    // One refresh: twelve questions with one K, on a server that has kept nothing yet.
    let k = mine["k"].as_u64().unwrap();
    let fresh = app(&store, tenant);
    let before = reads();
    let asked = [
        format!("/v1/app/logs?{w}&k={k}&project=p"),
        format!("/v1/app/logs?{w}&k={k}&project=p&where=attr.route%3D%2Fa"),
        format!("/v1/app/logs?{w}&k={k}&project=p&part=web"),
        format!("/v1/app/logs/stats?{w}&k={k}&project=p&by=service"),
        format!("/v1/app/logs/stats?{w}&k={k}&project=p&by=attr.route"),
        format!("/v1/app/logs/stats?{w}&k={k}&project=p&part=all"),
        format!("/v1/app/logs/values?{w}&k={k}&project=p&field=attr.route"),
        format!("/v1/app/logs/values?{w}&k={k}&project=p&field=service"),
        format!("/v1/app/metrics?{w}&k={k}&project=p"),
        format!("/v1/app/metrics/values?{w}&k={k}&project=p&metric=requests_total&label=route"),
        format!("/v1/app/sources?{w}&k={k}&project=p"),
        format!("/v1/app/sources?{w}&k={k}&project=p&part=web"),
    ];
    for uri in &asked {
        get(&fresh, uri).await;
    }
    assert_eq!(reads(), before + 1, "twelve questions of one refresh made one placement");
}

#[tokio::test]
async fn a_placement_examines_only_its_candidates() {
    let store = Arc::new(MemoryStore::default());
    let reads = { let s = store.clone(); move || s.sources_read() };
    candidates(store, &tenant("t-few"), &reads, 100).await;
}

/// ClickHouse reads whole granules, of a thousand rows or more, beside other tenants' rows: each
/// of the placement's five reads examines one at least. The window is then made of 300 lines a
/// sender, so that the read of the candidates is a few granules of many.
#[tokio::test]
async fn sql_a_placement_examines_only_its_candidates() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let reads = { let s = store.clone(); move || s.sources_read() };
    candidates(store, &tenant("t-few"), &reads, 300).await;
}

/// A from-any-sender part that matches 10,001 sources.
async fn too_many_sources<S: Store + Registry>(store: &Arc<S>, tenant: &str, seed: &ProjectsSeed) {
    let app = app(store, tenant);
    common::make_project(&app, r#"{ "schema": "infrensic.project/1", "name": "wide", "title": "Wide", "parts": [{ "id": "many", "source": { "k8s.namespace.name": "many" }, "from_any_sender": true }], "landing": "overview" }"#).await;
    let many: Vec<(Vec<(String, String)>, u64)> = (0..10_001u64).map(|i| (vec![("service.name".to_string(), format!("m-{i}")), ("k8s.namespace.name".to_string(), "many".to_string())], seed.from + 50 * S)).collect();
    send(&**store, &seed.loose, Signal::Logs, common::many_sources_request(&many)).await;
    let why = refused(&app, &format!("/v1/app/logs?{}&project=wide", window(seed)), StatusCode::BAD_REQUEST).await;
    assert_eq!(why, "the project has more than 10000 sources in this window: ask a shorter window");
}

#[tokio::test]
async fn a_placement_past_its_bounds_is_refused() {
    let store = Arc::new(MemoryStore::default());
    let tenant = tenant("t-bounds");
    let seed = projects_seed(&store, &tenant).await;
    too_many_sources(&store, &tenant, &seed).await;
    // Past its rows: in memory, by a bound of p-web's own rows, 36 in the window: 15 lines, 18
    // points and 3 spans. The SQL test passes 5,000,000.
    let read = SourcesRead { from_ns: seed.from, to_ns: seed.to, k: u64::MAX, senders: vec![seed.p_web.id], resources: vec![], max_sources: 10_000, max_rows: 35 };
    let refused = store.app_sources_for(&tenant, &read).await.unwrap().unwrap_err();
    assert_eq!(refused, "finding the project's sources would read more than 35 rows: ask a shorter window");
    let read = SourcesRead { max_rows: 36, ..read };
    let found = store.app_sources_for(&tenant, &read).await.unwrap().unwrap();
    assert_eq!((found.examined_rows, found.sources.len()), (36, 3), "web, store and jobs");
}

/// A placement the store refuses is kept as a made one is: the questions of one refresh that
/// need it, asked together of a server that has kept nothing, are refused in its words by one
/// read of the sources, not by one read each, one after another.
async fn refused_once<S: Store + Registry>(store: Arc<S>, tenant: &str, reads: &dyn Fn() -> usize) {
    let seed = projects_seed(&store, tenant).await;
    too_many_sources(&store, tenant, &seed).await;
    let fresh = app(&store, tenant);
    let (w, k) = (window(&seed), store.published(tenant).await.unwrap());
    let before = reads();
    let asked = [
        format!("/v1/app/logs?{w}&k={k}&project=wide"),
        format!("/v1/app/logs/stats?{w}&k={k}&project=wide&by=service"),
        format!("/v1/app/logs/values?{w}&k={k}&project=wide&field=service"),
        format!("/v1/app/logs?{w}&k={k}&project=wide&where=attr.route%3D%2Fa"),
        format!("/v1/app/metrics?{w}&k={k}&project=wide"),
        format!("/v1/app/sources?{w}&k={k}&project=wide"),
    ];
    let answers = futures_util::future::join_all(asked.iter().map(|uri| refused(&fresh, uri, StatusCode::BAD_REQUEST))).await;
    for (uri, why) in asked.iter().zip(answers) {
        assert_eq!(why, "the project has more than 10000 sources in this window: ask a shorter window", "{uri}");
    }
    assert_eq!(reads(), before + 1, "six questions of one refresh, refused by one read of the sources");
}

#[tokio::test]
async fn a_refused_placement_is_kept_for_the_questions_of_one_refresh() {
    let store = Arc::new(MemoryStore::default());
    let reads = { let s = store.clone(); move || s.sources_read() };
    refused_once(store, &tenant("t-refused"), &reads).await;
}

#[tokio::test]
async fn sql_a_refused_placement_is_kept_for_the_questions_of_one_refresh() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let reads = { let s = store.clone(); move || s.sources_read() };
    refused_once(store, &tenant("t-refused"), &reads).await;
}

#[tokio::test]
async fn sql_a_placement_past_its_bounds_is_refused() {
    let Some(env) = common::sql_env() else { return };
    let store = Arc::new(infr_server::store_sql::SqlStore::connect(&env.clickhouse, &env.password, &env.postgres).await.unwrap());
    let tenant = tenant("t-bounds");
    let seed = projects_seed(&store, &tenant).await;
    too_many_sources(&store, &tenant, &seed).await;
    // 5,000,001 lines of p's own token, put straight into ClickHouse: sent through the listener
    // they would take minutes. They are postgres's, which p's part pg takes from any sender. Their
    // source is found by the rollup of its rows, not by the rows: the placement is not refused,
    // and examines a few thousand rows.
    let insert = format!(
        "INSERT INTO app_logs (tenant, sender, producer, epoch, seq, k, ordinal, received_ns, service, resource, source_id, time_ns, observed_ns, severity_number, severity_text, event_name, body, attrs, trace_id, span_id) SELECT '{tenant}', 'p-web', '{id}', '{id}', 999999, 1, number, 0, 'postgres', map('service.name', 'postgres'), 42, {at} + number, 0, 0, '', '', '', map(), '', '' FROM numbers(5000001)",
        id = seed.p_web.id,
        at = seed.from + 100 * S,
    );
    let r = reqwest::Client::new().post(&env.clickhouse).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &env.password).body(insert).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    let server = app(&store, &tenant);
    let a = get(&server, &format!("/v1/app/sources?{}&project=p", window(&seed))).await;
    let pg: Vec<&Value> = a["sources"].as_array().unwrap().iter().filter(|s| s["source"]["source_id"] == "42").collect();
    assert_eq!(pg.iter().map(|s| s["source"]["rows"].as_u64().unwrap()).collect::<Vec<_>>(), [5_000_001], "{a}");
    assert!(a["examined_rows"].as_u64().unwrap() < 100_000, "5,000,001 lines' source examined {} rows", a["examined_rows"]);
    // Past a bound of rows the read is refused in words, by ClickHouse's own bound on what it
    // reads, before it reads them: here a bound of one row.
    let read = SourcesRead { from_ns: seed.from, to_ns: seed.to, k: u64::MAX, senders: vec![seed.p_web.id], resources: vec![], max_sources: 10_000, max_rows: 1 };
    let started = std::time::Instant::now();
    let why = store.app_sources_for(&tenant, &read).await.unwrap().unwrap_err();
    assert_eq!(why, "finding the project's sources would read more than 1 rows: ask a shorter window");
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "refused in {:?}", started.elapsed());
}

/// A part from any sender matches a source with each of its attributes, as both stores read them:
/// `env=""` is a source whose env is empty, not one without env, and a value is matched as it is
/// written, a backslash too.
async fn shared_matching<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let loose = common::sender_of(&*store, tenant, "loose", 0x9501, "cluster:lab", None).await;
    for resource in [&[("service.name", "empty"), ("env", "")][..], &[("service.name", "without")], &[("service.name", "windows"), ("dir", r"C:\temp")], &[("service.name", "unix"), ("dir", "/tmp")]] {
        send(&*store, &loose, Signal::Logs, common::lines_request(resource, &[(wall(40), vec![])])).await;
    }
    let read = |attrs: &[(&str, &str)]| SourcesRead { from_ns: wall(0), to_ns: wall(300), k: u64::MAX, senders: vec![], resources: vec![attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()], max_sources: 10_000, max_rows: 5_000_000 };
    for (attrs, want) in [(&[("env", "")][..], "empty"), (&[("dir", r"C:\temp")], "windows"), (&[("service.name", "unix"), ("dir", "/tmp")], "unix")] {
        let found = store.app_sources_for(tenant, &read(attrs)).await.unwrap().unwrap();
        assert_eq!(found.sources.iter().map(|s| s.service.as_str()).collect::<Vec<_>>(), [want], "{attrs:?}");
    }
}

#[tokio::test]
async fn a_shared_source_is_matched_by_each_of_its_attributes() {
    shared_matching(Arc::new(MemoryStore::default()), &tenant("t-match")).await;
}

#[tokio::test]
async fn sql_a_shared_source_is_matched_by_each_of_its_attributes() {
    let Some(store) = common::sql_store().await else { return };
    shared_matching(Arc::new(store), &tenant("t-match")).await;
}

/// A line with neither its own time nor an observed one is at the time it came, in a project's
/// sources and lines as in every line's: its source's only row.
async fn timeless<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    common::make_project(&app, r#"{ "schema": "infrensic.project/1", "name": "t", "title": "T", "parts": [{ "id": "web", "source": { "service.name": "web" } }], "landing": "overview" }"#).await;
    let own = common::sender_of(&*store, tenant, "t-web", 0x9601, "", Some("t")).await;
    send(&*store, &own, Signal::Logs, common::lines_request(&[("service.name", "web")], &[(0, vec![])])).await;
    let now = infr_server::otlp_http::now_ns();
    let w = format!("from={}&to={}", now - 60 * S, now + 60 * S);
    for scope in ["", "&project=t", "&project=t&part=web"] {
        let a = get(&app, &format!("/v1/app/logs?{w}{scope}")).await;
        assert_eq!(a["lines"].as_array().unwrap().len(), 1, "{scope}: {a}");
        let a = get(&app, &format!("/v1/app/sources?{w}{scope}")).await;
        assert_eq!(a["sources"].as_array().unwrap().len(), 1, "{scope}: {a}");
    }
}

#[tokio::test]
async fn a_line_with_no_time_is_a_projects_at_the_time_it_came() {
    timeless(Arc::new(MemoryStore::default()), &tenant("t-timeless")).await;
}

#[tokio::test]
async fn sql_a_line_with_no_time_is_a_projects_at_the_time_it_came() {
    let Some(store) = common::sql_store().await else { return };
    timeless(Arc::new(store), &tenant("t-timeless")).await;
}

/// A placement's bytes count all it keeps: a project of 30,000 senders and nothing in the window
/// holds them, and is past its 4 MiB, so a question asked again reads its sources again.
#[tokio::test]
async fn a_placement_is_bounded_by_all_it_keeps() {
    let store = Arc::new(MemoryStore::default());
    let tenant = tenant("t-kept");
    let app = app(&store, &tenant);
    common::make_project(&app, common::PROJECT_Q).await;
    for i in 0..30_000u128 {
        common::sender_of(&*store, &tenant, &format!("q-{i}"), 0x30_0000 + i, "", Some("q")).await;
    }
    let ask = format!("/v1/app/logs?from={}&to={}&project=q", wall(0), wall(300));
    let before = store.sources_read();
    get(&app, &ask).await;
    get(&app, &ask).await;
    assert_eq!(store.sources_read(), before + 2, "a placement of 30,000 senders is not kept");
}

/// A source a part takes from any sender is tied in its own sender's scope, its sender read by
/// its ID: one outsider does not read every sender of the tenant.
async fn shared_outsider<S: Store + Registry>(store: Arc<S>, tenant: &str, every_sender_read: &dyn Fn() -> usize) {
    let h1 = common::host_one(&*store, tenant).await.producer;
    let app = app(&store, tenant);
    let project = json!({ "schema": "infrensic.project/1", "name": "s", "title": "S", "parts": [
        { "id": "backend", "workload": { "authority": format!("host:{h1}"), "kind": "K8s", "namespace": "shop", "name": "backend" } },
        { "id": "shared", "source": { "service.name": "shared" }, "from_any_sender": true } ], "landing": "overview" });
    common::make_project(&app, &project.to_string()).await;
    let outsider = common::sender_of(&*store, tenant, "outsider", 0x9801, "cluster:lab", None).await;
    for i in 0..100u128 {
        common::sender_of(&*store, tenant, &format!("other-{i}"), 0x31_0000 + i, "cluster:lab", None).await;
    }
    send(&*store, &outsider, Signal::Logs, common::lines_request(&[("service.name", "shared")], &[(wall(40), vec![])])).await;
    let before = every_sender_read();
    let a = get(&app, &format!("/v1/app/sources?from={}&to={}&project=s", wall(0), wall(300))).await;
    let sources = a["sources"].as_array().unwrap();
    assert_eq!((sources.len(), sources[0]["part"].clone()), (1, json!("shared")), "{a}");
    let why = sources[0]["tie"]["Untied"]["why"].as_str().unwrap_or_default();
    assert!(!why.is_empty() && !why.contains("no scope this server knows"), "tied in its own sender's scope, its row read: {a}");
    assert_eq!(every_sender_read(), before, "no read of every sender: {a}");
}

#[tokio::test]
async fn a_shared_outsider_reads_its_own_sender_alone() {
    let store = Arc::new(MemoryStore::default());
    let reads = { let s = store.clone(); move || s.senders_read() };
    shared_outsider(store, &tenant("t-outsider"), &reads).await;
}

#[tokio::test]
async fn sql_a_shared_outsider_reads_its_own_sender_alone() {
    let Some(store) = common::sql_store().await else { return };
    shared_outsider(Arc::new(store), &tenant("t-outsider"), &|| 0).await;
}

// ---- What a kept placement is kept by, and what it costs to make. ----

/// An answer without where retention begins, which is by the server's clock, and without the
/// rows its read examined, which ClickHouse counts by the granules its parts are in as it reads.
fn unclocked(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("available_from");
        o.remove("examined_rows");
    }
    v
}

/// A project of one workload part, backend of shop in its cluster prod, whose roster is `host`.
fn prod_project(name: &str, title: &str, host: Id128) -> String {
    json!({ "schema": "infrensic.project/1", "name": name, "title": title, "clusters": [{ "name": "prod", "producers": [host.to_string()] }], "parts": [
        { "id": "backend", "workload": { "authority": "cluster:prod", "kind": "K8s", "namespace": "shop", "name": "backend" } } ], "landing": "overview" })
    .to_string()
}

/// `text` as the project's next version, after `version`.
async fn put_version(app: &Router, name: &str, version: u64, text: &str) {
    let put = ask(app, "PUT", &format!("/v1/projects/{name}"), &[BEARER, ("if-match", &format!("\"{version}\""))], text).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
}

/// A server that has kept placements answers, after each change a placement is made from, as one
/// that has kept nothing: at the K it kept them at, and at the log's end. Projects p and q each
/// name a cluster prod, of hosts 1 and 2: q's sender, scoped cluster:prod, is of neither's
/// workloads in the other's view. The changes, in turn: q's roster becomes host 1, so its sender
/// is of p's cluster at the same K; p's version 2 lists host 2; a sender of p is added and sends;
/// p's first token is revoked.
async fn kept_by<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let h1 = common::host_one(&*store, tenant).await.producer;
    let h2 = pod_host(&*store, tenant, 2, "backend-1", "backend", 'd').await;
    let kept = app(&store, tenant);
    common::make_project(&kept, &prod_project("p", "p", h1)).await;
    common::make_project(&kept, &prod_project("q", "q", h2)).await;
    let p = common::sender_of(&*store, tenant, "p-prod", 0x9a01, "cluster:prod", Some("p")).await;
    let q = common::sender_of(&*store, tenant, "q-prod", 0x9a02, "cluster:prod", Some("q")).await;
    send(&*store, &p, Signal::Logs, pod_lines("backend-1", "api", 3)).await;
    send(&*store, &q, Signal::Logs, pod_lines("backend-1", "api", 4)).await;
    let w = format!("from={}&to={}", wall(0), wall(300));
    let k1 = get(&kept, &format!("/v1/app/sources?{w}&project=p")).await["k"].as_u64().unwrap();
    let questions = |at: &str| [format!("/v1/app/sources?{w}{at}&project=p&all=yes"), format!("/v1/app/logs/stats?{w}{at}&project=p&part=backend"), format!("/v1/app/logs/stats?{w}{at}&project=q&part=backend")];
    let same = async |after: &str| {
        for at in [format!("&k={k1}"), String::new()] {
            for uri in questions(&at) {
                let (was_kept, fresh) = (get(&kept, &uri).await, get(&app(&store, tenant), &uri).await);
                assert_eq!(unclocked(was_kept), unclocked(fresh), "after {after}: {uri}");
            }
        }
    };
    same("nothing").await;
    let p_before = get(&kept, &format!("/v1/app/logs/stats?{w}&k={k1}&project=p&part=backend")).await;
    put_version(&kept, "q", 1, &prod_project("q", "q", h1)).await;
    same("q's roster changed").await;
    let p_after = get(&kept, &format!("/v1/app/logs/stats?{w}&k={k1}&project=p&part=backend")).await;
    let count = |a: &Value| a["groups"][0]["values"]["count"].as_u64();
    assert_eq!((count(&p_before), count(&p_after)), (Some(3), Some(7)), "q's sender is of p's cluster prod now: {p_before} {p_after}");
    put_version(&kept, "p", 1, &prod_project("p", "p two", h2)).await;
    same("p's version changed").await;
    let added = common::sender_of(&*store, tenant, "p-more", 0x9a03, "cluster:prod", Some("p")).await;
    send(&*store, &added, Signal::Logs, pod_lines("backend-1", "web", 2)).await;
    same("a sender added").await;
    assert_eq!(store.ingest_token_revoke(tenant, Some("p"), "p-prod", p.id, false).await.unwrap(), infr_server::store::Revoke::Revoked);
    same("a token revoked").await;
}

#[tokio::test]
async fn a_kept_placement_is_kept_by_all_it_is_made_from() {
    kept_by(Arc::new(MemoryStore::default()), &tenant("t-keptby")).await;
}

#[tokio::test]
async fn sql_a_kept_placement_is_kept_by_all_it_is_made_from() {
    let Some(store) = common::sql_store().await else { return };
    kept_by(Arc::new(store), &tenant("t-keptby")).await;
}

/// A placement whose sources are tied at three moments reads the three maps at once, not one
/// after another: a page's first questions all wait for it.
#[tokio::test]
async fn a_placements_maps_are_read_at_once() {
    use std::time::Duration;
    let store = Arc::new(MemoryStore::default());
    let tenant = tenant("t-at-once");
    let h1 = common::host_one(&*store, &tenant).await.producer;
    let server = app(&store, &tenant);
    let project = json!({ "schema": "infrensic.project/1", "name": "w", "title": "W", "parts": [
        { "id": "backend", "workload": { "authority": format!("host:{h1}"), "kind": "K8s", "namespace": "shop", "name": "backend" } } ], "landing": "overview" });
    common::make_project(&server, &project.to_string()).await;
    let sender = common::sender_of(&*store, &tenant, "w-h1", 0x9b01, &format!("host:{h1}"), None).await;
    // Three sources, each one line at its own moment.
    for (service, at) in [("one", 41), ("two", 101), ("three", 161)] {
        send(&*store, &sender, Signal::Logs, common::lines_request(&[("service.name", service), ("k8s.namespace.name", "shop"), ("k8s.pod.name", "backend-1")], &[(wall(at), vec![])])).await;
    }
    let held = store.hold_range_reads();
    let uri = format!("/v1/app/logs/stats?from={}&to={}&project=w", wall(0), wall(300));
    let asking = tokio::spawn({
        let server = server.clone();
        async move { ask(&server, "GET", &uri, &[BEARER], "").await }
    });
    let reached = async {
        while held.now() < 3 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let together = tokio::time::timeout(Duration::from_secs(5), reached).await.is_ok();
    held.open();
    let answered = asking.await.unwrap();
    assert_eq!(answered.status, StatusCode::OK, "{}", answered.text);
    assert!(together, "the three maps are read at once: at most {} of them were", held.most());
    assert_eq!(answered.json()["groups"][0]["values"]["count"], 3, "the three lines are backend's: {}", answered.text);
}

/// A placement's maps, read at 12 moments over 50 runs, never send more requests to ClickHouse at
/// once than the store's bound, and still send many at once.
#[tokio::test]
async fn sql_a_placements_requests_in_flight_are_bounded() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let tenant = tenant("t-in-flight");
    let h1 = common::host_one(&*store, &tenant).await.producer;
    for n in 2..=50u8 {
        pod_host(&*store, &tenant, n, "worker-1", "worker", 'w').await;
    }
    let server = app(&store, &tenant);
    let project = json!({ "schema": "infrensic.project/1", "name": "w", "title": "W", "parts": [
        { "id": "backend", "workload": { "authority": format!("host:{h1}"), "kind": "K8s", "namespace": "shop", "name": "backend" } } ], "landing": "overview" });
    common::make_project(&server, &project.to_string()).await;
    let sender = common::sender_of(&*store, &tenant, "w-h1", 0x9f21, &format!("host:{h1}"), None).await;
    // Twelve sources, each one line at its own moment: twelve maps.
    for i in 0..12u64 {
        let service = format!("s-{i}");
        send(&*store, &sender, Signal::Logs, common::lines_request(&[("service.name", service.as_str()), ("k8s.namespace.name", "shop"), ("k8s.pod.name", "backend-1")], &[(wall(41 + i * 13), vec![])])).await;
    }
    let a = get(&server, &format!("/v1/app/logs/stats?from={}&to={}&project=w", wall(0), wall(300))).await;
    assert_eq!(a["groups"][0]["values"]["count"], 12, "{a}");
    let peak = store.clickhouse_requests_peak();
    assert!(peak <= infr_server::store_sql::CLICKHOUSE_REQUESTS, "{peak} ClickHouse requests in flight at once");
    assert!(peak >= 8, "the maps are still read at once: at most {peak} requests were in flight");
}

/// A source's points sent in a few seconds: `requests` requests of `each` points, of the
/// project's own token, inside the window.
async fn dense<S: Store + Registry>(store: &Arc<S>, tenant: &str, requests: u64, each: u64) -> Router {
    let server = app(store, tenant);
    common::make_project(&server, r#"{ "schema": "infrensic.project/1", "name": "d", "title": "D", "parts": [{ "id": "api", "source": { "service.name": "api" } }], "landing": "overview" }"#).await;
    let own = common::sender_of(&**store, tenant, "d-api", 0x9c01, "", Some("d")).await;
    for r in 0..requests {
        let at = |i: u64| wall(120 + r) + i * 10_000;
        let points: Vec<(u64, f64)> = (0..each).map(|i| (at(i), i as f64)).collect();
        send(&**store, &own, Signal::Metrics, common::gauge_request(&[("service.name", "api")], "queue_depth", &points)).await;
    }
    server
}

/// Finding a project's sources reads a summary of their points, not every point: 200,000 points of a
/// few seconds are found by reading a few thousand.
#[tokio::test]
async fn sql_a_placement_reads_a_summary_of_its_rows() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let tenant = tenant("t-dense");
    let server = dense(&store, &tenant, 8, 25_000).await;
    let a = get(&server, &format!("/v1/app/sources?from={}&to={}&project=d", wall(0), wall(300))).await;
    let rows: u64 = a["sources"].as_array().unwrap().iter().map(|s| s["source"]["rows"].as_u64().unwrap()).sum();
    let examined = a["examined_rows"].as_u64().unwrap();
    assert_eq!(rows, 200_000, "{a}");
    assert!(examined * 10 < rows, "the read of 200,000 points' sources examined {examined} rows");
}

/// A request whose points of a source lie on both sides of the window's end: its points of the
/// second the end cuts are read themselves, beside the summary, and not every point of the
/// window. The last of 8 requests of 25,000 points, 10 µs apart, is cut in half.
#[tokio::test]
async fn sql_a_straddling_request_reads_only_its_cut_second() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let tenant = tenant("t-straddle");
    let server = dense(&store, &tenant, 8, 25_000).await;
    let to = wall(127) + 12_500 * 10_000 - 1;
    let a = get(&server, &format!("/v1/app/sources?from={}&to={to}&project=d", wall(0))).await;
    let s = &a["sources"][0]["source"];
    assert_eq!((s["rows"].as_u64(), s["first_ns"].as_u64(), s["last_ns"].as_u64()), (Some(7 * 25_000 + 12_500), Some(wall(120)), Some(to + 1 - 10_000)), "{a}");
    let examined = a["examined_rows"].as_u64().unwrap();
    assert!(examined < 100_000, "the read of a window of 187,500 points cut in one request's second examined {examined} rows");
}

/// Lines and spans of one sender, put straight into ClickHouse: `lines` lines and `spans` spans
/// from 100 s, one request each, each row of its own source, so that their rollup holds a row
/// for each.
async fn rows_of(env: &common::SqlEnv, tenant: &str, sender: Id128, lines: u64, spans: u64) {
    let at = wall(100);
    let inserts = [
        (lines, format!("INSERT INTO app_logs (tenant, sender, producer, epoch, seq, k, ordinal, received_ns, service, resource, source_id, time_ns, observed_ns, severity_number, severity_text, event_name, body, attrs, trace_id, span_id) SELECT '{tenant}', 'b', '{sender}', '{sender}', 1, 1, number, 0, 'api', map('service.name', 'api', 'n', toString(number)), 1000 + number, {at} + number, 0, 0, '', '', '', map(), '', '' FROM numbers({lines})")),
        (spans, format!("INSERT INTO app_spans (tenant, sender, producer, epoch, seq, k, ordinal, received_ns, service, resource, source_id, trace_id, span_id, parent_span_id, name, kind, start_ns, duration_ns, status_code, status_message, attrs, event_times, event_names, event_attrs) SELECT '{tenant}', 'b', '{sender}', '{sender}', 2, 2, number, 0, 'api', map('service.name', 'api', 'n', toString(number)), 1000 + number, 'ab', toString(number), '', 'span', 'server', {at} + number, 1, 'unset', '', map(), [], [], [] FROM numbers({spans})")),
    ];
    for (n, insert) in inserts {
        if n == 0 {
            continue;
        }
        let r = reqwest::Client::new().post(&env.clickhouse).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &env.password).body(insert).send().await.unwrap();
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    }
}

/// The three tables' reads of a placement run at once, held together to one bound of rows as
/// they run: with 50,000 sources of lines and 50,000 of spans, each source a row of the rollup,
/// and a bound of 90,000, the read is refused having examined no more than the bound; with
/// 50,000 sources of lines and a few of spans, more than a third of it, it is answered.
/// ClickHouse reads whole granules, so a read examines some rows beside its own where other
/// tenants' rows share its parts: the margins leave room for them.
#[tokio::test]
async fn sql_a_placements_three_reads_are_held_to_one_bound() {
    let Some(env) = common::sql_env() else { return };
    let store = infr_server::store_sql::SqlStore::connect(&env.clickhouse, &env.password, &env.postgres).await.unwrap();
    for (lines, spans, answered) in [(50_000, 50_000, false), (50_000, 100, true)] {
        let tenant = tenant("t-bound");
        let sender = Id128(0x9f11);
        rows_of(&env, &tenant, sender, lines, spans).await;
        let read = SourcesRead { from_ns: wall(0), to_ns: wall(300), k: u64::MAX, senders: vec![sender], resources: vec![], max_sources: 200_000, max_rows: 90_000 };
        let before = store.rows_read();
        let found = store.app_sources_for(&tenant, &read).await.unwrap();
        let spent = store.rows_read() - before;
        assert!(spent <= 90_000, "{lines} lines and {spans} spans: the reads examined {spent} rows, past the bound of 90,000");
        match found {
            Ok(found) => {
                assert!(answered, "{lines} lines and {spans} spans are past the bound together: {found:?}");
                assert_eq!(found.sources.iter().map(|s| s.rows).sum::<u64>(), lines + spans);
            }
            Err(why) => {
                assert!(!answered, "{lines} lines and {spans} spans are within the bound: {why}");
                assert_eq!(why, "finding the project's sources would read more than 90000 rows: ask a shorter window");
            }
        }
    }
}

/// A source's rows are counted to the nanosecond at the window's ends, its first and last times
/// with them: rows a nanosecond outside are not its, in the same second and the same minute as
/// rows inside.
async fn ends<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let own = common::sender_of(&*store, tenant, "e-api", 0x9d01, "", Some("e")).await;
    let server = app(&store, tenant);
    common::make_project(&server, r#"{ "schema": "infrensic.project/1", "name": "e", "title": "E", "parts": [{ "id": "api", "source": { "service.name": "api" } }], "landing": "overview" }"#).await;
    // Windows whose ends are whole seconds, and ends that are not.
    for (n, (from, to)) in [(wall(60), wall(180)), (wall(60) + 400_000_000, wall(180) + 700_000_000)].into_iter().enumerate() {
        let service = format!("api-{n}");
        let resource = [("service.name", service.as_str())];
        let times = [from - 1, from, from + 1, to - 1, to, to + 1, from - 30 * S, to + 30 * S];
        let points: Vec<(u64, f64)> = times.iter().map(|t| (*t, 1.0)).collect();
        let lines: Vec<(u64, Vec<(&str, &str)>)> = times.iter().map(|t| (*t, vec![])).collect();
        let spans: Vec<(u8, Option<u8>, u64, u64)> = times.iter().enumerate().map(|(i, t)| (i as u8 + 1, None, *t, 1_000)).collect();
        let trace = format!("{:032x}", 0xe0 + n);
        send(&*store, &own, Signal::Metrics, common::gauge_request(&resource, "depth", &points)).await;
        send(&*store, &own, Signal::Logs, common::lines_request(&resource, &lines)).await;
        send(&*store, &own, Signal::Traces, common::spans_request(&resource, &trace, &spans)).await;
        let a = get(&server, &format!("/v1/app/sources?from={from}&to={to}&project=e")).await;
        let mine: Vec<&Value> = a["sources"].as_array().unwrap().iter().filter(|s| s["source"]["service"] == service.as_str()).collect();
        assert_eq!(mine.len(), 1, "{a}");
        let s = &mine[0]["source"];
        assert_eq!((s["rows"].as_u64(), s["first_ns"].as_u64(), s["last_ns"].as_u64()), (Some(3 * 4), Some(from), Some(to)), "window {n}: {s}");
    }
}

#[tokio::test]
async fn a_sources_rows_are_counted_to_the_nanosecond_at_the_window_ends() {
    ends(Arc::new(MemoryStore::default()), &tenant("t-ends")).await;
}

#[tokio::test]
async fn sql_a_sources_rows_are_counted_to_the_nanosecond_at_the_window_ends() {
    let Some(store) = common::sql_store().await else { return };
    ends(Arc::new(store), &tenant("t-ends")).await;
}

// ---- A following page's clock, without agents. ----

/// Host 1, scanning every 15 s for a minute, its last scan `ago` seconds before the server's clock.
async fn scanning<S: Store>(store: &S, tenant: &str, ago: u64) {
    let now_s = (infr_server::otlp_http::now_ns() / S) as i64;
    let mut h = Host::new(1);
    h.step_wall(now_s - (T0 / S) as i64 - 60 - ago as i64);
    for i in 0..=4u64 {
        h.at(i as f64 * 15.0).scan();
        if i == 0 {
            let nginx = h.process(10, 0, "/usr/bin/nginx", "/system.slice/nginx.service");
            h.see(nginx);
        }
    }
    common::put(store, tenant, Stream::Records, h.records()).await;
}

async fn following<S: Store + Registry>(make: &dyn Fn() -> Arc<S>) {
    let fresh_otlp = async |store: &Arc<S>, tenant: &str| {
        let sender = common::sender_of(&**store, tenant, "now", 0x9401, "cluster:lab", None).await;
        send(&**store, &sender, Signal::Logs, common::log_request("web", 2)).await;
    };
    let cluster_c = |h1: Id128| json!({ "schema": "infrensic.project/1", "name": "c", "title": "C", "clusters": [{ "name": "a", "producers": [h1.to_string()] }], "parts": [{ "id": "backend", "workload": { "authority": "cluster:a", "kind": "K8s", "namespace": "shop", "name": "backend" } }], "landing": "overview" }).to_string();

    // Only OTLP rows: the telemetry clock.
    let store = make();
    let t = tenant("t-now-otlp");
    fresh_otlp(&store, &t).await;
    let server = app(&store, &t);
    let before = infr_server::otlp_http::now_ns();
    let a = get(&server, "/v1/now").await;
    let after = infr_server::otlp_http::now_ns();
    assert_eq!(a["basis"], "telemetry", "{a}");
    let v = a["v"].as_u64().unwrap();
    assert!(v + 10 * S <= after && v + 11 * S >= before, "V 10 to 11 s before the clock: {a}");
    assert_eq!(a["settle_ns"], 10 * S, "{a}");

    // Host 1 scanning now, in c's roster.
    let store = make();
    let t = tenant("t-now-hosts");
    scanning(&*store, &t, 0).await;
    let server = app(&store, &t);
    common::make_project(&server, &cluster_c(Id128(1))).await;
    let a = get(&server, "/v1/now?project=c").await;
    assert_eq!((a["basis"].clone(), a["project"]["version"].clone()), (json!("hosts"), json!(1)), "{a}");
    let newest = get(&server, &format!("/v1/graph?at=newest&k={}", a["k"])).await;
    assert_eq!(a["v"], newest["at"], "V is at=newest over host 1: {a} {newest}");

    // Host 1's last scan a day ago, and fresh OTLP.
    let store = make();
    let t = tenant("t-now-stale");
    scanning(&*store, &t, 86_400).await;
    fresh_otlp(&store, &t).await;
    let server = app(&store, &t);
    common::make_project(&server, &cluster_c(Id128(1))).await;
    let a = get(&server, "/v1/now?project=c").await;
    assert_eq!(a["basis"], "telemetry", "{a}");
    let newest = get(&server, &format!("/v1/graph?at=newest&k={}", a["k"])).await;
    assert_eq!(a["hosts_last_scan_ns"], newest["at"], "the day-old scan: {a}");
}

#[tokio::test]
async fn now_follows_without_agents() {
    following(&|| Arc::new(MemoryStore::default())).await;
}

#[tokio::test]
async fn sql_now_follows_without_agents() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    following(&|| store.clone()).await;
}

/// A log five seconds inside retention cannot support a minute of cached placements or ties.
async fn source_cache_at_retention<S: Store + Registry>(store: Arc<S>, tenant: &str, reads: impl Fn() -> usize) {
    let own = common::sender_of(&*store, tenant, "own", 0x441, "", Some("e")).await;
    let server = app(&store, tenant);
    common::make_project(&server, r#"{ "schema": "infrensic.project/1", "name": "e", "title": "E", "parts": [], "landing": "overview" }"#).await;
    let now = infr_server::otlp_http::now_ns();
    let near = store.app_retention().horizon_ns(Stream::AppLogs, now) + 5 * S;
    for (time, reusable) in [(near, false), (now, true)] {
        send_legacy(&*store, &own, Signal::Logs, common::lines_request(&[("service.name", "api")], &[(time, vec![])])).await;
        for scope in ["&project=e", ""] {
            let uri = format!("/v1/app/sources?from={}&to={time}{scope}", time - S);
            assert_eq!(get(&server, &uri).await["sources"].as_array().unwrap().len(), 1);
            let before = reads();
            get(&server, &uri).await;
            assert_eq!(reads() - before, usize::from(!reusable), "a cache hit must cover the row's lifetime: {scope}, recent={reusable}");
        }
    }
}

#[tokio::test]
async fn placements_and_ties_at_retention() {
    let store = Arc::new(MemoryStore::default());
    source_cache_at_retention(store.clone(), &tenant("t-life"), || store.sources_read()).await;
}

#[tokio::test]
async fn sql_placements_and_ties_at_retention() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    source_cache_at_retention(store.clone(), &tenant("t-life"), || store.sources_read()).await;
}

async fn both_legacy_parts<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let a = common::host_one(&*store, tenant).await.producer;
    let b = pod_host(&*store, tenant, 2, "backend-1", "backend", 'd').await;
    let server = app(&store, tenant);
    let mut parts = Vec::new();
    let resource = [("service.name", "api"), ("k8s.namespace.name", "shop"), ("k8s.pod.name", "backend-1")];
    for (part, host, value) in [("one", a, 3.0), ("two", b, 7.0)] {
        parts.push(json!({"id":part,"workload":{"authority":format!("host:{host}"),"kind":"K8s","namespace":"shop","name":"backend"}}));
        let who = common::sender_of(&*store, tenant, part, host.0 + 100, &format!("host:{host}"), None).await;
        send_legacy(&*store, &who, Signal::Metrics, common::gauge_request(&resource, "depth", &[(wall(90), value), (wall(100 + host.0 as u64), value)])).await;
    }
    common::make_project(&server, &json!({"schema":"infrensic.project/1","name":"both","title":"Both","parts":parts,"landing":"overview"}).to_string()).await;
    for t in [90, 110] {
        let q = format!("/v1/app/series?project=both&name=depth&fn=last&from={}&to={}&step_s=30", wall(t), wall(t));
        let values = last_values(&get(&server, &format!("{q}&by=part")).await);
        assert_eq!(values, BTreeMap::from([("one".into(), 3.0), ("two".into(), 7.0)]));
    }
}

#[tokio::test]
async fn both_legacy_senders_are_valued_by_their_parts() {
    both_legacy_parts(Arc::new(MemoryStore::default()), &tenant("t-parts")).await;
}

#[tokio::test]
async fn sql_both_legacy_senders_are_valued_by_their_parts() {
    let Some(sql) = common::sql_store().await else { return };
    both_legacy_parts(Arc::new(sql), &tenant("t-parts")).await;
}
