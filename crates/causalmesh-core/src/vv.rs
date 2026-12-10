//! Version vectors.
//!
//! A version vector maps each replica to the highest counter observed from
//! it. Zero entries are never stored, so every vector has exactly one
//! representation (important for hashing and equality).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::collections::btree_map;

use serde::{Deserialize, Deserializer, Serialize};

use crate::id::{Dot, ReplicaId};

#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize)]
#[serde(transparent)]
pub struct VersionVector(BTreeMap<ReplicaId, u64>);

/// Causal relationship between two version vectors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CausalOrder {
    Equal,
    Before,
    After,
    Concurrent,
}

impl VersionVector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Counter for `replica`, or 0 if absent.
    pub fn get(&self, replica: &ReplicaId) -> u64 {
        self.0.get(replica).copied().unwrap_or(0)
    }

    /// Sets the entry for `replica`. Setting 0 removes the entry.
    pub fn set(&mut self, replica: ReplicaId, counter: u64) {
        if counter == 0 {
            self.0.remove(&replica);
        } else {
            self.0.insert(replica, counter);
        }
    }

    /// True if `dot` is covered by this vector.
    pub fn contains(&self, dot: &Dot) -> bool {
        dot.counter != 0 && self.get(&dot.replica) >= dot.counter
    }

    /// Pointwise maximum.
    pub fn merge(&mut self, other: &VersionVector) {
        for (r, &c) in &other.0 {
            if c > self.get(r) {
                self.0.insert(*r, c);
            }
        }
    }

    /// True if every entry of `self` is ≤ the matching entry of `other`.
    pub fn le(&self, other: &VersionVector) -> bool {
        self.0.iter().all(|(r, &c)| c <= other.get(r))
    }

    pub fn compare(&self, other: &VersionVector) -> CausalOrder {
        match (self.le(other), other.le(self)) {
            (true, true) => CausalOrder::Equal,
            (true, false) => CausalOrder::Before,
            (false, true) => CausalOrder::After,
            (false, false) => CausalOrder::Concurrent,
        }
    }

    pub fn iter(&self) -> btree_map::Iter<'_, ReplicaId, u64> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Total number of dots covered (sum of entries).
    pub fn total(&self) -> u64 {
        self.0.values().sum()
    }

    /// Entries of `self` that `other` does not cover, as `(replica, have, need)`.
    pub fn missing_from(&self, other: &VersionVector) -> Vec<(ReplicaId, u64, u64)> {
        self.0
            .iter()
            .filter(|(r, c)| **c > other.get(r))
            .map(|(r, c)| (*r, other.get(r), *c))
            .collect()
    }

    /// True if any stored entry is zero. Never true for vectors built through
    /// this API. Used to validate decoded data.
    pub(crate) fn has_zero_entry(&self) -> bool {
        self.0.values().any(|&c| c == 0)
    }

    pub(crate) fn from_map_unchecked(map: BTreeMap<ReplicaId, u64>) -> Self {
        Self(map)
    }
}

impl<'de> Deserialize<'de> for VersionVector {
    /// Deserializes without dropping zero entries, so validation can reject
    /// non-canonical input instead of silently normalizing it.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::<ReplicaId, u64>::deserialize(deserializer).map(Self::from_map_unchecked)
    }
}

impl FromIterator<(ReplicaId, u64)> for VersionVector {
    fn from_iter<T: IntoIterator<Item = (ReplicaId, u64)>>(iter: T) -> Self {
        let mut vv = Self::new();
        for (r, c) in iter {
            vv.set(r, c);
        }
        vv
    }
}

impl PartialOrd for VersionVector {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match self.compare(other) {
            CausalOrder::Equal => Some(Ordering::Equal),
            CausalOrder::Before => Some(Ordering::Less),
            CausalOrder::After => Some(Ordering::Greater),
            CausalOrder::Concurrent => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(n: u128) -> ReplicaId {
        ReplicaId::from_u128(n)
    }

    #[test]
    fn contains_and_merge() {
        let mut a: VersionVector = [(r(1), 3)].into_iter().collect();
        let b: VersionVector = [(r(1), 1), (r(2), 4)].into_iter().collect();
        assert!(a.contains(&Dot::new(r(1), 3)));
        assert!(!a.contains(&Dot::new(r(1), 4)));
        assert!(!a.contains(&Dot::new(r(2), 1)));
        assert!(!a.contains(&Dot::new(r(1), 0)));
        a.merge(&b);
        assert_eq!(a.get(&r(1)), 3);
        assert_eq!(a.get(&r(2)), 4);
    }

    #[test]
    fn ordering() {
        let a: VersionVector = [(r(1), 1)].into_iter().collect();
        let b: VersionVector = [(r(1), 2)].into_iter().collect();
        let c: VersionVector = [(r(2), 1)].into_iter().collect();
        assert_eq!(a.compare(&b), CausalOrder::Before);
        assert_eq!(b.compare(&a), CausalOrder::After);
        assert_eq!(a.compare(&c), CausalOrder::Concurrent);
        assert_eq!(a.compare(&a.clone()), CausalOrder::Equal);
        assert!(a < b);
        assert_eq!(a.partial_cmp(&c), None);
    }

    #[test]
    fn zero_entries_are_not_stored() {
        let vv: VersionVector = [(r(1), 0), (r(2), 2)].into_iter().collect();
        assert_eq!(vv.len(), 1);
        assert_eq!(
            serde_json::to_string(&vv).unwrap(),
            format!("{{\"{}\":2}}", r(2))
        );
    }

    #[test]
    fn decoding_keeps_zero_entries_for_validation() {
        let json = format!("{{\"{}\":0}}", r(1));
        let vv: VersionVector = serde_json::from_str(&json).unwrap();
        assert!(vv.has_zero_entry());
    }
}
