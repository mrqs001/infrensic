//! Generates every signal for any time range. A row depends only on the seed and on time, so
//! two ranges produce the same rows whether they are generated in one call or in several.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use infr_model::{EntityId, EntityKind, instance_key};

use crate::faults::*;
use crate::fleet::{BUCKET_BOUNDS_MS, Edge, Fleet, Host, Instance, Series, SeriesKind, Service, TIERS, Template, VERSIONS};
use crate::profile::Profile;
use crate::rng::{Zipf, mix, unit};
use crate::rows::*;

const S: i64 = 1_000_000_000;
const MINUTE: i64 = 60 * S;
const DAY: i64 = 86_400 * S;
/// How far past the backfill the churn and recurrence schedules are laid out.
const LIVE_HORIZON: i64 = 6 * 3_600 * S;
/// Rows of pattern counts and of flows per host per minute.
const PATTERN_ROWS: u64 = 40;
const FLOW_ROWS: u64 = 10;
/// Routine log lines per host per minute that the pattern counts stand for.
const ROUTINE_LINES_PER_MINUTE: f64 = 6_000.0;
/// Share of requests at or below each histogram bound.
const BUCKET_SHARE: [f64; 10] = [0.05, 0.15, 0.40, 0.65, 0.82, 0.93, 0.97, 0.99, 0.998, 1.0];
const SKEW_REGION: &str = "eu-west-3";
const SKEW_VERSION: &str = "1.4.2";

/// One process incarnation in a slot, with the series it owns.
struct Life {
    instance: Instance,
    series: Vec<Series>,
}

/// A place on a host where an instance of one service runs. Churn replaces the occupant.
struct Slot {
    host: usize,
    service: usize,
    lives: Vec<Life>,
}

impl Slot {
    fn life_at(&self, ns: i64) -> &Life {
        self.lives.iter().rev().find(|l| l.instance.born_ns <= ns).unwrap_or(&self.lives[0])
    }
}

/// A plateau during which a series is multiplied.
struct Plateau {
    from_ns: i64,
    to_ns: i64,
    factor: f64,
}

pub struct Generator {
    profile: Profile,
    seed: u64,
    start_ns: i64,
    hosts: Vec<Host>,
    services: Vec<Service>,
    edges: Vec<Edge>,
    templates: Vec<Template>,
    template_draw: Zipf,
    slots: Vec<Slot>,
    /// Slots of each service, for picking a peer instance.
    service_slots: Vec<Vec<usize>>,
    /// Fault sets: the backfill one first, then one per recurrence.
    plans: Vec<FaultPlan>,
    plateaus: HashMap<u64, Vec<Plateau>>,
    reset_group: BTreeSet<u64>,
    needle_ns: i64,
}

fn hex32(a: u64, b: u64) -> String {
    format!("{a:016x}{b:016x}")
}

/// Fills a template's placeholders and returns the line and the values used.
fn fill(pattern: &str, h: u64) -> (String, Vec<String>) {
    let mut body = String::with_capacity(pattern.len() + 32);
    let mut params = Vec::new();
    for (i, word) in pattern.split(' ').enumerate() {
        if i > 0 {
            body.push(' ');
        }
        let Some((name, kind)) = word.split_once('=') else {
            body.push_str(word);
            continue;
        };
        let v = mix(h, i as u64, 3, 0);
        let value = match kind {
            "<int>" => (v % 100_000).to_string(),
            "<ip>" => format!("10.{}.{}.{}", v % 250, (v >> 8) % 250, (v >> 16) % 250),
            "<uuid>" => format!("{:08x}-{:04x}-{:04x}", v as u32, (v >> 32) as u16, (v >> 48) as u16),
            "<path>" => format!("/var/data/{:04}", v % 10_000),
            "<duration>" => format!("{}ms", v % 5_000),
            _ => kind.to_string(),
        };
        body.push_str(name);
        body.push('=');
        body.push_str(&value);
        params.push(value);
    }
    (body, params)
}

