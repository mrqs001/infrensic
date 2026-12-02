//! `infr-agent observe`: scan the host on a timer and write version 2 records.
//!
//! It writes only inside its state directory. Without `--connections` it loads nothing into
//! the kernel. With it, it loads the two programs that report connections, which only read.
//! What it cannot see it says, in each scan's verdicts and in a coverage record.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use infr_model::v2::{CapState, Capability, Id128, ProducerInfo, Record, Scope};
use serde::Serialize;

use super::conns::{Kind, from_edge};
use super::ctnetlink;
use super::ledger::{Clock, Ledger};
use super::safe_dir::{ReadError, SafeDir};
use super::identity;
use super::sender::{self, Sender, SenderConfig, SenderStats};
use super::metrics::{Collector, Roots};
use super::samples::{SAMPLES_SPOOL, SampleStream};
use super::spool::{self, Limits, Spool};
use super::snapshot::{Budget, HostFacts, read_one, snapshot};
use super::stores::{StoreBudget, Stores};
use super::units;
use crate::discovery::ProcRoot;
use crate::output::Output;
use crate::resolve::{Chain, ConnKey, ConnectArgResolver, ConntrackResolver, PeerResolver};
use infr_bpf::conntrack::Conntrack;
use infr_bpf::edges::{EdgeEvent, Edges, parse_event};
use crate::selfstats;

/// The directory, inside the state directory, where records wait to be sent.
pub const SPOOL: &str = "spool";
const STATS: &str = "stats-v2.jsonl";
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
const STATS_EVERY: Duration = Duration::from_secs(10);
/// How long a stopping agent gives its sender to send what is left.
const STOP_GRACE: Duration = Duration::from_secs(5);
const MAX_UNIT_ENTRIES: usize = 10_000;
const MAX_CHECKPOINT_OBJECTS: usize = 100_000;
/// Events handled between two looks at the clock.
const MAX_EVENTS_PER_TURN: usize = 16_384;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

pub struct ObserveConfig {
    pub out: PathBuf,
    pub scan_interval: Duration,
    pub checkpoint_interval: Duration,
    pub exit_after: Option<Duration>,
    pub max_output_bytes: u64,
    /// Load the kernel programs that report connections.
    pub connections: bool,
    pub proc_root: PathBuf,
    /// Root of the host filesystem (normally `/`).
    pub host_root: PathBuf,
    /// Where to send the records. Without it they stay in the spool.
    pub server: Option<String>,
    /// Where the agent's key and certificate are. The producer is then the one enrolled there.
    pub identity: Option<PathBuf>,
    /// How often resource counters are read, after a scan. None: not at all.
    pub metrics_interval: Option<Duration>,
}

fn random_id() -> Result<Id128> {
    let mut bytes = [0u8; 16];
    // SAFETY: the buffer is 16 writable bytes.
    let n = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    anyhow::ensure!(n == 16, "the kernel gave no random bytes");
    Ok(Id128(u128::from_be_bytes(bytes)))
}

/// The identity of this installation: made the first time, and read from then on. Enrolment
/// with a server will issue it. Until then the agent issues its own.
pub fn producer_id(state_dir: &Path) -> Result<Id128> {
    let path = state_dir.join("producer-id");
    // Read through a handle on the directory: never through a link, never from anything
    // but a plain file, and never more than an ID takes.
    let dir = SafeDir::open(state_dir).with_context(|| format!("opening {}", state_dir.display()))?;
    match dir.read_small("producer-id", 64) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            if let Some(id) = (text.trim().len() == 32).then(|| u128::from_str_radix(text.trim(), 16).ok()).flatten() {
                return Ok(Id128(id));
            }
            // A file that holds no ID is what a crash between creating and writing leaves.
            // An empty one is replaced. Anything else is somebody's and is not touched.
            anyhow::ensure!(text.trim().is_empty(), "{} does not hold an ID", path.display());
        }
        Err(ReadError::NotFound) => {}
        Err(e) => anyhow::bail!("{} cannot be read: {e:?}", path.display()),
    }
    // Written whole under another name and then given its name, so it is never seen half written.
    let id = random_id()?;
    let temporary = state_dir.join(format!("producer-id.{:08x}", id.0 as u32));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&temporary).with_context(|| format!("creating {}", temporary.display()))?;
    writeln!(file, "{id}")?;
    file.sync_all()?;
    fs::rename(&temporary, &path).with_context(|| format!("naming {}", path.display()))?;
    Ok(id)
}

