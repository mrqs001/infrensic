//! One scan of `/proc`: every process, and every listening socket with the processes that hold it.
//!
//! A scan reads only `/proc/<pid>` entries of the agent's own `/proc`. It never follows a
//! process's `root` or `cwd`, so nothing a container controls is opened. From a command line
//! it keeps one thing, and only for a known interpreter: the file name of the script it runs.
//!
//! A process is read in several steps, and it can exit, be replaced by another with its PID,
//! or start another program between two of them. So what identifies it is read first and
//! again last, and a sample that changed in between is thrown away and counted.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use infr_model::SockAddr;
use infr_model::v2::{ProcessKey, ProcessState, Published, Scope, ScopeResult};

use crate::discovery::ProcRoot;

/// What one scan may spend. A scope that runs out is reported incomplete, with the reason.
#[derive(Clone, Debug)]
pub struct Budget {
    pub max_processes: usize,
    /// A process with more open files than this may hold sockets the scan did not see.
    pub max_fds_per_process: usize,
    /// For one file of a socket table.
    pub max_table_bytes: u64,
    /// The addresses of one family in one namespace that a wildcard socket is said to reach.
    pub max_local_addresses: usize,
    pub max_ns: u64,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget { max_processes: 20_000, max_fds_per_process: 4_096, max_table_bytes: 16 << 20, max_local_addresses: 256, max_ns: 2_000_000_000 }
    }
}

/// What the agent knows about the host before it scans.
#[derive(Clone, Debug)]
pub struct HostFacts {
    pub boot_id: String,
    /// The kernel's clock ticks per second, which process start times are counted in.
    pub ticks_per_second: u64,
    /// The network namespace of the host itself.
    pub host_netns: u64,
}

/// A listening socket as one scan found it. The scan that first saw it is the ledger's to add.
#[derive(Clone, Debug, PartialEq)]
pub struct Listening {
    pub netns: u64,
    pub inode: u64,
    pub bind: SockAddr,
    /// Known only where the kernel's own rule decides it: another socket has the port for IPv4.
    pub v6only: Option<bool>,
    pub addresses: Vec<SockAddr>,
    pub holders: Vec<ProcessKey>,
    pub holders_complete: bool,
}

/// A connected socket as one scan found it: established, or on its way to closed and not there yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Established {
    pub netns: u64,
    /// The kernel's name for its state: `established`, or one of the half-closed states.
    pub state: &'static str,
    pub inode: u64,
    pub local: SockAddr,
    pub peer: SockAddr,
    pub holders: Vec<ProcessKey>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub started_boot_ns: u64,
    pub ended_boot_ns: u64,
    /// In PID order.
    pub processes: Vec<ProcessState>,
    /// In order of namespace and inode.
    pub listeners: Vec<Listening>,
    /// Read from the same tables in the same pass as the listening ones, so one verdict for a
    /// namespace's sockets covers both.
    pub established: Vec<Established>,
    /// When each namespace's socket table was read, on the boot clock. A close reported after
    /// that is of a socket the table still had.
    pub table_read_at: BTreeMap<u64, u64>,
    /// Every socket some process has open, by inode. A socket's inode number is the same
    /// whichever namespace the socket or the process is in.
    pub held_sockets: BTreeSet<u64>,
    pub scopes: Vec<ScopeResult>,
}

const PF_KTHREAD: u64 = 0x0020_0000;
const MAX_STAT_BYTES: u64 = 4_096;
const MAX_CGROUP_BYTES: u64 = 64 << 10;
const MAX_CMDLINE_BYTES: u64 = 4_096;
const MAX_SCRIPT_NAME: usize = 64;

/// Programs whose first plain argument is the script they run.
fn is_interpreter(exe: &str) -> bool {
    let base = exe.rsplit('/').next().unwrap_or(exe);
    let stem = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    matches!(stem, "python" | "node" | "nodejs" | "ruby" | "perl" | "php" | "bash" | "sh" | "dash" | "zsh" | "deno" | "bun" | "lua")
}

