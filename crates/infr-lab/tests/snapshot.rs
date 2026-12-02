//! Raw collector output in, one typed snapshot out, cut at the moment a predictor is asked.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use infr_lab::scenario::Target;
use infr_lab::snapshot::*;
use infr_model::*;

const T0: u64 = 1_800_000_000_000_000_000;
const S: u64 = 1_000_000_000;
const T_DECISION: u64 = T0 + 840 * S;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/snapshot").join(name)
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A fresh run directory holding a copy of a fixture's raw inputs.
fn run_from(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&fixture(name), dir.path());
    dir
}

/// Every row the fixture's raw inputs yield, whenever they arrived.
fn normalise(name: &str) -> Snapshot {
    normalise_dir(&fixture(name).join("raw"))
}

fn normalise_dir(raw: &Path) -> Snapshot {
    let (mut received, late, _) = normalise_raw(raw, None).unwrap();
    received.extend(late);
    received
}

fn meta(case_id: &str) -> CaseMeta {
    CaseMeta { case_id: case_id.into(), target: Target::OtelDemo, view_start_ns: T0, alert_ns: T0 + 660 * S, decision_ns: T_DECISION }
}

#[test]
fn otlp_span_keeps_service_error_and_duration() {
    let s = normalise("otlp_small").spans;
    let checkout = s.iter().find(|r| r.entity == "checkout" && r.name == "PlaceOrder").unwrap();
    assert!(checkout.error && checkout.duration_ns == 1_250_000 && checkout.trace_id.is_some());
    assert_eq!((checkout.kind.as_str(), checkout.peer.as_deref(), checkout.source), ("server", Some("payment"), SpanSource::Otel));
    let client = s.iter().find(|r| r.name == "GetCart").unwrap();
    assert_eq!((client.kind.as_str(), client.error, client.parent_id.as_deref()), ("client", false, None));
}

#[test]
fn otlp_metric_without_service_goes_to_node() {
    assert!(normalise("otlp_small").metrics.iter().any(|m| m.entity == "node/k3s-2" && m.metric == "k8s.node.cpu.usage" && m.value == 0.42));
}

#[test]
fn otlp_log_keeps_severity_and_body() {
    let logs = normalise("otlp_small").logs;
    assert!(logs.iter().any(|l| l.entity == "checkout" && l.severity == 17 && l.body.contains("connection refused")));
}

#[test]
fn histogram_keeps_buckets_unit_and_temporality() {
    let m = normalise("otlp_histogram").metrics;
    let b: Vec<_> = m.iter().filter(|r| r.kind == MetricKind::HistogramBucket && r.metric == "http.server.duration").collect();
    assert_eq!(b.len(), 5);
    assert!(b.iter().all(|r| r.unit == "ms" && r.temporality == Temporality::Cumulative && r.labels.contains_key("le")));
    // Buckets are cumulative in the bound, as a reader of `le` expects.
    let by_le: BTreeMap<&str, f64> = b.iter().map(|r| (r.labels["le"].as_str(), r.value)).collect();
    assert_eq!((by_le["5"], by_le["10"], by_le["50"], by_le["+Inf"]), (1.0, 3.0, 9.0, 10.0));
    assert!(b.iter().all(|r| r.labels["http.route"] == "/api/cart"));
    assert!(m.iter().any(|r| r.kind == MetricKind::HistogramCount && r.value == 10.0) && m.iter().any(|r| r.kind == MetricKind::HistogramSum && r.value == 420.5));
}

#[test]
fn counter_reset_is_kept_as_observed() {
    let rows = normalise("otlp_counter_reset").metrics;
    let v: Vec<f64> = rows.iter().filter(|r| r.metric == "requests.total").map(|r| r.value).collect();
    assert_eq!(v, vec![100.0, 180.0, 12.0]);
    assert!(rows.iter().all(|r| r.kind == MetricKind::Sum && r.monotonic && r.temporality == Temporality::Cumulative));
}

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

