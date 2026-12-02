//! Senders and their ingest tokens: one live token to a name, each step bound to its sender and
//! done in one transaction with outcomes of its own, an upgrade that a duplicate name stops and a
//! repair can finish, a project made ready by a live token, and a scope-less sender tied to no
//! workload before any map is read.

mod common;
mod pair;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ask};
use infr_model::v2::Id128;
use infr_server::api::{Setup, router_with};
use infr_server::store::{Made, Registry, Revoke, Rotate, Scope, Sender, Store};
use infr_server::store_memory::{Fault, MemoryStore};
use infr_server::store_sql::{Pause, SqlStore};
use serde_json::{Value, json};

fn example(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    router_with(Arc::clone(store), tenant.into(), "t".into(), Setup::default())
}

/// Makes the stand-in's project, or another of its shape under `name`.
async fn make_project(app: &Router, name: &str) {
    let mut doc: Value = serde_json::from_str(&example("standin.project.json")).unwrap();
    doc["name"] = json!(name);
    let made = ask(app, "PUT", &format!("/v1/projects/{name}"), &[BEARER, ("if-none-match", "*")], doc.to_string()).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
}

/// A token made through the API: its text and its sender.
async fn token(app: &Router, project: &str, body: Value) -> (String, String) {
    let made = ask(app, "POST", &format!("/v1/projects/{project}/tokens"), &[BEARER], body.to_string()).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
    let made = made.json();
    (made["token"].as_str().unwrap().to_string(), made["sender"].as_str().unwrap().to_string())
}

/// What an OTLP logs request sent with a token is answered.
async fn sends<S: Store + Registry>(store: &Arc<S>, token: &str) -> StatusCode {
    let request = axum::http::Request::post("/v1/logs").header("authorization", format!("Bearer {token}")).header("content-type", "application/x-protobuf").body(axum::body::Body::from(common::log_request("web", 2))).unwrap();
    tower::ServiceExt::oneshot(infr_server::otlp_http::router(Arc::clone(store)), request).await.unwrap().status()
}

fn sender(tenant: &str, name: &str, id: u128, project: Option<&str>) -> Sender {
    Sender { tenant: tenant.into(), name: name.into(), id: Id128(id), scope: if project.is_some() { String::new() } else { "cluster:lab".into() }, project: project.map(str::to_string) }
}

// ---- The upgrade, the repair and the races, in SQL. ----

