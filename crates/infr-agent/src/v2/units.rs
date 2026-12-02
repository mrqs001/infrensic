//! Socket unit files: what systemd has been told to listen on, and for which service.
//!
//! This is what the files say, not what the service manager is doing. A file that is a link is
//! not read: a masked unit is a link to `/dev/null`, and an alias is another unit's file.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;

use infr_model::SockAddr;
use infr_model::v2::{Scope, ScopeResult, SocketUnitKey, SocketUnitState};

use super::safe_dir::{ReadError, SafeDir};

const MAX_UNIT_BYTES: u64 = 64 << 10;

/// The directories systemd reads unit files from, strongest first.
pub fn default_dirs() -> Vec<PathBuf> {
    [
        "/etc/systemd/system.control",
        "/run/systemd/system.control",
        "/run/systemd/transient",
        "/run/systemd/generator.early",
        "/etc/systemd/system",
        "/run/systemd/system",
        "/run/systemd/generator",
        "/usr/local/lib/systemd/system",
        "/usr/lib/systemd/system",
        "/run/systemd/generator.late",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// A `ListenStream=` value that is a TCP address. A bare port is every address, as systemd binds it.
fn stream_address(value: &str) -> Option<SockAddr> {
    if let Ok(port) = value.parse::<u16>() {
        return Some(SockAddr { ip: IpAddr::V6(Ipv6Addr::UNSPECIFIED), port });
    }
    let a: SocketAddr = value.parse().ok()?;
    Some(SockAddr { ip: a.ip(), port: a.port() })
}

#[derive(Default)]
struct Parsed {
    listen: Vec<SockAddr>,
    service: Option<String>,
    accept: bool,
}

impl Parsed {
    fn apply(&mut self, text: &str) {
        let mut in_socket = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_socket = line == "[Socket]";
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            match key {
                _ if !in_socket => {}
                // An empty assignment clears what earlier files set.
                "ListenStream" if value.is_empty() => self.listen.clear(),
                "ListenStream" => self.listen.extend(stream_address(value)),
                "Service" => self.service = Some(value.to_string()),
                "Accept" => self.accept = matches!(value, "yes" | "true" | "1" | "on"),
                _ => {}
            }
        }
    }
}

/// Reads every socket unit in `dirs`, strongest directory first, with the drop-ins of each.
/// `max_entries` is for the whole reading, every directory and drop-in directory together.
pub fn socket_units(dirs: &[PathBuf], max_entries: usize) -> (Vec<SocketUnitState>, ScopeResult) {
    let mut reason: Option<String> = None;
    let mut left = max_entries;
    let mut list = |dir: &SafeDir, relative: &str, reason: &mut Option<String>| -> Vec<String> {
        match dir.list(relative, left) {
            Ok((names, cut)) => {
                left = left.saturating_sub(names.len());
                if cut {
                    reason.get_or_insert_with(|| format!("budget: more than {max_entries} entries"));
                }
                names
            }
            Err(_) => {
                reason.get_or_insert_with(|| "a unit directory could not be read".to_string());
                Vec::new()
            }
        }
    };
    // Unit name to the directory that holds its file, and every drop-in for it in reading order.
    let mut main: BTreeMap<String, (usize, PathBuf)> = BTreeMap::new();
    let mut drop_ins: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let opened: Vec<Option<SafeDir>> = dirs
        .iter()
        .map(|d| match SafeDir::open(d) {
            Ok(dir) => Some(dir),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    reason.get_or_insert_with(|| "a unit directory could not be opened".to_string());
                }
                None
            }
        })
        .collect();
    for (n, dir) in opened.iter().enumerate() {
        let Some(dir) = dir else { continue };
        for name in list(dir, "", &mut reason) {
            if name.ends_with(".socket") {
                main.entry(name).or_insert((n, dir.path().to_path_buf()));
            } else if let Some(unit) = name.strip_suffix(".socket.d") {
                for file in list(dir, &name, &mut reason).into_iter().filter(|f| f.ends_with(".conf")) {
                    // A drop-in of the same name in a stronger directory replaces a weaker one.
                    drop_ins.entry(format!("{unit}.socket")).or_default().entry(file).or_insert(n);
                }
            }
        }
    }
    let mut units = Vec::new();
    // A link is not read: a masked unit, or another unit's file. Anything else that cannot
    // be read is a unit this scan does not know, and the scope says so.
    let read = |dir: &SafeDir, relative: &str, reason: &mut Option<String>| match dir.read_small(relative, MAX_UNIT_BYTES) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(ReadError::NotPlain) | Err(ReadError::NotFound) => None,
        Err(_) => {
            reason.get_or_insert_with(|| "a unit file could not be read".to_string());
            None
        }
    };
    for (name, (n, dir_path)) in main {
        let Some(dir) = &opened[n] else { continue };
        let Some(text) = read(dir, &name, &mut reason) else { continue };
        let mut parsed = Parsed::default();
        parsed.apply(&text);
        for (file, n) in drop_ins.get(&name).into_iter().flatten() {
            if let Some(text) = opened[*n].as_ref().and_then(|d| read(d, &format!("{name}.d/{file}"), &mut reason)) {
                parsed.apply(&text);
            }
        }
        // A unit that listens on no TCP address has nothing to say about a TCP socket.
        if parsed.listen.is_empty() {
            continue;
        }
        units.push(SocketUnitState { key: SocketUnitKey { path: dir_path.join(&name).to_string_lossy().into_owned() }, listen: parsed.listen, service: parsed.service, accept: parsed.accept });
    }
    units.sort_by(|a, b| a.key.cmp(&b.key));
    (units, ScopeResult { scope: Scope::SocketUnits, complete: reason.is_none(), reason })
}
