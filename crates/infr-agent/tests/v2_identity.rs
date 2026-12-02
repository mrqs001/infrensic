//! An agent's identity: enrolling with a join token, sending as the producer its certificate
//! names, renewing that certificate, and coming back after it has run out. The server is the
//! real one, with TLS, in this process.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use infr_agent::v2::identity::{self, Identity, IdentityError};
use infr_agent::v2::ledger::{Clock, Ledger};
use infr_agent::v2::observe::Sink;
use infr_agent::v2::sender::{self, SenderConfig};
use infr_agent::v2::spool::{Limits, Spool, sealed};
use infr_model::v2::{Body, Id128, Record};
use infr_resolve::Stored;
use infr_server::enrol::new_token;
use infr_server::pki::Authority;
use infr_server::store::Store;
use infr_server::store_memory::MemoryStore;

const NOW: Clock = Clock { boot_ns: 1, wall_ns: 1 };

struct Server {
    url: String,
    store: Arc<MemoryStore>,
    authority: Arc<Authority>,
    runtime: tokio::runtime::Runtime,
}

impl Server {
    /// A server whose agents' certificates last `life`.
    fn start(life: Duration) -> Server {
        let (store, authority) = (Arc::new(MemoryStore::default()), Arc::new(Authority::ephemeral().unwrap().with_life(life)));
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let tcp = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("https://127.0.0.1:{}", tcp.local_addr().unwrap().port());
        let (theirs, authority_too) = (Arc::clone(&store), Arc::clone(&authority));
        runtime.spawn(async move { infr_server::tls::serve(tcp, &["127.0.0.1".to_string()], theirs, authority_too).await.unwrap() });
        Server { url, store, authority, runtime }
    }

    fn token(&self) -> String {
        self.runtime.block_on(new_token(&*self.store, &self.authority, "default", Duration::from_secs(600))).unwrap()
    }

    fn read(&self) -> Vec<Stored> {
        self.runtime.block_on(self.store.read("default", None)).unwrap()
    }
}

fn config(server: &Server, spool: &Path, identity: &Path) -> SenderConfig {
    let producer = identity::producer_of(identity).unwrap();
    SenderConfig { idle: Duration::from_millis(10), retry_min: Duration::from_millis(10), retry_max: Duration::from_millis(50), identity: Some(identity.to_path_buf()), ..SenderConfig::new(&server.url, spool, producer) }
}

