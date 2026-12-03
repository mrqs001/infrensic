//! The API: what was there at a time V, by what the server held at a place K in its log.
//!
//! Every answer is the resolver's, from the records within reach of V: the store places each
//! run's range from its marks and fetches those records and no others. Nothing derived is kept.
//!
//! An answer by K does not change as the log grows. K is never past the end of the published
//! log, where everything before it is stored and noted, and an answer says which K it was
//! made by, so it can be asked again. Without V, a question is asked at the start of the last
//! scan every host had made.
//!
//! The API has no login yet. It is served on the machine's own loopback address only, and
//! answers only a request that carries its token: loopback alone is not enough where a
//! virtual machine's network is mapped onto it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::Router;
use axum::extract::{Query, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use infr_model::v2::{Body, Id128};
use infr_resolve::window::ranges;
use infr_resolve::{Association, Edge, Evidence, Graph, Party, Rules, Stored, WorkloadKey, graph_in};
use serde::Deserialize;
use serde_json::{Value, json};

use infr_resolve::tie::Tie;

use crate::questions::{AskError, Asked as Params};
use crate::store::{Registry, SenderRow, SourceSeen, Store, StoreError};

/// A token compared in time that does not depend on where it first differs.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn bearer(headers: &HeaderMap, token: &str) -> bool {
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).is_some_and(|given| same(given.as_bytes(), token.as_bytes()))
}

/// Whether a request carries the API's token, or a named token `api_tokens::guard` took for it.
pub(crate) fn allowed<S>(headers: &HeaderMap, api: &Api<S>) -> bool {
    bearer(headers, &api.token) || crate::api_tokens::named()
}

pub(crate) struct Api<S> {
    pub(crate) store: Arc<S>,
    pub(crate) tenant: String,
    token: String,
    /// The schemas documents are checked by, every version of them.
    pub(crate) schemas: &'static crate::schema::Schemas,
    /// The enrichers the OTLP listener applies, which `/v1/enrichers` describes.
    enrichers: Arc<crate::enrich::Enrichers>,
    /// Maps built for ties, by moment, K and the cluster asked with; at most `TIE_MAPS`, for `KEPT_FOR`.
    tie_maps: Kept<(u64, u64, String), MapCell>,
    /// Coalesced resolved maps for `/v1/graph`, `/v1/producers`, `/v1/metrics`, `/v1/workload`, etc.;
    /// at most `ANSWER_CACHE`, for `KEPT_FOR`. Prevents N concurrent dashboard/explore calls at the
    /// same `(at, k)` from scanning `infrensic_records` and running `graph_in` N times.
    answers: Kept<(u64, u64, u64, String), AnswerCell>,
    /// Sources tied over a span, by the span, K, the cluster asked with and every sender's scope;
    /// at most `TIED_SPANS`, for `KEPT_FOR`.
    tied: Kept<String, TiedCell>,
    /// A project's sources placed, by project, version, K, window, clusters and senders; at most
    /// `PLACEMENTS`, within their bytes, for `KEPT_FOR`.
    placements: Kept<String, PlacementCell>,
    /// Samples shared by questions on the same visible streams and window.
    points: Kept<crate::store::PointsRead, PointCell>,
    /// The generator's runs: one for each project at a time, and the last one's answer (`api_projects.rs`).
    pub(crate) runs: crate::api_projects::Runs,
}

/// What a server is set up with, besides its store and token.
pub struct Setup {
    pub schemas: &'static crate::schema::Schemas,
    /// The ones the OTLP listener is given too.
    pub enrichers: Arc<crate::enrich::Enrichers>,
}

impl Default for Setup {
    /// Every embedded schema, and the enrichers with no geo database.
    fn default() -> Setup {
        Setup { schemas: crate::schema::Schemas::embedded(), enrichers: Arc::new(crate::enrich::Enrichers::new(None)) }
    }
}

/// What is kept for the questions that follow, by its key, with when it was first asked for.
type Kept<K, V> = std::sync::Mutex<Vec<(K, tokio::time::Instant, V)>>;

pub fn router<S: Store + Registry>(store: Arc<S>, tenant: String, token: String) -> Router {
    router_with(store, tenant, token, Setup::default())
}

pub fn router_with<S: Store + Registry>(store: Arc<S>, tenant: String, token: String, setup: Setup) -> Router {
    Router::new()
        .route("/v1/graph", get(graph_at::<S>))
        .route("/v1/producers", get(producers::<S>))
        .route("/v1/workload", get(workload::<S>))
        .route("/v1/diff", get(diff::<S>))
        .route("/v1/diff/at", get(diff_at::<S>))
        .route("/v1/records", get(records::<S>))
        .route("/v1/metrics", get(metrics::<S>))
        .route("/v1/metrics/host", get(host_metrics::<S>))
        .route("/v1/metrics/overview", get(overview::<S>))
        .route("/v1/listeners", get(listeners::<S>))
        .route("/v1/listeners/diff", get(listeners_diff::<S>))
        .route("/v1/app/series", get(app_series::<S>))
        .route("/v1/app/sources", get(app_sources::<S>))
        .route("/v1/app/metrics", get(app_metric_names::<S>))
        .route("/v1/app/metrics/values", get(app_label_values::<S>))
        .route("/v1/now", get(now::<S>))
        .route("/v1/app/logs", get(app_logs::<S>))
        .route("/v1/app/logs/stats", get(app_log_stats::<S>))
        .route("/v1/app/logs/values", get(app_log_values::<S>))
        .route("/v1/app/traces", get(app_traces::<S>))
        .route("/v1/app/traces/{trace_id}", get(app_trace::<S>))
        .route("/v1/schema/versions", get(schema_versions::<S>))
        .route("/v1/schema/dashboard", get(schema_dashboard::<S>))
        .route("/v1/schema/project", get(schema_project::<S>))
        .route("/v1/schema/panels", get(schema_panels::<S>))
        .route("/v1/schema/queries", get(schema_queries::<S>))
        .route("/v1/check/dashboard", post(check_dashboard::<S>))
        .route("/v1/check/project", post(check_project::<S>))
        .route("/v1/enrichers", get(enrichers::<S>))
        .route("/v1/storage/stats", get(storage_stats::<S>))
        .merge(crate::api_projects::routes::<S>())
        .merge(crate::api_generate::routes::<S>())
        .merge(crate::map_places::routes::<S>())
        .merge(crate::api_service::routes::<S>())
        .with_state(Arc::new(Api { store, tenant, token, schemas: setup.schemas, enrichers: setup.enrichers, tie_maps: Default::default(), answers: Default::default(), tied: Default::default(), placements: Default::default(), points: Default::default(), runs: Default::default() }))
}

/// The enrichers: geo's database and its credit, or null without one, and the user agent
/// parser, each with the rows counted under each outcome, of every insert final as stored.
async fn enrichers<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    if !allowed(&headers, &api) {
        return refuse(StatusCode::UNAUTHORIZED, NO_TOKEN);
    }
    if let Err(r) = of_no_project(&raw) {
        return r;
    }
    let counts = match api.store.enrich_counts(&api.tenant).await {
        Ok(c) => c,
        Err(e) => return not_now(e),
    };
    let mut about = api.enrichers.about();
    if let Some(geo) = about["geo"].as_object_mut() {
        geo.insert("rows".into(), counts.rows(crate::projects::EnricherKind::Geo));
    }
    about["user_agent"]["rows"] = counts.rows(crate::projects::EnricherKind::UserAgent);
    Json(about).into_response()
}

/// Live storage statistics: active ClickHouse tables, 5m rollups, disk usage, memory usage, and published K.
async fn storage_stats<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    if !allowed(&headers, &api) {
        return refuse(StatusCode::UNAUTHORIZED, NO_TOKEN);
    }
    if let Err(r) = of_no_project(&raw) {
        return r;
    }
    match api.store.storage_stats(&api.tenant).await {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => not_now(e),
    }
}

pub(crate) const NO_TOKEN: &str = "the API answers only with its token, in a header `Authorization: Bearer TOKEN`";

pub(crate) fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

/// The keys of a scope: what a route that answers for no project refuses, never ignores.
pub(crate) const SCOPE_KEYS: [&str; 4] = ["project", "project_version", "part", "unclaimed"];

/// The words a route that answers for no project refuses a scope's key in.
pub(crate) fn of_no_project_words(key: &str) -> String {
    format!("this route answers the same for every project: ask it without {key}")
}

/// A route that answers for no project, a part or what no project claims: each of their keys
/// given is refused in words, as `questions::claimed` refuses `unclaimed=yes`.
pub(crate) fn of_no_project(raw: &Option<String>) -> Result<(), Response> {
    let q = pairs(raw);
    match SCOPE_KEYS.into_iter().find(|key| one(&q, key).is_some()) {
        Some(key) => Err(refuse(StatusCode::BAD_REQUEST, &of_no_project_words(key))),
        None => Ok(()),
    }
}

/// What a question is answered when the database could not answer it. The database's own words
/// are for the server's log, not for the page.
const NOT_NOW: &str = "the database could not answer this question now: it is asked again at the next refresh";

pub(crate) fn not_now(e: StoreError) -> Response {
    let StoreError::Unavailable(why) = e;
    eprintln!("infr-server: a question was not answered: {why}");
    refuse(StatusCode::SERVICE_UNAVAILABLE, NOT_NOW)
}

/// An answer that ends a question early. Boxed, because a response is large and most questions do not end early.
pub(crate) type Early = Box<Response>;

pub(crate) fn early(response: Response) -> Early {
    Box::new(response)
}

pub(crate) fn not_now_early(e: StoreError) -> Early {
    early(not_now(e))
}

pub(crate) fn number(text: &Option<String>, name: &str) -> Result<Option<u64>, Early> {
    text.as_deref().map(|t| t.parse::<u64>().map_err(|_| early(refuse(StatusCode::BAD_REQUEST, &format!("{name} takes a whole number, not {t}"))))).transpose()
}

fn producer_list(text: &str) -> Option<Vec<Id128>> {
    text.split(',').map(|p| if p.len() == 32 { u128::from_str_radix(p, 16).ok().map(Id128) } else { None }).collect()
}

/// What every question about the map may say. Values are taken as text and read here, so
/// that a bad one is a plain answer and not the framework's.
#[derive(Deserialize)]
pub(crate) struct Question {
    at: Option<String>,
    k: Option<String>,
    lookback_s: Option<String>,
    /// These producers, given by `producers`, are the nodes of one Kubernetes cluster of this
    /// name. The server keeps no such evidence of its own yet.
    cluster: Option<String>,
    producers: Option<String>,
    // For a diff, and a chart's window.
    from: Option<String>,
    to: Option<String>,
    /// For a chart: when the workload's members are chosen, in the window. Its end, unless given.
    members_at: Option<String>,
    /// For the overview: the seconds each step takes.
    step_s: Option<String>,
    // For one workload.
    authority: Option<String>,
    kind: Option<String>,
    namespace: Option<String>,
    name: Option<String>,
    /// The project asked of, at this version or its current one: the map is made with its
    /// clusters and cut to its parts, as `/v1/graph?project=` cuts it. Never a part:
    /// these routes answer for a whole project, and a part is refused, never ignored.
    project: Option<String>,
    project_version: Option<String>,
    part: Option<String>,
    /// Refused, in each route's words: these routes answer for a project or for everything.
    unclaimed: Option<String>,
}

struct Asked {
    k: Option<u64>,
    rules: Rules,
    cluster: Option<Association>,
    /// The project asked of, read as every scoped route reads it.
    scope: crate::questions::Scope,
}

/// The longest lookback answered: the longest the page offers. A longer one would read the
/// records of that much time before V, at every time a question builds the map at.
const MAX_LOOKBACK_S: u64 = 900;

/// An Explore question of the map, its hosts or its sockets. Its scope is read by the reader every
/// scoped route uses, and `unclaimed=yes` is refused with `unclaimed`, the route's words; or taken,
/// with none.
fn read_question(q: &Question, unclaimed: Option<&str>) -> Result<Asked, Early> {
    let given = [("project", &q.project), ("project_version", &q.project_version), ("part", &q.part), ("unclaimed", &q.unclaimed)];
    let pairs = given.into_iter().filter_map(|(key, v)| v.clone().map(|v| (key.to_string(), v))).collect();
    let params = Params { path: BTreeMap::new(), pairs };
    let scope = match unclaimed {
        Some(words) => crate::questions::explore(&params, words),
        None => crate::questions::explore_or_unclaimed(&params),
    };
    let scope = scope.map_err(|e| early(refuse(StatusCode::BAD_REQUEST, &e.why)))?;
    if scope.project.is_some() && (q.cluster.is_some() || q.producers.is_some()) {
        return Err(early(refuse(StatusCode::BAD_REQUEST, "the project names its clusters: ask it without cluster and producers")));
    }
    let k = number(&q.k, "k")?;
    let lookback_s = number(&q.lookback_s, "lookback_s")?;
    if let Some(s) = lookback_s.filter(|s| *s > MAX_LOOKBACK_S) {
        return Err(early(refuse(StatusCode::BAD_REQUEST, &format!("lookback_s is at most {MAX_LOOKBACK_S} seconds, not {s}"))));
    }
    let cluster = match (q.cluster.clone(), q.producers.as_deref().map(producer_list)) {
        (None, None) => None,
        (Some(cluster), Some(Some(producers))) => Some(Association { k: 0, cluster, producers: producers.into_iter().collect::<BTreeSet<_>>().into_iter().collect() }),
        (Some(_), None) => return Err(early(refuse(StatusCode::BAD_REQUEST, "a cluster is the producers named with it: give producers=ID,ID"))),
        (None, Some(_)) => return Err(early(refuse(StatusCode::BAD_REQUEST, "producers are given with the cluster they are the nodes of"))),
        (_, Some(None)) => return Err(early(refuse(StatusCode::BAD_REQUEST, "producers takes identifiers of 32 hexadecimal digits, joined by commas"))),
    };
    let rules = Rules { lookback_ns: lookback_s.map_or(Rules::default().lookback_ns, |s| s.saturating_mul(1_000_000_000)), ..Rules::default() };
    Ok(Asked { k, rules, cluster, scope })
}

/// The project an Explore question is asked of, at the version used, with its membership: the
/// project `/v1/graph?project=` reads, and what of the map is its own. None: of everything.
struct Of {
    asking: Option<Asking>,
    membership: Option<crate::projects::Membership>,
}

impl Of {
    async fn read<S: Store + Registry>(api: &Api<S>, asked: &Asked) -> Result<Of, Early> {
        let asking = asking(api, &asked.scope).await?;
        let membership = asking.as_ref().map(|a| crate::projects::Membership::new(&a.project, &[]));
        Ok(Of { asking, membership })
    }

    /// The map is made with the project's clusters, or with the cluster asked.
    fn associations(&self, asked: &Asked) -> Vec<Association> {
        match &self.asking {
            Some(a) => a.project.associations(),
            None => asked.cluster.clone().into_iter().collect(),
        }
    }

    /// The project's hosts: its clusters' rosters and the hosts its host parts name. Its workloads
    /// are on these and on no other, so a question of hosts or sockets reads only theirs.
    fn hosts(&self) -> Option<BTreeSet<Id128>> {
        self.membership.as_ref().map(crate::projects::Membership::hosts)
    }

    /// Whether this workload is the project's, or any workload when asked of everything.
    fn holds(&self, key: &WorkloadKey) -> bool {
        self.membership.as_ref().is_none_or(|m| m.holds(key))
    }

    /// The time asked, or of a project with no time given, the time its own hosts give when it
    /// names any, as `/v1/graph?project=` asks its map.
    async fn when<S: Store>(&self, api: &Api<S>, at: When, k: u64, rules: &Rules) -> Result<When, Early> {
        match self.hosts().filter(|h| !h.is_empty()) {
            Some(hosts) if !matches!(at, When::At(_)) => Ok(When::At(time_of_when(api, at, k, rules, Some(&hosts)).await?)),
            _ => Ok(at),
        }
    }

    /// A socket is the project's when one of its holders is one of the project's workloads.
    fn holds_socket(&self, l: &infr_resolve::ListenerView) -> bool {
        self.membership.is_none() || l.holders.iter().any(|h| h.workload.as_ref().is_some_and(|w| self.holds(w)))
    }

    /// The sockets of two times the project's workloads hold at either: one handed between them
    /// and another workload is kept at both, so it is seen to change hands, not to come or go.
    fn keep_sockets(&self, before: &mut infr_resolve::Listening, after: &mut infr_resolve::Listening) {
        if self.membership.is_none() {
            return;
        }
        let ours: BTreeSet<(Id128, Id128)> = before.listeners.iter().chain(&after.listeners).filter(|l| self.holds_socket(l)).map(|l| (l.producer, l.id)).collect();
        for l in [before, after] {
            l.listeners.retain(|s| ours.contains(&(s.producer, s.id)));
        }
    }

    /// The map's share of the project: `/v1/graph?project=`'s cut, or the whole map.
    fn cut(&self, graph: Graph) -> Graph {
        match &self.asking {
            Some(a) => crate::projects::of_project(&a.project, &graph).0,
            None => graph,
        }
    }

    /// The holders of a socket at either time that are not the project's: those it changed hands
    /// with. Nothing, asked of everything.
    fn outside_holders<'a>(&self, before: &'a infr_resolve::ListenerView, after: &'a infr_resolve::ListenerView) -> Option<Vec<&'a WorkloadKey>> {
        self.membership.as_ref()?;
        let out: BTreeSet<&WorkloadKey> = before.holders.iter().chain(&after.holders).filter_map(|h| h.workload.as_ref()).filter(|w| !self.holds(w)).collect();
        Some(out.into_iter().collect())
    }

    /// An answer, and the project it used when it was asked of one.
    fn said(&self, out: Value) -> Value {
        with_project(out, &self.asking)
    }
}

/// Compact per-producer metadata extracted from `records` during map resolution so the raw
/// `records` buffer can be dropped immediately instead of kept in memory.
#[derive(Clone, Default)]
struct ProducerFacts {
    last_scan: Option<u64>,
    last_heartbeat: Option<u64>,
    who: Option<infr_model::v2::ProducerInfo>,
}

/// One answer, and the compact summary of the records it was made from.
pub(crate) struct Answer {
    pub(crate) at: u64,
    pub(crate) k: u64,
    record_count: usize,
    producer_facts: BTreeMap<Id128, ProducerFacts>,
    pub(crate) graph: Graph,
    pub(crate) read_ms: u64,
}

impl Answer {
    /// How many records it was made from.
    pub(crate) fn made_from(&self) -> usize {
        self.record_count
    }
}

const ANSWER_CACHE: usize = 16;
type AnswerCell = std::sync::Arc<tokio::sync::OnceCell<std::sync::Arc<Answer>>>;

/// The K a question is answered by: the one asked for, or the end of the published log, and never past that end.
pub(crate) async fn k_for<S: Store>(api: &Api<S>, asked: Option<u64>) -> Result<u64, Early> {
    let end = api.store.published(&api.tenant).await.map_err(not_now_early)?;
    Ok(asked.map_or(end, |k| k.min(end)))
}

/// When a question is asked. `at=newest` is the latest moment every live host had looked and its
/// samples of then had arrived: for each host that scanned within the silence allowance of the
/// newest scan of all, its newest scan, or its newest host sample if that is earlier and within
/// the allowance of the scan; the earliest of these. A page that follows the log asks then: each
/// live host is covered there and has its readings, and a host that fell silent shows as not
/// covered. With no time at all, the earliest of every host's newest scan: the latest moment
/// every host had looked.
#[derive(Clone, Copy)]
pub(crate) enum When {
    At(u64),
    Newest,
    AllHadLooked,
}

fn when(text: &Option<String>) -> Result<When, Early> {
    match text.as_deref() {
        None => Ok(When::AllHadLooked),
        Some("newest") => Ok(When::Newest),
        Some(_) => Ok(When::At(number(text, "at")?.unwrap_or_default())),
    }
}

/// The resolver's answer at V by K, from the records within reach of V.
/// The records an answer at V by K is made from, the ranges they were fetched for, and V itself.
struct Read {
    at: u64,
    records: Vec<Stored>,
    ranges: BTreeMap<(Id128, Id128), infr_resolve::window::Range>,
    read_ms: u64,
}

/// The same, of these hosts' runs alone when given: a project's hosts, for what is on them alone.
async fn read_among<S: Store>(api: &Api<S>, at: When, k: u64, rules: &Rules, among: Option<&BTreeSet<Id128>>) -> Result<Read, Early> {
    read_among_inner(api, at, k, rules, among, false).await
}

async fn read_among_inner<S: Store>(api: &Api<S>, at: When, k: u64, rules: &Rules, among: Option<&BTreeSet<Id128>>, topology_only: bool) -> Result<Read, Early> {
    let began = Instant::now();
    let at = time_of_when(api, at, k, rules, None).await?;
    let marks = api.store.marks(&api.tenant, k, at, rules).await.map_err(not_now_early)?;
    let mut ranges = ranges(&marks, at, rules);
    if let Some(hosts) = among {
        ranges.retain(|(p, _), _| hosts.contains(p));
    }
    let records = if topology_only {
        api.store.read_ranges_topology(&api.tenant, &ranges, k).await.map_err(not_now_early)?
    } else {
        api.store.read_ranges(&api.tenant, &ranges, k).await.map_err(not_now_early)?
    };
    Ok(Read { at, records, ranges, read_ms: began.elapsed().as_millis() as u64 })
}

/// The time a question is asked at: the one given, or the one `at=newest` or no time gives over
/// every host's scans, or over these hosts' alone: a project's map is at the time of its hosts.
async fn time_of_when<S: Store>(api: &Api<S>, at: When, k: u64, rules: &Rules, among: Option<&BTreeSet<Id128>>) -> Result<u64, Early> {
    let pick = match at {
        When::At(at) => return Ok(at),
        pick => pick,
    };
    let mut scans = api.store.latest_scans(&api.tenant, k).await.map_err(not_now_early)?;
    if let Some(hosts) = among {
        scans.retain(|p, _| hosts.contains(p));
    }
    let chosen = match pick {
        When::Newest => newest_of(api, &scans, k, rules).await?,
        _ => scans.values().min().copied(),
    };
    chosen.ok_or_else(|| early(refuse(StatusCode::NOT_FOUND, if among.is_some() { "no scan of the project's hosts has been stored, so there is no time to ask at" } else { "no scan has been stored, so there is no time to ask at" })))
}

/// `at=newest` over these hosts' newest scans: the latest moment every live one had looked and its
/// samples of then had arrived. A live host's scan is within the allowance of the newest, and its
/// sample counts only within the allowance of its scan: no older sample matters, and none is read.
async fn newest_of<S: Store>(api: &Api<S>, scans: &BTreeMap<Id128, u64>, k: u64, rules: &Rules) -> Result<Option<u64>, Early> {
    let newest = scans.values().max().copied();
    let since = newest.map_or(u64::MAX, |n| n.saturating_sub(rules.silence_ns.saturating_mul(2)));
    let samples = api.store.latest_host_samples(&api.tenant, k, since).await.map_err(not_now_early)?;
    let ready = |(producer, scan): (&Id128, &u64)| match samples.get(producer) {
        Some(sample) if scan.saturating_sub(*sample) <= rules.silence_ns => (*scan).min(*sample),
        _ => *scan,
    };
    Ok(newest.and_then(|newest| scans.iter().filter(|(_, t)| newest - **t <= rules.silence_ns).map(ready).min()))
}

pub(crate) async fn answer<S: Store>(api: &Api<S>, at: When, k: u64, rules: &Rules, associations: Vec<Association>) -> Result<Arc<Answer>, Early> {
    answer_among(api, at, k, rules, associations, None).await
}

/// The same, from these hosts' runs alone when given. Coalesced and cached for `KEPT_FOR` by
/// `(resolved_at, k, lookback_ns, associations, among)` so concurrent dashboard and explore
/// requests at one `(V, K)` share a single store scan and resolver pass.
async fn answer_among<S: Store>(api: &Api<S>, at: When, k: u64, rules: &Rules, associations: Vec<Association>, among: Option<&BTreeSet<Id128>>) -> Result<Arc<Answer>, Early> {
    answer_among_inner(api, at, k, rules, associations, among, false).await
}

/// Topology-only variant of `answer_among` (omits `kind = 'conn'` records and uses `lookback_ns = 0`):
/// used by `/v1/metrics` and `/v1/metrics/overview` which only need workloads and hosts, never edges.
async fn answer_topology<S: Store>(api: &Api<S>, at: When, k: u64, rules: &Rules, associations: Vec<Association>, among: Option<&BTreeSet<Id128>>) -> Result<Arc<Answer>, Early> {
    let topo_rules = Rules { lookback_ns: 0, ..rules.clone() };
    answer_among_inner(api, at, k, &topo_rules, associations, among, true).await
}

