//! The server's own certificate authority.
//!
//! One authority per installation, made the first time the server starts and kept in its data
//! directory. It signs two kinds of certificate: the server's own, which agents check, and
//! each agent's, which the server checks. An agent's certificate says who the agent is in a
//! name of this form, and in nothing the agent asked for:
//!
//! ```text
//! infrensic://agent/<tenant>/<producer>
//! ```

use std::fs;
use std::io::Write;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use infr_model::v2::Id128;
use rcgen::{BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PublicKeyData, SanType, SerialNumber};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};

use crate::gateway::Identity;

const CA_CERT: &str = "ca.pem";
const CA_KEY: &str = "ca-key.pem";
const NAME_PREFIX: &str = "infrensic://agent/";
/// The authority's own life, and the server certificate's. Ten years.
const LONG: Duration = Duration::from_secs(10 * 365 * 86_400);
/// An agent's certificate, unless told otherwise. The agent renews it at two thirds of this.
pub const AGENT_LIFE: Duration = Duration::from_secs(30 * 86_400);

#[derive(Debug)]
pub struct PkiError(pub String);

impl std::fmt::Display for PkiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PkiError {}

fn failed(what: &str, e: impl std::fmt::Display) -> PkiError {
    PkiError(format!("{what}: {e}"))
}

pub struct Authority {
    ca_pem: String,
    ca_der: Vec<u8>,
    issuer: Issuer<'static, KeyPair>,
    life: Duration,
}

/// A certificate for an agent, and what the registry keeps about it.
#[derive(Clone, Debug)]
pub struct Issued {
    pub certificate: String,
    pub not_before_s: u64,
    pub not_after_s: u64,
    /// Of the public key it was issued to.
    pub key_hash: String,
}

/// SHA-256, in hex.
pub fn fingerprint(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], PkiError> {
    let mut bytes = [0u8; N];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).map_err(|_| PkiError("the system gave no random bytes".into()))?;
    Ok(bytes)
}

/// The first certificate in a PEM text, as DER.
pub fn certificate_der(pem: &str) -> Option<Vec<u8>> {
    CertificateDer::from_pem_slice(pem.as_bytes()).ok().map(|der| der.to_vec())
}

/// Who a certificate of ours says its holder is, and the last second it is good for. The
/// certificate must already have been checked against the authority: this only reads it.
pub fn holder_of(certificate: &[u8]) -> Option<(Identity, u64)> {
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate).ok()?;
    let names = parsed.subject_alternative_name().ok()??;
    let identity = names.value.general_names.iter().find_map(|name| {
        let x509_parser::extensions::GeneralName::URI(uri) = name else { return None };
        let (tenant, producer) = uri.strip_prefix(NAME_PREFIX)?.split_once('/')?;
        if !tenant_is_plain(tenant) || producer.len() != 32 {
            return None;
        }
        Some(Identity { tenant: tenant.to_string(), producer: Id128(u128::from_str_radix(producer, 16).ok()?) })
    })?;
    Some((identity, u64::try_from(parsed.validity().not_after.timestamp()).ok()?))
}

pub fn identity_of(certificate: &[u8]) -> Option<Identity> {
    holder_of(certificate).map(|(identity, _)| identity)
}

/// A tenant's name goes into certificates and keys as it is: lower-case letters, digits and hyphens.
pub fn tenant_is_plain(tenant: &str) -> bool {
    (1..=63).contains(&tenant.len()) && tenant.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn date(seconds: u64) -> Result<time::OffsetDateTime, PkiError> {
    time::OffsetDateTime::from_unix_timestamp(seconds as i64).map_err(|e| failed("a date", e))
}

fn ca_params() -> Result<CertificateParams, PkiError> {
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, format!("Infrensic authority {}", &fingerprint(&random_bytes::<8>()?)[..8]));
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    let now = seconds(SystemTime::now());
    (params.not_before, params.not_after) = (date(now.saturating_sub(3_600))?, date(now + LONG.as_secs())?);
    Ok(params)
}

fn serial() -> Result<SerialNumber, PkiError> {
    let mut bytes = random_bytes::<16>()?;
    // A serial number is a positive number.
    bytes[0] &= 0x7f;
    Ok(SerialNumber::from_slice(&bytes))
}

