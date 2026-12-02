//! The investigation queries the benchmark runs, and the answer each one has to give.
//!
//! A query class stands for one step of an investigation. Each class has one or more cases: the
//! parameters to run it with and the answer expected for those parameters. The expected answers
//! come from the simulator's reference, which recomputes them from the generated rows, and never
//! from the database under test.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use infr_sim::reference::*;
use infr_sim::rng::Rng;
use infr_sim::{Generator, RowStore};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;

const S: i64 = 1_000_000_000;
/// How far two metric quantiles may differ, relative to the reference. Frozen before any timed run.
pub const QUANTILE_TOLERANCE_METRIC: f64 = 0.02;
/// The same for span quantiles, where engines pick a slightly different rank.
pub const QUANTILE_TOLERANCE_SPANS: f64 = 0.05;
/// Failing spans an attribute value needs before it is ranked.
const LIFT_MIN_SUPPORT: u64 = 50;
/// A correlated series has to score above this.
const MIN_CORRELATION: f64 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum QueryClass {
    Q1Changes,
    Q2PatternDiff,
    Q3AttrLift,
    Q4aTrace,
    Q4bRequestId,
    Q4cToken,
    Q5Neighbours,
    Q6Correlated,
    Q8mHistogram,
    Q8sSpans,
    Q9TopK,
}

impl QueryClass {
    pub const ALL: [QueryClass; 11] = [
        QueryClass::Q1Changes,
        QueryClass::Q2PatternDiff,
        QueryClass::Q3AttrLift,
        QueryClass::Q4aTrace,
        QueryClass::Q4bRequestId,
        QueryClass::Q4cToken,
        QueryClass::Q5Neighbours,
        QueryClass::Q6Correlated,
        QueryClass::Q8mHistogram,
        QueryClass::Q8sSpans,
        QueryClass::Q9TopK,
    ];

    /// The query text for ClickHouse. Q5 has two forms: variant 0 is "valid at", variant 1 "known at".
    pub fn clickhouse_sql(self, variant: u8) -> &'static str {
        macro_rules! sql {
            ($file:literal) => {
                include_str!(concat!("../../../bench/queries/clickhouse/", $file))
            };
        }
        match (self, variant) {
            (QueryClass::Q1Changes, _) => sql!("q1_changes.sql"),
            (QueryClass::Q2PatternDiff, _) => sql!("q2_pattern_diff.sql"),
            (QueryClass::Q3AttrLift, _) => sql!("q3_attr_lift.sql"),
            (QueryClass::Q4aTrace, _) => sql!("q4a_trace.sql"),
            (QueryClass::Q4bRequestId, _) => sql!("q4b_request_id.sql"),
            (QueryClass::Q4cToken, _) => sql!("q4c_token.sql"),
            (QueryClass::Q5Neighbours, 0) => sql!("q5_neighbours_valid.sql"),
            (QueryClass::Q5Neighbours, _) => sql!("q5_neighbours_known.sql"),
            (QueryClass::Q6Correlated, _) => sql!("q6_correlated.sql"),
            (QueryClass::Q8mHistogram, _) => sql!("q8m_histogram.sql"),
            (QueryClass::Q8sSpans, _) => sql!("q8s_spans.sql"),
            (QueryClass::Q9TopK, _) => sql!("q9_topk.sql"),
        }
    }
}

/// One row of a per-minute quantile answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuantileAnswer {
    pub service: String,
    pub minute_s: i64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub error_rate: f64,
}

/// What a correct result looks like. Each form names exactly what is compared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Expected {
    /// The entities with a `deploy` row, exactly, and the number of rows in all.
    Changes { deploy_entities: Vec<u64>, rows: u64 },
    /// The first row: a template with no occurrence before, and its count after.
    NewTemplate { template: u64, count: u64 },
    /// The first rows, as key and value, in this order. `never` is a key that must not be among them.
    Lift { top: Vec<(String, String)>, never: String },
    /// Exactly one row. Its first column equals `value`, or holds it as a whole word.
    One { value: String, as_word: bool },
    Neighbours { one_hop: Vec<u64>, two_hop: Vec<u64> },
    /// The first rows are these series in any order, each scoring above `above`. `anomaly` appears nowhere.
    Correlated { top: Vec<u64>, anomaly: u64, above: f64 },
    /// One row per service and minute, quantiles within `tolerance` of these, relative.
    Quantiles { rows: Vec<QuantileAnswer>, tolerance: f64, with_error_rate: bool },
    /// The same keys, counts and order.
    TopK { rows: Vec<(String, u64)> },
}

