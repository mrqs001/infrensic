//! The spool: records on disk, in segments, until the server has them.
//!
//! The scan loop appends to one open segment and never waits for anything else. A segment is
//! closed when it is large enough or old enough, by giving it a name that says what it holds.
//! A sender ships closed segments in order and deletes each one the server acknowledges. The
//! two share nothing but the directory.
//!
//! The spool has a size. Above it, the oldest closed segment goes, and the spool says which
//! sequence numbers went with it, so that the agent can tell the server in a gap record.
//!
//! One agent writes a spool at a time: it holds a lock on the directory for as long as it runs.
//! A record is written whole or not at all. When a write fails part of the way, as on a full
//! disk, the part is cut off again, the segment is closed, and the record is tried once more in
//! a new one, after the oldest closed segment has made room if there is one.

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use infr_model::v2::{Id128, Record};

use super::observe::Sink;

#[derive(Clone, Debug)]
pub struct Limits {
    /// A segment is closed once it holds this much.
    pub segment_bytes: u64,
    /// Or once it has been open this long, so that a quiet host still sends.
    pub segment_age: Duration,
    /// All closed segments together. Above this the oldest is dropped.
    pub total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { segment_bytes: 256 << 10, segment_age: Duration::from_secs(2), total_bytes: 256 << 20 }
    }
}

/// A closed segment. Its name carries everything here, so listing the directory is enough.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub path: PathBuf,
    /// When it was begun, by the wall clock.
    pub created_ns: u64,
    pub epoch: Id128,
    pub first_seq: u64,
    pub last_seq: u64,
    pub count: u64,
    pub bytes: u64,
}

struct Open {
    path: PathBuf,
    file: fs::File,
    created_ns: u64,
    since: Instant,
    first_seq: u64,
    last_seq: u64,
    count: u64,
    /// The length of the whole lines written: where a line cut short is cut back to.
    bytes: u64,
}

pub struct Spool {
    dir: PathBuf,
    epoch: Id128,
    limits: Limits,
    open: Option<Open>,
    /// Held for as long as the spool is open: the directory's one writer.
    _lock: fs::File,
    /// Sequence numbers of this run dropped for room and not yet reported.
    dropped: Option<(u64, u64)>,
    dropped_records: u64,
    torn: u64,
    /// A spool whose oldest segment goes before this one's own when a write fails: samples,
    /// given up before any record is.
    relief: Option<PathBuf>,
    relieved: u64,
}

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// A plain file in the directory, never a link to one.
fn is_plain(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// A file's new name, and the directory that holds it, on disk.
fn sync_dir(dir: &Path) {
    let _ = fs::File::open(dir).and_then(|d| d.sync_all());
}

fn parse_sealed(path: &Path) -> Option<Segment> {
    let name = path.file_name()?.to_str()?.strip_suffix(".seg")?;
    let parts: Vec<&str> = name.split('-').collect();
    let [created, epoch, first, last, count] = parts[..] else { return None };
    Some(Segment { path: path.to_path_buf(), created_ns: created.parse().ok()?, epoch: Id128(u128::from_str_radix(epoch, 16).ok()?), first_seq: first.parse().ok()?, last_seq: last.parse().ok()?, count: count.parse().ok()?, bytes: fs::symlink_metadata(path).ok()?.len() })
}

/// The closed segments in `dir`, in the order they are to be sent: each run's in the order of
/// their records, and runs in the order they began. A clock that stepped back within a run
/// does not reorder that run's segments.
pub fn sealed(dir: &Path) -> io::Result<Vec<Segment>> {
    let mut out: Vec<Segment> = fs::read_dir(dir)?.flatten().map(|e| e.path()).filter(|p| is_plain(p)).filter_map(|p| parse_sealed(&p)).collect();
    let mut began: std::collections::BTreeMap<Id128, u64> = std::collections::BTreeMap::new();
    for s in &out {
        let slot = began.entry(s.epoch).or_insert(s.created_ns);
        *slot = (*slot).min(s.created_ns);
    }
    out.sort_by_key(|s| (began[&s.epoch], s.epoch, s.first_seq));
    Ok(out)
}

/// The records of a segment, and how many of its lines were not whole records.
pub fn read_segment(segment: &Segment) -> io::Result<(Vec<Record>, u64)> {
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&segment.path)?;
    let text = io::read_to_string(file)?;
    let mut bad = 0;
    let records = text.lines().filter(|l| !l.is_empty()).filter_map(|l| Record::parse(l).map_err(|_| bad += 1).ok()).collect();
    Ok((records, bad))
}

