//! What the agent costs: its own memory, CPU and kernel map memory, read from `/proc/self`.

use std::fs;

/// Resident memory in kB, from a `/proc/<pid>/status` body.
pub fn parse_rss_kb(status: &str) -> u64 {
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// User plus system CPU time in milliseconds, from a `/proc/<pid>/stat` body.
pub fn parse_cpu_ms(stat: &str) -> u64 {
    let after_comm = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let mut fields = after_comm.split_whitespace().skip(11); // utime is field 14, stime 15
    let ticks = |f: Option<&str>| f.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    (ticks(fields.next()) + ticks(fields.next())) * 10
}

/// Locked kernel memory of one eBPF map, from a `/proc/<pid>/fdinfo/<fd>` body. Zero for any other fd.
pub fn parse_map_memlock(fdinfo: &str) -> u64 {
    if !fdinfo.lines().any(|l| l.starts_with("map_type:")) {
        return 0;
    }
    fdinfo
        .lines()
        .find_map(|l| l.strip_prefix("memlock:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

pub fn rss_kb() -> u64 {
    parse_rss_kb(&fs::read_to_string("/proc/self/status").unwrap_or_default())
}

pub fn cpu_ms() -> u64 {
    parse_cpu_ms(&fs::read_to_string("/proc/self/stat").unwrap_or_default())
}

/// Kernel memory held by the agent's eBPF maps. RSS does not include it.
pub fn bpf_map_bytes() -> u64 {
    fs::read_dir("/proc/self/fdinfo")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| parse_map_memlock(&fs::read_to_string(e.path()).unwrap_or_default()))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_is_read_from_the_status_line() {
        assert_eq!(parse_rss_kb("Name:\tx\nVmHWM:\t  9000 kB\nVmRSS:\t    8124 kB\n"), 8124);
        assert_eq!(parse_rss_kb("Name:\tkthread\n"), 0);
    }

    #[test]
    fn cpu_time_adds_user_and_system_ticks_even_with_spaces_in_the_name() {
        let stat = "42 (my (odd) name) S 1 42 42 0 -1 4194560 100 0 0 0 30 12 0 0 20 0 1 0 5000 1000000 100";
        assert_eq!(parse_cpu_ms(stat), 420);
    }

    #[test]
    fn memlock_counts_only_for_map_descriptors() {
        assert_eq!(parse_map_memlock("pos:\t0\nmap_type:\t27\nmemlock:\t4202496\n"), 4202496);
        assert_eq!(parse_map_memlock("pos:\t0\nprog_type:\t2\nmemlock:\t4096\n"), 0);
    }
}
