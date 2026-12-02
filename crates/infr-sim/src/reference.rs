//! Answers recomputed from the emitted rows, with no database and no use of the fault plan.
//!
//! The benchmark checks an engine's result against these. If a planted fault never made it
//! into the data, the reference will not find it either, and the tests that compare the two fail.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sha2::{Digest, Sha256};

use crate::fleet::{BUCKET_BOUNDS_MS, Series, SeriesKind, Template};
use crate::rows::*;

const S: i64 = 1_000_000_000;
const MINUTE: i64 = 60 * S;

/// Every emitted row, held in memory. Only for profiles small enough to fit.
#[derive(Default)]
pub struct RowStore {
    pub series: Vec<Series>,
    pub samples: Vec<SampleRow>,
    pub templates: Vec<Template>,
    pub logs: Vec<LogRowOut>,
    pub pattern_counts: Vec<PatternCountRow>,
    pub spans: Vec<SpanRowOut>,
    pub flows: Vec<FlowRow>,
    pub changes: Vec<ChangeRowOut>,
    pub edge_events: Vec<EdgeEventRow>,
    pub entity_events: Vec<EntityEventRow>,
}

impl RowStore {
    pub fn push(&mut self, batch: &Batch) {
        match batch {
            Batch::Series(r) => self.series.extend(r.iter().cloned()),
            Batch::Samples(r) => self.samples.extend(r.iter().cloned()),
            Batch::Templates(r) => self.templates.extend(r.iter().cloned()),
            Batch::Logs(r) => self.logs.extend(r.iter().cloned()),
            Batch::PatternCounts(r) => self.pattern_counts.extend(r.iter().cloned()),
            Batch::Spans(r) => self.spans.extend(r.iter().cloned()),
            Batch::Flows(r) => self.flows.extend(r.iter().cloned()),
            Batch::Changes(r) => self.changes.extend(r.iter().cloned()),
            Batch::EdgeEvents(r) => self.edge_events.extend(r.iter().cloned()),
            Batch::EntityEvents(r) => self.entity_events.extend(r.iter().cloned()),
        }
    }

