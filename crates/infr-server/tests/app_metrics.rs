//! App metric rollups match VictoriaMetrics 1.155’s test cases in `app/vmselect/promql/rollup_test.go`.

mod common;

use infr_server::app_metrics::{self, Func, NONE, Window, delta, deriv_fast, remove_counter_resets, rollup};

/// Victoria's `testValues` and `testTimestamps`.
const VALUES: [f64; 12] = [123.0, 34.0, 44.0, 21.0, 54.0, 34.0, 99.0, 12.0, 44.0, 32.0, 34.0, 34.0];
const TIMES: [i64; 12] = [5, 15, 24, 36, 49, 60, 78, 80, 97, 115, 120, 130];

fn same(got: &[f64], want: &[f64]) {
    assert_eq!(got.len(), want.len(), "{got:?} against {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert!((g.is_nan() && w.is_nan()) || (g - w).abs() <= 1e-9 * w.abs().max(1.0), "{got:?} against {want:?}");
    }
}

#[test]
fn resets_are_removed_as_victoria_removes_them() {
    let mut v = VALUES.to_vec();
    remove_counter_resets(&mut v);
    same(&v, &[123.0, 157.0, 167.0, 188.0, 221.0, 255.0, 320.0, 332.0, 364.0, 396.0, 398.0, 398.0]);
    // A partial reset: a drop small against the value before is corrected by the drop alone.
    let mut v = vec![100.0, 95.0, 120.0, 119.0, 139.0, 50.0];
    remove_counter_resets(&mut v);
    same(&v, &[100.0, 100.0, 125.0, 125.0, 145.0, 195.0]);
}

fn w<'a>(prev: f64, real_prev: f64, real_next: f64, values: &'a [f64]) -> Window<'a> {
    Window { prev, prev_t: 0, values, timestamps: &[], real_prev, real_next }
}

#[test]
fn increase_starts_and_bridges_gaps_as_victoria_does() {
    let cases: &[(f64, f64, f64, &[f64], f64)] = &[
        (NONE, NONE, NONE, &[], NONE),
        // A small first value: the counter began at zero.
        (NONE, NONE, NONE, &[1.0], 1.0),
        (NONE, NONE, NONE, &[10.0], 0.0),
        (NONE, NONE, NONE, &[1.0, 2.0, 3.0], 3.0),
        (1.0, NONE, NONE, &[1.0, 2.0, 3.0], 2.0),
        (NONE, NONE, NONE, &[5.0, 6.0, 8.0], 8.0),
        (2.0, NONE, NONE, &[5.0, 6.0, 8.0], 6.0),
        // A big first value: it is the base.
        (NONE, NONE, NONE, &[1000.0], 0.0),
        (NONE, NONE, NONE, &[1000.0, 1001.0, 1002.0], 2.0),
        // A point before a gap, however old.
        (NONE, 900.0, NONE, &[1000.0], 100.0),
        (NONE, 1100.0, NONE, &[1000.0], -100.0),
        (NONE, 900.0, NONE, &[1000.0, 1001.0, 1002.0], 102.0),
        // The point after the window says how fast it grows.
        (NONE, NONE, 990.0, &[1000.0], 0.0),
        (NONE, NONE, 800.0, &[1000.0], 1000.0),
    ];
    for (prev, real_prev, real_next, values, want) in cases {
        let got = delta(&w(*prev, *real_prev, *real_next, values));
        assert!((got.is_nan() && want.is_nan()) || got == *want, "prev {prev}, real prev {real_prev}, next {real_next}, {values:?}: got {got}, want {want}");
    }
}

#[test]
fn over_the_whole_series_increase_is_398_and_rate_2200() {
    let mut v = VALUES.to_vec();
    remove_counter_resets(&mut v);
    let whole = Window { prev: NONE, prev_t: 0, values: &v, timestamps: &TIMES, real_prev: NONE, real_next: NONE };
    assert_eq!(delta(&whole), 398.0);
    assert!((deriv_fast(&whole) - 2200.0).abs() < 1e-9);
}

#[test]
fn a_range_query_steps_as_victoria_steps() {
    // Victoria's own range cases set no window adjustment, as their rollupConfig does not.
    // Its "delta" case: rollupDelta from 0 to 160 by 40, no window given.
    let times: Vec<i64> = (0..=160).step_by(40).collect();
    same(&rollup(Func::Increase, &VALUES, &TIMES, &times, 40, 0, false, false), &[NONE, 21.0, -9.0, 22.0, 0.0]);
    // Its "deriv_fast" case: from 0 to 20 by 4.
    let times: Vec<i64> = (0..=20).step_by(4).collect();
    same(&rollup(Func::Rate, &VALUES, &TIMES, &times, 4, 0, false, false), &[NONE, NONE, NONE, 0.0, -8900.0, 0.0]);
}

#[test]
fn the_scrape_interval_and_its_tolerance() {
    assert_eq!(app_metrics::scrape_interval_ms(&[0, 10_000, 20_000, 30_000], 1), 10_000);
    assert_eq!(app_metrics::scrape_interval_ms(&[5], 7), 7);
    assert_eq!(app_metrics::max_prev_interval_ms(10_000), 15_000);
    assert_eq!(app_metrics::max_prev_interval_ms(30_000), 37_500);
    assert_eq!(app_metrics::max_prev_interval_ms(2_000), 10_000);
}

#[test]
fn only_rate_and_last_stretch_a_window_not_given() {
    assert!(Func::Rate.adjusts_window() && Func::Last.adjusts_window());
    assert!(!Func::Increase.adjusts_window(), "Victoria's increase keeps the step as its window");
    // Points every 10 s, asked every 5 s: a 5 s window holds at most one point, and stretched to 15 s it holds two.
    let times_ms: Vec<i64> = (0..10).map(|i| i * 10_000).collect();
    let values: Vec<f64> = (0..10).map(|i| f64::from(i) * 10.0).collect();
    let at = [45_000];
    // Unstretched, (40 s, 45 s] holds no point: Victoria says the value did not change.
    assert_eq!(rollup(Func::Rate, &values, &times_ms, &at, 5_000, 0, false, false)[0], 0.0);
    let stretched = rollup(Func::Rate, &values, &times_ms, &at, 5_000, 0, false, true)[0];
    assert!((stretched - 1.0).abs() < 1e-9, "one a second: {stretched}");
}

// ---- Groups, quantiles and topk over streams. ----

use std::collections::BTreeMap;

use infr_server::app_metrics::{Agg, Ask, Question, Stream, answer, histogram_quantile};