/// A PostgreSQL schema of its own, with the ingest token table as it was before projects, and
/// the address that connects into it.
async fn old_schema(env: &common::SqlEnv, rows: &[(&str, &str, &str, u128, bool)]) -> (pair::TestDatabase, tokio_postgres::Client, String, String) {
    let db = pair::TestDatabase::new(env).await;
    let (pg, connection) = tokio_postgres::connect(db.url.as_str(), tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    let schema = format!("t_tokens_{}", &infr_server::store::query_id()["infr-insert-".len()..]);
    pg.batch_execute(&format!("CREATE SCHEMA {schema}; SET search_path TO {schema}")).await.unwrap();
    pg.batch_execute(include_str!("fixtures/original-journal.sql")).await.unwrap();
    // The complete journal before token projects (22e3f23^), including its positions and documents.
    pg.batch_execute("ALTER TABLE ingest_token DROP COLUMN project;
        DROP INDEX ingest_token_live_name, ingest_token_sender, insert_journal_tenant_first_k;
        DROP TABLE enrich_count, enrich_pending").await.unwrap();
    for (hash, tenant, name, id, revoked) in rows {
        pg.execute(&format!("INSERT INTO {schema}.ingest_token (hash, tenant, name, sender, scope, revoked) VALUES ($1, $2, $3, $4, 'cluster:lab', $5)"), &[hash, tenant, name, &Id128(*id).to_string(), revoked]).await.unwrap();
    }
    let mut url = db.url.clone();
    url.query_pairs_mut().append_pair("options", &format!("-csearch_path={schema}"));
    (db, pg, schema, url.to_string())
}

#[tokio::test]
async fn sql_tokens_are_upgraded_in_place() {
    let Some(env) = common::sql_env() else { return };
    let (db, pg, schema, url) = old_schema(&env, &[("h-live", "t", "live", 1, false), ("h-gone", "t", "gone", 2, true), ("kept:t:3", "t", "capture", 3, true)]).await;
    let store = SqlStore::open(&env.clickhouse, &env.password, &url, true).await.unwrap_or_else(|e| panic!("the upgrade runs: {e:?}"));
    let mut rows = store.ingest_senders("t").await.unwrap();
    rows.sort_by_key(|r| r.sender.id);
    let seen: Vec<(&str, Option<&str>, bool, bool)> = rows.iter().map(|r| (r.sender.name.as_str(), r.sender.project.as_deref(), r.revoked, r.capture_only)).collect();
    assert_eq!(seen, [("live", None, false, false), ("gone", None, true, false), ("capture", None, true, true)]);
    let projects: Vec<String> = pg.query(&format!("SELECT project FROM {schema}.ingest_token ORDER BY hash"), &[]).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(projects, ["", "", ""], "every row kept, with project \"\"");
    let index: Vec<String> = pg.query("SELECT indexdef FROM pg_indexes WHERE schemaname = $1 AND tablename = 'ingest_token'", &[&schema]).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert!(index.iter().any(|d| d.contains("UNIQUE") && d.contains("(tenant, name)") && d.contains("NOT revoked")), "{index:?}");
    // And again: the upgrade has nothing more to do.
    drop(store);
    SqlStore::open(&env.clickhouse, &env.password, &url, true).await.unwrap_or_else(|e| panic!("the second start: {e:?}"));
    db.remove().await;
}

#[tokio::test]
async fn sql_registry_looks_up_a_sender_and_a_tenants_open_inserts_by_index() {
    let Some(env) = common::sql_env() else { return };
    let (db, pg, schema, url) = old_schema(&env, &[("live", "t", "collector", 42, false), ("old", "t", "former", 42, true), ("other", "u", "other", 42, false)]).await;
    pg.batch_execute(&format!("SET search_path TO {schema};
        INSERT INTO ingest_token (hash, tenant, name, sender, scope)
        SELECT i::text, 't', i::text, lpad(to_hex(i + 100), 32, '0'), '' FROM generate_series(1, 10000) i")).await.unwrap();
    let store = SqlStore::open(&env.clickhouse, &env.password, &url, true).await.unwrap();
    pg.batch_execute("UPDATE ingest_token SET project = name;
        INSERT INTO insert_journal (tenant, query_id, stream, producer, epoch, first_seq, last_seq, first_k, last_k)
        SELECT CASE WHEN i <= 2 THEN 'few' ELSE 'busy' END, i::text, 'records', '1', '1', i, i, i, i FROM generate_series(1, 10000) i;
        ANALYZE ingest_token; ANALYZE insert_journal").await.unwrap();

    let explain = async |sql: &str| {
        pg.query(&format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {sql}"), &[]).await.unwrap().iter().map(|r| r.get::<_, String>(0)).collect::<Vec<_>>().join("\n")
    };
    let sender = explain(&format!("SELECT sender, (array_agg(name ORDER BY revoked, hash))[1] FROM ingest_token WHERE tenant = 't' AND sender = ANY(ARRAY['{}']) GROUP BY tenant, sender ORDER BY sender", Id128(42))).await;
    let journal = explain("SELECT query_id, stream, producer, epoch, first_k, last_k FROM insert_journal WHERE tenant = 'few' ORDER BY first_k").await;
    let oldest = explain("SELECT min(first_k) FROM insert_journal WHERE tenant = 'busy'").await;
    let by_id = explain("SELECT first_seq, expected_rows FROM insert_journal WHERE query_id = '42'").await;
    let found = store.ingest_senders_by_id("t", &[Id128(42)]).await.unwrap();
    db.remove().await;
    assert!(sender.lines().any(|l| l.contains("Index Cond") && l.contains("tenant =") && l.contains("sender =")), "{sender}");
    for plan in [journal, oldest] {
        assert!(plan.contains("insert_journal_tenant_first_k") && !plan.contains("Seq Scan"), "{plan}");
    }
    assert!(by_id.contains("insert_journal_pkey"), "{by_id}");
    assert_eq!(found.iter().map(|r| (r.sender.name.as_str(), r.revoked)).collect::<Vec<_>>(), [("collector", false)]);
}

#[tokio::test]
async fn sql_a_duplicate_name_stops_the_upgrade_and_the_repair_fixes_it() {
    let Some(env) = common::sql_env() else { return };
    let (db, _pg, _schema, url) = old_schema(&env, &[("h-a", "t-dup", "dup", 0xa, false), ("h-b", "t-dup", "dup", 0xb, false), ("h-c", "t-dup", "other", 0xc, false)]).await;
    let (a, b) = (Id128(0xa).to_string(), Id128(0xb).to_string());
    let Err(infr_server::store::StoreError::Unavailable(why)) = SqlStore::open(&env.clickhouse, &env.password, &url, true).await else { panic!("two live tokens named dup stop the start") };
    for words in ["t-dup", "dup", a.as_str(), b.as_str(), "infr-server ingest-token-repair --revoke-sender ID --tenant t-dup"] {
        assert!(why.contains(words), "{words:?} is not in: {why}");
    }
    let repair = SqlStore::repair_connect(&url).await.unwrap();
    let mut live: Vec<(String, String, String)> = repair.live_tokens().await.unwrap().into_iter().map(|t| (t.tenant, t.name, t.sender.to_string())).collect();
    live.sort();
    assert_eq!(live, [("t-dup".into(), "dup".into(), a.clone()), ("t-dup".into(), "dup".into(), b.clone()), ("t-dup".into(), "other".into(), Id128(0xc).to_string())]);
    assert_eq!(repair.revoke_sender("t-dup", Id128(0xa)).await.unwrap(), 1);
    let store = SqlStore::open(&env.clickhouse, &env.password, &url, true).await.unwrap_or_else(|e| panic!("the repaired start: {e:?}"));
    let live: Vec<u128> = store.ingest_senders("t-dup").await.unwrap().into_iter().filter(|r| !r.revoked).map(|r| r.sender.id.0).collect();
    assert_eq!(live, [0xb, 0xc]);
    db.remove().await;
}

#[tokio::test]
async fn sql_the_last_two_tokens_cannot_both_be_revoked() {
    let (Some(a), Some(b)) = (common::sql_store().await, common::sql_store().await) else { return };
    let (a, b) = (Arc::new(a), Arc::new(b));
    let t = tenant("t-last");
    assert_eq!(a.ingest_token_make(&sender(&t, "w1", 1, Some("p")), &format!("h1-{t}")).await.unwrap(), Made::Made);
    assert_eq!(a.ingest_token_make(&sender(&t, "w2", 2, Some("p")), &format!("h2-{t}")).await.unwrap(), Made::Made);
    let pause = Pause::new();
    a.pause_writes(Some(pause.clone()));
    let first = {
        let (a, t) = (Arc::clone(&a), t.clone());
        tokio::spawn(async move { a.ingest_token_revoke(&t, Some("p"), "w1", Id128(1), false).await.unwrap() })
    };
    pause.reached().await;
    let second = {
        let (b, t) = (Arc::clone(&b), t.clone());
        tokio::spawn(async move { b.ingest_token_revoke(&t, Some("p"), "w2", Id128(2), false).await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished(), "the second waits for the project's live tokens");
    pause.go();
    assert_eq!((first.await.unwrap(), second.await.unwrap()), (Revoke::Revoked, Revoke::LastLive));
    a.pause_writes(None);
    let live: Vec<String> = b.ingest_senders(&t).await.unwrap().into_iter().filter(|r| !r.revoked).map(|r| r.sender.name).collect();
    assert_eq!(live, ["w2"]);
}

#[tokio::test]
async fn sql_a_revocation_waiting_on_a_rotation_counts_its_new_token() {
    let (Some(a), Some(b)) = (common::sql_store().await, common::sql_store().await) else { return };
    let (a, b) = (Arc::new(a), Arc::new(b));
    // With w1 and w2 live, w1 is rotated while a revocation of w1, then of w2, waits for it: each
    // finds both names live once the rotation is done.
    for (name, id) in [("w1", 1), ("w2", 2)] {
        let t = tenant("t-rotating");
        assert_eq!(a.ingest_token_make(&sender(&t, "w1", 1, Some("p")), &format!("h1-{t}")).await.unwrap(), Made::Made);
        assert_eq!(a.ingest_token_make(&sender(&t, "w2", 2, Some("p")), &format!("h2-{t}")).await.unwrap(), Made::Made);
        let pause = Pause::new();
        a.pause_writes(Some(pause.clone()));
        let rotation = {
            let (a, t) = (Arc::clone(&a), t.clone());
            tokio::spawn(async move { a.ingest_token_rotate(&t, Some("p"), "w1", Id128(1), &format!("h1-again-{t}")).await.unwrap() })
        };
        pause.reached().await;
        let revocation = {
            let (b, t) = (Arc::clone(&b), t.clone());
            tokio::spawn(async move { b.ingest_token_revoke(&t, Some("p"), name, Id128(id), false).await.unwrap() })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!revocation.is_finished(), "the revocation of {name} waits for the rotation");
        pause.go();
        assert_eq!(rotation.await.unwrap(), Rotate::Rotated);
        assert_eq!(revocation.await.unwrap(), Revoke::Revoked, "revoking {name} after w1 was rotated");
        a.pause_writes(None);
        let live: Vec<String> = b.ingest_senders(&t).await.unwrap().into_iter().filter(|r| !r.revoked).map(|r| r.sender.name).collect();
        assert_eq!(live, [if name == "w1" { "w2" } else { "w1" }], "the other name is still live");
    }
}

#[tokio::test]
async fn sql_a_late_rotation_does_not_touch_a_new_sender() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let t = tenant("t-late");
    assert_eq!(store.ingest_token_make(&sender(&t, "web", 0x01d, Some("p")), &format!("old-{t}")).await.unwrap(), Made::Made);
    assert_eq!(store.ingest_token_revoke(&t, Some("p"), "web", Id128(0x01d), true).await.unwrap(), Revoke::Revoked);
    let new_token = format!("new-token-of-{t}");
    let fresh = sender(&t, "web", 0x2e3, Some("p"));
    assert_eq!(store.ingest_token_make(&fresh, &infr_server::pki::fingerprint(new_token.as_bytes())).await.unwrap(), Made::Made);
    assert_eq!(store.ingest_token_rotate(&t, Some("p"), "web", Id128(0x01d), &format!("late-{t}")).await.unwrap(), Rotate::OtherSender);
    assert_eq!(sends(&store, &new_token).await, StatusCode::OK, "the new sender's token still sends");
}

// ---- Through the routes, in both stores. ----

async fn one_live_token<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_project(&app, "standin").await;
    let mut posts = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let app = app.clone();
        posts.spawn(async move { ask(&app, "POST", "/v1/projects/standin/tokens", &[BEARER], json!({ "name": "web" }).to_string()).await });
    }
    let mut answers = Vec::new();
    while let Some(a) = posts.join_next().await {
        answers.push(a.unwrap());
    }
    assert_eq!(answers.iter().filter(|a| a.status == StatusCode::CREATED).count(), 1, "{:?}", answers.iter().map(|a| &a.text).collect::<Vec<_>>());
    let refused: Vec<&common::Answered> = answers.iter().filter(|a| a.status == StatusCode::CONFLICT).collect();
    assert_eq!(refused.len(), 7);
    assert!(refused.iter().all(|a| a.json()["error"] == "the name web has a live token (project standin): rotate it, or choose another name"), "{}", refused[0].text);
}

#[tokio::test]
async fn one_live_token_to_a_name() {
    one_live_token(Arc::new(MemoryStore::default()), "t-tokens").await;
}

#[tokio::test]
async fn sql_one_live_token_to_a_name() {
    let Some(store) = common::sql_store().await else { return };
    one_live_token(Arc::new(store), &tenant("t-tokens")).await;
}

async fn rotated_as_same_sender<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_project(&app, "standin").await;
    let (old, id) = token(&app, "standin", json!({ "name": "web", "scope": "cluster:lab" })).await;
    assert_eq!(sends(&store, &old).await, StatusCode::OK);
    let rotated = ask(&app, "POST", "/v1/projects/standin/tokens/web/rotate", &[BEARER], json!({ "sender": id }).to_string()).await;
    assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.text);
    let rotated = rotated.json();
    assert_eq!((rotated["sender"].as_str(), rotated["name"].as_str(), rotated["project"].as_str()), (Some(id.as_str()), Some("web"), Some("standin")), "the same sender");
    let new = rotated["token"].as_str().unwrap();
    assert_ne!(new, old);
    assert_eq!(sends(&store, &old).await, StatusCode::UNAUTHORIZED, "the old token is refused");
    assert_eq!(sends(&store, new).await, StatusCode::OK);
    let listed = ask(&app, "GET", "/v1/projects/standin/tokens", &[BEARER], "").await;
    assert!(!listed.text.contains(&old) && !listed.text.contains(new), "a list never holds a token: {}", listed.text);
    assert_eq!(listed.json()["tokens"], json!([{ "name": "web", "sender": id, "scope": "cluster:lab", "live": true }]));
    let missing = ask(&app, "POST", "/v1/projects/standin/tokens/nope/rotate", &[BEARER], json!({ "sender": id }).to_string()).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.text);
}

#[tokio::test]
async fn a_token_is_rotated_as_the_same_sender() {
    rotated_as_same_sender(Arc::new(MemoryStore::default()), "t-tokens").await;
}

#[tokio::test]
async fn sql_a_token_is_rotated_as_the_same_sender() {
    let Some(store) = common::sql_store().await else { return };
    rotated_as_same_sender(Arc::new(store), &tenant("t-tokens")).await;
}

async fn revocations<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_project(&app, "standin").await;
    make_project(&app, "other").await;
    let (web, web_id) = token(&app, "other", json!({ "name": "web", "scope": "cluster:lab" })).await;
    let wrong = ask(&app, "DELETE", &format!("/v1/projects/standin/tokens/web?sender={web_id}"), &[BEARER], "").await;
    assert_eq!(wrong.status, StatusCode::NOT_FOUND, "{}", wrong.text);
    assert_eq!(sends(&store, &web).await, StatusCode::OK, "the other project's token still sends");
    let (_, api_id) = token(&app, "other", json!({ "name": "api" })).await;
    let other_sender = ask(&app, "DELETE", &format!("/v1/projects/other/tokens/web?sender={api_id}"), &[BEARER], "").await;
    assert_eq!((other_sender.status, other_sender.json()["error"].as_str()), (StatusCode::CONFLICT, Some("the name web now belongs to another sender")), "{}", other_sender.text);
    let revoked = ask(&app, "DELETE", &format!("/v1/projects/other/tokens/web?sender={web_id}"), &[BEARER], "").await;
    assert_eq!(revoked.status, StatusCode::OK, "{}", revoked.text);
    assert_eq!(sends(&store, &web).await, StatusCode::UNAUTHORIZED);
    let again = ask(&app, "DELETE", &format!("/v1/projects/other/tokens/web?sender={web_id}"), &[BEARER], "").await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "a second revocation finds none live: {}", again.text);
    let last = ask(&app, "DELETE", &format!("/v1/projects/other/tokens/api?sender={api_id}"), &[BEARER], "").await;
    assert_eq!((last.status, last.json()["error"].as_str()), (StatusCode::CONFLICT, Some("the last live token of other: rotate it, or say last=yes")), "{}", last.text);
    let said = ask(&app, "DELETE", &format!("/v1/projects/other/tokens/api?sender={api_id}&last=yes"), &[BEARER], "").await;
    assert_eq!(said.status, StatusCode::OK, "{}", said.text);
    assert_eq!(ask(&app, "DELETE", "/v1/projects/other/tokens/api?sender=xyz", &[BEARER], "").await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn revocations_say_what_happened() {
    revocations(Arc::new(MemoryStore::default()), "t-tokens").await;
}

#[tokio::test]
async fn sql_revocations_say_what_happened() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    revocations(Arc::clone(&store), &tenant("t-tokens")).await;
    // The CLI, which keeps the one tenant there is: a project's last token is revoked only with --last.
    let id = &infr_server::store::query_id()["infr-insert-".len()..];
    let (name, project) = (format!("cli-{id}"), format!("t-cli-{id}"));
    let own = u128::from_str_radix(id, 16).unwrap();
    assert_eq!(store.ingest_token_make(&sender("default", &name, own, Some(&project)), &format!("cli-{id}")).await.unwrap(), Made::Made);
    let cli = |args: &[&str]| std::process::Command::new(env!("CARGO_BIN_EXE_infr-server")).args(args).output().unwrap();
    let refused = cli(&["ingest-token", "--revoke", "--name", &name]);
    assert!(!refused.status.success());
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains(&format!("the last live token of {project}: rotate it, or say --last")), "{said}");
    let revoked = cli(&["ingest-token", "--revoke", "--name", &name, "--last"]);
    assert!(revoked.status.success(), "{}", String::from_utf8_lossy(&revoked.stderr));
    assert!(store.ingest_senders("default").await.unwrap().iter().any(|r| r.sender.id == Id128(own) && r.sender.name == name && r.revoked));
}