    /// Row counts per signal, by the table name the benchmark uses.
    pub fn counts(&self) -> BTreeMap<&'static str, u64> {
        BTreeMap::from([
            ("metrics_series", self.series.len() as u64),
            ("metrics_samples", self.samples.len() as u64),
            ("templates", self.templates.len() as u64),
            ("logs", self.logs.len() as u64),
            ("pattern_counts_1m", self.pattern_counts.len() as u64),
            ("spans", self.spans.len() as u64),
            ("flows_1m", self.flows.len() as u64),
            ("changes", self.changes.len() as u64),
            ("edge_events", self.edge_events.len() as u64),
            ("entity_events", self.entity_events.len() as u64),
        ])
    }

    /// A fingerprint of the rows that does not depend on the order they arrived in.
    pub fn digest(&self) -> String {
        fn lines<T: std::fmt::Debug>(tag: &str, rows: &[T]) -> Vec<String> {
            rows.iter().map(|r| format!("{tag}{r:?}")).collect()
        }
        let mut all = Vec::new();
        all.extend(lines("series", &self.series));
        all.extend(lines("sample", &self.samples));
        all.extend(lines("template", &self.templates));
        all.extend(lines("log", &self.logs));
        all.extend(lines("pattern", &self.pattern_counts));
        all.extend(lines("span", &self.spans));
        all.extend(lines("flow", &self.flows));
        all.extend(lines("change", &self.changes));
        all.extend(lines("edge", &self.edge_events));
        all.extend(lines("entity", &self.entity_events));
        all.sort_unstable();
        let mut h = Sha256::new();
        for line in &all {
            h.update(line.as_bytes());
            h.update(b"\n");
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn histogram_series(&self) -> Vec<u64> {
        self.series.iter().filter(|s| matches!(s.kind, SeriesKind::HistogramBucket { .. })).map(|s| s.id).collect()
    }
}

/// Entities with a `deploy` change in `[from_ns, to_ns)`.
pub fn ref_deploys(rows: &RowStore, from_ns: i64, to_ns: i64) -> Vec<u64> {
    let found: BTreeSet<u64> =
        rows.changes.iter().filter(|c| c.kind == "deploy" && from_ns <= c.ts_ns && c.ts_ns < to_ns).map(|c| c.entity_id).collect();
    found.into_iter().collect()
}

/// Occurrences of a template in minutes that start in `[from_ns, to_ns)`, over every service.
pub fn ref_pattern_count(rows: &RowStore, template: u64, from_ns: i64, to_ns: i64) -> u64 {
    rows.pattern_counts
        .iter()
        .filter(|r| r.template_id == template && from_ns <= r.minute_s.saturating_mul(S) && r.minute_s.saturating_mul(S) < to_ns)
        .map(|r| r.count)
        .sum()
}

/// Per template of one service: the count in the window after `at_ns` and in the equal window before it.
pub fn ref_pattern_diff(rows: &RowStore, service: &str, at_ns: i64, window_ns: i64) -> BTreeMap<u64, (u64, u64)> {
    let mut out: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
    for r in rows.pattern_counts.iter().filter(|r| r.service == service) {
        let ns = r.minute_s * S;
        if at_ns <= ns && ns < at_ns + window_ns {
            out.entry(r.template_id).or_default().0 += r.count;
        } else if at_ns - window_ns <= ns && ns < at_ns {
            out.entry(r.template_id).or_default().1 += r.count;
        }
    }
    out
}

/// The template with the highest count after `at_ns` among those with none in the window before it.
pub fn ref_top_new_template(rows: &RowStore, service: &str, at_ns: i64, window_ns: i64) -> Option<u64> {
    ref_pattern_diff(rows, service, at_ns, window_ns)
        .into_iter()
        .filter(|(_, (after, before))| *before == 0 && *after > 0)
        .max_by_key(|(id, (after, _))| (*after, std::cmp::Reverse(*id)))
        .map(|(id, _)| id)
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiftRow {
    pub attr: (String, String),
    /// Failure share of spans with this attribute value, over the failure share of all spans.
    pub lift: f64,
    pub failing_support: u64,
    pub support: u64,
}

/// Every attribute value on one service's spans in `[from_ns, to_ns)`, ranked by lift.
/// Values with fewer than `min_support` failing spans are left out.
pub fn ref_attr_lift(rows: &RowStore, service: &str, from_ns: i64, to_ns: i64, min_support: u64) -> Vec<LiftRow> {
    let mut by_attr: BTreeMap<(String, String), (u64, u64)> = BTreeMap::new();
    let (mut total, mut failed) = (0u64, 0u64);
    for span in rows.spans.iter().filter(|s| s.service == service && from_ns <= s.ts_ns && s.ts_ns < to_ns) {
        total += 1;
        failed += u64::from(span.error);
        for attr in &span.attrs {
            let e = by_attr.entry(attr.clone()).or_default();
            e.0 += 1;
            e.1 += u64::from(span.error);
        }
    }
    if total == 0 || failed == 0 {
        return Vec::new();
    }
    let overall = failed as f64 / total as f64;
    let mut out: Vec<LiftRow> = by_attr
        .into_iter()
        .filter(|(_, (_, f))| *f >= min_support)
        .map(|(attr, (n, f))| LiftRow { attr, lift: f as f64 / n as f64 / overall, failing_support: f, support: n })
        .collect();
    out.sort_by(|a, b| b.lift.total_cmp(&a.lift).then_with(|| a.attr.cmp(&b.attr)));
    out
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Neighbours {
    pub one_hop: Vec<u64>,
    /// Entities two edges away that are not the entity itself or a direct neighbour.
    pub two_hop: Vec<u64>,
}

fn neighbours(rows: &RowStore, entity: u64, at_ns: i64, known_at: Option<i64>) -> Neighbours {
    // The latest event for each edge that was valid by `at_ns`, and recorded by `known_at` when that is asked.
    // Two records can be valid from the same moment, when the second corrects the first. The one
    // recorded later wins, whatever order the rows are in.
    let mut latest: BTreeMap<(u64, u64, u16), ((i64, i64), bool)> = BTreeMap::new();
    for e in &rows.edge_events {
        if e.valid_from_ns > at_ns || known_at.is_some_and(|k| e.recorded_ns > k) {
            continue;
        }
        let slot = latest.entry((e.src_entity, e.dst_entity, e.port)).or_insert(((i64::MIN, i64::MIN), false));
        if (e.valid_from_ns, e.recorded_ns) >= slot.0 {
            *slot = ((e.valid_from_ns, e.recorded_ns), e.present);
        }
    }
    let mut adjacent: HashMap<u64, BTreeSet<u64>> = HashMap::new();
    for ((src, dst, _), (_, present)) in latest {
        if present {
            adjacent.entry(src).or_default().insert(dst);
            adjacent.entry(dst).or_default().insert(src);
        }
    }
    let one: BTreeSet<u64> = adjacent.get(&entity).cloned().unwrap_or_default();
    let two: BTreeSet<u64> = one
        .iter()
        .flat_map(|n| adjacent.get(n).into_iter().flatten().copied())
        .filter(|n| *n != entity && !one.contains(n))
        .collect();
    Neighbours { one_hop: one.into_iter().collect(), two_hop: two.into_iter().collect() }
}

/// Neighbours as they truly were at `at_ns`, using everything recorded so far.
pub fn ref_neighbours_valid_at(rows: &RowStore, entity: u64, at_ns: i64) -> Neighbours {
    neighbours(rows, entity, at_ns, None)
}

/// Neighbours as the platform believed them to be at `at_ns`: only what had been recorded by then.
pub fn ref_neighbours_known_at(rows: &RowStore, entity: u64, at_ns: i64) -> Neighbours {
    neighbours(rows, entity, at_ns, Some(at_ns))
}

/// One-minute averages of a set of series over `[from_ns, to_ns)`, by minute index.
fn minute_averages(rows: &RowStore, ids: &BTreeSet<u64>, from_ns: i64, to_ns: i64) -> HashMap<u64, BTreeMap<i64, f64>> {
    let mut sums: HashMap<u64, BTreeMap<i64, (f64, u32)>> = HashMap::new();
    for s in &rows.samples {
        let ns = s.ts_ms * 1_000_000;
        if ns < from_ns || ns >= to_ns || !ids.contains(&s.series_id) {
            continue;
        }
        let e = sums.entry(s.series_id).or_default().entry((ns - from_ns) / MINUTE).or_default();
        e.0 += s.value;
        e.1 += 1;
    }
    sums.into_iter().map(|(id, m)| (id, m.into_iter().map(|(k, (sum, n))| (k, sum / f64::from(n))).collect())).collect()
}

/// Pearson correlation over the minutes both series have. Zero when either is constant.
pub fn pearson_aligned(a: &BTreeMap<i64, f64>, b: &BTreeMap<i64, f64>) -> f64 {
    let pairs: Vec<(f64, f64)> = a.iter().filter_map(|(k, x)| b.get(k).map(|y| (*x, *y))).collect();
    let n = pairs.len() as f64;
    if pairs.len() < 2 {
        return 0.0;
    }
    let (mx, my) = (pairs.iter().map(|p| p.0).sum::<f64>() / n, pairs.iter().map(|p| p.1).sum::<f64>() / n);
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (x, y) in &pairs {
        sxy += (x - mx) * (y - my);
        sxx += (x - mx) * (x - mx);
        syy += (y - my) * (y - my);
    }
    if sxx == 0.0 || syy == 0.0 { 0.0 } else { sxy / (sxx * syy).sqrt() }
}

/// The `n` pool series most correlated with `anomaly` over `[from_ns, to_ns)` at one-minute
/// resolution. A series with values in fewer than half of the anomaly's minutes scores zero.
pub fn ref_top_correlated(rows: &RowStore, anomaly: u64, pool: &[u64], from_ns: i64, to_ns: i64, n: usize) -> Vec<(u64, f64)> {
    let mut ids: BTreeSet<u64> = pool.iter().copied().filter(|id| *id != anomaly).collect();
    ids.insert(anomaly);
    let averages = minute_averages(rows, &ids, from_ns, to_ns);
    let Some(target) = averages.get(&anomaly) else { return Vec::new() };
    // A candidate has to share at least half of the anomaly's minutes. A series that existed for
    // a few minutes of the window lines up with anything, and says nothing.
    let enough = target.len().div_ceil(2);
    let score = |series: &BTreeMap<i64, f64>| if series.keys().filter(|minute| target.contains_key(minute)).count() >= enough { pearson_aligned(target, series) } else { 0.0 };
    let mut scored: Vec<(u64, f64)> = averages.iter().filter(|(id, _)| **id != anomaly).map(|(id, series)| (*id, score(series))).collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(n);
    scored
}

/// The histogram series of each instance and endpoint, with their bounds, in bound order.
fn bucket_groups(rows: &RowStore) -> BTreeMap<(u64, String), Vec<(f64, u64)>> {
    let mut groups: BTreeMap<(u64, String), Vec<(f64, u64)>> = BTreeMap::new();
    for s in &rows.series {
        if let SeriesKind::HistogramBucket { le } = s.kind {
            let endpoint = s.labels.iter().find(|(k, _)| k == "endpoint").map_or(String::new(), |(_, v)| v.clone());
            groups.entry((s.entity.0, endpoint)).or_default().push((le, s.id));
        }
    }
    for g in groups.values_mut() {
        g.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    groups
}

/// Whether, at every scrape, each instance's buckets do not decrease as the bound rises.
pub fn ref_buckets_monotone_in_le(rows: &RowStore) -> bool {
    let wanted: BTreeSet<u64> = rows.histogram_series().into_iter().collect();
    let mut at: HashMap<(u64, i64), f64> = HashMap::new();
    let mut times: BTreeSet<i64> = BTreeSet::new();
    for s in rows.samples.iter().filter(|s| wanted.contains(&s.series_id)) {
        at.insert((s.series_id, s.ts_ms), s.value);
        times.insert(s.ts_ms);
    }
    let mut compared = 0u64;
    for group in bucket_groups(rows).values() {
        for ts in &times {
            let values: Vec<f64> = group.iter().filter_map(|(_, id)| at.get(&(*id, *ts)).copied()).collect();
            if values.len() != group.len() {
                continue; // this instance was not scraped at this moment
            }
            compared += 1;
            if values.windows(2).any(|w| w[1] < w[0]) {
                return false;
            }
        }
    }
    compared > 0
}

/// Times at which any of the given series went down, which is a counter reset. A reset is
/// reported where it shows: at the first scrape whose value is lower than the one before it.
pub fn ref_resets(rows: &RowStore, series: &[u64]) -> Vec<i64> {
    let wanted: BTreeSet<u64> = series.iter().copied().collect();
    let mut by_series: HashMap<u64, Vec<(i64, f64)>> = HashMap::new();
    for s in rows.samples.iter().filter(|s| wanted.contains(&s.series_id)) {
        by_series.entry(s.series_id).or_default().push((s.ts_ms, s.value));
    }
    let mut resets = BTreeSet::new();
    for points in by_series.values_mut() {
        points.sort_by_key(|p| p.0);
        for w in points.windows(2) {
            if w[1].1 < w[0].1 {
                resets.insert(w[1].0 * 1_000_000);
            }
        }
    }
    resets.into_iter().collect()
}

pub fn ref_count_trace(rows: &RowStore, trace_id: &str) -> usize {
    rows.spans.iter().filter(|s| s.trace_id == trace_id).count() + rows.logs.iter().filter(|l| l.trace_id == trace_id).count()
}

pub fn ref_count_attr(rows: &RowStore, key: &str, value: &str) -> usize {
    rows.logs.iter().filter(|l| l.attrs.iter().any(|(k, v)| k == key && v == value)).count()
}

/// Log lines whose body holds `token` as a whole word.
pub fn ref_count_token(rows: &RowStore, token: &str) -> usize {
    rows.logs.iter().filter(|l| l.body.split(' ').any(|w| w == token)).count()
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuantileRow {
    pub service: String,
    pub minute_s: i64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub error_rate: f64,
}

/// A quantile from cumulative bucket counts, interpolating linearly inside the bucket it falls in.
pub fn bucket_quantile(q: f64, cumulative: &[(f64, f64)]) -> f64 {
    let total = cumulative.last().map_or(0.0, |b| b.1);
    if total <= 0.0 {
        return 0.0;
    }
    let rank = q * total;
    let (mut lower_bound, mut lower_count) = (0.0, 0.0);
    for (bound, count) in cumulative {
        if *count >= rank {
            if bound.is_infinite() {
                return lower_bound; // nothing is known past the last finite bound
            }
            let inside = count - lower_count;
            return if inside <= 0.0 { *bound } else { lower_bound + (bound - lower_bound) * (rank - lower_count) / inside };
        }
        lower_bound = *bound;
        lower_count = *count;
    }
    lower_bound
}

/// How much each bucket of one service's request-duration histogram grew in each minute that
/// starts in `[from_ns, to_ns)`, summed over the service's instances and endpoints. Keyed by
/// minute number since the epoch. Each entry lists `(upper bound, increase)` by rising bound.
///
/// Growth is counted scrape by scrape: a sample adds its rise over the sample before it, and after
/// a reset it adds its own value, since the counter restarted from zero. The rise belongs to the
/// minute of the later sample. A series' first sample adds nothing, because nothing says when the
/// requests it counts happened. This is the definition an engine's query has to reproduce.
pub fn ref_bucket_increases(rows: &RowStore, service: &str, from_ns: i64, to_ns: i64) -> BTreeMap<i64, Vec<(f64, f64)>> {
    if to_ns <= from_ns {
        return BTreeMap::new();
    }
    let instances: BTreeSet<u64> = rows.entity_events.iter().filter(|e| e.name == service).map(|e| e.entity_id).collect();
    let groups: Vec<Vec<(f64, u64)>> = bucket_groups(rows).into_iter().filter(|((entity, _), _)| instances.contains(entity)).map(|(_, g)| g).collect();
    // Which bucket of the histogram each series is, and its bound.
    let bucket_of: HashMap<u64, (usize, f64)> = groups.iter().flat_map(|g| g.iter().enumerate().map(|(i, (bound, id))| (*id, (i, *bound)))).collect();
    let first_minute = (from_ns + MINUTE - 1).div_euclid(MINUTE);
    let end_minute = (to_ns + MINUTE - 1).div_euclid(MINUTE);

    let mut by_series: HashMap<u64, Vec<(i64, f64)>> = HashMap::new();
    for s in rows.samples.iter().filter(|s| bucket_of.contains_key(&s.series_id)) {
        by_series.entry(s.series_id).or_default().push((s.ts_ms, s.value));
    }
    let mut out: BTreeMap<i64, BTreeMap<usize, (f64, f64)>> = BTreeMap::new();
    for (id, points) in &mut by_series {
        points.sort_by_key(|p| p.0);
        let (bucket, bound) = bucket_of[id];
        for (i, (ts_ms, value)) in points.iter().enumerate() {
            let minute = (ts_ms * 1_000_000).div_euclid(MINUTE);
            if minute < first_minute || minute >= end_minute {
                continue;
            }
            let rise = match i.checked_sub(1).map(|before| points[before].1) {
                Some(before) if before <= *value => value - before,
                Some(_) => *value,
                None => 0.0,
            };
            out.entry(minute).or_default().entry(bucket).or_insert((bound, 0.0)).1 += rise;
        }
    }
    out.into_iter().map(|(minute, buckets)| (minute, buckets.into_values().collect())).collect()
}

/// Per minute that starts in `[from_ns, to_ns)`: p50, p95 and p99 of one service's
/// request-duration histogram, from the bucket increases of `ref_bucket_increases`.
pub fn ref_histogram_quantiles(rows: &RowStore, service: &str, from_ns: i64, to_ns: i64) -> Vec<QuantileRow> {
    ref_bucket_increases(rows, service, from_ns, to_ns)
        .into_iter()
        .map(|(minute, cumulative)| {
            debug_assert_eq!(cumulative.len(), BUCKET_BOUNDS_MS.len());
            QuantileRow {
                service: service.to_string(),
                minute_s: minute * 60,
                p50: bucket_quantile(0.50, &cumulative),
                p95: bucket_quantile(0.95, &cumulative),
                p99: bucket_quantile(0.99, &cumulative),
                error_rate: 0.0,
            }
        })
        .collect()
}

/// Per minute in `[from_ns, to_ns)`: exact p50, p95 and p99 of one service's span durations in
/// milliseconds, by nearest rank, and the share of spans that failed.
pub fn ref_span_quantiles(rows: &RowStore, service: &str, from_ns: i64, to_ns: i64) -> Vec<QuantileRow> {
    let mut by_minute: BTreeMap<i64, (Vec<u64>, u64)> = BTreeMap::new();
    for span in rows.spans.iter().filter(|s| s.service == service && from_ns <= s.ts_ns && s.ts_ns < to_ns) {
        let e = by_minute.entry(span.ts_ns.div_euclid(MINUTE)).or_default();
        e.0.push(span.duration_ns);
        e.1 += u64::from(span.error);
    }
    by_minute
        .into_iter()
        .map(|(minute, (mut durations, failed))| {
            durations.sort_unstable();
            let n = durations.len();
            let at = |p: f64| durations[((p * n as f64).ceil() as usize).clamp(1, n) - 1] as f64 / 1e6;
            QuantileRow { service: service.to_string(), minute_s: minute * 60, p50: at(0.50), p95: at(0.95), p99: at(0.99), error_rate: failed as f64 / n as f64 }
        })
        .collect()
}

/// The `k` values of the `endpoint` label with the most samples in `[from_ns, to_ns)`, most
/// first, ties broken by name.
pub fn ref_topk_endpoints(rows: &RowStore, from_ns: i64, to_ns: i64, k: usize) -> Vec<(String, u64)> {
    let endpoint_of: HashMap<u64, &str> = rows
        .series
        .iter()
        .filter_map(|s| s.labels.iter().find(|(key, _)| key == "endpoint").map(|(_, v)| (s.id, v.as_str())))
        .collect();
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    for s in &rows.samples {
        let ns = s.ts_ms * 1_000_000;
        if from_ns <= ns && ns < to_ns
            && let Some(endpoint) = endpoint_of.get(&s.series_id)
        {
            *counts.entry(endpoint).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, u64)> = counts.into_iter().map(|(e, n)| (e.to_string(), n)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(k);
    ranked
}
