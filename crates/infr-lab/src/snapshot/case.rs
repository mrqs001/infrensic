//! Cutting a case out of a run: what was known at the decision time, and nothing else.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ChangeRow, Counts, EdgeRow, GapRow, LogRow, MetricRow, Snapshot, SnapshotError, SpanRow, io_error, normalise_raw};
use crate::scenario::Target;

/// Everything a predictor is told about a case besides its telemetry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseMeta {
    /// Opaque. It says nothing about the scenario.
    pub case_id: String,
    pub target: Target,
    pub view_start_ns: u64,
    pub alert_ns: u64,
    pub decision_ns: u64,
}

impl CaseMeta {
    /// The meta the runner saved beside the raw inputs, if it did.
    pub fn read(raw_dir: &Path) -> Option<CaseMeta> {
        serde_json::from_str(&std::fs::read_to_string(raw_dir.join("case-meta.json")).ok()?).ok()
    }
}

/// `c-` and twelve random hex digits.
pub fn new_case_id() -> String {
    let mut bytes = [0u8; 6];
    if let Ok(mut random) = std::fs::File::open("/dev/urandom") {
        let _ = random.read_exact(&mut bytes);
    }
    format!("c-{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn write_rows<T: Serialize>(path: &Path, rows: &[T], compress: bool) -> Result<(), SnapshotError> {
    let mut text = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut text, row).map_err(|e| io_error(path, e))?;
        text.push(b'\n');
    }
    let bytes = if compress { zstd::encode_all(&text[..], 3).map_err(|e| io_error(path, e))? } else { text };
    std::fs::File::create(path).and_then(|mut f| f.write_all(&bytes)).map_err(|e| io_error(path, e))
}

fn read_rows<T: DeserializeOwned>(path: &Path, compressed: bool) -> Result<Vec<T>, SnapshotError> {
    // Every telemetry file is written, an empty one included. A missing file is a broken case,
    // and reading it as "no rows" would let a predictor abstain on it and be right.
    let bytes = std::fs::read(path).map_err(|e| io_error(path, e))?;
    let text = if compressed { zstd::decode_all(&bytes[..]).map_err(|e| io_error(path, e))? } else { bytes };
    String::from_utf8_lossy(&text).lines().filter(|l| !l.is_empty()).map(|line| serde_json::from_str(line).map_err(|e| io_error(path, e))).collect()
}

fn write_telemetry(dir: &Path, rows: &Snapshot) -> Result<(), SnapshotError> {
    std::fs::create_dir_all(dir).map_err(|e| io_error(dir, e))?;
    write_rows(&dir.join("metrics.jsonl.zst"), &rows.metrics, true)?;
    write_rows(&dir.join("logs.jsonl.zst"), &rows.logs, true)?;
    write_rows(&dir.join("spans.jsonl.zst"), &rows.spans, true)?;
    write_rows(&dir.join("changes.jsonl"), &rows.changes, false)?;
    write_rows(&dir.join("edges.jsonl"), &rows.edges, false)?;
    write_rows(&dir.join("gaps.jsonl"), &rows.gaps, false)
}

/// Reads a telemetry directory written by `build_case`: a case's, or the `after` part of a key.
pub fn read_telemetry(dir: &Path) -> Result<Snapshot, SnapshotError> {
    Ok(Snapshot {
        metrics: read_rows(&dir.join("metrics.jsonl.zst"), true)?,
        logs: read_rows(&dir.join("logs.jsonl.zst"), true)?,
        spans: read_rows(&dir.join("spans.jsonl.zst"), true)?,
        changes: read_rows(&dir.join("changes.jsonl"), false)?,
        edges: read_rows(&dir.join("edges.jsonl"), false)?,
        gaps: read_rows(&dir.join("gaps.jsonl"), false)?,
    })
}

fn hash_tree(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> Result<(), SnapshotError> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).map_err(|e| io_error(dir, e))?.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            hash_tree(root, &path, out)?;
        } else if path.file_name().is_some_and(|n| n != "manifest.json") {
            let digest = Sha256::digest(std::fs::read(&path).map_err(|e| io_error(&path, e))?);
            out.insert(path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned(), digest.iter().map(|b| format!("{b:02x}")).collect());
        }
    }
    Ok(())
}

/// Splits one kind of row into what the case holds and what the key keeps for afterwards.
fn split<T>(rows: Vec<T>, in_case: impl Fn(&T) -> bool) -> (Vec<T>, Vec<T>) {
    rows.into_iter().partition(in_case)
}

/// How long a source has to have been silent before anyone could call it a gap.
const GAP_KNOWN_AFTER_NS: u64 = 30_000_000_000;

