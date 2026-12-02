//! Container descriptions and socket unit files, read from directories built by hand.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use infr_agent::v2::safe_dir::{ReadError, SafeDir};
use infr_agent::v2::stores::{StoreBudget, StoreScan, Stores};
use infr_agent::v2::units::socket_units;
use infr_model::SockAddr;
use infr_model::v2::{Compose, PodRef, Runtime, Scope};

fn sa(s: &str) -> SockAddr {
    let a: std::net::SocketAddr = s.parse().unwrap();
    SockAddr::new(a.ip(), a.port())
}

fn id(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn stores(root: &Path) -> Stores {
    Stores { kubelet_logs: root.join("var/log/containers"), kubelet_pods: root.join("var/log/pods"), docker: root.join("var/lib/docker/containers"), podman: root.join("var/lib/containers/storage/overlay-containers") }
}

fn scan(root: &Path) -> StoreScan {
    stores(root).scan(&StoreBudget::default())
}

fn docker_config(root: &Path, id: &str, json: &str) {
    let dir = root.join("var/lib/docker/containers").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.v2.json"), json).unwrap();
}

fn verdict<'a>(s: &'a StoreScan, store: &Path) -> Option<(bool, Option<&'a str>)> {
    let scope = Scope::Containers { store: store.to_string_lossy().into_owned() };
    s.scopes.iter().find(|r| r.scope == scope).map(|r| (r.complete, r.reason.as_deref()))
}

#[test]
fn a_kubelets_log_names_give_pod_namespace_container_and_id() {
    let root = tempfile::tempdir().unwrap();
    let logs = root.path().join("var/log/containers");
    fs::create_dir_all(&logs).unwrap();
    // The kubelet makes these as links into the pods' log directories. Only the names are read.
    symlink("/var/log/pods/x/backend/0.log", logs.join(format!("backend-674bd58cc-h7q2p_orchard_backend-{}.log", id('a')))).unwrap();
    symlink("/nowhere", logs.join(format!("postgres-58c6dbb794-q6g4t_orchard_postgres-{}.log", id('b')))).unwrap();
    fs::write(logs.join("not-a-container.log"), "").unwrap();
    let s = scan(root.path());
    assert_eq!(s.containers.len(), 2);
    let c = &s.containers[0];
    assert_eq!((c.key.runtime, c.key.store.as_str(), c.key.id.as_str()), (Runtime::Cri, logs.to_str().unwrap(), id('a').as_str()));
    assert_eq!(c.pod, Some(PodRef { name: "backend-674bd58cc-h7q2p".into(), namespace: "orchard".into(), uid: None }));
    assert_eq!((c.container_name.as_deref(), c.name.as_deref(), &c.compose), (Some("backend"), None, &None));
    assert_eq!(verdict(&s, &logs), Some((true, None)));
    // The other stores are not on this host. That is said once, and they are no scan's scope.
    assert_eq!(s.absent.len(), 3);
    assert_eq!(s.scopes.len(), 1);

    // The kubelet's directory of pods names each pod by UID.
    let pods = root.path().join("var/log/pods");
    fs::create_dir_all(pods.join("orchard_backend-674bd58cc-h7q2p_5abc1234-5678-4abc-8123-456789abcdef")).unwrap();
    fs::create_dir_all(pods.join("kube-system_etcd-k3s-2_6def567890ab4cde923456789abcdef0")).unwrap();
    fs::create_dir_all(pods.join("not a pod")).unwrap();
    let s = scan(root.path());
    assert_eq!(s.pods.iter().map(|p| (p.namespace.as_str(), p.name.as_str(), p.key.uid.as_str())).collect::<Vec<_>>(), vec![("orchard", "backend-674bd58cc-h7q2p", "5abc1234-5678-4abc-8123-456789abcdef"), ("kube-system", "etcd-k3s-2", "6def567890ab4cde923456789abcdef0")]);
    assert_eq!(verdict(&s, &pods), Some((true, None)));
}