/// Agent records for three services on one host: front calls mid, mid answers, three times with an error.
fn agent_records(stats_until_s: u64) -> Vec<Record> {
    let host = EntityId::from_key(EntityKind::Host, "h");
    let service = |name: &str, pid: u32, listen: &[&str]| {
        Record::Service(ServiceRecord {
            ts_ns: T0 + S,
            host,
            service: EntityId::from_key(EntityKind::Service, &service_key("lab", "-", name)),
            instance: EntityId::from_key(EntityKind::Instance, &format!("i{pid}")),
            scope: "lab".into(),
            namespace: "-".into(),
            name: name.into(),
            name_rule: NameRule::Workload,
            name_source: "systemd:unit".into(),
            pid,
            start_ticks: 100,
            boot_id: "b".into(),
            netns: 1,
            exe: format!("/usr/local/bin/{name}"),
            container_id: None,
            listen: listen.iter().map(|a| sa(a)).collect(),
            exited_ts_ns: None,
        })
    };
    let conn = |pid: u32, event: ConnEvent, local: &str, remote: &str, ts: u64, retransmits: u32| {
        Record::Conn(ConnRecord {
            ts_ns: T0 + ts * S,
            host,
            instance: EntityId::from_key(EntityKind::Instance, &format!("i{pid}")),
            pid,
            comm: "x".into(),
            netns: 1,
            sock_id: ts,
            role: Role::Client,
            event,
            local: sa(local),
            remote: sa(remote),
            requested: None,
            resolved: None,
            resolved_by: None,
            bytes_sent: 0,
            bytes_recv: 0,
            retransmits,
            srtt_us: 0,
        })
    };
    let request = |pid: u32, role: Role, status: u16, ts: u64| {
        Record::Request(RequestRecord {
            ts_ns: T0 + ts * S,
            host,
            instance: EntityId::from_key(EntityKind::Instance, &format!("i{pid}")),
            pid,
            role,
            proto: Proto::Http1,
            local: sa("10.77.0.12:7002"),
            remote: sa("10.77.0.12:40001"),
            method: "GET".into(),
            target: "/call".into(),
            status,
            duration_ns: 2_000_000,
        })
    };
    let stats = |ts: u64| {
        Record::Stats(AgentStats {
            ts_ns: T0 + ts * S,
            rss_kb: 1,
            cpu_ms_total: 1,
            bpf_map_bytes: 1,
            events_seen: 1,
            l7_raw_events: 1,
            kernel_dropped: 0,
            queue_dropped: 0,
            output_dropped: 0,
            resolve_conflicts: 0,
            probes_attached: vec![],
            degraded: vec![],
            probe_missed: 0,
            probe_missed_by: vec![],
        })
    };
    let mut out = vec![service("front", 11, &["10.77.0.12:7001"]), service("mid", 12, &["10.77.0.12:7002"]), service("back", 13, &["10.77.0.12:7003"])];
    out.push(conn(11, ConnEvent::Open, "10.77.0.12:40001", "10.77.0.12:7002", 5, 0));
    out.push(conn(11, ConnEvent::Failed, "10.77.0.12:40002", "10.77.0.12:7099", 6, 0));
    out.push(conn(11, ConnEvent::Close, "10.77.0.12:40001", "10.77.0.12:7002", 700, 4));
    for ts in [610, 620, 630] {
        out.push(request(12, Role::Server, 502, ts));
        out.push(request(11, Role::Client, 502, ts)); // the client side of the same call is not a second span
    }
    out.push(request(12, Role::Server, 200, 100));
    out.extend((0..=stats_until_s / 10).map(|i| stats(i * 10)));
    out
}

fn agent_run(stats_until_s: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("raw/agent")).unwrap();
    let text: String = agent_records(stats_until_s).iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    fs::write(dir.path().join("raw/agent/jammy.jsonl"), text).unwrap();
    dir
}

#[test]
fn agent_server_requests_become_spans_without_trace_ids() {
    let run = agent_run(1_080);
    let s = normalise_dir(&run.path().join("raw")).spans;
    assert_eq!(s.iter().filter(|r| r.entity == "mid" && r.error && r.trace_id.is_none() && r.source == SpanSource::Agent).count(), 3);
    assert_eq!(s.len(), 4, "client-side records of the same calls add no spans");
    assert!(s.iter().all(|r| r.name == "GET /call" && r.duration_ns == 2_000_000));
}