impl Generator {
    pub fn new(fleet: Fleet, profile: Profile, seed: u64, start_ns: i64) -> Generator {
        let per_host = profile.instances_per_host as usize;
        let mut by_entity: HashMap<EntityId, Vec<Series>> = HashMap::new();
        for s in fleet.series {
            by_entity.entry(s.entity).or_default().push(s);
        }
        let mut next_series = by_entity.values().flatten().map(|s| s.id).max().unwrap_or(0) + 1;
        let mut slots: Vec<Slot> = fleet
            .instances
            .into_iter()
            .map(|instance| Slot {
                host: instance.host,
                service: instance.service,
                lives: vec![Life { series: by_entity.remove(&instance.id).unwrap_or_default(), instance }],
            })
            .collect();

        // Churn: one replacement at a fixed interval, laid out ahead of time.
        let horizon = start_ns + profile.backfill_s as i64 * S + LIVE_HORIZON;
        let per_hour = slots.len() as f64 * profile.churn_per_hour;
        if per_hour > 0.0 {
            let interval = (3_600.0 * S as f64 / per_hour) as i64;
            let mut k = 0u64;
            loop {
                let at = start_ns + ((k as f64 + 0.37) * interval as f64) as i64;
                if at >= horizon {
                    break;
                }
                let slot_index = (mix(seed, 77, k, 0) % slots.len() as u64) as usize;
                let slot = &mut slots[slot_index];
                let old = slot.lives.last_mut().expect("a slot always has an occupant");
                old.instance.died_ns = Some(at);
                let host_name = &fleet.hosts[slot.host].name;
                let position = slot_index % per_host;
                let instance = Instance {
                    id: EntityId::from_key(
                        EntityKind::Instance,
                        &instance_key(&format!("sim-{seed}-{host_name}"), "boot-0", 1000 + position as u32, at as u64),
                    ),
                    host: slot.host,
                    service: slot.service,
                    version: VERSIONS[(mix(seed, 78, k, 0) % 2) as usize].to_string(),
                    tier: TIERS[(mix(seed, 79, k, 0) % 2) as usize],
                    born_ns: at,
                    died_ns: None,
                };
                let series = old
                    .series
                    .iter()
                    .map(|s| {
                        let id = next_series;
                        next_series += 1;
                        Series { id, entity: instance.id, ..s.clone() }
                    })
                    .collect();
                slot.lives.push(Life { instance, series });
                k += 1;
            }
        }

        let mut service_slots = vec![Vec::new(); fleet.services.len()];
        for (i, slot) in slots.iter().enumerate() {
            service_slots[slot.service].push(i);
        }
        let mut g = Generator {
            template_draw: Zipf::new(fleet.templates.len().max(1), 1.1),
            profile,
            seed,
            start_ns,
            hosts: fleet.hosts,
            services: fleet.services,
            edges: fleet.edges,
            templates: fleet.templates,
            slots,
            service_slots,
            plans: Vec::new(),
            plateaus: HashMap::new(),
            reset_group: BTreeSet::new(),
            needle_ns: 0,
        };
        g.needle_ns = start_ns + g.backfill_ns() / 4 + 137_000_000;
        let first = g.make_plan(0, start_ns + g.backfill_ns() * 3 / 4, None);
        g.reset_group = first.reset_series_group.iter().copied().collect();
        g.plans.push(first);
        let mut k = 1;
        loop {
            let at = g.backfill_end_ns() + k as i64 * RECURRENCE_SECONDS * S;
            if at >= horizon {
                break;
            }
            let plan = g.make_plan(k, at, Some(g.plans[0].clone()));
            g.plans.push(plan);
            k += 1;
        }
        for plan in &g.plans {
            let window = (plan.fault_time_ns, plan.fault_time_ns + FAULT_SECONDS * S);
            g.plateaus.entry(plan.anomaly_series).or_default().push(Plateau { from_ns: window.0, to_ns: window.1, factor: ANOMALY_FACTOR });
            for id in &plan.correlated_series {
                g.plateaus.entry(*id).or_default().push(Plateau { from_ns: window.0, to_ns: window.1, factor: FOLLOWER_FACTOR });
            }
        }
        g
    }

    fn backfill_ns(&self) -> i64 {
        self.profile.backfill_s as i64 * S
    }

    pub fn backfill_end_ns(&self) -> i64 {
        self.start_ns + self.backfill_ns()
    }

    /// What was planted in the backfill. F1, F4, the reset and the needles exist only here.
    pub fn plan(&self) -> &FaultPlan {
        &self.plans[0]
    }

    /// The fault set whose F2, F3 and F5 were most recently planted at or before `ns`.
    pub fn plan_at(&self, ns: i64) -> FaultPlan {
        self.plans.iter().rev().find(|p| p.fault_time_ns <= ns).unwrap_or(&self.plans[0]).clone()
    }

