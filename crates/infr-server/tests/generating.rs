//! Writing landings: the generator at a project's creation and on
//! `POST /v1/projects/{name}/generate`, on the memory store, and on the real store where the
//! databases are configured.
//!
//! The landing is the generator's while its current version's author is `infrensic`. A version by
//! anyone else, a restore included, makes it the owner's for good. Every write names the version
//! examined, so an owner's edit let in between the examining and the saving wins: `Held`, a store
//! that holds the generator's save until the test lets it go, lets one in.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ask, send, sender_of, wall};
use infr_model::v2::Id128;
use infr_resolve::window::{Marks, Range};
use infr_resolve::{Rules, Stored};
use infr_server::otlp::Signal;
use infr_server::store::*;
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

fn tenant(name: &str) -> String {
    format!("{name}-{}", query_id())
}

/// A router over the store: a server of its own, with no run remembered.
fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    infr_server::api::router(Arc::clone(store), tenant.into(), "t".into())
}

// ---- A store that holds the generator's save, or fails it. ----

/// A save held: `reached` when the generator's save arrives, which waits for `go`.
struct Gate {
    reached: tokio::sync::Notify,
    go: tokio::sync::Semaphore,
}

/// One read of pg_up never answers. The test can move the clock once the other metric has answered.
#[derive(Default)]
struct SlowMetrics {
    stalled: tokio::sync::Notify,
    answered: tokio::sync::Notify,
}

/// A store as it is, but for the generator's next save of a dashboard: held at a gate until the
/// test lets it go, or failed as a database that does not answer.
struct Held<S> {
    inner: S,
    gate: std::sync::Mutex<Option<Arc<Gate>>>,
    fail: AtomicBool,
    slow_metrics: Option<SlowMetrics>,
}

impl Gate {
    /// Waits for the generator's save to arrive: it fails, rather than waiting for ever, when none does.
    async fn reached(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(10), self.reached.notified()).await.expect("the generator's save arrives at the gate");
    }
}

impl<S> Held<S> {
    fn new(inner: S) -> Held<S> {
        Held { inner, gate: Default::default(), fail: AtomicBool::new(false), slow_metrics: None }
    }

