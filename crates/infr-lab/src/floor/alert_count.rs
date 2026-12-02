//! Counting simple rule-based alerts per entity.
//!
//! The counter reads a case and nothing else. Its reference window is everything up to two
//! minutes before the alert, or up to two thirds of the way to the alert when the case is
//! shorter than that, which ends before the fault slot. Its test window runs from there to the
//! decision time. Each rule compares the two.

use std::collections::BTreeMap;

use crate::score::{Outcome, Prediction, Ranked};
use crate::snapshot::{CaseView, GapRow, MetricKind, MetricRow, SpanSource, Temporality};

const S: u64 = 1_000_000_000;
/// The reference window ends this long before the alert, or a third of the time from the start
/// of the case to the alert when that is shorter.
const REFERENCE_ENDS_BEFORE_ALERT: u64 = 120 * S;
/// A series needs this many reference points before its spread means anything.
const MIN_REFERENCE_POINTS: usize = 5;
/// An entity needs this many spans in each window before its shares are compared.
const MIN_SPANS: usize = 10;
const BAD_WORDS: [&str; 7] = ["error", "exception", "fail", "timeout", "refused", "panic", "oom"];

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub entity: String,
    pub ts_ns: u64,
    /// `metric`, `span`, `log` or `edge`.
    pub source: &'static str,
}

/// The two windows, each as (from, to) in nanoseconds.
struct Windows {
    reference: (u64, u64),
    test: (u64, u64),
}

impl Windows {
    fn seconds(window: (u64, u64)) -> f64 {
        (window.1.saturating_sub(window.0)) as f64 / S as f64
    }
}

/// Which collectors feed which kind of alert, so a gap in one silences the right rules.
fn gap_applies(signal: &str, source: &str) -> bool {
    signal == source
        || matches!(
            (signal, source),
            ("otlp", "metric" | "span" | "log")
                | ("prom" | "metrics" | "node_metrics", "metric")
                | ("agent" | "agent_conn", "span" | "edge")
                | ("spans" | "access_log", "span")
                | ("journald" | "logs", "log")
        )
}

/// Whether gaps cover more than half of either window for this entity and kind of alert. With
/// that much missing, a difference between the windows may be nothing but the missing data.
fn blocked(gaps: &[GapRow], source: &str, entity: &str, windows: &Windows) -> bool {
    let covered = |window: (u64, u64)| -> u64 {
        let mut stretches: Vec<(u64, u64)> = gaps
            .iter()
            // A gap on a whole node covers every service on it, and which those are is not known here.
            .filter(|g| gap_applies(&g.signal, source) && g.entity.as_deref().is_none_or(|e| e == entity || e.starts_with("node/")))
            .map(|g| (g.from_ns.max(window.0), g.to_ns.min(window.1)))
            .filter(|(from, to)| from < to)
            .collect();
        stretches.sort_unstable();
        // Two gaps over the same stretch are one stretch of missing data.
        let (mut total, mut end) = (0, 0);
        for (from, to) in stretches {
            total += to.saturating_sub(from.max(end));
            end = end.max(to);
        }
        total
    };
    let over_half = |window: (u64, u64)| covered(window) * 2 > window.1.saturating_sub(window.0);
    over_half(windows.reference) || over_half(windows.test)
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n % 2 == 1 { values[n / 2] } else { (values[n / 2 - 1] + values[n / 2]) / 2.0 }
}

