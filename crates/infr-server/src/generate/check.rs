//! Ask the candidate panels at the same project version, window and K as discovery.
//! Cache measurements by bound request so shared figures cost one question. Keep only the
//! evidence the writer needs, never a copy of the user's rows or trace IDs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::http::HeaderMap;
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant, timeout_at};

use super::{Evidence, write};
use crate::api::{self, Api};
use crate::projects::{Counterpart, Project};
use crate::schema::{Page, Schemas, request_of};
use crate::store::{Registry, Store};

fn items<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

#[derive(Default)]
struct Measurement {
    data: bool,
    at_end: bool,
    positive: bool,
    end_positive: bool,
    end_fields: BTreeSet<String>,
    fields: BTreeSet<String>,
    first: Option<u64>,
    trace: Option<String>,
}

impl Measurement {
    fn of(kind: &str, a: &Value) -> Self {
        let mut m = Self::default();
        match kind {
            "app-series" if items(a, "refused").is_empty() => {
                let series = items(a, "series");
                m.at_end = !series.is_empty() && series.iter().all(|s| items(s, "values").last().is_some_and(Value::is_number));
                for s in series {
                    let values = items(s, "values");
                    m.data |= values.iter().any(Value::is_number);
                    m.end_positive |= values.last().and_then(Value::as_f64).is_some_and(|n| n > 0.0);
                    m.positive |= values.iter().filter_map(Value::as_f64).any(|n| n > 0.0);
                }
            }
            "log-stats" => {
                m.data = items(a, "groups").iter().any(|g| {
                    g["values"]
                        .as_object()
                        .is_some_and(|v| !v.is_empty() && v.values().all(Value::is_number) && v.get("count").and_then(Value::as_u64) != Some(0))
                });
                if !a["step_s"].is_null() {
                    m.data &= items(a, "groups")
                        .iter()
                        .any(|g| items(g, "buckets").iter().any(|b| b["values"].as_object().is_some_and(|v| v.values().any(Value::is_number))));
                }
                m.at_end = m.data
                    && a["truncated"] != true
                    && (a["step_s"].is_null()
                        || items(a, "groups").iter().any(|g| {
                            items(g, "buckets").last().and_then(|b| b["values"].as_object()).is_some_and(|v| v.values().all(Value::is_number))
                        }));
            }
            "app-logs" => m.data = !items(a, "lines").is_empty(),
            "traces" => {
                m.trace = items(a, "traces").iter().find_map(|t| t["trace_id"].as_str()).map(str::to_string);
                m.data = m.trace.is_some();
            }
            "trace" => m.data = !items(a, "spans").is_empty(),
            "workload-metrics" => {
                for field in ["cpu_cores", "memory_working_set_bytes", "memory_rss_bytes"] {
                    // A workload total exists only where every contributor has a measured bucket.
                    let mut common: Option<BTreeSet<u64>> = None;
                    for chart in items(a, "charts") {
                        let times: BTreeSet<_> = items(chart, "incarnations")
                            .iter()
                            .flat_map(|i| items(&i["series"], field))
                            .filter(|p| p["value"].is_number())
                            .filter_map(|p| p["t"].as_u64())
                            .collect();
                        match &mut common {
                            None => common = Some(times),
                            Some(all) => all.retain(|t| times.contains(t)),
                        }
                    }
                    // At V the figure joins each contributor's latest incarnation readings.
                    let charts = items(a, "charts");
                    if !charts.is_empty()
                        && charts.iter().all(|chart| {
                            items(chart, "incarnations").iter().any(|i| items(&i["series"], field).last().is_some_and(|p| p["value"].is_number()))
                        })
                    {
                        m.end_fields.insert(field.to_string());
                    }
                    if let Some(t) = common.and_then(|ts| ts.first().copied()) {
                        m.first = Some(m.first.map_or(t, |old| old.min(t)));
                        m.fields.insert(field.to_string());
                    }
                }
                m.data = !m.fields.is_empty();
                m.at_end = !m.end_fields.is_empty();
            }
            _ => {}
        }
        m
    }
}

const MAX_IN_FLIGHT: usize = 8;
const MAX_CHECK_TIME: Duration = Duration::from_secs(20);

