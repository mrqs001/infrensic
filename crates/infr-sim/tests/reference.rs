//! The reference answers on small hand-made inputs, where the right answer can be worked out by eye.

use infr_model::EntityId;
use infr_sim::fleet::BUCKET_BOUNDS_MS;
use infr_sim::reference::*;
use infr_sim::*;

const S: i64 = 1_000_000_000;
const MINUTE: i64 = 60 * S;

fn edge(valid_s: i64, recorded_s: i64, present: bool) -> EdgeEventRow {
    EdgeEventRow { valid_from_ns: valid_s * S, recorded_ns: recorded_s * S, src_entity: 1, dst_entity: 2, port: 80, present }
}

fn store_with_edges(edges: Vec<EdgeEventRow>) -> RowStore {
    let mut rows = RowStore::default();
    rows.push(&Batch::EdgeEvents(edges));
    rows
}

#[test]
fn of_two_records_valid_from_the_same_moment_the_later_recorded_one_wins_whatever_the_row_order() {
    // The edge was recorded as present, then corrected: at that same moment it was in fact gone.
    let (first, correction) = (edge(100, 100, true), edge(100, 200, false));
    for rows in [store_with_edges(vec![first.clone(), correction.clone()]), store_with_edges(vec![correction, first])] {
        assert!(ref_neighbours_valid_at(&rows, 1, 300 * S).one_hop.is_empty());
        // Before the correction was recorded, the platform still believed the edge was there.
        assert_eq!(ref_neighbours_known_at(&rows, 1, 150 * S).one_hop, vec![2]);
    }
}

/// One instance of service "api" with a full set of buckets for one endpoint. `values` gives, per
/// scrape time in seconds, the value of the first bucket and the value of every other bucket.
fn histogram(values: &[(i64, f64, f64)]) -> RowStore {
    let mut rows = RowStore::default();
    rows.push(&Batch::EntityEvents(vec![EntityEventRow { valid_from_ns: 0, recorded_ns: 0, entity_id: 7, kind: "instance".into(), name: "api".into(), present: true }]));
    let series: Vec<Series> = BUCKET_BOUNDS_MS
        .iter()
        .enumerate()
        .map(|(i, le)| Series {
            id: 100 + i as u64,
            metric: "http_request_duration_ms_bucket".into(),
            kind: SeriesKind::HistogramBucket { le: *le },
            entity: EntityId(7),
            labels: vec![("endpoint".into(), "/x".into())],
        })
        .collect();
    let mut samples = Vec::new();
    for (second, first, rest) in values {
        for (i, s) in series.iter().enumerate() {
            samples.push(SampleRow { series_id: s.id, ts_ms: second * 1_000, value: if i == 0 { *first } else { *rest } });
        }
    }
    rows.push(&Batch::Series(series));
    rows.push(&Batch::Samples(samples));
    rows
}

#[test]
fn increase_made_before_a_reset_counts_together_with_what_came_after_it() {
    // Minute 1: the upper buckets grow by 40, then every bucket restarts and reaches 5 and 10.
    let rows = histogram(&[(45, 100.0, 200.0), (75, 100.0, 240.0), (90, 5.0, 10.0)]);
    let increases = ref_bucket_increases(&rows, "api", MINUTE, 2 * MINUTE);
    let minute_1 = &increases[&1];
    assert_eq!(minute_1[0], (BUCKET_BOUNDS_MS[0], 5.0));
    assert!(minute_1[1..].iter().all(|(_, n)| *n == 50.0), "{minute_1:?}");
}

#[test]
fn a_scrape_with_nothing_before_it_adds_nothing() {
    // The counter's value at its first scrape says nothing about when those requests happened.
    let rows = histogram(&[(45, 100.0, 200.0), (75, 110.0, 230.0)]);
    let increases = ref_bucket_increases(&rows, "api", 0, 2 * MINUTE);
    assert!(increases[&0].iter().all(|(_, n)| *n == 0.0));
    assert_eq!((increases[&1][0].1, increases[&1][1].1), (10.0, 30.0));
}

#[test]
fn an_empty_window_has_no_rows_and_a_window_covers_only_the_minutes_that_start_inside_it() {
    let rows = histogram(&[(45, 100.0, 200.0), (75, 110.0, 230.0), (135, 120.0, 260.0)]);
    assert!(ref_histogram_quantiles(&rows, "api", MINUTE + 30 * S, MINUTE + 30 * S).is_empty());
    assert!(ref_histogram_quantiles(&rows, "api", 2 * MINUTE, MINUTE).is_empty());
    let minutes: Vec<i64> = ref_histogram_quantiles(&rows, "api", MINUTE, 3 * MINUTE).iter().map(|r| r.minute_s).collect();
    assert_eq!(minutes, vec![60, 120]);
    // A window that starts half way into minute 1 does not include minute 1.
    let minutes: Vec<i64> = ref_histogram_quantiles(&rows, "api", MINUTE + 30 * S, 3 * MINUTE).iter().map(|r| r.minute_s).collect();
    assert_eq!(minutes, vec![120]);
}

#[test]
fn a_reset_is_reported_at_the_scrape_that_shows_it_whatever_grid_the_scrapes_are_on() {
    let rows = histogram(&[(7, 10.0, 20.0), (22, 20.0, 40.0), (37, 3.0, 6.0)]);
    assert_eq!(ref_resets(&rows, &[100, 101]), vec![37 * S]);
}

fn gauge(id: u64, points: &[(i64, f64)]) -> Vec<SampleRow> {
    points.iter().map(|(minute, value)| SampleRow { series_id: id, ts_ms: minute * 60_000, value: *value }).collect()
}

#[test]
fn a_series_present_for_a_sliver_of_the_window_does_not_count_as_correlated() {
    // The anomaly steps up half way through twenty minutes. Series 2 steps with it. Series 3
    // belonged to an instance that was replaced after three minutes: its three points happen
    // to line up with the anomaly's noise, and three points always can.
    let step = |minute: i64| if minute < 10 { 10.0 } else { 40.0 };
    let anomaly: Vec<(i64, f64)> = (0..20).map(|m| (m, step(m) + (m % 3) as f64 * 0.1)).collect();
    let follower: Vec<(i64, f64)> = (0..20).map(|m| (m, step(m) * 2.0 + (m % 2) as f64 * 0.3)).collect();
    let short_lived: Vec<(i64, f64)> = (0..3).map(|m| (m, 5.0 + (m % 3) as f64 * 0.1)).collect();
    let mut rows = RowStore::default();
    rows.push(&Batch::Samples([gauge(1, &anomaly), gauge(2, &follower), gauge(3, &short_lived)].concat()));
    let top = ref_top_correlated(&rows, 1, &[2, 3], 0, 20 * MINUTE, 10);
    assert_eq!(top.first().map(|t| t.0), Some(2), "{top:?}");
    assert_eq!(top.iter().find(|t| t.0 == 3).map(|t| t.1), Some(0.0), "too little in common to say anything: {top:?}");
}
