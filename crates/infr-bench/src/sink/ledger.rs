use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// One batch the engine acknowledged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ack {
    pub table: String,
    pub token: String,
    pub rows: u64,
    pub min_ts_ns: i64,
    pub max_ts_ns: i64,
}

/// The list of acknowledged batches, written to disk before the next batch is sent. After a
/// crash it is what the engine's contents are checked against.
pub struct Ledger {
    file: Option<File>,
    acks: Vec<Ack>,
}

impl Ledger {
    /// Opens the ledger for appending, creating it if needed. A crash can leave the last line cut
    /// off. That fragment is removed first, so the next acknowledgement starts on a line of its own.
    pub fn create(path: &Path) -> Result<Ledger> {
        let file = OpenOptions::new().create(true).read(true).append(true).open(path).with_context(|| format!("opening {}", path.display()))?;
        let text = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let complete = text.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if complete < text.len() {
            file.set_len(complete as u64).with_context(|| format!("removing a cut-off line from {}", path.display()))?;
            file.sync_data()?;
        }
        Ok(Ledger { file: Some(file), acks: Vec::new() })
    }

    /// Keeps acknowledgements in memory only, for tests and dry runs.
    pub fn in_memory() -> Ledger {
        Ledger { file: None, acks: Vec::new() }
    }

    pub fn append(&mut self, ack: &Ack) -> Result<()> {
        if let Some(file) = &mut self.file {
            let mut line = serde_json::to_vec(ack)?;
            line.push(b'\n');
            file.write_all(&line)?;
            file.sync_data()?;
        }
        self.acks.push(ack.clone());
        Ok(())
    }

    /// Acknowledgements made through this ledger since it was opened.
    pub fn acks(&self) -> &[Ack] {
        &self.acks
    }

    /// Every acknowledgement that was written in full. A last line with no newline is one a crash
    /// cut off: its batch was never recorded as acknowledged, and it is left out.
    pub fn read(path: &Path) -> Result<Vec<Ack>> {
        // Cut at the last newline before reading as text: a crash can stop inside a character.
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let text = std::str::from_utf8(&bytes[..complete]).with_context(|| format!("{} is not text", path.display()))?;
        text.lines().map(|line| Ok(serde_json::from_str(line)?)).collect()
    }
}