#[test]
fn agent_connections_become_edges_and_failures_become_metrics() {
    let run = agent_run(1_080);
    let snap = normalise_dir(&run.path().join("raw"));
    assert!(snap.edges.iter().any(|e| e.client.as_deref() == Some("front") && e.server.as_deref() == Some("mid") && e.conns == 1));
    assert!(snap.metrics.iter().any(|m| m.entity == "front" && m.metric == "conn.failed" && m.value == 1.0));
    assert!(snap.metrics.iter().any(|m| m.entity == "front" && m.metric == "conn.retransmits" && m.value == 4.0));
}

#[test]
fn prom_text_yields_one_row_per_sample_with_file_timestamp() {
    let m = normalise("prom_two_scrapes").metrics;
    let load: Vec<_> = m.iter().filter(|r| r.metric == "node_load1").collect();
    assert_eq!(load.len(), 2);
    assert_eq!((load[0].ts_ns, load[0].value, load[0].entity.as_str(), load[0].kind), (T0 + 15 * S, 0.5, "node/shop-app", MetricKind::Gauge));
    let counter = m.iter().find(|r| r.metric == "node_context_switches_total").unwrap();
    assert!(counter.kind == MetricKind::Sum && counter.monotonic && counter.temporality == Temporality::Cumulative);
    let buckets: Vec<_> = m.iter().filter(|r| r.kind == MetricKind::HistogramBucket).collect();
    assert_eq!(buckets.len(), 4);
    assert!(buckets.iter().all(|r| r.metric == "http_request_duration_seconds" && r.labels.contains_key("le") && r.labels["handler"] == "/"));
    assert!(m.iter().any(|r| r.kind == MetricKind::HistogramCount && r.value == 7.0));
}

#[test]
fn workload_watch_yields_an_image_change_and_no_chaos_rows() {
    let snap = normalise("watch_with_chaos");
    let c = &snap.changes;
    let image = c.iter().find(|r| r.kind == "image" && r.entity == "cart").unwrap();
    assert_eq!(image.ts_ns, T0 + 610 * S);
    assert!(image.detail.contains("3.1.0-bad"));
    assert!(c.iter().any(|r| r.kind == "replicas" && r.entity == "ad"));
    assert!(c.iter().any(|r| r.kind == "rollout" && r.entity == "ad"));
    assert!(c.iter().all(|r| !r.detail.to_lowercase().contains("chaos") && !r.entity.contains("chaos")));
    assert_eq!(c.len(), 3, "the first sight of an object is not a change: {c:?}");
    // The watcher said it was disconnected for a minute. That is a gap, not a quiet minute.
    assert!(snap.gaps.iter().any(|g| g.signal == "k8s-watch" && g.from_ns == T0 + 640 * S && g.to_ns == T0 + 700 * S));
}

#[test]
fn host_watch_yields_a_unit_change_and_drops_the_expiry_timer() {
    let c = normalise("host_watch").changes;
    assert!(c.iter().any(|r| r.kind == "unit" && r.entity == "mid" && r.ts_ns == T0 + 630 * S));
    assert!(c.iter().any(|r| r.kind == "packages" && r.entity == "node/shop-app"));
    assert!(c.iter().all(|r| !r.detail.contains("infr-lab-expire")));
    assert_eq!(c.len(), 2, "{c:?}");
}

#[test]
fn journald_lines_map_units_to_entities_and_drop_the_labs_own() {
    let logs = normalise("journald_small").logs;
    assert!(logs.iter().any(|l| l.entity == "mid" && l.severity == 17 && l.body.contains("connection refused")));
    assert!(logs.iter().any(|l| l.entity == "node/shop-app" && l.body.contains("Selected source")), "a unit with no entity belongs to its host");
    assert!(logs.iter().all(|l| !l.body.contains("stress-ng")));
    assert_eq!(logs.len(), 3);
}

#[test]
fn access_log_lines_become_spans_of_their_service() {
    let s = normalise("journald_small").spans;
    assert_eq!(s.len(), 2);
    assert!(s.iter().all(|r| r.entity == "front" && r.source == SpanSource::AccessLog && r.trace_id.is_none()));
    assert_eq!(s.iter().filter(|r| r.error).count(), 1);
}

