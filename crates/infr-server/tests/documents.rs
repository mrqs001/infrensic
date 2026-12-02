//! Kept documents at the store: a project is made with its starter in one step, writes that
//! depend on each other take turns on the project's head on two connections, a dropped write
//! leaves nothing, and writes wait for a few permits before they take a connection.

mod common;

use std::sync::Arc;
use std::time::Duration;

use infr_server::store::{Base, Change, DocKey, Documents, Guard, Head, HeadInfo, Put, Registry, Sender, VersionMeta};
use infr_server::store_memory::MemoryStore;
use infr_server::store_sql::Pause;
use serde_json::json;

fn owner() -> Change {
    Change { author: "owner".into(), note: String::new(), at_ns: 1_800_000_000_000_000_000 }
}

fn info(title: &str, landing: Option<&str>, count: u32) -> HeadInfo {
    HeadInfo { title: title.into(), landing: landing.map(str::to_string), count }
}

fn tenant(name: &str) -> String {
    format!("{name}-{}", infr_server::store::query_id())
}

/// A project's text as the store keeps it: the store does not read it.
fn project_text(name: &str, title: &str, landing: &str) -> String {
    serde_json::to_string_pretty(&json!({ "schema": "infrensic.project/1", "name": name, "title": title, "parts": [], "landing": landing })).unwrap()
}

/// Makes project `name` with its starter `overview`, at version 1.
async fn make<S: Documents>(store: &S, tenant: &str, name: &str) {
    let put = store.doc_make_project(tenant, name, &project_text(name, "P", "overview"), &info("P", Some("overview"), 0), Some(("overview", &info("P", None, 0))), &owner()).await.unwrap();
    assert!(matches!(put, Put::Stored(VersionMeta { version: 1, .. })), "{put:?}");
}

fn stored(put: &Put) -> u64 {
    match put {
        Put::Stored(meta) => meta.version,
        other => panic!("not stored: {other:?}"),
    }
}

async fn made_with_its_starter<S: Documents>(store: &S, tenant: &str) {
    let text = project_text("standin", "Stand-in", "overview");
    let put = store.doc_make_project(tenant, "standin", &text, &info("Stand-in", Some("overview"), 5), Some(("overview", &info("Stand-in", None, 0))), &owner()).await.unwrap();
    assert_eq!(stored(&put), 1);
    let Head::Live(meta, head) = store.doc_head(tenant, &DocKey::project("standin")).await.unwrap() else { panic!("the project is live") };
    assert_eq!((meta.version, meta.author.as_str(), head.landing.as_deref(), head.count), (1, "owner", Some("overview"), 5));
    assert_eq!(store.doc_get(tenant, &DocKey::project("standin"), 1).await.unwrap().unwrap().text, text, "the project's text byte for byte");

    let key = DocKey::dashboard("standin", "overview");
    let Head::Live(meta, head) = store.doc_head(tenant, &key).await.unwrap() else { panic!("the starter is live") };
    assert_eq!((meta.version, meta.author.as_str(), meta.note.as_str(), head.title.as_str(), head.count), (1, "infrensic", "made with the project", "Stand-in", 0));
    let starter = serde_json::to_string_pretty(&json!({ "schema": "infrensic.dashboard/1", "title": "Stand-in", "project": "standin", "time": { "default": "1h" }, "panels": [] })).unwrap() + "\n";
    let kept = store.doc_get(tenant, &key, 1).await.unwrap().unwrap();
    assert_eq!(kept.text, starter, "the starter dashboard's text, byte for byte");
    assert_eq!(kept.meta.bytes, starter.len() as u64);

    // Made again, it is there already.
    let again = store.doc_make_project(tenant, "standin", &text, &info("Stand-in", Some("overview"), 5), Some(("overview", &info("Stand-in", None, 0))), &owner()).await.unwrap();
    assert_eq!(again, Put::Exists { current: 1 });
}

#[tokio::test]
async fn a_project_is_made_with_its_starter() {
    made_with_its_starter(&MemoryStore::default(), "t-starter").await;
}

#[tokio::test]
async fn sql_a_project_is_made_with_its_starter() {
    let Some(store) = common::sql_store().await else { return };
    made_with_its_starter(&store, &tenant("t-starter")).await;
}

/// Two stores, connected apart.
async fn two() -> Option<(Arc<infr_server::store_sql::SqlStore>, Arc<infr_server::store_sql::SqlStore>)> {
    let a = common::sql_store().await?;
    let b = common::sql_store().await?;
    Some((Arc::new(a), Arc::new(b)))
}

