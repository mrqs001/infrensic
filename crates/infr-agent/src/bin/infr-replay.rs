//! `infr-replay`: one host's records, sent again as many hosts, through the agent's own spool,
//! sender and enrolment. Everything an agent does after its scans, without the scans.
//!
//! ```text
//! infr-replay --records FILE --hosts N --server URL --tokens FILE --work DIR [--speed X] [--repeat R]
//! ```
//!
//! `--truncated-checkpoints` marks every checkpoint as cut short, as an agent whose checkpoints
//! run out of time writes them: they then prove nothing about what is gone.
//!
//! `--restart` makes each playing a run of its own instead, as an agent restarted on the same
//! boot: a new epoch, its numbers from the start, its clock carried on.
//!
//! `--repeat R` plays the file R times as one run that goes on: each time its clocks, sequence
//! numbers, scan and checkpoint numbers and connection numbers carry on from the last. The
//! run's first record and its stop come once; where the file has them again, a heartbeat
//! stands in, so no sequence number is missing. Identities a record names are the replayed
//! host's own, not the original's.
//!
//! Each host enrols with a token of its own (one per line in the tokens file) and is a
//! producer of its own, with an epoch of its own. Its records are the file's, in order, with
//! that producer and epoch, written when their own clock says, `X` times faster. A spool closes
//! a segment after a time that is shorter by the same factor, so each batch holds what an
//! agent's would.
//!
//! A line of JSON is printed every few seconds while it runs and once at the end.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use infr_agent::v2::identity;
use infr_agent::v2::observe::Sink;
use infr_agent::v2::sender::{self, Sender, SenderConfig};
use infr_agent::v2::spool::{Limits, Spool, sealed};

use infr_model::v2::replay::{Playing, as_host, named_objects, played};
use infr_model::v2::{Id128, Record};
use serde_json::json;

struct Args {
    records: PathBuf,
    hosts: usize,
    server: String,
    tokens: PathBuf,
    work: PathBuf,
    speed: f64,
    repeat: u64,
    restart: bool,
    truncated: bool,
}

fn args() -> Result<Args, String> {
    let all: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| all.iter().position(|a| a == name).and_then(|i| all.get(i + 1)).cloned();
    let need = |name: &str| value(name).ok_or_else(|| format!("{name} is needed. usage: infr-replay --records FILE --hosts N --server URL --tokens FILE --work DIR [--speed X]"));
    Ok(Args {
        records: need("--records")?.into(),
        hosts: need("--hosts")?.parse().map_err(|_| "--hosts takes a number")?,
        server: need("--server")?,
        tokens: need("--tokens")?.into(),
        work: need("--work")?.into(),
        speed: value("--speed").map_or(Ok(1.0), |s| s.parse::<f64>().map_err(|_| "--speed takes a number"))?.max(0.01),
        repeat: value("--repeat").map_or(Ok(1), |s| s.parse::<u64>().map_err(|_| "--repeat takes a number"))?.max(1),
        restart: all.iter().any(|a| a == "--restart"),
        truncated: all.iter().any(|a| a == "--truncated-checkpoints"),
    })
}

struct Replayed {
    producer: Id128,
    epoch: Id128,
    first_epoch: Id128,
    limits: Limits,
    spool: Option<Spool>,
    spool_dir: PathBuf,
    sender: Sender,
}

fn host(a: &Args, i: usize, token: &str) -> Result<Replayed, String> {
    let dir = a.work.join(format!("host-{i:03}"));
    let (identity_dir, spool_dir) = (dir.join("identity"), dir.join("spool"));
    let me = identity::enrol(&a.server, token, &identity_dir).map_err(|e| format!("host {i}: {e}"))?;
    // Its own epoch, made from its producer, which enrolment made new.
    let epoch = Id128(me.producer.0.rotate_left(64) ^ (i as u128 + 1));
    let defaults = Limits::default();
    let limits = Limits { segment_age: defaults.segment_age.div_f64(a.speed), ..defaults };
    let spool = Spool::open(&spool_dir, epoch, limits.clone()).map_err(|e| format!("host {i}: {e}"))?;
    let sender = sender::start(SenderConfig { identity: Some(identity_dir), ..SenderConfig::new(&a.server, &spool_dir, me.producer) });
    Ok(Replayed { producer: me.producer, epoch, first_epoch: epoch, limits, spool: Some(spool), spool_dir, sender })
}

