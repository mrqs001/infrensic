//! What no project claims: Explore's scope "Everything else".
//!
//! The API's hooks call these when a question says `unclaimed=yes` (questions.rs's
//! `Scope::unclaimed`), and nothing else does:
//! - `/v1/graph?unclaimed=yes` is answered whole by `workloads`, from its reader's `MapAsk`;
//! - `/v1/app/sources?unclaimed=yes` is answered whole by `sources_answer`, from its reader's
//!   `Sources` and the query's pairs (`after` and `limit` are read from the pairs);
//! - `/v1/app/logs`, `/logs/stats`, `/logs/values`, `/traces`, `/v1/app/series` and
//!   `/v1/app/metrics` choose the sources they read with `sources`, once per question at its K, as
//!   `workload=` chooses its sources: `chosen_sources` calls it, and the route reads only the
//!   sources it gives, and names the moment they were chosen at (`with_moment`);
//! - a workload the map lists is asked again with the associations of that map (`listed`):
//!   `/v1/workload`, `/v1/metrics` and `/v1/service` under `unclaimed=yes`, and `workload=`
//!   among the sources, are each made with every project's clusters at one moment.
//!
//! **What no project claims, at one K:**
//! - the projects are every live project at its current version, at most `MAX_PROJECTS`, and each
//!   answer lists them as `projects: [{ name, version }]`;
//! - a source is claimed when any project places it in the project, with a part or without one,
//!   by that project's own placement (`api::chosen_sources`, the one a project's questions use),
//!   never by a second reading of its rules. What no project claims is every source of the
//!   window, read as `all=yes` reads them and within the same bounds, less those;
//! - a workload is claimed when its project's own map holds it as a part. The map is made with
//!   every project's clusters (`listed`), so a pod is keyed there by a cluster that its project
//!   may name by its host: each workload is compared with each part by `Project::parts_of`, which
//!   keys it again as the project's own map does.
//!
//! **One moment of the registry.** The projects' versions and the senders are read, the answer is
//! made, and both are read again: only when they are the same is it given. Versions only grow and
//! a sender's scope and project never change, so what the answer was made from stood together
//! between the two reads, and no project's sources leak into what no project claims because one
//! project was read before another moved. Else it is made again, at most `MADE_AGAIN` times, and
//! then refused in words.
//!
//! **Kept for the questions of one refresh,** as placements are: by the window, K, the versions
//! and the senders, for `KEPT_FOR`, at most `KEPT` of them within `KEPT_BYTES`. A question that
//! finds a cached answer reads only the registry's two lists. Each store has its own cache.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use infr_model::v2::Id128;
use infr_resolve::tie::Tie;
use infr_resolve::{Association, Party, WorkloadKey};
use serde_json::{Value, json};

use crate::api::{Api, Chosen, Early, early, not_now_early, refuse};
use crate::projects::{Cluster, MAX_ROWS_EXAMINED, MAX_SOURCES, Outside, Part, Project};
use crate::questions::{MapAsk, Scope, Sources};
use crate::store::{DocKind, Registry, SourceKey, SourceSeen, SourcesRead, Store};

/// At most this many projects are read for what none of them claims: past it, refused.
pub(crate) const MAX_PROJECTS: usize = 100;
/// A page of sources no project claims: this many unless asked, and at most `MOST_A_PAGE`.
pub(crate) const A_PAGE: usize = 100;
pub(crate) const MOST_A_PAGE: usize = 500;
/// How many times what no project claims is made again because the projects or the senders moved
/// while it was made, before the question is refused.
pub(crate) const MADE_AGAIN: usize = 3;
/// How long what no project claims is kept: not all it is made from is kept by K (retention).
const KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(60);
/// At most this many kept, within these bytes; one larger than `KEPT_ONE_BYTES` is used and not kept.
const KEPT: usize = 8;
const KEPT_BYTES: usize = 32 * 1024 * 1024;
const KEPT_ONE_BYTES: usize = 16 * 1024 * 1024;
/// How many projects' placements are made at once: each is bounded, and so is their sum.
const AT_ONCE: usize = 8;

pub(crate) fn too_many_projects() -> String {
    format!("there are more than {MAX_PROJECTS} projects, and what no project claims is answered over at most {MAX_PROJECTS}: ask a project's own questions")
}

