//! Enrichers: place and browser added to a project's log lines and spans as they arrive, inside
//! ingest and before the insert, and each outcome counted once, when its insert is final.
//! The test database comes from `lab/server/geo-db.sh test`; DB-IP's from `geo-db.sh dbip`.

mod common;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{BEARER, ask, lines_request, make_project};
use infr_model::v2::Id128;
use infr_server::enrich::{Credit, Enricher, Enrichers, GeoDb, Mmdb, Outcome, Place, SpyGeo, TableGeo, Tally, UserAgentEnricher};
use infr_server::otlp::{self, AppRows, LogRow, Signal};
use infr_server::otlp_http::{self, Ingested};
use infr_server::projects::{EnricherKind, EnricherSetting};
use infr_server::store::{Registry, Sender, Store, Stream};
use infr_server::store_memory::{Fault, MemoryStore};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value as Any};
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use prost::Message;
use tower::ServiceExt;

// Public addresses from the GeoIP2 City test database exercise the lookup path.
const GEO_V4: &str = "81.2.69.142";
const GEO_V6: &str = "2001:218:85a3:0:0:8a2e:370:7334";
const CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

use EnricherKind::{Geo, UserAgent};

fn london() -> Place {
    Place { continent_code: "EU".into(), country: "GB".into(), region: "England".into(), city: "London".into(), lat: Some(51.5142), lon: Some(-0.0931) }
}

fn mountain_view() -> Place {
    Place { continent_code: "NA".into(), country: "US".into(), region: "California".into(), city: "Mountain View".into(), lat: Some(37.386), lon: Some(-122.0838) }
}

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

/// Records lookups of two public GeoIP test vectors. Documentation prefixes bypass lookup.
fn spy() -> Arc<SpyGeo> {
    Arc::new(SpyGeo::new(TableGeo::new(vec![(ip(GEO_V4), london()), (ip(GEO_V6), mountain_view())])))
}

/// The stand-in's settings: geo reads client_ip, then client.address; user agent reads
/// user_agent, then user_agent.original.
fn settings() -> Vec<EnricherSetting> {
    vec![
        EnricherSetting { kind: Geo, fields: vec!["attr.client_ip".into(), "attr.client.address".into()] },
        EnricherSetting { kind: UserAgent, fields: vec!["attr.user_agent".into(), "attr.user_agent.original".into()] },
    ]
}

/// `e`: one source part, web, and both enrichers with the stand-in's fields.
fn project_e(geo_fields: &[&str]) -> String {
    serde_json::json!({ "schema": "infrensic.project/1", "name": "e", "title": "E", "parts": [{ "id": "web", "source": { "service.name": "web" } }], "landing": "overview",
        "enrichers": [{ "kind": "geo", "fields": geo_fields }, { "kind": "user-agent", "fields": ["attr.user_agent", "attr.user_agent.original"] }] })
    .to_string()
}

/// A sender's token, kept as the listener reads it: of `project`, or of none.
async fn token_of<S: Registry>(store: &S, tenant: &str, name: &str, id: u128, project: Option<&str>) -> String {
    let token = format!("token-{tenant}-{name}");
    let sender = Sender { tenant: tenant.into(), name: name.into(), id: Id128(id), scope: if project.is_some() { String::new() } else { "cluster:lab".into() }, project: project.map(str::to_string) };
    assert_eq!(store.ingest_token_make(&sender, &infr_server::pki::fingerprint(token.as_bytes())).await.unwrap(), infr_server::store::Made::Made);
    token
}

/// A memory store with the project `e`, its API, and the token of e's sender `e-web`.
async fn with_e(tenant: &str, enrichers: &Arc<Enrichers>) -> (Arc<MemoryStore>, axum::Router, String) {
    let store = Arc::new(MemoryStore::default());
    let api = infr_server::api::router_with(store.clone(), tenant.into(), "t".into(), infr_server::api::Setup { enrichers: enrichers.clone(), ..Default::default() });
    make_project(&api, &project_e(&["attr.client_ip", "attr.client.address"])).await;
    let token = token_of(&*store, tenant, "e-web", 0xE001, Some("e")).await;
    (store, api, token)
}

/// What the OTLP listener answers a request: its status, `Retry-After`, and its body.
async fn post(app: &axum::Router, path: &str, token: &str, body: Vec<u8>, gzip: bool) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut request = Request::post(path).header("content-type", "application/x-protobuf").header("authorization", format!("Bearer {token}"));
    let body = if gzip {
        use std::io::Write;
        request = request.header("content-encoding", "gzip");
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(&body).unwrap();
        e.finish().unwrap()
    } else {
        body
    };
    let response = app.clone().oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
    let (status, retry) = (response.status(), response.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string()));
    (status, retry, http_body_util::BodyExt::collect(response.into_body()).await.unwrap().to_bytes().to_vec())
}

async fn stored_logs<S: Store>(store: &S, tenant: &str) -> Vec<LogRow> {
    let k = store.published(tenant).await.unwrap();
    match store.read_app(tenant, Stream::AppLogs, k, 0, u64::MAX).await.unwrap() {
        AppRows::Logs(rows) => rows,
        other => panic!("logs, not {other:?}"),
    }
}

