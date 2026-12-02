//! Compatibility registry: which (djay build, OS, schema) combinations have
//! been validated for which capabilities. Unknown combinations are read-only.
//! There is deliberately no version wildcard.

use serde::{Deserialize, Serialize};

static REGISTRY_JSON: &str = include_str!("../compat/registry.json");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// List playlists and read their entries.
    pub read_playlists: bool,
    /// Create a new static playlist.
    pub create_playlist: bool,
    /// Rewrite membership/order of an existing playlist using tracks already
    /// present in the library.
    pub write_membership: bool,
    pub rename_playlist: bool,
    /// Register a newly downloaded local file as a media item.
    pub register_local_file: bool,
    /// Register a streaming provider reference.
    pub register_streaming: bool,
    /// Cues/grids/loops (optional, separate feature; off).
    pub performance_metadata: bool,
}

impl Capabilities {
    pub const READ_ONLY: Capabilities = Capabilities {
        read_playlists: true,
        create_playlist: false,
        write_membership: false,
        rename_playlist: false,
        register_local_file: false,
        register_streaming: false,
        performance_metadata: false,
    };
    /// Capabilities used in experimental mode for builds that are not in the
    /// registry (opt-in; every write still goes through the full safety
    /// pipeline: closed djay, verified backup, journal, verification).
    pub const EXPERIMENTAL: Capabilities = Capabilities {
        read_playlists: true,
        create_playlist: true,
        write_membership: true,
        rename_playlist: true,
        register_local_file: false,
        register_streaming: false,
        performance_metadata: false,
    };
    pub fn any_write(&self) -> bool {
        self.create_playlist
            || self.write_membership
            || self.rename_playlist
            || self.register_local_file
            || self.register_streaming
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegistryEntry {
    pub app_version: String,
    pub app_build: String,
    /// `macos` or `windows`.
    pub os: String,
    /// Exact `db::schema_fingerprint` value.
    pub schema_fingerprint: String,
    /// Ordered `ADCMediaItemPlaylist` field names validated for writes.
    pub playlist_shape: Vec<String>,
    pub capabilities: Capabilities,
    /// Pointer to the evidence (docs/TEST_REPORT.md section).
    pub evidence: String,
    pub validated_on: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registry {
    pub schema_version: u32,
    pub entries: Vec<RegistryEntry>,
}

impl Registry {
    pub fn builtin() -> Self {
        serde_json::from_str(REGISTRY_JSON).expect("compat/registry.json is valid")
    }
}

/// What was detected on this machine.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DetectedEnv {
    pub app_version: Option<String>,
    pub app_build: Option<String>,
    pub os: String,
    pub os_version: Option<String>,
    pub schema_fingerprint: Option<String>,
    /// True when every relevant BLOB decoded strictly.
    pub structures_decoded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatStatus {
    /// Exact registry match: listed capabilities are enabled.
    Verified,
    /// Not in the registry: read-only diagnostics, no writes.
    Unverified,
    /// Library could not be parsed safely: nothing beyond diagnostics.
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompatVerdict {
    pub status: CompatStatus,
    pub capabilities: Capabilities,
    /// Plain-language reasons shown to the user.
    pub reasons: Vec<String>,
    pub matched_entry: Option<RegistryEntry>,
}

pub fn evaluate(registry: &Registry, env: &DetectedEnv) -> CompatVerdict {
    let mut reasons = Vec::new();
    if !env.structures_decoded {
        reasons.push(
            "Some library records could not be read safely by this version of djaySync.".into(),
        );
    }
    let matched = registry.entries.iter().find(|e| {
        Some(&e.app_version) == env.app_version.as_ref()
            && Some(&e.app_build) == env.app_build.as_ref()
            && e.os == env.os
            && Some(&e.schema_fingerprint) == env.schema_fingerprint.as_ref()
    });
    match (matched, env.structures_decoded) {
        (Some(e), true) => CompatVerdict {
            status: CompatStatus::Verified,
            capabilities: Capabilities {
                read_playlists: true,
                ..e.capabilities
            },
            reasons,
            matched_entry: Some(e.clone()),
        },
        (_, false) => CompatVerdict {
            status: CompatStatus::Unsupported,
            capabilities: Capabilities::default(),
            reasons,
            matched_entry: None,
        },
        (None, true) => {
            match (&env.app_version, &env.app_build) {
                (Some(v), Some(b)) => reasons.push(format!(
                    "djay {v} ({b}) has not been validated with djaySync yet. Playlists can be read and shared, \
                     but changes from collaborators cannot be written into djay."
                )),
                _ => reasons.push(
                    "The installed djay version could not be determined, so writing into djay is disabled.".into(),
                ),
            }
            CompatVerdict {
                status: CompatStatus::Unverified,
                capabilities: Capabilities::READ_ONLY,
                reasons,
                matched_entry: None,
            }
        }
    }
}

/// Redacted, shareable compatibility report: versions, fingerprints, counts
/// and capability flags only. No names, paths, keys or titles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatReport {
    pub djaysync_version: String,
    pub env: DetectedEnv,
    pub verdict: CompatVerdict,
    pub collection_counts: Vec<(String, i64)>,
    pub playlist_shapes: Vec<(Vec<String>, usize)>,
    pub decode_failures: std::collections::BTreeMap<String, usize>,
    pub non_canonical: std::collections::BTreeMap<String, usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> DetectedEnv {
        DetectedEnv {
            app_version: Some("6.0".into()),
            app_build: Some("1".into()),
            os: "macos".into(),
            os_version: None,
            schema_fingerprint: Some("abc".into()),
            structures_decoded: true,
        }
    }

    #[test]
    fn builtin_registry_enables_nothing() {
        let r = Registry::builtin();
        assert!(
            r.entries.is_empty(),
            "registry entries require real-app evidence"
        );
        let v = evaluate(&r, &env());
        assert_eq!(v.status, CompatStatus::Unverified);
        assert!(!v.capabilities.any_write());
        assert!(v.capabilities.read_playlists);
    }

    #[test]
    fn exact_match_only() {
        let entry = RegistryEntry {
            app_version: "6.0".into(),
            app_build: "1".into(),
            os: "macos".into(),
            schema_fingerprint: "abc".into(),
            playlist_shape: vec![],
            capabilities: Capabilities {
                write_membership: true,
                ..Default::default()
            },
            evidence: "x".into(),
            validated_on: "2026-01-01".into(),
        };
        let r = Registry {
            schema_version: 1,
            entries: vec![entry],
        };
        assert_eq!(evaluate(&r, &env()).status, CompatStatus::Verified);
        let mut e2 = env();
        e2.app_build = Some("2".into());
        assert_eq!(evaluate(&r, &e2).status, CompatStatus::Unverified);
        let mut e3 = env();
        e3.schema_fingerprint = Some("abd".into());
        assert!(!evaluate(&r, &e3).capabilities.any_write());
        let mut e4 = env();
        e4.structures_decoded = false;
        assert_eq!(evaluate(&r, &e4).status, CompatStatus::Unsupported);
    }
}