pub(crate) fn moved_words() -> String {
    format!("the projects or their tokens changed while what no project claims was found, {MADE_AGAIN} times: ask again")
}

/// What a page after the first is refused with, when a project changed since the first page.
pub(crate) const PROJECT_CHANGED: &str = "a project changed since the first page: ask again from the start";
/// The same, when a token was made or kept since then.
pub(crate) const TOKEN_CHANGED: &str = "a token changed since the first page: ask again from the start";
/// What a list of the sources no project claims refuses a cluster with.
pub(crate) const NO_CLUSTER: &str = "the sources no project claims are tied with the projects' clusters: ask them without cluster and producers";

// ---- The registry at one moment. ----

/// What no project claims is made from: every live project at its version, and a digest of every
/// sender's ID, scope and project. The map and telemetry name the same moment.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Moment {
    projects: Vec<(String, u64)>,
    senders: u128,
}

impl Moment {
    fn versions(&self) -> u128 {
        let mut d = xxhash_rust::xxh3::Xxh3::new();
        for (name, version) in &self.projects {
            d.update(&(name.len() as u64).to_le_bytes());
            d.update(name.as_bytes());
            d.update(&version.to_le_bytes());
        }
        d.digest128()
    }

    /// Each project's version, as an answer lists them: `projects: [{ name, version }]`.
    pub(crate) fn said(&self) -> Value {
        json!(self.projects.iter().map(|(name, version)| json!({ "name": name, "version": version })).collect::<Vec<_>>())
    }

    /// The digests a cursor carries: of the versions, and of the senders.
    pub(crate) fn digests(&self) -> (String, String) {
        (format!("{:032x}", self.versions()), format!("{:032x}", self.senders))
    }

    /// Why a later page whose first page was made at these digests is refused now, if it is.
    pub(crate) fn changed_since(&self, first: &(String, String)) -> Option<&'static str> {
        let now = self.digests();
        if now.0 != first.0 {
            Some(PROJECT_CHANGED)
        } else if now.1 != first.1 {
            Some(TOKEN_CHANGED)
        } else {
            None
        }
    }
}

/// An answer made from what no project claims, with the moment it was made at.
pub(crate) fn with_moment(mut out: Value, moment: Option<&Moment>) -> Value {
    if let Some(m) = moment {
        out["projects"] = m.said();
        let (versions, senders) = m.digests();
        out["moment"] = json!(format!("{versions}.{senders}"));
    }
    out
}

pub(crate) async fn moment<S: Store + Registry>(api: &Api<S>) -> Result<Moment, Early> {
    let listed = api.store.doc_list(&api.tenant, DocKind::Project, None, None, MAX_PROJECTS + 1).await.map_err(not_now_early)?;
    if listed.len() > MAX_PROJECTS {
        return Err(early(refuse(StatusCode::BAD_REQUEST, &too_many_projects())));
    }
    let projects = listed.into_iter().map(|(key, meta, _)| (key.project, meta.version)).collect();
    let mut rows: Vec<(Id128, String, Option<String>)> = api.store.ingest_senders(&api.tenant).await.map_err(not_now_early)?.into_iter().map(|r| (r.sender.id, r.sender.scope, r.sender.project)).collect();
    rows.sort();
    let mut d = xxhash_rust::xxh3::Xxh3::new();
    for (id, scope, project) in &rows {
        d.update(&id.0.to_le_bytes());
        for text in [scope.as_str(), project.as_deref().unwrap_or("\u{0}")] {
            d.update(&(text.len() as u64).to_le_bytes());
            d.update(text.as_bytes());
        }
    }
    Ok(Moment { projects, senders: d.digest128() })
}

/// Why something was not made: a question ended early, or the registry moved while it was made.
enum NotMade {
    Early(Early),
    Moved,
}

impl From<Early> for NotMade {
    fn from(e: Early) -> NotMade {
        NotMade::Early(e)
    }
}

/// A refusal about one project's part in what no project claims, said as that: its own words, with
/// which project and version. Not now stays as it is.
async fn of_project(name: &str, version: u64, e: Early) -> Early {
    let status = e.status();
    if status == StatusCode::SERVICE_UNAVAILABLE {
        return e;
    }
    let bytes = axum::body::to_bytes(e.into_body(), 64 * 1024).await.unwrap_or_default();
    let words = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_default();
    early(refuse(status, &format!("what no project claims is not known while project {name}'s, at version {version}, is not: {words}")))
}