    /// Holds the generator's next save of a dashboard.
    fn hold(&self) -> Arc<Gate> {
        let gate = Arc::new(Gate { reached: tokio::sync::Notify::new(), go: tokio::sync::Semaphore::new(0) });
        *self.gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    /// Fails the generator's next save of a dashboard.
    fn fail_next(&self) {
        self.fail.store(true, Ordering::SeqCst);
    }
}

impl<S: Documents> Documents for Held<S> {
    async fn doc_put(&self, tenant: &str, key: &DocKey, base: Base, text: &str, info: &HeadInfo, guard: &Guard, change: &Change) -> Result<Put, StoreError> {
        if key.kind == DocKind::Dashboard && change.author == STARTER_AUTHOR {
            if self.fail.swap(false, Ordering::SeqCst) {
                return Err(StoreError::Unavailable("held: the generator's save fails".into()));
            }
            let gate = self.gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.reached.notify_one();
                gate.go.acquire().await.unwrap().forget();
            }
        }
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

impl<S: Registry> Registry for Held<S> {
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

impl<S: Store> Store for Held<S> {
    async fn stored_runs(&self, tenant: &str, stream: Stream, producer: Id128, epoch: Id128, first: u64, last: u64) -> Result<Vec<(u64, u64)>, StoreError> {
        self.inner.stored_runs(tenant, stream, producer, epoch, first, last).await
    }
    async fn reserve(&self, tenant: &str, n: u64, intent: &Intent) -> Result<u64, StoreError> {
        self.inner.reserve(tenant, n, intent).await
    }
    async fn reserve_app(&self, tenant: &str, intent: &Intent, pending: &infr_server::enrich::Tally) -> Result<u64, StoreError> {
        self.inner.reserve_app(tenant, intent, pending).await
    }
    async fn enrich_counts(&self, tenant: &str) -> Result<infr_server::enrich::Tally, StoreError> {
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
    async fn insert_app(&self, tenant: &str, query_id: &str, sender: &Sender, seq: u64, k: u64, received_ns: u64, rows: &infr_server::otlp::AppRows) -> Result<(), StoreError> {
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
    async fn app_metric_names(&self, tenant: &str, from_ns: u64, to_ns: u64, k: u64, sources: Option<&[infr_server::store::SourceKey]>) -> Result<Result<Vec<MetricName>, String>, StoreError> {
        self.inner.app_metric_names(tenant, from_ns, to_ns, k, sources).await
    }
    async fn read_points(&self, tenant: &str, q: &PointsRead) -> Result<Result<Vec<infr_server::app_metrics::Stream>, String>, StoreError> {
        if let Some(slow) = &self.slow_metrics {
            if q.names.iter().any(|form| form.name == "pg_up") {
                slow.stalled.notify_one();
                return std::future::pending().await;
            }
            let answer = self.inner.read_points(tenant, q).await;
            slow.answered.notify_one();
            return answer;
        }
        self.inner.read_points(tenant, q).await
    }
    async fn read_logs(&self, tenant: &str, q: &infr_server::app_logs::LogsRead) -> Result<Result<Vec<infr_server::app_logs::LogLine>, String>, StoreError> {
        self.inner.read_logs(tenant, q).await
    }
    async fn log_stats(&self, tenant: &str, q: &infr_server::app_logs::StatsRead) -> Result<Result<infr_server::app_logs::Stats, String>, StoreError> {
        self.inner.log_stats(tenant, q).await
    }
    async fn log_values(&self, tenant: &str, q: &infr_server::app_logs::ValuesRead) -> Result<Result<infr_server::app_logs::Values, String>, StoreError> {
        self.inner.log_values(tenant, q).await
    }
    async fn read_traces(&self, tenant: &str, q: &infr_server::app_logs::TracesRead) -> Result<Result<infr_server::app_logs::Traces, String>, StoreError> {
        self.inner.read_traces(tenant, q).await
    }
    async fn read_trace(&self, tenant: &str, q: &infr_server::app_logs::TraceRead) -> Result<Result<Vec<infr_server::app_logs::SpanLine>, String>, StoreError> {
        self.inner.read_trace(tenant, q).await
    }
    async fn read_app(&self, tenant: &str, stream: Stream, k: u64, from_ns: u64, to_ns: u64) -> Result<infr_server::otlp::AppRows, StoreError> {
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

// ---- What the tests send, and read back. ----

/// The shop: one part, `api`, from the shop's token, and `pg`, a source of any sender.
const SHOP: &str = r#"{ "schema": "infrensic.project/1", "name": "shop", "title": "Shop", "parts": [
  { "id": "api", "source": { "service.name": "api" } },
  { "id": "pg", "source": { "service.name": "postgres" }, "from_any_sender": true } ], "landing": "overview" }"#;

fn shop_named(name: &str) -> String {
    SHOP.replace("\"shop\"", &format!("\"{name}\""))
}

/// The window the shop's telemetry is sent in: the test hosts' five minutes.
fn window() -> String {
    format!("from={}&to={}", wall(0), wall(300))
}

/// E1, by the shop's token: `http_server_requests_total` of /api/orders rising by 20, /api/items
/// by 10 and /healthz by 5, from 40 s.
async fn e1<S: Store>(store: &S, sender: &Sender) {
    let api = [("service.name", "api")];
    for (route, n) in [("/api/orders", 20u64), ("/api/items", 10), ("/healthz", 5)] {
        let points: Vec<(u64, f64)> = (0..=n).map(|i| (wall(40 + i * 5), i as f64)).collect();
        send(store, sender, Signal::Metrics, common::counter_request(&api, "http_server_requests_total", &[("http.route", route), ("http.response.status_code", "200")], wall(30), &points)).await;
    }
}

/// E2's addition: `http_server_request_duration_seconds`, 100 observations from 40 s to 200 s.
async fn e2<S: Store>(store: &S, sender: &Sender) {
    let api = [("service.name", "api")];
    send(store, sender, Signal::Metrics, common::histogram_request(&api, "http_server_request_duration_seconds", &common::BOUNDS, wall(30), &[(wall(40), vec![0; 6]), (wall(200), vec![0, 95, 5, 0, 0, 0]), (wall(295), vec![0, 96, 6, 0, 0, 0])])).await;
}

/// Twelve lines of postgres, from a sender of no project, a minute ago: in the hour before V at
/// a project's creation, and seen through its source of any sender.
async fn pg_now<S: Store + Registry>(store: &S, tenant: &str) {
    let loose = sender_of(store, tenant, "loose", 0x8801, "", None).await;
    let now = infr_server::otlp_http::now_ns();
    let lines: Vec<(u64, Vec<(&str, &str)>)> = (0..12).map(|i| (now - 60_000_000_000 + i * 1_000_000_000, vec![])).collect();
    send(store, &loose, Signal::Logs, common::lines_request(&[("service.name", "postgres")], &lines)).await;
}

/// Makes a project as an owner would, and gives the 201's body.
async fn made(app: &Router, text: &str) -> Value {
    let name = serde_json::from_str::<Value>(text).unwrap()["name"].as_str().unwrap().to_string();
    let a = ask(app, "PUT", &format!("/v1/projects/{name}"), &[BEARER, ("if-none-match", "*")], text).await;
    assert_eq!(a.status, StatusCode::CREATED, "{name}: {}", a.text);
    a.json()
}

/// `POST …/generate` with this query: its status and body.
async fn generate(app: &Router, project: &str, query: &str) -> (StatusCode, Value) {
    let a = ask(app, "POST", &format!("/v1/projects/{project}/generate?{query}"), &[BEARER], "").await;
    (a.status, a.json())
}

async fn state(app: &Router, project: &str) -> Value {
    let a = ask(app, "GET", &format!("/v1/projects/{project}/state"), &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    a.json()
}

/// The landing's versions, oldest first, as `(version, author, note)`.
async fn history(app: &Router, project: &str) -> Vec<(u64, String, String)> {
    let a = ask(app, "GET", &format!("/v1/projects/{project}/dashboards/overview/versions"), &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let mut rows: Vec<(u64, String, String)> = a.json()["versions"].as_array().unwrap().iter().map(|v| (v["version"].as_u64().unwrap(), v["author"].as_str().unwrap().to_string(), v["note"].as_str().unwrap().to_string())).collect();
    rows.reverse();
    rows
}

/// A version of the landing: its text, and its document.
async fn landing(app: &Router, project: &str, version: u64) -> (String, Value) {
    let a = ask(app, "GET", &format!("/v1/projects/{project}/dashboards/overview?version={version}"), &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let doc = a.json();
    (a.text, doc)
}

fn ids(doc: &Value) -> Vec<String> {
    doc["panels"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect()
}

/// A run's answer as a later call is given it: the same, and not this call's write.
fn by_another(answer: &Value) -> Value {
    let mut answer = answer.clone();
    answer["made_by_this_call"] = json!(false);
    answer
}

/// The note of a version the generator wrote from evidence read at K `k`.
fn note_at(k: &Value) -> String {
    format!("made from what the project sent, at K {}", k.as_u64().unwrap())
}

async fn unanswered_panel<S: Store + Registry>(inner: S) {
    let store = Arc::new(Held { slow_metrics: Some(SlowMetrics::default()), ..Held::new(inner) });
    let t = tenant("t-slow-check");
    let app = app(&store, &t);
    made(&app, SHOP).await;
    let own = sender_of(&*store, &t, "shop-in", 0x8001, "", Some("shop")).await;
    for name in ["pg_database_size_bytes", "pg_up"] {
        send(&*store, &own, Signal::Metrics, common::gauge_request(&[("service.name", "api")], name, &[(wall(295), 1.)])).await;
    }
    let mut run = tokio::spawn({
        let app = app.clone();
        async move { generate(&app, "shop", &window()).await }
    });
    let slow = store.slow_metrics.as_ref().unwrap();
    tokio::select! {
        _ = async { tokio::join!(slow.stalled.notified(), slow.answered.notified()); } => {}
        result = &mut run => panic!("generation ended before both checks: {result:?}"),
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(20)).await;
    tokio::time::resume();
    let (status, body) = run.await.unwrap();
    assert_eq!((status, body["version"].as_u64()), (StatusCode::OK, Some(2)), "{body}");
    assert!(body["left_out"].as_array().unwrap().contains(&json!("left out: database-up, its check did not answer within 20 s")), "{body}");
    let (_, doc) = landing(&app, "shop", 2).await;
    assert!(ids(&doc).contains(&"database-size".into()), "{doc}");
    assert!(!ids(&doc).contains(&"database-up".into()), "{doc}");
}

#[tokio::test]
async fn an_unanswered_panel_is_named_and_the_others_are_written() {
    unanswered_panel(MemoryStore::default()).await;
}

#[tokio::test]
async fn sql_an_unanswered_panel_is_named_and_the_others_are_written() {
    let Some(store) = common::sql_store().await else { return };
    unanswered_panel(store).await;
}

// ---- At creation. ----

async fn at_creation<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    // With evidence: postgres's lines of the last minute, through the source of any sender.
    pg_now(&*store, tenant).await;
    let answer = made(&app, SHOP).await;
    assert_eq!((answer["version"].as_u64(), answer["starter"].as_str()), (Some(1), Some("overview")), "{answer}");
    let generated = &answer["generated"];
    assert_eq!(generated["version"].as_u64(), Some(2), "the generator wrote on the starter: {answer}");
    let rows = history(&app, "shop").await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0].1.as_str(), rows[0].2.as_str()), ("infrensic", "made with the project"));
    assert_eq!(rows[1].1, "infrensic", "{rows:?}");
    assert!(rows[1].2.starts_with("made from what the project sent, at K "), "{rows:?}");
    let (_, doc) = landing(&app, "shop", 2).await;
    assert_eq!(generated["panels"].as_u64(), Some(ids(&doc).len() as u64), "{generated} {doc}");
    assert!(!ids(&doc).is_empty(), "{doc}");
    let s = state(&app, "shop").await;
    assert_eq!(s["starter"], json!({ "slug": "overview", "version": 2, "made": "from evidence" }), "{s}");
    // The new board's first call, asked no window within a minute, is given creation's answer:
    // nothing is read again.
    let (status, body) = generate(&app, "shop", "").await;
    assert_eq!((status, body["version"].as_u64(), body["made"].as_str(), body["panels"].as_u64(), body.get("unchanged")), (StatusCode::OK, Some(2), Some("from evidence"), generated["panels"].as_u64(), None), "{body}");
    assert_eq!(history(&app, "shop").await.len(), 2);

    // With none: nothing in the hour before V, so the starter stays, and the answer says why.
    let answer = made(&app, &json!({ "schema": "infrensic.project/1", "name": "empty", "title": "Empty", "parts": [{ "id": "web", "source": { "service.name": "web" } }], "landing": "overview" }).to_string()).await;
    assert_eq!(answer["generated"], json!({ "none": "nothing the project sent in the window read makes a panel: the landing is kept as it is" }), "{answer}");
    assert_eq!(history(&app, "empty").await.len(), 1);
    let s = state(&app, "empty").await;
    assert_eq!(s["starter"], json!({ "slug": "overview", "version": 1, "made": "with the project" }), "{s}");
}

#[tokio::test]
async fn made_with_evidence_is_version_2_by_infrensic_and_with_none_the_starter_stays() {
    at_creation(Arc::new(MemoryStore::default()), &tenant("t-made")).await;
}

#[tokio::test]
async fn sql_made_with_evidence_is_version_2_by_infrensic_and_with_none_the_starter_stays() {
    let Some(store) = common::sql_store().await else { return };
    at_creation(Arc::new(store), &tenant("t-made")).await;
}

async fn creation_never_fails<S: Store + Registry>(store: Arc<Held<S>>, tenant: &str) {
    let app = app(&store, tenant);
    pg_now(&*store, tenant).await;
    // The generator's save fails: the project is made, with its starter, and the answer says why.
    store.fail_next();
    let answer = made(&app, SHOP).await;
    assert_eq!(answer["version"].as_u64(), Some(1), "{answer}");
    assert_eq!(answer["generated"], json!({ "none": "the database could not answer this question now: it is asked again at the next refresh" }), "{answer}");
    assert_eq!(history(&app, "shop").await.len(), 1);
    assert_eq!(state(&app, "shop").await["starter"]["made"], "with the project");
    // And a later run writes it.
    let (status, body) = generate(&app, "shop", "").await;
    assert_eq!((status, body["version"].as_u64()), (StatusCode::OK, Some(2)), "{body}");
}

#[tokio::test]
async fn creation_never_fails_because_of_the_generator() {
    creation_never_fails(Arc::new(Held::new(MemoryStore::default())), &tenant("t-never")).await;
}

#[tokio::test]
async fn sql_creation_never_fails_because_of_the_generator() {
    let Some(store) = common::sql_store().await else { return };
    creation_never_fails(Arc::new(Held::new(store)), &tenant("t-never")).await;
}

#[tokio::test]
async fn creations_run_ends_within_its_ten_seconds_when_the_request_is_dropped() {
    // The generator's save at creation is held, and the request that made the project is dropped
    // meanwhile: the run still ends at its deadline, and writes nothing after it.
    let store = Arc::new(Held::new(MemoryStore::default()));
    let t = tenant("t-dropped");
    let app = app(&store, &t);
    pg_now(&*store, &t).await;
    let gate = store.hold();
    let making = tokio::spawn({
        let app = app.clone();
        async move { ask(&app, "PUT", "/v1/projects/shop", &[BEARER, ("if-none-match", "*")], SHOP).await }
    });
    gate.reached().await;
    // Parallel readers share the store question semaphore. Freeze time only once the save waits.
    tokio::time::pause();
    making.abort();
    tokio::time::sleep(infr_server::api_projects::AT_CREATION + std::time::Duration::from_secs(1)).await;
    gate.go.add_permits(1);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let rows = history(&app, "shop").await;
    assert_eq!(rows.len(), 1, "nothing is written past the deadline: {rows:?}");
    // And a run asked afterwards writes it. On the real clock: a paused one jumps to the reading's
    // own deadline whenever the run waits on anything that is not a timer.
    tokio::time::resume();
    let (status, body) = generate(&app, "shop", "").await;
    assert_eq!((status, body["version"].as_u64()), (StatusCode::OK, Some(2)), "{body}");
}

// ---- An owner's edit, and a restore. ----

async fn owners_edit<S: Store + Registry>(store: Arc<Held<S>>, tenant: &str) {
    let app = app(&store, tenant);
    made(&app, SHOP).await;
    let own = sender_of(&*store, tenant, "shop-in", 0x8001, "", Some("shop")).await;
    e1(&*store, &own).await;

    // The generator examines version 1 and reads; its save is held, and the owner saves meanwhile.
    let gate = store.hold();
    let run = tokio::spawn({
        let app = app.clone();
        async move { generate(&app, "shop", &window()).await }
    });
    gate.reached().await;
    let owners = serde_json::to_string_pretty(&json!({ "schema": "infrensic.dashboard/1", "title": "The owner's", "project": "shop", "time": { "default": "1h" }, "panels": [] })).unwrap() + "\n";
    let put = ask(&app, "PUT", "/v1/projects/shop/dashboards/overview", &[BEARER, ("if-match", "\"1\"")], owners.clone()).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
    gate.go.add_permits(1);
    let (status, body) = run.await.unwrap();
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["error"], "the landing overview moved from version 1 to version 2 while the generator read what the project sent: an edit won the race, and the generator wrote nothing", "{body}");
    assert_eq!(body["current"], 2);
    // The owner's version is kept, and is the head.
    let rows = history(&app, "shop").await;
    assert_eq!(rows.iter().map(|r| (r.0, r.1.as_str())).collect::<Vec<_>>(), [(1, "infrensic"), (2, "owner")], "{rows:?}");
    assert_eq!(landing(&app, "shop", 2).await.0, owners);
    assert_eq!(state(&app, "shop").await["starter"], Value::Null, "the owner's for good");
    // A later run is refused, whatever it is asked.
    for query in [window(), String::new()] {
        let (status, body) = generate(&app, "shop", &query).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "the landing is the owner's since version 2: the generator does not change it", "{body}");
    }
    assert_eq!(history(&app, "shop").await.len(), 2);

