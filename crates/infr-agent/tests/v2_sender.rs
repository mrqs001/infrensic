//! The sender: a thread that ships the spool's closed segments to a gateway, in order, and
//! deletes each one the gateway acknowledges. The gateway here is the real one, in this process,
//! on a port of its own.

use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn};
use axum::response::IntoResponse;
use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::observe::{Sink, Writer};
use infr_agent::v2::sender::{self, SenderConfig};
use infr_agent::v2::spool::{Limits, Spool, sealed};
use infr_model::v2::{Body, Id128};
use infr_resolve::Stored;
use infr_server::gateway::{Identity, router};
use infr_server::store::Store;
use infr_server::store_memory::{Fault, MemoryStore};

const PRODUCER: Id128 = Id128(1);
const NOW: Clock = Clock { boot_ns: 1, wall_ns: 1 };

/// A gateway on a port of this machine, gone when this is dropped.
struct Server {
    port: u16,
    store: Arc<MemoryStore>,
    /// The next answer is thrown away after the batch is handled: the agent hears a failure.
    lose_answer: Arc<AtomicBool>,
    _runtime: tokio::runtime::Runtime,
}

/// A port nobody listens on, for a server that is not up yet.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

impl Server {
    fn start() -> Server {
        Server::start_on(free_port(), Arc::new(MemoryStore::default()))
    }

    fn start_on(port: u16, store: Arc<MemoryStore>) -> Server {
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let lose_answer = Arc::new(AtomicBool::new(false));
        let lose = Arc::clone(&lose_answer);
        let app = router(Arc::clone(&store)).layer(Extension(Identity { tenant: "t".into(), producer: PRODUCER })).layer(from_fn(move |request: Request, next: Next| {
            let lose = Arc::clone(&lose);
            async move {
                let answer = next.run(request).await;
                if lose.swap(false, Ordering::SeqCst) { StatusCode::BAD_GATEWAY.into_response() } else { answer }
            }
        }));
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        runtime.spawn(async move { axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app).await.unwrap() });
        Server { port, store, lose_answer, _runtime: runtime }
    }

    fn read(&self) -> Vec<Stored> {
        self._runtime.block_on(self.store.read("t", None)).unwrap()
    }

    fn stored_rows(&self) -> usize {
        self._runtime.block_on(self.store.rows())
    }
}

fn config(port: u16, spool: &Path) -> SenderConfig {
    SenderConfig { idle: Duration::from_millis(10), retry_min: Duration::from_millis(10), retry_max: Duration::from_millis(50), ..SenderConfig::new(&format!("http://127.0.0.1:{port}"), spool, PRODUCER) }
}

fn limits() -> Limits {
    Limits { segment_bytes: 1_000, segment_age: Duration::from_secs(3_600), total_bytes: 1 << 20 }
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "waited ten seconds for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn heartbeats(ledger: &mut Ledger, spool: &mut Spool, n: usize) {
    for _ in 0..n {
        assert!(spool.write(&ledger.heartbeat(NOW)));
    }
    assert!(spool.flush());
}

fn seqs(rows: &[Stored]) -> Vec<u64> {
    rows.iter().map(|s| s.record.seq).collect()
}

#[test]
fn everything_written_arrives_once_and_in_order_and_leaves_the_spool() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start();
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    let sender = sender::start(config(server.port, dir.path()));
    heartbeats(&mut ledger, &mut spool, 120);
    spool.seal();

    wait_for("the spool to empty", || sealed(dir.path()).unwrap().is_empty());
    let rows = server.read();
    assert_eq!(seqs(&rows), (0..120).collect::<Vec<_>>());
    assert!(rows.windows(2).all(|w| w[0].k < w[1].k), "in the log in the order written");
    assert_eq!(server.stored_rows(), 120, "nothing was sent twice");
    let stats = sender.stop(Duration::ZERO);
    assert_eq!((stats.records, stats.refused), (120, 0));
    assert!(stats.segments >= 3, "one batch for each segment: {}", stats.segments);
}

