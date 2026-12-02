//! A project's parts on the map: each workload part's state says how sure it is, its edges keep
//! what the resolver knows and name the workloads outside at their other ends, a part whose
//! hosts cannot see connections says so, and the project's clusters name its workloads on the
//! map and in their charts.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{BEARER, ask};
use infr_model::v2::{CapState, Id128, Object};
use infr_resolve::testkit::{Host, cid};
use infr_server::store::{Registry, Store, Stream};
use infr_server::store_memory::MemoryStore;
use serde_json::{Value, json};

fn app<S: Store + Registry>(store: &Arc<S>, tenant: &str) -> Router {
    infr_server::api::router(Arc::clone(store), tenant.into(), "t".into())
}

async fn get(app: &Router, uri: &str) -> Value {
    let a = ask(app, "GET", uri, &[BEARER], "").await;
    assert_eq!(a.status, StatusCode::OK, "{uri}: {}", a.text);
    a.json()
}

fn part<'a>(a: &'a Value, id: &str) -> &'a Value {
    a["parts"].as_array().unwrap_or_else(|| panic!("no parts: {a}")).iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("no part {id}: {a}"))
}

fn unit(host: Id128, name: &str) -> Value {
    json!({ "authority": format!("host:{host}"), "kind": "Unit", "namespace": "-", "name": name })
}

fn project(name: &str, clusters: Value, parts: Value) -> String {
    json!({ "schema": "infrensic.project/1", "name": name, "title": name, "clusters": clusters, "parts": parts, "landing": "overview" }).to_string()
}

#[tokio::test]
async fn a_parts_state_says_how_sure_it_is() {
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-states";
    // Host 1 sees connections, and has containers it could not describe. nginx runs throughout;
    // late.service's only process was first seen after V, and its start could not be told: it
    // began between the scan before V and that one.
    let mut h = Host::new(1);
    h.coverage(&[("metrics", CapState::Ok), ("connections", CapState::Ok), ("containers", CapState::ExpectedMissing)]);
    for i in 0..=6u64 {
        h.at(i as f64 * 10.0).scan();
        if i == 0 {
            let nginx = h.process(100, 1, "/usr/sbin/nginx", "/system.slice/nginx.service");
            h.see(nginx);
        }
        if i == 4 {
            let Object::Process(mut late) = h.process(200, 33, "/usr/bin/late", "/system.slice/late.service") else { unreachable!() };
            late.start_uncertain = true;
            h.see(Object::Process(late));
        }
    }
    common::put(&*store, tenant, Stream::Records, h.records()).await;
    let app = app(&store, tenant);
    let (h1, h3) = (h.producer, Id128(3));
    let parts = json!([
        { "id": "web", "workload": unit(h1, "nginx.service") },
        { "id": "late", "workload": unit(h1, "late.service") },
        { "id": "gone", "workload": unit(h1, "gone.service") },
        { "id": "pods", "workload": { "authority": format!("host:{h1}"), "kind": "K8s", "namespace": "shop", "name": "api" } },
        { "id": "far", "workload": { "authority": "cluster:x", "kind": "K8s", "namespace": "shop", "name": "api" } },
        { "id": "front", "source": { "service.name": "front" } },
    ]);
    common::make_project(&app, &project("m", json!([{ "name": "x", "producers": [h3.to_string()] }]), parts)).await;
    let a = get(&app, &format!("/v1/graph?project=m&at={}", h.wall(35.0))).await;
    assert_eq!(a["project"]["version"], 1, "{a}");
    assert_eq!(part(&a, "web")["state"], "running", "{a}");
    assert_eq!(part(&a, "late")["state"], "maybe running", "{a}");
    assert_eq!(part(&a, "gone")["state"], "gone", "a unit no host runs, on a covered host that sees units: {a}");
    let pods = part(&a, "pods");
    assert_eq!(pods["state"], "not covered", "{a}");
    assert!(pods["why"].as_str().unwrap().contains(&format!("host {h1} has containers it could not describe")), "{pods}");
    let far = part(&a, "far");
    assert_eq!(far["state"], "not covered", "{a}");
    assert!(far["why"].as_str().unwrap().contains(&format!("host {h3}")), "the roster's host 3 was never scanned: {far}");
    assert_eq!((part(&a, "front")["is"].clone(), part(&a, "front")["state"].clone()), (json!("source"), Value::Null), "a source part has no state on the map: {a}");

    // A cluster with an empty roster is refused at the project's check.
    let refused = ask(&app, "POST", "/v1/check/project", &[BEARER], project("e", json!([{ "name": "x", "producers": [] }]), json!([{ "id": "far", "workload": { "authority": "cluster:x", "kind": "K8s", "namespace": "shop", "name": "api" } }]))).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", refused.text);
}