fn keys(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn counter(pairs: &[(&str, &str)], start_ms: i64, every_ms: i64, values: &[f64]) -> Stream {
    Stream { keys: keys(pairs), sender_id: Id128(0), source_id: 0, unit: String::new(), monotonic: true, histogram: false, times_ms: (0..values.len() as i64).map(|i| start_ms + i * every_ms).collect(), values: values.to_vec(), bounds: vec![], counts: vec![] }
}

fn question(ask: Ask, agg: Agg, by: &[&str], times_ms: Vec<i64>, step_ms: i64, window_ms: i64) -> Question {
    Question { ask, agg, by: by.iter().map(|s| s.to_string()).collect(), times_ms, step_ms, window_ms, topk: None, instant: false }
}

#[test]
fn quantiles_interpolate_as_prometheus_does() {
    let inf = f64::INFINITY;
    assert_eq!(histogram_quantile(0.5, &[(0.1, 10.0), (0.5, 20.0), (inf, 20.0)]), 0.1);
    assert!((histogram_quantile(0.75, &[(0.1, 10.0), (0.5, 20.0), (inf, 20.0)]) - 0.3).abs() < 1e-12);
    // A rank in the overflow bucket answers the highest finite bound.
    assert_eq!(histogram_quantile(0.9, &[(0.1, 1.0), (0.5, 1.0), (inf, 10.0)]), 0.5);
    // Nothing observed: no answer, not zero.
    assert!(histogram_quantile(0.5, &[(0.1, 0.0), (inf, 0.0)]).is_nan());
    // A lowest bound at or below zero answers that bound.
    assert_eq!(histogram_quantile(0.25, &[(-1.0, 5.0), (inf, 10.0)]), -1.0);
}

fn histogram(pairs: &[(&str, &str)], start_ms: i64, every_ms: i64, bounds: &[f64], counts: &[&[u64]]) -> Stream {
    // Each point's value is its count, as a stored histogram's is.
    Stream { keys: keys(pairs), sender_id: Id128(0), source_id: 0, unit: String::new(), monotonic: true, histogram: true, times_ms: (0..counts.len() as i64).map(|i| start_ms + i * every_ms).collect(), values: counts.iter().map(|c| c.iter().sum::<u64>() as f64).collect(), bounds: bounds.to_vec(), counts: counts.iter().map(|c| c.to_vec()).collect() }
}

#[test]
fn a_reset_is_corrected_on_cumulative_bounds_not_on_buckets() {
    // Buckets [10, 90] then [1, 100]: a bucket fell, so the histogram began again, count and
    // bins together, and its 101 observations are since then, never 11 from buckets reset apart.
    let s = histogram(&[("route", "/a")], 0, 10_000, &[1.0], &[&[10, 90], &[1, 100]]);
    let q = question(Ask::CountRate, Agg::Sum, &["route"], vec![10_000], 10_000, 20_000);
    let a = answer(&[s], &q);
    let rate = a.series[0].values[0].unwrap();
    assert!((rate - 10.1).abs() < 1e-9, "101 observations over 10 s: {rate}");
    // The median: both cumulative bounds grew by 1, so it lies in the first bucket, at 0.5.
    // Resetting the two buckets apart would make the second grow by 10 and answer 1.0.
    let s = histogram(&[("route", "/a")], 0, 10_000, &[1.0], &[&[10, 90], &[1, 100]]);
    let q = question(Ask::Quantile(0.5), Agg::Sum, &["route"], vec![10_000], 10_000, 20_000);
    assert_eq!(answer(&[s], &q).series[0].values[0], Some(0.5));
}

#[test]
fn replicas_scraped_apart_add_up_by_route() {
    let a = counter(&[("label.route", "/a"), ("label.pod", "1")], 0, 10_000, &[0.0, 10.0, 20.0, 30.0, 40.0]);
    let b = counter(&[("label.route", "/a"), ("label.pod", "2")], 5_000, 10_000, &[0.0, 20.0, 40.0, 60.0, 80.0]);
    let q = question(Ask::Values(infr_server::app_metrics::Func::Rate), Agg::Sum, &["label.route"], vec![40_000], 10_000, 20_000);
    let got = answer(&[a.clone(), b.clone()], &q);
    assert_eq!(got.series.len(), 1);
    assert_eq!(got.series[0].labels, keys(&[("label.route", "/a")]));
    assert!((got.series[0].values[0].unwrap() - 3.0).abs() < 1e-9, "1/s and 2/s: {:?}", got.series[0].values);
    // A bare selector keeps them apart.
    let q = question(Ask::Values(infr_server::app_metrics::Func::Rate), Agg::None, &[], vec![40_000], 10_000, 20_000);
    assert_eq!(answer(&[a, b], &q).series.len(), 2);
}

#[test]
fn topk_chooses_at_each_step() {
    // /a is busier first, /b later: each is the top one while it leads.
    let a = counter(&[("label.route", "/a")], 0, 10_000, &[0.0, 100.0, 200.0, 210.0, 220.0]);
    let b = counter(&[("label.route", "/b")], 0, 10_000, &[0.0, 10.0, 20.0, 120.0, 220.0]);
    let mut q = question(Ask::Values(infr_server::app_metrics::Func::Increase), Agg::Sum, &["label.route"], vec![20_000, 40_000], 10_000, 10_000);
    q.topk = Some(1);
    let got = answer(&[a, b], &q);
    let route = |r: &str| got.series.iter().find(|s| s.labels["label.route"] == r).unwrap().values.clone();
    assert_eq!(route("/a"), vec![Some(100.0), None]);
    assert_eq!(route("/b"), vec![None, Some(100.0)]);
}

#[test]
fn what_cannot_be_answered_says_why() {
    let mut queue = counter(&[("label.q", "x")], 0, 10_000, &[5.0, 3.0]);
    queue.monotonic = false;
    let q = question(Ask::Values(infr_server::app_metrics::Func::Rate), Agg::Sum, &[], vec![10_000], 10_000, 20_000);
    let got = answer(&[queue], &q);
    assert!(got.series.is_empty() && got.refused[0].why.contains("may go down"));
    let h1 = histogram(&[("label.route", "/a")], 0, 10_000, &[0.1], &[&[1, 0], &[2, 0]]);
    let h2 = histogram(&[("label.route", "/a")], 0, 10_000, &[0.5], &[&[1, 0], &[2, 0]]);
    let q = question(Ask::Quantile(0.95), Agg::Sum, &["label.route"], vec![10_000], 10_000, 20_000);
    let got = answer(&[h1, h2], &q);
    assert!(got.refused[0].why.contains("different bounds"));
}

// ---- From stored points to streams: deltas, bounds, counts and milliseconds. ----

use infr_server::otlp::{Origin, PointKind, PointRow, Temporality};
use infr_server::store::streams_of;

const SEC: u64 = 1_000_000_000;

fn point(kind: PointKind, temporality: Temporality, time_ns: u64, start_ns: u64, value: f64) -> PointRow {
    PointRow {
        origin: std::sync::Arc::new(Origin { service: "backend".into(), resource: BTreeMap::new(), source_id: 1 }),
        name: "m".into(),
        unit: String::new(),
        kind,
        temporality,
        monotonic: kind != PointKind::Gauge,
        scope: String::new(),
        scope_version: String::new(),
        stream_id: 7,
        time_ns,
        start_ns,
        no_value: false,
        value,
        bounds: vec![],
        counts: vec![],
        count: 0,
        sum: 0.0,
        labels: BTreeMap::new(),
    }
}

fn hist(temporality: Temporality, time_ns: u64, start_ns: u64, bounds: &[f64], counts: &[u64]) -> PointRow {
    PointRow { bounds: bounds.to_vec(), counts: counts.to_vec(), count: counts.iter().sum(), ..point(PointKind::Histogram, temporality, time_ns, start_ns, 0.0) }
}

fn at(streams: &[Stream], ask: Ask, t_ns: u64, window_s: i64) -> Answer {
    answer(streams, &question(ask, Agg::Sum, &[], vec![(t_ns / 1_000_000) as i64], window_s * 1_000, window_s * 1_000))
}

use infr_server::app_metrics::Answer;

#[test]
fn histogram_count_buffers_are_sized_for_the_samples_they_keep() {
    let rows = (1..=100).map(|t| hist(Temporality::Cumulative, t * SEC, 0, &[1.0, 2.0], &[t, t + 1, t + 2])).collect();
    let streams = streams_of(rows);
    let counts = &streams[0].counts;
    assert_eq!(counts.len(), 100);
    assert!(counts.capacity() <= 101, "holding 100 bucket vectors reserved {}", counts.capacity());
    assert_eq!(counts[99], [100, 101, 102]);
}

#[test]
fn a_lone_delta_counts_from_its_start() {
    // One delta of 100 over the ten seconds before T: increase 100, and 10 a second.
    let t = 1_000 * SEC;
    let streams = streams_of(vec![point(PointKind::Sum, Temporality::Delta, t, t - 10 * SEC, 100.0)]);
    assert_eq!(at(&streams, Ask::Values(Func::Increase), t, 10).series[0].values, [Some(100.0)]);
    assert_eq!(at(&streams, Ask::Values(Func::Rate), t, 10).series[0].values, [Some(10.0)]);
    assert!(streams[0].counts.is_empty(), "a scalar stream keeps no histogram arrays, even at its synthetic start");
    // A delta histogram's buckets are summed the same way, each from a zero at its start.
    let streams = streams_of(vec![hist(Temporality::Delta, t, t - 10 * SEC, &[1.0], &[3, 1])]);
    let rate = at(&streams, Ask::CountRate, t, 10).series[0].values[0].unwrap();
    assert!((rate - 0.4).abs() < 1e-9, "{rate}");
    let median = at(&streams, Ask::Quantile(0.5), t, 10).series[0].values[0].unwrap();
    assert!((median - 2.0 / 3.0).abs() < 1e-9, "{median}");
}

#[test]
fn a_stream_whose_bounds_change_is_refused_not_answered_wrongly() {
    // Its one finite bound moves from 1 to 100, and the next two scrapes put everything below 100:
    // the median is 50, never 0.5. Split at the change, the group has two sets of bounds.
    let rows = vec![hist(Temporality::Cumulative, 0, 0, &[1.0], &[0, 0]), hist(Temporality::Cumulative, 10 * SEC, 0, &[100.0], &[0, 0]), hist(Temporality::Cumulative, 20 * SEC, 0, &[100.0], &[5, 0]), hist(Temporality::Cumulative, 30 * SEC, 0, &[100.0], &[10, 0])];
    let got = at(&streams_of(rows), Ask::Quantile(0.5), 30 * SEC, 20);
    assert!(got.series.is_empty() && got.refused[0].why.contains("different bounds"), "{got:?}");
}

#[test]
fn a_count_only_histogram_has_a_count_rate() {
    // No buckets, a count of 10 and then 20 ten seconds later: one observation a second.
    let rows = vec![hist(Temporality::Cumulative, 0, 0, &[], &[]), hist(Temporality::Cumulative, 10 * SEC, 0, &[], &[])];
    let rows: Vec<PointRow> = rows.into_iter().zip([10, 20]).map(|(r, c)| PointRow { count: c, ..r }).collect();
    assert_eq!(at(&streams_of(rows), Ask::CountRate, 10 * SEC, 10).series[0].values, [Some(1.0)]);
}

#[test]
fn a_count_only_histograms_one_bin_is_its_count() {
    // The same count: its one bin, +Inf, has every observation.
    let rows = vec![hist(Temporality::Cumulative, 0, 0, &[], &[]), hist(Temporality::Cumulative, 10 * SEC, 0, &[], &[])];
    let rows: Vec<PointRow> = rows.into_iter().zip([10, 20]).map(|(r, c)| PointRow { count: c, ..r }).collect();
    let got = at(&streams_of(rows), Ask::BucketRate, 10 * SEC, 10);
    assert_eq!(got.series.iter().map(|s| (s.labels["le"].as_str(), s.values.clone())).collect::<Vec<_>>(), [("+Inf", vec![Some(1.0)])], "{got:?}");
}

#[test]
fn a_histograms_reset_is_of_all_its_bins_together() {
    // [100, 10] and then, after a restart, [1, 20]: 21 observations since, in its two bins, and
    // [1, 120] after one whose count rose past the old one's.
    for (after, observed) in [([1, 20], 21.0), ([1, 120], 121.0)] {
        let rows = vec![hist(Temporality::Cumulative, 0, 0, &[1.0], &[100, 10]), hist(Temporality::Cumulative, 10 * SEC, 5 * SEC, &[1.0], &after)];
        let streams = streams_of(rows);
        let count = at(&streams, Ask::CountRate, 10 * SEC, 10).series[0].values[0].unwrap();
        let bins: Vec<f64> = at(&streams, Ask::BucketRate, 10 * SEC, 10).series.iter().map(|s| s.values[0].unwrap()).collect();
        assert!((count - observed / 10.0).abs() < 1e-9, "{after:?}: count_rate {count}");
        assert!((bins.iter().sum::<f64>() - count).abs() < 1e-9, "{after:?}: the bins {bins:?} add up to the count_rate {count}");
    }
}

#[test]
fn two_points_in_one_millisecond_keep_the_last() {
    // Victoria keeps the last of them; two would be a rate over no time.
    let rows = vec![point(PointKind::Sum, Temporality::Cumulative, 10 * SEC, 0, 10.0), point(PointKind::Sum, Temporality::Cumulative, 10 * SEC + 500_000, 0, 12.0)];
    let streams = streams_of(rows);
    assert_eq!(streams[0].values, [12.0]);
    assert_eq!(at(&streams, Ask::Values(Func::Rate), 10 * SEC, 5).series[0].values, [None]);
}

#[test]
fn a_histogram_of_more_than_200_bounds_is_refused() {
    let wide = |n: usize| histogram(&[("label.route", "/a")], 0, 10_000, &(0..n).map(|b| b as f64).collect::<Vec<_>>(), &[&vec![0; n + 1], &vec![1; n + 1]]);
    let q = question(Ask::Quantile(0.5), Agg::Sum, &["label.route"], vec![10_000], 10_000, 20_000);
    let got = answer(&[wide(201)], &q);
    assert!(got.series.is_empty() && got.refused[0].why.contains("201 bounds"), "{got:?}");
    assert_eq!(answer(&[wide(200)], &q).series.len(), 1);
}

// ---- The route: OTLP in, an answer out, against both stores. ----

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use infr_model::v2::Id128;
use infr_server::otlp::{self, Signal};
use infr_server::store::{Sender, Store};
use infr_server::store_memory::MemoryStore;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{metric::Data, number_data_point, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;
use tower::ServiceExt;

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Value::StringValue(v.into())) }), ..Default::default() }
}