async fn ready_with_a_token<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_project(&app, "standin").await;
    let state = ask(&app, "GET", "/v1/projects/standin/state", &[BEARER], "").await;
    assert_eq!(state.status, StatusCode::OK, "{}", state.text);
    assert_eq!(state.json(), json!({ "name": "standin", "version": 1, "landing": "overview", "ready": false, "lacks": ["a live token"], "tokens": 0, "dashboards": 1, "starter": { "slug": "overview", "version": 1, "made": "with the project" } }));
    token(&app, "standin", json!({ "name": "web" })).await;
    let state = ask(&app, "GET", "/v1/projects/standin/state", &[BEARER], "").await.json();
    assert_eq!((&state["ready"], &state["lacks"], &state["tokens"]), (&json!(true), &json!([]), &json!(1)), "{state}");
    let edit = json!({ "schema": "infrensic.dashboard/1", "title": "The owner's", "project": "standin", "panels": [] }).to_string();
    assert_eq!(ask(&app, "PUT", "/v1/projects/standin/dashboards/overview", &[BEARER, ("if-match", "\"1\"")], edit).await.status, StatusCode::OK);
    let state = ask(&app, "GET", "/v1/projects/standin/state", &[BEARER], "").await.json();
    assert_eq!(state["starter"], Value::Null, "{state}");
    assert_eq!(ask(&app, "GET", "/v1/projects/nope/state", &[BEARER], "").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_project_is_ready_with_a_live_token() {
    ready_with_a_token(Arc::new(MemoryStore::default()), "t-tokens").await;
}

#[tokio::test]
async fn sql_a_project_is_ready_with_a_live_token() {
    let Some(store) = common::sql_store().await else { return };
    ready_with_a_token(Arc::new(store), &tenant("t-tokens")).await;
}

const BAD_SCOPES: [&str; 3] = ["host:garbage", "host:0123456789abcdef0123456789abcde", "pod:x"];

async fn scopes_read<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_project(&app, "standin").await;
    for scope in BAD_SCOPES {
        let words = Scope::parse(scope).unwrap_err();
        assert!(words.contains(scope), "{words}");
        let refused = ask(&app, "POST", "/v1/projects/standin/tokens", &[BEARER], json!({ "name": "web", "scope": scope }).to_string()).await;
        assert_eq!((refused.status, refused.json()["error"].as_str()), (StatusCode::BAD_REQUEST, Some(words.as_str())), "{scope}");
    }
    let made = ask(&app, "POST", "/v1/projects/standin/tokens", &[BEARER], json!({ "name": "web", "scope": "host:0123456789ABCDEF0123456789abcdef" }).to_string()).await;
    assert_eq!((made.status, made.json()["scope"].as_str()), (StatusCode::CREATED, Some("host:0123456789abcdef0123456789abcdef")), "{}", made.text);
}