async fn answer_among_inner<S: Store>(api: &Api<S>, at: When, k: u64, rules: &Rules, associations: Vec<Association>, among: Option<&BTreeSet<Id128>>, topology_only: bool) -> Result<Arc<Answer>, Early> {
    let resolved_at = time_of_when(api, at, k, rules, None).await?;
    let key = (resolved_at, k, rules.lookback_ns, format!("{topology_only}|{associations:?}|{among:?}"));
    let cell = kept_cell(&api.answers, key, ANSWER_CACHE);
    cell.get_or_try_init(|| async {
        let Read { at, records, ranges, read_ms } = read_among_inner(api, When::At(resolved_at), k, rules, among, topology_only).await?;
        // All of it is computation over the records: it is kept off the threads that take batches and renewals.
        let rules = rules.clone();
        let work = tokio::task::spawn_blocking(move || {
            // With the ranges the store fetched for: never placed again from what was fetched.
            let graph = graph_in(&Evidence { records: &records, associations: &associations }, &ranges, at, k, &rules);
            let record_count = records.len();
            let t = time_of(&records);
            let mut producer_facts: BTreeMap<Id128, ProducerFacts> = BTreeMap::new();
            let mut who_when: BTreeMap<Id128, u64> = BTreeMap::new();
            for s in &records {
                let r = &s.record;
                let entry = producer_facts.entry(r.producer).or_default();
                match &r.body {
                    Body::Scan(scan) if t(r, scan.started_boot_ns) <= at => {
                        entry.last_scan = entry.last_scan.max(Some(t(r, scan.started_boot_ns)));
                    }
                    Body::Heartbeat(_) if t(r, r.boot_ns) <= at => {
                        entry.last_heartbeat = entry.last_heartbeat.max(Some(t(r, r.boot_ns)));
                    }
                    Body::Producer(info) if t(r, r.boot_ns) <= at && who_when.get(&r.producer).is_none_or(|&w| t(r, r.boot_ns) > w) => {
                        who_when.insert(r.producer, t(r, r.boot_ns));
                        entry.who = Some(info.clone());
                    }
                    _ => {}
                }
            }
            (record_count, producer_facts, graph)
        });
        let (record_count, producer_facts, graph) = work.await.map_err(|_| early(refuse(StatusCode::INTERNAL_SERVER_ERROR, "the resolver failed on this question")))?;
        Ok(Arc::new(Answer { at, k, record_count, producer_facts, graph, read_ms }))
    })
    .await
    .cloned()
}

macro_rules! check {
    ($api:expr, $headers:expr) => {
        if !$crate::api::allowed(&$headers, &$api) {
            return $crate::api::refuse(axum::http::StatusCode::UNAUTHORIZED, $crate::api::NO_TOKEN);
        }
    };
}
pub(crate) use check;

/// A reader's refusal, said as the route's: a 400 with its words.
macro_rules! or_asked {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(AskError { why, .. }) => return refuse(StatusCode::BAD_REQUEST, &why),
        }
    };
}

/// The rules a map question is answered by: the lookback asked for, or the default.
pub(crate) fn rules_of(lookback_s: Option<u64>) -> Rules {
    Rules { lookback_ns: lookback_s.map_or(Rules::default().lookback_ns, |s| s.saturating_mul(1_000_000_000)), ..Rules::default() }
}

/// The cluster asked with: its name and the producers that are its nodes.
fn association(cluster: Option<(String, Vec<Id128>)>) -> Option<Association> {
    cluster.map(|(cluster, producers)| Association { k: 0, cluster, producers })
}

pub(crate) fn when_of(at: crate::questions::At) -> When {
    match at {
        crate::questions::At::AllHadLooked => When::AllHadLooked,
        crate::questions::At::Newest => When::Newest,
        crate::questions::At::Time(t) => When::At(t),
    }
}

macro_rules! or_answer {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(response) => return *response,
        }
    };
}

async fn graph_at<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let began = Instant::now();
    let asked = or_asked!(crate::questions::map(&Params::of(raw.as_deref())));
    // Unclaimed scope uses the workloads outside every live project.
    if asked.scope.unclaimed {
        return crate::unclaimed::workloads(&api, &asked).await;
    }
    let asking = or_answer!(asking(&api, &asked.scope).await);
    let associations = match &asking {
        Some(a) => a.project.associations(),
        None => association(asked.cluster).into_iter().collect(),
    };
    let k = or_answer!(k_for(&api, asked.k).await);
    let rules = rules_of(asked.lookback_s);
    // Of a project, with no time given: the time its own hosts give, when it names any. A host
    // outside it does not move its map.
    let hosts = asking.as_ref().map(|a| crate::projects::Membership::new(&a.project, &[]).hosts()).filter(|h| !h.is_empty());
    let at = match hosts {
        Some(hosts) => When::At(or_answer!(time_of_when(&api, when_of(asked.at), k, &rules, Some(&hosts)).await)),
        None => when_of(asked.at),
    };
    let a = or_answer!(answer(&api, at, k, &rules, associations).await);
    let mut out = json!({ "at": a.at, "k": a.k, "k_asked": asked.k, "records": a.made_from(), "read_ms": a.read_ms, "took_ms": began.elapsed().as_millis() as u64 });
    match &asking {
        // Of a project: each part's state at V, its part workloads and their edges, and the
        // workloads at those edges' other ends.
        Some(p) => {
            let (graph, outside) = crate::projects::of_project(&p.project, &a.graph);
            out["parts"] = json!(crate::projects::part_states(&p.project, &a.graph));
            out["graph"] = json!(graph);
            out["outside"] = json!(outside);
        }
        None => out["graph"] = json!(a.graph),
    }
    Json(with_project(out, &asking)).into_response()
}

/// Each run's records mapped onto the wall clock as the resolver maps them: by the run's lowest sequence number.
fn time_of(records: &[Stored]) -> impl Fn(&infr_model::v2::Record, u64) -> u64 {
    let mut first: BTreeMap<(Id128, Id128), (u64, i128)> = BTreeMap::new();
    for s in records {
        let r = &s.record;
        let offset = i128::from(r.wall_ns) - i128::from(r.boot_ns);
        let slot = first.entry((r.producer, r.epoch)).or_insert((r.seq, offset));
        if r.seq < slot.0 {
            *slot = (r.seq, offset);
        }
    }
    move |r, boot_ns| (i128::from(boot_ns) + first.get(&(r.producer, r.epoch)).map_or(0, |f| f.1)).max(0) as u64
}

/// Each producer, as of V and K: what its agent could see, when it last looked and spoke, and who it is.
/// Of a project, its hosts alone, and only their records are read: its clusters' rosters and the
/// hosts its host parts name, each one it names listed even when it has sent nothing.
async fn producers<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<Question>) -> Response {
    check!(api, headers);
    let asked = or_answer!(read_question(&q, Some(crate::questions::HOSTS_UNCLAIMED)));
    let at = or_answer!(when(&q.at));
    let of = or_answer!(Of::read(&api, &asked).await);
    let k = or_answer!(k_for(&api, asked.k).await);
    let hosts = of.hosts();
    let listed = |p: &Id128| hosts.as_ref().is_none_or(|h| h.contains(p));
    let enrolled: Vec<Id128> = match api.store.producers(&api.tenant).await {
        Ok(enrolled) => enrolled.into_iter().filter(|p| listed(p)).collect(),
        Err(e) => return not_now(e),
    };
    // Each host with no records: every enrolled one, and each one the project names.
    let silent = |facts: &mut BTreeMap<Id128, Value>| {
        for p in enrolled.iter().chain(hosts.iter().flatten()) {
            facts.entry(*p).or_insert_with(|| json!({ "producer": p.to_string(), "records": false, "enrolled": enrolled.contains(p) }));
        }
    };
    let none_yet = |at: Value| {
        let mut facts = BTreeMap::new();
        silent(&mut facts);
        Json(of.said(json!({ "at": at, "k": k, "producers": facts.into_values().collect::<Vec<_>>() }))).into_response()
    };
    // A project that names no host has none to read.
    if hosts.as_ref().is_some_and(BTreeSet::is_empty) {
        return none_yet(match at {
            When::At(t) => json!(t),
            _ => Value::Null,
        });
    }
    let found = match of.when(&api, at, k, &asked.rules).await {
        Ok(at) => answer_among(&api, at, k, &asked.rules, of.associations(&asked), hosts.as_ref()).await,
        Err(e) => Err(e),
    };
    let a = match found {
        Ok(a) => a,
        // Nothing stored yet: every producer is one with no records. Any other trouble is said as it is.
        Err(response) if !matches!(at, When::At(_)) && response.status() == StatusCode::NOT_FOUND => return none_yet(Value::Null),
        Err(response) => return *response,
    };
    let mut facts: BTreeMap<Id128, Value> = BTreeMap::new();
    for view in a.graph.producers.iter().filter(|v| listed(&v.producer)) {
        let f = a.producer_facts.get(&view.producer);
        let who = f.and_then(|x| x.who.as_ref());
        facts.insert(
            view.producer,
            json!({
                "producer": view.producer.to_string(),
                "hostname": who.map(|i| i.hostname.clone()),
                "agent_version": who.map(|i| i.agent_version.clone()),
                "kernel": who.map(|i| i.kernel.clone()),
                "coverage": view.coverage,
                "capabilities": view.capabilities,
                "pending": view.pending,
                "lost": view.lost,
                "last_scan": f.and_then(|x| x.last_scan),
                "last_heartbeat": f.and_then(|x| x.last_heartbeat),
                "records": true,
                "enrolled": enrolled.contains(&view.producer),
            }),
        );
    }
    silent(&mut facts);
    Json(of.said(json!({ "at": a.at, "k": a.k, "producers": facts.into_values().collect::<Vec<_>>() }))).into_response()
}

fn mentions(party: &Party, key: &WorkloadKey) -> bool {
    match party {
        Party::Workload(k) => k == key,
        Party::Candidates(keys) | Party::Holders(keys) => keys.contains(key),
        _ => false,
    }
}

/// One workload at V by K: its members and where each runs, its connections in and out, and the coverage of its hosts.
/// Of a project, one of its workload parts alone, answered as its own map names it.
/// Of what no project claims (`unclaimed=yes`), a workload that is no project's part, on the map
/// that lists it: made with every project's clusters at one moment, which the answer names.
async fn workload<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<Question>) -> Response {
    check!(api, headers);
    let asked = or_answer!(read_question(&q, None));
    let at = or_answer!(when(&q.at));
    let (Some(authority), Some(kind), Some(namespace), Some(name)) = (q.authority.clone(), q.kind.clone(), q.namespace.clone(), q.name.clone()) else {
        return refuse(StatusCode::BAD_REQUEST, "a workload is named by all four of authority, kind, namespace and name");
    };
    let Ok(kind) = serde_json::from_value(json!(kind)) else { return refuse(StatusCode::BAD_REQUEST, "kind is one of K8s, Compose, Container, Unit, Process, Unidentified") };
    let key = WorkloadKey { authority, kind, namespace, name };
    let of = or_answer!(Of::read(&api, &asked).await);
    let workload = or_answer!(crate::api_service::ScopedWorkload::new(&key, of.asking.as_ref().map(|a| (a.version, &a.project))));
    let key = workload.key;
    let listed = match asked.scope.unclaimed {
        true => Some(or_answer!(crate::unclaimed::listed(&api, asked.cluster.as_ref()).await)),
        false => None,
    };
    let associations = listed.as_ref().map_or_else(|| of.associations(&asked), |l| l.associations.clone());
    let k = or_answer!(k_for(&api, asked.k).await);
    let at = or_answer!(of.when(&api, at, k, &asked.rules).await);
    let a = or_answer!(answer(&api, at, k, &asked.rules, associations).await);
    let found = a.graph.workloads.iter().find(|w| &w.key == key);
    let hosts = or_answer!(workload.member_hosts(found));
    if let Some(why) = listed.as_ref().and_then(|l| l.claimed_words(key, &hosts)) {
        return refuse(StatusCode::NOT_FOUND, &why);
    }
    let Some(found) = found else {
        return refuse(StatusCode::NOT_FOUND, &format!("{} is not found at {} by K {}", key.name, a.at, a.k));
    };
    let edges: Vec<&Edge> = a.graph.edges.iter().filter(|e| mentions(&e.client, key) || mentions(&e.server, key)).collect();
    let coverage: Vec<_> = a.graph.producers.iter().filter(|p| hosts.contains(&p.producer)).collect();
    let out = of.said(json!({ "at": a.at, "k": a.k, "workload": found, "edges": edges, "coverage": coverage }));
    Json(crate::unclaimed::with_moment(out, listed.as_ref().map(|l| &l.moment))).into_response()
}

/// What makes an edge the same edge at two times: its parties, their containers and its class.
/// The resolver can give more than one row for one identity, by how the server was decided or
/// whether the direction is known. Their counts are added.
fn edges_by_identity(edges: &[Edge]) -> BTreeMap<String, Value> {
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    for e in edges {
        // An unnamed process is one per host that saw it, as the map draws it.
        let id = serde_json::to_string(&(&e.client, &e.client_container, &e.client_producer, &e.server, &e.server_container, &e.server_producer, &e.class)).unwrap_or_default();
        let slot = out.entry(id).or_insert_with(|| json!({ "client": e.client, "client_container": e.client_container, "client_producer": e.client_producer, "server": e.server, "server_container": e.server_container, "server_producer": e.server_producer, "class": e.class, "connections": 0, "possible": 0 }));
        slot["connections"] = json!(slot["connections"].as_u64().unwrap_or(0) + u64::from(e.connections));
        slot["possible"] = json!(slot["possible"].as_u64().unwrap_or(0) + u64::from(e.possible));
    }
    out
}

/// What changed between two times, both by the same K: workloads and edges that appeared or
/// went, and edges whose counts changed. Of a project, its workload parts and the edges with an
/// end among them, the other end named: each map is made whole, with its clusters, and then cut.
async fn diff<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<Question>) -> Response {
    check!(api, headers);
    let asked = or_answer!(read_question(&q, Some(crate::questions::NOT_UNCLAIMED)));
    let (Some(from), Some(to)) = (or_answer!(number(&q.from, "from")), or_answer!(number(&q.to, "to"))) else {
        return refuse(StatusCode::BAD_REQUEST, "a diff is between two times: give from and to");
    };
    let of = or_answer!(Of::read(&api, &asked).await);
    let k = or_answer!(k_for(&api, asked.k).await);
    let before = of.cut(or_answer!(answer(&api, When::At(from), k, &asked.rules, of.associations(&asked)).await).graph.clone());
    let after = of.cut(or_answer!(answer(&api, When::At(to), k, &asked.rules, of.associations(&asked)).await).graph.clone());
    let (was, is): (BTreeSet<&WorkloadKey>, BTreeSet<&WorkloadKey>) = (before.workloads.iter().map(|w| &w.key).collect(), after.workloads.iter().map(|w| &w.key).collect());
    let old = edges_by_identity(&before.edges);
    let new = edges_by_identity(&after.edges);
    let counts = |e: &Value| (e["connections"].as_u64(), e["possible"].as_u64());
    let changed: Vec<Value> = new.iter().filter_map(|(id, e)| old.get(id).filter(|o| counts(o) != counts(e)).map(|o| json!({ "before": o, "after": e }))).collect();
    Json(of.said(json!({
        "from": from,
        "to": to,
        "k": k,
        "workloads": { "appeared": is.difference(&was).collect::<Vec<_>>(), "gone": was.difference(&is).collect::<Vec<_>>() },
        "edges": {
            "appeared": new.iter().filter(|(id, _)| !old.contains_key(*id)).map(|(_, e)| e).collect::<Vec<_>>(),
            "gone": old.iter().filter(|(id, _)| !new.contains_key(*id)).map(|(_, e)| e).collect::<Vec<_>>(),
            "changed": changed,
        },
    })))
    .into_response()
}

#[derive(Deserialize)]
pub(crate) struct RecordsQuestion {
    k: Option<String>,
    producer: Option<String>,
    /// Refused, never ignored: the records are of no project.
    project: Option<String>,
    project_version: Option<String>,
    part: Option<String>,
    unclaimed: Option<String>,
}

/// The records as stored, one JSON line each, in the order of the log: what an agent's spool held, after the server.
/// They are of no project: a scope's key is refused in words.
async fn records<S: Store>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<RecordsQuestion>) -> Response {
    check!(api, headers);
    let given = [("project", &q.project), ("project_version", &q.project_version), ("part", &q.part), ("unclaimed", &q.unclaimed)];
    if let Some((key, _)) = given.iter().find(|(_, v)| v.is_some()) {
        return refuse(StatusCode::BAD_REQUEST, &of_no_project_words(key));
    }
    let k = or_answer!(number(&q.k, "k"));
    let producer = match q.producer.as_deref().map(|p| if p.len() == 32 { u128::from_str_radix(p, 16).ok().map(Id128) } else { None }) {
        Some(None) => return refuse(StatusCode::BAD_REQUEST, "producer takes an identifier of 32 hexadecimal digits"),
        Some(Some(p)) => Some(p),
        None => None,
    };
    // Not past the end of the published log.
    let k = or_answer!(k_for(&api, k).await);
    let rows = match api.store.read_lines(&api.tenant, Some(k)).await {
        Ok(rows) => rows,
        Err(e) => return not_now(e),
    };
    // The lines as they arrived.
    let mut text = String::new();
    for row in rows.iter().filter(|row| producer.is_none_or(|p| row.stored.record.producer == p)) {
        text.push_str(&row.line);
        text.push('\n');
    }
    ([(header::CONTENT_TYPE, "application/x-ndjson")], text).into_response()
}

// ---- Metrics: what a workload and its hosts used, over a window that ends at V. ----

const MAX_WINDOW_NS: u64 = 30 * 24 * 3_600 * 1_000_000_000;
const MAX_SUBJECTS: usize = 64;
const MAX_ROWS: usize = 2_000_000;
const POINTS: usize = 360;
const DEFAULT_INTERVAL_NS: u64 = 15_000_000_000;
/// The overview answers at most this many steps, and this many bytes.
const OVERVIEW_STEPS: usize = 240;
const OVERVIEW_BYTES: usize = 8 * 1024 * 1024;

/// What one chart line is of.
enum Select {
    Cgroup(String),
    Process(infr_model::v2::ProcessKey),
}

struct Chart {
    producer: Id128,
    kind: &'static str,
    label: String,
    select: Select,
    /// The workload's processes in it.
    members: Vec<infr_model::v2::ProcessKey>,
}

/// A cgroup subject's canonical JSON up to its inode: every incarnation at that path starts so.
fn cgroup_prefix(path: &str) -> String {
    let full = serde_json::to_string(&infr_model::v2::Subject::Cgroup { path: path.to_string(), inode: 0 }).unwrap_or_default();
    full.find("\"inode\"").map_or(full.clone(), |i| full[..i].to_string())
}

fn process_subject(key: &infr_model::v2::ProcessKey) -> String {
    serde_json::to_string(&infr_model::v2::Subject::Process { key: key.clone() }).unwrap_or_default()
}

/// The cgroup that is wholly this member's workload, and the topmost such: a unit's cgroup above
/// any it made, a pod's for a Kubernetes workload, a container's own. None: the process alone.
fn accounting(member: &infr_resolve::Member, key: &WorkloadKey) -> Option<String> {
    use infr_resolve::WorkloadKind as K;
    let mut path = String::new();
    let mut container_at = None;
    for segment in member.cgroup.split('/').filter(|s| !s.is_empty()) {
        path.push('/');
        path.push_str(segment);
        let template = key.name.strip_suffix("@.service").is_some_and(|stem| segment.starts_with(&format!("{stem}@")) && segment.ends_with(".service"));
        match key.kind {
            K::Unit if segment == key.name || template => return Some(path),
            K::K8s if segment.starts_with("pod") || (segment.contains("-pod") && segment.ends_with(".slice")) => return Some(path),
            _ => {}
        }
        if container_at.is_none() && member.container_id.as_deref().is_some_and(|id| segment.contains(id)) {
            container_at = Some(path.clone());
        }
    }
    match key.kind {
        K::K8s | K::Compose | K::Container => container_at,
        _ => None,
    }
}

/// Whose processes are in a cgroup of a host, in it or below it: one workload's, or more than one.
#[derive(Clone, Copy, PartialEq)]
enum Owner<'a> {
    One(&'a WorkloadKey),
    Many,
}

/// Every cgroup a member of the map is in, and every cgroup above it, on its host, with whose
/// processes are there. Made once for a map, not searched again for each member.
struct Owners<'a>(BTreeMap<(Id128, &'a str), Owner<'a>>);