/// A counter of two routes, one point every 10 s for 10 minutes before `end_ns`: /a grows 1 a second, /b 3.
fn counters(end_ns: u64) -> Vec<u8> {
    let points = |route: &'static str, per_s: f64| (0..60u64).map(move |i| NumberDataPoint { attributes: vec![kv("route", route), kv("service", "orchard-api")], start_time_unix_nano: end_ns - 600_000_000_000, time_unix_nano: end_ns - 600_000_000_000 + i * 10_000_000_000, value: Some(number_data_point::Value::AsDouble(per_s * 10.0 * i as f64)), ..Default::default() });
    let metric = Metric { name: "orchard_http_server_requests_total".into(), data: Some(Data::Sum(Sum { data_points: points("/a", 1.0).chain(points("/b", 3.0)).collect(), aggregation_temporality: 2, is_monotonic: true })), ..Default::default() };
    ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: Some(Resource { attributes: vec![kv("service.name", "backend")], ..Default::default() }), scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

async fn ask<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str, query: &str) -> (StatusCode, serde_json::Value) {
    let app = infr_server::api::router(store, tenant.into(), "t".into());
    let r = app.oneshot(Request::get(format!("/v1/app/series?{query}")).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
    let status = r.status();
    let bytes = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

async fn route_answers<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let now = infr_server::otlp_http::now_ns();
    let end = now - now % 10_000_000_000;
    let body = counters(end);
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(5), scope: "cluster:lab".into(), project: None };
    infr_server::otlp_http::ingest(&*store, &who, Signal::Metrics, &body, otlp::decode(Signal::Metrics, &body).unwrap(), now).await.unwrap();
    let (from, to) = (end - 300_000_000_000, end - 10_000_000_000);
    let base = format!("from={from}&to={to}&step_s=60&window_s=60&name=orchard_http_server_requests_total");
    let (status, a) = ask(store.clone(), tenant, &format!("{base}&fn=rate&by=label.route")).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    let rate = |a: &serde_json::Value, route: &str| a["series"].as_array().unwrap().iter().find(|s| s["labels"]["label.route"] == route).map(|s| s["values"][2].as_f64().unwrap());
    assert!((rate(&a, "/a").unwrap() - 1.0).abs() < 1e-9 && (rate(&a, "/b").unwrap() - 3.0).abs() < 1e-9, "{a}");
    // The same name without _total, as a collector may have stored it, and a filter.
    let (_, a) = ask(store.clone(), tenant, &format!("from={from}&to={to}&step_s=60&window_s=60&name=orchard_http_server_requests&fn=increase&where=label.route!~/b|/c")).await;
    assert_eq!(a["series"].as_array().unwrap().len(), 1, "{a}");
    assert!((a["series"][0]["values"][2].as_f64().unwrap() - 60.0).abs() < 1e-9, "{a}");
    // For a workload no source is tied to: nothing is read, and the answer says which sources were left out.
    let (status, a) = ask(store.clone(), tenant, &format!("{base}&workload=cluster:lab,K8s,orchard,backend")).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["series"].as_array().unwrap().len(), 0, "{a}");
    assert_eq!(a["ties"][0]["used"], false, "{a}");
    assert_eq!(ask(store.clone(), tenant, &format!("{base}&workload=nonsense")).await.0, StatusCode::BAD_REQUEST);
    // The names seen, with their kind and label keys.
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let r = app.oneshot(Request::get(format!("/v1/app/metrics?from={from}&to={to}")).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
    let names: serde_json::Value = serde_json::from_slice(&http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes()).unwrap();
    assert_eq!(names["metrics"][0]["name"], "orchard_http_server_requests_total", "{names}");
    assert_eq!(names["metrics"][0]["kind"], "sum");
    assert_eq!(names["metrics"][0]["label_keys"], serde_json::json!(["route", "service"]));
    assert_eq!(names["metrics"][0]["streams"], 2);
    // Nothing matches: no series, not zeros.
    let (_, a) = ask(store.clone(), tenant, &format!("{base}&where=label.route=/none")).await;
    assert_eq!(a["series"].as_array().unwrap().len(), 0);
    // Questions that cannot be answered say why.
    assert_eq!(ask(store.clone(), tenant, &format!("from={from}&to={to}&step_s=0.1&name=x")).await.0, StatusCode::BAD_REQUEST, "a step under a second");
    assert_eq!(ask(store.clone(), tenant, &format!("{base}&where=route=/a")).await.0, StatusCode::BAD_REQUEST, "a bare key");
    assert_eq!(ask(store.clone(), tenant, &format!("from={from}&to={to}&step_s=60&name=~orchard_(http")).await.0, StatusCode::BAD_REQUEST, "a pattern that is not one");
    assert_eq!(ask(store.clone(), tenant, &format!("{base}&by=attr.route")).await.0, StatusCode::BAD_REQUEST, "a key no metric stream has: both routes would be one total");
    assert_eq!(ask(store.clone(), tenant, &format!("{base}&fn=rate&fn=last")).await.0, StatusCode::BAD_REQUEST, "a key that takes one value, given twice");
    assert_eq!(ask(store, tenant, &format!("from={from}&to={}&step_s=1&name=x", from + 2_000_000_000_000)).await.0, StatusCode::BAD_REQUEST, "too many steps");
}

#[tokio::test]
async fn the_series_route_answers_from_memory() {
    route_answers(Arc::new(MemoryStore::default()), "t-route").await;
}

#[tokio::test]
async fn sql_the_series_route_answers_from_clickhouse() {
    let Some(store) = common::sql_store().await else { return };
    route_answers(Arc::new(store), &format!("t-route-{}", infr_server::store::query_id())).await;
}

async fn sql_store() -> Option<infr_server::store_sql::SqlStore> {
    common::sql_store().await
}

fn sql_tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

/// Gauges at one time: each a name, an instrumentation scope, a resource's service, and a value.
fn gauges(at_ns: u64, points: &[(&str, &str, &str, f64)]) -> Vec<u8> {
    let resource_metrics = points
        .iter()
        .map(|(name, scope, service, value)| ResourceMetrics {
            resource: Some(Resource { attributes: vec![kv("service.name", service)], ..Default::default() }),
            scope_metrics: vec![ScopeMetrics {
                scope: Some(opentelemetry_proto::tonic::common::v1::InstrumentationScope { name: scope.to_string(), ..Default::default() }),
                metrics: vec![Metric { name: name.to_string(), data: Some(Data::Gauge(opentelemetry_proto::tonic::metrics::v1::Gauge { data_points: vec![NumberDataPoint { attributes: vec![kv("job", "x")], time_unix_nano: at_ns, value: Some(number_data_point::Value::AsDouble(*value)), ..Default::default() }] })), ..Default::default() }],
                ..Default::default()
            }],
            ..Default::default()
        })
        .collect();
    ExportMetricsServiceRequest { resource_metrics }.encode_to_vec()
}