    // A restore of version 1, the starter, by the owner: the owner's.
    made(&app, &shop_named("bench")).await;
    let bench = sender_of(&*store, tenant, "bench-in", 0x8002, "", Some("bench")).await;
    e1(&*store, &bench).await;
    let (status, body) = generate(&app, "bench", &window()).await;
    assert_eq!((status, body["version"].as_u64()), (StatusCode::OK, Some(2)), "{body}");
    let restore = ask(&app, "POST", "/v1/projects/bench/dashboards/overview/versions/1/restore", &[BEARER, ("if-match", "\"2\"")], "").await;
    assert_eq!(restore.status, StatusCode::OK, "{}", restore.text);
    assert_eq!(restore.json()["version"], 3);
    assert_eq!(state(&app, "bench").await["starter"], Value::Null, "a restore by the owner is the owner's: {}", restore.text);
    let (status, body) = generate(&app, "bench", &window()).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("the landing is the owner's since version 3: the generator does not change it")), "{body}");
    assert_eq!(history(&app, "bench").await.len(), 3);
}

#[tokio::test]
async fn an_owners_put_between_the_examining_and_the_saving_is_kept() {
    owners_edit(Arc::new(Held::new(MemoryStore::default())), &tenant("t-owner")).await;
}

#[tokio::test]
async fn sql_an_owners_put_between_the_examining_and_the_saving_is_kept() {
    let Some(store) = common::sql_store().await else { return };
    owners_edit(Arc::new(Held::new(store)), &tenant("t-owner")).await;
}

// ---- Afterwards: the union, unchanged, and one run at a time. ----

async fn union<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    made(&app, SHOP).await;
    let own = sender_of(&*store, tenant, "shop-in", 0x8003, "", Some("shop")).await;
    e1(&*store, &own).await;
    let (status, first) = generate(&app, "shop", &window()).await;
    assert_eq!((status, first["version"].as_u64(), first["landing"].as_str(), first["made"].as_str()), (StatusCode::OK, Some(2), Some("overview"), Some("from evidence")), "{first}");
    assert_eq!(first["made_by_this_call"], true, "{first}");
    assert_eq!((first["from"].as_u64(), first["to"].as_u64()), (Some(wall(0)), Some(wall(300))));
    let (_, v2) = landing(&app, "shop", 2).await;
    assert_eq!(first["panels"].as_u64(), Some(ids(&v2).len() as u64));
    let rows = history(&app, "shop").await;
    assert_eq!(rows[1].1, "infrensic");
    assert!(rows[1].2.starts_with(&note_at(&first["k"])) && rows[1].2.contains("default 15m") && rows[1].2.contains("No HTTP error panel"), "{rows:?}");

