//! A workload's page as a generated dashboard: `generate::service::page`, and
//! `GET /v1/service`.
//!
//! The goldens are in `tests/generated/`: `service-CASE.evidence.json` and
//! `service-CASE.workload.json` are the input, `service-CASE.dashboard.json` the page they give.
//! `INFR_BLESS=1` regenerates the expected service pages. The cases:
//! - `backend`: orchard's backend under orchard, from the kept hour's evidence
//!   (`orchard-hour.evidence.json`'s part backend, as the page's one part);
//! - `counter`: a unit under everything that sends one HTTP counter and nothing else;
//! - `unit`: a systemd unit under everything that sends nothing.
//!
//! The route is asked of both stores: the SQL ones say SKIPPED without the databases.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ask, make_project, seeded};
use infr_resolve::WorkloadKey;
use infr_server::generate::evidence::Evidence;
use infr_server::generate::service::{EVERYTHING, PART, page, page_and_words};
use infr_server::projects::Project;
use infr_server::schema::{Page, Schemas, request_of};
use infr_server::store::{Registry, Store};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/generated")
}

fn read(name: &str) -> String {
    let path = dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

const CASES: [&str; 3] = ["backend", "counter", "unit"];

fn evidence(case: &str) -> Evidence {
    serde_json::from_str(&read(&format!("service-{case}.evidence.json"))).unwrap_or_else(|e| panic!("service-{case}.evidence.json: {e}"))
}

fn workload(case: &str) -> WorkloadKey {
    serde_json::from_str(&read(&format!("service-{case}.workload.json"))).unwrap()
}

fn text(doc: &Value) -> String {
    serde_json::to_string_pretty(doc).unwrap() + "\n"
}

fn made(case: &str) -> Value {
    page(&evidence(case), &workload(case))
}

fn golden(case: &str) -> Value {
    serde_json::from_str(&read(&format!("service-{case}.dashboard.json"))).unwrap()
}

/// The project a case's page is checked against: orchard's, under orchard.
fn project_of(e: &Evidence) -> Option<Project> {
    (e.project != EVERYTHING).then(|| Schemas::embedded().check_project(&read(&format!("{}-hour.project.json", e.project))).unwrap())
}

fn ids(doc: &Value) -> Vec<&str> {
    doc["panels"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect()
}

fn panel<'a>(doc: &'a Value, id: &str) -> &'a Value {
    doc["panels"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("no panel {id}"))
}

fn queries(doc: &Value) -> Vec<&Value> {
    let panels = doc["panels"].as_array().unwrap().iter().flat_map(|p| p["queries"].as_array().into_iter().flatten());
    panels.chain(doc["variables"].as_array().into_iter().flatten().map(|v| &v["query"])).collect()
}

// ---- The pages, from evidence. ----

#[test]
fn each_case_gives_its_page_byte_for_byte() {
    let bless = std::env::var("INFR_BLESS").is_ok_and(|v| v == "1");
    let mut differ = Vec::new();
    for case in CASES {
        let made = text(&made(case));
        if bless {
            std::fs::write(dir().join(format!("service-{case}.dashboard.json")), &made).unwrap();
        } else if made != read(&format!("service-{case}.dashboard.json")) {
            differ.push(case);
        }
    }
    assert!(differ.is_empty(), "these cases no longer give their page: {differ:?}. INFR_BLESS=1 writes them again");
}

#[test]
fn every_page_passes_the_servers_check() {
    for case in CASES {
        let e = evidence(case);
        let checked = Schemas::embedded().check_dashboard(&read(&format!("service-{case}.dashboard.json")), project_of(&e).as_ref());
        assert!(checked.is_ok(), "{case}: {checked:?}");
    }
}

#[test]
fn the_same_evidence_gives_the_same_bytes() {
    for case in CASES {
        assert_eq!(text(&made(case)), text(&made(case)), "{case}");
    }
}