/// The file name of the script an interpreter was started with, if its arguments name one.
///
/// What an argument means depends on the options before it, and no list of options is
/// complete. So this keeps a name only when the argument itself reads as a file: an absolute
/// path, or a name with a script's ending. And it gives up at any option that is known to
/// take code, a module or a file of its own.
fn script_of(cmdline: &[u8]) -> Option<String> {
    const GIVE_UP: [&str; 13] = ["-c", "-e", "-s", "-p", "-m", "-r", "-i", "-", "--", "--eval", "--print", "--require", "--import"];
    const ENDINGS: [&str; 11] = [".py", ".js", ".mjs", ".cjs", ".ts", ".rb", ".pl", ".php", ".sh", ".lua", ".bash"];
    for arg in cmdline.split(|b| *b == 0).skip(1) {
        let arg = std::str::from_utf8(arg).ok()?;
        if GIVE_UP.contains(&arg) {
            return None;
        }
        if arg.is_empty() || arg.starts_with('-') {
            continue;
        }
        let plain = arg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
        let name = arg.rsplit('/').next().unwrap_or(arg);
        let is_file = arg.starts_with('/') || ENDINGS.iter().any(|e| name.ends_with(e));
        if plain && is_file && !name.is_empty() && name.len() <= MAX_SCRIPT_NAME {
            return Some(name.to_string());
        }
        // Not known to be a file. It may be an option's value, so keep looking, but a bare
        // word is never taken for a script.
    }
    None
}

fn read_capped(path: &Path, max: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    let over = bytes.len() as u64 > max;
    bytes.truncate(max as usize);
    Ok((bytes, over))
}

fn link_number(path: &Path, prefix: &str) -> Option<u64> {
    let link = fs::read_link(path).ok()?;
    link.to_str()?.strip_prefix(prefix)?.strip_suffix(']')?.parse().ok()
}

fn is_container_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The container a cgroup path is in, by the forms the runtimes themselves make. The outermost
/// one counts: what a container names its own child cgroups is its business.
fn container_in(path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (i, segment) in segments.iter().enumerate() {
        // A scope a runtime asked systemd for. A runtime's monitor has a scope of its own,
        // named after the container and not part of it.
        for prefix in ["docker-", "cri-containerd-", "crio-", "libpod-"] {
            if let Some(id) = segment.strip_prefix(prefix).and_then(|rest| rest.strip_suffix(".scope"))
                && is_container_id(id)
            {
                return Some(id.to_string());
            }
        }
        // A directory a runtime made itself: the ID alone, under the runtime's own parent.
        let runtime_parent = i > 0 && (segments[0].starts_with("kubepods") || matches!(segments[i - 1], "docker" | "libpod_parent" | "crio"));
        if runtime_parent && is_container_id(segment) {
            return Some(segment.to_string());
        }
    }
    None
}

/// The cgroup path that names the unit or the pod, and the container if any hierarchy names one.
/// A newer host has one line. An older one has a line per controller, and the unit can be in
/// one while the container is in another.
fn cgroup_of(text: &str) -> (String, Option<String>) {
    let path = |line: &str| line.splitn(3, ':').nth(2).unwrap_or("").to_string();
    let main = text.lines().find(|l| l.starts_with("0::")).or_else(|| text.lines().find(|l| l.contains(":name=systemd:"))).or_else(|| text.lines().next()).map(path).unwrap_or_default();
    let container = container_in(&main).or_else(|| text.lines().find_map(|l| container_in(&path(l))));
    (main, container)
}

struct Stat {
    comm: String,
    state: u8,
    flags: u64,
    start_ticks: u64,
}