fn metric_alerts(case: &CaseView, windows: &Windows, gaps: &[GapRow], out: &mut Vec<Alert>) {
    let mut series: BTreeMap<(String, String, String), Vec<MetricRow>> = BTreeMap::new();
    for row in case.metrics() {
        // Histograms are left out, and failed connects have a rule of their own.
        if !matches!(row.kind, MetricKind::Gauge | MetricKind::Sum) || row.metric.starts_with("conn.") {
            continue;
        }
        let labels = row.labels.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
        series.entry((row.entity.clone(), row.metric.clone(), labels)).or_default().push(row);
    }
    for ((entity, _, _), rows) in series {
        if blocked(gaps, "metric", &entity, windows) {
            continue;
        }
        // A counter is judged by how much it grew between samples. A drop is a restart, and the
        // new value is the growth since then.
        let cumulative = rows[0].kind == MetricKind::Sum && rows[0].monotonic && rows[0].temporality != Temporality::Delta;
        let points: Vec<(u64, f64)> = if cumulative {
            rows.windows(2).map(|w| (w[1].ts_ns, if w[1].value >= w[0].value { w[1].value - w[0].value } else { w[1].value })).collect()
        } else {
            rows.iter().map(|r| (r.ts_ns, r.value)).collect()
        };
        let mut reference: Vec<f64> = points.iter().filter(|(ts, _)| *ts < windows.reference.1).map(|(_, v)| *v).collect();
        if reference.len() < MIN_REFERENCE_POINTS {
            continue;
        }
        let centre = median(&mut reference);
        let mut deviations: Vec<f64> = reference.iter().map(|v| (v - centre).abs()).collect();
        // A flat reference has no spread, and then any wobble would look infinitely far out.
        let floor = if centre == 0.0 { 1e-9 } else { 0.01 * centre.abs() };
        let spread = median(&mut deviations).max(floor);
        let far = |v: f64| (v - centre).abs() > 3.0 * spread;
        let test: Vec<(u64, f64)> = points.into_iter().filter(|(ts, _)| *ts >= windows.test.0).collect();
        if let Some(pair) = test.windows(2).find(|w| far(w[0].1) && far(w[1].1)) {
            out.push(Alert { entity, ts_ns: pair[0].0, source: "metric" });
        }
    }
}

fn span_alerts(case: &CaseView, windows: &Windows, gaps: &[GapRow], out: &mut Vec<Alert>) {
    /// Start time, duration, whether it failed, and whether the duration was measured.
    type Seen = Vec<(u64, u64, bool, bool)>;
    let mut by_entity: BTreeMap<String, (Seen, Seen)> = BTreeMap::new();
    for span in case.spans() {
        let slot = by_entity.entry(span.entity.clone()).or_default();
        let side = if span.ts_ns < windows.reference.1 { &mut slot.0 } else { &mut slot.1 };
        // An access log line says when a request happened and not how long it took.
        side.push((span.ts_ns, span.duration_ns, span.error, span.source != SpanSource::AccessLog));
    }
    for (entity, (reference, test)) in by_entity {
        if reference.len() < MIN_SPANS || test.len() < MIN_SPANS || blocked(gaps, "span", &entity, windows) {
            continue;
        }
        let error_share = |spans: &Seen| spans.iter().filter(|s| s.2).count() as f64 / spans.len() as f64;
        // Five points, less the rounding that binary fractions bring.
        if error_share(&test) >= error_share(&reference) + 0.05 - 1e-9 {
            let first = test.iter().find(|s| s.2).map_or(windows.test.0, |s| s.0);
            out.push(Alert { entity: entity.clone(), ts_ns: first, source: "span" });
        }
        let p95 = |spans: &Seen| {
            let mut durations: Vec<u64> = spans.iter().filter(|s| s.3).map(|s| s.1).collect();
            if durations.len() < MIN_SPANS {
                return None;
            }
            durations.sort_unstable();
            Some(durations[((0.95 * durations.len() as f64).ceil() as usize).clamp(1, durations.len()) - 1])
        };
        if let (Some(usual), Some(now)) = (p95(&reference), p95(&test))
            && usual > 0
            && now >= 2 * usual
        {
            let first = test.iter().find(|s| s.3 && s.1 >= 2 * usual).map_or(windows.test.0, |s| s.0);
            out.push(Alert { entity, ts_ns: first, source: "span" });
        }
    }
}

