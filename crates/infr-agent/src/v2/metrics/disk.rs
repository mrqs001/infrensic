//! Block devices, from `/proc/diskstats`, and mounted filesystems, from PID 1's mount table
//! and `statvfs`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;

use infr_model::v2::{Samples, Subject};

use super::{Roots, Verdict, samples, small};

/// A sector in `/proc/diskstats` is 512 bytes whatever the device's own.
const SECTOR: f64 = 512.0;

/// Filesystems on a disk of the host's own. Network filesystems are left out: `statvfs` on one
/// whose server is gone does not return.
const LOCAL: [&str; 10] = [
    "ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "vfat", "f2fs", "jfs", "reiserfs",
];

pub fn read_disks(roots: &Roots) -> (Vec<Samples>, Verdict) {
    let mut verdict = Verdict::whole();
    let text = match small(&roots.proc.join("diskstats")) {
        Ok(t) => t,
        Err(e) => {
            verdict.miss(format!("/proc/diskstats: {e}"));
            return (Vec::new(), verdict);
        }
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 14 {
            continue;
        }
        let name = f[2];
        // Whole devices are the ones /sys/block lists; partitions are inside them. Loop and RAM devices are not disks.
        if name.starts_with("loop")
            || name.starts_with("ram")
            || !roots.under_host("/sys/block").join(name).exists()
        {
            continue;
        }
        let n = |i: usize| f[i].parse::<u64>().unwrap_or(0) as f64;
        let values: BTreeMap<String, f64> = [
            ("reads", n(3)),
            ("read_bytes", n(5) * SECTOR),
            ("read_seconds", n(6) / 1e3),
            ("writes", n(7)),
            ("write_bytes", n(9) * SECTOR),
            ("write_seconds", n(10) / 1e3),
            ("in_flight", n(11)),
            ("io_seconds", n(12) / 1e3),
            ("io_weighted_seconds", n(13) / 1e3),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        out.push(samples(
            Subject::Disk {
                device: name.to_string(),
            },
            values,
        ));
    }
    (out, verdict)
}

pub fn read_mounts(roots: &Roots) -> (Vec<Samples>, Verdict) {
    let mut verdict = Verdict::whole();
    let text = match small(&roots.proc.join("1/mountinfo")) {
        Ok(t) => t,
        Err(e) => {
            verdict.miss(format!("/proc/1/mountinfo: {e}"));
            return (Vec::new(), verdict);
        }
    };
    // One filesystem is often mounted in many places, as bind mounts. It is one subject, at the
    // shortest of its mount points.
    let mut seen: BTreeMap<String, (String, String)> = BTreeMap::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let l: Vec<&str> = left.split_whitespace().collect();
        let r: Vec<&str> = right.split_whitespace().collect();
        let (Some(dev), Some(mount), Some(fstype), Some(source)) =
            (l.get(2), l.get(4), r.first(), r.get(1))
        else {
            continue;
        };
        if !LOCAL.contains(fstype) {
            continue;
        }
        let mount = unescape(mount);
        let keep = match seen.get(*dev) {
            Some((known, _)) => mount.len() < known.len(),
            None => true,
        };
        if keep {
            seen.insert(dev.to_string(), (mount, source.to_string()));
        }
    }
    let mut out = Vec::new();
    let mut done: BTreeSet<String> = BTreeSet::new();
    for (mount, source) in seen.into_values() {
        if !done.insert(mount.clone()) {
            continue;
        }
        match statvfs(&roots.under_host(&mount)) {
            Ok(s) => {
                let frsize = s.f_frsize as f64;
                let values: BTreeMap<String, f64> = [
                    ("size_bytes", s.f_blocks as f64 * frsize),
                    ("free_bytes", s.f_bfree as f64 * frsize),
                    ("available_bytes", s.f_bavail as f64 * frsize),
                    ("inodes", s.f_files as f64),
                    ("inodes_free", s.f_ffree as f64),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
                out.push(samples(
                    Subject::Mount {
                        path: mount,
                        device: source,
                    },
                    values,
                ));
            }
            Err(e) => verdict.miss(format!("{mount}: {e}")),
        }
    }
    (out, verdict)
}

/// The kernel writes a space in a mount path as `\040`, and likewise tab, newline and backslash.
fn unescape(path: &str) -> String {
    path.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn statvfs(path: &std::path::Path) -> std::io::Result<libc::statvfs> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid C string and s is a valid place to write to.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0 {
        Ok(s)
    } else {
        Err(std::io::Error::last_os_error())
    }
}
