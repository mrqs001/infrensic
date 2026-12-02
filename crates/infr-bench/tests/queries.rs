//! The checks behind every query class. A check that passes on a wrong result is worse than no
//! check, so each class is tried with an empty result, with a plausible wrong one, and with the
//! right one.

use std::sync::OnceLock;

use infr_bench::check::{check, ideal_rows};
use infr_bench::query::{Case, Expected, QueryCall, QueryClass, QueryOutcome, Truth, build};
use infr_sim::rng::Rng;
use infr_sim::{Fleet, Generator, Profile, RowStore};

const T0: i64 = 1_800_000_000_000_000_000;
const S: i64 = 1_000_000_000;

/// The tiny profile's backfill and the answers the reference gives for it. Built once.
fn truth() -> &'static Truth {
    static TRUTH: OnceLock<Truth> = OnceLock::new();
    TRUTH.get_or_init(|| {
        let profile = Profile::tiny();
        let mut generator = Generator::new(Fleet::generate(&profile, 42, T0), profile.clone(), 42, T0);
        let mut rows = RowStore::default();
        for batch in generator.catalogue() {
            rows.push(&batch);
        }
        let end = T0 + profile.backfill_s as i64 * S;
        let mut at = T0;
        while at < end {
            let next = (at + 300 * S).min(end);
            for batch in generator.tick(at, next) {
                rows.push(&batch);
            }
            at = next;
        }
        Truth::from_rows("bench", &generator, &rows, T0, end)
    })
}

fn rng() -> Rng {
    Rng::new(7)
}

fn outcome(call: &QueryCall, rows: Vec<Vec<String>>) -> QueryOutcome {
    QueryOutcome { class: call.class, rows, read_rows: 0, read_bytes: 0, memory_bytes: 0 }
}

fn right(call: &QueryCall) -> QueryOutcome {
    outcome(call, ideal_rows(&call.expect))
}

/// Every case of every class, so no variant of a query goes untested.
fn all_calls() -> Vec<QueryCall> {
    QueryClass::ALL.iter().flat_map(|class| truth().cases[class].iter().map(|case| QueryCall::of(*class, truth(), case))).collect()
}

/// The right number of rows and columns, with one value changed in a way that should matter.
fn plausible_but_wrong(call: &QueryCall) -> QueryOutcome {
    let mut rows = ideal_rows(&call.expect);
    match &call.expect {
        // a deploy on an entity that had none
        Expected::Changes { .. } => rows[0][0] = "1".into(),
        Expected::NewTemplate { .. } => rows[0][1] = (rows[0][1].parse::<u64>().unwrap() + 1).to_string(),
        Expected::Lift { .. } => rows.swap(0, 1),
        Expected::One { .. } => rows[0][0].push('x'),
        Expected::Neighbours { .. } => {
            let last = rows.len() - 1;
            rows[last][1] = "1".into();
        }
        Expected::Correlated { .. } => rows[0][1] = "0.5".into(),
        Expected::Quantiles { .. } => rows[0][2] = (rows[0][2].parse::<f64>().unwrap() * 1.5 + 1.0).to_string(),
        Expected::TopK { .. } => rows[0][1] = (rows[0][1].parse::<u64>().unwrap() + 1).to_string(),
    }
    outcome(call, rows)
}

#[test]
fn every_class_has_cases_and_the_fixture_is_not_degenerate() {
    for class in QueryClass::ALL {
        assert!(!truth().cases[&class].is_empty(), "{class:?}");
    }
    for call in all_calls() {
        assert!(!ideal_rows(&call.expect).is_empty(), "{:?} expects no rows at all", call.class);
    }
}

#[test]
fn empty_result_fails_every_class() {
    for call in all_calls() {
        assert!(check(&call, &outcome(&call, vec![])).is_err(), "{:?}", call.class);
    }
}

#[test]
fn right_shape_wrong_content_fails_every_class() {
    for call in all_calls() {
        assert!(check(&call, &plausible_but_wrong(&call)).is_err(), "{:?}", call.class);
    }
}

#[test]
fn exact_expected_result_passes_every_class() {
    for call in all_calls() {
        check(&call, &right(&call)).unwrap_or_else(|f| panic!("{:?}: {f:?}", call.class));
    }
}

#[test]
fn build_draws_among_the_cases_of_a_class_and_always_one_of_them() {
    let mut r = rng();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..200 {
        let call = build(QueryClass::Q5Neighbours, truth(), &mut r);
        assert!(truth().cases[&QueryClass::Q5Neighbours].iter().any(|c| c.params == call.params[1..] && c.expect == call.expect));
        seen.insert(format!("{:?} {}", call.params, call.sql.len()));
    }
    assert_eq!(seen.len(), truth().cases[&QueryClass::Q5Neighbours].len(), "every case is reachable");
}

