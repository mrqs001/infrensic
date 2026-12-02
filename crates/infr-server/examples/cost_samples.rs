//! Samples for the cost gate: what an agent reading metrics every 15 s would have written on
//! each host `infr-server load --hosts N --plays P` makes from a recorded file, with the same
//! producers, runs and boot, over the same time. Its subjects are the recording's own: the
//! processes alive at its first scan and each one's cgroup and the unit above it, with the host, five disks, five
//! mounts and twenty interfaces. Values climb steadily, as counters do.
//!
//! usage: cargo run -p infr-server --example cost_samples -- RECORDS HOSTS PLAYS OUT

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use infr_model::v2::replay::span;
use infr_model::v2::{Body, Object, ProcessKey, Record, Samples, Subject, Tick, V2};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (records, hosts, plays, out) = (&args[0], args[1].parse::<usize>().unwrap(), args[2].parse::<u64>().unwrap(), &args[3]);
    let text = std::fs::read_to_string(records).unwrap();
    let file: Vec<Record> = text.lines().filter_map(|l| Record::parse(l).ok()).collect();
    let s = span(&file);
    let first = &file[0];
    let (boot0, wall0) = (file.iter().map(|r| r.boot_ns).min().unwrap(), first.wall_ns - (first.boot_ns - file.iter().map(|r| r.boot_ns).min().unwrap()));
    // The processes alive at the recording's first scan, which is what an agent reads at any one
    // tick, and their cgroups with the unit above each.
    let first_scan = file.iter().find_map(|r| if let Body::Seen(seen) = &r.body { Some(seen.scan) } else { None }).unwrap_or(1);
    let mut processes: BTreeMap<ProcessKey, String> = BTreeMap::new();
    for r in &file {
        if let Body::Seen(seen) = &r.body
            && seen.scan == first_scan
            && let Object::Process(p) = &seen.object
        {
            processes.insert(p.key.clone(), p.cgroup.clone());
        }
    }
    let mut cgroups: BTreeSet<String> = BTreeSet::new();
    for path in processes.values() {
        let mut at = String::new();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at.push('/');
            at.push_str(part);
            if part.ends_with(".service") || part.ends_with(".scope") || part.contains("pod") {
                cgroups.insert(at.clone());
            }
        }
        if path.len() > 1 {
            cgroups.insert(path.clone());
        }
    }
    let ticks = (s.boot_ns * plays) / 15_000_000_000;
    let mut w = std::io::BufWriter::new(std::fs::File::create(out).unwrap());
    let mut lines = 0u64;
    for i in 0..hosts {
        let (producer, epoch) = (infr_server::load::producer(i), infr_server::load::epoch(i, 0, false));
        let mut seq = 0;
        for t in 0..ticks {
            let at = t * 15_000_000_000;
            let secs = at as f64 / 1e9;
            let mut line = |body: Body| {
                let r = Record { v: V2, producer, epoch, seq, boot_id: first.boot_id.clone(), boot_ns: boot0 + at, wall_ns: wall0 + at, body };
                serde_json::to_writer(&mut w, &r).unwrap();
                w.write_all(b"\n").unwrap();
                seq += 1;
            };
            let values = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>();
            for (n, (key, _)) in processes.iter().enumerate() {
                let share = 0.01 * (n % 7) as f64;
                line(Body::Samples(Samples { subject: Subject::Process { key: key.clone() }, values: values(&[("cpu_seconds", share * secs), ("cpu_user_seconds", share * 0.8 * secs), ("cpu_system_seconds", share * 0.2 * secs), ("threads", 4.0), ("memory_rss_bytes", 5e7 + n as f64 * 1e6), ("open_files", 20.0)]) }));
            }
            for (n, path) in cgroups.iter().enumerate() {
                let share = 0.02 * (n % 5) as f64;
                line(Body::Samples(Samples { subject: Subject::Cgroup { path: path.clone(), inode: 1000 + n as u64 }, values: values(&[("cpu_seconds", share * secs), ("cpu_user_seconds", share * 0.8 * secs), ("cpu_system_seconds", share * 0.2 * secs), ("cpu_periods", 0.0), ("cpu_throttled_periods", 0.0), ("cpu_throttled_seconds", 0.0), ("memory_bytes", 2e8), ("memory_working_set_bytes", 1.5e8), ("memory_anon_bytes", 1e8), ("memory_file_bytes", 1e8), ("oom_kills", 0.0), ("tasks", 3.0)]) }));
            }
            let modes: Vec<(String, f64)> = ["user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal"].iter().enumerate().map(|(n, m)| (format!("cpu_{m}_seconds"), secs * [1.0, 0.0, 0.3, 6.5, 0.1, 0.0, 0.05, 0.0][n])).collect();
            let mut host: BTreeMap<String, f64> = modes.into_iter().collect();
            for (k, v) in [("cpus", 8.0), ("load1", 1.2), ("load5", 1.1), ("load15", 1.0), ("memory_total_bytes", 3.2e10), ("memory_available_bytes", 1.6e10), ("memory_free_bytes", 4e9), ("memory_buffers_bytes", 1e9), ("memory_cached_bytes", 1e10), ("swap_total_bytes", 0.0), ("swap_free_bytes", 0.0), ("pressure_cpu_some_seconds", 0.02 * secs), ("pressure_memory_some_seconds", 0.0), ("pressure_memory_full_seconds", 0.0), ("pressure_io_some_seconds", 0.01 * secs), ("pressure_io_full_seconds", 0.0), ("oom_kills", 0.0), ("file_descriptors_open", 9000.0), ("file_descriptors_max", 9.2e18), ("tcp_retransmitted_segments", secs), ("tcp_sent_segments", 400.0 * secs), ("tcp_received_errors", 0.0), ("tcp_established", 120.0)] {
                host.insert(k.to_string(), v);
            }
            line(Body::Samples(Samples { subject: Subject::Host, values: host }));
            for d in 0..5 {
                line(Body::Samples(Samples { subject: Subject::Disk { device: format!("nvme{d}n1") }, values: values(&[("reads", 10.0 * secs), ("read_bytes", 4e5 * secs), ("read_seconds", 0.01 * secs), ("writes", 30.0 * secs), ("write_bytes", 1e6 * secs), ("write_seconds", 0.02 * secs), ("in_flight", 0.0), ("io_seconds", 0.03 * secs), ("io_weighted_seconds", 0.05 * secs)]) }));
                line(Body::Samples(Samples { subject: Subject::Mount { path: format!("/srv/{d}"), device: format!("/dev/nvme{d}n1p1") }, values: values(&[("size_bytes", 1e12), ("free_bytes", 5e11), ("available_bytes", 4.5e11), ("inodes", 6e7), ("inodes_free", 5e7)]) }));
            }
            for n in 0..20 {
                line(Body::Samples(Samples { subject: Subject::Interface { name: if n == 0 { "lo".into() } else { format!("veth{n:04x}") }, index: n + 1 }, values: values(&[("rx_bytes", 1e5 * secs), ("rx_packets", 100.0 * secs), ("rx_errors", 0.0), ("rx_dropped", 0.0), ("tx_bytes", 1e5 * secs), ("tx_packets", 100.0 * secs), ("tx_errors", 0.0), ("tx_dropped", 0.0)]) }));
            }
            line(Body::Tick(Tick { id: t + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }));
        }
        lines += seq;
    }
    w.flush().unwrap();
    eprintln!("{hosts} hosts, {ticks} ticks each, {} processes and {} cgroups a host, {lines} lines", processes.len(), cgroups.len());
}