/// Builds `case/` and `key/after/` from a run's `raw/` directory.
///
/// A row is in the case when it had arrived by the decision time and happened inside the view:
/// a span has to have ended by then, since a span still running was not known yet. An edge only
/// has to have been seen by then. Everything else goes to `key/after`. A gap that was still open at the decision time is in the case with
/// that moment as its end, and marked open. The same raw inputs always give the same case.
pub fn build_case(run_dir: &Path, meta: &CaseMeta) -> Result<Counts, SnapshotError> {
    let raw = run_dir.join("raw");
    #[derive(Deserialize)]
    struct RunEnd {
        end_ns: u64,
    }
    let end_ns = std::fs::read_to_string(raw.join("run.json")).ok().and_then(|text| serde_json::from_str::<RunEnd>(&text).ok()).map(|r| r.end_ns);
    let (received, late, counts) = normalise_raw(&raw, end_ns)?;

    let (from, until) = (meta.view_start_ns, meta.decision_ns);
    let at = |ts_ns: u64| from <= ts_ns && ts_ns <= until;
    let (case_metrics, after_metrics) = split(received.metrics, |r: &MetricRow| at(r.ts_ns));
    let (case_logs, after_logs) = split(received.logs, |r: &LogRow| at(r.ts_ns));
    let (case_spans, after_spans) = split(received.spans, |r: &SpanRow| from <= r.ts_ns && r.ts_ns + r.duration_ns <= until);
    let (case_changes, after_changes) = split(received.changes, |r: &ChangeRow| at(r.ts_ns));
    // An edge is topology, dated by when it was first seen. One that was there before the view
    // began is still there.
    let (case_edges, after_edges) = split(received.edges, |r: &EdgeRow| r.ts_ns <= until);
    let (mut case_gaps, mut after_gaps) = (Vec::new(), Vec::new());
    for gap in received.gaps {
        // A silence is a gap once it has lasted long enough to be told from a pause. One that
        // began less than that before the decision time was not a gap yet, whatever came after.
        if gap.from_ns + GAP_KNOWN_AFTER_NS > until {
            after_gaps.push(gap);
        } else if gap.to_ns > until {
            case_gaps.push(GapRow { to_ns: until, open: true, ..gap.clone() });
            after_gaps.push(gap);
        } else {
            case_gaps.push(gap);
        }
    }
    let case = Snapshot { metrics: case_metrics, logs: case_logs, spans: case_spans, changes: case_changes, edges: case_edges, gaps: case_gaps };
    let mut after = Snapshot { metrics: after_metrics, logs: after_logs, spans: after_spans, changes: after_changes, edges: after_edges, gaps: after_gaps };
    after.extend(late);
    after.sort();

    let case_dir = run_dir.join("case");
    write_telemetry(&case_dir.join("telemetry"), &case)?;
    std::fs::write(case_dir.join("case.json"), serde_json::to_string_pretty(meta).map_err(|e| io_error(&case_dir, e))?).map_err(|e| io_error(&case_dir, e))?;
    write_telemetry(&run_dir.join("key/after"), &after)?;

    let mut hashes = BTreeMap::new();
    hash_tree(&raw, &raw, &mut hashes)?;
    let manifest = raw.join("manifest.json");
    std::fs::write(&manifest, serde_json::to_string_pretty(&hashes).map_err(|e| io_error(&manifest, e))?).map_err(|e| io_error(&manifest, e))?;
    Ok(counts)
}

/// A case as a predictor reads it. It opens `case/` and nothing above it.
pub struct CaseView {
    meta: CaseMeta,
    rows: Snapshot,
}

impl CaseView {
    pub fn open(case_dir: &Path) -> Result<CaseView, SnapshotError> {
        let file = case_dir.join("case.json");
        let meta = serde_json::from_str(&std::fs::read_to_string(&file).map_err(|e| io_error(&file, e))?).map_err(|e| io_error(&file, e))?;
        Ok(CaseView { meta, rows: read_telemetry(&case_dir.join("telemetry"))? })
    }

    /// A case held in memory, for tests and for predictors that build their own.
    pub fn from_parts(meta: CaseMeta, mut rows: Snapshot) -> CaseView {
        rows.sort();
        CaseView { meta, rows }
    }

    pub fn meta(&self) -> &CaseMeta {
        &self.meta
    }

    pub fn metrics(&self) -> impl Iterator<Item = MetricRow> + '_ {
        self.rows.metrics.iter().cloned()
    }

    pub fn logs(&self) -> impl Iterator<Item = LogRow> + '_ {
        self.rows.logs.iter().cloned()
    }

    pub fn spans(&self) -> impl Iterator<Item = SpanRow> + '_ {
        self.rows.spans.iter().cloned()
    }

    pub fn changes(&self) -> impl Iterator<Item = ChangeRow> + '_ {
        self.rows.changes.iter().cloned()
    }

    pub fn edges(&self) -> impl Iterator<Item = EdgeRow> + '_ {
        self.rows.edges.iter().cloned()
    }

    pub fn gaps(&self) -> impl Iterator<Item = GapRow> + '_ {
        self.rows.gaps.iter().cloned()
    }
}
