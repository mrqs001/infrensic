//! Enrichers: facts added to a project's log lines and spans as they arrive, inside ingest,
//! after expired rows are dropped and before the insert.
//!
//! Two are registered: geo, from a client address to its place, and user agent, from the
//! header to its browser, system and device. Each reads the first of its setting's fields that
//! a row was sent with and is not empty, and gives one outcome for each row. It adds all its keys to a
//! row, or none: a value it cannot tell is added empty, as a missing key reads. A row that has
//! one of its keys keeps its own, an added value over 128 bytes adds nothing, and a request's
//! additions stop at 8 MiB. Nothing a row holds makes a request refused.
//!
//! The outcomes travel with the insert and are counted when it is final: see `Store::reserve_app`.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::otlp::{AppRows, Origin};
use crate::projects::{EnricherKind, EnricherSetting};

/// A request's additions, keys and values, stop here.
pub const BUDGET_BYTES: usize = 8 << 20;
/// An added value longer than this adds nothing.
pub const MAX_VALUE_BYTES: usize = 128;
/// Geo reads one address within a field's first bytes.
pub const ADDRESS_BYTES: usize = 256;
/// User agent reads this much of a field.
pub const AGENT_BYTES: usize = 512;

/// What an enricher did with one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outcome {
    Added,
    /// None of the setting's fields is on the row, or each is empty.
    NoField,
    /// A private, loopback, link-local, shared, documentation or unspecified address: never looked up.
    Private,
    /// The database has no place for the address, or woothee cannot name the agent.
    NotFound,
    /// The row has one of the enricher's keys already.
    KeptOwn,
    /// The field holds no address this reads.
    Unreadable,
    /// An added value would be over 128 bytes.
    TooLong,
    /// The request's additions reached 8 MiB.
    OverBudget,
    /// Geo, on a server given no database.
    NoDatabase,
}

impl Outcome {
    pub const ALL: [Outcome; 9] = [Outcome::Added, Outcome::NoField, Outcome::Private, Outcome::NotFound, Outcome::KeptOwn, Outcome::Unreadable, Outcome::TooLong, Outcome::OverBudget, Outcome::NoDatabase];

    pub fn name(self) -> &'static str {
        match self {
            Outcome::Added => "added",
            Outcome::NoField => "no_field",
            Outcome::Private => "private",
            Outcome::NotFound => "not_found",
            Outcome::KeptOwn => "kept_own",
            Outcome::Unreadable => "unreadable",
            Outcome::TooLong => "too_long",
            Outcome::OverBudget => "over_budget",
            Outcome::NoDatabase => "no_database",
        }
    }

    pub fn parse(text: &str) -> Option<Outcome> {
        Outcome::ALL.into_iter().find(|o| o.name() == text)
    }
}

/// How an enricher's kind is written, as the project's document writes it.
pub fn kind_name(kind: EnricherKind) -> &'static str {
    match kind {
        EnricherKind::Geo => "geo",
        EnricherKind::UserAgent => "user-agent",
    }
}

pub fn kind_parse(text: &str) -> Option<EnricherKind> {
    [EnricherKind::Geo, EnricherKind::UserAgent].into_iter().find(|k| kind_name(*k) == text)
}

/// One registered enricher: the keys it adds, and what it adds for a field's value.
pub trait Enricher: Send + Sync {
    fn kind(&self) -> EnricherKind;
    /// Every key it adds, in the order it adds them.
    fn keys(&self) -> &'static [&'static str];
    /// A value for each of its keys, or the outcome that adds nothing.
    fn add(&self, value: &str) -> Result<Vec<(&'static str, String)>, Outcome>;
}