async fn ingest_as<S: Store>(store: &S, who: &Sender, body: &[u8]) {
    infr_server::otlp_http::ingest(store, who, Signal::Metrics, body, otlp::decode(Signal::Metrics, body).unwrap(), infr_server::otlp_http::now_ns()).await.unwrap();
}

async fn get_json<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str, uri: &str) -> (StatusCode, serde_json::Value) {
    let app = infr_server::api::router(store, tenant.into(), "t".into());
    let r = app.oneshot(Request::get(uri).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
    let status = r.status();
    let bytes = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

/// The same resource and gauge from two collectors, at the same nanosecond: two sources and two
/// streams, each tied by its own sender's scope.
async fn two_senders_stay_apart<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let now = infr_server::otlp_http::now_ns();
    let at = now - 60_000_000_000;
    let a = Sender { tenant: tenant.into(), name: "a".into(), id: Id128(11), scope: "cluster:lab".into(), project: None };
    let b = Sender { tenant: tenant.into(), name: "b".into(), id: Id128(12), scope: "cluster:other".into(), project: None };
    assert_eq!(store.ingest_token_make(&a, &format!("hash-a-{tenant}")).await.unwrap(), infr_server::store::Made::Made);
    // A token for another sender of the same name as b: b's own ID has no scope here.
    assert_eq!(store.ingest_token_make(&Sender { id: Id128(99), ..b.clone() }, &format!("hash-b-{tenant}")).await.unwrap(), infr_server::store::Made::Made);
    ingest_as(&*store, &a, &gauges(at, &[("up", "app", "backend", 3.0)])).await;
    ingest_as(&*store, &b, &gauges(at, &[("up", "app", "backend", 7.0)])).await;
    let w = format!("from={at}&to={at}&step_s=10&name=up&fn=last");
    let (status, one) = ask(store.clone(), tenant, &format!("{w}&agg=none")).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    let mut values: Vec<f64> = one["series"].as_array().unwrap().iter().map(|s| s["values"][0].as_f64().unwrap()).collect();
    values.sort_by(f64::total_cmp);
    assert_eq!(values, [3.0, 7.0], "two collectors are two streams: {one}");
    let (_, sum) = ask(store.clone(), tenant, &format!("{w}&agg=sum")).await;
    assert_eq!(sum["series"][0]["values"][0], 10.0, "{sum}");
    let (status, seen) = get_json(store.clone(), tenant, &format!("/v1/app/sources?from={}&to={now}", at - 1)).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    let sources = seen["sources"].as_array().unwrap();
    let mut senders: Vec<&str> = sources.iter().map(|s| s["source"]["sender"].as_str().unwrap()).collect();
    senders.sort();
    assert_eq!(senders, ["a", "b"], "{seen}");
    let why = |name: &str| sources.iter().find(|s| s["source"]["sender"] == name).unwrap()["tie"]["Untied"]["why"].as_str().unwrap().to_string();
    assert!(why("b").contains("no scope"), "b's ID has no scope, whatever its name: {seen}");
    assert!(!why("a").contains("no scope"), "{seen}");
}

fn values(a: &serde_json::Value) -> Vec<f64> {
    let mut out: Vec<f64> = a["series"].as_array().unwrap_or_else(|| panic!("no series: {a}")).iter().flat_map(|s| s["values"].as_array().unwrap().iter().filter_map(|v| v.as_f64())).collect();
    out.sort_by(f64::total_cmp);
    out
}

/// `from = to` is an instant query; and the sources of a workload are chosen over the span the
/// rollup reads, not over the steps alone.
async fn instants_and_their_ties<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(21), scope: "cluster:lab".into(), project: None };
    let now = infr_server::otlp_http::now_ns();
    let t = now - now % SEC - 120 * SEC;
    ingest_as(&*store, &who, &gauges(t - 2 * SEC, &[("lone", "app", "backend", 1.0)])).await;
    ingest_as(&*store, &who, &gauges(t - SEC, &[("near", "app", "worker", 4.0)])).await;
    // An instant's lookback is its step: one second does not reach two seconds back.
    let (status, a) = ask(store.clone(), tenant, &format!("from={t}&to={t}&step_s=1&name=lone&fn=last")).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert!(values(&a).is_empty(), "{a}");
    let (_, a) = ask(store.clone(), tenant, &format!("from={t}&to={t}&step_s=10&name=lone&fn=last")).await;
    assert_eq!(values(&a), [1.0], "{a}");
    // A gauge a second before T answers T; asked for a workload, its source is among the ties weighed.
    let (_, a) = ask(store.clone(), tenant, &format!("from={t}&to={t}&step_s=10&name=near&fn=last")).await;
    assert_eq!(values(&a), [4.0], "{a}");
    let (_, a) = ask(store.clone(), tenant, &format!("from={t}&to={t}&step_s=10&name=near&fn=last&workload=cluster:lab,K8s,orchard,worker")).await;
    let services: Vec<&str> = a["ties"].as_array().unwrap().iter().map(|x| x["source"]["service"].as_str().unwrap()).collect();
    assert!(services.contains(&"worker"), "the source the rollup reads was not weighed: {a}");
}

#[tokio::test]
async fn an_instant_and_its_ties_in_memory() {
    instants_and_their_ties(Arc::new(MemoryStore::default()), "t-instant").await;
}

#[tokio::test]
async fn sql_an_instant_and_its_ties_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    instants_and_their_ties(Arc::new(store), &sql_tenant("t-instant")).await;
}

/// A stream's scope is among its labels, and a name in another form matches only the kind it
/// is that form of.
async fn scopes_and_name_forms<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(22), scope: "cluster:lab".into(), project: None };
    let at = infr_server::otlp_http::now_ns() - 60 * SEC;
    ingest_as(&*store, &who, &gauges(at, &[("g", "a", "backend", 2.0), ("g", "b", "backend", 3.0), ("jobs", "app", "backend", 2.0), ("jobs_total", "app", "backend", 3.0)])).await;
    let w = format!("from={at}&to={at}&step_s=10&fn=last");
    let (_, a) = ask(store.clone(), tenant, &format!("{w}&name=g&agg=none")).await;
    let scopes: Vec<&str> = a["series"].as_array().unwrap().iter().map(|s| s["labels"]["otel_scope_name"].as_str().unwrap_or("none")).collect();
    assert_eq!(scopes, ["a", "b"], "{a}");
    let (_, a) = ask(store.clone(), tenant, &format!("{w}&name=g&by=otel_scope_name")).await;
    assert_eq!(a["series"].as_array().unwrap().len(), 2, "{a}");
    // Two gauges: neither name is the other's `_total` form.
    let (_, a) = ask(store.clone(), tenant, &format!("{w}&name=jobs")).await;
    assert_eq!(values(&a), [2.0], "{a}");
    let (_, a) = ask(store.clone(), tenant, &format!("{w}&name=jobs_total")).await;
    assert_eq!(values(&a), [3.0], "{a}");
}

#[tokio::test]
async fn scopes_and_name_forms_in_memory() {
    scopes_and_name_forms(Arc::new(MemoryStore::default()), "t-forms").await;
}

#[tokio::test]
async fn sql_scopes_and_name_forms_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    scopes_and_name_forms(Arc::new(store), &sql_tenant("t-forms")).await;
}

