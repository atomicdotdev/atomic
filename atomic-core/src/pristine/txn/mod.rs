//! Transaction implementations for pristine storage
//!
//! This module provides the concrete redb-based implementation of the pristine
//! storage layer. It is split into submodules for maintainability:
//!
//! - `pristine` - The main database handle
//! - `read` - Read-only transaction implementation
//! - `write` - Read-write transaction implementation
//! - `helpers` - Serialization and utility functions

pub(super) mod helpers;
mod kg_identity;
mod kg_projection;
mod pristine;
mod read;
mod write;

pub use helpers::AdjIterator;
pub(crate) use helpers::{deserialize_view_state, serialize_view_state};
pub use kg_projection::{KgOverlay, KgProjectionTxn, SessionLineage, SessionRows};
pub use pristine::Pristine;
pub(crate) use pristine::{open_database, require_supported_repository_capabilities};
pub use read::CachedGraphTxn;
pub use read::InodePreloadTxn;
pub use read::ReadTxn;
pub use write::SessionKgProjection;
pub use write::WriteTxn;
