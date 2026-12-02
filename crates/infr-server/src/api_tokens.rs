//! Named API tokens and the scope each request needs.
//!
//! **The file** `<data>/api-tokens`, mode 600, holds one line a token: its name, its scope and
//! the SHA-256 of its secret, never the secret. `infr-server api-token` makes a token on the
//! server's own machine and writes its secret to a new file of mode 600, never to the screen;
//! `--revoke NAME` removes it. No route makes or lists API tokens, so a token can never make
//! another. The server reads the file again when its inode, size, times or mode change, checked
//! on each request: a revoke is taken on the next request, with no restart. A file that others
//! can read, or that does not read, stops the server at start; while it serves, no named token
//! is taken until the file is fixed, and the log says so once, quoting nothing of the file.
//!
//! **The owner's token**, `<data>/api-token`, may do anything, and what it changes is by `owner`.
//! A named token's secret is never the owner's: `api-token` writes none to the owner's file, the
//! list or its draft, by any path to them; and a list that holds the owner's fingerprint stops the
//! server at start, and takes no named token while it serves. So a credential the list does not
//! hold, a revoked one among them, is the owner's only when it is the owner's own file's.
//!
//! **Authenticated here, once** ([`guard`]): a request reaches a route only with the owner's token
//! or a named one the list holds. None, an unknown one and a revoked one are the 401, in the
//! words the API has always said. The routes that answer with no token are not under the guard:
//! `main.rs` adds them after it, the API's document (`GET /v1/openapi.json`, `api_doc.rs`), the
//! page and its files, and the `html` panel's shell, `/frame/html` (`page.rs`); and the agents',
//! OTLP's and the capture's listeners are servers of their own. Each route still checks the token
//! itself too (`api::allowed`).
//!
//! **The scope a request needs** is decided here alone, by its method and its exact route
//! ([`needs`]): `GET` and `HEAD`, and `POST /v1/check/dashboard` and `/v1/check/project`, need
//! `read`; `PUT` and `DELETE` of `/v1/projects/{p}/dashboards/{slug}`, `POST` of its
//! `versions/{n}/restore`, and `POST /v1/projects/{p}/generate` need `dashboards`; anything else
//! needs `admin`, the map's places among them (a project's, and Everything's, which every view
//! shares), so a writing route nobody classified, a new check or a new write under a dashboard
//! included, is the owner's. A named token without the scope is refused with 403, saying the
//! scope the route needs and the one the token has.
//!
//! **The author** of a change by a named token is `token:NAME` ([`author`]), never a bare name;
//! and no name reads as an author the server writes itself (`owner`, `infr`, `infrensic`, or
//! one of them and a hyphen): so the generator, whose landing stays its own only while its head's
//! author is `infrensic`, never takes a token's change for its own.
//!
//! **How a route knows the token:** the guard holds a request it took a named token for inside
//! a task-local scope, which `api::allowed` and [`author`] read. A route outside the guard takes
//! no named token at all. Work a route moves to a task of its own is wrapped in [`carried`].
//!
//! `main.rs` reads the owner's token ([`owner_token`]) and loads the tokens with
//! `Tokens::load(&data)?.with_owner(&token)` when `serve` starts, before anything else, and wraps
//! the API as `api_doc::with_doc(api_tokens::guard(api, tokens))`: the guard is over every route
//! of the API, and not over the OpenAPI document or the page's files, which are added after it.

use std::future::Future;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::api_projects::{AUTHOR_OWNER, AUTHOR_SERVER};

/// The file of named tokens, in the server's `--data`.
pub const FILE: &str = "api-tokens";
/// The owner's token, in the server's `--data`.
pub const OWNER_FILE: &str = "api-token";
/// The draft of the file of named tokens, beside it.
const DRAFT: &str = "api-tokens.new";

/// What a named token may do. Each scope may do all the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Every `GET`, and the checks, which write nothing.
    Read,
    /// And write dashboards: save, remove, restore, and run the generator.
    Dashboards,
    /// And everything else: projects, their ingest tokens, the map's places, and any route not classified.
    Admin,
}

impl Scope {
    pub fn parse(text: &str) -> Option<Scope> {
        match text {
            "read" => Some(Scope::Read),
            "dashboards" => Some(Scope::Dashboards),
            "admin" => Some(Scope::Admin),
            _ => None,
        }
    }

