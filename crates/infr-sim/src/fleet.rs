//! The fleet at the time origin: hosts, services, instances, the service graph, metric series
//! and log templates. Churn after the origin belongs to the generator.

use std::collections::BTreeSet;

use infr_model::{EntityId, EntityKind, host_key, instance_key, service_key};
use sha2::{Digest, Sha256};

use crate::profile::Profile;
use crate::rng::{Rng, Zipf};

pub const REGIONS: [&str; 3] = ["eu-west-1", "eu-west-3", "us-east-1"];
pub const VERSIONS: [&str; 2] = ["1.4.1", "1.4.2"];
pub const TIERS: [&str; 2] = ["gold", "silver"];
/// Upper bounds of the request-duration histogram, in milliseconds. The last is +Inf.
pub const BUCKET_BOUNDS_MS: [f64; 10] = [5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, f64::INFINITY];
pub const HISTOGRAM_METRIC: &str = "http.server.duration.bucket";
const SCOPE: &str = "sim";

const GAUGES: [&str; 6] = ["cpu.utilization", "memory.rss", "fs.used", "net.rx.rate", "threads", "queue.depth"];
const COUNTERS: [&str; 4] = ["requests.total", "errors.total", "net.tx.bytes", "gc.pauses.total"];
const VERBS: [&str; 8] = ["connect", "read", "write", "commit", "flush", "evict", "retry", "accept"];
const NOUNS: [&str; 8] = ["session", "segment", "queue", "replica", "cache", "shard", "lease", "batch"];
const PARAM_KINDS: [&str; 5] = ["<int>", "<ip>", "<uuid>", "<path>", "<duration>"];

#[derive(Clone, Debug, PartialEq)]
pub struct Host {
    pub id: EntityId,
    pub name: String,
    pub region: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub id: EntityId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    pub id: EntityId,
    /// Index into `Fleet::hosts`.
    pub host: usize,
    /// Index into `Fleet::services`.
    pub service: usize,
    pub version: String,
    pub tier: &'static str,
    pub born_ns: i64,
    pub died_ns: Option<i64>,
}

