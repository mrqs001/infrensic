//! The client: where the server is, the token it is asked with, and what it answers.
//!
//! **The server and the token, first found wins**:
//! - the token: `--token-file PATH`; `INFR_TOKEN_FILE`; `INFR_TOKEN`; the config file's `token`
//!   or `token_file`. There is no flag that takes a token's value: a command's arguments are
//!   shown by `ps` to every user;
//! - the address: `--url`; `INFR_URL`; the config file's `url`; `http://127.0.0.1:7480`;
//! - the config file is `$XDG_CONFIG_HOME/infrensic/infr.toml`, or
//!   `$HOME/.config/infrensic/infr.toml` when `XDG_CONFIG_HOME` is unset or not absolute. It is
//!   TOML with `url`, and `token` or `token_file`, and nothing else. A relative `token_file` is
//!   read from the config file's directory. It is read only when something is still to be found
//!   after the flags and the environment. An empty environment variable is an unset one.
//!
//! **The checks,** each made before any connection, each a refusal with status 2:
//! - a config file or token file that its group or other users can read is refused, with the
//!   `chmod` that fixes it. A file must be a regular file; a link to one is followed, and the
//!   mode checked is the file's own;
//! - a token is one line of visible ASCII; what is around it is trimmed;
//! - the address is `http://HOST[:PORT]`, with no path, user or query. HOST is a loopback
//!   address (`127.0.0.0/8`, `::1`), or `localhost` when every address it resolves to is a
//!   loopback one. `https://` is refused too: this build has no TLS, and the API is served on
//!   loopback until it does. The addresses checked are the only ones infr ever connects to,
//!   for every request of the process's life: `localhost` is resolved once, and never again;
//! - a refusal of an address names the part that is wrong, and never repeats the address.
//!
//! **Resolution is lazy:** a `Client` looks for the server and token on its first request, so
//! a command that sends none (such as `skill`) needs no token.
//!
//! **Requests** go through `ureq` with no proxy (the environment's proxy settings would send
//! the token to the proxy), no redirect followed, 5 s to connect, 120 s for an answer, and an
//! answer of at most 64 MiB. Each request is its own connection, and a write with no body says
//! so (`Content-Length: 0`). A read (GET, HEAD) whose connection is closed before any answer is
//! asked once more; a write never is, and its refusal says it may have been taken.
//!
//! **The token** is never printed, logged or put in a refusal: it lives in a `Secret`, whose
//! `Debug` hides it, and which only this file reads. Every credential this process accepts or
//! is issued is registered whole (`register_secret`), and a token shorter than
//! `SHORTEST_TOKEN` is refused. `out::scrub` hides each in every decoded value before anything
//! formats, escapes or cuts it, and `redact` in every byte infr prints, as a last guard.

use std::io::Read;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The address when none is given: the lab's, and a default install's.
pub const DEFAULT_URL: &str = "http://127.0.0.1:7480";
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
pub const BODY_LIMIT: u64 = 64 << 20;
/// The most a token file or config file is read for.
const FILE_LIMIT: u64 = 64 << 10;

// ---- Exit statuses and refusals. ----

/// What infr's exit status says. Scripts and the skill depend on these numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// 0: done.
    Done = 0,
    /// 1: not taken: a 422 with problems, or `verify` found a panel refused, waiting or empty.
    NotTaken = 1,
    /// 2: invalid usage, configuration or an unavailable command.
    Usage = 2,
    /// 3: stale or a conflict (412, 409): read again.
    Stale = 3,
    /// 4: refused (400, 401, 403, 404, and any other 4xx).
    Refused = 4,
    /// 5: not now (503, any other 5xx, no connection, a time-out).
    NotNow = 5,
}

impl Exit {
    /// The status an HTTP answer gives.
    pub fn of_http(status: u16) -> Exit {
        match status {
            200..=299 => Exit::Done,
            422 => Exit::NotTaken,
            409 | 412 => Exit::Stale,
            400..=499 => Exit::Refused,
            _ => Exit::NotNow,
        }
    }

    pub fn code(self) -> u8 {
        self as u8
    }
}

/// One problem, at its JSON pointer, as the server says it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub at: String,
    pub why: String,
}

/// Why a command did not do what it was asked: the server's words, or infr's own.
#[derive(Clone, Debug)]
pub struct Refusal {
    pub exit: Exit,
    /// The HTTP status, when the server answered.
    pub http: Option<u16>,
    /// The server's `error`, unchanged, or infr's own words.
    pub error: String,
    /// The server's `problems`, each at its pointer.
    pub problems: Vec<Problem>,
    /// The server's whole answer, when it was a JSON object: `current()` reads its `current`.
    pub body: Option<Box<Value>>,
    /// An operation's whole answer given with a status that is not 0, such as `verify`'s when
    /// a panel is refused: printed as the operation's answer, by its text form or as JSON.
    pub answer: Option<Box<Value>>,
}

/// The diagnostic for an unavailable command (exit status 2).
pub const NOT_BUILT: &str = "this command is not built yet";

impl Refusal {
    /// infr's own refusal.
    pub fn new(exit: Exit, words: impl Into<String>) -> Refusal {
        Refusal { exit, http: None, error: words.into(), problems: Vec::new(), body: None, answer: None }
    }

    /// The server's `current`, when it gave one: what to read again at.
    pub fn current(&self) -> Option<&Value> {
        self.body.as_deref()?.get("current").filter(|c| !c.is_null())
    }

    /// Usage or configuration: status 2.
    pub fn usage(words: impl Into<String>) -> Refusal {
        Refusal::new(Exit::Usage, words)
    }

    /// An unavailable command has exit status 2.
    pub fn not_built() -> Refusal {
        Refusal::usage(NOT_BUILT)
    }

    /// No answer now: status 5. The words say what was not reached and why.
    pub fn not_now(words: impl Into<String>) -> Refusal {
        Refusal::new(Exit::NotNow, format!("not now: {}", words.into()))
    }

    /// An operation's answer, with a status that is not 0 (`verify`'s 1).
    pub fn with_answer(exit: Exit, words: impl Into<String>, answer: Value) -> Refusal {
        Refusal { answer: Some(Box::new(answer)), ..Refusal::new(exit, words) }
    }