/// Every project of a moment, each as its version says it.
pub(crate) type Read = Vec<(String, u64, Project)>;

/// The projects of a moment, each read at its version.
async fn read_at<S: Store + Registry>(api: &Api<S>, moment: &Moment) -> Result<Read, Early> {
    futures_util::future::try_join_all(moment.projects.iter().map(|(name, version)| async move {
        match crate::api_projects::project_at(api, name, Some(*version)).await {
            Ok((_, p)) => Ok((name.clone(), *version, p)),
            Err(e) => Err(of_project(name, *version, e).await),
        }
    }))
    .await
}

/// The associations a workload that what no project claims lists is keyed by, and is asked again
/// with: every project's clusters at one moment, and the one a question asks, which must agree.
fn merged(read: &Read, asked: Option<&Association>) -> Result<Vec<Association>, String> {
    let mut clusters: Vec<(String, Cluster)> = read.iter().flat_map(|(name, _, p)| p.clusters.iter().map(move |c| (name.clone(), c.clone()))).collect();
    if let Some(a) = asked {
        clusters.push(("the question".into(), Cluster { name: a.cluster.clone(), producers: a.producers.clone() }));
    }
    one_map(&clusters)
}

/// What a workload listed by what no project claims is asked again with: the moment, its projects,
/// and the map's associations.
pub(crate) struct Listed {
    pub(crate) moment: Moment,
    read: Read,
    pub(crate) associations: Vec<Association>,
}

impl Listed {
    /// The project, its version and its part that claim this workload of the map, if one does.
    pub(crate) fn claimant(&self, key: &WorkloadKey, hosts: &BTreeSet<Id128>) -> Option<(&str, u64, &Part)> {
        self.read.iter().find_map(|(name, version, p)| p.parts_of(key, hosts).into_iter().next().map(|(part, _)| (name.as_str(), *version, part)))
    }

    /// The words a workload a project claims is refused in, asked of what no project claims.
    pub(crate) fn claimed_words(&self, key: &WorkloadKey, hosts: &BTreeSet<Id128>) -> Option<String> {
        self.claimant(key, hosts).map(|(name, version, part)| format!("{} is part {} of project {name} at version {version}, so not what no project claims: open it in that project", key.name, part.id))
    }
}

/// The associations a workload listed under `unclaimed=yes` is asked again with, made from one
/// moment of the registry: `/v1/graph?unclaimed=yes` keys its workloads by them, and
/// `/v1/workload` and `/v1/service` ask with them. Two projects that disagree on a cluster are
/// refused in words (409).
pub(crate) async fn listed<S: Store + Registry>(api: &Api<S>, asked: Option<&Association>) -> Result<Listed, Early> {
    let (moment, read) = claims(api).await?;
    match merged(&read, asked) {
        Ok(associations) => Ok(Listed { moment, read, associations }),
        Err(why) => Err(early(refuse(StatusCode::CONFLICT, &why))),
    }
}

// ---- Sources no project claims, kept for the questions of one refresh. ----

/// Every source of a window at K that no project claims, by source ID and then sender, with the
/// moment it was made at.
pub(crate) struct Complement {
    moment: Moment,
    /// The moment's projects, each at its version: a workload is tied with their clusters.
    read: Read,
    sources: Vec<SourceSeen>,
    examined_rows: u64,
    bytes: usize,
}

impl Complement {
    fn keys(&self) -> Vec<SourceKey> {
        self.sources.iter().map(SourceSeen::key).collect()
    }
}

type Cell = Arc<tokio::sync::OnceCell<Arc<Complement>>>;

/// What is kept, by the store it was made of: a `Weak` keeps the store's allocation, so no other
/// store is ever at its address while it is kept.
type StoreRef = Weak<dyn std::any::Any + Send + Sync>;
static KEPT_COMPLEMENTS: Mutex<Vec<(StoreRef, String, tokio::time::Instant, Cell)>> = Mutex::new(Vec::new());

fn store_ref<S: Store>(api: &Api<S>) -> StoreRef {
    let weak: Weak<S> = Arc::downgrade(&api.store);
    weak
}

