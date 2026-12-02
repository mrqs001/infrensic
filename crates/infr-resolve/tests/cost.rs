//! How long one answer takes on an hour of thirty busy hosts. Not a gate: run it with
//! `cargo test -p infr-resolve --release --test cost -- --ignored --nocapture` and read the number.

use std::time::Instant;

use infr_resolve::testkit::*;
use infr_resolve::*;
use infr_resolve::graph;

#[test]
#[ignore]
fn one_answer_over_an_hour_of_thirty_hosts() {
    let (hosts, seconds) = (30u8, 3_600u64);
    let mut records = Vec::new();
    for n in 1..=hosts {
        let mut h = Host::new(n);
        let ip = format!("10.77.0.{n}");
        let next = format!("10.77.0.{}", n % hosts + 1);
        h.at(1.0).scan();
        // Forty services, each with a listening socket.
        for s in 0..40u32 {
            h.see(h.process(100 + s, 1, "/usr/bin/svc", &format!("/system.slice/svc{s}.service")));
            h.see(h.listener(u64::from(s), &format!("0.0.0.0:{}", 7000 + s), &[&format!("{ip}:{}", 7000 + s)], &[h.pkey(100 + s, 1)]));
        }
        let mut occurrence = 0u64;
        for t in 2..seconds {
            h.at(t as f64);
            // One connection out and one in every second, each closed a second later.
            let port = 20_000 + (t % 20_000);
            h.opened(occurrence, Some(h.pkey(100 + (t % 40) as u32, 1)), &format!("{ip}:{port}"), &format!("{next}:{}", 7000 + t % 40));
            h.accepted(occurrence + 1, Some(h.pkey(100 + (t % 40) as u32, 1)), &format!("{ip}:{}", 7000 + t % 40), &format!("10.77.0.{}:{port}", (n + hosts - 2) % hosts + 1));
            if t > 2 {
                let port = 20_000 + ((t - 1) % 20_000);
                h.closed(occurrence - 2, &format!("{ip}:{port}"), &format!("{next}:{}", 7000 + (t - 1) % 40));
                h.closed(occurrence - 1, &format!("{ip}:{}", 7000 + (t - 1) % 40), &format!("10.77.0.{}:{port}", (n + hosts - 2) % hosts + 1));
            }
            occurrence += 2;
            if t % 5 == 0 {
                h.scan();
            }
            if t % 30 == 0 {
                h.heartbeat();
            }
        }
        records.extend(h.records());
    }
    let stored = deliver(records);
    let started = Instant::now();
    let g = graph(&Evidence { records: &stored, associations: &[] }, T0 + (seconds - 10) * S, u64::MAX, &Rules::default());
    let took = started.elapsed();
    let connections: u32 = g.edges.iter().map(|e| e.connections).sum();
    println!("{} records, {} workloads, {} edges, {} connections in the window: {:?}", stored.len(), g.workloads.len(), g.edges.len(), connections, took);
    assert!(g.edges.iter().all(|e| e.basis == ServerBasis::Accepted), "every connection has both ends observed");
}