impl Authority {
    fn make() -> Result<(Authority, String), PkiError> {
        let key = KeyPair::generate().map_err(|e| failed("making the authority's key", e))?;
        let key_pem = key.serialize_pem();
        let params = ca_params()?;
        let certificate = params.self_signed(&key).map_err(|e| failed("signing the authority", e))?;
        let authority = Authority { ca_pem: certificate.pem(), ca_der: certificate.der().to_vec(), issuer: Issuer::new(params, key), life: AGENT_LIFE };
        Ok((authority, key_pem))
    }

    /// An authority that lives as long as this process. For tests.
    pub fn ephemeral() -> Result<Authority, PkiError> {
        Authority::make().map(|(authority, _)| authority)
    }

    /// The authority kept in `dir`, made now if there is none. Its key is readable by the
    /// server's user alone, is read through no link, and must be the key of its certificate.
    pub fn open(dir: &Path) -> Result<Authority, PkiError> {
        let (cert_path, key_path) = (dir.join(CA_CERT), dir.join(CA_KEY));
        fs::create_dir_all(dir).map_err(|e| failed("making the data directory", e))?;
        let service = std::env::var_os("INFR_SERVER_UID").map(|uid| {
            uid.to_str().and_then(|s| s.parse::<u32>().ok()).ok_or_else(|| PkiError("INFR_SERVER_UID must name a numeric service UID".into()))
        }).transpose()?;
        let key_pem = match read_private_as(&key_path, reader_uid(), service)? {
            Some(pem) => pem,
            None => {
                if cert_path.exists() {
                    return Err(PkiError(format!("{} is there and its key is not", cert_path.display())));
                }
                let key = KeyPair::generate().map_err(|e| failed("making the authority's key", e))?;
                let pem = key.serialize_pem();
                write_new(&key_path, &pem, 0o600)?;
                pem
            }
        };
        let key = KeyPair::from_pem(&key_pem).map_err(|e| failed("the authority's key", e))?;
        let ca_pem = match fs::read_to_string(&cert_path) {
            Ok(pem) => pem,
            // The key was written and the certificate not: a server that stopped between the two, before any agent knew it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let certificate = ca_params()?.self_signed(&key).map_err(|e| failed("signing the authority", e))?;
                write_new(&cert_path, &certificate.pem(), 0o644)?;
                certificate.pem()
            }
            Err(e) => return Err(failed("reading the authority's certificate", e)),
        };
        let ca_der = certificate_der(&ca_pem).ok_or_else(|| PkiError("the authority's certificate is not one".into()))?;
        let (_, parsed) = x509_parser::parse_x509_certificate(&ca_der).map_err(|e| failed("the authority's certificate", e))?;
        if parsed.public_key().subject_public_key.data.as_ref() != key.public_key_raw() {
            return Err(PkiError(format!("{} is not the certificate of the key in {}", cert_path.display(), key_path.display())));
        }
        let issuer = Issuer::from_ca_cert_pem(&ca_pem, key).map_err(|e| failed("the authority's certificate", e))?;
        Ok(Authority { ca_pem, ca_der, issuer, life: AGENT_LIFE })
    }

    /// The same authority, issuing agents certificates of another life.
    pub fn with_life(mut self, life: Duration) -> Authority {
        self.life = life;
        self
    }

    pub fn ca_pem(&self) -> &str {
        &self.ca_pem
    }

    /// What a join token carries, so that an agent knows this authority before it trusts it.
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.ca_der)
    }

    /// The hash of the public key a request was made with. An error if the request is not one,
    /// or is not signed with that key.
    pub fn key_hash(&self, request_pem: &str) -> Result<String, PkiError> {
        let request = CertificateSigningRequestParams::from_pem(request_pem).map_err(|e| failed("the request", e))?;
        Ok(fingerprint(&request.public_key.subject_public_key_info()))
    }

    /// A certificate for the key that made the request, saying it is this producer of this
    /// tenant. Nothing else the request asks for is granted.
    pub fn issue_agent(&self, request_pem: &str, tenant: &str, producer: Id128, now: SystemTime) -> Result<Issued, PkiError> {
        let request = CertificateSigningRequestParams::from_pem(request_pem).map_err(|e| failed("the request", e))?;
        if !tenant_is_plain(tenant) {
            return Err(PkiError("the tenant's name cannot go in a certificate".into()));
        }
        let not_before_s = seconds(now);
        let not_after_s = not_before_s + self.life.as_secs().max(1);
        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, format!("agent {producer}"));
        params.distinguished_name = name;
        params.subject_alt_names = vec![SanType::URI(format!("{NAME_PREFIX}{tenant}/{producer}").try_into().map_err(|e| failed("the agent's name", e))?)];
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.serial_number = Some(serial()?);
        params.use_authority_key_identifier_extension = true;
        (params.not_before, params.not_after) = (date(not_before_s)?, date(not_after_s)?);
        let certificate = params.signed_by(&request.public_key, &self.issuer).map_err(|e| failed("signing the agent's certificate", e))?;
        Ok(Issued { certificate: certificate.pem(), not_before_s, not_after_s, key_hash: fingerprint(&request.public_key.subject_public_key_info()) })
    }

    /// How the server answers TLS: with a certificate of its own for these names, made now,
    /// and asking each client for one of ours. A client without one is let in as nobody.
    pub fn server_config(&self, names: &[String]) -> Result<Arc<ServerConfig>, PkiError> {
        let key = KeyPair::generate().map_err(|e| failed("making the server's key", e))?;
        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "Infrensic server");
        params.distinguished_name = name;
        for name in names {
            params.subject_alt_names.push(match name.parse::<IpAddr>() {
                Ok(address) => SanType::IpAddress(address),
                Err(_) => SanType::DnsName(name.clone().try_into().map_err(|e| failed("a name of the server", e))?),
            });
        }
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.serial_number = Some(serial()?);
        params.use_authority_key_identifier_extension = true;
        let now = seconds(SystemTime::now());
        (params.not_before, params.not_after) = (date(now.saturating_sub(3_600))?, date(now + LONG.as_secs())?);
        let certificate = params.signed_by(&key, &self.issuer).map_err(|e| failed("signing the server's certificate", e))?;

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(self.ca_der.clone())).map_err(|e| failed("the authority's certificate", e))?;
        let clients = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider)).allow_unauthenticated().build().map_err(|e| failed("the check of agents' certificates", e))?;
        let chain = vec![certificate.der().clone(), CertificateDer::from(self.ca_der.clone())];
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let config = ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| failed("TLS versions", e))?.with_client_cert_verifier(clients).with_single_cert(chain, key).map_err(|e| failed("the server's certificate", e))?;
        Ok(Arc::new(config))
    }
}