    // E2: a new histogram. Asked the same on the same server within a minute, the last answer.
    e2(&*store, &own).await;
    let (status, again) = generate(&app, "shop", &window()).await;
    assert_eq!((status, &again), (StatusCode::OK, &by_another(&first)), "within a minute, the last run's answer, as another call's write");
    assert_eq!(history(&app, "shop").await.len(), 2, "and nothing more is written");

    // On a server started again: version 3, the union, with latency.
    let app = self::app(&store, tenant);
    let (status, second) = generate(&app, "shop", &window()).await;
    assert_eq!((status, second["version"].as_u64()), (StatusCode::OK, Some(3)), "{second}");
    assert!(second["k"].as_u64() > first["k"].as_u64(), "{second}");
    let (_, v3) = landing(&app, "shop", 3).await;
    let (before, after) = (ids(&v2), ids(&v3));
    assert!(before.iter().all(|id| after.contains(id)), "a panel the generator made is kept: {before:?} {after:?}");
    let added: Vec<&String> = after.iter().filter(|id| !before.contains(id)).collect();
    assert_eq!(added, ["flow", "latency"], "the new percentile also gives the drawing a figure at V");
    assert_eq!(state(&app, "shop").await["starter"], json!({ "slug": "overview", "version": 3, "made": "from evidence" }));

