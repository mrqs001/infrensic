//! Two floors that every later predictor has to beat.
//!
//! Both diagnose a case that is already open: they are told when the alert fired. One guesses
//! from how often each entity was the cause before, and reads no telemetry. The other counts
//! simple rule-based alerts per entity. A score that does not clear both says nothing.

mod alert_count;
mod frequency;

pub use alert_count::{Alert, alert_count_floor, alerts};
pub use frequency::frequency_floor;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::label::{ActionResult, Label, Status, Symptom};
    use crate::scenario::{Cause, CauseType, Split, Target};
    use crate::score::Outcome;
    use crate::snapshot::*;

    const S: u64 = 1_000_000_000;
    /// The view starts at 0. The fault slot starts at 600 s, the alert fires at 660 s, the
    /// decision is at 840 s. The reference window therefore ends at 540 s.
    const SLOT: u64 = 600;
    const DECISION: u64 = 840;

    fn meta(case_id: &str) -> CaseMeta {
        CaseMeta { case_id: case_id.into(), target: Target::OtelDemo, view_start_ns: 0, alert_ns: (SLOT + 60) * S, decision_ns: DECISION * S }
    }

    fn case(rows: Snapshot) -> CaseView {
        CaseView::from_parts(meta("c1"), rows)
    }

    fn training(causes: &[&str]) -> Vec<Label> {
        causes
            .iter()
            .enumerate()
            .map(|(i, entity)| Label {
                case_id: format!("t{i}"),
                scenario_id: "s".into(),
                scenario_version: 1,
                attempt: 1,
                target: Target::OtelDemo,
                split: Split::Dev,
                causes: vec![Cause { entity: entity.to_string(), cause_type: CauseType::Unavailable }],
                is_control: false,
                observed: true,
                baseline_start_ns: 0,
                slot_ns: SLOT * S,
                alert_ns: (SLOT + 60) * S,
                decision_ns: DECISION * S,
                removed_at_ns: 900 * S,
                end_ns: 1080 * S,
                faults: vec![ActionResult::default()],
                distractors: vec![],
                symptom: Symptom::default(),
                status: Status::Valid,
                coverage: BTreeMap::new(),
            })
            .collect()
    }

    #[test]
    fn frequency_floor_ranks_by_training_labels_only() {
        // cart was the cause three times in training and payment once. The case asked about is a
        // sealed one whose own cause is payment, which the floor cannot know.
        let p = frequency_floor(&[meta("c-sealed")], &training(&["cart", "payment", "cart", "cart"]));
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].case_id.as_str(), p[0].ranked[0].entity.as_str(), p[0].ranked[1].entity.as_str()), ("c-sealed", "cart", "payment"));
    }

    #[test]
    fn frequency_floor_never_abstains_and_breaks_ties_by_name() {
        let p = frequency_floor(&[meta("c1")], &training(&["payment", "cart"]));
        assert_eq!((p[0].outcome, p[0].ranked[0].entity.as_str()), (Outcome::Ranked, "cart"));
    }

    #[test]
    fn frequency_floor_uses_only_the_labels_of_the_cases_own_target() {
        let mut other = training(&["db", "db", "db"]);
        for label in &mut other {
            label.target = Target::SystemdShop;
        }
        let mut all = training(&["cart"]);
        all.extend(other);
        let p = frequency_floor(&[meta("c1")], &all);
        assert_eq!(p[0].ranked.iter().map(|r| r.entity.as_str()).collect::<Vec<_>>(), vec!["cart"]);
        // With nothing to learn from, it says it failed. It does not pretend to abstain.
        assert_eq!(frequency_floor(&[meta("c1")], &[]).first().map(|p| p.outcome), Some(Outcome::Failed));
    }

    /// A gauge sampled every 15 s from 0 to the decision time, with a value per sample time.
    fn gauge(entity: &str, metric: &str, value: impl Fn(u64) -> f64) -> Vec<MetricRow> {
        (0..=DECISION / 15)
            .map(|i| i * 15)
            .map(|t| MetricRow { ts_ns: t * S, entity: entity.into(), metric: metric.into(), kind: MetricKind::Gauge, unit: String::new(), temporality: Temporality::Unspecified, monotonic: false, labels: BTreeMap::new(), value: value(t) })
            .collect()
    }

    /// A little noise that depends only on the time, so tests are repeatable.
    fn wobble(t: u64) -> f64 {
        ((t / 15) % 5) as f64 * 0.2
    }

    fn metrics(rows: Vec<MetricRow>) -> Snapshot {
        Snapshot { metrics: rows, ..Snapshot::default() }
    }

    #[test]
    fn level_shift_in_one_metric_alerts_once_per_series() {
        let rows = gauge("cart", "cpu", |t| if t >= SLOT { 80.0 + wobble(t) } else { 20.0 + wobble(t) });
        let found = alerts(&case(metrics(rows)));
        assert_eq!(found.iter().filter(|a| a.source == "metric").count(), 1);
        assert_eq!((found[0].entity.as_str(), found[0].ts_ns), ("cart", SLOT * S));
    }

    #[test]
    fn single_outlier_point_does_not_alert() {
        let rows = gauge("cart", "cpu", |t| if t == SLOT + 30 { 90.0 } else { 20.0 + wobble(t) });
        assert!(alerts(&case(metrics(rows))).is_empty());
    }

    #[test]
    fn constant_reference_uses_the_mad_floor() {
        // A flat 100 has no spread at all. Without a floor, a wobble of half a unit would be infinitely many deviations out.
        let rows = gauge("cart", "cpu", |t| if t >= SLOT { 100.5 } else { 100.0 });
        assert!(alerts(&case(metrics(rows))).is_empty());
        // Past the floor of 1 percent of the median, three times over, it does alert.
        let rows = gauge("cart", "cpu", |t| if t >= SLOT { 104.0 } else { 100.0 });
        assert_eq!(alerts(&case(metrics(rows))).len(), 1);
    }

    #[test]
    fn steady_counter_does_not_alert_and_a_reset_is_not_a_drop() {
        // 10 more every 15 s. At 630 s the process restarts and the counter starts again from 0.
        let mut rows = gauge("cart", "requests", |t| if t >= 630 { ((t - 630) / 15 * 10) as f64 + 10.0 } else { (t / 15 * 10) as f64 });
        for row in &mut rows {
            row.kind = MetricKind::Sum;
            row.monotonic = true;
            row.temporality = Temporality::Cumulative;
        }
        assert!(alerts(&case(metrics(rows))).is_empty());
    }

    #[test]
    fn a_counter_that_speeds_up_alerts_on_its_increase_not_on_its_value() {
        let mut rows = gauge("cart", "errors", |t| if t >= SLOT { 400.0 + ((t - SLOT) / 15 * 200) as f64 } else { (t / 15 * 10) as f64 });
        for row in &mut rows {
            row.kind = MetricKind::Sum;
            row.monotonic = true;
            row.temporality = Temporality::Cumulative;
        }
        assert_eq!(alerts(&case(metrics(rows))).len(), 1);
    }

    fn spans(entity: &str, error_share_before: f64, error_share_after: f64, duration_after_ns: u64) -> Vec<SpanRow> {
        (0..DECISION)
            .map(|t| {
                let (share, duration_ns) = if t >= SLOT { (error_share_after, duration_after_ns) } else { (error_share_before, 1_000_000) };
                // Spread the errors evenly: one in every 1/share spans.
                let error = share > 0.0 && (t % (1.0 / share).round() as u64) == 0;
                SpanRow { ts_ns: t * S, trace_id: None, span_id: None, parent_id: None, entity: entity.into(), name: "GET /".into(), kind: "server".into(), duration_ns, error, peer: None, source: SpanSource::Otel }
            })
            .collect()
    }

    #[test]
    fn error_share_rise_alerts() {
        let rows = Snapshot { spans: spans("payment", 0.0, 0.08, 1_000_000), ..Snapshot::default() };
        let found = alerts(&case(rows));
        assert_eq!(found.iter().filter(|a| a.source == "span" && a.entity == "payment").count(), 1);
        // Four points up is under the five that it takes.
        let rows = Snapshot { spans: spans("payment", 0.0, 0.04, 1_000_000), ..Snapshot::default() };
        assert!(alerts(&case(rows)).is_empty());
    }

    #[test]
    fn doubled_p95_alerts_as_well_and_is_its_own_alert() {
        let rows = Snapshot { spans: spans("payment", 0.0, 0.10, 2_500_000), ..Snapshot::default() };
        assert_eq!(alerts(&case(rows)).iter().filter(|a| a.source == "span").count(), 2);
    }

    fn log_lines(entity: &str, bad_after: u64) -> Vec<LogRow> {
        let mut rows: Vec<LogRow> = (0..DECISION / 10).map(|i| LogRow { ts_ns: i * 10 * S, entity: entity.into(), severity: 9, body: "request served".into() }).collect();
        rows.extend((0..bad_after).map(|i| LogRow { ts_ns: (SLOT + 5 + i * 3) * S, entity: entity.into(), severity: 9, body: "upstream connection REFUSED".into() }));
        rows
    }

    #[test]
    fn a_burst_of_error_lines_alerts_and_a_few_do_not() {
        let rows = Snapshot { logs: log_lines("checkout", 12), ..Snapshot::default() };
        assert_eq!(alerts(&case(rows)).iter().filter(|a| a.source == "log" && a.entity == "checkout").count(), 1);
        let rows = Snapshot { logs: log_lines("checkout", 4), ..Snapshot::default() };
        assert!(alerts(&case(rows)).is_empty());
    }

    fn failed_connects(entity: &str, count: u64) -> Vec<MetricRow> {
        (0..count)
            .map(|i| MetricRow { ts_ns: (SLOT + 10 + i * 5) * S, entity: entity.into(), metric: "conn.failed".into(), kind: MetricKind::Sum, unit: "1".into(), temporality: Temporality::Delta, monotonic: false, labels: BTreeMap::new(), value: 1.0 })
            .collect()
    }

    #[test]
    fn failed_connects_alert_on_the_client_as_an_edge_alert_only() {
        let found = alerts(&case(metrics(failed_connects("frontend", 8))));
        assert_eq!(found.iter().map(|a| (a.entity.as_str(), a.source)).collect::<Vec<_>>(), vec![("frontend", "edge")]);
        assert!(alerts(&case(metrics(failed_connects("frontend", 4)))).is_empty());
    }

    #[test]
    fn reference_window_ends_before_the_fault_slot() {
        // The fault's first minute is wild. Had it leaked into the reference, its spread would
        // have swallowed the shift that follows, and nothing would alert.
        let rows = gauge("cart", "cpu", |t| match t {
            t if t >= SLOT + 60 => 80.0 + wobble(t),
            t if t >= SLOT => [5.0, 300.0, 40.0, 500.0][((t - SLOT) / 15) as usize % 4],
            t => 20.0 + wobble(t),
        });
        assert!(!alerts(&case(metrics(rows))).is_empty());
    }

    #[test]
    fn gap_over_half_a_window_suppresses_that_signal() {
        let shift = gauge("cart", "cpu", |t| if t >= SLOT { 80.0 + wobble(t) } else { 20.0 + wobble(t) });
        let gap = |from: u64, to: u64, signal: &str| GapRow { from_ns: from * S, to_ns: to * S, signal: signal.into(), entity: Some("cart".into()), reason: "collector down".into(), open: false };
        // Most of the test window is missing for this entity's metrics.
        let rows = Snapshot { metrics: shift.clone(), gaps: vec![gap(600, 840, "metric")], ..Snapshot::default() };
        assert!(alerts(&case(rows)).is_empty());
        // A short gap, or a gap in another signal, changes nothing.
        let rows = Snapshot { metrics: shift.clone(), gaps: vec![gap(600, 660, "metric")], ..Snapshot::default() };
        assert_eq!(alerts(&case(rows)).len(), 1);
        let rows = Snapshot { metrics: shift, gaps: vec![gap(600, 840, "log")], ..Snapshot::default() };
        assert_eq!(alerts(&case(rows)).len(), 1);
    }

    #[test]
    fn entity_with_most_alerts_ranks_first_and_ties_break_by_time_then_name() {
        let shift = |entity: &str, metric: &str, from: u64| gauge(entity, metric, move |t| if t >= from { 80.0 + wobble(t) } else { 20.0 + wobble(t) });
        let rows: Vec<MetricRow> = [shift("cart", "cpu", SLOT + 30), shift("cart", "memory", SLOT + 30), shift("cart", "threads", SLOT + 30), shift("payment", "cpu", SLOT)].concat();
        let p = alert_count_floor(&case(metrics(rows)));
        assert_eq!(p.ranked.iter().map(|r| r.entity.as_str()).collect::<Vec<_>>(), vec!["cart", "payment"], "three alerts beat one earlier alert");
        // One alert each: the earlier one first.
        let rows: Vec<MetricRow> = [shift("cart", "cpu", SLOT + 30), shift("payment", "cpu", SLOT)].concat();
        assert_eq!(alert_count_floor(&case(metrics(rows))).ranked[0].entity, "payment");
        // One alert each at the same moment: by name.
        let rows: Vec<MetricRow> = [shift("payment", "cpu", SLOT), shift("cart", "cpu", SLOT)].concat();
        let p = alert_count_floor(&case(metrics(rows)));
        assert_eq!((p.outcome, p.case_id.as_str(), p.ranked[0].entity.as_str()), (Outcome::Ranked, "c1", "cart"));
    }

    #[test]
    fn quiet_case_abstains() {
        let rows = gauge("cart", "cpu", |t| 20.0 + wobble(t));
        let p = alert_count_floor(&case(metrics(rows)));
        assert_eq!((p.outcome, p.ranked.len()), (Outcome::Abstained, 0));
    }

    /// The catalogue's short phases: 30 s of baseline, the alert 9 s into the fault, the decision at 66 s.
    fn short_case(rows: Snapshot) -> CaseView {
        CaseView::from_parts(CaseMeta { case_id: "c-short".into(), target: Target::SystemdShop, view_start_ns: 0, alert_ns: 39 * S, decision_ns: 66 * S }, rows)
    }

    #[test]
    fn a_short_case_still_has_a_reference_window() {
        // Sampled every 5 s. The level shifts at the fault slot, 30 s in.
        let rows: Vec<MetricRow> = (0..=13)
            .map(|i| i * 5)
            .map(|t| MetricRow { ts_ns: t * S, entity: "node/shop-back".into(), metric: "node_load1".into(), kind: MetricKind::Gauge, unit: String::new(), temporality: Temporality::Unspecified, monotonic: false, labels: BTreeMap::new(), value: if t >= 30 { 8.0 } else { 0.2 + (t % 3) as f64 * 0.01 } })
            .collect();
        let found = alerts(&short_case(metrics(rows)));
        assert_eq!(found.iter().map(|a| (a.entity.as_str(), a.source)).collect::<Vec<_>>(), vec![("node/shop-back", "metric")]);
        // The reference ends before the slot, so the alert is dated inside the fault.
        assert!(found[0].ts_ns >= 30 * S);
    }

    #[test]
    fn two_gaps_over_the_same_stretch_are_one_stretch() {
        let shift = gauge("cart", "cpu", |t| if t >= SLOT { 80.0 + wobble(t) } else { 20.0 + wobble(t) });
        let gap = |from: u64, to: u64| GapRow { from_ns: from * S, to_ns: to * S, signal: "metric".into(), entity: Some("cart".into()), reason: "collector down".into(), open: false };
        // The test window is 300 s long. A hundred seconds are missing, reported twice.
        let rows = Snapshot { metrics: shift, gaps: vec![gap(600, 700), gap(620, 700)], ..Snapshot::default() };
        assert_eq!(alerts(&case(rows)).len(), 1);
    }

    #[test]
    fn a_gap_named_by_the_shops_collector_silences_the_rule_it_feeds() {
        let shift = gauge("node/shop-mid", "node_load1", |t| if t >= SLOT { 80.0 + wobble(t) } else { 20.0 + wobble(t) });
        let gap = |signal: &str| GapRow { from_ns: 600 * S, to_ns: 840 * S, signal: signal.into(), entity: Some("node/shop-mid".into()), reason: "delivered nothing".into(), open: false };
        let rows = Snapshot { metrics: shift.clone(), gaps: vec![gap("node_metrics")], ..Snapshot::default() };
        assert!(alerts(&case(rows)).is_empty());
        // The host's access log has nothing to do with its metrics.
        let rows = Snapshot { metrics: shift, gaps: vec![gap("access_log")], ..Snapshot::default() };
        assert_eq!(alerts(&case(rows)).len(), 1);
    }

    #[test]
    fn a_span_with_no_measured_duration_stays_out_of_the_latency_percentile() {
        // One request in ten is five times slower after the slot. An access log line for every
        // request says when it happened and nothing about how long it took.
        let mut rows = Vec::new();
        for t in 0..DECISION {
            let slow = t >= SLOT && t % 10 == 0;
            let span = |duration_ns: u64, source: SpanSource| SpanRow { ts_ns: t * S, trace_id: None, span_id: None, parent_id: None, entity: "front".into(), name: "GET /".into(), kind: "server".into(), duration_ns, error: false, peer: None, source };
            rows.push(span(if slow { 5_000_000 } else { 1_000_000 }, SpanSource::Agent));
            rows.push(span(0, SpanSource::AccessLog));
        }
        let found = alerts(&case(Snapshot { spans: rows, ..Snapshot::default() }));
        assert_eq!(found.iter().filter(|a| a.source == "span" && a.entity == "front").count(), 1);
    }

    #[test]
    fn an_error_share_up_by_exactly_five_points_alerts() {
        // 10 percent in the reference window and 15 percent in the test window, which starts a
        // minute before the slot: one in ten, then three in twenty.
        let rows: Vec<SpanRow> = (0..DECISION)
            .map(|t| {
                let error = if t >= SLOT - 60 { t % 20 < 3 } else { t % 10 == 0 };
                SpanRow { ts_ns: t * S, trace_id: None, span_id: None, parent_id: None, entity: "payment".into(), name: "GET /".into(), kind: "server".into(), duration_ns: 1_000_000, error, peer: None, source: SpanSource::Otel }
            })
            .collect();
        assert_eq!(alerts(&case(Snapshot { spans: rows, ..Snapshot::default() })).iter().filter(|a| a.source == "span").count(), 1);
    }
}
