//! Evidence: what was seen of a project over a window, as data, and nothing derived from it but
//! idleness. The reader (`read.rs`) collects it. The writer (`write.rs`) makes a
//! landing from it and from nothing else. So a fixture is a file: every type here is `Serialize`
//! and `Deserialize`, and a field that is not one of these is refused when a file is read.
//!
//! **Fields** of log lines are written as a query names them, `attr.KEY` for an attribute
//! (`attr.duration_ms`, `attr.http.route`), so the writer puts them in a query as they are. Metric
//! label keys are written as stored (`route`, `http.route`), as a `label.KEY` condition takes them.
//!
//! **What every number is.** Counts are of the window `[from_ns, to_ns]` at K `k`, as the app
//! questions answer them: an increase of a counter, observations of a histogram, lines, traces.
//! A number is never made up: where nothing of a kind was found, the field is empty (`None`, or
//! an empty list), never a zero standing for "not known".
//!
//! **Idle.** A thing seen with fewer than [`IDLE_BELOW`] of its unit in the window, or a GPU whose
//! maximum is 0, is idle. It is recorded as seen, with its numbers, and each type's `idle()` says
//! so by this one rule; the writer makes no panel of it. A part all of whose evidence is idle, or
//! that has none, is idle too ([`PartSeen::idle`]): it is drawn with no figure.
//!
//! **Incomplete.** When discovery is incomplete or no candidate could be checked, `complete` is
//! false and `said` holds its words. The writer writes nothing from incomplete evidence.

use serde::{Deserialize, Serialize};

/// Fewer than this many requests, observations, lines or traces in the window is idle.
pub const IDLE_BELOW: f64 = 10.0;

/// What a project sent over a window, read at a K.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// The project's name.
    pub project: String,
    /// The version of the project whose membership was read: its parts and their sources.
    pub project_version: u64,
    /// The K every question was asked at, so that the evidence can be read again as it was.
    pub k: u64,
    /// The window's start, in nanoseconds since the epoch.
    pub from_ns: u64,
    /// The window's end, in nanoseconds since the epoch: V, the hour's end.
    pub to_ns: u64,
    /// True for a reading that checked candidate requests. Older recordings contain discovery alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub probing: bool,
    /// Query ids whose bound requests had no data, by candidate panel id.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub empty: std::collections::BTreeMap<String, Vec<String>>,
    /// Candidate panels left out because a required question did not answer, and why.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub unchecked: std::collections::BTreeMap<String, String>,
    /// Earliest project sample in the window. Older recordings only name the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_ns: Option<u64>,
    /// Each part of the project, in the project document's order, every part listed.
    pub parts: Vec<PartSeen>,
    /// The connections between parts on the map in the 5 minutes before `to_ns`.
    pub edges: Vec<EdgeSeen>,
    /// Whether discovery was whole and the landing check could finish at least one candidate, if any.
    pub complete: bool,
    /// What the reading has to say, in sentences: each refusal, cut answer or time-out, and why.
    /// Empty when `complete` and nothing was worth saying.
    pub said: Vec<String>,
}

impl Evidence {
    pub(crate) fn unchecked_words(&self) -> impl Iterator<Item = String> + '_ {
        self.unchecked.iter().map(|(id, why)| format!("left out: {id}, {why}"))
    }
}

/// What a part is on the map, as the project document says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartIs {
    /// A workload on the map.
    Workload,
    /// A telemetry source, by its resource attributes.
    Source,
    /// A part with no counterpart.
    None,
}

/// What one part sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartSeen {
    /// The part's id in the project document.
    pub id: String,
    /// What it is on the map.
    pub is: PartIs,
    /// Its state on the map at `to_ns`, as `/v1/graph?project=` gives it: `running`,
    /// `maybe running`, `gone` or `not covered` for a workload; `None` for a source or a part
    /// with no counterpart, which have no state on the map.
    pub state: Option<String>,
    /// Its HTTP request counters, the busiest first.
    pub counters: Vec<HttpCounter>,
    /// Its request duration histograms, the most observations first.
    pub histograms: Vec<DurationHistogram>,
    /// Its log lines; `None` when it sent none in the window.
    pub logs: Option<LogsSeen>,
    /// Its traces; `None` when it sent none in the window.
    pub spans: Option<SpansSeen>,
    /// Its client addresses, read from its lines; `None` when no line held one.
    pub clients: Option<ClientsSeen>,
    /// Recognised database instruments and restart counters in this part's catalogue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instruments: Vec<String>,
    /// Workload fields with measured buckets across every contributor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    /// First CPU or memory field with all contributors measured at V.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_at_v: Option<String>,
    /// Its GPU metrics, by name.
    pub gpu: Vec<GpuSeen>,
}

