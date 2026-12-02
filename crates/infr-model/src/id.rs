//! Stable entity identifiers.
//!
//! An ID is the first 8 bytes of SHA-256 over the kind, a zero byte and a key,
//! read big-endian. SHA-256 is used so that an implementation in another
//! language produces the same IDs from the same keys.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntityKind {
    Host,
    Service,
    Instance,
}

impl EntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntityKind::Host => "host",
            EntityKind::Service => "service",
            EntityKind::Instance => "instance",
        }
    }
}

/// Displayed and serialised as 16 lowercase hex digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityId(pub u64);

impl EntityId {
    pub fn from_key(kind: EntityKind, key: &str) -> EntityId {
        let mut hasher = Sha256::new();
        hasher.update(kind.as_str().as_bytes());
        hasher.update([0u8]);
        hasher.update(key.as_bytes());
        let digest = hasher.finalize();
        let mut first = [0u8; 8];
        first.copy_from_slice(&digest[..8]);
        EntityId(u64::from_be_bytes(first))
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl Serialize for EntityId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for EntityId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        if text.len() != 16 {
            return Err(serde::de::Error::custom(format!("entity id {text:?} is not 16 hex digits")));
        }
        u64::from_str_radix(&text, 16)
            .map(EntityId)
            .map_err(|_| serde::de::Error::custom(format!("entity id {text:?} is not 16 hex digits")))
    }
}

/// A host is identified by its machine ID.
pub fn host_key(machine_id: &str) -> String {
    machine_id.to_string()
}

/// A service is identified inside a scope, which is the fleet or cluster name.
/// The namespace is `-` outside Kubernetes.
pub fn service_key(scope: &str, namespace: &str, name: &str) -> String {
    format!("{scope}/{namespace}/{name}")
}

/// An instance is one process incarnation. The boot ID and start time make the
/// key survive PID reuse and reboots.
pub fn instance_key(machine_id: &str, boot_id: &str, pid: u32, start_ticks: u64) -> String {
    format!("{machine_id}/{boot_id}/{pid}/{start_ticks}")
}