#[tokio::test]
async fn sql_dependent_writes_take_turns_on_two_connections() {
    let Some((a, b)) = two().await else { return };
    let t = tenant("t-turns");
    make(&*a, &t, "p").await;
    let other = DocKey::dashboard("p", "other");
    assert_eq!(stored(&a.doc_put(&t, &other, Base::New, "{\"other\":1}", &info("Other", None, 0), &Guard { project_version: Some(1), landing: None }, &owner()).await.unwrap()), 1);

    // A sets the landing to other, and holds its locks; B's removal of other waits for it, and is then refused.
    let pause = Pause::new();
    a.pause_writes(Some(pause.clone()));
    let held = {
        let (a, t) = (Arc::clone(&a), t.clone());
        tokio::spawn(async move { a.doc_put(&t, &DocKey::project("p"), Base::At(1), &project_text("p", "P", "other"), &info("P", Some("other"), 0), &Guard { project_version: None, landing: Some("other".into()) }, &owner()).await.unwrap() })
    };
    pause.reached().await;
    let removing = {
        let (b, t, other) = (Arc::clone(&b), t.clone(), other.clone());
        tokio::spawn(async move { b.doc_remove(&t, &other, 1, &owner()).await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!removing.is_finished(), "the removal waits for the project's head");
    pause.go();
    assert_eq!(stored(&held.await.unwrap()), 2);
    assert_eq!(removing.await.unwrap(), Put::IsLanding);
    a.pause_writes(None);

    // The opposite order: B removes third first, and A's landing on it is refused.
    let third = DocKey::dashboard("p", "third");
    assert_eq!(stored(&a.doc_put(&t, &third, Base::New, "{\"third\":1}", &info("Third", None, 0), &Guard { project_version: Some(2), landing: None }, &owner()).await.unwrap()), 1);
    let pause = Pause::new();
    b.pause_writes(Some(pause.clone()));
    let removing = {
        let (b, t, third) = (Arc::clone(&b), t.clone(), third.clone());
        tokio::spawn(async move { b.doc_remove(&t, &third, 1, &owner()).await.unwrap() })
    };
    pause.reached().await;
    let landing = {
        let (a, t) = (Arc::clone(&a), t.clone());
        tokio::spawn(async move { a.doc_put(&t, &DocKey::project("p"), Base::At(2), &project_text("p", "P", "third"), &info("P", Some("third"), 0), &Guard { project_version: None, landing: Some("third".into()) }, &owner()).await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!landing.is_finished(), "the landing waits for the removal");
    pause.go();
    assert_eq!(stored(&removing.await.unwrap()), 2);
    assert_eq!(landing.await.unwrap(), Put::NoLanding { slug: "third".into() });
    b.pause_writes(None);

    // A dashboard checked against version 1 of q, while A makes version 2 of q.
    make(&*a, &t, "q").await;
    let pause = Pause::new();
    a.pause_writes(Some(pause.clone()));
    let moving = {
        let (a, t) = (Arc::clone(&a), t.clone());
        tokio::spawn(async move { a.doc_put(&t, &DocKey::project("q"), Base::At(1), &project_text("q", "Q", "overview"), &info("Q", Some("overview"), 0), &Guard { project_version: None, landing: Some("overview".into()) }, &owner()).await.unwrap() })
    };
    pause.reached().await;
    let saving = {
        let (b, t) = (Arc::clone(&b), t.clone());
        tokio::spawn(async move { b.doc_put(&t, &DocKey::dashboard("q", "d"), Base::New, "{\"d\":1}", &info("D", None, 0), &Guard { project_version: Some(1), landing: None }, &owner()).await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!saving.is_finished(), "the dashboard waits for the project's head");
    pause.go();
    assert_eq!(stored(&moving.await.unwrap()), 2);
    assert_eq!(saving.await.unwrap(), Put::ProjectMoved { current: 2 });
    assert_eq!(b.doc_head(&t, &DocKey::dashboard("q", "d")).await.unwrap(), Head::Missing, "nothing is left of the refused dashboard");
}

#[tokio::test]
async fn sql_a_dropped_write_rolls_back_and_leaves_the_store_usable() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let t = tenant("t-dropped");
    make(&*store, &t, "p").await;
    let pause = Pause::new();
    store.pause_writes(Some(pause.clone()));
    let dropped = {
        let (store, t) = (Arc::clone(&store), t.clone());
        tokio::spawn(async move { store.doc_put(&t, &DocKey::project("p"), Base::At(1), &project_text("p", "Dropped", "overview"), &info("Dropped", Some("overview"), 0), &Guard::default(), &owner()).await })
    };
    pause.reached().await;
    dropped.abort();
    assert!(dropped.await.unwrap_err().is_cancelled());
    store.pause_writes(None);

    let after = tokio::time::timeout(Duration::from_secs(2), async {
        let Head::Live(meta, _) = store.doc_head(&t, &DocKey::project("p")).await.unwrap() else { panic!("the project is live") };
        assert_eq!(meta.version, 1, "the dropped write stored nothing");
        let kept = project_text("p", "Kept", "overview");
        assert_eq!(stored(&store.doc_put(&t, &DocKey::project("p"), Base::At(1), &kept, &info("Kept", Some("overview"), 0), &Guard::default(), &owner()).await.unwrap()), 2);
        let versions = store.doc_versions(&t, &DocKey::project("p"), None, 10).await.unwrap();
        assert_eq!(versions.iter().map(|v| v.version).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(store.doc_get(&t, &DocKey::project("p"), 2).await.unwrap().unwrap().text, kept);
    })
    .await;
    assert!(after.is_ok(), "a read and a write within 2 s of the dropped one");
}

#[tokio::test]
async fn sql_writes_wait_their_turn_without_taking_the_database() {
    let Some(store) = common::sql_store().await else { return };
    let store = Arc::new(store);
    let t = tenant("t-permits");
    make(&*store, &t, "p").await;

    // An OTLP request, ingested while fifty writes to one project wait their turn.
    let token = format!("permits-token-{t}");
    let sender = Sender { tenant: t.clone(), name: "web".into(), id: infr_model::v2::Id128(0xbeef), scope: "cluster:lab".into(), project: None };
    assert_eq!(store.ingest_token_make(&sender, &infr_server::pki::fingerprint(token.as_bytes())).await.unwrap(), infr_server::store::Made::Made);
    let mut writes = tokio::task::JoinSet::new();
    for i in 0..50 {
        let (store, t) = (Arc::clone(&store), t.clone());
        writes.spawn(async move { store.doc_put(&t, &DocKey::dashboard("p", &format!("d{i}")), Base::New, &format!("{{\"d\":{i}}}"), &info("D", None, 0), &Guard { project_version: Some(1), landing: None }, &owner()).await.unwrap() });
    }
    let otlp = infr_server::otlp_http::router(Arc::clone(&store));
    let body = common::log_request("web", 3);
    let request = axum::http::Request::post("/v1/logs").header("authorization", format!("Bearer {token}")).header("content-type", "application/x-protobuf").body(axum::body::Body::from(body)).unwrap();
    let answered = tower::ServiceExt::oneshot(otlp, request).await.unwrap();
    assert_eq!(answered.status(), axum::http::StatusCode::OK);
    let mut outcomes = Vec::new();
    while let Some(put) = writes.join_next().await {
        outcomes.push(put.unwrap());
    }
    assert!(outcomes.iter().all(|p| matches!(p, Put::Stored(_) | Put::Busy)), "{outcomes:?}");
    assert!(outcomes.iter().any(|p| matches!(p, Put::Stored(_))), "{outcomes:?}");
    let peak = store.doc_connections_peak();
    assert!((1..=4).contains(&peak), "at most 4 connections for writes, not {peak}");

    // A project of the same name in another tenant is written while the first is held.
    let pause = Pause::new();
    store.pause_writes(Some(pause.clone()));
    let held = {
        let (store, t) = (Arc::clone(&store), t.clone());
        tokio::spawn(async move { store.doc_put(&t, &DocKey::project("p"), Base::At(1), &project_text("p", "Held", "overview"), &info("Held", Some("overview"), 0), &Guard::default(), &owner()).await.unwrap() })
    };
    pause.reached().await;
    let Some(other) = common::sql_store().await else { return };
    let elsewhere = tokio::time::timeout(Duration::from_secs(2), make(&other, &tenant("t-permits-other"), "p")).await;
    assert!(elsewhere.is_ok(), "another tenant's project p is not held up");
    pause.go();
    assert_eq!(stored(&held.await.unwrap()), 2);
}

#[tokio::test]
async fn two_changes_from_one_version_store_one() {
    let mut stores = Vec::new();
    for _ in 0..8 {
        let Some(store) = common::sql_store().await else { return };
        stores.push(Arc::new(store));
    }
    let t = tenant("t-race");
    make(&*stores[0], &t, "p").await;
    let mut writes = tokio::task::JoinSet::new();
    for (i, store) in stores.iter().enumerate() {
        let (store, t) = (Arc::clone(store), t.clone());
        writes.spawn(async move { store.doc_put(&t, &DocKey::project("p"), Base::At(1), &project_text("p", &format!("Writer {i}"), "overview"), &info("P", Some("overview"), 0), &Guard { project_version: None, landing: Some("overview".into()) }, &owner()).await.unwrap() });
    }
    let mut outcomes = Vec::new();
    while let Some(put) = writes.join_next().await {
        outcomes.push(put.unwrap());
    }
    assert_eq!(outcomes.iter().filter(|p| matches!(p, Put::Stored(VersionMeta { version: 2, .. }))).count(), 1, "{outcomes:?}");
    assert_eq!(outcomes.iter().filter(|p| **p == Put::Stale { current: 2 }).count(), 7, "{outcomes:?}");
}
