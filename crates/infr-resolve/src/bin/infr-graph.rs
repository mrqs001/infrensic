//! Reads a file of version 2 records and prints or checks the resolver's answer.
//!
//! `infr-graph show FILE [--at NS]` prints the graph as JSON.
//! `infr-graph check FILE --truth TSV [--at NS]` checks it against a truth sheet, one row per
//! process: `pid<TAB>kind<TAB>namespace<TAB>name`. It exits 1 when a row's process is not a
//! member of that workload, and when the sheet is empty.
//!
//! `infr-graph edges FILE [--truth TSV] [--at NS] [--lookback-s N]` prints one line per edge:
//! client, server, connections known open in the window, connections possibly open, how the
//! server was decided, class, and whether the direction is known. With a truth sheet of
//! `client<TAB>server<TAB>basis`, where basis may be `*`, it exits 1 unless each row is exactly
//! one edge with at least one connection, and no other edge joins two parties the sheet names.
//! A party is written `unit:-:name`, `k8s:namespace:name`, `manager:address:hint`, `addr:address`.
//!
//! FILE may be several files joined by commas, one per host. `--cluster NAME` tells the
//! resolver that every producer in them is a node of one Kubernetes cluster of that name.
//!
//! FILE may instead be a server's API, `http://host:port`. The question is then put to the
//! server and the checks are made on its answer, with the API's token from `INFR_API_TOKEN`.
//! `--k K` asks it by what it held at K. With a server, `--cluster NAME` needs
//! `--producers ID,ID`: the server keeps no cluster's members of its own.
//!
//! Records are taken in file order, which is the order they were written. Without `--at`, the
//! question is asked at the start of the last scan in the file, the latest moment for which
//! every scan's verdict is in.

use std::process::ExitCode;

use infr_model::v2::Record;
use infr_resolve::{Association, Evidence, Graph, Party, Rules, Stored, WorkloadKey, WorkloadKind, graph, last_scan};

fn kind_name(kind: WorkloadKind) -> &'static str {
    match kind {
        WorkloadKind::K8s => "k8s",
        WorkloadKind::Compose => "compose",
        WorkloadKind::Container => "container",
        WorkloadKind::Unit => "unit",
        WorkloadKind::Process => "process",
        WorkloadKind::Unidentified => "unidentified",
    }
}

fn load(paths: &str) -> Result<Vec<Stored>, String> {
    let mut stored = Vec::new();
    for path in paths.split(',') {
        load_one(path, &mut stored)?;
    }
    Ok(stored)
}

fn load_one(path: &str, stored: &mut Vec<Stored>) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let mut torn = 0;
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        // A line that is not JSON at all is what a write that failed part of the way leaves.
        // The agent's gap record accounts for it, and the lines around it stand.
        if serde_json::from_str::<serde_json::Value>(line).is_err() {
            torn += 1;
            continue;
        }
        let record = Record::parse(line).map_err(|e| format!("{path}:{}: {e}", n + 1))?;
        stored.push(Stored { k: stored.len() as u64 + 1, record });
    }
    if torn > 0 {
        eprintln!("infr-graph: {torn} lines of {path} are not whole and were left out");
    }
    Ok(())
}

/// The server's answer to the same question.
fn ask_server(base: &str, at: Option<u64>, k: Option<u64>, lookback_s: Option<u64>, cluster: Option<&String>, producers: Option<&String>) -> Result<Graph, String> {
    let http: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(std::time::Duration::from_secs(300))).build().into();
    let mut request = http.get(format!("{}/v1/graph", base.trim_end_matches('/')));
    for (name, value) in [("at", at.map(|v| v.to_string())), ("k", k.map(|v| v.to_string())), ("lookback_s", lookback_s.map(|v| v.to_string())), ("cluster", cluster.cloned()), ("producers", producers.cloned())] {
        if let Some(value) = value {
            request = request.query(name, value);
        }
    }
    if let Ok(token) = std::env::var("INFR_API_TOKEN") {
        request = request.header("authorization", format!("Bearer {}", token.trim()));
    }
    let mut answer = request.call().map_err(|e| format!("{base}: {e}"))?;
    let status = answer.status().as_u16();
    let text = answer.body_mut().with_config().limit(1 << 30).read_to_string().map_err(|e| format!("{base}: {e}"))?;
    if status != 200 {
        return Err(format!("{base} answered {status}: {text}"));
    }
    let mut answer: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{base}: {e}"))?;
    eprintln!("infr-graph: {base} answered at {} by K {} from {} records in {} ms", answer["at"], answer["k"], answer["records"], answer["took_ms"]);
    serde_json::from_value(answer["graph"].take()).map_err(|e| format!("{base}: its graph is not one this reads: {e}"))
}