fn log_alerts(case: &CaseView, windows: &Windows, gaps: &[GapRow], out: &mut Vec<Alert>) {
    // Per entity: bad lines in the reference window, and the times of bad lines in the test window.
    let mut by_entity: BTreeMap<String, (u64, Vec<u64>)> = BTreeMap::new();
    for line in case.logs() {
        let lower = line.body.to_lowercase();
        if line.severity < 17 && !BAD_WORDS.iter().any(|word| lower.contains(word)) {
            continue;
        }
        let slot = by_entity.entry(line.entity.clone()).or_default();
        if line.ts_ns < windows.reference.1 {
            slot.0 += 1;
        } else {
            slot.1.push(line.ts_ns);
        }
    }
    for (entity, (before, during)) in by_entity {
        let usual_rate = before as f64 / Windows::seconds(windows.reference).max(1.0);
        let rate = during.len() as f64 / Windows::seconds(windows.test).max(1.0);
        if during.len() >= 5 && rate >= 3.0 * usual_rate && !blocked(gaps, "log", &entity, windows) {
            out.push(Alert { entity, ts_ns: during.iter().copied().min().unwrap_or(windows.test.0), source: "log" });
        }
    }
}

fn edge_alerts(case: &CaseView, windows: &Windows, gaps: &[GapRow], out: &mut Vec<Alert>) {
    let mut by_entity: BTreeMap<String, (f64, f64, u64)> = BTreeMap::new();
    for row in case.metrics().filter(|r| r.metric == "conn.failed") {
        let slot = by_entity.entry(row.entity.clone()).or_insert((0.0, 0.0, u64::MAX));
        if row.ts_ns < windows.reference.1 {
            slot.0 += row.value;
        } else {
            slot.1 += row.value;
            slot.2 = slot.2.min(row.ts_ns);
        }
    }
    for (entity, (before, during, first)) in by_entity {
        let usual_rate = before / Windows::seconds(windows.reference).max(1.0);
        let rate = during / Windows::seconds(windows.test).max(1.0);
        if during >= 5.0 && rate >= 3.0 * usual_rate && !blocked(gaps, "edge", &entity, windows) {
            out.push(Alert { entity, ts_ns: first, source: "edge" });
        }
    }
}

/// Every alert the rules raise on a case, in time order.
pub fn alerts(case: &CaseView) -> Vec<Alert> {
    let meta = case.meta();
    let lead = REFERENCE_ENDS_BEFORE_ALERT.min(meta.alert_ns.saturating_sub(meta.view_start_ns) / 3);
    let cut = meta.alert_ns.saturating_sub(lead);
    let windows = Windows { reference: (meta.view_start_ns, cut), test: (cut, meta.decision_ns) };
    let gaps: Vec<GapRow> = case.gaps().collect();
    let mut out = Vec::new();
    metric_alerts(case, &windows, &gaps, &mut out);
    span_alerts(case, &windows, &gaps, &mut out);
    log_alerts(case, &windows, &gaps, &mut out);
    edge_alerts(case, &windows, &gaps, &mut out);
    out.sort_by(|a, b| (a.ts_ns, &a.entity, a.source).cmp(&(b.ts_ns, &b.entity, b.source)));
    out
}

/// Ranks entities by how many alerts they raised, then by who alerted first, then by name.
/// With no alert at all it abstains.
pub fn alert_count_floor(case: &CaseView) -> Prediction {
    let mut by_entity: BTreeMap<String, (u32, u64)> = BTreeMap::new();
    for alert in alerts(case) {
        let slot = by_entity.entry(alert.entity).or_insert((0, u64::MAX));
        slot.0 += 1;
        slot.1 = slot.1.min(alert.ts_ns);
    }
    let mut ranked: Vec<(String, (u32, u64))> = by_entity.into_iter().collect();
    ranked.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.1.1.cmp(&b.1.1)).then_with(|| a.0.cmp(&b.0)));
    Prediction {
        case_id: case.meta().case_id.clone(),
        outcome: if ranked.is_empty() { Outcome::Abstained } else { Outcome::Ranked },
        ranked: ranked.into_iter().map(|(entity, _)| Ranked { entity, cause_type: None, confidence: None }).collect(),
        root_cause_set: None,
    }
}
