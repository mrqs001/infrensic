//! OpenTelemetry data as the collector's file exporter writes it: one JSON object per line.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::{Counts, LogRow, MetricKind, MetricRow, SnapshotError, SnapshotWriter, SpanRow, SpanSource, Temporality, sorted_files};

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// An OTLP attribute value, whatever its type, as text.
fn any_value(value: &Value) -> String {
    for key in ["stringValue", "intValue", "doubleValue", "boolValue"] {
        if let Some(v) = value.get(key) {
            return text(v);
        }
    }
    String::new()
}

fn attributes(holder: &Value) -> BTreeMap<String, String> {
    holder
        .get("attributes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|a| Some((a.get("key")?.as_str()?.to_string(), any_value(a.get("value")?))))
        .collect()
}

/// Numbers arrive as JSON numbers or as decimal strings.
fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn nanos(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        _ => 0,
    }
}

fn list<'a>(holder: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    holder.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// The entity a resource stands for: its service, or else the node it describes.
fn entity_of(resource: &BTreeMap<String, String>) -> String {
    if let Some(service) = resource.get("service.name").filter(|s| !s.is_empty()) {
        return service.clone();
    }
    match resource.get("k8s.node.name").or_else(|| resource.get("host.name")) {
        Some(node) => format!("node/{node}"),
        None => "unknown".to_string(),
    }
}

fn optional(id: Option<&Value>) -> Option<String> {
    id.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn span_kind(kind: Option<&Value>) -> &'static str {
    match kind.and_then(Value::as_u64) {
        Some(1) => "internal",
        Some(2) => "server",
        Some(3) => "client",
        Some(4) => "producer",
        Some(5) => "consumer",
        _ => "unspecified",
    }
}

fn temporality(holder: &Value) -> Temporality {
    match holder.get("aggregationTemporality").and_then(Value::as_u64) {
        Some(1) => Temporality::Delta,
        Some(2) => Temporality::Cumulative,
        _ => Temporality::Unspecified,
    }
}

fn spans(batch: &Value, out: &mut SnapshotWriter) {
    for resource_spans in list(batch, "resourceSpans") {
        let resource = attributes(resource_spans.get("resource").unwrap_or(&Value::Null));
        let (entity, namespace) = (entity_of(&resource), resource.get("k8s.namespace.name").cloned());
        for span in list(resource_spans, "scopeSpans").flat_map(|scope| list(scope, "spans")) {
            let name = text(span.get("name").unwrap_or(&Value::Null));
            if !out.keep(namespace.as_deref(), &entity, &name) {
                continue;
            }
            let attrs = attributes(span);
            let start = nanos(span.get("startTimeUnixNano"));
            out.span(SpanRow {
                ts_ns: start,
                trace_id: optional(span.get("traceId")),
                span_id: optional(span.get("spanId")),
                parent_id: optional(span.get("parentSpanId")),
                entity: entity.clone(),
                name,
                kind: span_kind(span.get("kind")).to_string(),
                duration_ns: nanos(span.get("endTimeUnixNano")).saturating_sub(start),
                error: span.get("status").and_then(|s| s.get("code")).and_then(Value::as_u64) == Some(2),
                peer: ["peer.service", "server.address", "net.peer.name"].iter().find_map(|k| attrs.get(*k).cloned()),
                source: SpanSource::Otel,
            });
        }
    }
}

