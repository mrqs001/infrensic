//! `infr-graph`, run as a program on a record file.

use std::fs;
use std::process::Command;

use infr_resolve::testkit::*;

fn run(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_infr-graph")).args(args).output().unwrap();
    (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn a_truth_sheet_passes_when_every_row_is_right_and_a_wrong_row_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/caddy", "/system.slice/caddy.service"));
    h.see(h.pod_container(&cid('a'), "backend-674bd58cc-h7q2p", "shop", "backend"));
    h.see(h.contained(200, 1, "/app/server", &cid('a'), true));
    h.at(20.0).scan();
    h.at(30.0).scan();
    let file = dir.path().join("records.jsonl");
    fs::write(&file, h.records().iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect::<String>()).unwrap();
    let (file, truth) = (file.to_str().unwrap(), dir.path().join("truth.tsv"));

    fs::write(&truth, "# pid kind namespace name\n100\tunit\t-\tcaddy.service\n200\tk8s\tshop\tbackend\n").unwrap();
    let (code, out) = run(&["check", file, "--truth", truth.to_str().unwrap()]);
    assert_eq!((code, out.trim()), (0, "checked 2 rows, 0 wrong, 2 workloads in the answer"));

    fs::write(&truth, "100\tunit\t-\tcaddy.service\n200\tk8s\tshop\tfrontend\n300\tunit\t-\tgone.service\n").unwrap();
    let (code, out) = run(&["check", file, "--truth", truth.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(out.contains("MISS pid=200 expected [k8s shop frontend] got [k8s shop backend (Present, started at tick 100)]"), "{out}");
    assert!(out.contains("MISS pid=300 expected [unit - gone.service] got [no workload]"), "{out}");

    // The right workload and another process with that PID: a start time that does not match.
    fs::write(&truth, "100\tunit\t-\tcaddy.service\t100\n").unwrap();
    assert_eq!(run(&["check", file, "--truth", truth.to_str().unwrap()]).0, 0);
    fs::write(&truth, "100\tunit\t-\tcaddy.service\t999\n").unwrap();
    assert_eq!(run(&["check", file, "--truth", truth.to_str().unwrap()]).0, 1);
    // A process the answer is not sure of does not pass as there: asked after the last scan.
    fs::write(&truth, "100\tunit\t-\tcaddy.service\n").unwrap();
    let after_the_last_scan = (T0 + 30 * S + 30_000_000).to_string();
    let (code, out) = run(&["check", file, "--truth", truth.to_str().unwrap(), "--at", &after_the_last_scan]);
    assert!(code == 1 && out.contains("Maybe"), "{out}");

    // An empty sheet proves nothing, so it does not pass.
    fs::write(&truth, "").unwrap();
    assert_eq!(run(&["check", file, "--truth", truth.to_str().unwrap()]).0, 1);

    let (code, out) = run(&["show", file]);
    assert_eq!(code, 0);
    assert!(out.contains("\"caddy.service\"") && out.contains("\"resolver\""), "{out}");
    // Half a line, as a write that failed leaves, is left out and the rest still reads.
    let whole = fs::read_to_string(file).unwrap();
    let torn = dir.path().join("torn.jsonl");
    fs::write(&torn, whole.replacen('\n', "\n{\"v\":2,\"producer\":\"00\n", 1)).unwrap();
    let (code, out) = run(&["show", torn.to_str().unwrap()]);
    assert!(code == 0 && out.contains("1 lines") && out.contains("\"caddy.service\""), "{out}");
    // A line that is not a version 2 record stops it, with the line named.
    fs::write(dir.path().join("bad.jsonl"), "{\"v\":1}\n").unwrap();
    let (code, out) = run(&["show", dir.path().join("bad.jsonl").to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(out.contains("bad.jsonl:1"), "{out}");
}

#[test]
fn an_edge_sheet_passes_when_each_row_is_one_edge_and_nothing_else_joins_its_parties() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    h.see(h.process(200, 1, "/usr/bin/back", "/system.slice/back.service"));
    h.at(12.0);
    h.opened(1, Some(h.pkey(100, 1)), "10.77.0.31:40001", "10.77.0.31:7002");
    h.accepted(2, Some(h.pkey(200, 1)), "10.77.0.31:7002", "10.77.0.31:40001");
    h.opened(3, Some(h.pkey(200, 1)), "10.77.0.31:40002", "203.0.113.9:443");
    h.at(20.0).scan();
    let file = dir.path().join("records.jsonl");
    fs::write(&file, h.records().iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect::<String>()).unwrap();
    let (file, truth) = (file.to_str().unwrap(), dir.path().join("edges.tsv"));

    let (code, out) = run(&["edges", file]);
    assert_eq!(code, 0);
    assert!(out.contains("unit:-:front.service\tunit:-:back.service\t1\t0\tAccepted\tOrdinary\tknown") && out.contains("unit:-:back.service\taddr:203.0.113.9:443\t1"), "{out}");

    fs::write(&truth, "unit:-:front.service\tunit:-:back.service\tAccepted\n").unwrap();
    assert_eq!(run(&["edges", file, "--truth", truth.to_str().unwrap()]).0, 0);
    // The wrong way round: the row is missing, and the edge that is there is one too many.
    fs::write(&truth, "unit:-:back.service\tunit:-:front.service\t*\n").unwrap();
    let (code, out) = run(&["edges", file, "--truth", truth.to_str().unwrap()]);
    assert!(code == 1 && out.contains("MISS unit:-:back.service -> unit:-:front.service") && out.contains("EXTRA unit:-:front.service -> unit:-:back.service"), "{out}");
    // The right edge decided the wrong way.
    fs::write(&truth, "unit:-:front.service\tunit:-:back.service\tListener\n").unwrap();
    assert_eq!(run(&["edges", file, "--truth", truth.to_str().unwrap()]).0, 1);
}

#[test]
fn with_a_servers_address_the_question_goes_to_the_server_and_its_answer_is_checked() {
    use std::io::{BufRead, BufReader, Write};
    let mut h = Host::new(1);
    h.at(10.0).scan();
    h.see(h.process(100, 1, "/usr/bin/caddy", "/system.slice/caddy.service"));
    h.at(20.0).scan();
    let stored = deliver(h.records());
    let at = T0 + 20 * S;
    let answer = infr_resolve::graph(&infr_resolve::Evidence { records: &stored, associations: &[] }, at, u64::MAX, &infr_resolve::Rules::default());
    let body = serde_json::json!({ "at": at, "k": 7, "records": stored.len(), "took_ms": 1, "graph": answer }).to_string();

    // A server that answers once and says what it was asked.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut asked = String::new();
        BufReader::new(stream.try_clone().unwrap()).read_line(&mut asked).unwrap();
        write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
        asked
    });
    let dir = tempfile::tempdir().unwrap();
    let truth = dir.path().join("truth.tsv");
    fs::write(&truth, "100\tunit\t-\tcaddy.service\n").unwrap();
    let ids = format!("{},{}", infr_model::v2::Id128(1), infr_model::v2::Id128(2));
    let (code, out) = run(&["check", &url, "--truth", truth.to_str().unwrap(), "--at", &at.to_string(), "--k", "7", "--cluster", "lab & more", "--producers", &ids]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("checked 1 rows, 0 wrong"), "{out}");
    let asked = server.join().unwrap();
    assert_eq!(asked.split_whitespace().nth(1), Some(format!("/v1/graph?at={at}&k=7&cluster=lab%20%26%20more&producers={}%2C{}", infr_model::v2::Id128(1), infr_model::v2::Id128(2)).as_str()), "a name is a value, whatever it holds: {asked}");

    // Nobody there: said, not passed.
    let (code, out) = run(&["check", &url, "--truth", truth.to_str().unwrap()]);
    assert!(code == 2 && out.contains(&url), "{out}");
}
