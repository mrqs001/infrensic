//! The sender: ships the spool's closed segments to the server and deletes what it has.
//!
//! It is a thread of its own, and all it shares with the scan loop is the spool's directory.
//! It sends the oldest closed segment, waits for the server to say it is stored, deletes it,
//! and takes the next. When the server does not answer, or says "not now", the segment stays
//! and the sender waits longer each time, up to a limit. The scan loop never learns of any of it.
//!
//! With an identity, the sender shows the agent's certificate and asks for the next one when
//! two thirds of its life have gone. With a certificate that has run out it sends nothing,
//! says so, and waits for the agent to be enrolled again.
//!
//! A segment the server says it will never take is set aside under another name, so that the
//! ones behind it still go. The sequence numbers it held are then missing at the server, which
//! a reader sees.

use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use infr_model::v2::Id128;

use super::identity::{self, Identity, IdentityError};
use super::spool::{Segment, sealed};

/// A segment larger than this was not written by the spool. It is not read into memory.
const MAX_SEGMENT_BYTES: u64 = 64 << 20;
/// The server's answer is a line. More than this is not read.
const MAX_ANSWER_BYTES: u64 = 64 << 10;

#[derive(Clone, Debug)]
pub struct SenderConfig {
    /// Where the server is: `http://host:port`.
    pub server: String,
    pub spool: PathBuf,
    pub producer: Id128,
    /// How long to wait before looking again when there is nothing to send.
    pub idle: Duration,
    /// The wait after a first failure. It doubles with each further one, up to `retry_max`.
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// How long one batch may take, from connecting to the answer.
    pub timeout: Duration,
    /// Where the agent's key and certificate are. Without it nothing is shown to the server,
    /// which only a server in a test accepts.
    pub identity: Option<PathBuf>,
    /// The stream this spool is, said to the server with each batch. None is records.
    pub stream: Option<String>,
    /// A spool that goes first: while it has a closed segment waiting, this sender waits.
    pub defer_to: Option<PathBuf>,
    /// Whether this sender renews the certificate. Of two senders sharing one identity, one
    /// does; the other takes the renewed certificate from disk when its own runs out.
    pub renews: bool,
}

impl SenderConfig {
    pub fn new(server: &str, spool: &Path, producer: Id128) -> SenderConfig {
        SenderConfig { server: server.trim_end_matches('/').to_string(), spool: spool.to_path_buf(), producer, idle: Duration::from_millis(500), retry_min: Duration::from_secs(1), retry_max: Duration::from_secs(30), timeout: Duration::from_secs(30), identity: None, stream: None, defer_to: None, renews: true }
    }
}

/// What the sender has done since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SenderStats {
    /// Segments the server acknowledged, and the records in them.
    pub segments: u64,
    pub records: u64,
    /// Segments the server would never take, set aside.
    pub refused: u64,
    /// Sendings that ended without an acknowledgement.
    pub failures: u64,
    /// Certificates the agent has asked for and been given, and askings that failed.
    pub renewals: u64,
    pub renew_failures: u64,
    /// The last second the agent's certificate is good for, on this host's clock. Zero without one.
    pub certificate_ends_s: u64,
    /// The agent has no certificate the server will take. Nothing is being sent.
    pub lapsed: bool,
}

#[derive(Default)]
struct Shared {
    /// Set when the agent is stopping: the time by which the sender must have stopped too.
    stop_by: Mutex<Option<Instant>>,
    wake: Condvar,
    segments: AtomicU64,
    records: AtomicU64,
    refused: AtomicU64,
    failures: AtomicU64,
    renewals: AtomicU64,
    renew_failures: AtomicU64,
    certificate_ends_s: AtomicU64,
    lapsed: AtomicBool,
}

