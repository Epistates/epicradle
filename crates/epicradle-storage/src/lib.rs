//! Event-sourced SQLite session store (WAL + FTS5) and BLAKE3 Content-Addressed Store (CAS).

pub mod attempts;
pub mod cas;
pub mod channel_store;
pub mod crew_store;
pub mod event_store;
mod legacy_scrub;
pub mod mesh_store;
pub mod mission_store;
mod private;
pub mod secrets;

pub use cas::{CasError, CasStore};
pub use event_store::{ChatHistory, EventStore, SessionSearchHit, SessionSummary, StorageError};
