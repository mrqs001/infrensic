use std::fs;
use std::path::PathBuf;

use infr_agent::l7::{DecodeError, Decoded, decode, decode_http1, decode_postgres};
use infr_model::{Proto, Role};

/// Every raw event of one traffic class. See tests/fixtures/l7/README.md for how they were captured.
fn fixtures(class: &str) -> Vec<Vec<u8>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/l7").join(class);
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).map(|e| e.unwrap().path()).collect();
    paths.sort();
    assert!(paths.len() >= 10, "{class} has only {} fixtures", paths.len());
    paths.iter().map(|p| fs::read(p).unwrap()).collect()
}

fn roles(decoded: &[Decoded]) -> (usize, usize) {
    (decoded.iter().filter(|d| d.role == Role::Server).count(), decoded.iter().filter(|d| d.role == Role::Client).count())
}

#[test]
fn http_200_fixtures_decode_to_the_request_that_was_sent() {
    let decoded: Vec<Decoded> = fixtures("http-200").iter().map(|raw| decode_http1(raw).unwrap()).collect();
    for d in &decoded {
        assert_eq!((d.method.as_str(), d.target.as_str(), d.status), ("GET", "/call", 200));
        assert!(d.duration_ns > 0 && d.duration_ns < 5_000_000_000, "duration {}", d.duration_ns);
        assert!(d.pid > 1);
    }
    let (servers, clients) = roles(&decoded);
    assert!(servers > 0 && clients > 0, "both roles must be present: {servers} server, {clients} client");
}

#[test]
fn http_500_fixtures_decode_the_failure_status() {
    for raw in fixtures("http-500") {
        let d = decode_http1(&raw).unwrap();
        assert_eq!((d.method.as_str(), d.target.as_str(), d.status), ("GET", "/call", 500));
    }
}

#[test]
fn http_addresses_follow_the_role() {
    // The lab servers listen on 7001 to 7004. A server event's local port is one of them, and a client event's remote port is.
    for raw in fixtures("http-200").iter().chain(fixtures("http-500").iter()) {
        let d = decode_http1(raw).unwrap();
        let (listening, other) = if d.role == Role::Server { (d.local, d.remote) } else { (d.remote, d.local) };
        assert!((7001..=7004).contains(&listening.port), "{:?} {:?}", d.role, listening);
        assert!(other.port > 1024 && !(7001..=7004).contains(&other.port));
        assert_eq!(listening.ip.to_string(), "10.77.0.13");
        assert!(listening.ip.is_ipv4(), "an IPv4-mapped address must come out as IPv4");
    }
}

#[test]
fn postgres_fixtures_decode_verb_and_error_flag() {
    for (class, verb, status) in [("pg-select", "SELECT", 0), ("pg-insert", "INSERT", 0), ("pg-error", "SELECT", 1)] {
        let decoded: Vec<Decoded> = fixtures(class).iter().map(|raw| decode_postgres(raw).unwrap_or_else(|e| panic!("{class}: {e:?}"))).collect();
        for d in &decoded {
            assert_eq!((d.method.as_str(), d.target.as_str(), d.status), (verb, "", status), "{class}");
            let server_side = if d.role == Role::Server { d.local } else { d.remote };
            assert_eq!(server_side.port, 5432, "{class}");
        }
        let (servers, clients) = roles(&decoded);
        assert!(servers > 0 && clients > 0, "{class}: {servers} server, {clients} client");
    }
}

#[test]
fn truncated_event_is_an_error_not_a_panic() {
    assert!(matches!(decode_http1(&[6u8; 3]), Err(DecodeError::TooShort)));
    assert!(matches!(decode_postgres(&[8u8; 3]), Err(DecodeError::TooShort)));
    assert!(matches!(decode_http1(&[]), Err(DecodeError::TooShort)));
}

#[test]
fn every_prefix_of_a_valid_event_decodes_or_errors() {
    for raw in fixtures("http-200").iter().take(2) {
        for n in 0..raw.len() {
            let _ = decode_http1(&raw[..n]);
        }
    }
    for raw in fixtures("pg-error").iter().take(2) {
        for n in 0..raw.len() {
            let _ = decode_postgres(&raw[..n]);
        }
    }
}

#[test]
fn wrong_event_type_is_reported_with_the_type_seen() {
    let http = &fixtures("http-200")[0];
    let pg = &fixtures("pg-select")[0];
    assert!(matches!(decode_postgres(http), Err(DecodeError::UnknownEventType(6))));
    assert!(matches!(decode_http1(pg), Err(DecodeError::UnknownEventType(8))));
}

#[test]
fn garbage_in_the_request_line_is_malformed_not_a_made_up_request() {
    let mut raw = fixtures("http-200")[0].clone();
    let at = raw.windows(4).position(|w| w == b"GET ").unwrap();
    raw[at..at + 4].copy_from_slice(&[0xff, 0x00, 0x01, 0x02]);
    assert!(matches!(decode_http1(&raw), Err(DecodeError::Malformed(_))));
}