/// One way to run a class: its parameters and the answer for them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Case {
    /// Which form of the query, for classes that have more than one.
    pub variant: u8,
    /// What the case is about, for reports.
    pub label: String,
    pub params: Vec<(String, String)>,
    pub expect: Expected,
}

/// Every case of every class for one loaded data set. The loader writes it next to the data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Truth {
    pub tenant: String,
    pub cases: BTreeMap<QueryClass, Vec<Case>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueryCall {
    pub class: QueryClass,
    pub sql: &'static str,
    /// Query parameters by name. The tenant is always first.
    pub params: Vec<(String, String)>,
    pub expect: Expected,
}

impl QueryCall {
    pub fn of(class: QueryClass, truth: &Truth, case: &Case) -> QueryCall {
        let mut params = vec![("tenant".to_string(), truth.tenant.clone())];
        params.extend(case.params.iter().cloned());
        QueryCall { class, sql: class.clickhouse_sql(case.variant), params, expect: case.expect.clone() }
    }
}

/// Draws one case of `class`. Panics if the truth holds none, which means the loader is broken.
pub fn build(class: QueryClass, truth: &Truth, rng: &mut Rng) -> QueryCall {
    let cases = &truth.cases[&class];
    QueryCall::of(class, truth, &cases[rng.below(cases.len() as u64) as usize])
}

