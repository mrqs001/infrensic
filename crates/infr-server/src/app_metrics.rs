//! App metrics answered as VictoriaMetrics 1.155 answers them: `docs/design/app-rollups.md`.
//!
//! A stream's points are rolled up at each evaluation time, one stream at a time, then combined
//! by group. Times here are milliseconds, as Victoria keeps them; an absent answer is NaN inside
//! this module and `null` outside it.

/// Victoria's `nan`: no answer.
pub const NONE: f64 = f64::NAN;

/// Removes counter resets in place, as Victoria does before `rate` and `increase`. A drop small
/// against the value before is a partial reset, corrected by the drop; any other drop is a reset
/// to zero, corrected by the value before. Never lets a value fall below the one before it.
pub fn remove_counter_resets(values: &mut [f64]) {
    let Some(&first) = values.first() else { return };
    let (mut correction, mut prev) = (0.0, first);
    for i in 0..values.len() {
        let v = values[i];
        let d = v - prev;
        if d < 0.0 {
            correction += if -d * 8.0 < prev { prev - v } else { prev };
        }
        prev = v;
        values[i] = v + correction;
        if i > 0 && values[i] < values[i - 1] {
            values[i] = values[i - 1];
        }
    }
}

/// The scrape interval: the 0.6 quantile of the last 20 gaps between points.
pub fn scrape_interval_ms(timestamps: &[i64], default_ms: i64) -> i64 {
    if timestamps.len() < 2 {
        return default_ms;
    }
    let mut gaps: Vec<f64> = timestamps.windows(2).rev().take(20).map(|w| (w[1] - w[0]) as f64).collect();
    let interval = quantile(0.6, &mut gaps) as i64;
    if interval <= 0 { default_ms } else { interval }
}

/// Victoria's `quantile`: linear between the two nearest ranks.
fn quantile(phi: f64, values: &mut [f64]) -> f64 {
    if values.is_empty() || phi.is_nan() {
        return NONE;
    }
    values.sort_by(f64::total_cmp);
    let phi = phi.clamp(0.0, 1.0);
    let rank = phi * (values.len() - 1) as f64;
    let (lo, hi) = (rank.floor() as usize, rank.ceil() as usize);
    values[lo] + (values[hi] - values[lo]) * (rank - lo as f64)
}

/// How old the previous point may be: the scrape interval, stretched more the shorter it is.
pub fn max_prev_interval_ms(scrape_ms: i64) -> i64 {
    match scrape_ms {
        s if s <= 2_000 => s + 4 * s,
        s if s <= 4_000 => s + 2 * s,
        s if s <= 8_000 => s + s,
        s if s <= 16_000 => s + s / 2,
        s if s <= 32_000 => s + s / 4,
        s => s + s / 8,
    }
}

/// One window of one stream, as Victoria's rollup functions see it.
#[derive(Clone, Debug)]
pub struct Window<'a> {
    pub prev: f64,
    pub prev_t: i64,
    pub values: &'a [f64],
    pub timestamps: &'a [i64],
    pub real_prev: f64,
    pub real_next: f64,
}

/// `increase`: Victoria's `rollupDelta`.
pub fn delta(w: &Window) -> f64 {
    let mut values = w.values;
    let mut prev = w.prev;
    if prev.is_nan() {
        let Some(&first) = values.first() else { return NONE };
        if !w.real_prev.is_nan() {
            return values[values.len() - 1] - w.real_prev;
        }
        let d = if values.len() > 1 { values[1] - first } else if !w.real_next.is_nan() { w.real_next - first } else { 0.0 };
        if first.abs() < 10.0 * (d.abs() + 1.0) {
            prev = 0.0;
        } else {
            prev = first;
            values = &values[1..];
        }
    }
    match values.last() {
        None => 0.0,
        Some(last) => last - prev,
    }
}

