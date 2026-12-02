//! The rows the simulator emits, one struct per signal, and the batch that carries them.

use crate::fleet::{Series, Template};

#[derive(Clone, Debug, PartialEq)]
pub struct SampleRow {
    pub series_id: u64,
    pub ts_ms: i64,
    pub value: f64,
}

/// A log line stored in full.
#[derive(Clone, Debug, PartialEq)]
pub struct LogRowOut {
    pub ts_ns: i64,
    pub service: String,
    pub entity_id: u64,
    pub severity: u8,
    pub template_id: u64,
    pub params: Vec<String>,
    pub body: String,
    pub trace_id: String,
    pub attrs: Vec<(String, String)>,
}

/// How often one template occurred on one instance in one minute. Covers the routine lines that are not stored in full.
#[derive(Clone, Debug, PartialEq)]
pub struct PatternCountRow {
    pub minute_s: i64,
    pub service: String,
    pub entity_id: u64,
    pub template_id: u64,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpanRowOut {
    pub ts_ns: i64,
    pub trace_id: String,
    pub span_id: String,
    pub parent_id: String,
    pub service: String,
    pub entity_id: u64,
    pub name: String,
    pub kind: u8,
    pub duration_ns: u64,
    pub error: bool,
    pub attrs: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlowRow {
    pub minute_s: i64,
    pub src_entity: u64,
    pub dst_entity: u64,
    pub port: u16,
    pub bytes: u64,
    pub conns: u64,
    pub errors: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChangeRowOut {
    pub ts_ns: i64,
    pub entity_id: u64,
    pub kind: String,
    pub before: String,
    pub after: String,
    pub source: String,
}

/// An edge between two services appearing or disappearing. `valid_from_ns` is when it became
/// true. `recorded_ns` is when the platform learned of it, which can be later.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeEventRow {
    pub valid_from_ns: i64,
    pub recorded_ns: i64,
    pub src_entity: u64,
    pub dst_entity: u64,
    pub port: u16,
    pub present: bool,
}

/// An instance appearing or disappearing. `name` is the name of its service.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityEventRow {
    pub valid_from_ns: i64,
    pub recorded_ns: i64,
    pub entity_id: u64,
    pub kind: String,
    pub name: String,
    pub present: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Batch {
    Series(Vec<Series>),
    Samples(Vec<SampleRow>),
    Templates(Vec<Template>),
    Logs(Vec<LogRowOut>),
    PatternCounts(Vec<PatternCountRow>),
    Spans(Vec<SpanRowOut>),
    Flows(Vec<FlowRow>),
    Changes(Vec<ChangeRowOut>),
    EdgeEvents(Vec<EdgeEventRow>),
    EntityEvents(Vec<EntityEventRow>),
}
