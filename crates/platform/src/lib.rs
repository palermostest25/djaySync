//! Platform integration boundary. macOS is the supported client platform;
//! Windows has documented stubs (see apps/windows/README.md); Linux is used
//! for development and tests only.

pub mod credentials;
pub mod paths;
pub mod volume;

pub use credentials::{CredentialError, CredentialStore};
pub use paths::AppPaths;