/// `Ok(None)` when the entry is gone. `Err` when it is there and cannot be made sense of.
fn read_stat(dir: &Path) -> Result<Option<Stat>, ()> {
    let bytes = match read_capped(&dir.join("stat"), MAX_STAT_BYTES) {
        Ok((bytes, _)) => bytes,
        // ESRCH is what a read gives when the process exits between the open and the read.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => return Ok(None),
        Err(_) => return Err(()),
    };
    // The command name can hold anything, spaces, parentheses and bytes that are not text
    // included. It ends at the last closing parenthesis.
    let (Some(open), Some(close)) = (bytes.iter().position(|b| *b == b'('), bytes.iter().rposition(|b| *b == b')')) else { return Err(()) };
    let tail = String::from_utf8_lossy(&bytes[close + 1..]).into_owned();
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let (Some(state), Some(flags), Some(start_ticks)) = (fields.first().and_then(|s| s.bytes().next()), fields.get(6).and_then(|f| f.parse::<u64>().ok()), fields.get(19).and_then(|f| f.parse::<u64>().ok())) else { return Err(()) };
    Ok(Some(Stat { comm: String::from_utf8_lossy(&bytes[open + 1..close]).into_owned(), state, flags, start_ticks }))
}

enum Read1 {
    Process(Box<ProcessState>, Vec<u64>, bool),
    /// A kernel thread, a process all of whose threads have ended, or one that exited while it was being read.
    NotOne,
    Unreadable,
}

/// A thread of the process that is still running, when the one that started it has ended.
/// The process lives on in its other threads, and the kernel shows its files only through them.
fn live_thread(dir: &Path, pid: u32) -> Option<PathBuf> {
    let mut tids: Vec<u32> = fs::read_dir(dir.join("task")).ok()?.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|tid| *tid != pid).collect();
    tids.sort_unstable();
    tids.into_iter().map(|tid| dir.join("task").join(tid.to_string())).find(|task| matches!(read_stat(task), Ok(Some(stat)) if !matches!(stat.state, b'Z' | b'X')))
}

fn read_process(dir: &Path, pid: u32, facts: &HostFacts, budget: &Budget) -> Read1 {
    let stat = match read_stat(dir) {
        Ok(Some(stat)) => stat,
        Ok(None) => return Read1::NotOne,
        Err(()) => return Read1::Unreadable,
    };
    if stat.flags & PF_KTHREAD != 0 || stat.state == b'X' {
        return Read1::NotOne;
    }
    let detail = if stat.state == b'Z' {
        match live_thread(dir, pid) {
            Some(task) => task,
            None => return Read1::NotOne,
        }
    } else {
        dir.to_path_buf()
    };
    // Gone between two reads is an exit. Still there and not readable is a process the scan missed.
    let missed = || if matches!(read_stat(dir), Ok(None)) { Read1::NotOne } else { Read1::Unreadable };
    let Some(netns) = link_number(&detail.join("ns/net"), "net:[") else { return missed() };
    let Ok(exe) = fs::read_link(detail.join("exe")) else { return missed() };
    let exe = exe.to_string_lossy().into_owned();
    let Ok((cgroup, _)) = read_capped(&dir.join("cgroup"), MAX_CGROUP_BYTES) else { return missed() };
    let (cgroup, container_id) = cgroup_of(&String::from_utf8_lossy(&cgroup));
    let Ok(meta) = fs::metadata(dir) else { return missed() };

    let mut sockets = Vec::new();
    let mut fds_complete = true;
    match fs::read_dir(detail.join("fd")) {
        Ok(entries) => {
            for (n, entry) in entries.enumerate() {
                if n >= budget.max_fds_per_process {
                    fds_complete = false;
                    break;
                }
                let Ok(entry) = entry else {
                    fds_complete = false;
                    continue;
                };
                match fs::read_link(entry.path()) {
                    Ok(link) => sockets.extend(link.to_str().and_then(|l| l.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok())),
                    // The file was closed between the listing and the look.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => fds_complete = false,
                }
            }
        }
        Err(_) => fds_complete = false,
    }

    // Only an interpreter's command line is read at all, and only if it can be read whole.
    let published = if is_interpreter(&exe) {
        let whole = read_capped(&detail.join("cmdline"), MAX_CMDLINE_BYTES).ok().filter(|(_, over)| !over);
        whole.and_then(|(bytes, _)| script_of(&bytes)).map(|name| Published { source: "argv:script".to_string(), name }).into_iter().collect()
    } else {
        Vec::new()
    };

    // The same process, running the same program in the same namespace, as when the reading began?
    match read_stat(dir) {
        Ok(Some(again)) if again.start_ticks == stat.start_ticks && again.comm == stat.comm && link_number(&detail.join("ns/net"), "net:[") == Some(netns) => {}
        Ok(None) => return Read1::NotOne,
        _ => return Read1::Unreadable,
    }
    let state = ProcessState {
        key: ProcessKey { boot_id: facts.boot_id.clone(), pid, start_ticks: stat.start_ticks },
        start_boot_ns: (u128::from(stat.start_ticks) * 1_000_000_000 / u128::from(facts.ticks_per_second.max(1))) as u64,
        start_uncertain: false,
        comm: stat.comm,
        uid: meta.uid(),
        container_id,
        cgroup,
        netns,
        host_netns: netns == facts.host_netns,
        exe,
        published,
    };
    Read1::Process(Box::new(state), sockets, fds_complete)
}