/// The directory's lock, taken without waiting.
fn lock(dir: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(dir.join("lock"))?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, format!("another agent is writing the spool in {}", dir.display())));
    }
    Ok(file)
}

impl Spool {
    /// Opens the spool for a run of the agent. Segments an earlier run left are kept for the
    /// sender. One it left open is closed as it stands, without a last line that was cut short.
    pub fn open(dir: &Path, epoch: Id128, limits: Limits) -> io::Result<Spool> {
        fs::create_dir_all(dir)?;
        let lock = lock(dir)?;
        let mut spool = Spool { dir: dir.to_path_buf(), epoch, limits, open: None, _lock: lock, dropped: None, dropped_records: 0, torn: 0, relief: None, relieved: 0 };
        let left_open: Vec<PathBuf> = fs::read_dir(dir)?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "open")).collect();
        for path in left_open {
            spool.adopt(&path);
        }
        spool.make_room();
        Ok(spool)
    }

    /// Closes a segment an earlier run left open. Its whole lines stay where they are: only a
    /// last line cut short is cut off, through the same descriptor the file was checked on.
    fn adopt(&mut self, path: &Path) {
        let parts: Option<(u64, Id128)> = (|| {
            let name = path.file_name()?.to_str()?.strip_suffix(".open")?;
            let mut parts = name.split('-');
            Some((parts.next()?.parse().ok()?, Id128(u128::from_str_radix(parts.next()?, 16).ok()?)))
        })();
        let Some((created_ns, epoch)) = parts else { return };
        // A plain file of ours, with no other name: never a link, never one that is also somewhere else.
        let Ok(mut file) = fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) else { return };
        let Ok(meta) = file.metadata() else { return };
        if !meta.is_file() || meta.nlink() != 1 {
            return;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return;
        }
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if whole < bytes.len() {
            self.torn += 1;
            if file.set_len(whole as u64).and_then(|()| file.sync_all()).is_err() {
                return;
            }
        }
        let text = String::from_utf8_lossy(&bytes[..whole]);
        let seqs: Vec<u64> = text.lines().filter_map(|l| Record::parse(l).ok()).map(|r| r.seq).collect();
        let (Some(first), Some(last)) = (seqs.first(), seqs.last()) else {
            let _ = fs::remove_file(path);
            return;
        };
        let sealed = self.dir.join(format!("{created_ns:020}-{epoch}-{first:020}-{last:020}-{}.seg", seqs.len()));
        if fs::rename(path, sealed).is_ok() {
            sync_dir(&self.dir);
        }
    }

    /// When a write fails, the oldest closed segment of the spool in `dir` is dropped first, and
    /// one of this spool's own only when that spool has none left. Its lines are lost without a
    /// gap line of their own: that spool's stream simply has none for them.
    pub fn relieved_by(mut self, dir: &Path) -> Spool {
        self.relief = Some(dir.to_path_buf());
        self
    }

    /// Segments of the other spool dropped to make room for this one's.
    pub fn relieved(&self) -> u64 {
        self.relieved
    }

    /// Drops the oldest closed segment of the relieving spool. Whether there was one.
    fn relieve(&mut self) -> bool {
        let Some(dir) = &self.relief else { return false };
        let Some(oldest) = sealed(dir).ok().and_then(|s| s.into_iter().next()) else { return false };
        if fs::remove_file(&oldest.path).is_err() {
            return false;
        }
        self.relieved += 1;
        true
    }

    /// Lines an earlier run was in the middle of writing when it stopped.
    pub fn torn(&self) -> u64 {
        self.torn
    }

    /// Records dropped for room since the agent started, in any run's segments.
    pub fn dropped_records(&self) -> u64 {
        self.dropped_records
    }

    /// The sequence numbers of this run that were dropped for room, first and last. Given once.
    pub fn take_dropped(&mut self) -> Option<(u64, u64)> {
        self.dropped.take()
    }

    /// Closes the open segment now, whatever its size or age: on disk, then named for what it
    /// holds. If that cannot be done, the segment stays open and this is tried again later.
    /// Returns whether no segment is left open.
    pub fn seal(&mut self) -> bool {
        let Some(open) = &self.open else { return true };
        let name = format!("{:020}-{}-{:020}-{:020}-{}.seg", open.created_ns, self.epoch, open.first_seq, open.last_seq, open.count);
        if open.file.sync_data().is_err() || fs::rename(&open.path, self.dir.join(name)).is_err() {
            return false;
        }
        sync_dir(&self.dir);
        self.open = None;
        self.make_room();
        true
    }

    /// A segment the server has. It is deleted.
    pub fn acknowledge(&self, segment: &Segment) -> io::Result<()> {
        fs::remove_file(&segment.path)
    }

    /// Drops the oldest closed segments until what is left fits.
    fn make_room(&mut self) {
        self.drop_oldest_while(|total, limit| total > limit);
    }

    fn drop_oldest_while(&mut self, mut more: impl FnMut(u64, u64) -> bool) -> bool {
        let Ok(mut segments) = sealed(&self.dir) else { return false };
        let mut total: u64 = segments.iter().map(|s| s.bytes).sum();
        let mut dropped_any = false;
        while more(total, self.limits.total_bytes) && !segments.is_empty() {
            let oldest = segments.remove(0);
            if fs::remove_file(&oldest.path).is_err() {
                break;
            }
            dropped_any = true;
            total -= oldest.bytes;
            self.dropped_records += oldest.count;
            // Only this run can declare a gap, and only in its own sequence numbers.
            if oldest.epoch == self.epoch {
                self.dropped = Some(self.dropped.map_or((oldest.first_seq, oldest.last_seq), |(first, last)| (first.min(oldest.first_seq), last.max(oldest.last_seq))));
            }
        }
        dropped_any
    }

    /// One try at appending a whole line. A line cut short is cut off again.
    fn append(&mut self, line: &[u8], seq: u64) -> bool {
        if self.open.is_none() {
            let created_ns = now_ns();
            let path = self.dir.join(format!("{created_ns:020}-{}-{seq:020}.open", self.epoch));
            // A new file, never one that is there already and never through a link.
            let Ok(file) = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&path) else { return false };
            self.open = Some(Open { path, file, created_ns, since: Instant::now(), first_seq: seq, last_seq: seq, count: 0, bytes: 0 });
        }
        let Some(open) = &mut self.open else { return false };
        if (&open.file).write_all(line).is_err() {
            // Whatever part of the line went in comes out again, so the next line starts on a line of its own.
            let _ = open.file.set_len(open.bytes);
            if open.count == 0 {
                // A segment of nothing: there is nothing to close.
                let _ = fs::remove_file(&open.path);
                self.open = None;
            }
            return false;
        }
        (open.last_seq, open.count, open.bytes) = (seq, open.count + 1, open.bytes + line.len() as u64);
        true
    }
}