impl Shared {
    fn stats(&self) -> SenderStats {
        SenderStats {
            segments: self.segments.load(Ordering::Relaxed), records: self.records.load(Ordering::Relaxed), refused: self.refused.load(Ordering::Relaxed), failures: self.failures.load(Ordering::Relaxed),
            renewals: self.renewals.load(Ordering::Relaxed),
            renew_failures: self.renew_failures.load(Ordering::Relaxed),
            certificate_ends_s: self.certificate_ends_s.load(Ordering::Relaxed),
            lapsed: self.lapsed.load(Ordering::Relaxed),
        }
    }

    /// Waits, unless and until the agent is stopping. Returns the time to stop by, if it is.
    fn rest(&self, time: Duration) -> Option<Instant> {
        let Ok(guard) = self.stop_by.lock() else { return Some(Instant::now()) };
        if guard.is_some() {
            return *guard;
        }
        self.wake.wait_timeout(guard, time).map_or(Some(Instant::now()), |(guard, _)| *guard)
    }
}

pub struct Sender {
    shared: Arc<Shared>,
    done: mpsc::Receiver<()>,
}

impl Sender {
    pub fn stats(&self) -> SenderStats {
        self.shared.stats()
    }

    /// The agent is stopping. Closed segments still in the spool are given `grace` to be sent.
    /// This returns when they are, or when that time is up, whichever is first. A batch still
    /// on its way then is left to end with the process: its segment stays in the spool.
    pub fn stop(self, grace: Duration) -> SenderStats {
        if let Ok(mut stop_by) = self.shared.stop_by.lock() {
            *stop_by = Some(Instant::now() + grace);
        }
        self.shared.wake.notify_all();
        let _ = self.done.recv_timeout(grace + Duration::from_millis(100));
        self.shared.stats()
    }
}

enum Outcome {
    Acknowledged,
    /// Not stored, and worth sending again: the reason, for whoever reads the agent's own log.
    NotNow(String),
    /// The server will never take it as it is.
    Refused(String),
    /// The spool dropped it for room before it could be read.
    Gone,
}

pub fn start(cfg: SenderConfig) -> Sender {
    let shared = Arc::new(Shared::default());
    let (finished, done) = mpsc::channel();
    let theirs = Arc::clone(&shared);
    let spawned = std::thread::Builder::new().name("infr-sender".into()).spawn(move || {
        run(&cfg, &theirs);
        let _ = finished.send(());
    });
    if let Err(e) = spawned {
        // The agent goes on without it: records stay in the spool, which has a size.
        eprintln!("infr-agent: the sender could not be started: {e}");
    }
    Sender { shared, done }
}

fn wall_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The agent's certificate, kept current.
struct Papers<'a> {
    cfg: &'a SenderConfig,
    dir: &'a Path,
    current: Option<Identity>,
    /// What is wrong has been said, and need not be said again until it changes.
    said: bool,
    renew_wait: Duration,
    renew_after: Instant,
}

