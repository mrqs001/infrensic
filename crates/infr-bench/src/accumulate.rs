//! Expected answers computed while the data streams past, for data sets too big to keep.
//!
//! The reference in `infr-sim` answers from every row held in memory. A day of the small profile
//! is billions of rows, so here the rows are seen once, as they are loaded. The few a fixed-answer
//! class reads are kept and handed to the same reference functions. The classes that read whole
//! probe windows are summed up on the way past. A test holds both ways to exact agreement.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use infr_sim::fleet::BUCKET_BOUNDS_MS;
use infr_sim::reference::bucket_quantile;
use infr_sim::{Batch, FaultPlan, Generator, RowStore, SeriesKind};

use crate::query::{ProbeAnswers, QuantileAnswer, Truth, Windows, probe_windows};

const S: i64 = 1_000_000_000;
const MINUTE: i64 = 60 * S;
/// Histogram samples are followed from this long before a probe window, so the first sample
/// inside the window has the one before it to rise from. It has to exceed the scrape interval.
const LOOKBACK: i64 = MINUTE;

/// What is known about one histogram series.
struct BucketSeries {
    entity: u64,
    bucket: usize,
    endpoint: u32,
}

#[derive(Default)]
struct Probe {
    label: &'static str,
    from_ns: i64,
    to_ns: i64,
    /// Growth per service, minute and bucket. A bucket is listed once it has a sample in the minute.
    growth: BTreeMap<(String, i64), [Option<f64>; BUCKET_BOUNDS_MS.len()]>,
    /// Span durations and failures per service and minute.
    spans: BTreeMap<(String, i64), (Vec<u64>, u64)>,
    /// Samples per endpoint.
    samples: HashMap<u32, u64>,
}

pub struct Accumulator {
    tenant: String,
    plan: FaultPlan,
    start_ns: i64,
    end_ns: i64,
    windows: Windows,
    correlated_series: BTreeSet<u64>,
    /// The rows the fixed-answer classes read, and nothing else.
    kept: RowStore,
    probes: Vec<Probe>,
    buckets: HashMap<u64, BucketSeries>,
    endpoints: Vec<String>,
    endpoint_ids: HashMap<String, u32>,
    service_of: HashMap<u64, String>,
    /// The last value of each histogram series seen inside or just before a probe window.
    last_value: HashMap<u64, f64>,
}

impl Accumulator {
    pub fn new(tenant: &str, generator: &Generator, start_ns: i64, end_ns: i64) -> Accumulator {
        let plan = generator.plan().clone();
        let probes = probe_windows(&plan, start_ns, end_ns).into_iter().map(|(label, from_ns, to_ns)| Probe { label, from_ns, to_ns, ..Probe::default() }).collect();
        let mut correlated_series: BTreeSet<u64> = plan.candidate_pool.iter().copied().collect();
        correlated_series.insert(plan.anomaly_series);
        Accumulator {
            tenant: tenant.to_string(),
            windows: Windows::of(&plan, end_ns),
            plan,
            start_ns,
            end_ns,
            correlated_series,
            kept: RowStore::default(),
            probes,
            buckets: HashMap::new(),
            endpoints: Vec::new(),
            endpoint_ids: HashMap::new(),
            service_of: HashMap::new(),
            last_value: HashMap::new(),
        }
    }

    /// Rows held in memory right now, of everything pushed so far.
    pub fn rows_kept(&self) -> usize {
        let k = &self.kept;
        k.samples.len() + k.pattern_counts.len() + k.spans.len() + k.changes.len() + k.edge_events.len() + k.entity_events.len()
    }