impl Sink for Spool {
    fn write(&mut self, record: &Record) -> bool {
        let Ok(mut line) = serde_json::to_vec(record) else { return false };
        line.push(b'\n');
        if !self.append(&line, record.seq) {
            // A file that may grow no further, or a full disk: close what there is and try in a
            // new segment, and if that fails too, after the oldest closed segment has made room.
            self.seal();
            if !self.append(&line, record.seq) {
                // Room is made from samples first, as long as there are any to give up.
                let mut appended = false;
                while self.relieve() {
                    if self.append(&line, record.seq) {
                        appended = true;
                        break;
                    }
                }
                if !appended {
                    let mut once = true;
                    self.drop_oldest_while(|_, _| std::mem::take(&mut once));
                    if !self.append(&line, record.seq) {
                        return false;
                    }
                }
            }
        }
        if self.open.as_ref().is_some_and(|open| open.bytes >= self.limits.segment_bytes) {
            self.seal();
        }
        true
    }

    fn take_dropped(&mut self) -> Option<(u64, u64)> {
        Spool::take_dropped(self)
    }

    fn flush(&mut self) -> bool {
        // Each line goes to the file as it is written: there is nothing held back to flush.
        if self.open.as_ref().is_some_and(|open| open.since.elapsed() >= self.limits.segment_age) {
            self.seal();
        }
        true
    }
}

/// Moves closed segments whose records are another producer's out of the spool, into `aside`.
/// They are what an agent wrote before it was enrolled as the producer it now is: the server
/// takes none of them, and left in place they would hold up every segment behind them.
pub fn set_aside_other_producers(dir: &Path, producer: Id128, aside: &Path) -> io::Result<usize> {
    let mut moved = 0;
    for segment in sealed(dir)? {
        let Ok(file) = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&segment.path) else { continue };
        let mut first = String::new();
        let _ = io::BufRead::read_line(&mut io::BufReader::new(file.take(1 << 20)), &mut first);
        let Ok(record) = Record::parse(first.trim_end()) else { continue };
        if record.producer == producer {
            continue;
        }
        fs::create_dir_all(aside)?;
        let Some(name) = segment.path.file_name() else { continue };
        fs::rename(&segment.path, aside.join(name))?;
        moved += 1;
    }
    Ok(moved)
}