fn answer(file: &str, at: Option<u64>, k: Option<u64>, lookback_s: Option<u64>, cluster: Option<&String>, producers: Option<&String>) -> Result<Graph, String> {
    if file.starts_with("http://") {
        return ask_server(file, at, k, lookback_s, cluster, producers);
    }
    let stored = load(file)?;
    let at = at.or_else(|| last_scan(&stored)).ok_or_else(|| format!("{file} holds no scan"))?;
    let rules = Rules { lookback_ns: lookback_s.map_or(Rules::default().lookback_ns, |s| s * 1_000_000_000), ..Rules::default() };
    let producers: std::collections::BTreeSet<infr_model::v2::Id128> = stored.iter().map(|s| s.record.producer).collect();
    let associations: Vec<Association> = cluster.map(|name| Association { k: 0, cluster: name.clone(), producers: producers.into_iter().collect() }).into_iter().collect();
    Ok(graph(&Evidence { records: &stored, associations: &associations }, at, u64::MAX, &rules))
}

fn key_text(key: &WorkloadKey) -> String {
    format!("{}:{}:{}", kind_name(key.kind), key.namespace, key.name)
}

fn party_text(party: &Party) -> String {
    let list = |keys: &[WorkloadKey]| keys.iter().map(key_text).collect::<Vec<_>>().join(",");
    match party {
        Party::Workload(key) => key_text(key),
        Party::ManagerSocket { addr, unit_hint, .. } => format!("manager:{addr}:{}", unit_hint.as_deref().unwrap_or("-")),
        Party::Holders(keys) => format!("holders:{}", list(keys)),
        Party::Candidates(keys) => format!("candidates:{}", list(keys)),
        Party::Address(addr) => format!("addr:{addr}"),
        Party::UnknownProcess => "unknown-process".to_string(),
    }
}

/// Checks the edges against a truth sheet. Returns the rows checked and what is wrong.
fn check_edges(g: &Graph, truth: &str) -> Result<(usize, Vec<String>), String> {
    let edges: Vec<(String, String, String, u32)> = g.edges.iter().map(|e| (party_text(&e.client), party_text(&e.server), format!("{:?}", e.basis), e.connections)).collect();
    let mut wrong = Vec::new();
    let mut rows: Vec<(&str, &str)> = Vec::new();
    for (n, line) in truth.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.starts_with('#')) {
        let [client, server, basis] = line.split('\t').collect::<Vec<_>>()[..] else { return Err(format!("truth line {}: expected client, server and basis separated by tabs", n + 1)) };
        rows.push((client, server));
        // Two parties can be joined by more than one edge when their connections were decided
        // in different ways. A row with a basis is about the edge decided that way.
        let between: Vec<&(String, String, String, u32)> = edges.iter().filter(|e| e.0 == client && e.1 == server).collect();
        let found: Vec<&&(String, String, String, u32)> = between.iter().filter(|e| basis == "*" || basis == e.2).collect();
        if between.is_empty() {
            wrong.push(format!("MISS {client} -> {server}: no such edge"));
        } else if found.iter().map(|e| e.3).sum::<u32>() == 0 {
            wrong.push(format!("MISS {client} -> {server} [{basis}]: got {}", between.iter().map(|e| format!("{} connections by {}", e.3, e.2)).collect::<Vec<_>>().join(" and ")));
        }
    }
    // An edge the sheet does not have, between two parties it does name, is a connection that was not made.
    let named: std::collections::BTreeSet<&str> = rows.iter().flat_map(|(c, s)| [*c, *s]).collect();
    for e in edges.iter().filter(|e| named.contains(e.0.as_str()) && named.contains(e.1.as_str()) && !rows.contains(&(e.0.as_str(), e.1.as_str()))) {
        wrong.push(format!("EXTRA {} -> {} ({} connections by {})", e.0, e.1, e.3, e.2));
    }
    Ok((rows.len(), wrong))
}

