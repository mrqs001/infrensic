//! One scan of `/proc`, on trees built by hand.

use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::PathBuf;

use infr_agent::discovery::ProcRoot;
use infr_agent::v2::snapshot::{Budget, HostFacts, Snapshot, snapshot};
use infr_model::SockAddr;
use infr_model::v2::{ProcessKey, Published, Scope};

const HOST_NETNS: u64 = 4_026_531_840;
/// The header of `/proc/net/tcp`, and one listening socket per call to `listening`.
const TCP_HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";

fn listening(hex_addr: &str, inode: u64) -> String {
    format!("   0: {hex_addr} 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 {inode} 1 0000000000000000 100 0 0 10 0\n")
}

struct Tree(tempfile::TempDir);

struct Proc<'a> {
    pid: u32,
    start_ticks: u64,
    exe: &'a str,
    cgroup: &'a str,
    netns: u64,
    args: &'a [&'a str],
    sockets: &'a [u64],
}

impl Tree {
    fn new() -> Tree {
        Tree(tempfile::tempdir().unwrap())
    }

    fn root(&self) -> ProcRoot {
        ProcRoot(self.0.path().to_path_buf())
    }

    fn dir(&self, pid: u32) -> PathBuf {
        self.0.path().join(pid.to_string())
    }

    /// `flags` is the kernel's process flags word, where 0x200000 marks a kernel thread.
    fn stat(&self, pid: u32, comm: &str, state: char, flags: u32, start_ticks: u64) {
        fs::create_dir_all(self.dir(pid)).unwrap();
        fs::write(self.dir(pid).join("stat"), format!("{pid} ({comm}) {state} 1 {pid} {pid} 0 -1 {flags} 0 0 0 0 0 0 0 0 20 0 1 0 {start_ticks} 1000 100 0\n")).unwrap();
    }

    fn add(&self, p: Proc) {
        let dir = self.dir(p.pid);
        let comm = p.exe.rsplit('/').next().unwrap();
        self.stat(p.pid, comm, 'S', 0x0040_0000, p.start_ticks);
        symlink(p.exe, dir.join("exe")).unwrap();
        fs::write(dir.join("cgroup"), format!("0::{}\n", p.cgroup)).unwrap();
        fs::create_dir_all(dir.join("ns")).unwrap();
        symlink(format!("net:[{}]", p.netns), dir.join("ns/net")).unwrap();
        fs::write(dir.join("cmdline"), p.args.iter().map(|a| format!("{a}\0")).collect::<String>()).unwrap();
        fs::create_dir_all(dir.join("fd")).unwrap();
        for (n, inode) in p.sockets.iter().enumerate() {
            symlink(format!("socket:[{inode}]"), dir.join("fd").join((n + 3).to_string())).unwrap();
        }
        symlink("/dev/null", dir.join("fd/0")).unwrap();
    }

    /// The socket table of the namespace `pid` is in, with `10.77.0.31` as its one local address.
    fn sockets(&self, pid: u32, rows: &str) {
        let net = self.dir(pid).join("net");
        fs::create_dir_all(&net).unwrap();
        fs::write(net.join("tcp"), format!("{TCP_HEADER}{rows}")).unwrap();
        fs::write(net.join("fib_trie"), "Local:\n  +-- 10.77.0.0/24 2 0 2\n     |-- 10.77.0.31\n        /32 host LOCAL\n").unwrap();
    }
}

fn facts() -> HostFacts {
    HostFacts { boot_id: "boot-a".into(), ticks_per_second: 100, host_netns: HOST_NETNS }
}

fn scan(tree: &Tree, budget: &Budget) -> Snapshot {
    let ticks = Cell::new(0u64);
    snapshot(&tree.root(), &facts(), budget, &|| {
        ticks.set(ticks.get() + 1_000_000);
        ticks.get()
    })
}

