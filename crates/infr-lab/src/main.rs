//! Traffic generation, scoring and fault injection for the Infrensic lab.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use infr_lab::edge_score::{Scope, score};
use infr_lab::traffic::{self, DriveConfig, DriveOutcome, ServeConfig, ServiceTruth, TruthSet};
use infr_model::Record;

#[derive(Parser)]
#[command(name = "infr-lab", version = infr_model::VERSION, about = "Infrensic lab tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Traffic with ground truth.
    #[command(subcommand)]
    Traffic(Traffic),
    /// Known loads for the metrics gate.
    #[command(subcommand)]
    Load(Load),
    /// Simulate the orchard backend or frontend and record its requests in a truth file.
    App(infr_lab::app::Config),
    /// The stand-in: each instance's web service, store, jobs and client, sending OTLP with its
    /// token, in the foreground until its last export is answered. Each writes DIR/INSTANCE.jsonl.
    Standin {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        truth_dir: PathBuf,
    },
    /// Checks what the stand-in's projects stored against their truth, through the API at one K:
    /// one `ok` or `FAIL` line a check, and exit status 1 on any `FAIL`.
    StandinCheck {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        truth_dir: PathBuf,
        #[arg(long)]
        api: String,
        /// The API's token.
        #[arg(long)]
        token_file: PathBuf,
    },
    /// The kept hour's requests sent again to the lab server's OTLP listener at a rate of rows,
    /// for lab/tests/volume.sh: what it held, its answers, and the backlog at the end, as JSON.
    VolumeSend(infr_lab::volume::Config),
    /// Encode complete stored requests from JSONCompactEachRow on stdin and write their receipt manifest.
    VolumeWire(infr_lab::volume::Wire),
    /// Score agent records against traffic truth.
    ScoreEdges(ScoreEdges),
    /// Fault scenarios.
    #[command(subcommand)]
    Scenarios(Scenarios),
    /// Run one fault scenario against its target.
    Run {
        #[arg(long)]
        scenario: PathBuf,
        #[arg(long, default_value = "lab/runs")]
        runs_dir: PathBuf,
    },
    /// Run every scenario of a directory, in an order fixed by the seed.
    RunSuite {
        #[arg(long)]
        dir: PathBuf,
        /// `dev`, `sealed` or `all`.
        #[arg(long, default_value = "all")]
        split: String,
        /// Selects a reproducible scenario order. Without it the order is drawn at random
        /// and written nowhere a case can see: a known order would name every case by its time.
        #[arg(long)]
        seed: Option<u64>,
        #[arg(long, default_value_t = 1)]
        repeat: u32,
        #[arg(long, default_value = "lab/runs")]
        runs_dir: PathBuf,
    },
    /// Undo whatever a runner that died left behind.
    Reconcile {
        #[arg(long, default_value = "lab/runs")]
        runs_dir: PathBuf,
    },
    /// The two floor predictors, over a directory of finished runs.
    #[command(subcommand)]
    Floor(Floor),
    /// Rebuild a run's `case/` and `key/after/` from its `raw/` inputs, after a fix to a normaliser.
    Normalize {
        /// The run directory, holding `raw/` and `case/case.json`.
        #[arg(long)]
        run: PathBuf,
    },
    /// Score root-cause predictions against the answer keys of a directory of runs.
    Score {
        /// A directory with one subdirectory per case, each holding `key/label.json`.
        #[arg(long)]
        runs: PathBuf,
        /// One prediction per line, as JSON.
        #[arg(long)]
        predictions: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum Floor {
    /// Rank a target's entities by how often each was the cause in the dev labels.
    Frequency {
        #[arg(long)]
        runs: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Rank entities by how many rule-based alerts each raised in its case.
    AlertCount {
        #[arg(long)]
        runs: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Also write every alert of every case, so a surprising score can be traced.
        #[arg(long)]
        alerts_out: Option<PathBuf>,
    },
}

/// The case directories of a runs directory: those with a `case/case.json`.
fn case_dirs(runs: &PathBuf) -> Result<Vec<PathBuf>> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(runs).with_context(|| format!("reading {}", runs.display()))?.flatten().map(|e| e.path()).filter(|p| p.join("case/case.json").is_file()).collect();
    dirs.sort();
    Ok(dirs)
}

fn write_jsonl<T: serde::Serialize>(path: &PathBuf, rows: &[T]) -> Result<()> {
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row)?);
        text.push('\n');
    }
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