#[tokio::test]
async fn a_scope_is_one_this_server_reads() {
    for (text, scope) in [("cluster:lab", Scope::Cluster("lab".into())), ("host:0123456789abcdef0123456789abcdef", Scope::Host(Id128(0x0123456789abcdef0123456789abcdef))), ("", Scope::None)] {
        assert_eq!(Scope::parse(text).as_ref(), Ok(&scope));
        assert_eq!(scope.to_string(), text);
    }
    scopes_read(Arc::new(MemoryStore::default()), "t-tokens").await;
    // The CLI's own parser refuses them with the same words, before it reaches any database.
    for scope in BAD_SCOPES {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_infr-server")).args(["ingest-token", "--name", "web", "--scope", scope]).env_remove("INFR_POSTGRES_URL").env_remove("INFR_CLICKHOUSE_URL").output().unwrap();
        assert!(!out.status.success());
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains(&Scope::parse(scope).unwrap_err()), "{scope}: {said}");
    }
}

#[tokio::test]
async fn sql_a_scope_is_one_this_server_reads() {
    let Some(store) = common::sql_store().await else { return };
    scopes_read(Arc::new(store), &tenant("t-tokens")).await;
}

// ---- The ties, in memory. ----

#[tokio::test]
async fn a_scope_less_sender_is_untied_before_any_map_is_read() {
    let store = Arc::new(MemoryStore::default());
    // An agent's records, so that any tie would read a map.
    common::seeded(&*store, "t-untied").await;
    let app = app(&store, "t-untied");
    make_project(&app, "standin").await;
    let (scopeless, _) = token(&app, "standin", json!({ "name": "scopeless" })).await;
    assert_eq!(sends(&store, &scopeless).await, StatusCode::OK);
    let now = infr_server::otlp_http::now_ns();
    let read_before = store.ranges_read();
    let sources = ask(&app, "GET", &format!("/v1/app/sources?from={}&to={now}", now - 600_000_000_000), &[BEARER], "").await;
    assert_eq!(sources.status, StatusCode::OK, "{}", sources.text);
    let sources = sources.json();
    let ours: Vec<&Value> = sources["sources"].as_array().unwrap().iter().filter(|s| s["source"]["sender"] == "scopeless").collect();
    assert_eq!(ours.len(), 1, "{sources}");
    assert_eq!(ours[0]["tie"]["Untied"]["why"], "its token is project standin's and names no scope, so it is tied to no workload", "{sources}");
    assert_eq!(store.ranges_read(), read_before, "no map was read");
    store.fail_next(Fault::ReadRanges);
    let again = ask(&app, "GET", &format!("/v1/app/sources?from={}&to={now}", now - 300_000_000_000), &[BEARER], "").await;
    assert_eq!(again.status, StatusCode::OK, "with the map's store failing, still answered: {}", again.text);
}

