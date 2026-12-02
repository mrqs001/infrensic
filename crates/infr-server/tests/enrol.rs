//! Enrolment: how an agent gets the certificate it sends with, and keeps one.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infr_model::v2::Id128;
use infr_server::enrol::{self, new_token};
use infr_server::gateway::Identity;
use infr_server::pki::{Authority, identity_of};
use infr_server::store_memory::MemoryStore;
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use serde_json::{Value, json};
use tower::ServiceExt;

const TENANT: &str = "default";

/// A request for a certificate, as an agent makes one. It asks for nothing: who the agent is, is the server's to say.
fn request(key: &KeyPair) -> String {
    CertificateParams::new(Vec::<String>::new()).unwrap().serialize_request(key).unwrap().pem().unwrap()
}

struct Server {
    authority: Arc<Authority>,
    store: Arc<MemoryStore>,
}

impl Server {
    fn new() -> Server {
        Server { authority: Arc::new(Authority::ephemeral().unwrap()), store: Arc::new(MemoryStore::default()) }
    }

    fn app(&self) -> Router {
        enrol::router(Arc::clone(&self.store), Arc::clone(&self.authority))
    }

    async fn token(&self) -> String {
        new_token(&*self.store, &self.authority, TENANT, Duration::from_secs(600)).await.unwrap()
    }