impl<'a> Owners<'a> {
    fn of(graph: &'a Graph) -> Owners<'a> {
        let mut out: BTreeMap<(Id128, &'a str), Owner<'a>> = BTreeMap::new();
        for w in &graph.workloads {
            for m in &w.members {
                let path = m.cgroup.as_str();
                // The cgroup itself, and each one above it: its path up to each of its slashes.
                for end in path.match_indices('/').map(|(i, _)| i).chain([path.len()]) {
                    let slot = out.entry((m.producer, &path[..end])).or_insert(Owner::One(&w.key));
                    if *slot != Owner::One(&w.key) {
                        *slot = Owner::Many;
                    }
                }
            }
        }
        Owners(out)
    }

    /// Whether a process of another workload, on the same host, is in this cgroup or below it.
    fn shared(&self, path: &str, producer: Id128, key: &WorkloadKey) -> bool {
        self.0.get(&(producer, path)).is_some_and(|owner| *owner != Owner::One(key))
    }
}

/// The charts of a workload's members at V: one for each topmost cgroup wholly the workload's on
/// a host, with every member in it, and one for each member in no such cgroup, by its process.
fn charts_of(found: &infr_resolve::Workload, owners: &Owners) -> Vec<Chart> {
    let key = &found.key;
    let mut charts: Vec<Chart> = Vec::new();
    for m in &found.members {
        match accounting(m, key).filter(|path| !owners.shared(path, m.producer, key)) {
            Some(path) => match charts.iter_mut().find(|c| c.producer == m.producer && matches!(&c.select, Select::Cgroup(p) if *p == path)) {
                Some(chart) => chart.members.push(m.process.clone()),
                None => {
                    let label = path.rsplit('/').next().unwrap_or(&path).to_string();
                    let kind = match key.kind {
                        infr_resolve::WorkloadKind::Unit => "unit",
                        infr_resolve::WorkloadKind::K8s if !path.ends_with(m.container_id.as_deref().unwrap_or("\u{0}")) => "pod",
                        _ => "container",
                    };
                    charts.push(Chart { producer: m.producer, kind, label, select: Select::Cgroup(path), members: vec![m.process.clone()] });
                }
            },
            None => charts.push(Chart { producer: m.producer, kind: "process", label: format!("PID {}", m.process.pid), select: Select::Process(m.process.clone()), members: vec![m.process.clone()] }),
        }
    }
    charts
}

fn add(a: &[crate::rates::Point], b: &[crate::rates::Point]) -> Vec<crate::rates::Point> {
    a.iter()
        .zip(b)
        .map(|(x, y)| crate::rates::Point {
            t: x.t,
            value: match (x.value, y.value) {
                (Some(p), Some(q)) => Some(p + q),
                (p, q) => p.or(q),
            },
            // A process that was not there in a bucket adds nothing to it and takes nothing from its coverage.
            covered: match (x.value, y.value) {
                (Some(_), Some(_)) => x.covered.min(y.covered),
                (Some(_), None) => x.covered,
                (None, _) => y.covered,
            },
            changed: x.changed || y.changed,
        })
        .collect()
}

/// The buckets every series of one answer is cut into, how often the samples were read, and the
/// window's end: nothing after it is a reading in the window.
#[derive(Clone, Copy)]
struct Grid {
    from: u64,
    width: u64,
    n: usize,
    interval: u64,
    end: u64,
    sample_step: Option<u64>,
}

impl Grid {
    /// As `/v1/metrics` cuts its window: buckets of the sampling interval, at most `POINTS` of them.
    fn of_interval(from: u64, to: u64, interval: u64) -> Grid {
        let (width, n) = crate::rates::buckets(from, to, interval, POINTS);
        Grid { from, width, n, interval, end: to, sample_step: None }
    }

    fn with_sample_step(mut self, step: Option<u64>) -> Grid {
        self.sample_step = step;
        self
    }

    fn series(&self, metric: &str, rows: &[&crate::store::SampleRow]) -> crate::rates::Series {
        crate::rates::series_on_stepped(metric, rows, self.from, self.width, self.n, self.interval, self.end, self.sample_step)
    }
}

/// A metric as stored, and the name its series is shown by.
type Names = [(&'static str, &'static str)];
/// Series by the names they are shown by, in the order asked.
type Named = Vec<(&'static str, Vec<crate::rates::Point>)>;
/// A read's rows by host and subject.
type BySubject<'a> = BTreeMap<(Id128, &'a str), Vec<&'a crate::store::SampleRow>>;

fn by_subject(rows: &[crate::store::SampleRow]) -> BySubject<'_> {
    let mut out: BySubject = BTreeMap::new();
    for r in rows {
        out.entry((r.producer, r.subject.as_str())).or_default().push(r);
    }
    out
}

fn named_json(series: &Named) -> serde_json::Map<String, Value> {
    series.iter().map(|(name, points)| ((*name).to_string(), json!(points))).collect()
}

/// Each metric of one subject, as series on the grid; whether every counter among them waits for
/// a second reading; and the subject's first reading in the window.
fn subject_series(rows: &[&crate::store::SampleRow], names: &Names, grid: &Grid) -> (Named, bool, Option<u64>) {
    let mut out = Vec::new();
    let mut waiting = true;
    let first = rows.iter().filter(|r| (grid.from..=grid.end).contains(&r.wall_ns)).map(|r| r.wall_ns).min();
    for (metric, shown) in names {
        let these: Vec<&crate::store::SampleRow> = rows.iter().copied().filter(|r| r.metric == *metric).collect();
        if these.is_empty() {
            continue;
        }
        let s = grid.series(metric, &these);
        waiting &= s.waiting || crate::rates::kind(metric) != crate::rates::Kind::Counter;
        out.push((*shown, s.points));
    }
    let waiting = waiting && !out.is_empty();
    (out, waiting, first)
}

const CGROUP_METRICS: [(&str, &str); 8] = [
    ("cpu_seconds", "cpu_cores"),
    ("cpu_throttled_seconds", "cpu_throttled_cores"),
    ("cpu_limit_cores", "cpu_limit_cores"),
    ("memory_working_set_bytes", "memory_working_set_bytes"),
    ("memory_limit_bytes", "memory_limit_bytes"),
    ("memory_effective_limit_bytes", "memory_effective_limit_bytes"),
    ("oom_kills", "oom_kills"),
    ("tasks", "tasks"),
];
const PROCESS_METRICS: [(&str, &str); 4] = [("cpu_seconds", "cpu_cores"), ("memory_rss_bytes", "memory_rss_bytes"), ("threads", "threads"), ("open_files", "open_files")];
const HOST_METRICS: [(&str, &str); 9] = [
    ("load1", "load1"),
    ("cpus", "cpus"),
    ("memory_total_bytes", "memory_total_bytes"),
    ("memory_available_bytes", "memory_available_bytes"),
    ("pressure_cpu_some_seconds", "pressure_cpu_some"),
    ("pressure_memory_full_seconds", "pressure_memory_full"),
    ("pressure_io_full_seconds", "pressure_io_full"),
    ("oom_kills", "oom_kills"),
    ("tcp_retransmitted_segments", "tcp_retransmits"),
];
const BUSY: [&str; 6] = ["cpu_user_seconds", "cpu_nice_seconds", "cpu_system_seconds", "cpu_irq_seconds", "cpu_softirq_seconds", "cpu_steal_seconds"];

/// The series a workload's charts can have, by the names `/v1/metrics` gives them: what a
/// figure of a workload-metrics query reads with `field`.
pub(crate) fn workload_series() -> Vec<&'static str> {
    let mut names: Vec<&str> = CGROUP_METRICS.iter().chain(&PROCESS_METRICS).map(|(_, shown)| *shown).collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// The same of a host's own series, `cpu_busy_cores` among them: a host-metrics figure's.
pub(crate) fn host_series() -> Vec<&'static str> {
    let mut names: Vec<&str> = HOST_METRICS.iter().map(|(_, shown)| *shown).chain(["cpu_busy_cores"]).collect();
    names.sort_unstable();
    names
}
const DISK_METRICS: [(&str, &str); 3] = [("read_bytes", "read_bytes"), ("write_bytes", "write_bytes"), ("io_seconds", "busy")];
const INTERFACE_METRICS: [(&str, &str); 6] = [("rx_bytes", "rx_bytes"), ("tx_bytes", "tx_bytes"), ("rx_errors", "rx_errors"), ("tx_errors", "tx_errors"), ("rx_dropped", "rx_dropped"), ("tx_dropped", "tx_dropped")];
const MOUNT_METRICS: [(&str, &str); 3] = [("available_bytes", "available_bytes"), ("size_bytes", "size_bytes"), ("inodes_free", "inodes_free")];
/// The subjects of a host's devices, by the start of their canonical JSON.
const DEVICES: [&str; 3] = ["{\"disk\":", "{\"interface\":", "{\"mount\":"];
/// The overview's series: CPU, its limit, and memory.
const OVERVIEW_CGROUP: [(&str, &str); 3] = [("cpu_seconds", "cpu_cores"), ("cpu_limit_cores", "cpu_limit_cores"), ("memory_working_set_bytes", "memory_working_set_bytes")];
const OVERVIEW_PROCESS: [(&str, &str); 2] = [("cpu_seconds", "cpu_cores"), ("memory_rss_bytes", "memory_rss_bytes")];

/// The latest tick at or before the end of the window, per host: what could not be read.
fn latest_ticks(rows: &[crate::store::SampleRow], to: u64) -> BTreeMap<Id128, infr_model::v2::Tick> {
    let mut out: BTreeMap<Id128, (u64, infr_model::v2::Tick)> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.metric == "tick" && r.wall_ns <= to) {
        if let Ok(t) = serde_json::from_str::<infr_model::v2::Tick>(&r.note)
            && out.get(&r.producer).is_none_or(|(at, _)| *at <= r.wall_ns)
        {
            out.insert(r.producer, (r.wall_ns, t));
        }
    }
    out.into_iter().map(|(p, (_, t))| (p, t)).collect()
}

/// The longest sampling interval of these hosts by their latest ticks, or the agent's default.
fn interval_of<'a>(ticks: &BTreeMap<Id128, infr_model::v2::Tick>, hosts: impl IntoIterator<Item = &'a Id128>) -> u64 {
    hosts.into_iter().filter_map(|p| ticks.get(p)).map(|t| t.interval_s.max(1) * 1_000_000_000).max().unwrap_or(DEFAULT_INTERVAL_NS)
}

/// Whether the host reads counters at all, by the `metrics` capability its agent reported.
fn metrics_off(graph: &Graph, producer: Id128) -> bool {
    graph.producers.iter().find(|p| p.producer == producer).is_some_and(|p| p.capabilities.iter().any(|c| c.name == "metrics" && c.state == infr_model::v2::CapState::Absent))
}

/// The reason a tick gave for something it could not read about this path, if it gave one.
fn failed_for(tick: Option<&infr_model::v2::Tick>, what: &str, label: &str) -> Option<String> {
    let scope = tick?.scopes.iter().find(|s| s.scope == infr_model::v2::Scope::Metrics { what: what.to_string() })?;
    let reason = scope.reason.as_deref()?;
    reason.split("; ").find(|part| part.contains(label)).map(str::to_string)
}

fn state(off: bool, rows: usize, waiting: bool, failed: Option<String>) -> Value {
    match (off, rows, waiting, failed) {
        (true, _, _, _) => json!("off"),
        (_, 0, _, Some(why)) => json!({ "failed": why }),
        (_, 0, _, None) => json!("none"),
        (_, _, true, _) => json!("waiting"),
        (_, _, _, Some(why)) => json!({ "partly": why }),
        _ => json!("ok"),
    }
}

/// One incarnation of a chart's subject: a cgroup made again under its path is another.
struct Incarnation {
    subject: String,
    first: Option<u64>,
    series: Named,
    cpu_from_processes: bool,
}

/// One chart's series, each incarnation apart, and its state.
struct Charted {
    incarnations: Vec<Incarnation>,
    state: Value,
}

/// One chart's series on the grid, from the rows read: a cgroup's every incarnation, with its
/// processes' CPU where the cgroup keeps none, or a process's own.
fn chart_series(c: &Chart, by: &BySubject, grid: &Grid, names: (&Names, &Names), off: bool, tick: Option<&infr_model::v2::Tick>) -> Charted {
    match &c.select {
        Select::Cgroup(path) => {
            let prefix = cgroup_prefix(path);
            let mut incarnations = Vec::new();
            let mut total = 0;
            let mut all_waiting = true;
            for ((_, subject), these) in by.range((c.producer, "")..).take_while(|((p, _), _)| *p == c.producer).filter(|((_, s), _)| s.starts_with(&prefix)) {
                let (mut series, waiting, first) = subject_series(these, names.0, grid);
                // No CPU of its own: a v1 controller that does not keep it apart. Its processes' CPU stands in, and says so.
                let from_processes = !series.iter().any(|(name, _)| *name == "cpu_cores");
                if from_processes {
                    let mut sum: Option<Vec<crate::rates::Point>> = None;
                    for member in &c.members {
                        if let Some(prows) = by.get(&(c.producer, process_subject(member).as_str())) {
                            let cpu: Vec<&crate::store::SampleRow> = prows.iter().copied().filter(|r| r.metric == "cpu_seconds").collect();
                            let s = grid.series("cpu_seconds", &cpu).points;
                            sum = Some(match sum {
                                Some(acc) => add(&acc, &s),
                                None => s,
                            });
                        }
                    }
                    if let Some(points) = sum {
                        series.push(("cpu_cores", points));
                    }
                }
                total += these.len();
                all_waiting &= waiting;
                incarnations.push(Incarnation { subject: (*subject).to_string(), first, series, cpu_from_processes: from_processes });
            }
            Charted { incarnations, state: state(off, total, all_waiting, failed_for(tick, "cgroups", path)) }
        }
        Select::Process(key) => {
            let subject = process_subject(key);
            let these = by.get(&(c.producer, subject.as_str())).cloned().unwrap_or_default();
            let (series, waiting, first) = subject_series(&these, names.1, grid);
            let state = state(off, these.len(), waiting, failed_for(tick, "processes", &format!("PID {}", key.pid)));
            Charted { incarnations: vec![Incarnation { subject, first, series, cpu_from_processes: false }], state }
        }
    }
}

/// A chart as `/v1/metrics` says it.
fn chart_json(c: &Chart, charted: &Charted) -> Value {
    let incarnations: Vec<Value> = charted.incarnations.iter().map(|i| json!({ "subject": i.subject, "first": i.first, "series": named_json(&i.series), "cpu_from_processes": i.cpu_from_processes })).collect();
    match &c.select {
        Select::Cgroup(path) => json!({ "producer": c.producer.to_string(), "kind": c.kind, "label": c.label, "path": path, "made_again": incarnations.len().saturating_sub(1), "incarnations": incarnations, "state": charted.state }),
        Select::Process(_) => json!({ "producer": c.producer.to_string(), "kind": "process", "label": c.label, "made_again": 0, "incarnations": incarnations, "state": charted.state }),
    }
}

/// A host's own charts: its series and busy CPU, optionally its disks, interfaces and mounts,
/// and what its agent could not read. The workload route's host part and the host route are this.
fn host_part(producer: Id128, by: &BySubject, grid: &Grid, off: bool, tick: Option<&infr_model::v2::Tick>, include_devices: bool) -> serde_json::Map<String, Value> {
    let host_rows = by.get(&(producer, "\"host\"")).cloned().unwrap_or_default();
    let (mut series, waiting, _) = subject_series(&host_rows, &HOST_METRICS, grid);
    // The CPU that was busy: every mode but idle and waiting for I/O.
    let mut busy: Option<Vec<crate::rates::Point>> = None;
    for mode in BUSY {
        let these: Vec<&crate::store::SampleRow> = host_rows.iter().copied().filter(|r| r.metric == mode).collect();
        if !these.is_empty() {
            let s = grid.series(mode, &these).points;
            busy = Some(match busy {
                Some(acc) => add(&acc, &s),
                None => s,
            });
        }
    }
    if let Some(points) = busy {
        series.push(("cpu_busy_cores", points));
    }
    let mut devices = Vec::new();
    if include_devices {
        for ((_, subject), these) in by.range((producer, "")..).take_while(|((p, _), _)| *p == producer) {
            let names: &Names = if subject.starts_with(DEVICES[0]) {
                &DISK_METRICS
            } else if subject.starts_with(DEVICES[1]) {
                &INTERFACE_METRICS
            } else if subject.starts_with(DEVICES[2]) {
                &MOUNT_METRICS
            } else {
                continue;
            };
            let (series, _, _) = subject_series(these, names, grid);
            devices.push(json!({ "subject": subject, "series": named_json(&series) }));
        }
    }
    let failed = failed_for(tick, "host", "");
    let mut out = serde_json::Map::new();
    out.insert("producer".into(), json!(producer.to_string()));
    out.insert("series".into(), Value::Object(named_json(&series)));
    out.insert("devices".into(), json!(devices));
    out.insert("state".into(), state(off, host_rows.len(), waiting, failed));
    out.insert("could_not_read".into(), json!(tick.map(|t| t.scopes.iter().filter(|s| !s.complete).collect::<Vec<_>>())));
    out
}

/// One host's samples between two times by K: its ticks, the subjects of these charts, and,
/// when requested, the host's own series and/or its devices'.
fn host_query(producer: Id128, charts: &[&Chart], include_host: bool, include_devices: bool, include_cgroup_members: bool, since: u64, to: u64, k: u64, limit: usize) -> crate::store::SampleQuery {
    let mut exact: Vec<String> = vec![String::new()];
    let mut prefixes: Vec<String> = Vec::new();
    if include_host {
        exact.push("\"host\"".to_string());
    }
    if include_devices {
        prefixes.extend(DEVICES.map(str::to_string));
    }
    exact.extend(
        charts
            .iter()
            .filter(|c| include_cgroup_members || matches!(c.select, Select::Process(_)))
            .flat_map(|c| c.members.iter().map(process_subject)),
    );
    prefixes.extend(charts.iter().filter_map(|c| if let Select::Cgroup(p) = &c.select { Some(cgroup_prefix(p)) } else { None }));
    crate::store::SampleQuery { producer: Some(producer), subjects: Some(exact), subject_prefixes: Some(prefixes), limit: Some(limit), from_wall_ns: since, to_wall_ns: to, k }
}

/// Auto-choose a ClickHouse downsampling step that never exceeds `Grid::of_interval`'s bucket width
/// (`span / POINTS`), activating once the grid bucket reaches >= 60s (i.e. >= 6h windows).
fn sample_step_ns(from: u64, to: u64) -> Option<u64> {
    let step = to.saturating_sub(from) / POINTS as u64;
    (step >= 60_000_000_000).then_some(step)
}

/// At most this many reads of samples run at once; the rest wait their turn.
pub const SAMPLE_READS: usize = 12;
static SAMPLE_TURNS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(SAMPLE_READS);

/// One read per host, by K, from three intervals before the window so that its first stretch has
/// a reading before it, to three intervals after it so that its last stretch has the reading
/// that ends it, and no more than `MAX_ROWS` samples in all. Of what was read after the window,
/// only what `through_end` keeps is answered.
///
/// Modern cgroup v2 workloads account CPU directly on the cgroup, so `include_cgroup_members` starts
/// false (skipping dozens of redundant process subjects per pod). If any cgroup chart lacks
/// `cpu_cores`, callers do a targeted fallback read for just those cgroups' member processes.
#[allow(clippy::too_many_arguments)]
async fn read_hosts<S: Store>(api: &Api<S>, hosts: &BTreeSet<Id128>, charts: &[&Chart], include_host: bool, include_devices: bool, from: u64, to: u64, k: u64, step_ns: Option<u64>, metrics: Option<&[&str]>) -> Result<Vec<crate::store::SampleRow>, Early> {
    let mut rows = read_hosts_raw(api, hosts, charts, include_host, include_devices, false, from, to, k, step_ns, metrics).await?;
    // Legacy cgroup v1 fallback: if any cgroup chart has no cgroup `cpu_seconds` sample, fetch its member processes.
    let missing_cpu: Vec<&Chart> = charts
        .iter()
        .copied()
        .filter(|c| {
            if let Select::Cgroup(path) = &c.select {
                let prefix = cgroup_prefix(path);
                !rows.iter().any(|r| r.producer == c.producer && r.subject.starts_with(&prefix) && r.metric == "cpu_seconds")
            } else {
                false
            }
        })
        .collect();
    if !missing_cpu.is_empty() {
        let missing_hosts: BTreeSet<Id128> = missing_cpu.iter().map(|c| c.producer).collect();
        let extra = read_hosts_raw(api, &missing_hosts, &missing_cpu, false, false, true, from, to, k, step_ns, metrics).await?;
        rows.extend(extra);
    }
    Ok(rows)
}

#[allow(clippy::too_many_arguments)]
async fn read_hosts_raw<S: Store>(api: &Api<S>, hosts: &BTreeSet<Id128>, charts: &[&Chart], include_host: bool, include_devices: bool, include_cgroup_members: bool, from: u64, to: u64, k: u64, step_ns: Option<u64>, metrics: Option<&[&str]>) -> Result<Vec<crate::store::SampleRow>, Early> {
    let pad = step_ns.unwrap_or(3 * DEFAULT_INTERVAL_NS).max(3 * DEFAULT_INTERVAL_NS);
    let since = from.saturating_sub(pad);
    let until = to.saturating_add(3 * DEFAULT_INTERVAL_NS);
    let mut rows: Vec<crate::store::SampleRow> = Vec::new();
    for producer in hosts {
        let mine: Vec<&Chart> = charts.iter().copied().filter(|c| c.producer == *producer).collect();
        let query = host_query(*producer, &mine, include_host, include_devices, include_cgroup_members, since, until, k, MAX_ROWS + 1 - rows.len());
        let read = {
            let Ok(_turn) = SAMPLE_TURNS.acquire().await else { return Err(early(refuse(StatusCode::SERVICE_UNAVAILABLE, "the server is stopping"))) };
            match api.store.read_samples_stepped(&api.tenant, &query, step_ns, metrics).await {
                Ok(read) => read,
                // Past the read's own part of the database: a shorter window takes less.
                Err(StoreError::Unavailable(why)) => match crate::app_logs::limit_passed(&why) {
                    Some(what) => {
                        eprintln!("infr-server: a read of samples was refused: {why}");
                        return Err(early(refuse(StatusCode::BAD_REQUEST, &format!("the window needs more {what} than one read of samples may take: ask a shorter window"))));
                    }
                    None => return Err(not_now_early(StoreError::Unavailable(why))),
                },
            }
        };
        if rows.len() + read.len() > MAX_ROWS {
            return Err(early(refuse(StatusCode::BAD_REQUEST, &format!("the window holds more than {MAX_ROWS} samples: ask a shorter one"))));
        }
        rows.extend(through_end(read, to));
    }
    Ok(rows)
}

/// The rows of a read that are in a window ending at `to`, and each counter's first reading after
/// it where the counter was read in the window: the difference that crosses the end then has its
/// share in the last bucket. Anything else read after the end is no reading in the window: a
/// gauge's value then, or a subject first read then.
fn through_end(rows: Vec<crate::store::SampleRow>, to: u64) -> Vec<crate::store::SampleRow> {
    use crate::rates::{Kind, kind};
    fn key(r: &crate::store::SampleRow) -> (Id128, &str, &str) {
        (r.producer, &r.subject, &r.metric)
    }
    if rows.iter().all(|r| r.wall_ns <= to) {
        return rows;
    }
    let keep: Vec<bool> = {
        // Each counter's first reading after the end, and those of them read in the window too.
        let mut next: BTreeMap<(Id128, &str, &str), u64> = BTreeMap::new();
        for r in rows.iter().filter(|r| r.wall_ns > to && kind(&r.metric) == Kind::Counter) {
            let t = next.entry(key(r)).or_insert(r.wall_ns);
            *t = (*t).min(r.wall_ns);
        }
        let inside: BTreeSet<(Id128, &str, &str)> = rows.iter().filter(|r| r.wall_ns <= to).map(key).filter(|k| next.contains_key(k)).collect();
        rows.iter().map(|r| r.wall_ns <= to || (inside.contains(&key(r)) && next.get(&key(r)) == Some(&r.wall_ns))).collect()
    };
    rows.into_iter().zip(keep).filter_map(|(r, kept)| kept.then_some(r)).collect()
}

/// A window: from and to, in nanoseconds since 1970, at most 30 days long.
fn chart_window(q: &Question) -> Result<(u64, u64), Early> {
    let (Some(from), Some(to)) = (number(&q.from, "from")?, number(&q.to, "to")?) else {
        return Err(early(refuse(StatusCode::BAD_REQUEST, "a chart is of a window: give from and to, in nanoseconds since 1970")));
    };
    if to <= from || to - from > MAX_WINDOW_NS {
        return Err(early(refuse(StatusCode::BAD_REQUEST, "a window ends after it begins and is at most 30 days long")));
    }
    Ok((from, to))
}

/// The time a workload's members are chosen at: `members_at`, in the window, or its end.
fn members_at(q: &Question, from: u64, to: u64) -> Result<u64, Early> {
    match number(&q.members_at, "members_at")? {
        None => Ok(to),
        Some(at) if (from..=to).contains(&at) => Ok(at),
        Some(at) => Err(early(refuse(StatusCode::BAD_REQUEST, &format!("members_at is a time in the window, from {from} to {to}, not {at}")))),
    }
}

pub(crate) async fn metrics<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = or_asked!(crate::questions::workload_metrics(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &q.scope).await);
    let workload = or_answer!(crate::api_service::ScopedWorkload::new(&q.key, asking.as_ref().map(|a| (a.version, &a.project))));
    let key = workload.key;
    // With a project, the workload is named with the project's clusters; of what no project
    // claims, with those of the map that lists it.
    let cluster = association(q.cluster);
    let listed = match q.scope.unclaimed {
        true => Some(or_answer!(crate::unclaimed::listed(&api, cluster.as_ref()).await)),
        false => None,
    };
    let associations = match (&asking, &listed) {
        (Some(a), _) => a.project.associations(),
        (None, Some(l)) => l.associations.clone(),
        (None, None) => cluster.into_iter().collect(),
    };
    let (from, to, v) = (q.from, q.to, q.members_at);
    let rules = rules_of(q.lookback_s);
    let k = or_answer!(k_for(&api, q.k).await);
    // Who the workload is at V, `members_at` or the window's end: one answer of the map, by the
    // same K. A workload one host names is made from that host's records alone, so only they are read.
    let only = key.authority.strip_prefix("host:").and_then(|p| u128::from_str_radix(p, 16).ok()).map(Id128);
    let a = match only {
        Some(producer) => {
            let hosts = BTreeSet::from([producer]);
            or_answer!(answer_topology(&api, When::At(v), k, &rules, associations, Some(&hosts)).await)
        }
        None => or_answer!(answer_topology(&api, When::At(v), k, &rules, associations, None).await),
    };
    let found = a.graph.workloads.iter().find(|w| &w.key == key);
    let hosts = or_answer!(workload.member_hosts(found));
    if let Some(why) = listed.as_ref().and_then(|l| l.claimed_words(key, &hosts)) {
        return refuse(StatusCode::NOT_FOUND, &why);
    }
    let Some(found) = found else {
        return refuse(StatusCode::NOT_FOUND, &format!("{} is not found at {} by K {}", key.name, a.at, a.k));
    };
    let charts = charts_of(found, &Owners::of(&a.graph));
    if charts.len() + hosts.len() > MAX_SUBJECTS {
        return refuse(StatusCode::BAD_REQUEST, &format!("{} has {} subjects to chart, more than the {MAX_SUBJECTS} one answer takes", key.name, charts.len() + hosts.len()));
    }
    let include_hosts = q.hosts;
    let include_devices = q.hosts && q.devices;
    let step = sample_step_ns(from, to);
    let rows = or_answer!(read_hosts(&api, &hosts, &charts.iter().collect::<Vec<_>>(), include_hosts, include_devices, from, to, a.k, step, None).await);
    let ticks = latest_ticks(&rows, to);
    let interval = interval_of(&ticks, &hosts);
    let grid = Grid::of_interval(from, to, interval).with_sample_step(step);
    let by = by_subject(&rows);
    let out_charts: Vec<Value> = charts.iter().map(|c| chart_json(c, &chart_series(c, &by, &grid, (&CGROUP_METRICS, &PROCESS_METRICS), metrics_off(&a.graph, c.producer), ticks.get(&c.producer)))).collect();
    let out_hosts: Vec<Value> = if include_hosts {
        hosts.iter().map(|p| Value::Object(host_part(*p, &by, &grid, metrics_off(&a.graph, *p), ticks.get(p), include_devices))).collect()
    } else {
        Vec::new()
    };
    let out = with_project(json!({ "at": a.at, "members_at": a.at, "k": a.k, "from": from, "to": to, "interval_ns": interval, "workload": key, "charts": out_charts, "hosts": out_hosts }), &asking);
    Json(crate::unclaimed::with_moment(out, listed.as_ref().map(|l| &l.moment))).into_response()
}