    /// Takes note of one batch. Batches have to arrive in the order the generator emits them:
    /// a series and its instance are announced before their first sample.
    pub fn push(&mut self, batch: &Batch) {
        match batch {
            Batch::Series(rows) => {
                for series in rows {
                    let SeriesKind::HistogramBucket { le } = series.kind else { continue };
                    let Some(bucket) = BUCKET_BOUNDS_MS.iter().position(|b| *b == le) else { continue };
                    let name = series.labels.iter().find(|(k, _)| k == "endpoint").map_or("", |(_, v)| v.as_str());
                    let endpoint = match self.endpoint_ids.get(name) {
                        Some(id) => *id,
                        None => {
                            self.endpoints.push(name.to_string());
                            self.endpoint_ids.insert(name.to_string(), self.endpoints.len() as u32 - 1);
                            self.endpoints.len() as u32 - 1
                        }
                    };
                    self.buckets.insert(series.id, BucketSeries { entity: series.entity.0, bucket, endpoint });
                }
            }
            Batch::EntityEvents(rows) => {
                for event in rows {
                    self.service_of.insert(event.entity_id, event.name.clone());
                }
                self.kept.push(batch);
            }
            Batch::Changes(_) | Batch::EdgeEvents(_) => self.kept.push(batch),
            Batch::PatternCounts(rows) => {
                let (service, from, to) = &self.windows.pattern;
                self.kept.pattern_counts.extend(rows.iter().filter(|r| r.service == *service && *from <= r.minute_s * S && r.minute_s * S < *to).cloned());
            }
            Batch::Spans(rows) => {
                let (service, from, to) = &self.windows.lift;
                for span in rows {
                    if span.service == *service && *from <= span.ts_ns && span.ts_ns < *to {
                        self.kept.spans.push(span.clone());
                    }
                    for probe in self.probes.iter_mut().filter(|p| p.from_ns <= span.ts_ns && span.ts_ns < p.to_ns) {
                        let slot = probe.spans.entry((span.service.clone(), span.ts_ns.div_euclid(MINUTE))).or_default();
                        slot.0.push(span.duration_ns);
                        slot.1 += u64::from(span.error);
                    }
                }
            }
            Batch::Samples(rows) => {
                let (from, to) = self.windows.correlated;
                for sample in rows {
                    let ns = sample.ts_ms * 1_000_000;
                    if from <= ns && ns < to && self.correlated_series.contains(&sample.series_id) {
                        self.kept.samples.push(sample.clone());
                    }
                    // Most samples fall outside every probe window, and are done with here.
                    if !self.probes.iter().any(|p| p.from_ns - LOOKBACK <= ns && ns < p.to_ns) {
                        continue;
                    }
                    let Some(series) = self.buckets.get(&sample.series_id) else { continue };
                    let rise = match self.last_value.insert(sample.series_id, sample.value) {
                        Some(before) if before <= sample.value => sample.value - before,
                        Some(_) => sample.value, // the counter restarted
                        None => 0.0,             // nothing says when these were counted
                    };
                    for probe in self.probes.iter_mut().filter(|p| p.from_ns <= ns && ns < p.to_ns) {
                        *probe.samples.entry(series.endpoint).or_default() += 1;
                        if let Some(service) = self.service_of.get(&series.entity) {
                            let slot = probe.growth.entry((service.clone(), ns.div_euclid(MINUTE))).or_default();
                            *slot[series.bucket].get_or_insert(0.0) += rise;
                        }
                    }
                }
                // Outside every window nothing is followed, so a value from one window can never
                // be taken for the predecessor of a sample in a later one.
                if let Some(last) = rows.last()
                    && !self.probes.iter().any(|p| p.from_ns - LOOKBACK <= last.ts_ms * 1_000_000 && last.ts_ms * 1_000_000 < p.to_ns)
                {
                    self.last_value.clear();
                }
            }
            Batch::Templates(_) | Batch::Logs(_) | Batch::Flows(_) => {}
        }
    }

    pub fn finish(self) -> Truth {
        let mut probes: HashMap<&str, Probe> = self.probes.into_iter().map(|p| (p.label, p)).collect();
        let endpoints = &self.endpoints;
        Truth::assemble(&self.tenant, &self.plan, &self.kept, self.start_ns, self.end_ns, |label, _, _| {
            let Some(probe) = probes.remove(label) else { return ProbeAnswers::default() };
            let metric_quantiles = probe
                .growth
                .into_iter()
                .map(|((service, minute), buckets)| {
                    let cumulative: Vec<(f64, f64)> = buckets.iter().enumerate().filter_map(|(i, grown)| grown.map(|g| (BUCKET_BOUNDS_MS[i], g))).collect();
                    let q = |p: f64| bucket_quantile(p, &cumulative);
                    QuantileAnswer { service, minute_s: minute * 60, p50: q(0.50), p95: q(0.95), p99: q(0.99), error_rate: 0.0 }
                })
                .collect();
            let span_quantiles = probe
                .spans
                .into_iter()
                .map(|((service, minute), (mut durations, failed))| {
                    durations.sort_unstable();
                    let n = durations.len();
                    let at = |p: f64| durations[((p * n as f64).ceil() as usize).clamp(1, n) - 1] as f64 / 1e6;
                    QuantileAnswer { service, minute_s: minute * 60, p50: at(0.50), p95: at(0.95), p99: at(0.99), error_rate: failed as f64 / n as f64 }
                })
                .collect();
            let mut top_endpoints: Vec<(String, u64)> = probe.samples.into_iter().map(|(id, n)| (endpoints[id as usize].clone(), n)).collect();
            top_endpoints.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            top_endpoints.truncate(100);
            ProbeAnswers { metric_quantiles, span_quantiles, top_endpoints }
        })
    }
}
