//! The API's OpenAPI document, served at `GET /v1/openapi.json` with no token.
//!
//! The document is `schema/api/openapi.json`, written by hand, and served byte for byte: it holds
//! no data, nothing of the server's state, and it is public in the repository anyway.
//!
//! `main.rs` calls `with_doc` on the API after `api_tokens::guard`, so the document's route is
//! outside the token's guard: a route merged after a layer is not under it.
//!
//! **Kept from drifting** by this file's tests, which fail when:
//! - a route of the API's files (`API_ROOTS`, and every module merged into the API's router, in
//!   turn) has a path or a method the document lacks, or the document has one no file declares;
//!   a route of any other file of the crate is in `ELSEWHERE`, with why it is not the API's; and
//!   the live router answers each documented method, and no other, on each documented path.
//!   `x-pending` is taken only on the operations `PENDING` names, and only while the code lacks
//!   them: once declared, an operation is checked as any other;
//! - a route asks for a query key the document does not list on it, or the document lists one it
//!   never asks for. Each operation is driven on the memory store with its example, with every
//!   documented parameter, with every one but one in turn, and with none; the keys asked are
//!   recorded by `questions::asked_for`. A route that reads its query through `Query<T>` asks
//!   nothing of the recorder: its keys are the fields its handler, and the helpers it hands the
//!   query to, read, among the fields the struct's deserializer names;
//! - a query kind's `x-binding` names a route, or a field's `to`, the document lacks there;
//! - an answer has a status its operation does not document, or does not validate against the
//!   documented schema: the answer's for a success, the refusal envelope for any other;
//! - an operation's `x-token-scope` is not the scope `api_tokens::needs` gives it, or a named
//!   token is not refused with 403 where its scope does not reach.
//!
//! `INFR_API_DOC=FILE` holds the code to that file instead of the repository's: a try of the
//! tests on an edited copy.

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;

/// The document, as the repository has it.
pub const DOCUMENT: &str = include_str!("../../../schema/api/openapi.json");

