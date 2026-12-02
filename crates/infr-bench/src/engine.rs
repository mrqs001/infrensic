//! Starting and stopping the database under test, the same way every time.
//!
//! The engine runs in a container from an image pinned by digest, under fixed CPU and memory
//! limits, as the invoking user, with a password made for this start. It counts as up only once
//! a query with that password succeeds and the schema is in place.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clickhouse::Client;
use tokio::process::Command;

pub const CLICKHOUSE_IMAGE: &str = "clickhouse/clickhouse-server:26.8.44.3";
pub const CLICKHOUSE_CONTAINER: &str = "infr-bench-clickhouse";
/// Host port for ClickHouse's HTTP interface, bound to loopback only.
pub const CLICKHOUSE_PORT: u16 = 19123;
pub const DATABASE: &str = "infr";
const NETWORK: &str = "infr-bench";
/// Marks a directory as one this tool created, so `down --wipe` never deletes anything else.
const MARKER: &str = ".infr-bench-data";

const SCHEMA: &[(&str, &str)] = &[
    ("001_metrics.sql", include_str!("../../../bench/schema/clickhouse/001_metrics.sql")),
    ("002_logs.sql", include_str!("../../../bench/schema/clickhouse/002_logs.sql")),
    ("003_spans.sql", include_str!("../../../bench/schema/clickhouse/003_spans.sql")),
    ("004_flows_changes.sql", include_str!("../../../bench/schema/clickhouse/004_flows_changes.sql")),
    ("005_topology.sql", include_str!("../../../bench/schema/clickhouse/005_topology.sql")),
];
const TEXT_INDEX: (&str, &str) = ("010_text_index.sql", include_str!("../../../bench/schema/clickhouse/010_text_index.sql"));