    pub fn is_live(&self, entity: u64, at_ns: i64) -> bool {
        self.slots.iter().flat_map(|s| s.lives.iter()).any(|l| {
            l.instance.id.0 == entity && l.instance.born_ns <= at_ns && l.instance.died_ns.is_none_or(|d| d > at_ns)
        })
    }

    fn live_of_service(&self, service: usize, at_ns: i64) -> Vec<&Life> {
        self.service_slots[service].iter().map(|s| self.slots[*s].life_at(at_ns)).collect()
    }

    /// The service whose planted pair stands out most clearly from every other attribute value,
    /// given which instances it has. Starts the search at `offset` so recurrences differ.
    fn pick_skew_service(&self, offset: usize, at_ns: i64) -> usize {
        let n = self.services.len();
        let mut best = (f64::MIN, offset % n);
        for step in 0..n {
            let service = (offset + step) % n;
            let lives = self.live_of_service(service, at_ns);
            let fail = |l: &Life| {
                if self.hosts[l.instance.host].region == SKEW_REGION && l.instance.version == SKEW_VERSION { SKEW_ERROR_RATE } else { BASE_ERROR_RATE }
            };
            let overall = lives.iter().map(|l| fail(l)).sum::<f64>() / lives.len().max(1) as f64;
            let mut by_value: BTreeMap<(&str, &str), (f64, f64)> = BTreeMap::new();
            for l in &lives {
                for kv in [("region", self.hosts[l.instance.host].region), ("version", l.instance.version.as_str()), ("tier", l.instance.tier)] {
                    let e = by_value.entry(kv).or_default();
                    e.0 += fail(l);
                    e.1 += 1.0;
                }
            }
            let lift = |kv: (&str, &str)| by_value.get(&kv).map_or(0.0, |(sum, count)| sum / count / overall);
            let planted = lift(("region", SKEW_REGION)).min(lift(("version", SKEW_VERSION)));
            let others = by_value
                .keys()
                .filter(|kv| **kv != ("region", SKEW_REGION) && **kv != ("version", SKEW_VERSION))
                .map(|kv| lift(*kv))
                .fold(0.0, f64::max);
            let margin = planted - others;
            if margin > best.0 {
                best = (margin, service);
            }
            if planted > others * 1.3 && planted > 1.5 {
                return service;
            }
        }
        best.1
    }

    fn make_plan(&self, k: u64, at_ns: i64, base: Option<FaultPlan>) -> FaultPlan {
        let n_services = self.services.len();
        let new_template_service = (mix(self.seed, 31, k, 0) % n_services as u64) as usize;
        let skew_service = self.pick_skew_service((mix(self.seed, 32, k, 0) % n_services as u64) as usize, at_ns);

        // F5: gauges of instances that are never replaced, so the series last through the window.
        let stable: Vec<u64> = self
            .slots
            .iter()
            .filter(|s| s.lives.len() == 1)
            .flat_map(|s| s.lives[0].series.iter())
            .filter(|s| s.kind == SeriesKind::Gauge)
            .map(|s| s.id)
            .collect();
        let mut pool: Vec<u64> = self
            .slots
            .iter()
            .flat_map(|s| s.lives[0].series.iter())
            .filter(|s| s.kind == SeriesKind::Gauge)
            .map(|s| s.id)
            .collect();
        pool.sort_unstable();
        pool.truncate(10_000);
        let in_pool: BTreeSet<u64> = pool.iter().copied().collect();
        let eligible: Vec<u64> = stable.into_iter().filter(|id| in_pool.contains(id)).collect();
        let mut chosen: Vec<u64> = Vec::new();
        let mut i = 0u64;
        while chosen.len() < 4 && !eligible.is_empty() && i < 10_000 {
            let id = eligible[(mix(self.seed, 33, k, i) % eligible.len() as u64) as usize];
            if !chosen.contains(&id) {
                chosen.push(id);
            }
            i += 1;
        }
        let anomaly_series = chosen.first().copied().unwrap_or(0);
        let correlated_series: Vec<u64> = chosen.iter().skip(1).copied().collect();
        pool.retain(|id| *id != anomaly_series);

        let mut plan = match base {
            // A recurrence replants F2, F3 and F5. Everything else stays as the backfill planted it.
            Some(b) => b,
            None => self.backfill_only_plan(at_ns),
        };
        plan.fault_time_ns = at_ns;
        plan.new_template_id = self.templates.len() as u64 + 1 + k;
        plan.new_template_service = self.services[new_template_service].name.clone();
        plan.skew_service = self.services[skew_service].name.clone();
        plan.skew_attrs = vec![("region".to_string(), SKEW_REGION.to_string()), ("version".to_string(), SKEW_VERSION.to_string())];
        plan.anomaly_series = anomaly_series;
        plan.correlated_series = correlated_series;
        plan.candidate_pool = pool;
        plan
    }

