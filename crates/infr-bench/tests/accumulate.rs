//! The accumulator answers from a stream of batches without keeping them. The reference answers
//! from every row held in memory. On a data set small enough for both, they have to agree exactly.

use infr_bench::accumulate::Accumulator;
use infr_bench::query::Truth;
use infr_sim::{Fleet, Generator, Profile, RowStore};

const T0: i64 = 1_800_000_000_000_000_000;
const S: i64 = 1_000_000_000;

fn both(profile: Profile, tick_s: i64) -> (Truth, Truth, usize, u64) {
    let mut generator = Generator::new(Fleet::generate(&profile, 42, T0), profile.clone(), 42, T0);
    let end = T0 + profile.backfill_s as i64 * S;
    let mut accumulator = Accumulator::new("bench", &generator, T0, end);
    let mut rows = RowStore::default();
    let mut batches = generator.catalogue();
    let mut at = T0;
    while at < end {
        let next = (at + tick_s * S).min(end);
        batches.extend(generator.tick(at, next));
        at = next;
    }
    for batch in &batches {
        rows.push(batch);
        accumulator.push(batch);
    }
    let total = rows.counts().values().sum::<u64>();
    let kept = accumulator.rows_kept();
    (accumulator.finish(), Truth::from_rows("bench", &generator, &rows, T0, end), kept, total)
}

#[test]
fn streamed_answers_equal_the_brute_force_reference() {
    let (streamed, reference, kept, total) = both(Profile::tiny(), 300);
    for (class, cases) in &reference.cases {
        assert_eq!(streamed.cases.get(class), Some(cases), "{class:?}");
    }
    assert_eq!(streamed, reference);
    // The point of streaming: it holds part of what went past. On this one-hour fixture the
    // windows it has to keep cover most of the hour. On a day of data they are the same size.
    assert!((kept as u64) < total / 3, "kept {kept} of {total} rows");
}

#[test]
fn the_answers_do_not_depend_on_how_the_stream_is_cut_into_ticks() {
    let (by_minute, _, _, _) = both(Profile::tiny(), 60);
    let (by_seven_minutes, _, _, _) = both(Profile::tiny(), 420);
    assert_eq!(by_minute, by_seven_minutes);
}

#[test]
fn replaced_instances_do_not_break_the_streamed_histogram() {
    // With heavy churn, series appear and end all the time, also inside the probe windows.
    let (streamed, reference, _, _) = both(Profile { churn_per_hour: 3.0, ..Profile::tiny() }, 300);
    assert_eq!(streamed, reference);
}