/// Reads one process now, by PID. `None` when it has gone or cannot be read.
pub fn read_one(root: &ProcRoot, pid: u32, facts: &HostFacts, budget: &Budget) -> Option<ProcessState> {
    let dir = root.0.join(pid.to_string());
    // What it is and where it runs, and nothing about what it has open: this is asked on
    // behalf of an event, which any program can cause as often as it likes.
    let budget = &Budget { max_fds_per_process: 0, ..budget.clone() };
    // Twice, as a scan does: an event often names a process at the moment it starts its program.
    let read = match read_process(&dir, pid, facts, budget) {
        Read1::Unreadable => read_process(&dir, pid, facts, budget),
        read => read,
    };
    match read {
        Read1::Process(state, _, _) => Some(*state),
        _ => None,
    }
}

/// The kernel prints each 32-bit word of an address as a native-endian integer in hex.
fn parse_hex_addr(text: &str) -> Option<SockAddr> {
    let (ip, port) = text.rsplit_once(':')?;
    let word = |s: &str| u32::from_str_radix(s, 16).ok().map(u32::to_ne_bytes);
    let ip = match ip.len() {
        8 => IpAddr::V4(Ipv4Addr::from(word(ip)?)),
        32 => {
            let mut bytes = [0u8; 16];
            for i in 0..4 {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&word(&ip[i * 8..i * 8 + 8])?);
            }
            IpAddr::V6(Ipv6Addr::from(bytes))
        }
        _ => return None,
    };
    // Kept as the kernel has it: a socket bound to every IPv6 address is not one bound to every IPv4 address.
    Some(SockAddr { ip, port: u16::from_str_radix(port, 16).ok()? })
}