    /// F1, F4, the counter reset and the needles.
    fn backfill_only_plan(&self, at_ns: i64) -> FaultPlan {
        // F1: up to ten live instances from each of four services.
        let mut deploy_entities = Vec::new();
        for step in 0..4.min(self.services.len()) {
            let service = (mix(self.seed, 41, 0, 0) as usize + step) % self.services.len();
            let mut ids: Vec<u64> = self.live_of_service(service, at_ns).iter().map(|l| l.instance.id.0).collect();
            ids.sort_unstable();
            ids.truncate(10);
            deploy_entities.extend(ids);
        }

        // F4: the first service with a dependency loses it and gains one deeper in the graph.
        let id = |s: usize| self.services[s].id.0;
        let callers: BTreeSet<usize> = self.edges.iter().map(|e| e.client).collect();
        let deeper_stranger = |client: usize, skip: &BTreeSet<usize>| {
            (client + 1..self.services.len()).find(|s| !skip.contains(s) && !self.edges.iter().any(|e| e.client == client && e.server == *s))
        };
        let probe = callers.iter().copied().find(|c| deeper_stranger(*c, &BTreeSet::new()).is_some()).unwrap_or(0);
        let removed = self.edges.iter().find(|e| e.client == probe).copied().unwrap_or(Edge { client: probe, server: probe, port: 80 });
        let added_server = deeper_stranger(probe, &BTreeSet::new()).unwrap_or(probe);
        let late_client = (0..self.services.len()).find(|c| *c != probe && deeper_stranger(*c, &BTreeSet::from([added_server])).is_some()).unwrap_or(probe);
        let late_server = deeper_stranger(late_client, &BTreeSet::from([added_server])).unwrap_or(late_client);

        // The reset: every histogram bucket of one instance that is never replaced.
        let reset_series_group: Vec<u64> = self
            .slots
            .iter()
            .filter(|s| s.lives.len() == 1)
            .map(|s| &s.lives[0])
            .find(|l| l.series.iter().any(|s| matches!(s.kind, SeriesKind::HistogramBucket { .. })))
            .map(|l| l.series.iter().filter(|s| matches!(s.kind, SeriesKind::HistogramBucket { .. })).map(|s| s.id).collect())
            .unwrap_or_default();

        FaultPlan {
            fault_time_ns: at_ns,
            deploy_entities,
            new_template_id: 0,
            new_template_service: String::new(),
            skew_service: String::new(),
            skew_attrs: Vec::new(),
            edge_added: (id(probe), id(added_server), 80),
            edge_removed: (id(removed.client), id(removed.server), removed.port),
            late_edge: (id(late_client), id(late_server), 80),
            late_valid_from_ns: at_ns - 1_200 * S,
            late_recorded_ns: at_ns - 600 * S,
            topology_probe_entity: id(probe),
            anomaly_series: 0,
            correlated_series: Vec::new(),
            candidate_pool: Vec::new(),
            reset_series_group,
            // On a scrape boundary of every series, half way through the backfill.
            reset_ns: self.start_ns + self.backfill_ns() / 2,
            needle_trace_id: hex32(mix(self.seed, 51, 0, 0), mix(self.seed, 51, 1, 0)),
            needle_request_id: format!("{:016x}", mix(self.seed, 52, 0, 0)),
            needle_token: format!("needle-{:016x}", mix(self.seed, 53, 0, 0)),
        }
    }

    fn service_index(&self, name: &str) -> usize {
        self.services.iter().position(|s| s.name == name).unwrap_or(0)
    }

    /// Fault sets whose F2 and F3 are active at `ns`.
    fn active(&self, ns: i64) -> impl Iterator<Item = &FaultPlan> {
        self.plans.iter().filter(move |p| p.fault_time_ns <= ns && ns < p.fault_time_ns + FAULT_SECONDS * S)
    }

