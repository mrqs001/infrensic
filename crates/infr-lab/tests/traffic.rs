use std::time::Duration;

use infr_lab::traffic::*;

struct Chain {
    back_fail_rate: f64,
    back_latency: Duration,
    upstream_timeout: Duration,
}

impl Chain {
    fn healthy() -> Chain {
        Chain { back_fail_rate: 0.0, back_latency: Duration::ZERO, upstream_timeout: Duration::from_secs(2) }
    }
}

struct Run {
    truth: TruthSet,
    outcomes: Vec<DriveOutcome>,
    services: Vec<ServiceTruth>,
}

fn cfg(name: &str, upstream: Option<String>) -> ServeConfig {
    ServeConfig {
        name: name.into(),
        instance: format!("{name}-1"),
        listen: "127.0.0.1:0".parse().unwrap(),
        upstreams: upstream.into_iter().collect(),
        upstream_timeout: Duration::from_secs(2),
        upstream_conns: 1,
        latency: Duration::ZERO,
        fail_rate: 0.0,
        access_log: None,
    }
}

/// Starts back, mid and front on ephemeral ports, drives `n` requests at front, and collects truth over HTTP.
async fn run_chain(n: u64, chain: Chain) -> Run {
    let mut back_cfg = cfg("back", None);
    back_cfg.fail_rate = chain.back_fail_rate;
    back_cfg.latency = chain.back_latency;
    let back = serve(back_cfg).await.unwrap();
    let mut mid_cfg = cfg("mid", Some(format!("http://{}", back.addr)));
    mid_cfg.upstream_timeout = chain.upstream_timeout;
    let mid = serve(mid_cfg).await.unwrap();
    let front = serve(cfg("front", Some(format!("http://{}", mid.addr)))).await.unwrap();

    let outcomes = drive(DriveConfig {
        name: "driver".into(),
        instance: "driver-1".into(),
        target: format!("http://{}", front.addr),
        rate: 400.0,
        requests: n,
        timeout: Duration::from_secs(5),
        conns: 1,
    })
    .await;

    let mut services = Vec::new();
    for s in [&front, &mid, &back] {
        services.push(fetch_truth(&format!("http://{}", s.addr)).await.unwrap());
    }
    let truth = collect(&services, "driver", &outcomes);
    Run { truth, outcomes, services }
}

fn requests(t: &TruthSet, client: &str, server: &str) -> u64 {
    t.edges.iter().filter(|e| e.client == client && e.server == server).map(|e| e.requests).sum()
}

fn pair_requests(t: &TruthSet, client: &str, server: &str) -> u64 {
    t.pairs.iter().filter(|p| p.client_instance == client && p.server_instance == server).map(|p| p.requests).sum()
}

#[tokio::test]
async fn chain_truth_counts_every_hop_and_names_the_serving_instance() {
    let r = run_chain(200, Chain::healthy()).await;
    assert_eq!((requests(&r.truth, "driver", "front"), requests(&r.truth, "front", "mid"), requests(&r.truth, "mid", "back")), (200, 200, 200));
    assert_eq!(pair_requests(&r.truth, "mid-1", "back-1"), 200);
    assert_eq!(pair_requests(&r.truth, "driver-1", "front-1"), 200);
    assert!(r.outcomes.iter().all(|o| o.status == 200 && !o.timed_out && o.served_by.as_deref() == Some("front-1")));
}

#[tokio::test]
async fn truth_records_each_inbound_connection_with_its_request_count() {
    let r = run_chain(200, Chain::healthy()).await;
    // every request arrived on some connection, and each connection names the instance that served it
    for instance in ["front-1", "mid-1", "back-1"] {
        let conns: Vec<_> = r.truth.conns.iter().filter(|c| c.server_instance == instance).collect();
        assert!(!conns.is_empty(), "{instance} has no connection record");
        assert_eq!(conns.iter().map(|c| c.requests).sum::<u64>(), 200, "{instance}");
        assert!(conns.iter().all(|c| c.client_addr.port != 0));
    }
}

#[tokio::test]
async fn upstream_calls_reuse_connections() {
    let r = run_chain(200, Chain::healthy()).await;
    let back_conns = r.truth.conns.iter().filter(|c| c.server_instance == "back-1").count();
    assert!(back_conns < 100, "mid opened {back_conns} connections for 200 calls");
}

#[tokio::test]
async fn failing_back_reaches_the_driver_as_errors() {
    let r = run_chain(200, Chain { back_fail_rate: 1.0, ..Chain::healthy() }).await;
    assert_eq!(r.outcomes.iter().filter(|o| o.status == 502).count(), 200);
    let mid = r.services.iter().find(|s| s.name == "mid").unwrap();
    assert_eq!((mid.outbound[0].attempts, mid.outbound[0].failed), (200, 200));
    assert_eq!(r.truth.edges.iter().find(|e| e.client == "mid" && e.server == "back").unwrap().failed, 200);
}

