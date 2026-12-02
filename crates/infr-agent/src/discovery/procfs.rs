//! Reading one process from `/proc` in the kernel's own formats.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use infr_model::SockAddr;

/// Where `/proc` is. A test points this at a fixture tree.
#[derive(Clone, Debug)]
pub struct ProcRoot(pub PathBuf);

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub start_ticks: u64,
    pub netns: u32,
    pub comm: String,
    pub exe: String,
    pub cmdline: Vec<String>,
    pub environ: HashMap<String, String>,
    pub cgroup: String,
    pub container_id: Option<String>,
    /// Listening addresses, with wildcard binds expanded to the namespace's local addresses.
    pub listen: Vec<SockAddr>,
    /// Established connections as (local, remote).
    pub established: Vec<(SockAddr, SockAddr)>,
    pub k8s_namespace: Option<String>,
}

#[derive(Debug)]
pub enum ProcError {
    /// The process exited before or while it was being read.
    Vanished,
    /// The process exists and something about it could not be read.
    Denied(String),
}

/// The sockets and local addresses of one network namespace.
#[derive(Debug, Default)]
pub(crate) struct NetnsView {
    listening: HashMap<u64, SockAddr>,
    established: HashMap<u64, (SockAddr, SockAddr)>,
    local4: Vec<Ipv4Addr>,
    local6: Vec<Ipv6Addr>,
}

pub(crate) fn pids(root: &ProcRoot) -> Vec<u32> {
    let mut pids: Vec<u32> = fs::read_dir(&root.0)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    pids.sort_unstable();
    pids
}

/// An error on a process that still exists is a denial. On one that is gone it is an exit.
fn classify(dir: &Path, what: &str, err: &io::Error) -> ProcError {
    if dir.join("stat").exists() {
        ProcError::Denied(format!("{what}: {err}"))
    } else {
        ProcError::Vanished
    }
}

fn split_nul(bytes: &[u8]) -> Vec<String> {
    bytes.split(|b| *b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

/// The kernel prints each 32-bit word of an address as a native-endian integer in hex.
fn parse_hex_ip(hex: &str) -> Option<IpAddr> {
    let word = |s: &str| u32::from_str_radix(s, 16).ok().map(u32::to_ne_bytes);
    match hex.len() {
        8 => Some(IpAddr::V4(Ipv4Addr::from(word(hex)?))),
        32 => {
            let mut bytes = [0u8; 16];
            for i in 0..4 {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&word(&hex[i * 8..i * 8 + 8])?);
            }
            Some(IpAddr::V6(Ipv6Addr::from(bytes)))
        }
        _ => None,
    }
}

fn parse_hex_addr(text: &str) -> Option<(IpAddr, u16)> {
    let (ip, port) = text.rsplit_once(':')?;
    Some((parse_hex_ip(ip)?, u16::from_str_radix(port, 16).ok()?))
}

fn parse_tcp_table(text: &str, view: &mut NetnsView) {
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 {
            continue;
        }
        let (Some(local), Some(remote), Ok(inode)) = (parse_hex_addr(f[1]), parse_hex_addr(f[2]), f[9].parse::<u64>())
        else {
            continue;
        };
        match f[3] {
            "0A" => {
                // Kept raw: an unspecified address is expanded when a process claims the socket.
                view.listening.insert(inode, SockAddr { ip: local.0, port: local.1 });
            }
            "01" => {
                view.established.insert(inode, (SockAddr::new(local.0, local.1), SockAddr::new(remote.0, remote.1)));
            }
            _ => {}
        }
    }
}