    /// The refusal an answer that is not 2xx gives: the server's words, unchanged.
    pub fn from_answer(a: &Answer) -> Refusal {
        let body = serde_json::from_slice::<Value>(&a.body).ok().filter(Value::is_object);
        let error = body.as_ref().and_then(|b| b["error"].as_str()).map(str::to_string).unwrap_or_else(|| {
            let reason = ureq::http::StatusCode::from_u16(a.status).ok().and_then(|s| s.canonical_reason()).unwrap_or("");
            format!("the server answered {} {} with {} {reason}, and no words of its own", a.method, a.path, a.status).replace(" ,", ",")
        });
        let problems = body.as_ref().and_then(|b| b.get("problems")).and_then(|p| serde_json::from_value::<Vec<Problem>>(p.clone()).ok()).unwrap_or_default();
        Refusal { exit: Exit::of_http(a.status), http: Some(a.status), error, problems, body: body.map(Box::new), answer: None }
    }

    /// The refusal as `--json` prints it, and as an MCP tool's error is made from: the server's
    /// body unchanged with `status` (the HTTP status, or null when the server gave none) and
    /// `exit` (infr's status) added; infr's own is `{ error, status: null, exit }`.
    pub fn to_json(&self) -> Value {
        let mut out = match self.body.as_deref() {
            Some(Value::Object(o)) => o.clone(),
            _ => {
                let mut o = Map::new();
                o.insert("error".into(), json!(self.error));
                if !self.problems.is_empty() {
                    o.insert("problems".into(), json!(self.problems));
                }
                o
            }
        };
        out.insert("status".into(), json!(self.http));
        out.insert("exit".into(), json!(self.exit.code()));
        Value::Object(out)
    }

    /// The refusal in words: the server's after its status, then each problem on its own line
    /// at its pointer; infr's own after `infr: `.
    pub fn text(&self) -> String {
        let mut out = match self.http {
            Some(status) => {
                let class = match status {
                    422 => "not taken",
                    412 => "stale",
                    409 => "conflict",
                    400..=499 => "refused",
                    _ => "not now",
                };
                format!("infr: {class} ({status}): {}\n", self.error)
            }
            None => format!("infr: {}\n", self.error),
        };
        for p in &self.problems {
            out.push_str(&format!("  {}  {}\n", p.at, p.why));
        }
        out
    }
}

// ---- The token, kept out of sight. ----

/// A token. Its `Debug` hides it, and only this file reads it.
#[derive(Clone)]
pub struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([token])")
    }
}

/// Every credential this process accepted or was issued, whole: what `redact` and
/// `out::scrub` hide.
static SECRETS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The shortest token infr accepts. A shorter one is refused as configuration (status 2), not
/// skipped: every credential infr holds is hidden in all it prints, and hiding a few letters
/// would hide them in ordinary words too. The server's own tokens are 64 characters.
pub const SHORTEST_TOKEN: usize = 8;

/// Registers a credential this process holds, whole and of any length, so that nothing infr
/// prints, writes or answers holds it from then on. Call it the moment a credential is issued
/// (`token make`'s new secret), before anything of the answer that carries it is formatted,
/// escaped, cut or written. An empty text is no credential and is not registered.
pub fn register_secret(secret: &str) {
    if secret.is_empty() {
        return;
    }
    let mut kept = SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    if !kept.iter().any(|k| k == secret) {
        kept.push(secret.to_string());
        // The longest first, so that one credential inside another is hidden whole.
        kept.sort_by_key(|k| std::cmp::Reverse(k.len()));
    }
}

/// Whether a text holds a credential this process holds.
pub fn holds_secret(text: &str) -> bool {
    let kept = SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    kept.iter().any(|k| text.contains(k.as_str()))
}

/// The text with every credential this process holds put as `[token]`. `out::scrub` applies it
/// to each decoded value before anything formats it, and `out.rs` to every byte infr prints,
/// as a last guard.
pub fn redact(text: &str) -> String {
    let kept = SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = text.to_string();
    for token in kept.iter() {
        if out.contains(token.as_str()) {
            out = out.replace(token.as_str(), "[token]");
        }
    }
    out
}

/// A token read from `from`: trimmed, one line of visible ASCII, and never shown in the words.
fn token_of(text: &str, from: &str) -> Result<Secret, Refusal> {
    let token = text.trim();
    if token.is_empty() {
        return Err(Refusal::usage(format!("{from} holds no token")));
    }
    if !token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(Refusal::usage(format!("{from} holds more than a token: a token is one line of letters, digits and signs, with no space")));
    }
    if token.len() < SHORTEST_TOKEN {
        return Err(Refusal::usage(format!(
            "{from} holds a token of fewer than {SHORTEST_TOKEN} characters, which infr does not take: infr hides every token it holds in all it prints, and so short a one would hide ordinary words. The server's own tokens are 64 characters"
        )));
    }
    register_secret(token);
    Ok(Secret(token.to_string()))
}

// ---- Where to look. ----

/// Where infr looks for the server and the token, as the flags and the environment give them.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// `--url`.
    pub url: Option<String>,
    /// `--token-file`.
    pub token_file: Option<PathBuf>,
    /// `INFR_URL`.
    pub env_url: Option<String>,
    /// `INFR_TOKEN_FILE`.
    pub env_token_file: Option<PathBuf>,
    /// `INFR_TOKEN`.
    pub env_token: Option<Secret>,
    /// `XDG_CONFIG_HOME`.
    pub xdg_config_home: Option<PathBuf>,
    /// `HOME`.
    pub home: Option<PathBuf>,
}

impl Sources {
    /// The flags given, and this process's environment.
    pub fn from_process(url: Option<String>, token_file: Option<PathBuf>) -> Sources {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        // A token this process holds is hidden in all it prints even when a token file wins
        // over it, and so is never sent: a server that knows it could still say it back.
        if let Some(t) = var("INFR_TOKEN").as_deref().map(str::trim).filter(|t| t.len() >= SHORTEST_TOKEN) {
            register_secret(t);
        }
        Sources {
            url,
            token_file,
            env_url: var("INFR_URL"),
            env_token_file: var("INFR_TOKEN_FILE").map(PathBuf::from),
            env_token: var("INFR_TOKEN").map(Secret),
            xdg_config_home: var("XDG_CONFIG_HOME").map(PathBuf::from),
            home: var("HOME").map(PathBuf::from),
        }
    }

    /// The config file's path, whether or not it is there.
    pub fn config_path(&self) -> Option<PathBuf> {
        match (&self.xdg_config_home, &self.home) {
            (Some(x), _) if x.is_absolute() => Some(x.join("infrensic/infr.toml")),
            (_, Some(h)) => Some(h.join(".config/infrensic/infr.toml")),
            _ => None,
        }
    }
}

/// The config file, as written.
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_file: Option<PathBuf>,
}

