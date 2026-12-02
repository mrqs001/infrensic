//! Checks made before anything timed or large starts.

use std::path::{Path, PathBuf};

const GIB: u64 = 1 << 30;
/// Memory that has to be available before a timed run, and disk that has to stay free.
pub const MIN_MEM_AVAILABLE: u64 = 16 * GIB;
pub const MIN_FREE_DISK: u64 = 50 * GIB;

/// What the checks need to know about the machine. A trait so the rule can be tested.
pub trait Host {
    /// Free space on the volume that holds the engine's data.
    fn free_bytes(&self) -> u64;
    fn mem_available_bytes(&self) -> u64;
    fn lab_vms_running(&self) -> u32;
}

/// Refuses a run that would be measured on a busy machine or that would not fit on the disk.
pub fn preflight(host: &dyn Host, projected_bytes: u64) -> Result<(), String> {
    let gib = |bytes: u64| bytes as f64 / GIB as f64;
    if host.lab_vms_running() > 0 {
        return Err(format!("{} lab VMs are running. Stop them first: a timed run beside them measures the VMs too", host.lab_vms_running()));
    }
    if host.mem_available_bytes() < MIN_MEM_AVAILABLE {
        return Err(format!("{:.1} GiB of memory is available and a timed run needs 16", gib(host.mem_available_bytes())));
    }
    let left = host.free_bytes().saturating_sub(projected_bytes);
    if left < MIN_FREE_DISK {
        return Err(format!(
            "the run is projected to write {:.0} GiB, which would leave {:.0} GiB free of {:.0}. 50 has to stay free",
            gib(projected_bytes),
            gib(left),
            gib(host.free_bytes())
        ));
    }
    Ok(())
}

/// This machine, as seen from the directory that holds the engine's data.
pub struct ThisHost {
    pub data_dir: PathBuf,
}

impl ThisHost {
    pub fn new(data_dir: &Path) -> ThisHost {
        ThisHost { data_dir: data_dir.to_path_buf() }
    }
}

impl Host for ThisHost {
    fn free_bytes(&self) -> u64 {
        // The directory may not exist yet. Its nearest existing parent is on the same volume.
        let existing = self.data_dir.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/"));
        let Ok(path) = std::ffi::CString::new(existing.as_os_str().as_encoded_bytes()) else { return 0 };
        // SAFETY: `path` is a valid C string and `stat` is a zeroed struct for the call to fill.
        unsafe {
            let mut stat: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(path.as_ptr(), &mut stat) != 0 {
                return 0;
            }
            stat.f_bavail as u64 * stat.f_frsize as u64
        }
    }

    fn mem_available_bytes(&self) -> u64 {
        std::fs::read_to_string("/proc/meminfo")
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.strip_prefix("MemAvailable:"))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|kb| kb.parse::<u64>().ok())
            .map_or(0, |kb| kb * 1024)
    }

    fn lab_vms_running(&self) -> u32 {
        // The lab names its QEMU processes "infr-<vm>".
        let Ok(entries) = std::fs::read_dir("/proc") else { return 0 };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()))
            .filter(|e| {
                let cmdline = std::fs::read(e.path().join("cmdline")).unwrap_or_default();
                let mut args = cmdline.split(|b| *b == 0);
                args.next().is_some_and(|exe| exe.ends_with(b"qemu-system-x86_64")) && args.any(|a| a.starts_with(b"infr-"))
            })
            .count() as u32
    }
}
