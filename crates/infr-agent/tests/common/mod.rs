//! Builds a fake `/proc` tree in a temporary directory, in the kernel's own file formats.
#![allow(dead_code)]

use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use infr_agent::discovery::{HostIdent, ProcRoot};

pub const MACHINE_ID: &str = "b0a1c2d3e4f5061728394a5b6c7d8e9f";
pub const BOOT_ID: &str = "5f0c1e2d-3b4a-4c5d-8e9f-0a1b2c3d4e5f";
pub const HOST_NETNS: u32 = 4026531840;

pub fn host() -> HostIdent {
    HostIdent { machine_id: MACHINE_ID.into(), boot_id: BOOT_ID.into(), scope: "default".into() }
}

/// One TCP socket row as `/proc/<pid>/net/tcp` or `tcp6` shows it.
#[derive(Clone)]
pub struct Sock {
    pub local: (IpAddr, u16),
    pub remote: (IpAddr, u16),
    pub listening: bool,
    pub inode: u64,
}

pub fn listen(ip: &str, port: u16, inode: u64) -> Sock {
    let ip: IpAddr = ip.parse().unwrap();
    let any: IpAddr = if ip.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    Sock { local: (ip, port), remote: (any, 0), listening: true, inode }
}

pub fn established(local: &str, remote: &str, inode: u64) -> Sock {
    let l: std::net::SocketAddr = local.parse().unwrap();
    let r: std::net::SocketAddr = remote.parse().unwrap();
    Sock { local: (l.ip(), l.port()), remote: (r.ip(), r.port()), listening: false, inode }
}

#[derive(Clone)]
pub struct Proc {
    pub pid: u32,
    pub exe: &'static str,
    pub comm: &'static str,
    pub cmdline: Vec<&'static str>,
    pub env: Vec<(&'static str, &'static str)>,
    pub cgroup: &'static str,
    pub start_ticks: u64,
    pub netns: u32,
    pub socks: Vec<Sock>,
    pub local4: Vec<&'static str>,
    pub local6: Vec<&'static str>,
    pub k8s_namespace: Option<&'static str>,
}

impl Proc {
    pub fn new(pid: u32, exe: &'static str, cgroup: &'static str) -> Proc {
        let comm = exe.rsplit('/').next().unwrap();
        Proc {
            pid,
            exe,
            comm,
            cmdline: vec![exe],
            env: vec![],
            cgroup,
            start_ticks: 1000 + u64::from(pid),
            netns: HOST_NETNS,
            socks: vec![],
            local4: vec!["127.0.0.1", "10.77.0.12"],
            local6: vec!["::1", "fd77::12"],
            k8s_namespace: None,
        }
    }
    pub fn env(mut self, k: &'static str, v: &'static str) -> Proc { self.env.push((k, v)); self }
    pub fn sock(mut self, s: Sock) -> Proc { self.socks.push(s); self }
    pub fn k8s(mut self, ns: &'static str) -> Proc { self.k8s_namespace = Some(ns); self }
    pub fn netns(mut self, ns: u32) -> Proc { self.netns = ns; self }
    pub fn comm(mut self, comm: &'static str) -> Proc { self.comm = comm; self }
}

/// The kernel prints each 32-bit word of an address as a native-endian integer in hex.
fn hex_addr(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => format!("{:08X}", u32::from_le_bytes(v4.octets())),
        IpAddr::V6(v6) => v6.octets().chunks(4).map(|w| format!("{:08X}", u32::from_le_bytes([w[0], w[1], w[2], w[3]]))).collect(),
    }
}

fn tcp_table(socks: &[Sock], v6: bool) -> String {
    let mut out = String::from(
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
    );
    for (i, s) in socks.iter().filter(|s| s.local.0.is_ipv6() == v6).enumerate() {
        out.push_str(&format!(
            "{:4}: {}:{:04X} {}:{:04X} {} 00000000:00000000 00:00000000 00000000     0        0 {} 1 0000000000000000 100 0 0 10 0\n",
            i,
            hex_addr(s.local.0),
            s.local.1,
            hex_addr(s.remote.0),
            s.remote.1,
            if s.listening { "0A" } else { "01" },
            s.inode,
        ));
    }
    out
}

fn fib_trie(local4: &[&str]) -> String {
    let mut out = String::new();
    for table in ["Main", "Local"] {
        out.push_str(&format!("{table}:\n  +-- 0.0.0.0/0 3 0 5\n"));
        for ip in local4 {
            out.push_str(&format!("     |-- {ip}\n        /32 host LOCAL\n"));
        }
        out.push_str("     |-- 10.77.0.255\n        /32 link BROADCAST\n");
    }
    out
}

fn if_inet6(local6: &[&str]) -> String {
    let mut out = String::from("fe800000000000005054007700000012 03 40 20 80     eth1\n");
    for ip in local6 {
        let v6: Ipv6Addr = ip.parse().unwrap();
        let hex: String = v6.octets().iter().map(|b| format!("{b:02x}")).collect();
        let scope = if v6.is_loopback() { "10" } else { "00" };
        out.push_str(&format!("{hex} 02 40 {scope} 80     eth1\n"));
    }
    out
}

pub struct Tree {
    dir: tempfile::TempDir,
    procs: std::cell::RefCell<Vec<Proc>>,
}

impl Tree {
    pub fn new() -> Tree { Tree { dir: tempfile::tempdir().unwrap(), procs: Default::default() } }
    pub fn root(&self) -> ProcRoot { ProcRoot(self.dir.path().to_path_buf()) }
    pub fn path(&self, pid: u32) -> PathBuf { self.dir.path().join(pid.to_string()) }