/// A path as a shell reads it.
fn shell_quote(path: &Path) -> String {
    let text = path.display().to_string();
    if text.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+~:@%=,".contains(&b)) { text } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

/// A file readable by its owner alone, read whole; None when it is not there.
fn read_private(path: &Path, what: &str) -> Result<Option<String>, Refusal> {
    let file = match infr_server::pki::open_credential(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Refusal::usage(format!("the {what} {} is not read: {e}", path.display()))),
    };
    let meta = file.metadata().map_err(|e| Refusal::usage(format!("the {what} {} is not read: {e}", path.display())))?;
    match infr_server::pki::private(&meta) {
        Ok(()) => {}
        Err(infr_server::pki::NotPrivate::NotFile) => return Err(Refusal::usage(format!("the {what} {} is not a file", path.display()))),
        Err(infr_server::pki::NotPrivate::Open(mode)) => {
            return Err(Refusal::usage(format!(
                "the {what} {} can be read by other users than its owner (its mode is {mode:03o}), and it holds the API's token: run chmod 600 {}",
                path.display(),
                shell_quote(path)
            )));
        }
        Err(why) => return Err(Refusal::usage(format!("the {what} {} {why}, and it holds the API's token", path.display()))),
    }
    let mut text = String::new();
    file.take(FILE_LIMIT).read_to_string(&mut text).map_err(|_| Refusal::usage(format!("the {what} {} is not text infr reads", path.display())))?;
    Ok(Some(text))
}

/// A token file's path as a refusal says it: whole, unless its last part is as long as a token
/// and may be one, given where its file's path was wanted. That part is then not shown.
fn token_file_named(path: &Path) -> String {
    match path.file_name().map(|n| n.len()) {
        Some(n) if n >= 32 => match path.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => format!("in {} (its name is not shown: it is as long as a token, and may be one)", dir.display()),
            None => "(its name is not shown: it is as long as a token, and may be one)".to_string(),
        },
        _ => path.display().to_string(),
    }
}

fn token_file(path: &Path, given_by: &str) -> Result<Secret, Refusal> {
    let read = std::fs::metadata(path).map_err(|e| e.kind());
    if let Err(kind) = read {
        let named = token_file_named(path);
        return Err(Refusal::usage(match kind {
            std::io::ErrorKind::NotFound => format!("the token file {named}, given by {given_by}, is not there: {given_by} takes the path of a file that holds the token"),
            _ => format!("the token file {named}, given by {given_by}, is not read: {}", std::io::Error::from(kind)),
        }));
    }
    match read_private(path, "token file")? {
        Some(text) => token_of(&text, &format!("the token file {}", path.display())),
        None => Err(Refusal::usage(format!("the token file {}, given by {given_by}, is not there", token_file_named(path)))),
    }
}

/// The config file's line a byte offset is on.
fn line_of(text: &str, offset: usize) -> usize {
    text.as_bytes()[..offset.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1
}

fn read_config(path: &Path) -> Result<Option<Config>, Refusal> {
    let Some(text) = read_private(path, "config file")? else { return Ok(None) };
    // The parser's own words may quote the file, and so the token: they are never shown.
    toml::from_str::<Config>(&text).map(Some).map_err(|e| {
        let at = e.span().map(|s| format!(" (line {})", line_of(&text, s.start))).unwrap_or_default();
        Refusal::usage(format!("the config file {} is not one infr reads{at}: it is TOML with url, and token or token_file, and nothing else", path.display()))
    })
}

/// What a refused address is told to give instead.
const GIVE: &str = "give the API's address up to its port, such as http://127.0.0.1:7480";

/// An address checked: `http://HOST:PORT`, HOST a loopback address, or `localhost` when every
/// address `lookup` resolves it to is a loopback one. Those addresses are kept: they are the
/// only ones the client ever connects to (`Pinned`).
///
/// A refusal names the part of the address that is wrong and never repeats the address, nor its
/// user, password, path, query or fragment: an address copied from the page's login link holds
/// a token after its `#`, and a user's part may hold a password. Only HOST is said, when it is
/// not a loopback one.
fn checked(url: &str, lookup: &Lookup<'_>) -> Result<Checked, Refusal> {
    let lower = url.to_ascii_lowercase();
    let rest = if lower.starts_with("http://") {
        &url[7..]
    } else if lower.starts_with("https://") {
        return Err(Refusal::usage(format!("infr has no TLS yet, so it does not take an https:// address: give the API's plain http:// address on this machine's loopback, such as {DEFAULT_URL}")));
    } else {
        return Err(Refusal::usage(format!("infr takes the API's address as http://HOST:PORT, such as {DEFAULT_URL}, and the address given does not begin with http://")));
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        return Err(Refusal::usage(format!("the address has a user or a password in it, before an @, which an API address does not: {GIVE}")));
    }
    let fragment = tail.find('#');
    let before_fragment = &tail[..fragment.unwrap_or(tail.len())];
    let query = before_fragment.find('?');
    let path = &before_fragment[..query.unwrap_or(before_fragment.len())];
    let mut wrong = Vec::new();
    if !(path.is_empty() || path == "/") {
        wrong.push("a path, after the port");
    }
    if query.is_some() {
        wrong.push("a query, after a ?");
    }
    if fragment.is_some() {
        wrong.push("a fragment, after a #");
    }
    if !wrong.is_empty() {
        let parts = match wrong.as_slice() {
            [one] => one.to_string(),
            [init @ .., last] => format!("{} and {last}", init.join(", ")),
            [] => unreachable!(),
        };
        return Err(Refusal::usage(format!("the address has {parts}, which an API address does not: {GIVE}")));
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let close = inner.find(']').ok_or_else(|| Refusal::usage("the address's host begins with [ and has no closing ]: an IPv6 address is written as http://[::1]:7480"))?;
        let after = &inner[close + 1..];
        if !(after.is_empty() || after.starts_with(':')) {
            return Err(Refusal::usage("the address has more after its IPv6 host's ] than :PORT: an IPv6 address is written as http://[::1]:7480"));
        }
        (&inner[..close], after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let port: u16 = match port {
        Some(p) => p.parse().ok().filter(|p| *p > 0).ok_or_else(|| Refusal::usage(format!("the address's port is not a number from 1 to 65535: {GIVE}")))?,
        None => 80,
    };
    let addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) if host.eq_ignore_ascii_case("localhost") => lookup(host, port).unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    if addrs.is_empty() || !addrs.iter().all(|a| loopback(a.ip())) {
        return Err(Refusal::usage(format!(
            "infr sends the token over plain HTTP to this machine's loopback alone, and {host} is not a loopback address: the API is served on loopback until it has TLS"
        )));
    }
    Ok(Checked { base: format!("http://{authority}"), authority: authority.to_string(), addrs })
}

/// The base of every request, from an address: `http://HOST:PORT`, HOST a loopback address.
/// See `checked`, whose words a refusal is.
pub fn base_of(url: &str) -> Result<String, Refusal> {
    checked(url, &system_lookup).map(|c| c.base)
}

/// An address checked: its base, its authority as given, and the loopback addresses its host
/// was resolved to, once.
#[derive(Debug)]
struct Checked {
    base: String,
    authority: String,
    addrs: Vec<SocketAddr>,
}

/// How a host's name is resolved: the system's resolver, or a test's.
type Lookup<'a> = dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + 'a;

fn system_lookup(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    (host, port).to_socket_addrs().map(Iterator::collect)
}

fn loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    }
}