/// The metric names of a window: for a workload, only its sources'; waiting a turn among the
/// four; and saying when they were cut at 10,000.
async fn the_catalogue<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(23), scope: "cluster:lab".into(), project: None };
    let at = infr_server::otlp_http::now_ns() - 60 * SEC;
    let names: Vec<String> = (0..10_001).map(|i| format!("n{i:05}")).collect();
    let metrics = names.iter().map(|n| Metric { name: n.clone(), data: Some(Data::Gauge(opentelemetry_proto::tonic::metrics::v1::Gauge { data_points: vec![NumberDataPoint { time_unix_nano: at, value: Some(number_data_point::Value::AsDouble(1.0)), ..Default::default() }] })), ..Default::default() }).collect();
    let body = ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: Some(Resource { attributes: vec![kv("service.name", "backend")], ..Default::default() }), scope_metrics: vec![ScopeMetrics { metrics, ..Default::default() }], ..Default::default() }] }.encode_to_vec();
    ingest_as(&*store, &who, &body).await;
    let uri = format!("/v1/app/metrics?from={}&to={}", at - SEC, at + SEC);
    let (status, a) = get_json(store.clone(), tenant, &uri).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!((a["metrics"].as_array().unwrap().len(), a["truncated"].as_bool()), (10_000, Some(true)));
    // For a workload no source is tied to: no names, and the ties say why.
    let (_, a) = get_json(store.clone(), tenant, &format!("{uri}&workload=cluster:lab,K8s,orchard,backend")).await;
    assert_eq!((a["metrics"].as_array().map(Vec::len), a["ties"][0]["used"].as_bool()), (Some(0), Some(false)), "{}", a["ties"]);
    // While all question slots are busy, it waits its turn.
    let held = infr_server::app_logs::QUESTIONS.acquire_many(12).await.unwrap();
    let waiting = {
        let (store, tenant, uri) = (store.clone(), tenant.to_string(), uri.clone());
        tokio::spawn(async move { get_json(store, &tenant, &uri).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!waiting.is_finished(), "the catalogue did not wait its turn");
    drop(held);
    assert_eq!(waiting.await.unwrap().0, StatusCode::OK);
}

/// A read over its points' limit is refused, saying so, and ClickHouse stops it rather than
/// sending what would be thrown away.
async fn too_many_points<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    assert_eq!(infr_server::store::MAX_POINTS, 2_000_000);
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(24), scope: "cluster:lab".into(), project: None };
    let at = infr_server::otlp_http::now_ns() - 60 * SEC;
    let points = (0..10).map(|i| NumberDataPoint { time_unix_nano: at - i * SEC, value: Some(number_data_point::Value::AsDouble(1.0)), ..Default::default() }).collect();
    let metric = Metric { name: "many".into(), data: Some(Data::Gauge(opentelemetry_proto::tonic::metrics::v1::Gauge { data_points: points })), ..Default::default() };
    let body = ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: Some(Resource { attributes: vec![kv("service.name", "backend")], ..Default::default() }), scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec();
    ingest_as(&*store, &who, &body).await;
    let mut read = infr_server::store::PointsRead { names: infr_server::api::name_forms("many"), from_ns: at - 60 * SEC, to_ns: at, k: store.published(tenant).await.unwrap(), max_points: Some(5), ..Default::default() };
    match store.read_points(tenant, &read).await.unwrap() {
        Err(why) => assert!(why.contains("more than 5 points"), "{why}"),
        Ok(streams) => panic!("{} streams read past a limit of 5 points", streams.len()),
    }
    read.max_points = Some(10);
    assert_eq!(store.read_points(tenant, &read).await.unwrap().map(|s| s.iter().map(|x| x.times_ms.len()).sum::<usize>()), Ok(10));
    read.max_bytes = Some(512);
    assert!(store.read_points(tenant, &read).await.unwrap().unwrap_err().contains("decoded"), "ten points cannot fit in 512 bytes");
    read.max_bytes = Some(8192);
    assert_eq!(store.read_points(tenant, &read).await.unwrap().unwrap()[0].values.len(), 10);
    // Each change of bounds repeats the keys in a separate normalized stream.
    let metadata = "x".repeat(1500);
    for i in 0..10 {
        let body = common::histogram_request(&[("label", metadata.as_str())], "changing", &[i as f64], at - 20 * SEC, &[(at - i * SEC, vec![1, 2])]);
        ingest_as(&*store, &who, &body).await;
    }
    read.names = infr_server::api::name_forms("changing");
    read.k = store.published(tenant).await.unwrap();
    assert!(store.read_points(tenant, &read).await.unwrap().unwrap_err().contains("decoded"));
    read.from_ns = at;
    assert_eq!(store.read_points(tenant, &read).await.unwrap().unwrap().len(), 1);
}

#[tokio::test]
async fn too_many_points_are_refused_in_memory() {
    let store = Arc::new(MemoryStore::default());
    too_many_points(store.clone(), "t-points").await;
    // Even an unmatched name must not build an unbounded index of candidate requests.
    let read = infr_server::store::PointsRead { names: infr_server::api::name_forms("absent"), k: u64::MAX, to_ns: u64::MAX, max_bytes: Some(64), ..Default::default() };
    assert!(store.read_points("t-points", &read).await.unwrap().unwrap_err().contains("decoded"));
}

#[tokio::test]
async fn sql_too_many_points_are_refused_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    too_many_points(Arc::new(store), &sql_tenant("t-points")).await;
}

#[tokio::test]
async fn the_catalogue_in_memory() {
    the_catalogue(Arc::new(MemoryStore::default()), "t-catalogue").await;
}

#[tokio::test]
async fn sql_the_catalogue_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    the_catalogue(Arc::new(store), &sql_tenant("t-catalogue")).await;
}

#[tokio::test]
async fn two_senders_of_one_resource_stay_apart_in_memory() {
    two_senders_stay_apart(Arc::new(MemoryStore::default()), "t-two").await;
}

#[tokio::test]
async fn sql_two_senders_of_one_resource_stay_apart_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    two_senders_stay_apart(Arc::new(store), &sql_tenant("t-two")).await;
}

/// More than twelve moments in a window: the map is built at its two ends alone, and a source
/// whose own times are far from both is not tied at a moment it did not send at.
async fn ties_at_the_windows_ends<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(25), scope: "cluster:lab".into(), project: None };
    assert_eq!(store.ingest_token_make(&who, &format!("hash-ends-{tenant}")).await.unwrap(), infr_server::store::Made::Made);
    let now = infr_server::otlp_http::now_ns();
    let from = now - now % SEC - 7_200 * SEC;
    let to = from + 3_600 * SEC;
    // Fourteen sources, one every four minutes from the window's start.
    let services: Vec<String> = (0..14).map(|i| format!("s{i}")).collect();
    for (i, s) in services.iter().enumerate() {
        ingest_as(&*store, &who, &gauges(from + i as u64 * 240 * SEC, &[("up", "app", s, 1.0)])).await;
    }
    let (status, a) = get_json(store.clone(), tenant, &format!("/v1/app/sources?from={from}&to={to}")).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["tied_at_window_ends"], true, "{a}");
    let why = |service: &str| a["sources"].as_array().unwrap().iter().find(|s| s["source"]["service"] == service).unwrap()["tie"]["Untied"]["why"].as_str().unwrap().to_string();
    assert!(!why("s0").contains("too long"), "s0 sent at the window's start: {}", why("s0"));
    for s in &services[1..] {
        assert!(why(s).contains("too long"), "{s}: {}", why(s));
    }
}

#[tokio::test]
async fn ties_at_the_windows_ends_in_memory() {
    ties_at_the_windows_ends(Arc::new(MemoryStore::default()), "t-ends").await;
}

#[tokio::test]
async fn sql_ties_at_the_windows_ends_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    ties_at_the_windows_ends(Arc::new(store), &sql_tenant("t-ends")).await;
}

/// Ties are kept for the questions that follow at the same K, but a sender's scope is not kept by
/// K: once it changes, the next question ties by the new one.
#[tokio::test]
async fn kept_ties_follow_a_change_of_scope() {
    use infr_server::store::Registry;
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-kept";
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(27), scope: "cluster:lab".into(), project: None };
    let now = infr_server::otlp_http::now_ns();
    let at = now - now % SEC - 3_600 * SEC;
    ingest_as(&*store, &who, &gauges(at, &[("up", "app", "s", 1.0)])).await;
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let why = |app: axum::Router| async move {
        let r = app.oneshot(Request::get(format!("/v1/app/sources?from={}&to={}", at - SEC, at + SEC)).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
        let bytes = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
        let a: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (a["k"].clone(), a["sources"][0]["tie"]["Untied"]["why"].as_str().unwrap_or_default().to_string())
    };
    let (k1, first) = why(app.clone()).await;
    assert!(first.contains("has no scope"), "{first}");
    assert_eq!(store.ingest_token_make(&who, "hash-kept").await.unwrap(), infr_server::store::Made::Made);
    let (k2, second) = why(app.clone()).await;
    assert_eq!(k1, k2, "the same K");
    assert!(!second.contains("has no scope"), "the new scope is not used: {second}");
}

/// A source is tied at moments inside its own span, its first time rounded up and its last down:
/// a pod that began a few seconds after a moment is not looked for before it was there.
#[tokio::test]
async fn a_source_is_tied_at_moments_inside_its_own_span() {
    use infr_model::v2::Object;
    use infr_resolve::testkit::{Host, cid};
    use infr_server::store::{Intent, Registry, Stream, query_id, row};
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-inside";
    // The pod's process starts at 42 s and the agent's run at 50 s, after the moment at 30 s.
    let mut h = Host::new(1);
    for i in 0..30 {
        h.at(50.0 + i as f64 * 10.0).scan();
        if i == 0 {
            let Object::Process(p) = h.contained(100, 42, "/app", &cid('a'), true) else { unreachable!() };
            h.see(h.pod_container(&cid('a'), "backend-1", "shop", "backend"));
            h.see(Object::Process(p));
        }
    }
    let records = h.records();
    let (first, last) = (records.first().unwrap(), records.last().unwrap());
    let intent = Intent { query_id: query_id(), stream: Stream::Records, producer: first.producer, epoch: first.epoch, first_seq: first.seq, last_seq: last.seq, rows: 0 };
    let k = store.reserve(tenant, records.len() as u64, &intent).await.unwrap();
    let rows: Vec<_> = records.into_iter().enumerate().map(|(i, r)| row(k + i as u64, r)).collect();
    store.insert(tenant, &intent.query_id, &rows).await.unwrap();
    store.acknowledge(tenant, Stream::Records, h.producer, h.epoch, &[], rows.last().unwrap().stored.k, Some(&intent.query_id)).await.unwrap();
    // The pod's metrics from 45 s, named by its pod.
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(28), scope: format!("host:{}", h.producer), project: None };
    assert_eq!(store.ingest_token_make(&who, "hash-inside").await.unwrap(), infr_server::store::Made::Made);
    for at in [h.wall(45.0), h.wall(200.0)] {
        let mut body = ExportMetricsServiceRequest::decode(gauges(at, &[("up", "app", "backend", 1.0)]).as_slice()).unwrap();
        let resource = body.resource_metrics[0].resource.as_mut().unwrap();
        resource.attributes.extend([kv("k8s.pod.name", "backend-1"), kv("k8s.namespace.name", "shop")]);
        ingest_as(&*store, &who, &body.encode_to_vec()).await;
    }
    let (status, a) = get_json(store.clone(), tenant, &format!("/v1/app/sources?from={}&to={}", h.wall(0.0), h.wall(300.0))).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["sources"][0]["tie"]["Tied"]["workload"]["name"], "backend", "{a}");
}