#[test]
fn q1_extra_entity_fails_as_well_as_a_missing_one() {
    let call = build(QueryClass::Q1Changes, truth(), &mut rng());
    let ideal = ideal_rows(&call.expect);
    let mut extra = ideal.clone();
    extra.push(vec!["4242".into(), "deploy".into(), "1".into()]);
    assert!(check(&call, &outcome(&call, extra)).is_err());
    let first_deploy = ideal.iter().position(|r| r[1] == "deploy").unwrap();
    let mut missing = ideal.clone();
    missing.remove(first_deploy);
    assert!(check(&call, &outcome(&call, missing)).is_err());
    // A change that is not a deploy belongs in the result and does not make an entity "planted".
    let Expected::Changes { deploy_entities, rows } = &call.expect else { panic!() };
    assert!(*rows as usize >= deploy_entities.len());
}

#[test]
fn q3_wrong_order_and_decoy_in_top_two_both_fail() {
    let call = build(QueryClass::Q3AttrLift, truth(), &mut rng());
    let Expected::Lift { top, never } = &call.expect else { panic!() };
    assert_eq!(top.len(), 2);
    assert_eq!(never, "tier");
    let row = |k: &str, v: &str| vec![k.to_string(), v.to_string(), "3.0".to_string(), "100".to_string(), "200".to_string()];
    let decoy = vec![row("tier", "gold"), row(&top[0].0, &top[0].1)];
    assert!(check(&call, &outcome(&call, decoy)).is_err());
    let reversed = vec![row(&top[1].0, &top[1].1), row(&top[0].0, &top[0].1)];
    assert!(check(&call, &outcome(&call, reversed)).is_err());
}

fn q5(variant: u8, about_late_edge: bool) -> QueryCall {
    let cases: Vec<&Case> = truth().cases[&QueryClass::Q5Neighbours].iter().filter(|c| c.variant == variant && (c.label == "late") == about_late_edge).collect();
    QueryCall::of(QueryClass::Q5Neighbours, truth(), cases[0])
}

#[test]
fn q5_valid_at_and_known_at_expect_different_sets_before_the_late_edge_was_recorded() {
    let (valid, known) = (q5(0, true), q5(1, true));
    assert_eq!(valid.params, known.params, "the same entity at the same moment");
    assert_ne!(valid.expect, known.expect);
    assert!(check(&valid, &outcome(&valid, ideal_rows(&known.expect))).is_err());
    assert!(check(&known, &outcome(&known, ideal_rows(&valid.expect))).is_err());
}

#[test]
fn q5_two_hop_set_is_checked() {
    let call = truth().cases[&QueryClass::Q5Neighbours]
        .iter()
        .map(|c| QueryCall::of(QueryClass::Q5Neighbours, truth(), c))
        .find(|c| matches!(&c.expect, Expected::Neighbours { two_hop, .. } if !two_hop.is_empty()))
        .expect("a case with two-hop neighbours");
    let mut rows = ideal_rows(&call.expect);
    let hop2 = rows.iter().position(|r| r[0] == "2").unwrap();
    rows.remove(hop2);
    assert!(check(&call, &outcome(&call, rows)).is_err());
}

fn scaled_quantiles(call: &QueryCall, factor: f64) -> QueryOutcome {
    let mut rows = ideal_rows(&call.expect);
    for row in &mut rows {
        for cell in &mut row[2..5] {
            *cell = (cell.parse::<f64>().unwrap() * factor).to_string();
        }
    }
    outcome(call, rows)
}

#[test]
fn q8_quantile_just_inside_tolerance_passes_and_just_outside_fails() {
    let metric = build(QueryClass::Q8mHistogram, truth(), &mut rng());
    assert!(check(&metric, &scaled_quantiles(&metric, 1.019)).is_ok());
    assert!(check(&metric, &scaled_quantiles(&metric, 1.021)).is_err());
    let spans = build(QueryClass::Q8sSpans, truth(), &mut rng());
    assert!(check(&spans, &scaled_quantiles(&spans, 1.049)).is_ok());
    assert!(check(&spans, &scaled_quantiles(&spans, 1.051)).is_err());
}

#[test]
fn q8s_error_rate_has_to_be_equal_not_close() {
    let call = build(QueryClass::Q8sSpans, truth(), &mut rng());
    let mut rows = ideal_rows(&call.expect);
    rows[0][5] = (rows[0][5].parse::<f64>().unwrap() + 0.001).to_string();
    assert!(check(&call, &outcome(&call, rows)).is_err());
}

#[test]
fn q9_expects_as_many_rows_as_there_are_endpoints_when_that_is_under_100() {
    let call = build(QueryClass::Q9TopK, truth(), &mut rng());
    let Expected::TopK { rows } = &call.expect else { panic!() };
    assert!(!rows.is_empty() && rows.len() < 100, "{} endpoints in the tiny fixture", rows.len());
    assert!(check(&call, &right(&call)).is_ok());
    let mut one_short = ideal_rows(&call.expect);
    one_short.pop();
    assert!(check(&call, &outcome(&call, one_short)).is_err());
}