    /// For a command's argument.
    pub fn from_arg(text: &str) -> Result<Scope, String> {
        Scope::parse(text).ok_or_else(|| format!("a scope is read, dashboards or admin, not {text:?}"))
    }

    pub fn name(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Dashboards => "dashboards",
            Scope::Admin => "admin",
        }
    }

    fn may(self) -> &'static str {
        match self {
            Scope::Read => "may read",
            Scope::Dashboards => "may read and write dashboards",
            Scope::Admin => "may do anything",
        }
    }
}

/// The scope a request needs, by its method and its path as sent, before any decoding: the
/// path the router matches. Each write below lower than `admin` is one exact route; anything not
/// named here needs `admin`.
pub fn needs(method: &Method, path: &str) -> Scope {
    if method == Method::GET || method == Method::HEAD {
        return Scope::Read;
    }
    let segments: Vec<&str> = path.split('/').collect();
    let named = |s: &[&&str]| s.iter().all(|s| !s.is_empty());
    match (method.as_str(), segments.as_slice()) {
        ("POST", ["", "v1", "check", "dashboard" | "project"]) => Scope::Read,
        ("PUT" | "DELETE", ["", "v1", "projects", project, "dashboards", slug]) if named(&[project, slug]) => Scope::Dashboards,
        ("POST", ["", "v1", "projects", project, "dashboards", slug, "versions", n, "restore"]) if named(&[project, slug, n]) => Scope::Dashboards,
        ("POST", ["", "v1", "projects", project, "generate"]) if named(&[project]) => Scope::Dashboards,
        _ => Scope::Admin,
    }
}

// ---- Names, and the author. ----

const SHAPE: &str = "a name is 1 to 40 lowercase letters, digits and hyphens, the first a letter";
const RESERVED: &str = "could be taken for an author the server writes itself (owner, infrensic): a token's name is not owner, infr or infrensic, nor starts with owner-, infr- or infrensic";

/// Why a name is not a token's: its shape, or that it reads as an author the server writes.
enum NotAName {
    Shape,
    Reserved,
}

fn name_of(name: &str) -> Result<(), NotAName> {
    let b = name.as_bytes();
    if !(1..=40).contains(&b.len()) || !b[0].is_ascii_lowercase() || !b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-') {
        return Err(NotAName::Shape);
    }
    let reads_as = |author: &str| name == author || name.strip_prefix(author).is_some_and(|rest| rest.starts_with('-'));
    if reads_as(AUTHOR_OWNER) || reads_as("infr") || name.starts_with(AUTHOR_SERVER) {
        return Err(NotAName::Reserved);
    }
    Ok(())
}

/// Whether `name` may be a token's, in the words that say why not.
pub fn name_ok(name: &str) -> Result<(), String> {
    name_of(name).map_err(|why| match why {
        NotAName::Shape => format!("the name {name:?} is not a token's: {SHAPE}"),
        NotAName::Reserved => format!("the name {name:?} {RESERVED}"),
    })
}

/// The author of a change by the token named `name`.
pub fn author_of(name: &str) -> String {
    format!("token:{name}")
}

/// The author of a change by this request: `token:NAME` for a named token the guard took, else
/// the owner. Called by a route after its token was checked.
pub fn author() -> String {
    CALLER.try_with(|c| author_of(&c.name)).unwrap_or_else(|_| AUTHOR_OWNER.to_string())
}

#[derive(Clone)]
struct Caller {
    name: String,
}

tokio::task_local! {
    /// The named token the guard took for the request being answered.
    static CALLER: Caller;
}

/// Whether the guard took a named token for the request being answered.
pub(crate) fn named() -> bool {
    CALLER.try_with(|_| ()).is_ok()
}

/// `work`, for a task of its own, still asked with the request's named token.
pub fn carried<F: Future>(work: F) -> impl Future<Output = F::Output> {
    let caller = CALLER.try_with(Caller::clone).ok();
    async move {
        match caller {
            Some(caller) => CALLER.scope(caller, work).await,
            None => work.await,
        }
    }
}

// ---- The file. ----

#[derive(Clone)]
struct Named {
    name: String,
    scope: Scope,
    /// The SHA-256 of the secret, in lowercase hexadecimal.
    fingerprint: String,
}

/// What tells that the file changed: device, inode, size, its two times, and its mode.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp(u64, u64, u64, i64, i64, i64, i64, u32);

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    Stamp(meta.dev(), meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec(), meta.mode())
}