/// Phase lengths. `INFR_LAB_BASELINE_S`, `INFR_LAB_FAULT_S` and `INFR_LAB_RECOVERY_S` shorten
/// them for a smoke run. The lab's own tests use `INFR_LAB_TEST_PHASES`, as
/// "baseline,fault,recovery" in seconds, which is read only when `INFR_LAB_TEST=1`.
fn phase_durations() -> infr_lab::run::PhaseDurations {
    let mut d = infr_lab::run::PhaseDurations::default();
    let seconds = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok()).map(Duration::from_secs);
    d.baseline = seconds("INFR_LAB_BASELINE_S").unwrap_or(d.baseline);
    d.fault = seconds("INFR_LAB_FAULT_S").unwrap_or(d.fault);
    d.recovery = seconds("INFR_LAB_RECOVERY_S").unwrap_or(d.recovery);
    if std::env::var("INFR_LAB_TEST").as_deref() == Ok("1")
        && let Ok(spec) = std::env::var("INFR_LAB_TEST_PHASES")
    {
        let seconds: Vec<u64> = spec.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if let [baseline, fault, recovery] = seconds[..] {
            d.baseline = Duration::from_secs(baseline);
            d.fault = Duration::from_secs(fault);
            d.recovery = Duration::from_secs(recovery);
        }
    }
    d
}

/// Runs scenarios in order on their target and reports each attempt. Stops at a dirty target.
async fn run_scenarios(scenarios: &[infr_lab::scenario::Scenario], repeat: u32, runs_dir: &PathBuf) -> Result<()> {
    use infr_lab::run::{LocalTestTarget, SystemdShop};
    use infr_lab::scenario::Target;
    let Some(first) = scenarios.first() else { anyhow::bail!("no scenario to run") };
    if scenarios.iter().any(|s| s.target != first.target) {
        anyhow::bail!("the scenarios are for more than one target. Run one target at a time");
    }
    // Under the lab's own test switch a stand-in target is used, whatever the scenario names.
    if let Some(target) = LocalTestTarget::for_scenarios(first.target, scenarios) {
        return run_on(&target, scenarios, repeat, runs_dir).await;
    }
    match first.target {
        Target::SystemdShop => run_on(&SystemdShop::new(&std::env::current_dir()?), scenarios, repeat, runs_dir).await,
        Target::OtelDemo => anyhow::bail!("the otel-demo target is not built"),
    }
}

async fn run_on<T: infr_lab::run::TargetOps>(target: &T, scenarios: &[infr_lab::scenario::Scenario], repeat: u32, runs_dir: &PathBuf) -> Result<()> {
    use infr_lab::run::{Cancel, CommandInjector, RunError, SystemClock, run_attempt};
    let injector = CommandInjector { root: std::env::current_dir()? };
    let cancel = Cancel::default();
    let on_interrupt = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("interrupted: undoing what was injected, then stopping");
            on_interrupt.cancel();
        }
    });
    let durations = phase_durations();
    let mut not_run = 0;
    for attempt in 1..=repeat {
        for s in scenarios {
            match run_attempt(s, attempt, target, &injector, &SystemClock, &durations, runs_dir, &cancel).await {
                Ok(label) => println!("{} attempt {attempt}: {:?}, case {}", s.id, label.status, label.case_id),
                Err(e @ (RunError::Dirty(_) | RunError::Cancelled | RunError::NotOwned)) => anyhow::bail!("{} attempt {attempt}: {e}", s.id),
                Err(e) => {
                    not_run += 1;
                    println!("{} attempt {attempt}: not run: {e}", s.id);
                }
            }
        }
    }
    if not_run > 0 {
        anyhow::bail!("{not_run} scenario runs did not happen");
    }
    Ok(())
}

