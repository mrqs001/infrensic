//! Dependency contracts for JSON Schema diagnostics, GeoIP databases and user-agent parsing.
//! The test database comes from `lab/server/geo-db.sh test`; DB-IP's from `geo-db.sh dbip`.

use std::net::IpAddr;

use jsonschema::Draft;
use maxminddb::Reader;
use maxminddb::geoip2::City;
use serde_json::json;

#[test]
fn jsonschema_says_where_and_why() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "q": { "$ref": "#/$defs/query" } },
        "$defs": {
            "query": {
                "type": "object",
                "properties": { "kind": { "enum": ["a", "b"] } },
                "required": ["kind"],
                "if": { "properties": { "kind": { "const": "a" } } },
                "then": { "properties": { "name": { "type": "string" } } },
                "unevaluatedProperties": false
            }
        }
    });
    let validator = jsonschema::options().with_draft(Draft::Draft202012).build(&schema).expect("the schema compiles");
    assert!(validator.is_valid(&json!({ "q": { "kind": "a", "name": "x" } })), "the field the if/then adds is taken");

    let refused = json!({ "q": { "kind": "a", "extra": 1 } });
    let errors: Vec<(String, String)> = validator.iter_errors(&refused).map(|e| (e.instance_path().to_string(), e.to_string())).collect();
    assert!(errors.iter().any(|(at, why)| at == "/q" && why.contains("extra")), "an error at /q that names extra: {errors:?}");
}

fn test_database() -> std::path::PathBuf {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/lab-cache/GeoIP2-City-Test.mmdb");
    assert!(path.exists(), "{} is missing: run lab/server/geo-db.sh test", path.display());
    path
}

/// The country's ISO code and the city's English name, or None where there is no record.
fn place(reader: &Reader<Vec<u8>>, ip: &str) -> Option<(String, String)> {
    let ip: IpAddr = ip.parse().unwrap();
    let city: City = reader.lookup(ip).unwrap().decode().unwrap()?;
    Some((city.country.iso_code.unwrap_or_default().to_string(), city.city.names.english.unwrap_or_default().to_string()))
}

#[test]
fn maxminddb_reads_the_pinned_test_database() {
    let reader = Reader::open_readfile(test_database()).expect("the test database opens");
    assert_eq!(reader.metadata().database_type, "GeoIP2-City");
    let pair = |c: &str, n: &str| Some((c.to_string(), n.to_string()));
    assert_eq!(place(&reader, "81.2.69.142"), pair("GB", "London"));
    assert_eq!(place(&reader, "216.160.83.56"), pair("US", "Milton"));
    assert_eq!(place(&reader, "89.160.20.112"), pair("SE", "Linköping"));
    assert_eq!(place(&reader, "2.125.160.216"), pair("GB", "Boxford"));
    assert_eq!(place(&reader, "192.0.2.14"), None, "the test database has no record for 192.0.2.14");
}

/// Expected browser name, version, operating system and device class.
const AGENTS: [(&str, &str, &str, &str, &str); 4] = [
    ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36", "Chrome", "120.0.0.0", "Windows 10", "pc"),
    ("Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0", "Firefox", "121.0", "Linux", "pc"),
    ("Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1", "Safari", "17.2", "iPhone", "smartphone"),
    ("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)", "Googlebot", "", "", "crawler"),
];

#[test]
fn woothee_names_these_agents() {
    let parser = woothee::parser::Parser::new();
    for (agent, name, version, os, device) in AGENTS {
        let named = parser.parse(agent).unwrap_or_else(|| panic!("woothee names {agent}"));
        // woothee says UNKNOWN where it cannot tell; the table writes that as empty.
        let known = |s: &str| if s == woothee::woothee::VALUE_UNKNOWN { String::new() } else { s.to_string() };
        assert_eq!((named.name, known(named.version).as_str(), known(named.os).as_str(), named.category), (name, version, os, device), "{agent}");
    }
}

#[test]
fn dbip_lite_opens_and_names_itself() {
    let Ok(path) = std::env::var("INFR_GEO_DB") else {
        eprintln!("SKIPPED: INFR_GEO_DB is not set. Run lab/server/geo-db.sh dbip and set it to the file it names");
        return;
    };
    // Cargo runs a test in its crate's directory; a relative path is the repository's.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(path);
    let reader = Reader::open_readfile(&path).unwrap_or_else(|e| panic!("DB-IP's database at {} opens: {e}", path.display()));
    assert_eq!(reader.metadata().database_type, "DBIP-City-Lite");
    assert_eq!(place(&reader, "8.8.8.8").map(|(country, _)| country), Some("US".to_string()), "8.8.8.8's country in DB-IP Lite, as docs/credits.md records it");
}