/// `O_NOFOLLOW`: a link in the file's place is not followed.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const NOFOLLOW: i32 = 0o100000;
#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
const NOFOLLOW: i32 = 0o400000;

/// The file at `path`, its tokens, or None when it is not there. Its words name the file and a
/// line, and quote nothing of it.
fn read(path: &Path) -> Result<Option<Vec<Named>>, String> {
    let file = match std::fs::OpenOptions::new().read(true).custom_flags(NOFOLLOW).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let meta = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
    match crate::pki::private(&meta) {
        Ok(()) => {}
        Err(crate::pki::NotPrivate::NotFile) => return Err(format!("{} is not a file", path.display())),
        Err(crate::pki::NotPrivate::Open(_)) => return Err(format!("{} can be read by others than its owner: chmod 600 {}", path.display(), path.display())),
        Err(why) => return Err(format!("{} {why}", path.display())),
    }
    let text = std::io::read_to_string(file).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&text).map(Some).map_err(|why| format!("{}, {why}", path.display()))
}

fn parse(text: &str) -> Result<Vec<Named>, String> {
    let mut named: Vec<(usize, Named)> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let [name, scope, fingerprint] = words.as_slice() else {
            return Err(format!("line {n}: a line is a token's name, its scope and the SHA-256 of its secret, three words"));
        };
        match name_of(name) {
            Err(NotAName::Shape) => return Err(format!("line {n}: {SHAPE}")),
            Err(NotAName::Reserved) => return Err(format!("line {n}: the name {RESERVED}")),
            Ok(()) => {}
        }
        let Some(scope) = Scope::parse(scope) else { return Err(format!("line {n}: a scope is read, dashboards or admin")) };
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("line {n}: a fingerprint is the SHA-256 of the secret, 64 hexadecimal digits"));
        }
        let fingerprint = fingerprint.to_ascii_lowercase();
        if let Some((m, _)) = named.iter().find(|(_, t)| t.name == *name) {
            return Err(format!("line {n}: the name of line {m} again"));
        }
        if let Some((m, _)) = named.iter().find(|(_, t)| t.fingerprint == fingerprint) {
            return Err(format!("line {n}: the fingerprint of line {m} again"));
        }
        named.push((n, Named { name: name.to_string(), scope, fingerprint }));
    }
    Ok(named.into_iter().map(|(_, t)| t).collect())
}

/// The owner's token in `data`, or None when it is not there yet. It is read without following a
/// link, and refused when others can read it or it is empty. Its words quote nothing of it.
pub fn owner_token(data: &Path) -> Result<Option<String>, String> {
    let path = data.join(OWNER_FILE);
    let file = match std::fs::OpenOptions::new().read(true).custom_flags(NOFOLLOW).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let meta = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
    match crate::pki::private(&meta) {
        Ok(()) => {}
        Err(crate::pki::NotPrivate::Open(_)) => return Err(format!("{} can be read by others than its owner", path.display())),
        Err(why) => return Err(format!("{} {why}", path.display())),
    }
    let text = std::io::read_to_string(file).map_err(|e| format!("{}: {e}", path.display()))?;
    match text.trim() {
        "" => Err(format!("{} is empty: remove it, and the server makes a new token at its next start", path.display())),
        token => Ok(Some(token.to_string())),
    }
}