async fn reconcile_on<T: infr_lab::run::TargetOps>(target: &T, name: &str, target_dir: &std::path::Path) -> Result<()> {
    use infr_lab::run::{CommandInjector, SystemClock, TargetLock, reconcile};
    let injector = CommandInjector { root: std::env::current_dir()? };
    let _lock = TargetLock::take(target.lock_dir().as_deref().unwrap_or(target_dir))?;
    let done = reconcile(&target_dir.join("journal"), &injector, target, &SystemClock).await?;
    println!("{name}: {} stopped, {} gone with a rebuilt target, {} dirty {:?}", done.stopped, done.gone_with_target, done.dirty.len(), done.dirty);
    if !done.dirty.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}

#[derive(Subcommand)]
enum Scenarios {
    /// Load every scenario of a directory and check it against the target's entities.
    Check {
        #[arg(long)]
        dir: PathBuf,
        /// A file with one entity name per line: service names, and `node/<name>` for hosts.
        #[arg(long)]
        entities: PathBuf,
    },
}

#[derive(Subcommand)]
enum Load {
    /// Keep one CPU busy for this share of the time, for ever.
    Burn {
        #[arg(long)]
        share: f64,
    },
    /// Keep this many MiB resident, for ever.
    Hold {
        #[arg(long)]
        mib: usize,
    },
    /// After a while, start a child that holds this many MiB, and live on after it ends.
    Oom {
        #[arg(long)]
        mib: usize,
        #[arg(long, default_value_t = 30)]
        after_s: u64,
    },
    /// Read everything sent to this address, for ever.
    Sink {
        #[arg(long)]
        listen: String,
    },
    /// Send this many MiB to an address.
    Blast {
        #[arg(long)]
        to: String,
        #[arg(long)]
        mib: usize,
    },
}

#[derive(Subcommand)]
enum Traffic {
    /// Run one service instance until killed.
    Serve(Serve),
    /// Send requests at a fixed rate and write one outcome per line.
    Drive(Drive),
    /// Print the body of a URL.
    Get { url: String },
    /// Merge every server's truth and the driver's outcomes into one file.
    Collect(Collect),
    /// Print rate, failures and latency percentiles of a driver outcome file, as JSON.
    Summarize { file: PathBuf },
}

#[derive(Args)]
struct Serve {
    #[arg(long)]
    name: String,
    #[arg(long)]
    instance: String,
    #[arg(long)]
    listen: SocketAddr,
    #[arg(long)]
    upstream: Vec<String>,
    #[arg(long, default_value_t = 2000)]
    upstream_timeout_ms: u64,
    /// Separate connection pools for upstream calls.
    #[arg(long, default_value_t = 1)]
    upstream_conns: usize,
    #[arg(long, default_value_t = 0)]
    latency_ms: u64,
    #[arg(long, default_value_t = 0.0)]
    fail_rate: f64,
    #[arg(long)]
    access_log: Option<PathBuf>,
}

#[derive(Args)]
struct Drive {
    #[arg(long)]
    name: String,
    #[arg(long)]
    instance: String,
    #[arg(long)]
    target: String,
    #[arg(long)]
    rate: f64,
    /// Seconds to keep sending.
    #[arg(long)]
    duration: f64,
    #[arg(long, default_value_t = 5000)]
    timeout_ms: u64,
    /// Separate connection pools to rotate through.
    #[arg(long, default_value_t = 1)]
    conns: usize,
    #[arg(long)]
    out: PathBuf,
}

#[derive(Args)]
struct Collect {
    /// Base URL of a server to read `/truth` from.
    #[arg(long)]
    service: Vec<String>,
    /// A saved `/truth` body.
    #[arg(long)]
    truth_file: Vec<PathBuf>,
    /// The driver's outcome file.
    #[arg(long)]
    driver: PathBuf,
    #[arg(long, default_value = "driver")]
    driver_name: String,
    #[arg(long)]
    out: PathBuf,
}