/// The attributes of a row whose key starts with one of these, that the row was not sent with.
fn added(attrs: &BTreeMap<String, String>, own: &[(&str, &str)], prefix: &str) -> BTreeMap<String, String> {
    attrs.iter().filter(|(k, _)| k.starts_with(prefix) && !own.iter().any(|(o, _)| o == k)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn geo_of(city: &str, country: &str, continent: &str, region: &str, lat: &str, lon: &str) -> BTreeMap<String, String> {
    map(&[("geo.city_name", city), ("geo.continent_code", continent), ("geo.country.iso_code", country), ("geo.location.lat", lat), ("geo.location.lon", lon), ("geo.region_name", region)])
}

/// A tally of these counts, the rest zero.
fn tally(counts: &[(EnricherKind, Outcome, u64)]) -> Tally {
    Tally(counts.iter().map(|(k, o, n)| ((*k, *o), *n)).collect())
}

fn now() -> u64 {
    otlp_http::now_ns()
}

#[tokio::test]
async fn a_mixed_batch_is_enriched_and_nothing_else_is_changed() {
    let tenant = "t-mixed";
    let geo = spy();
    let enrichers = Arc::new(Enrichers::new(Some(geo.clone())));
    let (store, api, token) = with_e(tenant, &enrichers).await;
    let list = format!("{GEO_V4}, {}", vec!["10.0.0.1"; 1_200].join(", "));
    assert!(list.len() > 10_000, "a 10 KB forwarded list");
    // 511 bytes of Chrome's agent and spaces, then é across bytes 511 and 512.
    let long_agent = format!("{CHROME}{}é", " ".repeat(511 - CHROME.len()));
    assert_eq!(infr_server::enrich::head(&long_agent, 512), &long_agent[..511], "read to byte 511: the cut inside é goes back to its start");
    let rows: Vec<Vec<(&str, &str)>> = vec![
        vec![("client_ip", GEO_V4)],
        vec![("client_ip", GEO_V6)],
        vec![("client_ip", "::ffff:10.0.0.1")],
        vec![("client_ip", &list)],
        vec![("client_ip", "[2001:db8::1]:443")],
        vec![("client_ip", "not an address")],
        vec![("client_ip", GEO_V4), ("geo.city_name", "Porto")],
        vec![("client_ip", GEO_V4), ("user_agent", &long_agent)],
        vec![("user_agent", CHROME), ("user_agent.os.name", "Plan 9")],
    ];
    let t = now();
    let body = lines_request(&[("service.name", "web")], &rows.iter().enumerate().map(|(i, a)| (t - (20 - i as u64) * 1_000_000, a.clone())).collect::<Vec<_>>());
    let otlp = otlp_http::router_with(store.clone(), enrichers.clone());
    assert_eq!(post(&otlp, "/v1/logs", &token, body, false).await.0, StatusCode::OK);

    let lines = stored_logs(&*store, tenant).await;
    assert_eq!(lines.len(), rows.len());
    let gb = geo_of("London", "GB", "EU", "England", "51.5142", "-0.0931");
    let chrome = map(&[("user_agent.device.type", "pc"), ("user_agent.name", "Chrome"), ("user_agent.os.name", "Windows 10"), ("user_agent.version", "120.0.0.0")]);
    let none = BTreeMap::new();
    let expected_geo = [gb.clone(), geo_of("Mountain View", "US", "NA", "California", "37.386", "-122.0838"), none.clone(), gb.clone(), none.clone(), none.clone(), none.clone(), gb.clone(), none.clone()];
    let expected_agent = [none.clone(), none.clone(), none.clone(), none.clone(), none.clone(), none.clone(), none.clone(), chrome.clone(), none.clone()];
    for (i, (line, own)) in lines.iter().zip(&rows).enumerate() {
        assert_eq!(added(&line.attrs, own, "geo."), expected_geo[i], "line {i}'s place");
        assert_eq!(added(&line.attrs, own, "user_agent."), expected_agent[i], "line {i}'s browser");
        // Its own attributes as sent, and nothing else added.
        let mut whole = map(own);
        whole.extend(expected_geo[i].clone());
        whole.extend(expected_agent[i].clone());
        assert_eq!(line.attrs, whole, "line {i}");
        assert_eq!((line.body.as_str(), &line.origin.resource), ("a line", &map(&[("service.name", "web")])), "line {i}'s body and resource");
    }
    assert_eq!(lines[6].attrs["geo.city_name"], "Porto", "its own city is kept, alone");
    assert_eq!(lines[8].attrs["user_agent.os.name"], "Plan 9");

    let mut asked = geo.asked();
    asked.sort();
    assert_eq!(asked, vec![ip(GEO_V4), ip(GEO_V4), ip(GEO_V4), ip(GEO_V4), ip(GEO_V6)], "no private or unreadable address is looked up");

    let counts = tally(&[(Geo, Outcome::Added, 4), (Geo, Outcome::Private, 2), (Geo, Outcome::Unreadable, 1), (Geo, Outcome::KeptOwn, 1), (Geo, Outcome::NoField, 1), (UserAgent, Outcome::Added, 1), (UserAgent, Outcome::KeptOwn, 1), (UserAgent, Outcome::NoField, 7)]);
    assert_eq!(store.enrich_counts(tenant).await.unwrap(), counts);
    let about = ask(&api, "GET", "/v1/enrichers", &[BEARER], "").await;
    assert_eq!(about.status, StatusCode::OK, "{}", about.text);
    let about = about.json();
    assert_eq!(about["geo"]["rows"], serde_json::json!({ "added": 4, "private": 2, "unreadable": 1, "kept_own": 1, "no_field": 1 }), "{about}");
    assert_eq!(about["user_agent"]["rows"], serde_json::json!({ "added": 1, "kept_own": 1, "no_field": 7 }), "{about}");
    assert_eq!((about["user_agent"]["parser"].as_str(), about["user_agent"]["version"].as_str()), (Some("woothee"), Some("0.13.0")));
    assert_eq!(ask(&api, "GET", "/v1/enrichers", &[], "").await.status, StatusCode::UNAUTHORIZED);
}

#[test]
fn addresses_are_read_in_their_usual_forms() {
    use infr_server::enrich::address;
    assert_eq!(address("192.0.2.14"), Some(ip("192.0.2.14")));
    assert_eq!(address(" 192.0.2.14:8443"), Some(ip("192.0.2.14")), "with a port");
    assert_eq!(address("[2001:db8::14]:443"), Some(ip("2001:db8::14")), "in brackets, with a port");
    assert_eq!(address("[2001:db8::14]"), Some(ip("2001:db8::14")), "in brackets");
    assert_eq!(address("2001:db8::14, 192.0.2.14"), Some(ip("2001:db8::14")), "the first entry of a forwarded list");
    assert_eq!(address("::ffff:192.0.2.14"), Some(ip("192.0.2.14")), "IPv4 in IPv6 is IPv4");
    assert_eq!(address(&format!("{}192.0.2.14", " ".repeat(250))), None, "only the first 256 bytes are read");
    for not in ["not an address", "", "192.0.2", "[::1", "192.0.2.14:port"] {
        assert_eq!(address(not), None, "{not:?}");
    }
    use infr_server::enrich::is_private;
    for private in ["10.1.2.3", "172.16.0.1", "192.168.1.20", "127.0.0.1", "169.254.1.1", "100.64.0.1", "192.0.2.7", "198.51.100.7", "203.0.113.7", "0.0.0.0", "::1", "::", "fd00::1", "fe80::1", "2001:db8::1"] {
        assert!(is_private(ip(private)), "{private} is never looked up");
    }
    let last_shared = u32::from(std::net::Ipv4Addr::new(100, 127, 255, 255));
    let after_shared = std::net::Ipv4Addr::from(last_shared + 1);
    for public in [ip(GEO_V4), ip("216.160.83.56"), IpAddr::V4(after_shared), ip(GEO_V6)] {
        assert!(!is_private(public), "{public} is looked up");
    }
    // 3fff::/20, the newer documentation block, by all 20 of its bits: its first and last
    // addresses, and the addresses either side of it.
    for inside in ["3fff::", "3fff::1", "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff"] {
        assert!(is_private(ip(inside)), "{inside} is in 3fff::/20, and never looked up");
    }
    let first = u128::from("3fff::".parse::<std::net::Ipv6Addr>().unwrap());
    let size = 1u128 << (128 - 20);
    for outside in [first + size, first + size + 1, first - 1, u128::from(std::net::Ipv6Addr::new(0x3ff0, 0, 0, 0, 0, 0, 0, 1))] {
        let outside = std::net::Ipv6Addr::from(outside);
        assert!(!is_private(IpAddr::V6(outside)), "{outside} is outside 3fff::/20, and looked up");
    }
}

/// Lines of `web`, each with these attributes, now.
fn lines_of(n: usize, attrs: &[(&str, &str)]) -> Vec<u8> {
    let t = now();
    lines_request(&[("service.name", "web")], &(0..n).map(|i| (t - (n - i) as u64 * 1_000, attrs.to_vec())).collect::<Vec<_>>())
}

async fn ingest<S: Store>(store: &S, who: &Sender, body: &[u8], enrich: Option<(&Enrichers, &[EnricherSetting])>) -> Result<Ingested, infr_server::store::StoreError> {
    otlp_http::ingest_with(store, who, Signal::Logs, body, otlp::decode(Signal::Logs, body).unwrap(), now(), enrich).await
}

fn e_sender(tenant: &str) -> Sender {
    Sender { tenant: tenant.into(), name: "e-web".into(), id: Id128(0xE001), scope: String::new(), project: Some("e".into()) }
}

#[tokio::test]
async fn additions_stop_at_their_budget() {
    let tenant = "t-budget";
    let store = MemoryStore::default();
    let city = "c".repeat(120);
    let place = Place { city: city.clone(), ..london() };
    let enrichers = Enrichers::new(Some(Arc::new(TableGeo::new(vec![(ip(GEO_V4), place)]))));
    let geo_only = vec![EnricherSetting { kind: Geo, fields: vec!["attr.client_ip".into()] }];
    ingest(&store, &e_sender(tenant), &lines_of(100_000, &[("client_ip", GEO_V4)]), Some((&enrichers, &geo_only))).await.unwrap();
    let lines = stored_logs(&store, tenant).await;
    assert_eq!(lines.len(), 100_000);
    let size = |attrs: &BTreeMap<String, String>| attrs.iter().filter(|(k, _)| k.starts_with("geo.")).map(|(k, v)| k.len() + v.len()).sum::<usize>();
    let placed: Vec<&LogRow> = lines.iter().filter(|l| l.attrs.contains_key("geo.city_name")).collect();
    let total: usize = placed.iter().map(|l| size(&l.attrs)).sum();
    assert!(total <= 8 << 20 && total + size(&placed[0].attrs) > 8 << 20, "the additions stop at 8 MiB: {total} bytes in {} lines", placed.len());
    assert!(placed.iter().all(|l| l.attrs["geo.city_name"] == city && l.attrs.len() == 7), "a placed line has all six keys");
    let first_unplaced = lines.iter().position(|l| !l.attrs.contains_key("geo.city_name")).unwrap();
    assert_eq!(first_unplaced, placed.len(), "the lines past the budget are the last ones");
    assert!(lines[first_unplaced..].iter().all(|l| l.attrs == map(&[("client_ip", GEO_V4)])), "past it, a line keeps its own attributes alone");
    let over = (100_000 - placed.len()) as u64;
    assert!(over > 0);
    assert_eq!(store.enrich_counts(tenant).await.unwrap(), tally(&[(Geo, Outcome::Added, placed.len() as u64), (Geo, Outcome::OverBudget, over)]));
}

#[tokio::test]
async fn each_enricher_reads_the_row_as_it_was_sent_in_either_order() {
    let enrichers = Enrichers::new(Some(spy()));
    let geo = EnricherSetting { kind: Geo, fields: vec!["attr.client_ip".into()] };
    // User agent reads geo.city_name first: a key the line was not sent with, but geo adds.
    let agent = EnricherSetting { kind: UserAgent, fields: vec!["attr.geo.city_name".into(), "attr.user_agent".into()] };
    for (n, order) in [[geo.clone(), agent.clone()], [agent, geo]].iter().enumerate() {
        let tenant = format!("t-order-{n}");
        let store = MemoryStore::default();
        ingest(&store, &e_sender(&tenant), &lines_of(1, &[("client_ip", GEO_V4), ("user_agent", CHROME)]), Some((&enrichers, order.as_slice()))).await.unwrap();
        let line = &stored_logs(&store, &tenant).await[0];
        let read = |k: &str| line.attrs.get(k).map(String::as_str);
        assert_eq!((read("geo.city_name"), read("user_agent.name")), (Some("London"), Some("Chrome")), "order {n}: {:?}", line.attrs);
        assert_eq!(store.enrich_counts(&tenant).await.unwrap(), tally(&[(Geo, Outcome::Added, 1), (UserAgent, Outcome::Added, 1)]), "order {n}");
    }
}

#[tokio::test]
async fn many_fallback_fields_are_bounded() {
    let tenant = "t-fields";
    let store = MemoryStore::default();
    let geo = spy();
    let enrichers = Enrichers::new(Some(geo.clone()));
    let four = vec![EnricherSetting { kind: Geo, fields: vec!["attr.client_ip".into(), "attr.client.address".into(), "resource.client_ip".into(), "attr.x_forwarded_for".into()] }];
    // Each line has a field, but not one the setting reads, and one it reads that is empty.
    ingest(&store, &e_sender(tenant), &lines_of(100_000, &[("other_ip", GEO_V4), ("client_ip", "")]), Some((&enrichers, &four))).await.unwrap();
    let lines = stored_logs(&store, tenant).await;
    assert_eq!(lines.len(), 100_000);
    assert!(lines.iter().all(|l| l.attrs.len() == 2), "nothing is added");
    assert!(geo.asked().is_empty());
    assert_eq!(store.enrich_counts(tenant).await.unwrap(), tally(&[(Geo, Outcome::NoField, 100_000)]));
    let five = project_e(&["attr.a", "attr.b", "attr.c", "attr.d", "attr.e"]);
    let problems = infr_server::schema::Schemas::embedded().check_project(&five).unwrap_err();
    assert!(problems.iter().any(|p| p.at == "/enrichers/0/fields"), "a fifth field is refused at its setting: {problems:?}");
    assert!(infr_server::schema::Schemas::embedded().check_project(&project_e(&["attr.a", "attr.b", "attr.c", "attr.d"])).is_ok());
}

#[test]
fn user_agents_are_named() {
    let parser = UserAgentEnricher::new();
    assert_eq!(parser.kind(), UserAgent);
    assert_eq!(parser.keys(), ["user_agent.name", "user_agent.version", "user_agent.os.name", "user_agent.device.type"]);
    // When woothee cannot identify a field, its value is empty.
    let table = [
        (CHROME, "Chrome", "120.0.0.0", "Windows 10", "pc"),
        ("Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0", "Firefox", "121.0", "Linux", "pc"),
        ("Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1", "Safari", "17.2", "iPhone", "smartphone"),
        ("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)", "Googlebot", "", "", "crawler"),
    ];
    for (agent, name, version, os, device) in table {
        let named = parser.add(agent).unwrap_or_else(|o| panic!("{agent}: {o:?}"));
        assert_eq!(named, vec![("user_agent.name", name.to_string()), ("user_agent.version", version.to_string()), ("user_agent.os.name", os.to_string()), ("user_agent.device.type", device.to_string())], "{agent}");
    }
    assert_eq!(parser.add("zq9 qq"), Err(Outcome::NotFound), "an agent woothee cannot name");
}

fn test_database() -> std::path::PathBuf {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/lab-cache/GeoIP2-City-Test.mmdb");
    assert!(path.exists(), "{} is missing: run lab/server/geo-db.sh test", path.display());
    path
}

#[test]
fn places_in_each_database() {
    let test = Mmdb::open(&test_database()).expect("the test database opens");
    let city = |db: &Mmdb, at: &str| db.place(ip(at)).map(|p| (p.country, p.city));
    let pair = |c: &str, n: &str| Some((c.to_string(), n.to_string()));
    assert_eq!(city(&test, GEO_V4), pair("GB", "London"));
    assert_eq!(city(&test, "216.160.83.56"), pair("US", "Milton"));
    assert_eq!(city(&test, "89.160.20.112"), pair("SE", "Linköping"));
    assert_eq!(city(&test, "2.125.160.216"), pair("GB", "Boxford"));
    assert_eq!(test.place(ip("192.0.2.14")), None, "the test database has no record for 192.0.2.14");
    let london = test.place(ip(GEO_V4)).unwrap();
    assert_eq!((london.continent_code.as_str(), london.region.as_str(), london.lat.is_some(), london.lon.is_some()), ("EU", "England", true, true));
    let about = test.about();
    assert_eq!((about.kind.as_str(), &about.credit), ("GeoIP2-City", &None));
    assert!(about.file.ends_with("GeoIP2-City-Test.mmdb") && about.built.len() == 10, "{about:?}");
    let missing = Mmdb::open(std::path::Path::new("/nonexistent/geo.mmdb")).err().expect("a path that does not open is refused");
    assert!(missing.contains("/nonexistent/geo.mmdb"), "it names the path: {missing}");

    let Ok(path) = std::env::var("INFR_GEO_DB") else {
        eprintln!("SKIPPED: DB-IP's part: INFR_GEO_DB is not set. Run lab/server/geo-db.sh dbip and set it to the file it names");
        return;
    };
    // Cargo runs a test in its crate's directory; a relative path is the repository's.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(path);
    let dbip = Mmdb::open(&path).unwrap_or_else(|e| panic!("DB-IP's database opens: {e}"));
    assert_eq!(dbip.place(ip("8.8.8.8")).map(|p| p.country), Some("US".to_string()), "8.8.8.8's country in DB-IP Lite, as docs/credits.md records it");
    let about = dbip.about();
    assert_eq!(about.kind, "DBIP-City-Lite");
    assert_eq!(about.credit, Some(Credit { text: "IP Geolocation by DB-IP".into(), link: "https://db-ip.com".into() }), "DB-IP's notice, word for word");
}

#[test]
fn a_database_written_over_in_place_is_still_the_one_opened() {
    // An operator refreshes the file by writing into it, not by renaming a new one over it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("geo.mmdb");
    std::fs::copy(test_database(), &path).unwrap();
    let db = Mmdb::open(&path).expect("the copy opens");
    let len = std::fs::metadata(&path).unwrap().len();
    std::fs::write(&path, vec![0u8; len as usize]).unwrap();
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(0).unwrap();
    assert_eq!(db.place(ip(GEO_V4)).map(|p| p.city), Some("London".to_string()), "the server reads the database it opened, whatever is written to its file after");
}

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue { key: k.into(), value: Some(AnyValue { value: Some(Any::StringValue(v.into())) }), ..Default::default() }
}

/// One server span of `web`, now, with these attributes.
fn span_request(attrs: &[(&str, &str)]) -> Vec<u8> {
    let t = now();
    let span = Span { trace_id: vec![7; 16], span_id: vec![1; 8], name: "GET /".into(), kind: 2, start_time_unix_nano: t - 2_000_000, end_time_unix_nano: t - 1_000_000, attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(), ..Default::default() };
    ExportTraceServiceRequest { resource_spans: vec![ResourceSpans { resource: common::resource_of(&[("service.name", "web")]), scope_spans: vec![ScopeSpans { spans: vec![span], ..Default::default() }], ..Default::default() }] }.encode_to_vec()
}

#[tokio::test]
async fn only_a_projects_lines_and_spans_and_never_points() {
    let tenant = "t-only";
    let geo = spy();
    let enrichers = Arc::new(Enrichers::new(Some(geo.clone())));
    let (store, _api, token) = with_e(tenant, &enrichers).await;
    let otlp = otlp_http::router_with(store.clone(), enrichers.clone());
    // A span's fields are read through the fallbacks.
    assert_eq!(post(&otlp, "/v1/traces", &token, span_request(&[("client.address", GEO_V4), ("user_agent.original", CHROME)]), false).await.0, StatusCode::OK);
    let k = store.published(tenant).await.unwrap();
    let AppRows::Spans(spans) = store.read_app(tenant, Stream::AppSpans, k, 0, u64::MAX).await.unwrap() else { panic!("spans") };
    assert_eq!((spans[0].attrs["geo.country.iso_code"].as_str(), spans[0].attrs["user_agent.name"].as_str()), ("GB", "Chrome"), "{:?}", spans[0].attrs);
    // A sender of no project: nothing is added.
    let loose = token_of(&*store, tenant, "loose", 0xE002, None).await;
    assert_eq!(post(&otlp, "/v1/logs", &loose, lines_of(1, &[("client_ip", GEO_V4), ("user_agent", CHROME)]), false).await.0, StatusCode::OK);
    assert_eq!(stored_logs(&*store, tenant).await[0].attrs, map(&[("client_ip", GEO_V4), ("user_agent", CHROME)]));
    // A metrics request of the project's sender: its project is not read, and no label is added.
    let (docs, asked) = (store.docs_read(), geo.asked().len());
    let points = common::counter_request(&[("service.name", "web")], "requests_total", &[("client_ip", GEO_V4), ("user_agent", CHROME)], now() - 10_000_000, &[(now() - 1_000_000, 1.0)]);
    assert_eq!(post(&otlp, "/v1/metrics", &token, points, false).await.0, StatusCode::OK);
    assert_eq!((store.docs_read(), geo.asked().len()), (docs, asked), "a metrics request reads no project and looks nothing up");
    let k = store.published(tenant).await.unwrap();
    let AppRows::Points(points) = store.read_app(tenant, Stream::AppPoints, k, 0, u64::MAX).await.unwrap() else { panic!("points") };
    assert_eq!(points[0].labels, map(&[("client_ip", GEO_V4), ("user_agent", CHROME)]));
    // A logs request of the project's sender reads it.
    assert_eq!(post(&otlp, "/v1/logs", &token, lines_of(1, &[("client_ip", GEO_V4)]), false).await.0, StatusCode::OK);
    assert!(store.docs_read() > docs);
}

#[tokio::test]
async fn counts_follow_the_insert_to_its_end() {
    let tenant = "t-counts";
    let store = MemoryStore::default();
    let enrichers = Enrichers::new(Some(spy()));
    let set = settings();
    let enrich = Some((&enrichers, set.as_slice()));
    let who = e_sender(tenant);
    let geo_added = async |n: u64| assert_eq!(store.enrich_counts(tenant).await.unwrap().0.get(&(Geo, Outcome::Added)).copied().unwrap_or(0), n);

    // Stored, and the acknowledgment lost: settled when it is sent again, answered as the first, counted once.
    let body = lines_of(2, &[("client_ip", GEO_V4)]);
    store.fail_next(Fault::Acknowledge);
    assert!(ingest(&store, &who, &body, enrich).await.is_err());
    geo_added(0).await;
    let again = ingest(&store, &who, &body, enrich).await.unwrap();
    assert_eq!(again, Ingested { rejected: 0, why: String::new() });
    assert_eq!(stored_logs(&store, tenant).await.len(), 2, "settled and published");
    geo_added(2).await;

    // Half stored: void, and counted nothing; the retry counts once.
    let body = lines_of(4, &[("client_ip", GEO_V4)]);
    store.fail_next(Fault::AppPartial);
    assert!(ingest(&store, &who, &body, enrich).await.is_err());
    geo_added(2).await;
    ingest(&store, &who, &body, enrich).await.unwrap();
    assert_eq!(stored_logs(&store, tenant).await.len(), 6);
    geo_added(6).await;

    // A replay counts nothing.
    ingest(&store, &who, &body, enrich).await.unwrap();
    geo_added(6).await;

    // An expired row counts nothing: of two lines, one past retention.
    let t = now();
    let old = t - 15 * 86_400 * 1_000_000_000;
    let mixed = lines_request(&[("service.name", "web")], &[(old, vec![("client_ip", GEO_V4)]), (t - 1_000, vec![("client_ip", GEO_V4)])]);
    let ingested = ingest(&store, &who, &mixed, enrich).await.unwrap();
    assert_eq!(ingested.rejected, 1, "{}", ingested.why);
    geo_added(7).await;

    // One line with geo added and its own browser: one to each.
    let before = store.enrich_counts(tenant).await.unwrap();
    ingest(&store, &who, &lines_of(1, &[("client_ip", GEO_V4), ("user_agent", CHROME), ("user_agent.name", "Mine")]), enrich).await.unwrap();
    let after = store.enrich_counts(tenant).await.unwrap();
    let grew = |k: EnricherKind, o: Outcome| after.0.get(&(k, o)).copied().unwrap_or(0) - before.0.get(&(k, o)).copied().unwrap_or(0);
    assert_eq!((grew(Geo, Outcome::Added), grew(UserAgent, Outcome::KeptOwn)), (1, 1));
    assert_eq!(after.0.values().sum::<u64>() - before.0.values().sum::<u64>(), 2, "one outcome for each enricher of the line");
}

#[tokio::test]
async fn sql_counts_follow_the_insert_to_its_end() {
    let Some(store) = common::sql_store().await else { return };
    let tenant = format!("enrich-{}", infr_server::store::query_id());
    let who = e_sender(&tenant);
    let enrichers = Enrichers::new(Some(spy()));
    let set = settings();
    let enrich = Some((&enrichers, set.as_slice()));
    let pending = tally(&[(Geo, Outcome::Added, 3)]);
    let intent = |seq: u64, rows: u64| infr_server::store::Intent { query_id: infr_server::store::query_id(), stream: Stream::AppLogs, producer: who.id, epoch: who.id, first_seq: seq, last_seq: seq, rows };
    let receipt = async |body: &[u8]| store.app_receipt(&tenant, who.id, Stream::AppLogs, &otlp::digest(Signal::Logs, body), 0, "", now(), 1, None).await.unwrap();

    // Reserved and never inserted: settled as void, nothing counted; the retry counts its own.
    let body = lines_of(3, &[("client_ip", GEO_V4)]);
    let r = receipt(&body).await;
    store.reserve_app(&tenant, &intent(r.seq, 3), &pending).await.unwrap();
    ingest(&store, &who, &body, enrich).await.unwrap();
    assert_eq!(store.enrich_counts(&tenant).await.unwrap(), tally(&[(Geo, Outcome::Added, 3), (UserAgent, Outcome::NoField, 3)]), "the void reservation's outcomes are not counted");

    // Inserted, and killed before the acknowledgment: settled as stored and counted once, by its
    // own reservation, which holds what its enriched rows came to.
    let body = lines_of(3, &[("client_ip", GEO_V6)]);
    let r = receipt(&body).await;
    let i = intent(r.seq, 3);
    let mut rows = otlp::decode(Signal::Logs, &body).unwrap().rows;
    let theirs = enrichers.apply(&set, &mut rows);
    assert_eq!(theirs, tally(&[(Geo, Outcome::Added, 3), (UserAgent, Outcome::NoField, 3)]));
    let k = store.reserve_app(&tenant, &i, &theirs).await.unwrap();
    store.insert_app(&tenant, &i.query_id, &who, r.seq, k, now(), &rows).await.unwrap();
    assert_eq!(store.enrich_counts(&tenant).await.unwrap().0[&(Geo, Outcome::Added)], 3, "not counted before it is final");
    ingest(&store, &who, &body, enrich).await.unwrap();
    assert_eq!(store.enrich_counts(&tenant).await.unwrap(), tally(&[(Geo, Outcome::Added, 6), (UserAgent, Outcome::NoField, 6)]), "settled: its reservation's outcomes, once; the retry stores nothing and counts nothing");
    assert_eq!(stored_logs(&store, &tenant).await.len(), 6);
    counts_are_the_rows(&store, &tenant).await;
}

#[tokio::test]
async fn sql_an_acknowledgment_dropped_inside_is_undone_whole() {
    let Some(store) = common::sql_store().await else { return };
    let tenant = format!("enrich-{}", infr_server::store::query_id());
    let who = e_sender(&tenant);
    let enrichers = Enrichers::new(Some(spy()));
    let set = settings();
    let enrich = Some((&enrichers, set.as_slice()));
    // Stored, then dropped inside its acknowledgment: its journal's row deleted, its outcomes not
    // yet counted, the log not yet published.
    let body = lines_of(3, &[("client_ip", GEO_V4)]);
    let pause = infr_server::store_sql::Pause::new();
    store.pause_acknowledgments(Some(pause.clone()));
    tokio::select! {
        done = ingest(&store, &who, &body, enrich) => panic!("held inside its acknowledgment, not answered: {done:?}"),
        () = pause.reached() => {}
    }
    store.pause_acknowledgments(None);
    // The retry finds the insert still open, and makes it final as stored: counted once.
    ingest(&store, &who, &body, enrich).await.unwrap();
    // And a request after it, so that the log is published past both whatever happened.
    ingest(&store, &who, &lines_of(1, &[("client_ip", GEO_V4)]), enrich).await.unwrap();
    assert_eq!(stored_logs(&store, &tenant).await.len(), 4, "both stored and published");
    assert_eq!(store.enrich_counts(&tenant).await.unwrap(), tally(&[(Geo, Outcome::Added, 4), (UserAgent, Outcome::NoField, 4)]), "the dropped insert's outcomes are counted, once");
    counts_are_the_rows(&store, &tenant).await;
}

/// The counts say what the stored rows show: one outcome of each enricher for each row, geo's
/// `added` exactly where a row carries a place, and the browser's `no_field` where it has no agent.
async fn counts_are_the_rows<S: Store>(store: &S, tenant: &str) {
    let rows = stored_logs(store, tenant).await;
    let counts = store.enrich_counts(tenant).await.unwrap();
    let n = |kind: EnricherKind, outcome: Outcome| counts.0.get(&(kind, outcome)).copied().unwrap_or(0);
    let of_kind = |kind: EnricherKind| counts.0.iter().filter(|((k, _), _)| *k == kind).map(|(_, n)| n).sum::<u64>();
    let placed = rows.iter().filter(|r| r.attrs.contains_key("geo.country.iso_code")).count() as u64;
    let agentless = rows.iter().filter(|r| !r.attrs.contains_key("user_agent")).count() as u64;
    assert_eq!((n(Geo, Outcome::Added), n(UserAgent, Outcome::NoField)), (placed, agentless), "places added and agents missing, as counted and as stored: {counts:?}");
    assert_eq!((of_kind(Geo), of_kind(UserAgent)), (rows.len() as u64, rows.len() as u64), "one outcome of each enricher for each of {} rows stored: {counts:?}", rows.len());
}

#[tokio::test]
async fn a_retry_is_the_same_request_under_any_encoding() {
    let tenant = "t-encoding";
    let enrichers = Arc::new(Enrichers::new(Some(spy())));
    let (store, api, token) = with_e(tenant, &enrichers).await;
    let otlp = otlp_http::router_with(store.clone(), enrichers.clone());
    let body = lines_of(2, &[("client_ip", GEO_V4), ("other_ip", GEO_V6)]);
    let (status, _, first) = post(&otlp, "/v1/logs", &token, body.clone(), false).await;
    assert_eq!(status, StatusCode::OK);
    // The settings change: geo now reads other_ip.
    let changed = ask(&api, "PUT", "/v1/projects/e", &[BEARER, ("if-match", "\"1\"")], project_e(&["attr.other_ip"])).await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text);
    let (status, _, second) = post(&otlp, "/v1/logs", &token, body, true).await;
    assert_eq!((status, second), (StatusCode::OK, first), "answered as the first");
    let lines = stored_logs(&*store, tenant).await;
    assert_eq!(lines.len(), 2, "one request stored");
    assert!(lines.iter().all(|l| l.attrs["geo.country.iso_code"] == "GB"), "the lines keep the first enrichment");
    assert_eq!(store.enrich_counts(tenant).await.unwrap(), tally(&[(Geo, Outcome::Added, 2), (UserAgent, Outcome::NoField, 2)]));
}