/// The resolver `ureq` is given: it answers the addresses checked when the client was resolved,
/// for every connection of the process's life, and never asks the system again. So a name whose
/// answer changes after the check (`localhost` from a resolver an attacker can sway) cannot send
/// the token off loopback. The request keeps its address as given, so its Host header does,
/// and so would a certificate's check against the name, were there TLS. A request to any other
/// scheme or authority has no address at all.
#[derive(Debug)]
struct Pinned {
    authority: String,
    addrs: Vec<SocketAddr>,
}

impl ureq::unversioned::resolver::Resolver for Pinned {
    fn resolve(&self, uri: &ureq::http::Uri, _: &ureq::config::Config, _: ureq::unversioned::transport::NextTimeout) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let ours = uri.scheme_str() == Some("http") && uri.authority().is_some_and(|a| a.as_str().eq_ignore_ascii_case(&self.authority));
        let mut out = self.empty();
        if ours {
            // ureq keeps at most 16 addresses of a name.
            for a in self.addrs.iter().filter(|a| loopback(a.ip())).take(16) {
                out.push(*a);
            }
        }
        if out.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(out) }
    }
}

// ---- The client. ----

struct Resolved {
    base: String,
    token: Secret,
    agent: ureq::Agent,
}

/// The server and its token, found on the first request.
pub struct Client {
    sources: Sources,
    resolved: OnceLock<Result<Resolved, Refusal>>,
}