/// `O_NOFOLLOW`, without a dependency for one number.
fn libc_nofollow() -> i32 {
    0o400000
}

/// Pin the file being checked. A link is refused and opening a FIFO cannot wait for a writer.
pub fn open_credential(path: &Path) -> std::io::Result<fs::File> {
    const O_NONBLOCK: i32 = 0o4000;
    fs::OpenOptions::new().read(true).custom_flags(libc_nofollow() | O_NONBLOCK).open(path)
}

/// Why an opened file is not private. The words quote nothing of it.
#[derive(Debug, PartialEq, Eq)]
pub enum NotPrivate {
    NotFile,
    /// Its mode, which lets a group or others in.
    Open(u32),
    /// Its owner, who is neither this process's user nor root.
    Owner(u32),
}

impl std::fmt::Display for NotPrivate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotPrivate::NotFile => write!(f, "is not a plain file"),
            NotPrivate::Open(mode) => write!(f, "can be used by others than its owner (its mode is {mode:03o})"),
            NotPrivate::Owner(uid) => write!(f, "belongs to the user {uid}, not to this process's user or root"),
        }
    }
}

/// What was seen of an opened file or directory.
#[derive(Clone, Copy, Debug)]
struct Seen {
    plain: bool,
    directory: bool,
    mode: u32,
    uid: u32,
}

