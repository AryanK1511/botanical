//! Collision-free 128-bit permanent stamps (`EntityUid`) for version-controlled project entities.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::str::FromStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// A globally unique 128-bit permanent stamp carried alongside local counting IDs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityUid(pub [u8; 16]);

impl EntityUid {
    /// Generate a collision-free stamp safe across threads, processes, and `wasm32-unknown-unknown`.
    pub fn fresh() -> Self {
        static SEED: OnceLock<[u8; 32]> = OnceLock::new();
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let seed = SEED.get_or_init(|| {
            let mut h = Sha256::new();
            h.update(b"botanical.uid.seed.v1\0");
            for i in 0..4u64 {
                h.update(RandomState::new().hash_one(i).to_le_bytes());
            }
            // SystemTime::now() panics on wasm32-unknown-unknown; mix OS metadata on native targets only.
            #[cfg(not(target_arch = "wasm32"))]
            {
                h.update(std::process::id().to_le_bytes());
                if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
                    h.update(d.as_nanos().to_le_bytes());
                }
            }
            h.finalize().into()
        });

        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut h = Sha256::new();
        h.update(b"botanical.uid.fresh.v1\0");
        h.update(seed);
        h.update(seq.to_le_bytes());
        from_digest(h.finalize().into(), 0x40)
    }

    /// Repeatable stamp for legacy backfill and deterministic duplicate repair.
    pub fn deterministic(domain: &str, parts: &[u64]) -> Self {
        let mut h = Sha256::new();
        h.update(b"botanical.uid.v1\0");
        h.update(domain.as_bytes());
        h.update(b"\0");
        for &p in parts {
            h.update(p.to_le_bytes());
        }
        from_digest(h.finalize().into(), 0x50)
    }

    pub fn is_zero(self) -> bool {
        self.0 == [0u8; 16]
    }
}

fn from_digest(digest: [u8; 32], version_bits: u8) -> EntityUid {
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // Set RFC 4122/9562 version & variant bits so zero is never produced and fresh/deterministic namespaces never overlap.
    bytes[6] = (bytes[6] & 0x0f) | version_bits;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    EntityUid(bytes)
}

impl fmt::Display for EntityUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for EntityUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EntityUid({self})")
    }
}

impl FromStr for EntityUid {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let raw = s.as_bytes();
        if raw.len() != 32 {
            return Err("entity uid must be 32 hex characters");
        }
        let mut bytes = [0u8; 16];
        for (slot, pair) in bytes.iter_mut().zip(raw.as_chunks::<2>().0) {
            let hi = hex_nibble(pair[0]).ok_or("invalid hex digit in entity uid")?;
            let lo = hex_nibble(pair[1]).ok_or("invalid hex digit in entity uid")?;
            *slot = (hi << 4) | lo;
        }
        Ok(EntityUid(bytes))
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl Serialize for EntityUid {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for EntityUid {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_uids_are_unique_non_zero_and_roundtrip_hex() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..64 {
            let u = EntityUid::fresh();
            assert!(!u.is_zero());
            assert!(seen.insert(u));
            let json = serde_json::to_string(&u).unwrap();
            assert_eq!(json.len(), 34); // quotes + 32 lowercase hex chars
            assert_eq!(serde_json::from_str::<EntityUid>(&json).unwrap(), u);
        }
        assert!(serde_json::from_str::<EntityUid>("\"deadbeef\"").is_err());
        assert!(serde_json::from_str::<EntityUid>("\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"").is_err());
    }

    #[test]
    fn deterministic_is_repeatable_and_domain_separated() {
        let a = EntityUid::deterministic("clip", &[1, 2, 3]);
        let b = EntityUid::deterministic("clip", &[1, 2, 3]);
        let c = EntityUid::deterministic("track", &[1, 2, 3]);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(!a.is_zero());
    }
}
