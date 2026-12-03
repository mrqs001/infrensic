//! A workload's page as a generated dashboard: `GET /v1/service` reads it
//! (`api_service.rs`) and the page draws it read-only, with "At V" under it.
//!
//! **The evidence** comes from the project reader (`read::read_with`), for a project of one part held in
//! memory: the workload as the part [`PART`]. Every question is asked as the page's own queries
//! ask theirs, by `workload=`: under a project P, of P's sources tied to it, with P's clusters
//! (`project=P&project_version=N&workload=…`); under what no project claims, of the sources no
//! project claims tied to it, with every project's clusters, as the map that lists it is made
//! (`unclaimed=yes&workload=…`); otherwise of every source tied to it, with no cluster, as the
//! map of everything is made. So the evidence is of what the page then asks.
//!
//! **The document** is the landing's rules for that one part (`write::made`), so no rule of
//! what makes a request figure, a count, a quantile, a query's id or a panel's 16 queries is
//! written twice. With one part there is no drawing and no tiles. To what they make it adds:
//! - `cpu` and `memory`, time series of `workload-metrics`, when the workload has members at the
//!   window's end (its state is `running` or `maybe running`);
//! - `logs`, its newest lines, when it sent lines that are not idle;
//! - `sources`, always: a table of the sources of the scope, each with its part or its tie and
//!   why, so a workload that sends nothing says why.
//!
//! Every query a kind takes it in names the workload by `workload`, never a part, so the
//! document is asked the same under a project, under everything, and kept in a project. A
//! label-values question takes no workload: the landing's `route` variable, of a counter's route
//! label, would list the routes of every source with that metric's name, and is left out with
//! what reads it, said in `left_out`. The slowest requests' rows open `request`, the request's
//! waterfall in the drawer, as on the landing.
//!
//! It is laid out by the landing's row rules (`write::laid_out`). The same evidence gives the
//! same document: nothing here reads a clock.

use std::collections::BTreeSet;

use infr_model::v2::Id128;
use infr_resolve::{WorkloadKind, WorkloadKey};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::generate::evidence::{Evidence, PartSeen};
use crate::generate::read::{self, Asker, Kind, Questions, Window};
use crate::generate::write;
use crate::projects::{Counterpart, Part, Project};
use crate::store::{Registry, Store};

/// The one part of the page's project: the workload.
pub const PART: &str = "self";

/// What a page under everything names as its project: a version is never 0, so its evidence's
/// `project_version` 0 says it is of no project. Its document is never kept: only a page under a
/// project offers to keep it, and then it names that project.
pub const EVERYTHING: &str = "everything";

/// The query kinds that take a workload, `workload` in their schema.
const TAKE_WORKLOAD: [&str; 6] = ["app-series", "log-stats", "app-logs", "traces", "log-values", "workload-metrics"];

/// The lines the logs panel asks.
const LINES: u64 = 200;

/// The page's project held in memory: the workload as its one part, with these clusters.
pub(crate) fn one_part(name: &str, workload: &WorkloadKey, clusters: Vec<crate::projects::Cluster>) -> Project {
    let mut title: String = workload.name.chars().take(200).collect();
    if title.len() < workload.name.len() {
        title.pop();
        title.push('…');
    }
    Project {
        name: name.to_string(),
        title,
        clusters,
        parts: vec![Part { id: PART.into(), title: None, is: Counterpart::Workload(workload.clone()), from_any_sender: false }],
        landing: "overview".into(),
        enrichers: Vec::new(),
    }
}

/// The page `evidence` makes for `workload`, an `infrensic.dashboard/1` document: see the
/// module's words. `evidence` is of the project [`one_part`] makes, its part [`PART`]; of a
/// project when its `project_version` is not 0. Incomplete evidence makes a page too: the caller
/// shows none, and says why.
pub fn page(evidence: &Evidence, workload: &WorkloadKey) -> Value {
    page_and_words(evidence, workload).0
}

