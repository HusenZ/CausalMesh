//! Operations: the unit of replication.
//!
//! An operation carries its unique [`Dot`] and its causal context `deps` (the
//! full version vector of its origin when it was created). Together these
//! form a dotted version vector. Each operation also carries a SHA-256 hash
//! of its canonical encoding. This detects corruption and equivocation (the
//! same dot reused for different content).

use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::id::{Dot, ReplicaId};
use crate::vv::VersionVector;

/// Maximum key length in bytes.
pub const MAX_KEY_LEN: usize = 1024;
/// Maximum value length in bytes.
pub const MAX_VALUE_LEN: usize = 1024 * 1024;

const ENCODING_TAG: &[u8] = b"causalmesh-op-v1";
const KIND_PUT: u8 = 1;
const KIND_DELETE: u8 = 2;

/// What an operation does to its key.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum OpKind {
    /// Write a value.
    Put { value: String },
    /// Explicit tombstone: removes every value the operation causally observed.
    Delete,
}

impl OpKind {
    pub fn is_delete(&self) -> bool {
        matches!(self, OpKind::Delete)
    }

    pub fn value(&self) -> Option<&str> {
        match self {
            OpKind::Put { value } => Some(value),
            OpKind::Delete => None,
        }
    }
}

/// SHA-256 digest of an operation's canonical encoding.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OpHash([u8; 32]);

impl OpHash {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for OpHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for OpHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OpHash({self})")
    }
}

impl Serialize for OpHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for OpHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct HashVisitor;
        impl Visitor<'_> for HashVisitor {
            type Value = OpHash;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a 64-character lowercase hex SHA-256 digest")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<OpHash, E> {
                if v.len() != 64 || !v.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
                    return Err(E::custom(format!("invalid hash {v:?}")));
                }
                let mut out = [0u8; 32];
                for (i, byte) in out.iter_mut().enumerate() {
                    *byte = u8::from_str_radix(&v[i * 2..i * 2 + 2], 16).map_err(E::custom)?;
                }
                Ok(OpHash(out))
            }
        }
        deserializer.deserialize_str(HashVisitor)
    }
}

/// A replicated operation on one key.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Operation {
    /// Unique identifier.
    pub id: Dot,
    /// Causal context: the origin's applied version vector at creation time.
    pub deps: VersionVector,
    pub key: String,
    pub kind: OpKind,
    /// SHA-256 of the canonical encoding of all fields above.
    pub hash: OpHash,
}

impl Operation {
    /// Builds an operation and computes its hash. Does not validate; see
    /// [`Operation::validate`].
    pub fn new(id: Dot, deps: VersionVector, key: impl Into<String>, kind: OpKind) -> Self {
        let key = key.into();
        let hash = compute_hash(&id, &deps, &key, &kind);
        Self {
            id,
            deps,
            key,
            kind,
            hash,
        }
    }

    pub fn origin(&self) -> ReplicaId {
        self.id.replica
    }

    /// Recomputes the hash from the operation's content.
    pub fn compute_hash(&self) -> OpHash {
        compute_hash(&self.id, &self.deps, &self.key, &self.kind)
    }

    /// True if `other` is in this operation's causal past.
    pub fn depends_on(&self, other: &Dot) -> bool {
        self.deps.contains(other)
    }

    /// Structural validation that needs no replica state: counter, causal
    /// context shape, key/value limits and hash integrity.
    pub fn validate(&self) -> Result<()> {
        let invalid = |reason: String| Error::InvalidOperation {
            dot: self.id,
            reason,
        };
        if self.id.counter == 0 {
            return Err(invalid("counter must be at least 1".into()));
        }
        if self.deps.has_zero_entry() {
            return Err(invalid(
                "causal context contains a zero entry (non-canonical)".into(),
            ));
        }
        let own = self.deps.get(&self.id.replica);
        if own != self.id.counter - 1 {
            return Err(invalid(format!(
                "causal context must contain exactly the origin's previous operation \
                 (expected {}, found {own})",
                self.id.counter - 1
            )));
        }
        validate_key(&self.key).map_err(|e| invalid(e.to_string()))?;
        if let OpKind::Put { value } = &self.kind {
            validate_value(value).map_err(|e| invalid(e.to_string()))?;
        }
        if self.compute_hash() != self.hash {
            return Err(Error::HashMismatch { dot: self.id });
        }
        Ok(())
    }
}

/// Checks the key constraints shared by local writes and imports.
pub fn validate_key(key: &str) -> Result<()> {
    if key.is_empty() {
        return Err(Error::InvalidKey("key must not be empty".into()));
    }
    if key.len() > MAX_KEY_LEN {
        return Err(Error::InvalidKey(format!(
            "key is {} bytes; maximum is {MAX_KEY_LEN}",
            key.len()
        )));
    }
    Ok(())
}

/// Checks the value constraints shared by local writes and imports.
pub fn validate_value(value: &str) -> Result<()> {
    if value.len() > MAX_VALUE_LEN {
        return Err(Error::InvalidValue(format!(
            "value is {} bytes; maximum is {MAX_VALUE_LEN}",
            value.len()
        )));
    }
    Ok(())
}