/// A dependency between two services, by index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub client: usize,
    pub server: usize,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeriesKind {
    Gauge,
    Counter,
    /// One cumulative bucket of the request-duration histogram, with its upper bound in milliseconds.
    HistogramBucket { le: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub id: u64,
    pub metric: String,
    pub kind: SeriesKind,
    /// The instance the series belongs to.
    pub entity: EntityId,
    pub labels: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    pub id: u64,
    pub pattern: String,
    /// OpenTelemetry severity number.
    pub severity: u8,
    /// Share of log lines that use this template.
    pub weight: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fleet {
    pub hosts: Vec<Host>,
    pub services: Vec<Service>,
    pub instances: Vec<Instance>,
    pub edges: Vec<Edge>,
    pub series: Vec<Series>,
    pub templates: Vec<Template>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FleetStats {
    pub active_series: u64,
    /// Distinct values of the high-cardinality `endpoint` label.
    pub endpoint_values: u64,
    pub samples_per_s: f64,
    pub log_lines_per_s: f64,
    pub spans_per_s: f64,
}

pub fn le_label(le: f64) -> String {
    if le.is_infinite() { "+Inf".to_string() } else { format!("{le}") }
}

/// The series one instance owns, numbered from `next_id`. Used for the first fleet and for churn.
pub fn series_for_instance(
    instance: &Instance,
    plain: u32,
    endpoints: &[String],
    next_id: &mut u64,
    rng: &mut Rng,
) -> Vec<Series> {
    let mut out = Vec::with_capacity(plain as usize + endpoints.len() * BUCKET_BOUNDS_MS.len());
    let mut id = || {
        let v = *next_id;
        *next_id += 1;
        v
    };
    for n in 0..plain {
        let counter = rng.below(10) < 3;
        let names: &[&str] = if counter { &COUNTERS } else { &GAUGES };
        out.push(Series {
            id: id(),
            metric: names[n as usize % names.len()].to_string(),
            kind: if counter { SeriesKind::Counter } else { SeriesKind::Gauge },
            entity: instance.id,
            labels: vec![("slot".to_string(), n.to_string())],
        });
    }
    for endpoint in endpoints {
        for le in BUCKET_BOUNDS_MS {
            out.push(Series {
                id: id(),
                metric: HISTOGRAM_METRIC.to_string(),
                kind: SeriesKind::HistogramBucket { le },
                entity: instance.id,
                labels: vec![("endpoint".to_string(), endpoint.clone()), ("le".to_string(), le_label(le))],
            });
        }
    }
    out
}

impl Fleet {
    /// Builds the fleet as it stands at `start_ns`. Same profile, seed and origin, same fleet.
    pub fn generate(p: &Profile, seed: u64, start_ns: i64) -> Fleet {
        let mut rng = Rng::stream(seed ^ start_ns as u64, 1);

        let hosts: Vec<Host> = (0..p.hosts)
            .map(|i| {
                let name = format!("host-{i:05}");
                Host { id: EntityId::from_key(EntityKind::Host, &host_key(&format!("{SCOPE}-{seed}-{name}"))), name, region: rng.pick(&REGIONS) }
            })
            .collect();

        let services: Vec<Service> = (0..p.services)
            .map(|i| {
                let name = format!("svc-{i:03}");
                Service { id: EntityId::from_key(EntityKind::Service, &service_key(SCOPE, "-", &name)), name }
            })
            .collect();

        // Instances go round the services, so every service has some on many hosts.
        let mut instances = Vec::with_capacity((p.hosts * p.instances_per_host) as usize);
        for (h, host) in hosts.iter().enumerate() {
            for slot in 0..p.instances_per_host {
                let n = h as u32 * p.instances_per_host + slot;
                instances.push(Instance {
                    id: EntityId::from_key(
                        EntityKind::Instance,
                        &instance_key(&format!("{SCOPE}-{seed}-{}", host.name), "boot-0", 1000 + slot, start_ns as u64),
                    ),
                    host: h,
                    service: (n % p.services) as usize,
                    version: rng.pick(&VERSIONS).to_string(),
                    tier: rng.pick(&TIERS),
                    born_ns: start_ns,
                    died_ns: None,
                });
            }
        }

        // A layered graph: a service only calls services in the next layer, so there is no cycle.
        let layers = 4.min(p.services as usize).max(1);
        let layer_of = |s: usize| s * layers / p.services as usize;
        let mut edges = BTreeSet::new();
        for client in 0..p.services as usize {
            let next: Vec<usize> = (0..p.services as usize).filter(|s| layer_of(*s) == layer_of(client) + 1).collect();
            if next.is_empty() {
                continue;
            }
            for _ in 0..1 + rng.below(3) {
                edges.insert(Edge { client, server: *rng.pick(&next), port: 80 });
            }
        }
        // No service is left out of the graph: one with no caller gets one from the layer above.
        for server in 0..p.services as usize {
            if layer_of(server) > 0 && !edges.iter().any(|e| e.server == server) {
                let above: Vec<usize> = (0..p.services as usize).filter(|s| layer_of(*s) + 1 == layer_of(server)).collect();
                edges.insert(Edge { client: *rng.pick(&above), server, port: 80 });
            }
        }

        // Five percent of each host's series are histogram buckets, ten per endpoint.
        let bucket_series = p.series_per_host / 20 / BUCKET_BOUNDS_MS.len() as u32 * BUCKET_BOUNDS_MS.len() as u32;
        let endpoints_per_host = bucket_series / BUCKET_BOUNDS_MS.len() as u32;
        let plain_per_host = p.series_per_host - bucket_series;
        let endpoint_pool = (p.hosts * endpoints_per_host / 4).max(endpoints_per_host).max(1) as usize;
        let popularity = Zipf::new(endpoint_pool, 1.1);
        let mut series = Vec::with_capacity((p.hosts * p.series_per_host) as usize);
        let mut next_id = 1u64;
        for h in 0..hosts.len() {
            let on_host: Vec<&Instance> = instances.iter().skip(h * p.instances_per_host as usize).take(p.instances_per_host as usize).collect();
            for (slot, instance) in on_host.iter().enumerate() {
                let share = |total: u32| total / p.instances_per_host + u32::from((slot as u32) < total % p.instances_per_host);
                let mut endpoints = BTreeSet::new();
                while endpoints.len() < share(endpoints_per_host) as usize {
                    endpoints.insert(format!("/api/v1/resource/{:05}", popularity.sample(&mut rng)));
                }
                let endpoints: Vec<String> = endpoints.into_iter().collect();
                series.extend(series_for_instance(instance, share(plain_per_host), &endpoints, &mut next_id, &mut rng));
            }
        }

        let weights = Zipf::new(p.templates as usize, 1.1).weights();
        let templates = (0..p.templates as usize)
            .map(|i| {
                let mut pattern = format!("{} {}", rng.pick(&VERBS), rng.pick(&NOUNS));
                for n in 0..2 + rng.below(5) {
                    pattern.push_str(&format!(" f{n}={}", rng.pick(&PARAM_KINDS)));
                }
                let severity = match rng.below(100) {
                    0..=69 => 9,   // info
                    70..=89 => 13, // warn
                    _ => 17,       // error
                };
                Template { id: i as u64 + 1, pattern, severity, weight: weights[i] }
            })
            .collect();

        Fleet { hosts, services, instances, edges: edges.into_iter().collect(), series, templates }
    }

    /// Indexes of the instances of `service` that are alive at `at_ns`.
    pub fn live_instances(&self, service: usize, at_ns: i64) -> Vec<usize> {
        self.instances
            .iter()
            .enumerate()
            .filter(|(_, i)| i.service == service && i.born_ns <= at_ns && i.died_ns.is_none_or(|d| d > at_ns))
            .map(|(n, _)| n)
            .collect()
    }

    /// A fingerprint of the whole fleet, for checking that two runs used the same one.
    pub fn digest(&self) -> String {
        let mut h = Sha256::new();
        for x in &self.hosts {
            h.update(format!("H{} {} {}\n", x.id, x.name, x.region));
        }
        for x in &self.services {
            h.update(format!("S{} {}\n", x.id, x.name));
        }
        for x in &self.instances {
            h.update(format!("I{} {} {} {} {} {} {:?}\n", x.id, x.host, x.service, x.version, x.tier, x.born_ns, x.died_ns));
        }
        for x in &self.edges {
            h.update(format!("E{} {} {}\n", x.client, x.server, x.port));
        }
        for x in &self.series {
            h.update(format!("M{} {} {:?} {} {:?}\n", x.id, x.metric, x.kind, x.entity, x.labels));
        }
        for x in &self.templates {
            h.update(format!("T{} {} {} {}\n", x.id, x.pattern, x.severity, x.weight));
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}

pub fn stats(f: &Fleet, p: &Profile) -> FleetStats {
    let endpoints: BTreeSet<&str> =
        f.series.iter().flat_map(|s| s.labels.iter()).filter(|(k, _)| k == "endpoint").map(|(_, v)| v.as_str()).collect();
    FleetStats {
        active_series: f.series.len() as u64,
        endpoint_values: endpoints.len() as u64,
        samples_per_s: f.series.len() as f64 / f64::from(p.scrape_s),
        log_lines_per_s: f64::from(p.hosts) * p.full_log_lines_per_host_s,
        spans_per_s: f64::from(p.hosts) * p.spans_per_host_s,
    }
}