/// A host alone: the workload route's host part, for the host's own subjects and no workload.
/// Of a project, one of its hosts alone: any other is refused before anything is read.
async fn host_metrics<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = or_asked!(crate::questions::host_metrics(&Params::of(raw.as_deref())));
    let (producer, from, to) = (q.producer, q.from, q.to);
    let asking = or_answer!(asking(&api, &q.scope).await);
    if let Some(a) = &asking
        && !crate::projects::Membership::new(&a.project, &[]).hosts().contains(&producer)
    {
        return refuse(StatusCode::BAD_REQUEST, &format!("host {producer} is not one of project {}'s hosts at version {}", a.name, a.version));
    }
    let k = or_answer!(k_for(&api, q.k).await);
    let step = sample_step_ns(from, to);
    let rows = or_answer!(read_hosts(&api, &[producer].into(), &[], true, q.devices, from, to, k, step, None).await);
    let ticks = latest_ticks(&rows, to);
    let interval = interval_of(&ticks, [&producer]);
    let part = host_part(producer, &by_subject(&rows), &Grid::of_interval(from, to, interval).with_sample_step(step), false, ticks.get(&producer), q.devices);
    let mut out = serde_json::Map::new();
    out.insert("k".into(), json!(k));
    out.insert("from".into(), json!(from));
    out.insert("to".into(), json!(to));
    out.insert("interval_ns".into(), json!(interval));
    out.extend(part);
    Json(with_project(Value::Object(out), &asking)).into_response()
}

/// One contributor's value in each bucket, and how much of the bucket it covers: the
/// incarnations of its subject joined over the time each covers, never added, as one cgroup made
/// again follows the one before it. A limit is the latest incarnation's.
fn joined(incarnations: &[Incarnation], shown: &str, n: usize) -> Vec<Option<(f64, f64)>> {
    let limit = crate::rates::kind(shown) == crate::rates::Kind::Limit;
    let mut order: Vec<&Incarnation> = incarnations.iter().collect();
    order.sort_by_key(|i| i.first);
    (0..n)
        .map(|b| {
            let points: Vec<(f64, f64)> = order.iter().filter_map(|i| i.series.iter().find(|(name, _)| *name == shown).and_then(|(_, p)| p.get(b))).filter_map(|p| p.value.map(|v| (v, p.covered))).collect();
            match points.as_slice() {
                [] => None,
                [one] => Some(*one),
                _ if limit => points.last().copied(),
                _ => {
                    let weight: f64 = points.iter().map(|(_, c)| c.max(1e-9)).sum();
                    Some((points.iter().map(|(v, c)| v * c.max(1e-9)).sum::<f64>() / weight, weight.min(1.0)))
                }
            }
        })
        .collect()
}

/// Contributors added in each bucket: the sum of those with a value, the least coverage among
/// them, and how many they were.
fn total(parts: &[Vec<Option<(f64, f64)>>], n: usize) -> Value {
    let (mut values, mut covered, mut reporting) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
    for b in 0..n {
        let present: Vec<(f64, f64)> = parts.iter().filter_map(|p| p.get(b).copied().flatten()).collect();
        values.push((!present.is_empty()).then(|| present.iter().map(|(v, _)| v).sum::<f64>()));
        covered.push(present.iter().map(|(_, c)| *c).reduce(f64::min).unwrap_or(0.0));
        reporting.push(present.len());
    }
    json!({ "values": values, "covered": covered, "reporting": reporting })
}

/// The fewest bytes one workload's figures take over `n` steps: in each of its three totals, each
/// step's value (at least "0.0", or "null"), coverage (at least "0.0") and count (at least "0"),
/// each with a comma but the last. More workloads than `OVERVIEW_BYTES` holds of these cannot
/// be answered, and are refused before anything is built.
fn least_bytes(n: usize) -> usize {
    3 * (10 * n).saturating_sub(3)
}

/// Bytes held up to `max`: a write past them fails, and so stops what was writing.
struct Capped {
    bytes: Vec<u8>,
    max: usize,
}

impl std::io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len() + buf.len() > self.max {
            return Err(std::io::Error::other("past the bytes the answer may take"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A list made an item at a time as it is written: once writing stops, the rest is never made.
struct Lazily<'a>(std::cell::RefCell<Option<Box<dyn Iterator<Item = Value> + 'a>>>);

impl serde::Serialize for Lazily<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.borrow_mut().take().into_iter().flatten())
    }
}

/// An answer as bytes, or refused once it passes `max`: what would follow is never written.
fn sized(answer: &impl serde::Serialize, max: usize) -> Result<Vec<u8>, String> {
    let mut out = Capped { bytes: Vec::new(), max };
    match serde_json::to_writer(&mut out, answer) {
        Ok(()) => Ok(out.bytes),
        Err(e) if e.is_io() => Err(format!("the answer is more than the {max} bytes the overview answers")),
        Err(e) => Err(e.to_string()),
    }
}

/// The overview's answer, its workloads made as they are written.
#[derive(serde::Serialize)]
struct OverviewAnswer<'a> {
    at: u64,
    members_at: u64,
    k: u64,
    from: u64,
    to: u64,
    step_ns: u64,
    steps: Vec<u64>,
    samples_read: usize,
    workloads: Lazily<'a>,
    says: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<Value>,
}

const OVERVIEW_SAYS: &str = "each workload's CPU and memory over one grid, made as /v1/metrics makes its charts: each contributor is a cgroup wholly the workload's on one host, or a process alone; a cgroup made again is joined to the one before it, and contributors are added. Memory is a cgroup's working set, or a process's resident memory. In each bucket, reporting is how many of `of` contributors had a value: a total from fewer is that much short. Each contributor gives its own values too, before they are added, and its pod's name when it is one.";

/// Every workload's CPU and memory at once, by its members at `members_at` or the window's end.
/// Of a project, its workload parts alone: whose each cgroup is is made against the whole map,
/// with the project's clusters, and only then are the workloads cut to its parts, before any
/// sample is read and before the answer is sized.
async fn overview<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<Question>) -> Response {
    check!(api, headers);
    let asked = or_answer!(read_question(&q, Some(crate::questions::NOT_UNCLAIMED)));
    let (from, to) = or_answer!(chart_window(&q));
    let Some(step_s) = q.step_s.as_deref() else { return refuse(StatusCode::BAD_REQUEST, "give step_s, the seconds each step of the overview takes") };
    let Some(step_ns) = step_s.parse::<f64>().ok().filter(|s| s.is_finite() && *s >= 1.0).map(|s| (s * 1e9) as u64) else {
        return refuse(StatusCode::BAD_REQUEST, &format!("step_s takes seconds, at least 1, not {step_s}"));
    };
    let span = to - from;
    let n = span.div_ceil(step_ns) as usize;
    if n > OVERVIEW_STEPS {
        return refuse(StatusCode::BAD_REQUEST, &format!("{n} steps is more than the {OVERVIEW_STEPS} the overview answers: ask a longer step"));
    }
    let width = span.div_ceil(n as u64);
    let v = or_answer!(members_at(&q, from, to));
    let of = or_answer!(Of::read(&api, &asked).await);
    let k = or_answer!(k_for(&api, asked.k).await);
    let a = or_answer!(answer_topology(&api, When::At(v), k, &asked.rules, of.associations(&asked), None).await);
    // Whose each cgroup is, of every workload of the map: a part's cgroup that another workload
    // shares is shared whatever is asked. Then the workloads asked: all, or the project's.
    let owners = Owners::of(&a.graph);
    let workloads: Vec<&infr_resolve::Workload> = a.graph.workloads.iter().filter(|w| of.holds(&w.key)).collect();
    // Refused before a chart is made or a sample read, when the figures alone cannot fit.
    let count = workloads.len();
    let least = count.saturating_mul(least_bytes(n));
    if least > OVERVIEW_BYTES {
        return refuse(StatusCode::BAD_REQUEST, &format!("{count} workloads of {n} steps take at least {least} bytes, more than the {OVERVIEW_BYTES} the overview answers: ask fewer steps, or for one cluster"));
    }
    let per: Vec<(&infr_resolve::Workload, Vec<Chart>)> = workloads.into_iter().map(|w| (w, charts_of(w, &owners))).collect();
    let all: Vec<&Chart> = per.iter().flat_map(|(_, charts)| charts).collect();
    let hosts: BTreeSet<Id128> = all.iter().map(|c| c.producer).collect();
    const OVERVIEW_METRICS: [&str; 5] = ["cpu_seconds", "cpu_limit_cores", "memory_working_set_bytes", "memory_rss_bytes", "tick"];
    let step_opt = (width >= 60_000_000_000).then_some(width);
    let rows = or_answer!(read_hosts(&api, &hosts, &all, false, false, from, to, a.k, step_opt, Some(&OVERVIEW_METRICS)).await);
    let ticks = latest_ticks(&rows, to);
    let by = by_subject(&rows);
    let one = |w: &infr_resolve::Workload, charts: &[Chart]| -> Value {
        // On the overview's grid, at the sampling interval of the workload's own hosts.
        let grid = Grid { from, width, n, interval: interval_of(&ticks, charts.iter().map(|c| &c.producer)), end: to, sample_step: step_opt };
        let charted: Vec<Charted> = charts.iter().map(|c| chart_series(c, &by, &grid, (&OVERVIEW_CGROUP, &OVERVIEW_PROCESS), metrics_off(&a.graph, c.producer), ticks.get(&c.producer))).collect();
        let memory = |c: &Chart| if matches!(c.select, Select::Process(_)) { "memory_rss_bytes" } else { "memory_working_set_bytes" };
        let parts = |shown: &dyn Fn(&Chart) -> &'static str| charts.iter().zip(&charted).map(|(c, d)| joined(&d.incarnations, shown(c), n)).collect::<Vec<_>>();
        let contributors: Vec<Value> = charts
            .iter()
            .zip(&charted)
            .map(|(c, d)| {
                let path = if let Select::Cgroup(p) = &c.select { Some(p) } else { None };
                // Its own values, before contributors are added: a pod is ranked as itself.
                let own = |shown: &str| joined(&d.incarnations, shown, n).into_iter().map(|p| p.map(|(v, _)| v)).collect::<Vec<_>>();
                let pod = w.members.iter().find(|m| m.producer == c.producer && c.members.contains(&m.process)).and_then(|m| m.pod.as_deref());
                json!({
                    "producer": c.producer.to_string(), "kind": c.kind, "label": c.label, "path": path, "pod": pod,
                    "memory": if path.is_some() { "working_set" } else { "rss" },
                    "cpu_from_processes": d.incarnations.iter().any(|i| i.cpu_from_processes),
                    "made_again": if path.is_some() { d.incarnations.len().saturating_sub(1) } else { 0 },
                    "state": d.state,
                    "cpu_cores": own("cpu_cores"), "memory_bytes": own(memory(c)),
                })
            })
            .collect();
        json!({
            "workload": w.key,
            "of": charts.len(),
            "contributors": contributors,
            "cpu_cores": total(&parts(&|_| "cpu_cores"), n),
            "cpu_limit_cores": total(&parts(&|_| "cpu_limit_cores"), n),
            "memory_bytes": total(&parts(&memory), n),
        })
    };
    // Each workload's figures are made as they are written, and none after the bytes are passed.
    let made = std::cell::Cell::new(0usize);
    let each = per.iter().map(|(w, charts)| {
        made.set(made.get() + 1);
        one(w, charts)
    });
    let out = OverviewAnswer {
        at: a.at,
        members_at: a.at,
        k: a.k,
        from,
        to,
        step_ns: width,
        steps: (0..n as u64).map(|i| from + i * width).collect(),
        samples_read: rows.len(),
        workloads: Lazily(std::cell::RefCell::new(Some(Box::new(each)))),
        says: OVERVIEW_SAYS,
        project: of.asking.as_ref().map(Asking::said),
    };
    match sized(&out, OVERVIEW_BYTES) {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
        Err(why) => refuse(StatusCode::BAD_REQUEST, &format!("{why}: it passed them at workload {} of {count}. Ask fewer steps, or for one cluster", made.get())),
    }
}

// ---- Listening sockets: what listened where at V, and what changed between two times. ----

/// The listening sockets at V by K, and each host's coverage. Of a project, read from its hosts'
/// runs alone, its holders named by its clusters, and only the sockets its workloads hold kept.
async fn listening<S: Store>(api: &Api<S>, of: &Of, at: When, k: u64, rules: &Rules) -> Result<(u64, infr_resolve::Listening), Early> {
    let hosts = of.hosts();
    let Read { at, records, ranges, .. } = read_among(api, at, k, rules, hosts.as_ref()).await?;
    let rules = rules.clone();
    // Without a project, socket holders use host-local workload names.
    let associations = of.asking.as_ref().map(|a| a.project.associations()).unwrap_or_default();
    let work = tokio::task::spawn_blocking(move || infr_resolve::listening_in(&Evidence { records: &records, associations: &associations }, &ranges, at, k, &rules));
    let found = work.await.map_err(|_| early(refuse(StatusCode::INTERNAL_SERVER_ERROR, "the resolver failed on this question")))?;
    Ok((at, found))
}

const LISTENERS_SAY: &str = "TCP listening sockets; UDP and ports published only by NAT rules are not sockets the agent reads";

async fn listeners<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<Question>) -> Response {
    check!(api, headers);
    let asked = or_answer!(read_question(&q, Some(crate::questions::HOSTS_UNCLAIMED)));
    let at = or_answer!(when(&q.at));
    let of = or_answer!(Of::read(&api, &asked).await);
    let k = or_answer!(k_for(&api, asked.k).await);
    let at = or_answer!(of.when(&api, at, k, &asked.rules).await);
    let (at, mut found) = or_answer!(listening(&api, &of, at, k, &asked.rules).await);
    found.listeners.retain(|l| of.holds_socket(l));
    Json(of.said(json!({ "at": at, "k": k, "listeners": found.listeners, "producers": found.producers, "says": LISTENERS_SAY }))).into_response()
}

/// Whether a socket seen at both times changed hands: whether the processes that hold it differ.
/// A holder whose workload came to be known, or changed, is the same holder. It is said for sure
/// only where every holder was known at both times and the host was covered at both: otherwise
/// what differs may be only what was not seen, and the reason is given.
enum Handed {
    No,
    Yes,
    Unknown(&'static str),
}

fn handed(before: &infr_resolve::ListenerView, after: &infr_resolve::ListenerView, covered: bool) -> Handed {
    fn processes(v: &infr_resolve::ListenerView) -> BTreeSet<&infr_model::v2::ProcessKey> {
        v.holders.iter().map(|h| &h.process).collect()
    }
    if processes(before) == processes(after) {
        Handed::No
    } else if !(before.holders_complete && after.holders_complete) {
        Handed::Unknown("not every holder was known at both times")
    } else if !covered {
        Handed::Unknown("the host was not covered at both times")
    } else {
        Handed::Yes
    }
}

/// What changed between two times, by one K, host by host: sockets that went, sockets that came,
/// and sockets whose holders changed while they stayed, or may have. A host not covered at either
/// time is "unknown": what is missing there may have stopped, or may only not have been seen.
/// Of a project: the sockets its workloads hold at either time, on its hosts. A socket handed
/// between one of its workloads and another workload changed hands, and names that other one.
async fn listeners_diff<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<Question>) -> Response {
    check!(api, headers);
    let asked = or_answer!(read_question(&q, Some(crate::questions::HOSTS_UNCLAIMED)));
    let (Some(from), Some(to)) = (or_answer!(number(&q.from, "from")), or_answer!(number(&q.to, "to"))) else {
        return refuse(StatusCode::BAD_REQUEST, "a diff is between two times: give from and to");
    };
    let of = or_answer!(Of::read(&api, &asked).await);
    let k = or_answer!(k_for(&api, asked.k).await);
    let (_, mut before) = or_answer!(listening(&api, &of, When::At(from), k, &asked.rules).await);
    let (_, mut after) = or_answer!(listening(&api, &of, When::At(to), k, &asked.rules).await);
    of.keep_sockets(&mut before, &mut after);
    let covered = |l: &infr_resolve::Listening, p: Id128| l.producers.iter().any(|v| v.producer == p && matches!(v.coverage, infr_resolve::Covered::Yes));
    let hosts: BTreeSet<Id128> = before.listeners.iter().chain(&after.listeners).map(|l| l.producer).chain(before.producers.iter().chain(&after.producers).map(|p| p.producer)).collect();
    let mut out = Vec::new();
    for host in hosts {
        let (was, is): (Vec<&infr_resolve::ListenerView>, Vec<&infr_resolve::ListenerView>) = (before.listeners.iter().filter(|l| l.producer == host).collect(), after.listeners.iter().filter(|l| l.producer == host).collect());
        let went: Vec<&&infr_resolve::ListenerView> = was.iter().filter(|w| !is.iter().any(|i| i.id == w.id)).collect();
        let came: Vec<&&infr_resolve::ListenerView> = is.iter().filter(|i| !was.iter().any(|w| w.id == i.id)).collect();
        let known = covered(&before, host) && covered(&after, host);
        let (mut changed, mut maybe) = (Vec::new(), Vec::new());
        for (w, i) in was.iter().filter_map(|w| is.iter().find(|i| i.id == w.id).map(|i| (w, i))) {
            let mut entry = json!({ "socket": i, "holders_before": w.holders, "holders_after": i.holders });
            if let Some(outside) = of.outside_holders(w, i) {
                entry["outside"] = json!(outside);
            }
            match handed(w, i, known) {
                Handed::No => {}
                Handed::Yes => changed.push(entry),
                Handed::Unknown(why) => {
                    entry["why"] = json!(why);
                    maybe.push(entry);
                }
            }
        }
        if went.is_empty() && came.is_empty() && changed.is_empty() && maybe.is_empty() && known {
            continue;
        }
        out.push(json!({ "producer": host.to_string(), "known": known, "went": went, "came": came, "holders_changed": changed, "holders_unknown": maybe }));
    }
    Json(of.said(json!({ "from": from, "to": to, "k": k, "hosts": out }))).into_response()
}

// ---- What differs between two times: the map and the listening sockets, compared. ----

/// One diff of two times at a time: each builds the map and the sockets twice, and keeps nothing.
static DIFFS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

const DIFF_SAYS: &str = "each time is the map and the listening sockets as known by K at that moment, compared: a change that came and went between the two times is not seen, and what differs on a host not covered at both times is unknown, not started or stopped";
const DIFF_NO_DATA: &str = "no host was watched at either time: there is nothing to compare";

/// The workloads a party names: itself, or each holder or candidate.
fn named_in(party: &Party) -> &[WorkloadKey] {
    match party {
        Party::Workload(k) => std::slice::from_ref(k),
        Party::Candidates(keys) | Party::Holders(keys) => keys,
        _ => &[],
    }
}

/// How sure one time is of a peer.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Sure {
    Possibly,
    Known,
}

