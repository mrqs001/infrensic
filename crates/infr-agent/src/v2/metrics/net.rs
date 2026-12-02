//! Network interfaces of the host's own namespace, from PID 1's `/proc/<pid>/net/dev`.

use std::collections::BTreeMap;

use infr_model::v2::{Samples, Subject};

use super::{Roots, Verdict, samples, small};

const FIELDS: [(usize, &str); 8] = [
    (0, "rx_bytes"),
    (1, "rx_packets"),
    (2, "rx_errors"),
    (3, "rx_dropped"),
    (8, "tx_bytes"),
    (9, "tx_packets"),
    (10, "tx_errors"),
    (11, "tx_dropped"),
];

pub fn read(roots: &Roots) -> (Vec<Samples>, Verdict) {
    let mut verdict = Verdict::whole();
    let text = match small(&roots.proc.join("1/net/dev")) {
        Ok(t) => t,
        Err(e) => {
            verdict.miss(format!("/proc/1/net/dev: {e}"));
            return (Vec::new(), verdict);
        }
    };
    let mut out = Vec::new();
    // Two lines of headings, then one line an interface: `name: rx... tx...`.
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let n: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|x| x.parse().ok())
            .collect();
        if n.len() < 16 {
            continue;
        }
        let values: BTreeMap<String, f64> = FIELDS
            .iter()
            .map(|(i, k)| (k.to_string(), n[*i] as f64))
            .collect();
        let name = name.trim();
        // The interface's index tells one made again under the same name from the one before.
        let index = small(
            &roots
                .under_host("/sys/class/net")
                .join(name)
                .join("ifindex"),
        )
        .ok()
        .and_then(|t| t.trim().parse::<u64>().ok());
        let Some(index) = index else {
            verdict.miss(format!(
                "{name}: no index, so it cannot be told from one made again under its name"
            ));
            continue;
        };
        out.push(samples(
            Subject::Interface {
                name: name.to_string(),
                index,
            },
            values,
        ));
    }
    (out, verdict)
}