#[test]
fn a_segment_whose_acknowledgement_is_lost_is_sent_again_and_read_once() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start();
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), Limits { segment_bytes: 1 << 20, ..limits() }).unwrap();

    // Stored and acknowledged, and the answer never reaches the agent.
    server.lose_answer.store(true, Ordering::SeqCst);
    heartbeats(&mut ledger, &mut spool, 10);
    spool.seal();
    let sender = sender::start(config(server.port, dir.path()));
    wait_for("the first segment to be acknowledged", || sealed(dir.path()).unwrap().is_empty());
    assert!(!server.lose_answer.load(Ordering::SeqCst), "the first answer was the one thrown away");
    assert_eq!(server.stored_rows(), 10, "what was acknowledged is not stored a second time");

    // Stored, and the server fails before acknowledging.
    server.store.fail_next(Fault::Acknowledge);
    heartbeats(&mut ledger, &mut spool, 10);
    spool.seal();
    wait_for("the second segment to be acknowledged", || sealed(dir.path()).unwrap().is_empty());
    assert_eq!(server.stored_rows(), 20, "the second segment, stored and not noted, was found and not stored again");
    assert_eq!(seqs(&server.read()), (0..20).collect::<Vec<_>>(), "and a reader sees each record once");
    assert!(sender.stop(Duration::ZERO).failures >= 2);
}

#[test]
fn with_the_server_down_the_oldest_records_are_dropped_and_a_gap_names_exactly_them() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let spool = Spool::open(dir.path(), Id128(7), Limits { total_bytes: 4_000, ..limits() }).unwrap();
    let mut writer = Writer::new(spool);
    let sender = sender::start(config(port, dir.path()));

    // The scan loop goes on writing with nobody to send to. It is never made to wait.
    let began = Instant::now();
    let mut after_the_drop = 0;
    while after_the_drop < 5 {
        writer.settle(&mut ledger, NOW);
        assert!(writer.write(&[ledger.heartbeat(NOW)]));
        after_the_drop += usize::from(writer.out.dropped_records() > 0);
    }
    writer.settle(&mut ledger, NOW);
    assert!(began.elapsed() < Duration::from_secs(2), "writing waited on the server: {:?}", began.elapsed());
    let written = ledger.next_seq();
    // A sending that began before the drop has failed by now. One still on its way when the
    // server came up could deliver a segment the spool had already given up: stored and
    // declared lost, which is allowed, and not what this test is about.
    let failures = sender.stats().failures;
    wait_for("the sender to fail twice more", || sender.stats().failures >= failures + 2);

    // The server comes back. What is closed goes, and then what was still open.
    let server = Server::start_on(port, Arc::new(MemoryStore::default()));
    wait_for("the spool to empty", || sealed(dir.path()).unwrap().is_empty());
    writer.out.seal();
    wait_for("the last segment to go", || sealed(dir.path()).unwrap().is_empty());
    let rows = server.read();
    let stored = seqs(&rows);
    let missing: Vec<u64> = (0..written).filter(|seq| !stored.contains(seq)).collect();
    let declared: Vec<u64> = rows.iter().filter_map(|s| if let Body::Gap(gap) = &s.record.body { Some(gap.from_seq..=gap.to_seq) } else { None }).flatten().collect();
    assert!(!missing.is_empty(), "the spool was over its size, so something went");
    assert_eq!(missing[0], 0, "the oldest went first");
    assert_eq!(declared, missing, "the gap records name the lost sequence numbers and no others");
    sender.stop(Duration::ZERO);
}