    // E2 again, on another server: unchanged, and nothing is written.
    let app = self::app(&store, tenant);
    let (status, third) = generate(&app, "shop", &window()).await;
    assert_eq!((status, third["version"].as_u64(), third["unchanged"].as_bool(), third["made_by_this_call"].as_bool()), (StatusCode::OK, Some(3), Some(true), Some(false)), "{third}");
    assert_eq!(history(&app, "shop").await.len(), 3);
}

#[tokio::test]
async fn e1_then_e2_gives_the_union_and_e2_again_gives_unchanged() {
    union(Arc::new(MemoryStore::default()), &tenant("t-union")).await;
}

#[tokio::test]
async fn sql_e1_then_e2_gives_the_union_and_e2_again_gives_unchanged() {
    let Some(store) = common::sql_store().await else { return };
    union(Arc::new(store), &tenant("t-union")).await;
}

async fn at_once<S: Store + Registry>(store: Arc<Held<S>>, tenant: &str) {
    let app = app(&store, tenant);
    made(&app, SHOP).await;
    let own = sender_of(&*store, tenant, "shop-in", 0x8004, "", Some("shop")).await;
    e1(&*store, &own).await;
    // The first run's save is held; the second POST, sent meanwhile, waits for it.
    let gate = store.hold();
    let post = |app: Router| tokio::spawn(async move { generate(&app, "shop", &window()).await });
    let a = post(app.clone());
    gate.reached().await;
    let b = post(app.clone());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!b.is_finished(), "one run for each project at a time");
    gate.go.add_permits(1);
    let ((sa, a), (sb, b)) = (a.await.unwrap(), b.await.unwrap());
    assert_eq!((sa, a["version"].as_u64()), (StatusCode::OK, Some(2)), "{a}");
    assert_eq!(a["made_by_this_call"], true, "{a}");
    assert_eq!((sb, &b), (StatusCode::OK, &by_another(&a)), "the second is given the first's answer, as the first's write");
    assert_eq!(history(&app, "shop").await.len(), 2, "written once");
}

