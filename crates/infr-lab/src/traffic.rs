//! A small HTTP service and driver that record their own ground truth.
//!
//! Every server counts who called it, on which connection, and which instance
//! answered each of its own upstream calls. None of that comes from the agent,
//! so it can be used to score the agent.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use infr_model::SockAddr;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub const H_CALLER: &str = "x-infr-caller";
pub const H_CALLER_INSTANCE: &str = "x-infr-caller-instance";
pub const H_INSTANCE: &str = "x-infr-instance";
pub const H_SERVICE: &str = "x-infr-service";

#[derive(Clone, Debug)]
pub struct ServeConfig {
    pub name: String,
    pub instance: String,
    pub listen: SocketAddr,
    /// Base URLs. `/call` on each is called once per inbound `/call`.
    pub upstreams: Vec<String>,
    pub upstream_timeout: Duration,
    /// How many separate connection pools to spread upstream calls over. More pools mean
    /// more connections, so a load-balanced upstream sees every replica used.
    pub upstream_conns: usize,
    pub latency: Duration,
    pub fail_rate: f64,
    pub access_log: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Inbound {
    pub caller: String,
    pub caller_instance: String,
    pub requests: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Outbound {
    pub upstream: String,
    /// The upstream's service name, learned from its first answer.
    pub service: Option<String>,
    pub attempts: u64,
    pub failed: u64,
    pub timeouts: u64,
    pub served_by: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnSeen {
    /// The client address as this server saw it on the socket.
    pub peer: SockAddr,
    pub requests: u64,
}

/// What one server instance knows about its own traffic.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceTruth {
    pub name: String,
    pub instance: String,
    pub inbound: Vec<Inbound>,
    pub outbound: Vec<Outbound>,
    pub conns: Vec<ConnSeen>,
    pub traceparent_requests: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TruthEdge {
    pub client: String,
    pub server: String,
    /// Requests the server received from this client.
    pub requests: u64,
    /// Calls the client counted as failed, including ones that never arrived.
    pub failed: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TruthPair {
    pub client_instance: String,
    pub server_instance: String,
    pub requests: u64,
}

/// One inbound connection as the serving instance saw it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TruthConn {
    pub client_addr: SockAddr,
    pub server_instance: String,
    pub requests: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TruthSet {
    pub edges: Vec<TruthEdge>,
    pub pairs: Vec<TruthPair>,
    pub conns: Vec<TruthConn>,
}

/// One request as the driver experienced it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriveOutcome {
    pub ts_ns: u64,
    /// Zero when no response arrived.
    pub status: u16,
    pub timed_out: bool,
    pub latency_us: u64,
    pub served_by: Option<String>,
    pub route: Option<String>,
}

impl DriveOutcome {
    pub fn failed(&self) -> bool {
        self.timed_out || !(200..400).contains(&self.status)
    }
}

#[derive(Default)]
struct Counters {
    inbound: BTreeMap<(String, String), u64>,
    outbound: BTreeMap<String, Outbound>,
    conns: BTreeMap<SocketAddr, u64>,
    traceparent_requests: u64,
}

#[derive(Clone)]
struct App {
    cfg: Arc<ServeConfig>,
    clients: Arc<Vec<reqwest::Client>>,
    next_client: Arc<AtomicUsize>,
    counters: Arc<Mutex<Counters>>,
}

/// A running server. Dropping the handle stops it.
pub struct ServerHandle {
    pub addr: SocketAddr,
    task: JoinHandle<()>,
}

impl ServerHandle {
    /// Runs until the server stops, which is when the process is killed.
    pub async fn wait(mut self) {
        let _ = (&mut self.task).await;
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("unknown")
}

async fn call(State(app): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    {
        let mut c = app.counters.lock().unwrap();
        let key = (header(&headers, H_CALLER).to_string(), header(&headers, H_CALLER_INSTANCE).to_string());
        *c.inbound.entry(key).or_default() += 1;
        *c.conns.entry(peer).or_default() += 1;
        if headers.contains_key("traceparent") {
            c.traceparent_requests += 1;
        }
    }
    if !app.cfg.latency.is_zero() {
        tokio::time::sleep(app.cfg.latency).await;
    }

    let (mut any_failed, mut any_timeout) = (false, false);
    for upstream in &app.cfg.upstreams {
        let client = &app.clients[app.next_client.fetch_add(1, Ordering::Relaxed) % app.clients.len()];
        let result = client
            .get(format!("{upstream}/call"))
            .header(H_CALLER, &app.cfg.name)
            .header(H_CALLER_INSTANCE, &app.cfg.instance)
            .timeout(app.cfg.upstream_timeout)
            .send()
            .await;
        let (ok, timed_out, served_by, service) = match result {
            Ok(resp) => {
                let served_by = resp.headers().get(H_INSTANCE).and_then(|v| v.to_str().ok()).map(str::to_string);
                let service = resp.headers().get(H_SERVICE).and_then(|v| v.to_str().ok()).map(str::to_string);
                let ok = resp.status().is_success();
                // Read the body so the connection goes back to the pool.
                let body_ok = resp.bytes().await.is_ok();
                (ok && body_ok, false, served_by, service)
            }
            Err(e) => (false, e.is_timeout(), None, None),
        };
        let mut c = app.counters.lock().unwrap();
        let out = c.outbound.entry(upstream.clone()).or_insert_with(|| Outbound { upstream: upstream.clone(), ..Default::default() });
        out.attempts += 1;
        if !ok {
            out.failed += 1;
        }
        if timed_out {
            out.timeouts += 1;
        }
        if let Some(instance) = served_by {
            *out.served_by.entry(instance).or_default() += 1;
        }
        if out.service.is_none() {
            out.service = service;
        }
        any_failed |= !ok;
        any_timeout |= timed_out;
    }

    let mut status = if any_timeout {
        StatusCode::GATEWAY_TIMEOUT
    } else if any_failed {
        StatusCode::BAD_GATEWAY
    } else if app.cfg.fail_rate > 0.0 && fastrand::f64() < app.cfg.fail_rate {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::OK
    };

    if let Some(path) = &app.cfg.access_log {
        let line = format!("{} {} {}\n", now_ns(), peer, status.as_u16());
        let appended = std::fs::OpenOptions::new().create(true).append(true).open(path).and_then(|mut f| f.write_all(line.as_bytes()));
        if appended.is_err() {
            status = StatusCode::INTERNAL_SERVER_ERROR; // a full disk is a fault the caller must see
        }
    }

    let mut response = (status, "ok\n").into_response();
    for (name, value) in [(H_INSTANCE, &app.cfg.instance), (H_SERVICE, &app.cfg.name)] {
        if let Ok(v) = HeaderValue::from_str(value) {
            response.headers_mut().insert(name, v);
        }
    }
    response
}

async fn truth(State(app): State<App>) -> Response {
    let c = app.counters.lock().unwrap();
    let t = ServiceTruth {
        name: app.cfg.name.clone(),
        instance: app.cfg.instance.clone(),
        inbound: c
            .inbound
            .iter()
            .map(|((caller, caller_instance), n)| Inbound { caller: caller.clone(), caller_instance: caller_instance.clone(), requests: *n })
            .collect(),
        outbound: c.outbound.values().cloned().collect(),
        conns: c.conns.iter().map(|(peer, n)| ConnSeen { peer: SockAddr::new(peer.ip(), peer.port()), requests: *n }).collect(),
        traceparent_requests: c.traceparent_requests,
    };
    (StatusCode::OK, serde_json::to_string(&t).unwrap_or_default()).into_response()
}

/// Binds and starts serving. Returns once the listener is bound, so the address is usable at once.
pub async fn serve(cfg: ServeConfig) -> Result<ServerHandle> {
    let listener = TcpListener::bind(cfg.listen).await.with_context(|| format!("binding {}", cfg.listen))?;
    let addr = listener.local_addr()?;
    let clients = (0..cfg.upstream_conns.max(1)).map(|_| reqwest::Client::new()).collect();
    let app = App { cfg: Arc::new(cfg), clients: Arc::new(clients), next_client: Arc::default(), counters: Arc::default() };
    let router = Router::new().route("/call", get(call)).route("/truth", get(truth)).with_state(app);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    Ok(ServerHandle { addr, task })
}

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

#[derive(Clone, Debug)]
pub struct DriveConfig {
    pub name: String,
    pub instance: String,
    /// Base URL. The driver calls `/call` on it.
    pub target: String,
    pub rate: f64,
    pub requests: u64,
    pub timeout: Duration,
    /// Separate connection pools to rotate through, as for `ServeConfig::upstream_conns`.
    pub conns: usize,
}

/// Sends requests on a fixed timetable, whether or not earlier ones have
/// finished, and returns one outcome per request in send order.
pub async fn drive(cfg: DriveConfig) -> Vec<DriveOutcome> {
    drive_until(cfg, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))).await
}

/// The same, ending early once `stop` is set. The requests already sent are waited for and
/// returned, so a run of unknown length can be driven and still keep every outcome.
pub async fn drive_until(cfg: DriveConfig, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Vec<DriveOutcome> {
    let clients: Vec<reqwest::Client> = (0..cfg.conns.max(1)).map(|_| reqwest::Client::new()).collect();
    let start = tokio::time::Instant::now();
    let mut tasks = Vec::with_capacity(cfg.requests.min(1 << 20) as usize);
    for i in 0..cfg.requests {
        tokio::time::sleep_until(start + Duration::from_secs_f64(i as f64 / cfg.rate)).await;
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        let request = clients[i as usize % clients.len()]
            .get(format!("{}/call", cfg.target))
            .header(H_CALLER, &cfg.name)
            .header(H_CALLER_INSTANCE, &cfg.instance)
            .timeout(cfg.timeout);
        tasks.push(tokio::spawn(async move {
            let ts_ns = now_ns();
            let began = Instant::now();
            let (status, timed_out, served_by) = match request.send().await {
                Ok(resp) => {
                    let served_by = resp.headers().get(H_INSTANCE).and_then(|v| v.to_str().ok()).map(str::to_string);
                    let status = resp.status().as_u16();
                    // A response is only a success once all of it arrived. One cut off in its
                    // body is recorded as no response, with the timeout flag if that is what cut it.
                    match resp.bytes().await {
                        Ok(_) => (status, false, served_by),
                        Err(e) => (0, e.is_timeout(), served_by),
                    }
                }
                Err(e) => (0, e.is_timeout(), None),
            };
            DriveOutcome { ts_ns, status, timed_out, latency_us: began.elapsed().as_micros() as u64, served_by, route: None }
        }));
    }
    let mut outcomes = Vec::with_capacity(tasks.len());
    for t in tasks {
        if let Ok(o) = t.await {
            outcomes.push(o);
        }
    }
    outcomes
}

/// Reads one server's `/truth`.
pub async fn fetch_truth(base_url: &str) -> Result<ServiceTruth> {
    let body = reqwest::Client::new().get(format!("{base_url}/truth")).send().await?.bytes().await?;
    serde_json::from_slice(&body).context("parsing /truth")
}

/// Fetches a URL and returns its body, for use where no other HTTP client exists.
pub async fn get_body(url: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&reqwest::Client::new().get(url).send().await?.bytes().await?).into_owned())
}

/// Merges every server's own counters and the driver's outcomes into one truth set.
pub fn collect(services: &[ServiceTruth], driver: &str, outcomes: &[DriveOutcome]) -> TruthSet {
    let mut edges: BTreeMap<(String, String), TruthEdge> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut conns = Vec::new();
    for s in services {
        for i in &s.inbound {
            edges
                .entry((i.caller.clone(), s.name.clone()))
                .or_insert_with(|| TruthEdge { client: i.caller.clone(), server: s.name.clone(), requests: 0, failed: 0 })
                .requests += i.requests;
            *pairs.entry((i.caller_instance.clone(), s.instance.clone())).or_default() += i.requests;
        }
        for c in &s.conns {
            conns.push(TruthConn { client_addr: c.peer, server_instance: s.instance.clone(), requests: c.requests });
        }
    }
    // Failures are known to the caller, not the server, since a failed call may never have arrived.
    for s in services {
        for o in &s.outbound {
            if let Some(server) = &o.service
                && let Some(edge) = edges.get_mut(&(s.name.clone(), server.clone()))
            {
                edge.failed += o.failed;
            }
        }
    }
    let driver_failed = outcomes.iter().filter(|o| o.failed()).count() as u64;
    for edge in edges.values_mut().filter(|e| e.client == driver) {
        edge.failed += driver_failed;
    }
    TruthSet {
        edges: edges.into_values().collect(),
        pairs: pairs
            .into_iter()
            .map(|((client_instance, server_instance), requests)| TruthPair { client_instance, server_instance, requests })
            .collect(),
        conns,
    }
}

/// What a run of the driver achieved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriveSummary {
    pub sent: u64,
    pub failed: u64,
    pub timed_out: u64,
    /// From the first request sent to the last.
    pub seconds: f64,
    /// Successful requests per second over that time.
    pub achieved_rps: f64,
    /// Latency percentiles over requests that got an answer.
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
}

pub fn summarize(outcomes: &[DriveOutcome]) -> DriveSummary {
    let failed = outcomes.iter().filter(|o| o.failed()).count() as u64;
    let first = outcomes.iter().map(|o| o.ts_ns).min().unwrap_or(0);
    let last = outcomes.iter().map(|o| o.ts_ns).max().unwrap_or(0);
    let seconds = (last - first) as f64 / 1e9;
    let mut answered: Vec<u64> = outcomes.iter().filter(|o| !o.timed_out && o.status != 0).map(|o| o.latency_us).collect();
    answered.sort_unstable();
    // Nearest-rank percentile.
    let percentile = |p: f64| match answered.len() {
        0 => 0.0,
        n => answered[(((p / 100.0) * n as f64).ceil() as usize).clamp(1, n) - 1] as f64 / 1000.0,
    };
    DriveSummary {
        sent: outcomes.len() as u64,
        failed,
        timed_out: outcomes.iter().filter(|o| o.timed_out).count() as u64,
        seconds,
        achieved_rps: if seconds > 0.0 { (outcomes.len() as u64 - failed) as f64 / seconds } else { 0.0 },
        p50_ms: percentile(50.0),
        p95_ms: percentile(95.0),
        p99_ms: percentile(99.0),
    }
}
