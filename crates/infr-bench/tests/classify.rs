//! How a ClickHouse client error decides what the sink does next.

use clickhouse::error::Error;
use infr_bench::sink::InsertError;
use infr_bench::sink::clickhouse::classify;

fn server(text: &str) -> Error {
    Error::BadResponse(text.to_string())
}

#[test]
fn too_many_parts_is_a_rejection_that_stored_nothing() {
    assert!(matches!(classify(server("Code: 252. DB::Exception: Too many parts (300) in all partitions. (TOO_MANY_PARTS)")), InsertError::Rejected(_)));
    assert!(matches!(classify(server("Code: 202. DB::Exception: Too many simultaneous queries. (TOO_MANY_SIMULTANEOUS_QUERIES)")), InsertError::Rejected(_)));
}

#[test]
fn an_insert_whose_outcome_is_unknown_is_a_timeout() {
    assert_eq!(classify(Error::TimedOut), InsertError::Timeout);
    assert_eq!(classify(Error::Network("connection reset by peer".into())), InsertError::Timeout);
    // The server gave up part of the way through. Some blocks may already be stored.
    assert_eq!(classify(server("Code: 241. DB::Exception: Memory limit (total) exceeded. (MEMORY_LIMIT_EXCEEDED)")), InsertError::Timeout);
    assert_eq!(classify(server("Code: 159. DB::Exception: Timeout exceeded. (TIMEOUT_EXCEEDED)")), InsertError::Timeout);
}

#[test]
fn an_error_that_a_retry_cannot_fix_is_fatal() {
    assert!(matches!(classify(server("Code: 60. DB::Exception: Table infr.nope does not exist. (UNKNOWN_TABLE)")), InsertError::Fatal(_)));
    assert!(matches!(classify(server("Code: 516. DB::Exception: default: Authentication failed. (AUTHENTICATION_FAILED)")), InsertError::Fatal(_)));
    assert!(matches!(classify(server("no code at all")), InsertError::Fatal(_)));
}

mod data_directory {
    use infr_bench::engine::{adopt_data_dir, wipe_data_dir};

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("infr-bench-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_directory_that_already_holds_files_is_not_adopted() {
        let dir = temp("adopt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("thesis.tex"), "years of work").unwrap();
        assert!(adopt_data_dir(&dir).is_err());
        // Refused means refused: no marker appears, so a later wipe has nothing to go on.
        assert!(wipe_data_dir(&dir).is_err());
        assert!(dir.join("thesis.tex").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_or_empty_directory_is_adopted_and_can_then_be_wiped() {
        let dir = temp("fresh");
        adopt_data_dir(&dir).unwrap();
        adopt_data_dir(&dir).unwrap(); // starting again on our own directory is fine
        std::fs::write(dir.join("data").join("part"), "x").unwrap();
        wipe_data_dir(&dir).unwrap();
        assert!(!dir.exists());
        wipe_data_dir(&dir).unwrap(); // nothing left is not an error
    }
}

#[test]
fn a_refusal_from_a_rollup_may_follow_a_stored_table_so_it_is_still_counted_by_the_sink() {
    // Classification stays "rejected", for the back-pressure count. Whether a retry is safe is the
    // sink's call, and it treats every retry as ambiguous until deduplication has been shown to work.
    assert!(matches!(classify(server("Code: 252. DB::Exception: Too many parts")), InsertError::Rejected(_)));
}