fn verdict<'a>(s: &'a Snapshot, scope: &Scope) -> (bool, Option<&'a str>) {
    let r = s.scopes.iter().find(|r| &r.scope == scope).unwrap_or_else(|| panic!("no verdict for {scope:?} among {:?}", s.scopes));
    (r.complete, r.reason.as_deref())
}

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn web(pid: u32) -> Proc<'static> {
    Proc { pid, start_ticks: 4_200, exe: "/usr/bin/caddy", cgroup: "/system.slice/caddy.service", netns: HOST_NETNS, args: &["caddy", "run", "--config", "/etc/caddy/Caddyfile"], sockets: &[] }
}

#[test]
fn a_process_is_read_with_everything_the_contract_records_about_it() {
    let tree = Tree::new();
    tree.add(web(700));
    tree.sockets(700, "");
    let id = "ab".repeat(32);
    let scope_path = format!("/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod5abc.slice/cri-containerd-{id}.scope");
    tree.add(Proc { pid: 900, start_ticks: 9_000, exe: "/app/server", cgroup: &scope_path, netns: 4_100_000_027, args: &["/app/server", "--token=hunter2"], sockets: &[] });
    tree.sockets(900, "");
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.processes.len(), 2);
    let p = &s.processes[0];
    assert_eq!(p.key, ProcessKey { boot_id: "boot-a".into(), pid: 700, start_ticks: 4_200 });
    assert_eq!((p.start_boot_ns, p.start_uncertain), (42_000_000_000, false));
    assert_eq!((p.exe.as_str(), p.comm.as_str(), p.cgroup.as_str()), ("/usr/bin/caddy", "caddy", "/system.slice/caddy.service"));
    assert_eq!((p.netns, p.host_netns, p.container_id.as_deref()), (HOST_NETNS, true, None));
    assert_eq!(p.uid, fs::metadata(tree.dir(700)).unwrap().uid());
    let c = &s.processes[1];
    assert_eq!((c.netns, c.host_netns, c.container_id.as_deref()), (4_100_000_027, false, Some(id.as_str())));
    assert!(c.published.is_empty() && p.published.is_empty(), "nothing from a command line is kept for a program that is not an interpreter");
    assert_eq!(verdict(&s, &Scope::Processes), (true, None));
    assert!(s.started_boot_ns < s.ended_boot_ns);
    assert!(!serde_json::to_string(&s.processes).unwrap().contains("hunter2"));
}

#[test]
fn a_kernel_thread_and_a_zombie_are_not_processes() {
    let tree = Tree::new();
    tree.add(web(700));
    tree.sockets(700, "");
    tree.stat(2, "kthreadd", 'S', 0x0020_8040, 0);
    tree.stat(701, "caddy", 'Z', 0x0040_0000, 5_000);
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.processes.iter().map(|p| p.key.pid).collect::<Vec<_>>(), vec![700]);
    assert_eq!(verdict(&s, &Scope::Processes), (true, None), "neither is a process the scan failed to read");
}

#[test]
fn a_process_that_cannot_be_read_makes_the_list_incomplete() {
    let tree = Tree::new();
    tree.add(web(700));
    tree.sockets(700, "");
    // It exists, and its namespace link cannot be read: what an agent without root sees of another user's process.
    tree.stat(800, "secretd", 'S', 0x0040_0000, 6_000);
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.processes.len(), 1);
    assert_eq!(verdict(&s, &Scope::Processes), (false, Some("1 process could not be read")));
}