#[test]
fn lab_marker_in_log_body_is_scrubbed() {
    assert!(is_lab_artifact(None, "back", "started stress-ng --infr-lab"));
    assert!(is_lab_artifact(Some("chaos-mesh"), "controller", "reconciling"));
    assert!(is_lab_artifact(None, "chaos-daemon", "ok"));
    assert!(is_lab_artifact(None, "back", "tc qdisc add dev eth0 root netem delay 200ms"));
    assert!(is_lab_artifact(None, "infr-lab-expire-7f3a.timer", "x"));
    assert!(is_lab_artifact(None, "back", "marker infr-lab-inject"));
}

#[test]
fn ordinary_log_is_kept() {
    assert!(!is_lab_artifact(None, "back", "connection refused"));
    assert!(!is_lab_artifact(Some("otel-demo"), "cart", "stress test of the checkout flow passed"));
}

#[test]
fn flag_service_is_dropped_in_every_case() {
    for name in ["otlp_flag_fault", "otlp_pod_fault", "otlp_control"] {
        let snap = normalise(name);
        assert!(snap.spans.iter().all(|r| !r.entity.starts_with("flagd")), "{name}");
        assert!(snap.logs.iter().all(|r| !r.entity.starts_with("flagd")), "{name}");
        assert_eq!(snap.spans.len(), 1, "{name}: the ordinary service stays");
    }
}

#[test]
fn silent_source_becomes_a_gap_row() {
    // The agent's stats stop at 400 s of a run that goes on to 1,080 s.
    let run = agent_run(400);
    let (received, late, _) = normalise_raw(&run.path().join("raw"), Some(T0 + 1_080 * S)).unwrap();
    let gaps: Vec<&GapRow> = received.gaps.iter().chain(&late.gaps).collect();
    let gap = gaps.iter().find(|r| r.signal == "agent" && r.entity.as_deref() == Some("node/jammy")).expect("a gap for the agent");
    assert_eq!((gap.from_ns, gap.to_ns), (T0 + 400 * S, T0 + 1_080 * S));
    // An agent that reported to the end leaves no gap.
    let whole = agent_run(1_080);
    let (received, late, _) = normalise_raw(&whole.path().join("raw"), Some(T0 + 1_080 * S)).unwrap();
    assert!(received.gaps.is_empty() && late.gaps.is_empty());
}

fn read_after(run: &Path) -> Snapshot {
    read_telemetry(&run.join("key/after")).unwrap()
}

#[test]
fn rows_after_the_decision_time_are_not_in_the_case() {
    let run = run_from("otlp_small");
    build_case(run.path(), &meta("c-000000000001")).unwrap();
    let case = CaseView::open(&run.path().join("case")).unwrap();
    assert!(case.spans().all(|r| r.ts_ns + r.duration_ns <= T_DECISION));
    assert_eq!(case.spans().count(), 2);
    assert!(case.logs().all(|r| r.ts_ns <= T_DECISION) && case.logs().count() == 1);
    let after = read_after(run.path());
    assert!(after.spans.iter().all(|r| r.ts_ns + r.duration_ns > T_DECISION));
    assert_eq!((after.spans.len(), after.logs.len()), (2, 1));
    assert_eq!(case.meta(), &meta("c-000000000001"));
}

#[test]
fn a_span_still_running_at_the_decision_time_is_not_known_yet() {
    let run = run_from("otlp_small");
    build_case(run.path(), &meta("c-000000000001")).unwrap();
    let case = CaseView::open(&run.path().join("case")).unwrap();
    // "GET /slow" started two seconds before the decision time and ran for five.
    assert!(case.spans().all(|r| r.name != "GET /slow"));
    assert!(read_after(run.path()).spans.iter().any(|r| r.name == "GET /slow" && r.ts_ns < T_DECISION));
}

#[test]
fn a_batch_that_arrived_after_the_decision_time_is_not_in_the_case_however_old_its_rows() {
    let run = run_from("late_batch");
    build_case(run.path(), &meta("c-000000000002")).unwrap();
    let case = CaseView::open(&run.path().join("case")).unwrap();
    let names: Vec<String> = case.spans().map(|r| r.name).collect();
    assert_eq!(names, vec!["GetCart"]);
    let after = read_after(run.path());
    assert!(after.spans.iter().any(|r| r.name == "AddItem" && r.ts_ns < T_DECISION), "old rows, late arrival");
}

