//! Which process incarnations the agent has already described.

use std::collections::{HashMap, HashSet};

/// Remembers process incarnations as (PID, start time), and the latest start time seen for each
/// PID. It holds at most `limit` incarnations. When full it forgets everything, which costs one
/// repeated service record per live process and keeps memory bounded on a host that starts
/// processes without end.
pub struct ProcCache {
    known: HashSet<(u32, u64)>,
    pid_start: HashMap<u32, u64>,
    limit: usize,
}

impl ProcCache {
    pub fn new(limit: usize) -> ProcCache {
        ProcCache { known: HashSet::new(), pid_start: HashMap::new(), limit: limit.max(1) }
    }

    /// Records an incarnation. Returns whether it is new, so the caller describes it once.
    pub fn note(&mut self, pid: u32, start_ticks: u64) -> bool {
        if self.known.contains(&(pid, start_ticks)) {
            self.pid_start.insert(pid, start_ticks);
            return false;
        }
        if self.known.len() >= self.limit {
            self.known.clear();
            self.pid_start.clear();
        }
        self.pid_start.insert(pid, start_ticks);
        self.known.insert((pid, start_ticks))
    }

    /// Start time of the incarnation last seen under this PID.
    pub fn start_of(&self, pid: u32) -> Option<u64> {
        self.pid_start.get(&pid).copied()
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }
}