#[tokio::test]
async fn a_capture_keeps_its_first_scope() {
    let store = Arc::new(MemoryStore::default());
    let now = infr_server::otlp_http::now_ns();
    let frame = infr_server::capture::Frame { v: 1, tenant: "t-capture".into(), sender: "mirror".into(), path: "/v1/logs".into(), encoding: String::new(), received_ns: now, body: common::log_request("web", 3) };
    infr_server::load::load_capture(&*store, "cluster:lab", std::slice::from_ref(&frame), 1).await.unwrap();
    let app = app(&store, "t-capture");
    let k = store.published("t-capture").await.unwrap();
    let uri = format!("/v1/app/sources?from={}&to={}&k={k}", now - 600_000_000_000, now + 1);
    let first = ask(&app, "GET", &uri, &[BEARER], "").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text);
    let refused = infr_server::load::load_capture(&*store, "cluster:other", &[frame], 1).await.unwrap_err();
    assert!(refused.contains("cluster:lab") && refused.contains("cluster:other"), "{refused}");
    let scope = store.ingest_senders("t-capture").await.unwrap().into_iter().find(|r| r.sender.name == "mirror").unwrap().sender.scope;
    assert_eq!(scope, "cluster:lab", "the first scope is kept");
    let after = router_with(Arc::clone(&store), "t-capture".into(), "t".into(), Setup::default());
    assert_eq!(ask(&after, "GET", &uri, &[BEARER], "").await.json()["sources"], first.json()["sources"], "the tie at the first load's K is unchanged");
}