#[derive(Args)]
struct ScoreEdges {
    #[arg(long)]
    truth: PathBuf,
    #[arg(long)]
    scope: PathBuf,
    /// Agent record files, one per host.
    #[arg(long, required = true, num_args = 1..)]
    agent: Vec<PathBuf>,
    #[arg(long)]
    out: PathBuf,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &PathBuf) -> Result<T> {
    serde_json::from_slice(&fs::read(path).with_context(|| format!("reading {}", path.display()))?)
        .with_context(|| format!("parsing {}", path.display()))
}

fn read_jsonl<T: serde::de::DeserializeOwned>(path: &PathBuf) -> Result<Vec<T>> {
    let file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut out = Vec::new();
    for (n, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        out.push(serde_json::from_str(&line).with_context(|| format!("{}:{}", path.display(), n + 1))?);
    }
    Ok(out)
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::App(config) => infr_lab::app::run(config).await?,
        Command::VolumeWire(config) => tokio::task::spawn_blocking(move || infr_lab::volume::wire(&config)).await??,
        Command::VolumeSend(config) => tokio::task::spawn_blocking(move || infr_lab::volume::send(&config)).await??,
        Command::Standin { config, truth_dir } => infr_lab::standin::run(&config, &truth_dir).await?,
        Command::StandinCheck { config, truth_dir, api, token_file } => {
            if !infr_lab::standin::check(&config, &truth_dir, &api, &token_file).await? {
                std::process::exit(1);
            }
        }
        Command::Load(Load::Burn { share }) => infr_lab::load::burn(share),
        Command::Load(Load::Hold { mib }) => infr_lab::load::hold(mib),
        Command::Load(Load::Oom { mib, after_s }) => infr_lab::load::oom(mib, Duration::from_secs(after_s)),
        Command::Load(Load::Sink { listen }) => infr_lab::load::sink(&listen),
        Command::Load(Load::Blast { to, mib }) => {
            infr_lab::load::blast(&to, mib)?;
        }
        Command::Traffic(Traffic::Serve(a)) => {
            let handle = traffic::serve(ServeConfig {
                name: a.name,
                instance: a.instance,
                listen: a.listen,
                upstreams: a.upstream,
                upstream_timeout: Duration::from_millis(a.upstream_timeout_ms),
                upstream_conns: a.upstream_conns,
                latency: Duration::from_millis(a.latency_ms),
                fail_rate: a.fail_rate,
                access_log: a.access_log,
            })
            .await?;
            eprintln!("serving on {}", handle.addr);
            handle.wait().await;
        }
        Command::Traffic(Traffic::Drive(a)) => {
            let outcomes = traffic::drive(DriveConfig {
                name: a.name,
                instance: a.instance,
                target: a.target,
                rate: a.rate,
                requests: (a.rate * a.duration).round() as u64,
                timeout: Duration::from_millis(a.timeout_ms),
                conns: a.conns,
            })
            .await;
            // `--out -` writes outcomes to stdout, for a container whose only way out is its log.
            let to_stdout = a.out.as_os_str() == "-";
            let mut sink: Box<dyn Write> = if to_stdout {
                Box::new(std::io::stdout().lock())
            } else {
                Box::new(fs::File::create(&a.out).with_context(|| format!("creating {}", a.out.display()))?)
            };
            for o in &outcomes {
                writeln!(sink, "{}", serde_json::to_string(o)?)?;
            }
            sink.flush()?;
            let failed = outcomes.iter().filter(|o| o.failed()).count();
            if to_stdout {
                eprintln!("sent {} failed {}", outcomes.len(), failed);
            } else {
                println!("sent {} failed {}", outcomes.len(), failed);
            }
        }
        Command::Traffic(Traffic::Summarize { file }) => {
            let outcomes: Vec<DriveOutcome> = read_jsonl(&file)?;
            println!("{}", serde_json::to_string(&traffic::summarize(&outcomes))?);
        }
        Command::Traffic(Traffic::Get { url }) => print!("{}", traffic::get_body(&url).await?),
        Command::Traffic(Traffic::Collect(a)) => {
            let mut services: Vec<ServiceTruth> = Vec::new();
            for url in &a.service {
                services.push(traffic::fetch_truth(url).await.with_context(|| format!("reading truth from {url}"))?);
            }
            for path in &a.truth_file {
                services.push(read_json(path)?);
            }
            let outcomes: Vec<DriveOutcome> = read_jsonl(&a.driver)?;
            let truth = traffic::collect(&services, &a.driver_name, &outcomes);
            fs::write(&a.out, serde_json::to_string_pretty(&truth)?)?;
            println!("truth: {} edges, {} pairs, {} connections", truth.edges.len(), truth.pairs.len(), truth.conns.len());
        }
        Command::Scenarios(Scenarios::Check { dir, entities }) => {
            let known: std::collections::BTreeSet<String> = fs::read_to_string(&entities)
                .with_context(|| format!("reading {}", entities.display()))?
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string)
                .collect();
            let scenarios = infr_lab::scenario::load_scenarios(&dir)?;
            let mut bad = 0;
            for s in &scenarios {
                if let Err(e) = infr_lab::scenario::validate(s, &known) {
                    eprintln!("{}: {e}", s.id);
                    bad += 1;
                }
            }
            println!("{} scenarios, {} invalid", scenarios.len(), bad);
            if bad > 0 {
                std::process::exit(1);
            }
        }
        Command::Run { scenario, runs_dir } => {
            let text = fs::read_to_string(&scenario).with_context(|| format!("reading {}", scenario.display()))?;
            let s: infr_lab::scenario::Scenario = toml::from_str(&text).with_context(|| format!("parsing {}", scenario.display()))?;
            run_scenarios(&[s], 1, &runs_dir).await?;
        }
        Command::RunSuite { dir, split, seed, repeat, runs_dir } => {
            use infr_lab::scenario::Split;
            let mut scenarios = infr_lab::scenario::load_scenarios(&dir)?;
            // A mistyped split must not run the sealed scenarios.
            match split.as_str() {
                "dev" => scenarios.retain(|s| s.split == Split::Dev),
                "sealed" => scenarios.retain(|s| s.split == Split::Sealed),
                "all" => {}
                other => anyhow::bail!("unknown split {other:?}: use dev, sealed or all"),
            }
            let mut rng = seed.map_or_else(fastrand::Rng::new, fastrand::Rng::with_seed);
            rng.shuffle(&mut scenarios);
            run_scenarios(&scenarios, repeat, &runs_dir).await?;
        }
        Command::Reconcile { runs_dir } => {
            use infr_lab::run::{LocalTestTarget, SystemdShop};
            use infr_lab::scenario::Target;
            for (target, name) in [(Target::OtelDemo, "otel-demo"), (Target::SystemdShop, "systemd-shop")] {
                let target_dir = runs_dir.join(name);
                if !target_dir.join("journal").is_dir() {
                    continue;
                }
                if let Some(stand_in) = LocalTestTarget::for_scenarios(target, &[]) {
                    reconcile_on(&stand_in, name, &target_dir).await?;
                } else if target == Target::SystemdShop {
                    reconcile_on(&SystemdShop::new(&std::env::current_dir()?), name, &target_dir).await?;
                } else {
                    anyhow::bail!("the {name} target is not built");
                }
            }
        }
        Command::Floor(Floor::Frequency { runs, out }) => {
            use infr_lab::label::{Label, Status};
            use infr_lab::scenario::Split;
            let (mut cases, mut training) = (Vec::new(), Vec::new());
            for dir in case_dirs(&runs)? {
                cases.push(read_json::<infr_lab::snapshot::CaseMeta>(&dir.join("case/case.json"))?);
                let label: Label = read_json(&dir.join("key/label.json"))?;
                // Fitted on the dev split's valid, observed faults and on nothing else.
                if label.split == Split::Dev && label.status == Status::Valid && !label.is_control && label.observed {
                    training.push(label);
                }
            }
            write_jsonl(&out, &infr_lab::floor::frequency_floor(&cases, &training))?;
            println!("{} cases, fitted on {} dev labels", cases.len(), training.len());
        }
        Command::Floor(Floor::AlertCount { runs, out, alerts_out }) => {
            let (mut predictions, mut all_alerts) = (Vec::new(), Vec::new());
            for dir in case_dirs(&runs)? {
                // The counter opens the case directory and nothing above it.
                let case = infr_lab::snapshot::CaseView::open(&dir.join("case"))?;
                for alert in infr_lab::floor::alerts(&case) {
                    all_alerts.push(serde_json::json!({"case_id": case.meta().case_id, "entity": alert.entity, "ts_ns": alert.ts_ns, "source": alert.source}));
                }
                predictions.push(infr_lab::floor::alert_count_floor(&case));
            }
            write_jsonl(&out, &predictions)?;
            if let Some(path) = alerts_out {
                write_jsonl(&path, &all_alerts)?;
            }
            println!("{} cases, {} alerts", predictions.len(), all_alerts.len());
        }
        Command::Normalize { run } => {
            let meta: infr_lab::snapshot::CaseMeta = read_json(&run.join("case/case.json"))?;
            let counts = infr_lab::snapshot::build_case(&run, &meta)?;
            println!("{}", serde_json::to_string(&counts)?);
        }
        Command::Score { runs, predictions, out } => {
            let mut labels = Vec::new();
            let mut aliases = std::collections::BTreeMap::new();
            let mut cases: Vec<PathBuf> = fs::read_dir(&runs).with_context(|| format!("reading {}", runs.display()))?.flatten().map(|e| e.path()).filter(|p| p.join("key/label.json").is_file()).collect();
            cases.sort();
            for case in cases {
                let label: infr_lab::label::Label = read_json(&case.join("key/label.json"))?;
                let alias_file = case.join("key/aliases.json");
                if alias_file.is_file() {
                    aliases.insert(label.case_id.clone(), read_json::<infr_lab::score::Aliases>(&alias_file)?);
                }
                labels.push(label);
            }
            let predictions: Vec<infr_lab::score::Prediction> = read_jsonl(&predictions)?;
            let scores = infr_lab::score::score(&labels, &predictions, &aliases)?;
            fs::write(&out, serde_json::to_string_pretty(&scores)?)?;
            for s in &scores {
                let show = |r: &infr_lab::score::Rate| format!("{}/{}", r.num, r.den);
                println!(
                    "{:?} {:?}: top1 {} top3 {} exact set {} false cause {} abstained {}{}",
                    s.target,
                    s.split,
                    show(&s.top1),
                    show(&s.top3),
                    show(&s.exact_set),
                    show(&s.false_cause),
                    show(&s.abstain),
                    if s.complete { String::new() } else { format!(", NOT COMPLETE: {} missing, {} failed", s.missing, s.predictor_failed) }
                );
            }
        }
        Command::ScoreEdges(a) => {
            let truth: TruthSet = read_json(&a.truth)?;
            let scope: Scope = read_json(&a.scope)?;
            let (mut services, mut conns, mut requests) = (Vec::new(), Vec::new(), Vec::new());
            for path in &a.agent {
                for record in read_jsonl::<Record>(path)? {
                    match record {
                        Record::Service(r) => services.push(r),
                        Record::Conn(r) => conns.push(r),
                        Record::Request(r) => requests.push(r),
                        Record::Stats(_) => {}
                    }
                }
            }
            let s = score(&truth, &scope, &services, &conns, &requests);
            fs::write(&a.out, serde_json::to_string_pretty(&s)?)?;
            println!(
                "service P/R {:.3}/{:.3}  pair P/R {:.3}/{:.3}  conns {} wrong-backend {}  unresolved server/client {:.3}/{:.3}",
                s.service_precision,
                s.service_recall,
                s.pair_precision,
                s.pair_recall,
                s.conn_matched,
                s.conn_wrong_backend,
                s.unresolved_server_share,
                s.unresolved_client_share
            );
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