#[test]
fn a_listening_socket_names_every_process_that_holds_it_and_what_it_reaches() {
    let tree = Tree::new();
    tree.add(Proc { sockets: &[5001], ..web(700) });
    tree.add(Proc { sockets: &[5001, 5002], ..web(701) });
    // 0.0.0.0:80, held by both. 127.0.0.1:2019, held by the second.
    tree.sockets(700, &format!("{}{}", listening("00000000:0050", 5001), listening("0100007F:07E3", 5002)));
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.listeners.len(), 2);
    let all = &s.listeners[0];
    assert_eq!((all.netns, all.inode, all.bind), (HOST_NETNS, 5001, sa("0.0.0.0:80")));
    assert_eq!(all.addresses, vec![sa("10.77.0.31:80")], "a wildcard reaches the namespace's own addresses");
    assert_eq!(all.holders.iter().map(|h| h.pid).collect::<Vec<_>>(), vec![700, 701]);
    assert!(all.holders_complete);
    let admin = &s.listeners[1];
    assert_eq!((admin.bind, admin.addresses.clone(), admin.holders.iter().map(|h| h.pid).collect::<Vec<_>>()), (sa("127.0.0.1:2019"), vec![sa("127.0.0.1:2019")], vec![701]));
    assert_eq!(verdict(&s, &Scope::Sockets { netns: HOST_NETNS }), (true, None));
}

#[test]
fn a_namespace_whose_socket_table_cannot_be_read_is_its_own_incomplete_scope() {
    let tree = Tree::new();
    tree.add(Proc { sockets: &[5001], ..web(700) });
    tree.sockets(700, &listening("00000000:0050", 5001));
    // A process in another namespace, with no readable socket table.
    tree.add(Proc { pid: 900, netns: 4_100_000_027, sockets: &[6001], ..web(900) });
    let s = scan(&tree, &Budget::default());
    assert_eq!(verdict(&s, &Scope::Sockets { netns: HOST_NETNS }), (true, None));
    assert_eq!(verdict(&s, &Scope::Sockets { netns: 4_100_000_027 }).0, false);
    assert_eq!(s.listeners.len(), 1, "what could be read is still reported");
    assert_eq!(verdict(&s, &Scope::Processes), (true, None), "and the process list is not spoiled by it");
    assert_eq!(verdict(&s, &Scope::OpenFiles), (true, None));
}

#[test]
fn a_spent_budget_cuts_the_scan_and_says_so() {
    let tree = Tree::new();
    for pid in [700, 701, 702] {
        tree.add(Proc { sockets: &[5001, 5002, 5003], ..web(pid) });
    }
    tree.sockets(700, &listening("00000000:0050", 5001));

    let s = scan(&tree, &Budget { max_processes: 2, ..Budget::default() });
    assert_eq!(s.processes.len(), 2);
    assert_eq!(verdict(&s, &Scope::Processes), (false, Some("budget: more than 2 processes")));

    // A process with more open files than the scan will look at may hold any socket.
    let s = scan(&tree, &Budget { max_fds_per_process: 2, ..Budget::default() });
    assert_eq!(verdict(&s, &Scope::Processes), (true, None));
    assert!(!s.listeners[0].holders_complete);
    assert_eq!(verdict(&s, &Scope::OpenFiles).0, false, "nobody can say a socket has no holder");

    // The fixture's clock moves a millisecond per reading.
    let s = scan(&tree, &Budget { max_ns: 1, ..Budget::default() });
    assert_eq!(verdict(&s, &Scope::Processes), (false, Some("budget: the scan ran out of time")));
}