/// The owner's token in `data`: made the first time, of mode 600, and read from then on.
pub fn owner_token_made(data: &Path) -> Result<String, String> {
    if let Some(token) = owner_token(data)? {
        return Ok(token);
    }
    let path = data.join(OWNER_FILE);
    let bytes = crate::pki::random_bytes::<32>().map_err(|e| e.to_string())?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(token.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(token)
}

/// Why a list is not taken when it holds the owner's fingerprint, saying how to mend it.
fn owners_in(list: &Path, named: &[Named], owner: Option<&str>) -> Result<(), String> {
    let Some(owner) = owner else { return Ok(()) };
    let mut found = None;
    for t in named {
        if same(owner.as_bytes(), t.fingerprint.as_bytes()) {
            found = Some(t.name.clone());
        }
    }
    let Some(name) = found else { return Ok(()) };
    let data = list.parent().unwrap_or(Path::new("."));
    Err(format!(
        "{} holds the owner's token, under the name {name}: a named token is never the owner's. Revoke it with infr-server api-token --data {} --revoke {name}, and remove {}: the server makes the owner a new token at its next start",
        list.display(),
        data.display(),
        data.join(OWNER_FILE).display()
    ))
}

/// The named tokens a server holds, read again when the file changes, and the owner's. Cheap to
/// clone. Its `Debug` shows names and scopes, never a fingerprint.
#[derive(Clone, Default)]
pub struct Tokens {
    file: Option<Arc<Held>>,
    /// The SHA-256 of the owner's token; None takes no request as the owner's.
    owner: Option<String>,
}

struct Held {
    path: PathBuf,
    now: Mutex<Now>,
}

/// Who a credential is.
enum Who {
    Owner,
    Named(Named),
}

struct Now {
    /// The file as it was last read; None when it was not there.
    stamp: Option<Stamp>,
    named: Vec<Named>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (path, names) = match &self.file {
            Some(held) => (held.path.display().to_string(), held.now.lock().unwrap_or_else(|e| e.into_inner()).named.iter().map(|t| format!("{} ({})", t.name, t.scope.name())).collect()),
            None => (String::new(), Vec::new()),
        };
        f.debug_struct("Tokens").field("file", &path).field("names", &names).finish()
    }
}

impl Tokens {
    /// The named tokens in `data`'s `api-tokens`, where `data` is `serve`'s `--data`, and the
    /// owner's token in its `api-token` when it is there. No file is no named token; a file
    /// others can read, one that does not read, and a list holding the owner's token are refused.
    pub fn load(data: &Path) -> Result<Tokens, String> {
        let path = data.join(FILE);
        let stamp = lstamp(&path);
        let named = read(&path)?.unwrap_or_default();
        let owner = owner_token(data)?.map(|t| crate::pki::fingerprint(t.as_bytes()));
        owners_in(&path, &named, owner.as_deref())?;
        Ok(Tokens { file: Some(Arc::new(Held { path, now: Mutex::new(Now { stamp, named }) })), owner })
    }

    /// The same, the owner's token being `token`: the one the API is served with.
    pub fn with_owner(self, token: &str) -> Result<Tokens, String> {
        let owner = crate::pki::fingerprint(token.as_bytes());
        if let Some(held) = &self.file {
            owners_in(&held.path, &held.now.lock().unwrap_or_else(|e| e.into_inner()).named, Some(&owner))?;
        }
        Ok(Tokens { owner: Some(owner), ..self })
    }

    /// Who `given` is, as the file is now: a named token, the owner, or no one. Every fingerprint
    /// is compared, each in time that does not depend on where it first differs.
    fn who(&self, given: &str) -> Option<Who> {
        let fingerprint = crate::pki::fingerprint(given.as_bytes());
        if let Some(held) = self.file.as_ref() {
            let mut now = held.now.lock().unwrap_or_else(|e| e.into_inner());
            held.refresh(&mut now, self.owner.as_deref());
            let mut found = None;
            for t in &now.named {
                if same(fingerprint.as_bytes(), t.fingerprint.as_bytes()) {
                    found = Some(t.clone());
                }
            }
            if let Some(t) = found {
                return Some(Who::Named(t));
            }
        }
        self.owner.as_ref().filter(|owner| same(fingerprint.as_bytes(), owner.as_bytes())).map(|_| Who::Owner)
    }
}

/// The file's stamp, without following a link; None when it is not there.
fn lstamp(path: &Path) -> Option<Stamp> {
    std::fs::symlink_metadata(path).ok().map(|m| stamp(&m))
}