/// Settings the benchmark relies on. Their effective values go into every result.
const NAMED_SETTINGS: &[&str] = &[
    "async_insert",
    "insert_deduplicate",
    "insert_deduplication_token",
    "deduplicate_blocks_in_dependent_materialized_views",
    "enable_full_text_index",
    "max_threads",
    "max_memory_usage",
    "max_insert_block_size",
];
const NAMED_TABLE_SETTINGS: &[&str] = &["non_replicated_deduplication_window", "parts_to_throw_insert", "parts_to_delay_insert", "index_granularity"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EngineKind {
    ClickHouse,
    VictoriaMetrics,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub cpuset: String,
    pub memory: String,
}

impl Limits {
    /// The headroom profile uses 12 GiB. INFR_BENCH_ENGINE_CPUS selects its CPU list.
    pub fn standard() -> Limits {
        Limits { cpuset: std::env::var("INFR_BENCH_ENGINE_CPUS").ok().filter(|cpus| !cpus.is_empty()).unwrap_or_else(|| "0-5,8-13".into()), memory: "12g".to_string() }
    }
}

#[derive(Clone, Debug)]
pub struct Engine {
    pub kind: EngineKind,
    pub url: String,
    pub container: String,
    pub password: String,
    /// The image the container runs, as `sha256:...`.
    pub digest: String,
    pub database: String,
}

impl Engine {
    /// A client for the benchmark database, as the default user with this start's password.
    pub fn client(&self) -> Client {
        Client::default().with_url(&self.url).with_user("default").with_password(&self.password).with_database(&self.database)
    }
}

/// The repository's `bench` directory: `INFR_BENCH_ROOT`, or the nearest one above the working directory.
pub fn bench_root() -> Result<PathBuf> {
    if let Some(root) = std::env::var_os("INFR_BENCH_ROOT") {
        return Ok(PathBuf::from(root));
    }
    let cwd = std::env::current_dir()?;
    cwd.ancestors()
        .map(|dir| dir.join("bench"))
        .find(|bench| bench.join("schema/clickhouse").is_dir())
        .ok_or_else(|| anyhow!("no bench/schema/clickhouse above {}. Run from the repository or set INFR_BENCH_ROOT", cwd.display()))
}

async fn docker(args: &[&str]) -> Result<String> {
    let out = Command::new("docker").args(args).output().await.context("running docker")?;
    if !out.status.success() {
        bail!("docker {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The digest `tag` is pinned to in `bench/engine/images.lock`. On first use the tag is pulled,
/// and the digest it resolved to is written to the lock, which is then the only thing ever run.
pub async fn pinned_digest(tag: &str) -> Result<String> {
    let lock = bench_root()?.join("engine/images.lock");
    let text = std::fs::read_to_string(&lock).unwrap_or_default();
    if let Some(digest) = text.lines().filter_map(|l| l.split_once(' ')).find(|(t, _)| *t == tag).map(|(_, d)| d.trim().to_string()) {
        return Ok(digest);
    }
    docker(&["pull", "-q", tag]).await?;
    let repo_digest = docker(&["inspect", "--format", "{{index .RepoDigests 0}}", tag]).await?;
    let digest = repo_digest.split_once('@').map(|(_, d)| d.to_string()).ok_or_else(|| anyhow!("no digest for {tag} in {repo_digest:?}"))?;
    std::fs::create_dir_all(lock.parent().expect("the lock has a parent"))?;
    std::fs::write(&lock, format!("{text}{tag} {digest}\n")).with_context(|| format!("writing {}", lock.display()))?;
    Ok(digest)
}

fn new_password() -> Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Keeps the password where the owner can read it back, in `<data dir>/../.secrets/<name>`, mode 0600.
fn save_secret(data_dir: &Path, name: &str, secret: &str) -> Result<()> {
    use std::io::Write;
    let dir = data_dir.parent().unwrap_or(data_dir).join(".secrets");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).with_context(|| format!("writing {}", path.display()))?;
    file.write_all(secret.as_bytes())?;
    Ok(())
}

/// The statements of one schema file. Comment lines are dropped first, so a semicolon in a
/// comment does not split a statement.
fn statements(sql: &str) -> Vec<String> {
    let code: String = sql.lines().filter(|l| !l.trim_start().starts_with("--")).collect::<Vec<_>>().join("\n");
    code.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

async fn apply(client: &Client, file: &str, sql: &str) -> Result<()> {
    for statement in statements(sql) {
        client.query(&statement).execute().await.with_context(|| format!("{file}: {}", statement.lines().next().unwrap_or("")))?;
    }
    Ok(())
}

/// Starts the engine with `data_dir` as its storage and returns once it answers an authenticated
/// query and has its schema. A container left from an earlier start is replaced. The data is kept.
pub async fn up(kind: EngineKind, data_dir: &Path, limits: &Limits, text_index: bool) -> Result<Engine> {
    if kind != EngineKind::ClickHouse {
        bail!("only ClickHouse is built so far");
    }
    let digest = pinned_digest(CLICKHOUSE_IMAGE).await?;
    let repository = CLICKHOUSE_IMAGE.split(':').next().expect("an image name");

    adopt_data_dir(data_dir)?;
    let data = data_dir.join("data").canonicalize()?;
    let password = new_password()?;

    if docker(&["network", "inspect", NETWORK]).await.is_err() {
        docker(&["network", "create", NETWORK]).await?;
    }
    remove_container(CLICKHOUSE_CONTAINER).await?;
    // SAFETY: both calls only read the process's own ids.
    let user = format!("{}:{}", unsafe { libc::getuid() }, unsafe { libc::getgid() });
    let publish = format!("127.0.0.1:{CLICKHOUSE_PORT}:8123");
    let volume = format!("{}:/var/lib/clickhouse", data.display());
    let image = format!("{repository}@{digest}");
    // The password reaches the container through the environment of the docker client, so it
    // never appears on a command line.
    let run = Command::new("docker")
        .args(["run", "-d", "--name", CLICKHOUSE_CONTAINER, "--user", &user])
        .args(["--cpuset-cpus", &limits.cpuset, "--memory", &limits.memory, "--memory-swap", &limits.memory])
        .args(["--network", NETWORK, "-p", &publish, "-v", &volume, "--ulimit", "nofile=262144:262144"])
        .args(["-e", "CLICKHOUSE_PASSWORD", &image])
        .env("CLICKHOUSE_PASSWORD", &password)
        .output()
        .await
        .context("running docker")?;
    if !run.status.success() {
        bail!("starting {CLICKHOUSE_CONTAINER} failed: {}", String::from_utf8_lossy(&run.stderr).trim());
    }

    let engine = Engine {
        kind,
        url: format!("http://127.0.0.1:{CLICKHOUSE_PORT}"),
        container: CLICKHOUSE_CONTAINER.to_string(),
        password,
        digest,
        database: DATABASE.to_string(),
    };
    let admin = Client::default().with_url(&engine.url).with_user("default").with_password(&engine.password);
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        // Each attempt has its own limit, so a server that accepts the connection and then says
        // nothing cannot hold the start past the deadline.
        let attempt = tokio::time::timeout(Duration::from_secs(5), admin.query("SELECT 1").fetch_one::<u8>()).await;
        match attempt {
            Ok(Ok(1)) => break,
            outcome if Instant::now() >= deadline => {
                let logs = docker(&["logs", "--tail", "20", CLICKHOUSE_CONTAINER]).await.unwrap_or_default();
                bail!("ClickHouse did not answer an authenticated query within 90 seconds ({outcome:?}). Last log lines:\n{logs}");
            }
            _ => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
    // Only now is this the password of a running engine, so only now does it replace the saved one.
    save_secret(&data_dir.canonicalize()?, "clickhouse", &engine.password)?;
    admin.query(&format!("CREATE DATABASE IF NOT EXISTS {DATABASE}")).execute().await.context("creating the database")?;
    let client = engine.client();
    for (file, sql) in SCHEMA {
        apply(&client, file, sql).await?;
    }
    // The text index is part of what a run measures, so the data on disk has to match what was
    // asked for. An index added to a table that already holds rows covers only later rows.
    let indexed = client.query("SELECT count() FROM system.data_skipping_indices WHERE database = currentDatabase() AND table = 'logs' AND type = 'text'").fetch_one::<u64>().await? > 0;
    let log_rows = client.query("SELECT count() FROM logs").fetch_one::<u64>().await?;
    match (text_index, indexed) {
        (false, true) => bail!("{} holds data loaded with the text index. Start with --text-index, or wipe it first", data_dir.display()),
        (true, false) if log_rows > 0 => bail!("{} holds {log_rows} log rows loaded without the text index. Wipe it first", data_dir.display()),
        (true, _) => apply(&client, TEXT_INDEX.0, TEXT_INDEX.1).await?,
        (false, false) => {}
    }
    Ok(engine)
}

/// The engine that `up` left running on `data_dir`, found again by a later command. It reads the
/// saved password and checks that the engine answers with it.
pub async fn attach(kind: EngineKind, data_dir: &Path) -> Result<Engine> {
    if kind != EngineKind::ClickHouse {
        bail!("only ClickHouse is built so far");
    }
    let secret = data_dir.canonicalize().with_context(|| format!("no data directory at {}", data_dir.display()))?;
    let secret = secret.parent().unwrap_or(&secret).join(".secrets/clickhouse");
    let password = std::fs::read_to_string(&secret).with_context(|| format!("reading {}. Is the engine up?", secret.display()))?;
    let engine = Engine {
        kind,
        url: format!("http://127.0.0.1:{CLICKHOUSE_PORT}"),
        container: CLICKHOUSE_CONTAINER.to_string(),
        password: password.trim().to_string(),
        digest: pinned_digest(CLICKHOUSE_IMAGE).await?,
        database: DATABASE.to_string(),
    };
    let answer = tokio::time::timeout(Duration::from_secs(5), engine.client().query("SELECT 1").fetch_one::<u8>()).await;
    match answer {
        Ok(Ok(1)) => Ok(engine),
        other => bail!("the engine on {} does not answer with the saved password: {other:?}", data_dir.display()),
    }
}

/// The limits a running container was started with, read back from Docker. A result records
/// what the engine really had, which a later command cannot know any other way.
pub async fn container_limits(name: &str) -> Result<Limits> {
    let out = docker(&["inspect", "--format", "{{.HostConfig.CpusetCpus}} {{.HostConfig.Memory}}", name]).await?;
    let (cpuset, memory) = out.split_once(' ').ok_or_else(|| anyhow!("unexpected docker inspect output: {out}"))?;
    Ok(Limits { cpuset: cpuset.to_string(), memory: format!("{memory} bytes") })
}

/// Stops and removes the engine's container. With `wipe`, also deletes that data directory, but
/// only if this tool created it.
pub async fn down(kind: EngineKind, wipe: Option<&Path>) -> Result<()> {
    if kind != EngineKind::ClickHouse {
        bail!("only ClickHouse is built so far");
    }
    // The data is only deleted once the engine is known to be gone. Deleting under a running
    // engine would destroy a live database.
    remove_container(CLICKHOUSE_CONTAINER).await?;
    match wipe {
        Some(dir) => wipe_data_dir(dir),
        None => Ok(()),
    }
}

/// Removes a container and confirms that Docker no longer lists it.
async fn remove_container(name: &str) -> Result<()> {
    let _ = docker(&["rm", "-f", name]).await;
    let filter = format!("name=^/{name}$");
    let left = docker(&["ps", "-a", "--filter", &filter, "--format", "{{.ID}}"]).await.context("checking that the container is gone")?;
    if !left.is_empty() {
        bail!("container {name} is still there after removal");
    }
    Ok(())
}

/// Makes `dir` the engine's data directory. Only a directory that does not exist yet, is empty,
/// or was made by this tool is accepted, so the marker never lands beside someone else's files.
pub fn adopt_data_dir(dir: &Path) -> Result<()> {
    let ours = dir.join(MARKER).is_file();
    let empty = !dir.exists() || std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?.next().is_none();
    if !ours && !empty {
        bail!("{} already holds files that infr-bench did not put there. Choose an empty directory", dir.display());
    }
    std::fs::create_dir_all(dir.join("data")).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(dir.join(MARKER), "created by infr-bench\n")?;
    Ok(())
}

/// Deletes a data directory, but only one that `adopt_data_dir` marked.
pub fn wipe_data_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if !dir.join(MARKER).is_file() {
        bail!("{} was not created by infr-bench, so it is not deleted", dir.display());
    }
    std::fs::remove_dir_all(dir).with_context(|| format!("deleting {}", dir.display()))
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct NameValue {
    name: String,
    value: String,
}

/// The server version and the effective value of every setting the benchmark relies on.
pub async fn effective_settings(engine: &Engine) -> Result<BTreeMap<String, String>> {
    let client = engine.client();
    let mut out = BTreeMap::new();
    out.insert("version".to_string(), client.query("SELECT version()").fetch_one::<String>().await?);
    out.insert("image_digest".to_string(), engine.digest.clone());
    let quoted = |names: &[&str]| names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ");
    for (table, names, prefix) in [("system.settings", NAMED_SETTINGS, ""), ("system.merge_tree_settings", NAMED_TABLE_SETTINGS, "merge_tree.")] {
        let rows = client.query(&format!("SELECT name, value FROM {table} WHERE name IN ({})", quoted(names))).fetch_all::<NameValue>().await?;
        for row in rows {
            out.insert(format!("{prefix}{}", row.name), row.value);
        }
        // Every named setting must exist in the running engine.
        for name in names {
            out.entry(format!("{prefix}{name}")).or_insert_with(|| "UNKNOWN TO THIS BUILD".to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_files_split_into_statements_and_comments_do_not_split_them() {
        let sql = "-- a comment; with a semicolon\nCREATE TABLE a (x UInt8) ENGINE = Memory;\n\n-- second\nCREATE TABLE b (y UInt8)\nENGINE = Memory;\n";
        assert_eq!(statements(sql), vec!["CREATE TABLE a (x UInt8) ENGINE = Memory", "CREATE TABLE b (y UInt8)\nENGINE = Memory"]);
    }

    #[test]
    fn every_schema_file_holds_at_least_one_statement() {
        for (file, sql) in SCHEMA.iter().chain([&TEXT_INDEX]) {
            assert!(!statements(sql).is_empty(), "{file}");
        }
    }
}
