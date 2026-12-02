//! What the generator plants, so a query has a known right answer.

/// One set of planted faults. The first set is planted in the backfill. Later sets recur
/// during live ingest, each with identifiers never used before.
///
/// This records what was planted. The reference recomputes every answer from the emitted
/// rows, and tests compare the two.
#[derive(Clone, Debug, PartialEq)]
pub struct FaultPlan {
    pub fault_time_ns: i64,
    /// F1: instances that got a `deploy` change in the 90 seconds before the fault time.
    pub deploy_entities: Vec<u64>,
    /// F2: an error template never seen before, on every instance of one service.
    pub new_template_id: u64,
    pub new_template_service: String,
    /// F3: spans of this service fail more when both attributes hold.
    pub skew_service: String,
    pub skew_attrs: Vec<(String, String)>,
    /// F4: one edge appears and one disappears at the fault time, as (client, server, port).
    pub edge_added: (u64, u64, u16),
    pub edge_removed: (u64, u64, u16),
    /// F4: an edge that was true earlier than it was recorded.
    pub late_edge: (u64, u64, u16),
    pub late_valid_from_ns: i64,
    pub late_recorded_ns: i64,
    pub topology_probe_entity: u64,
    /// F5: one series steps up, and three from the candidate pool follow it.
    pub anomaly_series: u64,
    pub correlated_series: Vec<u64>,
    pub candidate_pool: Vec<u64>,
    /// One instance's histogram buckets restart from zero at `reset_ns`.
    pub reset_series_group: Vec<u64>,
    pub reset_ns: i64,
    pub needle_trace_id: String,
    pub needle_request_id: String,
    pub needle_token: String,
}

/// How long a planted fault stays active.
pub const FAULT_SECONDS: i64 = 1_800;
/// How often faults F2, F3 and F5 recur during live ingest.
pub const RECURRENCE_SECONDS: i64 = 1_800;
/// Failure share of spans that match the planted attribute pair, and of every other span.
pub const SKEW_ERROR_RATE: f64 = 0.20;
pub const BASE_ERROR_RATE: f64 = 0.01;
/// Lines per instance per second of the planted template.
pub const NEW_TEMPLATE_LINES_PER_S: i64 = 5;
/// How much the anomaly series and its followers rise.
pub const ANOMALY_FACTOR: f64 = 4.0;
pub const FOLLOWER_FACTOR: f64 = 3.0;