impl Replayed {
    fn spool(&mut self) -> &mut Spool {
        self.spool.as_mut().expect("a spool is open")
    }

    /// The agent restarts: what was written is closed, and a new run begins with its own epoch.
    fn restart(&mut self, n: u64) -> Result<(), String> {
        self.spool().seal();
        // The spool lets one writer in at a time: the old one goes first.
        drop(self.spool.take());
        self.epoch = Id128(self.first_epoch.0 ^ u128::from(n));
        self.spool = Some(Spool::open(&self.spool_dir, self.epoch, self.limits.clone()).map_err(|e| e.to_string())?);
        Ok(())
    }
}

fn left(dir: &Path) -> usize {
    sealed(dir).map_or(0, |s| s.len())
}

fn report(hosts: &[Replayed], began: Instant, written: usize, of: usize, done: bool) {
    let sent: u64 = hosts.iter().map(|h| h.sender.stats().records).sum();
    let failures: u64 = hosts.iter().map(|h| h.sender.stats().failures).sum();
    let waiting: usize = hosts.iter().map(|h| left(&h.spool_dir)).sum();
    let dropped: u64 = hosts.iter().map(|h| h.spool.as_ref().map_or(0, |s| s.dropped_records())).sum();
    println!("{}", json!({ "done": done, "elapsed_s": began.elapsed().as_secs_f64(), "hosts": hosts.len(), "written_per_host": written, "of": of, "sent": sent, "failures": failures, "segments_waiting": waiting, "dropped": dropped }));
}

fn run() -> Result<(), String> {
    let a = args()?;
    let text = std::fs::read_to_string(&a.records).map_err(|e| format!("{}: {e}", a.records.display()))?;
    let records: Vec<Record> = text.lines().filter(|l| !l.trim().is_empty()).filter_map(|l| Record::parse(l).ok()).collect();
    let tokens: Vec<String> = std::fs::read_to_string(&a.tokens).map_err(|e| format!("{}: {e}", a.tokens.display()))?.lines().map(str::to_string).filter(|t| !t.is_empty()).collect();
    if tokens.len() < a.hosts {
        return Err(format!("{} hosts need {} tokens and the file has {}", a.hosts, a.hosts, tokens.len()));
    }
    let Some(first) = records.first() else { return Err("the file holds no records".into()) };
    let base = first.wall_ns;
    let named = named_objects(&records);
    let played = played(&records, Playing { plays: a.repeat, restart: a.restart, truncated: a.truncated });
    let mut hosts = Vec::new();
    for (i, token) in tokens.iter().take(a.hosts).enumerate() {
        hosts.push(host(&a, i, token)?);
    }

    let began = Instant::now();
    let mut last_report = Instant::now();
    let mut playing = 0;
    for (n, (this, record)) in played.iter().enumerate() {
        if a.restart && *this != playing {
            playing = *this;
            for h in &mut hosts {
                h.restart(playing)?;
            }
        }
        // When this record was written, on the replay's faster clock.
        let due = Duration::from_nanos(record.wall_ns.saturating_sub(base)).div_f64(a.speed);
        if let Some(wait) = due.checked_sub(began.elapsed()) {
            for h in &mut hosts {
                h.spool().flush();
            }
            std::thread::sleep(wait);
        }
        for h in &mut hosts {
            let mine = as_host(record, h.producer, h.epoch, &named);
            h.spool().write(&mine);
        }
        if last_report.elapsed() >= Duration::from_secs(5) {
            report(&hosts, began, n + 1, played.len(), false);
            last_report = Instant::now();
        }
    }
    for h in &mut hosts {
        h.spool().seal();
    }
    // Everything is written. What is left goes as fast as the server takes it.
    while hosts.iter().any(|h| left(&h.spool_dir) > 0) {
        if last_report.elapsed() >= Duration::from_secs(5) {
            report(&hosts, began, played.len(), played.len(), false);
            last_report = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    report(&hosts, began, played.len(), played.len(), true);
    for h in hosts {
        h.sender.stop(Duration::ZERO);
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("infr-replay: {e}");
            ExitCode::FAILURE
        }
    }
}