/// At most `n` bytes of a text, cut back to a character's start.
pub fn head(text: &str, n: usize) -> &str {
    if text.len() <= n {
        return text;
    }
    let mut end = n;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The address a field holds, within its first 256 bytes: alone, with a port, in brackets, or
/// the first entry of a forwarded list. An IPv4 address in IPv6 is the IPv4 address.
pub fn address(text: &str) -> Option<IpAddr> {
    let first = head(text, ADDRESS_BYTES).split(',').next()?.trim();
    let ip = if let Some(rest) = first.strip_prefix('[') {
        let (inside, after) = rest.split_once(']')?;
        if !(after.is_empty() || after.strip_prefix(':').is_some_and(port)) {
            return None;
        }
        IpAddr::V6(inside.parse::<Ipv6Addr>().ok()?)
    } else if let Ok(ip) = first.parse::<IpAddr>() {
        ip
    } else {
        // An IPv4 address and its port: one colon only, as an IPv6 address has several.
        let (host, p) = first.split_once(':')?;
        if !port(p) {
            return None;
        }
        IpAddr::V4(host.parse::<Ipv4Addr>().ok()?)
    };
    Some(match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    })
}

fn port(text: &str) -> bool {
    !text.is_empty() && text.len() <= 5 && text.bytes().all(|b| b.is_ascii_digit())
}

/// Private, loopback, link-local, shared, documentation and unspecified addresses: never looked up.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()
                // Shared address space, for carrier-grade NAT: 100.64.0.0/10.
                || (a == 100 && (64..128).contains(&b))
                // Documentation: 192.0.2.0/24, 198.51.100.0/24 and 203.0.113.0/24.
                || matches!((a, b, c), (192, 0, 2) | (198, 51, 100) | (203, 0, 113))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback() || v6.is_unspecified()
                // Unique local, fc00::/7, and link-local, fe80::/10.
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                // Documentation: 2001:db8::/32 and 3fff::/20, the first segment and 4 bits of the second.
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x3fff && (s[1] & 0xf000) == 0)
        }
    }
}

// ---- Geo ----

/// Where an address is, as a city database says it. What it does not say is empty.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub continent_code: String,
    /// The country's ISO code.
    pub country: String,
    pub region: String,
    pub city: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}

/// A database's credit, as a page shows it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Credit {
    pub text: String,
    pub link: String,
}

/// What a geo database is: its file, its type, when it was built, and the credit its licence asks.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoAbout {
    pub file: String,
    pub kind: String,
    /// The day it was built, `YYYY-MM-DD`.
    pub built: String,
    pub credit: Option<Credit>,
}

pub trait GeoDb: Send + Sync {
    fn place(&self, ip: IpAddr) -> Option<Place>;
    fn about(&self) -> GeoAbout;
}

/// A MaxMind-format city database: MaxMind's own, or DB-IP's.
pub struct Mmdb {
    reader: maxminddb::Reader<Vec<u8>>,
    about: GeoAbout,
}

impl Mmdb {
    /// The file is read whole into the server's own memory, never mapped: a file written over in
    /// place, or cut short, leaves the database the server opened as it was.
    pub fn open(path: &Path) -> Result<Mmdb, String> {
        let reader = maxminddb::Reader::open_readfile(path).map_err(|e| format!("the geo database {} does not open: {e}", path.display()))?;
        let meta = reader.metadata();
        let kind = meta.database_type.clone();
        if !kind.contains("City") {
            return Err(format!("the geo database {} is a {kind} database, not a city database", path.display()));
        }
        let built = time::OffsetDateTime::from_unix_timestamp(meta.build_epoch as i64).map(|t| t.date().to_string()).unwrap_or_default();
        // DB-IP's licence asks for its link on every page that shows its results.
        let credit = kind.starts_with("DBIP").then(|| Credit { text: "IP Geolocation by DB-IP".into(), link: "https://db-ip.com".into() });
        Ok(Mmdb { about: GeoAbout { file: path.display().to_string(), kind, built, credit }, reader })
    }
}

impl GeoDb for Mmdb {
    fn place(&self, ip: IpAddr) -> Option<Place> {
        let city: maxminddb::geoip2::City = self.reader.lookup(ip).ok()?.decode().ok()??;
        let text = |s: Option<&str>| s.unwrap_or_default().to_string();
        let place = Place {
            continent_code: text(city.continent.code),
            country: text(city.country.iso_code),
            region: text(city.subdivisions.first().and_then(|s| s.names.english)),
            city: text(city.city.names.english),
            lat: city.location.latitude,
            lon: city.location.longitude,
        };
        // A record that names neither a country nor a point is no place.
        (!place.country.is_empty() || place.lat.is_some()).then_some(place)
    }

    fn about(&self) -> GeoAbout {
        self.about.clone()
    }
}