/// A listener a.service holds until 30 s and b.service from 35 s, and a scrape of it from 41 s to
/// 45 s: b's. Its times round to no moment inside its span, so it is tied at its own times, and
/// not at 30 s, when the address was a's. With the map built at the window's ends, it is untied:
/// neither end is inside its span.
#[tokio::test]
async fn a_short_source_is_tied_at_its_own_times_and_never_before_them() {
    use infr_model::v2::Object;
    use infr_resolve::testkit::Host;
    use infr_server::store::{Intent, Registry, Stream, query_id, row};
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-short";
    let mut h = Host::new(1);
    h.at(0.0).scan();
    h.see(h.process(100, 0, "/usr/bin/a", "/system.slice/a.service"));
    let socket = h.listener(11, "0.0.0.0:9716", &["10.77.3.24:9716"], &[h.pkey(100, 0)]);
    h.see(socket.clone());
    for t in [10.0, 20.0, 30.0, 35.0] {
        h.at(t).scan();
    }
    h.see(h.process(200, 34, "/usr/bin/b", "/system.slice/b.service"));
    let Object::Listener(mut handed) = socket else { unreachable!() };
    handed.holders = vec![h.pkey(200, 34)];
    h.see(Object::Listener(handed));
    for i in 0..30 {
        h.at(40.0 + i as f64 * 5.0).scan();
    }
    let records = h.records();
    let (first, last) = (records.first().unwrap(), records.last().unwrap());
    let intent = Intent { query_id: query_id(), stream: Stream::Records, producer: first.producer, epoch: first.epoch, first_seq: first.seq, last_seq: last.seq, rows: 0 };
    let k = store.reserve(tenant, records.len() as u64, &intent).await.unwrap();
    let rows: Vec<_> = records.into_iter().enumerate().map(|(i, r)| row(k + i as u64, r)).collect();
    store.insert(tenant, &intent.query_id, &rows).await.unwrap();
    store.acknowledge(tenant, Stream::Records, h.producer, h.epoch, &[], rows.last().unwrap().stored.k, Some(&intent.query_id)).await.unwrap();
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(29), scope: format!("host:{}", h.producer), project: None };
    assert_eq!(store.ingest_token_make(&who, "hash-short").await.unwrap(), infr_server::store::Made::Made);
    for at in [h.wall(41.0), h.wall(45.0)] {
        let mut body = ExportMetricsServiceRequest::decode(gauges(at, &[("up", "app", "probe", 1.0)]).as_slice()).unwrap();
        body.resource_metrics[0].resource.as_mut().unwrap().attributes.push(kv("service.instance.id", "10.77.3.24:9716"));
        ingest_as(&*store, &who, &body.encode_to_vec()).await;
    }
    let (status, a) = get_json(store.clone(), tenant, &format!("/v1/app/sources?from={}&to={}", h.wall(0.0), h.wall(300.0))).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["sources"][0]["tie"]["Tied"]["workload"]["name"], "b.service", "{a}");
    // Thirteen more sources later in an hour: the map is built at the window's ends alone, and the
    // start, 10 s, is before the scrape's first time.
    let from = h.wall(10.0);
    for i in 0..13 {
        ingest_as(&*store, &who, &gauges(h.wall(610.0 + i as f64 * 240.0), &[("up", "app", &format!("s{i}"), 1.0)])).await;
    }
    let (status, a) = get_json(store.clone(), tenant, &format!("/v1/app/sources?from={from}&to={}", from + 3_600 * SEC)).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["tied_at_window_ends"], true, "{a}");
    let probe = a["sources"].as_array().unwrap().iter().find(|s| s["source"]["service"] == "probe").unwrap();
    assert!(probe["tie"]["Untied"]["why"].as_str().is_some_and(|why| why.contains("too long")), "{probe}");
}

/// A host whose pod shop/backend-1 runs from 42 s, scanned every 10 s from 50 s to 340 s, and the
/// pod's metrics at 45 s and 200 s, named by its pod, from a sender scoped to the host.
async fn a_pod_and_its_metrics(store: &MemoryStore, tenant: &str, sender: u128) -> infr_resolve::testkit::Host {
    use infr_model::v2::Object;
    use infr_resolve::testkit::{Host, cid};
    use infr_server::store::{Intent, Registry, Stream, query_id, row};
    let mut h = Host::new(1);
    for i in 0..30 {
        h.at(50.0 + i as f64 * 10.0).scan();
        if i == 0 {
            let Object::Process(p) = h.contained(100, 42, "/app", &cid('a'), true) else { unreachable!() };
            h.see(h.pod_container(&cid('a'), "backend-1", "shop", "backend"));
            h.see(Object::Process(p));
        }
    }
    let records = h.records();
    let (first, last) = (records.first().unwrap(), records.last().unwrap());
    let intent = Intent { query_id: query_id(), stream: Stream::Records, producer: first.producer, epoch: first.epoch, first_seq: first.seq, last_seq: last.seq, rows: 0 };
    let k = store.reserve(tenant, records.len() as u64, &intent).await.unwrap();
    let rows: Vec<_> = records.into_iter().enumerate().map(|(i, r)| row(k + i as u64, r)).collect();
    store.insert(tenant, &intent.query_id, &rows).await.unwrap();
    store.acknowledge(tenant, Stream::Records, h.producer, h.epoch, &[], rows.last().unwrap().stored.k, Some(&intent.query_id)).await.unwrap();
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(sender), scope: format!("host:{}", h.producer), project: None };
    assert_eq!(store.ingest_token_make(&who, &format!("hash-{tenant}")).await.unwrap(), infr_server::store::Made::Made);
    for at in [h.wall(45.0), h.wall(200.0)] {
        let mut body = ExportMetricsServiceRequest::decode(gauges(at, &[("up", "app", "backend", 1.0)]).as_slice()).unwrap();
        let resource = body.resource_metrics[0].resource.as_mut().unwrap();
        resource.attributes.extend([kv("k8s.pod.name", "backend-1"), kv("k8s.namespace.name", "shop")]);
        ingest_as(store, &who, &body.encode_to_vec()).await;
    }
    h
}

/// A read that fails while a map for ties is built is the server's failure, not a statement that
/// no agent's records make a map: it is answered as not now, and is not kept.
#[tokio::test]
async fn a_failed_read_of_a_map_is_not_kept() {
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-failed-map";
    let h = a_pod_and_its_metrics(&store, tenant, 30).await;
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let uri = format!("/v1/app/sources?from={}&to={}", h.wall(0.0), h.wall(300.0));
    store.fail_next(infr_server::store_memory::Fault::ReadRanges);
    let (status, a) = ask_app(&app, &uri).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{a}");
    let (status, a) = ask_app(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["sources"][0]["tie"]["Tied"]["workload"]["name"], "backend", "the failure was kept: {a}");
}

/// Kept ties and maps last a minute: what they are not kept by, such as retention, is seen after.
#[tokio::test(start_paused = true)]
async fn kept_ties_and_maps_last_a_minute() {
    use infr_server::store::Retention;
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-minute";
    // A source three days old, under retention of thirty days and then of two.
    let now = infr_server::otlp_http::now_ns();
    let at = now - now % SEC - 3 * 86_400 * SEC;
    ingest_as(&*store, &Sender { tenant: tenant.into(), name: "c".into(), id: Id128(31), scope: "cluster:lab".into(), project: None }, &gauges(at, &[("up", "app", "old", 1.0)])).await;
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let window = format!("/v1/app/sources?from={}&to={}", at - SEC, at + SEC);
    let listed = async |app: &axum::Router| ask_app(app, &window).await.1["sources"].as_array().map_or(0, Vec::len);
    assert_eq!(listed(&app).await, 1);
    store.set_app_retention(Retention { metrics_days: 2, ..Retention::default() });
    assert_eq!(listed(&app).await, 0, "a shortened retention applies inside the cache lifetime");
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    assert_eq!(listed(&app).await, 0, "the source past retention is still listed a minute later");
    // A map: kept for another span's question within the minute, and made again after it.
    let tenant = "t-minute-map";
    let h = a_pod_and_its_metrics(&store, tenant, 32).await;
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let span = |from: f64| format!("/v1/app/sources?from={}&to={}", h.wall(from), h.wall(300.0));
    let tied = async |uri: String| ask_app(&app, &uri).await.1["sources"][0]["tie"]["Tied"]["workload"]["name"] == "backend";
    let before = store.ranges_read();
    assert!(tied(span(0.0)).await);
    let built = store.ranges_read() - before;
    assert!(built > 0);
    assert!(tied(span(1.0)).await);
    assert_eq!(store.ranges_read() - before, built, "the maps were made again within the minute");
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    assert!(tied(span(2.0)).await);
    assert_eq!(store.ranges_read() - before, 2 * built, "the maps were not made again a minute later");
}

