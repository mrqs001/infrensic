//! The agent's main loop.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use infr_bpf::edges::{Edges, parse_event};
use infr_bpf::obi::Obi;
use infr_bpf::conntrack::Conntrack;
use infr_model::{AgentStats, ConnEvent, ConnRecord, EntityId, EntityKind, Record, RequestRecord, Role, host_key, instance_key};

use crate::conn_table::ConnTable;
use crate::discovery::{HostIdent, ProcRoot, describe, describe_from_kernel, read_proc, scan};
use crate::edges::{Clock, Converter};
use crate::existing::{Hold, existing_connections};
use crate::l7;
use crate::output::{Output, STATS_FILE_NAME, dir_inside, write_new_file};
use crate::proc_cache::ProcCache;
use crate::resolve::{Chain, ConnKey, ConnectArgResolver, ConntrackResolver, PeerResolver, SeedResolver};
use crate::selfstats;

const STATS_EVERY: Duration = Duration::from_secs(10);
const CLOCK_EVERY: Duration = Duration::from_secs(60);
const MAX_KNOWN_PROCESSES: usize = 200_000;
const MAX_RAW_DUMPS: u64 = 10_000;
/// Pre-existing connections held for a NAT lookup: how many, and for how many scans.
const HOLD_CAPACITY: usize = 4096;
const HOLD_ATTEMPTS: u8 = 3;
const MAX_UNDECODED_KEPT: u64 = 50;
/// Events handled between two looks at the clock.
const MAX_EVENTS_PER_TURN: usize = 16_384;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

pub struct RunConfig {
    pub out: PathBuf,
    pub scope: String,
    pub scan_interval: Duration,
    pub exit_after: Option<Duration>,
    pub max_output_bytes: u64,
    pub l7: bool,
    pub dump_raw: Option<PathBuf>,
}

struct Agent {
    root: ProcRoot,
    conv: Converter,
    out: Output,
    /// A second, small file that holds only the agent's stats.
    stats_out: Option<Output>,
    table: ConnTable,
    /// Process incarnations already described, and the start time of each PID last seen, for
    /// events that carry a PID and nothing else.
    procs: ProcCache,
    resolvers: Chain,
    /// The startup seed, kept so it can be read again while connections are held.
    seed: Option<Rc<SeedResolver>>,
    hold: Hold,
    events_seen: u64,
    resolve_conflicts: u64,
    l7_decode_errors: u64,
    /// The state directory. The first few undecodable events are kept in `undecoded` under it,
    /// so a decoder gap can be studied.
    state_dir: PathBuf,
}

impl Agent {
    /// Writes a service record for a process the first time it is seen.
    fn ensure_described(&mut self, pid: u32, start_ticks: u64, netns: u32, comm: &str) {
        if !self.procs.note(pid, start_ticks) {
            return;
        }
        let now = Clock::now_unix_ns();
        // The PID may already belong to a different process, so the start time has to match.
        let record = match describe(&self.root, &self.conv.host, pid, now) {
            Ok(r) if r.start_ticks == start_ticks => r,
            _ => describe_from_kernel(&self.conv.host, pid, start_ticks, netns, comm, now),
        };
        self.out.write(&Record::Service(record));
    }

    /// Fills in the real backend of a client connection. The client `Open` is emitted when the
    /// handshake completes, so the connection tracker has already confirmed the flow by now.
    /// Returns whether a backend was found.
    fn resolve(&mut self, record: &mut ConnRecord) -> bool {
        if record.role != Role::Client || record.event == ConnEvent::Close {
            return false;
        }
        let key = ConnKey { netns: record.netns, local: record.local, remote: record.remote, requested: record.requested };
        let (resolution, conflict) = self.resolvers.resolve(&key);
        if conflict {
            self.resolve_conflicts += 1;
        }
        match resolution {
            Some(r) => {
                record.resolved = Some(r.backend);
                record.resolved_by = Some(r.by);
                true
            }
            None => false,
        }
    }