fn params(pairs: &[(&str, String)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

fn answers(rows: Vec<QuantileRow>) -> Vec<QuantileAnswer> {
    rows.into_iter().map(|r| QuantileAnswer { service: r.service, minute_s: r.minute_s, p50: r.p50, p95: r.p95, p99: r.p99, error_rate: r.error_rate }).collect()
}

/// The answers for one probe window, however they were computed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProbeAnswers {
    pub metric_quantiles: Vec<QuantileAnswer>,
    pub span_quantiles: Vec<QuantileAnswer>,
    pub top_endpoints: Vec<(String, u64)>,
}

/// The fixed windows that Q8m, Q8s and Q9 are asked over, as (label, from, to): whole minutes,
/// half-open. One holds the planted counter reset, so a query that mishandles a reset cannot pass.
pub fn probe_windows(plan: &infr_sim::FaultPlan, start_ns: i64, end_ns: i64) -> Vec<(&'static str, i64, i64)> {
    let t = plan.fault_time_ns;
    let reset_minute = plan.reset_ns.div_euclid(60 * S) * 60 * S;
    vec![
        ("early", start_ns + 600 * S, start_ns + 1_200 * S),
        ("reset", reset_minute - 300 * S, reset_minute + 300 * S),
        ("fault", t - 300 * S, t + 300 * S),
        ("late", end_ns - 600 * S, end_ns),
    ]
}

/// The time ranges the fixed-answer classes read, for whoever has to decide which rows to keep.
#[derive(Clone, Debug, PartialEq)]
pub struct Windows {
    /// Q1: changes in `[from, to)`.
    pub changes: (i64, i64),
    /// Q2: pattern counts of one service in `[at - window, at + window)`.
    pub pattern: (String, i64, i64),
    /// Q3: spans of one service in `[from, to)`.
    pub lift: (String, i64, i64),
    /// Q6: samples of the pool and the anomaly series in `[from, to)`.
    pub correlated: (i64, i64),
}

impl Windows {
    pub fn of(plan: &infr_sim::FaultPlan, end_ns: i64) -> Windows {
        let t = plan.fault_time_ns;
        // The Q2 window is 30 minutes, or what the data allows.
        let window = (1_800 * S).min(end_ns - t);
        Windows {
            changes: (t - 7_200 * S, t),
            pattern: (plan.new_template_service.clone(), t - window, t + window),
            lift: (plan.skew_service.clone(), t, (t + 1_800 * S).min(end_ns)),
            correlated: (t - 1_800 * S, (t + 1_800 * S).min(end_ns)),
        }
    }
}

impl Truth {
    /// The cases for the faults planted in the backfill, with answers recomputed from `rows`.
    /// `rows` has to hold everything in `[start_ns, end_ns)`, so this is for data sets that fit in memory.
    pub fn from_rows(tenant: &str, generator: &Generator, rows: &RowStore, start_ns: i64, end_ns: i64) -> Truth {
        let services: BTreeSet<&str> = rows.entity_events.iter().filter(|e| e.kind == "instance").map(|e| e.name.as_str()).collect();
        Truth::assemble(tenant, generator.plan(), rows, start_ns, end_ns, |_, from, to| {
            let per_service = |f: &dyn Fn(&str) -> Vec<QuantileRow>| answers(services.iter().flat_map(|s| f(s)).collect());
            ProbeAnswers {
                metric_quantiles: per_service(&|s| ref_histogram_quantiles(rows, s, from, to)),
                span_quantiles: per_service(&|s| ref_span_quantiles(rows, s, from, to)),
                top_endpoints: ref_topk_endpoints(rows, from, to, 100),
            }
        })
    }

    /// Builds every case. `rows` has to hold at least the rows inside `Windows::of`, every change,
    /// and every topology event. The probe answers come from `probe`, which the caller computes
    /// from all rows or from a stream of them.
    pub fn assemble(tenant: &str, plan: &infr_sim::FaultPlan, rows: &RowStore, start_ns: i64, end_ns: i64, mut probe: impl FnMut(&str, i64, i64) -> ProbeAnswers) -> Truth {
        let t = plan.fault_time_ns;
        let windows = Windows::of(plan, end_ns);
        let mut cases: BTreeMap<QueryClass, Vec<Case>> = BTreeMap::new();
        let mut add = |class: QueryClass, variant: u8, label: &str, params: Vec<(String, String)>, expect: Expected| {
            cases.entry(class).or_default().push(Case { variant, label: label.to_string(), params, expect });
        };

        // Q1: what changed in the two hours before the fault.
        let (from, to) = windows.changes;
        add(
            QueryClass::Q1Changes,
            0,
            "fault",
            params(&[("from_ns", from.to_string()), ("to_ns", to.to_string())]),
            Expected::Changes { deploy_entities: ref_deploys(rows, from, to), rows: rows.changes.iter().filter(|c| from <= c.ts_ns && c.ts_ns < to).count() as u64 },
        );

        // Q2: templates that are new after the fault.
        let window = windows.pattern.2 - t;
        let diff = ref_pattern_diff(rows, &plan.new_template_service, t, window);
        let template = ref_top_new_template(rows, &plan.new_template_service, t, window).unwrap_or(0);
        add(
            QueryClass::Q2PatternDiff,
            0,
            "fault",
            params(&[("service", plan.new_template_service.clone()), ("at_s", (t / S).to_string()), ("from_s", ((t - window) / S).to_string()), ("to_s", ((t + window) / S).to_string())]),
            Expected::NewTemplate { template, count: diff.get(&template).map_or(0, |d| d.0) },
        );

        // Q3: attribute values that go with failing spans.
        let (from, to) = (windows.lift.1, windows.lift.2);
        let lift = ref_attr_lift(rows, &plan.skew_service, from, to, LIFT_MIN_SUPPORT);
        add(
            QueryClass::Q3AttrLift,
            0,
            "fault",
            params(&[("service", plan.skew_service.clone()), ("from_ns", from.to_string()), ("to_ns", to.to_string()), ("min_support", LIFT_MIN_SUPPORT.to_string())]),
            Expected::Lift { top: lift.iter().take(2).map(|r| r.attr.clone()).collect(), never: "tier".to_string() },
        );

        // Q4: three needles, each of which occurs once in everything retained.
        add(QueryClass::Q4aTrace, 0, "needle", params(&[("trace_id", plan.needle_trace_id.clone())]), Expected::One { value: plan.needle_trace_id.clone(), as_word: false });
        add(
            QueryClass::Q4bRequestId,
            0,
            "needle",
            params(&[("request_id", plan.needle_request_id.clone())]),
            Expected::One { value: plan.needle_request_id.clone(), as_word: false },
        );
        let (word, rest) = plan.needle_token.split_once('-').unwrap_or((plan.needle_token.as_str(), ""));
        add(
            QueryClass::Q4cToken,
            0,
            "needle",
            params(&[("token", plan.needle_token.clone()), ("word", word.to_string()), ("rest", rest.to_string())]),
            Expected::One { value: plan.needle_token.clone(), as_word: true },
        );

        // Q5: neighbours before and after the planted change, and at a moment when one edge was
        // already true and not yet recorded, in both forms.
        let neighbours = |n: Neighbours| Expected::Neighbours { one_hop: n.one_hop, two_hop: n.two_hop };
        let at = |entity: u64, ns: i64| params(&[("entity", entity.to_string()), ("at_ns", ns.to_string())]);
        let probe_entity = plan.topology_probe_entity;
        add(QueryClass::Q5Neighbours, 0, "before", at(probe_entity, t - 60 * S), neighbours(ref_neighbours_valid_at(rows, probe_entity, t - 60 * S)));
        add(QueryClass::Q5Neighbours, 0, "after", at(probe_entity, t + 60 * S), neighbours(ref_neighbours_valid_at(rows, probe_entity, t + 60 * S)));
        let (late, late_at) = (plan.late_edge.0, t - 900 * S);
        add(QueryClass::Q5Neighbours, 0, "late", at(late, late_at), neighbours(ref_neighbours_valid_at(rows, late, late_at)));
        add(QueryClass::Q5Neighbours, 1, "late", at(late, late_at), neighbours(ref_neighbours_known_at(rows, late, late_at)));

        // Q6: which candidates moved with the anomaly, over the hour centred on the fault.
        let (from, to) = windows.correlated;
        let pool: Vec<u64> = plan.candidate_pool.iter().copied().filter(|id| *id != plan.anomaly_series).collect();
        let ranked = ref_top_correlated(rows, plan.anomaly_series, &pool, from, to, 10);
        add(
            QueryClass::Q6Correlated,
            0,
            "fault",
            params(&[
                ("anomaly", plan.anomaly_series.to_string()),
                ("pool", format!("[{}]", pool.iter().map(u64::to_string).collect::<Vec<_>>().join(","))),
                ("from_s", (from / S).to_string()),
                ("to_s", (to / S).to_string()),
            ]),
            Expected::Correlated { top: ranked.iter().take(plan.correlated_series.len()).map(|r| r.0).collect(), anomaly: plan.anomaly_series, above: MIN_CORRELATION },
        );

        // Q8 and Q9 over the probe windows.
        for (label, from, to) in probe_windows(plan, start_ns, end_ns) {
            let answers = probe(label, from, to);
            add(
                QueryClass::Q8mHistogram,
                0,
                label,
                params(&[("from_ms", (from / 1_000_000).to_string()), ("to_ms", (to / 1_000_000).to_string())]),
                Expected::Quantiles { rows: answers.metric_quantiles, tolerance: QUANTILE_TOLERANCE_METRIC, with_error_rate: false },
            );
            add(
                QueryClass::Q8sSpans,
                0,
                label,
                params(&[("from_ns", from.to_string()), ("to_ns", to.to_string())]),
                Expected::Quantiles { rows: answers.span_quantiles, tolerance: QUANTILE_TOLERANCE_SPANS, with_error_rate: true },
            );
            add(
                QueryClass::Q9TopK,
                0,
                label,
                params(&[("from_ms", (from / 1_000_000).to_string()), ("to_ms", (to / 1_000_000).to_string())]),
                Expected::TopK { rows: answers.top_endpoints },
            );
        }
        Truth { tenant: tenant.to_string(), cases }
    }
}

/// What the engine returned, and what it says the query cost.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryOutcome {
    pub class: QueryClass,
    /// Result rows as text, one string per column.
    pub rows: Vec<Vec<String>>,
    pub read_rows: u64,
    pub read_bytes: u64,
    pub memory_bytes: u64,
}