/// One answer of the server, whatever its status.
#[derive(Clone, Debug)]
pub struct Answer {
    pub method: String,
    /// The path asked, with its query.
    pub path: String,
    pub status: u16,
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl Answer {
    /// The answer if it is 2xx, else the refusal it is.
    pub fn ok(self) -> Result<Answer, Refusal> {
        if (200..300).contains(&self.status) { Ok(self) } else { Err(Refusal::from_answer(&self)) }
    }

    pub fn is_json(&self) -> bool {
        self.content_type.as_deref().is_some_and(|t| t.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"))
    }

    /// The body as JSON. An answer that is not JSON, such as the page's HTML from a server
    /// without the route, is refused with status 4.
    pub fn json(&self) -> Result<Value, Refusal> {
        let not_json = || Refusal::new(Exit::Refused, format!("the server's answer to {} {} is not JSON ({}): it may not have this route yet", self.method, self.path, self.content_type.as_deref().unwrap_or("no type")));
        if !self.is_json() {
            return Err(not_json());
        }
        serde_json::from_slice(&self.body).map_err(|_| not_json())
    }

    /// The body as text.
    pub fn text(&self) -> Result<&str, Refusal> {
        std::str::from_utf8(&self.body).map_err(|_| Refusal::new(Exit::Refused, format!("the server's answer to {} {} is not UTF-8 text", self.method, self.path)))
    }

    /// The version its `ETag` names: `"N"`.
    pub fn version(&self) -> Option<u64> {
        self.etag.as_deref()?.trim().trim_start_matches("W/").strip_prefix('"')?.strip_suffix('"')?.parse().ok()
    }
}

impl Client {
    /// A client that looks for its server and token on its first request.
    pub fn new(sources: Sources) -> Client {
        Client { sources, resolved: OnceLock::new() }
    }

    pub fn sources(&self) -> &Sources {
        &self.sources
    }

    fn resolve(&self) -> Result<&Resolved, Refusal> {
        self.resolved.get_or_init(|| resolve(&self.sources, &system_lookup)).as_ref().map_err(Clone::clone)
    }

    /// The base every request goes to, `http://HOST:PORT`.
    pub fn base(&self) -> Result<&str, Refusal> {
        Ok(&self.resolve()?.base)
    }

    /// A `GET` of a path with its query (`client::path` makes one), whatever its status.
    pub fn get(&self, path: &str) -> Result<Answer, Refusal> {
        self.send("GET", path, &[], None)
    }

    /// A `GET` whose answer is 2xx and JSON.
    pub fn get_json(&self, path: &str) -> Result<Value, Refusal> {
        self.get(path)?.ok()?.json()
    }

    /// A request with the token, whatever its status. Only a request that got no answer is a
    /// refusal here (status 5): use `Answer::ok` for the server's own.
    pub fn send(&self, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<Answer, Refusal> {
        let r = self.resolve()?;
        if !path.starts_with('/') {
            return Err(Refusal::usage(format!("a path of the API begins with /, not {path}")));
        }
        let read = matches!(method, "GET" | "HEAD");
        let bad = |_| Refusal::usage(format!("the request {method} {path} could not be made: a header or the path holds what HTTP does not take"));
        let attempt = || -> Result<Result<ureq::http::Response<ureq::Body>, ureq::Error>, Refusal> {
            let mut request = ureq::http::Request::builder().method(method).uri(format!("{}{path}", r.base)).header("authorization", format!("Bearer {}", r.token.0));
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            Ok(match body {
                Some(bytes) => r.agent.run(request.body(bytes.to_vec()).map_err(bad)?),
                // A write with no body says so with Content-Length: 0. Left to ureq, a POST with
                // none is sent chunked, its empty body a last chunk after the head: a route that
                // reads no body answers before that chunk is read, and the server then closes the
                // connection instead of reading it.
                None if !read => r.agent.run(request.header("content-length", "0").body(()).map_err(bad)?),
                None => r.agent.run(request.body(()).map_err(bad)?),
            })
        };
        let mut sent = attempt()?;
        // A read whose connection failed before any answer is asked once more, on a new
        // connection (there is no pool: each request is its own). A write never is: the server
        // may have taken it.
        if read && sent.as_ref().is_err_and(dropped) {
            sent = attempt()?;
        }
        let mut response = sent.map_err(|e| transport_of(&e, &r.base, !read))?;
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let (etag, content_type) = (header("etag"), header("content-type"));
        let status = response.status().as_u16();
        let body = response.body_mut().with_config().limit(BODY_LIMIT).read_to_vec().map_err(|e| match e {
            ureq::Error::BodyExceedsLimit(_) => Refusal::new(Exit::Refused, format!("the answer to {method} {path} is larger than {} MiB, the most infr reads", BODY_LIMIT >> 20)),
            other => transport_of(&other, &r.base, !read),
        })?;
        Ok(Answer { method: method.into(), path: path.into(), status, etag, content_type, body })
    }
}

/// Whether a request failed because its connection was closed or reset under it, before an
/// answer came.
fn dropped(e: &ureq::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    matches!(e, ureq::Error::Io(io) if matches!(io.kind(), UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe))
}

/// A request that got no answer, or no whole one: status 5. A write that may have reached the
/// server says so: it may have been taken.
fn transport_of(e: &ureq::Error, base: &str, write: bool) -> Refusal {
    let reached = !matches!(e, ureq::Error::HostNotFound | ureq::Error::ConnectionFailed) && !matches!(e, ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused);
    let r = transport(e, base);
    if write && reached { Refusal::new(r.exit, format!("{}: the change may have been taken, so read what it changes before sending it again", r.error)) } else { r }
}

fn transport(e: &ureq::Error, base: &str) -> Refusal {
    let why = match e {
        ureq::Error::Timeout(_) => "it gave no answer in time".to_string(),
        ureq::Error::HostNotFound => "its name was not found".to_string(),
        ureq::Error::ConnectionFailed => "the connection failed".to_string(),
        ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused => "nothing listens there (connection refused)".to_string(),
        ureq::Error::Io(io) if dropped(e) => format!("the connection was closed before a whole answer came ({io})"),
        ureq::Error::Io(io) => io.to_string(),
        other => other.to_string(),
    };
    Refusal::not_now(format!("no answer from {base}: {why}"))
}

fn resolve(s: &Sources, lookup: &Lookup<'_>) -> Result<Resolved, Refusal> {
    let config_path = s.config_path();
    let mut config: Option<Option<Config>> = None;
    let read = |config: &mut Option<Option<Config>>| -> Result<(), Refusal> {
        if config.is_none() {
            *config = Some(match &config_path {
                Some(p) => read_config(p)?,
                None => None,
            });
        }
        Ok(())
    };
    let token = if let Some(p) = &s.token_file {
        token_file(p, "--token-file")?
    } else if let Some(p) = &s.env_token_file {
        token_file(p, "INFR_TOKEN_FILE")?
    } else if let Some(t) = &s.env_token {
        token_of(&t.0, "INFR_TOKEN")?
    } else {
        read(&mut config)?;
        let path = config_path.as_deref().unwrap_or(Path::new(""));
        match config.as_ref().and_then(Option::as_ref) {
            Some(Config { token: Some(_), token_file: Some(_), .. }) => return Err(Refusal::usage(format!("the config file {} gives token and token_file: give one", path.display()))),
            Some(Config { token: Some(t), .. }) => token_of(t, &format!("the config file {}", path.display()))?,
            Some(Config { token_file: Some(f), .. }) => token_file(&path.parent().unwrap_or(Path::new("/")).join(f), &format!("the config file {}", path.display()))?,
            _ => {
                let config = config_path.as_ref().map(|p| format!(", or put it in {}", p.display())).unwrap_or_default();
                return Err(Refusal::usage(format!("no token for the API: give --token-file PATH, or set INFR_TOKEN_FILE, or run infr login with the token on its standard input{config}")));
            }
        }
    };
    let url = match (&s.url, &s.env_url) {
        (Some(u), _) | (None, Some(u)) => u.clone(),
        (None, None) => {
            read(&mut config)?;
            config.flatten().and_then(|c| c.url).unwrap_or_else(|| DEFAULT_URL.to_string())
        }
    };
    let Checked { base, authority, addrs } = checked(&url, lookup)?;
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(ANSWER_TIMEOUT))
        .user_agent(concat!("infr/", env!("CARGO_PKG_VERSION")))
        // No pool: each request is its own connection, so none is sent on one the server has
        // closed since the last answer. A connection on loopback costs next to nothing.
        .max_idle_connections(0)
        .max_idle_connections_per_host(0)
        .build();
    // Every connection is to an address checked above, and to no other (`Pinned`).
    let agent = ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::new(), Pinned { authority, addrs });
    Ok(Resolved { base, token, agent })
}

// ---- Paths. ----

/// Text percent-encoded for a path segment or a query value: all but `A-Z a-z 0-9 - . _ ~`.
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A path of the API: `/` and each segment encoded, then the query's pairs, each encoded.
/// `path(&["v1", "projects", name], &[("limit", "10")])`.
pub fn path(segments: &[&str], query: &[(&str, &str)]) -> String {
    let mut out: String = segments.iter().map(|s| format!("/{}", encode(s))).collect();
    for (i, (k, v)) in query.iter().enumerate() {
        out.push(if i == 0 { '?' } else { '&' });
        out.push_str(&format!("{}={}", encode(k), encode(v)));
    }
    out
}

// ---- infr login. ----

/// `infr login`: the token from `input` written to the config file, created new with mode 600
/// in a directory made with mode 700, with `--url` when it is given. The token is refused from a
/// terminal, where it would show as it is typed. Answers `{ config, url }`.
pub fn login(s: &Sources, input: &mut dyn Read, input_is_terminal: bool) -> Result<Value, Refusal> {
    let path = s.config_path().ok_or_else(|| Refusal::usage("neither HOME nor XDG_CONFIG_HOME is set, so infr does not know where to keep the token"))?;
    if input_is_terminal && s.token_file.is_none() {
        return Err(Refusal::usage(format!(
            "infr login reads the token from its standard input, and not from a terminal, where it would show: run infr login < FILE, FILE the token's, such as the server's data/api-token. It writes {}",
            path.display()
        )));
    }
    let url = s.url.as_deref().map(|u| base_of(u).map(|_| u.to_string())).transpose()?;
    let config = if let Some(file) = &s.token_file {
        token_file(file, "--token-file")?;
        let absolute = std::path::absolute(file).map_err(|_| Refusal::usage("the login file needs an absolute path"))?;
        Config { url: url.clone(), token: None, token_file: Some(absolute) }
    } else {
        let mut text = String::new();
        input.take(FILE_LIMIT).read_to_string(&mut text).map_err(|_| Refusal::usage("the standard input is not text: give infr login the token alone"))?;
        Config { url: url.clone(), token: Some(token_of(&text, "the standard input")?.0), token_file: None }
    };
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| Refusal::usage(format!("the directory {} is not made: {e}", dir.display())))?;
    }
    let written = toml::to_string(&config).map_err(|_| Refusal::usage("the config could not be written as TOML"))?;
    let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(Refusal::usage(format!("the config file {} is there already: infr login writes a new one alone. Edit it, or remove it and run infr login again", path.display())));
        }
        Err(e) => return Err(Refusal::usage(format!("the config file {} is not written: {e}", path.display()))),
    };
    use std::io::Write;
    file.write_all(written.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| Refusal::usage(format!("the config file {} is not written whole: {e}", path.display())))?;
    let mut result = json!({ "config": path, "url": url });
    if let Some(file) = config.token_file { result["token_file"] = json!(file); }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_by_http() {
        let cases = [(200, 0), (201, 0), (422, 1), (412, 3), (409, 3), (400, 4), (401, 4), (403, 4), (404, 4), (405, 4), (503, 5), (500, 5), (502, 5)];
        for (http, exit) in cases {
            assert_eq!(Exit::of_http(http).code(), exit, "{http}");
        }
    }

    #[test]
    fn loopback_alone() {
        assert_eq!(base_of("http://127.0.0.1:7480").unwrap(), "http://127.0.0.1:7480");
        assert_eq!(base_of("http://127.0.0.1:7480/").unwrap(), "http://127.0.0.1:7480");
        assert_eq!(base_of("HTTP://127.1.2.3:9").unwrap(), "http://127.1.2.3:9");
        assert_eq!(base_of("http://[::1]:7480").unwrap(), "http://[::1]:7480");
        for refused in ["http://192.0.2.1:7480", "http://10.0.2.2:7480", "http://example.com:7480", "http://[2001:db8::1]:7480", "https://127.0.0.1:7480", "ftp://127.0.0.1", "http://127.0.0.1:7480/v1", "http://u:p@127.0.0.1:7480", "http://127.0.0.1:0", "http://127.0.0.1:x", "127.0.0.1:7480"] {
            let r = base_of(refused).unwrap_err();
            assert_eq!(r.exit, Exit::Usage, "{refused}");
        }
        assert!(base_of("http://192.0.2.1:7480").unwrap_err().error.contains("loopback"));
    }

    /// A server on `bind` that answers each request 200 with `{}` and closes its connection, so
    /// that each request is a new connection; it keeps each request's Host header.
    fn closing_server(bind: &str) -> Option<(u16, std::sync::Arc<Mutex<Vec<String>>>)> {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind(bind).ok()?;
        let port = listener.local_addr().ok()?.port();
        let hosts = std::sync::Arc::new(Mutex::new(Vec::new()));
        let kept = std::sync::Arc::clone(&hosts);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut host = String::new();
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    if let Some(h) = line.to_ascii_lowercase().strip_prefix("host:") {
                        host = h.trim().to_string();
                    }
                    line.clear();
                }
                kept.lock().unwrap().push(host);
                _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
            }
        });
        Some((port, hosts))
    }

    /// A client of `url` whose name is resolved by `lookup`, resolved now.
    fn client_with(url: String, lookup: &Lookup<'_>) -> Result<Client, Refusal> {
        let c = Client::new(Sources { url: Some(url), env_token: Some(Secret("pinning-test-token-5d1e".into())), ..Sources::default() });
        let r = resolve(&c.sources, lookup)?;
        assert!(c.resolved.set(Ok(r)).is_ok());
        Ok(c)
    }

    #[test]
    fn every_connection_goes_to_the_address_checked_whatever_the_name_resolves_to_later() {
        let (port, hosts) = closing_server("127.0.0.1:0").unwrap();
        // A resolver that says loopback when infr checks, and an address off it afterwards.
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let lookup = |host: &str, port: u16| {
            assert_eq!(host, "localhost");
            let first = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Ok(vec![SocketAddr::new(if first { "127.0.0.1" } else { "192.0.2.1" }.parse().unwrap(), port)])
        };
        let c = client_with(format!("http://localhost:{port}"), &lookup).unwrap();
        // Three requests, each its own connection: each went to the address checked, with the
        // Host header as given, and the name was never asked again.
        for _ in 0..3 {
            assert_eq!(c.get("/v1/now").unwrap().status, 200);
        }
        assert_eq!(*hosts.lock().unwrap(), vec![format!("localhost:{port}"); 3]);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A request built for another authority, through the same agent, has no address.
        let r = c.resolve().unwrap();
        let other = ureq::http::Request::get(format!("http://127.0.0.1:{port}/v1/now")).body(()).unwrap();
        assert!(matches!(r.agent.run(other), Err(ureq::Error::HostNotFound)));
        let https = ureq::http::Request::get(format!("https://localhost:{port}/v1/now")).body(()).unwrap();
        assert!(r.agent.run(https).is_err());
        assert_eq!(hosts.lock().unwrap().len(), 3, "no other request reached the server");
    }

    /// A server that keeps each connection open for as many requests as it is sent, and counts
    /// its connections; it closes the first `drop` connections after reading their request,
    /// with no answer. It keeps every byte it read.
    fn counting_server(drop: usize) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>, std::sync::Arc<Mutex<Vec<u8>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bytes = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (count, kept) = (std::sync::Arc::clone(&accepted), std::sync::Arc::clone(&bytes));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let kept = std::sync::Arc::clone(&kept);
                std::thread::spawn(move || {
                    s.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
                    let mut buf = [0u8; 4096];
                    let mut pending = Vec::new();
                    while let Ok(got) = s.read(&mut buf) {
                        if got == 0 {
                            return;
                        }
                        kept.lock().unwrap().extend_from_slice(&buf[..got]);
                        pending.extend_from_slice(&buf[..got]);
                        // One request a head and its Content-Length body.
                        while let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&pending[..end]).to_ascii_lowercase();
                            let length: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                            if pending.len() < end + 4 + length {
                                break;
                            }
                            pending.drain(..end + 4 + length);
                            if n < drop {
                                return;
                            }
                            _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}");
                        }
                    }
                });
            }
        });
        (port, accepted, bytes)
    }

    #[test]
    fn a_write_with_no_body_says_so_and_sends_no_chunk() {
        let (port, _, bytes) = counting_server(0);
        let c = client_with(format!("http://127.0.0.1:{port}"), &system_lookup).unwrap();
        assert_eq!(c.send("POST", "/v1/projects/p/generate", &[], None).unwrap().status, 200);
        let sent = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(sent.contains("\r\ncontent-length: 0\r\n") && !sent.to_ascii_lowercase().contains("transfer-encoding"), "{sent}");
        assert!(sent.ends_with("\r\n\r\n") && !sent.ends_with("\r\n\r\n0\r\n\r\n"), "{sent}");
        // A read sends no body headers at all.
        bytes.lock().unwrap().clear();
        assert_eq!(c.get("/v1/now").unwrap().status, 200);
        let sent = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(!sent.contains("content-length") && !sent.contains("transfer-encoding"), "{sent}");
    }

    #[test]
    fn each_request_is_its_own_connection() {
        // The server would keep a connection for more: infr does not keep it.
        let (port, accepted, _) = counting_server(0);
        let c = client_with(format!("http://127.0.0.1:{port}"), &system_lookup).unwrap();
        for _ in 0..3 {
            assert_eq!(c.get("/v1/now").unwrap().status, 200);
        }
        assert_eq!(c.send("POST", "/v1/projects/p/generate", &[], None).unwrap().status, 200);
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 4);
    }

    #[test]
    fn a_read_closed_before_its_answer_is_asked_once_more_and_a_write_never() {
        let accepted = |a: &std::sync::Arc<std::sync::atomic::AtomicUsize>| a.load(std::sync::atomic::Ordering::SeqCst);
        // A read: asked again on a new connection, which answers.
        let (port, a, _) = counting_server(1);
        let c = client_with(format!("http://127.0.0.1:{port}"), &system_lookup).unwrap();
        assert_eq!(c.get("/v1/now").unwrap().status, 200);
        assert_eq!(accepted(&a), 2);
        // A read closed twice: once more only, then status 5 in words.
        let (port, a, _) = counting_server(2);
        let c = client_with(format!("http://127.0.0.1:{port}"), &system_lookup).unwrap();
        let r = c.get("/v1/now").unwrap_err();
        assert_eq!((r.exit, accepted(&a)), (Exit::NotNow, 2));
        assert_eq!(r.error, format!("not now: no answer from http://127.0.0.1:{port}: the connection was closed before a whole answer came (Peer disconnected)"));
        // A write, with a body or none: never asked again, and said to be perhaps taken.
        for body in [Some(&b"{}"[..]), None] {
            let (port, a, _) = counting_server(1);
            let c = client_with(format!("http://127.0.0.1:{port}"), &system_lookup).unwrap();
            let r = c.send("PUT", "/v1/projects/p/dashboards/d", &[], body).unwrap_err();
            assert_eq!((r.exit, accepted(&a)), (Exit::NotNow, 1));
            assert_eq!(r.error, format!("not now: no answer from http://127.0.0.1:{port}: the connection was closed before a whole answer came (Peer disconnected): the change may have been taken, so read what it changes before sending it again"));
        }
        // Nothing listening is not a write taken.
        let down = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let c = client_with(format!("http://127.0.0.1:{down}"), &system_lookup).unwrap();
        assert_eq!(c.send("POST", "/v1/x", &[], None).unwrap_err().error, format!("not now: no answer from http://127.0.0.1:{down}: nothing listens there (connection refused)"));
    }

    #[test]
    fn a_name_is_taken_only_when_every_address_it_resolves_to_is_loopback() {
        let off = "infr sends the token over plain HTTP to this machine's loopback alone, and localhost is not a loopback address: the API is served on loopback until it has TLS";
        let mixed = |_: &str, port: u16| Ok(vec![SocketAddr::new("127.0.0.1".parse().unwrap(), port), SocketAddr::new("192.0.2.1".parse().unwrap(), port)]);
        assert_eq!(client_with("http://localhost:7480".into(), &mixed).err().unwrap().error, off);
        let none = |_: &str, _: u16| Ok(vec![]);
        assert_eq!(client_with("http://localhost:7480".into(), &none).err().unwrap().error, off);
        let fails = |_: &str, _: u16| Err(std::io::Error::other("no resolver"));
        assert_eq!(client_with("http://localhost:7480".into(), &fails).err().unwrap().error, off);
        // An IPv4 address written in IPv6, mapped, is loopback when its IPv4 one is.
        let mapped = |_: &str, port: u16| Ok(vec![SocketAddr::new("::ffff:127.0.0.1".parse().unwrap(), port)]);
        assert!(client_with("http://localhost:7480".into(), &mapped).is_ok());
        let mapped_off = |_: &str, port: u16| Ok(vec![SocketAddr::new("::ffff:192.0.2.1".parse().unwrap(), port)]);
        assert!(client_with("http://localhost:7480".into(), &mapped_off).is_err());
        // A loopback literal is never looked up.
        let never = |_: &str, _: u16| -> std::io::Result<Vec<SocketAddr>> { panic!("a literal address was looked up") };
        assert!(client_with("http://127.0.0.1:7480".into(), &never).is_ok());
        assert!(client_with("http://[::1]:7480".into(), &never).is_ok());
    }

    #[test]
    fn a_name_that_is_loopback_by_ipv6_is_pinned_to_it() {
        let Some((port, hosts)) = closing_server("[::1]:0") else {
            eprintln!("this machine has no IPv6 loopback: the IPv6 case is not run");
            return;
        };
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let lookup = |_: &str, port: u16| {
            let first = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Ok(vec![SocketAddr::new(if first { "::1" } else { "2001:db8::1" }.parse().unwrap(), port)])
        };
        let c = client_with(format!("http://localhost:{port}"), &lookup).unwrap();
        for _ in 0..2 {
            assert_eq!(c.get("/v1/now").unwrap().status, 200);
        }
        let literal = client_with(format!("http://[::1]:{port}"), &lookup).unwrap();
        assert_eq!(literal.get("/v1/now").unwrap().status, 200);
        assert_eq!(*hosts.lock().unwrap(), vec![format!("localhost:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")]);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn a_refused_address_names_its_wrong_part_and_never_repeats_it() {
        let secret = "Hd8sKq2LmW9xYt4R";
        let cases = [
            // The page's login link, as copied.
            (format!("http://127.0.0.1:7480/#token={secret}"), "the address has a fragment, after a #, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480"),
            (format!("http://127.0.0.1:7480#{secret}"), "the address has a fragment, after a #, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480"),
            (format!("http://127.0.0.1:7480/?token={secret}"), "the address has a query, after a ?, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480"),
            (format!("http://127.0.0.1:7480/login/{secret}?a=1#b"), "the address has a path, after the port, a query, after a ? and a fragment, after a #, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480"),
            (format!("http://owner:{secret}@127.0.0.1:7480"), "the address has a user or a password in it, before an @, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480"),
            (format!("http://{secret}@localhost:7480/"), "the address has a user or a password in it, before an @, which an API address does not: give the API's address up to its port, such as http://127.0.0.1:7480"),
            (format!("https://127.0.0.1:7480/#token={secret}"), "infr has no TLS yet, so it does not take an https:// address: give the API's plain http:// address on this machine's loopback, such as http://127.0.0.1:7480"),
            (format!("127.0.0.1:7480/#token={secret}"), "infr takes the API's address as http://HOST:PORT, such as http://127.0.0.1:7480, and the address given does not begin with http://"),
            (format!("ftp://u:{secret}@127.0.0.1"), "infr takes the API's address as http://HOST:PORT, such as http://127.0.0.1:7480, and the address given does not begin with http://"),
            ("http://[::1:7480".to_string(), "the address's host begins with [ and has no closing ]: an IPv6 address is written as http://[::1]:7480"),
            ("http://[::1]x:7480".to_string(), "the address has more after its IPv6 host's ] than :PORT: an IPv6 address is written as http://[::1]:7480"),
            ("http://127.0.0.1:74800".to_string(), "the address's port is not a number from 1 to 65535: give the API's address up to its port, such as http://127.0.0.1:7480"),
        ];
        for (url, words) in cases {
            let r = base_of(&url).unwrap_err();
            assert_eq!((r.exit, r.error.as_str()), (Exit::Usage, words), "{url}");
            assert!(!r.error.contains(secret) && !r.text().contains(secret) && !r.to_json().to_string().contains(secret), "{url}");
        }
    }

    #[test]
    fn a_token_file_named_by_what_may_be_a_token_is_not_named() {
        let token = "f3a9c1e7b2d84f6a0c5e9b1d7a3f8c2e4b6d0a9f1c3e5b7d9f0a2c4e6b8d1f3a";
        let home = tempfile::tempdir().unwrap();
        for (path, given) in [(PathBuf::from(token), "INFR_TOKEN_FILE"), (home.path().join(".config/infrensic").join(token), "the config file")] {
            let r = token_file(&path, given).unwrap_err();
            assert!(!r.error.contains(token), "{}", r.error);
            assert!(r.error.starts_with("the token file "), "{}", r.error);
            assert!(r.error.contains(&format!("given by {given}, is not there")), "{}", r.error);
        }
        assert_eq!(token_file(Path::new("/nowhere/api-token"), "--token-file").unwrap_err().error, "the token file /nowhere/api-token, given by --token-file, is not there: --token-file takes the path of a file that holds the token");
    }

    #[test]
    fn paths_are_encoded() {
        assert_eq!(path(&["v1", "projects", "a b/c"], &[("where", "label.route!~/healthz"), ("k", "7")]), "/v1/projects/a%20b%2Fc?where=label.route%21~%2Fhealthz&k=7");
    }

    #[test]
    fn refusals_report_the_status_and_reason_in_text_and_json() {
        let a = Answer {
            method: "PUT".into(),
            path: "/v1/projects/orchard/dashboards/ai-copy".into(),
            status: 422,
            etag: None,
            content_type: Some("application/json".into()),
            body: br#"{"error":"the dashboard is not taken: 1 problem, each said at its JSON pointer","problems":[{"at":"/panels/2/queries/0/fn","why":"fn is rate, not rates"}]}"#.to_vec(),
        };
        let r = Refusal::from_answer(&a);
        assert_eq!(r.exit, Exit::NotTaken);
        assert_eq!(r.text(), "infr: not taken (422): the dashboard is not taken: 1 problem, each said at its JSON pointer\n  /panels/2/queries/0/fn  fn is rate, not rates\n");
        assert_eq!(r.to_json()["status"], 422);
        assert_eq!(r.to_json()["exit"], 1);
        assert_eq!(r.to_json()["problems"][0]["at"], "/panels/2/queries/0/fn");
        let stale = Refusal::from_answer(&Answer { status: 412, body: br#"{"error":"read it again","current":3}"#.to_vec(), ..a.clone() });
        assert_eq!((stale.exit, stale.current()), (Exit::Stale, Some(&json!(3))));
        assert_eq!(r.current(), None);
        let bare = Refusal::from_answer(&Answer { status: 405, content_type: None, body: Vec::new(), ..a });
        assert_eq!(bare.text(), "infr: refused (405): the server answered PUT /v1/projects/orchard/dashboards/ai-copy with 405 Method Not Allowed, and no words of its own\n");
        assert_eq!(Refusal::not_built().text(), "infr: this command is not built yet\n");
        assert_eq!(Refusal::not_built().to_json(), json!({ "error": NOT_BUILT, "status": null, "exit": 2 }));
    }

    #[test]
    fn versions_from_etags() {
        let a = |etag: &str| Answer { method: "GET".into(), path: "/".into(), status: 200, etag: Some(etag.into()), content_type: None, body: Vec::new() };
        assert_eq!(a("\"3\"").version(), Some(3));
        assert_eq!(a("W/\"12\"").version(), Some(12));
        assert_eq!(a("3").version(), None);
    }

    #[test]
    fn a_secret_does_not_show() {
        let s = token_of("  0123456789abcdef0123\n", "a test").unwrap();
        assert_eq!(format!("{s:?}"), "Secret([token])");
        assert_eq!(redact("before 0123456789abcdef0123 after"), "before [token] after");
        let r = token_of("0123456789abcdef 0123", "a test").unwrap_err();
        assert!(!r.error.contains("0123456789abcdef"), "{}", r.error);
    }

    #[test]
    fn a_token_too_short_to_hide_is_refused_not_skipped() {
        let r = token_of("Zq7#k2\n", "INFR_TOKEN").unwrap_err();
        assert_eq!(r.exit, Exit::Usage);
        assert_eq!(r.error, "INFR_TOKEN holds a token of fewer than 8 characters, which infr does not take: infr hides every token it holds in all it prints, and so short a one would hide ordinary words. The server's own tokens are 64 characters");
        assert!(!holds_secret("Zq7#k2"), "a token refused is not kept");
        // Eight is taken, and hidden from then on.
        token_of("Zq7#k2W9", "INFR_TOKEN").unwrap();
        assert_eq!(redact("[Zq7#k2W9]"), "[[token]]");
    }
}