#[test]
fn every_query_names_the_workload_and_no_part() {
    for case in CASES {
        let (doc, w) = (golden(case), workload(case));
        let named = serde_json::to_value(&w).unwrap();
        for q in queries(&doc) {
            assert!(q.get("part").is_none(), "{case}: {q}");
            let takes = ["app-series", "log-stats", "app-logs", "traces", "log-values", "workload-metrics"].contains(&q["kind"].as_str().unwrap());
            assert_eq!(q.get("workload"), takes.then_some(&named), "{case}: {q}");
        }
        // So the page is asked alike in every scope: it reads no variable but the request's trace.
        assert!(!text(&doc).contains("$route"), "{case}");
        for p in doc["panels"].as_array().unwrap() {
            assert!(p["queries"].as_array().map_or(0, Vec::len) <= 16, "{case}: {}", p["id"]);
        }
    }
}

#[test]
fn orchards_backend_is_the_landings_instruments_for_its_one_part_with_what_it_used_and_its_sources() {
    let doc = golden("backend");
    assert_eq!((doc["title"].as_str(), doc["project"].as_str()), (Some("backend"), Some("orchard")));
    // The landing's rules for the busiest part, and no drawing or tiles of one part.
    let mut on_grid: Vec<&str> = doc["panels"].as_array().unwrap().iter().filter(|p| p["drawer"] != true).map(|p| p["id"].as_str().unwrap()).collect();
    on_grid.sort_unstable();
    assert_eq!(on_grid, ["answered", "cpu", "failed", "failures", "latency", "logs", "memory", "people", "places", "requests", "route-latency", "routes", "slowest", "slowest-requests", "sources"]);
    // A count and a quantile are queries apart; the histogram's p95 is in its own unit.
    let latency = panel(&doc, "latency");
    assert_eq!(latency["options"]["figure"]["unit"], "s");
    assert_eq!(latency["queries"][0]["fn"], "quantile");
    assert_eq!(panel(&doc, "requests")["queries"][0]["fn"], "rate");
    // A slowest request's row opens its waterfall beside the board, in the drawer.
    assert_eq!(panel(&doc, "slowest-requests")["options"]["opens"], json!(["request"]));
    let request = panel(&doc, "request");
    assert_eq!((request["drawer"].as_bool(), request["type"].as_str(), request["queries"][0]["trace_id"].as_str()), (Some(true), Some("trace"), Some("$trace")));
    assert_eq!(doc["variables"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect::<Vec<_>>(), ["trace"]);
    // The route variable is left out, and said.
    let (_, said) = page_and_words(&evidence("backend"), &workload("backend"));
    assert_eq!(said, ["the variable route reads a label's values of every source with the metric's name, which no workload narrows: the panels read every route"]);
}

#[test]
fn the_kept_hours_backend_is_its_evidence_as_the_one_part() {
    let hour: Evidence = serde_json::from_str(&read("orchard-hour.evidence.json")).unwrap();
    let mut backend = hour.parts.iter().find(|p| p.id == "backend").unwrap().clone();
    backend.id = PART.into();
    let e = evidence("backend");
    assert_eq!((e.parts.as_slice(), e.k, e.from_ns, e.to_ns, e.project_version), (std::slice::from_ref(&backend), hour.k, hour.from_ns, hour.to_ns, hour.project_version));
}

#[test]
fn a_counter_alone_gives_requests_and_failures_and_a_silent_unit_its_cpu_memory_and_sources() {
    let counter = golden("counter");
    assert_eq!(ids(&counter), ["requests", "failed", "answered", "failures", "routes", "cpu", "memory", "sources"]);
    // Nothing timed: no latency is drawn.
    assert!(!ids(&counter).contains(&"latency"));
    let unit = golden("unit");
    assert_eq!(ids(&unit), ["cpu", "memory", "sources"]);
    // The width of the page is filled: each row ends at column 24.
    for doc in [&counter, &unit] {
        let mut rows: std::collections::BTreeMap<u64, u64> = std::collections::BTreeMap::new();
        for p in doc["panels"].as_array().unwrap().iter().filter(|p| p["drawer"] != true) {
            let end = rows.entry(p["grid"]["y"].as_u64().unwrap()).or_default();
            *end = (*end).max(p["grid"]["x"].as_u64().unwrap() + p["grid"]["w"].as_u64().unwrap());
        }
        assert!(rows.values().all(|end| *end == 24), "{rows:?}");
    }
    // Under everything the sources say their ties; under a project, their parts and why.
    assert_eq!(panel(&unit, "sources")["options"]["columns"][4]["field"], "tie");
    assert_eq!(panel(&golden("backend"), "sources")["options"]["columns"][4]["field"], "why");
}

#[test]
fn long_service_titles_keep_the_full_workload_key() {
    let mut key = workload("unit");
    for n in [200, 201] {
        key.name = "é".repeat(n);
        let doc = page(&evidence("unit"), &key);
        assert!(Schemas::embedded().check_dashboard(&text(&doc), None).is_ok(), "a workload name of {n} characters");
        assert_eq!(doc["title"].as_str().unwrap().chars().count(), 200);
        assert_eq!(panel(&doc, "cpu")["queries"][0]["workload"]["name"], key.name);
    }
}

#[test]
fn incomplete_evidence_still_makes_a_page_that_the_route_does_not_give() {
    // The route gives no document of evidence not read whole: page() itself is total.
    let mut e = evidence("unit");
    e.complete = false;
    assert_eq!(ids(&page(&e, &workload("unit"))), ["cpu", "memory", "sources"]);
}

// ---- The route. ----

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    infr_server::api::router(Arc::clone(store), tenant.into(), "t".into())
}