fn limits() -> Limits {
    Limits { segment_bytes: 1_000, segment_age: Duration::from_secs(3_600), total_bytes: 1 << 20 }
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "waited twenty seconds for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn heartbeats(ledger: &mut Ledger, spool: &mut Spool, n: usize) {
    for _ in 0..n {
        assert!(spool.write(&ledger.heartbeat(NOW)));
    }
    assert!(spool.flush());
    spool.seal();
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// One batch of one heartbeat, sent by hand with whatever certificate `http` shows. The status, or why there was none.
fn send_by_hand(http: &ureq::Agent, server: &Server, as_producer: Id128) -> Result<u16, String> {
    let record: Record = Ledger::new(as_producer, Id128(99), "boot-a").heartbeat(NOW);
    let body = zstd::encode_all((serde_json::to_string(&record).unwrap() + "\n").as_bytes(), 3).unwrap();
    http.post(format!("{}/v1/batches", server.url))
        .header("x-infr-producer", as_producer.to_string())
        .header("x-infr-epoch", Id128(99).to_string())
        .header("x-infr-first-seq", "0")
        .header("x-infr-last-seq", "0")
        .header("x-infr-count", "1")
        .send(&body[..])
        .map(|answer| answer.status().as_u16())
        .map_err(|e| e.to_string())
}

#[test]
fn an_agent_enrols_with_a_token_and_sends_as_the_producer_its_certificate_names() {
    let (server, dir, spool_dir) = (Server::start(Duration::from_secs(3_600)), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let token = server.token();
    let me = identity::enrol(&server.url, &token, dir.path()).unwrap();
    assert_eq!(me.producer, identity::producer_of(dir.path()).unwrap());
    assert_eq!(std::fs::metadata(dir.path().join("key.pem")).unwrap().permissions().mode() & 0o777, 0o600, "the key is the agent's alone");
    assert!(!me.lapsed(now_s()) && !me.renew_due(now_s()));
    assert_eq!(Identity::load(dir.path()).unwrap().producer, me.producer, "and it is there the next time the agent starts");

    let mut ledger = Ledger::new(me.producer, Id128(7), "boot-a");
    let mut spool = Spool::open(spool_dir.path(), Id128(7), limits()).unwrap();
    heartbeats(&mut ledger, &mut spool, 30);
    let sender = sender::start(config(&server, spool_dir.path(), dir.path()));
    wait_for("the spool to empty", || sealed(spool_dir.path()).unwrap().is_empty());
    let rows = server.read();
    assert_eq!(rows.iter().map(|s| s.record.seq).collect::<Vec<_>>(), (0..30).collect::<Vec<_>>());
    assert!(rows.iter().all(|s| s.record.producer == me.producer));
    assert_eq!(sender.stop(Duration::ZERO).failures, 0);

    let other = tempfile::tempdir().unwrap();
    assert!(matches!(identity::enrol(&server.url, &token, other.path()), Err(IdentityError::Refused { status: 401, .. })), "a token works once");
    assert!(matches!(Identity::load(other.path()), Err(IdentityError::NotEnrolled)));
}

#[test]
fn a_token_is_sent_only_to_the_server_it_was_made_by() {
    let (server, dir) = (Server::start(Duration::from_secs(3_600)), tempfile::tempdir().unwrap());
    let token = server.token();
    // The same secret, with the fingerprint of an authority that is not this server's.
    let (secret, _) = token.rsplit_once('-').unwrap();
    let elsewhere = format!("{secret}-{}", Authority::ephemeral().unwrap().fingerprint());
    assert!(matches!(identity::enrol(&server.url, &elsewhere, dir.path()), Err(IdentityError::WrongServer)));
    // The server never saw the secret: it is still good.
    identity::enrol(&server.url, &token, dir.path()).unwrap();
}

#[test]
fn a_batch_with_no_certificate_or_anothers_or_one_that_has_run_out_is_refused() {
    let (server, mine, theirs) = (Server::start(Duration::from_secs(2)), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let me = identity::enrol(&server.url, &server.token(), mine.path()).unwrap();
    let them = identity::enrol(&server.url, &server.token(), theirs.path()).unwrap();
    let timeout = Duration::from_secs(5);

    // One client, whose connection stays open across the certificate's end.
    let kept_open = me.http(timeout);
    assert_eq!(send_by_hand(&kept_open, &server, me.producer), Ok(200), "as itself, it is taken");
    assert_eq!(send_by_hand(&them.http(timeout), &server, me.producer), Ok(403), "another agent's certificate does not make it this producer");
    assert_eq!(send_by_hand(&me.http_without_certificate(timeout), &server, me.producer), Ok(401), "no certificate, nobody");

    // Certificates here last two seconds.
    std::thread::sleep(Duration::from_millis(3_100));
    assert!(me.lapsed(now_s()));
    let late = send_by_hand(&me.http(timeout), &server, me.producer);
    assert!(late != Ok(200), "a certificate that has run out, on a new connection: {late:?}");
    let late = send_by_hand(&kept_open, &server, me.producer);
    assert!(late != Ok(200), "and on a connection made while it still held: {late:?}");
    assert_eq!(server.read().len(), 1, "only the first was stored");
}

#[test]
fn with_certificates_that_last_seconds_an_agent_keeps_sending_across_three_renewals() {
    let (server, dir, spool_dir) = (Server::start(Duration::from_secs(3)), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let me = identity::enrol(&server.url, &server.token(), dir.path()).unwrap();
    let mut ledger = Ledger::new(me.producer, Id128(7), "boot-a");
    let mut spool = Spool::open(spool_dir.path(), Id128(7), limits()).unwrap();
    let sender = sender::start(config(&server, spool_dir.path(), dir.path()));

    // About nine seconds: three certificates' lives, each renewed two seconds in.
    let began = Instant::now();
    while sender.stats().renewals < 3 {
        assert!(began.elapsed() < Duration::from_secs(20), "three renewals in twenty seconds: {:?}", sender.stats());
        heartbeats(&mut ledger, &mut spool, 3);
        std::thread::sleep(Duration::from_millis(50));
    }
    heartbeats(&mut ledger, &mut spool, 3);
    wait_for("the spool to empty", || sealed(spool_dir.path()).unwrap().is_empty());
    let stats = sender.stop(Duration::ZERO);
    assert!(began.elapsed() > Duration::from_secs(4), "the first certificate had run out by the end, and sending went on");
    assert_eq!(server.read().iter().map(|s| s.record.seq).collect::<Vec<_>>(), (0..ledger.next_seq()).collect::<Vec<_>>(), "no record lost: {stats:?}");
    assert_eq!((stats.renew_failures, stats.lapsed), (0, false));
    assert!(Identity::load(dir.path()).unwrap().ends_s > me.ends_s, "the renewed certificate is the one kept");
}

#[test]
fn an_agent_off_past_its_certificates_life_says_so_and_a_new_token_lets_it_back_in_as_itself() {
    let (server, dir, spool_dir) = (Server::start(Duration::from_secs(1)), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let me = identity::enrol(&server.url, &server.token(), dir.path()).unwrap();
    let mut ledger = Ledger::new(me.producer, Id128(7), "boot-a");
    let mut spool = Spool::open(spool_dir.path(), Id128(7), limits()).unwrap();
    heartbeats(&mut ledger, &mut spool, 10);
    // The agent is off for longer than its certificate lasts: two seconds against one.
    std::thread::sleep(Duration::from_millis(2_100));

    let sender = sender::start(config(&server, spool_dir.path(), dir.path()));
    wait_for("the sender to say its certificate has run out", || sender.stats().lapsed);
    assert_eq!(server.read().len(), 0);
    assert!(!sealed(spool_dir.path()).unwrap().is_empty(), "the records wait in the spool");

    // The operator enrols it again. It has its key, so it is the producer it was. The running agent finds the new certificate.
    let server_long = &server;
    let again = identity::enrol(&server_long.url, &server_long.token(), dir.path()).unwrap();
    assert_eq!(again.producer, me.producer);
    wait_for("the spool to empty", || sealed(spool_dir.path()).unwrap().is_empty());
    let rows = server.read();
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().all(|s| s.record.producer == me.producer));
    sender.stop(Duration::ZERO);
}

/// A host with one process, enough for `observe` to run on.
fn tiny_host(root: &Path) -> std::path::PathBuf {
    let proc_root = root.join("proc");
    let init = proc_root.join("1");
    for dir in ["ns", "fd", "net"] {
        std::fs::create_dir_all(init.join(dir)).unwrap();
    }
    std::fs::create_dir_all(proc_root.join("sys/kernel/random")).unwrap();
    std::fs::write(proc_root.join("sys/kernel/random/boot_id"), "0b0b0b0b-test\n").unwrap();
    std::fs::write(init.join("stat"), "1 (systemd) S 1 1 1 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 100 1000 100 0\n").unwrap();
    std::os::unix::fs::symlink("/usr/lib/systemd/systemd", init.join("exe")).unwrap();
    std::fs::write(init.join("cgroup"), "0::/init.scope\n").unwrap();
    std::os::unix::fs::symlink("net:[4026531840]", init.join("ns/net")).unwrap();
    std::fs::write(init.join("cmdline"), "/sbin/init\0").unwrap();
    std::fs::write(init.join("net/tcp"), "header\n").unwrap();
    proc_root
}

#[test]
fn enrol_and_observe_as_programs_send_everything_down_to_the_last_record() {
    let (server, host) = (Server::start(Duration::from_secs(3_600)), tempfile::tempdir().unwrap());
    let (proc_root, state, id_dir) = (tiny_host(host.path()), host.path().join("state"), host.path().join("identity"));
    let agent = env!("CARGO_BIN_EXE_infr-agent");

    let enrol = std::process::Command::new(agent).args(["enrol", "--server", &server.url, "--token", &server.token(), "--identity", id_dir.to_str().unwrap()]).output().unwrap();
    assert!(enrol.status.success(), "{}", String::from_utf8_lossy(&enrol.stderr));
    let producer = identity::producer_of(&id_dir).unwrap();
    assert!(String::from_utf8_lossy(&enrol.stdout).contains(&producer.to_string()), "it says who it now is");

    let run = std::process::Command::new(agent)
        .args(["observe", "--out", state.to_str().unwrap(), "--scan-interval-s", "1", "--exit-after-s", "3"])
        .args(["--server", &server.url, "--identity", id_dir.to_str().unwrap()])
        .args(["--proc-root", proc_root.to_str().unwrap(), "--host-root", host.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));

    let rows = server.read();
    assert!(matches!(rows.first().map(|s| &s.record.body), Some(Body::Producer(_))));
    assert!(matches!(rows.last().map(|s| &s.record.body), Some(Body::Stopped)), "the last record of a clean stop is sent before the agent exits");
    assert_eq!(rows.iter().map(|s| s.record.seq).collect::<Vec<_>>(), (0..rows.len() as u64).collect::<Vec<_>>());
    assert!(rows.iter().all(|s| s.record.producer == producer), "as the producer that enrolled");
    assert!(sealed(&state.join("spool")).unwrap().is_empty(), "and nothing is left in the spool");
    let stats = std::fs::read_to_string(state.join("stats-v2.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(stats.lines().last().unwrap()).unwrap();
    assert_eq!(last["sent_records"].as_u64(), Some(rows.len() as u64), "the agent says how much it has sent: {last}");
    assert!(last["certificate_ends_s"].as_u64().unwrap() > now_s(), "and how long its certificate has: {last}");

    // Without having enrolled, the agent runs, keeps its records, and says why nothing goes.
    let (state2, nobody) = (host.path().join("state2"), host.path().join("nobody"));
    let run = std::process::Command::new(agent)
        .args(["observe", "--out", state2.to_str().unwrap(), "--scan-interval-s", "1", "--exit-after-s", "2"])
        .args(["--server", &server.url, "--identity", nobody.to_str().unwrap()])
        .args(["--proc-root", proc_root.to_str().unwrap(), "--host-root", host.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    assert!(String::from_utf8_lossy(&run.stderr).contains("not enrolled"), "{}", String::from_utf8_lossy(&run.stderr));
    assert!(!sealed(&state2.join("spool")).unwrap().is_empty());
    assert_eq!(server.read().len(), rows.len(), "nothing more reached the server");
}

/// A plain listener that counts who connects to it.
fn counting_listener() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let theirs = Arc::clone(&count);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            theirs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            use std::io::Write;
            let mut stream = stream;
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 21\r\nconnection: close\r\n\r\n{\"acked_through\":999}");
        }
    });
    (url, count)
}

#[test]
fn nothing_goes_to_a_server_over_plain_http() {
    // Enrolment requires HTTPS before transmitting a ticket or trusting an acknowledgement.
    let (url, connections) = counting_listener();
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(identity::enrol(&url, &format!("infr1-{}-{}", "a".repeat(64), "b".repeat(64)), dir.path()), Err(IdentityError::NotHttps)));
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 0, "not even the authority's certificate is asked for");

    // An enrolled agent pointed at a plain address sends nothing and keeps its records.
    let (server, spool_dir) = (Server::start(Duration::from_secs(3_600)), tempfile::tempdir().unwrap());
    let me = identity::enrol(&server.url, &server.token(), dir.path()).unwrap();
    let mut ledger = Ledger::new(me.producer, Id128(7), "boot-a");
    let mut spool = Spool::open(spool_dir.path(), Id128(7), limits()).unwrap();
    heartbeats(&mut ledger, &mut spool, 5);
    let sender = sender::start(SenderConfig { server: url, ..config(&server, spool_dir.path(), dir.path()) });
    std::thread::sleep(Duration::from_millis(300));
    sender.stop(Duration::ZERO);
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(sealed(spool_dir.path()).unwrap().len(), 1, "the segment is still there");
}

#[test]
fn the_producer_is_the_one_the_certificate_was_issued_to() {
    // A missing producer ID is recovered from the enrolled certificate.
    let (server, dir) = (Server::start(Duration::from_secs(3_600)), tempfile::tempdir().unwrap());
    let me = identity::enrol(&server.url, &server.token(), dir.path()).unwrap();
    std::fs::remove_file(dir.path().join("producer-id")).unwrap();
    assert_eq!(Identity::load(dir.path()).unwrap().producer, me.producer);
    assert_eq!(identity::producer_of(dir.path()).unwrap(), me.producer, "and the ID file is back");
    // An ID file that names another producer than the certificate is a mistake to say, not to paper over.
    std::fs::write(dir.path().join("producer-id"), format!("{}\n", Id128(42))).unwrap();
    assert!(Identity::load(dir.path()).is_err());
}

/// The agent enrols as root, which may open any file: the ticket's owner is what says whose it
/// is. In a user namespace with a second user this process is root and can give it away.
#[test]
fn a_ticket_of_another_user_is_refused_even_to_root() {
    let probe = std::process::Command::new("unshare").args(["--map-root-user", "--map-auto", "true"]).output();
    if !probe.is_ok_and(|p| p.status.success()) {
        assert!(std::env::var("INFR_REQUIRE_USERNS").is_err(), "unshare --map-root-user --map-auto is not available");
        eprintln!("SKIPPED: no user namespace with a second user (unshare --map-root-user --map-auto)");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let ticket = temp.path().join("host.join");
    std::fs::write(&ticket, "test-ticket\n").unwrap();
    std::fs::set_permissions(&ticket, std::fs::Permissions::from_mode(0o600)).unwrap();
    // OWNER: the ticket is given to OWNER and read as root by enrol, then given back.
    let enrol = |owner: &str| std::process::Command::new("unshare")
        .args(["--map-root-user", "--map-auto", "sh", "-c", r#"chown "$1" "$2" && "$0" enrol --server https://127.0.0.1:9 --token-file "$2" --identity "$3"; s=$?; chown 0 "$2"; exit $s"#])
        .arg(env!("CARGO_BIN_EXE_infr-agent")).arg(owner).arg(&ticket).arg(temp.path().join("identity")).output().unwrap();
    let theirs = enrol("1");
    let words = String::from_utf8_lossy(&theirs.stderr);
    assert!(!theirs.status.success() && words.contains("the join ticket must be"), "{words}");
    assert!(!words.contains("test-ticket"));
    // Root's own ticket is read, and the enrolment goes on to the server, which is not there.
    let own = String::from_utf8_lossy(&enrol("0").stderr).into_owned();
    assert!(!own.contains("the join ticket must be"), "{own}");
}
