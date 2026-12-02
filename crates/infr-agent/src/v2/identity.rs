//! Who this agent is to a server: a key, and a certificate for it.
//!
//! The key is made on the host and never leaves it. The certificate comes from the server:
//! first for a join token, which the operator hands over, and from then on for the
//! certificate before it, while that one still holds. A certificate lasts days, not years, so
//! an agent that is switched off for longer comes back with one that has run out. It then
//! needs a new token, and is the producer it was as long as it still has its key.
//!
//! A join token ends in the fingerprint of the server's authority. The agent fetches the
//! authority's certificate, checks it against that fingerprint, and only then, over a
//! connection that authority vouches for, sends the token.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use infr_model::v2::Id128;
use rcgen::{CertificateParams, KeyPair};
use serde::{Deserialize, Serialize};
use ureq::tls::{Certificate, ClientCert, PrivateKey, RootCerts, TlsConfig};

use super::observe::producer_id;
use super::safe_dir::{ReadError, SafeDir};

const KEY: &str = "key.pem";
const CERTIFICATE: &str = "certificate.json";
/// Nothing in the identity directory is larger than this.
const MAX_FILE: u64 = 64 << 10;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum IdentityError {
    /// There is no certificate here yet.
    NotEnrolled,
    /// The server's authority is not the one the join token names. Nothing was sent to it.
    WrongServer,
    /// The server's address is not `https://`. Nothing is sent to a server in clear.
    NotHttps,
    /// The server answered, and the answer was no.
    Refused { status: u16, why: String },
    /// The server could not be reached, or did not answer as a server of ours does.
    Server(String),
    /// The identity directory, or something in it, could not be read or written.
    Files(String),
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityError::NotEnrolled => f.write_str("this agent is not enrolled with a server"),
            IdentityError::WrongServer => f.write_str("the server is not the one the join token was made by. The token was not sent"),
            IdentityError::NotHttps => f.write_str("the server's address must begin https://. Nothing was sent"),
            IdentityError::Refused { status, why } => write!(f, "the server refused ({status}): {why}"),
            IdentityError::Server(why) => write!(f, "the server could not be asked: {why}"),
            IdentityError::Files(why) => write!(f, "the identity directory: {why}"),
        }
    }
}

impl std::error::Error for IdentityError {}

fn files(what: &str, e: impl std::fmt::Display) -> IdentityError {
    IdentityError::Files(format!("{what}: {e}"))
}

/// What is kept of a certificate, in one file so that it is never half of one and half of another.
#[derive(Serialize, Deserialize)]
struct Kept {
    certificate: String,
    ca: String,
    /// On this host's clock: when to ask for the next one, and the last second this one is good for.
    renew_at_s: u64,
    ends_s: u64,
    /// The producer it was issued to. With the ID file gone, this is who the agent is.
    #[serde(default)]
    producer: Option<String>,
}

#[derive(Clone)]
pub struct Identity {
    pub producer: Id128,
    /// On this host's clock.
    pub renew_at_s: u64,
    pub ends_s: u64,
    /// The certificate with its key, as a client shows them.
    shown: ClientCert,
    ca: Certificate<'static>,
    key_pem: String,
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The producer this identity directory is, made the first time it is asked for.
pub fn producer_of(dir: &Path) -> Result<Id128, IdentityError> {
    make_dir(dir)?;
    producer_id(dir).map_err(|e| files("the producer's ID", format!("{e:#}")))
}

fn make_dir(dir: &Path) -> Result<(), IdentityError> {
    if !dir.exists() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| files("making it", e))?;
    }
    Ok(())
}

/// Read through a handle on the directory: a plain file, not a link, and no more than it should
/// be. Each is written private, and one that is not is not believed.
fn read(dir: &Path, name: &str) -> Result<Option<String>, IdentityError> {
    let safe = SafeDir::open(dir).map_err(|e| files("opening it", format!("{e:?}")))?;
    match safe.read_private(name, MAX_FILE) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|e| files(name, e)),
        Err(ReadError::NotFound) => Ok(None),
        Err(ReadError::NotPrivate(why)) => Err(files(name, why)),
        Err(e) => Err(files(name, format!("{e:?}"))),
    }
}

/// Written whole under another name and then given its name. Readable by the agent's user alone.
fn write(dir: &Path, name: &str, text: &str) -> Result<(), IdentityError> {
    let temporary = dir.join(format!("{name}.new"));
    let _ = fs::remove_file(&temporary);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&temporary).map_err(|e| files(name, e))?;
    file.write_all(text.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| files(name, e))?;
    fs::rename(&temporary, dir.join(name)).map_err(|e| files(name, e))
}

/// The agent's key: the one it has, or a new one the first time.
fn key(dir: &Path) -> Result<String, IdentityError> {
    if let Some(pem) = read(dir, KEY)? {
        return Ok(pem);
    }
    let pem = KeyPair::generate().map_err(|e| files("making a key", e))?.serialize_pem();
    write(dir, KEY, &pem)?;
    Ok(pem)
}