/// [`page`]'s document, and what it left out, in sentences.
pub fn page_and_words(evidence: &Evidence, workload: &WorkloadKey) -> (Value, Vec<String>) {
    let project = one_part(&evidence.project, workload, Vec::new());
    let of_project = evidence.project_version > 0;
    let seen = evidence.parts.iter().find(|p| p.id == PART);
    let made = write::made(evidence, &project, &[]);
    let mut said = made.said;
    // The route variable reads label values, which no workload narrows: left out, with what reads it.
    let (variables, gone): (Vec<Value>, Vec<Value>) = made.variables.into_iter().partition(|v| v["query"]["kind"] != "label-values");
    let gone: Vec<String> = gone.iter().filter_map(|v| v["name"].as_str().map(str::to_string)).collect();
    let mut panels: Vec<Value> = made.panels.into_iter().map(|p| without_variables(p, &gone)).collect();
    if !gone.is_empty() {
        said.push(format!("the variable {} reads a label's values of every source with the metric's name, which no workload narrows: the panels read every route", gone.join(", ")));
    }
    if let Some(p) = seen {
        panels.extend(used(p, workload));
        if let Some(l) = p.logs.as_ref().filter(|l| !l.idle()) {
            let fields: Vec<&str> = [l.route_field.as_deref(), l.duration_field.as_ref().map(|d| d.field.as_str())].into_iter().flatten().collect();
            let options = if fields.is_empty() { Value::Null } else { json!({ "fields": fields }) };
            panels.push(write::panel("logs", "logs", "Newest lines", options, vec![json!({ "id": "lines", "kind": "app-logs", "limit": LINES })]));
        }
    }
    panels.push(sources_table(of_project));
    let workload_value = serde_json::to_value(workload).expect("a workload key is JSON");
    let panels: Vec<Value> = panels.into_iter().map(|p| of_workload(p, &workload_value)).collect();
    let variables: Vec<Value> = variables.into_iter().map(|mut v| {
        v["query"] = named_by(v["query"].take(), &workload_value);
        v
    }).collect();
    let (panels, variables) = write::tidied(panels, variables);
    let mut doc = Map::new();
    doc.insert("schema".into(), json!("infrensic.dashboard/1"));
    doc.insert("title".into(), json!(project.title));
    doc.insert("project".into(), json!(evidence.project));
    doc.insert("time".into(), json!({ "default": "1h" }));
    if !variables.is_empty() {
        doc.insert("variables".into(), Value::Array(variables));
    }
    doc.insert("panels".into(), Value::Array(write::laid_out(panels)));
    (Value::Object(doc), said)
}

/// What a workload's members used: its CPU and its memory, when it has members at the window's
/// end. A process's memory is its resident set; a cgroup's, its working set.
fn used(p: &PartSeen, workload: &WorkloadKey) -> Vec<Value> {
    if !matches!(p.state.as_deref(), Some("running" | "maybe running")) {
        return Vec::new();
    }
    let memory = match workload.kind {
        WorkloadKind::Process | WorkloadKind::Unidentified => "memory_rss_bytes",
        _ => "memory_working_set_bytes",
    };
    let query = || vec![json!({ "id": "used", "kind": "workload-metrics" })];
    vec![
        write::panel("cpu", "timeseries", "CPU", json!({ "unit": "cores", "series": [{ "query": "used", "field": "cpu_cores", "label": "CPU used" }] }), query()),
        write::panel("memory", "timeseries", "Memory", json!({ "unit": "bytes", "series": [{ "query": "used", "field": memory, "label": "memory in use" }] }), query()),
    ]
}

/// The sources of the scope, each with why it is tied or placed, or not: under a project its part
/// and the placement's words, otherwise the workload it is tied to or why it is tied to none.
fn sources_table(of_project: bool) -> Value {
    let columns = if of_project {
        json!([{ "field": "service", "title": "Service" }, { "field": "part", "title": "Part" }, { "field": "signals", "title": "Signals" }, { "field": "rows", "title": "Rows" }, { "field": "why", "title": "Why" }])
    } else {
        json!([{ "field": "service", "title": "Service" }, { "field": "sender", "title": "Sender" }, { "field": "signals", "title": "Signals" }, { "field": "rows", "title": "Rows" }, { "field": "tie", "title": "Tied to, or why not" }])
    };
    write::panel("sources", "table", "Sources, and why each is tied or not", json!({ "columns": columns }), vec![json!({ "id": "sources", "kind": "sources" })])
}

/// A query of a kind that takes a workload, naming the workload and no part.
fn named_by(mut query: Value, workload: &Value) -> Value {
    if let Some(o) = query.as_object_mut()
        && o.get("kind").and_then(Value::as_str).is_some_and(|k| TAKE_WORKLOAD.contains(&k))
    {
        o.remove("part");
        o.insert("workload".into(), workload.clone());
    }
    query
}

/// A panel whose queries each name the workload, where their kind takes one.
fn of_workload(mut panel: Value, workload: &Value) -> Value {
    if let Some(queries) = panel.get_mut("queries").and_then(Value::as_array_mut) {
        for q in queries.iter_mut() {
            *q = named_by(q.take(), workload);
        }
    }
    panel
}