fn metrics(batch: &Value, out: &mut SnapshotWriter) {
    for resource_metrics in list(batch, "resourceMetrics") {
        let resource = attributes(resource_metrics.get("resource").unwrap_or(&Value::Null));
        let (entity, namespace) = (entity_of(&resource), resource.get("k8s.namespace.name").cloned());
        for metric in list(resource_metrics, "scopeMetrics").flat_map(|scope| list(scope, "metrics")) {
            let name = text(metric.get("name").unwrap_or(&Value::Null));
            if !out.keep(namespace.as_deref(), &entity, &name) {
                continue;
            }
            let unit = text(metric.get("unit").unwrap_or(&Value::Null));
            let row = |kind, temporality, monotonic, ts_ns, labels, value| MetricRow { ts_ns, entity: entity.clone(), metric: name.clone(), kind, unit: unit.clone(), temporality, monotonic, labels, value };
            if let Some(gauge) = metric.get("gauge") {
                for point in list(gauge, "dataPoints") {
                    let value = number(point.get("asDouble")).or_else(|| number(point.get("asInt"))).unwrap_or(0.0);
                    out.metric(row(MetricKind::Gauge, Temporality::Unspecified, false, nanos(point.get("timeUnixNano")), attributes(point), value));
                }
            }
            if let Some(sum) = metric.get("sum") {
                let monotonic = sum.get("isMonotonic").and_then(Value::as_bool).unwrap_or(false);
                for point in list(sum, "dataPoints") {
                    let value = number(point.get("asDouble")).or_else(|| number(point.get("asInt"))).unwrap_or(0.0);
                    out.metric(row(MetricKind::Sum, temporality(sum), monotonic, nanos(point.get("timeUnixNano")), attributes(point), value));
                }
            }
            if let Some(histogram) = metric.get("histogram") {
                let temporality = temporality(histogram);
                for point in list(histogram, "dataPoints") {
                    let (ts_ns, labels) = (nanos(point.get("timeUnixNano")), attributes(point));
                    let bounds: Vec<f64> = list(point, "explicitBounds").filter_map(|b| number(Some(b))).collect();
                    // One row per bucket, counted up to its bound, so `le` means what it says.
                    let mut running = 0.0;
                    for (i, count) in list(point, "bucketCounts").enumerate() {
                        running += number(Some(count)).unwrap_or(0.0);
                        let mut with_le = labels.clone();
                        with_le.insert("le".to_string(), bounds.get(i).map_or("+Inf".to_string(), |b| b.to_string()));
                        out.metric(row(MetricKind::HistogramBucket, temporality, true, ts_ns, with_le, running));
                    }
                    out.metric(row(MetricKind::HistogramCount, temporality, true, ts_ns, labels.clone(), number(point.get("count")).unwrap_or(0.0)));
                    out.metric(row(MetricKind::HistogramSum, temporality, false, ts_ns, labels, number(point.get("sum")).unwrap_or(0.0)));
                }
            }
        }
    }
}

fn logs(batch: &Value, out: &mut SnapshotWriter) {
    for resource_logs in list(batch, "resourceLogs") {
        let resource = attributes(resource_logs.get("resource").unwrap_or(&Value::Null));
        let (entity, namespace) = (entity_of(&resource), resource.get("k8s.namespace.name").cloned());
        for record in list(resource_logs, "scopeLogs").flat_map(|scope| list(scope, "logRecords")) {
            let body = record.get("body").map(any_value).unwrap_or_default();
            if !out.keep(namespace.as_deref(), &entity, &body) {
                continue;
            }
            let ts_ns = match nanos(record.get("timeUnixNano")) {
                0 => nanos(record.get("observedTimeUnixNano")),
                ts => ts,
            };
            out.log(LogRow { ts_ns, entity: entity.clone(), severity: record.get("severityNumber").and_then(Value::as_u64).unwrap_or(0) as u8, body });
        }
    }
}

/// Reads every `*.jsonl` file of a directory. Each line is one export batch of spans, metrics or logs.
pub fn from_otlp_json(dir: &Path, out: &mut SnapshotWriter) -> Result<Counts, SnapshotError> {
    for file in sorted_files(dir, "jsonl") {
        for (line, late) in out.lines(&file)? {
            let Ok(batch) = serde_json::from_str::<Value>(&line) else {
                out.counts.unreadable += 1;
                continue;
            };
            out.set_late(late);
            spans(&batch, out);
            metrics(&batch, out);
            logs(&batch, out);
        }
    }
    out.set_late(false);
    Ok(out.counts)
}
