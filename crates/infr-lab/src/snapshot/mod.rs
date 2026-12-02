//! One typed snapshot format for everything the lab collects, whatever the target.
//!
//! Collectors leave raw files. The normalisers here turn them into six kinds of rows. A case is
//! then cut from those rows at the decision time: what a predictor may read is what an operator
//! could have known at that moment, and nothing later.

mod agent;
mod case;
mod changes;
mod journald;
mod otlp;
mod prom;
mod scrub;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use agent::{agent_services, from_access_log, from_agent_jsonl};
pub use case::{CaseMeta, CaseView, build_case, new_case_id, read_telemetry};
pub use changes::{from_host_watch, from_k8s_watch};
pub use journald::from_journald_json;
pub use otlp::from_otlp_json;
pub use prom::from_prom_text;
pub use scrub::is_lab_artifact;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MetricKind {
    Gauge,
    Sum,
    HistogramBucket,
    HistogramCount,
    HistogramSum,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Temporality {
    Cumulative,
    Delta,
    Unspecified,
}

/// One sample. Counters are stored as they arrived, resets included. Nothing here is a rate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetricRow {
    pub ts_ns: u64,
    pub entity: String,
    pub metric: String,
    pub kind: MetricKind,
    pub unit: String,
    pub temporality: Temporality,
    pub monotonic: bool,
    pub labels: BTreeMap<String, String>,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogRow {
    pub ts_ns: u64,
    pub entity: String,
    /// OpenTelemetry severity number.
    pub severity: u8,
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SpanSource {
    Otel,
    /// A request the agent saw in the kernel. It has no trace context, and is a valid observation.
    Agent,
    AccessLog,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpanRow {
    /// When the span started.
    pub ts_ns: u64,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    pub parent_id: Option<String>,
    pub entity: String,
    pub name: String,
    pub kind: String,
    pub duration_ns: u64,
    pub error: bool,
    pub peer: Option<String>,
    pub source: SpanSource,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangeRow {
    pub ts_ns: u64,
    pub entity: String,
    pub kind: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeRow {
    pub ts_ns: u64,
    pub client: Option<String>,
    pub server: Option<String>,
    pub server_addr: String,
    pub conns: u64,
}

/// A stretch in which a source that should have been reporting was not. A missing signal is
/// written down, so it can never pass for a healthy zero.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GapRow {
    pub from_ns: u64,
    pub to_ns: u64,
    pub signal: String,
    pub entity: Option<String>,
    pub reason: String,
    /// True when the gap had not ended at the moment the case was cut. `to_ns` is then that
    /// moment, because nobody knew yet when the gap would end.
    #[serde(default)]
    pub open: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub metrics: Vec<MetricRow>,
    pub logs: Vec<LogRow>,
    pub spans: Vec<SpanRow>,
    pub changes: Vec<ChangeRow>,
    pub edges: Vec<EdgeRow>,
    pub gaps: Vec<GapRow>,
}

impl Snapshot {
    pub fn extend(&mut self, other: Snapshot) {
        self.metrics.extend(other.metrics);
        self.logs.extend(other.logs);
        self.spans.extend(other.spans);
        self.changes.extend(other.changes);
        self.edges.extend(other.edges);
        self.gaps.extend(other.gaps);
    }

    /// Puts every kind of row in time order. Rows of one moment keep the order they were read in,
    /// which is fixed, so the same inputs always give the same files.
    pub fn sort(&mut self) {
        self.metrics.sort_by(|a, b| (a.ts_ns, &a.entity, &a.metric).cmp(&(b.ts_ns, &b.entity, &b.metric)));
        self.logs.sort_by(|a, b| (a.ts_ns, &a.entity).cmp(&(b.ts_ns, &b.entity)));
        self.spans.sort_by(|a, b| (a.ts_ns, &a.entity, &a.name).cmp(&(b.ts_ns, &b.entity, &b.name)));
        self.changes.sort_by(|a, b| (a.ts_ns, &a.entity, &a.kind).cmp(&(b.ts_ns, &b.entity, &b.kind)));
        self.edges.sort_by(|a, b| (a.ts_ns, &a.client, &a.server, &a.server_addr).cmp(&(b.ts_ns, &b.client, &b.server, &b.server_addr)));
        self.gaps.sort_by(|a, b| (a.from_ns, &a.signal, &a.entity).cmp(&(b.from_ns, &b.signal, &b.entity)));
    }
}

/// How many rows a normaliser produced, and how many it left out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Counts {
    pub metrics: u64,
    pub logs: u64,
    pub spans: u64,
    pub changes: u64,
    pub edges: u64,
    pub gaps: u64,
    /// Rows dropped by the source policy: the lab's own traces, and the sources every case leaves out.
    pub scrubbed: u64,
    /// Input lines that could not be read as what their file should hold.
    pub unreadable: u64,
}

#[derive(Debug)]
pub enum SnapshotError {
    Io(String),
    Malformed(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SnapshotError::Io(why) | SnapshotError::Malformed(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

pub(crate) fn io_error(path: &Path, e: impl fmt::Display) -> SnapshotError {
    SnapshotError::Io(format!("{}: {e}", path.display()))
}

/// Collects rows from the normalisers. It knows which part of each raw file had arrived by the
/// decision time, and keeps rows from later parts apart: an old event that arrived late was not
/// known at the decision time, whatever its own timestamp says.
pub struct SnapshotWriter {
    raw_root: PathBuf,
    /// Bytes of each raw file that had arrived by the decision time. `None` when the collector
    /// recorded no such boundary, and then everything counts as arrived.
    receipts: Option<BTreeMap<String, u64>>,
    late_now: bool,
    /// When the run ended, for sources that have to say something until the end.
    pub expect_until_ns: Option<u64>,
    pub received: Snapshot,
    pub late: Snapshot,
    pub counts: Counts,
}

impl SnapshotWriter {
    pub fn new(raw_root: &Path, expect_until_ns: Option<u64>) -> Result<SnapshotWriter, SnapshotError> {
        let receipts_file = raw_root.join("receipts.json");
        let receipts = match std::fs::read_to_string(&receipts_file) {
            Ok(text) => Some(serde_json::from_str(&text).map_err(|e| SnapshotError::Malformed(format!("{}: {e}", receipts_file.display())))?),
            Err(_) => None,
        };
        Ok(SnapshotWriter { raw_root: raw_root.to_path_buf(), receipts, late_now: false, expect_until_ns, received: Snapshot::default(), late: Snapshot::default(), counts: Counts::default() })
    }

    fn receipt(&self, path: &Path) -> Option<u64> {
        let relative = path.strip_prefix(&self.raw_root).unwrap_or(path).to_string_lossy().into_owned();
        self.receipts.as_ref().map(|r| r.get(&relative).copied().unwrap_or(0))
    }

    /// The lines of a raw file, each with whether it arrived after the decision time.
    pub fn lines(&self, path: &Path) -> Result<Vec<(String, bool)>, SnapshotError> {
        let text = std::fs::read_to_string(path).map_err(|e| io_error(path, e))?;
        let arrived = self.receipt(path);
        let mut offset = 0u64;
        Ok(text
            .split_inclusive('\n')
            .map(|line| {
                offset += line.len() as u64;
                (line.trim_end_matches('\n').to_string(), arrived.is_some_and(|bytes| offset > bytes))
            })
            .filter(|(line, _)| !line.trim().is_empty())
            .collect())
    }

    /// Whether a whole file arrived after the decision time.
    pub fn file_is_late(&self, path: &Path) -> bool {
        self.receipt(path).is_some_and(|bytes| bytes == 0)
    }

    /// Says where the rows that follow came from: a part of a file that had arrived, or a later part.
    pub fn set_late(&mut self, late: bool) {
        self.late_now = late;
    }

    /// Applies the source policy. Returns whether the row may be kept, and counts it when not.
    pub fn keep(&mut self, namespace: Option<&str>, entity: &str, text: &str) -> bool {
        let keep = !scrub::is_dropped_entity(entity) && !is_lab_artifact(namespace, entity, text);
        if !keep {
            self.counts.scrubbed += 1;
        }
        keep
    }

    fn side(&mut self) -> &mut Snapshot {
        if self.late_now { &mut self.late } else { &mut self.received }
    }

    pub fn metric(&mut self, row: MetricRow) {
        self.counts.metrics += 1;
        self.side().metrics.push(row);
    }

    pub fn log(&mut self, row: LogRow) {
        self.counts.logs += 1;
        self.side().logs.push(row);
    }

    pub fn span(&mut self, row: SpanRow) {
        self.counts.spans += 1;
        self.side().spans.push(row);
    }

    pub fn change(&mut self, row: ChangeRow) {
        self.counts.changes += 1;
        self.side().changes.push(row);
    }

    pub fn edge(&mut self, row: EdgeRow) {
        self.counts.edges += 1;
        self.side().edges.push(row);
    }

    pub fn gap(&mut self, row: GapRow) {
        self.counts.gaps += 1;
        self.side().gaps.push(row);
    }
}

fn sorted_files(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x == extension)).collect();
    files.sort();
    files
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Runs every normaliser over a run's `raw/` directory. Returns the rows that had arrived by the
/// decision time, the rows that arrived later, and the counts. A source with no file is skipped.
pub fn normalise_raw(raw: &Path, expect_until_ns: Option<u64>) -> Result<(Snapshot, Snapshot, Counts), SnapshotError> {
    let mut out = SnapshotWriter::new(raw, expect_until_ns)?;
    if raw.join("otlp").is_dir() {
        from_otlp_json(&raw.join("otlp"), &mut out)?;
    }
    let mut hosts: Vec<PathBuf> = std::fs::read_dir(raw.join("prom")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    hosts.sort();
    for host in hosts {
        from_prom_text(&host, &stem(&host), &mut out)?;
    }
    let units: BTreeMap<String, String> = match std::fs::read_to_string(raw.join("units.json")) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| SnapshotError::Malformed(format!("units.json: {e}")))?,
        Err(_) => BTreeMap::new(),
    };
    for file in sorted_files(&raw.join("journald"), "jsonl") {
        from_journald_json(&file, &units, &mut out)?;
    }
    let agent_files = sorted_files(&raw.join("agent"), "jsonl");
    let fleet = agent_services(&agent_files, &mut out)?;
    for file in &agent_files {
        from_agent_jsonl(file, &fleet, &mut out)?;
    }
    for file in sorted_files(&raw.join("access"), "log") {
        from_access_log(&file, &stem(&file), &mut out)?;
    }
    if raw.join("k8s-watch.jsonl").is_file() {
        from_k8s_watch(&raw.join("k8s-watch.jsonl"), &mut out)?;
    }
    for file in sorted_files(&raw.join("host-watch"), "jsonl") {
        from_host_watch(&file, &stem(&file), &mut out)?;
    }
    // Gaps the collector itself declared: a source that delivered nothing leaves no file to find a gap in.
    if raw.join("gaps.jsonl").is_file() {
        for (line, _) in out.lines(&raw.join("gaps.jsonl"))? {
            match serde_json::from_str::<GapRow>(&line) {
                Ok(gap) => out.gap(gap),
                Err(_) => out.counts.unreadable += 1,
            }
        }
    }
    out.received.sort();
    out.late.sort();
    Ok((out.received, out.late, out.counts))
}