/// The listening sockets of one network namespace, by inode, and its own addresses.
#[derive(Default)]
struct Table {
    listening: BTreeMap<u64, SockAddr>,
    /// Connected sockets: inode, local and peer address, and state.
    connected: Vec<(u64, SockAddr, SockAddr, &'static str)>,
    local4: Vec<Ipv4Addr>,
    local6: Vec<Ipv6Addr>,
    /// Ports that a socket bound to an IPv4 address listens on.
    v4_ports: BTreeSet<u16>,
    /// Read, and short of something: said in the namespace's verdict.
    short: Option<String>,
}

impl Table {
    /// Reads namespace `netns` through the process in `dir`, which was in it a moment ago.
    fn read(dir: &Path, netns: u64, budget: &Budget) -> Result<Table, String> {
        let net = dir.join("net");
        let mut table = Table::default();
        let absent = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
        // A host with IPv6 turned off has no tcp6 and no if_inet6 at all.
        for (file, required) in [("tcp", true), ("tcp6", false)] {
            let (bytes, over) = match read_capped(&net.join(file), budget.max_table_bytes) {
                Ok(read) => read,
                Err(e) if absent(&e) && !required => continue,
                Err(e) => return Err(format!("net/{file}: {}", e.kind())),
            };
            if over {
                return Err(format!("budget: net/{file} is larger than {} bytes", budget.max_table_bytes));
            }
            for line in String::from_utf8_lossy(&bytes).lines().skip(1) {
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() < 10 {
                    continue;
                }
                let (Some(local), Some(peer), Ok(inode)) = (parse_hex_addr(f[1]), parse_hex_addr(f[2]), f[9].parse::<u64>()) else { continue };
                match f[3] {
                    "0A" => {
                        if local.ip.is_ipv4() {
                            table.v4_ports.insert(local.port);
                        }
                        table.listening.insert(inode, local);
                    }
                    // A handshake that has not finished is not a connection yet and may never
                    // be one. Closed, or waiting out its last minutes, is one no longer.
                    state => {
                        let name = match state {
                            "01" => "established",
                            "04" => "fin_wait1",
                            "05" => "fin_wait2",
                            "08" => "close_wait",
                            "09" => "last_ack",
                            "0B" => "closing",
                            _ => continue,
                        };
                        table.connected.push((inode, SockAddr::new(local.ip, local.port), SockAddr::new(peer.ip, peer.port), name));
                    }
                }
            }
        }
        let text = |file: &str| match read_capped(&net.join(file), budget.max_table_bytes) {
            Ok((bytes, false)) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Ok((_, true)) => Err(format!("budget: net/{file} is larger than {} bytes", budget.max_table_bytes)),
            Err(e) if absent(&e) => Ok(String::new()),
            Err(e) => Err(format!("net/{file}: {}", e.kind())),
        };
        table.local4 = crate::discovery::parse_fib_trie(&text("fib_trie")?);
        table.local6 = crate::discovery::parse_if_inet6(&text("if_inet6")?);
        if table.local4.len() > budget.max_local_addresses || table.local6.len() > budget.max_local_addresses {
            table.local4.truncate(budget.max_local_addresses);
            table.local6.truncate(budget.max_local_addresses);
            table.short = Some(format!("budget: more than {} local addresses", budget.max_local_addresses));
        }
        // A file that was not there may mean the family is off, or that the process this was
        // read through exited part of the way. Only the first is an answer.
        if !matches!(read_stat(dir), Ok(Some(_))) {
            return Err("the process it was read through exited".to_string());
        }
        // A process can move to another namespace. Read through one that moved, this would be
        // the other namespace's table under this one's name.
        if link_number(&dir.join("ns/net"), "net:[") != Some(netns) {
            return Err("the process it was read through changed namespace".to_string());
        }
        Ok(table)
    }

    /// Whether a socket bound to every IPv6 address is known to take IPv6 only: another socket
    /// listens on the port for IPv4, and the kernel does not let both take it.
    fn v6only(&self, bind: SockAddr) -> Option<bool> {
        (matches!(bind.ip, IpAddr::V6(ip) if ip.is_unspecified()) && self.v4_ports.contains(&bind.port)).then_some(true)
    }

