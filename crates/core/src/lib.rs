//! djaySync core domain model.
//!
//! This crate is deliberately free of I/O. It defines identifiers, roles,
//! track descriptors, playlist operations and the deterministic sequencing
//! function shared by the server and every client.

pub mod ids;
pub mod ops;
pub mod roles;
pub mod track;

pub use ids::*;
pub use ops::{
    diff_order, AcceptedOp, ApplyOutcome, Entry, OpKind, Operation, PlaylistState, Position,
};
pub use roles::Role;
pub use track::{ProviderRef, TrackDescriptor};

/// Bounded resource limits shared by client and server.
pub mod limits {
    /// Maximum characters in a playlist name (never silently truncated).
    pub const MAX_PLAYLIST_NAME: usize = 255;
    /// Maximum characters in a title/artist/album field.
    pub const MAX_TEXT_FIELD: usize = 1024;
    /// Maximum live entries in one shared playlist.
    pub const MAX_ENTRIES_PER_PLAYLIST: usize = 20_000;
    /// Maximum operations accepted in one batch submission.
    pub const MAX_OPS_PER_BATCH: usize = 500;
    /// Maximum events returned by one page.
    pub const MAX_EVENTS_PAGE: usize = 1000;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    #[error("invariant violated: {0}")]
    Invariant(String),
}
