//! The burst runner against fake engines, with the clock under the test's control.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use infr_bench::burst::{BurstPlan, QueryRunner, cohort_timetable, run_burst, timetable};
use infr_bench::check::ideal_rows;
use infr_bench::query::{Case, Expected, QueryCall, QueryClass, QueryOutcome, Truth};

/// One simple case per class. The fakes answer from the expectation, so no generator is needed.
fn truth() -> Truth {
    let expect = |class: QueryClass| match class {
        QueryClass::Q1Changes => Expected::Changes { deploy_entities: vec![7, 9], rows: 3 },
        QueryClass::Q2PatternDiff => Expected::NewTemplate { template: 201, count: 40 },
        QueryClass::Q3AttrLift => Expected::Lift { top: vec![("region".into(), "eu".into()), ("version".into(), "2".into())], never: "tier".into() },
        QueryClass::Q4aTrace | QueryClass::Q4bRequestId => Expected::One { value: "abc".into(), as_word: false },
        QueryClass::Q4cToken => Expected::One { value: "needle-1".into(), as_word: true },
        QueryClass::Q5Neighbours => Expected::Neighbours { one_hop: vec![2], two_hop: vec![3] },
        QueryClass::Q6Correlated => Expected::Correlated { top: vec![11, 12, 13], anomaly: 10, above: 0.9 },
        QueryClass::Q8mHistogram | QueryClass::Q8sSpans | QueryClass::Q9TopK => Expected::TopK { rows: vec![("/a".into(), 3)] },
    };
    let cases: BTreeMap<QueryClass, Vec<Case>> =
        QueryClass::ALL.iter().map(|c| (*c, vec![Case { variant: 0, label: "test".into(), params: vec![], expect: expect(*c) }])).collect();
    Truth { tenant: "bench".into(), cases }
}

fn right_answer(call: &QueryCall) -> QueryOutcome {
    QueryOutcome { class: call.class, rows: ideal_rows(&call.expect), read_rows: 1, read_bytes: 1, memory_bytes: 1 }
}

/// Answers correctly after a fixed time.
struct Slow(Duration);
impl QueryRunner for Slow {
    async fn run(&self, call: &QueryCall) -> Result<QueryOutcome> {
        tokio::time::sleep(self.0).await;
        Ok(right_answer(call))
    }
}

/// Answers at once with no rows.
struct AlwaysEmpty;
impl QueryRunner for AlwaysEmpty {
    async fn run(&self, call: &QueryCall) -> Result<QueryOutcome> {
        Ok(QueryOutcome { class: call.class, rows: vec![], read_rows: 0, read_bytes: 0, memory_bytes: 0 })
    }
}

/// Fails every query.
struct Broken;
impl QueryRunner for Broken {
    async fn run(&self, _: &QueryCall) -> Result<QueryOutcome> {
        anyhow::bail!("connection refused")
    }
}

/// Records how many queries ran at once and which classes it saw.
#[derive(Default)]
struct Probe {
    running: AtomicUsize,
    most: AtomicUsize,
    seen: Mutex<Vec<QueryClass>>,
}
impl QueryRunner for Probe {
    async fn run(&self, call: &QueryCall) -> Result<QueryOutcome> {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        self.seen.lock().unwrap().push(call.class);
        tokio::time::sleep(Duration::from_millis(900)).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(right_answer(call))
    }
}

fn serial_plan_of_three() -> BurstPlan {
    BurstPlan { mix: vec![(QueryClass::Q1Changes, 3)], in_flight: 1, window: Duration::from_secs(3), period: Duration::from_secs(20), deadline: Duration::from_secs(30) }
}

#[tokio::test(start_paused = true)]
async fn latency_counts_queueing_from_the_scheduled_time() {
    // Three queries scheduled at 0, 1 and 2 seconds, one at a time, each taking 2 seconds.
    let r = run_burst(&serial_plan_of_three(), &Slow(Duration::from_secs(2)), &truth(), 1).await;
    let latency: Vec<u64> = r.timings.iter().map(|t| (t.done.unwrap() - t.scheduled).as_secs()).collect();
    assert_eq!(latency, vec![2, 3, 4]);
    let waited: Vec<u64> = r.timings.iter().map(|t| (t.sent.unwrap() - t.scheduled).as_secs()).collect();
    assert_eq!(waited, vec![0, 1, 2], "the time spent waiting for a slot is part of the latency");
    assert_eq!(r.makespan.unwrap().as_secs(), 6);
}

