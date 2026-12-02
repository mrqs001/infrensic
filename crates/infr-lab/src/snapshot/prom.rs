//! Prometheus text exposition, one scrape per file. The file's name is the scrape time in nanoseconds.

use std::collections::BTreeMap;
use std::path::Path;

use super::{Counts, MetricKind, MetricRow, SnapshotError, SnapshotWriter, Temporality, io_error, sorted_files, stem};

/// `name{a="b",c="d"} 1.5` into its three parts.
fn parse_sample(line: &str) -> Option<(String, BTreeMap<String, String>, f64)> {
    let (head, rest) = match line.find('{') {
        Some(open) => {
            let close = line.rfind('}')?;
            (&line[..open], (&line[open + 1..close], line[close + 1..].trim()))
        }
        None => {
            let (name, value) = line.split_once(char::is_whitespace)?;
            (name, ("", value.trim()))
        }
    };
    let mut labels = BTreeMap::new();
    let mut remaining = rest.0;
    while let Some(eq) = remaining.find("=\"") {
        let key = remaining[..eq].trim_matches(|c: char| c == ',' || c.is_whitespace()).to_string();
        let after = &remaining[eq + 2..];
        // A label value ends at the first quote that is not escaped.
        let mut end = None;
        let mut escaped = false;
        for (i, c) in after.char_indices() {
            match (c, escaped) {
                ('\\', false) => escaped = true,
                ('"', false) => {
                    end = Some(i);
                    break;
                }
                _ => escaped = false,
            }
        }
        let end = end?;
        labels.insert(key, after[..end].replace("\\\"", "\"").replace("\\\\", "\\"));
        remaining = &after[end + 1..];
    }
    let value = rest.1.split_whitespace().next()?.parse().ok()?;
    Some((head.trim().to_string(), labels, value))
}

/// Reads every scrape of one host. Metric types come from the `# TYPE` lines of the same file.
pub fn from_prom_text(dir: &Path, host: &str, out: &mut SnapshotWriter) -> Result<Counts, SnapshotError> {
    let entity = format!("node/{host}");
    for file in sorted_files(dir, "prom") {
        let Ok(ts_ns) = stem(&file).parse::<u64>() else {
            out.counts.unreadable += 1;
            continue;
        };
        out.set_late(out.file_is_late(&file));
        let text = std::fs::read_to_string(&file).map_err(|e| io_error(&file, e))?;
        let mut types: BTreeMap<String, String> = BTreeMap::new();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(declared) = line.strip_prefix("# TYPE ") {
                if let Some((name, kind)) = declared.split_once(' ') {
                    types.insert(name.to_string(), kind.trim().to_string());
                }
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            let Some((name, labels, value)) = parse_sample(line) else {
                out.counts.unreadable += 1;
                continue;
            };
            // A histogram's samples carry a suffix. Its type is declared under the bare name.
            let histogram_part = ["_bucket", "_count", "_sum"].iter().find_map(|suffix| {
                let base = name.strip_suffix(suffix)?;
                (types.get(base).map(String::as_str) == Some("histogram")).then(|| (base.to_string(), *suffix))
            });
            let (metric, kind, temporality, monotonic) = match (&histogram_part, types.get(&name).map(String::as_str)) {
                (Some((base, "_bucket")), _) => (base.clone(), MetricKind::HistogramBucket, Temporality::Cumulative, true),
                (Some((base, "_count")), _) => (base.clone(), MetricKind::HistogramCount, Temporality::Cumulative, true),
                (Some((base, _)), _) => (base.clone(), MetricKind::HistogramSum, Temporality::Cumulative, false),
                (None, Some("counter")) => (name.clone(), MetricKind::Sum, Temporality::Cumulative, true),
                (None, _) => (name.clone(), MetricKind::Gauge, Temporality::Unspecified, false),
            };
            // A value that is not a number cannot be written to a case and read back.
            let value: f64 = value;
            if !value.is_finite() {
                out.counts.unreadable += 1;
                continue;
            }
            // A label can name a unit or a process, so labels are checked like the metric's name.
            let named: String = labels.values().map(String::as_str).chain([metric.as_str()]).collect::<Vec<_>>().join(" ");
            if !out.keep(None, &entity, &named) {
                continue;
            }
            out.metric(MetricRow { ts_ns, entity: entity.clone(), metric, kind, unit: String::new(), temporality, monotonic, labels, value });
        }
    }
    out.set_late(false);
    Ok(out.counts)
}