#[tokio::test]
async fn a_source_seen_through_two_projects_carries_what_its_own_project_added() {
    let tenant = "t-two";
    let enrichers = Arc::new(Enrichers::new(Some(spy())));
    let store = Arc::new(MemoryStore::default());
    let api = infr_server::api::router_with(store.clone(), tenant.into(), "t".into(), infr_server::api::Setup { enrichers: enrichers.clone(), ..Default::default() });
    // f's own source, which g takes from any sender; each project reads other fields.
    make_project(&api, r#"{ "schema": "infrensic.project/1", "name": "f", "title": "F", "parts": [{ "id": "web", "source": { "service.name": "shared-web" } }], "landing": "overview",
        "enrichers": [{ "kind": "geo", "fields": ["attr.client_ip"] }] }"#).await;
    make_project(&api, r#"{ "schema": "infrensic.project/1", "name": "g", "title": "G", "parts": [{ "id": "seen", "source": { "service.name": "shared-web" }, "from_any_sender": true }], "landing": "overview",
        "enrichers": [{ "kind": "geo", "fields": ["attr.other_ip"] }, { "kind": "user-agent", "fields": ["attr.user_agent"] }] }"#).await;
    let token = token_of(&*store, tenant, "f-web", 0xF001, Some("f")).await;
    let t = now();
    let body = lines_request(&[("service.name", "shared-web")], &[(t - 1_000_000, vec![("client_ip", GEO_V4), ("other_ip", GEO_V6), ("user_agent", CHROME)])]);
    assert_eq!(post(&otlp_http::router_with(store.clone(), enrichers.clone()), "/v1/logs", &token, body, false).await.0, StatusCode::OK);
    let seen = ask(&api, "GET", &format!("/v1/app/logs?from={}&to={}&project=g&part=seen", t - 60_000_000_000, t + 1_000_000_000), &[BEARER], "").await;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.text);
    let lines = seen.json()["lines"].as_array().unwrap().clone();
    assert_eq!(lines.len(), 1, "{}", seen.text);
    let attrs = &lines[0]["attrs"];
    assert_eq!((attrs["geo.country.iso_code"].as_str(), attrs["geo.city_name"].as_str()), (Some("GB"), Some("London")), "f's place, from client_ip: {attrs}");
    assert!(attrs.as_object().unwrap().keys().all(|k| !k.starts_with("user_agent.")), "nothing of g's enrichers: {attrs}");
}