    async fn post(&self, path: &str, body: Value, identity: Option<Identity>) -> (StatusCode, Value) {
        let mut request = Request::post(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        if let Some(identity) = identity {
            request.extensions_mut().insert(identity);
        }
        let answer = self.app().oneshot(request).await.unwrap();
        let status = answer.status();
        let bytes = answer.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn enrol(&self, token: &str, producer: Id128, key: &KeyPair) -> (StatusCode, Value) {
        self.post("/v1/enrol", json!({ "token": token, "producer": producer.to_string(), "request": request(key) }), None).await
    }
}

fn der(pem: &str) -> Vec<u8> {
    infr_server::pki::certificate_der(pem).unwrap()
}

#[test]
fn a_certificate_says_who_the_server_says_the_agent_is_whatever_its_request_asked_for() {
    let authority = Authority::ephemeral().unwrap().with_life(Duration::from_secs(3_600));
    let key = KeyPair::generate().unwrap();
    // The request asks to be an authority itself, and to carry another agent's name.
    let mut asking = CertificateParams::new(vec!["someone-else".to_string()]).unwrap();
    asking.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    asking.subject_alt_names.push(rcgen::SanType::URI("infrensic://agent/default/000000000000000000000000000000ff".try_into().unwrap()));
    let asked = asking.serialize_request(&key).unwrap().pem().unwrap();

    let issued = authority.issue_agent(&asked, TENANT, Id128(7), SystemTime::now()).unwrap();
    let cert = der(&issued.certificate);
    assert_eq!(identity_of(&cert), Some(Identity { tenant: TENANT.into(), producer: Id128(7) }));
    assert_eq!(issued.not_after_s - issued.not_before_s, 3_600);
    let (_, parsed) = x509_parser::parse_x509_certificate(&cert).unwrap();
    assert!(!parsed.is_ca(), "an agent's certificate signs nothing");
    let names: Vec<String> = parsed.subject_alternative_name().unwrap().unwrap().value.general_names.iter().map(|n| n.to_string()).collect();
    assert_eq!(names.len(), 1, "one name, the server's: {names:?}");
    assert_eq!(issued.key_hash, authority.key_hash(&request(&key)).unwrap(), "issued to the key that asked");
    assert_ne!(issued.key_hash, authority.key_hash(&request(&KeyPair::generate().unwrap())).unwrap());

    assert!(authority.issue_agent("not a request", TENANT, Id128(7), SystemTime::now()).is_err());
    assert_eq!(identity_of(b"not a certificate"), None);
}

#[tokio::test]
async fn a_join_token_lets_one_agent_in_once() {
    let server = Server::new();
    let token = server.token().await;
    let key = KeyPair::generate().unwrap();

    let (status, answer) = server.enrol(&token, Id128(7), &key).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let cert = der(answer["certificate"].as_str().unwrap());
    assert_eq!(identity_of(&cert), Some(Identity { tenant: TENANT.into(), producer: Id128(7) }));
    assert_eq!(answer["ca"].as_str().unwrap(), server.authority.ca_pem());
    assert!(answer["not_after"].as_u64().unwrap() > answer["now"].as_u64().unwrap());

    assert_eq!(server.enrol(&token, Id128(8), &KeyPair::generate().unwrap()).await.0, StatusCode::UNAUTHORIZED, "the same token again");
    assert_eq!(server.enrol("infr1-00-00", Id128(8), &key).await.0, StatusCode::UNAUTHORIZED, "a token nobody issued");
}

#[tokio::test]
async fn a_token_past_its_time_lets_nobody_in() {
    let server = Server::new();
    let token = new_token(&*server.store, &server.authority, TENANT, Duration::ZERO).await.unwrap();
    assert_eq!(server.enrol(&token, Id128(7), &KeyPair::generate().unwrap()).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_request_that_is_not_one_is_refused_and_does_not_spend_the_token() {
    let server = Server::new();
    let token = server.token().await;
    let (status, _) = server.post("/v1/enrol", json!({ "token": token, "producer": Id128(7).to_string(), "request": "garbage" }), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(server.enrol(&token, Id128(7), &KeyPair::generate().unwrap()).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_producer_is_enrolled_again_only_with_the_key_it_enrolled_with() {
    let server = Server::new();
    let key = KeyPair::generate().unwrap();
    assert_eq!(server.enrol(&server.token().await, Id128(7), &key).await.0, StatusCode::OK);
    // Its certificate lapsed while it was off. A new token and its own key let it back in as itself.
    assert_eq!(server.enrol(&server.token().await, Id128(7), &key).await.0, StatusCode::OK);
    // A token alone does not make someone that producer.
    let (status, answer) = server.enrol(&server.token().await, Id128(7), &KeyPair::generate().unwrap()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
}

#[tokio::test]
async fn a_certificate_is_renewed_for_the_agent_the_connection_is_and_for_its_own_key() {
    let server = Server::new();
    let key = KeyPair::generate().unwrap();
    assert_eq!(server.enrol(&server.token().await, Id128(7), &key).await.0, StatusCode::OK);
    let me = Identity { tenant: TENANT.into(), producer: Id128(7) };

    let (status, answer) = server.post("/v1/renew", json!({ "request": request(&key) }), Some(me.clone())).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(identity_of(&der(answer["certificate"].as_str().unwrap())), Some(me.clone()));

    assert_eq!(server.post("/v1/renew", json!({ "request": request(&key) }), None).await.0, StatusCode::UNAUTHORIZED, "no certificate, no renewal");
    assert_eq!(server.post("/v1/renew", json!({ "request": request(&KeyPair::generate().unwrap()) }), Some(me)).await.0, StatusCode::CONFLICT, "another key");
    let stranger = Identity { tenant: TENANT.into(), producer: Id128(9) };
    assert_eq!(server.post("/v1/renew", json!({ "request": request(&key) }), Some(stranger)).await.0, StatusCode::FORBIDDEN, "a producer that is not enrolled");
}

#[tokio::test]
async fn the_token_names_the_authority_the_server_hands_out() {
    let server = Server::new();
    let token = server.token().await;
    let answer = server.app().oneshot(Request::get("/v1/ca").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    let pem = String::from_utf8(answer.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert_eq!(pem, server.authority.ca_pem());
    assert_eq!(token.rsplit('-').next().unwrap(), infr_server::pki::fingerprint(&der(&pem)), "an agent checks one against the other before it sends its token anywhere");
}

#[test]
fn a_directory_named_for_the_service_cannot_grant_private_file_access() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("infrensic-server.service");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("postgres");
    std::fs::write(&path, "fixture").unwrap();
    let read = || std::process::Command::new(env!("CARGO_BIN_EXE_infr-server"))
        .env("CREDENTIALS_DIRECTORY", &dir).args(["ui-link", "--token-file"]).arg(&path).output().unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o440)).unwrap();
    let result = read();
    assert!(!result.status.success(), "accepted a group-readable file in the lookalike directory");
    assert!(!String::from_utf8_lossy(&result.stderr).contains("fixture"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(read().status.success(), "the owner's plain private file should still work");
}

/// Root may open any file, so its owner is what says whose it is. In a user namespace with a
/// second user this process is root and can give a file away; the reader runs there.
#[test]
fn a_private_file_of_another_user_is_refused_even_to_root() {
    let probe = std::process::Command::new("unshare").args(["--map-root-user", "--map-auto", "true"]).output();
    if !probe.is_ok_and(|p| p.status.success()) {
        assert!(std::env::var("INFR_REQUIRE_USERNS").is_err(), "unshare --map-root-user --map-auto is not available");
        eprintln!("SKIPPED: no user namespace with a second user (unshare --map-root-user --map-auto)");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let service = temp.path().join("service");
    std::fs::create_dir(&service).unwrap();
    for path in [temp.path().join("stray"), service.join("token")] {
        std::fs::write(&path, "fixture\n").unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    }
    // OWNER FILE: the file is given to OWNER, read as root, and everything is given back.
    let read = |owner: &str, give: &std::path::Path, file: &std::path::Path| std::process::Command::new("unshare")
        .args(["--map-root-user", "--map-auto", "sh", "-c", r#"chown -R "$1" "$2" && "$0" ui-link --token-file "$3"; s=$?; chown -R 0 "$2"; exit $s"#])
        .arg(env!("CARGO_BIN_EXE_infr-server")).arg(owner).arg(give).arg(file).output().unwrap();
    let stray = read("1", &temp.path().join("stray"), &temp.path().join("stray"));
    let words = String::from_utf8_lossy(&stray.stderr);
    assert!(!stray.status.success() && words.contains("belongs to the user 1"), "root read another user's file: {words}");
    assert!(!words.contains("fixture"));
    let theirs = read("1", &service, &service.join("token"));
    assert!(!theirs.status.success() && String::from_utf8_lossy(&theirs.stderr).contains("belongs to the user 1"), "the parent cannot vouch for the file");
    Authority::open(&service).unwrap();
    // Stop at the next dependency after the CA check, before connecting to a store.
    for expected in ["2", "1"] {
        let issued = std::process::Command::new("unshare")
            .args(["--map-root-user", "--map-auto", "sh", "-c", r#"chown -R 1 "$1" && "$0" token --data "$1"; s=$?; chown -R 0 "$1"; exit $s"#])
            .arg(env!("CARGO_BIN_EXE_infr-server")).arg(&service).env("INFR_SERVER_UID", expected)
            .env_remove("INFR_CLICKHOUSE_PASSWORD_FILE").env_remove("INFR_CLICKHOUSE_PASSWORD").output().unwrap();
        let words = String::from_utf8_lossy(&issued.stderr);
        assert!(words.contains(if expected == "1" { "INFR_CLICKHOUSE_PASSWORD is not set" } else { "belongs to the user 1" }), "{words}");
    }
    let own = read("0", &temp.path().join("stray"), &temp.path().join("stray"));
    assert!(own.status.success(), "root's own file: {}", String::from_utf8_lossy(&own.stderr));
}

#[test]
fn the_authority_is_kept_and_refused_when_its_files_are_not_right() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let first = Authority::open(dir.path()).unwrap();
    assert_eq!(Authority::open(dir.path()).unwrap().fingerprint(), first.fingerprint(), "the same authority the next time");
    let key = dir.path().join("ca-key.pem");
    assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);

    // A key others can read is not used.
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Authority::open(dir.path()).is_err(), "a key others can read");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

    // A certificate that is not the key's.
    let other = tempfile::tempdir().unwrap();
    Authority::open(other.path()).unwrap();
    let mine = std::fs::read(dir.path().join("ca.pem")).unwrap();
    std::fs::copy(other.path().join("ca.pem"), dir.path().join("ca.pem")).unwrap();
    assert!(Authority::open(dir.path()).is_err(), "a certificate of another key");
    std::fs::write(dir.path().join("ca.pem"), &mine).unwrap();

    // A link in place of the key is not followed.
    let moved = dir.path().join("elsewhere.pem");
    std::fs::rename(&key, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &key).unwrap();
    assert!(Authority::open(dir.path()).is_err(), "a link");
    std::fs::remove_file(&key).unwrap();
    std::fs::rename(&moved, &key).unwrap();

    // A key written and its certificate not, as a crash in between leaves: the authority is made whole.
    std::fs::remove_file(dir.path().join("ca.pem")).unwrap();
    let whole = Authority::open(dir.path()).unwrap();
    assert!(Authority::open(dir.path()).is_ok());
    assert!(dir.path().join("ca.pem").exists(), "{}", whole.fingerprint());
}