impl crate::live::MarkerProbe for Engine {
    async fn latest_marker_ms(&self) -> Result<i64> {
        let sql = format!("SELECT toUnixTimestamp64Milli(max(ts)) FROM metrics_samples WHERE series_id = {}", crate::live::MARKER_SERIES);
        Ok(self.client().query(&sql).fetch_one::<i64>().await?)
    }
}

impl crate::burst::QueryRunner for Engine {
    async fn run(&self, call: &QueryCall) -> Result<QueryOutcome> {
        execute(self, call).await
    }
}

/// Runs one call on ClickHouse. Parameters travel beside the query text, so the text is the same
/// for every call of a class. The cost figures come from the summary the server sends once the
/// query has finished.
pub async fn execute(engine: &Engine, call: &QueryCall) -> Result<QueryOutcome> {
    let mut query = engine.client().query(call.sql).with_setting("wait_end_of_query", "1");
    for (name, value) in &call.params {
        query = query.with_setting(format!("param_{name}"), value);
    }
    let mut cursor = query.fetch_bytes("TSV").with_context(|| format!("{:?}", call.class))?;
    let body = cursor.collect().await.with_context(|| format!("{:?}", call.class))?;
    let text = String::from_utf8_lossy(&body);
    let rows = text.lines().map(|line| line.split('\t').map(str::to_string).collect()).collect();
    let summary = cursor.summary();
    Ok(QueryOutcome {
        class: call.class,
        rows,
        read_rows: summary.and_then(|s| s.read_rows()).unwrap_or(0),
        read_bytes: summary.and_then(|s| s.read_bytes()).unwrap_or(0),
        memory_bytes: summary.and_then(|s| s.memory_usage()).unwrap_or(0),
    })
}