impl Held {
    /// The file read again when it changed. One that does not read, or holds the owner's token,
    /// takes no named token until it is fixed, and is said once.
    fn refresh(&self, now: &mut Now, owner: Option<&str>) {
        let stamp = lstamp(&self.path);
        if stamp == now.stamp {
            return;
        }
        now.stamp = stamp;
        now.named = match read(&self.path).and_then(|named| {
            let named = named.unwrap_or_default();
            owners_in(&self.path, &named, owner).map(|()| named)
        }) {
            Ok(named) => named,
            Err(why) => {
                eprintln!("infr-server: {why}: no named API token is taken until it is fixed");
                Vec::new()
            }
        };
    }
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---- The guard. ----

/// The API, each request authenticated: the owner's token, or a named token held to the scope
/// its method and path need. Any other is the 401, before any route is reached. Every route of
/// `router` is under it, and none merged after it.
pub fn guard(router: Router, tokens: Tokens) -> Router {
    router.layer(axum::middleware::from_fn(move |request: Request, next: Next| held(tokens.clone(), request, next)))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "))
}

async fn held(tokens: Tokens, request: Request, next: Next) -> Response {
    match bearer(request.headers()).and_then(|given| tokens.who(given)) {
        Some(Who::Owner) => next.run(request).await,
        Some(Who::Named(token)) => {
            let needed = needs(request.method(), request.uri().path());
            if token.scope < needed {
                return refused(&token, needed, request.method(), request.uri().path());
            }
            CALLER.scope(Caller { name: token.name }, next.run(request)).await
        }
        // None, an unknown one, and a revoked one: the API's 401, in its words.
        None => crate::api::refuse(StatusCode::UNAUTHORIZED, crate::api::NO_TOKEN),
    }
}

/// The 403: the token's name and scope, and the scope the request needs.
fn refused(token: &Named, needed: Scope, method: &Method, path: &str) -> Response {
    let what = match needed {
        Scope::Admin if method == Method::PUT && (path == "/v1/map-places" || path.strip_prefix("/v1/projects/").is_some_and(|rest| rest.split('/').count() == 2 && rest.ends_with("/map-places"))) => "writing the map's places needs the scope admin".to_string(),
        Scope::Dashboards => "writing dashboards needs the scope dashboards".to_string(),
        _ => {
            let path: String = if path.chars().count() > 100 { path.chars().take(99).chain(['…']).collect() } else { path.to_string() };
            format!("{method} {path} needs the scope {}", needed.name())
        }
    };
    let words = format!("this token, {}, {}; {what}", token.name, token.scope.may());
    (StatusCode::FORBIDDEN, Json(json!({ "error": words, "scope": token.scope.name(), "needs": needed.name() }))).into_response()
}

// ---- `infr-server api-token`: made and revoked on the server's machine. ----

/// The file's next version, made new beside it: also the lock that keeps two commands from
/// changing it at once. Removed whatever stops it before it is put in the file's place, and only
/// then: once renamed, the path may be another command's draft.
struct Draft {
    path: PathBuf,
    file: std::fs::File,
    /// Whether it was put in the file's place.
    put: bool,
}

impl Draft {
    fn take(list: &Path) -> Result<Draft, String> {
        let path = list.with_file_name(DRAFT);
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
            Ok(file) => Ok(Draft { path, file, put: false }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(format!("another infr-server api-token is changing {}, or one stopped while it did: if none runs, remove {}", list.display(), path.display()))
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// The tokens written, and put in the file's place in one step.
    fn put(mut self, list: &Path, named: &[Named]) -> Result<(), String> {
        let mut text = String::from("# infr-server api-token: one line a token: its name, its scope, and the SHA-256 of its secret\n");
        for t in named {
            text.push_str(&format!("{} {} {}\n", t.name, t.scope.name(), t.fingerprint));
        }
        self.file.write_all(text.as_bytes()).and_then(|()| self.file.sync_all()).map_err(|e| format!("{}: {e}", self.path.display()))?;
        std::fs::rename(&self.path, list).map_err(|e| format!("{}: {e}", list.display()))?;
        self.put = true;
        if let Some(dir) = list.parent()
            && let Ok(dir) = std::fs::File::open(dir)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        if !self.put {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Whether `to` is one of the server's own files in `data`, the owner's token, the list or its
/// draft, by any path: the same file, by device and inode, where it is there; else the same
/// directory, by device and inode, and the same name.
fn theirs(data: &Path, to: &Path) -> Result<(), String> {
    let files = [(OWNER_FILE, "the owner's token, which the server reads as the owner's"), (FILE, "the list of named tokens"), (DRAFT, "the draft of the list of named tokens")];
    let id = |m: std::fs::Metadata| (m.dev(), m.ino());
    let refused = |what: &str| Err(format!("{} is {what} in {}: a named token's secret is written to a file of its own, outside them", to.display(), data.display()));
    if let Ok(there) = std::fs::metadata(to).map(id) {
        for (file, what) in files {
            if std::fs::metadata(data.join(file)).map(id).is_ok_and(|f| f == there) {
                return refused(what);
            }
        }
    }
    let Some(name) = to.file_name() else { return Err(format!("{} names no file", to.display())) };
    let dir = match to.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if let (Ok(dir), Ok(data_dir)) = (std::fs::metadata(dir).map(id), std::fs::metadata(data).map(id))
        && dir == data_dir
        && let Some((_, what)) = files.iter().find(|(file, _)| name == *file)
    {
        return refused(what);
    }
    Ok(())
}

/// Makes the token `name` of `scope` in `data`'s file, and writes its secret to `to`, made new
/// with mode 600, and never one of the server's own files. Says what it made, never the secret.
pub fn make(data: &Path, name: &str, scope: Scope, to: &Path) -> Result<String, String> {
    name_ok(name)?;
    theirs(data, to)?;
    let list = data.join(FILE);
    let draft = Draft::take(&list)?;
    let mut named = read(&list)?.unwrap_or_default();
    if named.iter().any(|t| t.name == name) {
        return Err(format!("there is an API token named {name} already: revoke it first, with --revoke {name}"));
    }
    let bytes = crate::pki::random_bytes::<32>().map_err(|e| e.to_string())?;
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(format!("{} is there already: a token's secret is written to a new file only", to.display())),
        Err(e) => return Err(format!("{}: {e}", to.display())),
    };
    let written = file.write_all(secret.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| format!("{}: {e}", to.display()));
    named.push(Named { name: name.to_string(), scope, fingerprint: crate::pki::fingerprint(secret.as_bytes()) });
    if let Err(e) = written.and_then(|()| draft.put(&list, &named)) {
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    Ok(format!(
        "made the API token {name}, of scope {}: its secret is in {}, readable by you alone. The server takes it from its next request, and its changes are by {}",
        scope.name(),
        to.display(),
        author_of(name)
    ))
}

/// Removes the token `name` from `data`'s file: the server refuses it from its next request.
pub fn revoke(data: &Path, name: &str) -> Result<String, String> {
    let list = data.join(FILE);
    let draft = Draft::take(&list)?;
    let mut named = read(&list)?.unwrap_or_default();
    let before = named.len();
    named.retain(|t| t.name != name);
    if named.len() == before {
        return Err(format!("there is no API token named {name}"));
    }
    draft.put(&list, &named)?;
    Ok(format!("revoked the API token {name}: the server refuses it from its next request"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data directory with two tokens in its list.
    fn two() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in ["reader", "door-ai"] {
            make(dir.path(), name, Scope::Read, &dir.path().join(format!("{name}.token"))).unwrap();
        }
        dir
    }

    #[test]
    fn a_draft_that_fails_to_be_written_leaves_nothing_that_blocks_the_next_change() {
        let dir = two();
        let list = dir.path().join(FILE);
        let named = read(&list).unwrap().unwrap();
        // Its write fails: a draft whose file takes no writing.
        let draft = Draft::take(&list).unwrap();
        let failing = Draft { path: draft.path.clone(), file: std::fs::File::open(&draft.path).unwrap(), put: false };
        std::mem::forget(draft);
        assert!(failing.put(&list, &named).is_err());
        assert!(!dir.path().join(DRAFT).exists(), "a draft that was not written is left behind");
        assert_eq!(revoke(dir.path(), "reader").unwrap(), "revoked the API token reader: the server refuses it from its next request");
    }

    #[test]
    fn a_draft_that_fails_to_be_put_in_place_leaves_nothing_that_blocks_the_next_change() {
        let dir = two();
        let list = dir.path().join(FILE);
        let named = read(&list).unwrap().unwrap();
        let kept = std::fs::read_to_string(&list).unwrap();
        // Its rename fails: the list's place is a directory with a file in it.
        let draft = Draft::take(&list).unwrap();
        let aside = dir.path().join("list-aside");
        std::fs::rename(&list, &aside).unwrap();
        std::fs::create_dir(&list).unwrap();
        std::fs::write(list.join("x"), "").unwrap();
        assert!(draft.put(&list, &named).is_err());
        assert!(!dir.path().join(DRAFT).exists(), "a draft that was not put in place is left behind");
        std::fs::remove_dir_all(&list).unwrap();
        std::fs::rename(&aside, &list).unwrap();
        assert_eq!(std::fs::read_to_string(&list).unwrap(), kept);
        revoke(dir.path(), "door-ai").unwrap();
        assert_eq!(read(&list).unwrap().unwrap().iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["reader"]);
    }
}
