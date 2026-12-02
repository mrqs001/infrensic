//! Reading small files below one directory, and nothing else.
//!
//! A metadata directory holds files that a container runtime writes, in directories a careless
//! or hostile setup could fill with links. Everything is opened relative to one handle on the
//! directory, one path component at a time, and a component that is a link is refused. A file
//! is checked to be a plain file of a bounded size before a byte of it is read, because opening
//! some things is itself an action: a FIFO wakes whoever waits on it.

use std::ffi::CString;
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum ReadError {
    NotFound,
    /// A link, a directory, a device, or a path that tries to leave the directory.
    NotPlain,
    TooLarge,
    /// A file that must be private and is not.
    NotPrivate(NotPrivate),
    Io(io::ErrorKind),
}

/// Why a file that must be private is not. The words quote nothing of it.
#[derive(Debug, PartialEq, Eq)]
pub enum NotPrivate {
    /// Its mode, which lets a group or others in.
    Open(u32),
    /// Its owner, who is neither this process's user nor root.
    Owner(u32),
}

impl std::fmt::Display for NotPrivate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotPrivate::Open(mode) => write!(f, "can be used by others than its owner (its mode is {mode:03o})"),
            NotPrivate::Owner(uid) => write!(f, "belongs to the user {uid}, not to this process's user or root"),
        }
    }
}

/// The user this process reads files as: its effective user.
fn reader_uid() -> Option<u32> {
    static UID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *UID.get_or_init(|| {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        status.lines().find_map(|l| l.strip_prefix("Uid:"))?.split_whitespace().nth(1)?.parse().ok()
    })
}

/// The server's rule of a private file (`pki::private`), which the agent does not link: no group
/// and no one else can use it, and it is this process's user's or root's. A process whose user is
/// not known reads root's alone.
fn judge(mode: u32, uid: u32, reader: Option<u32>) -> Result<(), NotPrivate> {
    if mode & 0o077 != 0 {
        return Err(NotPrivate::Open(mode & 0o777));
    }
    if uid == 0 || Some(uid) == reader {
        return Ok(());
    }
    Err(NotPrivate::Owner(uid))
}

/// Whether an opened plain file is private. Asked of the file opened, before a byte is read.
pub fn private(meta: &fs::Metadata) -> Result<(), NotPrivate> {
    use std::os::unix::fs::MetadataExt;
    judge(meta.mode(), meta.uid(), reader_uid())
}

pub struct SafeDir {
    fd: OwnedFd,
    path: PathBuf,
}

fn open_at(dir: &OwnedFd, name: &str, flags: libc::c_int) -> Result<OwnedFd, ReadError> {
    let name = CString::new(name).map_err(|_| ReadError::NotPlain)?;
    // SAFETY: `dir` is an open descriptor and `name` a valid C string. The result is owned at once.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd >= 0 {
        // SAFETY: a descriptor the kernel just returned, owned by nothing else.
        return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    Err(match io::Error::last_os_error() {
        e if e.kind() == io::ErrorKind::NotFound => ReadError::NotFound,
        // A link where a directory was asked for.
        e if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => ReadError::NotPlain,
        e => ReadError::Io(e.kind()),
    })
}

impl SafeDir {
    /// The path itself is the agent's configuration and is trusted. Nothing below it is.
    pub fn open(path: &Path) -> io::Result<SafeDir> {
        let c = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: a valid C string, and the descriptor is owned as soon as it is returned.
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        Ok(SafeDir { fd: unsafe { OwnedFd::from_raw_fd(fd) }, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A handle that opens nothing, on the thing `relative` names, reached without following a link.
    fn walk(&self, relative: &str) -> Result<OwnedFd, ReadError> {
        let mut at = self.fd.try_clone().map_err(|e| ReadError::Io(e.kind()))?;
        let mut parts = relative.split('/').filter(|p| !p.is_empty()).peekable();
        while let Some(part) = parts.next() {
            if part == "." || part == ".." {
                return Err(ReadError::NotPlain);
            }
            let flags = if parts.peek().is_some() { libc::O_PATH | libc::O_DIRECTORY } else { libc::O_PATH };
            at = open_at(&at, part, flags)?;
        }
        Ok(at)
    }

    /// The whole of a plain file of at most `max` bytes.
    pub fn read_small(&self, relative: &str, max: u64) -> Result<Vec<u8>, ReadError> {
        self.read(relative, max, false)
    }

    /// The same of a private file, judged on the handle.
    pub fn read_private(&self, relative: &str, max: u64) -> Result<Vec<u8>, ReadError> {
        self.read(relative, max, true)
    }

    fn read(&self, relative: &str, max: u64, only_private: bool) -> Result<Vec<u8>, ReadError> {
        let handle = fs::File::from(self.walk(relative)?);
        let meta = handle.metadata().map_err(|e| ReadError::Io(e.kind()))?;
        if !meta.is_file() {
            return Err(ReadError::NotPlain);
        }
        if only_private {
            private(&meta).map_err(ReadError::NotPrivate)?;
        }
        if meta.len() > max {
            return Err(ReadError::TooLarge);
        }
        // The handle pins the file that was just checked. Opening through it cannot reach another.
        let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(format!("/proc/self/fd/{}", handle.as_raw_fd())).map_err(|e| ReadError::Io(e.kind()))?;
        let mut bytes = Vec::new();
        file.take(max + 1).read_to_end(&mut bytes).map_err(|e| ReadError::Io(e.kind()))?;
        if bytes.len() as u64 > max {
            return Err(ReadError::TooLarge);
        }
        Ok(bytes)
    }

    /// The names in a directory, sorted, and whether there were more than `max_entries`.
    /// Only names are read. What each one is, the caller finds out by opening it.
    pub fn list(&self, relative: &str, max_entries: usize) -> Result<(Vec<String>, bool), ReadError> {
        let handle = self.walk(relative)?;
        let entries = fs::read_dir(format!("/proc/self/fd/{}", handle.as_raw_fd())).map_err(|e| if e.raw_os_error() == Some(libc::ENOTDIR) { ReadError::NotPlain } else { ReadError::Io(e.kind()) })?;
        let mut names = Vec::new();
        let mut cut = false;
        for (seen, entry) in entries.enumerate() {
            // Every entry is charged to the budget, whether or not its name can be used.
            if seen >= max_entries {
                cut = true;
                break;
            }
            let entry = entry.map_err(|e| ReadError::Io(e.kind()))?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_string());
            }
        }
        names.sort_unstable();
        Ok((names, cut))
    }
}

#[cfg(test)]
mod private_tests {
    use super::*;

    #[test]
    fn a_private_file_is_the_readers_or_roots_and_closed_to_others() {
        assert_eq!(judge(0o600, 1000, Some(1000)), Ok(()));
        assert_eq!(judge(0o400, 0, Some(1000)), Ok(()), "root's file");
        assert_eq!(judge(0o600, 1001, Some(1000)), Err(NotPrivate::Owner(1001)), "another user's file");
        assert_eq!(judge(0o600, 1001, Some(0)), Err(NotPrivate::Owner(1001)), "root reading a user's file");
        assert_eq!(judge(0o600, 1000, None), Err(NotPrivate::Owner(1000)), "a reader whose user is not known reads root's alone");
        assert_eq!(judge(0o640, 1000, Some(1000)), Err(NotPrivate::Open(0o640)));
        assert_eq!(judge(0o602, 1000, Some(1000)), Err(NotPrivate::Open(0o602)));
    }
}