fn clock_ns(clock: libc::clockid_t) -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid timespec to write into.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn now() -> Clock {
    Clock { boot_ns: clock_ns(libc::CLOCK_BOOTTIME), wall_ns: clock_ns(libc::CLOCK_REALTIME) }
}

fn read_trimmed(path: &Path) -> Result<String> {
    Ok(fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?.trim().to_string())
}

#[derive(Serialize)]
struct Stats {
    wall_ns: u64,
    rss_kb: u64,
    cpu_ms_total: u64,
    scans: u64,
    last_scan_ms: u64,
    /// The longest scan since the agent started, not only among the ones a stats line happened to follow.
    max_scan_ms: u64,
    /// Scans in which some scope was not complete.
    incomplete_scans: u64,
    records: u64,
    objects: usize,
    output_dropped: u64,
    /// Connection events the kernel programs reported, and those the kernel had no room to report.
    events: u64,
    kernel_dropped: u64,
    open_connections: usize,
    forgotten_connections: u64,
    /// What the sender has had acknowledged, set aside as refused, and tried without success.
    sent_segments: u64,
    sent_records: u64,
    refused_segments: u64,
    send_failures: u64,
    /// The last second the agent's certificate is good for, and how renewing it has gone.
    certificate_ends_s: u64,
    certificate_renewals: u64,
    certificate_renew_failures: u64,
    /// The agent has no certificate the server takes. Nothing is being sent.
    not_enrolled: bool,
}

/// Where records go. Each call says whether it worked.
pub trait Sink {
    fn write(&mut self, record: &Record) -> bool;
    fn flush(&mut self) -> bool;
    /// Sequence numbers the sink took and has since had to give up, first and last. Given once.
    fn take_dropped(&mut self) -> Option<(u64, u64)> {
        None
    }
}

impl Sink for Output {
    fn write(&mut self, record: &Record) -> bool {
        Output::write(self, record)
    }

    fn flush(&mut self) -> bool {
        Output::flush(self)
    }
}

/// Writes records in the order of their sequence numbers, and turns what it could not write
/// into a gap the reader can see.
///
/// A sequence number is spent when the ledger makes a record, written or not. So once one
/// record of a batch is lost, the rest of the batch is given up too, and the gap record, which
/// takes the next number, covers exactly the numbers before it. Nothing is written out of order.
pub struct Writer<S: Sink> {
    pub out: S,
    pub written: u64,
    /// Sequence numbers spent and not written, first and last.
    lost: Option<(u64, u64)>,
    /// A gap has been written and a whole checkpoint has not followed it yet.
    pub recovering: bool,
}

impl<S: Sink> Writer<S> {
    pub fn new(out: S) -> Writer<S> {
        Writer { out, written: 0, lost: None, recovering: false }
    }

    fn lose(&mut self, from: u64, to: u64) {
        self.lost = Some(self.lost.map_or((from, to), |(first, last)| (first.min(from), last.max(to))));
        self.recovering = true;
    }

    /// Call before the ledger makes the next records: writes the gap for what was lost, if anything was.
    pub fn settle(&mut self, ledger: &mut Ledger, at: Clock) {
        // What the sink dropped for room is lost as surely as what it never took.
        if let Some((from, to)) = self.out.take_dropped() {
            self.lose(from, to);
        }
        let Some((from, to)) = self.lost else { return };
        let gap = ledger.gap(at, from, to);
        if self.out.write(&gap) && self.out.flush() {
            self.lost = None;
            self.written += 1;
        } else {
            // The gap record spent a number too, the one right after the range it covers.
            self.lose(from, gap.seq);
        }
    }