fn check(g: &Graph, truth: &str) -> Result<(usize, Vec<String>), String> {
    let mut wrong = Vec::new();
    let mut rows = 0;
    for (n, line) in truth.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        let (pid, kind, namespace, name, start) = match fields[..] {
            [pid, kind, namespace, name] => (pid, kind, namespace, name, None),
            [pid, kind, namespace, name, start] => (pid, kind, namespace, name, Some(start.parse::<u64>().map_err(|_| format!("truth line {}: {start} is not a start time in ticks", n + 1))?)),
            _ => return Err(format!("truth line {}: expected pid, kind, namespace, name and optionally the start time in ticks, separated by tabs", n + 1)),
        };
        let pid: u32 = pid.parse().map_err(|_| format!("truth line {}: {pid} is not a PID", n + 1))?;
        rows += 1;
        // Every place the answer has a process with this PID: the workload, how sure, and which process it is.
        let found: Vec<(String, infr_resolve::Presence, u64)> =
            g.workloads.iter().flat_map(|w| w.members.iter().filter(|m| m.process.pid == pid).map(move |m| (format!("{} {} {}", kind_name(w.key.kind), w.key.namespace, w.key.name), m.presence, m.process.start_ticks))).collect();
        let expected = format!("{kind} {namespace} {name}");
        let right = matches!(&found[..], [(workload, infr_resolve::Presence::Present, ticks)] if *workload == expected && start.is_none_or(|s| s == *ticks));
        if !right {
            let got = if found.is_empty() { "no workload".to_string() } else { found.iter().map(|(w, presence, ticks)| format!("{w} ({presence:?}, started at tick {ticks})")).collect::<Vec<_>>().join(" and ") };
            wrong.push(format!("MISS pid={pid} expected [{expected}]{} got [{got}]", start.map_or(String::new(), |s| format!(" started at tick {s}"))));
        }
    }
    Ok((rows, wrong))
}

fn run(args: &[String]) -> Result<ExitCode, String> {
    let usage = "usage: infr-graph show FILE [--at NS] | infr-graph check FILE --truth TSV [--at NS] | infr-graph edges FILE [--truth TSV] [--at NS] [--lookback-s N]";
    let (Some(command), Some(file)) = (args.first(), args.get(1)) else { return Err(usage.to_string()) };
    let option = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    let at = match option("--at") {
        Some(text) => Some(text.parse::<u64>().map_err(|_| format!("--at takes nanoseconds since 1970, not {text}"))?),
        None => None,
    };
    let k = match option("--k") {
        Some(text) => Some(text.parse::<u64>().map_err(|_| format!("--k takes a place in a server's log, not {text}"))?),
        None => None,
    };
    let lookback = match option("--lookback-s") {
        Some(text) => Some(text.parse::<u64>().map_err(|_| format!("--lookback-s takes seconds, not {text}"))?),
        None => None,
    };
    let g = answer(file, at, k, lookback, option("--cluster"), option("--producers"))?;
    match command.as_str() {
        "show" => {
            println!("{}", serde_json::to_string_pretty(&g).map_err(|e| e.to_string())?);
            Ok(ExitCode::SUCCESS)
        }
        "check" => {
            let truth = option("--truth").ok_or(usage)?;
            let text = std::fs::read_to_string(truth).map_err(|e| format!("{truth}: {e}"))?;
            let (rows, wrong) = check(&g, &text)?;
            for line in &wrong {
                println!("{line}");
            }
            println!("checked {rows} rows, {} wrong, {} workloads in the answer", wrong.len(), g.workloads.len());
            Ok(if rows > 0 && wrong.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        "edges" => {
            for e in &g.edges {
                println!("{}\t{}\t{}\t{}\t{:?}\t{:?}\t{}", party_text(&e.client), party_text(&e.server), e.connections, e.possible, e.basis, e.class, if e.direction_known { "known" } else { "unknown" });
            }
            let Some(truth) = option("--truth") else { return Ok(ExitCode::SUCCESS) };
            let text = std::fs::read_to_string(truth).map_err(|e| format!("{truth}: {e}"))?;
            let (rows, wrong) = check_edges(&g, &text)?;
            for line in &wrong {
                println!("{line}");
            }
            println!("checked {rows} edges, {} wrong, {} edges in the answer", wrong.len(), g.edges.len());
            Ok(if rows > 0 && wrong.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        _ => Err(usage.to_string()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("infr-graph: {e}");
            ExitCode::from(2)
        }
    }
}