#[test]
fn a_gap_still_open_at_the_decision_time_has_no_end_in_the_case() {
    let run = agent_run(400);
    let m = CaseMeta { target: Target::SystemdShop, ..meta("c-000000000003") };
    fs::write(run.path().join("raw/run.json"), format!("{{\"end_ns\":{}}}", T0 + 1_080 * S)).unwrap();
    build_case(run.path(), &m).unwrap();
    let case = CaseView::open(&run.path().join("case")).unwrap();
    let gap = case.gaps().find(|g| g.signal == "agent").expect("the gap had begun by the decision time");
    assert!(gap.open, "nobody knew at the decision time when the gap would end");
    assert_eq!((gap.from_ns, gap.to_ns), (T0 + 400 * S, T_DECISION));
    // The key keeps what really happened.
    assert!(read_after(run.path()).gaps.iter().any(|g| g.signal == "agent" && !g.open && g.to_ns == T0 + 1_080 * S));
}

fn grep_recursive(dir: &Path, needle: &str) -> bool {
    fs::read_dir(dir).unwrap().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return grep_recursive(&path, needle);
        }
        let bytes = fs::read(&path).unwrap();
        let text = if path.extension().is_some_and(|x| x == "zst") { zstd::decode_all(&bytes[..]).unwrap() } else { bytes };
        path.to_string_lossy().contains(needle) || String::from_utf8_lossy(&text).contains(needle)
    })
}

#[test]
fn case_directory_does_not_name_the_scenario() {
    let run = run_from("otlp_small");
    // What the runner knows about the scenario lives under key/.
    fs::create_dir_all(run.path().join("key")).unwrap();
    fs::write(run.path().join("key/label.json"), r#"{"scenario_id":"pod-fail-cart"}"#).unwrap();
    let id = new_case_id();
    build_case(run.path(), &meta(&id)).unwrap();
    assert!(!grep_recursive(&run.path().join("case"), "pod-fail-cart"));
    assert!(id.starts_with("c-") && id.len() == 14 && id[2..].chars().all(|c| c.is_ascii_hexdigit()), "{id}");
    assert_ne!(new_case_id(), id);
}

fn digest_dir(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(digest_dir(&path).into_iter().map(|(k, v)| (format!("{}/{k}", entry.file_name().to_string_lossy()), v)));
        } else {
            out.insert(entry.file_name().to_string_lossy().into_owned(), fs::read(&path).unwrap());
        }
    }
    out
}

#[test]
fn case_is_rebuilt_identically_from_raw() {
    let run = run_from("otlp_small");
    build_case(run.path(), &meta("c-000000000001")).unwrap();
    let before = digest_dir(&run.path().join("case"));
    assert!(before.contains_key("telemetry/spans.jsonl.zst") && before.contains_key("case.json"));
    fs::remove_dir_all(run.path().join("case")).unwrap();
    let again = CaseMeta::read(&run.path().join("raw")).unwrap_or(meta("c-000000000001"));
    build_case(run.path(), &again).unwrap();
    assert_eq!(digest_dir(&run.path().join("case")), before);
}