    /// Writes one batch, whole or not at all from its first failure on. Returns whether all of it was written.
    pub fn write(&mut self, records: &[Record]) -> bool {
        let (Some(first), Some(last)) = (records.first(), records.last()) else { return true };
        if self.lost.is_some() {
            // Still unable to say what was lost. These are lost with it.
            self.lose(first.seq, last.seq);
            return false;
        }
        for (n, record) in records.iter().enumerate() {
            if !self.out.write(record) {
                self.lose(record.seq, last.seq);
                self.written += n as u64;
                // What did go in is flushed, so the file holds a prefix of the batch and no more.
                if !self.out.flush() {
                    self.lose(first.seq, last.seq);
                    self.written -= n as u64;
                }
                return false;
            }
        }
        if !self.out.flush() {
            self.lose(first.seq, last.seq);
            return false;
        }
        self.written += records.len() as u64;
        true
    }

    pub fn has_lost(&self) -> bool {
        self.lost.is_some()
    }
}

/// The end of a run. The open segment is closed first, because closing it can drop the oldest
/// for room, and that has to be said in a gap record before the record that says the run has
/// stopped. Then the last segment is closed, so that the sender, or whoever reads the spool, has all of it.
pub fn finish(writer: &mut Writer<Spool>, ledger: &mut Ledger, at: Clock) {
    writer.out.seal();
    writer.settle(ledger, at);
    let record = ledger.stopped(at);
    writer.write(&[record]);
    if !writer.out.seal() {
        eprintln!("infr-agent: the last segment could not be closed. The next run closes it");
    }
}

