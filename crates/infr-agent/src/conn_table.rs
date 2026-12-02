//! Which connections are currently known to be open, so none is reported twice.

use std::collections::HashMap;

use infr_model::{ConnEvent, ConnRecord, SockAddr};

/// A connection is identified while open by its network namespace and both addresses.
type Key = (u32, SockAddr, SockAddr);

fn key(r: &ConnRecord) -> Key {
    (r.netns, r.local, r.remote)
}

const DEFAULT_LIMIT: usize = 1_000_000;

pub struct ConnTable {
    /// Open connections, and whether each is known only from a scan of `/proc`.
    open: HashMap<Key, bool>,
    limit: usize,
    forgotten: u64,
}

impl Default for ConnTable {
    fn default() -> ConnTable {
        ConnTable::with_limit(DEFAULT_LIMIT)
    }
}

impl ConnTable {
    /// A table that holds at most `limit` connections. A close can be lost, and then nothing
    /// removes its entry, so the table forgets everything when it is full. That costs one
    /// repeated `Existing` record per live connection at the next scan, and keeps memory bounded.
    pub fn with_limit(limit: usize) -> ConnTable {
        ConnTable { open: HashMap::new(), limit: limit.max(1), forgotten: 0 }
    }

    fn remember(&mut self, k: Key, from_scan: bool) {
        if self.open.len() >= self.limit && !self.open.contains_key(&k) {
            self.forgotten += self.open.len() as u64;
            self.open.clear();
        }
        self.open.insert(k, from_scan);
    }

    /// Records the event and says whether it should be written.
    ///
    /// An `Existing` record is written once per connection and never for a connection that
    /// already has an `Open`. The reverse also holds once: a connection found by the scan whose
    /// `Open` was still waiting in the kernel's buffer is the same connection, and that `Open`
    /// is not written. A `Close` frees the addresses, so a later connection that reuses them is
    /// new. `Failed` holds nothing.
    pub fn observe(&mut self, r: &ConnRecord) -> bool {
        let k = key(r);
        match r.event {
            ConnEvent::Open => {
                let repeat_of_scan = self.open.get(&k) == Some(&true);
                self.remember(k, false);
                !repeat_of_scan
            }
            ConnEvent::Existing => {
                if self.open.contains_key(&k) {
                    return false;
                }
                self.remember(k, true);
                true
            }
            ConnEvent::Close => {
                self.open.remove(&k);
                true
            }
            ConnEvent::Failed => true,
        }
    }

    /// For polling mode, where no close event arrives: forget every connection
    /// that the latest poll of `/proc` no longer shows.
    pub fn retain_polled(&mut self, still_open: &[ConnRecord]) {
        let seen: std::collections::HashSet<Key> = still_open.iter().map(key).collect();
        self.open.retain(|k, _| seen.contains(k));
    }

    pub fn len(&self) -> usize {
        self.open.len()
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Connections dropped from the table because it was full.
    pub fn forgotten(&self) -> u64 {
        self.forgotten
    }
}
