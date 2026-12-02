//! `infr-server`: takes agents' records, keeps them, and answers questions about them.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use infr_server::enrol::new_token;
use infr_server::pki::Authority;
use infr_server::store_sql::SqlStore;

/// The one tenant there is, until there are more.
const TENANT: &str = "default";

#[derive(Parser)]
#[command(name = "infr-server", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Take records from agents until stopped.
    Serve {
        /// The address to listen on.
        #[arg(long, default_value = "0.0.0.0:7443")]
        listen: String,
        /// Where the server keeps its certificate authority.
        #[arg(long)]
        data: PathBuf,
        /// A name or address agents reach this server by. Give each one.
        #[arg(long = "name", required = true)]
        names: Vec<String>,
        /// How many days an agent's certificate lasts.
        #[arg(long, default_value_t = 30)]
        certificate_days: u64,
        /// How many seconds, instead, for tests of renewal.
        #[arg(long, hide = true)]
        certificate_seconds: Option<u64>,
        /// Where the API answers, in plain HTTP. It has no login, so only a loopback address is
        /// taken, and only a request with the token in `<data>/api-token` is answered.
        #[arg(long, default_value = "127.0.0.1:7480")]
        api: std::net::SocketAddr,
        /// The built page (`ui/dist`), served from the API's address. Without it, the API alone.
        #[arg(long)]
        ui: Option<PathBuf>,
        /// For the lab's test of a crash: die after this many batches are stored and before the last of them is acknowledged.
        #[arg(long, hide = true)]
        crash_after_inserts: Option<u64>,
        /// Where applications send OTLP over HTTP, with TLS by the server's own certificate.
        /// Off unless given. A sender needs a token from `ingest-token`.
        #[arg(long)]
        otlp_listen: Option<String>,
        /// How long the app tables keep their rows, in days: `metrics=30,logs=14,spans=7`.
        #[arg(long, default_value = "metrics=30,logs=14,spans=7", value_parser = infr_server::store::Retention::parse)]
        app_retention_days: infr_server::store::Retention,
        /// A MaxMind-format city database, DB-IP's or MaxMind's, for the geo enricher. Without
        /// one there is no geo enricher; a path that does not open stops the server.
        #[arg(long)]
        geo_db: Option<PathBuf>,
    },
    /// Make a token for a sender of OTLP, such as a collector or a project's app, or revoke the
    /// live token of a name.
    IngestToken {
        /// The sender's name: every row it sends carries it. One live token to a name.
        #[arg(long)]
        name: String,
        /// The workloads its telemetry may be tied to: `cluster:NAME` or `host:ID`. A project's
        /// token may name none.
        #[arg(long, value_parser = infr_server::store::Scope::parse, required_unless_present_any = ["revoke", "project"])]
        scope: Option<infr_server::store::Scope>,
        /// The project whose telemetry it sends, whatever a tie rule says.
        #[arg(long, conflicts_with = "revoke")]
        project: Option<String>,
        /// Register the secret in this private file. The same live credential can be retried.
        #[arg(long, conflicts_with = "revoke")]
        token_file: Option<PathBuf>,
        #[arg(long)]
        revoke: bool,
        /// With `--revoke`: the last live token of a project too.
        #[arg(long, requires = "revoke")]
        last: bool,
    },
    /// List the live ingest tokens, or revoke a sender's, without making or changing any table:
    /// for a start the upgrade stopped because two live tokens share a name.
    IngestTokenRepair {
        /// The sender whose live tokens are revoked.
        #[arg(long, requires = "tenant")]
        revoke_sender: Option<String>,
        #[arg(long)]
        tenant: Option<String>,
    },
    /// Keep OTLP requests as they come, in files, for `load --otlp`: no database, plain HTTP.
    /// Record a local collector mirror for offline loading.
    OtlpCapture {
        #[arg(long)]
        listen: String,
        #[arg(long)]
        out: PathBuf,
        /// A file holding the token senders must give.
        #[arg(long)]
        token_file: PathBuf,
        /// The name the frames give their sender.
        #[arg(long, default_value = "capture")]
        sender: String,
        /// Stop taking requests past this many bytes.
        #[arg(long, default_value_t = 2 << 30)]
        max_bytes: u64,
        /// Stop taking requests when the disk has less than this many bytes free.
        #[arg(long, default_value_t = 10 << 30)]
        min_free_bytes: u64,
        /// For the lab's rehearsal of a slow mirror: wait this long before every answer.
        #[arg(long, hide = true, default_value_t = 0)]
        answer_after_s: u64,
    },
    /// Print the address that opens the page, with the API's token in it. Open it once: the
    /// page takes the token out of the address and keeps it in memory only.
    UiLink {
        #[arg(long, required_unless_present = "token_file", conflicts_with = "token_file")]
        data: Option<PathBuf>,
        /// Open the plain page address and choose this named login file in the page.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// The API's address, as given to `serve`.
        #[arg(long, default_value = "127.0.0.1:7480")]
        api: std::net::SocketAddr,
    },
    /// Store one host's records as many hosts, played many times, straight into the store
    /// through the gateway's own storing: for measuring what answers cost over a long history,
    /// in seconds instead of the replay's minutes. The server must be stopped.
    Load {
        /// A file of version 2 records, one per line, as an agent writes them.
        #[arg(long, required_unless_present = "otlp")]
        records: Option<PathBuf>,
        /// A directory of `otlp-capture` frames, stored as their sender's requests.
        #[arg(long, conflicts_with = "records")]
        otlp: Option<PathBuf>,
        /// The scope the capture's senders are kept with, and tied in: `cluster:NAME` or `host:ID`.
        #[arg(long, default_value = "cluster:default")]
        scope: String,
        #[arg(long, default_value_t = 1)]
        hosts: usize,
        /// How many times the file is played, each carrying on from the last.
        #[arg(long, default_value_t = 1)]
        plays: u64,
        /// Each playing is a run of its own, as an agent restarted.
        #[arg(long)]
        restart: bool,
        /// Every checkpoint is marked cut short.
        #[arg(long)]
        truncated_checkpoints: bool,
        /// How many seconds of the records' own time one batch of one host holds. An agent's
        /// spool holds 2 s; more makes fewer, larger parts in ClickHouse.
        #[arg(long, default_value_t = 60)]
        batch_s: u64,
        /// Store the files as they were recorded, with their own producers, runs and clocks,
        /// instead of as copies: an agent's records file, and its samples file if given.
        #[arg(long)]
        as_recorded: bool,
        /// An agent's samples file, imported with `--as-recorded`.
        #[arg(long, requires = "as_recorded")]
        samples: Option<PathBuf>,
    },
    /// Make a named token for the API, with its scope, and write its secret to a new file of
    /// mode 600, never to the screen; or revoke one. The server takes the change from its next
    /// request. No route makes or lists these tokens.
    ApiToken {
        /// The server's `--data`: the tokens' names, scopes and fingerprints are in its `api-tokens`.
        #[arg(long)]
        data: PathBuf,
        /// The token's name: a change it makes is by `token:NAME`.
        #[arg(long, required_unless_present = "revoke", conflicts_with = "revoke")]
        name: Option<String>,
        /// What it may do: `read`; `dashboards`, to read and write dashboards; or `admin`.
        #[arg(long, value_parser = infr_server::api_tokens::Scope::from_arg, required_unless_present = "revoke", conflicts_with = "revoke")]
        scope: Option<infr_server::api_tokens::Scope>,
        /// The file its secret is written to, made new with mode 600.
        #[arg(long, required_unless_present = "revoke", conflicts_with = "revoke")]
        to: Option<PathBuf>,
        /// Revoke the token of this name instead.
        #[arg(long, value_name = "NAME")]
        revoke: Option<String>,
    },
    /// Print a join token that lets one agent enrol.
    Token {
        #[arg(long)]
        data: PathBuf,
        /// Keep the ticket in a new private file.
        #[arg(long)]
        to: Option<PathBuf>,
        /// How many minutes the token is good for.
        #[arg(long, default_value_t = 60)]
        minutes: u64,
    },
}