/// A panel's queries less each condition that reads one of these variables.
fn without_variables(mut panel: Value, gone: &[String]) -> Value {
    if gone.is_empty() {
        return panel;
    }
    for q in panel.get_mut("queries").and_then(Value::as_array_mut).into_iter().flatten() {
        for key in ["where", "or"] {
            let Some(list) = q.get_mut(key).and_then(Value::as_array_mut) else { continue };
            list.retain(|c| c.as_str().is_none_or(|c| write::uses(c).iter().all(|name| !gone.iter().any(|g| g == name))));
            if list.is_empty()
                && let Some(o) = q.as_object_mut()
            {
                o.remove(key);
            }
        }
    }
    panel
}

// ---- The evidence, read as the page's queries ask. ----

/// The scope a page is read in: a project at a version, what no project claims with the
/// associations of the map that lists it (`unclaimed::listed`), or everything.
pub(crate) struct Scope<'a> {
    pub(crate) project: Option<(&'a str, u64, &'a Project)>,
    pub(crate) unclaimed: Option<&'a crate::unclaimed::Listed>,
}

/// Reads evidence for one workload: each by `workload=`, under the scope's
/// project or none, as the page's queries are asked. The sources are those tied to it.
struct OfWorkload<'a, S> {
    questions: Questions<'a, S>,
    workload: &'a WorkloadKey,
    scope: &'a Scope<'a>,
    map: Result<Value, String>,
}

impl<S: Store + Registry> Asker for OfWorkload<'_, S> {
    async fn ask(&self, kind: Kind, raw: &str) -> Result<Value, String> {
        let mut pairs: Vec<(String, String)> = crate::questions::Asked::of(Some(raw)).pairs.into_iter().filter(|(k, _)| !["project", "project_version", "part"].contains(&k.as_str())).collect();
        if let Some((name, version, _)) = self.scope.project {
            pairs.push(("project".into(), name.into()));
            pairs.push(("project_version".into(), version.to_string()));
        }
        if self.scope.unclaimed.is_some() && !matches!(kind, Kind::Map) {
            pairs.push(("unclaimed".into(), "yes".into()));
        }
        let text = |pairs: &[(String, String)]| form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str()))).finish();
        match kind {
            // The map is asked of the scope: its state is the workload's on the scope's map.
            Kind::Map => self.map.clone(),
            Kind::LabelValues => self.questions.ask(kind, &text(&pairs)).await,
            // The sources tied to the workload, each in the one part.
            Kind::Sources => {
                let asked = crate::questions::Asked::of(Some(&text(&pairs)));
                let s = crate::questions::sources(&asked).map_err(|e| e.why)?;
                let k = s.k.ok_or_else(|| "a question of the evidence names its K".to_string())?;
                let api = self.questions.api;
                let asking = read::or_words(crate::api::asking(api, &s.scope).await).await?;
                let _turn = crate::app_logs::QUESTIONS.acquire().await.map_err(|_| "the server is stopping".to_string())?;
                let chosen = read::or_words(crate::api::chosen_sources(api, &asked.pairs, asking.as_ref(), Some(self.workload), (s.from, s.to), k).await).await?;
                let sources: Vec<Value> = chosen.ties.iter().filter(|t| t["used"] == true).map(|t| json!({ "source": t["source"], "part": PART })).collect();
                Ok(json!({ "k": k, "sources": sources }))
            }
            _ => {
                pairs.push(("workload".into(), format!("{},{},{},{}", self.workload.authority, kind_name(self.workload.kind), self.workload.namespace, self.workload.name)));
                self.questions.ask(kind, &text(&pairs)).await
            }
        }
    }
}

