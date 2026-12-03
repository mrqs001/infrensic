//! Rates and gauges as a chart wants them, computed when asked from the counters as read.
//!
//! A counter is differenced between consecutive samples of one subject, on the boot clock and
//! within one boot, before anything is put in a bucket. A difference that is negative was a
//! reset, and one across a gap longer than three intervals is not a rate of anything: both are
//! dropped, and what they would have covered is a gap. Each difference is spread over the
//! buckets its time covers, so a bucket's rate is weighted by the time it has, and one that
//! crosses the window's end over its time before the end. A count, like
//! out-of-memory kills, is added up, never averaged. A gauge is averaged, and a limit keeps its
//! last value, marked where it changed.

use crate::store::SampleRow;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Shown per second.
    Counter,
    /// Shown as how many in each bucket.
    Count,
    /// Shown as it is, averaged over a bucket.
    Gauge,
    /// Shown as its last value in a bucket, which is marked where it changed.
    Limit,
}

/// What a metric is, by its name.
pub fn kind(metric: &str) -> Kind {
    match metric {
        "oom_kills" => Kind::Count,
        "memory_limit_bytes" | "memory_effective_limit_bytes" | "cpu_limit_cores" | "cpus" | "file_descriptors_max" | "memory_total_bytes" | "swap_total_bytes" | "size_bytes" | "inodes" => Kind::Limit,
        m if m.ends_with("_seconds") || m.ends_with("_periods") => Kind::Counter,
        "reads" | "writes" | "read_bytes" | "write_bytes" | "tcp_retransmitted_segments" | "tcp_sent_segments" | "tcp_received_errors" => Kind::Counter,
        m if m.starts_with("rx_") || m.starts_with("tx_") => Kind::Counter,
        _ => Kind::Gauge,
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Point {
    /// The bucket's start, on the wall clock.
    pub t: u64,
    /// None: nothing known for this bucket, a gap.
    pub value: Option<f64>,
    /// How much of the bucket the value covers, 0 to 1. Below 1, part of it is a gap.
    pub covered: f64,
    /// A limit that changed inside the bucket.
    pub changed: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Series {
    pub metric: String,
    pub points: Vec<Point>,
    /// A counter with one reading in reach and nothing before it: a rate needs a second.
    pub waiting: bool,
}

/// The window cut into at most `max` buckets of at least one interval each.
pub fn buckets(from: u64, to: u64, interval_ns: u64, max: usize) -> (u64, usize) {
    let span = to.saturating_sub(from).max(1);
    let n = (span.div_ceil(interval_ns.max(1)) as usize).clamp(1, max.max(1));
    (span.div_ceil(n as u64), n)
}

/// One metric of one subject: its rows in time order, the window's, the one just before it and
/// the one just after it.
pub fn series(metric: &str, rows: &[&SampleRow], from: u64, to: u64, interval_ns: u64, max: usize) -> Series {
    let (width, n) = buckets(from, to, interval_ns, max);
    series_on(metric, rows, from, width, n, interval_ns, to)
}

/// The same on a grid given: `n` buckets of `width` from `from`, of samples read every
/// `interval_ns`, for a window that ends at `end`. Every chart of one answer is on one grid. A
/// counter's difference that crosses the end has its share of the time before it, as one that
/// crosses a bucket's edge has in each bucket. Nothing read after the end is a reading in the
/// window.
pub fn series_on(metric: &str, rows: &[&SampleRow], from: u64, width: u64, n: usize, interval_ns: u64, end: u64) -> Series {
    series_on_stepped(metric, rows, from, width, n, interval_ns, end, None)
}

/// Like [`series_on`], with an optional SQL downsampling step (`sample_step_ns`).
/// When rows were grouped into `sample_step_ns` buckets with `(first, last)` endpoints,
/// an intra-bucket counter pair can legitimately span up to `sample_step_ns`, and each
/// gauge reading represents up to `sample_step_ns` of coverage rather than a single raw tick.
#[allow(clippy::too_many_arguments)]
pub fn series_on_stepped(metric: &str, rows: &[&SampleRow], from: u64, width: u64, n: usize, interval_ns: u64, end: u64, sample_step_ns: Option<u64>) -> Series {
    let mut points: Vec<Point> = (0..n).map(|i| Point { t: from + i as u64 * width, value: None, covered: 0.0, changed: false }).collect();
    // The last bucket holds its own end, as the page reads V there: a reading at the window's
    // end, where a following page's V is its hosts' newest reading, is that bucket's.
    let bucket_of = |t: u64| -> Option<usize> { (t >= from && t <= from + width * n as u64 && t <= end).then(|| (((t - from) / width) as usize).min(n.saturating_sub(1))) };
    let max_gap = match sample_step_ns {
        Some(step) => step.saturating_add(3 * interval_ns),
        None => 3 * interval_ns,
    };
    let eff_interval = sample_step_ns.map_or(interval_ns, |s| interval_ns.max(s));
    let mut waiting = false;
    match kind(metric) {
        k @ (Kind::Counter | Kind::Count) => {
            // Per bucket: the amount, and the time it was measured over.
            let mut amount = vec![0.0f64; n];
            let mut time = vec![0u64; n];
            let mut pairs = 0;
            for w in rows.windows(2) {
                let (a, b) = (w[0], w[1]);
                if a.boot_id != b.boot_id || b.boot_ns <= a.boot_ns {
                    continue;
                }
                let dt = b.boot_ns - a.boot_ns;
                let dv = b.value - a.value;
                if dt > max_gap || dv < 0.0 {
                    continue;
                }
                pairs += 1;
                if k == Kind::Count {
                    // A count happened somewhere in the interval, which ends at the later sample:
                    // it goes to the bucket the interval ends in, not the one that starts there.
                    // An interval that ends after the window may have counted after it.
                    if b.wall_ns <= end
                        && let Some(i) = bucket_of(b.wall_ns.saturating_sub(1))
                    {
                        amount[i] += dv;
                        time[i] += dt.min(width);
                    }
                    continue;
                }
                // The time the difference covers, on the wall clock, ends at the later sample:
                // in the window, at the window's end.
                let (start, stop) = (b.wall_ns.saturating_sub(dt), b.wall_ns.min(end));
                for i in 0..n {
                    let (lo, hi) = (from + i as u64 * width, from + (i as u64 + 1) * width);
                    let overlap = stop.min(hi).saturating_sub(start.max(lo));
                    if overlap > 0 {
                        amount[i] += dv * overlap as f64 / dt as f64;
                        time[i] += overlap;
                    }
                }
            }
            waiting = pairs == 0 && !rows.is_empty();
            for (i, p) in points.iter_mut().enumerate() {
                if time[i] == 0 {
                    continue;
                }
                p.covered = (time[i] as f64 / width as f64).min(1.0);
                p.value = Some(if k == Kind::Count { amount[i] } else { amount[i] / (time[i] as f64 / 1e9) });
            }
        }
        Kind::Gauge => {
            let mut sum = vec![0.0f64; n];
            let mut count = vec![0u32; n];
            for r in rows {
                if let Some(i) = bucket_of(r.wall_ns) {
                    sum[i] += r.value;
                    count[i] += 1;
                }
            }
            for (i, p) in points.iter_mut().enumerate() {
                if count[i] > 0 {
                    p.value = Some(sum[i] / f64::from(count[i]));
                    p.covered = (f64::from(count[i]) * eff_interval as f64 / width as f64).min(1.0);
                }
            }
        }
        Kind::Limit => {
            for r in rows {
                if let Some(i) = bucket_of(r.wall_ns) {
                    let p = &mut points[i];
                    p.changed |= p.value.is_some_and(|v| v != r.value);
                    p.value = Some(r.value);
                    p.covered = 1.0;
                }
            }
        }
    }
    Series { metric: metric.to_string(), points, waiting }
}