    /// Series, templates, and the fleet as it stands at the origin.
    pub fn catalogue(&self) -> Vec<Batch> {
        let series: Vec<Series> = self.slots.iter().flat_map(|s| s.lives[0].series.iter().cloned()).collect();
        let entities: Vec<EntityEventRow> = self
            .slots
            .iter()
            .map(|s| EntityEventRow {
                valid_from_ns: self.start_ns,
                recorded_ns: self.start_ns,
                entity_id: s.lives[0].instance.id.0,
                kind: "instance".to_string(),
                name: self.services[s.service].name.clone(),
                present: true,
            })
            .collect();
        let edges: Vec<EdgeEventRow> = self
            .edges
            .iter()
            .map(|e| EdgeEventRow {
                valid_from_ns: self.start_ns,
                recorded_ns: self.start_ns,
                src_entity: self.services[e.client].id.0,
                dst_entity: self.services[e.server].id.0,
                port: e.port,
                present: true,
            })
            .collect();
        vec![Batch::Series(series), Batch::Templates(self.templates.clone()), Batch::EntityEvents(entities), Batch::EdgeEvents(edges)]
    }

    fn value(&self, series: &Series, life: &Life, ns: i64) -> f64 {
        let id = series.id;
        let seconds = |from: i64| ((ns - from) / S) as f64;
        match series.kind {
            SeriesKind::Gauge => {
                let base = 10.0 + (mix(self.seed, 61, id, 0) % 1_000) as f64 / 10.0;
                let phase = unit(mix(self.seed, 62, id, 0)) * std::f64::consts::TAU;
                let day = (ns - self.start_ns) as f64 / DAY as f64 * std::f64::consts::TAU;
                let noise = (unit(mix(self.seed, 63, id, ns as u64)) - 0.5) * 0.04;
                let factor = self
                    .plateaus
                    .get(&id)
                    .and_then(|ps| ps.iter().find(|p| p.from_ns <= ns && ns < p.to_ns))
                    .map_or(1.0, |p| p.factor);
                base * (1.0 + 0.05 * (day + phase).sin() + noise) * factor
            }
            SeriesKind::Counter => (1 + mix(self.seed, 64, id, 0) % 50) as f64 * seconds(life.instance.born_ns),
            SeriesKind::HistogramBucket { le } => {
                // Every bucket of one endpoint shares a request count, so the buckets stay coherent.
                let endpoint = series.labels.iter().find(|(k, _)| k == "endpoint").map_or("", |(_, v)| v.as_str());
                let group = endpoint.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
                let rate = (2 + mix(self.seed, 65, life.instance.id.0, group) % 20) as f64;
                let since = if self.reset_group.contains(&id) && ns >= self.plans[0].reset_ns { self.plans[0].reset_ns } else { life.instance.born_ns };
                let bucket = BUCKET_BOUNDS_MS.iter().position(|b| *b == le).unwrap_or(BUCKET_BOUNDS_MS.len() - 1);
                (BUCKET_SHARE[bucket] * (rate * seconds(since)).floor()).floor()
            }
        }
    }

    /// Every row with a timestamp in `[from_ns, to_ns)`.
    pub fn tick(&mut self, from_ns: i64, to_ns: i64) -> Vec<Batch> {
        let inside = |ns: i64| from_ns <= ns && ns < to_ns;
        let (mut new_series, mut entities, mut edges, mut changes) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut samples, mut logs, mut patterns, mut spans, mut flows, mut templates) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let per_host = self.profile.instances_per_host as u64;
        let plan0 = &self.plans[0];

        // Churn and samples.
        let scrape = self.profile.scrape_s as i64 * S;
        for slot in &self.slots {
            let service = &self.services[slot.service].name;
            for (n, life) in slot.lives.iter().enumerate() {
                let born = life.instance.born_ns;
                if n > 0 && inside(born) {
                    let event = |entity: u64, present: bool| EntityEventRow {
                        valid_from_ns: born,
                        recorded_ns: born,
                        entity_id: entity,
                        kind: "instance".to_string(),
                        name: service.clone(),
                        present,
                    };
                    entities.push(event(slot.lives[n - 1].instance.id.0, false));
                    entities.push(event(life.instance.id.0, true));
                    new_series.extend(life.series.iter().cloned());
                }
                let lo = from_ns.max(born);
                let hi = to_ns.min(life.instance.died_ns.unwrap_or(i64::MAX));
                if lo >= hi {
                    continue;
                }
                // One scrape reads every series of an instance at the same moment, as a real scrape does.
                // Histogram buckets are only coherent with each other when they share a timestamp.
                let phase = (life.instance.id.0 % self.profile.scrape_s as u64) as i64 * S;
                for series in &life.series {
                    let first = (lo - self.start_ns - phase + scrape - 1).div_euclid(scrape);
                    let mut ns = self.start_ns + phase + first * scrape;
                    while ns < hi {
                        samples.push(SampleRow { series_id: series.id, ts_ms: ns / 1_000_000, value: self.value(series, life, ns) });
                        ns += scrape;
                    }
                }
            }
        }

