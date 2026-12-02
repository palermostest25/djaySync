//! Strongly typed identifiers. Every identifier that crosses a process or
//! network boundary is a UUID newtype so that a playlist ID can never be passed
//! where an entry ID is expected.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            /// Generate a new random (v4) identifier.
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
            pub const fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }
            pub const fn as_uuid(&self) -> &Uuid {
                &self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s).map(Self)
            }
        }
    };
}

id_type!(
    /// Global identifier of a shared playlist (never its name).
    PlaylistId
);
id_type!(
    /// One occurrence of a track inside a playlist. A deliberate re-add gets a
    /// new entry ID; repeated songs are distinct entries.
    EntryId
);
id_type!(
    /// Logical, playlist-scoped track identity (independent of local files,
    /// native records and uploaded blobs).
    TrackId
);
id_type!(
    /// Server account.
    AccountId
);
id_type!(
    /// One installation of the companion on one machine.
    DeviceId
);
id_type!(
    /// Client-generated operation ID used for idempotent retries.
    OperationId
);
id_type!(
    /// Uploaded asset reference, scoped to one playlist.
    AssetId
);
id_type!(
    /// Resumable upload session.
    UploadId
);
id_type!(
    /// Playlist invitation.
    InviteId
);

/// Server-assigned, strictly increasing per-playlist revision number.
pub type Revision = u64;
