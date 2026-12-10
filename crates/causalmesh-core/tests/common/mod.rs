//! Shared deterministic helpers for integration tests.
#![allow(dead_code)]

use std::collections::BTreeMap;

use causalmesh_core::{
    Dot, KeyState, MemoryLog, OpKind, OpLog, Operation, Replica, ReplicaId, VersionVector,
    reference,
};

pub type Mem = Replica<MemoryLog>;

pub fn rid(n: u128) -> ReplicaId {
    ReplicaId::from_u128(n)
}

/// `n` in-memory replicas with ids 1..=n.
pub fn peers(n: usize) -> Vec<Mem> {
    (1..=n as u128)
        .map(|i| Replica::in_memory(rid(i)))
        .collect()
}

/// Two-way sync between `peers[i]` and `peers[j]`.
pub fn sync(peers: &mut [Mem], i: usize, j: usize) {
    assert_ne!(i, j);
    let (lo, hi) = (i.min(j), i.max(j));
    let (left, right) = peers.split_at_mut(hi);
    left[lo].sync_with(&mut right[0]).expect("sync");
}

/// Syncs every pair twice, which is enough for full convergence.
pub fn full_sync(peers: &mut [Mem]) {
    for _ in 0..2 {
        for i in 0..peers.len() {
            for j in (i + 1)..peers.len() {
                sync(peers, i, j);
            }
        }
    }
}

/// Asserts every replica is internally consistent and all hold an
/// identical state.
pub fn assert_converged<L: OpLog>(replicas: &[&Replica<L>]) {
    for r in replicas {
        r.verify()
            .unwrap_or_else(|e| panic!("replica {} invalid: {e}", r.id()));
    }
    let first = replicas[0];
    for r in &replicas[1..] {
        assert_eq!(
            r.version_vector(),
            first.version_vector(),
            "version vectors differ"
        );
        assert_eq!(
            r.state().materialized(),
            first.state().materialized(),
            "materialized states differ between {} and {}",
            first.id(),
            r.id()
        );
    }
}

pub fn assert_all_converged(peers: &[Mem]) {
    let refs: Vec<&Mem> = peers.iter().collect();
    assert_converged(&refs);
}

/// Live values of a key, sorted.
pub fn values<L: OpLog>(r: &Replica<L>, key: &str) -> Vec<String> {
    let mut v: Vec<String> = r.get(key).values().into_iter().map(String::from).collect();
    v.sort();
    v
}

pub fn tombstone_count(state: &KeyState) -> usize {
    match state {
        KeyState::Deleted { tombstones } | KeyState::Conflict { tombstones, .. } => {
            tombstones.len()
        }
        _ => 0,
    }
}

/// Hand-built operation (for invalid-history tests).
pub fn op(replica: u128, counter: u64, deps: &[(u128, u64)], key: &str, kind: OpKind) -> Operation {
    let deps: VersionVector = deps.iter().map(|&(r, c)| (rid(r), c)).collect();
    Operation::new(Dot::new(rid(replica), counter), deps, key, kind)
}

pub fn put_kind(v: &str) -> OpKind {
    OpKind::Put { value: v.into() }
}

/// Reference materialization of a history (pure function of the op set).
pub fn reference_of(ops: &[Operation]) -> BTreeMap<String, BTreeMap<Dot, OpKind>> {
    reference::materialize(ops)
}

/// Small deterministic PRNG (xorshift64*). No wall clock, no threads.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    pub fn chance(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
}

/// All permutations of `0..n` (Heap's algorithm), deterministic order.
pub fn permutations(n: usize) -> Vec<Vec<usize>> {
    fn heap(k: usize, a: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if k <= 1 {
            out.push(a.clone());
            return;
        }
        for i in 0..k {
            heap(k - 1, a, out);
            if k.is_multiple_of(2) {
                a.swap(i, k - 1);
            } else {
                a.swap(0, k - 1);
            }
        }
    }
    let mut a: Vec<usize> = (0..n).collect();
    let mut out = Vec::new();
    heap(n, &mut a, &mut out);
    out
}