pub(crate) fn parse_fib_trie(text: &str) -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let mut last: Option<Ipv4Addr> = None;
    for line in text.lines() {
        let t = line.trim();
        if let Some(ip) = t.strip_prefix("|-- ") {
            last = ip.parse().ok();
        } else if t.starts_with("/32 host LOCAL")
            && let Some(ip) = last
        {
            out.push(ip);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

pub(crate) fn parse_if_inet6(text: &str) -> Vec<Ipv6Addr> {
    let mut out: Vec<Ipv6Addr> = text
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 4 || f[0].len() != 32 || f[3] == "20" {
                return None; // scope 20 is link-local, which is not a usable join key
            }
            let mut bytes = [0u8; 16];
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = u8::from_str_radix(&f[0][i * 2..i * 2 + 2], 16).ok()?;
            }
            Some(Ipv6Addr::from(bytes))
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn read_optional(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

fn read_view(dir: &Path) -> Result<NetnsView, ProcError> {
    let net = dir.join("net");
    let mut view = NetnsView::default();
    let tcp = fs::read_to_string(net.join("tcp")).map_err(|e| classify(dir, "net/tcp", &e))?;
    parse_tcp_table(&tcp, &mut view);
    // A host with IPv6 disabled has no tcp6 or if_inet6 at all.
    let tcp6 = read_optional(&net.join("tcp6")).map_err(|e| classify(dir, "net/tcp6", &e))?;
    parse_tcp_table(&tcp6, &mut view);
    view.local4 = parse_fib_trie(&read_optional(&net.join("fib_trie")).map_err(|e| classify(dir, "net/fib_trie", &e))?);
    view.local6 = parse_if_inet6(&read_optional(&net.join("if_inet6")).map_err(|e| classify(dir, "net/if_inet6", &e))?);
    Ok(view)
}

fn expand_listen(raw: SockAddr, view: &NetnsView) -> Vec<SockAddr> {
    match raw.ip {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            view.local4.iter().map(|a| SockAddr::new(IpAddr::V4(*a), raw.port)).collect()
        }
        // A dual-stack wildcard listener accepts IPv4 clients too.
        IpAddr::V6(ip) if ip.is_unspecified() => view
            .local6
            .iter()
            .map(|a| SockAddr::new(IpAddr::V6(*a), raw.port))
            .chain(view.local4.iter().map(|a| SockAddr::new(IpAddr::V4(*a), raw.port)))
            .collect(),
        ip => vec![SockAddr::new(ip, raw.port)],
    }
}

/// Reads a small regular file from inside another process's root directory.
///
/// The path is controlled by that process. Resolved the ordinary way, an absolute symlink in it
/// would be followed from the agent's own root, so a container could make the agent open any
/// file on the host. Opening is itself an action on some files: it wakes whoever waits on a FIFO,
/// and it allocates a terminal on `/dev/ptmx`. So this first takes a handle that opens nothing
/// (`O_PATH`), resolving every component inside `root`, then checks that the handle names a
/// regular file of at most `max` bytes, and only then opens that same file for reading.
/// `None` on any failure, including a kernel before 5.6, which has no `openat2`.
fn read_small_file_in_root(root: &Path, relative: &str, max: usize) -> Option<String> {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    let root_c = CString::new(root.as_os_str().as_bytes()).ok()?;
    let relative_c = CString::new(relative).ok()?;
    // SAFETY: both strings are valid C strings, and each descriptor is owned as soon as it is returned.
    let handle = unsafe {
        let dir = libc::open(root_c.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC);
        if dir < 0 {
            return None;
        }
        let dir = OwnedFd::from_raw_fd(dir);
        let mut how: libc::open_how = std::mem::zeroed();
        how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
        how.resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS;
        let fd = libc::syscall(libc::SYS_openat2, dir.as_raw_fd(), relative_c.as_ptr(), &how, size_of::<libc::open_how>());
        if fd < 0 {
            return None;
        }
        fs::File::from_raw_fd(fd as i32)
    };
    let meta = handle.metadata().ok()?;
    // A real namespace file has a few bytes. A regular file of size zero may be a kernel
    // pseudo-file such as /proc/kmsg, whose read blocks or consumes what it returns.
    if !meta.is_file() || meta.len() == 0 || meta.len() > max as u64 {
        return None;
    }
    // The handle pins the inode that was just checked. Reopening through it cannot reach another file.
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(format!("/proc/self/fd/{}", handle.as_raw_fd())).ok()?;
    let mut text = String::new();
    file.take(max as u64).read_to_string(&mut text).ok()?;
    Some(text)
}

fn container_id(cgroup: &str) -> Option<String> {
    cgroup.split('/').rev().find_map(|segment| {
        let s = segment.strip_suffix(".scope").unwrap_or(segment);
        let s = s.rsplit('-').next().unwrap_or(s);
        (s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())).then(|| s.to_string())
    })
}

/// Picks the cgroup path that names the unit or the pod: the v2 line, else the
/// systemd hierarchy on a v1 host, else the first line.
fn cgroup_path(text: &str) -> String {
    let path = |line: &str| line.splitn(3, ':').nth(2).unwrap_or("").to_string();
    text.lines()
        .find(|l| l.starts_with("0::"))
        .or_else(|| text.lines().find(|l| l.contains(":name=systemd:")))
        .or_else(|| text.lines().next())
        .map(path)
        .unwrap_or_default()
}

pub(crate) fn read_proc_cached(
    root: &ProcRoot,
    pid: u32,
    views: &mut HashMap<u32, Rc<NetnsView>>,
) -> Result<ProcInfo, ProcError> {
    let dir = root.0.join(pid.to_string());
    let stat = fs::read_to_string(dir.join("stat")).map_err(|_| ProcError::Vanished)?;
    // The comm field may itself contain spaces and parentheses, so split after the last one.
    let (head, tail) = stat.rsplit_once(')').ok_or(ProcError::Vanished)?;
    let comm = head.split_once('(').map(|(_, c)| c.to_string()).unwrap_or_default();
    let start_ticks = tail
        .split_whitespace()
        .nth(19)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ProcError::Denied("stat: no start time".to_string()))?;

    let netns_link = fs::read_link(dir.join("ns/net")).map_err(|e| classify(&dir, "ns/net", &e))?;
    let netns = netns_link
        .to_string_lossy()
        .trim_start_matches("net:[")
        .trim_end_matches(']')
        .parse()
        .map_err(|_| ProcError::Denied(format!("ns/net: unexpected link {}", netns_link.display())))?;

    let mut inodes = Vec::new();
    for entry in fs::read_dir(dir.join("fd")).map_err(|e| classify(&dir, "fd", &e))?.flatten() {
        if let Ok(target) = fs::read_link(entry.path())
            && let Some(inode) = target.to_string_lossy().strip_prefix("socket:[").and_then(|s| s.strip_suffix(']'))
            && let Ok(inode) = inode.parse::<u64>()
        {
            inodes.push(inode);
        }
    }

    let view = match views.get(&netns) {
        Some(v) => Rc::clone(v),
        None => {
            let v = Rc::new(read_view(&dir)?);
            views.insert(netns, Rc::clone(&v));
            v
        }
    };

    let mut listen: Vec<SockAddr> =
        inodes.iter().filter_map(|i| view.listening.get(i)).flat_map(|raw| expand_listen(*raw, &view)).collect();
    listen.sort_unstable();
    listen.dedup();
    let mut established: Vec<(SockAddr, SockAddr)> =
        inodes.iter().filter_map(|i| view.established.get(i)).copied().collect();
    established.sort_unstable();

    let environ = fs::read(dir.join("environ"))
        .map(|b| split_nul(&b).into_iter().filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect())
        .unwrap_or_default();
    let cgroup = cgroup_path(&fs::read_to_string(dir.join("cgroup")).unwrap_or_default());
    let k8s_namespace = read_small_file_in_root(&dir.join("root"), "var/run/secrets/kubernetes.io/serviceaccount/namespace", 253)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(ProcInfo {
        pid,
        start_ticks,
        netns,
        comm,
        // A kernel thread has no executable.
        exe: fs::read_link(dir.join("exe")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        cmdline: fs::read(dir.join("cmdline")).map(|b| split_nul(&b)).unwrap_or_default(),
        environ,
        container_id: container_id(&cgroup),
        cgroup,
        listen,
        established,
        k8s_namespace,
    })
}

/// Reads one process. `Vanished` when it exited first, `Denied` when it exists and cannot be read.
pub fn read_proc(root: &ProcRoot, pid: u32) -> Result<ProcInfo, ProcError> {
    read_proc_cached(root, pid, &mut HashMap::new())
}