impl Papers<'_> {
    /// Makes sure there is a certificate the server will take, and renews one that is due.
    /// Returns a new client when the certificate changed, and whether anything can be sent.
    fn keep(&mut self, shared: &Shared) -> (Option<ureq::Agent>, bool) {
        let now = wall_s();
        let mut changed = None;
        if self.current.as_ref().is_none_or(|held| held.lapsed(now)) {
            // The operator may have enrolled the agent, for the first time or again, since the last look.
            match Identity::load(self.dir) {
                Ok(found) if !found.lapsed(now) => {
                    if self.said {
                        eprintln!("infr-agent: the agent has a certificate again, good until {} (seconds since 1970)", found.ends_s);
                    }
                    changed = Some(found.http(self.cfg.timeout));
                    shared.certificate_ends_s.store(found.ends_s, Ordering::Relaxed);
                    shared.lapsed.store(false, Ordering::Relaxed);
                    (self.current, self.said) = (Some(found), false);
                }
                found => {
                    shared.lapsed.store(true, Ordering::Relaxed);
                    if !self.said {
                        let again = format!("infr-agent enrol --server {} --token TOKEN --identity {}", self.cfg.server, self.dir.display());
                        match &found {
                            Ok(old) => eprintln!("infr-agent: this agent's certificate ran out at {} (seconds since 1970). Nothing is sent and records stay in the spool. Enrol it again with a new join token: {again}", old.ends_s),
                            Err(IdentityError::NotEnrolled) => eprintln!("infr-agent: this agent is not enrolled with a server. Nothing is sent and records stay in the spool. Enrol it: {again}"),
                            Err(e) => eprintln!("infr-agent: the agent's certificate cannot be used: {e}. Nothing is sent and records stay in the spool."),
                        }
                        self.said = true;
                    }
                    return (None, false);
                }
            }
        }
        if let Some(held) = self.current.as_ref().filter(|held| self.cfg.renews && held.renew_due(now) && Instant::now() >= self.renew_after) {
            match identity::renew(&self.cfg.server, self.dir, held, self.cfg.timeout) {
                Ok(renewed) => {
                    shared.renewals.fetch_add(1, Ordering::Relaxed);
                    shared.certificate_ends_s.store(renewed.ends_s, Ordering::Relaxed);
                    changed = Some(renewed.http(self.cfg.timeout));
                    (self.current, self.renew_wait) = (Some(renewed), self.cfg.retry_min);
                }
                Err(e) => {
                    // The current one still holds. It is asked again, less and less often, until it does not.
                    if shared.renew_failures.fetch_add(1, Ordering::Relaxed) == 0 || self.renew_wait >= self.cfg.retry_max {
                        eprintln!("infr-agent: the agent's certificate, good until {} (seconds since 1970), could not be renewed: {e}", held.ends_s);
                    }
                    self.renew_after = Instant::now() + spread(self.renew_wait);
                    self.renew_wait = (self.renew_wait * 2).min(self.cfg.retry_max);
                }
            }
        }
        (changed, true)
    }
}

fn run(cfg: &SenderConfig, shared: &Shared) {
    let mut http: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(cfg.timeout)).timeout_connect(Some(cfg.timeout.min(Duration::from_secs(10)))).max_redirects(0).build().into();
    let mut papers = cfg.identity.as_deref().map(|dir| Papers { cfg, dir, current: None, said: false, renew_wait: cfg.retry_min, renew_after: Instant::now() });
    let mut wait = cfg.retry_min;
    let mut failing = false;
    loop {
        let stop_by = shared.stop_by.lock().map_or(Some(Instant::now()), |guard| *guard);
        if stop_by.is_some_and(|by| Instant::now() >= by) {
            return;
        }
        if let Some(papers) = &mut papers {
            let (changed, usable) = papers.keep(shared);
            // A new certificate is a new client: connections made with the old one are not used again.
            if let Some(client) = changed {
                http = client;
            }
            if !usable {
                // Nothing can go. A stopping agent does not wait for an operator.
                if stop_by.is_some() {
                    return;
                }
                shared.rest(cfg.idle.max(cfg.retry_min));
                continue;
            }
        }
        // Another spool goes first. A stopping agent sends what it can of both.
        if stop_by.is_none() && cfg.defer_to.as_deref().is_some_and(|first| sealed(first).is_ok_and(|s| !s.is_empty())) {
            shared.rest(cfg.idle);
            continue;
        }
        let Some(segment) = sealed(&cfg.spool).ok().and_then(|segments| segments.into_iter().next()) else {
            // Nothing to send. When stopping, that is the end of it.
            if stop_by.is_some() {
                return;
            }
            shared.rest(cfg.idle);
            continue;
        };
        match send(&http, cfg, &segment) {
            Outcome::Acknowledged => {
                let _ = fs::remove_file(&segment.path);
                shared.segments.fetch_add(1, Ordering::Relaxed);
                shared.records.fetch_add(segment.count, Ordering::Relaxed);
                if failing {
                    eprintln!("infr-agent: the server is taking records again");
                }
                (wait, failing) = (cfg.retry_min, false);
            }
            Outcome::Gone => {}
            Outcome::Refused(why) => {
                eprintln!("infr-agent: the server will not take segment {}: {why}. It is set aside.", segment.path.display());
                set_aside(&cfg.spool, &segment);
                shared.refused.fetch_add(1, Ordering::Relaxed);
            }
            Outcome::NotNow(why) => {
                shared.failures.fetch_add(1, Ordering::Relaxed);
                // Said when it begins and when it ends, not once for each try.
                if !failing {
                    eprintln!("infr-agent: records are not reaching {}: {why}. They stay in the spool.", cfg.server);
                }
                failing = true;
                let by = shared.rest(spread(wait));
                if by.is_some_and(|by| Instant::now() >= by) {
                    return;
                }
                wait = (wait * 2).min(cfg.retry_max);
            }
        }
    }
}