#[test]
fn an_interpreters_script_is_published_and_no_other_argument_ever_is() {
    let published = |exe: &str, args: &[&str]| {
        let tree = Tree::new();
        tree.add(Proc { exe, args, ..web(700) });
        tree.sockets(700, "");
        scan(&tree, &Budget::default()).processes[0].published.clone()
    };
    let script = |name: &str| vec![Published { source: "argv:script".into(), name: name.into() }];
    assert_eq!(published("/usr/bin/python3.12", &["python3", "-u", "/srv/jobs/worker.py", "--password", "hunter2"]), script("worker.py"));
    assert_eq!(published("/usr/bin/node", &["node", "/app/dist/server.js"]), script("server.js"));
    assert_eq!(published("/usr/bin/bash", &["bash", "/usr/local/bin/backup", "daily"]), script("backup"), "an absolute path is a file");
    assert_eq!(published("/usr/bin/python3", &["python3", "-X", "importtime", "worker.py"]), script("worker.py"), "a known script ending is a file");
    // Code given on the command line is not a script, and what follows it can be anything.
    assert_eq!(published("/usr/bin/bash", &["bash", "-c", "hunter2"]), vec![]);
    assert_eq!(published("/usr/bin/python3", &["python3", "-c", "print(1)", "/srv/a.py"]), vec![]);
    // A script read from standard input, with arguments to it.
    assert_eq!(published("/usr/bin/bash", &["bash", "-s", "--", "SAMPLE_TOKEN"]), vec![]);
    // An expression, and an option that takes a value.
    assert_eq!(published("/usr/bin/node", &["node", "--print", "271828"]), vec![]);
    assert_eq!(published("/usr/bin/node", &["node", "--require", "/app/hook.js", "/app/server.js"]), vec![]);
    // A bare word is not known to be a file, whatever it looks like.
    assert_eq!(published("/usr/bin/python3", &["python3", "hunter2"]), vec![]);
    // An argument that does not read as a path is not kept, in part or whole.
    assert_eq!(published("/usr/bin/node", &["node", "https://user:hunter2@example.org/x.js"]), vec![]);
    // A program that is not an interpreter publishes nothing, whatever its first argument is.
    assert_eq!(published("/usr/bin/sshpass", &["sshpass", "/tmp/hunter2.sh", "ssh", "host"]), vec![]);
    // A command line too long to read whole is not read in part.
    // Here the 4,096 bytes that are read end in the middle of the script's own path.
    let pad = "x".repeat(4_073);
    assert_eq!(published("/usr/bin/python3", &["python3", &format!("--pad={pad}"), "/srv/worker.py"]), vec![]);
}

#[test]
fn podmans_monitor_is_beside_its_container_and_not_in_it() {
    let tree = Tree::new();
    let id = "cd".repeat(32);
    let (inside, monitor) = (format!("/machine.slice/libpod-{id}.scope/container"), format!("/machine.slice/libpod-conmon-{id}.scope"));
    tree.add(Proc { pid: 900, cgroup: &inside, ..web(900) });
    tree.add(Proc { pid: 901, cgroup: &monitor, ..web(901) });
    tree.sockets(900, "");
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.processes.iter().map(|p| p.container_id.as_deref()).collect::<Vec<_>>(), vec![Some(id.as_str()), None]);
}

#[test]
fn a_socket_is_held_by_whoever_has_it_open_whichever_namespace_that_process_is_in() {
    let tree = Tree::new();
    // The socket is in the pod's namespace. A process on the host was handed it and holds it too.
    tree.add(Proc { pid: 900, netns: 4_100_000_027, sockets: &[6001], ..web(900) });
    tree.sockets(900, &listening("00000000:1F90", 6001));
    tree.add(Proc { sockets: &[6001], ..web(700) });
    tree.sockets(700, "");
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.listeners.len(), 1);
    assert_eq!((s.listeners[0].netns, s.listeners[0].holders.iter().map(|h| h.pid).collect::<Vec<_>>()), (4_100_000_027, vec![700, 900]));
    assert!(s.held_sockets.contains(&6001));
}

#[test]
fn a_process_that_exists_is_never_dropped_because_it_was_hard_to_read() {
    // A command name that is not text.
    let tree = Tree::new();
    tree.add(web(700));
    tree.sockets(700, "");
    fs::write(tree.dir(700).join("stat"), b"700 (\xff\xfeodd) S 1 700 700 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 4200 1000 100 0\n").unwrap();
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.processes.len(), 1, "it is a process, and its odd name is kept as best it can be");
    assert_eq!(verdict(&s, &Scope::Processes), (true, None));

    // No process list at all.
    let nowhere = Tree::new();
    let missing = ProcRoot(nowhere.0.path().join("not-here"));
    let ticks = Cell::new(0u64);
    let s = snapshot(&missing, &facts(), &Budget::default(), &|| {
        ticks.set(ticks.get() + 1);
        ticks.get()
    });
    assert_eq!(verdict(&s, &Scope::Processes), (false, Some("the process list could not be read")));
}