pub fn observe(cfg: ObserveConfig) -> Result<()> {
    fs::create_dir_all(&cfg.out).with_context(|| format!("creating {}", cfg.out.display()))?;
    let state = cfg.out.canonicalize()?;
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }

    let root = ProcRoot(cfg.proc_root.clone());
    let host_netns = fs::read_link(cfg.proc_root.join("1/ns/net")).ok().and_then(|l| l.to_str()?.strip_prefix("net:[")?.strip_suffix(']')?.parse().ok()).context("reading the host's network namespace from PID 1")?;
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let facts = HostFacts { boot_id: read_trimmed(&cfg.proc_root.join("sys/kernel/random/boot_id"))?, ticks_per_second: if ticks > 0 { ticks as u64 } else { 100 }, host_netns };
    let under = |path: &str| cfg.host_root.join(path.trim_start_matches('/'));
    let stores = Stores { kubelet_logs: under("/var/log/containers"), kubelet_pods: under("/var/log/pods"), docker: under("/var/lib/docker/containers"), podman: under("/var/lib/containers/storage/overlay-containers") };
    let unit_dirs: Vec<PathBuf> = units::default_dirs().iter().map(|d| under(&d.to_string_lossy())).collect();

    let epoch = random_id()?;
    let producer = match &cfg.identity {
        Some(dir) => identity::producer_of(dir)?,
        None => producer_id(&state)?,
    };
    let mut ledger = Ledger::new(producer, epoch, &facts.boot_id);
    // One budget for both spools: samples may have an eighth of it, and give up their oldest
    // segments before a record is given up.
    let samples_budget = if cfg.metrics_interval.is_some() { cfg.max_output_bytes / 8 } else { 0 };
    let spool = Spool::open(&state.join(SPOOL), epoch, Limits { total_bytes: cfg.max_output_bytes - samples_budget, ..Limits::default() }).context("opening the spool")?;
    let spool = if cfg.metrics_interval.is_some() { spool.relieved_by(&state.join(SAMPLES_SPOOL)) } else { spool };
    let mut samples = match cfg.metrics_interval {
        Some(_) => Some(SampleStream::new(Spool::open(&state.join(SAMPLES_SPOOL), epoch, Limits { total_bytes: samples_budget, ..Limits::default() }).context("opening the samples spool")?, producer, epoch, &facts.boot_id)),
        None => None,
    };
    if cfg.identity.is_some() {
        // What this state directory held before the agent was enrolled is another producer's.
        let aside = state.join("spool-other-producer");
        for dir in [SPOOL, SAMPLES_SPOOL] {
            match spool::set_aside_other_producers(&state.join(dir), producer, &aside) {
                Ok(0) => {}
                Ok(n) => eprintln!("infr-agent: {n} segments in {dir} are another producer's, written before this agent was enrolled. They are not sent and are kept in {}", aside.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("infr-agent: {dir} could not be checked for another producer's segments: {e}"),
            }
        }
    }
    let mut writer = Writer::new(spool);
    // The sender has the directory and nothing else of the scan loop's.
    let mut sender = cfg.server.as_ref().map(|server| sender::start(SenderConfig { identity: cfg.identity.clone(), ..SenderConfig::new(server, &state.join(SPOOL), producer) }));
    // Samples go when no closed segment of records waits, and never renew the certificate.
    let mut samples_sender = cfg.server.as_ref().filter(|_| samples.is_some()).map(|server| {
        sender::start(SenderConfig { identity: cfg.identity.clone(), stream: Some("samples".into()), defer_to: Some(state.join(SPOOL)), renews: false, ..SenderConfig::new(server, &state.join(SAMPLES_SPOOL), producer) })
    });
    // SAFETY: sysconf has no preconditions.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let roots = Roots { proc: cfg.proc_root.clone(), host: cfg.host_root.clone(), ticks_per_second: facts.ticks_per_second, page_size: if page_size > 0 { page_size as u64 } else { 4096 } };
    let mut collector = Collector::new();
    let mut next_tick = Instant::now();
    let mut stats_out = Output::open_named(&state, STATS, 4 << 20).ok();
    let info = ProducerInfo {
        machine_id: read_trimmed(&under("/etc/machine-id")).unwrap_or_default(),
        hostname: read_trimmed(&cfg.proc_root.join("sys/kernel/hostname")).unwrap_or_default(),
        kernel: read_trimmed(&cfg.proc_root.join("sys/kernel/osrelease")).unwrap_or_default(),
        agent_version: infr_model::VERSION.to_string(),
    };
    let first = ledger.producer(now(), info);
    writer.write(&[first]);

    // The kernel side, when asked for. Each part that is missing is said in coverage, and the
    // agent goes on with what it has.
    let mut kernel_caps: Vec<Capability> = Vec::new();
    let cap = |name: &str, state: CapState, reason: Option<String>| Capability { name: name.to_string(), state, reason };
    let (mut edges, mut conntrack) = (None, None);
    let mut resolvers: Vec<Box<dyn PeerResolver>> = vec![Box::new(ConnectArgResolver)];
    if cfg.connections {
        match Edges::load() {
            Ok(e) => edges = Some(e),
            Err(e) => kernel_caps.push(cap("connections", CapState::Degraded, Some(format!("the connection programs did not load: {e:#}")))),
        }
        match Conntrack::load() {
            Ok(probe) => {
                let probe = Rc::new(probe);
                resolvers.push(Box::new(ConntrackResolver { probe: Rc::clone(&probe), host_netns: host_netns as u32 }));
                conntrack = Some(probe);
                kernel_caps.push(cap("translations:live", CapState::Ok, None));
            }
            // Expected on a host that rewrites no addresses: the tracker is not loaded at all.
            // Where it is loaded and the program still could not attach, that is a fault.
            Err(e) => kernel_caps.push(cap("translations:live", if under("/sys/module/nf_conntrack").exists() { CapState::Degraded } else { CapState::Absent }, Some(format!("{e:#}")))),
        }
        match ctnetlink::dump(&under("/sys")) {
            Ok(flows) => {
                ledger.startup_translations(flows);
                kernel_caps.push(cap("translations:at-start", CapState::Ok, None));
            }
            Err(ctnetlink::Unavailable::ModuleNotLoaded) => kernel_caps.push(cap("translations:at-start", CapState::Absent, Some("nf_conntrack_netlink is not loaded, and the agent loads no modules".into()))),
            Err(e) => kernel_caps.push(cap("translations:at-start", CapState::Degraded, Some(format!("the tracker's table could not be read: {e:?}")))),
        }
    } else {
        kernel_caps.push(cap("connections", CapState::Absent, Some("this run loads no kernel programs".into())));
    }
    // Whether resource counters are read at all: a host with none is told from one whose reading failed.
    kernel_caps.push(match cfg.metrics_interval {
        Some(every) => cap("metrics", CapState::Ok, Some(format!("every {} s", every.as_secs()))),
        None => cap("metrics", CapState::Absent, Some("metrics are off in this run (--metrics-interval-s 0)".into())),
    });
    let chain = Chain(resolvers);
    let queue: Rc<RefCell<Vec<EdgeEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rings = infr_bpf::RingBufferBuilder::new();
    if let Some(e) = &edges {
        let sink = Rc::clone(&queue);
        rings
            .add(e.events_map(), move |raw: &[u8]| {
                sink.borrow_mut().extend(parse_event(raw));
                0
            })
            .context("registering the connection ring buffer")?;
    }
    let reader = if edges.is_some() { Some(rings.build().context("building the connection ring buffer reader")?) } else { None };
    let events = std::cell::Cell::new(0u64);
    let undescribed: RefCell<std::collections::BTreeMap<infr_model::v2::ProcessKey, u8>> = RefCell::new(std::collections::BTreeMap::new());
    // Takes what the kernel has reported so far into the ledger and the file, each event at its own time.
    let drain = |ledger: &mut Ledger, writer: &mut Writer<Spool>| {
        let Some(reader) = &reader else { return };
        // Everything the kernel has reported, not only the first batch: a close left waiting
        // behind other events would be taken for a connection that vanished. Bounded, so a
        // flood cannot hold the loop for ever.
        for _ in 0..64 {
            if reader.consume_raw_n(MAX_EVENTS_PER_TURN) < MAX_EVENTS_PER_TURN as i32 {
                break;
            }
        }
        let taken: Vec<EdgeEvent> = std::mem::take(&mut *queue.borrow_mut());
        // What could not be written is declared before any new record is made, so that
        // sequence numbers are spent in the order they are written.
        writer.settle(ledger, now());
        // Processes an earlier event named and that could not be read then: a few more tries.
        let waiting = std::mem::take(&mut *undescribed.borrow_mut());
        let mut late = Vec::new();
        for (key, tries) in waiting {
            if ledger.knows_process(&key) {
                continue;
            }
            match read_one(&root, key.pid, &facts, &Budget::default()).filter(|state| state.key == key) {
                Some(state) => late.extend(ledger.see_process(state, now())),
                None if tries > 1 => {
                    undescribed.borrow_mut().insert(key, tries - 1);
                }
                None => {}
            }
        }
        if !late.is_empty() {
            writer.write(&late);
        }
        if taken.is_empty() {
            return;
        }
        // The kernel stamps events on its monotonic clock. Records carry the boot clock and the wall clock.
        let boot_minus_mono = clock_ns(libc::CLOCK_BOOTTIME) as i128 - clock_ns(libc::CLOCK_MONOTONIC) as i128;
        let wall_minus_boot = clock_ns(libc::CLOCK_REALTIME) as i128 - clock_ns(libc::CLOCK_BOOTTIME) as i128;
        let mut batch = Vec::new();
        for e in &taken {
            events.set(events.get() + 1);
            let Some((mut conn, at_mono)) = from_edge(e, &facts) else { continue };
            // A process no scan has described yet is read now. It may be gone by the next scan.
            // One caught in the middle of starting its program is tried again at the next turn.
            // Each process is tried once per turn, however many events name it.
            if let Some(key) = conn.process.as_ref().filter(|key| conn.kind != Kind::Closed && !ledger.knows_process(key) && !undescribed.borrow().contains_key(key)) {
                match read_one(&root, key.pid, &facts, &Budget::default()).filter(|state| &state.key == key) {
                    Some(state) => batch.extend(ledger.see_process(state, now())),
                    None if undescribed.borrow().len() < 1_000 => {
                        undescribed.borrow_mut().insert(key.clone(), 3);
                    }
                    None => {}
                }
            }
            if conn.kind == Kind::Opened {
                // Two sources that name different backends for these addresses mean the
                // addresses were used twice in quick succession. Neither is believed.
                let (found, conflict) = chain.resolve(&ConnKey { netns: e.netns, local: conn.local, remote: conn.peer, requested: conn.requested });
                conn.backend = found.filter(|_| !conflict).map(|r| r.backend).filter(|backend| *backend != conn.peer);
            }
            let boot_ns = (i128::from(at_mono) + boot_minus_mono).max(0) as u64;
            batch.extend(ledger.conn(conn, Clock { boot_ns, wall_ns: (i128::from(boot_ns) + wall_minus_boot).max(0) as u64 }));
        }
        writer.write(&batch);
    };

    let started = Instant::now();
    let (mut scans, mut last_scan_ms, mut max_scan_ms, mut incomplete_scans) = (0u64, 0u64, 0u64, 0u64);
    let mut last_coverage: Vec<Capability> = Vec::new();
    // The first scan is due at once.
    let mut next_scan = Instant::now();
    let (mut last_heartbeat, mut last_checkpoint, mut last_stats) = (Instant::now(), Instant::now(), Instant::now());
    let kernel_dropped = || edges.as_ref().map_or(0, Edges::kernel_dropped);
    let stats = |scans: u64, last_scan_ms: u64, max_scan_ms: u64, incomplete_scans: u64, written: u64, ledger: &Ledger, dropped: u64, events: u64, sent: SenderStats| Stats {
        wall_ns: clock_ns(libc::CLOCK_REALTIME),
        rss_kb: selfstats::rss_kb(),
        cpu_ms_total: selfstats::cpu_ms(),
        scans,
        last_scan_ms,
        max_scan_ms,
        incomplete_scans,
        records: written,
        objects: ledger.known(),
        output_dropped: dropped,
        events,
        kernel_dropped: kernel_dropped(),
        open_connections: ledger.open_connections(),
        forgotten_connections: ledger.forgotten_connections(),
        sent_segments: sent.segments,
        sent_records: sent.records,
        refused_segments: sent.refused,
        send_failures: sent.failures,
        certificate_ends_s: sent.certificate_ends_s,
        certificate_renewals: sent.renewals,
        certificate_renew_failures: sent.renew_failures,
        not_enrolled: sent.lapsed,
    };

    while !STOP.load(Ordering::Relaxed) && cfg.exit_after.is_none_or(|d| started.elapsed() < d) {
        if Instant::now() >= next_scan {
            next_scan = Instant::now() + cfg.scan_interval;
            let began = Instant::now();
            // Every close the kernel has already reported is taken first, and again after the
            // tables are read, so a connection that closed in sight is never taken for one that vanished.
            drain(&mut ledger, &mut writer);
            let mut snap = snapshot(&root, &facts, &Budget::default(), &|| clock_ns(libc::CLOCK_BOOTTIME));
            let found = stores.scan(&StoreBudget::default());
            let socket_units = units::socket_units(&unit_dirs, MAX_UNIT_ENTRIES);
            // The scan is over when the last thing it carries has been read, not when /proc was.
            snap.ended_boot_ns = clock_ns(libc::CLOCK_BOOTTIME).max(snap.ended_boot_ns);
            drain(&mut ledger, &mut writer);

            // What the agent can and cannot see, said again whenever it changes.
            let described: BTreeSet<&str> = found.containers.iter().map(|c| c.key.id.as_str()).collect();
            // A process under a pod the kubelet names is accounted for, whichever container it is in.
            let pods: BTreeSet<&str> = found.pods.iter().map(|p| p.key.uid.as_str()).collect();
            let in_known_pod = |cgroup: &str| infr_model::v2::pod_uid_of(cgroup).is_some_and(|uid| pods.contains(uid.as_str()));
            let undescribed: BTreeSet<&str> = snap.processes.iter().filter(|p| !in_known_pod(&p.cgroup)).filter_map(|p| p.container_id.as_deref()).filter(|id| !described.contains(id)).collect();
            // A source that is there and was not read whole this scan is degraded, with the scan's own reason.
            let verdict = |scope: &Scope| snap.scopes.iter().chain(&found.scopes).find(|s| &s.scope == scope).cloned();
            let of = |name: &str, scope: Scope| match verdict(&scope) {
                Some(v) if !v.complete => Capability { name: name.to_string(), state: CapState::Degraded, reason: v.reason },
                _ => Capability { name: name.to_string(), state: CapState::Ok, reason: None },
            };
            let store = |name: &str, path: &Path| {
                let path = path.to_string_lossy().into_owned();
                if found.absent.contains(&path) {
                    return Capability { name: format!("containers:{name}"), state: CapState::Absent, reason: Some(format!("{path} is not on this host")) };
                }
                of(&format!("containers:{name}"), Scope::Containers { store: path })
            };
            let sockets_short = snap.scopes.iter().filter(|s| matches!(s.scope, Scope::Sockets { .. }) && !s.complete).count();
            let mut coverage = vec![
                of("processes", Scope::Processes),
                of("open-files", Scope::OpenFiles),
                Capability { name: "listening-sockets".into(), state: if sockets_short == 0 { CapState::Ok } else { CapState::Degraded }, reason: (sockets_short > 0).then(|| format!("{sockets_short} network namespaces could not be read whole")) },
                store("kubelet", &stores.kubelet_logs),
                store("docker", &stores.docker),
                store("podman", &stores.podman),
            ];
            coverage.extend(kernel_caps.iter().cloned());
            if edges.is_some() {
                // Attached, and short of what it should have seen if the kernel had no room
                // for an event or the agent's own table of open connections overflowed.
                let missed: u64 = edges.as_ref().map_or(0, |e| e.missed().iter().map(|(_, n)| n).sum());
                let (lost, forgot) = (kernel_dropped(), ledger.forgotten_connections());
                let reason = match (lost, forgot, missed) {
                    (0, 0, 0) => None,
                    _ => Some(format!("{lost} events lost in the kernel, {missed} runs of a kernel program missed, {forgot} open connections forgotten")),
                };
                coverage.push(cap("connections", if reason.is_none() { CapState::Ok } else { CapState::Degraded }, reason));
            }
            if !socket_units.1.complete {
                coverage.push(Capability { name: "socket-units".into(), state: CapState::Degraded, reason: socket_units.1.reason.clone() });
            }
            if !undescribed.is_empty() {
                // Evidence that a store should be there and is not: a moved data directory, or a runtime this agent does not read.
                coverage.push(Capability { name: "containers".into(), state: CapState::ExpectedMissing, reason: Some(format!("{} containers have processes and no description", undescribed.len())) });
            }
            writer.settle(&mut ledger, now());
            // After a loss the reader may not have the last statement of coverage, so it is made again.
            if coverage != last_coverage || writer.recovering {
                let record = ledger.coverage(now(), coverage.clone());
                if writer.write(&[record]) {
                    last_coverage = coverage;
                }
            }

            writer.settle(&mut ledger, now());
            let records = ledger.scan(&snap, &found, &socket_units, now());
            let whole = records.last().is_some_and(|r| matches!(&r.body, infr_model::v2::Body::Scan(s) if s.scopes.iter().all(|v| v.complete)));
            incomplete_scans += u64::from(!whole);
            writer.write(&records);
            // After a gap, and every so often, everything is restated so that a reader can settle
            // what it missed. A checkpoint that was not written whole is owed again.
            writer.settle(&mut ledger, now());
            if !writer.has_lost() && (writer.recovering || last_checkpoint.elapsed() >= cfg.checkpoint_interval) {
                let records = ledger.checkpoint(now(), MAX_CHECKPOINT_OBJECTS);
                let whole = records.last().is_some_and(|r| matches!(&r.body, infr_model::v2::Body::CheckpointEnd(end) if !end.truncated));
                if writer.write(&records) {
                    // A checkpoint that says it was cut short settles nothing, so one is still owed.
                    writer.recovering = !whole;
                    last_checkpoint = Instant::now();
                }
            }
            // Resource counters, at most once a scan, with this scan's processes.
            if let (Some(stream), Some(every)) = (&mut samples, cfg.metrics_interval)
                && Instant::now() >= next_tick
            {
                let late_s = Instant::now().saturating_duration_since(next_tick).as_secs_f64();
                let reading = collector.read(&roots, &snap.processes);
                stream.tick(now(), reading, every.as_secs(), late_s);
                next_tick = (next_tick + every).max(Instant::now());
            }
            scans += 1;
            last_scan_ms = began.elapsed().as_millis() as u64;
            max_scan_ms = max_scan_ms.max(last_scan_ms);
        }
        if last_heartbeat.elapsed() >= HEARTBEAT_EVERY {
            last_heartbeat = Instant::now();
            writer.settle(&mut ledger, now());
            let record = ledger.heartbeat(now());
            writer.write(&[record]);
        }
        if last_stats.elapsed() >= STATS_EVERY
            && let Some(out) = &mut stats_out
        {
            last_stats = Instant::now();
            out.write(&stats(scans, last_scan_ms, max_scan_ms, incomplete_scans, writer.written, &ledger, writer.out.dropped_records(), events.get(), sender.as_ref().map(Sender::stats).unwrap_or_default()));
            out.flush();
        }
        match &reader {
            // Wait for events without reading them, so scans and a stop request get their turn under any load.
            Some(reader) => {
                let mut waiter = libc::pollfd { fd: reader.epoll_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd. An interrupted wait just ends early.
                unsafe { libc::poll(&mut waiter, 1, 100) };
                drain(&mut ledger, &mut writer);
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    // What the kernel had already delivered is not thrown away by a clean stop.
    drain(&mut ledger, &mut writer);

    finish(&mut writer, &mut ledger, now());
    if let Some(stream) = &mut samples {
        stream.spool.seal();
    }
    // What is closed and unsent gets a few seconds. What does not go stays for the next run.
    let sent = sender.take().map(|sender| sender.stop(STOP_GRACE)).unwrap_or_default();
    if let Some(s) = samples_sender.take() {
        s.stop(STOP_GRACE);
    }
    if let Some(out) = &mut stats_out {
        out.write(&stats(scans, last_scan_ms, max_scan_ms, incomplete_scans, writer.written, &ledger, writer.out.dropped_records(), events.get(), sent));
        out.flush();
    }
    let _ = &conntrack;
    eprintln!("infr-agent observe exit: scans={scans} records={} objects={} events={} kernel_dropped={} output_dropped={}", writer.written, ledger.known(), events.get(), kernel_dropped(), writer.out.dropped_records());
    Ok(())
}