/// A workload's kind as `workload=` names it.
fn kind_name(kind: WorkloadKind) -> String {
    serde_json::to_value(kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

/// The evidence of `workload` over `[from_ns, to_ns]` at K `k`, in `scope`: see the module's
/// words. The map supplies its hosts for membership and its part state for the evidence.
pub(crate) async fn evidence<S: Store + Registry>(api: &Api<S>, asked: &crate::api_service::ScopedWorkload<'_>, scope: &Scope<'_>, from_ns: u64, to_ns: u64, k: u64) -> Result<(Evidence, Option<BTreeSet<Id128>>), crate::api::Early> {
    let workload = asked.key;
    let began = tokio::time::Instant::now();
    let (name, version, clusters) = match (scope.project, scope.unclaimed) {
        (Some((name, version, project)), _) => (name, version, project.clusters.clone()),
        // The map that listed it: its state is the workload's there.
        (None, Some(listed)) => (EVERYTHING, 0, listed.associations.iter().map(|a| crate::projects::Cluster { name: a.cluster.clone(), producers: a.producers.clone() }).collect()),
        (None, None) => (EVERYTHING, 0, Vec::new()),
    };
    let project = one_part(name, workload, clusters);
    // Resolve the page's one workload once, before reading any of its telemetry.
    let rules = crate::api::rules_of(Some(read::EDGES_LOOKBACK_S));
    let question = crate::api::answer(api, crate::api::When::At(to_ns), k, &rules, project.associations());
    let map = match tokio::time::timeout(read::MAX_TIME, question).await {
        Ok(answer) => answer.map(|a| a.graph.clone()),
        Err(_) => Err(crate::api::early(crate::api::refuse(axum::http::StatusCode::SERVICE_UNAVAILABLE, &format!("the map was not read within {} s", read::MAX_TIME.as_secs())))),
    };
    // An unclaimed workload or a host alias needs the map before any telemetry can be read.
    let map = match map {
        Err(r) if scope.unclaimed.is_some() || asked.needs_member_host() => return Err(r),
        result => read::or_words(result).await,
    };
    let hosts = map.as_ref().ok().map(|g| asked.member_hosts(g.workloads.iter().find(|w| &w.key == workload))).transpose()?;
    if let (Some(listed), Some(hosts)) = (scope.unclaimed, &hosts)
        && let Some(why) = listed.claimed_words(workload, hosts)
    {
        return Err(crate::api::early(crate::api::refuse(axum::http::StatusCode::NOT_FOUND, &why)));
    }
    // A one-part project has no edge between different parts.
    let map = map.map(|g| json!({ "parts": crate::projects::part_states(&project, &g), "graph": { "edges": [] } }));
    let asker = OfWorkload { map, questions: Questions { api, project: &project, workload: Some(workload) }, workload, scope };
    let mut e = read::read_with(&asker, Window { name, version, from_ns, to_ns, k }, &project, began).await;
    read::past_retention(api, &mut e);
    Ok((e, hosts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit() -> WorkloadKey {
        WorkloadKey { authority: "host:00000000000000000000000000000001".into(), kind: WorkloadKind::Unit, namespace: "-".into(), name: "web.service".into() }
    }

    fn nothing(state: Option<&str>) -> Evidence {
        Evidence {
            probing: false, empty: Default::default(), unchecked: Default::default(), first_ns: None,
            project: EVERYTHING.into(),
            project_version: 0,
            k: 7,
            from_ns: 1_000_000_000_000,
            to_ns: 1_000_000_000_000 + 3_600_000_000_000,
            parts: vec![PartSeen { id: PART.into(), is: crate::generate::evidence::PartIs::Workload, state: state.map(str::to_string), counters: vec![], histograms: vec![], logs: None, spans: None, clients: None, instruments: vec![], resources: vec![], resource_at_v: None, gpu: vec![] }],
            edges: vec![],
            complete: true,
            said: vec![],
        }
    }

    fn ids(doc: &Value) -> Vec<&str> {
        doc["panels"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect()
    }

    #[test]
    fn a_workload_with_members_that_sends_nothing_has_its_cpu_memory_and_sources() {
        let doc = page(&nothing(Some("running")), &unit());
        assert_eq!(ids(&doc), ["cpu", "memory", "sources"]);
        // Each ends at column 24: the page's width is filled.
        let ends: Vec<u64> = doc["panels"].as_array().unwrap().iter().map(|p| p["grid"]["x"].as_u64().unwrap() + p["grid"]["w"].as_u64().unwrap()).collect();
        assert_eq!(ends, [12, 24, 24]);
        assert_eq!(doc["panels"][0]["queries"][0]["workload"]["name"], "web.service");
        // Gone at the window's end: no member to read, so no CPU and no memory.
        assert_eq!(ids(&page(&nothing(Some("gone")), &unit())), ["sources"]);
    }

    #[test]
    fn a_process_s_memory_is_its_resident_set() {
        let mut process = unit();
        process.kind = WorkloadKind::Process;
        let doc = page(&nothing(Some("running")), &process);
        assert_eq!(doc["panels"][1]["options"]["series"][0]["field"], "memory_rss_bytes");
        assert_eq!(page(&nothing(Some("running")), &unit())["panels"][1]["options"]["series"][0]["field"], "memory_working_set_bytes");
    }
}
