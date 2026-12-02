use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use infr_bench::accumulate::Accumulator;
use infr_bench::burst::{BurstPlan, cohort_timetable, timetable};
use infr_bench::engine::{self, CLICKHOUSE_CONTAINER, Engine, EngineKind, Limits};
use infr_bench::level::{IngestStats, level_from, level_invalid_reasons, percentile, run_bursts, run_rounds};
use infr_bench::live::live_ingest;
use infr_bench::load::backfill;
use infr_bench::measure::{ContainerCgroup, MemorySampler, own_cpu_count, own_cpu_seconds};
use infr_bench::preflight::{ThisHost, preflight};
use infr_bench::query::Truth;
use infr_bench::result::{Manifest, run_dir, unix_now, write_json};
use infr_bench::sink::clickhouse::ClickHouseBackend;
use infr_bench::sink::{BatchingSink, Ledger, SinkConfig, SinkStats};
use infr_sim::{Fleet, Generator, Profile};
use serde::Serialize;

/// The moment every generated data set starts at. Fixed, so a seed and a profile always give the same rows.
const TIME_ORIGIN_NS: i64 = 1_800_000_000_000_000_000;
const S: i64 = 1_000_000_000;
const TENANT: &str = "bench";

#[derive(Parser)]
#[command(name = "infr-bench", about = "Infrensic storage benchmark")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum EngineArg {
    Clickhouse,
}

/// The engine container's CPU and memory limits.
#[derive(clap::Args, Clone)]
struct LimitArgs {
    /// Docker CPU list for the engine. Defaults to INFR_BENCH_ENGINE_CPUS or the headroom profile.
    #[arg(long, default_value_t = Limits::standard().cpuset)]
    engine_cpus: String,
    /// The engine's memory limit, as Docker's --memory.
    #[arg(long, default_value = "12g")]
    engine_memory: String,
}

