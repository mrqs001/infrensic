//! The Infrensic agent.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "infr-agent", version = infr_model::VERSION, about = "Infrensic agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Discover services and connections and write records until stopped.
    Run {
        /// State directory. Records go to `<out>/records.jsonl`.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Fleet or cluster name that service names are scoped to.
        #[arg(long, default_value = "default")]
        scope: String,
        #[arg(long, default_value_t = 5)]
        scan_interval_s: u64,
        #[arg(long)]
        exit_after_s: Option<u64>,
        #[arg(long, default_value_t = 256)]
        max_output_mb: u64,
        /// Also load OBI's request-capture programs.
        #[arg(long)]
        l7: bool,
        /// Write each raw request event to a file. Must be inside the state directory.
        #[arg(long)]
        dump_raw_events: Option<std::path::PathBuf>,
    },
    /// Scan the host and write version 2 records until stopped. Loads nothing into the kernel.
    Observe {
        /// State directory. Records wait in `<out>/spool` until they are sent.
        #[arg(long)]
        out: std::path::PathBuf,
        #[arg(long, default_value_t = 5)]
        scan_interval_s: u64,
        /// How often the whole picture is restated. The resolver reaches six minutes from a moment, so this must be less.
        #[arg(long, default_value_t = 300)]
        checkpoint_interval_s: u64,
        #[arg(long)]
        exit_after_s: Option<u64>,
        #[arg(long, default_value_t = 256)]
        max_output_mb: u64,
        /// Also load the connection programs and write what connects to what.
        #[arg(long)]
        connections: bool,
        /// Send the records to this server, as `https://host:port`. Without it they stay in the spool.
        #[arg(long, requires = "identity")]
        server: Option<String>,
        /// Where the agent's key and certificate are: the directory `enrol` was given.
        #[arg(long, requires = "server")]
        identity: Option<std::path::PathBuf>,
        /// Where `/proc` is. For tests.
        #[arg(long, default_value = "/proc", hide = true)]
        proc_root: std::path::PathBuf,
        /// The directory the host's own files are under. For tests.
        #[arg(long, default_value = "/", hide = true)]
        host_root: std::path::PathBuf,
        /// How often resource counters are read, in seconds: 5 to 300, or 0 for not at all.
        #[arg(long, default_value_t = 15)]
        metrics_interval_s: u64,
    },
    /// Enrol this host with a server, using a join token from `infr-server token`.
    Enrol {
        /// The server, as `https://host:port`.
        #[arg(long)]
        server: String,
        #[arg(long, required_unless_present = "token_file", conflicts_with = "token_file")]
        token: Option<String>,
        /// The join ticket in a private file.
        #[arg(long)]
        token_file: Option<std::path::PathBuf>,
        /// Where to keep the agent's key and certificate. The key is made here and never leaves.
        #[arg(long)]
        identity: std::path::PathBuf,
    },
    /// Load the embedded probe program and report whether events arrive.
    ProbeLoad,
    /// Open the embedded OBI object and list its programs.
    ObiOpen,
    /// Check every embedded eBPF program for a type or a helper that could change the host.
    /// Prints the audit as JSON and exits 1 on a violation. Needs no kernel and no privileges.
    AuditBpf,
    /// Print the NAT translations read from the kernel's conntrack table, as the agent sees them at startup.
    ConntrackSeed,
    /// Load and attach the OBI programs, count raw events for a while, and report.
    ObiLoad {
        #[arg(long, default_value_t = 10)]
        secs: u64,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::AuditBpf => {
            let report = infr_agent::audit::audit_embedded();
            println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            let violations: usize = report.iter().map(|o| o.violations.len()).sum();
            eprintln!("audit-bpf: {} objects, {violations} violations", report.len());
            if violations == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Command::ConntrackSeed => match std::fs::read_to_string("/proc/net/nf_conntrack") {
            Ok(text) => {
                let mut n = 0;
                for (src, dst, backend) in text.lines().filter_map(infr_agent::resolve::parse_conntrack_line) {
                    println!("{src} {dst} {backend}");
                    n += 1;
                }
                eprintln!("conntrack-seed: {} lines read, {n} translated TCP flows", text.lines().count());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("conntrack-seed: /proc/net/nf_conntrack: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Run { out, scope, scan_interval_s, exit_after_s, max_output_mb, l7, dump_raw_events } => {
            let cfg = infr_agent::run::RunConfig {
                out,
                scope,
                scan_interval: std::time::Duration::from_secs(scan_interval_s.max(1)),
                exit_after: exit_after_s.map(std::time::Duration::from_secs),
                max_output_bytes: max_output_mb * 1024 * 1024,
                l7,
                dump_raw: dump_raw_events,
            };
            match infr_agent::run::run(cfg) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("run failed: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Observe { out, scan_interval_s, checkpoint_interval_s, exit_after_s, max_output_mb, connections, server, identity, proc_root, host_root, metrics_interval_s } => {
            if metrics_interval_s != 0 && !(5..=300).contains(&metrics_interval_s) {
                eprintln!("--metrics-interval-s takes 5 to 300 seconds, or 0 for none, not {metrics_interval_s}");
                return ExitCode::FAILURE;
            }
            let cfg = infr_agent::v2::observe::ObserveConfig {
                out,
                scan_interval: std::time::Duration::from_secs(scan_interval_s.max(1)),
                checkpoint_interval: std::time::Duration::from_secs(checkpoint_interval_s.max(1)),
                exit_after: exit_after_s.map(std::time::Duration::from_secs),
                max_output_bytes: max_output_mb * 1024 * 1024,
                connections,
                proc_root,
                host_root,
                server,
                identity,
                metrics_interval: (metrics_interval_s > 0).then(|| std::time::Duration::from_secs(metrics_interval_s)),
            };
            match infr_agent::v2::observe::observe(cfg) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("observe failed: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Enrol { server, token, token_file, identity } => match token_file
            .map_or_else(|| Ok(token.unwrap_or_default()), |path| infr_agent::v2::identity::join_file(&path))
            .and_then(|ticket| infr_agent::v2::identity::enrol(&server, &ticket, &identity)) {
            Ok(enrolled) => {
                println!("enrolled as producer {}. The certificate is good until {} (seconds since 1970) and the agent renews it while it runs.", enrolled.producer, enrolled.ends_s);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("enrol failed: {e}");
                ExitCode::FAILURE
            }
        },
        Command::ObiLoad { secs } => match obi_load(secs) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("obi-load failed: {e:#}");
                ExitCode::FAILURE
            }
        },
        Command::ObiOpen => match infr_bpf::obi::open_report() {
            Ok(progs) => {
                for (name, section) in &progs {
                    println!("{section}\t{name}");
                }
                println!("obi-open ok programs={}", progs.len());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("obi-open failed: {e:#}");
                ExitCode::FAILURE
            }
        },
        Command::ProbeLoad => match infr_bpf::probe_load() {
            Ok(0) => {
                eprintln!("probe-load failed: attached, but no event arrived in 2 seconds");
                ExitCode::FAILURE
            }
            Ok(events) => {
                println!("probe-load ok events={events}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("probe-load failed: {e:#}");
                ExitCode::FAILURE
            }
        },
    }
}

fn obi_load(secs: u64) -> anyhow::Result<()> {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let obi = infr_bpf::obi::Obi::load()?;
    println!(
        "loaded={} excluded={} attached={} stubbed={}",
        obi.report.loaded.len(),
        obi.report.excluded.len(),
        obi.report.attached.len(),
        obi.report.stubbed.len()
    );
    for s in &obi.report.skipped {
        println!("skipped {s}");
    }
    // The first byte of every OBI event is its type.
    let by_type: Arc<Mutex<BTreeMap<(u8, usize), u64>>> = Arc::default();
    let sink = Arc::clone(&by_type);
    let ring = obi.ring_buffer(move |event: &[u8]| {
        *sink.lock().unwrap().entry((event.first().copied().unwrap_or(0), event.len())).or_default() += 1;
        0
    })?;
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        ring.poll(Duration::from_millis(200))?;
        // OBI wakes the reader only once a batch is waiting, so read whatever is there as well.
        ring.consume()?;
    }
    let counts = by_type.lock().unwrap();
    for ((kind, len), n) in counts.iter() {
        println!("event type={kind} len={len} count={n}");
    }
    println!("obi-load ok raw_events={}", counts.values().sum::<u64>());
    Ok(())
}
