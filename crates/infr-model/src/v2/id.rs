//! 128-bit IDs for version 2 objects.
//!
//! An ID is the first 16 bytes of SHA-256 over the kind and then each field. The kind and
//! every field name and text value are written with their length in front, so no value can
//! run into the next one and imitate another key. A number is written as 8 bytes, another ID
//! as 16, each after a byte that says which it is.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// Displayed and serialised as 32 lowercase hex digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id128(pub u128);

impl fmt::Display for Id128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl Serialize for Id128 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Id128 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        let bad = || serde::de::Error::custom(format!("id {text:?} is not 32 hex digits"));
        if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        u128::from_str_radix(&text, 16).map(Id128).map_err(|_| bad())
    }
}

pub struct IdBuilder(Sha256);

impl IdBuilder {
    pub fn new(kind: &str) -> IdBuilder {
        let mut b = IdBuilder(Sha256::new());
        b.prefixed(kind.as_bytes());
        b
    }

    fn prefixed(&mut self, bytes: &[u8]) {
        self.0.update((bytes.len() as u32).to_be_bytes());
        self.0.update(bytes);
    }

    pub fn text(mut self, name: &str, value: &str) -> IdBuilder {
        self.prefixed(name.as_bytes());
        self.0.update([1u8]);
        self.prefixed(value.as_bytes());
        self
    }

    pub fn num(mut self, name: &str, value: u64) -> IdBuilder {
        self.prefixed(name.as_bytes());
        self.0.update([2u8]);
        self.0.update(value.to_be_bytes());
        self
    }

    pub fn id(mut self, name: &str, value: Id128) -> IdBuilder {
        self.prefixed(name.as_bytes());
        self.0.update([3u8]);
        self.0.update(value.0.to_be_bytes());
        self
    }

    pub fn finish(self) -> Id128 {
        let digest = self.0.finalize();
        let mut first = [0u8; 16];
        first.copy_from_slice(&digest[..16]);
        Id128(u128::from_be_bytes(first))
    }
}
