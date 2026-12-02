//! Rates from counters, gauges and limits, from samples as they are stored.

use infr_model::v2::Id128;
use infr_server::rates::{Kind, kind, series, series_on};
use infr_server::store::SampleRow;

const S: u64 = 1_000_000_000;
/// The wall clock at boot.
const WALL: u64 = 1_800_000_000 * S;
const INTERVAL: u64 = 15 * S;

/// A sample at `t` seconds after boot, with the wall clock offset by `wall_skew` seconds.
fn at(boot: &str, t: u64, value: f64, wall_skew: i64) -> SampleRow {
    SampleRow { k: 1, producer: Id128(1), epoch: Id128(1), seq: t, boot_id: boot.into(), boot_ns: t * S, wall_ns: (WALL as i64 + (t as i64 + wall_skew) * S as i64) as u64, subject: "\"host\"".into(), metric: "cpu_seconds".into(), value, note: String::new() }
}

fn values(metric: &str, rows: &[SampleRow], from_s: u64, to_s: u64) -> Vec<Option<f64>> {
    let refs: Vec<&SampleRow> = rows.iter().collect();
    series(metric, &refs, WALL + from_s * S, WALL + to_s * S, INTERVAL, 360).points.iter().map(|p| p.value.map(|v| (v * 1000.0).round() / 1000.0)).collect()
}

#[test]
fn names_say_what_a_metric_is() {
    assert_eq!(kind("cpu_seconds"), Kind::Counter);
    assert_eq!(kind("pressure_io_full_seconds"), Kind::Counter);
    assert_eq!(kind("tx_bytes"), Kind::Counter);
    assert_eq!(kind("oom_kills"), Kind::Count);
    assert_eq!(kind("memory_working_set_bytes"), Kind::Gauge);
    assert_eq!(kind("memory_limit_bytes"), Kind::Limit);
}

#[test]
fn a_counter_is_a_rate_per_second_over_each_bucket() {
    // Half a CPU: 7.5 CPU seconds every 15 s.
    let rows: Vec<SampleRow> = (0..=4).map(|i| at("b", 15 * i, 7.5 * i as f64, 0)).collect();
    assert_eq!(values("cpu_seconds", &rows, 0, 60), vec![Some(0.5); 4]);
}

#[test]
fn a_counter_that_goes_down_was_reset_and_leaves_a_gap_not_a_negative_or_huge_rate() {
    let rows = vec![at("b", 0, 1000.0, 0), at("b", 15, 1007.5, 0), at("b", 30, 2.0, 0), at("b", 45, 9.5, 0)];
    assert_eq!(values("cpu_seconds", &rows, 0, 45), vec![Some(0.5), None, Some(0.5)]);
}

#[test]
fn a_wall_clock_step_between_two_samples_does_not_change_the_rate() {
    // The wall clock is set back 10 s between the second and third samples; the boot clock is not.
    let rows = vec![at("b", 0, 0.0, 0), at("b", 15, 7.5, 0), at("b", 30, 15.0, -10), at("b", 45, 22.5, -10)];
    let points = values("cpu_seconds", &rows, 0, 45);
    assert!(points.iter().flatten().all(|v| (*v - 0.5).abs() < 1e-9), "{points:?}");
}

#[test]
fn a_reboot_inside_the_window_is_a_gap() {
    // The host rebooted: the second boot's clock is 20 s at the wall's 30 s, and its counter
    // happens to be above the first boot's. Neither clock nor counter is compared across boots.
    let rows = vec![at("one", 0, 0.0, 0), at("one", 15, 7.5, 0), at("two", 20, 100.0, 10), at("two", 35, 107.5, 10)];
    assert_eq!(values("cpu_seconds", &rows, 0, 45), vec![Some(0.5), None, Some(0.5)]);
}

#[test]
fn a_stretch_longer_than_three_intervals_with_nothing_is_a_gap_not_an_average() {
    // Nothing between 15 s and 90 s: the 75 s difference is not spread over it.
    let rows = vec![at("b", 0, 0.0, 0), at("b", 15, 7.5, 0), at("b", 90, 100.0, 0), at("b", 105, 107.5, 0)];
    assert_eq!(values("cpu_seconds", &rows, 0, 105), vec![Some(0.5), None, None, None, None, None, Some(0.5)]);
}

#[test]
fn a_first_reading_alone_is_waiting_for_a_second() {
    let rows = [at("b", 0, 3.0, 0)];
    let refs: Vec<&SampleRow> = rows.iter().collect();
    let s = series("cpu_seconds", &refs, WALL, WALL + 60 * S, INTERVAL, 360);
    assert!(s.waiting);
    assert!(s.points.iter().all(|p| p.value.is_none()));
}

#[test]
fn one_kill_in_a_bucket_is_one_not_a_fraction() {
    let rows: Vec<SampleRow> = [0.0, 0.0, 1.0, 1.0].iter().enumerate().map(|(i, v)| SampleRow { metric: "oom_kills".into(), ..at("b", 15 * i as u64, *v, 0) }).collect();
    assert_eq!(values("oom_kills", &rows, 0, 45), vec![Some(0.0), Some(1.0), Some(0.0)]);
}