/// Questions over different spans that arrive together and need the same maps, as a service's
/// panels with their own rollup windows do, wait for one read of each map, not one each.
#[tokio::test]
async fn questions_that_arrive_together_make_each_map_once() {
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-together";
    let h = a_pod_and_its_metrics(&store, tenant, 33).await;
    let alone = Arc::new(MemoryStore::default());
    let a = a_pod_and_its_metrics(&alone, tenant, 33).await;
    let span = |h: &infr_resolve::testkit::Host, from: f64| format!("/v1/app/sources?from={}&to={}", h.wall(from), h.wall(300.0));
    // What one question reads, asked alone.
    let (status, _) = ask_app(&infr_server::api::router(alone.clone(), tenant.into(), "t".into()), &span(&a, 0.0)).await;
    assert_eq!(status, StatusCode::OK);
    let once = alone.ranges_read();
    assert!(once > 0);
    let app = infr_server::api::router(store.clone(), tenant.into(), "t".into());
    let before = store.ranges_read();
    let spans = [span(&h, 0.0), span(&h, 1.0), span(&h, 2.0)];
    let (x, y, z) = tokio::join!(ask_app(&app, &spans[0]), ask_app(&app, &spans[1]), ask_app(&app, &spans[2]));
    for (status, a) in [x, y, z] {
        assert_eq!(status, StatusCode::OK, "{a}");
        assert_eq!(a["sources"][0]["tie"]["Tied"]["workload"]["name"], "backend", "{a}");
    }
    assert_eq!(store.ranges_read() - before, once, "each question made the maps for itself");
}

/// A question to one server, whose kept maps and ties last between questions.
async fn ask_app(app: &axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let r = app.clone().oneshot(Request::get(uri).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
    let status = r.status();
    let bytes = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// Sources that send through a long window, each starting and stopping a second after the one
/// before, as a deployment's pods do: their times fall in a few moments, and each is tied at its own.
async fn ties_steady_sources_at_their_own_times<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(26), scope: "cluster:lab".into(), project: None };
    assert_eq!(store.ingest_token_make(&who, &format!("hash-steady-{tenant}")).await.unwrap(), infr_server::store::Made::Made);
    let now = infr_server::otlp_http::now_ns();
    let from = now - now % (60 * SEC) - 7_200 * SEC;
    let to = from + 3_600 * SEC;
    let services: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
    for (i, s) in services.iter().enumerate() {
        for t in [from + 600 * SEC + i as u64 * SEC, to - 600 * SEC - i as u64 * SEC] {
            ingest_as(&*store, &who, &gauges(t, &[("up", "app", s, 1.0)])).await;
        }
    }
    let (status, a) = get_json(store.clone(), tenant, &format!("/v1/app/sources?from={from}&to={to}")).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["tied_at_window_ends"], false, "{a}");
    for s in a["sources"].as_array().unwrap() {
        let why = s["tie"]["Untied"]["why"].as_str().unwrap_or_default();
        assert!(!why.contains("too long"), "{}: {why}", s["source"]["service"]);
    }
}

#[tokio::test]
async fn ties_steady_sources_at_their_own_times_in_memory() {
    ties_steady_sources_at_their_own_times(Arc::new(MemoryStore::default()), "t-steady").await;
}

#[tokio::test]
async fn sql_ties_steady_sources_at_their_own_times_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    ties_steady_sources_at_their_own_times(Arc::new(store), &sql_tenant("t-steady")).await;
}