    /// Gives held connections another lookup against a freshly read conntrack table.
    fn retry_held(&mut self) {
        if self.hold.is_empty() {
            return;
        }
        if let Some(seed) = &self.seed {
            seed.refresh();
        }
        let mut hold = std::mem::replace(&mut self.hold, Hold::new(0, 0));
        let ready = hold.retry(|r| self.resolve(r));
        self.hold = hold;
        for conn in ready {
            self.out.write(&Record::Conn(conn));
        }
    }

    fn release_held(&mut self) {
        for conn in self.hold.drain() {
            self.out.write(&Record::Conn(conn));
        }
    }

    fn on_edge(&mut self, raw: &[u8]) {
        self.events_seen += 1;
        let Some(event) = parse_event(raw) else { return };
        let Some(mut record) = self.conv.conn_record(&event) else { return };
        self.resolve(&mut record);
        if record.event != ConnEvent::Close {
            self.ensure_described(event.pid, Converter::start_ticks(&event), event.netns, &record.comm);
        }
        if self.table.observe(&record) {
            self.out.write(&Record::Conn(record));
        }
    }

    /// Turns one raw OBI event into a request record, when it is a protocol with a decoder.
    fn on_l7(&mut self, raw: &[u8]) {
        let (proto, d) = match l7::decode(raw) {
            Ok(Some(decoded)) => decoded,
            Ok(None) => return,
            Err(_) => {
                self.l7_decode_errors += 1;
                if self.l7_decode_errors <= MAX_UNDECODED_KEPT {
                    if let Ok(dir) = dir_inside(&self.state_dir, "undecoded") {
                        let _ = write_new_file(&dir, &format!("{:03}.bin", self.l7_decode_errors), raw);
                    }
                }
                return;
            }
        };
        // The event names a PID. The instance also needs the start time, read once per process.
        let start_ticks = match self.procs.start_of(d.pid) {
            Some(t) => t,
            None => match read_proc(&self.root, d.pid) {
                Ok(p) => {
                    self.ensure_described(p.pid, p.start_ticks, p.netns, &p.comm);
                    p.start_ticks
                }
                Err(_) => 0, // the process is gone and no connection event described it
            },
        };
        let host = &self.conv.host;
        let record = RequestRecord {
            ts_ns: self.conv.clock.to_unix_ns(d.start_mono_ns),
            host: EntityId::from_key(EntityKind::Host, &host_key(&host.machine_id)),
            instance: EntityId::from_key(EntityKind::Instance, &instance_key(&host.machine_id, &host.boot_id, d.pid, start_ticks)),
            pid: d.pid,
            role: d.role,
            proto,
            local: d.local,
            remote: d.remote,
            method: d.method,
            target: d.target,
            status: d.status,
            duration_ns: d.duration_ns,
        };
        self.out.write(&Record::Request(record));
    }

    fn scan_listeners(&mut self) {
        for service in scan(&self.root, &self.conv.host, Clock::now_unix_ns()).services {
            self.procs.note(service.pid, service.start_ticks);
            self.out.write(&Record::Service(service));
        }
    }

    /// Reads established connections from `/proc`. With `prune`, connections that are gone are forgotten.
    fn poll_existing(&mut self, prune: bool) {
        let (services, conns) = existing_connections(&self.root, &self.conv.host, Clock::now_unix_ns());
        if prune {
            self.table.retain_polled(&conns);
        }
        for service in services {
            if self.procs.note(service.pid, service.start_ticks) {
                self.out.write(&Record::Service(service));
            }
        }
        for mut conn in conns {
            if !self.table.observe(&conn) {
                continue;
            }
            // An unresolved client connection may still be a translated one: the tracker's table is
            // read again over the next scans before the record is written.
            let wait = !self.resolve(&mut conn) && conn.role == Role::Client && self.seed.is_some();
            let ready = if wait { self.hold.push(conn) } else { Some(conn) };
            if let Some(conn) = ready {
                self.out.write(&Record::Conn(conn));
            }
        }
    }
}

