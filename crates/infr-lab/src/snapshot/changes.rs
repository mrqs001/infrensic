//! Changes, from the two watchers and from nowhere else. The injector never writes a change
//! record: a change is in a case because an observer saw it, on every run, controls included.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::{ChangeRow, Counts, GapRow, SnapshotError, SnapshotWriter};

fn text<'a>(value: &'a Value, path: &[&str]) -> &'a str {
    path.iter().try_fold(value, |v, key| v.get(key)).and_then(Value::as_str).unwrap_or("")
}

/// What about a workload object is worth a change row when it differs from the last sight of it.
#[derive(PartialEq)]
struct Workload {
    images: BTreeMap<String, String>,
    env: String,
    resources: String,
    replicas: Option<u64>,
    restarted_at: String,
}

fn workload(object: &Value) -> Workload {
    let containers = object.pointer("/spec/template/spec/containers").and_then(Value::as_array).cloned().unwrap_or_default();
    let field = |name: &str| containers.iter().map(|c| c.get(name).cloned().unwrap_or(Value::Null).to_string()).collect::<Vec<_>>().join("|");
    Workload {
        images: containers.iter().map(|c| (text(c, &["name"]).to_string(), text(c, &["image"]).to_string())).collect(),
        env: field("env"),
        resources: field("resources"),
        replicas: object.pointer("/spec/replicas").and_then(Value::as_u64),
        restarted_at: object.pointer("/spec/template/metadata/annotations/kubectl.kubernetes.io~1restartedAt").and_then(Value::as_str).unwrap_or("").to_string(),
    }
}

/// Reads a watch of workload objects: one event per line, with the time it was received. An
/// object's first sight is not a change. A line of type `GAP` is the watcher saying it was
/// disconnected, and becomes a gap row.
pub fn from_k8s_watch(file: &Path, out: &mut SnapshotWriter) -> Result<Counts, SnapshotError> {
    let mut seen: BTreeMap<(String, String, String), Workload> = BTreeMap::new();
    for (line, late) in out.lines(file)? {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            out.counts.unreadable += 1;
            continue;
        };
        out.set_late(late);
        let ts_ns = event.get("received_ns").and_then(Value::as_u64).unwrap_or(0);
        if text(&event, &["type"]) == "GAP" {
            let at = |key: &str| event.get(key).and_then(Value::as_u64).unwrap_or(ts_ns);
            out.gap(GapRow { from_ns: at("from_ns"), to_ns: at("to_ns"), signal: "k8s-watch".to_string(), entity: None, reason: text(&event, &["reason"]).to_string(), open: false });
            continue;
        }
        let object = event.get("object").unwrap_or(&Value::Null);
        let (kind, namespace, name) = (text(object, &["kind"]), text(object, &["metadata", "namespace"]), text(object, &["metadata", "name"]));
        let labels = object.pointer("/metadata/labels");
        let label = |key: &str| labels.and_then(|l| l.get(key)).and_then(Value::as_str);
        let entity = label("app.kubernetes.io/component").or(label("app.kubernetes.io/name")).unwrap_or(name).to_string();
        // Chaos Mesh's own objects, by namespace, by kind or by name.
        if !out.keep(Some(namespace), &entity, name) || kind.contains("Chaos") {
            if kind.contains("Chaos") {
                out.counts.scrubbed += 1;
            }
            continue;
        }
        let now = workload(object);
        let key = (kind.to_string(), namespace.to_string(), name.to_string());
        if let Some(before) = seen.get(&key) {
            let mut change = |kind: &str, detail: String| out.change(ChangeRow { ts_ns, entity: entity.clone(), kind: kind.to_string(), detail });
            for (container, image) in &now.images {
                if before.images.get(container) != Some(image) {
                    change("image", format!("container {container}: {} -> {image}", before.images.get(container).map_or("none", String::as_str)));
                }
            }
            if before.env != now.env {
                change("env", "the environment of a container changed".to_string());
            }
            if before.resources != now.resources {
                change("resources", "the resource requests or limits of a container changed".to_string());
            }
            if before.replicas != now.replicas {
                change("replicas", format!("{} -> {}", before.replicas.map_or("unset".to_string(), |n| n.to_string()), now.replicas.map_or("unset".to_string(), |n| n.to_string())));
            }
            if before.restarted_at != now.restarted_at {
                change("rollout", format!("restart requested at {}", now.restarted_at));
            }
        }
        seen.insert(key, now);
    }
    out.set_late(false);
    Ok(out.counts)
}

/// Reads periodic fingerprints of one host's unit files, drop-ins, binaries and package list. A row
/// is emitted when a fingerprint differs from the one before it. The first sight is not a change.
pub fn from_host_watch(file: &Path, host: &str, out: &mut SnapshotWriter) -> Result<Counts, SnapshotError> {
    let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
    for (line, late) in out.lines(file)? {
        let Ok(print) = serde_json::from_str::<Value>(&line) else {
            out.counts.unreadable += 1;
            continue;
        };
        let (kind, name, sha) = (text(&print, &["kind"]).to_string(), text(&print, &["name"]).to_string(), text(&print, &["sha256"]).to_string());
        let entity = match text(&print, &["entity"]) {
            "" => format!("node/{host}"),
            entity => entity.to_string(),
        };
        if !out.keep(None, &entity, &name) {
            continue;
        }
        let changed = seen.insert((kind.clone(), name.clone()), sha.clone()).is_some_and(|before| before != sha);
        if changed {
            out.set_late(late);
            out.change(ChangeRow { ts_ns: print.get("ts_ns").and_then(Value::as_u64).unwrap_or(0), entity, kind, detail: format!("{name} changed") });
        }
    }
    out.set_late(false);
    Ok(out.counts)
}