async fn ask<S: Store + Registry>(api: &Arc<Api<S>>, headers: &HeaderMap, kind: &str, url: &str) -> Result<Measurement, String> {
    let (path, raw) = url.split_once('?').unwrap_or((url, ""));
    let raw = RawQuery(Some(raw.to_string()));
    let state = State(api.clone());
    let headers = headers.clone();
    let response = match kind {
        "workload-metrics" => api::metrics(state, headers, raw).await,
        "app-series" => api::app_series(state, headers, raw).await,
        "log-stats" => api::app_log_stats(state, headers, raw).await,
        "app-logs" => api::app_logs(state, headers, raw).await,
        "traces" => api::app_traces(state, headers, raw).await,
        "trace" => api::app_trace(state, Path(path.rsplit('/').next().unwrap_or_default().into()), headers, raw).await,
        _ => return Err(format!("the generator cannot check a {kind} query")),
    };
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 64 << 20).await.map_err(|_| format!("the {kind} answer was too large to check"))?;
    let a: Value = serde_json::from_slice(&body).map_err(|_| format!("the {kind} answer could not be read"))?;
    if !status.is_success() {
        return Err(format!("checking {kind} was refused: {}", a["error"].as_str().unwrap_or("the question was not answered")));
    }
    Ok(Measurement::of(kind, &a))
}

struct Checks<'a> {
    schemas: &'a Schemas,
    page: Page,
    limit: usize,
    deadline: Instant,
    pending: VecDeque<(String, String)>,
    // A reserved question without an answer when the clock stops has timed out.
    answers: BTreeMap<String, Option<Result<Measurement, String>>>,
}

impl Checks<'_> {
    fn bind(&self, q: &Value, over_time: bool) -> Result<String, String> {
        let kind = q["kind"].as_str().ok_or("a candidate query has no kind")?;
        let binding = self.schemas.binding("infrensic.dashboard/1", kind).ok_or_else(|| format!("no published binding for {kind}"))?;
        request_of(binding, q, &Page { over_time, ..self.page.clone() })
    }

    fn reserve(&mut self, q: &Value, over_time: bool) -> Result<String, String> {
        let url = self.bind(q, over_time)?;
        if self.answers.len() < self.limit && !self.answers.contains_key(&url) {
            self.answers.insert(url.clone(), None);
            self.pending.push_back((q["kind"].as_str().ok_or("a candidate query has no kind")?.into(), url.clone()));
        }
        Ok(url)
    }

    fn answer(&self, url: &str) -> Result<&Measurement, String> {
        match self.answers.get(url) {
            Some(Some(answer)) => answer.as_ref().map_err(Clone::clone),
            Some(None) => Err(format!("its check did not answer within {} s", MAX_CHECK_TIME.as_secs())),
            None => Err(format!("the reading asks at most {} questions", super::read::MAX_QUESTIONS)),
        }
    }

    fn trace(&self, table: &Option<Result<String, String>>) -> Result<Option<String>, String> {
        let Some(url) = table else { return Ok(None) };
        Ok(self.answer(url.as_ref().map_err(Clone::clone)?)?.trace.clone())
    }

    // Admit the independent requests in document order. Only the drawer waits for a row of the table.
    async fn run<F: Future<Output = Result<Measurement, String>>>(&mut self, doc: &Value, ask: &impl Fn(String, String) -> F) -> Result<Option<String>, String> {
        let mut table = None;
        let mut drawers = Vec::new();
        for p in items(doc, "panels") {
            for q in items(p, "queries") {
                if q["trace_id"] == "$trace" {
                    drawers.push((q, over_time(p)));
                } else {
                    let url = self.reserve(&on_page(q), over_time(p));
                    if p["id"] == "slowest-requests" {
                        table = Some(url);
                    }
                }
            }
        }

        let mut running = FuturesUnordered::new();
        loop {
            if !drawers.is_empty() && let Ok(Some(trace)) = self.trace(&table) {
                for (q, over_time) in drawers.drain(..) {
                    let mut q = on_page(q);
                    q["trace_id"] = json!(trace);
                    let _ = self.reserve(&q, over_time);
                }
            }
            if Instant::now() >= self.deadline {
                break;
            }
            while running.len() < MAX_IN_FLIGHT {
                let Some((kind, url)) = self.pending.pop_front() else { break };
                running.push(async move {
                    let answer = ask(kind, url.clone()).await;
                    (url, answer)
                });
            }
            let Ok(Some((url, answer))) = timeout_at(self.deadline, running.next()).await else { break };
            self.answers.insert(url, Some(answer));
        }
        self.trace(&table)
    }
}

fn over_time(p: &Value) -> bool {
    p["type"] == "timeseries" || p["options"].get("area").is_some()
}