/// The API with its document beside it, at `/v1/openapi.json`, which needs no token.
pub fn with_doc(router: Router) -> Router {
    router.route("/v1/openapi.json", get(|| async { ([(header::CONTENT_TYPE, "application/json")], DOCUMENT).into_response() }))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use axum::Router;
    use axum::http::{StatusCode, header};
    use infr_model::v2::{CapState, Id128};
    use infr_resolve::testkit::{Host, S, cid};
    use serde_json::{Value, json};

    use crate::store::{Registry, Sender, Stream};
    use crate::store_memory::MemoryStore;

    // ---- Where routes are declared, and which are the API's. ----

    /// Where the API's router is assembled: `api::router_with`, and `with_doc` beside it. The
    /// API's files are these and every module they merge, `.merge(crate::MODULE::…)`, in turn: a
    /// new file of routes merged into the API is the API's, and in the document, without a list.
    const API_ROOTS: &[&str] = &["api.rs", "api_doc.rs"];

    /// Every route of another file of the crate, by file and path (or `fallback`), and why it is
    /// not in the document.
    const ELSEWHERE: &[(&str, &str, &str)] = &[
        ("page.rs", "/frame/html", "the html panel's shell, which a panel's own HTML runs in: the page's, served beside the API, with no token and no data"),
        ("page.rs", "fallback", "a path of the page that is no file is the page itself, index.html"),
        ("page.rs", "fallback_service", "every other path of the API's address is a file of the page, or the page itself"),
        ("gateway.rs", "/v1/batches", "the agents' listener, on its own address, with client certificates"),
        ("enrol.rs", "/v1/ca", "the agents' listener: an agent's enrolment"),
        ("enrol.rs", "/v1/enrol", "the agents' listener: an agent's enrolment"),
        ("enrol.rs", "/v1/renew", "the agents' listener: an agent's enrolment"),
        ("otlp_http.rs", "/v1/metrics", "the OTLP listener, on its own address, with ingest tokens"),
        ("otlp_http.rs", "/v1/logs", "the OTLP listener, on its own address, with ingest tokens"),
        ("otlp_http.rs", "/v1/traces", "the OTLP listener, on its own address, with ingest tokens"),
        ("capture.rs", "/v1/metrics", "the capture server, which records what an app sends, run alone"),
        ("capture.rs", "/v1/logs", "the capture server, which records what an app sends, run alone"),
        ("capture.rs", "/v1/traces", "the capture server, which records what an app sends, run alone"),
    ];

    /// Only the listed operations may carry `x-pending` while absent from the router.
    const PENDING: &[(&str, &str)] = &[];

    const METHODS: [&str; 5] = ["get", "put", "post", "delete", "patch"];
    const ROUTING: [&str; 8] = ["get", "put", "post", "delete", "patch", "head", "options", "trace"];

    #[derive(Clone, Debug, PartialEq)]
    enum Tok {
        Ident(String),
        Str(String),
        Punct(char),
    }

    /// Rust source as tokens: identifiers, string literals and punctuation, without comments,
    /// characters or lifetimes. Enough to read where routes are declared and what a handler reads.
    fn tokens(src: &str) -> Vec<Tok> {
        let b: Vec<char> = src.chars().collect();
        let at = |i: usize| b.get(i).copied().unwrap_or('\0');
        let (mut i, mut out) = (0, Vec::new());
        while i < b.len() {
            let c = b[i];
            if c.is_whitespace() {
                i += 1;
            } else if c == '/' && at(i + 1) == '/' {
                while i < b.len() && b[i] != '\n' {
                    i += 1;
                }
            } else if c == '/' && at(i + 1) == '*' {
                let mut depth = 0;
                loop {
                    if at(i) == '/' && at(i + 1) == '*' {
                        depth += 1;
                        i += 2;
                    } else if at(i) == '*' && at(i + 1) == '/' {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else if i >= b.len() {
                        break;
                    } else {
                        i += 1;
                    }
                }
            } else if let Some(start) = (c == 'r' || (c == 'b' && at(i + 1) == 'r')).then(|| i + if c == 'b' { 2 } else { 1 }).filter(|&j| {
                let mut k = j;
                while at(k) == '#' {
                    k += 1;
                }
                at(k) == '"'
            }) {
                let mut k = start;
                while at(k) == '#' {
                    k += 1;
                }
                let hashes = k - start;
                k += 1;
                let from = k;
                while k < b.len() && !(b[k] == '"' && (1..=hashes).all(|h| at(k + h) == '#')) {
                    k += 1;
                }
                out.push(Tok::Str(b[from..k.min(b.len())].iter().collect()));
                i = k + 1 + hashes;
            } else if c == '"' || (c == 'b' && at(i + 1) == '"') {
                let mut k = i + if c == 'b' { 2 } else { 1 };
                let mut s = String::new();
                while k < b.len() && b[k] != '"' {
                    if b[k] == '\\' {
                        s.push(b[k]);
                        k += 1;
                    }
                    s.push(at(k));
                    k += 1;
                }
                out.push(Tok::Str(s));
                i = k + 1;
            } else if c == '\'' {
                if at(i + 1) == '\\' {
                    let mut k = i + 3;
                    while k < b.len() && b[k] != '\'' {
                        k += 1;
                    }
                    i = k + 1;
                } else if at(i + 2) == '\'' {
                    i += 3;
                } else {
                    // A lifetime or a label: its name is read as an identifier, and means nothing here.
                    i += 1;
                }
            } else if c.is_alphanumeric() || c == '_' {
                let from = i;
                while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_') {
                    i += 1;
                }
                out.push(Tok::Ident(b[from..i].iter().collect()));
            } else {
                out.push(Tok::Punct(c));
                i += 1;
            }
        }
        out
    }

    fn ident(t: Option<&Tok>) -> Option<&str> {
        match t {
            Some(Tok::Ident(s)) => Some(s),
            _ => None,
        }
    }

    /// Where the bracket opened at `open` closes.
    fn closing(toks: &[Tok], open: usize) -> usize {
        let mut depth = 0i32;
        for (j, t) in toks.iter().enumerate().skip(open) {
            match t {
                Tok::Punct('(' | '[' | '{') => depth += 1,
                Tok::Punct(')' | ']' | '}') => {
                    depth -= 1;
                    if depth == 0 {
                        return j;
                    }
                }
                _ => {}
            }
        }
        toks.len()
    }

    /// One `.route(…)`, `.nest(…)`, `.route_service(…)`, `.fallback(…)` or the like.
    #[derive(Clone, Debug)]
    struct Declared {
        file: String,
        call: String,
        /// Its path, when its first argument is a literal.
        path: Option<String>,
        /// Each method and its handler's name, when the handler is a function named there.
        methods: Vec<(String, Option<String>)>,
    }

    fn declared(file: &str, toks: &[Tok]) -> Vec<Declared> {
        let calls = ["route", "route_service", "nest", "nest_service", "fallback", "fallback_service"];
        let mut out = Vec::new();
        for i in 0..toks.len().saturating_sub(2) {
            let Some(call) = ident(toks.get(i + 1)).filter(|c| calls.contains(c)) else { continue };
            if toks[i] != Tok::Punct('.') || toks[i + 2] != Tok::Punct('(') {
                continue;
            }
            let end = closing(toks, i + 2);
            let args = &toks[i + 3..end];
            let path = match args.first() {
                Some(Tok::Str(s)) => Some(s.clone()),
                _ => None,
            };
            let mut methods = Vec::new();
            let mut depth = 0i32;
            for (k, t) in args.iter().enumerate() {
                match t {
                    Tok::Punct('(' | '[' | '{') => depth += 1,
                    Tok::Punct(')' | ']' | '}') => depth -= 1,
                    Tok::Ident(m) if depth == 0 && ROUTING.contains(&m.as_str()) && matches!(args.get(k + 1), Some(Tok::Punct('(' | ':'))) => {
                        let open = (k + 1..args.len()).find(|&j| args[j] == Tok::Punct('('));
                        let handler = open.and_then(|o| ident(args.get(o + 1))).map(str::to_string);
                        methods.push((m.clone(), handler));
                    }
                    _ => {}
                }
            }
            out.push(Declared { file: file.to_string(), call: call.to_string(), path, methods });
        }
        out
    }

    /// Every `.rs` file of the crate's `src/`, by its path under it.
    fn sources() -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    walk(&path, root, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    out.push((name, std::fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let root = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out
    }

    /// Every route the crate declares.
    fn all_declared() -> Vec<Declared> {
        sources().iter().flat_map(|(file, text)| declared(file, &tokens(text))).collect()
    }

    /// The API's files: its roots, and each module merged into one of them, in turn.
    fn api_files() -> BTreeSet<String> {
        let files: BTreeMap<String, Vec<Tok>> = sources().into_iter().map(|(f, t)| (f, tokens(&t))).collect();
        let mut api: BTreeSet<String> = API_ROOTS.iter().map(|f| f.to_string()).collect();
        let mut todo: Vec<String> = api.iter().cloned().collect();
        while let Some(file) = todo.pop() {
            let Some(toks) = files.get(&file) else { continue };
            for i in 0..toks.len().saturating_sub(6) {
                let merged = toks[i] == Tok::Punct('.') && ident(toks.get(i + 1)) == Some("merge") && toks[i + 2] == Tok::Punct('(') && ident(toks.get(i + 3)) == Some("crate") && toks[i + 4] == Tok::Punct(':') && toks[i + 5] == Tok::Punct(':');
                let Some(module) = ident(toks.get(i + 6)).filter(|_| merged) else { continue };
                for candidate in [format!("{module}.rs"), format!("{module}/mod.rs")] {
                    if files.contains_key(&candidate) && api.insert(candidate.clone()) {
                        todo.push(candidate);
                    }
                }
            }
        }
        api
    }

    /// The API's routes as the code declares them, by method and path, with the file and the handler.
    /// A route by its method and path, as the code declares it.
    type Route = (String, String);

    /// Each route the API declares, with its file and its handler's name.
    type Routes = BTreeMap<Route, (String, Option<String>)>;

    fn api_routes(found: &[Declared]) -> (Routes, Vec<String>) {
        let (mut routes, mut problems) = (BTreeMap::new(), Vec::new());
        let api_files = api_files();
        for d in found {
            if api_files.contains(&d.file) {
                match (d.call.as_str(), &d.path) {
                    ("route", Some(path)) if !d.methods.is_empty() => {
                        for (m, h) in &d.methods {
                            routes.insert((m.clone(), path.clone()), (d.file.clone(), h.clone()));
                        }
                    }
                    ("route", Some(path)) => problems.push(format!("{}: the route {path} names no method this test reads (get, put, post, delete…): write its method router in the .route( call", d.file)),
                    (call, path) => problems.push(format!("{}: .{call}({}) is not a .route( with a literal path, which this test cannot read: declare the API's routes as .route(\"/v1/…\", get(handler))", d.file, path.as_deref().unwrap_or("…"))),
                }
            } else {
                let key = d.path.clone().unwrap_or_else(|| d.call.clone());
                if !ELSEWHERE.iter().any(|(f, p, _)| *f == d.file && *p == key) {
                    problems.push(format!("{}: .{}({key}) is declared and is neither in schema/api/openapi.json nor in api_doc.rs's ELSEWHERE: document it, or, when it is not the API's, list it there with why", d.file, d.call));
                }
            }
        }
        for (f, p, _) in ELSEWHERE {
            if !found.iter().any(|d| d.file == *f && d.path.clone().unwrap_or_else(|| d.call.clone()) == *p) {
                problems.push(format!("ELSEWHERE lists {f} {p}, which no file declares now: take it out"));
            }
        }
        (routes, problems)
    }

    // ---- The document. ----

    /// The document the code is held to: the repository's, or, for a try, the file `INFR_API_DOC` names.
    fn document() -> Value {
        match std::env::var("INFR_API_DOC") {
            Ok(path) => serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("INFR_API_DOC={path}: {e}"))).unwrap_or_else(|e| panic!("INFR_API_DOC={path} is not JSON: {e}")),
            Err(_) => serde_json::from_str(super::DOCUMENT).expect("schema/api/openapi.json is JSON"),
        }
    }

    /// One documented operation.
    struct Op<'a> {
        method: &'static str,
        path: &'a str,
        op: &'a Value,
    }

    impl Op<'_> {
        fn name(&self) -> String {
            format!("{} {}", self.method.to_uppercase(), self.path)
        }

        fn pending(&self) -> bool {
            self.op["x-pending"].as_bool() == Some(true)
        }

        fn open(&self) -> bool {
            self.op["security"].as_array().is_some_and(Vec::is_empty)
        }
    }

    fn ops(doc: &Value) -> Vec<Op<'_>> {
        let mut out = Vec::new();
        for (path, item) in doc["paths"].as_object().into_iter().flatten() {
            for m in METHODS {
                if let Some(op) = item.get(m) {
                    out.push(Op { method: m, path, op });
                }
            }
        }
        out
    }

    /// A value, or what its `$ref` points at in the document.
    fn resolved<'a>(doc: &'a Value, v: &'a Value) -> &'a Value {
        match v.get("$ref").and_then(Value::as_str).and_then(|r| r.strip_prefix('#')) {
            Some(pointer) => resolved(doc, doc.pointer(pointer).unwrap_or(&Value::Null)),
            None => v,
        }
    }

    /// An operation's parameters in one place: `path`, `query` or `header`.
    fn params<'a>(op: &'a Value, place: &str) -> Vec<&'a Value> {
        op["parameters"].as_array().into_iter().flatten().filter(|p| p["in"] == place).collect()
    }

    fn names(ps: &[&Value]) -> BTreeSet<String> {
        ps.iter().filter_map(|p| p["name"].as_str()).map(str::to_string).collect()
    }

    /// A value as a query string or a header carries it.
    fn text_of(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Bool(b) => if *b { "yes" } else { "no" }.to_string(),
            other => other.to_string(),
        }
    }

    fn encoded(s: &str) -> String {
        form_urlencoded::byte_serialize(s.as_bytes()).collect()
    }

    // ---- One server on the memory store, holding a piece of the lab's kept hour of orchard. ----

    /// The kept hour's window, as its held address gives it.
    const FROM: u64 = 1_795_793_590_000_000_000;
    const TO: u64 = 1_795_797_190_000_000_000;
    const TOKEN: &str = "drift-test-token";
    const BEARER: (&str, &str) = ("authorization", "Bearer drift-test-token");
    /// The lab's host, as orchard's cluster lab names it.
    const HOST: u128 = 0x46ab7db215b09e6224f7e94dedb9a4a5;
    const TRACE: &str = "0faefbb5c9e15073fdc596ed5546a89b";
    /// orchard's token, as the lab names it.
    const SENDER: u128 = 0x0c4a7e5d9b8f4e21a6b3c2d1e0f9a8b7;

    /// orchard as the lab keeps it, under a name: three workload parts in its cluster lab, and its people.
    fn orchard_project(name: &str) -> String {
        json!({ "schema": "infrensic.project/1", "name": name, "title": "Orchard",
            "clusters": [{ "name": "lab", "producers": [format!("{HOST:032x}")] }],
            "parts": [
                { "id": "backend", "workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "orchard", "name": "backend" } },
                { "id": "frontend", "workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "orchard", "name": "frontend-vite" } },
                { "id": "importer", "workload": { "authority": "cluster:lab", "kind": "K8s", "namespace": "orchard", "name": "importer" } },
                { "id": "people", "title": "People" } ],
            "landing": "overview",
            "enrichers": [{ "kind": "geo", "fields": ["attr.client_ip", "attr.client.address"] }, { "kind": "user-agent", "fields": ["attr.user_agent", "attr.user_agent.original"] }] })
        .to_string()
    }

    struct Answer {
        status: StatusCode,
        text: String,
        /// The headers of `HEADERS` it carries, by their names as the document writes them.
        headers: BTreeSet<&'static str>,
    }

    /// The answers' headers the document must say, where an answer carries them: a version's,
    /// and when to send a write again.
    const HEADERS: [(&str, header::HeaderName); 2] = [("ETag", header::ETAG), ("Retry-After", header::RETRY_AFTER)];

    async fn ask(app: &Router, method: &str, uri: &str, headers: &[(String, String)], body: &str) -> Answer {
        use http_body_util::BodyExt;
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            request = request.header(k.as_str(), v.as_str());
        }
        let r = tower::ServiceExt::oneshot(app.clone(), request.body(axum::body::Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = r.status();
        let carried = HEADERS.iter().filter(|(_, h)| r.headers().contains_key(h)).map(|(name, _)| *name).collect();
        let text = String::from_utf8_lossy(&r.into_body().collect().await.unwrap().to_bytes()).into_owned();
        Answer { status, text, headers: carried }
    }

    fn owner() -> Vec<(String, String)> {
        vec![(BEARER.0.into(), BEARER.1.into())]
    }

    /// The API as `main.rs` serves it, on a memory store holding orchard: its project at version
    /// 1, its landing overview at version 2 (the starter, then the repository's orchard
    /// dashboard), the same as table at version 1, orchard-made (orchard under another name) with its starter alone, a host of
    /// the cluster lab running backend through the hour, and backend's lines, requests, a
    /// duration histogram and one trace, sent by orchard's token orchard-lab.
    async fn served() -> Router {
        served_with(crate::api_tokens::Tokens::default().with_owner(TOKEN).unwrap()).await
    }

    /// The same, its guard holding these named tokens.
    async fn served_with(tokens: crate::api_tokens::Tokens) -> Router {
        let store = Arc::new(MemoryStore::default());
        let tenant = "t";
        let mut h = Host::new(1);
        h.producer = Id128(HOST);
        h.step_wall((FROM as i64 - infr_resolve::testkit::T0 as i64) / S as i64 - 60);
        h.coverage(&[("metrics", CapState::Ok)]);
        let process = h.contained(100, 1, "/app/backend", &cid('a'), true);
        let pod = h.pod_container(&cid('a'), "backend-68d9c7b5cf-rt4mq", "orchard", "backend");
        for i in 0..=245u64 {
            h.at(i as f64 * 15.0).scan();
            if i == 0 {
                h.see(pod.clone());
                h.see(process.clone());
            } else {
                h.restate(pod.clone());
                h.restate(process.clone());
            }
        }
        let records = h.records();
        let (producer, epoch, last) = (records[0].producer, records[0].epoch, records.last().unwrap().seq);
        let text: Vec<String> = records.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
        crate::gateway::store(&*store, tenant, Stream::Records, producer, epoch, records.into_iter().zip(text.iter().map(String::as_str)).collect(), last).await.unwrap();
        let api = crate::api::router(store.clone(), tenant.into(), TOKEN.into());
        let made_new = [owner(), vec![("if-none-match".into(), "*".into())]].concat();
        for name in ["orchard", "orchard-made"] {
            let made = ask(&api, "PUT", &format!("/v1/projects/{name}"), &made_new, &orchard_project(name)).await;
            assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
        }
        let dashboard = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/examples/orchard.dashboard.json")).unwrap();
        let put = ask(&api, "PUT", "/v1/projects/orchard/dashboards/overview?note=the%20kept%20landing", &[owner(), vec![("if-match".into(), "\"1\"".into())]].concat(), &dashboard).await;
        assert_eq!(put.status, StatusCode::OK, "{}", put.text);
        let table = ask(&api, "PUT", "/v1/projects/orchard/dashboards/table", &[owner(), vec![("if-none-match".into(), "*".into())]].concat(), &dashboard).await;
        assert_eq!(table.status, StatusCode::CREATED, "{}", table.text);
        let sender = Sender { tenant: tenant.into(), name: "orchard-lab".into(), id: Id128(SENDER), scope: "cluster:lab".into(), project: Some("orchard".into()) };
        store.ingest_token_make(&sender, "hash-orchard-lab").await.unwrap();
        send_backend(&*store, &sender).await;
        super::with_doc(crate::api_tokens::guard(api, tokens))
    }

    /// backend's telemetry over the hour, as orchard's token sends it.
    async fn send_backend<S2: crate::store::Store>(store: &S2, sender: &Sender) {
        use crate::otlp::Signal;
        use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
        use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
        use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
        use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value as Any};
        use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
        use opentelemetry_proto::tonic::metrics::v1::{Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, metric::Data, number_data_point};
        use opentelemetry_proto::tonic::resource::v1::Resource;
        use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
        use prost::Message;
        let kv = |k: &str, v: &str| KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Any::StringValue(v.into())) }), ..Default::default() };
        let resource = || Some(Resource { attributes: vec![kv("service.name", "orchard-api"), kv("k8s.namespace.name", "orchard"), kv("k8s.pod.name", "backend-68d9c7b5cf-rt4mq")], ..Default::default() });
        let at = |secs: u64| FROM + secs * S;
        let send = async |signal: Signal, body: Vec<u8>| {
            let decoded = crate::otlp::decode(signal, &body).unwrap();
            let done = crate::otlp_http::ingest(store, sender, signal, &body, decoded, TO).await.unwrap();
            assert_eq!(done.rejected, 0, "{}", done.why);
        };
        let lines = (0..60u64).map(|i| LogRecord { time_unix_nano: at(i * 60), observed_time_unix_nano: at(i * 60), severity_text: "INFO".into(), body: Some(AnyValue { value: Some(Any::StringValue("GET /api/orders 200".into())) }), attributes: vec![kv("route", "/api/orders"), kv("duration_ms", &format!("{}", 40 + i % 7)), kv("client_ip", "192.0.2.20")], ..Default::default() }).collect();
        send(Signal::Logs, ExportLogsServiceRequest { resource_logs: vec![ResourceLogs { resource: resource(), scope_logs: vec![ScopeLogs { log_records: lines, ..Default::default() }], ..Default::default() }] }.encode_to_vec()).await;
        let counter = (0..60u64).map(|i| NumberDataPoint { attributes: vec![kv("route", "/api/orders"), kv("status_code", "200")], start_time_unix_nano: at(0), time_unix_nano: at(i * 60), value: Some(number_data_point::Value::AsDouble((i * 400) as f64)), ..Default::default() }).collect();
        let histogram = (0..60u64).map(|i| HistogramDataPoint { attributes: vec![kv("route", "/api/orders")], start_time_unix_nano: at(0), time_unix_nano: at(i * 60), count: i * 400, explicit_bounds: vec![0.1, 0.5, 1.0, 2.0], bucket_counts: vec![i * 300, i * 80, i * 15, i * 5, 0], ..Default::default() }).collect();
        let metrics = vec![
            Metric { name: "orchard_http_server_requests_total".into(), data: Some(Data::Sum(Sum { data_points: counter, aggregation_temporality: 2, is_monotonic: true })), ..Default::default() },
            Metric { name: "orchard_http_server_request_duration_seconds".into(), data: Some(Data::Histogram(Histogram { data_points: histogram, aggregation_temporality: 2 })), ..Default::default() },
        ];
        send(Signal::Metrics, ExportMetricsServiceRequest { resource_metrics: vec![ResourceMetrics { resource: resource(), scope_metrics: vec![ScopeMetrics { metrics, ..Default::default() }], ..Default::default() }] }.encode_to_vec()).await;
        let id: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&TRACE[i * 2..i * 2 + 2], 16).unwrap()).collect();
        let span = |span: u8, parent: Option<u8>, start: u64, took: u64| Span { trace_id: id.clone(), span_id: vec![0, 0, 0, 0, 0, 0, 0, span], parent_span_id: parent.map(|p| vec![0, 0, 0, 0, 0, 0, 0, p]).unwrap_or_default(), name: "GET /api/orders".into(), kind: 2, start_time_unix_nano: start, end_time_unix_nano: start + took, attributes: vec![kv("http.route", "/api/orders")], ..Default::default() };
        let spans = vec![span(1, None, at(1800), 1_440_000_000), span(2, Some(1), at(1800) + 2_000_000, 1_400_000_000)];
        send(Signal::Traces, ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: resource(), scope_spans: vec![ScopeSpans { spans, ..Default::default() }], ..Default::default() }] }.encode_to_vec()).await;
    }

    // ---- Each operation, driven: its example, every documented parameter, and none. ----

    struct Drive {
        what: &'static str,
        method: String,
        uri: String,
        query: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    struct Driven {
        drive: Drive,
        answer: Answer,
        /// The query keys the route asked for.
        keys: BTreeSet<String>,
    }

    fn body_text(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => serde_json::to_string_pretty(other).unwrap() + "\n",
        }
    }

    /// The path with each `{param}` as its example gives it.
    fn filled_path(op: &Op) -> String {
        let mut path = op.path.to_string();
        for p in params(op.op, "path") {
            path = path.replace(&format!("{{{}}}", p["name"].as_str().unwrap_or_default()), &encoded(&text_of(&p["example"])));
        }
        path
    }

    fn drives(op: &Op) -> Vec<Drive> {
        let token = if op.open() { Vec::new() } else { owner() };
        let body = body_text(&op.op["requestBody"]["content"]["application/json"]["example"]);
        let mut out = Vec::new();
        // Its example, as the document writes it.
        let example = &op.op["x-example"];
        if let Some(line) = example["request"].as_str() {
            let (method, target) = line.split_once(' ').unwrap_or(("", line));
            let query = target.split_once('?').map_or("", |(_, q)| q).to_string();
            let mut headers = token.clone();
            headers.extend(example["headers"].as_object().into_iter().flatten().map(|(k, v)| (k.to_lowercase(), text_of(v))));
            let body = if example.get("body").is_some() { body_text(&example["body"]) } else { body.clone() };
            out.push(Drive { what: "its example", method: method.to_string(), uri: target.to_string(), query, headers, body });
        }
        // Every documented parameter, each with its example: repeated ones with each of theirs.
        let mut pairs = Vec::new();
        for p in params(op.op, "query") {
            let name = p["name"].as_str().unwrap_or_default();
            match &p["example"] {
                Value::Array(items) => pairs.extend(items.iter().map(|v| (name.to_string(), text_of(v)))),
                v => pairs.push((name.to_string(), text_of(v))),
            }
        }
        let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(&pairs).finish();
        let mut headers = token.clone();
        headers.extend(params(op.op, "header").iter().map(|p| (p["name"].as_str().unwrap_or_default().to_lowercase(), text_of(&p["example"]))));
        let path = filled_path(op);
        out.push(Drive { what: "every parameter", method: op.method.to_uppercase(), uri: format!("{path}?{query}"), query, headers: headers.clone(), body: body.clone() });
        // Every one but one, for each: a key read only past a refusal another key causes, such as
        // workload past unclaimed's, is read when that other key is the one left out.
        for left_out in names(&params(op.op, "query")) {
            let some: Vec<&(String, String)> = pairs.iter().filter(|(k, _)| *k != left_out).collect();
            let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(some).finish();
            out.push(Drive { what: "every parameter but one", method: op.method.to_uppercase(), uri: format!("{path}?{query}"), query, headers: headers.clone(), body: body.clone() });
        }
        // None of them.
        out.push(Drive { what: "no parameter", method: op.method.to_uppercase(), uri: path, query: String::new(), headers: token, body: String::new() });
        out
    }

    /// A drive, on the app given, or on a server of its own for a write: what one write does
    /// never changes what the next drive is answered.
    async fn drive(d: Drive, shared: Option<&Router>) -> Driven {
        let own;
        let app = match shared {
            Some(app) => app,
            None => {
                own = served().await;
                &own
            }
        };
        crate::questions::record_asked(&d.query);
        let answer = ask(app, &d.method, &d.uri, &d.headers, &d.body).await;
        let keys = crate::questions::recorded();
        Driven { drive: d, answer, keys }
    }

    /// Each live operation's drives, by its name.
    async fn driven(doc: &Value, live: &BTreeSet<(String, String)>) -> BTreeMap<String, Vec<Driven>> {
        let mut out = BTreeMap::new();
        for op in ops(doc) {
            if !live.contains(&(op.method.to_string(), op.path.to_string())) {
                continue;
            }
            // A reading's drives share one server; a write's each have their own.
            let shared = if op.method == "get" { Some(served().await) } else { None };
            let mut all = Vec::new();
            for d in drives(&op) {
                all.push(drive(d, shared.as_ref()).await);
            }
            out.insert(op.name(), all);
        }
        out
    }

    /// The routes the code declares, as the document names them, the document's own among them.
    fn live_routes() -> BTreeSet<(String, String)> {
        api_routes(&all_declared()).0.into_keys().collect()
    }

    // ---- What a handler that reads `Query<T>` reads. ----

    /// The fields a struct's deserializer names: the query keys `Query<T>` reads into it.
    fn fields_of<T: serde::de::DeserializeOwned>() -> BTreeSet<String> {
        use serde::de::{Error, Visitor};
        struct Fields(std::cell::Cell<&'static [&'static str]>);
        impl<'de> serde::Deserializer<'de> for &Fields {
            type Error = serde::de::value::Error;
            fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
                Err(Self::Error::custom("only a struct's fields are read"))
            }
            fn deserialize_struct<V: Visitor<'de>>(self, _: &'static str, fields: &'static [&'static str], _: V) -> Result<V::Value, Self::Error> {
                self.0.set(fields);
                Err(Self::Error::custom("its fields are read"))
            }
            serde::forward_to_deserialize_any! { bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any }
        }
        let fields = Fields(std::cell::Cell::new(&[]));
        let _ = T::deserialize(&fields);
        fields.0.get().iter().map(|f| f.to_string()).collect()
    }

    /// The structs the API reads a query into, by name, with their fields.
    fn typed_queries() -> BTreeMap<&'static str, BTreeSet<String>> {
        [("Question", fields_of::<crate::api::Question>()), ("RecordsQuestion", fields_of::<crate::api::RecordsQuestion>())].into()
    }

    /// A function's signature and body, by its name, in one file's tokens.
    fn function<'a>(toks: &'a [Tok], name: &str) -> Option<(&'a [Tok], &'a [Tok])> {
        let at = (0..toks.len().saturating_sub(1)).find(|&i| toks[i] == Tok::Ident("fn".into()) && ident(toks.get(i + 1)) == Some(name))?;
        function_at(toks, at)
    }

    /// The bodies of every function of a name in one file's tokens: a method's among them.
    fn bodies<'a>(toks: &'a [Tok], name: &str) -> Vec<&'a [Tok]> {
        (0..toks.len().saturating_sub(1)).filter(|&i| toks[i] == Tok::Ident("fn".into()) && ident(toks.get(i + 1)) == Some(name)).filter_map(|at| function_at(toks, at)).map(|(_, body)| body).collect()
    }

    /// The signature and body of the function whose `fn` is at `at`.
    fn function_at(toks: &[Tok], at: usize) -> Option<(&[Tok], &[Tok])> {
        let mut depth = 0i32;
        let open = (at..toks.len()).find(|&j| {
            match &toks[j] {
                Tok::Punct('(' | '[') => depth += 1,
                Tok::Punct(')' | ']') => depth -= 1,
                _ => {}
            }
            depth == 0 && toks[j] == Tok::Punct('{')
        })?;
        Some((&toks[at..open], &toks[open..=closing(toks, open)]))
    }

    /// How a handler takes its query: `Ok(None)` for raw, through the recorder; `Ok(Some(keys))`
    /// for a struct, the keys it and its helpers read; or the words of why it cannot be told.
    fn typed_keys(file_toks: &[Tok], handler: &str, structs: &BTreeMap<&'static str, BTreeSet<String>>) -> Result<Option<BTreeSet<String>>, String> {
        let Some((signature, body)) = function(file_toks, handler) else { return Err(format!("no fn {handler} is found in its file")) };
        let typed = (0..signature.len().saturating_sub(3)).find(|&i| signature[i] == Tok::Ident("Query".into()) && signature[i + 1] == Tok::Punct('<'));
        let Some(i) = typed else { return Ok(None) };
        let name = ident(signature.get(i + 2)).unwrap_or_default();
        let Some(fields) = structs.get(name) else { return Err(format!("{handler} reads Query<{name}>: add {name} to api_doc.rs's typed_queries, so its keys are known")) };
        // The variable the query is bound to: `Query(q): Query<Question>`.
        let var = (0..i).rev().find_map(|j| (signature[j] == Tok::Ident("Query".into()) && signature.get(j + 1) == Some(&Tok::Punct('('))).then(|| ident(signature.get(j + 2))).flatten()).unwrap_or("q");
        let mut keys = BTreeSet::new();
        let mut seen = BTreeSet::new();
        read_fields(file_toks, body, var, name, fields, &mut keys, &mut seen);
        Ok(Some(keys))
    }

    /// The fields of `var` that a body reads, and those of the helpers it passes `var` to.
    fn read_fields(file_toks: &[Tok], body: &[Tok], var: &str, struct_name: &str, fields: &BTreeSet<String>, keys: &mut BTreeSet<String>, seen: &mut BTreeSet<String>) {
        for i in 0..body.len().saturating_sub(2) {
            if ident(body.get(i)) == Some(var)
                && body[i + 1] == Tok::Punct('.')
                && let Some(f) = ident(body.get(i + 2)).filter(|f| fields.contains(*f))
            {
                keys.insert(f.to_string());
            }
            // `helper(&q` or `helper(q`, the query handed on whole.
            if let (Some(helper), Tok::Punct('(')) = (ident(body.get(i)), &body[i + 1]) {
                let arg = if body.get(i + 2) == Some(&Tok::Punct('&')) { i + 3 } else { i + 2 };
                if ident(body.get(arg)) == Some(var)
                    && matches!(body.get(arg + 1), Some(Tok::Punct(',' | ')')))
                    && seen.insert(helper.to_string())
                    && let Some((signature, inner)) = function(file_toks, helper)
                {
                    // Its parameter of the struct's type: `q: &Question`.
                    let param = (0..signature.len().saturating_sub(3)).find_map(|j| (signature[j + 1] == Tok::Punct(':') && signature[j + 2] == Tok::Punct('&') && ident(signature.get(j + 3)) == Some(struct_name)).then(|| ident(signature.get(j))).flatten());
                    if let Some(param) = param {
                        read_fields(file_toks, inner, param, struct_name, fields, keys, seen);
                    }
                }
            }
        }
    }

    /// The query keys each declared route reads through a struct, by method and path; a route
    /// absent from the map reads its raw query, through the recorder.
    fn typed_routes() -> (BTreeMap<Route, BTreeSet<String>>, Vec<String>) {
        let files: BTreeMap<String, Vec<Tok>> = sources().into_iter().map(|(f, t)| (f, tokens(&t))).collect();
        let structs = typed_queries();
        let (routes, _) = api_routes(&all_declared());
        let (mut out, mut problems) = (BTreeMap::new(), Vec::new());
        for ((method, path), (file, handler)) in routes {
            let Some(handler) = handler else { continue };
            match typed_keys(&files[&file], &handler, &structs) {
                Ok(Some(keys)) => _ = out.insert((method, path), keys),
                Ok(None) => {}
                Err(why) => problems.push(format!("{} {path}: {why}", method.to_uppercase())),
            }
        }
        (out, problems)
    }

    // ---- What a handler can answer that no drive may reach, read from its source. ----

    /// A status or a header a handler can answer, by the identifier of the source that answers
    /// it: the store's 503 (`not_now`'s, and a busy write's), a change's 428 (`base_of`'s), a
    /// version's ETag, and a busy write's Retry-After. The drives on the memory store reach few
    /// of these: the source says them whether or not a drive does.
    const MARKS: [(&str, &str); 4] = [("SERVICE_UNAVAILABLE", "503"), ("PRECONDITION_REQUIRED", "428"), ("ETAG", "ETag"), ("RETRY_AFTER", "Retry-After")];

    /// The combinators a function is handed to as a value.
    const HANDED_TO: [&str; 9] = ["map_err", "map", "and_then", "or_else", "ok_or_else", "unwrap_or_else", "map_or_else", "filter_map", "flat_map"];

    /// The marks a handler reaches: in its body, and in each function of the API's files it
    /// calls or hands on as a value (`map_err(not_now)`), in turn. A method (`x.f(…)`) is not
    /// followed; a name is the function of its own file when it has one, else of each API file.
    fn reached(files: &BTreeMap<String, Vec<Tok>>, api: &BTreeSet<String>, file: &str, handler: &str) -> BTreeSet<&'static str> {
        let mut marks = BTreeSet::new();
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        let mut todo = vec![(file.to_string(), handler.to_string())];
        while let Some((file, name)) = todo.pop() {
            if !seen.insert((file.clone(), name.clone())) {
                continue;
            }
            for body in bodies(&files[&file], &name) {
                for (i, t) in body.iter().enumerate() {
                    let Tok::Ident(id) = t else { continue };
                    if let Some((_, mark)) = MARKS.iter().find(|(m, _)| m == id) {
                        marks.insert(*mark);
                    }
                    let (before, after, after2) = (body.get(i.wrapping_sub(1)), body.get(i + 1), body.get(i + 2));
                    // A call, `name(` or `name::<S>(`; or a function handed on, `(name)`, `(name,`.
                    let turbofish = after == Some(&Tok::Punct(':')) && after2 == Some(&Tok::Punct(':')) && body.get(i + 3) == Some(&Tok::Punct('<'));
                    let called = after == Some(&Tok::Punct('(')) || turbofish;
                    // Handed on: the one argument of a combinator, `map_err(not_now)`; never a
                    // pattern's name, as `Ok(read) => read`.
                    let combinator = i >= 2 && before == Some(&Tok::Punct('(')) && ident(body.get(i - 2)).is_some_and(|c| HANDED_TO.contains(&c));
                    let handed = combinator && after == Some(&Tok::Punct(')'));
                    if before == Some(&Tok::Punct('.')) || !(called || handed) {
                        continue;
                    }
                    // `MODULE::name`: that module's file, when it is the API's, and else nothing of it.
                    let pathed = i >= 3 && body[i - 1] == Tok::Punct(':') && body[i - 2] == Tok::Punct(':');
                    let module = pathed.then(|| ident(body.get(i - 3))).flatten().map(|m| format!("{m}.rs"));
                    let own = files[&file].iter().zip(files[&file].iter().skip(1)).any(|(a, b)| *a == Tok::Ident("fn".into()) && ident(Some(b)) == Some(id.as_str()));
                    let wheres: Vec<String> = match module {
                        Some(m) if api.contains(&m) => vec![m],
                        Some(_) => Vec::new(),
                        None if own => vec![file.clone()],
                        None => api.iter().filter(|f| files.get(*f).is_some_and(|toks| toks.iter().zip(toks.iter().skip(1)).any(|(a, b)| *a == Tok::Ident("fn".into()) && ident(Some(b)) == Some(id.as_str())))).cloned().collect(),
                    };
                    todo.extend(wheres.into_iter().map(|f| (f, id.clone())));
                }
            }
        }
        marks
    }

    /// Each declared route's marks, by method and path.
    fn marks_of_routes() -> BTreeMap<Route, BTreeSet<&'static str>> {
        let files: BTreeMap<String, Vec<Tok>> = sources().into_iter().map(|(f, t)| (f, tokens(&t))).collect();
        let api = api_files();
        let (routes, _) = api_routes(&all_declared());
        routes.into_iter().filter_map(|(route, (file, handler))| handler.map(|h| (route, reached(&files, &api, &file, &h)))).collect()
    }

    // ---- The checks, each a list of problems, so a test can show that each fails. ----

    /// Paths and methods: the code's against the document's.
    fn route_problems(doc: &Value) -> Vec<String> {
        let found = all_declared();
        let (code, mut problems) = api_routes(&found);
        let documented: BTreeMap<(String, String), bool> = ops(doc).iter().map(|o| ((o.method.to_string(), o.path.to_string()), o.pending())).collect();
        for ((method, path), (file, _)) in &code {
            if !documented.contains_key(&(method.clone(), path.clone())) {
                problems.push(format!("{} {path} is declared in {file} and is not in schema/api/openapi.json", method.to_uppercase()));
            }
        }
        for ((method, path), pending) in &documented {
            let in_code = code.contains_key(&(method.clone(), path.clone()));
            let may_wait = PENDING.contains(&(method.as_str(), path.as_str()));
            match (in_code, pending) {
                (false, false) => problems.push(format!("{} {path} is in schema/api/openapi.json and no file declares it", method.to_uppercase())),
                (_, true) if !may_wait => problems.push(format!("{} {path} is marked x-pending, which only {PENDING:?} may be", method.to_uppercase())),
                _ => {}
            }
        }
        problems
    }

    /// Parameters: what each route asks for against what its operation lists.
    fn param_problems(doc: &Value, driven: &BTreeMap<String, Vec<Driven>>, typed: &BTreeMap<(String, String), BTreeSet<String>>) -> Vec<String> {
        let mut problems = Vec::new();
        for op in ops(doc) {
            let Some(drives) = driven.get(&op.name()) else { continue };
            let listed = names(&params(op.op, "query"));
            let (asked, how) = match typed.get(&(op.method.to_string(), op.path.to_string())) {
                Some(keys) => (keys.clone(), "reads, through its query struct,"),
                None => (drives.iter().flat_map(|d| d.keys.iter().cloned()).collect::<BTreeSet<_>>(), "asks for"),
            };
            for key in asked.difference(&listed) {
                problems.push(format!("{} {how} the query key {key}, which the document does not list on it", op.name()));
            }
            for key in listed.difference(&asked) {
                problems.push(format!("{}: the document lists the query key {key}, which it never asks for", op.name()));
            }
            // Each `{param}` of the path is a path parameter, and each path parameter is in the path.
            let in_path: BTreeSet<String> = op.path.split('{').skip(1).filter_map(|s| s.split_once('}')).map(|(n, _)| n.to_string()).collect();
            if in_path != names(&params(op.op, "path")) {
                problems.push(format!("{}: its path names {in_path:?}, and its path parameters are {:?}", op.name(), names(&params(op.op, "path"))));
            }
        }
        problems
    }

    /// A validator of a schema written in the document, its `$ref`s resolved in the document.
    fn validator(doc: &Value, schema: &Value) -> Result<jsonschema::Validator, String> {
        let mut root = schema.clone();
        if let Some(o) = root.as_object_mut() {
            o.insert("components".into(), doc["components"].clone());
        }
        jsonschema::options().with_draft(jsonschema::Draft::Draft202012).build(&root).map_err(|e| e.to_string())
    }

    fn invalid(doc: &Value, schema: &Value, value: &Value) -> Option<String> {
        match validator(doc, schema) {
            Err(why) => Some(format!("its schema is not one: {why}")),
            Ok(v) => {
                let errors: Vec<String> = v.iter_errors(value).take(3).map(|e| format!("{} at {}", e, e.instance_path())).collect();
                (!errors.is_empty()).then(|| errors.join("; "))
            }
        }
    }

    /// Answers: each status documented, each body of the shape documented for it.
    fn answer_problems(doc: &Value, driven: &BTreeMap<String, Vec<Driven>>) -> Vec<String> {
        let mut problems = Vec::new();
        let refusal = json!({ "$ref": "#/components/schemas/Refusal" });
        for op in ops(doc) {
            let Some(drives) = driven.get(&op.name()) else { continue };
            for d in drives {
                let status = d.answer.status.as_u16();
                let said = d.answer.text.chars().take(300).collect::<String>();
                let at = format!("{} ({}: {} {})", op.name(), d.drive.what, d.drive.method, d.drive.uri.chars().take(160).collect::<String>());
                let Some(response) = op.op["responses"].get(status.to_string()).map(|r| resolved(doc, r)) else {
                    problems.push(format!("{at} answered {status}, which the document does not give it: {said}"));
                    continue;
                };
                if d.drive.what == "its example" && op.op["x-example"]["status"].as_u64() != Some(u64::from(status)) {
                    problems.push(format!("{at} answered {status}, and its x-example says {}: {said}", op.op["x-example"]["status"]));
                }
                let json_schema = &response["content"]["application/json"]["schema"];
                let body: Option<Value> = serde_json::from_str(&d.answer.text).ok();
                match (status, body, json_schema.is_null()) {
                    (400.., Some(body), _) => {
                        if let Some(why) = invalid(doc, &refusal, &body) {
                            problems.push(format!("{at}: its {status} is not the refusal envelope: {why}: {said}"));
                        }
                    }
                    (400.., None, _) => problems.push(format!("{at}: its {status} is not JSON: {said}")),
                    (_, Some(body), false) => {
                        if let Some(why) = invalid(doc, json_schema, &body) {
                            problems.push(format!("{at}: its {status} does not validate against its documented schema: {why}"));
                        }
                    }
                    _ => {}
                }
            }
        }
        problems
    }

    /// The headers an operation's response at a status documents.
    fn documented_headers<'a>(doc: &'a Value, op: &'a Op) -> BTreeMap<String, BTreeSet<String>> {
        let mut out = BTreeMap::new();
        for (status, r) in op.op["responses"].as_object().into_iter().flatten() {
            let names = resolved(doc, r)["headers"].as_object().map(|h| h.keys().cloned().collect()).unwrap_or_default();
            out.insert(status.clone(), names);
        }
        out
    }

    /// Headers and the statuses no drive may reach, both ways: what an answer carries, and what
    /// the handler's source can answer (`MARKS`), the document says; and what the document says,
    /// an answer carries or the source can answer.
    fn marked_problems(doc: &Value, driven: &BTreeMap<String, Vec<Driven>>, marks: &BTreeMap<Route, BTreeSet<&'static str>>) -> Vec<String> {
        let mut problems = Vec::new();
        for op in ops(doc) {
            let Some(marks) = marks.get(&(op.method.to_string(), op.path.to_string())) else { continue };
            let drives = driven.get(&op.name()).map(Vec::as_slice).unwrap_or_default();
            let headers = documented_headers(doc, &op);
            let answered = |status: &str| drives.iter().any(|d| d.answer.status.as_str() == status);
            let carried = |status: &str, h: &str| drives.iter().any(|d| d.answer.status.as_str() == status && d.answer.headers.contains(h));
            // What each answer carries, documented at its status.
            for d in drives {
                for h in &d.answer.headers {
                    if !headers.get(d.answer.status.as_str()).is_some_and(|hs| hs.contains(*h)) {
                        problems.push(format!("{} ({}) answered {} with the header {h}, which the document does not give it there", op.name(), d.drive.what, d.answer.status.as_u16()));
                    }
                }
            }
            // What the source can answer, documented.
            for status in ["503", "428"] {
                if marks.contains(status) && !headers.contains_key(status) {
                    problems.push(format!("{} can answer {status}, by its handler's source, and the document does not give it", op.name()));
                }
                if headers.contains_key(status) && !marks.contains(status) && !answered(status) {
                    problems.push(format!("{}: the document gives it {status}, which its handler's source never answers", op.name()));
                }
            }
            let success = |hs: &BTreeMap<String, BTreeSet<String>>| hs.iter().any(|(s, h)| s.starts_with('2') && h.contains("ETag"));
            if marks.contains("ETag") && !success(&headers) {
                problems.push(format!("{} can answer the header ETag, by its handler's source, and the document gives it on no success", op.name()));
            }
            if marks.contains("Retry-After") && !headers.get("503").is_some_and(|h| h.contains("Retry-After")) {
                problems.push(format!("{} can answer 503 with the header Retry-After, by its handler's source, and the document does not give it there", op.name()));
            }
            // What the document says, carried or answerable.
            for (status, hs) in &headers {
                for h in hs {
                    let sourced = HEADERS.iter().any(|(name, _)| name == h) && marks.contains(h.as_str());
                    if !sourced && !carried(status, h) {
                        problems.push(format!("{}: the document gives its {status} the header {h}, which no answer carries and its handler's source never sends", op.name()));
                    } else if answered(status) && !carried(status, h) && h != "Retry-After" {
                        problems.push(format!("{}: the document gives its {status} the header {h}, and its {status} answered without it", op.name()));
                    }
                }
            }
        }
        problems
    }

    /// Each query kind's fields against its binding, both ways: every property of its schema is
    /// sent by a field of its binding, and every field sends a property; and every parameter of
    /// the page the route's operation documents is sent by the binding. So a field taken out of
    /// a binding is found here, not hidden by probes that ask with what is left.
    fn binding_field_problems(doc: &Value, kind: &str, schema: &Value, binding: &crate::schema::Binding) -> Vec<String> {
        let mut problems = Vec::new();
        let properties: BTreeSet<String> = schema["properties"].as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default();
        let bound: BTreeSet<String> = binding.fields.iter().map(|f| f.from.clone()).collect();
        for p in properties.difference(&bound) {
            problems.push(format!("the query kind {kind} has the field {p}, which its x-binding never sends to {}", binding.route));
        }
        for f in bound.difference(&properties) {
            problems.push(format!("the query kind {kind}'s x-binding sends {f}, which is no field of its schema"));
        }
        let Some(op) = doc["paths"][binding.route.as_str()].get("get") else { return problems };
        let query = names(&params(op, "query"));
        let mut sent: BTreeSet<String> = binding.page.iter().cloned().collect();
        sent.extend(binding.v.iter().cloned());
        if binding.step != crate::schema::StepMode::None {
            sent.insert("step_s".into());
        }
        let not_sent = |key: &str| PAGE_NOT_SENT.iter().any(|(k, p, _)| *k == kind && *p == key);
        for key in PAGE_KEYS.iter().filter(|k| query.contains(**k) && !sent.contains(**k) && !not_sent(k)) {
            problems.push(format!("GET {} takes the page's {key}, and the query kind {kind}'s x-binding never sends it", binding.route));
        }
        problems
    }

    /// What the page gives every question it asks, by name, where a route takes it.
    const PAGE_KEYS: [&str; 6] = ["from", "to", "k", "project", "project_version", "step_s"];

    /// A page's parameter a route takes and a query kind does not send, with why.
    const PAGE_NOT_SENT: &[(&str, &str, &str)] = &[
        ("host-metrics", "project", "host panels request their explicit producer ID without page scope; the route also accepts project scope"),
        ("host-metrics", "project_version", "host panels request their explicit producer ID without page scope; the route also accepts project scope"),
        ("trace", "from", "one trace is asked by its ID, in whatever window it was"),
        ("trace", "to", "one trace is asked by its ID, in whatever window it was"),
    ];

    /// Each query kind's binding against the routes and parameters the document gives.
    fn binding_problems(doc: &Value) -> Vec<String> {
        let schemas = crate::schema::Schemas::embedded();
        let mut problems = Vec::new();
        let mut kinds = BTreeSet::new();
        let page = crate::schema::Page { from: FROM, to: TO, v: TO - 60 * S, k: 72_834, step_s: Some(60.0), over_time: true, project: Some("orchard".into()), project_version: Some(1) };
        for version in schemas.versions().into_iter().filter(|v| v.starts_with("infrensic.dashboard/")) {
            let queries = schemas.queries(Some(&version)).expect("each version's query kinds");
            for (kind, schema) in queries {
                kinds.insert(kind.clone());
                let binding = schemas.binding(&version, kind).expect("each kind has its binding");
                problems.extend(binding_field_problems(doc, kind, schema, binding));
                let route = &binding.route;
                let Some(op) = doc["paths"][route.as_str()].get("get") else {
                    problems.push(format!("the query kind {kind} ({version}) is asked of GET {route}, which the document does not have"));
                    continue;
                };
                let (query, path) = (names(&params(op, "query")), names(&params(op, "path")));
                let says = op["x-query-kind"].as_str().unwrap_or_default();
                if says != kind {
                    problems.push(format!("GET {route} is the route of the query kind {kind}, and its x-query-kind says {says:?}"));
                }
                let mut needed: Vec<(String, &str)> = Vec::new();
                for f in &binding.fields {
                    match f.how {
                        crate::schema::How::Path => needed.push((f.to.clone(), "path")),
                        crate::schema::How::WorkloadSplit => needed.extend(["authority", "kind", "namespace", "name"].map(|k| (k.to_string(), "query"))),
                        _ => needed.push((f.to.clone(), "query")),
                    }
                }
                needed.extend(binding.page.iter().map(|p| (p.clone(), "query")));
                if binding.step != crate::schema::StepMode::None {
                    needed.push(("step_s".into(), "query"));
                }
                needed.extend(binding.v.iter().map(|v| (v.clone(), "query")));
                for (name, place) in needed {
                    let have = if place == "path" { &path } else { &query };
                    if !have.contains(&name) {
                        problems.push(format!("the query kind {kind}'s binding sends {name} to GET {route}, whose {place} parameters in the document lack it"));
                    }
                }
                // Each example of the kind, asked as the page asks it: every key it sends is documented.
                for example in schema["examples"].as_array().into_iter().flatten() {
                    let Ok(request) = crate::schema::request_of(binding, example, &page) else { continue };
                    let query_part = request.split_once('?').map_or("", |(_, q)| q);
                    for (key, _) in form_urlencoded::parse(query_part.as_bytes()) {
                        if !query.contains(key.as_ref()) {
                            problems.push(format!("the query kind {kind}'s example is asked as {request}, and GET {route} in the document lacks {key}"));
                        }
                    }
                }
            }
        }
        for op in ops(doc) {
            if let Some(kind) = op.op["x-query-kind"].as_str()
                && !kinds.contains(kind)
            {
                problems.push(format!("{} names the query kind {kind}, which the schemas do not have", op.name()));
            }
        }
        problems
    }

    /// What every operation says to a reader who will act on it.
    fn writing_problems(doc: &Value) -> Vec<String> {
        let mut problems = Vec::new();
        if doc["openapi"].as_str().is_none_or(|v| !v.starts_with("3.1.")) {
            problems.push(format!("the document is OpenAPI {}, not 3.1", doc["openapi"]));
        }
        let mut ids = BTreeSet::new();
        for op in ops(doc) {
            let name = op.name();
            for key in ["operationId", "summary", "description", "x-moment", "x-scope"] {
                if op.op[key].as_str().is_none_or(str::is_empty) {
                    problems.push(format!("{name} says no {key}"));
                }
            }
            if let Some(id) = op.op["operationId"].as_str()
                && !ids.insert(id.to_string())
            {
                problems.push(format!("{name}: the operationId {id} is given twice"));
            }
            for p in op.op["parameters"].as_array().into_iter().flatten() {
                let pname = p["name"].as_str().unwrap_or("?");
                if p.get("$ref").is_some() {
                    problems.push(format!("{name}: a parameter is a $ref: write each in its operation, so a reader of one path sees them all"));
                }
                for key in ["description", "schema", "example"] {
                    if p.get(key).is_none() {
                        problems.push(format!("{name}: the parameter {pname} has no {key}"));
                    }
                }
            }
            let responses = op.op["responses"].as_object().cloned().unwrap_or_default();
            let example = &op.op["x-example"];
            match example["status"].as_u64().map(|s| s.to_string()) {
                None => problems.push(format!("{name} has no x-example with its request and status")),
                Some(status) => match responses.get(&status).map(|r| resolved(doc, r)) {
                    None => problems.push(format!("{name}: its x-example answers {status}, which it does not document")),
                    Some(r) if r["content"].as_object().is_none_or(|c| c.values().all(|m| m.get("example").is_none())) => problems.push(format!("{name}: its {status}, the example's, shows no example answer")),
                    _ => {}
                },
            }
            if example["request"].as_str().is_none_or(|r| !r.starts_with(&format!("{} /", op.method.to_uppercase()))) {
                problems.push(format!("{name}: its x-example's request is not a {} line", op.method.to_uppercase()));
            }
            // The scope a named token needs, as the guard decides it, and its 403 when that is more than read.
            if !op.open() {
                let needs = crate::api_tokens::needs(&op.method.to_uppercase().parse().unwrap(), &filled_path(&op)).name();
                if op.op["x-token-scope"].as_str() != Some(needs) {
                    problems.push(format!("{name}: a named token needs the scope {needs} here, and its x-token-scope says {}", op.op["x-token-scope"]));
                }
                if (needs != "read") != responses.contains_key("403") {
                    problems.push(format!("{name}: it needs the scope {needs}, and {} its 403", if needs == "read" { "it documents" } else { "it does not document" }));
                }
            }
            if !op.open() && !responses.contains_key("401") {
                problems.push(format!("{name} does not say its 401, the answer without the token"));
            }
            for (status, r) in &responses {
                let r = resolved(doc, r);
                if r["description"].as_str().is_none_or(str::is_empty) {
                    problems.push(format!("{name}: its {status} says nothing"));
                }
                if status.as_str() >= "400" && r["content"]["application/json"]["schema"]["$ref"] != "#/components/schemas/Refusal" {
                    problems.push(format!("{name}: its {status} is not given the refusal envelope's schema"));
                }
            }
        }
        problems
    }

    /// Each example answer in the document against the schema beside it.
    fn example_problems(doc: &Value) -> Vec<String> {
        let mut problems = Vec::new();
        for op in ops(doc) {
            for (status, r) in op.op["responses"].as_object().into_iter().flatten() {
                let media = &resolved(doc, r)["content"]["application/json"];
                if let (Some(example), false) = (media.get("example"), media["schema"].is_null())
                    && let Some(why) = invalid(doc, &media["schema"], example)
                {
                    problems.push(format!("{}: its {status}'s example does not validate against its schema: {why}", op.name()));
                }
            }
            let body = &op.op["requestBody"]["content"]["application/json"];
            if let (Some(example), false) = (body.get("example"), body["schema"].is_null())
                && let Some(why) = invalid(doc, &body["schema"], example)
            {
                problems.push(format!("{}: its request body's example does not validate against its schema: {why}", op.name()));
            }
        }
        problems
    }

    fn none_of(problems: Vec<String>) {
        assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    }

    // ---- The tests. ----

    #[tokio::test]
    async fn the_document_is_served_with_no_token_byte_for_byte() {
        let app = served().await;
        let open = ask(&app, "GET", "/v1/openapi.json", &[], "").await;
        assert_eq!(open.status, StatusCode::OK);
        assert_eq!(open.text, super::DOCUMENT, "the document is the repository's file, byte for byte");
        let file = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/api/openapi.json")).unwrap();
        assert_eq!(super::DOCUMENT, file);
        // Nothing of the server's state: the same bytes from a server holding nothing.
        let empty = super::with_doc(crate::api::router(Arc::new(MemoryStore::default()), "t".into(), TOKEN.into()));
        assert_eq!(ask(&empty, "GET", "/v1/openapi.json", &[], "").await.text, open.text);
        assert!(!open.text.contains(TOKEN));
        // Beside it, the API still asks for its token.
        assert_eq!(ask(&app, "GET", "/v1/projects", &[], "").await.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn every_route_the_code_declares_is_documented_and_no_other() {
        none_of(route_problems(&document()));
    }

    #[tokio::test]
    async fn the_live_router_has_each_documented_method_and_no_other() {
        let doc = document();
        let app = served().await;
        let live = live_routes();
        let mut problems = Vec::new();
        let all = ops(&doc);
        let mut by_path: BTreeMap<&str, Vec<&Op>> = BTreeMap::new();
        for o in &all {
            by_path.entry(o.path).or_default().push(o);
        }
        for op in &all {
            let uri = filled_path(op);
            let without = ask(&app, &op.method.to_uppercase(), &uri, &[], "").await.status;
            let declared = live.contains(&(op.method.to_string(), op.path.to_string()));
            let want = match (declared, op.open()) {
                (false, _) => vec![StatusCode::METHOD_NOT_ALLOWED, StatusCode::NOT_FOUND],
                (true, true) => vec![StatusCode::OK],
                (true, false) => vec![StatusCode::UNAUTHORIZED],
            };
            if !want.contains(&without) {
                problems.push(format!("{} {uri} without a token answered {without}, not {want:?}", op.method.to_uppercase()));
            }
        }
        for (path, documented) in by_path {
            let op = documented[0];
            let uri = filled_path(op);
            for m in METHODS.iter().filter(|m| !documented.iter().any(|o| o.method == **m)) {
                let got = ask(&app, &m.to_uppercase(), &uri, &owner(), "").await.status;
                if got != StatusCode::METHOD_NOT_ALLOWED && got != StatusCode::NOT_FOUND {
                    problems.push(format!("{} {path} answered {got}: the router has it, and the document does not", m.to_uppercase()));
                }
            }
        }
        none_of(problems);
    }

    #[tokio::test]
    async fn each_route_asks_for_the_query_keys_it_documents_and_no_other() {
        let doc = document();
        let (typed, mut problems) = typed_routes();
        let driven = driven(&doc, &live_routes()).await;
        problems.extend(param_problems(&doc, &driven, &typed));
        none_of(problems);
    }

    #[tokio::test]
    async fn every_answer_has_a_documented_status_and_shape() {
        let doc = document();
        let driven = driven(&doc, &live_routes()).await;
        let mut problems = answer_problems(&doc, &driven);
        problems.extend(marked_problems(&doc, &driven, &marks_of_routes()));
        none_of(problems);
    }

    #[tokio::test]
    async fn a_removed_header_or_status_is_named_in_the_failure_and_one_the_code_lacks_too() {
        let doc = document();
        let marks = marks_of_routes();
        // The source reads as the routes answer: a document route's ETag, a write's 428 and
        // Retry-After, the store's 503; and none of them where the handler cannot.
        let at = |m: &str, p: &str| marks[&(m.to_string(), p.to_string())].clone();
        assert_eq!(at("put", "/v1/projects/{name}/dashboards/{slug}"), BTreeSet::from(["503", "428", "ETag", "Retry-After"]));
        assert_eq!(at("post", "/v1/projects/{name}/dashboards/{slug}/versions/{n}/restore"), BTreeSet::from(["503", "428", "ETag", "Retry-After"]));
        assert_eq!(at("get", "/v1/projects/{name}/dashboards/{slug}"), BTreeSet::from(["503", "ETag"]));
        assert_eq!(at("get", "/v1/schema/versions"), BTreeSet::new());
        let live: BTreeSet<(String, String)> = [("get", "/v1/projects/{name}/dashboards/{slug}"), ("post", "/v1/projects/{name}/dashboards/{slug}/versions/{n}/restore"), ("get", "/v1/projects"), ("get", "/v1/now")].iter().map(|(m, p)| (m.to_string(), p.to_string())).collect();
        // Driven once: the copies change only what the document says of answers.
        let answers = driven(&doc, &live).await;
        let found = |copy: &Value| {
            let said = marked_problems(copy, &answers, &marks);
            async move { said }
        };
        none_of(found(&doc).await);
        let restore = "/v1/projects/{name}/dashboards/{slug}/versions/{n}/restore";
        // The document side: an ETag, a 428, a 503 and a Retry-After taken out.
        let mut copy = doc.clone();
        copy["paths"]["/v1/projects/{name}/dashboards/{slug}"]["get"]["responses"]["200"]["headers"].as_object_mut().unwrap().remove("ETag");
        let said = found(&copy).await;
        assert!(said.iter().any(|p| p.contains("GET /v1/projects/{name}/dashboards/{slug}") && p.contains("header ETag")), "{said:?}");
        let mut copy = doc.clone();
        copy["paths"][restore]["post"]["responses"].as_object_mut().unwrap().remove("428");
        let said = found(&copy).await;
        assert!(said.iter().any(|p| p.contains(&format!("POST {restore} can answer 428"))), "{said:?}");
        let mut copy = doc.clone();
        copy["paths"][restore]["post"]["responses"]["503"] = json!({ "$ref": "#/components/responses/NotNow" });
        let said = found(&copy).await;
        assert!(said.iter().any(|p| p.contains(&format!("POST {restore} can answer 503 with the header Retry-After"))), "{said:?}");
        let mut copy = doc.clone();
        copy["paths"][restore]["post"]["responses"].as_object_mut().unwrap().remove("503");
        let said = found(&copy).await;
        assert!(said.iter().any(|p| p.contains(&format!("POST {restore} can answer 503"))), "{said:?}");
        // The code's side: a 428 and an ETag no handler answers, written in.
        let mut copy = doc.clone();
        copy["paths"]["/v1/now"]["get"]["responses"]["428"] = copy["paths"][restore]["post"]["responses"]["428"].clone();
        copy["paths"]["/v1/projects"]["get"]["responses"]["200"]["headers"] = json!({ "ETag": { "description": "no such thing", "schema": { "type": "string" } } });
        let said = found(&copy).await;
        assert!(said.iter().any(|p| p.contains("GET /v1/now: the document gives it 428, which its handler's source never answers")), "{said:?}");
        assert!(said.iter().any(|p| p.contains("GET /v1/projects: the document gives its 200 the header ETag")), "{said:?}");
    }

    #[test]
    fn a_field_taken_out_of_a_binding_or_its_schema_is_named_in_the_failure() {
        let doc = document();
        let schemas = crate::schema::Schemas::embedded();
        let version = "infrensic.dashboard/1";
        let queries = schemas.queries(Some(version)).unwrap();
        let schema = queries.iter().find(|(k, _)| k.as_str() == "app-series").map(|(_, s)| s.clone()).unwrap();
        let binding = schemas.binding(version, "app-series").unwrap();
        none_of(binding_field_problems(&doc, "app-series", &schema, binding));
        // An optional field, topk, taken out of the binding: the probes, asked by what is left,
        // would never send it.
        let mut shorter = binding.clone();
        shorter.fields.retain(|f| f.from != "topk");
        let said = binding_field_problems(&doc, "app-series", &schema, &shorter);
        assert_eq!(said, ["the query kind app-series has the field topk, which its x-binding never sends to /v1/app/series"]);
        // A page's parameter taken out of it.
        let mut shorter = binding.clone();
        shorter.page.retain(|p| p != "project_version");
        let said = binding_field_problems(&doc, "app-series", &schema, &shorter);
        assert_eq!(said, ["GET /v1/app/series takes the page's project_version, and the query kind app-series's x-binding never sends it"]);
        // The other side: the field taken out of the schema, and still sent.
        let mut narrower = schema.clone();
        narrower["properties"].as_object_mut().unwrap().remove("topk");
        let said = binding_field_problems(&doc, "app-series", &narrower, binding);
        assert_eq!(said, ["the query kind app-series's x-binding sends topk, which is no field of its schema"]);
    }

    #[tokio::test]
    async fn a_named_token_is_refused_where_its_scope_does_not_reach_as_documented() {
        let doc = document();
        let data = tempfile::tempdir().unwrap();
        let mut secrets = BTreeMap::new();
        for (name, scope) in [("door-read", crate::api_tokens::Scope::Read), ("door-dashboards", crate::api_tokens::Scope::Dashboards)] {
            let to = data.path().join(format!("{name}.token"));
            crate::api_tokens::make(data.path(), name, scope, &to).unwrap();
            secrets.insert(scope.name(), std::fs::read_to_string(&to).unwrap());
        }
        let app = served_with(crate::api_tokens::Tokens::load(data.path()).unwrap().with_owner(TOKEN).unwrap()).await;
        let live = live_routes();
        let order = ["read", "dashboards", "admin"];
        let mut problems = Vec::new();
        for op in ops(&doc).iter().filter(|o| !o.open() && live.contains(&(o.method.to_string(), o.path.to_string()))) {
            let needs = op.op["x-token-scope"].as_str().unwrap_or("admin");
            for (scope, secret) in &secrets {
                let headers = vec![("authorization".to_string(), format!("Bearer {secret}"))];
                let a = ask(&app, &op.method.to_uppercase(), &filled_path(op), &headers, "").await;
                let reaches = order.iter().position(|s| s == scope) >= order.iter().position(|s| *s == needs);
                let body: Value = serde_json::from_str(&a.text).unwrap_or(Value::Null);
                match (reaches, a.status) {
                    (true, StatusCode::FORBIDDEN) => problems.push(format!("{}: a {scope} token is refused, and the document says {needs} reaches it: {}", op.name(), a.text)),
                    (false, StatusCode::FORBIDDEN) if body["needs"] == needs && body["scope"] == *scope => {}
                    (false, got) => problems.push(format!("{}: a {scope} token answered {got}, not the 403 of a route that needs {needs}: {}", op.name(), a.text)),
                    _ => {}
                }
            }
        }
        none_of(problems);
    }

    #[test]
    fn each_query_kinds_binding_names_routes_and_parameters_the_document_has() {
        none_of(binding_problems(&document()));
    }

    #[test]
    fn every_operation_says_its_moment_scope_refusals_and_example() {
        let doc = document();
        let mut problems = writing_problems(&doc);
        problems.extend(example_problems(&doc));
        none_of(problems);
    }

    #[test]
    fn a_struct_route_reads_only_its_structs_fields_and_each_field_is_read() {
        let (typed, problems) = typed_routes();
        none_of(problems);
        let structs = typed_queries();
        assert!(structs["Question"].contains("lookback_s") && structs["RecordsQuestion"].contains("producer"), "{structs:?}");
        let read: BTreeSet<String> = typed.values().flatten().cloned().collect();
        let unread: Vec<&String> = structs.values().flatten().filter(|f| !read.contains(*f)).collect();
        assert!(unread.is_empty(), "fields no route reads, so a key the API takes and ignores: {unread:?}");
        // The map's routes read Question through read_question, and the record route its own two
        // keys, and a scope's four, which it refuses.
        assert_eq!(typed[&("get".to_string(), "/v1/records".to_string())], ["k", "producer", "project", "project_version", "part", "unclaimed"].map(String::from).into());
        assert!(typed[&("get".to_string(), "/v1/producers".to_string())].contains("project"));
    }

    #[tokio::test]
    async fn the_recorder_keeps_only_the_keys_asked_of_the_request_sent() {
        crate::questions::record_asked("name=a&by=b");
        let asked = crate::questions::Asked::of(Some("name=a&by=b"));
        let _ = (asked.one("name"), asked.all("by"), asked.one("fn"));
        // Another question asked inside, of pairs of its own, is not the request's.
        let _ = crate::questions::Asked::of(Some("project=orchard")).one("project");
        let _ = crate::api::one(&crate::api::pairs(&Some("name=a&by=b".into())), "cluster");
        assert_eq!(crate::questions::recorded(), BTreeSet::from(["by", "cluster", "fn", "name"].map(String::from)));
        // And nothing once it has stopped.
        let _ = asked.one("name");
        assert!(crate::questions::recorded().is_empty());
    }

    #[tokio::test]
    async fn a_removed_path_parameter_or_binding_field_is_named_in_the_failure() {
        let doc = document();
        // A path.
        let mut copy = doc.clone();
        copy["paths"].as_object_mut().unwrap().remove("/v1/projects/{name}/state");
        assert!(route_problems(&copy).iter().any(|p| p.contains("GET /v1/projects/{name}/state") && p.contains("api_projects.rs")), "{:?}", route_problems(&copy));
        // A parameter: by, of the app-series route.
        let mut copy = doc.clone();
        copy["paths"]["/v1/app/series"]["get"]["parameters"].as_array_mut().unwrap().retain(|p| p["name"] != "by");
        let (typed, _) = typed_routes();
        let live = BTreeSet::from([("get".to_string(), "/v1/app/series".to_string())]);
        let found = param_problems(&copy, &driven(&copy, &live).await, &typed);
        assert!(found.iter().any(|p| p.contains("/v1/app/series") && p.contains("query key by,")), "{found:?}");
        // A binding's field: lookback_s, which the map's binding sends to /v1/graph.
        let mut copy = doc.clone();
        copy["paths"]["/v1/graph"]["get"]["parameters"].as_array_mut().unwrap().retain(|p| p["name"] != "lookback_s");
        let found = binding_problems(&copy);
        assert!(found.iter().any(|p| p.contains("map") && p.contains("lookback_s") && p.contains("/v1/graph")), "{found:?}");
        // A parameter documented that no route reads.
        let mut copy = doc.clone();
        copy["paths"]["/v1/app/series"]["get"]["parameters"].as_array_mut().unwrap().push(json!({ "name": "colour", "in": "query", "description": "no such thing", "schema": { "type": "string" }, "example": "teal" }));
        let found = param_problems(&copy, &driven(&copy, &live).await, &typed);
        assert!(found.iter().any(|p| p.contains("/v1/app/series") && p.contains("colour") && p.contains("never asks")), "{found:?}");
        // A route in the code the document lacks, and x-pending on a route it may not be.
        let mut copy = doc.clone();
        copy["paths"]["/v1/now"]["get"]["x-pending"] = json!(true);
        assert!(route_problems(&copy).iter().any(|p| p.contains("GET /v1/now") && p.contains("x-pending")), "{:?}", route_problems(&copy));
    }

    #[test]
    fn the_apis_files_are_its_roots_and_what_they_merge() {
        let files = api_files();
        for f in ["api.rs", "api_doc.rs", "api_projects.rs", "api_generate.rs"] {
            assert!(files.contains(f), "{f} is not found among the API's files: {files:?}");
        }
        for f in ["page.rs", "gateway.rs", "enrol.rs", "otlp_http.rs", "capture.rs"] {
            assert!(!files.contains(f), "{f} is not the API's: {files:?}");
        }
    }

    #[test]
    fn the_route_reader_reads_paths_methods_and_handlers() {
        let src = r#"
            // .route("/not/this", get(nothing))
            Router::new().route("/v1/a/{x}", get(one::<S>).put(two::<S>))
                .route( "/v1/b", axum::routing::post(three) ) .merge(other());
            let s = ".route(\"/v1/in/a/string\", get(x))";
            page.route("/frame/html", shell).fallback_service(files);
        "#;
        let found = declared("x.rs", &tokens(src));
        type Said = (String, Option<String>, Vec<(String, Option<String>)>);
        let said: Vec<Said> = found.into_iter().map(|d| (d.call, d.path, d.methods)).collect();
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            said,
            vec![
                ("route".into(), some("/v1/a/{x}"), vec![("get".into(), some("one")), ("put".into(), some("two"))]),
                ("route".into(), some("/v1/b"), vec![("post".into(), some("three"))]),
                ("route".into(), some("/frame/html"), vec![]),
                ("fallback_service".into(), None, vec![]),
            ]
        );
    }
}