fn read_trimmed(path: &str) -> Result<String> {
    Ok(fs::read_to_string(path).with_context(|| format!("reading {path}"))?.trim().to_string())
}

fn random_u64() -> u64 {
    let mut bytes = [0u8; 8];
    if let Ok(data) = fs::read("/proc/sys/kernel/random/uuid") {
        for (i, b) in data.iter().enumerate() {
            bytes[i % 8] ^= b.wrapping_mul(31).wrapping_add(i as u8);
        }
    }
    u64::from_ne_bytes(bytes) ^ Clock::now_unix_ns()
}

/// Creates the raw dump directory, but only once it is known to lie inside the state directory.
/// Nothing is created for a path that is refused.
pub fn checked_dump_dir(state_dir: &std::path::Path, dump: &std::path::Path) -> Result<PathBuf> {
    use std::path::Component;
    let state_dir = state_dir.canonicalize().with_context(|| format!("resolving {}", state_dir.display()))?;
    let refuse = || anyhow::anyhow!("--dump-raw-events must be inside the state directory {}", state_dir.display());
    let dump = if dump.is_absolute() { dump.to_path_buf() } else { std::env::current_dir()?.join(dump) };
    if dump.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(refuse());
    }
    // Resolve the part of the path that already exists, so a symlink cannot lead out, and keep the
    // rest as written. It holds no `..`, so it cannot climb back out either.
    let mut existing = dump.clone();
    let mut rest = Vec::new();
    while !existing.exists() {
        match (existing.file_name().map(|n| n.to_os_string()), existing.parent().map(|p| p.to_path_buf())) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return Err(refuse()),
        }
    }
    let mut resolved = existing.canonicalize().with_context(|| format!("resolving {}", existing.display()))?;
    resolved.extend(rest.iter().rev());
    if !resolved.starts_with(&state_dir) {
        return Err(refuse());
    }
    fs::create_dir_all(&resolved).with_context(|| format!("creating {}", resolved.display()))?;
    Ok(resolved)
}

