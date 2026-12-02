//! The agent's own records, and the lab services' access logs.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use infr_model::{ConnEvent, ConnRecord, EntityId, Proto, Record, Role, ServiceRecord};

use super::{Counts, EdgeRow, GapRow, MetricKind, MetricRow, SnapshotError, SnapshotWriter, SpanRow, SpanSource, Temporality, stem};
use crate::join::join_conns;

/// The agent writes stats every 10 seconds. Three missed in a row is a gap.
const STATS_GAP_NS: u64 = 30_000_000_000;

fn count_metric(ts_ns: u64, entity: &str, metric: &str, value: f64) -> MetricRow {
    MetricRow { ts_ns, entity: entity.to_string(), metric: metric.to_string(), kind: MetricKind::Sum, unit: "1".to_string(), temporality: Temporality::Delta, monotonic: false, labels: BTreeMap::new(), value }
}

/// Every service record in a set of agent files. An edge names its server from these, because
/// the host a connection leaves knows the address it called and only the host it reaches knows
/// what listens there.
/// Each comes with whether it arrived after the decision time. A description that arrived late
/// names nothing that arrived in time: the same input up to the decision time has to give the
/// same case, whatever arrives afterwards.
pub fn agent_services(files: &[std::path::PathBuf], out: &mut SnapshotWriter) -> Result<Vec<(ServiceRecord, bool)>, SnapshotError> {
    let mut services = Vec::new();
    for file in files {
        for (line, late) in out.lines(file)? {
            if let Ok(Record::Service(s)) = serde_json::from_str::<Record>(&line) {
                services.push((s, late));
            }
        }
    }
    Ok(services)
}

/// Reads one host's agent output. The file's name is the host's name. `fleet` holds the service
/// records of every host of the run, this one included.
///
/// Requests seen on the server side become spans with no trace context. Client connections become
/// edges between named services, and failed connects and retransmits become counts on the client.
/// A stretch with no stats record is a gap: an agent that says nothing is not a quiet host.
pub fn from_agent_jsonl(file: &Path, fleet: &[(ServiceRecord, bool)], out: &mut SnapshotWriter) -> Result<Counts, SnapshotError> {
    let host = format!("node/{}", stem(file));
    let mut records: Vec<(Record, bool)> = Vec::new();
    for (line, late) in out.lines(file)? {
        match serde_json::from_str::<Record>(&line) {
            Ok(record) => records.push((record, late)),
            Err(_) => out.counts.unreadable += 1,
        }
    }
    let services: Vec<(&ServiceRecord, bool)> = records.iter().filter_map(|(r, late)| if let Record::Service(s) = r { Some((s, *late)) } else { None }).collect();
    let names = |with_late: bool| -> HashMap<EntityId, &str> { services.iter().filter(|(_, late)| with_late || !late).map(|(s, _)| (s.instance, s.name.as_str())).collect() };
    let (names_in_time, names_in_all) = (names(false), names(true));

    let mut stats_times: Vec<u64> = Vec::new();
    for (record, late) in &records {
        out.set_late(*late);
        let name_of = if *late { &names_in_all } else { &names_in_time };
        match record {
            Record::Request(r) if r.role == Role::Server => {
                let Some(entity) = name_of.get(&r.instance) else { continue };
                let name = format!("{} {}", r.method, r.target).trim().to_string();
                if !out.keep(None, entity, &name) {
                    continue;
                }
                let error = match r.proto {
                    Proto::Http1 => r.status >= 500,
                    Proto::Postgres => r.status != 0,
                };
                out.span(SpanRow {
                    ts_ns: r.ts_ns,
                    trace_id: None,
                    span_id: None,
                    parent_id: None,
                    entity: entity.to_string(),
                    name,
                    kind: "server".to_string(),
                    duration_ns: r.duration_ns,
                    error,
                    peer: None,
                    source: SpanSource::Agent,
                });
            }
            Record::Conn(c) if c.role == Role::Client => {
                let Some(entity) = name_of.get(&c.instance) else { continue };
                if c.event == ConnEvent::Failed {
                    out.metric(count_metric(c.ts_ns, entity, "conn.failed", 1.0));
                }
                if c.event == ConnEvent::Close && c.retransmits > 0 {
                    out.metric(count_metric(c.ts_ns, entity, "conn.retransmits", f64::from(c.retransmits)));
                }
            }
            Record::Stats(s) => stats_times.push(s.ts_ns),
            _ => {}
        }
    }

    // Edges, joined separately for what had arrived and for what came later.
    for wanted_late in [false, true] {
        let conns: Vec<ConnRecord> = records
            .iter()
            .filter(|(_, late)| *late == wanted_late)
            .filter_map(|(r, _)| if let Record::Conn(c) = r { Some(c.clone()) } else { None })
            .filter(|c| c.role == Role::Client && matches!(c.event, ConnEvent::Open | ConnEvent::Existing))
            .collect();
        let mut edges: BTreeMap<(Option<String>, Option<String>, String), (u64, u64)> = BTreeMap::new();
        let known: Vec<ServiceRecord> = fleet.iter().filter(|(_, late)| wanted_late || !late).map(|(s, _)| s.clone()).collect();
        for (joined, conn) in join_conns(&known, &conns).into_iter().zip(&conns) {
            let key = (joined.client_name, joined.server_name, format!("{}:{}", joined.server_addr.ip, joined.server_addr.port));
            let slot = edges.entry(key).or_insert((conn.ts_ns, 0));
            slot.0 = slot.0.min(conn.ts_ns);
            slot.1 += 1;
        }
        out.set_late(wanted_late);
        for ((client, server, server_addr), (ts_ns, conns)) in edges {
            out.edge(EdgeRow { ts_ns, client, server, server_addr, conns });
        }
    }

    // Gaps go with the rows that had arrived. The case builder decides how much of each was
    // known at the decision time.
    out.set_late(false);
    stats_times.sort_unstable();
    let gap = |from_ns: u64, to_ns: u64, reason: &str| GapRow { from_ns, to_ns, signal: "agent".to_string(), entity: Some(host.clone()), reason: reason.to_string(), open: false };
    for pair in stats_times.windows(2) {
        if pair[1] - pair[0] > STATS_GAP_NS {
            out.gap(gap(pair[0], pair[1], "no stats from the agent"));
        }
    }
    if let (Some(last), Some(until)) = (stats_times.last(), out.expect_until_ns)
        && until.saturating_sub(*last) > STATS_GAP_NS
    {
        out.gap(gap(*last, until, "the agent stopped reporting"));
    }
    Ok(out.counts)
}

/// Reads a lab service's access log: one line per request, as time, peer and status.
pub fn from_access_log(file: &Path, entity: &str, out: &mut SnapshotWriter) -> Result<Counts, SnapshotError> {
    for (line, late) in out.lines(file)? {
        let mut parts = line.split_whitespace();
        let (Some(ts_ns), Some(peer), Some(status)) = (parts.next().and_then(|t| t.parse::<u64>().ok()), parts.next(), parts.next().and_then(|s| s.parse::<u16>().ok())) else {
            out.counts.unreadable += 1;
            continue;
        };
        if !out.keep(None, entity, "") {
            continue;
        }
        out.set_late(late);
        out.span(SpanRow {
            ts_ns,
            trace_id: None,
            span_id: None,
            parent_id: None,
            entity: entity.to_string(),
            name: "request".to_string(),
            kind: "server".to_string(),
            duration_ns: 0,
            error: !(200..400).contains(&status),
            peer: Some(peer.to_string()),
            source: SpanSource::AccessLog,
        });
    }
    out.set_late(false);
    Ok(out.counts)
}