/// `seeded`'s backend, as the map of everything names it at V.
async fn backend_key(app: &Router, v: u64) -> String {
    let map = ask(app, "GET", &format!("/v1/graph?at={v}"), &[BEARER], "").await.json();
    let w = map["graph"]["workloads"].as_array().unwrap().iter().find(|w| w["key"]["name"] == "backend").unwrap_or_else(|| panic!("no backend: {map}"));
    let k = &w["key"];
    format!("{},{},{},{}", k["authority"].as_str().unwrap(), k["kind"].as_str().unwrap(), k["namespace"].as_str().unwrap(), k["name"].as_str().unwrap())
}

fn shop(key: &str) -> String {
    let [authority, kind, namespace, name]: [&str; 4] = key.splitn(4, ',').collect::<Vec<_>>().try_into().unwrap();
    json!({ "schema": "infrensic.project/1", "name": "shop", "title": "Shop", "parts": [{ "id": "backend", "workload": { "authority": authority, "kind": kind, "namespace": namespace, "name": name } }], "landing": "overview" }).to_string()
}

fn encoded(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn the_route<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seeded(&*store, tenant).await;
    let app = app(&store, tenant);
    let key = backend_key(&app, seed.v).await;
    let page_of = |rest: &str| format!("/v1/service?workload={}&from={}&to={}{rest}", encoded(&key), seed.from, seed.to);
    // Under everything: its page, checked, and the projects it is in: none yet.
    let a = ask(&app, "GET", &page_of(""), &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let said = a.json();
    assert!(said["evidence"]["complete"] == true, "{said}");
    assert_eq!((said["project"].clone(), said["problems"].clone(), said["in_projects"].clone()), (Value::Null, json!([]), json!([])));
    let doc = &said["document"];
    assert_eq!(doc["project"], EVERYTHING);
    assert!(ids(doc).ends_with(&["cpu", "memory", "sources"]), "{doc}");
    // Under a project of which it is a part: its version said, and the project named among those it is in.
    make_project(&app, &shop(&key)).await;
    let under = ask(&app, "GET", &page_of("&project=shop"), &[BEARER], "").await;
    assert_eq!(under.status, StatusCode::OK, "{}", under.text);
    let under = under.json();
    assert_eq!(under["project"], json!({ "name": "shop", "version": 1 }));
    let destination = serde_json::from_str::<Value>(&shop(&key)).unwrap()["parts"][0]["workload"].clone();
    let membership = json!([{ "name": "shop", "version": 1, "part": "backend", "workload": destination }]);
    assert_eq!(under["in_projects"], membership);
    assert_eq!((under["document"]["project"].as_str(), under["problems"].clone()), (Some("shop"), json!([])));
    assert_eq!(ask(&app, "GET", &page_of(""), &[BEARER], "").await.json()["in_projects"], membership);

    // A service page makes a CPU panel. A generated landing can keep one across regeneration.
    let schemas = Schemas::embedded();
    let p = schemas.check_project(&shop(&key)).unwrap();
    let k = under["k"].as_u64().unwrap();
    let read = ask(&app, "GET", &format!("/v1/projects/shop/generated?from={}&to={}&k={k}", seed.from, seed.to), &[BEARER], "").await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text);
    let seen = serde_json::from_value(read.json()["evidence"].clone()).unwrap();
    let kept = json!({ "panels": [panel(&under["document"], "cpu")] });
    let landing = infr_server::generate::write::landing(&seen, &p, Some(&kept)).unwrap();
    for doc in [&under["document"], &landing] {
        let query = &panel(doc, "cpu")["queries"][0];
        assert_eq!(query["kind"], "workload-metrics");
        let page = Page { from: seed.from, to: seed.to, v: seed.v, k, step_s: None, over_time: true, project: Some(doc["project"].as_str().unwrap().into()), project_version: under["project"]["version"].as_u64() };
        let uri = request_of(schemas.binding(doc["schema"].as_str().unwrap(), "workload-metrics").unwrap(), query, &page).unwrap();
        let a = ask(&app, "GET", &uri, &[BEARER], "").await;
        assert_eq!(a.status, StatusCode::OK, "{uri}: {}", a.text);
        let metrics = a.json();
        assert_eq!(metrics["project"], under["project"]);
        assert_eq!(metrics["members_at"], seed.v);
        assert_eq!(metrics["k"], k);
        assert_eq!(metrics["workload"], destination);
        assert_eq!(metrics["charts"][0]["label"], seed.first_pod_slice);
    }
}