#[tokio::test]
async fn two_posts_at_once_write_once() {
    at_once(Arc::new(Held::new(MemoryStore::default())), &tenant("t-once")).await;
}

#[tokio::test]
async fn sql_two_posts_at_once_write_once() {
    let Some(store) = common::sql_store().await else { return };
    at_once(Arc::new(Held::new(store)), &tenant("t-once")).await;
}

// ---- A held address's versions: written on, or refused with what is current. ----

async fn held_versions<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    made(&app, SHOP).await;
    let own = sender_of(&*store, tenant, "shop-in", 0x8006, "", Some("shop")).await;
    e1(&*store, &own).await;
    let held = |pv: u64, slug: &str, dv: u64| format!("{}&project_version={pv}&landing={slug}&landing_version={dv}", window());
    // What the address held is what the generator examines: it writes.
    let (status, written) = generate(&app, "shop", &held(1, "overview", 1)).await;
    assert_eq!((status, written["version"].as_u64(), written["made_by_this_call"].as_bool()), (StatusCode::OK, Some(2), Some(true)), "{written}");
    // The same address again, within the minute its answer is kept: the landing moved since it
    // was held, so it is refused with what is current, never given the last answer.
    let refused = [
        (held(1, "overview", 1), "the landing overview is at version 2, not 1"),
        (held(2, "overview", 2), "the project shop is at version 1, not 2"),
        (held(1, "front", 2), "the project shop's landing is overview, not front"),
        (format!("{}&landing_version=7", window()), "the landing overview is at version 2, not 7"),
        (held(3, "front", 9), "the project shop is at version 1, not 3; the project shop's landing is overview, not front; the landing overview is at version 2, not 9"),
    ];
    for (query, said) in &refused {
        let (status, body) = generate(&app, "shop", query).await;
        assert_eq!(status, StatusCode::CONFLICT, "{query}: {body}");
        assert_eq!(body, json!({ "error": format!("{said}: the generator examines what is current and wrote nothing; read the project and its landing again, and ask with their versions"), "project_version": 1, "landing": "overview", "current": 2 }), "{query}");
    }
    assert_eq!(history(&app, "shop").await.len(), 2, "nothing more is written");
    // Asked with what is current, on a server started again: nothing new to write, and said so.
    let app = self::app(&store, tenant);
    let (status, kept) = generate(&app, "shop", &held(1, "overview", 2)).await;
    assert_eq!((status, kept["version"].as_u64(), kept["unchanged"].as_bool()), (StatusCode::OK, Some(2), Some(true)), "{kept}");
    // A project changed since: the address held version 1, and the project is at 2.
    let changed = shop_named("shop").replace("\"Shop\"", "\"The shop\"");
    let put = ask(&app, "PUT", "/v1/projects/shop", &[BEARER, ("if-match", "\"1\"")], changed).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
    let (status, body) = generate(&app, "shop", &held(1, "overview", 2)).await;
    assert_eq!((status, body["project_version"].as_u64(), body["error"].as_str().map(|e| e.starts_with("the project shop is at version 2, not 1:"))), (StatusCode::CONFLICT, Some(2), Some(true)), "{body}");
    assert_eq!(history(&app, "shop").await.len(), 2);
}

#[tokio::test]
async fn a_held_addresss_versions_are_written_on_or_refused_with_what_is_current() {
    held_versions(Arc::new(MemoryStore::default()), &tenant("t-held")).await;
}

#[tokio::test]
async fn sql_a_held_addresss_versions_are_written_on_or_refused_with_what_is_current() {
    let Some(store) = common::sql_store().await else { return };
    held_versions(Arc::new(store), &tenant("t-held")).await;
}

// ---- What the route refuses, and incomplete evidence. ----

