//! The agent's record file: bounded in size, and never a reason to stop.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};


const FILE_NAME: &str = "records.jsonl";
/// The agent's own stats also go to a file of their own. Under load the record file turns over
/// in seconds, and the account of what the agent dropped must not turn over with it.
pub const STATS_FILE_NAME: &str = "stats.jsonl";

/// Writes records as JSON lines. A file that reaches the size cap is renamed
/// to `records.jsonl.1`, replacing the previous one, so at most two files exist.
/// A record that cannot be written is counted and dropped.
pub struct Output {
    writer: BufWriter<File>,
    /// `None` when writing to a caller-supplied file, which is never rotated.
    dir: Option<PathBuf>,
    name: &'static str,
    max_bytes: u64,
    written: u64,
    pending: u64,
    dropped: u64,
    /// A write failed part of the way, so the file may end in half a line. The next record
    /// starts on a line of its own.
    torn: bool,
}

/// Opens the record file for appending. The agent runs with full privilege, so the name is never
/// followed if it is a symlink, and anything that is not a regular file is refused. Opening without
/// blocking keeps a FIFO planted under that name from hanging the agent.
fn open_in(dir: &Path, name: &str) -> io::Result<File> {
    // Looked at before it is opened: opening a FIFO is already an action on whoever reads it.
    match fs::symlink_metadata(dir.join(name)) {
        Ok(meta) if !meta.is_file() => return Err(io::Error::new(io::ErrorKind::InvalidInput, "the record file is not a regular file")),
        _ => {}
    }
    let file = OpenOptions::new().create(true).append(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(dir.join(name))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the record file is not a regular file"));
    }
    // A second hard link would be a name for this file somewhere else on the host.
    if meta.nlink() != 1 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the record file has another name outside the state directory"));
    }
    Ok(file)
}

impl Output {
    pub fn open(dir: &Path, max_bytes: u64) -> io::Result<Output> {
        Output::open_named(dir, FILE_NAME, max_bytes)
    }

    /// The same kind of bounded file under another name in the state directory.
    pub fn open_named(dir: &Path, name: &'static str, max_bytes: u64) -> io::Result<Output> {
        fs::create_dir_all(dir)?;
        let file = open_in(dir, name)?;
        let written = file.metadata()?.len();
        Ok(Output { writer: BufWriter::new(file), dir: Some(dir.to_path_buf()), name, max_bytes, written, pending: 0, dropped: 0, torn: false })
    }

    pub fn to_file(file: File) -> Output {
        Output { writer: BufWriter::new(file), dir: None, name: FILE_NAME, max_bytes: u64::MAX, written: 0, pending: 0, dropped: 0, torn: false }
    }

    /// Returns whether the record was taken. A record that is taken can still be lost by the
    /// flush that follows, which says so itself.
    pub fn write<T: serde::Serialize>(&mut self, record: &T) -> bool {
        let Ok(mut line) = serde_json::to_vec(record) else {
            self.dropped += 1;
            return false;
        };
        line.push(b'\n');
        if self.torn {
            line.insert(0, b'\n');
        }
        // The size cap is a promise about the host's disk, so it wins over the record. A single
        // record larger than the whole cap is never written.
        if line.len() as u64 > self.max_bytes || (self.written + line.len() as u64 > self.max_bytes && !self.rotate()) {
            self.dropped += 1;
            return false;
        }
        match self.writer.write_all(&line) {
            Ok(()) => {
                self.written += line.len() as u64;
                self.pending += 1;
                self.torn = false;
                true
            }
            Err(_) => {
                self.lose_pending(1);
                false
            }
        }
    }

    /// Returns whether everything taken since the last flush reached the file.
    pub fn flush(&mut self) -> bool {
        match self.writer.flush() {
            Ok(()) => {
                self.pending = 0;
                true
            }
            Err(_) => {
                self.lose_pending(0);
                false
            }
        }
    }

    /// Records that never reached the file.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Counts the buffered records as lost and throws the buffer away, so one
    /// bad stretch does not block every later write.
    fn lose_pending(&mut self, extra: u64) {
        self.dropped += self.pending + extra;
        self.pending = 0;
        self.torn = true;
        if let Ok(file) = self.writer.get_ref().try_clone() {
            self.writer = BufWriter::new(file);
        }
    }

    /// Starts a new file. Returns whether there is now room to write.
    fn rotate(&mut self) -> bool {
        let Some(dir) = self.dir.clone() else { return true };
        self.flush();
        let rotated = fs::rename(dir.join(self.name), dir.join(format!("{}.1", self.name))).and_then(|()| open_in(&dir, self.name));
        match rotated {
            Ok(file) => {
                self.writer = BufWriter::new(file);
                self.written = 0;
                true
            }
            Err(_) => false,
        }
    }
}

/// Writes one new file inside `dir`. It fails when the name is already taken, by a file or by a
/// symlink, so nothing that exists is ever truncated or written through.
pub fn write_new_file(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).custom_flags(libc::O_NOFOLLOW).open(dir.join(name))?;
    file.write_all(bytes)
}

/// A directory directly inside the state directory, created if it is not there. A symlink under
/// that name is refused, so nothing the agent writes into it can land elsewhere.
pub fn dir_inside(state: &Path, name: &str) -> io::Result<PathBuf> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a plain directory name"));
    }
    let path = state.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(path),
        Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidInput, "the name is taken by something that is not a directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&path).map(|()| path),
        Err(e) => Err(e),
    }
}