#[tokio::test(start_paused = true)]
async fn standard_plan_has_sixty_queries_and_caps_in_flight_at_eight() {
    let probe = Probe::default();
    let r = run_burst(&BurstPlan::standard(), &probe, &truth(), 1).await;
    assert_eq!(r.timings.len(), 60);
    assert!(r.timings.iter().all(|t| t.correct && t.error.is_none()));
    let most = probe.most.load(Ordering::SeqCst);
    assert!(most <= 8 && most >= 6, "{most} in flight at most");
    // Every class of the mix was asked as often as the mix says.
    let mut counts: BTreeMap<QueryClass, u32> = BTreeMap::new();
    for class in probe.seen.lock().unwrap().iter() {
        *counts.entry(*class).or_default() += 1;
    }
    assert_eq!(counts, BurstPlan::standard().mix.into_iter().collect());
}

#[test]
fn timetable_is_the_same_whatever_the_engine_does() {
    let t = timetable(&BurstPlan::standard(), 16, Duration::from_secs(600));
    assert_eq!(t.len(), 16 * 30);
    let third: Vec<u128> = t.iter().filter(|(i, _)| *i == 3).map(|(_, s)| s.as_millis()).take(2).collect();
    assert_eq!(third, vec![3750, 23750]);
    assert!(t.windows(2).all(|w| w[0].1 <= w[1].1), "in time order");
}

#[test]
fn cohort_timetable_starts_every_investigation_at_the_same_moment() {
    // The steady timetable spreads 16 investigations over the period, which keeps about four
    // bursts running together. The cohort form is the promised concurrency: all at once.
    let t = cohort_timetable(&BurstPlan::standard(), 16, Duration::from_secs(120));
    assert_eq!(t.len(), 16 * 6);
    for cohort in t.chunks(16) {
        assert!(cohort.iter().all(|(_, start)| *start == cohort[0].1));
        let mut who: Vec<u32> = cohort.iter().map(|(i, _)| *i).collect();
        who.sort_unstable();
        assert_eq!(who, (0..16).collect::<Vec<_>>());
    }
    assert_eq!(t[16].1, Duration::from_secs(20));
}

#[tokio::test(start_paused = true)]
async fn query_not_done_by_its_deadline_is_abandoned_and_marked() {
    let plan = BurstPlan { mix: vec![(QueryClass::Q1Changes, 2)], in_flight: 1, window: Duration::from_secs(2), period: Duration::from_secs(20), deadline: Duration::from_secs(30) };
    let r = run_burst(&plan, &Slow(Duration::from_secs(40)), &truth(), 1).await;
    // The first is cut off while running, 30 seconds after it was due. That frees its slot, the
    // second takes it, and is cut off in turn a second later. Neither counts as answered.
    assert!(r.timings.iter().all(|t| t.past_deadline && t.done.is_none() && !t.correct));
    assert_eq!(r.timings[0].sent, Some(Duration::ZERO));
    assert_eq!(r.timings[1].sent, Some(Duration::from_secs(30)));
    assert_eq!(r.makespan, None, "a burst with an abandoned query has no makespan");
}

#[tokio::test(start_paused = true)]
async fn wrong_answer_is_recorded_as_incorrect_and_an_error_as_an_error() {
    let empty = run_burst(&BurstPlan::standard(), &AlwaysEmpty, &truth(), 1).await;
    assert!(empty.timings.iter().all(|t| !t.correct && t.error.is_none() && t.done.is_some()));
    let broken = run_burst(&BurstPlan::standard(), &Broken, &truth(), 1).await;
    assert!(broken.timings.iter().all(|t| !t.correct && t.error.as_deref() == Some("connection refused")));
}

#[tokio::test(start_paused = true)]
async fn same_seed_gives_the_same_query_sequence_and_another_seed_a_different_one() {
    let classes = |seed: u64| async move {
        let r = run_burst(&BurstPlan::standard(), &Slow(Duration::ZERO), &truth(), seed).await;
        r.timings.iter().map(|t| t.class).collect::<Vec<_>>()
    };
    assert_eq!(classes(7).await, classes(7).await);
    assert_ne!(classes(7).await, classes(8).await);
}

mod levels {
    use super::*;
    use infr_bench::burst::{BurstResult, QueryTiming};
    use infr_bench::level::{BurstRecord, IngestStats, LevelResult, level_from, level_invalid_reasons, run_bursts};
    use infr_bench::preflight::{Host, preflight};

    async fn run_level<R: QueryRunner>(runner: &R, concurrency: u32, seconds: u64) -> LevelResult {
        let plan = BurstPlan::standard();
        let table = timetable(&plan, concurrency, Duration::from_secs(seconds));
        level_from(concurrency, false, &plan, &run_bursts(&plan, runner, &truth(), &table, 42).await)
    }