#[tokio::test]
async fn the_route_reads_the_page_under_everything_and_under_a_project() {
    the_route(Arc::new(MemoryStore::default()), &tenant("t-service")).await;
}

#[tokio::test]
async fn sql_the_route_reads_the_page_under_everything_and_under_a_project() {
    let Some(store) = common::sql_store().await else { return };
    the_route(Arc::new(store), &tenant("t-service")).await;
}

/// Under everything the map has no cluster, so backend is keyed by its host there. Orchard names
/// it by its cluster lab, which holds the host: backend is orchard's part. `own` names it by the
/// host but puts the host in its cluster lab, so its own map keys backend by lab and holds no
/// part by the host: backend is not `own`'s.
async fn in_projects_by_cluster<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seeded(&*store, tenant).await;
    let app = app(&store, tenant);
    let key = backend_key(&app, seed.v).await;
    assert!(key.starts_with("host:"), "{key}");
    let lab = json!([{ "name": "lab", "producers": [seed.host.to_string()] }]);
    let backend = |authority: &str| json!([{ "id": "backend", "workload": { "authority": authority, "kind": "K8s", "namespace": "shop", "name": "backend" } }]);
    let project = |name: &str, parts: Value| json!({ "schema": "infrensic.project/1", "name": name, "title": name, "clusters": lab, "parts": parts, "landing": "overview" }).to_string();
    make_project(&app, &project("orchard", backend("cluster:lab"))).await;
    make_project(&app, &project("own", backend(&format!("host:{}", seed.host)))).await;
    let a = ask(&app, "GET", &format!("/v1/service?workload={}&from={}&to={}", encoded(&key), seed.from, seed.to), &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json()["in_projects"], json!([{ "name": "orchard", "version": 1, "part": "backend", "workload": backend("cluster:lab")[0]["workload"] }]), "{}", a.text);
}