/// A counter of HTTP server requests, as `read.rs`'s one list has it (no bytes, sizes or times),
/// with a route label and a status label.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpCounter {
    /// The metric's name, as stored.
    pub name: String,
    /// Its route label's key: `http.route`, `route` or `http_route`.
    pub route_key: Option<String>,
    /// Its status label's key: `http.response.status_code`, `status_code`, `status` or `code`.
    pub status_key: Option<String>,
    /// The route label's values in the window, by `label-values`: at most 100, in its order.
    pub routes: Vec<String>,
    /// Those of `/healthz /readyz /livez /health /ready /live /ping /metrics` among `routes`, in
    /// that order.
    pub health_routes: Vec<String>,
    /// Its increase over the window, every route and status: the requests counted.
    pub increase: f64,
}

/// A unit of time a duration is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DurationUnit {
    /// Seconds: a threshold of 1 s is written `1`.
    S,
    /// Milliseconds: a threshold of 1 s is written `1000`.
    Ms,
}

/// A histogram of HTTP server request durations, as `read.rs`'s one list has it, in seconds or
/// milliseconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurationHistogram {
    /// The metric's name, as stored, without a `_bucket`, `_sum` or `_count` ending.
    pub name: String,
    /// Its unit, by the metric's unit or, with none, its name (`_seconds`, `_ms`).
    pub unit: DurationUnit,
    /// Its route label's key, when it has one (the keys `HttpCounter` takes).
    pub route_key: Option<String>,
    /// Its status label's key, when it has one (the keys `HttpCounter` takes).
    pub status_key: Option<String>,
    /// Its observations over the window: the increase of its count.
    pub count: f64,
    /// Its 95th percentile over the window, in `unit`; `None` when the window holds no
    /// observation to rank, never 0 for "not known".
    pub p95: Option<f64>,
}

/// A part's log lines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsSeen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_field: Option<String>,
    /// The lines it sent in the window. Its fields below are read from its newest 1,000.
    pub lines: u64,
    /// The field its lines name their route by: `attr.http.route` or `attr.route`, never a path.
    pub route_field: Option<String>,
    /// A numeric duration field of its lines, numeric in at least 90% of the lines that hold it.
    pub duration_field: Option<DurationField>,
    /// The event name (`event_name`) of the lines that hold the duration field, when they share one.
    pub event_name: Option<String>,
}

/// A duration field of log lines, and its unit: ms for a name ending `_ms`, s otherwise.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurationField {
    /// The field, as a query names it: `attr.duration_ms`.
    pub field: String,
    pub unit: DurationUnit,
}

/// A part's traces.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpansSeen {
    /// The traces found in the window, asked with a limit of 10: at most 10.
    pub traces: u64,
}

/// A part's client addresses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientsSeen {
    /// The field they are read from, as a query names it: the one the project's geo enricher
    /// reads, else `attr.client.address` or `attr.client_ip`.
    pub field: String,
    /// The distinct addresses in the window.
    pub distinct: u64,
    /// `attr.geo.country.iso_code`, where the project's geo enricher wrote it on these lines.
    pub geo_field: Option<String>,
}

/// A GPU metric: a name holding `gpu` together with `util` or `memory`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuSeen {
    /// The metric's name, as stored.
    pub name: String,
    /// The label that names its device, when it has one.
    pub device_key: Option<String>,
    /// Its largest value in the window.
    pub max: f64,
}

/// Connections from one part to another on the map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeSeen {
    /// The part the connections go from: the client's.
    pub from_part: String,
    /// The part they go to: the server's.
    pub to_part: String,
    /// The connections seen in the 5 minutes before the window's end.
    pub connections: u64,
}

impl HttpCounter {
    /// Fewer than 10 requests in the window.
    pub fn idle(&self) -> bool {
        self.increase < IDLE_BELOW
    }
}

impl DurationHistogram {
    /// Fewer than 10 observations in the window.
    pub fn idle(&self) -> bool {
        self.count < IDLE_BELOW
    }
}

impl LogsSeen {
    /// Fewer than 10 lines in the window.
    pub fn idle(&self) -> bool {
        (self.lines as f64) < IDLE_BELOW
    }
}

impl SpansSeen {
    /// Fewer than 10 traces in the window.
    pub fn idle(&self) -> bool {
        (self.traces as f64) < IDLE_BELOW
    }
}