/// One workload's peers at one time, by direction and party, and how sure the time is of each.
type Peers = BTreeMap<(&'static str, String), Sure>;

/// Each workload's peers at one time: who connected to it, and what it connected to. A peer is
/// known only by a connection known open to or from the workload itself. By connections that
/// only may have been open, or as one of a socket's holders or candidates, it is only possibly a
/// peer. Where a scan could not tell a connection's ends apart, the direction is "unknown",
/// not in or out.
fn peers_of(graph: &Graph) -> BTreeMap<&WorkloadKey, Peers> {
    let mut out: BTreeMap<&WorkloadKey, Peers> = BTreeMap::new();
    for e in &graph.edges {
        let open = if e.connections > 0 { Sure::Known } else { Sure::Possibly };
        let (outgoing, incoming) = if e.direction_known { ("out", "in") } else { ("unknown", "unknown") };
        for (named, direction, other) in [(&e.client, outgoing, &e.server), (&e.server, incoming, &e.client)] {
            let sure = if matches!(named, Party::Workload(_)) { open } else { Sure::Possibly };
            for key in named_in(named) {
                let slot = out.entry(key).or_default().entry((direction, serde_json::to_string(other).unwrap_or_default())).or_insert(sure);
                *slot = (*slot).max(sure);
            }
        }
    }
    out
}

/// The peers at `now` that `then` did not have, or was less sure of: those gained for sure, and
/// those possibly. A peer is gained for sure only if `now` knows it and `then` has no sign of it,
/// in its direction or with the direction unknown: a connection whose direction is not known may
/// be the same one.
fn gained(then: &Peers, now: &Peers) -> (Vec<Value>, Vec<Value>) {
    let (mut sure, mut maybe) = (Vec::new(), Vec::new());
    for ((direction, party), level) in now {
        if then.get(&(*direction, party.clone())).is_some_and(|before| before >= level) {
            continue;
        }
        let alike = |d: &str| d == *direction || d == "unknown" || *direction == "unknown";
        let sign = ["in", "out", "unknown"].into_iter().any(|d| alike(d) && then.contains_key(&(d, party.clone())));
        let peer = json!({ "direction": direction, "party": serde_json::from_str::<Value>(party).unwrap_or(Value::Null) });
        if *level == Sure::Known && !sign { sure.push(peer) } else { maybe.push(peer) }
    }
    (sure, maybe)
}

fn sockets_by_id(l: &infr_resolve::Listening) -> BTreeMap<(Id128, Id128), &infr_resolve::ListenerView> {
    l.listeners.iter().map(|v| ((v.producer, v.id), v)).collect()
}

/// The map and the sockets at `from` and at `to`, by one K, compared. A difference is claimed
/// only where every host it is on was covered at both times; elsewhere it is unknown. Of a
/// project, the maps and sockets given are its share, and only its workloads' peers are said.
fn compared(before: (&Graph, &infr_resolve::Listening), after: (&Graph, &infr_resolve::Listening), clusters: &[Association], of: &Of) -> Value {
    use infr_resolve::Covered;
    let ((g0, l0), (g1, l1)) = (before, after);
    let coverage = |g: &Graph, p: Id128| g.producer(p).map_or(Covered::No("no record of this host reaches this time".into()), |v| v.coverage.clone());
    let mut hosts: BTreeSet<Id128> = [g0, g1].iter().flat_map(|g| g.producers.iter().map(|p| p.producer).chain(g.workloads.iter().flat_map(|w| w.members.iter().map(|m| m.producer)))).collect();
    hosts.extend([l0, l1].iter().flat_map(|l| l.listeners.iter().map(|v| v.producer)));
    hosts.extend(clusters.iter().flat_map(|c| c.producers.iter().copied()));
    let known: BTreeSet<Id128> = hosts.iter().copied().filter(|p| coverage(g0, *p) == Covered::Yes && coverage(g1, *p) == Covered::Yes).collect();
    let watched = |c: Covered| !matches!(c, Covered::No(_));
    let no_data = hosts.iter().all(|p| !watched(coverage(g0, *p)) && !watched(coverage(g1, *p)));
    let changes = |all_known: bool| if all_known { "known" } else { "unknown" };
    let host_list: Vec<Value> = hosts.iter().map(|p| json!({ "producer": p.to_string(), "from": coverage(g0, *p), "to": coverage(g1, *p), "changes": changes(known.contains(p)) })).collect();
    // A workload's hosts, and for one a cluster names, every node of the cluster: it could have run on any.
    let reach = |key: &WorkloadKey, on: &BTreeSet<Id128>| -> BTreeSet<Id128> {
        let mut out = on.clone();
        if let Some(name) = key.authority.strip_prefix("cluster:") {
            out.extend(clusters.iter().filter(|c| c.cluster == name).flat_map(|c| c.producers.iter().copied()));
        }
        out
    };
    let members = |g: &Graph| -> BTreeMap<WorkloadKey, BTreeSet<Id128>> { g.workloads.iter().map(|w| (w.key.clone(), w.members.iter().map(|m| m.producer).collect())).collect() };
    let (was, is) = (members(g0), members(g1));
    let ids = |on: &BTreeSet<Id128>| on.iter().map(Id128::to_string).collect::<Vec<_>>();
    let (mut appeared, mut gone, mut unknown) = (Vec::new(), Vec::new(), Vec::new());
    for (key, on) in is.iter().filter(|(k, _)| !was.contains_key(*k)) {
        if reach(key, on).iter().all(|p| known.contains(p)) {
            appeared.push(json!({ "workload": key, "hosts": ids(on) }));
        } else {
            unknown.push(json!({ "workload": key, "seen_at": "to", "hosts": ids(on) }));
        }
    }
    for (key, on) in was.iter().filter(|(k, _)| !is.contains_key(*k)) {
        if reach(key, on).iter().all(|p| known.contains(p)) {
            gone.push(json!({ "workload": key, "hosts": ids(on) }));
        } else {
            unknown.push(json!({ "workload": key, "seen_at": "from", "hosts": ids(on) }));
        }
    }
    let (s0, s1) = (sockets_by_id(l0), sockets_by_id(l1));
    let (mut opened, mut closed, mut handed_on, mut unsure) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (id, v) in s1.iter().filter(|(id, _)| !s0.contains_key(*id)) {
        if known.contains(&id.0) {
            opened.push(json!({ "socket": v }));
        } else {
            unsure.push(json!({ "socket": v, "seen_at": "to" }));
        }
    }
    for (id, v) in s0.iter().filter(|(id, _)| !s1.contains_key(*id)) {
        if known.contains(&id.0) {
            closed.push(json!({ "socket": v }));
        } else {
            unsure.push(json!({ "socket": v, "seen_at": "from" }));
        }
    }
    // The same socket at both times, held by other processes: handed on, or may have been.
    let mut maybe_handed = Vec::new();
    for (id, v) in &s1 {
        let Some(w) = s0.get(id) else { continue };
        let mut entry = json!({ "socket": v, "holders_before": w.holders, "holders_after": v.holders });
        if let Some(outside) = of.outside_holders(w, v) {
            entry["outside"] = json!(outside);
        }
        match handed(w, v, known.contains(&id.0)) {
            Handed::No => {}
            Handed::Yes => handed_on.push(entry),
            Handed::Unknown(why) => {
                entry["why"] = json!(why);
                maybe_handed.push(entry);
            }
        }
    }
    let (p0, p1) = (peers_of(g0), peers_of(g1));
    let empty = Peers::new();
    let mut peers = Vec::new();
    // Each workload's peers: of a project, each of its workloads', the other end named.
    for key in p0.keys().chain(p1.keys()).filter(|k| of.holds(k)).collect::<BTreeSet<_>>() {
        let (then, now) = (p0.get(key).unwrap_or(&empty), p1.get(key).unwrap_or(&empty));
        let ((got, maybe_got), (lost, maybe_lost)) = (gained(then, now), gained(now, then));
        if got.is_empty() && lost.is_empty() && maybe_got.is_empty() && maybe_lost.is_empty() {
            continue;
        }
        let on: BTreeSet<Id128> = was.get(*key).into_iter().chain(is.get(*key)).flatten().copied().collect();
        let all_known = !on.is_empty() && reach(key, &on).iter().all(|p| known.contains(p));
        peers.push(json!({
            "workload": key,
            "gained": got.len(), "lost": lost.len(), "gained_peers": got, "lost_peers": lost,
            "possibly_gained": maybe_got.len(), "possibly_lost": maybe_lost.len(), "possibly_gained_peers": maybe_got, "possibly_lost_peers": maybe_lost,
            "changes": changes(all_known),
        }));
    }
    let mut says = vec![DIFF_SAYS];
    if no_data {
        says.push(DIFF_NO_DATA);
    }
    json!({
        "no_data": no_data,
        "hosts": host_list,
        "workloads": { "from": g0.workloads.len(), "to": g1.workloads.len(), "appeared": appeared, "gone": gone, "unknown": unknown },
        "sockets": { "opened": opened, "closed": closed, "changed_hands": handed_on, "holders_unknown": maybe_handed, "unknown": unsure },
        "peers": peers,
        "says": says,
    })
}

/// What differs between two times, by one K, asked on demand: the map and the listening sockets
/// at each, with one read each, and each host's coverage at both.
/// Of a project: its workload parts that appeared or went, the edges with an end among them, the
/// other end named, the sockets they hold at either time, and its hosts. Each map is made whole,
/// with the project's clusters, so an edge's other end is known, and then cut.
async fn diff_at<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, Query(q): Query<Question>) -> Response {
    check!(api, headers);
    let asked = or_answer!(read_question(&q, Some(crate::questions::NOT_UNCLAIMED)));
    let (Some(from), Some(to)) = (or_answer!(number(&q.from, "from")), or_answer!(number(&q.to, "to"))) else {
        return refuse(StatusCode::BAD_REQUEST, "a diff is between two times: give from and to, in nanoseconds since 1970");
    };
    if to < from {
        return refuse(StatusCode::BAD_REQUEST, "from is the earlier of the two times");
    }
    let of = or_answer!(Of::read(&api, &asked).await);
    let Ok(_turn) = DIFFS.acquire().await else { return refuse(StatusCode::SERVICE_UNAVAILABLE, "the server is stopping") };
    let k = or_answer!(k_for(&api, asked.k).await);
    let clusters = of.associations(&asked);
    let (g0, mut l0) = or_answer!(graph_and_listeners(&api, from, k, &asked.rules, clusters.clone()).await);
    let (g1, mut l1) = or_answer!(graph_and_listeners(&api, to, k, &asked.rules, clusters.clone()).await);
    of.keep_sockets(&mut l0, &mut l1);
    let mut out = compared((&of.cut(g0), &l0), (&of.cut(g1), &l1), &clusters, &of);
    out["from"] = json!(from);
    out["to"] = json!(to);
    out["k"] = json!(k);
    out["lookback_s"] = json!(asked.rules.lookback_ns / 1_000_000_000);
    Json(of.said(out)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_api() -> Api<crate::store_memory::MemoryStore> {
        let setup = Setup::default();
        Api { store: Arc::new(crate::store_memory::MemoryStore::default()), tenant: "t".into(), token: "t".into(), schemas: setup.schemas, enrichers: setup.enrichers, tie_maps: Default::default(), answers: Default::default(), tied: Default::default(), placements: Default::default(), points: Default::default(), runs: Default::default() }
    }

    #[tokio::test]
    async fn an_oversized_point_read_preserves_other_visible_windows() {
        let api = memory_api();
        let to_ns = crate::otlp_http::now_ns();
        let original = crate::store::PointsRead { from_ns: to_ns - 60_000_000_000, to_ns, k: 1, sources: Some(vec![crate::store::SourceKey { sender_id: Id128(1), source_id: 9 }]), ..Default::default() };
        let first = series_samples(&api, &original, false).await.unwrap();
        let other_sender = crate::store::PointsRead { sources: Some(vec![crate::store::SourceKey { sender_id: Id128(2), source_id: 9 }]), ..original.clone() };
        assert!(!Arc::ptr_eq(&first, &series_samples(&api, &other_sender, false).await.unwrap()));
        let later = crate::store::PointsRead { k: 2, ..original.clone() };
        let large = kept_cell(&api.points, later.clone(), 8);
        large.set((Arc::new(vec![]), POINT_BYTES + 1)).unwrap();
        assert!(!Arc::ptr_eq(&first, &series_samples(&api, &later, false).await.unwrap()));
        assert!(Arc::ptr_eq(&first, &series_samples(&api, &original, false).await.unwrap()), "one oversized result evicted an unrelated window");
        assert!(api.points.lock().unwrap().iter().all(|(q, ..)| q != &later));
    }

    /// A placement made without its ties holds them once a question asks for them: they count
    /// against its bounds from then on.
    #[tokio::test]
    async fn a_placements_ties_count_against_its_bounds_once_made() {
        let api = memory_api();
        let project = crate::projects::Project { name: "p".into(), title: "P".into(), clusters: Vec::new(), parts: Vec::new(), landing: "overview".into(), enrichers: Vec::new() };
        let membership = crate::projects::Membership::new(&project, &[]);
        let found: Vec<SourceSeen> = (0..100).map(|i| SourceSeen { source_id: i, sender_id: Id128(1), sender: "s".into(), service: "web".into(), resource: BTreeMap::new(), log_path: None, signals: vec!["logs".into()], rows: 1, first_ns: 0, last_ns: 0 }).collect();
        let placed: Vec<crate::projects::Placed> = found.iter().map(|s| membership.place(s, None)).collect();
        let asking = Asking { name: "p".into(), version: 1, project: project.clone(), part: None };
        let key = placement_key(&asking, (0, 1), 1, &[]);
        let bytes = bytes_of(&key, &[], &membership, &found, &placed);
        let p = Placement { key, project: "p".into(), membership, senders: Vec::new(), found, placed, examined_rows: 0, window: (0, 1), k: 1, ties: tokio::sync::OnceCell::new(), bytes, tie_bytes: Default::default(), rosters: Default::default(), refused: None };
        let before = p.bytes();
        let tied = p.ties(&api, &asking).await.unwrap().expect("nothing it is made from moved");
        assert_eq!(tied.0.len(), 100);
        assert!(p.bytes() >= before + ties_bytes(&tied.0) && ties_bytes(&tied.0) >= 100 * 48, "{before} then {}", p.bytes());
    }

    fn edge(basis: infr_resolve::ServerBasis, connections: u32, possible: u32) -> Edge {
        let key = WorkloadKey { authority: "host:1".into(), kind: infr_resolve::WorkloadKind::Unit, namespace: "-".into(), name: "web.service".into() };
        Edge { client: Party::UnknownProcess, client_container: None, client_producer: Some(Id128(1)), server: Party::Workload(key), server_container: None, server_producer: None, connections, possible, class: infr_resolve::Class::Ordinary, basis, direction_known: true }
    }

    #[test]
    fn unnamed_processes_seen_on_two_hosts_are_two_edges_in_a_diff() {
        let on = |producer: u128| Edge { client_producer: Some(Id128(producer)), ..edge(infr_resolve::ServerBasis::Accepted, 1, 0) };
        let ids = edges_by_identity(&[on(1), on(2)]);
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.values().all(|e| e["connections"] == 1), "{ids:?}");
    }

    #[test]
    fn the_rows_of_one_edge_are_added_up_whatever_decided_their_server() {
        let edges = vec![edge(infr_resolve::ServerBasis::Accepted, 2, 0), edge(infr_resolve::ServerBasis::Listener, 3, 1)];
        let by = edges_by_identity(&edges);
        assert_eq!(by.len(), 1);
        let one = by.values().next().unwrap();
        assert_eq!((one["connections"].as_u64(), one["possible"].as_u64()), (Some(5), Some(1)));
    }

    #[test]
    fn a_workload_among_a_sockets_holders_is_one_of_its_parties() {
        let key = WorkloadKey { authority: "host:1".into(), kind: infr_resolve::WorkloadKind::Unit, namespace: "-".into(), name: "web.service".into() };
        assert!(mentions(&Party::Holders(vec![key.clone()]), &key));
        assert!(mentions(&Party::Candidates(vec![key.clone()]), &key));
        assert!(!mentions(&Party::UnknownProcess, &key));
    }

    fn member(cgroup: &str, container_id: Option<&str>) -> infr_resolve::Member {
        infr_resolve::Member {
            producer: Id128(1),
            process: infr_model::v2::ProcessKey { boot_id: "b".into(), pid: 10, start_ticks: 1 },
            presence: infr_resolve::Presence::Present,
            container: None,
            pod: None,
            cgroup: cgroup.into(),
            container_id: container_id.map(str::to_string),
            certainty: infr_resolve::Certainty::Exact,
            basis: std::borrow::Cow::Borrowed("test"),
        }
    }

    fn key(kind: infr_resolve::WorkloadKind, name: &str) -> WorkloadKey {
        WorkloadKey { authority: "host:1".into(), kind, namespace: "-".into(), name: name.into() }
    }

    #[test]
    fn a_member_is_charted_by_the_topmost_cgroup_wholly_its_workloads() {
        use infr_resolve::WorkloadKind as K;
        // A unit, by its own cgroup above the ones it made.
        assert_eq!(accounting(&member("/system.slice/web.service/worker", None), &key(K::Unit, "web.service")).as_deref(), Some("/system.slice/web.service"));
        // A template unit, by the instance's cgroup.
        assert_eq!(accounting(&member("/system.slice/system-db.slice/db@7021.service", None), &key(K::Unit, "db@.service")).as_deref(), Some("/system.slice/system-db.slice/db@7021.service"));
        // A pod's workload, by the pod's cgroup, under either driver.
        assert_eq!(accounting(&member("/kubepods/burstable/pod11/aaa", Some("aaa")), &key(K::K8s, "api")).as_deref(), Some("/kubepods/burstable/pod11"));
        assert_eq!(accounting(&member("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod11.slice/cri-containerd-aaa.scope", Some("aaa")), &key(K::K8s, "api")).as_deref(), Some("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod11.slice"));
        // A container, by its own cgroup; a bare program, by none.
        assert_eq!(accounting(&member("/system.slice/docker-abc.scope", Some("abc")), &key(K::Container, "cache")).as_deref(), Some("/system.slice/docker-abc.scope"));
        assert_eq!(accounting(&member("/user.slice/user-1000.slice/session-2.scope", None), &key(K::Process, "backup.sh")), None);
    }

    #[test]
    fn an_overview_past_its_bytes_is_refused_with_the_reason() {
        let answer = json!({ "workloads": ["x".repeat(100)] });
        assert!(sized(&answer, 1_000).is_ok());
        let why = sized(&answer, 50).unwrap_err();
        assert!(why.contains("more than the 50"), "{why}");
    }

    #[test]
    fn no_workloads_figures_are_written_in_fewer_bytes_than_the_least_the_overview_refuses_by() {
        // The early refusal must never refuse an answer that would fit.
        for n in [1, 2, 180, 240] {
            let zeros = json!({ "values": vec![0.0; n], "covered": vec![0.0; n], "reporting": vec![0; n] });
            let empty = total(&[], n);
            for figures in [zeros, empty] {
                let bytes = 3 * serde_json::to_vec(&figures).unwrap().len();
                assert!(bytes >= least_bytes(n), "{n} steps: {bytes} bytes, fewer than {}", least_bytes(n));
            }
        }
    }

    #[test]
    fn incarnations_are_joined_over_the_time_each_covers_and_a_limit_is_the_latest() {
        let point = |value: Option<f64>, covered: f64| crate::rates::Point { t: 0, value, covered, changed: false };
        let inc = |first: u64, cpu: Option<f64>, covered: f64, limit: f64| Incarnation { subject: String::new(), first: Some(first), series: vec![("cpu_cores", vec![point(cpu, covered)]), ("cpu_limit_cores", vec![point(Some(limit), 1.0)])], cpu_from_processes: false };
        // The second, made again, covers a quarter of the bucket; the first half of it.
        let both = [inc(20, Some(0.5), 0.25, 1.0), inc(10, Some(0.5), 0.5, 2.0)];
        assert_eq!(joined(&both, "cpu_cores", 1), vec![Some((0.5, 0.75))], "joined, not added to 1.0");
        assert_eq!(joined(&both, "cpu_limit_cores", 1), vec![Some((1.0, 1.0))], "the later incarnation's limit");
        let one = [inc(10, None, 0.0, 2.0)];
        assert_eq!(joined(&one, "cpu_cores", 1), vec![None]);
        let parts = vec![vec![Some((0.5, 1.0)), None], vec![Some((0.25, 0.5)), None]];
        assert_eq!(total(&parts, 2), json!({ "values": [0.75, null], "covered": [0.5, 0.0], "reporting": [2, 0] }));
    }

    #[test]
    fn a_cgroup_that_holds_another_workloads_process_is_nobodys_alone() {
        use infr_resolve::WorkloadKind as K;
        let unit = key(K::Unit, "k3s.service");
        let pod = key(K::K8s, "api");
        let graph = Graph {
            workloads: vec![
                infr_resolve::Workload { key: unit.clone(), certainty: infr_resolve::Certainty::Exact, basis: "t".into(), members: vec![member("/system.slice/k3s.service", None)] },
                infr_resolve::Workload { key: pod.clone(), certainty: infr_resolve::Certainty::Exact, basis: "t".into(), members: vec![member("/system.slice/k3s.service/kubepods/pod11/aaa", Some("aaa"))] },
            ],
            ..Graph::default()
        };
        let owners = Owners::of(&graph);
        assert!(owners.shared("/system.slice/k3s.service", Id128(1), &unit), "the unit's cgroup holds a pod");
        assert!(!owners.shared("/system.slice/k3s.service/kubepods/pod11", Id128(1), &pod));
        assert!(!owners.shared("/system.slice/k3s.service", Id128(2), &unit), "on another host it is another cgroup");
        assert!(!owners.shared("/system.slice/k3s", Id128(1), &pod), "a cgroup whose name only begins the same is another");
    }

    #[test]
    fn whose_cgroup_is_whose_is_indexed_once_and_not_searched_for_each_member() {
        // The cgroup index bounds the number of comparisons as graph membership grows.
        use infr_resolve::WorkloadKind as K;
        let units = 20_000;
        let workload = |i: usize| infr_resolve::Workload { key: key(K::Unit, &format!("w{i}.service")), certainty: infr_resolve::Certainty::Exact, basis: "t".into(), members: vec![member(&format!("/system.slice/w{i}.service"), None)] };
        let graph = Graph { workloads: (0..units).map(workload).collect(), ..Graph::default() };
        let began = Instant::now();
        let owners = Owners::of(&graph);
        let charts: usize = graph.workloads.iter().map(|w| charts_of(w, &owners).len()).sum();
        let took = began.elapsed();
        assert_eq!(charts, units);
        assert!(took < std::time::Duration::from_secs(1), "{units} units took {took:?}");
    }

    /// a, b and c on host 1, covered, with these edges.
    fn with_edges(edges: Vec<Edge>) -> Graph {
        use infr_resolve::WorkloadKind as K;
        let workload = |name: &str| infr_resolve::Workload { key: key(K::Unit, name), certainty: infr_resolve::Certainty::Exact, basis: "t".into(), members: vec![member(&format!("/system.slice/{name}"), None)] };
        let host = infr_resolve::ProducerView { producer: Id128(1), coverage: infr_resolve::Covered::Yes, capabilities: vec![], pending: 0, lost: 0 };
        Graph { workloads: vec![workload("a.service"), workload("b.service"), workload("c.service")], edges, producers: vec![host], ..Graph::default() }
    }

    fn link(client: Party, server: Party, connections: u32, possible: u32, direction_known: bool) -> Edge {
        Edge { client, client_container: None, client_producer: None, server, server_container: None, server_producer: None, connections, possible, class: infr_resolve::Class::Ordinary, basis: infr_resolve::ServerBasis::Accepted, direction_known }
    }

    /// One workload's peer changes: gained, lost, possibly gained and possibly lost, and the
    /// directions of each, in that order.
    fn peer_changes(d: &Value, name: &str) -> ((u64, u64, u64, u64), Vec<String>) {
        let p = d["peers"].as_array().unwrap().iter().find(|p| p["workload"]["name"] == name).unwrap_or_else(|| panic!("{name} has no change in {d}"));
        let count = |field: &str| p[field].as_u64().unwrap_or(0);
        let directions = ["gained_peers", "lost_peers", "possibly_gained_peers", "possibly_lost_peers"].iter().flat_map(|f| p[*f].as_array().cloned().unwrap_or_default()).map(|x| x["direction"].as_str().unwrap().to_string()).collect();
        ((count("gained"), count("lost"), count("possibly_gained"), count("possibly_lost")), directions)
    }

    fn parties() -> (Party, Party, Party) {
        use infr_resolve::WorkloadKind as K;
        (Party::Workload(key(K::Unit, "a.service")), Party::Workload(key(K::Unit, "b.service")), Party::Workload(key(K::Unit, "c.service")))
    }

    fn compare(then: Vec<Edge>, now: Vec<Edge>) -> Value {
        let empty = infr_resolve::Listening::default();
        compared((&with_edges(then), &empty), (&with_edges(now), &empty), &[], &Of { asking: None, membership: None })
    }

    // Possible connections, candidate holders and unknown directions remain uncertain.
    #[test]
    fn a_connection_only_possibly_open_is_only_possibly_a_peer_gained_or_lost() {
        let (a, b, _) = parties();
        // a's connection to b was only possibly open at the first time, and is gone at the second.
        let d = compare(vec![link(a.clone(), b.clone(), 0, 1, true)], vec![]);
        assert_eq!(peer_changes(&d, "a.service"), ((0, 0, 0, 1), vec!["out".to_string()]), "{d}");
        assert_eq!(peer_changes(&d, "b.service"), ((0, 0, 0, 1), vec!["in".to_string()]), "{d}");
        // Known open at the first time and gone at the second: lost for sure.
        let d = compare(vec![link(a.clone(), b.clone(), 1, 0, true)], vec![]);
        assert_eq!(peer_changes(&d, "a.service"), ((0, 1, 0, 0), vec!["out".to_string()]), "{d}");
        // Only possibly open at the first time and known at the second: it may have been there.
        let d = compare(vec![link(a.clone(), b.clone(), 0, 1, true)], vec![link(a.clone(), b.clone(), 1, 0, true)]);
        assert_eq!(peer_changes(&d, "a.service"), ((0, 0, 1, 0), vec!["out".to_string()]), "{d}");
        // A known connection that is still known: no change.
        let d = compare(vec![link(a.clone(), b.clone(), 1, 0, true)], vec![link(a, b, 2, 0, true)]);
        assert!(d["peers"].as_array().unwrap().is_empty(), "{d}");
    }

    #[test]
    fn a_connection_whose_direction_is_not_known_is_neither_in_nor_out() {
        let (a, b, _) = parties();
        // Known open between a and b, its direction not known: each gained the other for sure,
        // and neither way round.
        let d = compare(vec![], vec![link(a.clone(), b.clone(), 1, 0, false)]);
        assert_eq!(peer_changes(&d, "a.service"), ((1, 0, 0, 0), vec!["unknown".to_string()]), "{d}");
        assert_eq!(peer_changes(&d, "b.service"), ((1, 0, 0, 0), vec!["unknown".to_string()]), "{d}");
        // Known out at the first time, and known with its direction unknown at the second: it may
        // be the same connection, so the change is only possible either way.
        let d = compare(vec![link(a.clone(), b.clone(), 1, 0, true)], vec![link(a, b, 1, 0, false)]);
        assert_eq!(peer_changes(&d, "a.service").0, (0, 0, 1, 1), "{d}");
    }

    #[test]
    fn each_of_a_sockets_candidates_is_only_possibly_a_peer() {
        use infr_resolve::WorkloadKind as K;
        let (_, _, c) = parties();
        // c connected to a or b, and nothing says which: c gained a peer for sure, the candidates
        // each only possibly.
        let d = compare(vec![], vec![link(c, Party::Candidates(vec![key(K::Unit, "a.service"), key(K::Unit, "b.service")]), 1, 0, true)]);
        assert_eq!(peer_changes(&d, "c.service"), ((1, 0, 0, 0), vec!["out".to_string()]), "{d}");
        assert_eq!(peer_changes(&d, "a.service"), ((0, 0, 1, 0), vec!["in".to_string()]), "{d}");
        assert_eq!(peer_changes(&d, "b.service"), ((0, 0, 1, 0), vec!["in".to_string()]), "{d}");
    }
}


// ---- The applications' own metrics: `docs/design/app-rollups.md`. ----

/// A query string with repeated keys, as `where`, `or` and `by` are.
pub(crate) fn pairs(raw: &Option<String>) -> Vec<(String, String)> {
    form_urlencoded::parse(raw.as_deref().unwrap_or("").as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

pub(crate) fn one<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    crate::questions::asked_for(key, pairs);
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// The names a metric may have been stored under: as asked, of any kind; with and without
/// `_total`, a monotonic sum alone; and a histogram's base name for its `_bucket`, `_count` or
/// `_sum`, a histogram alone. So two gauges `jobs` and `jobs_total` are never one.
pub fn name_forms(name: &str) -> Vec<crate::store::NameForm> {
    use crate::store::{FormKind, NameForm};
    let mut out = vec![NameForm { name: name.to_string(), only: None }];
    for suffix in ["_bucket", "_count", "_sum"] {
        if let Some(base) = name.strip_suffix(suffix) {
            out.push(NameForm { name: base.to_string(), only: Some(FormKind::Histogram) });
        }
    }
    let other = match name.strip_suffix("_total") {
        Some(base) => base.to_string(),
        None => format!("{name}_total"),
    };
    out.push(NameForm { name: other, only: Some(FormKind::MonotonicSum) });
    out
}

/// At most this many values in one answer.
const MAX_CELLS: usize = crate::app_metrics::MAX_CELLS;
/// Read this much before a window, so a rollup finds its previous point.
pub(crate) const LOOKBEHIND_NS: u64 = 15 * 60 * 1_000_000_000;

macro_rules! or_bad {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(why) => return refuse(StatusCode::BAD_REQUEST, &why),
        }
    };
}

/// What a store's answer to an app question comes to: the answer, a refusal, or not now.
macro_rules! or_refused {
    ($e:expr) => {
        match $e {
            Ok(Ok(v)) => v,
            Ok(Err(why)) => return refuse(StatusCode::BAD_REQUEST, &why),
            Err(e) => return not_now(e),
        }
    };
}

type Samples = Vec<crate::app_metrics::Stream>;
type PointCell = Arc<tokio::sync::OnceCell<(Arc<Samples>, usize)>>;
const POINT_BYTES: usize = 384 * 1024 * 1024;

/// Count the sample buffers once per fill, including each histogram's bucket array. Allow for
/// tree nodes, strings and allocation overhead when bounding what the gateway keeps.
fn sample_bytes(streams: &Samples) -> usize {
    streams.capacity() * std::mem::size_of::<crate::app_metrics::Stream>() + streams.iter().map(|s| {
        s.unit.capacity() + s.keys.iter().map(|(k,v)| k.capacity() + v.capacity() + 128).sum::<usize>()
            + 8 * (s.times_ms.capacity() + s.values.capacity() + s.bounds.capacity())
            + s.counts.capacity() * std::mem::size_of::<Vec<u64>>()
            + s.counts.iter().filter(|c| c.capacity() > 0).map(|c| 16 + 8 * c.capacity()).sum::<usize>()
    }).sum::<usize>()
}