#[test]
fn dockers_file_gives_the_name_and_compose_labels_and_nothing_else_it_holds() {
    let root = tempfile::tempdir().unwrap();
    docker_config(root.path(), &id('a'), r#"{"ID":"x","Name":"/shop-web-1","Config":{"Env":["DB_PASSWORD=hunter2"],"Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"web","note":"hunter2"}}}"#);
    docker_config(root.path(), &id('b'), r#"{"Name":"/cache","Config":{"Env":["TOKEN=hunter2"],"Labels":{}}}"#);
    // A directory that is not a container, and a container whose file is not what is expected.
    fs::create_dir_all(root.path().join("var/lib/docker/containers/tmp-work")).unwrap();
    docker_config(root.path(), &id('c'), r#"{"Name": 7, "secret": "hunter2"}"#);
    let s = scan(root.path());
    let docker = root.path().join("var/lib/docker/containers");
    assert_eq!(s.containers.len(), 2);
    assert_eq!((s.containers[0].key.runtime, s.containers[0].name.as_deref()), (Runtime::Docker, Some("shop-web-1")));
    assert_eq!(s.containers[0].compose, Some(Compose { project: "shop".into(), service: "web".into() }));
    assert_eq!((s.containers[1].name.as_deref(), &s.containers[1].compose), (Some("cache"), &None));
    assert_eq!(verdict(&s, &docker), Some((false, Some("1 container file could not be read"))));
    let everything = format!("{:?} {:?} {:?}", s.containers, s.scopes, s.absent);
    assert!(!everything.contains("hunter2"), "a value from a container's file is in a record or an error: {everything}");
}

#[test]
fn podmans_list_gives_names() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("var/lib/containers/storage/overlay-containers");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("containers.json"), format!(r#"[{{"id":"{}","names":["queue"],"metadata":"{{\"secret\":\"hunter2\"}}"}},{{"id":"{}","names":[]}}]"#, id('a'), id('b'))).unwrap();
    let s = scan(root.path());
    assert_eq!(s.containers.iter().map(|c| (c.key.runtime, c.name.as_deref())).collect::<Vec<_>>(), vec![(Runtime::Podman, Some("queue")), (Runtime::Podman, None)]);
    assert_eq!(verdict(&s, &dir), Some((true, None)));
    assert!(!format!("{s:?}").contains("hunter2"));
}

#[test]
fn nothing_is_followed_out_of_a_store_and_nothing_too_large_is_read() {
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("config.v2.json"), r#"{"Name":"/stolen","Config":{"Labels":{}}}"#).unwrap();
    let docker = root.path().join("var/lib/docker/containers");
    fs::create_dir_all(&docker).unwrap();
    // A container directory that is a link to somewhere else, and one whose file is a link.
    symlink(&outside, docker.join(id('a'))).unwrap();
    fs::create_dir_all(docker.join(id('b'))).unwrap();
    symlink(outside.join("config.v2.json"), docker.join(id('b')).join("config.v2.json")).unwrap();
    let s = scan(root.path());
    assert!(s.containers.is_empty(), "{:?}", s.containers);
    assert_eq!(verdict(&s, &docker), Some((false, Some("2 container files could not be read"))));

    let dir = SafeDir::open(&docker).unwrap();
    assert!(matches!(dir.read_small(&format!("{}/config.v2.json", id('a')), 1 << 20), Err(ReadError::NotPlain)));
    assert!(matches!(dir.read_small("../outside/config.v2.json", 1 << 20), Err(ReadError::NotPlain)));
    assert!(matches!(dir.read_small("missing", 1 << 20), Err(ReadError::NotFound)));

    // A file larger than the scan will read makes the store incomplete. It is not read in part.
    docker_config(root.path(), &id('c'), &format!(r#"{{"Name":"/big","Config":{{"Labels":{{}}}},"pad":"{}"}}"#, "x".repeat(4_096)));
    let s = stores(root.path()).scan(&StoreBudget { max_file_bytes: 1_024, ..StoreBudget::default() });
    assert!(s.containers.is_empty());
    assert_eq!(verdict(&s, &docker).unwrap().0, false);

    // More containers than the scan will list.
    for c in ['d', 'e', 'f'] {
        docker_config(root.path(), &id(c), r#"{"Name":"/x","Config":{"Labels":{}}}"#);
    }
    let s = stores(root.path()).scan(&StoreBudget { max_entries: 2, ..StoreBudget::default() });
    assert_eq!(verdict(&s, &docker), Some((false, Some("budget: more than 2 entries"))));
}

#[test]
fn a_socket_unit_file_gives_its_addresses_its_service_and_whether_systemd_accepts() {
    let root = tempfile::tempdir().unwrap();
    let (etc, lib, run) = (root.path().join("etc/systemd/system"), root.path().join("usr/lib/systemd/system"), root.path().join("run/systemd/generator"));
    for dir in [&etc, &lib, &run] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(lib.join("ssh.socket"), "[Unit]\nDescription=OpenSSH\n\n[Socket]\nListenStream=22\nAccept=no\n\n[Install]\nWantedBy=sockets.target\n").unwrap();
    // A generator replaces the address, as Ubuntu's does for ssh.
    fs::create_dir_all(run.join("ssh.socket.d")).unwrap();
    fs::write(run.join("ssh.socket.d/addresses.conf"), "[Socket]\nListenStream=\nListenStream=0.0.0.0:2222\nListenStream=[::]:2222\n").unwrap();
    fs::write(lib.join("rpcbind.socket"), "[Socket]\nListenStream=/run/rpcbind.sock\nListenStream=0.0.0.0:111\nListenDatagram=0.0.0.0:111\nService=rpcbind.service\n").unwrap();
    fs::write(etc.join("echo.socket"), "[Socket]\nListenStream=127.0.0.1:7\nAccept=yes\n").unwrap();
    // The administrator's file wins over the package's of the same name.
    fs::write(lib.join("echo.socket"), "[Socket]\nListenStream=0.0.0.0:7007\n").unwrap();
    // A masked unit is a link to /dev/null. It is not followed, and it is not a unit.
    symlink("/dev/null", etc.join("masked.socket")).unwrap();
    fs::write(lib.join("other.service"), "[Service]\nExecStart=/bin/true\n").unwrap();
    // A unit with only a local socket is not about any TCP address, and is left out.
    fs::write(lib.join("dbus.socket"), "[Socket]\nListenStream=/run/dbus/system_bus_socket\n").unwrap();

    let (units, scope) = socket_units(&[etc.clone(), run.clone(), lib.clone()], 1_000);
    assert_eq!((scope.scope.clone(), scope.complete), (Scope::SocketUnits, true));
    let seen: Vec<(String, Vec<SockAddr>, Option<&str>, bool)> = units.iter().map(|u| (u.key.path.clone(), u.listen.clone(), u.service.as_deref(), u.accept)).collect();
    assert_eq!(
        seen,
        vec![
            (etc.join("echo.socket").to_string_lossy().into_owned(), vec![sa("127.0.0.1:7")], None, true),
            (lib.join("rpcbind.socket").to_string_lossy().into_owned(), vec![sa("0.0.0.0:111")], Some("rpcbind.service"), false),
            (lib.join("ssh.socket").to_string_lossy().into_owned(), vec![sa("0.0.0.0:2222"), sa("[::]:2222")], None, false),
        ]
    );
    assert_eq!(socket_units(&[lib], 1).1.reason.as_deref(), Some("budget: more than 1 entries"));
}

#[test]
fn a_store_that_cannot_be_opened_is_not_a_store_that_is_not_there() {
    let root = tempfile::tempdir().unwrap();
    // Where Docker's directory should be there is something that cannot be opened as one.
    fs::create_dir_all(root.path().join("var/lib/docker")).unwrap();
    fs::write(root.path().join("var/lib/docker/containers"), "").unwrap();
    let s = scan(root.path());
    let docker = root.path().join("var/lib/docker/containers");
    assert!(!s.absent.iter().any(|a| a.contains("docker")), "{:?}", s.absent);
    assert_eq!(verdict(&s, &docker), Some((false, Some("the store could not be opened"))));
}

#[test]
fn a_stopped_container_is_not_reported_and_an_odd_label_does_not_hide_a_running_one() {
    let root = tempfile::tempdir().unwrap();
    docker_config(root.path(), &id('a'), r#"{"Name":"/old","State":{"Running":false},"Config":{"Labels":{}}}"#);
    docker_config(root.path(), &id('b'), r#"{"Name":"/shop-web-1","State":{"Running":true},"Config":{"Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"web","build":{"n":7},"count":3}}}"#);
    let s = scan(root.path());
    assert_eq!(s.containers.iter().map(|c| (c.name.as_deref(), c.compose.as_ref().map(|c| c.service.as_str()))).collect::<Vec<_>>(), vec![(Some("shop-web-1"), Some("web"))]);
    assert_eq!(verdict(&s, &root.path().join("var/lib/docker/containers")), Some((true, None)));
}

#[test]
fn a_unit_file_that_cannot_be_read_makes_the_unit_scope_incomplete() {
    let root = tempfile::tempdir().unwrap();
    let lib = root.path().join("usr/lib/systemd/system");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("ok.socket"), "[Socket]\nListenStream=0.0.0.0:7\n").unwrap();
    fs::write(lib.join("huge.socket"), format!("[Socket]\nListenStream=0.0.0.0:8\n#{}\n", "x".repeat(70_000))).unwrap();
    let (units, scope) = socket_units(&[lib], 1_000);
    assert_eq!(units.len(), 1);
    assert_eq!((scope.complete, scope.reason.as_deref()), (false, Some("a unit file could not be read")), "a unit it once knew may be the one it could not read, so nothing is called gone");
}