impl ClientsSeen {
    /// No address in the window. The lines it is read from are judged idle by their own count.
    pub fn idle(&self) -> bool {
        self.distinct == 0
    }
}

impl GpuSeen {
    /// A maximum of 0, or less, in the window.
    pub fn idle(&self) -> bool {
        self.max <= 0.0
    }
}

impl PartSeen {
    /// Whether nothing of this part is busy enough for a panel: every thing it sent is idle, or
    /// it sent nothing. An idle part is drawn with no figure, and has no panel of its own.
    pub fn idle(&self) -> bool {
        self.counters.iter().all(HttpCounter::idle)
            && self.histograms.iter().all(DurationHistogram::idle)
            && self.logs.as_ref().is_none_or(LogsSeen::idle)
            && self.spans.as_ref().is_none_or(SpansSeen::idle)
            && self.clients.as_ref().is_none_or(ClientsSeen::idle)
            && self.gpu.iter().all(GpuSeen::idle) && self.instruments.is_empty() && self.resources.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend() -> PartSeen {
        PartSeen {
            id: "backend".into(),
            is: PartIs::Workload,
            state: Some("running".into()),
            counters: vec![HttpCounter { name: "orchard_http_server_requests_total".into(), route_key: Some("route".into()), status_key: Some("status_code".into()), routes: vec!["/api/orders".into(), "/healthz".into()], health_routes: vec!["/healthz".into()], increase: 4120.0 }],
            histograms: vec![DurationHistogram { name: "orchard_http_server_request_duration_seconds".into(), unit: DurationUnit::S, route_key: Some("route".into()), status_key: None, count: 4120.0, p95: Some(0.21) }],
            logs: Some(LogsSeen { status_field: None, level_field: None, lines: 41_915, route_field: Some("attr.route".into()), duration_field: Some(DurationField { field: "attr.duration_ms".into(), unit: DurationUnit::Ms }), event_name: Some("http_request_completed".into()) }),
            spans: Some(SpansSeen { traces: 10 }),
            clients: Some(ClientsSeen { field: "attr.client.address".into(), distinct: 31, geo_field: None }),
            instruments: vec![], resources: vec![], resource_at_v: None, gpu: vec![],
        }
    }

    #[test]
    fn evidence_is_a_file() {
        let evidence = Evidence { probing: false, empty: Default::default(), unchecked: Default::default(), first_ns: None, project: "orchard".into(), project_version: 1, k: 72_834, from_ns: 1_795_793_590_000_000_000, to_ns: 1_795_797_190_000_000_000, parts: vec![backend()], edges: vec![EdgeSeen { from_part: "frontend".into(), to_part: "backend".into(), connections: 12 }], complete: true, said: vec![] };
        let text = serde_json::to_string_pretty(&evidence).unwrap();
        assert!(text.contains("\"is\": \"workload\"") && text.contains("\"unit\": \"ms\"") && text.contains("\"geo_field\": null"), "{text}");
        assert_eq!(serde_json::from_str::<Evidence>(&text).unwrap(), evidence);
        // A field that is not one of these is refused, so a fixture's typo is never read as absent.
        let typo = text.replacen("\"edges\"", "\"edge\"", 1);
        assert!(serde_json::from_str::<Evidence>(&typo).is_err());
    }

    #[test]
    fn idle_by_one_rule() {
        let busy = backend();
        assert!(!busy.idle());
        let mut quiet = busy.clone();
        quiet.counters[0].increase = 9.0;
        quiet.histograms[0].count = 0.0;
        quiet.histograms[0].p95 = None;
        quiet.logs.as_mut().unwrap().lines = 9;
        quiet.spans = Some(SpansSeen { traces: 9 });
        quiet.clients.as_mut().unwrap().distinct = 0;
        quiet.gpu = vec![GpuSeen { name: "gpu_utilization".into(), device_key: Some("device".into()), max: 0.0 }];
        assert!(quiet.counters[0].idle() && quiet.histograms[0].idle() && quiet.gpu[0].idle());
        assert!(quiet.idle());
        // Ten is not idle; a part with nothing at all is.
        quiet.spans = Some(SpansSeen { traces: 10 });
        assert!(!quiet.idle());
        let nothing = PartSeen { id: "db".into(), is: PartIs::None, state: None, counters: vec![], histograms: vec![], logs: None, spans: None, clients: None, instruments: vec![], resources: vec![], resource_at_v: None, gpu: vec![] };
        assert!(nothing.idle());
    }
}