/// Canonical byte encoding (see PLAN.md §2.3). Independent of JSON formatting.
pub fn canonical_encoding(id: &Dot, deps: &VersionVector, key: &str, kind: &OpKind) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64 + key.len() + deps.len() * 24);
    buf.extend_from_slice(ENCODING_TAG);
    buf.extend_from_slice(id.replica.as_bytes());
    buf.extend_from_slice(&id.counter.to_be_bytes());
    push_bytes(&mut buf, key.as_bytes());
    match kind {
        OpKind::Put { value } => {
            buf.push(KIND_PUT);
            push_bytes(&mut buf, value.as_bytes());
        }
        OpKind::Delete => buf.push(KIND_DELETE),
    }
    buf.extend_from_slice(&(deps.len() as u32).to_be_bytes());
    for (replica, counter) in deps.iter() {
        buf.extend_from_slice(replica.as_bytes());
        buf.extend_from_slice(&counter.to_be_bytes());
    }
    buf
}

fn push_bytes(buf: &mut Vec<u8>, bytes: &[u8]) {
    // Lengths are bounded by MAX_KEY_LEN / MAX_VALUE_LEN, far below u32::MAX.
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
}

fn compute_hash(id: &Dot, deps: &VersionVector, key: &str, kind: &OpKind) -> OpHash {
    let digest = Sha256::digest(canonical_encoding(id, deps, key, kind));
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_slice());
    OpHash(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(n: u128) -> ReplicaId {
        ReplicaId::from_u128(n)
    }

    #[test]
    fn valid_operation_passes() {
        let deps: VersionVector = [(r(1), 2), (r(2), 5)].into_iter().collect();
        let op = Operation::new(
            Dot::new(r(1), 3),
            deps,
            "k",
            OpKind::Put { value: "v".into() },
        );
        op.validate().unwrap();
    }

    #[test]
    fn hash_covers_every_field() {
        let base = Operation::new(Dot::new(r(1), 1), VersionVector::new(), "k", OpKind::Delete);
        let variants = [
            Operation::new(Dot::new(r(2), 1), VersionVector::new(), "k", OpKind::Delete),
            Operation::new(
                Dot::new(r(1), 1),
                [(r(3), 1)].into_iter().collect(),
                "k",
                OpKind::Delete,
            ),
            Operation::new(
                Dot::new(r(1), 1),
                VersionVector::new(),
                "k2",
                OpKind::Delete,
            ),
            Operation::new(
                Dot::new(r(1), 1),
                VersionVector::new(),
                "k",
                OpKind::Put {
                    value: String::new(),
                },
            ),
        ];
        for v in variants {
            assert_ne!(v.hash, base.hash, "{v:?}");
        }
    }

    #[test]
    fn rejects_bad_structure() {
        let zero = Operation::new(Dot::new(r(1), 0), VersionVector::new(), "k", OpKind::Delete);
        assert!(matches!(
            zero.validate(),
            Err(Error::InvalidOperation { .. })
        ));

        let gap = Operation::new(Dot::new(r(1), 3), VersionVector::new(), "k", OpKind::Delete);
        assert!(matches!(
            gap.validate(),
            Err(Error::InvalidOperation { .. })
        ));

        let self_dep = Operation::new(
            Dot::new(r(1), 1),
            [(r(1), 1)].into_iter().collect(),
            "k",
            OpKind::Delete,
        );
        assert!(matches!(
            self_dep.validate(),
            Err(Error::InvalidOperation { .. })
        ));

        let empty_key = Operation::new(Dot::new(r(1), 1), VersionVector::new(), "", OpKind::Delete);
        assert!(matches!(
            empty_key.validate(),
            Err(Error::InvalidOperation { .. })
        ));

        let mut tampered = Operation::new(
            Dot::new(r(1), 1),
            VersionVector::new(),
            "k",
            OpKind::Put { value: "a".into() },
        );
        tampered.kind = OpKind::Put { value: "b".into() };
        assert!(matches!(
            tampered.validate(),
            Err(Error::HashMismatch { .. })
        ));
    }

    #[test]
    fn json_roundtrip() {
        let op = Operation::new(
            Dot::new(r(1), 1),
            VersionVector::new(),
            "k",
            OpKind::Put { value: "v".into() },
        );
        let json = serde_json::to_string(&op).unwrap();
        let back: Operation = serde_json::from_str(&json).unwrap();
        assert_eq!(back, op);
        back.validate().unwrap();
    }

    /// Golden vector shared with verification/reference.py so the Python
    /// re-implementation of the canonical encoding stays in sync.
    #[test]
    fn golden_hash() {
        let op = Operation::new(
            Dot::new(r(1), 2),
            [(r(1), 1), (r(2), 3)].into_iter().collect(),
            "greeting",
            OpKind::Put {
                value: "hello".into(),
            },
        );
        assert_eq!(
            op.hash.to_string(),
            "08f84bc2f550fda3d682785facd7a736120be7f6e1c45aa319af287842611a5a",
            "canonical encoding changed; update PLAN.md and verification/reference.py"
        );
    }
}
