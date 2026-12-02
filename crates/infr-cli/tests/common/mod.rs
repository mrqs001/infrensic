//! What infr's integration suites share.
//!
//! - `Server::start()`: the API in this process, on the memory store, at `127.0.0.1:0`, built as
//!   `infr-server serve` builds it (`api_doc::with_doc(api_tokens::guard(api::router_with(…)))`),
//!   with a random 64-character token in a file of mode 600. Seed it with the server's own
//!   seeds, `seed::…`, run by `Server::run`.
//! - `Server::infr(args)` runs the built `infr` against it, in an environment of its own: HOME
//!   is the server's `home`, INFR_URL and INFR_TOKEN_FILE are the server's, and nothing else is
//!   inherited. `infr_bare` sets HOME alone, and the variables given.
//! - `canned(answers)`: a server that gives fixed answers and records each request, for a
//!   status or a shape the memory store does not give.
//! - Every run is checked for every secret the test knows (`Server::secret` adds more): no
//!   output of infr may hold one.
#![allow(dead_code)]

/// The server's own seeds and helpers, read only: `seed::projects_seed`, `seed::make_project`,
/// `seed::PROJECT_P`…
#[path = "../../../infr-server/tests/common/mod.rs"]
pub mod seed;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use infr_server::store_memory::MemoryStore;

/// The tenant `infr-server serve` serves.
pub const TENANT: &str = "default";

/// The API in this process.
pub struct Server {
    /// `http://127.0.0.1:PORT`.
    pub url: String,
    pub store: Arc<MemoryStore>,
    /// HOME for every run of infr: its config file is `home/.config/infrensic/infr.toml`.
    pub home: tempfile::TempDir,
    /// The server's `--data`, where its API token is, and the named tokens in `api-tokens`.
    pub data: PathBuf,
    /// The owner's token, mode 600.
    pub token_file: PathBuf,
    token: String,
    secrets: Mutex<Vec<String>>,
    runtime: tokio::runtime::Runtime,
}

/// What a run of infr gave.
#[derive(Debug)]
pub struct Ran {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    /// The JSON on standard output.
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| panic!("infr's standard output is not JSON ({e}): {}", self.stdout))
    }
}

/// A random token, 64 hexadecimal digits, as the server makes its own.
pub fn random_token() -> String {
    infr_server::pki::random_bytes::<32>().unwrap().iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes `text` to `path` with `mode`, making its directory.
pub fn write_mode(path: &Path, text: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

impl Server {
    pub fn start() -> Server {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let token = random_token();
        let token_file = data.join("api-token");
        write_mode(&token_file, &token, 0o600);
        let store = Arc::new(MemoryStore::default());
        let api = infr_server::api::router_with(Arc::clone(&store), TENANT.to_string(), token.clone(), infr_server::api::Setup::default());
        let app = infr_server::api_doc::with_doc(infr_server::api_tokens::guard(api, infr_server::api_tokens::Tokens::load(&data).unwrap()));
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        runtime.spawn(async move { axum::serve(listener, app).await });
        Server { url, store, home, data, token_file, secrets: Mutex::new(vec![token.clone()]), token, runtime }
    }

    /// The owner's token: for writing a config that holds it, and for checking it is never shown.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// One more text no output of infr may hold.
    pub fn secret(&self, s: &str) {
        self.secrets.lock().unwrap().push(s.to_string());
    }

    /// A future run on the server's runtime: for seeding its store.
    pub fn run<F: std::future::Future>(&self, f: F) -> F::Output {
        self.runtime.block_on(f)
    }

    /// The projects `p` and `q` of the server's seeds, made through its API, as an owner would.
    pub fn with_projects(&self) {
        let app = infr_server::api::router(Arc::clone(&self.store), TENANT.into(), "t".into());
        self.run(async {
            seed::make_project(&app, seed::PROJECT_P).await;
            seed::make_project(&app, seed::PROJECT_Q).await;
        });
    }

    /// The config file infr reads in every run.
    pub fn config_path(&self) -> PathBuf {
        self.home.path().join(".config/infrensic/infr.toml")
    }

    /// infr against this server: INFR_URL and INFR_TOKEN_FILE are its.
    pub fn infr(&self, args: &[&str]) -> Ran {
        let file = self.token_file.display().to_string();
        self.infr_bare(args, &[("INFR_URL", &self.url), ("INFR_TOKEN_FILE", &file)], None)
    }

    /// infr with HOME and the variables given alone, and `stdin` on its standard input.
    pub fn infr_bare(&self, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> Ran {
        let mut command = Command::new(env!("CARGO_BIN_EXE_infr"));
        command.args(args).env_clear().env("HOME", self.home.path()).envs(env.iter().copied()).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        if let Some(bytes) = stdin {
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        let done = child.wait_with_output().unwrap();
        let ran = Ran { status: done.status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&done.stdout).into_owned(), stderr: String::from_utf8_lossy(&done.stderr).into_owned() };
        self.check(&ran, args);
        ran
    }

    /// No output holds a secret. The failure shows the output with each secret hidden.
    pub fn check(&self, ran: &Ran, args: &[&str]) {
        for secret in self.secrets.lock().unwrap().iter() {
            if ran.stdout.contains(secret.as_str()) || ran.stderr.contains(secret.as_str()) {
                let hide = |s: &str| s.replace(secret.as_str(), "[A SECRET]");
                panic!("infr {args:?} printed a secret:\nstdout: {}\nstderr: {}", hide(&ran.stdout), hide(&ran.stderr));
            }
        }
    }
}

// ---- A server of fixed answers. ----

/// A request a canned server was sent.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    /// With its query.
    pub path: String,
    /// Each header, its name in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// One fixed answer: to `method` on a path that begins with `path`.
#[derive(Clone, Debug)]
pub struct Canned {
    pub method: &'static str,
    pub path: &'static str,
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
    /// Extra headers, such as `ETag`.
    pub headers: Vec<(&'static str, String)>,
}

impl Canned {
    /// A JSON answer.
    pub fn json(method: &'static str, path: &'static str, status: u16, body: serde_json::Value) -> Canned {
        Canned { method, path, status, content_type: "application/json", body: body.to_string(), headers: Vec::new() }
    }
}

/// A server on `127.0.0.1:0` that gives the first answer whose method and path match, else a
/// 404 in JSON, and records each request.
pub struct CannedServer {
    pub url: String,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

pub fn canned(answers: Vec<Canned>) -> CannedServer {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(request) = read_request(&mut stream) else { continue };
            let answer = answers.iter().find(|a| a.method == request.method && request.path.starts_with(a.path)).cloned().unwrap_or_else(|| Canned::json("", "", 404, serde_json::json!({ "error": "no canned answer" })));
            kept.lock().unwrap().push(request);
            let reason = match answer.status {
                200 => "OK",
                _ => "Answer",
            };
            let mut head = format!("HTTP/1.1 {} {reason}\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n", answer.status, answer.content_type, answer.body.len());
            for (k, v) in &answer.headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(answer.body.as_bytes()));
        }
    });
    CannedServer { url, seen }
}

fn read_request(stream: &mut std::net::TcpStream) -> Option<Seen> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, path) = (words.next()?.to_string(), words.next()?.to_string());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let length = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Seen { method, path, headers, body })
}

/// A loopback port nothing listens on, for a server that is down.
pub fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}