#[test]
fn every_raw_input_is_listed_with_its_hash() {
    let run = run_from("otlp_small");
    build_case(run.path(), &meta("c-000000000001")).unwrap();
    let manifest: BTreeMap<String, String> = serde_json::from_str(&fs::read_to_string(run.path().join("raw/manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest.keys().collect::<Vec<_>>(), vec!["otlp/telemetry.jsonl"]);
    assert_eq!(manifest["otlp/telemetry.jsonl"].len(), 64);
}

#[test]
fn a_gap_the_collector_declared_is_in_the_snapshot() {
    // A source that delivered nothing has no file to find a gap in. The collector says so itself.
    let run = run_from("otlp_small");
    let declared = GapRow { from_ns: T0, to_ns: T0 + 1_080 * S, signal: "agent".into(), entity: Some("node/shop-mid".into()), reason: "the agent was not running".into(), open: false };
    fs::write(run.path().join("raw/gaps.jsonl"), serde_json::to_string(&declared).unwrap() + "\n").unwrap();
    assert!(normalise_dir(&run.path().join("raw")).gaps.contains(&declared));
    build_case(run.path(), &meta("c-000000000004")).unwrap();
    let case = CaseView::open(&run.path().join("case")).unwrap();
    let seen = case.gaps().find(|g| g.entity.as_deref() == Some("node/shop-mid")).unwrap();
    assert!(seen.open && seen.to_ns == T_DECISION);
}

#[test]
fn an_edge_between_two_hosts_names_the_service_on_the_other_host() {
    // The client's host knows the address it called. Only the server's host knows what listens there.
    let records = agent_records(0);
    let on_other_host = |record: &Record| match record.clone() {
        Record::Service(mut s) => {
            s.host = EntityId::from_key(EntityKind::Host, "other");
            Record::Service(s)
        }
        other => other,
    };
    let text = |records: &[Record]| -> String { records.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect() };
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("raw/agent")).unwrap();
    // front and its connection to mid's address on one host, mid on the other.
    fs::write(dir.path().join("raw/agent/shop-front.jsonl"), text(&[records[0].clone(), records[3].clone()])).unwrap();
    fs::write(dir.path().join("raw/agent/shop-mid.jsonl"), text(&[on_other_host(&records[1])])).unwrap();
    let edges = normalise_dir(&dir.path().join("raw")).edges;
    assert!(edges.iter().any(|e| e.client.as_deref() == Some("front") && e.server.as_deref() == Some("mid")), "{edges:?}");
}

#[test]
fn an_edge_first_seen_before_the_view_began_is_in_the_case() {
    // A connection that was already open when the view starts is still part of the topology.
    let run = agent_run(1_080);
    let later = CaseMeta { view_start_ns: T0 + 10 * S, ..meta("c-000000000003") };
    build_case(run.path(), &later).unwrap();
    let case = CaseView::open(&run.path().join("case")).unwrap();
    assert!(case.edges().any(|e| e.client.as_deref() == Some("front") && e.server.as_deref() == Some("mid") && e.ts_ns < later.view_start_ns));
    // One first seen after the decision time is still not known.
    let early = CaseMeta { decision_ns: T0 + 2 * S, ..meta("c-000000000004") };
    build_case(run.path(), &early).unwrap();
    assert_eq!(CaseView::open(&run.path().join("case")).unwrap().edges().count(), 0);
}

#[test]
fn the_labs_own_logins_leave_no_line_in_the_journal_rows() {
    // The lab reaches a guest over ssh as root. Those sessions happen where and when a fault is
    // injected, so a line about any of them would point at the answer.
    let line = |fields: &[(&str, &str)]| {
        let mut entry = serde_json::Map::new();
        entry.insert("__REALTIME_TIMESTAMP".into(), "1800000620000000".into());
        entry.insert("_HOSTNAME".into(), "shop-mid".into());
        for (k, v) in fields {
            entry.insert(k.to_string(), (*v).into());
        }
        serde_json::Value::Object(entry).to_string() + "\n"
    };
    let session = [
        line(&[("_SYSTEMD_UNIT", "ssh.service"), ("SYSLOG_IDENTIFIER", "sshd"), ("MESSAGE", "Accepted publickey for root from 10.0.2.2 port 51142 ssh2")]),
        line(&[("_SYSTEMD_UNIT", "sshd.service"), ("SYSLOG_IDENTIFIER", "sshd"), ("MESSAGE", "pam_unix(sshd:session): session opened for user root")]),
        line(&[("_SYSTEMD_UNIT", "systemd-logind.service"), ("SYSLOG_IDENTIFIER", "systemd-logind"), ("MESSAGE", "New session 67 of user root.")]),
        line(&[("_SYSTEMD_UNIT", "init.scope"), ("UNIT", "session-67.scope"), ("MESSAGE", "Started Session 67 of User root.")]),
        line(&[("_SYSTEMD_UNIT", "init.scope"), ("UNIT", "user-0.slice"), ("MESSAGE", "Created slice User Slice of UID 0.")]),
        line(&[("_SYSTEMD_UNIT", "init.scope"), ("UNIT", "user-runtime-dir@0.service"), ("MESSAGE", "Finished User Runtime Directory /run/user/0.")]),
        line(&[("_SYSTEMD_UNIT", "init.scope"), ("UNIT", "run-user-0.mount"), ("MESSAGE", "run-user-0.mount: Deactivated successfully.")]),
        line(&[("_SYSTEMD_UNIT", "user@0.service"), ("_SYSTEMD_SLICE", "user-0.slice"), ("MESSAGE", "Reached target Main User Target.")]),
        line(&[("_SYSTEMD_UNIT", "session-67.scope"), ("_SYSTEMD_SLICE", "user-0.slice"), ("MESSAGE", "anything a command in the session printed")]),
        // Newer OpenSSH logs from a per-session process, which can be gone before the journal looks it up.
        line(&[("SYSLOG_IDENTIFIER", "sshd-session"), ("_COMM", "sshd-session"), ("MESSAGE", "Received disconnect from 10.0.2.2 port 58582:11: disconnected by user")]),
        // The service manager names the session a request came from.
        line(&[("_SYSTEMD_UNIT", "init.scope"), ("MESSAGE", "Reload requested from client PID 14756 ('systemctl') (unit session-276.scope)...")]),
        // A login record with nothing on it but the authentication facility of syslog.
        line(&[("SYSLOG_IDENTIFIER", "systemd"), ("SYSLOG_FACILITY", "10"), ("MESSAGE", "pam_unix(systemd-user:session): session closed for user root")]),
        // A user's own service manager, on its way out, says which of its units a line is about.
        line(&[("SYSLOG_IDENTIFIER", "systemd"), ("USER_UNIT", "default.target"), ("MESSAGE", "Stopped target Main User Target.")]),
        // A process that was gone before the journal could look up its unit still has its session number.
        line(&[("SYSLOG_IDENTIFIER", "systemd"), ("_COMM", "(sd-pam)"), ("_AUDIT_SESSION", "83"), ("MESSAGE", "pam_unix(systemd-user:session): session closed for user root")]),
    ];
    let system = [
        line(&[("_SYSTEMD_UNIT", "init.scope"), ("UNIT", "mid.service"), ("MESSAGE", "mid.service: Main process exited, code=killed, status=9/KILL")]),
        line(&[("_SYSTEMD_UNIT", "mid.service"), ("MESSAGE", "listening on 10.77.0.32:7002")]),
        line(&[("_SYSTEMD_UNIT", "init.scope"), ("MESSAGE", "Reloading.")]),
        // A daemon has no login session, and the kernel says so with this number.
        line(&[("_SYSTEMD_UNIT", "cron.service"), ("_AUDIT_SESSION", "4294967295"), ("MESSAGE", "(root) CMD (run-parts /etc/cron.hourly)")]),
    ];
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("raw/journald")).unwrap();
    fs::write(dir.path().join("raw/journald/shop-mid.jsonl"), session.concat() + &system.concat()).unwrap();
    fs::write(dir.path().join("raw/units.json"), r#"{"mid.service":"mid"}"#).unwrap();
    let (received, _, counts) = normalise_raw(&dir.path().join("raw"), None).unwrap();
    let bodies: Vec<&str> = received.logs.iter().map(|l| l.body.as_str()).collect();
    assert_eq!(bodies.len(), 4, "{bodies:?}");
    assert!(bodies.iter().any(|b| b.contains("status=9/KILL")) && bodies.contains(&"Reloading.") && bodies.iter().any(|b| b.contains("cron.hourly")));
    assert_eq!(counts.scrubbed, 14);
}

#[test]
fn a_service_manager_line_about_the_labs_expiry_timer_is_dropped() {
    // The timer that ends a fault if the runner dies is described by its command, which is the
    // undo of the fault. Only the unit the line is about carries the lab's name.
    let lines = [
        r#"{"__REALTIME_TIMESTAMP":"1800000620000000","_HOSTNAME":"shop-mid","_SYSTEMD_UNIT":"init.scope","UNIT":"infr-lab-expire-c-0123456789ab-mid.timer","MESSAGE":"Started /usr/bin/sh -c rm -rf /etc/systemd/system/mid.service.d && systemctl start mid."}"#,
        r#"{"__REALTIME_TIMESTAMP":"1800000621000000","_HOSTNAME":"shop-mid","_SYSTEMD_UNIT":"init.scope","UNIT":"mid.service","MESSAGE":"mid.service: Failed with result 'signal'."}"#,
    ];
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("raw/journald")).unwrap();
    fs::write(dir.path().join("raw/journald/shop-mid.jsonl"), lines.join("\n") + "\n").unwrap();
    let logs = normalise_dir(&dir.path().join("raw")).logs;
    assert_eq!(logs.len(), 1, "{logs:?}");
    assert!(logs[0].body.contains("Failed with result"));
}

#[test]
fn the_service_managers_receipt_for_a_kill_it_was_asked_for_is_dropped() {
    // The exit is what a host shows when a process dies. "On client request" is the answer to
    // the lab's own kill command.
    let lines = [
        r#"{"__REALTIME_TIMESTAMP":"1800000620000000","_HOSTNAME":"shop-mid","_SYSTEMD_UNIT":"init.scope","UNIT":"mid.service","MESSAGE":"mid.service: Sent signal SIGKILL to main process 3000 (infr-lab) on client request."}"#,
        r#"{"__REALTIME_TIMESTAMP":"1800000620000001","_HOSTNAME":"shop-mid","_SYSTEMD_UNIT":"init.scope","UNIT":"mid.service","MESSAGE":"mid.service: Main process exited, code=killed, status=9/KILL"}"#,
        r#"{"__REALTIME_TIMESTAMP":"1800000620000002","_HOSTNAME":"shop-mid","_SYSTEMD_UNIT":"init.scope","MESSAGE":"Started /usr/bin/env INFR_LAB_INJECT=1 true."}"#,
    ];
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("raw/journald")).unwrap();
    fs::write(dir.path().join("raw/journald/shop-mid.jsonl"), lines.join("\n") + "\n").unwrap();
    let logs = normalise_dir(&dir.path().join("raw")).logs;
    assert_eq!(logs.iter().map(|l| l.body.as_str()).collect::<Vec<_>>(), vec!["mid.service: Main process exited, code=killed, status=9/KILL"]);
}