impl Seen {
    fn of(meta: &fs::Metadata) -> Seen {
        use std::os::unix::fs::MetadataExt;
        Seen { plain: meta.is_file(), directory: meta.is_dir(), mode: meta.mode() & 0o7777, uid: meta.uid() }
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

/// The one rule of a private file, judged on the file opened: a plain file that no group and no
/// one else can use, of this process's user or of root. A process whose user is not known reads
/// root's alone. Root also reads a file owned by the service UID supplied by its caller.
fn judge(file: Seen, reader: Option<u32>, service: Option<u32>, open_to: u32) -> Result<(), NotPrivate> {
    if !file.plain {
        return Err(NotPrivate::NotFile);
    }
    if file.mode & open_to != 0 {
        return Err(NotPrivate::Open(file.mode & 0o777));
    }
    if file.uid == 0 || Some(file.uid) == reader || (reader == Some(0) && Some(file.uid) == service) {
        return Ok(());
    }
    Err(NotPrivate::Owner(file.uid))
}

/// Whether an opened file is private by the one rule. Every reader of a private file asks this
/// of the file it opened, before it reads a byte.
pub fn private(meta: &fs::Metadata) -> Result<(), NotPrivate> {
    judge(Seen::of(meta), reader_uid(), None, 0o077)
}

/// A credential systemd loaded for this service (`LoadCredential=`) is root's, read-only, in the
/// directory systemd made for the unit under `/run/credentials`, and reaches a `User=` service by
/// an access list: its mode then shows the list's mask in the group's place. The environment only
/// names the directory. What decides is the directory opened: root's, closed to others, in a
/// root's directory no one else can write.
fn systemd_credential(named: Option<&Path>, parent: &Path, dir: Seen, above: Seen, file: Seen) -> bool {
    use std::path::Component;
    let Some(named) = named.filter(|named| *named == parent) else { return false };
    let mut parts = named.components();
    let place = matches!((parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(Component::RootDir), Some(Component::Normal(run)), Some(Component::Normal(credentials)), Some(Component::Normal(_)), None)
        if run == "run" && credentials == "credentials");
    place && dir.directory && dir.uid == 0 && dir.mode & 0o007 == 0 && above.directory && above.uid == 0 && above.mode & 0o022 == 0 && file.uid == 0
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const O_DIRECTORY: i32 = 0o40000;
#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
const O_DIRECTORY: i32 = 0o200000;
/// A handle that reads nothing: a directory is entered through it without the right to list it.
const O_PATH: i32 = 0o10000000;

/// A private file's text, if it is there: a plain file, through no link, that only its owner can
/// read, of this process's user or root. It is opened through a handle on its directory, so what
/// is judged of the directory is the directory the file is in.
pub fn read_private(path: &Path) -> Result<Option<String>, PkiError> {
    read_private_as(path, reader_uid(), None)
}

fn read_private_as(path: &Path, reader: Option<u32>, service: Option<u32>) -> Result<Option<String>, PkiError> {
    use std::os::fd::AsRawFd;
    let Some(name) = path.file_name() else { return Err(PkiError(format!("{} names no file", path.display()))) };
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = match fs::OpenOptions::new().read(true).custom_flags(O_PATH | O_DIRECTORY).open(parent) {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(&parent.display().to_string(), e)),
    };
    let inside = Path::new("/proc/self/fd").join(dir.as_raw_fd().to_string());
    let file = match open_credential(&inside.join(name)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(&format!("{} (a link is not followed)", path.display()), e)),
    };
    let seen = |meta: std::io::Result<fs::Metadata>| meta.map(|m| Seen::of(&m)).map_err(|e| failed(&path.display().to_string(), e));
    let (meta, directory) = (seen(file.metadata())?, seen(dir.metadata())?);
    let named = std::env::var_os("CREDENTIALS_DIRECTORY");
    let loaded = named.is_some() && systemd_credential(named.as_deref().map(Path::new), parent, directory, seen(fs::metadata(inside.join("..")))?, meta);
    match judge(meta, reader, service, if loaded { 0o027 } else { 0o077 }) {
        Ok(()) => std::io::read_to_string(file).map(Some).map_err(|e| failed(&path.display().to_string(), e)),
        Err(NotPrivate::Owner(uid)) => Err(PkiError(format!("{} belongs to the user {uid}: a private file must be this process's user's or root's", path.display()))),
        Err(_) => Err(PkiError(format!("{} must be a file only its owner can read", path.display()))),
    }
}

/// Writes a file that is not there yet, whole and on disk, with its directory.
fn write_new(path: &Path, text: &str, mode: u32) -> Result<(), PkiError> {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(mode).custom_flags(libc_nofollow()).open(path).map_err(|e| failed(&format!("writing {}", path.display()), e))?;
    file.write_all(text.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| failed(&format!("writing {}", path.display()), e))?;
    if let Some(dir) = path.parent() {
        let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

#[cfg(test)]
mod private_tests {
    use super::*;

    const fn file(mode: u32, uid: u32) -> Seen {
        Seen { plain: true, directory: false, mode, uid }
    }

    const fn dir(mode: u32, uid: u32) -> Seen {
        Seen { plain: false, directory: true, mode, uid }
    }

    #[test]
    fn a_private_file_is_the_readers_or_roots_and_closed_to_others() {
        assert_eq!(judge(file(0o600, 1000), Some(1000), None, 0o077), Ok(()));
        assert_eq!(judge(file(0o400, 0), Some(1000), None, 0o077), Ok(()), "root's file");
        assert_eq!(judge(file(0o600, 1001), Some(1000), None, 0o077), Err(NotPrivate::Owner(1001)), "another user's file");
        assert_eq!(judge(file(0o600, 1001), Some(0), None, 0o077), Err(NotPrivate::Owner(1001)), "root without an expected service UID");
        assert_eq!(judge(file(0o600, 1001), Some(0), Some(1001), 0o077), Ok(()), "root with the expected service UID");
        assert_eq!(judge(file(0o600, 1001), Some(1000), Some(1001), 0o077), Err(NotPrivate::Owner(1001)), "only root can read for another UID");
        assert_eq!(judge(file(0o600, 1000), None, None, 0o077), Err(NotPrivate::Owner(1000)), "a reader whose user is not known reads root's alone");
        assert_eq!(judge(file(0o640, 1000), Some(1000), None, 0o077), Err(NotPrivate::Open(0o640)));
        assert_eq!(judge(file(0o604, 1000), Some(1000), None, 0o027), Err(NotPrivate::Open(0o604)));
        assert_eq!(judge(dir(0o700, 1000), Some(1000), None, 0o077), Err(NotPrivate::NotFile));
    }

    #[test]
    fn root_checks_the_open_file_against_the_service_named_by_the_caller() {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("token");
        write_new(&path, "fixture", 0o600).unwrap();
        let uid = path.metadata().unwrap().uid();
        if uid != 0 {
            for other in [None, Some(uid + 1)] {
                assert!(read_private_as(&path, Some(0), other).is_err(), "matching a parent UID must not grant access");
            }
        }
        assert_eq!(read_private_as(&path, Some(0), Some(uid)).unwrap().as_deref(), Some("fixture"));
    }

    #[test]
    fn group_access_is_granted_by_the_directory_systemd_made_and_not_by_its_name() {
        let unit = Path::new("/run/credentials/infrensic-server.service");
        let (made, above, loaded) = (dir(0o550, 0), dir(0o755, 0), file(0o440, 0));
        assert!(systemd_credential(Some(unit), unit, made, above, loaded));
        assert!(!systemd_credential(None, unit, made, above, loaded), "nothing named it");
        assert!(!systemd_credential(Some(unit), Path::new("/run/credentials/other.service"), made, above, loaded), "a file in another directory");
        let lookalike = Path::new("/tmp/x/infrensic-server.service");
        assert!(!systemd_credential(Some(lookalike), lookalike, made, above, loaded), "the same name elsewhere");
        let climbing = Path::new("/run/credentials/../../tmp");
        assert!(!systemd_credential(Some(climbing), climbing, made, above, loaded));
        assert!(!systemd_credential(Some(unit), unit, dir(0o550, 1000), above, loaded), "a directory of the service's user");
        assert!(!systemd_credential(Some(unit), unit, dir(0o551, 0), above, loaded), "a directory others can enter");
        assert!(!systemd_credential(Some(unit), unit, made, dir(0o1777, 0), loaded), "in a directory anyone can write");
        assert!(!systemd_credential(Some(unit), unit, made, dir(0o755, 1000), loaded), "in a user's directory");
        assert!(!systemd_credential(Some(unit), unit, made, above, file(0o440, 1000)), "a file of the service's user");
    }
}