        // Topology changes, emitted when the platform learns of them.
        if inside(plan0.fault_time_ns) {
            let t = plan0.fault_time_ns;
            let (a, r) = (plan0.edge_added, plan0.edge_removed);
            edges.push(EdgeEventRow { valid_from_ns: t, recorded_ns: t, src_entity: a.0, dst_entity: a.1, port: a.2, present: true });
            edges.push(EdgeEventRow { valid_from_ns: t, recorded_ns: t, src_entity: r.0, dst_entity: r.1, port: r.2, present: false });
        }
        if inside(plan0.late_recorded_ns) {
            let l = plan0.late_edge;
            edges.push(EdgeEventRow { valid_from_ns: plan0.late_valid_from_ns, recorded_ns: plan0.late_recorded_ns, src_entity: l.0, dst_entity: l.1, port: l.2, present: true });
        }

        // F1: the deploys, spread over the 90 seconds before the fault time.
        let n_deploys = plan0.deploy_entities.len() as i64;
        for (i, entity) in plan0.deploy_entities.iter().enumerate() {
            let ns = plan0.fault_time_ns - 90 * S + i as i64 * (90 * S / n_deploys.max(1));
            if inside(ns) {
                changes.push(ChangeRowOut { ts_ns: ns, entity_id: *entity, kind: "deploy".into(), before: "1.4.1".into(), after: SKEW_VERSION.into(), source: "ci".into() });
            }
        }
        // F2: the planted template is announced when it first appears.
        for plan in &self.plans {
            if inside(plan.fault_time_ns) {
                templates.push(Template { id: plan.new_template_id, pattern: format!("planted failure code=<int> attempt=<int> recurrence-{}", plan.new_template_id), severity: 17, weight: 0.0 });
            }
        }

        let first_second = (from_ns - self.start_ns).div_euclid(S);
        let last_second = (to_ns - 1 - self.start_ns).div_euclid(S);
        let log_lines = self.profile.full_log_lines_per_host_s as u64;
        let span_count = self.profile.spans_per_host_s as u64;
        for second in first_second..=last_second {
            let second_ns = self.start_ns + second * S;
            for (h, host) in self.hosts.iter().enumerate() {
                let life_for = |hash: u64, ns: i64| {
                    let slot = &self.slots[h * per_host as usize + (hash % per_host) as usize];
                    (slot, slot.life_at(ns))
                };
                // Background change: one per host per day, at a second fixed by the seed.
                let day = second.div_euclid(86_400);
                if second.rem_euclid(86_400) == (mix(self.seed, 17, h as u64, day as u64) % 86_400) as i64 && inside(second_ns) {
                    let (_, life) = life_for(mix(self.seed, 18, h as u64, day as u64), second_ns);
                    changes.push(ChangeRowOut { ts_ns: second_ns, entity_id: life.instance.id.0, kind: "config".into(), before: "a".into(), after: "b".into(), source: "agent".into() });
                }
                for j in 0..log_lines {
                    let ns = second_ns + (j as i64) * (S / log_lines.max(1) as i64);
                    if !inside(ns) {
                        continue;
                    }
                    let hash = mix(self.seed, 11, h as u64, second as u64 * 64 + j);
                    let template = &self.templates[self.template_draw.at(unit(hash))];
                    let (slot, life) = life_for(hash >> 20, ns);
                    let (body, params) = fill(&template.pattern, hash);
                    logs.push(LogRowOut {
                        ts_ns: ns,
                        service: self.services[slot.service].name.clone(),
                        entity_id: life.instance.id.0,
                        severity: template.severity,
                        template_id: template.id,
                        params,
                        body,
                        trace_id: hex32(hash, mix(hash, 1, 0, 0)),
                        attrs: vec![("request_id".to_string(), format!("{:016x}", mix(hash, 2, 0, 0)))],
                    });
                }
                for j in 0..span_count {
                    let ns = second_ns + (j as i64) * (S / span_count.max(1) as i64);
                    if !inside(ns) {
                        continue;
                    }
                    let hash = mix(self.seed, 12, h as u64, second as u64 * 64 + j);
                    let (slot, life) = life_for(hash >> 20, ns);
                    let service = &self.services[slot.service].name;
                    let skewed = host.region == SKEW_REGION && life.instance.version == SKEW_VERSION && self.active(ns).any(|p| p.skew_service == *service);
                    let u = unit(mix(hash, 4, 0, 0));
                    spans.push(SpanRowOut {
                        ts_ns: ns,
                        trace_id: hex32(hash, mix(hash, 5, 0, 0)),
                        span_id: format!("{:016x}", mix(hash, 6, 0, 0)),
                        parent_id: String::new(),
                        service: service.clone(),
                        entity_id: life.instance.id.0,
                        name: format!("op-{}", (hash >> 8) % 5),
                        kind: 2,
                        duration_ns: ((300_000.0 + 5_000_000.0 * u * u) * if skewed { 3.0 } else { 1.0 }) as u64,
                        error: unit(mix(hash, 7, 0, 0)) < if skewed { SKEW_ERROR_RATE } else { BASE_ERROR_RATE },
                        attrs: vec![
                            ("region".to_string(), host.region.to_string()),
                            ("version".to_string(), life.instance.version.clone()),
                            ("tier".to_string(), life.instance.tier.to_string()),
                        ],
                    });
                }
            }
            // F2: the planted template, on every instance of its service.
            for plan in self.active(second_ns) {
                let service = self.service_index(&plan.new_template_service);
                for life in self.live_of_service(service, second_ns) {
                    for j in 0..NEW_TEMPLATE_LINES_PER_S {
                        let ns = second_ns + j * (S / NEW_TEMPLATE_LINES_PER_S);
                        if !inside(ns) {
                            continue;
                        }
                        let hash = mix(self.seed, 14, life.instance.id.0, second as u64 * 8 + j as u64);
                        logs.push(LogRowOut {
                            ts_ns: ns,
                            service: plan.new_template_service.clone(),
                            entity_id: life.instance.id.0,
                            severity: 17,
                            template_id: plan.new_template_id,
                            params: vec![(hash % 600).to_string(), (hash % 7).to_string()],
                            body: format!("planted failure code={} attempt={} recurrence-{}", hash % 600, hash % 7, plan.new_template_id),
                            trace_id: hex32(hash, mix(hash, 1, 0, 0)),
                            attrs: vec![("request_id".to_string(), format!("{:016x}", mix(hash, 2, 0, 0)))],
                        });
                    }
                }
            }
        }