#[tokio::test]
async fn a_store_failure_says_plain_words() {
    let tenant = "t-failure";
    let enrichers = Arc::new(Enrichers::new(Some(spy())));
    let (store, _api, token) = with_e(tenant, &enrichers).await;
    store.fail_next(Fault::Insert);
    let (status, retry, body) = post(&otlp_http::router_with(store.clone(), enrichers), "/v1/logs", &token, lines_of(1, &[("client_ip", GEO_V4)]), false).await;
    assert_eq!((status, retry.as_deref()), (StatusCode::SERVICE_UNAVAILABLE, Some("5")));
    assert_eq!(String::from_utf8(body).unwrap(), "not stored now, send it again", "the store's reason is for the log alone");
}

#[tokio::test]
async fn a_server_without_a_database_still_names_browsers() {
    let tenant = "t-nodb";
    let enrichers = Arc::new(Enrichers::new(None));
    let (store, api, token) = with_e(tenant, &enrichers).await;
    let about = ask(&api, "GET", "/v1/enrichers", &[BEARER], "").await;
    assert_eq!(about.status, StatusCode::OK, "{}", about.text);
    assert_eq!(about.json()["geo"], serde_json::Value::Null, "{}", about.text);
    let otlp = otlp_http::router_with(store.clone(), enrichers.clone());
    assert_eq!(post(&otlp, "/v1/logs", &token, lines_of(1, &[("client_ip", GEO_V4), ("user_agent", CHROME)]), false).await.0, StatusCode::OK);
    let line = &stored_logs(&*store, tenant).await[0];
    assert_eq!(line.attrs.get("user_agent.name").map(String::as_str), Some("Chrome"));
    assert!(line.attrs.keys().all(|k| !k.starts_with("geo.")), "{:?}", line.attrs);
    assert_eq!(store.enrich_counts(tenant).await.unwrap(), tally(&[(Geo, Outcome::NoDatabase, 1), (UserAgent, Outcome::Added, 1)]));
    let about = ask(&api, "GET", "/v1/enrichers", &[BEARER], "").await.json();
    assert_eq!(about["user_agent"]["rows"], serde_json::json!({ "added": 1 }), "{about}");
}