#[tokio::test]
async fn a_workload_is_in_a_project_whose_own_map_keys_it_as_its_part() {
    in_projects_by_cluster(Arc::new(MemoryStore::default()), &tenant("t-in-projects")).await;
}

#[tokio::test]
async fn sql_a_workload_is_in_a_project_whose_own_map_keys_it_as_its_part() {
    let Some(store) = common::sql_store().await else { return };
    in_projects_by_cluster(Arc::new(store), &tenant("t-in-projects")).await;
}

async fn destinations<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    let h1 = common::pod_host(&*store, tenant, 1, "api-1", "api", 'a').await;
    let before_two = store.published(tenant).await.unwrap();
    let h2 = common::pod_host(&*store, tenant, 2, "api-2", "api", 'b').await;
    let key = |authority: String| json!({ "authority": authority, "kind": "K8s", "namespace": "shop", "name": "api" });
    let (one, two, clustered) = (key(format!("host:{h1}")), key(format!("host:{h2}")), key("cluster:c".into()));
    for (name, clusters, parts) in [
        ("c", json!([{ "name": "c", "producers": [h1.to_string(), h2.to_string()] }]), json!([{ "id": "api", "workload": clustered }])),
        ("p", json!([]), json!([{ "id": "one", "workload": one }, { "id": "two", "workload": two }])),
    ] {
        make_project(&app, &json!({ "schema": "infrensic.project/1", "name": name, "title": name, "clusters": clusters, "parts": parts, "landing": "overview" }).to_string()).await;
    }
    let query = format!("from={}&to={}", common::wall(0), common::wall(120));
    let page = ask(&app, "GET", &format!("/v1/service?{query}&project=c&workload=cluster:c,K8s,shop,api"), &[BEARER], "").await.json();
    let entry = |name: &str, part: &str, workload: &Value| json!({ "name":name, "part":part, "version":1, "workload":workload });
    assert_eq!(page["in_projects"], json!([entry("c","api",&clustered), entry("p","one",&one), entry("p","two",&two)]));
    assert_eq!(page["in_everything"], json!([one, two]));
    // H2's key reaches the whole cluster part, but only once a member on H2 is known.
    for route in ["service", "metrics"] {
        let uri = |authority: &str| {
            let key = match route {
                "service" => format!("workload={authority},K8s,shop,api"),
                _ => format!("authority={authority}&kind=K8s&namespace=shop&name=api"),
            };
            format!("/v1/{route}?{query}&project=c&project_version=1&{key}")
        };
        let expected = ask(&app, "GET", &uri("cluster:c"), &[BEARER], "").await;
        assert_eq!(expected.status, StatusCode::OK, "{}", expected.text);
        let alias = uri(&format!("host:{h2}"));
        let got = ask(&app, "GET", &alias, &[BEARER], "").await;
        assert_eq!(got.status, StatusCode::OK, "{alias}: {}", got.text);
        assert_eq!(got.json(), expected.json(), "{alias}");
        let missing = ask(&app, "GET", &format!("{alias}&k={before_two}"), &[BEARER], "").await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{alias} at K {before_two}: {}", missing.text);
        assert_eq!(missing.json()["error"], "api is not a part of project c at version 1: open it in Everything");
    }
    let page = ask(&app, "GET", &format!("/v1/service?{query}&workload=host:{h2},K8s,shop,api"), &[BEARER], "").await.json();
    assert_eq!(page["in_projects"], json!([entry("c","api",&clustered), entry("p","two",&two)]));
    assert_eq!(page["in_everything"], json!([two]));
}