fn kept_cell<S: Store>(api: &Api<S>, key: &str) -> Cell {
    let me = store_ref(api);
    let mut kept = KEPT_COMPLEMENTS.lock().unwrap();
    kept.retain(|(store, _, made, _)| store.strong_count() > 0 && made.elapsed() < KEPT_FOR);
    if let Some((_, _, _, cell)) = kept.iter().find(|(store, k, ..)| Weak::ptr_eq(store, &me) && k == key) {
        return cell.clone();
    }
    let cell = Cell::default();
    kept.push((me.clone(), key.to_string(), tokio::time::Instant::now(), cell.clone()));
    // At most `KEPT` of one store's, the oldest going first: another store's never push it out.
    let mut excess = kept.iter().filter(|(store, ..)| Weak::ptr_eq(store, &me)).count().saturating_sub(KEPT);
    kept.retain(|(store, ..)| {
        let drop = excess > 0 && Weak::ptr_eq(store, &me);
        excess -= usize::from(drop);
        !drop
    });
    cell
}

/// Keeps what is kept within its bytes: one past `KEPT_ONE_BYTES` is not kept, and the oldest go
/// first past `KEPT_BYTES`.
fn bound_kept(made: &Arc<Complement>) {
    let mut kept = KEPT_COMPLEMENTS.lock().unwrap();
    if made.bytes > KEPT_ONE_BYTES {
        kept.retain(|(.., c)| c.get().is_none_or(|got| !Arc::ptr_eq(got, made)));
    }
    while kept.iter().filter_map(|(.., c)| c.get()).map(|c| c.bytes).sum::<usize>() > KEPT_BYTES {
        kept.remove(0);
    }
}

fn bytes_of(sources: &[SourceSeen]) -> usize {
    let source = |s: &SourceSeen| 160 + s.sender.len() + s.service.len() + s.log_path.as_ref().map_or(0, String::len) + s.resource.iter().map(|(k, v)| 48 + k.len() + v.len()).sum::<usize>();
    std::mem::size_of::<Complement>() + sources.iter().map(source).sum::<usize>()
}

/// The words a bound of the read of every source is refused with, said of what no project claims.
fn bound_words(why: String) -> String {
    if why == crate::store::too_many_sources(MAX_SOURCES) {
        format!("there are more than {MAX_SOURCES} sources in this window, and what no project claims is found among at most {MAX_SOURCES}: ask a shorter window")
    } else if why == crate::store::too_many_rows(MAX_ROWS_EXAMINED) {
        format!("finding every source of this window would read more than {MAX_ROWS_EXAMINED} rows, and what no project claims is found among them: ask a shorter window")
    } else {
        why
    }
}

/// What `sources` gives: a future of a known type, which is `Send`. `api::chosen_sources` calls
/// `sources` under `unclaimed=yes`, and `sources` calls it back, so neither future's type can be
/// told from the other's alone.
pub(crate) type Choosing<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Chosen, Early>> + Send + 'a>>;

/// The sources one project places in it, by its own placement at this version.
async fn claimed_by<S: Store + Registry>(api: &Api<S>, name: &str, version: u64, window: (u64, u64), k: u64) -> Result<Vec<SourceKey>, Early> {
    let scope = Scope { project: Some(name.to_string()), version: Some(version), part: None, unclaimed: false };
    let made = async {
        let asking = crate::api::asking(api, &scope).await?;
        crate::api::chosen_sources(api, &[], asking.as_ref(), None, window, k).await
    };
    match made.await {
        Ok(chosen) => Ok(chosen.sources.unwrap_or_default()),
        Err(e) => Err(of_project(name, version, e).await),
    }
}