/// A request for a certificate, signed by the key. It asks for nothing: who the agent is, is the server's to say.
fn request(key_pem: &str) -> Result<String, IdentityError> {
    let key = KeyPair::from_pem(key_pem).map_err(|e| files(KEY, e))?;
    let params = CertificateParams::new(Vec::<String>::new()).map_err(|e| files("a request", e))?;
    params.serialize_request(&key).and_then(|request| request.pem()).map_err(|e| files("a request", e))
}

/// A client that speaks to the server over TLS and nothing else.
fn http(timeout: Duration, tls: TlsConfig) -> ureq::Agent {
    ureq::Agent::config_builder().https_only(true).http_status_as_error(false).timeout_global(Some(timeout)).timeout_connect(Some(timeout.min(Duration::from_secs(10)))).max_redirects(0).tls_config(tls).build().into()
}

fn sha256_hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// What the server answers a request for a certificate with.
#[derive(Deserialize)]
struct Answer {
    certificate: String,
    ca: String,
    /// The server's clock, in seconds, with the certificate's dates on that same clock.
    now: u64,
    not_before: u64,
    not_after: u64,
}

/// Asks, and keeps the certificate that comes back.
fn ask(http: &ureq::Agent, url: &str, body: serde_json::Value, dir: &Path, key_pem: String, producer: Id128) -> Result<Identity, IdentityError> {
    let mut answer = http.post(url).header("content-type", "application/json").send(body.to_string().as_bytes()).map_err(|e| IdentityError::Server(e.to_string()))?;
    let status = answer.status().as_u16();
    let text = answer.body_mut().with_config().limit(MAX_FILE).read_to_string().map_err(|e| IdentityError::Server(e.to_string()))?;
    if status != 200 {
        let why = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v.get("error")?.as_str().map(str::to_string)).unwrap_or_default();
        return Err(IdentityError::Refused { status, why });
    }
    let answer: Answer = serde_json::from_str(&text).map_err(|e| IdentityError::Server(format!("its answer is not a certificate: {e}")))?;
    // The server's dates, moved onto this host's clock: the two need not agree on what time it is.
    let here = now_s();
    let life = answer.not_after.saturating_sub(answer.not_before);
    let on_this_clock = |server_time: u64| (here + server_time.saturating_sub(answer.now)).saturating_sub(answer.now.saturating_sub(server_time));
    let kept = Kept { renew_at_s: on_this_clock(answer.not_before + life * 2 / 3), ends_s: on_this_clock(answer.not_after), certificate: answer.certificate, ca: answer.ca, producer: Some(producer.to_string()) };
    let identity = Identity::from_parts(producer, &kept, key_pem)?;
    write(dir, CERTIFICATE, &serde_json::to_string(&kept).map_err(|e| files(CERTIFICATE, e))?)?;
    Ok(identity)
}

impl Identity {
    fn from_parts(producer: Id128, kept: &Kept, key_pem: String) -> Result<Identity, IdentityError> {
        let certificate = Certificate::from_pem(kept.certificate.as_bytes()).map_err(|e| files("the certificate", e))?;
        let ca = Certificate::from_pem(kept.ca.as_bytes()).map_err(|e| files("the authority's certificate", e))?;
        let key = PrivateKey::from_pem(key_pem.as_bytes()).map_err(|e| files(KEY, e))?;
        Ok(Identity { producer, renew_at_s: kept.renew_at_s, ends_s: kept.ends_s, shown: ClientCert::new_with_certs(&[certificate], key), ca, key_pem })
    }

    /// The identity kept in `dir`, if the agent has enrolled.
    pub fn load(dir: &Path) -> Result<Identity, IdentityError> {
        if !dir.exists() {
            return Err(IdentityError::NotEnrolled);
        }
        let (Some(kept), Some(key_pem)) = (read(dir, CERTIFICATE)?, read(dir, KEY)?) else { return Err(IdentityError::NotEnrolled) };
        let kept: Kept = serde_json::from_str(&kept).map_err(|e| files(CERTIFICATE, e))?;
        let issued_to = kept.producer.as_deref().and_then(|p| u128::from_str_radix(p, 16).ok()).map(Id128);
        let producer = match (read(dir, "producer-id")?, issued_to) {
            // The ID file is gone and the certificate says who the agent is: it is put back.
            (None, Some(issued)) => {
                write(dir, "producer-id", &format!("{issued}\n"))?;
                issued
            }
            (Some(_), Some(issued)) if producer_of(dir)? != issued => {
                return Err(IdentityError::Files(format!("producer-id names another producer than the certificate, which was issued to {issued}")));
            }
            _ => producer_of(dir)?,
        };
        Identity::from_parts(producer, &kept, key_pem)
    }