/// One frame of logs from a capture's sender, now.
fn capture_frame(tenant: &str, sender: &str) -> infr_server::capture::Frame {
    infr_server::capture::Frame { v: 1, tenant: tenant.into(), sender: sender.into(), path: "/v1/logs".into(), encoding: String::new(), received_ns: infr_server::otlp_http::now_ns(), body: common::log_request("web", 1) }
}

async fn refused_capture_keeps_nothing<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    infr_server::load::load_capture(&*store, "cluster:b", &[capture_frame(tenant, "b-bound")], 1).await.unwrap();
    // a-new is new, and b-bound was kept with cluster:b: the load is refused, and keeps neither.
    let refused = infr_server::load::load_capture(&*store, "cluster:a", &[capture_frame(tenant, "a-new"), capture_frame(tenant, "b-bound")], 1).await.unwrap_err();
    assert!(refused.contains("b-bound") && refused.contains("cluster:b"), "{refused}");
    let kept: Vec<String> = store.ingest_senders(tenant).await.unwrap().into_iter().map(|r| r.sender.name).collect();
    assert_eq!(kept, ["b-bound"], "nothing of the refused load is kept");
    infr_server::load::load_capture(&*store, "cluster:b", &[capture_frame(tenant, "a-new")], 1).await.unwrap_or_else(|e| panic!("a-new is loaded with its first scope: {e}"));
}

