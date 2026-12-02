//! Local media logic: hashing (with a persistent cache), conservative track
//! matching, safe placement of downloaded files and storage reservations.
//! Never moves, deletes or overwrites a user's original files.

pub mod hash;
pub mod matching;
pub mod placement;
pub mod quota;