/// Between half of `wait` and all of it, so that many agents refused together do not all come back together.
fn spread(wait: Duration) -> Duration {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    wait / 2 + wait.mul_f64(f64::from(nanos % 1_000) / 2_000.0)
}

/// Keeps one refused segment, the latest, under a name the spool and the sender both pass over.
fn set_aside(spool: &Path, segment: &Segment) {
    if let Ok(entries) = fs::read_dir(spool) {
        for old in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "refused")) {
            let _ = fs::remove_file(old);
        }
    }
    if fs::rename(&segment.path, segment.path.with_extension("refused")).is_err() {
        // It must not be met again as the oldest segment for ever.
        let _ = fs::remove_file(&segment.path);
    }
}

fn send(http: &ureq::Agent, cfg: &SenderConfig, segment: &Segment) -> Outcome {
    let file = match fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&segment.path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Outcome::Gone,
        // Out of descriptors, or the permissions: a trouble of this host, not of the records. Tried again.
        Err(e) => return Outcome::NotNow(format!("the segment cannot be opened: {e}")),
    };
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX_SEGMENT_BYTES) {
        return Outcome::Refused("it is not a file of a size the spool writes".into());
    }
    let mut lines = Vec::new();
    if let Err(e) = file.take(MAX_SEGMENT_BYTES).read_to_end(&mut lines) {
        return Outcome::NotNow(format!("reading the segment: {e}"));
    }
    let Ok(body) = zstd::encode_all(&lines[..], 3) else { return Outcome::NotNow("compressing the segment".into()) };
    let request = http.post(format!("{}/v1/batches", cfg.server));
    let request = match &cfg.stream {
        Some(stream) => request.header("x-infr-stream", stream),
        None => request,
    };
    let answer = request
        .header("content-type", "application/zstd")
        .header("x-infr-producer", cfg.producer.to_string())
        .header("x-infr-epoch", segment.epoch.to_string())
        .header("x-infr-first-seq", segment.first_seq.to_string())
        .header("x-infr-last-seq", segment.last_seq.to_string())
        .header("x-infr-count", segment.count.to_string())
        .send(&body[..]);
    let mut answer = match answer {
        Ok(answer) => answer,
        Err(e) => return Outcome::NotNow(e.to_string()),
    };
    let status = answer.status().as_u16();
    let text = answer.body_mut().with_config().limit(MAX_ANSWER_BYTES).read_to_string().unwrap_or_default();
    let said = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
    let why = || said.get("error").and_then(|e| e.as_str()).map_or(format!("status {status}"), |e| format!("status {status}: {e}"));
    match status {
        // Stored, the server says, through at least this segment's last record.
        200 if said.get("acked_through").and_then(|n| n.as_u64()).is_some_and(|through| through >= segment.last_seq) => Outcome::Acknowledged,
        200 => Outcome::NotNow("an answer that acknowledges less than was sent".into()),
        // The batch itself is wrong, and sending it again will not make it right.
        400 | 413 => Outcome::Refused(why()),
        // Who the agent is, or the server's own trouble: the records are good and are kept.
        _ => Outcome::NotNow(why()),
    }
}