    pub fn add(&self, p: &Proc) -> &Tree {
        let d = self.path(p.pid);
        fs::create_dir_all(d.join("fd")).unwrap();
        fs::create_dir_all(d.join("net")).unwrap();
        fs::create_dir_all(d.join("ns")).unwrap();
        fs::write(d.join("cmdline"), p.cmdline.join("\0") + "\0").unwrap();
        let env: String = p.env.iter().map(|(k, v)| format!("{k}={v}\0")).collect();
        fs::write(d.join("environ"), env).unwrap();
        fs::write(d.join("cgroup"), format!("0::{}\n", p.cgroup)).unwrap();
        // Field 22 is the start time. The comm field may contain spaces and parentheses.
        fs::write(
            d.join("stat"),
            format!("{} ({}) S 1 {} {} 0 -1 4194560 100 0 0 0 1 1 0 0 20 0 1 0 {} 1000000 100 18446744073709551615\n", p.pid, p.comm, p.pid, p.pid, p.start_ticks),
        )
        .unwrap();
        symlink(p.exe, d.join("exe")).unwrap();
        symlink(format!("net:[{}]", p.netns), d.join("ns/net")).unwrap();
        for (i, s) in p.socks.iter().enumerate() {
            symlink(format!("socket:[{}]", s.inode), d.join("fd").join((i + 3).to_string())).unwrap();
        }
        symlink("/dev/null", d.join("fd/0")).unwrap();
        fs::write(d.join("net/fib_trie"), fib_trie(&p.local4)).unwrap();
        fs::write(d.join("net/if_inet6"), if_inet6(&p.local6)).unwrap();
        if let Some(ns) = p.k8s_namespace {
            let sa = d.join("root/var/run/secrets/kubernetes.io/serviceaccount");
            fs::create_dir_all(&sa).unwrap();
            fs::write(sa.join("namespace"), ns).unwrap();
        }
        self.procs.borrow_mut().push(p.clone());
        self.write_socket_tables(p.netns);
        self
    }

    /// As in the kernel, every process sees the sockets of its whole network namespace.
    fn write_socket_tables(&self, netns: u32) {
        let procs = self.procs.borrow();
        let members: Vec<&Proc> = procs.iter().filter(|p| p.netns == netns).collect();
        let socks: Vec<Sock> = members.iter().flat_map(|p| p.socks.clone()).collect();
        for p in members {
            let net = self.path(p.pid).join("net");
            fs::write(net.join("tcp"), tcp_table(&socks, false)).unwrap();
            fs::write(net.join("tcp6"), tcp_table(&socks, true)).unwrap();
        }
    }

    /// A directory with nothing readable in it, as left by a process that just exited.
    pub fn add_vanished(&self, pid: u32) -> &Tree {
        fs::create_dir_all(self.path(pid)).unwrap();
        self
    }

    /// Makes one file of an existing process unreadable.
    pub fn deny(&self, pid: u32, file: &str) -> &Tree {
        fs::set_permissions(self.path(pid).join(file), fs::Permissions::from_mode(0o000)).unwrap();
        self
    }
}

pub fn is_root() -> bool {
    Path::new("/proc/self/status").exists() && fs::read_to_string("/proc/self/status").unwrap().lines().any(|l| l.starts_with("Uid:\t0\t"))
}