#[tokio::test]
async fn the_route_refuses_in_words_and_writes_nothing_from_incomplete_evidence() {
    let store = Arc::new(MemoryStore::default());
    let t = tenant("t-refused");
    let app = app(&store, &t);
    made(&app, SHOP).await;
    for (uri, status, words) in [
        ("/v1/projects/nope/generate", StatusCode::NOT_FOUND, "no project named nope"),
        ("/v1/projects/shop/generate?from=5", StatusCode::BAD_REQUEST, "give from and to together, or neither for the hour before V"),
        ("/v1/projects/shop/generate?k=x", StatusCode::BAD_REQUEST, "k takes a whole number, not x"),
        ("/v1/projects/shop/generate?k=5", StatusCode::BAD_REQUEST, "give from and to with k: a held K is read over the window it was held with, and today's V is not that"),
        ("/v1/projects/shop/generate?part=api", StatusCode::BAD_REQUEST, "this route takes from, to, k, project_version, landing and landing_version, not part"),
        ("/v1/projects/shop/generate?project_version=x", StatusCode::BAD_REQUEST, "project_version takes a whole number, not x"),
        ("/v1/projects/shop/generate?landing_version=-1", StatusCode::BAD_REQUEST, "landing_version takes a whole number, not -1"),
    ] {
        let a = ask(&app, "POST", uri, &[BEARER], "").await;
        assert_eq!(a.status, status, "{uri}: {}", a.text);
        assert_eq!(a.json()["error"], words, "{uri}");
    }
    assert_eq!(ask(&app, "POST", "/v1/projects/shop/generate", &[], "").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(ask(&app, "GET", "/v1/projects/shop/generate", &[BEARER], "").await.status, StatusCode::METHOD_NOT_ALLOWED);

    // A counter of 101 routes: its routes are cut at 100, the evidence is incomplete, and nothing is written.
    let own = sender_of(&*store, &t, "shop-in", 0x8005, "", Some("shop")).await;
    for i in 0..101u64 {
        let route = format!("/r{i:03}");
        send(&*store, &own, Signal::Metrics, common::counter_request(&[("service.name", "api")], "http_server_requests_total", &[("http.route", &route), ("http.response.status_code", "200")], wall(30), &[(wall(40), 0.0), (wall(60), 1.0)])).await;
    }
    let (status, body) = generate(&app, "shop", &window()).await;
    assert_eq!((status, body["version"].as_u64(), body["unchanged"].as_bool()), (StatusCode::OK, Some(1), Some(true)), "{body}");
    assert_eq!(body["none"], "what the project sent could not all be read, and nothing is written from part of it: the routes of http_server_requests_total of part api were cut at 100: its health routes may be among the rest", "{body}");
    assert_eq!(history(&app, "shop").await.len(), 1);
    assert_eq!(state(&app, "shop").await["starter"]["made"], "with the project");
}

async fn measured_landing<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    let mut project: Value = serde_json::from_str(SHOP).unwrap();
    project["parts"].as_array_mut().unwrap().push(json!({"id":"front","title":"Front end","source":{"service.name":"sender-ui"}}));
    made(&app, &project.to_string()).await;
    let sender = sender_of(&*store, tenant, "shop-in", 0x8003, "", Some("shop")).await;
    e1(&*store, &sender).await;
    for route in ["/one", "/two", "/three", "/four", "/five", "/six"] {
        send(
            &*store,
            &sender,
            Signal::Metrics,
            common::counter_request(
                &[("service.name", "api")],
                "http_server_requests_total",
                &[("http.route", route), ("http.response.status_code", "200")],
                wall(30),
                &[(wall(70), 0.0), (wall(295), 2.0)],
            ),
        )
        .await;
    }
    let pg = [("service.name", "postgres")];
    send(&*store, &sender, Signal::Metrics, common::gauge_request(&pg, "pg_stat_database_numbackends", &[(wall(70), 8.0), (wall(120), 9.0)])).await;
    for (name, value) in [("pg_database_size_bytes", 4096.0), ("pg_up", 1.0)] {
        send(&*store, &sender, Signal::Metrics, common::gauge_request(&pg, name, &[(wall(70), value), (wall(295), value)])).await;
    }
    let lines: Vec<_> = (0..12).map(|i| (wall(120 + i), vec![("level", "error"), ("status_code", "503")])).collect();
    send(&*store, &sender, Signal::Logs, common::lines_request(&[("service.name", "api")], &lines)).await;
    send(&*store, &sender, Signal::Logs, common::lines_request(&[("service.name", "sender-ui")], &[(wall(110), vec![("level", "ERROR")])])).await;
    for name in ["pg_stat_database_blks_hit", "pg_stat_database_blks_read", "pg_stat_database_xact_commit", "pg_stat_database_deadlocks"] {
        send(&*store, &sender, Signal::Metrics, common::counter_request(&pg, name, &[], wall(30), &[(wall(60), 0.0), (wall(130), 10.0), (wall(295), 15.0)]))
            .await;
    }
    let (_, generated) = generate(&app, "shop", &window()).await;
    let (_, doc) = landing(&app, "shop", generated["version"].as_u64().unwrap()).await;
    let panels = doc["panels"].as_array().unwrap();
    assert!(panels.iter().all(|p| p["id"] != "failed"), "no series with 5xx");
    assert!(panels.iter().any(|p| p["queries"][0]["by"] == json!(["attr.status_code"])), "errors reported by logs");
    assert!(panels.iter().any(|p| p["queries"][0]["name"] == "pg_stat_database_numbackends"), "exporter source");
    for id in ["log-rates", "log-errors", "database-cache-1", "database-transactions", "database-deadlocks", "database-size", "database-up"] {
        assert!(ids(&doc).contains(&id.to_string()), "{id} missing from {:?}", ids(&doc));
    }
    let preview = ask(&app, "GET", &format!("/v1/projects/shop/generated?{}", window()), &[BEARER], "").await.json();
    assert_eq!(preview["document"], doc);
    if std::env::var("INFR_BLESS").as_deref() == Ok("1") && tenant.starts_with("t-measured-") {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/generated");
        for (kind, v) in [("project", &project), ("evidence", &preview["evidence"]), ("dashboard", &doc)] {
            std::fs::write(root.join(format!("mixed.{kind}.json")), serde_json::to_string_pretty(v).unwrap() + "\n").unwrap();
        }
    }
    if !std::env::var("INFR_BLESS").is_ok_and(|v| v == "1") {
        let expected: Value = serde_json::from_str(include_str!("generated/mixed.dashboard.json")).unwrap();
        assert_eq!(doc, expected);
    }
    send(
        &*store,
        &sender,
        Signal::Metrics,
        common::counter_request(&pg, "http_requests_total", &[("status", "502")], wall(30), &[(wall(70), 0.0), (wall(150), 3.0), (wall(295), 4.0)]),
    )
    .await;
    let secondary = ask(&app, "GET", &format!("/v1/projects/shop/generated?{}", window()), &[BEARER], "").await.json();
    assert!(ids(&secondary["document"]).contains(&"failures".to_string()), "a quieter part reported HTTP failures");
    // The first sample is forty or forty-five minutes into the hour we read.
    let first = wall(40);
    for (offset, preset) in [(40, "1h"), (45, "15m")] {
        let from = first - offset * 60_000_000_000;
        let to = from + 3_600_000_000_000;
        let hour = ask(&app, "GET", &format!("/v1/projects/shop/generated?from={from}&to={to}"), &[BEARER], "").await.json();
        assert_eq!(hour["evidence"]["first_ns"], first);
        assert_eq!(hour["document"]["time"]["default"], preset);
    }
    assert_eq!(doc["time"]["default"], "15m");
}