impl LimitArgs {
    fn limits(&self) -> Limits {
        Limits { cpuset: self.engine_cpus.clone(), memory: self.engine_memory.clone() }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Start an engine under the benchmark's limits and apply its schema.
    Up {
        engine: EngineArg,
        /// Also create the text indexes on log bodies and attribute values.
        #[arg(long)]
        text_index: bool,
        /// Where the engine keeps its data. Default: bench/data/<engine>.
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[command(flatten)]
        limits: LimitArgs,
    },
    /// Stop an engine and remove its container.
    Down {
        engine: EngineArg,
        /// Also delete the engine's data directory.
        #[arg(long)]
        wipe: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Start a fresh engine and load a profile's history into it.
    Load {
        #[arg(long, value_enum)]
        engine: EngineArg,
        #[arg(long)]
        profile: String,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        #[arg(long)]
        text_index: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Expected disk usage in GiB, checked against free space before loading.
        #[arg(long, default_value_t = 0)]
        projected_gib: u64,
        /// Load this many seconds of history in place of the profile's own. For a check of a
        /// larger fleet that does not need a whole day. At least one hour.
        #[arg(long)]
        history_s: Option<u64>,
        /// Skip the check for a quiet machine. For a smoke run only: its timings mean nothing.
        #[arg(long)]
        no_preflight: bool,
        #[command(flatten)]
        limits: LimitArgs,
    },
    /// Run timed levels of investigation bursts against a loaded engine.
    Run {
        #[arg(long, value_enum)]
        engine: EngineArg,
        /// Investigations per level, as a list.
        #[arg(long, value_delimiter = ',', default_value = "1,4,16")]
        concurrency: Vec<u32>,
        /// Rounds per level. In each round every investigation runs one burst, and the next round
        /// starts when all of them have finished.
        #[arg(long, default_value_t = 20)]
        rounds: u32,
        /// Run each level on a fixed timetable for this many seconds in place of rounds. Bursts
        /// then start on time whether or not earlier ones have finished.
        #[arg(long)]
        level_seconds: Option<u64>,
        /// After the steady levels, run the highest one again with every investigation starting together.
        #[arg(long)]
        cohorts: bool,
        /// The time one burst's 60 queries are spread over, in milliseconds.
        #[arg(long, default_value_t = 500)]
        burst_window_ms: u64,
        /// The time from one burst of an investigation to its next, in milliseconds.
        #[arg(long, default_value_t = 1_000)]
        burst_period_ms: u64,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        no_preflight: bool,
    },
}

fn data_dir(given: Option<PathBuf>) -> Result<PathBuf> {
    match given {
        Some(dir) => Ok(dir),
        None => Ok(engine::bench_root()?.join("data/clickhouse")),
    }
}

#[derive(Serialize)]
struct LoadResult {
    profile: String,
    seed: u64,
    text_index: bool,
    history_s: u64,
    engine_cpus: String,
    engine_memory: String,
    /// Rows acknowledged per table, from the ledger.
    rows: BTreeMap<String, u64>,
    /// Rows a query sees per table, counted after the load.
    visible_rows: BTreeMap<String, u64>,
    seconds: f64,
    rows_per_s: f64,
    engine_cpu_s: f64,
    engine_cgroup_peak_bytes: u64,
    engine_anon_peak_bytes: u64,
    disk_bytes: BTreeMap<String, u64>,
    bytes_per_row: BTreeMap<String, f64>,
    sink: SinkStats,
    deduplication_verified: bool,
    aborted: Option<String>,
    /// Anything that makes this load unfit to measure on.
    invalid_reasons: Vec<String>,
}

/// What a later `run` needs to know about the data a `load` left behind.
#[derive(Serialize, serde::Deserialize)]
struct LoadMeta {
    profile: String,
    seed: u64,
    start_ns: i64,
    end_ns: i64,
    /// Seconds of history that were loaded. The generator needs it to place the same faults.
    history_s: u64,
    /// Why the load does not count. A level on top of it cannot count either.
    #[serde(default)]
    invalid_reasons: Vec<String>,
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct TableSize {
    table: String,
    bytes: u64,
}

/// Tables that keep every row they are given, so a count has to equal what was acknowledged.
const APPEND_ONLY: [&str; 6] = ["metrics_samples", "logs", "spans", "changes", "edge_events", "entity_events"];

#[allow(clippy::too_many_arguments)]
async fn load(profile_name: &str, seed: u64, text_index: bool, dir: PathBuf, projected_gib: u64, no_preflight: bool, limits: Limits, history_s: Option<u64>) -> Result<()> {
    let mut profile = Profile::by_name(profile_name).with_context(|| format!("no profile named {profile_name}"))?;
    if let Some(seconds) = history_s {
        if seconds < 3_600 {
            bail!("the planted faults need at least an hour of history");
        }
        // The probe windows are cut from the history, and the queries count whole minutes.
        if seconds % 60 != 0 {
            bail!("the history has to be a whole number of minutes");
        }
        profile.backfill_s = seconds;
    }
    let host = ThisHost::new(&dir);
    if !no_preflight {
        preflight(&host, projected_gib << 30).map_err(anyhow::Error::msg)?;
    }
    let started = unix_now();
    let run_id = format!("load-clickhouse-{profile_name}-seed{seed}{}-{started}", if text_index { "-text" } else { "" });
    let out = run_dir(&run_id)?;

    engine::down(EngineKind::ClickHouse, Some(&dir)).await?;
    let engine = engine::up(EngineKind::ClickHouse, &dir, &limits, text_index).await?;
    let backend = ClickHouseBackend::new(engine.client(), TENANT);
    let deduplication_verified = backend.deduplication_works().await?;
    let config = SinkConfig { max_rows: 200_000, max_period: Duration::from_secs(1), dedup_verified: deduplication_verified };
    let mut sink = BatchingSink::new(backend, Ledger::create(&out.join("ledger.jsonl"))?, config)?.for_run(&run_id);

    let (from, to) = (TIME_ORIGIN_NS, TIME_ORIGIN_NS + profile.backfill_s as i64 * S);
    let mut generator = Generator::new(Fleet::generate(&profile, seed, from), profile.clone(), seed, from);
    let mut accumulator = Accumulator::new(TENANT, &generator, from, to);
    let cgroup = ContainerCgroup::of(CLICKHOUSE_CONTAINER).await?;
    let (cpu_before, sampler, clock) = (cgroup.cpu_seconds()?, MemorySampler::start(cgroup.clone()), Instant::now());
    let outcome = backfill(&mut generator, from, to, &mut sink, &mut accumulator, &host, Duration::from_secs(30)).await?;
    let seconds = clock.elapsed().as_secs_f64();
    let (cgroup_peak, anon_peak) = sampler.finish().await;
    let engine_cpu_s = cgroup.cpu_seconds()? - cpu_before;

    let mut rows: BTreeMap<String, u64> = BTreeMap::new();
    for ack in sink.ledger().acks() {
        *rows.entry(ack.table.clone()).or_default() += ack.rows;
    }
    let client = engine.client();
    let mut visible_rows = BTreeMap::new();
    let mut invalid_reasons = Vec::new();
    for table in rows.keys() {
        let seen = client.query(&format!("SELECT count() FROM {table}")).fetch_one::<u64>().await?;
        visible_rows.insert(table.clone(), seen);
        if APPEND_ONLY.contains(&table.as_str()) && seen != rows[table] {
            invalid_reasons.push(format!("{table}: {seen} rows are visible, {} were acknowledged", rows[table]));
        }
    }
    let rolled_up = client.query("SELECT sum(count) FROM metrics_1m").fetch_one::<u64>().await?;
    if rolled_up != rows.get("metrics_samples").copied().unwrap_or(0) {
        invalid_reasons.push(format!("metrics_1m counts {rolled_up} samples, {} were acknowledged", rows.get("metrics_samples").copied().unwrap_or(0)));
    }
    let stats = sink.stats();
    if stats.ambiguous > 0 {
        invalid_reasons.push(format!("{} inserts were retried without verified deduplication", stats.ambiguous));
    }
    if let Some(why) = &outcome.aborted {
        invalid_reasons.push(format!("aborted: {why}"));
    }
    let sizes = client.query("SELECT table, sum(bytes_on_disk) AS bytes FROM system.parts WHERE database = currentDatabase() AND active GROUP BY table").fetch_all::<TableSize>().await?;
    let disk_bytes: BTreeMap<String, u64> = sizes.into_iter().map(|s| (s.table, s.bytes)).collect();
    let bytes_per_row = disk_bytes.iter().filter_map(|(table, bytes)| rows.get(table).filter(|n| **n > 0).map(|n| (table.clone(), *bytes as f64 / *n as f64))).collect();

    let truth = accumulator.finish();
    write_json(&dir.join("load-meta.json"), &LoadMeta { profile: profile_name.to_string(), seed, start_ns: from, end_ns: outcome.loaded_until_ns, history_s: profile.backfill_s, invalid_reasons: invalid_reasons.clone() })?;
    write_json(&dir.join("truth.json"), &truth)?;
    write_json(&out.join("truth.json"), &truth)?;
    let result = LoadResult {
        profile: profile_name.to_string(),
        seed,
        text_index,
        history_s: profile.backfill_s,
        engine_cpus: limits.cpuset.clone(),
        engine_memory: limits.memory.clone(),
        rows_per_s: stats.rows as f64 / seconds.max(1e-9),
        rows,
        visible_rows,
        seconds,
        engine_cpu_s,
        engine_cgroup_peak_bytes: cgroup_peak,
        engine_anon_peak_bytes: anon_peak,
        disk_bytes,
        bytes_per_row,
        sink: stats,
        deduplication_verified,
        aborted: outcome.aborted,
        invalid_reasons,
    };
    write_json(&out.join("load.json"), &result)?;
    write_json(&out.join("manifest.json"), &Manifest::collect(&run_id, &engine, &limits, started).await?)?;
    println!(
        "{run_id}: {} rows in {:.1} s ({:.0} rows/s), engine CPU {:.1} s, peak memory {} MiB, {} MiB on disk",
        result.sink.rows,
        result.seconds,
        result.rows_per_s,
        result.engine_cpu_s,
        result.engine_cgroup_peak_bytes >> 20,
        result.disk_bytes.values().sum::<u64>() >> 20
    );
    if !result.invalid_reasons.is_empty() {
        bail!("the load is not valid: {}", result.invalid_reasons.join("; "));
    }
    Ok(())
}

/// The signals whose rows are counted back after each level. They are the bulk of the data and
/// their tables keep every row.
const RECONCILED: [&str; 3] = ["metrics_samples", "logs", "spans"];

#[allow(clippy::too_many_arguments)]
/// The first whole second after `floor_ns` and after every row already stored.
async fn resume_point(engine: &Engine, floor_ns: i64) -> Result<i64> {
    let mut latest_ns = Vec::new();
    for signal in RECONCILED {
        latest_ns.push(engine.client().query(&format!("SELECT toUnixTimestamp64Nano(toDateTime64(max(ts), 9)) FROM {signal}")).fetch_one::<i64>().await?);
    }
    Ok(infr_bench::live::resume_after(floor_ns, &latest_ns))
}

async fn run_levels(engine: &Engine, dir: &std::path::Path, concurrency: &[u32], rounds: u32, level_seconds: Option<u64>, cohorts: bool, seed: u64, plan: BurstPlan) -> Result<()> {
    let truth: Truth = serde_json::from_str(&std::fs::read_to_string(dir.join("truth.json")).context("reading truth.json. Run `load` first")?)?;
    let meta: LoadMeta = serde_json::from_str(&std::fs::read_to_string(dir.join("load-meta.json")).context("reading load-meta.json. Run `load` first")?)?;
    if !meta.invalid_reasons.is_empty() {
        bail!("the load under these levels is not valid: {}", meta.invalid_reasons.join("; "));
    }
    let mut profile = Profile::by_name(&meta.profile).with_context(|| format!("no profile named {}", meta.profile))?;
    profile.backfill_s = meta.history_s;
    let started = unix_now();
    let run_id = format!("run-clickhouse-{}-{started}", meta.profile);
    let out = run_dir(&run_id)?;

    // Live data continues the loaded history: the same fleet, from the moment the load ended.
    let mut generator = Generator::new(Fleet::generate(&profile, meta.seed, meta.start_ns), profile.clone(), meta.seed, meta.start_ns);
    let backend = ClickHouseBackend::new(engine.client(), TENANT);
    let dedup_verified = backend.deduplication_works().await?;
    let config = SinkConfig { max_rows: 200_000, max_period: Duration::from_secs(1), dedup_verified };
    let mut sink = BatchingSink::new(backend, Ledger::create(&out.join("ledger.jsonl"))?, config)?.for_run(&run_id);
    // Where live data resumes: after the load, or after what an earlier run already added.
    let mut cursor = resume_point(engine, meta.end_ns).await?;

    let cgroup = ContainerCgroup::of(CLICKHOUSE_CONTAINER).await?;
    let mut levels: Vec<(u32, bool)> = concurrency.iter().map(|c| (*c, false)).collect();
    if cohorts && let Some(most) = concurrency.iter().max() {
        levels.push((*most, true));
    }
    let mut all_valid = true;
    for (n, cohort) in levels {
        let table = level_seconds.map(|seconds| if cohort { cohort_timetable(&plan, n, Duration::from_secs(seconds)) } else { timetable(&plan, n, Duration::from_secs(seconds)) });
        let (cpu_before, own_before, sampler, clock) = (cgroup.cpu_seconds()?, own_cpu_seconds(), MemorySampler::start(cgroup.clone()), Instant::now());
        // Queries and live ingest run side by side. Ingest stops when the last burst has ended.
        let stop = std::cell::Cell::new(false);
        let (records, live) = tokio::join!(
            async {
                let records = match &table {
                    Some(table) => run_bursts(&plan, engine, &truth, table, seed).await,
                    None => run_rounds(&plan, engine, &truth, n, rounds, seed).await,
                };
                stop.set(true);
                records
            },
            live_ingest(&mut generator, cursor, &mut sink, engine, &stop)
        );
        let wall = clock.elapsed().as_secs_f64();
        let (cgroup_peak, anon_peak) = sampler.finish().await;
        // The level's last marker can be newer than its last generated second. The next level
        // starts after both, so it does not count that marker as its own.
        cursor = resume_point(engine, live.to_ns).await?;

        let mut level = level_from(n, cohort || table.is_none(), &plan, &records);
        level.engine_cpu_s = cgroup.cpu_seconds()? - cpu_before;
        level.engine_cgroup_peak_bytes = cgroup_peak;
        level.engine_anon_peak_bytes = anon_peak;
        level.driver_cpu_pct = (own_cpu_seconds() - own_before) / (wall * own_cpu_count() as f64) * 100.0;
        for signal in RECONCILED {
            let generated = live.generated.get(signal).copied().unwrap_or(0);
            let visible = engine
                .client()
                .query(&format!("SELECT count() FROM {signal} WHERE ts >= fromUnixTimestamp64Nano(?)"))
                .bind(live.from_ns)
                .fetch_one::<u64>()
                .await?;
            level.ingest.insert(signal.to_string(), IngestStats { planned_rows: generated, sent_rows: generated, acked_rows: live.acked.get(signal).copied().unwrap_or(0), visible_rows: visible });
        }
        let mut freshness = live.freshness_ms.clone();
        freshness.sort_by(f64::total_cmp);
        if !freshness.is_empty() {
            level.freshness_p50_ms = percentile(&freshness, 50.0);
            level.freshness_p99_ms = percentile(&freshness, 99.0);
        }
        level.ingest_behind_s = live.behind_s;
        level.markers_unseen = live.markers_unseen;
        level.ingest_error = live.error.clone();
        level.invalid_reasons = level_invalid_reasons(&level);
        all_valid &= level.invalid_reasons.is_empty();
        let name = format!("level-{n}{}", if cohort { "-cohort" } else { "" });
        write_json(&out.join(format!("{name}.json")), &level)?;
        let worst = level.p95_ms.iter().max_by(|a, b| a.1.total_cmp(b.1)).map(|(class, ms)| format!("{class:?} {ms:.0} ms")).unwrap_or_else(|| "too few answers".into());
        println!(
            "{name}: {} bursts, {} overlapping at most, worst class p95 {worst}, burst p95 {}, ingest {} rows, freshness p99 {:.0} ms, engine CPU {:.1} s, memory {} MiB, driver {:.0}%, {}",
            level.bursts_attempted,
            level.max_overlap,
            level.makespan_p95_s.map_or("none finished".to_string(), |s| format!("{s:.2} s")),
            live.generated.values().sum::<u64>(),
            level.freshness_p99_ms,
            level.engine_cpu_s,
            level.engine_anon_peak_bytes >> 20,
            level.driver_cpu_pct,
            if level.invalid_reasons.is_empty() { "valid".to_string() } else { format!("INVALID: {}", level.invalid_reasons.join("; ")) }
        );
        for error in &level.error_samples {
            println!("{name}: error seen: {}", error.chars().take(300).collect::<String>());
        }
        // Each level's rows are visible before the next one counts its own.
    }
    write_json(&out.join("manifest.json"), &Manifest::collect(&run_id, engine, &engine::container_limits(&engine.container).await?, started).await?)?;
    println!("results in {}", out.display());
    if !all_valid {
        bail!("at least one level is not valid");
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Up { engine: EngineArg::Clickhouse, text_index, data_dir: dir, limits } => {
            let e = engine::up(EngineKind::ClickHouse, &data_dir(dir)?, &limits.limits(), text_index).await?;
            let settings = engine::effective_settings(&e).await?;
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"url": e.url, "container": e.container, "database": e.database, "text_index": text_index, "settings": settings}))?);
        }
        Command::Down { engine: EngineArg::Clickhouse, wipe, data_dir: dir } => {
            let dir = data_dir(dir)?;
            engine::down(EngineKind::ClickHouse, wipe.then_some(dir.as_path())).await?;
        }
        Command::Load { engine: EngineArg::Clickhouse, profile, seed, text_index, data_dir: dir, projected_gib, no_preflight, limits, history_s } => {
            load(&profile, seed, text_index, data_dir(dir)?, projected_gib, no_preflight, limits.limits(), history_s).await?;
        }
        Command::Run { engine: EngineArg::Clickhouse, concurrency, rounds, level_seconds, cohorts, seed, data_dir: dir, no_preflight, burst_window_ms, burst_period_ms } => {
            let dir = data_dir(dir)?;
            if !no_preflight {
                preflight(&ThisHost::new(&dir), 0).map_err(anyhow::Error::msg)?;
            }
            let engine = engine::attach(EngineKind::ClickHouse, &dir).await?;
            // Bursts run back to back by default: a second apart, each spread over half a second.
            // The engine does the same work as on a slower clock, and a level takes seconds.
            let plan = BurstPlan { window: Duration::from_millis(burst_window_ms), period: Duration::from_millis(burst_period_ms), ..BurstPlan::standard() };
            run_levels(&engine, &dir, &concurrency, rounds, level_seconds, cohorts, seed, plan).await?;
        }
    }
    Ok(())
}