async fn series_samples<S: Store>(api: &Api<S>, read: &crate::store::PointsRead, by_part: bool) -> Result<Arc<Samples>, Early> {
    let load = async || api.store.read_points(&api.tenant, read).await.map_err(not_now_early)?
        .map(Arc::new).map_err(|why| early(refuse(StatusCode::BAD_REQUEST, &why)));
    // Coalesce & cache across concurrent panel queries (including 7d and 30d windows). Bypass only
    // for per-placement `by_part` queries or windows strictly older than active retention.
    let retention_days = api.store.app_retention().metrics_days;
    let horizon = crate::otlp_http::now_ns().saturating_sub(retention_days.saturating_add(1) * 86_400_000_000_000);
    if by_part || read.from_ns < horizon {
        return load().await;
    }
    let cell = kept_cell(&api.points, read.clone(), 32);
    let (streams, _) = cell.get_or_try_init(|| async {
        let streams = load().await?;
        let bytes = sample_bytes(&streams);
        Ok::<_, Early>((streams, bytes))
    }).await?;
    let mut kept = api.points.lock().unwrap();
    kept.retain(|(_, _, c)| c.get().is_none_or(|(_, bytes)| *bytes <= POINT_BYTES));
    while kept.iter().filter_map(|(_, _, c)| c.get()).map(|(_, bytes)| *bytes).sum::<usize>() > POINT_BYTES {
        kept.remove(0);
    }
    Ok(streams.clone())
}

pub(crate) async fn app_series<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    use crate::app_metrics::Question;
    check!(api, headers);
    // At most four app questions at once: the rest wait their turn.
    let Ok(_turn) = crate::app_logs::QUESTIONS.acquire().await else { return refuse(StatusCode::SERVICE_UNAVAILABLE, "the server is stopping") };
    let q = pairs(&raw);
    let bad = |why: String| refuse(StatusCode::BAD_REQUEST, &why);
    let s = or_asked!(crate::questions::series(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &s.scope).await);
    let (from, to, step_s) = (s.from, s.to, s.step_s);
    let (step_ns, steps) = (s.step_ns(), s.steps());
    let k = or_answer!(k_for(&api, s.k).await);
    let window_ns = (s.window_s * 1e9) as u64;
    let (names, name_pattern) = match s.name.strip_prefix('~') {
        Some(pattern) => (Vec::new(), Some(pattern.to_string())),
        None => (name_forms(&s.name), None),
    };
    let span_ns = to.saturating_sub(from);
    let use_5m_span = span_ns >= 4 * 3_600 * 1_000_000_000;
    let eff_step_ns = if use_5m_span { step_ns.max(crate::store_app::ROLLUP_5M_NS) } else { step_ns };
    // Align lookbehind to >= 5m on 30m+ windows so panels with window_s=60 and window_s=300
    // share the exact same `read_from` and coalesce into a single ClickHouse read.
    let lookbehind_window = if span_ns >= 30 * 60 * 1_000_000_000 {
        window_ns.max(eff_step_ns).max(crate::store_app::ROLLUP_5M_NS)
    } else {
        window_ns.max(eff_step_ns)
    };
    // The rollup reads this far before the first step, for each stream's previous point.
    let read_from = from.saturating_sub(lookbehind_window).saturating_sub(LOOKBEHIND_NS);
    // The sources, chosen before anything is read, over all the rollup reads: a source seen only
    // before the first step still answers it.
    let chosen = or_answer!(chosen_sources(&api, &q, asking.as_ref(), s.workload.as_ref(), (read_from, to), k).await);
    let none_chosen = chosen.sources.as_ref().is_some_and(Vec::is_empty);
    let stepped = (eff_step_ns >= 60_000_000_000).then_some(eff_step_ns);
    let skip_buckets = !matches!(s.ask, crate::app_metrics::Ask::Quantile(_) | crate::app_metrics::Ask::BucketRate);
    let read = crate::store::PointsRead { names, name_pattern, wheres: s.wheres.clone(), ors: s.ors.clone(), sources: chosen.sources, from_ns: read_from, to_ns: to, k, max_points: None, max_bytes: None, step_ns: stepped, skip_buckets };
    let by_part = s.by.iter().any(|b| b == "part");
    let mut streams = or_answer!(series_samples(&api, &read, by_part).await);
    // By part: each stream's part, or none, is one of its keys, so groups are made of it.
    if let Some(placement) = chosen.placement.as_ref().filter(|_| by_part) {
        for stream in Arc::make_mut(&mut streams) {
            stream.keys.insert("part".into(), placement.part_of(stream.sender_id, stream.source_id).unwrap_or_default().to_string());
        }
    }
    let times_ms: Vec<i64> = (0..steps as u64).map(|i| ((from + i * step_ns) / 1_000_000) as i64).collect();
    // When SQL downsampled per step (>= 60s), ensure evaluation window spans at least one step so rate/quantile have both boundaries.
    let eff_window_ns = if let Some(st) = stepped { window_ns.max(st) } else { window_ns };
    let question = Question { ask: s.ask.clone(), agg: s.agg, by: s.by.clone(), times_ms, step_ms: (step_ns / 1_000_000) as i64, window_ms: (eff_window_ns / 1_000_000) as i64, topk: s.topk, instant: from == to };
    // A heatmap's cost is counted before any rate is made.
    if let Err(why) = crate::app_metrics::preflight(&streams, &question) {
        return bad(why);
    }
    // Offload CPU-intensive rate/quantile interpolation off the async Tokio runtime threads.
    let streams_for_work = streams.clone();
    let question_for_work = question.clone();
    let mut answered = match tokio::task::spawn_blocking(move || crate::app_metrics::answer(&streams_for_work, &question_for_work)).await {
        Ok(a) => a,
        Err(_) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, "the metrics evaluator failed on this question"),
    };
    // A part with no source because none could be tied over the window says so, where it is not covered.
    if let (Some(a), Some(placement)) = (asking.as_ref(), chosen.placement.as_ref())
        && none_chosen
    {
        let part = a.part.clone().unwrap_or_default();
        for why in or_answer!(part_untied(&api, a, placement, (read_from, to), k).await) {
            answered.refused.push(crate::app_metrics::Refusal { labels: BTreeMap::from([("part".to_string(), part.clone())]), why });
        }
    }
    if answered.series.len() * steps > MAX_CELLS {
        return bad(format!("{} series of {steps} steps is more than {MAX_CELLS} values: group them with by, or ask fewer steps", answered.series.len()));
    }
    let available_from = api.store.app_retention().horizon_ns(crate::store::Stream::AppPoints, crate::otlp_http::now_ns());
    let mut out = json!({ "k": k, "from": from, "to": to, "step_s": step_s, "available_from": available_from, "steps": (0..steps as u64).map(|i| from + i * step_ns).collect::<Vec<_>>(), "series": answered.series, "refused": answered.refused, "ties": chosen.ties });
    // A quantile says which, so a figure can name it: a p95.
    if let crate::app_metrics::Ask::Quantile(phi) = question.ask {
        out["q"] = json!(phi);
    }
    Json(crate::unclaimed::with_moment(with_project(out, &asking), chosen.moment.as_ref())).into_response()
}


/// The map and the listening sockets at one time, from one read, with the same associations: a
/// tie must see the pods and the sockets of one moment.
async fn graph_and_listeners<S: Store>(api: &Api<S>, at: u64, k: u64, rules: &Rules, associations: Vec<Association>) -> Result<(Graph, infr_resolve::Listening), Early> {
    let Read { at, records, ranges, .. } = read_among_inner(api, When::At(at), k, rules, None, true).await?;
    let rules = rules.clone();
    let work = tokio::task::spawn_blocking(move || {
        let evidence = Evidence { records: &records, associations: &associations };
        (graph_in(&evidence, &ranges, at, k, &rules), infr_resolve::listening_in(&evidence, &ranges, at, k, &rules))
    });
    work.await.map_err(|_| early(refuse(StatusCode::INTERNAL_SERVER_ERROR, "the resolver failed on this question")))
}

/// At most this many moments a sources question builds the map at.
const MAX_TIE_TIMES: usize = 12;
/// Ties are judged at moments this far apart: a source's own times are rounded down to one.
const TIE_MOMENT_NS: u64 = 30 * 1_000_000_000;
/// Maps built for ties, kept for the questions that follow: an answer at a fixed K never changes,
/// and a page asks every question of one refresh with one K. Those being made count too.
const TIE_MAPS: usize = 32;
/// Only a map made from a read that succeeded is kept, empty or not: a read that failed is not
/// evidence that no agent's records are there.
type TieMap = std::sync::Arc<(Graph, infr_resolve::Listening)>;
/// Filled once: questions that arrive together and need one map, over spans of their own, wait
/// for one read of it, not one each. Left empty by a read that fails, for the next to try.
type MapCell = std::sync::Arc<tokio::sync::OnceCell<TieMap>>;
/// Spans whose tied sources are kept for the questions that follow: a page asks every question of
/// one refresh with one K, over a few spans, and each question that names a workload ties them.
const TIED_SPANS: usize = 16;
type Tied = std::sync::Arc<TiedSources>;
/// Every source of a window, each tied, whether the map was built at the window's ends alone, and
/// the other projects' rosters the ties were made with.
struct TiedSources {
    sources: Vec<(SourceSeen, Tie)>,
    at_ends: bool,
    rosters: Rosters,
}
/// Filled once: questions that arrive together wait for one tie, not one each.
type TiedCell = std::sync::Arc<tokio::sync::OnceCell<Tied>>;
/// How long a map, a span's tied sources or a placement is kept. Not everything they are made
/// from is kept by K: rows expire by retention, and retention itself can change, and so can the
/// senders. After this they are made again.
const KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(60);
/// With the map built at the window's ends alone, a source is tied only if its first and last
/// times are each within this of one end, and that end is inside its span.
const END_REACH_NS: u64 = 60 * 1_000_000_000;

/// What is kept, by its key: the cell kept, or a new one kept now, at most `most` of them.
fn kept_cell<K: PartialEq, V: Default + Clone>(kept: &Kept<K, V>, key: K, most: usize) -> V {
    let mut kept = kept.lock().unwrap();
    kept.retain(|(_, made, _)| made.elapsed() < KEPT_FOR);
    match kept.iter().find(|(k2, ..)| *k2 == key) {
        Some((_, _, cell)) => cell.clone(),
        None => {
            let cell = V::default();
            kept.push((key, tokio::time::Instant::now(), cell.clone()));
            let excess = kept.len().saturating_sub(most);
            kept.drain(..excess);
            cell
        }
    }
}

/// Every source seen in a window, each tied at its first and last moment in it, and whether the
/// map was built at the window's ends alone. Kept for a minute: at one K the sources and the maps
/// change only by what is not kept by K, such as retention. The senders' scopes are not kept by K
/// either, and they are part of what an answer is kept by; nor are other projects' rosters, and
/// what is kept is made again once one it was made with has moved.
async fn tied_sources<S: Store + Registry>(api: &Api<S>, associations: &[Association], from: u64, to: u64, k: u64) -> Result<Tied, Early> {
    let read = || async {
        let senders = api.store.ingest_senders(&api.tenant).await.map_err(not_now_early)?;
        let scopes: Vec<(Id128, &str, Option<&str>)> = senders.iter().map(|r| (r.sender.id, r.sender.scope.as_str(), r.sender.project.as_deref())).collect();
        let key = format!("{from} {to} {k} {associations:?} {scopes:?}");
        Ok((key, senders))
    };
    kept_holding(api, &api.tied, TIED_SPANS, from, |t: &TiedSources| &t.rosters, read, |_, senders: Vec<SenderRow>| async move { tie_sources(api, associations, from, to, k, &senders).await.map(std::sync::Arc::new) }).await
}

/// The cluster a question of everything names, with the producers that are its nodes, or none.
pub(crate) fn asked_cluster(q: &[(String, String)]) -> Result<Option<Association>, Early> {
    match (one(q, "cluster"), one(q, "producers").map(producer_list)) {
        (Some(c), Some(Some(p))) => Ok(Some(Association { k: 0, cluster: c.to_string(), producers: p.into_iter().collect::<BTreeSet<_>>().into_iter().collect() })),
        (None, None) => Ok(None),
        _ => Err(early(refuse(StatusCode::BAD_REQUEST, "a cluster is given with the producers that are its nodes: cluster=NAME&producers=ID,ID"))),
    }
}

/// How many times what is kept is made again because what it is made from moved while it was
/// made, before the question is refused.
const MADE_AGAIN: usize = 3;

/// The words of a question refused because what its answer is made from kept moving.
fn kept_moving() -> Early {
    early(refuse(StatusCode::SERVICE_UNAVAILABLE, &format!("the projects or tokens this answer is made from changed while it was made, {MADE_AGAIN} times: ask again")))
}

/// Why a kept thing was not made: a question ended early, or what it was made from moved.
enum NotMade {
    Early(Early),
    Moved,
}

impl From<Early> for NotMade {
    fn from(e: Early) -> NotMade {
        NotMade::Early(e)
    }
}

/// What is kept by the key `read` gives with what it reads, made when nothing is, or made again
/// when what is kept no longer holds: one of the other projects' rosters it was made with has
/// moved since. A roster is not kept by K: a project's document is versioned apart from the log.
///
/// What is kept is made from one moment of the registry: once made, what `read` reads still gives
/// its key and every roster it read is still at its version, so at that moment all of them stood
/// together. Else it is made again, at most `MADE_AGAIN` times.
async fn kept_holding<S, T, C, R, RFut, F, Fut>(api: &Api<S>, kept: &Kept<String, std::sync::Arc<tokio::sync::OnceCell<std::sync::Arc<T>>>>, most: usize, from: u64, rosters: impl Fn(&T) -> &Rosters, read: R, make: F) -> Result<std::sync::Arc<T>, Early>
where
    S: Store + Registry,
    R: Fn() -> RFut,
    RFut: std::future::Future<Output = Result<(String, C), Early>>,
    F: Fn(String, C) -> Fut,
    Fut: std::future::Future<Output = Result<std::sync::Arc<T>, Early>>,
{
    let mut moved = 0;
    loop {
        let (key, read_with) = read().await?;
        // Include active retention days in the cache key so shortened retention applies immediately
        // while still coalescing and caching 7d and 30d windows across all dashboard panels.
        let retention = api.store.app_retention();
        let cache_key = format!("{}:{}:{}\0{key}", retention.metrics_days, retention.logs_days, retention.spans_days);
        let _ = from;
        let cell = kept_cell(kept, cache_key, most);
        let mut made_now = false;
        let made = cell
            .get_or_try_init(|| {
                made_now = true;
                let (key, read, rosters) = (key.clone(), &read, &rosters);
                let made = make(key.clone(), read_with);
                async move {
                    let made = made.await?;
                    // Its rosters were read after what `read` reads: that it still gives the same
                    // key, and then that each roster is still at its version, puts them at one moment.
                    if read().await?.0 == key && rosters(&made).hold(api).await? { Ok(made) } else { Err(NotMade::Moved) }
                }
            })
            .await;
        match made {
            Ok(got) => {
                let got = got.clone();
                if made_now || rosters(&got).hold(api).await? {
                    return Ok(got);
                }
                kept.lock().unwrap().retain(|(k2, _, c)| !(*k2 == key && std::sync::Arc::ptr_eq(c, &cell)));
            }
            Err(NotMade::Early(e)) => return Err(e),
            Err(NotMade::Moved) => {
                moved += 1;
                if moved >= MADE_AGAIN {
                    return Err(kept_moving());
                }
            }
        }
    }
}

/// The version of each other project whose clusters a placement or a tie was made with, as its
/// head was when first read for it, or none when the project was not live then. Every cluster of
/// another project read for one placement is read at that one version.
#[derive(Default)]
pub(crate) struct Rosters(std::sync::Mutex<BTreeMap<String, Option<u64>>>);

impl Rosters {
    /// The clusters a project lists at the version read for this, its head read now when it has
    /// not been: none when it is not kept, removed, or not read by this server.
    async fn clusters<S: Store + Registry>(&self, api: &Api<S>, project: &str) -> Result<Option<Vec<crate::projects::Cluster>>, Early> {
        use crate::store::DocKey;
        let known = self.0.lock().unwrap().get(project).copied();
        let version = match known {
            Some(v) => v,
            None => {
                let now = head_version(api, project).await?;
                *self.0.lock().unwrap().entry(project.to_string()).or_insert(now)
            }
        };
        let Some(version) = version else { return Ok(None) };
        let Some(kept) = api.store.doc_get(&api.tenant, &DocKey::project(project), version).await.map_err(not_now_early)? else { return Ok(None) };
        Ok(api.schemas.check_project(&kept.text).ok().map(|p| p.clusters))
    }