/// The API's token: made the first time, readable by the server's user alone, and read from then on.
fn api_token(data: &std::path::Path) -> Result<String, String> {
    infr_server::api_tokens::owner_token_made(data)
}

fn env(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

fn credential(path: &Path) -> Result<String, String> {
    let text = infr_server::pki::read_private(path).map_err(|e| e.to_string())?.ok_or_else(|| format!("no credential at {}", path.display()))?;
    let value = text.trim_end_matches(['\r', '\n']);
    if value.is_empty() || value.contains(['\0', '\r', '\n']) {
        return Err(format!("{} must hold one line with a credential", path.display()));
    }
    Ok(value.to_string())
}

fn postgres_url() -> Result<String, String> {
    let Some(path) = std::env::var_os("INFR_POSTGRES_PASSWORD_FILE") else { return env("INFR_POSTGRES_URL") };
    let password = credential(Path::new(&path))?;
    let encoded: String = form_urlencoded::byte_serialize(password.as_bytes()).collect();
    Ok(format!("postgres://infrensic:{}@127.0.0.1:15432/infrensic", encoded.replace('+', "%20")))
}

async fn store(gateway: bool) -> Result<SqlStore, String> {
    let password = match std::env::var_os("INFR_CLICKHOUSE_PASSWORD_FILE") {
        Some(path) => credential(Path::new(&path))?,
        None => env("INFR_CLICKHOUSE_PASSWORD")?,
    };
    SqlStore::open(&env("INFR_CLICKHOUSE_URL")?, &password, &postgres_url()?, gateway).await.map_err(|e| format!("{e:?}"))
}

/// During an installed upgrade all three listeners serve reads while producers queue writes.
/// Only root can remove the fence. An unreadable fence keeps admission closed.
fn maintenance(router: axum::Router, fence: &Option<PathBuf>) -> axum::Router {
    let Some(path) = fence.clone() else { return router };
    router.layer(axum::middleware::from_fn(move |request: axum::extract::Request, next: axum::middleware::Next| {
        let path = path.clone();
        async move {
            use axum::response::IntoResponse;
            if request.method() != axum::http::Method::GET && path.try_exists().unwrap_or(true) {
                return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "Storage maintenance is in progress. Retry this write.").into_response();
            }
            next.run(request).await
        }
    }))
}

async fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Serve { listen, data, names, certificate_days, certificate_seconds, api, ui, crash_after_inserts, otlp_listen, app_retention_days, geo_db } => {
            if !api.ip().is_loopback() {
                return Err(format!("the API has no login yet and is served on a loopback address only, not {api}"));
            }
            // Before anything else: the owner's token, and a file of API tokens others can read,
            // or one holding the owner's token, stops the server here.
            let token = api_token(&data)?;
            let tokens = infr_server::api_tokens::Tokens::load(&data)?.with_owner(&token)?;
            let geo = match &geo_db {
                Some(path) => Some(Arc::new(infr_server::enrich::Mmdb::open(path)?) as Arc<dyn infr_server::enrich::GeoDb>),
                None => None,
            };
            let enrichers = Arc::new(infr_server::enrich::Enrichers::new(geo));
            let life = Duration::from_secs(certificate_seconds.unwrap_or(certificate_days.max(1) * 86_400).max(1));
            let authority = Authority::open(&data).map_err(|e| e.to_string())?.with_life(life);
            let store = Arc::new(store(true).await?);
            store.set_app_retention(app_retention_days).await.map_err(|e| format!("{e:?}"))?;
            // What a gateway before this one stored and never noted is noted now.
            store.recover(TENANT).await.map_err(|e| format!("{e:?}"))?;
            if let Some(n) = crash_after_inserts {
                infr_server::gateway::crash_after_inserts(n);
            }
            let tcp = tokio::net::TcpListener::bind(&listen).await.map_err(|e| format!("listening on {listen}: {e}"))?;
            let api_tcp = tokio::net::TcpListener::bind(api).await.map_err(|e| format!("listening on {api}: {e}"))?;
            eprintln!("infr-server: agents on {listen} as {}, the API on http://{api}", names.join(", "));
            match &geo_db {
                Some(path) => eprintln!("infr-server: places from {}", path.display()),
                None => eprintln!("infr-server: no geo database: lines and spans are given browsers, not places"),
            }
            let setup = infr_server::api::Setup { enrichers: Arc::clone(&enrichers), ..Default::default() };
            let questions = infr_server::api::router_with(Arc::clone(&store), TENANT.to_string(), token, setup);
            let questions = infr_server::api_doc::with_doc(infr_server::api_tokens::guard(questions, tokens));
            let questions = match ui {
                Some(dir) => infr_server::page::with_page(questions, &dir).map_err(|e| format!("the page in {}: {e}", dir.display()))?,
                None => questions,
            };
            let fence = std::env::var_os("INFR_MAINTENANCE_FILE").map(PathBuf::from);
            let questions = maintenance(questions, &fence);
            let authority = Arc::new(authority);
            let agents = maintenance(infr_server::tls::app(Arc::clone(&store), Arc::clone(&authority)), &fence);
            let agent_tls = authority.server_config(&names).map_err(|e| e.to_string())?;
            let tcp = infr_server::tls::TlsListener::new(tcp, agent_tls).map_err(|e| e.to_string())?;
            let otlp = match &otlp_listen {
                Some(addr) => {
                    let tcp = tokio::net::TcpListener::bind(addr).await.map_err(|e| format!("listening on {addr}: {e}"))?;
                    let config = authority.server_config(&names).map_err(|e| e.to_string())?;
                    eprintln!("infr-server: OTLP on https://{addr}");
                    Some((infr_server::tls::TlsListener::new(tcp, config).map_err(|e| e.to_string())?, maintenance(infr_server::otlp_http::router_with(Arc::clone(&store), enrichers), &fence)))
                }
                None => None,
            };
            let otlp = async move {
                match otlp {
                    Some((listener, app)) => axum::serve(listener, app.into_make_service()).await.map_err(|e| e.to_string()),
                    None => std::future::pending().await,
                }
            };
            let receipts = Arc::clone(&store);
            let reclaim = async move {
                let mut hourly = tokio::time::interval(Duration::from_secs(3600));
                loop {
                    hourly.tick().await;
                    if receipts.expire_receipts(infr_server::otlp_http::now_ns()).await.is_err() {
                        eprintln!("infr-server: expired request receipts could not be reclaimed; the next cleanup will retry");
                    }
                }
            };
            tokio::select! {
                done = reclaim => done,
                served = axum::serve(tcp, agents.into_make_service_with_connect_info::<infr_server::tls::Peer>()) => served.map_err(|e| e.to_string()),
                answered = axum::serve(api_tcp, questions) => answered.map_err(|e| e.to_string()),
                taken = otlp => taken,
            }
        }
        Command::ApiToken { data, name, scope, to, revoke } => {
            let said = match (revoke, name, scope, to) {
                (Some(name), ..) => infr_server::api_tokens::revoke(&data, &name)?,
                (None, Some(name), Some(scope), Some(to)) => infr_server::api_tokens::make(&data, &name, scope, &to)?,
                _ => return Err("give --name, --scope and --to, or --revoke NAME".into()),
            };
            println!("{said}");
            Ok(())
        }
        Command::UiLink { data, token_file, api } => {
            if let Some(path) = token_file {
                credential(&path)?;
                println!("http://{api}/");
            } else {
                println!("http://{api}/#token={}", api_token(&data.ok_or("give --data or --token-file")?)?);
            }
            Ok(())
        }
        Command::IngestToken { name, scope, project, token_file, revoke, last } => {
            use infr_server::store::{Documents, Made, Registry, Revoke};
            let store = store(false).await?;
            if revoke {
                // The name's live sender, by the same step the API takes.
                let senders = store.ingest_senders(TENANT).await.map_err(|e| format!("{e:?}"))?;
                let Some(live) = senders.into_iter().find(|r| r.sender.name == name && !r.revoked) else { return Err(format!("no live token named {name}")) };
                let project = live.sender.project.clone();
                return match store.ingest_token_revoke(TENANT, project.as_deref(), &name, live.sender.id, last).await.map_err(|e| format!("{e:?}"))? {
                    Revoke::Revoked => Ok(()),
                    Revoke::Missing => Err(format!("no live token named {name}")),
                    Revoke::OtherSender => Err(format!("the name {name} now belongs to another sender: revoke it again")),
                    Revoke::LastLive => Err(format!("the last live token of {}: rotate it, or say --last", project.unwrap_or_default())),
                };
            }
            if let Some(p) = &project
                && !matches!(store.doc_head(TENANT, &infr_server::store::DocKey::project(p)).await.map_err(|e| format!("{e:?}"))?, infr_server::store::Head::Live(..))
            {
                return Err(format!("no project named {p}"));
            }
            let (sender, token) = infr_server::store::new_sender(TENANT, &name, scope.unwrap_or(infr_server::store::Scope::None), project.as_deref())?;
            let from_file = token_file.is_some();
            let token = if let Some(path) = token_file {
                let value = credential(&path)?;
                if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(format!("{} must hold a 64-digit hexadecimal ingest token", path.display()));
                }
                if let Some(live) = store.ingest_sender(&infr_server::pki::fingerprint(value.as_bytes())).await.map_err(|e| format!("{e:?}"))? {
                    return if live.tenant == sender.tenant && live.name == sender.name && live.project == sender.project && live.scope == sender.scope {
                        Ok(())
                    } else { Err("the credential already belongs to a different sender".into()) };
                }
                value
            } else { token };
            match store.ingest_token_make(&sender, &infr_server::pki::fingerprint(token.as_bytes())).await.map_err(|e| format!("{e:?}"))? {
                Made::Made => {
                    if !from_file { println!("{token}"); }
                    Ok(())
                }
                Made::NameTaken { project } => Err(infr_server::store::name_taken(&name, project.as_deref())),
            }
        }
        Command::IngestTokenRepair { revoke_sender, tenant } => {
            let repair = SqlStore::repair_connect(&postgres_url()?).await.map_err(|e| format!("{e:?}"))?;
            match (revoke_sender, tenant) {
                (Some(id), Some(tenant)) => {
                    let sender = u128::from_str_radix(&id, 16).ok().filter(|_| id.len() == 32).map(infr_model::v2::Id128).ok_or_else(|| format!("a sender is its ID, 32 hexadecimal digits, not {id:?}"))?;
                    let n = repair.revoke_sender(&tenant, sender).await.map_err(|e| format!("{e:?}"))?;
                    println!("revoked {n} live token{} of the sender {sender} in the tenant {tenant}", if n == 1 { "" } else { "s" });
                    Ok(())
                }
                _ => {
                    for t in repair.live_tokens().await.map_err(|e| format!("{e:?}"))? {
                        println!("{}\t{}\t{}\t{}\t{}", t.tenant, t.name, t.sender, t.scope, t.project.unwrap_or_default());
                    }
                    Ok(())
                }
            }
        }
        Command::OtlpCapture { listen, out, token_file, sender, max_bytes, min_free_bytes, answer_after_s } => {
            let token = std::fs::read_to_string(&token_file).map_err(|e| format!("{}: {e}", token_file.display()))?.trim().to_string();
            if token.len() < 32 {
                return Err(format!("the token in {} is too short to guard anything", token_file.display()));
            }
            let writer = infr_server::capture::Writer::new(&out, max_bytes, min_free_bytes).map_err(|e| format!("{}: {e}", out.display()))?;
            let tcp = tokio::net::TcpListener::bind(&listen).await.map_err(|e| format!("listening on {listen}: {e}"))?;
            eprintln!("infr-server: capturing OTLP on http://{listen} into {}", out.display());
            axum::serve(tcp, infr_server::capture::router(writer, token, sender, TENANT.into(), Duration::from_secs(answer_after_s))).await.map_err(|e| e.to_string())
        }
        Command::Load { records, otlp, scope, hosts, plays, restart, truncated_checkpoints, batch_s, as_recorded, samples } => {
            if let Some(dir) = otlp {
                let store = store(true).await?;
                store.recover(TENANT).await.map_err(|e| format!("{e:?}"))?;
                // Each frame is stored as its own sender's, and each sender is kept with this scope.
                let began = std::time::Instant::now();
                let loaded = infr_server::load::load_capture_dir(&store, &scope, &dir, plays).await?;
                println!("{}", serde_json::json!({ "frames": loaded.frames, "torn_segments": loaded.torn_segments, "loaded": loaded, "seconds": began.elapsed().as_secs_f64() }));
                return Ok(());
            }
            let records = records.ok_or("give --records or --otlp")?;
            let read = |path: &PathBuf| -> Result<Vec<infr_model::v2::Record>, String> {
                let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
                text.lines().filter(|l| !l.trim().is_empty()).map(infr_model::v2::Record::parse).collect::<Result<_, _>>().map_err(|e| format!("{}: {e}", path.display()))
            };
            let file = read(&records)?;
            // One writer: a server running on this database would be another. It prepares an
            // empty pair under that claim, as the server does.
            let store = store(true).await?;
            store.recover(TENANT).await.map_err(|e| format!("{e:?}"))?;
            let began = std::time::Instant::now();
            if as_recorded {
                let mut loaded = infr_server::load::import(&store, TENANT, &file, infr_server::store::Stream::Records, 2_000).await.map_err(|e| format!("{e:?}"))?;
                if let Some(path) = samples {
                    let more = infr_server::load::import(&store, TENANT, &read(&path)?, infr_server::store::Stream::Samples, 2_000).await.map_err(|e| format!("{e:?}"))?;
                    (loaded.records, loaded.batches) = (loaded.records + more.records, loaded.batches + more.batches);
                }
                println!("{}", serde_json::json!({ "records": loaded.records, "batches": loaded.batches, "seconds": began.elapsed().as_secs_f64() }));
                return Ok(());
            }
            let how = infr_server::load::Load { hosts, playing: infr_model::v2::replay::Playing { plays, restart, truncated: truncated_checkpoints }, batch_ns: batch_s.max(1) * 1_000_000_000 };
            let loaded = infr_server::load::load(&store, TENANT, &file, &how).await.map_err(|e| format!("{e:?}"))?;
            println!("{}", serde_json::json!({ "records": loaded.records, "batches": loaded.batches, "seconds": began.elapsed().as_secs_f64() }));
            Ok(())
        }
        Command::Token { data, minutes, to } => {
            let authority = Authority::open(&data).map_err(|e| e.to_string())?;
            let store = store(false).await?;
            let life = Duration::from_secs(minutes.checked_mul(60).ok_or("the join ticket lifetime is too long")?);
            let mut out = to.as_ref().map(|path| std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
                .open(path).map_err(|e| format!("{}: {e}", path.display()))).transpose()?;
            let issued = new_token(&store, &authority, TENANT, life).await.map_err(|e| format!("{e:?}"));
            let written = issued.and_then(|ticket| {
                if let Some(file) = out.as_mut() {
                    writeln!(file, "{ticket}").and_then(|()| file.sync_all()).map_err(|e| format!("writing the join file: {e}"))
                } else {
                    println!("{ticket}");
                    Ok(())
                }
            });
            if written.is_err() && let Some(path) = to { let _ = std::fs::remove_file(path); }
            written
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("infr-server: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod maintenance_tests {
    use axum::{body::Body, http::{Method, Request, StatusCode}};
    use infr_server::store_memory::MemoryStore;
    use tower::ServiceExt;

    #[tokio::test]
    async fn fenced_listeners_serve_reads_and_reopen_writes_only_after_release() {
        let dir = tempfile::tempdir().unwrap();
        let fence = dir.path().join("maintenance");
        std::fs::write(&fence, b"paused").unwrap();
        let api = infr_server::api::router(std::sync::Arc::new(MemoryStore::default()), "default".into(), "fixture".into());
        let router = super::maintenance(api, &Some(fence.clone()));
        let status = async |method| {
            let path = if method == Method::GET { "/v1/projects" } else { "/v1/projects/orchard" };
            let project = r#"{"schema":"infrensic.project/1","name":"orchard","title":"Orchard","landing":"overview","parts":[]}"#;
            let req = Request::builder().method(method).uri(path).header("Authorization", "Bearer fixture")
                .header("If-None-Match", "*").body(Body::from(project)).unwrap();
            router.clone().oneshot(req).await.unwrap().status()
        };
        assert_eq!(status(Method::GET).await, StatusCode::OK);
        for method in [Method::POST, Method::PUT, Method::DELETE] {
            assert_eq!(status(method).await, StatusCode::SERVICE_UNAVAILABLE);
        }
        std::fs::remove_file(fence).unwrap();
        assert_eq!(status(Method::PUT).await, StatusCode::CREATED);
    }
}