#[tokio::test]
async fn hung_back_reaches_the_driver_as_gateway_timeouts() {
    let r = run_chain(5, Chain { back_latency: Duration::from_millis(500), upstream_timeout: Duration::from_millis(100), ..Chain::healthy() }).await;
    // mid gives up on back and answers 504. front sees a failed upstream and answers 502.
    assert_eq!(r.outcomes.len(), 5);
    assert!(r.outcomes.iter().all(|o| o.status == 502), "{:?}", r.outcomes.iter().map(|o| o.status).collect::<Vec<_>>());
    let mid = r.services.iter().find(|s| s.name == "mid").unwrap();
    assert_eq!(mid.outbound[0].timeouts, 5);
}

#[tokio::test]
async fn no_request_carries_a_traceparent_header() {
    let r = run_chain(20, Chain::healthy()).await;
    assert!(r.services.iter().all(|s| s.traceparent_requests == 0));
}

#[tokio::test]
async fn failed_access_log_append_turns_the_response_into_a_500() {
    let mut c = cfg("back", None);
    c.access_log = Some("/nonexistent-dir/access.log".into());
    let back = serve(c).await.unwrap();
    let outcomes = drive(DriveConfig {
        name: "driver".into(),
        instance: "driver-1".into(),
        target: format!("http://{}", back.addr),
        rate: 100.0,
        requests: 3,
        timeout: Duration::from_secs(5),
        conns: 1,
    })
    .await;
    assert!(outcomes.iter().all(|o| o.status == 500));
}

#[tokio::test]
async fn several_upstream_pools_open_several_connections() {
    let back = serve(cfg("back", None)).await.unwrap();
    let mut mid_cfg = cfg("mid", Some(format!("http://{}", back.addr)));
    mid_cfg.upstream_conns = 8;
    let mid = serve(mid_cfg).await.unwrap();
    drive(DriveConfig {
        name: "driver".into(),
        instance: "driver-1".into(),
        target: format!("http://{}", mid.addr),
        rate: 200.0,
        requests: 64,
        timeout: Duration::from_secs(5),
        conns: 4,
    })
    .await;
    let back_truth = fetch_truth(&format!("http://{}", back.addr)).await.unwrap();
    let mid_truth = fetch_truth(&format!("http://{}", mid.addr)).await.unwrap();
    assert!(back_truth.conns.len() >= 8, "back saw {} connections", back_truth.conns.len());
    assert!(mid_truth.conns.len() >= 4, "mid saw {} connections", mid_truth.conns.len());
    assert_eq!(back_truth.conns.iter().map(|c| c.requests).sum::<u64>(), 64);
}

#[test]
fn summary_gives_rate_failures_and_latency_percentiles() {
    // 100 requests over 9.9 seconds: 90 fast successes, 8 slow successes, 1 error, 1 timeout
    let mut outcomes = Vec::new();
    for i in 0..100u64 {
        let (status, timed_out, latency_us) = match i {
            98 => (500, false, 2_000),
            99 => (0, true, 5_000_000),
            90..=97 => (200, false, 40_000),
            _ => (200, false, 2_000),
        };
        outcomes.push(DriveOutcome { ts_ns: 1_000_000_000 + i * 100_000_000, status, timed_out, latency_us, served_by: None, route: None });
    }
    let s = summarize(&outcomes);
    assert_eq!((s.sent, s.failed, s.timed_out), (100, 2, 1));
    assert!((s.seconds - 9.9).abs() < 1e-9);
    assert!((s.achieved_rps - 98.0 / 9.9).abs() < 1e-9, "{}", s.achieved_rps);
    assert_eq!((s.p50_ms, s.p95_ms), (2.0, 40.0));
    assert_eq!(s.p99_ms, 40.0, "percentiles are over answered requests, so the timeout does not set p99");
}

#[test]
fn summary_of_nothing_is_all_zero() {
    let s = summarize(&[]);
    assert_eq!((s.sent, s.failed, s.achieved_rps, s.p99_ms), (0, 0, 0.0, 0.0));
}

#[tokio::test]
async fn response_cut_off_in_its_body_is_a_failure_not_a_success() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // A server that promises 100 bytes, sends 3 and closes.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nabc").await;
            });
        }
    });
    let outcomes = drive(DriveConfig {
        name: "driver".into(),
        instance: "driver-1".into(),
        target: format!("http://127.0.0.1:{port}"),
        rate: 50.0,
        requests: 3,
        timeout: Duration::from_secs(2),
        conns: 1,
    })
    .await;
    assert_eq!(outcomes.len(), 3);
    assert!(outcomes.iter().all(|o| o.failed()), "{outcomes:?}");
    assert_eq!(summarize(&outcomes).failed, 3);
}

#[tokio::test]
async fn a_driver_told_to_stop_returns_what_it_sent_so_far() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let back = serve(cfg("back", None)).await.unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        flag.store(true, Ordering::SeqCst);
    });
    // Asked for an hour of requests. It is stopped after a third of a second.
    let outcomes = drive_until(
        DriveConfig { name: "driver".into(), instance: "driver-1".into(), target: format!("http://{}", back.addr), rate: 100.0, requests: 360_000, timeout: Duration::from_secs(2), conns: 1 },
        stop,
    )
    .await;
    assert!(outcomes.len() >= 10 && outcomes.len() <= 80, "{} requests in 300 ms at 100 a second", outcomes.len());
    assert!(outcomes.iter().all(|o| o.status == 200));
}