#[tokio::test]
async fn a_refused_capture_keeps_no_sender() {
    refused_capture_keeps_nothing(Arc::new(MemoryStore::default()), "t-refused").await;
}

#[tokio::test]
async fn sql_a_refused_capture_keeps_no_sender() {
    let Some(store) = common::sql_store().await else { return };
    refused_capture_keeps_nothing(Arc::new(store), &tenant("t-refused")).await;
}

/// One host's scope, its ID in capitals and as tokens keep it.
const LOUD: &str = "host:ABCDEF0123456789ABCDEF0123456789";
const QUIET: &str = "host:abcdef0123456789abcdef0123456789";

async fn a_host_in_capitals_is_the_same_host<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    infr_server::load::load_capture(&*store, LOUD, &[capture_frame(tenant, "mirror")], 1).await.unwrap();
    let found = store.ingest_senders_for(tenant, "p", &[QUIET.to_string()]).await.unwrap();
    let found: Vec<(&str, &str)> = found.iter().map(|r| (r.sender.name.as_str(), r.sender.scope.as_str())).collect();
    assert_eq!(found, [("mirror", QUIET)], "kept as a token's scope is, and found by the project's scope");
    infr_server::load::load_capture(&*store, QUIET, &[capture_frame(tenant, "mirror")], 1).await.unwrap_or_else(|e| panic!("the same scope again: {e}"));
}

#[tokio::test]
async fn a_capture_scoped_to_a_host_in_capitals_is_that_host() {
    a_host_in_capitals_is_the_same_host(Arc::new(MemoryStore::default()), "t-loud").await;
}

#[tokio::test]
async fn sql_a_capture_scoped_to_a_host_in_capitals_is_that_host() {
    let Some(store) = common::sql_store().await else { return };
    a_host_in_capitals_is_the_same_host(Arc::new(store), &tenant("t-loud")).await;
}

