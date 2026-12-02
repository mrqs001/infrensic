//! The host as a whole: CPU by mode, load, pressure, memory, swap, out-of-memory kills, file
//! descriptors and TCP retransmits.

use std::collections::BTreeMap;

use infr_model::v2::{Samples, Subject};

use super::{Roots, Verdict, pairs, samples, small};

const MODES: [&str; 8] = [
    "user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal",
];

pub fn read(roots: &Roots) -> (Vec<Samples>, Verdict) {
    let mut v: BTreeMap<String, f64> = BTreeMap::new();
    let mut verdict = Verdict::whole();
    let tps = roots.ticks_per_second.max(1) as f64;

    match small(&roots.proc.join("stat")) {
        Ok(text) => {
            if let Some(line) = text.lines().find(|l| l.starts_with("cpu ")) {
                for (mode, ticks) in MODES.iter().zip(line.split_whitespace().skip(1)) {
                    if let Ok(t) = ticks.parse::<u64>() {
                        v.insert(format!("cpu_{mode}_seconds"), t as f64 / tps);
                    }
                }
            }
            v.insert(
                "cpus".into(),
                text.lines()
                    .filter(|l| {
                        l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(u8::is_ascii_digit)
                    })
                    .count() as f64,
            );
        }
        Err(e) => verdict.miss(format!("/proc/stat: {e}")),
    }
    match small(&roots.proc.join("loadavg")) {
        Ok(text) => {
            for (name, value) in ["load1", "load5", "load15"]
                .iter()
                .zip(text.split_whitespace())
            {
                if let Ok(x) = value.parse::<f64>() {
                    v.insert((*name).into(), x);
                }
            }
        }
        Err(e) => verdict.miss(format!("/proc/loadavg: {e}")),
    }
    // Pressure stall information is a kernel option, and off by default on some.
    for resource in ["cpu", "memory", "io"] {
        match small(&roots.proc.join("pressure").join(resource)) {
            Ok(text) => {
                for line in text.lines() {
                    let mut it = line.split_whitespace();
                    let Some(kind @ ("some" | "full")) = it.next() else {
                        continue;
                    };
                    if let Some(total) = it
                        .find_map(|f| f.strip_prefix("total="))
                        .and_then(|t| t.parse::<u64>().ok())
                    {
                        v.insert(
                            format!("pressure_{resource}_{kind}_seconds"),
                            total as f64 / 1e6,
                        );
                    }
                }
            }
            Err(_) => {
                verdict.miss(format!(
                    "pressure stall information for {resource} (off in this kernel)"
                ));
            }
        }
    }
    match small(&roots.proc.join("meminfo")) {
        Ok(text) => {
            for (field, name) in [
                ("MemTotal", "memory_total_bytes"),
                ("MemFree", "memory_free_bytes"),
                ("MemAvailable", "memory_available_bytes"),
                ("Buffers", "memory_buffers_bytes"),
                ("Cached", "memory_cached_bytes"),
                ("SwapTotal", "swap_total_bytes"),
                ("SwapFree", "swap_free_bytes"),
            ] {
                let kb = text.lines().find_map(|l| {
                    l.strip_prefix(field)?
                        .strip_prefix(':')?
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()
                });
                if let Some(kb) = kb {
                    v.insert(name.into(), (kb * 1024) as f64);
                }
            }
        }
        Err(e) => verdict.miss(format!("/proc/meminfo: {e}")),
    }
    match small(&roots.proc.join("vmstat")) {
        // Counted since kernel 4.13.
        Ok(text) => match pairs(&text).get("oom_kill") {
            Some(n) => {
                v.insert("oom_kills".into(), *n as f64);
            }
            None => verdict.miss("out-of-memory kills (not counted by this kernel)"),
        },
        Err(e) => verdict.miss(format!("/proc/vmstat: {e}")),
    }
    match small(&roots.proc.join("sys/fs/file-nr")) {
        Ok(text) => {
            let n: Vec<u64> = text
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            if let [allocated, unused, max] = n[..] {
                v.insert(
                    "file_descriptors_open".into(),
                    allocated.saturating_sub(unused) as f64,
                );
                v.insert("file_descriptors_max".into(), max as f64);
            }
        }
        Err(e) => verdict.miss(format!("/proc/sys/fs/file-nr: {e}")),
    }
    // In the host's own network namespace, which is PID 1's.
    match small(&roots.proc.join("1/net/snmp")) {
        Ok(text) => {
            let tcp: Vec<&str> = text.lines().filter(|l| l.starts_with("Tcp:")).collect();
            if let [names, values] = tcp[..] {
                for (name, value) in names
                    .split_whitespace()
                    .zip(values.split_whitespace())
                    .skip(1)
                {
                    let out = match name {
                        "RetransSegs" => "tcp_retransmitted_segments",
                        "OutSegs" => "tcp_sent_segments",
                        "InErrs" => "tcp_received_errors",
                        "CurrEstab" => "tcp_established",
                        _ => continue,
                    };
                    if let Ok(x) = value.parse::<f64>() {
                        v.insert(out.into(), x);
                    }
                }
            }
        }
        Err(e) => verdict.miss(format!("/proc/1/net/snmp: {e}")),
    }
    (vec![samples(Subject::Host, v)], verdict)
}
