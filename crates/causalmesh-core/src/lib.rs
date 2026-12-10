//! # causalmesh-core
//!
//! The CausalMesh replication engine. Peers modify a key-value store while
//! disconnected and later exchange operation histories. Concurrent updates
//! are preserved as siblings of a multi-value register, deletes are explicit
//! tombstones that remove only what they causally observed, and
//! synchronization is atomic, idempotent and independent of delivery order.
//!
//! This crate has no knowledge of any CLI, HTTP API or UI.
//!
//! Main entry point: [`Replica`]. Design notes: `PLAN.md` in the repository root.

pub mod bundle;
pub mod error;
pub mod id;
pub mod op;
pub mod reference;
pub mod register;
pub mod replica;
pub mod state;
pub mod storage;
pub mod vv;

pub use bundle::Bundle;
pub use error::{Error, MissingDependency, Result};
pub use id::{Dot, ReplicaId};
pub use op::{OpHash, OpKind, Operation};
pub use register::{KeyState, MvRegister, VersionedValue};
pub use replica::{ImportReport, Replica, ReplicaMetadata};
pub use state::{ImportPlan, ReplicaState};
pub use storage::{FileLog, MemoryLog, OpLog, RecoveryReport};
pub use vv::{CausalOrder, VersionVector};