    fn total(counts: &BTreeMap<QueryClass, u32>) -> u32 {
        counts.values().sum()
    }

    #[tokio::test(start_paused = true)]
    async fn slow_and_fast_runners_are_offered_the_same_number_of_queries() {
        let slow = run_level(&Slow(Duration::from_secs(3)), 4, 120).await;
        let fast = run_level(&Slow(Duration::ZERO), 4, 120).await;
        assert_eq!(slow.queries_attempted, fast.queries_attempted);
        assert_eq!((slow.bursts_attempted, total(&slow.queries_attempted)), (24, 24 * 60));
        assert!(total(&slow.queries_completed) <= total(&fast.queries_completed));
        assert_eq!(total(&fast.queries_completed), 24 * 60);
    }

    #[tokio::test(start_paused = true)]
    async fn query_past_its_deadline_is_counted_and_makes_the_level_invalid() {
        let r = run_level(&Slow(Duration::from_secs(40)), 1, 60).await;
        assert!(r.past_deadline > 0);
        assert!(level_invalid_reasons(&r).iter().any(|s| s.contains("deadline")), "{:?}", level_invalid_reasons(&r));
    }

    #[tokio::test(start_paused = true)]
    async fn wrong_answers_and_errors_each_make_the_level_invalid() {
        let wrong = run_level(&AlwaysEmpty, 1, 20).await;
        assert_eq!(wrong.incorrect, 60);
        assert!(level_invalid_reasons(&wrong).iter().any(|s| s.contains("incorrect")));
        let broken = run_level(&Broken, 1, 20).await;
        assert_eq!(broken.errors, 60);
        assert!(level_invalid_reasons(&broken).iter().any(|s| s.contains("error")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_good_level_is_valid_and_reports_latency_from_the_scheduled_time() {
        let r = run_level(&Slow(Duration::from_millis(100)), 4, 120).await;
        assert!(level_invalid_reasons(&r).is_empty(), "{:?}", level_invalid_reasons(&r));
        // 24 bursts of 8 Q2 queries is 192 samples, each answered 100 ms after it was due.
        assert!((r.p95_ms[&QueryClass::Q2PatternDiff] - 100.0).abs() < 1.0, "{:?}", r.p95_ms);
        assert!(r.makespan_p95_s.unwrap() > 4.9 && r.makespan_p95_s.unwrap() < 5.2);
    }

    #[tokio::test(start_paused = true)]
    async fn cohorts_really_overlap_and_the_steady_timetable_overlaps_much_less() {
        let plan = BurstPlan::standard();
        let runner = Slow(Duration::from_millis(100));
        let steady = timetable(&plan, 16, Duration::from_secs(60));
        let cohort = cohort_timetable(&plan, 16, Duration::from_secs(60));
        let steady = level_from(16, false, &plan, &run_bursts(&plan, &runner, &truth(), &steady, 42).await);
        let cohort = level_from(16, true, &plan, &run_bursts(&plan, &runner, &truth(), &cohort, 42).await);
        assert_eq!(cohort.max_overlap, 16);
        assert!(steady.max_overlap <= 6, "{} bursts overlap on the steady timetable", steady.max_overlap);
        assert_eq!(steady.queries_attempted, cohort.queries_attempted, "the same work, arranged differently");
    }

    #[tokio::test(start_paused = true)]
    async fn rounds_start_when_the_one_before_has_finished_however_slow_the_engine() {
        // Four investigations start together, and the next four only once all of those are done.
        // An engine that takes five seconds per burst is never asked for more than four at a time.
        let plan = BurstPlan::standard();
        let slow = Slow(Duration::from_millis(600));
        let records = infr_bench::level::run_rounds(&plan, &slow, &truth(), 4, 3, 42).await;
        let level = level_from(4, true, &plan, &records);
        assert_eq!((level.bursts_attempted, level.max_overlap), (12, 4));
        assert_eq!(total(&level.queries_completed), 12 * 60);
        // Each round begins no earlier than the end of the one before.
        let mut starts: Vec<Duration> = records.iter().map(|r| r.start).collect();
        starts.dedup();
        assert_eq!(starts.len(), 3);
        let first_round_end = records[..4].iter().map(|r| r.start + r.result.makespan.unwrap()).max().unwrap();
        assert!(starts[1] >= first_round_end, "{:?} {first_round_end:?}", starts[1]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_level_keeps_a_few_of_the_errors_it_saw_so_they_can_be_told_apart() {
        let r = run_level(&Broken, 1, 20).await;
        assert_eq!(r.error_samples, vec!["connection refused".to_string()], "one line per distinct error, not one per query");
    }

    fn timing(class: QueryClass, done_ms: u64) -> QueryTiming {
        QueryTiming { class, scheduled: Duration::ZERO, sent: Some(Duration::ZERO), done: Some(Duration::from_millis(done_ms)), correct: true, error: None, past_deadline: false, read_rows: 1, memory_bytes: 1 }
    }

    fn level_of(class: QueryClass, samples: u64) -> LevelResult {
        let timings: Vec<QueryTiming> = (1..=samples).map(|i| timing(class, i)).collect();
        let record = BurstRecord { investigation: 0, start: Duration::ZERO, result: BurstResult { makespan: Some(Duration::from_millis(samples)), timings } };
        level_from(1, false, &BurstPlan::standard(), &[record])
    }

    #[test]
    fn class_with_too_few_samples_reports_no_percentile() {
        assert!(!level_of(QueryClass::Q4cToken, 49).p95_ms.contains_key(&QueryClass::Q4cToken));
        let enough = level_of(QueryClass::Q4cToken, 100);
        assert_eq!((enough.p50_ms[&QueryClass::Q4cToken], enough.p95_ms[&QueryClass::Q4cToken], enough.p99_ms[&QueryClass::Q4cToken]), (50.0, 95.0, 99.0));
    }

    fn valid_level() -> LevelResult {
        level_of(QueryClass::Q1Changes, 100)
    }

    #[test]
    fn ingest_below_ninety_nine_percent_makes_the_level_invalid() {
        let with_ingest = |acked: u64, visible: u64| {
            let mut r = valid_level();
            r.ingest.insert("metrics_samples".into(), IngestStats { planned_rows: 1_000_000, sent_rows: 1_000_000, acked_rows: acked, visible_rows: visible });
            level_invalid_reasons(&r)
        };
        assert!(with_ingest(985_000, 985_000).iter().any(|s| s.contains("metrics_samples")));
        assert!(with_ingest(990_000, 990_000).is_empty());
        // Acknowledged and then not there to be queried is the worse case, and has its own line.
        assert!(with_ingest(1_000_000, 900_000).iter().any(|s| s.contains("visible")));
        // More rows visible than were acknowledged means something was stored twice.
        assert!(with_ingest(1_000_000, 1_000_500).iter().any(|s| s.contains("more")));
        // One acknowledged row that no query can see is one lost row. There is no allowance for it.
        assert!(with_ingest(1_000_000, 999_999).iter().any(|s| s.contains("visible")));
    }

    #[test]
    fn a_level_that_did_no_work_is_not_valid() {
        let mut idle = valid_level();
        idle.bursts_attempted = 0;
        assert!(level_invalid_reasons(&idle).iter().any(|s| s.contains("no investigation")));
        // A level too short to send a second of live data says nothing about queries under ingest.
        let mut dry = valid_level();
        dry.ingest.insert("logs".into(), IngestStats { planned_rows: 0, sent_rows: 0, acked_rows: 0, visible_rows: 0 });
        assert!(level_invalid_reasons(&dry).iter().any(|s| s.contains("logs") && s.contains("no live")));
    }

    #[test]
    fn stale_ingest_and_a_saturated_driver_each_make_the_level_invalid() {
        let mut stale = valid_level();
        stale.freshness_p99_ms = 61_000.0;
        assert!(level_invalid_reasons(&stale).iter().any(|s| s.contains("freshness")));
        let mut busy = valid_level();
        busy.driver_cpu_pct = 81.0;
        assert!(level_invalid_reasons(&busy).iter().any(|s| s.contains("driver")));
        assert!(level_invalid_reasons(&valid_level()).is_empty());
    }

    #[test]
    fn ingest_that_fell_behind_lost_a_marker_or_stopped_makes_the_level_invalid() {
        let mut behind = valid_level();
        behind.ingest_behind_s = 6.0;
        assert!(level_invalid_reasons(&behind).iter().any(|s| s.contains("behind")));
        let mut unseen = valid_level();
        unseen.markers_unseen = 1;
        assert!(level_invalid_reasons(&unseen).iter().any(|s| s.contains("marker")));
        let mut stopped = valid_level();
        stopped.ingest_error = Some("table is gone".into());
        assert!(level_invalid_reasons(&stopped).iter().any(|s| s.contains("table is gone")));
        let mut fine = valid_level();
        fine.ingest_behind_s = 1.2;
        assert!(level_invalid_reasons(&fine).is_empty());
    }

    struct FakeHost {
        free_gb: u64,
        mem_gb: u64,
        vms: u32,
    }
    impl Host for FakeHost {
        fn free_bytes(&self) -> u64 {
            self.free_gb << 30
        }
        fn mem_available_bytes(&self) -> u64 {
            self.mem_gb << 30
        }
        fn lab_vms_running(&self) -> u32 {
            self.vms
        }
    }

    #[test]
    fn preflight_refuses_on_low_memory_running_vms_or_a_projection_that_does_not_fit() {
        let host = |free_gb, mem_gb, vms| FakeHost { free_gb, mem_gb, vms };
        let projected = 40u64 << 30;
        assert!(preflight(&host(198, 15, 0), projected).unwrap_err().contains("memory"));
        assert!(preflight(&host(198, 18, 2), projected).unwrap_err().contains("VM"));
        assert!(preflight(&host(80, 18, 0), projected).unwrap_err().contains("free"), "40 GB would be left");
        assert!(preflight(&host(198, 18, 0), projected).is_ok());
    }
}

mod loading {
    use super::*;
    use infr_bench::accumulate::Accumulator;
    use infr_bench::load::backfill;
    use infr_bench::measure::{parse_anon_bytes, parse_cpu_usec};
    use infr_bench::preflight::Host;
    use infr_bench::sink::{Backend, BatchingSink, InsertError, Ledger, SinkConfig};
    use infr_sim::{Batch, Fleet, Generator, Profile};
    use std::sync::atomic::AtomicU64;

    const T0: i64 = 1_800_000_000_000_000_000;
    const S: i64 = 1_000_000_000;

    /// Accepts everything and counts the rows.
    #[derive(Default)]
    struct Counting(AtomicU64);
    impl Backend for &Counting {
        async fn insert(&self, _: &str, batch: &Batch) -> Result<(), InsertError> {
            self.0.fetch_add(infr_bench::sink::batch_len(batch), Ordering::SeqCst);
            Ok(())
        }
    }

    /// A disk that has room for the first few checks and then does not.
    struct Filling {
        checks: AtomicU64,
        full_after: u64,
    }
    impl Host for Filling {
        fn free_bytes(&self) -> u64 {
            if self.checks.fetch_add(1, Ordering::SeqCst) >= self.full_after { 49 << 30 } else { 200 << 30 }
        }
        fn mem_available_bytes(&self) -> u64 {
            32 << 30
        }
        fn lab_vms_running(&self) -> u32 {
            0
        }
    }

    async fn load_tiny(host: &Filling, seconds: i64) -> (Option<String>, u64, u64, i64) {
        let profile = Profile::tiny();
        let mut generator = Generator::new(Fleet::generate(&profile, 42, T0), profile, 42, T0);
        let mut accumulator = Accumulator::new("bench", &generator, T0, T0 + 3_600 * S);
        let backend = Counting::default();
        let config = SinkConfig { max_rows: 50_000, max_period: Duration::from_secs(1), dedup_verified: true };
        let mut sink = BatchingSink::new(&backend, Ledger::in_memory(), config).unwrap();
        let outcome = backfill(&mut generator, T0, T0 + seconds * S, &mut sink, &mut accumulator, host, Duration::ZERO).await.unwrap();
        (outcome.aborted, backend.0.load(Ordering::SeqCst), sink.stats().rows, outcome.loaded_until_ns)
    }

    #[tokio::test]
    async fn load_stops_cleanly_when_the_disk_runs_low_and_says_so() {
        let (aborted, stored, acknowledged, until) = load_tiny(&Filling { checks: AtomicU64::new(0), full_after: 2 }, 3_600).await;
        let reason = aborted.expect("the load has to stop");
        assert!(reason.contains("free space") && reason.contains("49"), "{reason}");
        assert!(until < T0 + 3_600 * S, "it stopped before the end");
        assert_eq!(stored, acknowledged, "what was generated before the stop was flushed, not dropped");
        assert!(stored > 0);
    }

    #[tokio::test]
    async fn load_with_room_runs_to_the_end_and_sends_every_row() {
        let (aborted, stored, acknowledged, until) = load_tiny(&Filling { checks: AtomicU64::new(0), full_after: u64::MAX }, 600).await;
        assert_eq!(aborted, None);
        assert_eq!(until, T0 + 600 * S);
        assert_eq!(stored, acknowledged);
    }

    #[test]
    fn cgroup_files_are_read_for_the_two_numbers_that_matter() {
        assert_eq!(parse_cpu_usec("usage_usec 123456789\nuser_usec 100\nsystem_usec 23\n"), Some(123_456_789));
        assert_eq!(parse_anon_bytes("anon 4096000\nfile 8192\nkernel 1\n"), Some(4_096_000));
        assert_eq!(parse_cpu_usec("nothing here"), None);
    }
}