    /// The certificate has run out. The server will not take anything sent with it.
    pub fn lapsed(&self, now_s: u64) -> bool {
        now_s > self.ends_s
    }

    /// Two thirds of the certificate's life have gone: time to ask for the next.
    pub fn renew_due(&self, now_s: u64) -> bool {
        now_s >= self.renew_at_s
    }

    /// A client that shows this agent's certificate and trusts only its server's authority.
    pub fn http(&self, timeout: Duration) -> ureq::Agent {
        let tls = TlsConfig::builder().root_certs(RootCerts::new_with_certs(std::slice::from_ref(&self.ca))).client_cert(Some(self.shown.clone())).build();
        http(timeout, tls)
    }

    /// The same without the certificate: what the server sees of somebody it does not know.
    pub fn http_without_certificate(&self, timeout: Duration) -> ureq::Agent {
        http(timeout, TlsConfig::builder().root_certs(RootCerts::new_with_certs(std::slice::from_ref(&self.ca))).build())
    }
}

/// A ticket from a private file. Inspect the opened file and never echo its contents.
pub fn join_file(path: &Path) -> Result<String, IdentityError> {
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(|e| files("opening the join ticket", e))?;
    let meta = file.metadata().map_err(|e| files("checking the join ticket", e))?;
    if !meta.is_file() || super::safe_dir::private(&meta).is_err() || meta.len() > MAX_FILE {
        return Err(IdentityError::Files("the join ticket must be a small regular file readable by its owner alone, of this user or root".into()));
    }
    std::io::read_to_string(file).map(|s| s.trim_end().to_string()).map_err(|e| files("reading the join ticket", e))
}

/// Enrols with a join token and keeps what comes back in `dir`. An agent that was enrolled
/// before keeps its key, and so its producer.
pub fn enrol(server: &str, token: &str, dir: &Path) -> Result<Identity, IdentityError> {
    let server = server.trim_end_matches('/');
    if !server.starts_with("https://") {
        return Err(IdentityError::NotHttps);
    }
    let Some(pinned) = token.rsplit('-').next().filter(|f| f.len() == 64 && token.matches('-').count() == 2) else {
        return Err(IdentityError::Refused { status: 0, why: "that is not a join token".into() });
    };
    // The server is not known yet, so nothing is believed of this connection and nothing secret goes over it.
    let anyone = http(TIMEOUT, TlsConfig::builder().disable_verification(true).build());
    let mut answer = anyone.get(format!("{server}/v1/ca")).call().map_err(|e| IdentityError::Server(e.to_string()))?;
    let ca_pem = answer.body_mut().with_config().limit(MAX_FILE).read_to_string().map_err(|e| IdentityError::Server(e.to_string()))?;
    let ca = Certificate::from_pem(ca_pem.as_bytes()).map_err(|_| IdentityError::Server("it did not give an authority's certificate".into()))?;
    if sha256_hex(ca.der()) != pinned {
        return Err(IdentityError::WrongServer);
    }

    let producer = producer_of(dir)?;
    let key_pem = key(dir)?;
    let body = serde_json::json!({ "token": token, "producer": producer.to_string(), "request": request(&key_pem)? });
    // Now it is known: the token goes only to a server this authority vouches for.
    let known = http(TIMEOUT, TlsConfig::builder().root_certs(RootCerts::new_with_certs(&[ca])).build());
    ask(&known, &format!("{server}/v1/enrol"), body, dir, key_pem, producer)
}

/// Asks for the next certificate with the current one, and keeps it in `dir`.
pub fn renew(server: &str, dir: &Path, current: &Identity, timeout: Duration) -> Result<Identity, IdentityError> {
    let body = serde_json::json!({ "request": request(&current.key_pem)? });
    ask(&current.http(timeout), &format!("{}/v1/renew", server.trim_end_matches('/')), body, dir, current.key_pem.clone(), current.producer)
}

#[cfg(test)]
mod ticket_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn stored_identity_keys_must_be_private_too() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), KEY, "fixture").unwrap();
        fs::set_permissions(dir.path().join(KEY), fs::Permissions::from_mode(0o640)).unwrap();
        assert!(key(dir.path()).is_err(), "accepted a group-readable identity key");
        fs::set_permissions(dir.path().join(KEY), fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(key(dir.path()).unwrap(), "fixture");
    }

    #[test]
    fn only_a_private_ticket_is_read_and_errors_never_repeat_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.join");
        write(dir.path(), "host.join", "test-ticket\n").unwrap();
        assert_eq!(join_file(&path).unwrap(), "test-ticket");
        symlink(&path, dir.path().join("alias")).unwrap();
        assert!(join_file(&dir.path().join("alias")).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let why = join_file(&path).unwrap_err().to_string();
        assert!(why.contains("owner alone") && !why.contains("test-ticket"));
    }
}