        // The needles: one span and two log lines that occur exactly once.
        let slot0 = &self.slots[0];
        let needle_service = self.services[slot0.service].name.clone();
        let needle_entity = slot0.life_at(self.needle_ns).instance.id.0;
        let needle_log = |ns: i64, body: String, request_id: String| LogRowOut {
            ts_ns: ns,
            service: needle_service.clone(),
            entity_id: needle_entity,
            severity: 9,
            template_id: self.templates.first().map_or(0, |t| t.id),
            params: Vec::new(),
            body,
            trace_id: hex32(mix(self.seed, 54, ns as u64, 0), 1),
            attrs: vec![("request_id".to_string(), request_id)],
        };
        if inside(self.needle_ns) {
            logs.push(needle_log(self.needle_ns, format!("lookup finished token {}", plan0.needle_token), format!("{:016x}", mix(self.seed, 55, 0, 0))));
        }
        if inside(self.needle_ns + 1) {
            logs.push(needle_log(self.needle_ns + 1, "lookup finished".to_string(), plan0.needle_request_id.clone()));
        }
        if inside(self.needle_ns + 2) {
            spans.push(SpanRowOut {
                ts_ns: self.needle_ns + 2,
                trace_id: plan0.needle_trace_id.clone(),
                span_id: format!("{:016x}", mix(self.seed, 56, 0, 0)),
                parent_id: String::new(),
                service: needle_service.clone(),
                entity_id: needle_entity,
                name: "op-needle".to_string(),
                kind: 2,
                duration_ns: 1_000_000,
                error: false,
                attrs: Vec::new(),
            });
        }