#[tokio::test]
async fn service_membership_names_every_destination_key() {
    destinations(Arc::new(MemoryStore::default()), &tenant("t-dest")).await;
}

#[tokio::test]
async fn sql_service_membership_names_every_destination_key() {
    let Some(store) = common::sql_store().await else { return };
    destinations(Arc::new(store), &tenant("t-dest")).await;
}

async fn not_a_part<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seeded(&*store, tenant).await;
    let app = app(&store, tenant);
    let key = backend_key(&app, seed.v).await;
    // A project whose one part is another workload: backend is not its part.
    make_project(&app, &shop(&key.replace(",backend", ",frontend"))).await;
    let page = ask(&app, "GET", &format!("/v1/service?workload={}&from={}&to={}&project=shop", encoded(&key), seed.from, seed.to), &[BEARER], "").await;
    assert_eq!(page.status, StatusCode::NOT_FOUND, "{}", page.text);
    assert_eq!(page.json()["error"], "backend is not a part of project shop at version 1: open it in Everything");
    // In /v1/workload's words, to the letter.
    let [authority, kind, namespace, name]: [&str; 4] = key.splitn(4, ',').collect::<Vec<_>>().try_into().unwrap();
    let workload = ask(&app, "GET", &format!("/v1/workload?at={}&authority={}&kind={kind}&namespace={namespace}&name={name}&project=shop", seed.v, encoded(authority)), &[BEARER], "").await;
    assert_eq!((workload.status, workload.json()["error"].clone()), (StatusCode::NOT_FOUND, page.json()["error"].clone()));
}

#[tokio::test]
async fn a_workload_that_is_not_a_part_under_a_project_is_404() {
    not_a_part(Arc::new(MemoryStore::default()), &tenant("t-not-part")).await;
}

#[tokio::test]
async fn sql_a_workload_that_is_not_a_part_under_a_project_is_404() {
    let Some(store) = common::sql_store().await else { return };
    not_a_part(Arc::new(store), &tenant("t-not-part")).await;
}

async fn held<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let seed = seeded(&*store, tenant).await;
    let app = app(&store, tenant);
    let key = backend_key(&app, seed.v).await;
    let k = ask(&app, "GET", "/v1/now", &[BEARER], "").await.json()["k"].as_u64().unwrap();
    let uri = format!("/v1/service?workload={}&from={}&to={}&k={k}", encoded(&key), seed.from, seed.to);
    let first = ask(&app, "GET", &uri, &[BEARER], "").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text);
    // More of backend's lines arrive, inside the range, after K: the held page is the same text.
    let resource = [("service.name", "web"), ("k8s.namespace.name", "shop"), ("k8s.pod.name", "backend-1")];
    let lines: Vec<(u64, Vec<(&str, &str)>)> = (0..40).map(|i| (seed.from + (50 + i) * 1_000_000_000, vec![("route", "/a")])).collect();
    common::send(&*store, &seed.sender, infr_server::otlp::Signal::Logs, common::lines_request(&resource, &lines)).await;
    let again = ask(&app, "GET", &uri, &[BEARER], "").await;
    assert_eq!(again.text, first.text, "a held K gives the same page");
    // Following, the lines are read: 47, which are no longer idle, and make a page with its lines.
    let now = ask(&app, "GET", &format!("/v1/service?workload={}&from={}&to={}", encoded(&key), seed.from, seed.to), &[BEARER], "").await.json();
    assert_eq!(now["evidence"]["parts"][0]["logs"]["lines"], 47, "{}", now["evidence"]);
    assert!(ids(&now["document"]).contains(&"logs"), "{}", now["document"]);
}

#[tokio::test]
async fn a_held_k_gives_the_same_text() {
    held(Arc::new(MemoryStore::default()), &tenant("t-held")).await;
}

#[tokio::test]
async fn sql_a_held_k_gives_the_same_text() {
    let Some(store) = common::sql_store().await else { return };
    held(Arc::new(store), &tenant("t-held")).await;
}