    /// What a bind address reaches in this namespace.
    fn reaches(&self, bind: SockAddr) -> Vec<SockAddr> {
        let v4 = || self.local4.iter().map(move |a| SockAddr::new(IpAddr::V4(*a), bind.port));
        let v6 = || self.local6.iter().map(move |a| SockAddr::new(IpAddr::V6(*a), bind.port));
        match bind.ip {
            IpAddr::V4(ip) if ip.is_unspecified() => v4().collect(),
            IpAddr::V6(ip) if ip.is_unspecified() && self.v6only(bind) == Some(true) => v6().collect(),
            // Unless it was told otherwise, which nothing here can see, it takes IPv4 clients too.
            IpAddr::V6(ip) if ip.is_unspecified() => v6().chain(v4()).collect(),
            ip => vec![SockAddr::new(ip, bind.port)],
        }
    }
}

/// Scans `/proc` once. `now` reads the boot clock, in nanoseconds.
pub fn snapshot(root: &ProcRoot, facts: &HostFacts, budget: &Budget, now: &dyn Fn() -> u64) -> Snapshot {
    let started = now();
    let mut cut: Option<String> = None;
    let mut pids: Vec<u32> = Vec::new();
    match fs::read_dir(&root.0) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) => pids.extend(entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok())),
                    Err(_) => cut = Some("the process list could not be read".to_string()),
                }
            }
        }
        Err(_) => cut = Some("the process list could not be read".to_string()),
    }
    pids.sort_unstable();

    let mut processes = Vec::new();
    let mut unreadable = 0usize;
    // The socket table of each namespace, or why it could not be read. Which sockets each
    // process holds, whichever namespace they are in. Whether every process's open files
    // were all looked at.
    let mut tables: BTreeMap<u64, Result<Table, String>> = BTreeMap::new();
    let mut held: BTreeMap<u64, BTreeSet<ProcessKey>> = BTreeMap::new();
    let mut table_read_at: BTreeMap<u64, u64> = BTreeMap::new();
    let mut files_complete = true;

    for pid in pids {
        if processes.len() >= budget.max_processes {
            cut = Some(format!("budget: more than {} processes", budget.max_processes));
            break;
        }
        if now().saturating_sub(started) > budget.max_ns {
            cut = Some("budget: the scan ran out of time".to_string());
            break;
        }
        let dir = root.0.join(pid.to_string());
        // Read twice if the first reading caught it changing.
        let read = match read_process(&dir, pid, facts, budget) {
            Read1::Unreadable => read_process(&dir, pid, facts, budget),
            read => read,
        };
        match read {
            Read1::NotOne => {}
            Read1::Unreadable => unreadable += 1,
            Read1::Process(state, sockets, fds_complete) => {
                // One process's view of its namespace is enough. Another is tried only if that one failed.
                if !matches!(tables.get(&state.netns), Some(Ok(_))) {
                    table_read_at.insert(state.netns, now());
                    tables.insert(state.netns, Table::read(&dir, state.netns, budget));
                }
                files_complete &= fds_complete;
                for inode in sockets {
                    held.entry(inode).or_default().insert(state.key.clone());
                }
                processes.push(*state);
            }
        }
    }

    let all_listed = cut.is_none() && unreadable == 0;
    let mut scopes = vec![ScopeResult {
        scope: Scope::Processes,
        complete: all_listed,
        reason: cut.clone().or_else(|| (unreadable > 0).then(|| format!("{unreadable} process{} could not be read", if unreadable == 1 { "" } else { "es" }))),
    }];
    // A socket with no holder among these is held by nobody only if every process was listed
    // and every one's files were read.
    let files_complete = all_listed && files_complete;
    scopes.push(ScopeResult { scope: Scope::OpenFiles, complete: files_complete, reason: (!files_complete).then(|| "not every process's open files were read".to_string()) });
    let mut listeners = Vec::new();
    let mut established = Vec::new();
    for (netns, table) in &tables {
        match table {
            Ok(table) => {
                scopes.push(ScopeResult { scope: Scope::Sockets { netns: *netns }, complete: table.short.is_none(), reason: table.short.clone() });
                for (inode, bind) in &table.listening {
                    listeners.push(Listening {
                        netns: *netns,
                        inode: *inode,
                        bind: *bind,
                        v6only: table.v6only(*bind),
                        addresses: table.reaches(*bind),
                        holders: held.get(inode).map(|h| h.iter().cloned().collect()).unwrap_or_default(),
                        holders_complete: files_complete,
                    });
                }
                for (inode, local, peer, state) in &table.connected {
                    established.push(Established { netns: *netns, state, inode: *inode, local: *local, peer: *peer, holders: held.get(inode).map(|h| h.iter().cloned().collect()).unwrap_or_default() });
                }
            }
            Err(reason) => scopes.push(ScopeResult { scope: Scope::Sockets { netns: *netns }, complete: false, reason: Some(reason.clone()) }),
        }
    }
    Snapshot { started_boot_ns: started, ended_boot_ns: now().max(started + 1), processes, listeners, established, table_read_at, held_sockets: held.into_keys().collect(), scopes }
}
