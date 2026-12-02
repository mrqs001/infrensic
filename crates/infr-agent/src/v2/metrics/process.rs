//! Each process the last scan found: CPU, resident memory, threads and open files. A process is
//! named by its full key, so a PID used again by another is another subject.

use std::collections::BTreeMap;

use infr_model::v2::{ProcessState, Samples, Subject};

use super::{Roots, Verdict, is_gone, samples, small};

/// Counting a process's open files stops here: a process with more is said to have this many.
const MAX_FILES: usize = 1 << 20;

pub fn read(roots: &Roots, processes: &[ProcessState]) -> (Vec<Samples>, Verdict) {
    let mut verdict = Verdict::whole();
    let mut out = Vec::new();
    let tps = roots.ticks_per_second.max(1) as f64;
    for p in processes {
        let dir = roots.proc.join(p.key.pid.to_string());
        let text = match small(&dir.join("stat")) {
            Ok(t) => t,
            Err(e) if is_gone(&e) => {
                verdict.gone += 1;
                continue;
            }
            Err(e) => {
                verdict.miss(format!("PID {}: {e}", p.key.pid));
                continue;
            }
        };
        // The command name can hold anything; the fields start after its last parenthesis.
        let Some(close) = text.rfind(')') else {
            verdict.miss(format!("PID {}: its stat cannot be read", p.key.pid));
            continue;
        };
        let f: Vec<&str> = text[close + 1..].split_whitespace().collect();
        // Field n of proc(5) is f[n - 3].
        let field = |n: usize| f.get(n - 3).and_then(|x| x.parse::<u64>().ok());
        // Another process has this PID now: the one listed is gone.
        if field(22) != Some(p.key.start_ticks) {
            verdict.gone += 1;
            continue;
        }
        let (Some(utime), Some(stime), Some(threads), Some(rss)) =
            (field(14), field(15), field(20), field(24))
        else {
            verdict.miss(format!("PID {}: its stat cannot be read", p.key.pid));
            continue;
        };
        let mut values: BTreeMap<String, f64> = [
            ("cpu_seconds", (utime + stime) as f64 / tps),
            ("cpu_user_seconds", utime as f64 / tps),
            ("cpu_system_seconds", stime as f64 / tps),
            ("threads", threads as f64),
            ("memory_rss_bytes", (rss * roots.page_size) as f64),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        match std::fs::read_dir(dir.join("fd")) {
            Ok(entries) => {
                values.insert("open_files".into(), entries.take(MAX_FILES).count() as f64);
            }
            Err(e) if is_gone(&e) => {
                verdict.gone += 1;
                continue;
            }
            Err(e) => verdict.miss(format!("PID {} open files: {e}", p.key.pid)),
        }
        out.push(samples(Subject::Process { key: p.key.clone() }, values));
    }
    (out, verdict)
}