/// A host whose agent sees connections or not, running one unit.
fn lone_host(n: u8, connections: CapState, name: &str) -> Host {
    let mut h = Host::new(n);
    h.coverage(&[("connections", connections)]);
    for i in 0..=6u64 {
        h.at(i as f64 * 10.0).scan();
        if i == 0 {
            let p = h.process(100, 1, &format!("/usr/bin/{name}"), &format!("/system.slice/{name}.service"));
            h.see(p);
        }
    }
    h
}

/// A host whose agent sees connections or not, running the pod `pod` of shop/api.
fn pod_host(n: u8, connections: CapState, pod: &str, container: char) -> Host {
    let mut h = Host::new(n);
    h.coverage(&[("connections", connections)]);
    let process = h.contained(100, 1, "/app/api", &cid(container), true);
    let described = h.pod_container(&cid(container), pod, "shop", "api");
    for i in 0..=6u64 {
        h.at(i as f64 * 10.0).scan();
        if i == 0 {
            h.see(described.clone());
            h.see(process.clone());
        }
    }
    h
}

#[tokio::test]
async fn edges_keep_what_the_resolver_knows() {
    let store = Arc::new(MemoryStore::default());
    let tenant = "t-edges";
    let ip = "10.77.0.31";
    // Host 1: nginx connects to postgres, and to a port that changed hands between a and b;
    // cron connects to redis.
    let mut h = Host::new(1);
    h.coverage(&[("connections", CapState::Ok)]);
    h.at(10.0).scan();
    let (nginx, postgres, a, b, cron, redis) = (h.pkey(100, 1), h.pkey(200, 1), h.pkey(300, 1), h.pkey(400, 20), h.pkey(500, 1), h.pkey(600, 1));
    for (pid, name) in [(100, "nginx"), (200, "postgres"), (300, "a"), (500, "cron"), (600, "redis")] {
        let p = h.process(pid, 1, &format!("/usr/bin/{name}"), &format!("/system.slice/{name}.service"));
        h.see(p);
    }
    h.see(h.listener(21, "0.0.0.0:5432", &[&format!("{ip}:5432")], &[postgres]));
    h.see(h.listener(22, "0.0.0.0:6379", &[&format!("{ip}:6379")], &[redis]));
    let old = h.listener(11, "0.0.0.0:7002", &[&format!("{ip}:7002")], &[a]);
    h.see(old.clone());
    h.at(12.0).opened(1, Some(nginx.clone()), &format!("{ip}:40001"), &format!("{ip}:5432"));
    h.at(13.0).opened(2, Some(cron), &format!("{ip}:40002"), &format!("{ip}:6379"));
    h.at(22.0).opened(3, Some(nginx), &format!("{ip}:40003"), &format!("{ip}:7002"));
    h.at(30.0).scan();
    h.unsee(&old, 1);
    let late = h.process(400, 20, "/usr/bin/b", "/system.slice/b.service");
    h.see(late);
    h.see(h.listener(12, "0.0.0.0:7002", &[&format!("{ip}:7002")], &[b]));
    h.at(40.0).scan();
    h.at(50.0).scan();
    let v = h.wall(35.0);
    common::put(&*store, tenant, Stream::Records, h.records()).await;
    // Host 2 cannot see connections; hosts 4 and 5 run shop/api, and only 4 can.
    let mut solo = lone_host(2, CapState::Absent, "solo");
    common::put(&*store, tenant, Stream::Records, solo.records()).await;
    let (mut four, mut five) = (pod_host(4, CapState::Ok, "api-1", 'e'), pod_host(5, CapState::Absent, "api-2", 'f'));
    common::put(&*store, tenant, Stream::Records, four.records()).await;
    common::put(&*store, tenant, Stream::Records, five.records()).await;
    let app = app(&store, tenant);
    let parts = json!([
        { "id": "web", "workload": unit(h.producer, "nginx.service") },
        { "id": "solo", "workload": unit(solo.producer, "solo.service") },
        { "id": "api", "workload": { "authority": "cluster:y", "kind": "K8s", "namespace": "shop", "name": "api" } },
    ]);
    common::make_project(&app, &project("e", json!([{ "name": "y", "producers": [four.producer.to_string(), five.producer.to_string()] }]), parts)).await;
    let ans = get(&app, &format!("/v1/graph?project=e&at={v}")).await;

    let named = |party: &Value, name: &str| party["Workload"]["name"] == name;
    let edges = ans["graph"]["edges"].as_array().unwrap();
    let to_pg = edges.iter().find(|e| named(&e["client"], "nginx.service") && named(&e["server"], "postgres.service")).unwrap_or_else(|| panic!("nginx to postgres: {ans}"));
    assert_eq!((to_pg["connections"].clone(), to_pg["possible"].clone(), to_pg["class"].clone()), (json!(1), json!(0), json!("Ordinary")), "{to_pg}");
    let candidates = edges.iter().find(|e| e["server"]["Candidates"].is_array()).unwrap_or_else(|| panic!("a candidates edge: {ans}"));
    let names: Vec<&str> = candidates["server"]["Candidates"].as_array().unwrap().iter().map(|w| w["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["a.service", "b.service"], "both candidates: {candidates}");
    assert!(!edges.iter().any(|e| named(&e["client"], "cron.service")), "cron's edge to redis is no part's: {ans}");
    let outside = ans["outside"].as_array().unwrap();
    let pg = outside.iter().find(|o| o["workload"]["name"] == "postgres.service").unwrap_or_else(|| panic!("postgres outside: {ans}"));
    assert_eq!(pg["present"], true, "{pg}");
    assert!(!outside.iter().any(|o| o["workload"]["name"] == "redis.service" || o["workload"]["name"] == "nginx.service"), "{ans}");
    let workloads: Vec<&str> = ans["graph"]["workloads"].as_array().unwrap().iter().map(|w| w["key"]["name"].as_str().unwrap()).collect();
    assert_eq!(workloads.len(), 3, "the part workloads alone: {workloads:?}");

    assert_eq!(part(&ans, "web")["edges"], Value::Null, "host 1 sees its connections: {ans}");
    assert_eq!(part(&ans, "solo")["edges"], "not seen", "{ans}");
    assert_eq!(part(&ans, "api")["edges"], "partly seen", "{ans}");
    assert_eq!(part(&ans, "api")["state"], "running", "{ans}");
}

/// Two clusters share a workload name. On the map and in charts, project c selects cluster a's backend,
/// which is host 1's member alone.
async fn two_clusters_charted<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (h1, _) = common::two_clusters(&store, tenant).await;
    let app = app(&store, tenant);
    let v = common::wall(120);
    let a = get(&app, &format!("/v1/graph?project=c&at={v}")).await;
    let backend = part(&a, "backend");
    assert_eq!(backend["state"], "running", "{a}");
    let named: Vec<&Value> = a["graph"]["workloads"].as_array().unwrap().iter().map(|w| &w["key"]).collect();
    assert_eq!(named, [&json!({ "authority": "cluster:a", "kind": "K8s", "namespace": "shop", "name": "backend" })], "{a}");
    let workload = "authority=cluster:a&kind=K8s&namespace=shop&name=backend";
    let window = format!("from={}&to={}&members_at={v}", common::wall(0), common::wall(300));
    let of_project = get(&app, &format!("/v1/metrics?{workload}&{window}&project=c")).await;
    let by_cluster = get(&app, &format!("/v1/metrics?{workload}&{window}&cluster=a&producers={h1}")).await;
    assert_eq!(of_project["project"]["version"], 1, "{of_project}");
    let charts = of_project["charts"].as_array().unwrap();
    assert!(!charts.is_empty() && charts.iter().all(|c| c["producer"] == h1.to_string()), "host 1's member alone: {of_project}");
    assert_eq!((&of_project["charts"], &of_project["hosts"]), (&by_cluster["charts"], &by_cluster["hosts"]), "the same chart as asked with cluster a");
}

/// The map and the charts of a project name a workload alike, at a time its own hosts give: host
/// 1's backend is cluster a's, and host 3, outside the project, last scanned at 60 s.
async fn one_identity<S: Store + Registry>(store: Arc<S>, tenant: &str) {
    let (h1, _) = common::two_clusters(&store, tenant).await;
    common::put(&*store, tenant, Stream::Records, lone_host(3, CapState::Ok, "x").records()).await;
    let app = app(&store, tenant);
    let a = get(&app, "/v1/graph?project=c").await;
    let at = a["at"].as_u64().unwrap();
    assert!(at >= common::wall(299), "the time every host of the project had looked, not host 3's: {at}");
    let everyone = get(&app, "/v1/graph").await;
    assert!(everyone["at"].as_u64().unwrap() <= common::wall(61), "host 3 is every host's time: {everyone}");
    let v = common::wall(120);
    let window = format!("from={}&to={}&members_at={v}", common::wall(0), common::wall(300));
    // Asked by the key Everything's map gives it, the pod is still the project's part: answered as the
    // part, named as the project's own map names it, on its map and in its charts alike.
    let by_host = get(&app, &format!("/v1/metrics?authority=host:{h1}&kind=K8s&namespace=shop&name=backend&{window}&project=c")).await;
    let by_cluster = get(&app, &format!("/v1/metrics?authority=cluster:a&kind=K8s&namespace=shop&name=backend&{window}&project=c")).await;
    assert_eq!(by_cluster["workload"]["authority"], "cluster:a", "{by_cluster}");
    assert_eq!(by_host["workload"], by_cluster["workload"], "the project names host 1's backend cluster:a's, however it was asked: {by_host}");
    assert_eq!(by_host["charts"], by_cluster["charts"]);
    assert!(!by_cluster["charts"].as_array().unwrap().is_empty(), "{by_cluster}");
}

#[tokio::test]
async fn a_projects_map_and_charts_name_a_workload_alike() {
    one_identity(Arc::new(MemoryStore::default()), "t-one-identity").await;
}

#[tokio::test]
async fn sql_a_projects_map_and_charts_name_a_workload_alike() {
    let Some(store) = common::sql_store().await else { return };
    one_identity(Arc::new(store), &format!("t-one-identity-{}", infr_server::store::query_id())).await;
}

#[tokio::test]
async fn the_map_and_charts_of_two_clusters() {
    two_clusters_charted(Arc::new(MemoryStore::default()), "t-two-charted").await;
}

#[tokio::test]
async fn sql_the_map_and_charts_of_two_clusters() {
    let Some(store) = common::sql_store().await else { return };
    two_clusters_charted(Arc::new(store), &format!("t-two-charted-{}", infr_server::store::query_id())).await;
}