#[test]
fn records_an_earlier_run_never_sent_arrive_under_that_runs_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    {
        // The first run: some of it in closed segments, the rest in one still open when the agent is killed.
        let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
        let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
        heartbeats(&mut ledger, &mut spool, 25);
        drop(spool);
    }
    let mut ledger = Ledger::new(PRODUCER, Id128(8), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(8), limits()).unwrap();
    heartbeats(&mut ledger, &mut spool, 5);
    spool.seal();

    let server = Server::start_on(port, Arc::new(MemoryStore::default()));
    let sender = sender::start(config(port, dir.path()));
    wait_for("the spool to empty", || sealed(dir.path()).unwrap().is_empty());
    let rows = server.read();
    let of = |epoch: u128| rows.iter().filter(|s| s.record.epoch == Id128(epoch)).map(|s| s.record.seq).collect::<Vec<_>>();
    assert_eq!(of(7), (0..25).collect::<Vec<_>>(), "the first run's records, under the first run's epoch");
    assert_eq!(of(8), (0..5).collect::<Vec<_>>());
    let first_of_second = rows.iter().position(|s| s.record.epoch == Id128(8)).unwrap();
    assert!(rows[..first_of_second].iter().all(|s| s.record.epoch == Id128(7)), "and before the second run's");
    sender.stop(Duration::ZERO);
}

#[test]
fn a_segment_the_server_will_never_take_is_set_aside_and_the_ones_behind_it_still_go() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start();
    // A closed segment whose name says one thing and whose content another.
    std::fs::write(dir.path().join(format!("{:020}-{}-{:020}-{:020}-3.seg", 1, Id128(6), 0, 2)), "not records\n").unwrap();
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    heartbeats(&mut ledger, &mut spool, 10);
    spool.seal();

    let sender = sender::start(config(server.port, dir.path()));
    wait_for("the spool to empty", || sealed(dir.path()).unwrap().is_empty());
    assert_eq!(seqs(&server.read()), (0..10).collect::<Vec<_>>());
    let stats = sender.stop(Duration::ZERO);
    assert_eq!(stats.refused, 1, "said, not hidden");
    let left: Vec<String> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left.iter().filter(|name| name.ends_with(".refused")).count(), 1, "kept for whoever asks why: {left:?}");
}

#[test]
fn stopping_gives_what_is_closed_a_last_chance_and_no_longer_than_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start();
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    let sender = sender::start(SenderConfig { idle: Duration::from_secs(3_600), ..config(server.port, dir.path()) });
    std::thread::sleep(Duration::from_millis(50));
    // The sender is asleep until its next look. The agent stops now.
    heartbeats(&mut ledger, &mut spool, 10);
    spool.seal();
    let stats = sender.stop(Duration::from_secs(5));
    assert_eq!(stats.records, 10);
    assert_eq!(seqs(&server.read()), (0..10).collect::<Vec<_>>());

    // With nobody to send to, stopping takes the time it was given and not more.
    heartbeats(&mut ledger, &mut spool, 10);
    spool.seal();
    let sender = sender::start(config(free_port(), dir.path()));
    let began = Instant::now();
    sender.stop(Duration::from_millis(200));
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    assert!(!sealed(dir.path()).unwrap().is_empty(), "what was not sent is still in the spool");
}