/// Places given by hand, for tests.
pub struct TableGeo {
    places: BTreeMap<IpAddr, Place>,
}

impl TableGeo {
    pub fn new(places: Vec<(IpAddr, Place)>) -> TableGeo {
        TableGeo { places: places.into_iter().collect() }
    }
}

impl GeoDb for TableGeo {
    fn place(&self, ip: IpAddr) -> Option<Place> {
        self.places.get(&ip).cloned()
    }

    fn about(&self) -> GeoAbout {
        GeoAbout { file: String::new(), kind: "table".into(), built: String::new(), credit: None }
    }
}

/// A table that keeps every address it is asked, in order: for tests that some never are.
pub struct SpyGeo {
    table: TableGeo,
    asked: Mutex<Vec<IpAddr>>,
}

impl SpyGeo {
    pub fn new(table: TableGeo) -> SpyGeo {
        SpyGeo { table, asked: Mutex::default() }
    }

    pub fn asked(&self) -> Vec<IpAddr> {
        self.asked.lock().unwrap().clone()
    }
}

impl GeoDb for SpyGeo {
    fn place(&self, ip: IpAddr) -> Option<Place> {
        self.asked.lock().unwrap().push(ip);
        self.table.place(ip)
    }

    fn about(&self) -> GeoAbout {
        self.table.about()
    }
}

pub struct GeoEnricher {
    db: Option<Arc<dyn GeoDb>>,
}

const GEO_KEYS: [&str; 6] = ["geo.continent_code", "geo.country.iso_code", "geo.region_name", "geo.city_name", "geo.location.lat", "geo.location.lon"];

impl Enricher for GeoEnricher {
    fn kind(&self) -> EnricherKind {
        EnricherKind::Geo
    }

    fn keys(&self) -> &'static [&'static str] {
        &GEO_KEYS
    }

    fn add(&self, value: &str) -> Result<Vec<(&'static str, String)>, Outcome> {
        let db = self.db.as_ref().ok_or(Outcome::NoDatabase)?;
        let ip = address(value).ok_or(Outcome::Unreadable)?;
        if is_private(ip) {
            return Err(Outcome::Private);
        }
        let p = db.place(ip).ok_or(Outcome::NotFound)?;
        let at = |x: Option<f64>| x.map(|x| x.to_string()).unwrap_or_default();
        Ok(GEO_KEYS.into_iter().zip([p.continent_code, p.country, p.region, p.city, at(p.lat), at(p.lon)]).collect())
    }
}

// ---- User agent ----

#[derive(Default)]
pub struct UserAgentEnricher {
    parser: woothee::parser::Parser,
}

impl UserAgentEnricher {
    pub fn new() -> UserAgentEnricher {
        UserAgentEnricher::default()
    }
}

const AGENT_KEYS: [&str; 4] = ["user_agent.name", "user_agent.version", "user_agent.os.name", "user_agent.device.type"];

impl Enricher for UserAgentEnricher {
    fn kind(&self) -> EnricherKind {
        EnricherKind::UserAgent
    }

    fn keys(&self) -> &'static [&'static str] {
        &AGENT_KEYS
    }

    fn add(&self, value: &str) -> Result<Vec<(&'static str, String)>, Outcome> {
        let named = self.parser.parse(head(value, AGENT_BYTES)).ok_or(Outcome::NotFound)?;
        // Woothee says UNKNOWN where it cannot tell: written empty, as a key the row lacks reads.
        let known = |s: &str| if s == woothee::woothee::VALUE_UNKNOWN { String::new() } else { s.to_string() };
        let (name, os, device) = (known(named.name), known(named.os), known(named.category));
        if name.is_empty() && os.is_empty() && device.is_empty() {
            return Err(Outcome::NotFound);
        }
        Ok(AGENT_KEYS.into_iter().zip([name, known(named.version), os, device]).collect())
    }
}

// ---- Both, by a project's settings ----

/// How many rows came to each outcome, by enricher.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally(pub BTreeMap<(EnricherKind, Outcome), u64>);

impl Tally {
    pub fn add(&mut self, kind: EnricherKind, outcome: Outcome, n: u64) {
        if n > 0 {
            *self.0.entry((kind, outcome)).or_default() += n;
        }
    }