#[tokio::test]
async fn landing_reads_the_queries_it_writes() {
    measured_landing(Arc::new(MemoryStore::default()), &tenant("t-measured")).await;
}


#[tokio::test]
async fn sql_landing_reads_the_queries_it_writes() {
    let Some(store) = common::sql_store().await else { return };
    measured_landing(Arc::new(store), &tenant("t-measured")).await;
}

async fn workload_landing<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let host = common::host_one(&*store, tenant).await;
    let app = app(&store, tenant);
    let workload = json!({"authority":format!("host:{:032x}",1),"namespace":"shop","kind":"K8s","name":"backend"});
    let project = json!({"schema":"infrensic.project/1","name":"sample","title":"Sample","parts":[{"id":"api","title":"Application","workload":workload},{"id":"queue"}],"landing":"overview"});
    made(&app, &project.to_string()).await;
    let answer = ask(&app, "GET", &format!("/v1/projects/sample/generated?from={}&to={}", host.wall(0.0), host.wall(120.0)), &[BEARER], "").await.json();
    let doc = &answer["document"];
    assert_eq!(answer["evidence"]["complete"], true, "{answer}");
    let panels = doc["panels"].as_array().expect("host samples made a landing");
    let cpu = panels.iter().find(|p| p["id"] == "cpu").unwrap();
    assert_eq!(cpu["queries"][0]["workload"], workload);
    let flow = panels.iter().find(|p| p["id"] == "flow").unwrap();
    assert_eq!(flow["options"]["parts"][0]["figures"][0]["value"]["field"], "cpu_cores");
    assert!(!ids(doc).contains(&"restarts".into()));
    let authority = format!("host:{:032x}", 1);
    let sender = sender_of(&*store, tenant, "resources", 0x8004, &authority, Some("sample")).await;
    let resource = [("service.name", "worker"), ("k8s.namespace.name", "shop"), ("k8s.pod.name", "backend-1")];
    send(
        &*store,
        &sender,
        Signal::Metrics,
        common::counter_request(
            &resource,
            "kube_pod_container_status_restarts_total",
            &[],
            host.wall(10.0),
            &[(host.wall(25.0), 0.0), (host.wall(52.0), 1.0), (host.wall(110.0), 2.0)],
        ),
    )
    .await;
    let updated = ask(&app, "GET", &format!("/v1/projects/sample/generated?from={}&to={}", host.wall(0.0), host.wall(120.0)), &[BEARER], "").await.json();
    assert!(ids(&updated["document"]).contains(&"restarts".into()), "{updated}");
}

#[tokio::test]
async fn a_workload_with_samples_has_a_resources_row_and_a_figure() {
    workload_landing(Arc::new(MemoryStore::default()),&tenant("t-host-landing")).await;
}

#[tokio::test]
async fn sql_a_workload_with_samples_has_a_resources_row_and_a_figure() {
    let Some(store) = common::sql_store().await else { return };
    workload_landing(Arc::new(store),&tenant("t-host-landing")).await;
}


#[tokio::test]
async fn status_only_metrics_and_span_errors_are_checked() {
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::trace::v1::Status;
    use prost::Message;
    let store = Arc::new(MemoryStore::default());
    let t = tenant("t-error-sources");
    let app = app(&store, &t);
    made(&app, SHOP).await;
    let sender = sender_of(&*store, &t, "shop-in", 0x8003, "", Some("shop")).await;
    let source = [("service.name", "api")];
    let span = common::spans_request(&source, "00000000000000000000000000000001", &[(1, None, wall(50), 100)]);
    let mut body = ExportTraceServiceRequest::decode(span.as_slice()).unwrap();
    body.resource_spans[0].scope_spans[0].spans[0].status = Some(Status { code: 2, ..Default::default() });
    send(&*store, &sender, Signal::Traces, body.encode_to_vec()).await;
    let uri = format!("/v1/projects/shop/generated?{}", window());
    let a = ask(&app, "GET", &uri, &[BEARER], "").await.json();
    assert!(ids(&a["document"]).contains(&"failed-traces-0".into()), "{a}");
    send(
        &*store,
        &sender,
        Signal::Metrics,
        common::counter_request(&source, "http_requests_total", &[("status", "500")], wall(30), &[(wall(50), 0.0), (wall(150), 20.0), (wall(290), 40.0)]),
    )
    .await;
    let a = ask(&app, "GET", &uri, &[BEARER], "").await.json();
    assert!(ids(&a["document"]).contains(&"failures".into()) && !ids(&a["document"]).contains(&"failed-traces-0".into()), "{a}");
}