fn on_page(q: &Value) -> Value {
    // The route variable starts on Any.
    let mut q = q.clone();
    if let Some(conditions) = q.get_mut("where").and_then(Value::as_array_mut) {
        conditions.retain(|c| !c.as_str().is_some_and(|s| s.ends_with("=$route")));
    }
    q
}

pub(super) async fn panels<S: Store + Registry>(
    api: &Arc<Api<S>>,
    headers: &HeaderMap,
    e: &mut Evidence,
    project: &Project,
    kept: Option<&Value>,
    limit: usize,
) -> Result<(), String> {
    check_with(api.schemas, e, project, kept, limit, &|kind, url| async move { ask(api, headers, &kind, &url).await }).await
}

async fn check_with<F: Future<Output = Result<Measurement, String>>>(
    schemas: &Schemas,
    e: &mut Evidence,
    project: &Project,
    kept: Option<&Value>,
    limit: usize,
    ask: &impl Fn(String, String) -> F,
) -> Result<(), String> {
    let deadline = Instant::now() + MAX_CHECK_TIME;
    // The same clean step as the board, at most 240 intervals in its range.
    let seconds = (e.to_ns - e.from_ns) as f64 / 1e9;
    let step = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200]
        .into_iter()
        .find(|s| f64::from(*s) * 240.0 >= seconds)
        .map_or_else(|| (seconds / 240.0).ceil(), f64::from);
    let page = Page {
        from: e.from_ns,
        to: e.to_ns,
        v: e.to_ns,
        k: e.k,
        project: Some(project.name.clone()),
        project_version: Some(e.project_version),
        step_s: Some(step),
        over_time: false,
    };
    let mut checks = Checks { schemas, page, limit, deadline, pending: VecDeque::new(), answers: BTreeMap::new() };
    let mut resources = Vec::new();
    for (i, part) in e.parts.iter().enumerate() {
        if let Some(Counterpart::Workload(key)) = project.part(&part.id).map(|p| &p.is)
            && matches!(part.state.as_deref(), Some("running" | "maybe running" | "gone"))
        {
            resources.push((i, checks.reserve(&json!({"kind":"workload-metrics","workload":key}), false)));
        }
    }
    // Resource readings can add figures. Check the independent panels while those readings are in flight.
    let (mut doc, _) = write::document(e, project, kept, false);
    let mut trace = checks.run(doc.as_ref().unwrap_or(&Value::Null), ask).await;
    if !resources.is_empty() {
        let mut missing = Vec::new();
        for (i, url) in resources {
            let part = &mut e.parts[i];
            let Ok(m) = url.and_then(|url| checks.answer(&url)) else {
                missing.push(i);
                continue;
            };
            part.resource_at_v =
                ["cpu_cores", "memory_working_set_bytes", "memory_rss_bytes"].into_iter().find(|f| m.end_fields.contains(*f)).map(str::to_string);
            part.resources = m.fields.iter().filter(|f| f.as_str() != "memory_rss_bytes").cloned().collect();
            if let Some(t) = m.first {
                e.first_ns = Some(e.first_ns.map_or(t, |old| old.min(t)));
            }
        }
        // Name the panels that depended on an unanswered workload. Possible fields belong only
        // to the candidate document: the evidence and the written landing contain measured fields.
        if !missing.is_empty() {
            let mut possible = e.clone();
            for i in missing {
                possible.parts[i].resources = vec!["cpu_cores".into(), "memory_working_set_bytes".into()];
                possible.parts[i].resource_at_v = Some("cpu_cores".into());
            }
            let (candidates, _) = write::document(&possible, project, kept, false);
            for p in candidates.iter().flat_map(|d| items(d, "panels")) {
                for q in items(p, "queries").iter().filter(|q| q["kind"] == "workload-metrics") {
                    if let Err(why) = checks.bind(q, over_time(p)).and_then(|url| checks.answer(&url)) {
                        e.unchecked.insert(p["id"].as_str().ok_or("a candidate panel has no id")?.into(), why);
                        break;
                    }
                }
            }
        }
        (doc, _) = write::document(e, project, kept, false);
        trace = checks.run(doc.as_ref().unwrap_or(&Value::Null), ask).await;
    }
    let mut checked = 0;
    for p in doc.as_ref().into_iter().flat_map(|doc| items(doc, "panels")) {
        let id = p["id"].as_str().ok_or("a candidate panel has no id")?;
        if e.unchecked.contains_key(id) {
            continue;
        }
        match empty_queries(p, &checks, &trace) {
            Ok(empty) => {
                checked += 1;
                if !empty.is_empty() {
                    e.empty.insert(id.into(), empty);
                }
            }
            Err(why) => {
                e.unchecked.insert(id.into(), why);
            }
        }
    }
    if checked == 0 && !e.unchecked.is_empty() {
        return Err(e.unchecked_words().collect::<Vec<_>>().join("; "));
    }
    Ok(())
}