    /// Whether each project read is at the version it was read at.
    async fn hold<S: Store + Registry>(&self, api: &Api<S>) -> Result<bool, Early> {
        let read: Vec<(String, Option<u64>)> = self.0.lock().unwrap().iter().map(|(p, v)| (p.clone(), *v)).collect();
        for (project, version) in read {
            if head_version(api, &project).await? != version {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// About how many bytes it holds.
    fn bytes(&self) -> usize {
        self.0.lock().unwrap().keys().map(|p| 48 + p.len()).sum()
    }
}

/// A project's current version, or none when it is not kept or removed.
async fn head_version<S: Store + Registry>(api: &Api<S>, project: &str) -> Result<Option<u64>, Early> {
    use crate::store::{DocKey, Head};
    Ok(match api.store.doc_head(&api.tenant, &DocKey::project(project)).await.map_err(not_now_early)? {
        Head::Live(meta, _) => Some(meta.version),
        _ => None,
    })
}

/// By sender, why its cluster scope is not the cluster of that name these associations give. A
/// cluster's name is a project's: a token of project P scoped `cluster:C` is P's cluster C, as P
/// lists it now, and it is the cluster C asked here only when both list the same hosts. Two
/// projects that give one name to two clusters thus never read each other's senders as their
/// own, and two that list one cluster alike share it. A sender of the project asking, or of no
/// project, is read in the question's clusters.
async fn unbound<S: Store + Registry>(api: &Api<S>, senders: &[&SenderRow], associations: &[Association], asking: Option<&str>, rosters: &Rosters) -> Result<BTreeMap<Id128, String>, Early> {
    use crate::store::Scope;
    let hosts = |p: &[Id128]| p.iter().copied().collect::<BTreeSet<_>>();
    let mut theirs: BTreeMap<&str, Option<Vec<crate::projects::Cluster>>> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for row in senders {
        let Some(project) = row.sender.project.as_deref().filter(|p| Some(*p) != asking) else { continue };
        let Ok(Scope::Cluster(name)) = Scope::parse(&row.sender.scope) else { continue };
        let Some(asked) = associations.iter().find(|a| a.cluster == name) else { continue };
        if !theirs.contains_key(project) {
            theirs.insert(project, rosters.clusters(api, project).await?);
        }
        let listed = theirs[project].as_ref().and_then(|cs| cs.iter().find(|c| c.name == name));
        match listed {
            Some(c) if hosts(&c.producers) == hosts(&asked.producers) => {}
            Some(_) => _ = out.insert(row.sender.id, format!("its token is project {project}'s, whose cluster {name} has other hosts than the cluster {name} asked here: two clusters with one name, so it is tied to neither's workloads")),
            None => _ = out.insert(row.sender.id, format!("its token is project {project}'s, which lists no cluster {name} now, so it is tied to no workload of the cluster {name} asked here")),
        }
    }
    Ok(out)
}

/// These senders, without those whose cluster scope is another project's cluster of the same
/// name and other hosts, those projects read at the versions `rosters` holds.
async fn bound_senders<S: Store + Registry>(api: &Api<S>, senders: Vec<SenderRow>, associations: &[Association], asking: &str, rosters: &Rosters) -> Result<Vec<SenderRow>, Early> {
    let unbound = unbound(api, &senders.iter().collect::<Vec<_>>(), associations, Some(asking), rosters).await?;
    Ok(senders.into_iter().filter(|r| !unbound.contains_key(&r.sender.id)).collect())
}

/// The scope a source is tied in, by its sender's row: or why it is tied to no workload. A source
/// with none is untied before any moment is chosen, so it never causes a map to be read.
fn scope_of(source: &SourceSeen, senders: &BTreeMap<Id128, &SenderRow>, unbound: &BTreeMap<Id128, String>) -> Result<String, String> {
    use crate::store::Scope;
    // By the sender's ID: a name given again in another scope does not move rows already sent.
    let Some(row) = senders.get(&source.sender_id) else { return Err(format!("the sender {:?} ({}) has no scope this server knows", source.sender, source.sender_id)) };
    if let Some(why) = unbound.get(&source.sender_id) {
        return Err(why.clone());
    }
    match Scope::parse(&row.sender.scope) {
        Ok(Scope::None) => Err(match &row.sender.project {
            Some(p) => format!("its token is project {p}'s and names no scope, so it is tied to no workload"),
            None => "its token names no scope, so it is tied to no workload".into(),
        }),
        Ok(scope) => Ok(scope.to_string()),
        Err(_) => Err(format!("its scope {:?} is not one this server reads, so it is tied to no workload", row.sender.scope)),
    }
}

/// Every source of a window, each tied, with these associations: the cluster a question of
/// everything names, or every project's clusters for what no project claims.
async fn tie_sources<S: Store + Registry>(api: &Api<S>, associations: &[Association], from: u64, to: u64, k: u64, senders: &[SenderRow]) -> Result<TiedSources, Early> {
    let sources = match api.store.app_sources(&api.tenant, from, to, k).await {
        Ok(Ok(sources)) => sources,
        Ok(Err(why)) => return Err(early(refuse(StatusCode::BAD_REQUEST, &why))),
        Err(e) => return Err(not_now_early(e)),
    };
    let rosters = Rosters::default();
    let (ties, at_ends) = tie_these(api, &sources, from, to, k, associations, senders, None, &rosters).await?;
    Ok(TiedSources { sources: sources.into_iter().zip(ties).collect(), at_ends, rosters })
}

/// These sources of a window, each tied at its first and its last moment in it, with these
/// associations, asked of a project or not; and whether the map was built at the window's ends
/// alone.
#[allow(clippy::too_many_arguments)]
async fn tie_these<S: Store + Registry>(api: &Api<S>, sources: &[SourceSeen], from: u64, to: u64, k: u64, associations: &[Association], senders: &[SenderRow], asking: Option<&str>, rosters: &Rosters) -> Result<(Vec<Tie>, bool), Early> {
    use infr_resolve::tie::{Source, over_window, tie_in};
    // A source of a sender these rows do not hold, one a part takes from any sender, is tied in
    // its own sender's scope: those senders' rows are read by their IDs, and only they.
    let known: BTreeSet<Id128> = senders.iter().map(|r| r.sender.id).collect();
    let missing: Vec<Id128> = sources.iter().map(|s| s.sender_id).filter(|id| !known.contains(id)).collect::<BTreeSet<_>>().into_iter().collect();
    let more = if missing.is_empty() { Vec::new() } else { api.store.ingest_senders_by_id(&api.tenant, &missing).await.map_err(not_now_early)? };
    // Each source is tied at its first and its last moment in the window; the moments are shared, and bounded.
    // They stay inside the source's own span, its first time rounded up and its last down, so a
    // pod is never looked for before it began or after it ended. A source whose span holds no
    // moment is tied at its own first and last times: the moment before it began may be another's.
    let down = |t: u64| t - t % TIE_MOMENT_NS;
    let ends = |s: &SourceSeen| {
        let up = down(s.first_ns.saturating_add(TIE_MOMENT_NS - 1));
        if up <= s.last_ns { (up, down(s.last_ns)) } else { (s.first_ns, s.last_ns) }
    };
    let by_id: BTreeMap<Id128, &SenderRow> = senders.iter().chain(&more).map(|r| (r.sender.id, r)).collect();
    let used: BTreeSet<Id128> = sources.iter().map(|s| s.sender_id).collect();
    let unbound = unbound(api, &used.iter().filter_map(|id| by_id.get(id).copied()).collect::<Vec<_>>(), associations, asking, rosters).await?;
    let scopes: Vec<Result<String, String>> = sources.iter().map(|s| scope_of(s, &by_id, &unbound)).collect();
    let mut moments: BTreeSet<u64> = sources.iter().zip(&scopes).filter(|(_, scope)| scope.is_ok()).flat_map(|(s, _)| {
        let (a, b) = ends(s);
        [a, b]
    }).collect();
    let at_ends = moments.len() > MAX_TIE_TIMES;
    if at_ends {
        moments = [from, to].into_iter().collect();
    }
    let rules = Rules { lookback_ns: 0, ..Rules::default() };
    let mut maps = BTreeMap::new();
    let scope_key = format!("{associations:?}");
    // Every map at once: each is read and built on its own, and the sources wait for the last.
    let made = futures_util::future::join_all(moments.iter().map(|t| {
        let cell = kept_cell(&api.tie_maps, (*t, k, scope_key.clone()), TIE_MAPS);
        let rules = &rules;
        async move { cell.get_or_try_init(|| async { graph_and_listeners(api, *t, k, rules, associations.to_vec()).await.map(std::sync::Arc::new) }).await.cloned() }
    }))
    .await;
    // A read that fails ends the question, as not now, the first moment's failure said, and
    // nothing is kept of it.
    for (t, map) in moments.iter().zip(made) {
        maps.insert(*t, map?);
    }
    let nearest = |t: u64| if t.saturating_sub(from) < to.saturating_sub(t) { from } else { to };
    // At the window's ends, each of a source's times is tied at the end nearest it: only if that
    // end is near it, and inside the source's own span.
    let reaches = |s: &SourceSeen, t: u64| t.abs_diff(nearest(t)) <= END_REACH_NS && (s.first_ns..=s.last_ns).contains(&nearest(t));
    let out = sources
        .iter()
        .zip(scopes)
        .map(|(s, scope)| {
            let source = Source { attributes: s.resource.clone(), log_path: s.log_path.clone() };
            match scope {
                Err(why) => Tie::Untied { why },
                // At the window's ends, a time far from both, or an end outside the source's span,
                // would tie it at a moment it did not send at.
                Ok(_) if at_ends && !(reaches(s, s.first_ns) && reaches(s, s.last_ns)) => Tie::Untied { why: "the window is too long to tie it at its own times: ask a shorter window".into() },
                Ok(scope) => {
                    let at = |moment: u64| match maps.get(&moment).map(|m| m.as_ref()) {
                        Some((g, l)) => tie_in(&source, g, l, &scope, associations),
                        None => Tie::Untied { why: "no map was made at that time".into() },
                    };
                    let (first, last) = if at_ends { (nearest(s.first_ns), nearest(s.last_ns)) } else { ends(s) };
                    over_window(at(first), at(last))
                }
            }
        })
        .collect();
    Ok((out, at_ends))
}

// ---- Questions of a project: which sources are its, and in which part. ----

/// The project a question is asked of, at the version used, and the part asked.
pub(crate) struct Asking {
    name: String,
    version: u64,
    project: crate::projects::Project,
    part: Option<String>,
}

impl Asking {
    /// What an answer says of the project it used.
    fn said(&self) -> Value {
        let mut out = json!({ "name": self.name, "version": self.version });
        if let Some(part) = &self.part {
            out["part"] = json!(part);
        }
        out
    }
}

/// The project a question names, at the version asked or its current one. A part asked is one of
/// its parts at that version, and one that reads rows.
pub(crate) async fn asking<S: Store + Registry>(api: &Api<S>, scope: &crate::questions::Scope) -> Result<Option<Asking>, Early> {
    let Some(name) = &scope.project else { return Ok(None) };
    let (version, project) = crate::api_projects::project_at(api, name, scope.version).await?;
    if let Some(part) = &scope.part {
        match project.part(part) {
            None => return Err(early(refuse(StatusCode::BAD_REQUEST, &format!("no part {part} in project {name} at version {version}")))),
            Some(p) if p.is == crate::projects::Counterpart::None => return Err(early(refuse(StatusCode::BAD_REQUEST, &format!("the part {part} reads no rows by itself: ask the project with the conditions that pick its rows")))),
            Some(_) => {}
        }
    }
    Ok(Some(Asking { name: name.clone(), version, project, part: scope.part.clone() }))
}

/// An answer, and the project it used when it was asked of one.
fn with_project(mut out: Value, asking: &Option<Asking>) -> Value {
    if let Some(a) = asking {
        out["project"] = a.said();
    }
    out
}

/// At most this many placements are kept, each within `PLACEMENT_BYTES` and all of them within
/// `PLACEMENTS_BYTES`: one larger is used by its question and not kept.
const PLACEMENTS: usize = 16;
const PLACEMENT_BYTES: usize = 4 * 1024 * 1024;
const PLACEMENTS_BYTES: usize = 32 * 1024 * 1024;

/// A project's sources in one window at one K, each placed, with what the read examined.
pub(crate) struct Placement {
    /// What it is kept by.
    key: String,
    project: String,
    membership: crate::projects::Membership,
    senders: Vec<SenderRow>,
    pub(crate) found: Vec<SourceSeen>,
    pub(crate) placed: Vec<crate::projects::Placed>,
    examined_rows: u64,
    window: (u64, u64),
    k: u64,
    /// Each source's tie, made with the project's clusters when the project or a question needs
    /// them, once.
    ties: tokio::sync::OnceCell<std::sync::Arc<(Vec<Tie>, bool)>>,
    /// About what it holds without its ties, and what they hold once made: what its bounds count.
    bytes: usize,
    tie_bytes: std::sync::atomic::AtomicUsize,
    /// The other projects' rosters it was made with, its ties' among them once they are made.
    rosters: Rosters,
    /// Why the store refused to find its sources, in words: kept as a placement is, so the
    /// questions of one refresh that wait for it are refused at once, not each after its own read.
    refused: Option<String>,
}

type PlacementCell = std::sync::Arc<tokio::sync::OnceCell<std::sync::Arc<Placement>>>;

impl Placement {
    /// The sources of the project, or of one part: each its sender and its ID, which its rows
    /// are read by.
    fn ids(&self, part: Option<&str>) -> Vec<crate::store::SourceKey> {
        self.found.iter().zip(&self.placed).filter(|(_, p)| p.in_project && part.is_none_or(|part| p.part.as_deref() == Some(part))).map(|(s, _)| s.key()).collect()
    }

    /// The part a source of the project is in, by the ID its stream carries: a stream read by
    /// the project's sources is of one of them, never of a source outside it with the same ID.
    fn part_of(&self, sender: Id128, source_id: u64) -> Option<&str> {
        self.found.iter().zip(&self.placed).find(|(s, p)| p.in_project && s.sender_id == sender && s.source_id == source_id).and_then(|(_, p)| p.part.as_deref())
    }

    /// Its ties, made once when first asked for: kept with it, so they count against its bounds
    /// from then on. None when what they were made from moved while they were made: the rosters
    /// they read are read after the placement's, and they are made from one moment with it, as
    /// `kept_holding` makes it, or not at all.
    async fn ties<S: Store + Registry>(&self, api: &Api<S>, a: &Asking) -> Result<Option<std::sync::Arc<(Vec<Tie>, bool)>>, Early> {
        let tied = self
            .ties
            .get_or_try_init(|| async {
                let tied = tie_these(api, &self.found, self.window.0, self.window.1, self.k, &self.membership.associations(), &self.senders, Some(&self.project), &self.rosters).await?;
                if placement_senders(api, a, self.window, self.k).await?.0 != self.key || !self.rosters.hold(api).await? {
                    return Err(NotMade::Moved);
                }
                self.tie_bytes.store(ties_bytes(&tied.0), std::sync::atomic::Ordering::Relaxed);
                Ok::<_, NotMade>(std::sync::Arc::new(tied))
            })
            .await;
        let tied = match tied {
            Ok(tied) => tied.clone(),
            Err(NotMade::Early(e)) => return Err(e),
            Err(NotMade::Moved) => return Ok(None),
        };
        bound_placements(api, self);
        Ok(Some(tied))
    }

    /// About how many bytes it holds, its ties among them once they are made.
    fn bytes(&self) -> usize {
        self.bytes + self.tie_bytes.load(std::sync::atomic::Ordering::Relaxed) + self.rosters.bytes()
    }
}

/// About how many bytes a placement holds besides its ties: itself and its key, the senders and
/// the membership it was made with, and its sources, each placed.
fn bytes_of(key: &str, senders: &[SenderRow], membership: &crate::projects::Membership, found: &[SourceSeen], placed: &[crate::projects::Placed]) -> usize {
    let sender = |r: &SenderRow| 128 + r.sender.tenant.len() + r.sender.name.len() + r.sender.scope.len() + r.sender.project.as_ref().map_or(0, String::len);
    let source = |s: &SourceSeen| 160 + s.sender.len() + s.service.len() + s.log_path.as_ref().map_or(0, String::len) + s.resource.iter().map(|(k, v)| 48 + k.len() + v.len()).sum::<usize>();
    std::mem::size_of::<Placement>() + key.len() + senders.iter().map(sender).sum::<usize>() + membership.bytes() + found.iter().map(source).sum::<usize>() + placed.iter().map(|p| 64 + p.why.len() + p.part.as_ref().map_or(0, String::len)).sum::<usize>()
}

/// About how many bytes ties hold.
fn ties_bytes(ties: &[Tie]) -> usize {
    ties.iter()
        .map(|t| match t {
            Tie::Tied { workload, .. } => 112 + workload.authority.len() + workload.namespace.len() + workload.name.len(),
            Tie::Untied { why } => 48 + why.len(),
        })
        .sum()
}

/// What a placement is kept by: the project at its version, the window and K, and a digest of
/// its clusters and of the senders it was made with, which are not kept by K. The senders
/// themselves are not in it.
fn placement_key(a: &Asking, window: (u64, u64), k: u64, senders: &[SenderRow]) -> String {
    let mut digest = xxhash_rust::xxh3::Xxh3::new();
    for c in &a.project.clusters {
        digest.update(&(c.name.len() as u64).to_le_bytes());
        digest.update(c.name.as_bytes());
        digest.update(&(c.producers.len() as u64).to_le_bytes());
        c.producers.iter().for_each(|p| digest.update(&p.0.to_le_bytes()));
    }
    for r in senders {
        digest.update(&r.sender.id.0.to_le_bytes());
        for text in [r.sender.scope.as_str(), r.sender.project.as_deref().unwrap_or("\u{0}")] {
            digest.update(&(text.len() as u64).to_le_bytes());
            digest.update(text.as_bytes());
        }
    }
    format!("{} {} {k} {} {} {:032x}", a.name, a.version, window.0, window.1, digest.digest128())
}

/// Keeps the placements within their bounds, as one is made and as its ties are: one past
/// `PLACEMENT_BYTES` is not kept, and the oldest go first past `PLACEMENTS_BYTES`.
fn bound_placements<S>(api: &Api<S>, made: &Placement) {
    let mut kept = api.placements.lock().unwrap();
    if made.bytes() > PLACEMENT_BYTES {
        kept.retain(|(k2, ..)| *k2 != made.key);
    }
    while kept.iter().filter_map(|(_, _, c)| c.get()).map(|p| p.bytes()).sum::<usize>() > PLACEMENTS_BYTES {
        kept.remove(0);
    }
}

/// The senders a project's placement is made with, and what it is kept by with them.
async fn placement_senders<S: Store + Registry>(api: &Api<S>, a: &Asking, window: (u64, u64), k: u64) -> Result<(String, Vec<SenderRow>), Early> {
    let scopes = crate::projects::Membership::scopes(&a.project);
    let senders = api.store.ingest_senders_for(&api.tenant, &a.name, &scopes).await.map_err(not_now_early)?;
    Ok((placement_key(a, window, k, &senders), senders))
}

/// The project's sources in a window at K, each placed: made in the store's own read of its
/// candidates, and kept for the questions of one refresh, while the other projects' rosters it
/// was made with have not moved.
async fn placement<S: Store + Registry>(api: &Api<S>, a: &Asking, window: (u64, u64), k: u64) -> Result<std::sync::Arc<Placement>, Early> {
    use crate::projects::Membership;
    let made = kept_holding(api, &api.placements, PLACEMENTS, window.0, |p: &Placement| &p.rosters, || placement_senders(api, a, window, k), |key, senders: Vec<SenderRow>| async move {
            let rosters = Rosters::default();
            // A sender of another project scoped to a cluster of this name and other hosts is not of this cluster.
            let senders = bound_senders(api, senders, &a.project.associations(), &a.name, &rosters).await?;
            let membership = Membership::new(&a.project, &senders);
            // What the maps for its ties share is read while its sources are.
            let ready = async {
                if membership.needs_ties() {
                    api.store.ready_marks(&api.tenant, k).await;
                }
            };
            let read = membership.read(window.0, window.1, k);
            let (found, ()) = tokio::join!(api.store.app_sources_for(&api.tenant, &read), ready);
            let (ties, tie_bytes) = (tokio::sync::OnceCell::new(), std::sync::atomic::AtomicUsize::new(0));
            let found = match found {
                Ok(Ok(found)) => found,
                // Kept, as an answer is: the same question at the same K is refused the same way.
                Ok(Err(why)) => {
                    let bytes = bytes_of(&key, &senders, &membership, &[], &[]) + why.len();
                    return Ok(std::sync::Arc::new(Placement { key: key.clone(), project: a.name.clone(), membership, senders, found: Vec::new(), placed: Vec::new(), examined_rows: 0, window, k, ties, bytes, tie_bytes, rosters, refused: Some(why) }));
                }
                Err(e) => return Err(not_now_early(e)),
            };
            let placed: Vec<crate::projects::Placed> = if membership.needs_ties() {
                let tied = tie_these(api, &found.sources, window.0, window.1, k, &membership.associations(), &senders, Some(&a.name), &rosters).await?;
                let placed = found.sources.iter().zip(&tied.0).map(|(s, t)| membership.place(s, Some(t))).collect();
                tie_bytes.store(ties_bytes(&tied.0), std::sync::atomic::Ordering::Relaxed);
                let _ = ties.set(std::sync::Arc::new(tied));
                placed
            } else {
                found.sources.iter().map(|s| membership.place(s, None)).collect()
            };
            let bytes = bytes_of(&key, &senders, &membership, &found.sources, &placed);
            Ok(std::sync::Arc::new(Placement { key: key.clone(), project: a.name.clone(), membership, senders, found: found.sources, placed, examined_rows: found.examined_rows, window, k, ties, bytes, tie_bytes, rosters, refused: None }))
        })
        .await?;
    // Kept only within its bounds: one too large is not kept, and the oldest go first past all of them.
    bound_placements(api, &made);
    if let Some(why) = &made.refused {
        return Err(early(refuse(StatusCode::BAD_REQUEST, why)));
    }
    Ok(made)
}

/// The sources a question reads, and the ties for its answer. Of a project: its sources, or its
/// part's; with a workload, those of them tied to it. Without one: every source, or those tied
/// to the workload.
pub(crate) struct Chosen {
    /// Each its sender and its ID: an ID alone may be two senders'.
    pub(crate) sources: Option<Vec<crate::store::SourceKey>>,
    pub(crate) ties: Vec<Value>,
    pub(crate) placement: Option<std::sync::Arc<Placement>>,
    /// Of what no project claims: the moment it was made at, which its answer names.
    pub(crate) moment: Option<crate::unclaimed::Moment>,
}

/// `evidence` is the window membership is chosen over: what the route reads, which may be wider
/// than the window asked.
pub(crate) async fn chosen_sources<S: Store + Registry>(api: &Api<S>, q: &[(String, String)], asking: Option<&Asking>, workload: Option<&WorkloadKey>, evidence: (u64, u64), k: u64) -> Result<Chosen, Early> {
    // Unclaimed scope selects sources outside every live project.
    if one(q, "unclaimed") == Some("yes") {
        return crate::unclaimed::sources(api, q, workload, evidence, k).await;
    }
    let Some(a) = asking else {
        let (sources, ties) = workload_sources(api, q, workload, evidence.0, evidence.1, k).await?;
        return Ok(Chosen { sources, ties, placement: None, moment: None });
    };
    if one(q, "cluster").is_some() || one(q, "producers").is_some() {
        return Err(early(refuse(StatusCode::BAD_REQUEST, "the project names its clusters: ask it without cluster and producers")));
    }
    let Some(workload) = workload else {
        let placement = placement(api, a, evidence, k).await?;
        return Ok(Chosen { sources: Some(placement.ids(a.part.as_deref())), ties: Vec::new(), placement: Some(placement), moment: None });
    };
    // The project's sources tied to the workload: ties made even when the project needs none,
    // and made again with the placement when what they are made from moved as they were made.
    let mut moved = 0;
    let (placement, tied) = loop {
        let placement = placement(api, a, evidence, k).await?;
        match placement.ties(api, a).await? {
            Some(tied) => break (placement, tied),
            None => {
                moved += 1;
                if moved >= MADE_AGAIN {
                    return Err(kept_moving());
                }
                // The placement is no longer kept: what it was made from has moved.
                api.placements.lock().unwrap().retain(|(_, _, c)| c.get().is_none_or(|p| !std::sync::Arc::ptr_eq(p, &placement)));
            }
        }
    };
    let (mut ids, mut ties) = (Vec::new(), Vec::new());
    for ((s, placed), t) in placement.found.iter().zip(&placement.placed).zip(&tied.0) {
        if !placed.in_project {
            continue;
        }
        let used = matches!(t, Tie::Tied { workload: w, .. } if w == workload);
        if used {
            ids.push(s.key());
        }
        ties.push(json!({ "source": s, "tie": t, "used": used }));
    }
    Ok(Chosen { sources: Some(ids), ties, placement: Some(placement), moment: None })
}

/// Why a part of workloads has no source over a window, when that is so because the project's
/// sources could not be tied to its workload there: the stretches of the window that no agent
/// run of a host the part's workload runs on covers, each said with its host, where the map the
/// ties are made from is missing; or, with every host covered, why the first untied source was not
/// tied. Nothing when the part has a source, takes sources by their resource, or the project had
/// no source to tie. An answer read from no source is then not a silent empty one.
pub(crate) async fn part_untied<S: Store + Registry>(api: &Api<S>, a: &Asking, placement: &Placement, window: (u64, u64), k: u64) -> Result<Vec<String>, Early> {
    use crate::projects::Counterpart;
    use crate::store::Scope;
    let Some(name) = a.part.as_deref() else { return Ok(Vec::new()) };
    let Some(Counterpart::Workload(w)) = a.project.part(name).map(|p| &p.is) else { return Ok(Vec::new()) };
    if !placement.ids(Some(name)).is_empty() {
        return Ok(Vec::new());
    }
    let Some(ties) = placement.ties.get() else { return Ok(Vec::new()) };
    if !ties.0.iter().any(|t| matches!(t, Tie::Untied { .. })) {
        return Ok(Vec::new());
    }
    let untied: Vec<&str> = ties.0.iter().zip(&placement.placed).filter_map(|(t, p)| match t {
        Tie::Untied { why } if p.in_project => Some(why.as_str()),
        _ => None,
    }).collect();
    let hosts: Vec<Id128> = match Scope::parse(&w.authority) {
        Ok(Scope::Host(h)) => vec![h],
        Ok(Scope::Cluster(c)) => a.project.clusters.iter().filter(|x| x.name == c).flat_map(|x| x.producers.iter().copied()).collect::<BTreeSet<_>>().into_iter().collect(),
        _ => Vec::new(),
    };
    let rules = Rules { lookback_ns: 0, ..Rules::default() };
    let marks = api.store.marks(&api.tenant, k, window.1, &rules).await.map_err(not_now_early)?;
    let mut said = Vec::new();
    for host in hosts {
        // Each run of the host, from its first record to its last, on the wall clock.
        let mut runs: Vec<(u64, u64)> = marks.runs.iter().filter(|r| r.producer == host).map(|r| (r.first.wall_ns, (i128::from(r.last_boot_ns) + i128::from(r.first.wall_ns) - i128::from(r.first.boot_ns)).max(0) as u64)).collect();
        runs.sort();
        let (mut at, mut gaps) = (window.0, Vec::new());
        for (first, last) in runs {
            if first > at && at <= window.1 {
                gaps.push((at, first.saturating_sub(1).min(window.1)));
            }
            at = at.max(last.saturating_add(1));
        }
        if at <= window.1 {
            gaps.push((at, window.1));
        }
        // A run that ends where the next begins, within the silence the map allows, leaves no gap in it.
        for (from, to) in gaps.into_iter().filter(|(from, to)| to - from > rules.silence_ns) {
            said.push(format!("no source of part {name} could be tied to its workload {}/{}: the map of host {host} is missing from {} to {}, which no agent run of that host covers, so what was sent then cannot be placed in the part", w.namespace, w.name, utc_text(from), utc_text(to)));
        }
    }
    if said.is_empty() && let Some(first) = untied.first() {
        said.push(format!("no source of part {name} could be tied to its workload {}/{} over the window: {} of the project's sources were not tied, the first because {}", w.namespace, w.name, untied.len(), first));
    }
    Ok(said)
}

/// A time as UTC to the second, as an answer's words say it: `2026-11-27 15:33:10 UTC`.
fn utc_text(ns: u64) -> String {
    match time::OffsetDateTime::from_unix_timestamp((ns / 1_000_000_000) as i64) {
        Ok(t) => format!("{} {:02}:{:02}:{:02} UTC", t.date(), t.hour(), t.minute(), t.second()),
        Err(_) => format!("{ns} ns"),
    }
}

/// A source as a project's sources list says it: where it is placed and why, and its tie when
/// one was made.
fn placed_json(s: &SourceSeen, placed: &crate::projects::Placed, tie: Option<&Tie>) -> Value {
    let mut out = json!({ "source": s, "part": placed.part, "in_project": placed.in_project, "why": placed.why });
    if let Some(t) = tie {
        out["tie"] = json!(t);
    }
    out
}

async fn app_sources<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let Ok(_turn) = crate::app_logs::QUESTIONS.acquire().await else { return refuse(StatusCode::SERVICE_UNAVAILABLE, "the server is stopping") };
    let q = pairs(&raw);
    let asked = or_asked!(crate::questions::sources(&Params::of(raw.as_deref())));
    // Unclaimed sources use their own paginated listing.
    if asked.scope.unclaimed {
        return crate::unclaimed::sources_answer(&api, &q, &asked).await;
    }
    let asking = or_answer!(asking(&api, &asked.scope).await);
    let (from, to) = (asked.from, asked.to);
    let k = or_answer!(k_for(&api, asked.k).await);
    let Some(a) = &asking else {
        let associations: Vec<Association> = or_answer!(asked_cluster(&q)).into_iter().collect();
        let tied = or_answer!(tied_sources(&api, &associations, from, to, k).await);
        let out: Vec<Value> = tied.sources.iter().map(|(s, t)| json!({ "source": s, "tie": t })).collect();
        return Json(json!({ "k": k, "from": from, "to": to, "tied_at_window_ends": tied.at_ends, "sources": out })).into_response();
    };
    let chosen = or_answer!(chosen_sources(&api, &q, Some(a), None, (from, to), k).await);
    let Some(p) = chosen.placement else { return refuse(StatusCode::INTERNAL_SERVER_ERROR, "the project's sources were not placed") };
    let tie_of = |i: usize| p.ties.get().map(|t| &t.0[i]);
    let (sources, examined) = if asked.all {
        // Every source of the window, each with why it is in or out: the project's as placed,
        // the rest as no part of it claims them.
        let read = crate::store::SourcesRead { from_ns: from, to_ns: to, k, senders: Vec::new(), resources: vec![BTreeMap::new()], max_sources: crate::projects::MAX_SOURCES, max_rows: crate::projects::MAX_ROWS_EXAMINED };
        let everything = or_refused!(api.store.app_sources_for(&api.tenant, &read).await);
        let at: BTreeMap<(u64, Id128), usize> = p.found.iter().enumerate().map(|(i, s)| ((s.source_id, s.sender_id), i)).collect();
        let out: Vec<Value> = everything.sources.iter().map(|s| match at.get(&(s.source_id, s.sender_id)) {
            Some(i) => placed_json(s, &p.placed[*i], tie_of(*i)),
            None => placed_json(s, &p.membership.place(s, None), None),
        }).collect();
        (out, everything.examined_rows)
    } else {
        let out: Vec<Value> = p.found.iter().zip(&p.placed).enumerate().filter(|(_, (_, pl))| pl.in_project && a.part.as_ref().is_none_or(|part| pl.part.as_ref() == Some(part))).map(|(i, (s, pl))| placed_json(s, pl, tie_of(i))).collect();
        (out, p.examined_rows)
    };
    Json(with_project(json!({ "k": k, "from": from, "to": to, "examined_rows": examined, "sources": sources }), &asking)).into_response()
}


// ---- The applications' own logs and traces: `app_logs`. ----

/// For a workload: the sources tied to it, chosen before anything is read, and every source's
/// tie, used or not. Without one, every source.
async fn workload_sources<S: Store + Registry>(api: &Api<S>, q: &[(String, String)], workload: Option<&WorkloadKey>, from: u64, to: u64, k: u64) -> Result<(Option<Vec<crate::store::SourceKey>>, Vec<Value>), Early> {
    let Some(workload) = workload else { return Ok((None, Vec::new())) };
    let associations: Vec<Association> = asked_cluster(q)?.into_iter().collect();
    let (ids, ties) = tied_to(api, &associations, workload, from, to, k).await?;
    Ok((Some(ids), ties))
}

/// The sources of a window tied to a workload, as a map made with these associations keys it, and
/// every source's tie, used or not.
async fn tied_to<S: Store + Registry>(api: &Api<S>, associations: &[Association], workload: &WorkloadKey, from: u64, to: u64, k: u64) -> Result<(Vec<crate::store::SourceKey>, Vec<Value>), Early> {
    let tied = tied_sources(api, associations, from, to, k).await?;
    Ok(for_workload(tied.sources.iter().map(|(s, t)| (s, t)), workload))
}

/// Tie a bounded selection using its senders and the map on which it is displayed.
pub(crate) async fn ties_for_sources<S: Store + Registry>(api: &Api<S>, sources: &[SourceSeen], window: (u64, u64), k: u64, associations: &[Association]) -> Result<(Vec<Tie>, bool), Early> {
    tie_these(api, sources, window.0, window.1, k, associations, &[], None, &Rosters::default()).await
}

/// Which sources a workload reads, and the evidence for including or excluding each.
pub(crate) fn for_workload<'a>(sources: impl Iterator<Item = (&'a SourceSeen, &'a Tie)>, workload: &WorkloadKey) -> (Vec<crate::store::SourceKey>, Vec<Value>) {
    let mut ids = Vec::new();
    let mut ties = Vec::new();
    for (s, t) in sources {
        let used = matches!(t, Tie::Tied { workload: w, .. } if w == workload);
        if used {
            ids.push(s.key());
        }
        ties.push(json!({ "source": s, "tie": t, "used": used }));
    }
    (ids, ties)
}

/// What every logs and traces question reads by: its conditions on the table's rows, the body's
/// text for logs, its window, K, and its sources: a project's, a part's or a workload's. And
/// the ties, for the answer. A project's membership is chosen over `evidence`, what the route
/// reads.
pub(crate) async fn app_filter<S: Store + Registry>(api: &Api<S>, q: &[(String, String)], filters: crate::questions::Filters, window: (u64, u64), k: u64, asking: Option<&Asking>, evidence: (u64, u64)) -> Result<(crate::app_logs::Filter, Vec<Value>), Early> {
    app_filter_of(api, q, filters, window, k, asking, evidence).await.map(|f| (f.filter, f.ties))
}

/// What `app_filter` gives, and the moment of what no project claims when it is asked of that.
pub(crate) struct Filtered {
    pub(crate) filter: crate::app_logs::Filter,
    pub(crate) ties: Vec<Value>,
    pub(crate) moment: Option<crate::unclaimed::Moment>,
    /// Why a part asked has no source, when none could be tied over the window: said in the
    /// answer's `refused`, so an empty answer is never a silent one.
    pub(crate) untied: Vec<String>,
}

/// `app_filter`, with the moment its sources were chosen at.
pub(crate) async fn app_filter_of<S: Store + Registry>(api: &Api<S>, q: &[(String, String)], filters: crate::questions::Filters, (from, to): (u64, u64), k: u64, asking: Option<&Asking>, evidence: (u64, u64)) -> Result<Filtered, Early> {
    // A project's membership, and what no project claims, are chosen over what the route reads.
    let evidence = if asking.is_some() || one(q, "unclaimed") == Some("yes") { evidence } else { (from, to) };
    let chosen = chosen_sources(api, q, asking, filters.workload.as_ref(), evidence, k).await?;
    // A part with no source because none could be tied over what the route reads says so.
    let untied = match (asking, &chosen.placement) {
        (Some(a), Some(placement)) if chosen.sources.as_ref().is_some_and(Vec::is_empty) => part_untied(api, a, placement, evidence, k).await?,
        _ => Vec::new(),
    };
    Ok(Filtered { filter: crate::app_logs::Filter { wheres: filters.wheres, ors: filters.ors, text: filters.text, sources: chosen.sources, from_ns: from, to_ns: to, k }, ties: chosen.ties, moment: chosen.moment, untied })
}

/// An answer with what `Filtered::untied` says (`untied`), as its `refused`, labelled by the part: only when
/// there is something to say, so every other answer is as it was.
fn with_untied(mut out: Value, untied: &[String], asking: &Option<Asking>) -> Value {
    if !untied.is_empty() {
        let part = asking.as_ref().and_then(|a| a.part.clone()).unwrap_or_default();
        out["refused"] = json!(untied.iter().map(|why| json!({ "labels": { "part": part }, "why": why })).collect::<Vec<_>>());
    }
    out
}

/// The question a cursor is of: every parameter but the cursor and the project's version, in one
/// order. A later page is read at the version its cursor carries.
fn question_of(q: &[(String, String)]) -> String {
    let mut kept: Vec<&(String, String)> = q.iter().filter(|(k, _)| k != "cursor" && k != "project_version").collect();
    kept.sort();
    form_urlencoded::Serializer::new(String::new()).extend_pairs(kept).finish()
}

/// Where the available data begins: earlier rows are past retention.
fn available_from<S: Store>(api: &Api<S>, stream: crate::store::Stream) -> u64 {
    api.store.app_retention().horizon_ns(stream, crate::otlp_http::now_ns())
}

pub(crate) async fn app_logs<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    use crate::app_logs::{After, LogsRead};
    check!(api, headers);
    let q = pairs(&raw);
    let l = or_asked!(crate::questions::logs(&Params::of(raw.as_deref())));
    let (from, to, limit, order) = (l.from, l.to, l.limit, l.order);
    let question = question_of(&q);
    // A later page is read at its first page's K and project version, after its last line.
    let mut scope = l.scope.clone();
    let (asked, after, first) = match l.cursor.as_deref() {
        None => (l.k, None, None),
        Some(c) => {
            let (k, made, after) = or_bad!(crate::app_logs::cursor_read(c, &question));
            if scope.unclaimed && made.moment.is_none() {
                return refuse(StatusCode::BAD_REQUEST, "the cursor has no moment for what no project claims: ask again from the start");
            }
            if let (Some(asked), Some(made)) = (scope.version, made.version)
                && asked != made
            {
                return refuse(StatusCode::BAD_REQUEST, &format!("the cursor was made at version {made} of the project, not {asked}: ask its next pages without project_version, or ask again from the first page"));
            }
            scope.version = made.version.or(scope.version);
            (Some(k), Some(after), made.moment)
        }
    };
    let asking = or_answer!(asking(&api, &scope).await);
    let k = or_answer!(k_for(&api, asked).await);
    let _turn = crate::app_logs::QUESTIONS.acquire().await;
    let f = or_answer!(app_filter_of(&api, &q, l.filters, (from, to), k, asking.as_ref(), (from, to)).await);
    // A later page of what no project claims is of its first page's moment, or refused.
    if let (Some(first), Some(m)) = (&first, &f.moment)
        && let Some(why) = m.changed_since(first)
    {
        return refuse(StatusCode::BAD_REQUEST, why);
    }
    let read = LogsRead { filter: f.filter, order, limit, after };
    let mut lines = or_refused!(api.store.read_logs(&api.tenant, &read).await);
    let more = lines.len() > limit;
    lines.truncate(limit);
    let made = crate::app_logs::MadeAt { version: asking.as_ref().map(|a| a.version), moment: f.moment.as_ref().map(crate::unclaimed::Moment::digests) };
    let cursor = lines.last().filter(|_| more).map(|l| crate::app_logs::cursor_text(&question, k, &made, &After::of(l)));
    let out = with_project(with_untied(json!({ "k": k, "from": from, "to": to, "available_from": available_from(&api, crate::store::Stream::AppLogs), "lines": lines, "cursor": cursor, "ties": f.ties }), &f.untied, &asking), &asking);
    Json(crate::unclaimed::with_moment(out, f.moment.as_ref())).into_response()
}