/// `rate`: Victoria's `rollupDerivFast`, per second.
pub fn deriv_fast(w: &Window) -> f64 {
    let (mut prev, mut prev_t) = (w.prev, w.prev_t);
    if prev.is_nan() {
        if w.values.len() < 2 {
            return NONE;
        }
        prev = w.values[0];
        prev_t = w.timestamps[0];
    } else if w.values.is_empty() {
        return 0.0;
    }
    let (v_end, t_end) = (w.values[w.values.len() - 1], w.timestamps[w.timestamps.len() - 1]);
    (v_end - prev) / ((t_end - prev_t) as f64 / 1e3)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Func {
    Increase,
    Rate,
    /// The newest point in the window: an instant selector's value.
    Last,
    Avg,
    Min,
    Max,
}

impl Func {
    pub fn parse(text: &str) -> Option<Func> {
        Some(match text {
            "increase" => Func::Increase,
            "rate" => Func::Rate,
            "last" => Func::Last,
            "avg" => Func::Avg,
            "min" => Func::Min,
            "max" => Func::Max,
            _ => return None,
        })
    }

    /// Whether a window not given may stretch to how old the previous point may be: Victoria's
    /// `rollupFuncsCanAdjustWindow`, which has `rate` and `default_rollup` and not `increase`.
    pub fn adjusts_window(self) -> bool {
        matches!(self, Func::Rate | Func::Last)
    }

    pub fn is_counter(self) -> bool {
        matches!(self, Func::Increase | Func::Rate)
    }

    fn apply(self, w: &Window) -> f64 {
        let v = w.values;
        match self {
            Func::Increase => delta(w),
            Func::Rate => deriv_fast(w),
            Func::Last => v.last().copied().unwrap_or(NONE),
            Func::Avg if v.is_empty() => NONE,
            Func::Avg => v.iter().sum::<f64>() / v.len() as f64,
            Func::Min => v.iter().copied().reduce(f64::min).unwrap_or(NONE),
            Func::Max => v.iter().copied().reduce(f64::max).unwrap_or(NONE),
        }
    }
}

/// The index of the first time after `t`.
fn after(timestamps: &[i64], t: i64) -> usize {
    timestamps.partition_point(|&x| x <= t)
}

/// One stream rolled up at each evaluation time: Victoria's `rollupConfig.doInternal` for a
/// range query (`instant` false) or an instant one. `window_ms` 0 is no `[w]`: the window is then
/// the step, or, with `adjust_window`, how old the previous point may be if that is longer: a query
/// sets it for `rate` and an instant selector, as `Func::adjusts_window` says. Counter functions take
/// values with resets already removed.
pub fn rollup(func: Func, values: &[f64], timestamps: &[i64], times: &[i64], step_ms: i64, window_ms: i64, instant: bool, adjust_window: bool) -> Vec<f64> {
    rollup_planned(func, values, timestamps, &plan(timestamps, times, step_ms, window_ms, instant, adjust_window))
}

/// Where each evaluation time's window lies in a stream's points: its first point and the one
/// after its last, and whether the point before it is near enough to be its previous one, with
/// that point's time or the window's start less how old one may be. It depends on the times
/// alone, so one plan serves every series of points at those times: each bucket of a histogram.
pub struct Plan(Vec<(usize, usize, bool, i64)>);

pub fn plan(timestamps: &[i64], times: &[i64], step_ms: i64, window_ms: i64, instant: bool, adjust_window: bool) -> Plan {
    let max_prev = if instant { step_ms } else { max_prev_interval_ms(scrape_interval_ms(timestamps, step_ms)) };
    let window = if window_ms > 0 { window_ms } else if adjust_window { step_ms.max(max_prev) } else { step_ms };
    Plan(
        times
            .iter()
            .map(|&t_end| {
                let t_start = t_end - window;
                let i = after(timestamps, t_start);
                let j = after(timestamps, t_end).max(i);
                let prev_t = t_start - max_prev;
                let near = i > 0 && i < timestamps.len() && timestamps[i - 1] > prev_t;
                (i, j, near, if near { timestamps[i - 1] } else { prev_t })
            })
            .collect(),
    )
}

/// `rollup`, by a plan made for these points' times.
pub fn rollup_planned(func: Func, values: &[f64], timestamps: &[i64], plan: &Plan) -> Vec<f64> {
    plan.0
        .iter()
        .map(|&(i, j, near, prev_t)| {
            let prev = if near { values[i - 1] } else { NONE };
            let w = Window { prev, prev_t, values: &values[i..j], timestamps: &timestamps[i..j], real_prev: if i > 0 { values[i - 1] } else { NONE }, real_next: values.get(j).copied().unwrap_or(NONE) };
            func.apply(&w)
        })
        .collect()
}

// ---- From streams to an answer: groups, aggregation, `topk`, quantiles. ----

use std::collections::BTreeMap;

/// One stream's points, read in time order: its labels, and either values or a histogram.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    /// What a group may be made by: the point's labels as `label.k`, the resource's as
    /// `resource.k`, and the metric's name as `__name__`.
    pub keys: BTreeMap<String, String>,
    /// The source that sent it: which of a project's parts it is in.
    pub sender_id: infr_model::v2::Id128,
    pub source_id: u64,
    /// The unit its points are in, as sent: two streams of one name may be in seconds and
    /// milliseconds, and a quantile or a heatmap of both together is refused.
    pub unit: String,
    pub monotonic: bool,
    pub histogram: bool,
    pub times_ms: Vec<i64>,
    pub values: Vec<f64>,
    /// For a histogram: its bounds, and at each point the count in each bucket, one more than bounds.
    pub bounds: Vec<f64>,
    pub counts: Vec<Vec<u64>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agg {
    Sum,
    Max,
    Min,
    Avg,
    /// Every stream apart, with its full labels, as a bare selector.
    None,
}

impl Agg {
    pub fn parse(text: &str) -> Option<Agg> {
        Some(match text {
            "sum" => Agg::Sum,
            "max" => Agg::Max,
            "min" => Agg::Min,
            "avg" => Agg::Avg,
            "none" => Agg::None,
            _ => return None,
        })
    }

    fn combine(self, values: &[f64]) -> f64 {
        let present: Vec<f64> = values.iter().copied().filter(|v| !v.is_nan()).collect();
        if present.is_empty() {
            return NONE;
        }
        match self {
            Agg::Sum | Agg::None => present.iter().sum(),
            Agg::Max => present.iter().copied().fold(f64::MIN, f64::max),
            Agg::Min => present.iter().copied().fold(f64::MAX, f64::min),
            Agg::Avg => present.iter().sum::<f64>() / present.len() as f64,
        }
    }
}

/// What is asked of a set of streams.
#[derive(Clone, Debug)]
pub enum Ask {
    /// `fn` over each stream, then `agg` by group.
    Values(Func),
    /// A histogram's observations a second.
    CountRate,
    /// `histogram_quantile(q, sum by (le) (rate(x[window])))`, by group.
    Quantile(f64),
    /// What a heatmap reads: each bin's observations a second, added over the group, one series
    /// a bucket labelled `le`, in the order of the bounds with `+Inf` last.
    BucketRate,
}

#[derive(Clone, Debug)]
pub struct Question {
    pub ask: Ask,
    pub agg: Agg,
    pub by: Vec<String>,
    pub times_ms: Vec<i64>,
    pub step_ms: i64,
    pub window_ms: i64,
    /// The `k` largest series at each step; the rest are absent at that step.
    pub topk: Option<usize>,
    /// One evaluation time, `from = to`: Victoria's instant query, whose previous point may be
    /// no older than the step.
    pub instant: bool,
}

/// A histogram with more bounds than this is refused: each bound is a counter rated at every step.
pub const MAX_BOUNDS: usize = 200;
/// A heatmap reads at most this many buckets of a histogram, `+Inf` among them.
pub const MAX_BUCKETS: usize = 64;
/// At most this many values in one answer.
pub const MAX_CELLS: usize = 200_000;
/// At most this many bucket values one heatmap's question reads: streams × buckets × steps.
pub const MAX_BUCKET_WORK: usize = 2_000_000;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Series {
    pub labels: BTreeMap<String, String>,
    /// `None` where there is no answer.
    pub values: Vec<Option<f64>>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Refusal {
    pub labels: BTreeMap<String, String>,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Answer {
    pub series: Vec<Series>,
    pub refused: Vec<Refusal>,
}

fn group_of(stream: &Stream, by: &[String], agg: Agg) -> BTreeMap<String, String> {
    if agg == Agg::None {
        return stream.keys.clone();
    }
    by.iter().filter_map(|k| stream.keys.get(k).map(|v| (k.clone(), v.clone()))).collect()
}

/// One stream's values at each time, for `fn`. A counter's resets are removed first.
fn values_of(stream: &Stream, func: Func, q: &Question) -> Vec<f64> {
    let mut values = stream.values.clone();
    if func.is_counter() {
        remove_counter_resets(&mut values);
    }
    rollup(func, &values, &stream.times_ms, &q.times_ms, q.step_ms, q.window_ms, q.instant, func.adjusts_window())
}

/// A histogram stream as one counter per bound, cumulative through the overflow bucket, each
/// with its resets removed and its rate taken: `rate(x_bucket{le=…}[w])`.
fn bucket_rates(stream: &Stream, q: &Question) -> Vec<(f64, Vec<f64>)> {
    let mut les: Vec<f64> = stream.bounds.clone();
    les.push(f64::INFINITY);
    // Each point's count through each bound, its buckets added once, not once for each bound.
    let mut cumulative: Vec<Vec<f64>> = (0..les.len()).map(|_| Vec::with_capacity(stream.counts.len())).collect();
    for c in &stream.counts {
        let mut through = 0u64;
        for (b, at) in cumulative.iter_mut().enumerate() {
            through += c.get(b).copied().unwrap_or(0);
            at.push(through as f64);
        }
    }
    // The windows are the stream's times', the same for every bound.
    let plan = plan(&stream.times_ms, &q.times_ms, q.step_ms, q.window_ms, q.instant, true);
    les.into_iter()
        .zip(cumulative)
        .map(|(le, mut counts)| {
            remove_counter_resets(&mut counts);
            (le, rollup_planned(Func::Rate, &counts, &stream.times_ms, &plan))
        })
        .collect()
}

/// A histogram stream's count and each of its bins at every point, as counters whose resets are
/// removed together: a point where the count or any bin falls is a restart of the whole
/// histogram, so the count and every bin begin again there, and the bins still add up to the
/// count. A count that fell by less than an eighth is held, with every bin, as a counter's is.
/// A histogram with no buckets has one bin, `+Inf`, of its count. None when a point's buckets
/// are not one more than its bounds: its bins cannot be told.
fn histogram_counters(stream: &Stream) -> Option<(Vec<f64>, Vec<Vec<f64>>)> {
    let n = stream.bounds.len() + 1;
    let raw: Vec<Vec<f64>> = stream.counts.iter().zip(&stream.values).map(|(c, count)| match c.len() {
        len if len == n => Some(c.iter().map(|x| *x as f64).collect()),
        0 if n == 1 => Some(vec![*count]),
        _ => None,
    }).collect::<Option<_>>()?;
    let (mut count, mut bins) = (stream.values.clone(), raw.clone());
    let (mut fix, mut fixes) = (0.0, vec![0.0; n]);
    for i in 1..raw.len() {
        let (was, is) = (stream.values[i - 1], stream.values[i]);
        if is < was || raw[i].iter().zip(&raw[i - 1]).any(|(x, p)| x < p) {
            let held = is < was && (was - is) * 8.0 < was;
            fix += if held { was - is } else { was };
            for (b, f) in fixes.iter_mut().enumerate() {
                *f += if held { raw[i - 1][b] - raw[i][b] } else { raw[i - 1][b] };
            }
        }
        count[i] += fix;
        for (x, f) in bins[i].iter_mut().zip(&fixes) {
            *x += f;
        }
    }
    Some((count, (0..n).map(|b| bins.iter().map(|p| p[b]).collect()).collect()))
}

/// A histogram's count with its resets removed: with its bins', when they can be told.
fn histogram_count(stream: &Stream) -> Vec<f64> {
    histogram_counters(stream).map(|(count, _)| count).unwrap_or_else(|| {
        let mut counts = stream.values.clone();
        remove_counter_resets(&mut counts);
        counts
    })
}

/// A bucket's upper bound as a label: `0.1`, `1`, and `+Inf` for the overflow bucket.
fn le(bounds: &[f64], bin: usize) -> String {
    bounds.get(bin).map_or_else(|| "+Inf".to_string(), |b| b.to_string())
}

/// What a question would cost, counted from the streams read before any rate is made. Only a
/// heatmap's is counted here: each of its streams is rated bin by bin at every step. Refused past
/// either bound: the values the answer would hold (groups × buckets × steps), and the bucket
/// values read to make them (streams × buckets × steps).
pub fn preflight(streams: &[Stream], q: &Question) -> Result<(), String> {
    let steps = q.times_ms.len();
    if matches!(q.ask, Ask::BucketRate) {
        let read: Vec<&Stream> = streams.iter().filter(|s| s.histogram && s.bounds.len() < MAX_BUCKETS).collect();
        let work: usize = read.iter().map(|s| (s.bounds.len() + 1) * steps).sum();
        if work > MAX_BUCKET_WORK {
            return Err(format!("the question would read {work} bucket values: ask fewer steps or fewer series"));
        }
        let cells: usize = if q.agg == Agg::None {
            work
        } else {
            let mut groups: BTreeMap<BTreeMap<String, String>, usize> = BTreeMap::new();
            for s in &read {
                groups.entry(group_of(s, &q.by, q.agg)).or_insert(s.bounds.len() + 1);
            }
            groups.values().map(|buckets| buckets * steps).sum()
        };
        if cells > MAX_CELLS {
            return Err(format!("the answer would hold {cells} values, more than {MAX_CELLS}: group them with by, or ask fewer steps"));
        }
    }
    // Transient counters are made one stream at a time. Rates and heatmap bins may be
    // retained across members of a group. Charge both before allocating either.
    let mut kept = 0usize;
    let mut peak = 0usize;
    for s in streams {
        let bins = s.bounds.len() + 1;
        let points = s.counts.len();
        let matrix = bins.saturating_mul(points).saturating_mul(8);
        let rates = bins.saturating_mul(steps).saturating_mul(8);
        let (temporary, retained) = match q.ask {
            Ask::Quantile(_) if s.histogram && s.bounds.len() <= MAX_BOUNDS => (matrix, rates),
            Ask::BucketRate if s.histogram && bins <= MAX_BUCKETS => (matrix.saturating_mul(2) + points * 56, matrix + rates),
            Ask::CountRate if s.histogram && s.bounds.len() <= MAX_BOUNDS => (matrix.saturating_mul(3) + points * 56, steps * 8),
            Ask::Values(_) => (s.values.len() * 8, steps * 8),
            _ => continue,
        };
        peak = peak.max(temporary);
        kept = kept.saturating_add(retained + steps * 32);
    }
    if kept.saturating_add(peak) > 128 * 1024 * 1024 {
        return Err("the metric evaluation needs more than 128 MiB of workspace: ask a shorter window or fewer series".into());
    }
    Ok(())
}

/// Prometheus's interpolation over cumulative counts by upper bound, the last being `+Inf`.
pub fn histogram_quantile(q: f64, buckets: &[(f64, f64)]) -> f64 {
    let Some(&(_, total)) = buckets.last() else { return NONE };
    if total.is_nan() || total <= 0.0 || q.is_nan() {
        return NONE;
    }
    if q < 0.0 {
        return f64::NEG_INFINITY;
    }
    if q > 1.0 {
        return f64::INFINITY;
    }
    let rank = q * total;
    let Some(i) = buckets.iter().position(|(_, c)| *c >= rank) else { return NONE };
    if i == buckets.len() - 1 {
        // In the overflow bucket: the highest finite bound.
        return buckets.len().checked_sub(2).map_or(NONE, |j| buckets[j].0);
    }
    let (upper, count) = buckets[i];
    let (lower, below) = if i == 0 {
        if upper <= 0.0 {
            return upper;
        }
        (0.0, 0.0)
    } else {
        buckets[i - 1]
    };
    lower + (upper - lower) * (rank - below) / (count - below)
}

/// Streams by group, in the order of their labels. With `agg=none` every stream is a group of its
/// own, even beside another with the same labels: two senders' streams are never one.
struct Groups<T> {
    apart: bool,
    groups: Vec<(BTreeMap<String, String>, Vec<T>)>,
    at: BTreeMap<BTreeMap<String, String>, usize>,
}

impl<T> Groups<T> {
    fn new(agg: Agg) -> Groups<T> {
        Groups { apart: agg == Agg::None, groups: Vec::new(), at: BTreeMap::new() }
    }

    fn add(&mut self, labels: BTreeMap<String, String>, member: T) {
        match self.at.get(&labels) {
            Some(&i) if !self.apart => self.groups[i].1.push(member),
            _ => {
                self.at.insert(labels.clone(), self.groups.len());
                self.groups.push((labels, vec![member]));
            }
        }
    }

    fn into_sorted(mut self) -> Vec<(BTreeMap<String, String>, Vec<T>)> {
        self.groups.sort_by(|a, b| a.0.cmp(&b.0));
        self.groups
    }
}

/// Why a group of histograms in more than one unit is refused, naming them: `what` of them
/// together would add seconds to milliseconds. None when they are in one.
fn two_units<'a>(units: impl Iterator<Item = &'a str>, what: &str) -> Option<String> {
    let units: std::collections::BTreeSet<&str> = units.collect();
    if units.len() < 2 {
        return None;
    }
    let named: Vec<String> = units.iter().map(|u| if u.is_empty() { "no unit".to_string() } else { format!("{u:?}") }).collect();
    Some(format!("the group's histograms are in {} units, {}: {what} of them together would mix them; group them by a label that keeps them apart, or ask one unit", named.len(), named.join(" and ")))
}

/// Validate all members before computing any value for the group.
fn group_refusal(members: &[&Stream], ask: &Ask) -> Option<String> {
    match ask {
        Ask::Values(func) => {
            if members.iter().any(|s| s.histogram) {
                return Some("a histogram is asked for its count_rate or a quantile".into());
            }
            if func.is_counter() && members.iter().any(|s| !s.monotonic) {
                return Some("rate and increase are for counters; this series may go down".into());
            }
        }
        Ask::CountRate | Ask::Quantile(_) | Ask::BucketRate => {
            if members.iter().any(|s| !s.histogram) {
                return Some("the group includes a series that is not a histogram".into());
            }
            if !matches!(ask, Ask::CountRate) {
                let what = if matches!(ask, Ask::BucketRate) { "a heatmap" } else { "a quantile" };
                if let Some(why) = two_units(members.iter().map(|s| s.unit.as_str()), what) {
                    return Some(why);
                }
            }
            for s in members {
                if matches!(ask, Ask::BucketRate) && s.bounds.len() >= MAX_BUCKETS {
                    return Some(format!("the histogram has {} buckets with +Inf, and a heatmap reads at most {MAX_BUCKETS} buckets", s.bounds.len() + 1));
                }
                if s.bounds.len() > MAX_BOUNDS {
                    return Some(format!("the histogram has {} bounds, more than {MAX_BOUNDS} this answers", s.bounds.len()));
                }
            }
            if !matches!(ask, Ask::CountRate) && members.windows(2).any(|w| w[0].bounds != w[1].bounds) {
                return Some("the group's histograms have different bounds".into());
            }
        }
    }
    None
}

/// Answers a question over streams already read and filtered.
pub fn answer(streams: &[Stream], q: &Question) -> Answer {
    let n = q.times_ms.len();
    let mut out = Answer::default();
    let mut groups: Groups<Vec<f64>> = Groups::new(q.agg);
    let mut ordered: Option<Vec<(BTreeMap<String, String>, Vec<f64>)>> = None;
    let mut by_group = Groups::new(q.agg);
    for s in streams {
        by_group.add(group_of(s, &q.by, q.agg), s);
    }
    for (labels, members) in by_group.into_sorted() {
        if let Some(why) = group_refusal(&members, &q.ask) {
            out.refused.push(Refusal { labels, why });
            continue;
        }
        match &q.ask {
            Ask::Values(func) => {
                for s in members {
                    groups.add(labels.clone(), values_of(s, *func, q));
                }
            }
            Ask::CountRate => {
                for s in members {
                    groups.add(labels.clone(), rollup(Func::Rate, &histogram_count(s), &s.times_ms, &q.times_ms, q.step_ms, q.window_ms, q.instant, true));
                }
            }
            Ask::Quantile(phi) => {
                let rates: Vec<Vec<(f64, Vec<f64>)>> = members.iter().map(|s| bucket_rates(s, q)).collect();
                let values = (0..n)
                    .map(|t| {
                        let buckets: Vec<(f64, f64)> = (0..rates[0].len()).map(|b| (rates[0][b].0, Agg::Sum.combine(&rates.iter().map(|r| r[b].1[t]).collect::<Vec<_>>()))).collect();
                        histogram_quantile(*phi, &buckets)
                    })
                    .collect();
                groups.add(labels, values);
            }
            Ask::BucketRate => {
                let Some(members) = members.into_iter().map(|s| histogram_counters(s).map(|(_, bins)| (s, bins))).collect::<Option<Vec<_>>>() else {
                    out.refused.push(Refusal { labels, why: "the histogram's points do not each give one count a bucket, so its bins cannot be told".into() });
                    continue;
                };
                let buckets = ordered.get_or_insert_with(Vec::new);
                // Each member's windows, the same for every bin.
                let plans: Vec<Plan> = members.iter().map(|(s, _)| plan(&s.times_ms, &q.times_ms, q.step_ms, q.window_ms, q.instant, true)).collect();
                for bin in 0..=members[0].0.bounds.len() {
                    // The observations a second that fell in that bin alone, never below zero.
                    let rates: Vec<Vec<f64>> = members.iter().zip(&plans).map(|((s, bins), plan)| rollup_planned(Func::Rate, &bins[bin], &s.times_ms, plan)).collect();
                    let mut labelled = labels.clone();
                    labelled.insert("le".into(), le(&members[0].0.bounds, bin));
                    buckets.push((labelled, (0..n).map(|t| Agg::Sum.combine(&rates.iter().map(|r| r[t]).collect::<Vec<_>>())).collect()));
                }
            }
        }
    }
    let combine = if matches!(q.ask, Ask::Quantile(_)) { Agg::Sum } else { q.agg };
    let mut series: Vec<(BTreeMap<String, String>, Vec<f64>)> = match ordered {
        Some(series) => series,
        None => groups.into_sorted().into_iter().map(|(labels, members)| (labels, (0..n).map(|t| combine.combine(&members.iter().map(|m| m[t]).collect::<Vec<_>>())).collect())).collect(),
    };
    if let Some(k) = q.topk {
        // As PromQL's topk: at each step, the k largest; the others have no value there.
        for t in 0..n {
            let mut ranked: Vec<usize> = (0..series.len()).filter(|&i| !series[i].1[t].is_nan()).collect();
            ranked.sort_by(|&a, &b| series[b].1[t].total_cmp(&series[a].1[t]));
            for &i in ranked.iter().skip(k) {
                series[i].1[t] = NONE;
            }
        }
        series.retain(|(_, v)| v.iter().any(|x| !x.is_nan()));
    }
    out.series = series.into_iter().map(|(labels, values)| Series { labels, values: values.into_iter().map(|v| (!v.is_nan()).then_some(v)).collect() }).collect();
    out
}