/// Every source of the window no project of this moment claims.
async fn make<S: Store + Registry>(api: &Api<S>, moment: &Moment, window: (u64, u64), k: u64) -> Result<Complement, Early> {
    let every = SourcesRead { from_ns: window.0, to_ns: window.1, k, senders: Vec::new(), resources: vec![BTreeMap::new()], max_sources: MAX_SOURCES, max_rows: MAX_ROWS_EXAMINED };
    // At most `AT_ONCE` placements at a time, each its turn.
    let turns = tokio::sync::Semaphore::new(AT_ONCE);
    let claims = futures_util::future::try_join_all(moment.projects.iter().map(|(name, version)| {
        let turns = &turns;
        async move {
            let _turn = turns.acquire().await.map_err(|_| early(refuse(StatusCode::SERVICE_UNAVAILABLE, "the server is stopping")))?;
            claimed_by(api, name, *version, window, k).await
        }
    }));
    let (every, claims, read) = tokio::join!(api.store.app_sources_for(&api.tenant, &every), claims, read_at(api, moment));
    let every = match every.map_err(not_now_early)? {
        Ok(found) => found,
        Err(why) => return Err(early(refuse(StatusCode::BAD_REQUEST, &bound_words(why)))),
    };
    let claimed: BTreeSet<SourceKey> = claims?.into_iter().flatten().collect();
    let read = read?;
    let mut sources: Vec<SourceSeen> = every.sources.into_iter().filter(|s| !claimed.contains(&s.key())).collect();
    sources.sort_by_key(|s| (s.source_id, s.sender_id));
    let bytes = bytes_of(&sources) + read.iter().map(|(name, _, p)| name.len() + p.bytes()).sum::<usize>();
    Ok(Complement { moment: moment.clone(), read, sources, examined_rows: every.examined_rows, bytes })
}

/// What no project claims in a window at K: kept, or made from one moment of the registry.
pub(crate) async fn complement<S: Store + Registry>(api: &Api<S>, window: (u64, u64), k: u64) -> Result<Arc<Complement>, Early> {
    let mut moved = 0;
    loop {
        let now = moment(api).await?;
        let key = format!("{} {} {} {k} {:032x} {:032x}", api.tenant, window.0, window.1, now.versions(), now.senders);
        let cell = kept_cell(api, &key);
        let made = cell
            .get_or_try_init(|| async {
                let made = make(api, &now, window, k).await?;
                // Read again: only what stood together from the first read to this one is given.
                if moment(api).await? != now {
                    return Err(NotMade::Moved);
                }
                Ok::<_, NotMade>(Arc::new(made))
            })
            .await;
        match made {
            Ok(got) => {
                let got = got.clone();
                bound_kept(&got);
                return Ok(got);
            }
            Err(NotMade::Early(e)) => return Err(e),
            Err(NotMade::Moved) => {
                moved += 1;
                if moved >= MADE_AGAIN {
                    return Err(early(refuse(StatusCode::SERVICE_UNAVAILABLE, &moved_words())));
                }
            }
        }
    }
}

/// Tie the bounded set before paging or picking a workload: page length cannot change the
/// moments at which sources are tied. The sender scopes and project rosters must still stand.
async fn tied_complement<S: Store + Registry>(api: &Api<S>, asked: Option<&Association>, window: (u64, u64), k: u64) -> Result<(Arc<Complement>, Vec<Tie>, bool), Early> {
    for _ in 0..MADE_AGAIN {
        let made = complement(api, window, k).await?;
        let associations = merged(&made.read, asked).map_err(|why| early(refuse(StatusCode::CONFLICT, &why)))?;
        let (ties, at_ends) = crate::api::ties_for_sources(api, &made.sources, window, k, &associations).await?;
        if moment(api).await? == made.moment {
            return Ok((made, ties, at_ends));
        }
    }
    Err(early(refuse(StatusCode::SERVICE_UNAVAILABLE, &moved_words())))
}

/// The sources a question reads at its K and registry moment. A workload uses the same ties
/// as the sources table, with any cluster explicitly asked in the question.
pub(crate) fn sources<'a, S: Store + Registry>(api: &'a Api<S>, q: &'a [(String, String)], workload: Option<&'a WorkloadKey>, evidence: (u64, u64), k: u64) -> Choosing<'a> {
    Box::pin(async move {
        let (made, keys, ties) = if let Some(workload) = workload {
            let (made, ties, _) = tied_complement(api, crate::api::asked_cluster(q)?.as_ref(), evidence, k).await?;
            let (keys, ties) = crate::api::for_workload(made.sources.iter().zip(&ties), workload);
            (made, keys, ties)
        } else {
            let made = complement(api, evidence, k).await?;
            let keys = made.keys();
            (made, keys, Vec::new())
        };
        Ok(Chosen { sources: Some(keys), ties, placement: None, moment: Some(made.moment.clone()) })
    })
}