#[tokio::test]
async fn sources_are_listed_and_untied_without_a_map() {
    let store = Arc::new(MemoryStore::default());
    let who = Sender { tenant: "t-src".into(), name: "collector".into(), id: Id128(6), scope: "cluster:lab".into(), project: None };
    assert_eq!(infr_server::store::Registry::ingest_token_make(&*store, &who, "h").await.unwrap(), infr_server::store::Made::Made);
    let now = infr_server::otlp_http::now_ns();
    let end = now - now % 10_000_000_000;
    let body = counters(end);
    infr_server::otlp_http::ingest(&*store, &who, Signal::Metrics, &body, otlp::decode(Signal::Metrics, &body).unwrap(), now).await.unwrap();
    let app = infr_server::api::router(store, "t-src".into(), "t".into());
    let r = app.oneshot(Request::get(format!("/v1/app/sources?from={}&to={end}", end - 900_000_000_000)).header("authorization", "Bearer t").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let a: serde_json::Value = serde_json::from_slice(&http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes()).unwrap();
    let sources = a["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 1, "{a}");
    assert_eq!(sources[0]["source"]["service"], "backend");
    assert_eq!(sources[0]["source"]["rows"], 120);
    // Its resource names only a service: no rule can tie it.
    assert!(sources[0]["tie"]["Untied"]["why"].as_str().unwrap().contains("name no container"), "{a}");
}

// ---- What a heatmap reads: each bin's observations a second. ----

/// Cumulative histograms of one metric: each point a stream's labels, its time, its bounds and
/// its OTLP counts, one for each bin and the last for the overflow bin.
fn histograms(name: &str, start_ns: u64, points: &[(Vec<KeyValue>, u64, Vec<f64>, Vec<u64>)]) -> Vec<u8> {
    use opentelemetry_proto::tonic::metrics::v1::{Histogram, HistogramDataPoint};
    let data_points = points
        .iter()
        .map(|(attributes, time_ns, bounds, counts)| HistogramDataPoint { attributes: attributes.clone(), start_time_unix_nano: start_ns, time_unix_nano: *time_ns, count: counts.iter().sum(), explicit_bounds: bounds.clone(), bucket_counts: counts.clone(), ..Default::default() })
        .collect();
    let metric = Metric { name: name.into(), data: Some(Data::Histogram(Histogram { data_points, aggregation_temporality: 2 })), ..Default::default() };
    ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: Some(Resource { attributes: vec![kv("service.name", "backend")], ..Default::default() }), scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

fn near(got: Option<f64>, want: f64) -> bool {
    got.is_some_and(|g| (g - want).abs() <= 1e-9)
}

async fn bucket_rates_by_bin<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    let who = Sender { tenant: tenant.into(), name: "c".into(), id: Id128(31), scope: "cluster:lab".into(), project: None };
    let now = infr_server::otlp_http::now_ns();
    let t0 = now - now % (60 * SEC) - 180 * SEC;
    let (t1, t2) = (t0 + 60 * SEC, t0 + 120 * SEC);
    let one = |time: u64, counts: &[u64]| (vec![kv("route", "/a")], time, vec![0.1, 1.0], counts.to_vec());
    ingest_as(&*store, &who, &histograms("latency", t0 - 60 * SEC, &[one(t0, &[2, 3, 1]), one(t1, &[8, 9, 3]), one(t2, &[1, 20, 0])])).await;

    // One step at t1 with a 60 s window: 6, 6 and 2 observations in a minute.
    let at = |t: u64| format!("from={t}&to={t}&step_s=60&window_s=60&name=latency");
    let (status, a) = ask(store.clone(), tenant, &format!("{}&fn=bucket_rate", at(t1))).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    let series = a["series"].as_array().unwrap();
    let les: Vec<&str> = series.iter().map(|s| s["labels"]["le"].as_str().unwrap()).collect();
    assert_eq!(les, ["0.1", "1", "+Inf"], "one series a bucket, +Inf last: {a}");
    let rates: Vec<Option<f64>> = series.iter().map(|s| s["values"][0].as_f64()).collect();
    assert!(near(rates[0], 0.1) && near(rates[1], 0.1) && near(rates[2], 2.0 / 60.0), "{rates:?}");
    let (_, total) = ask(store.clone(), tenant, &format!("{}&fn=count_rate", at(t1))).await;
    let count_rate = total["series"][0]["values"][0].as_f64();
    assert!(near(count_rate, 14.0 / 60.0) && near(Some(rates.iter().map(|r| r.unwrap()).sum()), count_rate.unwrap()), "the bins add up to the count_rate: {rates:?} against {total}");

    // After a restart to [1, 20, 0], whose count rose past the old one's, no bin's rate is below
    // zero, and the bins still add up to the count_rate: the reset is of every bin at once.
    let (_, a) = ask(store.clone(), tenant, &format!("{}&fn=bucket_rate", at(t2))).await;
    let after: Vec<f64> = a["series"].as_array().unwrap().iter().map(|s| s["values"][0].as_f64().unwrap()).collect();
    assert!(after.len() == 3 && after.iter().all(|r| *r >= 0.0), "{a}");
    let (_, total) = ask(store.clone(), tenant, &format!("{}&fn=count_rate", at(t2))).await;
    let count_rate = total["series"][0]["values"][0].as_f64();
    assert!(near(count_rate, 21.0 / 60.0) && near(Some(after.iter().sum()), count_rate.unwrap()), "the bins add up to the count_rate after a reset: {after:?} against {total}");

    // 63 bounds are 64 buckets with +Inf, and are answered; 64 bounds are refused.
    let wide = |name: &str, n: usize| histograms(name, t0 - 60 * SEC, &[(vec![], t0, (1..=n).map(|b| b as f64).collect(), vec![0; n + 1]), (vec![], t1, (1..=n).map(|b| b as f64).collect(), vec![1; n + 1])]);
    ingest_as(&*store, &who, &wide("wide63", 63)).await;
    ingest_as(&*store, &who, &wide("wide64", 64)).await;
    let (status, a) = ask(store.clone(), tenant, &format!("from={t1}&to={t1}&step_s=60&window_s=60&name=wide63&fn=bucket_rate")).await;
    assert_eq!((status, a["series"].as_array().unwrap().len()), (StatusCode::OK, 64), "{a}");
    let (_, a) = ask(store.clone(), tenant, &format!("from={t1}&to={t1}&step_s=60&window_s=60&name=wide64&fn=bucket_rate")).await;
    assert!(a["series"].as_array().unwrap().is_empty() && a["refused"][0]["why"].as_str().unwrap().contains("at most 64 buckets"), "{a}");

    // Two streams of one group with different bounds are refused.
    let apart = histograms("apart", t0 - 60 * SEC, &[(vec![kv("route", "/a")], t0, vec![0.1], vec![0, 0]), (vec![kv("route", "/a")], t1, vec![0.1], vec![1, 1]), (vec![kv("route", "/b")], t0, vec![0.5], vec![0, 0]), (vec![kv("route", "/b")], t1, vec![0.5], vec![1, 1])]);
    ingest_as(&*store, &who, &apart).await;
    let (_, a) = ask(store.clone(), tenant, &format!("from={t1}&to={t1}&step_s=60&window_s=60&name=apart&fn=bucket_rate")).await;
    assert!(a["series"].as_array().unwrap().is_empty() && a["refused"][0]["why"].as_str().unwrap().contains("different bounds"), "{a}");

    // 500 streams of 63 bounds over 1,000 steps: refused before any rate is made.
    let many: Vec<(Vec<KeyValue>, u64, Vec<f64>, Vec<u64>)> = (0..500).flat_map(|i| [t0, t1].map(|t| (vec![kv("i", &i.to_string())], t, (1..=63).map(|b| b as f64).collect(), vec![(t - t0) / SEC; 64]))).collect();
    ingest_as(&*store, &who, &histograms("many", t0 - 60 * SEC, &many)).await;
    let from = t1 - 999 * 60 * SEC;
    let (status, a) = ask(store.clone(), tenant, &format!("from={from}&to={t1}&step_s=60&window_s=60&name=many&fn=bucket_rate")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{a}");
    assert!(a.to_string().contains("the question would read 32000000 bucket values: ask fewer steps or fewer series"), "{a}");
    // And by group, more cells than one answer holds: 4 groups of 64 buckets over 1,000 steps.
    let (status, a) = ask(store.clone(), tenant, &format!("from={from}&to={t1}&step_s=60&window_s=60&name=many&fn=bucket_rate&by=label.i&where=label.i=~0|1|2|3")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{a}");
    assert!(a.to_string().contains("256000 values"), "{a}");
}

#[tokio::test]
async fn bucket_rate_reads_each_bin() {
    bucket_rates_by_bin(Arc::new(MemoryStore::default()), "t-bins").await;
}

#[tokio::test]
async fn sql_bucket_rate_reads_each_bin_in_clickhouse() {
    let Some(store) = sql_store().await else { return };
    bucket_rates_by_bin(Arc::new(store), &sql_tenant("t-bins")).await;
}

/// Two streams of one histogram's name on one route, one in seconds and one in milliseconds,
/// with the same bounds: their quantile, and their heatmap, would add one to the other. Read
/// back, the route's group is refused in words, whatever document asks it; by a label that keeps
/// them apart, each is answered.
async fn two_units<S: Store + infr_server::store::Registry>(store: Arc<S>, tenant: &str) {
    use opentelemetry_proto::tonic::metrics::v1::{Histogram, HistogramDataPoint};
    let who = Sender { tenant: tenant.into(), name: "u".into(), id: Id128(33), scope: "cluster:lab".into(), project: None };
    let now = infr_server::otlp_http::now_ns();
    let t0 = now - now % (60 * SEC) - 180 * SEC;
    let t1 = t0 + 60 * SEC;
    let request = |name: &str, unit: &str, pod: &str, wide: bool| {
        let point = |time: u64, counts: Vec<u64>| HistogramDataPoint { attributes: vec![kv("route", "/a"), kv("pod", pod)], start_time_unix_nano: t0 - 60 * SEC, time_unix_nano: time, count: counts.iter().sum(), explicit_bounds: if wide { (1..=201).map(f64::from).collect() } else { vec![0.1, 1.0] }, bucket_counts: if wide { vec![0; 202] } else { counts }, ..Default::default() };
        let metric = Metric { name: name.into(), unit: unit.into(), data: Some(Data::Histogram(Histogram { data_points: vec![point(t0, vec![0, 0, 0]), point(t1, vec![6, 0, 0])], aggregation_temporality: 2 })), ..Default::default() };
        ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: Some(Resource { attributes: vec![kv("service.name", "backend")], ..Default::default() }), scope_metrics: vec![ScopeMetrics { metrics: vec![metric], ..Default::default() }], ..Default::default() }] }.encode_to_vec()
    };
    ingest_as(&*store, &who, &request("took", "s", "p1", false)).await;
    ingest_as(&*store, &who, &request("took", "ms", "p2", false)).await;
    for ask_for in ["fn=quantile&q=0.95", "fn=bucket_rate"] {
        let (status, a) = ask(store.clone(), tenant, &format!("from={t1}&to={t1}&step_s=60&window_s=60&name=took&{ask_for}&by=label.route")).await;
        assert_eq!(status, StatusCode::OK, "{a}");
        assert!(a["series"].as_array().unwrap().is_empty(), "{ask_for}: {a}");
        assert_eq!(a["refused"][0]["labels"], serde_json::json!({ "label.route": "/a" }), "{a}");
        assert!(a["refused"][0]["why"].as_str().unwrap().starts_with(r#"the group's histograms are in 2 units, "ms" and "s""#), "{ask_for}: {a}");
    }
    let (_, a) = ask(store.clone(), tenant, &format!("from={t1}&to={t1}&step_s=60&window_s=60&name=took&fn=quantile&q=0.95&by=label.pod")).await;
    assert_eq!((a["series"].as_array().unwrap().len(), a["refused"].as_array().unwrap().len()), (2, 0), "a group of one unit is answered: {a}");
    ingest_as(&*store, &who, &request("wide", "ms", "p3", true)).await;
    ingest_as(&*store, &who, &request("wide", "s", "p1", false)).await;
    for ask_for in ["fn=quantile&q=0.95", "fn=bucket_rate"] {
        let (_, a) = ask(store.clone(), tenant, &format!("from={t1}&to={t1}&step_s=60&window_s=60&name=wide&{ask_for}&by=label.route")).await;
        assert!(a["series"].as_array().unwrap().is_empty(), "{ask_for}: {a}");
        assert!(a["refused"][0]["why"].as_str().unwrap().contains("2 units"), "{a}");
    }
}

#[tokio::test]
async fn a_quantile_over_two_units_is_refused() {
    two_units(Arc::new(MemoryStore::default()), "t-units").await;
}

#[tokio::test]
async fn sql_a_quantile_over_two_units_is_refused() {
    let Some(store) = sql_store().await else { return };
    two_units(Arc::new(store), &sql_tenant("t-units")).await;
}

#[tokio::test]
async fn points_at_one_nanosecond_keep_request_order() {
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-ordinal";
    let at = infr_server::otlp_http::now_ns() / SEC * SEC;
    let who = Sender { tenant: tenant.into(), name: "a".into(), id: Id128(42), scope: "cluster:lab".into(), project: None };
    ingest_as(&*store, &who, &common::gauge_request(&[], "depth", &[(at, 3.0), (at, 7.0), (at + 1_000_000, 11.0)])).await;
    for (time, value) in [(at, 3.0), (at + 1_000_000, 11.0)] {
        let (_, a) = ask(store.clone(), tenant, &format!("from={time}&to={time}&step_s=1&name=depth&fn=last")).await;
        assert_eq!(a["series"][0]["values"][0], value, "{a}");
    }
}

#[tokio::test]
async fn sql_points_at_one_nanosecond_keep_request_order() {
    let Some(env) = common::sql_env() else { return };
    let store = Arc::new(sql_store().await.unwrap());
    let tenant = sql_tenant("t-ordinal");
    let at = infr_server::otlp_http::now_ns() / SEC * SEC;
    let id = Id128(42);
    // Merged parts need not keep insertion order among equal sorting keys.
    let insert = format!("INSERT INTO app_points (tenant, producer, epoch, seq, k, ordinal, stream_id, name, kind, time_ns, value) VALUES ('{tenant}','{id}','{id}',1,1,1,1,'depth','gauge',{at},7), ('{tenant}','{id}','{id}',1,1,0,1,'depth','gauge',{at},3), ('{tenant}','{id}','{id}',1,1,2,1,'depth','gauge',{},11)", at + 1_000_000);
    let r = reqwest::Client::new().post(&env.clickhouse).header("X-ClickHouse-User", "default").header("X-ClickHouse-Key", &env.password).body(insert).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    for (time, value) in [(at, 3.0), (at + 1_000_000, 11.0)] {
        let read = infr_server::store::PointsRead { names: vec![], name_pattern: Some("depth".into()), wheres: vec![], ors: vec![], sources: None, from_ns: at, to_ns: time, k: 1, max_points: None, max_bytes: None, step_ns: None, skip_buckets: false };
        let found = store.read_points(&tenant, &read).await.unwrap().unwrap();
        assert_eq!(found[0].values.last(), Some(&value));
    }
}

#[test]
fn histogram_workspace_is_bounded_before_rates_are_made() {
    // Preflight can price the full matrix from its dimensions alone.
    let mut stream = histogram(&[], 0, 1000, &vec![1.0; 200], &[]);
    stream.counts.resize_with(500_000, Vec::new);
    let q = question(Ask::Quantile(0.95), Agg::Sum, &[], vec![1000], 1000, 1000);
    assert!(infr_server::app_metrics::preflight(std::slice::from_ref(&stream), &q).unwrap_err().contains("workspace"));
    stream.counts.truncate(100);
    assert!(infr_server::app_metrics::preflight(&[stream], &q).is_ok());
}