    pub fn extend(&mut self, other: &Tally) {
        for (&(kind, outcome), &n) in &other.0 {
            self.add(kind, outcome, n);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// One enricher's counts, by outcome's name.
    pub fn rows(&self, kind: EnricherKind) -> Value {
        Value::Object(self.0.iter().filter(|((k, _), _)| *k == kind).map(|((_, o), n)| (o.name().to_string(), json!(n))).collect())
    }
}

/// The two registered enrichers.
pub struct Enrichers {
    geo: GeoEnricher,
    user_agent: UserAgentEnricher,
}

/// A row an enricher reads and adds to: its attributes and its resource.
fn field<'a>(attrs: &'a BTreeMap<String, String>, origin: &'a Origin, fields: &[String]) -> Option<&'a str> {
    fields.iter().find_map(|f| {
        let value = if let Some(key) = f.strip_prefix("attr.") {
            attrs.get(key)
        } else {
            f.strip_prefix("resource.").and_then(|key| origin.resource.get(key))
        };
        value.map(String::as_str).filter(|v| !v.is_empty())
    })
}

impl Enrichers {
    /// Geo with this database, or none; user agent always.
    pub fn new(geo: Option<Arc<dyn GeoDb>>) -> Enrichers {
        Enrichers { geo: GeoEnricher { db: geo }, user_agent: UserAgentEnricher::new() }
    }

    fn of(&self, kind: EnricherKind) -> &dyn Enricher {
        match kind {
            EnricherKind::Geo => &self.geo,
            EnricherKind::UserAgent => &self.user_agent,
        }
    }

    /// Adds to a request's log lines or spans what the settings ask, and says what came of each
    /// row. Metric points are never enriched. Each enricher reads a row as it was sent, and the
    /// row takes its additions once every enricher has read it: what one adds is never another's
    /// field, in either order.
    pub fn apply(&self, settings: &[EnricherSetting], rows: &mut AppRows) -> Tally {
        let mut tally = Tally::default();
        let mut left = BUDGET_BYTES;
        let mut stopped = false;
        let mut each = |attrs: &mut BTreeMap<String, String>, origin: &Origin| {
            let mut adding: Vec<(&'static str, String)> = Vec::new();
            for setting in settings {
                let enricher = self.of(setting.kind);
                let outcome = match field(attrs, origin, &setting.fields) {
                    None => Outcome::NoField,
                    Some(_) if stopped => Outcome::OverBudget,
                    Some(value) => match enricher.add(value) {
                        Err(outcome) => outcome,
                        Ok(_) if enricher.keys().iter().any(|k| attrs.contains_key(*k)) => Outcome::KeptOwn,
                        Ok(adds) if adds.iter().any(|(_, v)| v.len() > MAX_VALUE_BYTES) => Outcome::TooLong,
                        Ok(adds) => {
                            let size: usize = adds.iter().map(|(k, v)| k.len() + v.len()).sum();
                            if size > left {
                                stopped = true;
                                Outcome::OverBudget
                            } else {
                                left -= size;
                                adding.extend(adds);
                                Outcome::Added
                            }
                        }
                    },
                };
                tally.add(setting.kind, outcome, 1);
            }
            attrs.extend(adding.into_iter().map(|(k, v)| (k.to_string(), v)));
        };
        match rows {
            AppRows::Points(_) => {}
            AppRows::Logs(r) => r.iter_mut().for_each(|l| each(&mut l.attrs, &l.origin)),
            AppRows::Spans(r) => r.iter_mut().for_each(|s| each(&mut s.attrs, &s.origin)),
        }
        tally
    }

    /// What `/v1/enrichers` says of each, before its counts: geo's database, or null without one.
    pub fn about(&self) -> Value {
        let geo = self.geo.db.as_ref().map(|db| {
            let a = db.about();
            json!({ "file": a.file, "kind": a.kind, "built": a.built, "credit": a.credit })
        });
        json!({ "geo": geo, "user_agent": { "parser": "woothee", "version": WOOTHEE_VERSION } })
    }
}

/// The version of woothee this is built with, as `Cargo.toml` pins it.
const WOOTHEE_VERSION: &str = "0.13.0";