#[tokio::test]
async fn sql_a_host_scope_kept_in_capitals_is_upgraded_to_the_one_form() {
    let Some(env) = common::sql_env() else { return };
    let (db, pg, schema, url) = old_schema(&env, &[]).await;
    pg.execute(&format!("INSERT INTO {schema}.ingest_token (hash, tenant, name, sender, scope, revoked) VALUES ('h-legacy', 't', 'legacy', $1, $2, false)"), &[&Id128(7).to_string(), &LOUD]).await.unwrap();
    let store = SqlStore::open(&env.clickhouse, &env.password, &url, true).await.unwrap_or_else(|e| panic!("the upgrade runs: {e:?}"));
    let found = store.ingest_senders_for("t", "p", &[QUIET.to_string()]).await.unwrap();
    let found: Vec<(&str, &str)> = found.iter().map(|r| (r.sender.name.as_str(), r.sender.scope.as_str())).collect();
    assert_eq!(found, [("legacy", QUIET)], "a legacy collector's scope, found by the project's");
    db.remove().await;
}

// ---- Lists and counts of one project, whatever the tenant holds. ----

async fn tokens_paged<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let app = app(&store, tenant);
    make_project(&app, "standin").await;
    make_project(&app, "other").await;
    for name in ["c", "a", "b"] {
        token(&app, "standin", json!({ "name": name })).await;
    }
    token(&app, "other", json!({ "name": "o" })).await;
    // a is revoked and made again: two senders named a, the live one first.
    let listed = ask(&app, "GET", "/v1/projects/standin/tokens", &[BEARER], "").await.json();
    let old_a = listed["tokens"].as_array().unwrap().iter().find(|t| t["name"] == "a").unwrap()["sender"].as_str().unwrap().to_string();
    assert_eq!(ask(&app, "DELETE", &format!("/v1/projects/standin/tokens/a?sender={old_a}"), &[BEARER], "").await.status, StatusCode::OK);
    let (_, new_a) = token(&app, "standin", json!({ "name": "a" })).await;
    let mut pages = Vec::new();
    let mut after = String::new();
    loop {
        let page = ask(&app, "GET", &format!("/v1/projects/standin/tokens?limit=1{after}"), &[BEARER], "").await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
        let page = page.json();
        assert_eq!((page["project"].as_str(), page["tokens"].as_array().unwrap().len()), (Some("standin"), 1), "one token a page: {page}");
        let t = &page["tokens"][0];
        pages.push((t["name"].as_str().unwrap().to_string(), t["sender"].as_str().unwrap().to_string(), t["live"].as_bool().unwrap()));
        match page["next"].as_str() {
            Some(next) => after = format!("&after={next}"),
            None => break,
        }
        assert!(pages.len() < 10, "{pages:?}");
    }
    let names: Vec<(&str, bool)> = pages.iter().map(|(n, _, live)| (n.as_str(), *live)).collect();
    assert_eq!(names, [("a", true), ("a", false), ("b", true), ("c", true)], "the project's own, by name, the live one first: {pages:?}");
    assert_eq!((pages[0].1.as_str(), pages[1].1.as_str()), (new_a.as_str(), old_a.as_str()));
    let refused = ask(&app, "GET", "/v1/projects/standin/tokens?after=xyz", &[BEARER], "").await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.text);
}

#[tokio::test]
async fn a_project_s_tokens_are_listed_in_pages() {
    tokens_paged(Arc::new(MemoryStore::default()), "t-pages").await;
}

#[tokio::test]
async fn sql_a_project_s_tokens_are_listed_in_pages() {
    let Some(store) = common::sql_store().await else { return };
    tokens_paged(Arc::new(store), &tenant("t-pages")).await;
}

#[tokio::test]
async fn a_state_counts_every_dashboard() {
    use infr_server::store::{Base, Change, DocKey, Documents, Guard, HeadInfo};
    let store = Arc::new(MemoryStore::default());
    let app = app(&store, "t-count");
    make_project(&app, "standin").await;
    let info = HeadInfo { title: "D".into(), landing: None, count: 0 };
    let change = Change { author: "owner".into(), note: String::new(), at_ns: 1 };
    for i in 0..100_000 {
        store.doc_put("t-count", &DocKey::dashboard("standin", &format!("d{i:06}")), Base::New, "{}", &info, &Guard::default(), &change).await.unwrap();
    }
    let state = ask(&app, "GET", "/v1/projects/standin/state", &[BEARER], "").await.json();
    assert_eq!(state["dashboards"], json!(100_001), "the starter and 100,000 more");
}