fn empty_queries(p: &Value, checks: &Checks<'_>, trace: &Result<Option<String>, String>) -> Result<Vec<String>, String> {
    let mut empty = Vec::new();
    let id = p["id"].as_str().unwrap_or_default();
    let figure = matches!(p["type"].as_str(), Some("stat" | "ring" | "living-drawing" | "health" | "bars"));
    for query in items(p, "queries") {
        let mut q = on_page(query);
        if q["trace_id"] == "$trace" {
            let Some(t) = trace.as_ref().map_err(Clone::clone)? else {
                empty.push(query["id"].as_str().unwrap_or_default().into());
                continue;
            };
            q["trace_id"] = json!(t);
        }
        let m = checks.answer(&checks.bind(&q, over_time(p))?)?;
        let mut data = if figure { m.at_end } else { m.data };
        if matches!(id, "failed" | "failures") && q["kind"] == "app-series" && q["id"] != "rate" {
            data &= m.positive;
        }
        if q["kind"] == "workload-metrics" && p["type"] == "timeseries" {
            data &= items(&p["options"], "series")
                .iter()
                .filter(|s| s["query"] == q["id"])
                .all(|s| s["field"].as_str().is_some_and(|f| m.fields.contains(f)));
        }
        if q["kind"] == "workload-metrics" && figure {
            data &= write::figures_in(p)
                .into_iter()
                .filter(|f| f["value"]["query"] == q["id"])
                .all(|f| f["value"]["field"].as_str().is_some_and(|field| m.end_fields.contains(field)));
        }
        if p["options"]["figure"]["value"]["ratio"].get(1) == Some(&q["id"]) {
            data &= m.end_positive;
        }
        if !m.end_positive && q["kind"] == "app-series" {
            // In the drawing a rate is useful even when it cannot divide a failure count.
            for entry in items(&p["options"], "parts").iter().chain(items(&p["options"], "tiles")) {
                for f in items(entry, "figures") {
                    let ratio = items(&f["value"], "ratio");
                    if ratio.get(1) == Some(&q["id"])
                        && let Some(n) = ratio.first().and_then(Value::as_str)
                    {
                        empty.push(n.into());
                    }
                }
            }
        }
        if !data {
            empty.push(query["id"].as_str().unwrap_or_default().into());
        }
    }
    Ok(empty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn quiet() -> (Evidence, Project) {
        let e = serde_json::from_value(json!({"project":"orchard","project_version":1,"k":1,
            "from_ns":0,"to_ns":300_000_000_000u64,"parts":[],"edges":[],"complete":true,"probing":true,"said":[]})).unwrap();
        let p = Project::of(&json!({"name":"orchard","title":"Orchard","parts":[],"landing":"overview"})).unwrap();
        (e, p)
    }

    fn chart(id: &str, metrics: &[usize]) -> Value {
        let queries: Vec<_> = metrics.iter().map(|n| json!({"id":format!("q{n}"),"kind":"app-series","name":format!("metric{n}"),"fn":"last"})).collect();
        json!({"id":id,"type":"timeseries","title":id,"queries":queries})
    }

    #[tokio::test(start_paused = true)]
    async fn eight_slow_questions_take_one_delay_and_the_ninth_waits() {
        let delay = Duration::from_secs(2);
        for (questions, rounds) in [(8, 1), (9, 2)] {
            let (mut e, project) = quiet();
            let kept = json!({"panels":[chart("readings", &(0..questions).collect::<Vec<_>>())]});
            let began = Instant::now();
            let calls = Cell::new(0);
            let ask = |_, _| async {
                calls.set(calls.get() + 1);
                tokio::time::sleep(delay).await;
                Ok(Measurement { data: true, ..Default::default() })
            };
            check_with(Schemas::embedded(), &mut e, &project, Some(&kept), 60, &ask).await.unwrap();
            assert_eq!(calls.get(), questions);
            assert_eq!(began.elapsed(), rounds * delay);
            let doc = write::landing(&e, &project, Some(&kept)).unwrap();
            assert_eq!(items(&doc["panels"][0], "queries").len(), questions);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn panel_order_and_the_trace_drawer_depend_only_on_the_answers() {
        let project = Schemas::embedded().check_project(include_str!("../../tests/generated/orchard-hour.project.json")).unwrap();
        let mut runs = Vec::new();
        for slow_kind in ["traces", "app-series"] {
            let mut e: Evidence = serde_json::from_str(include_str!("../../tests/generated/orchard-hour.evidence.json")).unwrap();
            e.probing = true;
            let order = RefCell::new(Vec::new());
            let order = &order;
            let ask = |kind: String, url: String| async move {
                tokio::time::sleep(Duration::from_millis(if kind == slow_kind { 500 } else { 10 })).await;
                order.borrow_mut().push(kind.clone());
                let answer = match kind.as_str() {
                    "traces" => json!({"traces":[{"trace_id":"00000000000000000000000000000001"}]}),
                    "trace" => {
                        assert!(url.contains("/00000000000000000000000000000001?"));
                        json!({"spans":[{}]})
                    }
                    "app-series" => json!({"series":[{"values":[0,1]}]}),
                    _ => json!({}),
                };
                Ok(Measurement::of(&kind, &answer))
            };
            check_with(Schemas::embedded(), &mut e, &project, None, 60, &ask).await.unwrap();
            let doc = write::landing(&e, &project, None).unwrap();
            assert!(items(&doc, "panels").iter().any(|p| p["id"] == "request"));
            runs.push((serde_json::to_string_pretty(&doc).unwrap(), order.take()));
        }
        assert_ne!(runs[0].1, runs[1].1);
        assert_eq!(runs[0].0, runs[1].0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_workload_leaves_the_independent_table_and_its_drawer() {
        let project = Schemas::embedded().check_project(include_str!("../../tests/generated/orchard-hour.project.json")).unwrap();
        let mut e: Evidence = serde_json::from_str(include_str!("../../tests/generated/orchard-hour.evidence.json")).unwrap();
        e.probing = true;
        let ask = |kind: String, _| async move {
            let answer = match kind.as_str() {
                "workload-metrics" => std::future::pending().await,
                "traces" => json!({"traces":[{"trace_id":"00000000000000000000000000000001"}]}),
                "trace" => json!({"spans":[{}]}),
                _ => json!({}),
            };
            Ok(Measurement::of(&kind, &answer))
        };
        let began = Instant::now();
        check_with(Schemas::embedded(), &mut e, &project, None, 60, &ask).await.unwrap();
        assert_eq!(began.elapsed(), Duration::from_secs(20));
        let (doc, words) = write::landing_and_words(&e, &project, None);
        let doc = doc.unwrap();
        for id in ["cpu", "memory"] {
            assert!(words.contains(&format!("left out: {id}, its check did not answer within 20 s")), "{words:?}");
            assert!(items(&doc, "panels").iter().all(|p| p["id"] != id));
        }
        for id in ["slowest-requests", "request"] {
            assert!(items(&doc, "panels").iter().any(|p| p["id"] == id));
        }
    }

    #[tokio::test]
    async fn a_shared_answer_costs_one_question_and_an_unchecked_chart_is_left_out_whole() {
        let (mut e, project) = quiet();
        let kept = json!({"panels":[chart("first", &[0]), chart("both", &[0,1]), chart("again", &[0])]});
        let calls = Cell::new(0);
        let ask = |_, _| async {
            calls.set(calls.get() + 1);
            Ok(Measurement { data: true, ..Default::default() })
        };
        check_with(Schemas::embedded(), &mut e, &project, Some(&kept), 1, &ask).await.unwrap();
        assert_eq!(calls.get(), 1);
        let (doc, words) = write::landing_and_words(&e, &project, Some(&kept));
        let doc = doc.unwrap();
        assert_eq!(items(&doc, "panels").iter().map(|p| &p["id"]).collect::<Vec<_>>(), ["first", "again"]);
        assert!(words.contains(&"left out: both, the reading asks at most 60 questions".into()));

        let (mut e, _) = quiet();
        let why = check_with(Schemas::embedded(), &mut e, &project, Some(&kept), 0, &ask).await.unwrap_err();
        for id in ["first", "both", "again"] {
            assert!(why.contains(&format!("left out: {id}, the reading asks at most 60 questions")), "{why}");
        }
        assert_eq!(calls.get(), 1);
    }
}