#[test]
fn a_limit_keeps_its_last_value_and_says_where_it_changed() {
    let rows: Vec<SampleRow> = [256.0, 256.0, 512.0].iter().enumerate().map(|(i, v)| SampleRow { metric: "memory_limit_bytes".into(), ..at("b", 5 * i as u64, *v, 0) }).collect();
    let refs: Vec<&SampleRow> = rows.iter().collect();
    let s = series("memory_limit_bytes", &refs, WALL, WALL + 15 * S, INTERVAL, 360);
    assert_eq!(s.points[0].value, Some(512.0));
    assert!(s.points[0].changed);
}

#[test]
fn many_samples_make_at_most_the_points_asked_for() {
    let rows: Vec<SampleRow> = (0..=24 * 240).map(|i| at("b", 15 * i, 7.5 * i as f64, 0)).collect();
    let refs: Vec<&SampleRow> = rows.iter().collect();
    let s = series("cpu_seconds", &refs, WALL, WALL + 24 * 3600 * S, INTERVAL, 360);
    assert_eq!(s.points.len(), 360);
    assert!(s.points.iter().all(|p| p.value.is_some_and(|v| (v - 0.5).abs() < 1e-9) && p.covered > 0.99), "a rate kept through the buckets");
}

#[test]
fn a_difference_that_crosses_the_windows_end_has_its_share_of_the_time_before_it_and_no_more() {
    // Half a CPU, read at 0, 15, 30 and 45 s, then at 61 s. The window ends at 50 s, inside its
    // last bucket: that bucket has the 5 s of the 45 s to 61 s difference before the end.
    let rows: Vec<SampleRow> = [0, 15, 30, 45, 61].iter().map(|t| at("b", *t, 0.5 * *t as f64, 0)).collect();
    let refs: Vec<&SampleRow> = rows.iter().collect();
    let last = series_on("cpu_seconds", &refs, WALL, 15 * S, 4, INTERVAL, WALL + 50 * S).points[3].clone();
    assert_eq!(last.value.map(|v| (v * 1000.0).round() / 1000.0), Some(0.5), "{last:?}");
    assert!((last.covered - 5.0 / 15.0).abs() < 1e-9, "{last:?}");
    // A kill counted between 45 s and 61 s may have been after the end: not in the window.
    let kills: Vec<SampleRow> = rows.iter().map(|r| SampleRow { metric: "oom_kills".into(), value: if r.boot_ns > 45 * S { 1.0 } else { 0.0 }, ..r.clone() }).collect();
    let refs: Vec<&SampleRow> = kills.iter().collect();
    assert_eq!(series_on("oom_kills", &refs, WALL, 15 * S, 4, INTERVAL, WALL + 50 * S).points[3].value, None);
    // Nor is a gauge read after the end.
    let load: Vec<SampleRow> = [45, 55].iter().map(|t| SampleRow { metric: "load1".into(), ..at("b", *t, *t as f64, 0) }).collect();
    let refs: Vec<&SampleRow> = load.iter().collect();
    assert_eq!(series_on("load1", &refs, WALL, 15 * S, 4, INTERVAL, WALL + 50 * S).points[3].value, Some(45.0));
}

#[test]
fn a_reading_at_the_windows_end_is_in_the_last_bucket_which_holds_its_own_end() {
    // Read at 0, 15, 30 and 45 s, in a window that ends at 45 s, on the last bucket's edge: a
    // following page's V is its hosts' newest reading, at the range's end, and the page reads V
    // in the last bucket. A gauge or a limit read then is that bucket's.
    let gauge = |ts: &[u64]| -> Vec<SampleRow> { ts.iter().map(|t| SampleRow { metric: "memory_working_set_bytes".into(), ..at("b", *t, *t as f64, 0) }).collect() };
    let on_grid = |metric: &str, rows: &[SampleRow]| {
        let refs: Vec<&SampleRow> = rows.iter().collect();
        series_on(metric, &refs, WALL, 15 * S, 3, INTERVAL, WALL + 45 * S).points
    };
    let values = |points: &[infr_server::rates::Point]| points.iter().map(|p| p.value).collect::<Vec<_>>();
    assert_eq!(values(&on_grid("memory_working_set_bytes", &gauge(&[0, 15, 30, 45]))), vec![Some(0.0), Some(15.0), Some(37.5)]);
    // One read only at the end, as a service first read by the newest tick is.
    assert_eq!(values(&on_grid("memory_working_set_bytes", &gauge(&[45]))), vec![None, None, Some(45.0)]);
    // A limit that changed at the end is its new value there, marked as changed.
    let limit: Vec<SampleRow> = [(30, 2.0), (45, 1.0)].iter().map(|(t, v)| SampleRow { metric: "cpu_limit_cores".into(), ..at("b", *t, *v, 0) }).collect();
    let last = on_grid("cpu_limit_cores", &limit)[2].clone();
    assert_eq!((last.value, last.changed), (Some(1.0), true), "{last:?}");
    // Past the end, nothing: a gauge read after the window ends is no reading in it.
    assert_eq!(on_grid("memory_working_set_bytes", &gauge(&[30, 46]))[2].value, Some(30.0));
}