// ---- `/v1/app/sources?unclaimed=yes`, paged. ----

/// What a page's cursor carries: the question it is of, the K, the projects' versions and the
/// senders the first page was made at, and the last source given.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Cursor {
    q: String,
    k: u64,
    v: String,
    t: String,
    source_id: String,
    sender_id: String,
}

/// The question a cursor is of: every pair but the cursor and the page's length, in one order.
fn question_of(q: &[(String, String)]) -> String {
    let mut kept: Vec<&(String, String)> = q.iter().filter(|(k, _)| k != "after" && k != "limit").collect();
    kept.sort();
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(form_urlencoded::Serializer::new(String::new()).extend_pairs(kept).finish().as_bytes()))
}

const NOT_A_CURSOR: &str = "after is the cursor a page of sources no project claims gave as next: this is not one";

fn cursor_read(text: &str, question: &str) -> Result<(Cursor, (u64, Id128)), String> {
    let bytes: Option<Vec<u8>> = text.len().is_multiple_of(2).then(|| (0..text.len()).step_by(2).map(|i| text.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect()).flatten();
    let c: Cursor = bytes.and_then(|b| serde_json::from_slice(&b).ok()).ok_or(NOT_A_CURSOR)?;
    if c.q != question {
        return Err("the cursor after is of another question: ask the same question with it, or ask again from the first page".into());
    }
    let after = (c.source_id.parse::<u64>().ok(), u128::from_str_radix(&c.sender_id, 16).ok().map(Id128));
    match after {
        (Some(source), Some(sender)) => Ok((c, (source, sender))),
        _ => Err(NOT_A_CURSOR.into()),
    }
}

fn cursor_text(question: &str, k: u64, moment: &Moment, last: &SourceSeen) -> String {
    let c = Cursor { q: question.into(), k, v: format!("{:032x}", moment.versions()), t: format!("{:032x}", moment.senders), source_id: last.source_id.to_string(), sender_id: format!("{:032x}", last.sender_id.0) };
    crate::otlp::hex(serde_json::to_string(&c).unwrap_or_default().as_bytes())
}

/// `/v1/app/sources?unclaimed=yes`: the sources no project claims, paged by source ID, with
/// `projects`. A later page is read at its first page's K, and refused once a project or a token
/// has changed since.
pub(crate) async fn sources_answer<S: Store + Registry>(api: &Api<S>, q: &[(String, String)], asked: &Sources) -> Response {
    // This list explains its sources on the map of the projects' combined clusters.
    if crate::api::one(q, "cluster").is_some() || crate::api::one(q, "producers").is_some() {
        return refuse(StatusCode::BAD_REQUEST, NO_CLUSTER);
    }
    let limit = match crate::api_projects::limit_of(q, (A_PAGE, MOST_A_PAGE)) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let question = question_of(q);
    let (k, after, first) = match crate::api::one(q, "after") {
        None => match crate::api::k_for(api, asked.k).await {
            Ok(k) => (k, None, None),
            Err(r) => return *r,
        },
        Some(text) => match cursor_read(text, &question) {
            Ok((c, after)) => (c.k, Some(after), Some((c.v, c.t))),
            Err(why) => return refuse(StatusCode::BAD_REQUEST, &why),
        },
    };
    // A later page of a moment that no longer stands is refused before anything is made, and
    // after, should what was made be of another moment.
    let changed = |m: &Moment| match &first {
        Some((versions, _)) if *versions != format!("{:032x}", m.versions()) => Some(PROJECT_CHANGED),
        Some((_, senders)) if *senders != format!("{:032x}", m.senders) => Some(TOKEN_CHANGED),
        _ => None,
    };
    if first.is_some() {
        match moment(api).await {
            Ok(m) => {
                if let Some(why) = changed(&m) {
                    return refuse(StatusCode::BAD_REQUEST, why);
                }
            }
            Err(r) => return *r,
        }
    }
    let (made, ties, at_ends) = match tied_complement(api, None, (asked.from, asked.to), k).await {
        Ok(made) => made,
        Err(r) => return *r,
    };
    if let Some(why) = changed(&made.moment) {
        return refuse(StatusCode::BAD_REQUEST, why);
    }
    let from = after.map_or(0, |a| made.sources.partition_point(|s| (s.source_id, s.sender_id) <= a));
    let page = &made.sources[from..(from + limit).min(made.sources.len())];
    let next = page.last().filter(|_| from + page.len() < made.sources.len()).map(|last| cursor_text(&question, k, &made.moment, last));
    Json(with_moment(json!({
        "k": k, "from": asked.from, "to": asked.to, "examined_rows": made.examined_rows,
        "total": made.sources.len(),
        "tied_at_window_ends": at_ends,
        "sources": page.iter().zip(&ties[from..]).map(|(s, tie)| json!({ "source": s, "tie": tie })).collect::<Vec<_>>(),
        "next": next,
    }), Some(&made.moment)))
    .into_response()
}

// ---- `/v1/graph?unclaimed=yes`. ----

/// Every project's clusters as one map's associations, or why they cannot be one: two projects
/// that give one name to two rosters, or one host to two names, would leave one project's parts
/// off the map, and so in what no project claims.
fn one_map(clusters: &[(String, crate::projects::Cluster)]) -> Result<Vec<Association>, String> {
    let mut by_name: BTreeMap<&str, (&str, BTreeSet<Id128>)> = BTreeMap::new();
    let mut by_host: BTreeMap<Id128, (&str, &str)> = BTreeMap::new();
    for (project, c) in clusters {
        let hosts: BTreeSet<Id128> = c.producers.iter().copied().collect();
        match by_name.get(c.name.as_str()) {
            Some((other, theirs)) if *theirs != hosts => return Err(format!("{other} and {project} each name a cluster {} with other hosts: what no project claims is drawn on one map, so it cannot be drawn until they agree", c.name)),
            Some(_) => {}
            None => _ = by_name.insert(&c.name, (project, hosts.clone())),
        }
        for h in hosts {
            match by_host.get(&h) {
                Some((other, name)) if *name != c.name => return Err(format!("{other} puts host {h} in its cluster {name} and {project} in its cluster {}: what no project claims is drawn on one map, so it cannot be drawn until they agree", c.name)),
                Some(_) => {}
                None => _ = by_host.insert(h, (project, &c.name)),
            }
        }
    }
    Ok(by_name.into_iter().map(|(name, (_, hosts))| Association { k: 0, cluster: name.to_string(), producers: hosts.into_iter().collect() }).collect())
}

/// The workloads a party names: itself, or each holder or candidate.
fn named_in(party: &Party) -> &[WorkloadKey] {
    match party {
        Party::Workload(k) => std::slice::from_ref(k),
        Party::Candidates(keys) | Party::Holders(keys) => keys,
        _ => &[],
    }
}

/// The map's share no project claims: the workloads that are no project's part, every edge with
/// an end among them, the hosts they run on, and the workloads at those edges' other ends.
fn unclaimed_of(graph: &infr_resolve::Graph, listed: &Listed) -> (infr_resolve::Graph, Vec<Outside>) {
    let workloads: Vec<infr_resolve::Workload> = graph.workloads.iter().filter(|w| listed.claimant(&w.key, &crate::projects::member_hosts(Some(w))).is_none()).cloned().collect();
    let keys: BTreeSet<&WorkloadKey> = workloads.iter().map(|w| &w.key).collect();
    let edges: Vec<infr_resolve::Edge> = graph.edges.iter().filter(|e| named_in(&e.client).iter().chain(named_in(&e.server)).any(|k| keys.contains(k))).cloned().collect();
    let others: BTreeSet<&WorkloadKey> = edges.iter().flat_map(|e| named_in(&e.client).iter().chain(named_in(&e.server))).filter(|k| !keys.contains(k)).collect();
    let outside = others.into_iter().map(|k| Outside::on_map(k, graph)).collect();
    let hosts: BTreeSet<Id128> = workloads.iter().flat_map(|w| w.members.iter().map(|m| m.producer)).collect();
    (crate::projects::scoped_graph(graph, workloads, edges, &hosts), outside)
}

/// Every project, at the versions of one moment, read again after.
async fn claims<S: Store + Registry>(api: &Api<S>) -> Result<(Moment, Read), Early> {
    let mut moved = 0;
    loop {
        let now = moment(api).await?;
        let read = read_at(api, &now).await?;
        if moment(api).await? == now {
            return Ok((now, read));
        }
        moved += 1;
        if moved >= MADE_AGAIN {
            return Err(early(refuse(StatusCode::SERVICE_UNAVAILABLE, &moved_words())));
        }
    }
}

/// `/v1/graph?unclaimed=yes`: the map's workloads at V that are no project's workload part, with
/// the edges that touch them, their other ends as `outside`, and `projects`: each project's
/// version the answer was made at. The map is made with every project's clusters, and the one
/// asked, which must agree: `listed`.
pub(crate) async fn workloads<S: Store + Registry>(api: &Api<S>, asked: &MapAsk) -> Response {
    let began = std::time::Instant::now();
    let cluster = asked.cluster.clone().map(|(cluster, producers)| Association { k: 0, cluster, producers });
    let listed = match listed(api, cluster.as_ref()).await {
        Ok(l) => l,
        Err(r) => return *r,
    };
    let k = match crate::api::k_for(api, asked.k).await {
        Ok(k) => k,
        Err(r) => return *r,
    };
    let rules = crate::api::rules_of(asked.lookback_s);
    // The map as every map question reads it: one read, in `api.rs`.
    let a = match crate::api::answer(api, crate::api::when_of(asked.at), k, &rules, listed.associations.clone()).await {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let (graph, outside) = unclaimed_of(&a.graph, &listed);
    Json(with_moment(json!({
        "at": a.at, "k": k, "k_asked": asked.k, "records": a.made_from(), "read_ms": a.read_ms, "took_ms": began.elapsed().as_millis() as u64,
        "graph": graph, "outside": outside,
    }), Some(&listed.moment)))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cluster(name: &str, hosts: &[u128]) -> crate::projects::Cluster {
        crate::projects::Cluster { name: name.into(), producers: hosts.iter().map(|h| Id128(*h)).collect() }
    }

    #[test]
    fn projects_that_agree_on_their_clusters_make_one_map() {
        let one = one_map(&[("orchard".into(), cluster("lab", &[1, 2])), ("lab-stack".into(), cluster("lab", &[2, 1])), ("p".into(), cluster("edge", &[3]))]).unwrap();
        assert_eq!(one.iter().map(|a| (a.cluster.as_str(), a.producers.len())).collect::<Vec<_>>(), [("edge", 1), ("lab", 2)]);
    }

    #[test]
    fn projects_that_disagree_on_a_cluster_are_refused_in_words() {
        let why = one_map(&[("a".into(), cluster("lab", &[1])), ("b".into(), cluster("lab", &[2]))]).unwrap_err();
        assert_eq!(why, "a and b each name a cluster lab with other hosts: what no project claims is drawn on one map, so it cannot be drawn until they agree");
        let why = one_map(&[("a".into(), cluster("lab", &[1])), ("b".into(), cluster("k3s", &[1]))]).unwrap_err();
        assert!(why.starts_with("a puts host 00000000000000000000000000000001 in its cluster lab and b in its cluster k3s"), "{why}");
    }

    #[test]
    fn a_cursor_is_read_back_only_for_its_question() {
        let moment = Moment { projects: vec![("p".into(), 2)], senders: 7 };
        let last = SourceSeen { source_id: 42, sender_id: Id128(0x9003), sender: "loose".into(), service: "web".into(), resource: BTreeMap::new(), log_path: None, signals: vec![], rows: 1, first_ns: 0, last_ns: 0 };
        let q = question_of(&[("from".into(), "1".into()), ("to".into(), "2".into()), ("unclaimed".into(), "yes".into())]);
        let text = cursor_text(&q, 9, &moment, &last);
        let (c, after) = cursor_read(&text, &q).unwrap();
        assert_eq!((c.k, after), (9, (42, Id128(0x9003))));
        let other = question_of(&[("from".into(), "1".into()), ("to".into(), "3".into()), ("unclaimed".into(), "yes".into())]);
        assert!(cursor_read(&text, &other).unwrap_err().starts_with("the cursor after is of another question"));
        assert_eq!(cursor_read("zz", &q).unwrap_err(), NOT_A_CURSOR);
        // The page's length is not the question: a next page may be asked longer.
        assert_eq!(q, question_of(&[("limit".into(), "5".into()), ("unclaimed".into(), "yes".into()), ("to".into(), "2".into()), ("from".into(), "1".into())]));
    }
}