        // Per-minute rows, emitted at the start of their minute.
        let as_edge = |e: (u64, u64, u16)| {
            let index = |id: u64| self.services.iter().position(|s| s.id.0 == id);
            Some(Edge { client: index(e.0)?, server: index(e.1)?, port: e.2 })
        };
        let (removed_edge, added_edge, late_edge) = (as_edge(plan0.edge_removed), as_edge(plan0.edge_added), as_edge(plan0.late_edge));
        let first_minute = (from_ns - self.start_ns + MINUTE - 1).div_euclid(MINUTE);
        let mut minute = first_minute;
        while self.start_ns + minute * MINUTE < to_ns {
            let minute_ns = self.start_ns + minute * MINUTE;
            let minute_s = minute_ns / S;
            // Flows follow the dependency graph as it stands in this minute, planted changes included.
            let graph: Vec<Edge> = self
                .edges
                .iter()
                .copied()
                .filter(|e| !(minute_ns >= plan0.fault_time_ns && Some(*e) == removed_edge))
                .chain(added_edge.filter(|_| minute_ns >= plan0.fault_time_ns))
                .chain(late_edge.filter(|_| minute_ns >= plan0.late_valid_from_ns))
                .collect();
            for h in 0..self.hosts.len() {
                let mut counts: BTreeMap<(usize, u64, u64), u64> = BTreeMap::new();
                for i in 0..PATTERN_ROWS {
                    let hash = mix(self.seed, 13, h as u64, minute as u64 * 64 + i);
                    let template = &self.templates[self.template_draw.at(unit(hash))];
                    let slot = &self.slots[h * per_host as usize + ((hash >> 20) % per_host) as usize];
                    // The draw above already favours a template by its weight. Each draw then stands
                    // for an equal share of the host's routine lines, give or take half.
                    let count = (ROUTINE_LINES_PER_MINUTE / PATTERN_ROWS as f64 * (0.5 + unit(mix(hash, 8, 0, 0)))).round().max(1.0) as u64;
                    *counts.entry((slot.service, slot.life_at(minute_ns).instance.id.0, template.id)).or_default() += count;
                }
                for ((service, entity, template), count) in counts {
                    patterns.push(PatternCountRow { minute_s, service: self.services[service].name.clone(), entity_id: entity, template_id: template, count });
                }
                for i in 0..FLOW_ROWS {
                    let hash = mix(self.seed, 15, h as u64, minute as u64 * 64 + i);
                    let slot = &self.slots[h * per_host as usize + ((hash >> 20) % per_host) as usize];
                    let downstream: Vec<&Edge> = graph.iter().filter(|e| e.client == slot.service).collect();
                    if downstream.is_empty() {
                        continue;
                    }
                    let edge = downstream[(hash >> 30) as usize % downstream.len()];
                    let peers = &self.service_slots[edge.server];
                    let peer = self.slots[peers[(hash >> 40) as usize % peers.len()]].life_at(minute_ns);
                    flows.push(FlowRow {
                        minute_s,
                        src_entity: slot.life_at(minute_ns).instance.id.0,
                        dst_entity: peer.instance.id.0,
                        port: edge.port,
                        bytes: 1_000 + hash % 1_000_000,
                        conns: 1 + hash % 20,
                        errors: u64::from(hash.is_multiple_of(50)),
                    });
                }
            }
            // F2 in the counts: the planted lines of this minute, counted second by second on the
            // instance that is alive in that second, exactly as the full lines above are attributed.
            for plan in &self.plans {
                let from = minute_ns.max(plan.fault_time_ns);
                let to = (minute_ns + MINUTE).min(plan.fault_time_ns + FAULT_SECONDS * S);
                if from >= to {
                    continue;
                }
                let service = self.service_index(&plan.new_template_service);
                let mut per_instance: BTreeMap<u64, u64> = BTreeMap::new();
                let mut second_ns = from;
                while second_ns < to {
                    for life in self.live_of_service(service, second_ns) {
                        *per_instance.entry(life.instance.id.0).or_default() += NEW_TEMPLATE_LINES_PER_S as u64;
                    }
                    second_ns += S;
                }
                for (entity_id, count) in per_instance {
                    patterns.push(PatternCountRow { minute_s, service: plan.new_template_service.clone(), entity_id, template_id: plan.new_template_id, count });
                }
            }
            minute += 1;
        }

        let mut out = Vec::new();
        if !new_series.is_empty() {
            out.push(Batch::Series(new_series));
        }
        if !templates.is_empty() {
            out.push(Batch::Templates(templates));
        }
        if !entities.is_empty() {
            out.push(Batch::EntityEvents(entities));
        }
        if !edges.is_empty() {
            out.push(Batch::EdgeEvents(edges));
        }
        if !changes.is_empty() {
            out.push(Batch::Changes(changes));
        }
        out.extend([Batch::Samples(samples), Batch::Logs(logs), Batch::PatternCounts(patterns), Batch::Spans(spans), Batch::Flows(flows)]);
        out
    }
}
