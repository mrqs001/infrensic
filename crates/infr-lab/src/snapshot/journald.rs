//! The systemd journal, as `journalctl -o json` writes it.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::scrub::is_login_session;
use super::{Counts, LogRow, SnapshotError, SnapshotWriter};

/// A syslog priority as an OpenTelemetry severity number.
fn severity(priority: Option<&str>) -> u8 {
    match priority.and_then(|p| p.parse::<u8>().ok()) {
        Some(0..=2) => 21, // emergency, alert, critical
        Some(3) => 17,
        Some(4) => 13,
        Some(5 | 6) => 9,
        Some(7) => 5,
        _ => 0,
    }
}

/// A journal message is a string, or an array of bytes when it is not valid text.
fn message(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(bytes)) => String::from_utf8_lossy(&bytes.iter().filter_map(|b| b.as_u64().map(|n| n as u8)).collect::<Vec<u8>>()).into_owned(),
        _ => String::new(),
    }
}

/// Reads one host's journal. A line belongs to the entity its unit maps to, or to the host.
pub fn from_journald_json(file: &Path, unit_to_entity: &BTreeMap<String, String>, out: &mut SnapshotWriter) -> Result<Counts, SnapshotError> {
    for (line, late) in out.lines(file)? {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            out.counts.unreadable += 1;
            continue;
        };
        let field = |name: &str| entry.get(name).and_then(Value::as_str);
        let unit = field("_SYSTEMD_UNIT").unwrap_or("");
        let body = message(entry.get("MESSAGE"));
        let entity = match unit_to_entity.get(unit) {
            Some(entity) => entity.clone(),
            None => format!("node/{}", field("_HOSTNAME").unwrap_or("unknown")),
        };
        if is_login_session(field, &body) {
            out.counts.scrubbed += 1;
            continue;
        }
        // A unit's own name can be the lab's, as with the timer that expires a fault: the unit
        // that wrote the line, or the unit a line from the service manager is about.
        if !out.keep(None, &entity, &body) || !out.keep(None, unit, "") || !out.keep(None, field("UNIT").unwrap_or(""), "") {
            continue;
        }
        let micros: u64 = field("__REALTIME_TIMESTAMP").and_then(|t| t.parse().ok()).unwrap_or(0);
        out.set_late(late);
        out.log(LogRow { ts_ns: micros * 1_000, entity, severity: severity(field("PRIORITY")), body });
    }
    out.set_late(false);
    Ok(out.counts)
}