pub(crate) async fn app_log_stats<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    use crate::app_logs::StatsRead;
    check!(api, headers);
    let q = pairs(&raw);
    let s = or_asked!(crate::questions::log_stats(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &s.scope).await);
    let (from, to, step_ns) = (s.from, s.to, s.step_ns);
    let k = or_answer!(k_for(&api, s.k).await);
    let _turn = crate::app_logs::QUESTIONS.acquire().await;
    let f = or_answer!(app_filter_of(&api, &q, s.filters, (from, to), k, asking.as_ref(), (from, to)).await);
    let read = StatsRead { filter: f.filter, by: s.by, aggs: s.aggs, sort: s.sort, limit: s.limit, step_ns };
    let stats = or_refused!(api.store.log_stats(&api.tenant, &read).await);
    let aggs: Vec<&str> = read.aggs.iter().map(|a| a.name.as_str()).collect();
    let out = with_project(with_untied(json!({ "k": k, "from": from, "to": to, "step_s": step_ns.map(|s| s as f64 / 1e9), "available_from": available_from(&api, crate::store::Stream::AppLogs), "steps": read.steps(), "aggs": aggs, "groups": stats.groups, "truncated": stats.truncated, "ties": f.ties }), &f.untied, &asking), &asking);
    Json(crate::unclaimed::with_moment(out, f.moment.as_ref())).into_response()
}

async fn app_log_values<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = pairs(&raw);
    let v = or_asked!(crate::questions::log_values(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &v.scope).await);
    let (from, to) = (v.from, v.to);
    let k = or_answer!(k_for(&api, v.k).await);
    let _turn = crate::app_logs::QUESTIONS.acquire().await;
    let f = or_answer!(app_filter_of(&api, &q, v.filters, (from, to), k, asking.as_ref(), (from, to)).await);
    let values = or_refused!(api.store.log_values(&api.tenant, &crate::app_logs::ValuesRead { filter: f.filter, field: v.field, limit: v.limit }).await);
    let out = with_project(with_untied(json!({ "k": k, "from": from, "to": to, "available_from": available_from(&api, crate::store::Stream::AppLogs), "field": v.name, "values": values.values, "truncated": values.truncated, "ties": f.ties }), &f.untied, &asking), &asking);
    Json(crate::unclaimed::with_moment(out, f.moment.as_ref())).into_response()
}

pub(crate) async fn app_traces<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    use crate::app_logs::TracesRead;
    check!(api, headers);
    let q = pairs(&raw);
    let t = or_asked!(crate::questions::traces(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &t.scope).await);
    let (from, to) = (t.from, t.to);
    let k = or_answer!(k_for(&api, t.k).await);
    let _turn = crate::app_logs::QUESTIONS.acquire().await;
    // A trace is read whole, so the project's membership is chosen over all it reads: a root
    // that began before the window is the project's when its source is. Traces are still
    // picked by their spans inside the window.
    let margin = crate::app_logs::TRACE_MARGIN_NS;
    let f = or_answer!(app_filter_of(&api, &q, t.filters, (from, to), k, asking.as_ref(), (from.saturating_sub(margin), to.saturating_add(margin))).await);
    let traces = or_refused!(api.store.read_traces(&api.tenant, &TracesRead { filter: f.filter, order: t.order, limit: t.limit }).await);
    let out = with_project(
        json!({
            "k": k, "from": from, "to": to, "available_from": available_from(&api, crate::store::Stream::AppSpans), "order": t.order_name,
            "traces": traces.traces, "truncated": traces.truncated, "ties": f.ties,
            "note": "a trace is picked by its spans in the window and read whole, up to 15 minutes either side; one with its root may still lack children that were never received",
        }),
        &asking,
    );
    let out = with_untied(out, &f.untied, &asking);
    Json(crate::unclaimed::with_moment(out, f.moment.as_ref())).into_response()
}

/// A trace's own sources, from its spans: each placed by itself, never by a window's sources.
fn sources_of_spans(spans: &[crate::app_logs::SpanLine], senders: &[SenderRow]) -> Vec<SourceSeen> {
    let mut by: BTreeMap<(u64, Id128), SourceSeen> = BTreeMap::new();
    for s in spans {
        let Some(sender) = s.sender else { continue };
        let name = senders.iter().find(|r| r.sender.id == sender).map(|r| r.sender.name.clone()).unwrap_or_default();
        let e = by.entry((s.source_id, sender)).or_insert_with(|| SourceSeen { source_id: s.source_id, sender_id: sender, sender: name, service: s.service.clone(), resource: s.resource.clone(), log_path: None, signals: vec!["traces".into()], rows: 0, first_ns: s.start_ns, last_ns: s.start_ns });
        e.rows += 1;
        e.first_ns = e.first_ns.min(s.start_ns);
        e.last_ns = e.last_ns.max(s.start_ns);
    }
    by.into_values().collect()
}

pub(crate) async fn app_trace<S: Store + Registry>(State(api): State<Arc<Api<S>>>, axum::extract::Path(trace_id): axum::extract::Path<String>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = pairs(&raw);
    let mut asked = Params::of(raw.as_deref());
    asked.path.insert("trace_id".into(), trace_id);
    let t = or_asked!(crate::questions::trace(&asked));
    let asking = or_answer!(asking(&api, &t.scope).await);
    let trace_id = t.trace_id;
    // Without a window, every span still kept.
    let (from, to) = t.window.unwrap_or((0, u64::MAX));
    let k = or_answer!(k_for(&api, t.k).await);
    let _turn = crate::app_logs::QUESTIONS.acquire().await;
    let horizon = available_from(&api, crate::store::Stream::AppSpans);
    let Some(a) = &asking else {
        let (sources, ties) = or_answer!(workload_sources(&api, &q, t.workload.as_ref(), from.max(horizon), to.min(crate::otlp_http::now_ns()).max(from.max(horizon)), k).await);
        let filter = crate::app_logs::Filter { sources, from_ns: from, to_ns: to, k, ..Default::default() };
        let spans = or_refused!(api.store.read_trace(&api.tenant, &crate::app_logs::TraceRead { filter, trace_id: trace_id.clone() }).await);
        if spans.len() > crate::app_logs::MAX_TRACE_SPANS {
            return refuse(StatusCode::BAD_REQUEST, &format!("the trace has more than {} spans: ask a window of it with from and to", crate::app_logs::MAX_TRACE_SPANS));
        }
        if spans.is_empty() {
            return refuse(StatusCode::NOT_FOUND, "no span of this trace is held at this K");
        }
        let missing_root = !spans.iter().any(|s| s.parent_span_id.is_empty());
        return Json(json!({ "k": k, "trace_id": trace_id, "available_from": horizon, "missing_root": missing_root, "spans": spans, "ties": ties })).into_response();
    };
    if one(&q, "cluster").is_some() || one(&q, "producers").is_some() {
        return refuse(StatusCode::BAD_REQUEST, "the project names its clusters: ask it without cluster and producers");
    }
    // Of a project: the trace's spans by its ID's index, each placed by its own source.
    let filter = crate::app_logs::Filter { from_ns: from, to_ns: to, k, ..Default::default() };
    let mut spans = or_refused!(api.store.read_trace(&api.tenant, &crate::app_logs::TraceRead { filter, trace_id: trace_id.clone() }).await);
    if spans.len() > crate::app_logs::MAX_TRACE_SPANS {
        return refuse(StatusCode::BAD_REQUEST, &format!("the trace has more than {} spans: ask a window of it with from and to", crate::app_logs::MAX_TRACE_SPANS));
    }
    // Placed from one moment of the registry, as a kept placement is: made again when the senders
    // or a roster it read moved while it was made.
    let mut moved = 0;
    let (membership, sources, tied) = loop {
        let (key, senders) = or_answer!(placement_senders(&api, a, (from, to), k).await);
        let rosters = Rosters::default();
        let senders = or_answer!(bound_senders(&api, senders, &a.project.associations(), &a.name, &rosters).await);
        let membership = crate::projects::Membership::new(&a.project, &senders);
        let sources = sources_of_spans(&spans, &senders);
        let (lo, hi) = (sources.iter().map(|s| s.first_ns).min().unwrap_or(from), sources.iter().map(|s| s.last_ns).max().unwrap_or(to));
        let tied = if membership.needs_ties() || t.workload.is_some() { Some(or_answer!(tie_these(&api, &sources, lo, hi, k, &membership.associations(), &senders, Some(&a.name), &rosters).await).0) } else { None };
        if or_answer!(placement_senders(&api, a, (from, to), k).await).0 == key && or_answer!(rosters.hold(&api).await) {
            break (membership, sources, tied);
        }
        moved += 1;
        if moved >= MADE_AGAIN {
            return *kept_moving();
        }
    };
    let (mut keep, mut ties) = (BTreeSet::new(), Vec::new());
    for (i, s) in sources.iter().enumerate() {
        let tie = tied.as_ref().map(|t| &t[i]);
        let placed = membership.place(s, tie);
        if !placed.in_project || a.part.as_ref().is_some_and(|part| placed.part.as_ref() != Some(part)) {
            continue;
        }
        match (&t.workload, tie) {
            (Some(w), Some(tie)) => {
                let used = matches!(tie, Tie::Tied { workload, .. } if workload == w);
                ties.push(json!({ "source": s, "tie": tie, "used": used }));
                if used {
                    keep.insert(s.key());
                }
            }
            _ => {
                keep.insert(s.key());
            }
        }
    }
    // By each span's sender and source: a source ID alone may be another sender's too.
    let keep: Vec<crate::store::SourceKey> = keep.into_iter().collect();
    spans.retain(|s| crate::store::among(Some(&keep), s.sender, s.source_id));
    if spans.is_empty() {
        return refuse(StatusCode::NOT_FOUND, &format!("no span of this trace held at this K is the project {}'s at version {}", a.name, a.version));
    }
    let missing_root = !spans.iter().any(|s| s.parent_span_id.is_empty());
    Json(with_project(json!({ "k": k, "trace_id": trace_id, "available_from": horizon, "missing_root": missing_root, "spans": spans, "ties": ties }), &asking)).into_response()
}


async fn app_metric_names<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = pairs(&raw);
    let m = or_asked!(crate::questions::metric_names(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &m.scope).await);
    let (from, to) = (m.from, m.to);
    let k = or_answer!(k_for(&api, m.k).await);
    // A question as the others are: it waits its turn among the four.
    let Ok(_turn) = crate::app_logs::QUESTIONS.acquire().await else { return refuse(StatusCode::SERVICE_UNAVAILABLE, "the server is stopping") };
    // For a project, a part or a workload, the names of their sources alone.
    let chosen = or_answer!(chosen_sources(&api, &q, asking.as_ref(), m.workload.as_ref(), (from, to), k).await);
    match api.store.app_metric_names(&api.tenant, from, to, k, chosen.sources.as_deref()).await {
        Ok(Err(why)) => refuse(StatusCode::BAD_REQUEST, &why),
        Ok(Ok(mut names)) => {
            // Cut at the limit, and said apart from the names.
            let truncated = names.len() > crate::store::MAX_NAMES;
            names.truncate(crate::store::MAX_NAMES);
            let out = with_project(json!({ "k": k, "from": from, "to": to, "metrics": names, "truncated": truncated, "ties": chosen.ties }), &asking);
            Json(crate::unclaimed::with_moment(out, chosen.moment.as_ref())).into_response()
        }
        Err(e) => not_now(e),
    }
}

/// A metric's label values, and the streams of each: what a variable's list is made from.
async fn app_label_values<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let q = pairs(&raw);
    let v = or_asked!(crate::questions::label_values(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &v.scope).await);
    let (from, to) = (v.from, v.to);
    let k = or_answer!(k_for(&api, v.k).await);
    let Ok(_turn) = crate::app_logs::QUESTIONS.acquire().await else { return refuse(StatusCode::SERVICE_UNAVAILABLE, "the server is stopping") };
    let chosen = or_answer!(chosen_sources(&api, &q, asking.as_ref(), None, (from, to), k).await);
    let read = crate::store::LabelValuesRead { names: name_forms(&v.metric), label: v.label.clone(), sources: chosen.sources, from_ns: from, to_ns: to, k, limit: v.limit };
    let values = or_refused!(api.store.app_label_values(&api.tenant, &read).await);
    let out = with_project(json!({ "k": k, "from": from, "to": to, "metric": v.metric, "label": v.label, "values": values.values, "truncated": values.truncated }), &asking);
    Json(crate::unclaimed::with_moment(out, chosen.moment.as_ref())).into_response()
}

/// A following page's clock: telemetry may take this long to arrive.
const SETTLE_NS: u64 = 10_000_000_000;
/// The hosts' clock is followed while their newest scan is at most this old.
const FRESH_SCAN_NS: u64 = 60_000_000_000;

/// The V and K a following page asks by. While the project's hosts (every host, without a
/// project) scanned within the last minute, V is `at=newest` over them; otherwise it is the
/// server's clock less the time telemetry takes to arrive, and the answer says when the hosts
/// last scanned.
pub(crate) async fn now<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    let scope = or_asked!(crate::questions::now(&Params::of(raw.as_deref())));
    let asking = or_answer!(asking(&api, &scope).await);
    let k = or_answer!(k_for(&api, None).await);
    let mut scans = match api.store.latest_scans(&api.tenant, k).await {
        Ok(scans) => scans,
        Err(e) => return not_now(e),
    };
    if let Some(a) = &asking {
        let hosts = crate::projects::Membership::new(&a.project, &[]).hosts();
        scans.retain(|p, _| hosts.contains(p));
    }
    let clock = crate::otlp_http::now_ns();
    let newest = scans.values().max().copied();
    let hosts = match newest {
        Some(n) if clock.saturating_sub(n) <= FRESH_SCAN_NS => or_answer!(newest_of(&api, &scans, k, &Rules::default()).await),
        _ => None,
    };
    let (basis, v) = match hosts {
        Some(v) => ("hosts", v),
        None => ("telemetry", clock.saturating_sub(SETTLE_NS)),
    };
    Json(with_project(json!({ "k": k, "v": v, "basis": basis, "settle_ns": SETTLE_NS, "hosts_last_scan_ns": newest }), &asking)).into_response()
}


// ---- The published schemas, and the checks a document is kept by: `schema`. ----

/// `version` of a schema route, when asked.
fn schema_version(raw: &Option<String>) -> Option<String> {
    one(&pairs(raw), "version").map(str::to_string)
}

fn or_no_version<T: serde::Serialize>(found: Result<T, String>) -> Response {
    match found {
        Ok(v) => Json(v).into_response(),
        Err(why) => refuse(StatusCode::NOT_FOUND, &why),
    }
}

async fn schema_versions<S: Store>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    if let Err(r) = of_no_project(&raw) {
        return r;
    }
    Json(api.schemas.versions()).into_response()
}

async fn schema_dashboard<S: Store>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    if let Err(r) = of_no_project(&raw) {
        return r;
    }
    or_no_version(api.schemas.document("dashboard", schema_version(&raw).as_deref()))
}

async fn schema_project<S: Store>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    if let Err(r) = of_no_project(&raw) {
        return r;
    }
    or_no_version(api.schemas.document("project", schema_version(&raw).as_deref()))
}

async fn schema_panels<S: Store>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    if let Err(r) = of_no_project(&raw) {
        return r;
    }
    or_no_version(api.schemas.panels(schema_version(&raw).as_deref()))
}

async fn schema_queries<S: Store>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    check!(api, headers);
    if let Err(r) = of_no_project(&raw) {
        return r;
    }
    or_no_version(api.schemas.queries(schema_version(&raw).as_deref()))
}

/// A document's problems, each at its pointer: what a check, and a change, answers when it is
/// not taken.
pub(crate) fn not_taken(what: &str, problems: Vec<crate::schema::Problem>) -> Response {
    let why = format!("the {what} is not taken: {} problem{}, each said at its JSON pointer", problems.len(), if problems.len() == 1 { "" } else { "s" });
    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "error": why, "problems": problems }))).into_response()
}

/// A body as text: a document that is not UTF-8 is not JSON.
pub(crate) fn text_of(body: &axum::body::Bytes) -> Result<&str, Response> {
    std::str::from_utf8(body).map_err(|_| not_taken("document", vec![crate::schema::Problem { at: "/".into(), why: "not JSON: the text is not UTF-8".into() }]))
}

async fn check_dashboard<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery, body: axum::body::Bytes) -> Response {
    check!(api, headers);
    // With a project, the `PUT`'s own check, against the project's current version; or against
    // the version named, which is the one a page shows the dashboard with.
    let q = pairs(&raw);
    let version = match crate::api_projects::number_of(&q, "project_version") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let project = match (one(&q, "project"), version) {
        (Some(name), version) => match crate::api_projects::project_at(&api, name, version).await {
            Ok(found) => Some(found),
            Err(r) => return *r,
        },
        (None, Some(_)) => return refuse(StatusCode::BAD_REQUEST, "project_version is of a project: give project too"),
        (None, None) => None,
    };
    let text = match text_of(&body) {
        Ok(t) => t,
        Err(r) => return r,
    };
    match api.schemas.check_dashboard(text, project.as_ref().map(|(_, p)| p)) {
        Ok(doc) => {
            let mut answer = json!({ "ok": true, "schema": doc["schema"] });
            if let Some((version, _)) = &project {
                answer["project_version"] = json!(version);
            }
            Json(answer).into_response()
        }
        Err(problems) => not_taken("dashboard", problems),
    }
}

async fn check_project<S: Store>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    check!(api, headers);
    let text = match text_of(&body) {
        Ok(t) => t,
        Err(r) => return r,
    };
    match api.schemas.check_project(text) {
        Ok(project) => Json(json!({ "ok": true, "name": project.name, "parts": project.parts.len() })).into_response(),
        Err(problems) => not_taken("project", problems),
    }
}