#[test]
fn q9_tie_in_wrong_order_fails() {
    let mut call = build(QueryClass::Q9TopK, truth(), &mut rng());
    call.expect = Expected::TopK { rows: vec![("/a".into(), 10), ("/b".into(), 7), ("/c".into(), 7)] };
    assert!(check(&call, &right(&call)).is_ok());
    let mut swapped = ideal_rows(&call.expect);
    swapped.swap(1, 2);
    assert!(check(&call, &outcome(&call, swapped)).is_err());
}

#[test]
fn truth_survives_a_trip_through_json() {
    let text = serde_json::to_string(truth()).unwrap();
    let back: Truth = serde_json::from_str(&text).unwrap();
    assert_eq!(&back, truth());
}

mod on_the_engine {
    //! Needs Docker. Run on the host:
    //!   INFR_BENCH_DOCKER=1 cargo test -p infr-bench --test queries -- --ignored --test-threads=1
    use super::*;
    use infr_bench::engine::{EngineKind, Limits, bench_root, down, up};
    use infr_bench::query::execute;
    use infr_bench::sink::clickhouse::ClickHouseBackend;
    use infr_bench::sink::{BatchingSink, Ledger, SinkConfig};
    use std::time::Duration;

    async fn every_case_is_correct(text_index: bool) {
        assert_eq!(std::env::var("INFR_BENCH_DOCKER").as_deref(), Ok("1"), "set INFR_BENCH_DOCKER=1 to run the Docker tests");
        let dir = bench_root().unwrap().join("data/test-clickhouse");
        down(EngineKind::ClickHouse, Some(&dir)).await.unwrap();
        let engine = up(EngineKind::ClickHouse, &dir, &Limits::standard(), text_index).await.unwrap();
        let profile = Profile::tiny();
        let mut generator = Generator::new(Fleet::generate(&profile, 42, T0), profile.clone(), 42, T0);
        let config = SinkConfig { max_rows: 200_000, max_period: Duration::from_secs(1), dedup_verified: true };
        let mut sink = BatchingSink::new(ClickHouseBackend::new(engine.client(), "bench"), Ledger::in_memory(), config).unwrap();
        let mut batches = generator.catalogue();
        let end = T0 + profile.backfill_s as i64 * S;
        let mut at = T0;
        while at < end {
            let next = (at + 300 * S).min(end);
            batches.extend(generator.tick(at, next));
            at = next;
        }
        for batch in batches {
            sink.write(batch).await.unwrap();
        }
        sink.flush().await.unwrap();

        let mut failures = Vec::new();
        for call in all_calls() {
            match execute(&engine, &call).await {
                Ok(outcome) => {
                    if let Err(f) = check(&call, &outcome) {
                        failures.push(format!("{:?} {:?}: {f:?}\n  first rows: {:?}", call.class, call.params, &outcome.rows[..outcome.rows.len().min(3)]));
                    } else if outcome.read_rows == 0 {
                        failures.push(format!("{:?}: the engine reported no rows read, so the summary is not being captured", call.class));
                    }
                }
                Err(e) => failures.push(format!("{:?} {:?}: {e:#}", call.class, call.params)),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn every_class_is_correct_on_tiny() {
        every_case_is_correct(false).await;
    }

    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn every_class_is_correct_on_tiny_with_the_text_index() {
        every_case_is_correct(true).await;
    }
}

#[test]
fn quantiles_out_of_order_fail_even_when_each_is_within_tolerance() {
    // A median above the 95th percentile is not a set of quantiles, however close each number is.
    let mut call = build(QueryClass::Q8sSpans, truth(), &mut rng());
    let flat = infr_bench::query::QuantileAnswer { service: "front".into(), minute_s: 60, p50: 100.0, p95: 100.0, p99: 100.0, error_rate: 0.0 };
    call.expect = infr_bench::query::Expected::Quantiles { rows: vec![flat], tolerance: 0.05, with_error_rate: true };
    let row = |p50: &str, p95: &str, p99: &str| vec!["front".to_string(), "60".to_string(), p50.to_string(), p95.to_string(), p99.to_string(), "0".to_string()];
    assert!(check(&call, &outcome(&call, vec![row("100", "100", "100")])).is_ok());
    assert!(check(&call, &outcome(&call, vec![row("104", "96", "100")])).is_err());
}

#[test]
fn a_correlation_above_one_is_not_a_correlation() {
    let call = build(QueryClass::Q6Correlated, truth(), &mut rng());
    let mut rows = ideal_rows(&call.expect);
    assert!(check(&call, &outcome(&call, rows.clone())).is_ok());
    rows[0][1] = "1.5".to_string();
    assert!(check(&call, &outcome(&call, rows.clone())).is_err());
    rows[0][1] = "inf".to_string();
    assert!(check(&call, &outcome(&call, rows)).is_err());
}