#[test]
fn a_process_whose_first_thread_has_exited_is_read_through_one_that_has_not() {
    let tree = Tree::new();
    tree.add(Proc { sockets: &[5001], ..web(700) });
    tree.sockets(700, &listening("00000000:0050", 5001));
    // The thread that started the program has ended. Another still runs it.
    tree.stat(700, "caddy", 'Z', 0x0040_0000, 4_200);
    let leader = tree.dir(700);
    fs::remove_file(leader.join("exe")).unwrap();
    fs::remove_dir_all(leader.join("fd")).unwrap();
    let worker = leader.join("task/705");
    fs::create_dir_all(worker.join("ns")).unwrap();
    fs::create_dir_all(worker.join("fd")).unwrap();
    fs::write(worker.join("stat"), "705 (caddy) S 1 700 700 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 2 0 4200 1000 100 0\n").unwrap();
    symlink("/usr/bin/caddy", worker.join("exe")).unwrap();
    symlink(format!("net:[{HOST_NETNS}]"), worker.join("ns/net")).unwrap();
    symlink("socket:[5001]", worker.join("fd/3")).unwrap();
    fs::create_dir_all(leader.join("task/700")).unwrap();
    fs::write(leader.join("task/700/stat"), "700 (caddy) Z 1 700 700 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 2 0 4200 1000 100 0\n").unwrap();
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.processes.iter().map(|p| (p.key.pid, p.exe.as_str())).collect::<Vec<_>>(), vec![(700, "/usr/bin/caddy")]);
    assert_eq!(s.listeners[0].holders.iter().map(|h| h.pid).collect::<Vec<_>>(), vec![700]);
}

#[test]
fn a_container_is_named_by_its_runtimes_own_cgroup_and_by_nothing_that_merely_looks_like_one() {
    let id = "ab".repeat(32);
    let other = "cd".repeat(32);
    let found = |cgroup_file: &str| {
        let tree = Tree::new();
        tree.add(web(700));
        tree.sockets(700, "");
        fs::write(tree.dir(700).join("cgroup"), cgroup_file).unwrap();
        let s = scan(&tree, &Budget::default());
        (s.processes[0].cgroup.clone(), s.processes[0].container_id.clone())
    };
    let is = |path: &str| found(&format!("0::{path}\n")).1;
    assert_eq!(is(&format!("/system.slice/docker-{id}.scope")), Some(id.clone()));
    assert_eq!(is(&format!("/kubepods/burstable/pod5abc1234-5678-4abc-8123-456789abcdef/{id}")), Some(id.clone()));
    assert_eq!(is(&format!("/kubepods.slice/kubepods-pod5abc1234_5678.slice/crio-{id}.scope")), Some(id.clone()));
    assert_eq!(is(&format!("/machine.slice/libpod-{id}.scope/container")), Some(id.clone()));
    // A runtime's monitor is beside its container.
    assert_eq!(is(&format!("/machine.slice/libpod-conmon-{id}.scope")), None);
    assert_eq!(is(&format!("/system.slice/crio-conmon-{id}.scope")), None);
    // A service that names a cgroup of its own with 64 hex digits has not made a container.
    assert_eq!(is(&format!("/system.slice/builder.service/build-{id}")), None);
    assert_eq!(is(&format!("/system.slice/builder.service/{id}")), None);
    // Inside a container, a child cgroup of that shape does not rename the container.
    assert_eq!(is(&format!("/system.slice/docker-{id}.scope/{other}")), Some(id.clone()));
    // An older host, with one line per controller: the unit is in systemd's, the container in another.
    let (cgroup, container) = found(&format!("11:cpu,cpuacct:/docker/{id}\n1:name=systemd:/system.slice/docker.service\n"));
    assert_eq!((cgroup.as_str(), container), ("/system.slice/docker.service", Some(id)));
}