#[test]
fn a_service_description_that_arrived_late_names_nothing_that_arrived_in_time() {
    // The same bytes up to the decision time must give the same case, whatever comes after.
    let records = agent_records(0);
    let line = |r: &Record| serde_json::to_string(r).unwrap() + "\n";
    let request = records.iter().find(|r| matches!(r, Record::Request(q) if q.role == Role::Server)).unwrap();
    let (early, late) = (line(request), line(&records[1])); // mid's request, then mid's description
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("raw/agent")).unwrap();
    fs::write(dir.path().join("raw/agent/jammy.jsonl"), format!("{early}{late}")).unwrap();
    fs::write(dir.path().join("raw/receipts.json"), format!("{{\"agent/jammy.jsonl\":{}}}", early.len())).unwrap();
    let (received, _, _) = normalise_raw(&dir.path().join("raw"), None).unwrap();
    assert!(received.spans.is_empty(), "{:?}", received.spans);
}

#[test]
fn a_silence_too_short_to_be_a_gap_at_the_decision_time_is_not_in_the_case() {
    // The agent's last stats are ten seconds before the decision time. Whether it then goes
    // quiet for good is something only the future knows.
    let run = agent_run(830);
    fs::write(run.path().join("raw/run.json"), format!("{{\"end_ns\":{}}}", T0 + 1_080 * S)).unwrap();
    build_case(run.path(), &meta("c-000000000005")).unwrap();
    assert_eq!(CaseView::open(&run.path().join("case")).unwrap().gaps().count(), 0);
    assert!(read_after(run.path()).gaps.iter().any(|g| g.signal == "agent" && g.from_ns == T0 + 830 * S));
}

#[test]
fn a_case_with_a_telemetry_file_missing_does_not_open_as_an_empty_case() {
    let run = agent_run(1_080);
    build_case(run.path(), &meta("c-000000000006")).unwrap();
    fs::remove_file(run.path().join("case/telemetry/spans.jsonl.zst")).unwrap();
    assert!(CaseView::open(&run.path().join("case")).is_err());
}

#[test]
fn a_sample_that_is_not_a_number_is_left_out_and_the_case_still_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("raw/prom/shop-mid")).unwrap();
    fs::write(dir.path().join(format!("raw/prom/shop-mid/{}.prom", T0 + 15 * S)), "node_load1 NaN\nnode_procs_running 2\n# a unit named by a label\nunit_state{unit=\"infr-lab-expire-c-1-mid.timer\"} 1\n").unwrap();
    build_case(dir.path(), &meta("c-000000000007")).unwrap();
    let case = CaseView::open(&dir.path().join("case")).unwrap();
    assert_eq!(case.metrics().map(|m| m.metric).collect::<Vec<_>>(), vec!["node_procs_running"]);
}