#[test]
fn dispatcher_routes_by_event_type_and_skips_tcp_it_does_not_understand() {
    assert!(matches!(decode(&fixtures("http-500")[0]), Ok(Some((Proto::Http1, d))) if d.status == 500));
    assert!(matches!(decode(&fixtures("pg-insert")[0]), Ok(Some((Proto::Postgres, d))) if d.method == "INSERT"));
    // A generic TCP event that is not a PostgreSQL simple query: recognised as an event, and not ours.
    let mut other = fixtures("pg-select")[0].clone();
    let at = other.windows(6).position(|w| w == b"SELECT").unwrap();
    other[at - 5] = b'X'; // the message type byte in front of the length
    assert!(matches!(decode(&other), Ok(None)));
    // An event type this agent has no decoder for.
    let mut unknown = fixtures("http-200")[0].clone();
    unknown[0] = 16;
    assert!(matches!(decode(&unknown), Ok(None)));
}

#[test]
fn encrypted_bytes_that_happen_to_start_with_q_are_not_a_query() {
    // An untagged SSH payload can start with the PostgreSQL query byte 'Q'.
    let mut raw = fixtures("pg-select")[0].clone();
    raw[4] = 0; // protocol_type: unknown
    let at = raw.windows(6).position(|w| w == b"SELECT").unwrap();
    raw[at..at + 6].copy_from_slice(b"F\x01\x9c\xe2\x00\x07");
    assert!(matches!(decode_postgres(&raw), Err(DecodeError::Malformed(_))));
    assert!(matches!(decode(&raw), Ok(None)));
}

#[test]
fn a_tagged_query_with_an_impossible_length_or_no_sql_keyword_is_rejected() {
    let good = &fixtures("pg-select")[0];
    let at = good.windows(6).position(|w| w == b"SELECT").unwrap();
    let mut bad_len = good.clone();
    bad_len[at - 4..at].copy_from_slice(&[0, 0, 0, 2]); // a message cannot be shorter than its own length field
    assert!(matches!(decode_postgres(&bad_len), Err(DecodeError::Malformed(_))));
    let mut not_sql = good.clone();
    not_sql[at..at + 6].copy_from_slice(b"ZZZZZZ");
    assert!(matches!(decode_postgres(&not_sql), Err(DecodeError::Malformed(_))));
}

mod postgres_edge_cases {
    use super::*;
    use infr_bpf::obi::types::tcp_req;

    fn with_sql(sql: &[u8]) -> Vec<u8> {
        let mut raw = fixtures("pg-select")[0].clone();
        let at = raw.windows(6).position(|w| w == b"SELECT").unwrap();
        raw[at..at + sql.len()].copy_from_slice(sql);
        raw
    }

    #[test]
    fn query_that_starts_with_a_comment_is_still_a_query() {
        for sql in [&b"/* app:web */ SELECT 1\0"[..], b"-- trace 7\nSELECT 1\0", b"/* a /* b */ c */\n  select 1\0"] {
            let d = decode_postgres(&with_sql(sql)).unwrap_or_else(|e| panic!("{:?}: {e:?}", String::from_utf8_lossy(sql)));
            assert_eq!(d.method, "SELECT");
        }
    }

    #[test]
    fn comment_with_no_statement_after_it_is_not_a_query() {
        assert!(decode_postgres(&with_sql(b"/* only a comment */\0")).is_err());
        assert!(decode_postgres(&with_sql(b"/* never closed SELECT 1\0")).is_err());
    }

    #[test]
    fn error_after_a_notice_in_the_response_is_an_error() {
        let mut raw = fixtures("pg-select")[0].clone();
        let rbuf = std::mem::offset_of!(tcp_req, rbuf);
        // NoticeResponse with a length of 10 (the length field and six bytes), then ErrorResponse.
        let response = b"N\x00\x00\x00\x0aSWARN\x00E\x00\x00\x00\x08SERR\x00";
        raw[rbuf..rbuf + response.len()].copy_from_slice(response);
        assert_eq!(decode_postgres(&raw).unwrap().status, 1);
    }

    #[test]
    fn row_data_that_happens_to_contain_an_e_is_not_an_error() {
        let mut raw = fixtures("pg-select")[0].clone();
        let rbuf = std::mem::offset_of!(tcp_req, rbuf);
        // RowDescription whose payload is all 'E', then CommandComplete.
        let response = b"T\x00\x00\x00\x08EEEEC\x00\x00\x00\x08SELE";
        raw[rbuf..rbuf + response.len()].copy_from_slice(response);
        assert_eq!(decode_postgres(&raw).unwrap().status, 0);
    }
}

#[test]
fn a_line_comment_ended_by_a_carriage_return_is_still_followed_by_its_query() {
    let mut raw = fixtures("pg-select")[0].clone();
    let at = raw.windows(6).position(|w| w == b"SELECT").unwrap();
    let sql = b"-- tag\rSELECT 1\0";
    raw[at..at + sql.len()].copy_from_slice(sql);
    assert_eq!(decode_postgres(&raw).unwrap().method, "SELECT");
}