#[test]
fn a_socket_bound_to_every_ipv6_address_takes_ipv4_only_if_nothing_else_has_the_port() {
    let tree = Tree::new();
    tree.add(Proc { sockets: &[5001, 5002, 5003], ..web(700) });
    // 0.0.0.0:80 and [::]:80 together, as nginx binds them, and [::]:443 alone.
    tree.sockets(700, &listening("00000000:0050", 5001));
    let v6 = |port_hex: &str, inode: u64| listening(&format!("00000000000000000000000000000000:{port_hex}"), inode);
    fs::write(tree.dir(700).join("net/tcp6"), format!("{TCP_HEADER}{}{}", v6("0050", 5002), v6("01BB", 5003))).unwrap();
    fs::write(tree.dir(700).join("net/if_inet6"), "20010db8000000000000000000000001 02 40 00 80 eth0\n").unwrap();
    let s = scan(&tree, &Budget::default());
    let by_inode = |inode: u64| s.listeners.iter().find(|l| l.inode == inode).unwrap();
    assert_eq!((by_inode(5002).v6only, by_inode(5002).addresses.clone()), (Some(true), vec![sa("[2001:db8::1]:80")]), "IPv4 on this port goes to the other socket");
    assert_eq!((by_inode(5003).v6only, by_inode(5003).addresses.clone()), (None, vec![sa("[2001:db8::1]:443"), sa("10.77.0.31:443")]));
}

#[test]
fn one_process_can_be_read_by_pid_between_scans() {
    use infr_agent::v2::snapshot::read_one;
    let tree = Tree::new();
    tree.add(web(900));
    tree.sockets(900, "");
    assert_eq!(read_one(&tree.root(), 900, &facts(), &Budget::default()).map(|p| p.exe), Some("/usr/bin/caddy".to_string()));
    assert!(read_one(&tree.root(), 901, &facts(), &Budget::default()).is_none(), "gone, or never there");
}

#[test]
fn a_handshake_in_progress_is_not_a_connection_and_a_half_closed_one_still_is() {
    let tree = Tree::new();
    tree.add(Proc { sockets: &[7001, 7002, 7003, 7004], ..web(700) });
    let row = |local: &str, state: &str, inode: u64| format!("   1: {local} 0A004D0A:1F90 {state} 00000000:00000000 00:00000000 00000000     0        0 {inode} 1 0000000000000000 100 0 0 10 0\n");
    // 10.77.0.31 on four ports: established, still sending its first packet, half closed, closed.
    tree.sockets(700, &format!("{}{}{}{}", row("1F004D0A:9C41", "01", 7001), row("1F004D0A:9C42", "02", 7002), row("1F004D0A:9C43", "08", 7003), row("1F004D0A:9C44", "07", 7004)));
    let s = scan(&tree, &Budget::default());
    assert_eq!(s.established.iter().map(|e| (e.local.port, e.state)).collect::<Vec<_>>(), vec![(40001, "established"), (40003, "close_wait")]);
    assert!(s.table_read_at.contains_key(&HOST_NETNS));
}

#[test]
fn a_table_read_through_a_process_that_has_moved_to_another_namespace_is_not_this_namespaces() {
    let tree = Tree::new();
    tree.add(Proc { sockets: &[5001], ..web(700) });
    tree.sockets(700, &listening("00000000:0050", 5001));
    // The process is listed in the host's namespace. By the time its table has been read, it is in another.
    let moving = tree.dir(700).join("ns/net");
    let s = {
        let ticks = Cell::new(0u64);
        let flipped = Cell::new(false);
        snapshot(&tree.root(), &facts(), &Budget::default(), &|| {
            ticks.set(ticks.get() + 1_000_000);
            // The clock is read once before each table read: the moment to move the process.
            if ticks.get() >= 3_000_000 && !flipped.get() {
                flipped.set(true);
                fs::remove_file(&moving).unwrap();
                symlink("net:[4026532999]", &moving).unwrap();
            }
            ticks.get()
        })
    };
    assert_eq!(verdict(&s, &Scope::Sockets { netns: HOST_NETNS }).0, false, "{:?}", s.scopes);
    assert!(s.listeners.is_empty());
}