pub fn run(cfg: RunConfig) -> Result<()> {
    fs::create_dir_all(&cfg.out).with_context(|| format!("creating {}", cfg.out.display()))?;
    let out_dir = cfg.out.canonicalize()?;
    let dump_dir = match &cfg.dump_raw {
        Some(dir) => Some(checked_dump_dir(&out_dir, dir)?),
        None => None,
    };

    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }

    let host = HostIdent {
        machine_id: read_trimmed("/etc/machine-id")?,
        boot_id: read_trimmed("/proc/sys/kernel/random/boot_id")?,
        scope: cfg.scope.clone(),
    };
    let agent = Rc::new(RefCell::new(Agent {
        root: ProcRoot("/proc".into()),
        conv: Converter { host, clock: Clock::sample(), salt: random_u64() },
        out: Output::open(&out_dir, cfg.max_output_bytes).context("opening the record file")?,
        // 4 MB holds about three days of stats at one every 10 seconds.
        stats_out: Output::open_named(&out_dir, STATS_FILE_NAME, 4 << 20).ok(),
        table: ConnTable::default(),
        procs: ProcCache::new(MAX_KNOWN_PROCESSES),
        resolvers: Chain(Vec::new()),
        seed: None,
        hold: Hold::new(HOLD_CAPACITY, HOLD_ATTEMPTS),
        events_seen: 0,
        resolve_conflicts: 0,
        l7_decode_errors: 0,
        state_dir: out_dir.clone(),
    }));

    let mut degraded = Vec::new();
    let mut probes = Vec::new();

    // NAT resolution, most direct evidence first.
    let mut resolvers: Vec<Box<dyn PeerResolver>> = vec![Box::new(ConnectArgResolver)];
    let mut conntrack = None;
    if std::env::var_os("INFR_NO_BPF").is_none() {
        match Conntrack::load() {
            Ok(probe) => {
                let probe = Rc::new(probe);
                conntrack = Some(Rc::clone(&probe));
                probes.push("kprobe/__nf_conntrack_confirm".to_string());
                let host_netns = fs::read_link("/proc/self/ns/net")
                    .ok()
                    .and_then(|l| l.to_string_lossy().trim_start_matches("net:[").trim_end_matches(']').parse().ok())
                    .unwrap_or(0);
                resolvers.push(Box::new(ConntrackResolver { probe, host_netns }));
            }
            // Expected on a host that does no NAT: the connection tracker is simply not loaded.
            Err(e) => degraded.push(format!("conntrack: {e:#}")),
        }
    }
    match SeedResolver::from_proc() {
        Some(seed) => {
            let seed = Rc::new(seed);
            resolvers.push(Box::new(Rc::clone(&seed)));
            agent.borrow_mut().seed = Some(seed);
        }
        None => degraded.push("conntrack-seed: unavailable".to_string()),
    }
    agent.borrow_mut().resolvers = Chain(resolvers);

    let edges = if std::env::var_os("INFR_NO_BPF").is_some() {
        degraded.push("edges: disabled by INFR_NO_BPF".to_string());
        None
    } else {
        match Edges::load() {
            Ok(e) => {
                probes.extend(e.attached.iter().cloned());
                Some(e)
            }
            Err(e) => {
                degraded.push(format!("edges: {e:#}"));
                None
            }
        }
    };
    let l7_raw = Rc::new(RefCell::new(0u64));
    let obi = if cfg.l7 {
        match Obi::load() {
            Ok(o) => {
                probes.extend(o.report.attached.iter().map(|a| format!("obi:{a}")));
                Some(o)
            }
            Err(e) => {
                degraded.push(format!("l7: {e:#}"));
                None
            }
        }
    } else {
        None
    };
    // One reader per ring buffer, waited on together, so a quiet buffer never delays a busy one.
    // They are separate readers because a bounded read of a shared one always starts at its
    // first buffer, and a flood there would starve the second.
    let (mut rings, mut l7_rings) = (infr_bpf::RingBufferBuilder::new(), infr_bpf::RingBufferBuilder::new());
    if let Some(e) = &edges {
        let sink = Rc::clone(&agent);
        rings
            .add(e.events_map(), move |raw: &[u8]| {
                sink.borrow_mut().on_edge(raw);
                0
            })
            .context("registering the edge ring buffer")?;
    }
    if let Some(o) = &obi {
        let count = Rc::clone(&l7_raw);
        let dump = dump_dir.clone();
        let sink = Rc::clone(&agent);
        l7_rings
            .add(o.events_map(), move |raw: &[u8]| {
                sink.borrow_mut().on_l7(raw);
                let mut n = count.borrow_mut();
                *n += 1;
                if let Some(dir) = &dump
                    && *n <= MAX_RAW_DUMPS
                {
                    let kind = raw.first().copied().unwrap_or(0);
                    let _ = write_new_file(dir, &format!("{:06}-type{kind}.bin", *n), raw);
                }
                0
            })
            .context("registering OBI's event ring buffer")?;
    }
    let mut readers = Vec::new();
    if edges.is_some() {
        readers.push(rings.build().context("building the edge ring buffer reader")?);
    }
    if obi.is_some() {
        readers.push(l7_rings.build().context("building the request ring buffer reader")?);
    }

    // What already exists, before any new event is handled.
    agent.borrow_mut().scan_listeners();
    agent.borrow_mut().poll_existing(false);

    let write_stats = |agent: &Rc<RefCell<Agent>>| {
        let mut a = agent.borrow_mut();
        let mut missed = edges.as_ref().map_or_else(Vec::new, Edges::missed);
        missed.extend(conntrack.as_ref().map_or_else(Vec::new, |c| c.missed()));
        missed.extend(obi.as_ref().map_or_else(Vec::new, Obi::missed).into_iter().map(|(name, n)| (format!("obi:{name}"), n)));
        let stats = AgentStats {
            ts_ns: Clock::now_unix_ns(),
            rss_kb: selfstats::rss_kb(),
            cpu_ms_total: selfstats::cpu_ms(),
            bpf_map_bytes: selfstats::bpf_map_bytes(),
            events_seen: a.events_seen,
            l7_raw_events: *l7_raw.borrow(),
            kernel_dropped: edges.as_ref().map_or(0, Edges::kernel_dropped) + obi.as_ref().map_or(0, Obi::kernel_dropped),
            queue_dropped: 0,
            output_dropped: a.out.dropped(),
            resolve_conflicts: a.resolve_conflicts,
            probes_attached: probes.clone(),
            degraded: {
                let mut d = degraded.clone();
                if a.l7_decode_errors > 0 {
                    d.push(format!("l7: {} events could not be decoded", a.l7_decode_errors));
                }
                if a.table.forgotten() > 0 {
                    d.push(format!("conns: the table of open connections filled up and forgot {}", a.table.forgotten()));
                }
                d
            },
            probe_missed: missed.iter().map(|(_, n)| n).sum(),
            probe_missed_by: missed.iter().map(|(name, n)| format!("{name}={n}")).collect(),
        };
        let record = Record::Stats(stats);
        if let Some(stats_out) = &mut a.stats_out {
            stats_out.write(&record);
            stats_out.flush();
        }
        a.out.write(&record);
        a.out.flush();
    };

    let started = Instant::now();
    let (mut last_scan, mut last_stats, mut last_clock) = (Instant::now(), Instant::now(), Instant::now());
    while !STOP.load(Ordering::Relaxed) && cfg.exit_after.is_none_or(|d| started.elapsed() < d) {
        if readers.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        } else {
            // Wait for data without reading it: libbpf's own poll keeps draining for as long as
            // events keep arriving, which under a flood is forever. OBI only wakes the reader once
            // a batch is waiting, so the wait is short and the read happens anyway.
            let mut waiters: Vec<libc::pollfd> = readers.iter().map(|r| libc::pollfd { fd: r.epoll_fd(), events: libc::POLLIN, revents: 0 }).collect();
            // SAFETY: `waiters` is a valid array of pollfd. An interrupted wait just ends early.
            unsafe { libc::poll(waiters.as_mut_ptr(), waiters.len() as libc::nfds_t, 100) };
            // A bounded read of each, so scans, stats and a stop request get their turn under any load.
            for reader in &readers {
                let _ = reader.consume_raw_n(MAX_EVENTS_PER_TURN);
            }
        }
        if last_scan.elapsed() >= cfg.scan_interval {
            last_scan = Instant::now();
            agent.borrow_mut().scan_listeners();
            agent.borrow_mut().retry_held();
            if edges.is_none() {
                agent.borrow_mut().poll_existing(true);
            }
            agent.borrow_mut().out.flush();
        }
        if last_clock.elapsed() >= CLOCK_EVERY {
            last_clock = Instant::now();
            agent.borrow_mut().conv.clock = Clock::sample();
        }
        if last_stats.elapsed() >= STATS_EVERY {
            last_stats = Instant::now();
            write_stats(&agent);
        }
    }
    // Read what is already waiting, for at most a second, so a clean stop does not throw away
    // events the kernel had delivered.
    let stop_by = Instant::now() + Duration::from_secs(1);
    while Instant::now() < stop_by && readers.iter().map(|r| r.consume_raw_n(MAX_EVENTS_PER_TURN)).any(|n| n > 0) {}
    agent.borrow_mut().release_held();
    write_stats(&agent);
    // One line on stderr too: if the output itself is what failed, this is the only place it shows.
    let a = agent.borrow();
    eprintln!(
        "infr-agent exit: events_seen={} l7_raw_events={} output_dropped={} l7_decode_errors={}",
        a.events_seen,
        *l7_raw.borrow(),
        a.out.dropped(),
        a.l7_decode_errors
    );
    Ok(())
}