#[test]
fn a_segment_that_cannot_be_opened_for_now_is_tried_again_not_set_aside() {
    // A temporary read error leaves the segment eligible for the next send.
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start();
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let mut spool = Spool::open(dir.path(), Id128(7), limits()).unwrap();
    heartbeats(&mut ledger, &mut spool, 5);
    spool.seal();
    let segment = sealed(dir.path()).unwrap().remove(0);
    std::fs::set_permissions(&segment.path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&segment.path).is_ok() {
        return; // Run as root, which the permissions do not stop.
    }
    let sender = sender::start(config(server.port, dir.path()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(sender.stats().refused, 0);
    std::fs::set_permissions(&segment.path, std::fs::Permissions::from_mode(0o600)).unwrap();
    wait_for("the spool to empty", || sealed(dir.path()).unwrap().is_empty());
    assert_eq!(seqs(&server.read()), (0..5).collect::<Vec<_>>());
    sender.stop(Duration::ZERO);
}

/// Samples of one run, written to their own spool and closed, as the agent writes them.
fn sample_segments(dir: &Path, ticks: u64) {
    use infr_agent::v2::metrics::Reading;
    use infr_agent::v2::samples::SampleStream;
    use infr_model::v2::{Samples, Subject};
    let spool = Spool::open(dir, Id128(7), limits()).unwrap();
    let mut stream = SampleStream::new(spool, PRODUCER, Id128(7), "boot-a");
    for t in 0..ticks {
        let samples = vec![Samples { subject: Subject::Host, values: std::collections::BTreeMap::from([("load1".to_string(), t as f64)]) }];
        stream.tick(Clock { boot_ns: t + 1, wall_ns: t + 1 }, Reading { samples, scopes: vec![] }, 15, 0.0);
    }
    stream.spool.seal();
}

fn samples_config(port: u16, samples: &Path, records: &Path) -> SenderConfig {
    SenderConfig { stream: Some("samples".into()), defer_to: Some(records.to_path_buf()), renews: false, ..config(port, samples) }
}

#[test]
fn a_records_segment_goes_before_any_samples_segment() {
    let (records_dir, samples_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = Server::start();
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let mut spool = Spool::open(records_dir.path(), Id128(7), limits()).unwrap();
    heartbeats(&mut ledger, &mut spool, 60);
    spool.seal();
    sample_segments(samples_dir.path(), 20);
    // The samples sender starts first, and waits while records wait.
    let samples_sender = sender::start(samples_config(server.port, samples_dir.path(), records_dir.path()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(server._runtime.block_on(server.store.published("t")).unwrap(), 0, "no samples went while records waited");
    let records_sender = sender::start(config(server.port, records_dir.path()));
    wait_for("both spools to empty", || sealed(records_dir.path()).unwrap().is_empty() && sealed(samples_dir.path()).unwrap().is_empty());
    let records = server.read();
    let k = server._runtime.block_on(server.store.published("t")).unwrap();
    let samples = server._runtime.block_on(server.store.read_samples("t", &infr_server::store::SampleQuery { producer: None, subjects: None, subject_prefixes: None, limit: None, from_wall_ns: 0, to_wall_ns: u64::MAX, k })).unwrap();
    assert_eq!(samples.iter().filter(|r| r.metric == "load1").count(), 20);
    let last_record = records.iter().map(|s| s.k).max().unwrap();
    assert!(samples.iter().all(|r| r.k > last_record), "every sample after every record");
    samples_sender.stop(Duration::ZERO);
    records_sender.stop(Duration::ZERO);
}

#[test]
fn samples_the_server_keeps_refusing_do_not_hold_records_back() {
    let (records_dir, samples_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let store = Arc::new(MemoryStore::default());
    let port = free_port();
    // A gateway that answers every samples batch with "not now".
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let app = router(Arc::clone(&store)).layer(Extension(Identity { tenant: "t".into(), producer: PRODUCER })).layer(from_fn(|request: Request, next: Next| async move {
        if request.headers().get("x-infr-stream").is_some_and(|s| s == "samples") { StatusCode::SERVICE_UNAVAILABLE.into_response() } else { next.run(request).await }
    }));
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    runtime.spawn(async move { axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app).await.unwrap() });
    sample_segments(samples_dir.path(), 20);
    let samples_sender = sender::start(samples_config(port, samples_dir.path(), records_dir.path()));
    let records_sender = sender::start(config(port, records_dir.path()));
    let mut ledger = Ledger::new(PRODUCER, Id128(7), "boot-a");
    let mut spool = Spool::open(records_dir.path(), Id128(7), limits()).unwrap();
    // Records written while samples keep failing go at once.
    for round in 0..3 {
        heartbeats(&mut ledger, &mut spool, 20);
        spool.seal();
        let started = Instant::now();
        wait_for("the records spool to empty", || sealed(records_dir.path()).unwrap().is_empty());
        assert!(started.elapsed() < Duration::from_secs(2), "round {round}: records waited {:?}", started.elapsed());
    }
    assert_eq!(runtime.block_on(store.read("t", None)).unwrap().len(), 60);
    assert!(samples_sender.stats().failures > 0, "the samples were refused all along");
    assert!(!sealed(samples_dir.path()).unwrap().is_empty(), "and are still in their spool");
    samples_sender.stop(Duration::ZERO);
    records_sender.stop(Duration::ZERO);
}
