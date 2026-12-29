//! Opt-in macOS `SMAppService` privileged updater `LaunchDaemon` library.
//!
//! Designed to run as an on-demand root `LaunchDaemon` in the system domain with no Aqua session.
//! Links zero `AppKit`, `Foundation`, `CoreServices`, `rune-objc`, `rune-http`, or `rune-core`.
//!
//! Host applications build a tiny standalone helper binary calling [`run_daemon`] with their
//! compiled-in [`HelperConfig`], bundle it at `Contents/MacOS/<bin>` (or
//! `Contents/Library/LaunchServices/<bin>`) alongside the plist rendered by
//! [`render_launch_daemon_plist`] at `Contents/Library/LaunchDaemons/<identifier>.plist`, and sign
//! and notarize the `.app` with a Developer ID Application identity.
//!
//! See `docs/macos-privileged-updater.md` for the full security model and verification status.

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub mod journal;
#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub mod state;

#[cfg(target_os = "macos")]
mod daemon;
#[cfg(target_os = "macos")]
pub mod paths;
#[cfg(target_os = "macos")]
pub mod prepare;
#[cfg(target_os = "macos")]
pub mod proc_scan;
#[cfg(target_os = "macos")]
pub mod service;
#[cfg(target_os = "macos")]
pub mod verify;

#[cfg(all(
    test,
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod tests;

#[cfg(target_os = "macos")]
pub use daemon::run_daemon;

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub use rune_update::privileged::{
    Ed25519ArchiveSig, HelperError, HelperErrorCode, HelperStateKind, HelperStatus,
    PROTOCOL_VERSION, Reply, Request, TOKEN_LEN, TxToken, build_privileged_requirement,
    render_launch_daemon_plist, validate_bundle_program, validate_developer_id_teams,
    validate_mac_identifier, validate_mac_team_id,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub use rune_update::trust::{MacCertificate, MacTeamPolicy};
#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub use state::FileId;

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
mod cfg_types {
    use std::time::Duration;

    use rune_update::privileged::{
        HelperError, build_privileged_requirement, validate_bundle_program,
        validate_developer_id_teams, validate_mac_identifier,
    };
    use rune_update::privileged::protocol::validate_version_str;
    use rune_update::trust::MacTeamPolicy;

    /// Hard upper bound on concurrent XPC client connections.
    pub const HARD_MAX_CONNECTIONS: usize = 64;
    /// Default top-level `Info.plist` key read as the bundle version.
    pub const DEFAULT_VERSION_KEY: &str = "CFBundleShortVersionString";

    /// Resource bounds enforced by the privileged helper during archive streaming and IPC.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HelperLimits {
        /// Maximum compressed `.tar.zst` archive size in bytes (default: 2 GiB).
        pub max_archive_bytes: u64,
        /// Maximum uncompressed size of any single file in bytes (default: 2 GiB).
        pub max_entry_bytes: u64,
        /// Maximum cumulative uncompressed size of the unpacked `.app` (default: 4 GiB).
        pub max_total_bytes: u64,
        /// Maximum number of tar entries (default: 65,536).
        pub max_entries: usize,
        /// Maximum concurrent XPC client connections (default: 8, capped at 64).
        pub max_connections: usize,
    }

    impl Default for HelperLimits {
        fn default() -> Self {
            Self {
                max_archive_bytes: 2 * 1024 * 1024 * 1024,
                max_entry_bytes: 2 * 1024 * 1024 * 1024,
                max_total_bytes: 4 * 1024 * 1024 * 1024,
                max_entries: 65_536,
                max_connections: 8,
            }
        }
    }

    /// Bounded timeouts governing helper transactions and idle exit.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HelperTimeouts {
        /// Wall-clock deadline for a single `prepare` stream + unpack + verify (default: 120 s).
        pub prepare_timeout: Duration,
        /// Time-to-live for an uncommitted `Prepared` stage before cleanup (default: 300 s).
        pub prepared_ttl: Duration,
        /// Maximum time a `Swapped` bundle may remain uncommitted before rollback (default: 120 s).
        pub swap_commit_timeout: Duration,
        /// Idle duration (in `Idle` with zero active connections) before exiting (default: 30 s).
        pub idle_exit_timeout: Duration,
        /// Watchdog timer tick interval (default: 1 s).
        pub tick_interval: Duration,
    }

    impl Default for HelperTimeouts {
        fn default() -> Self {
            Self {
                prepare_timeout: Duration::from_secs(120),
                prepared_ttl: Duration::from_secs(300),
                swap_commit_timeout: Duration::from_secs(120),
                idle_exit_timeout: Duration::from_secs(30),
                tick_interval: Duration::from_secs(1),
            }
        }
    }

    /// Compiled-in configuration for a privileged updater `LaunchDaemon`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HelperConfig {
        /// Containing application's `CFBundleIdentifier` (required on XPC peers and staged `.app`).
        pub bundle_id: String,
        /// Helper's `LaunchDaemon` `Label`, Mach service name, and code-signing identifier.
        pub helper_identifier: String,
        /// Expected bundle-relative path of the helper binary (e.g. `Contents/MacOS/app-updater`).
        pub bundle_program: String,
        /// Developer ID Team ID trust policy (enforced on both XPC peers and staged bundles).
        pub team_policy: MacTeamPolicy,
        /// Enforce `and notarized` + `spctl --assess --type execute` on staged bundles.
        /// Must be `true` in production builds (outside `test-hooks`).
        pub require_gatekeeper: bool,
        /// Whether to append `and notarized` to the dynamic XPC peer code-signing requirement.
        pub require_notarized_xpc_peer: bool,
        /// Top-level `Info.plist` string key holding the SemVer bundle version.
        pub version_key: String,
        /// Version string reported in `status` replies (for post-update re-registration checks).
        pub helper_version: String,
        /// Optional compiled-in Ed25519 public keys (`SIGNING_DOMAIN = "rune-update-v1"`).
        /// When non-empty, every `prepare` request must carry a valid signed manifest tuple over
        /// the exact compressed `.tar.zst` bytes read in a single pass.
        pub ed25519_public_keys: Vec<[u8; 32]>,
        /// Resource limits.
        pub limits: HelperLimits,
        /// Transaction and idle-exit timeouts.
        pub timeouts: HelperTimeouts,
    }

    impl HelperConfig {
        /// Constructs a production-hardened configuration with Gatekeeper and notarization enabled.
        pub fn new(
            bundle_id: impl Into<String>,
            helper_identifier: impl Into<String>,
            bundle_program: impl Into<String>,
            team_policy: MacTeamPolicy,
            helper_version: impl Into<String>,
        ) -> Self {
            Self {
                bundle_id: bundle_id.into(),
                helper_identifier: helper_identifier.into(),
                bundle_program: bundle_program.into(),
                team_policy,
                require_gatekeeper: true,
                require_notarized_xpc_peer: true,
                version_key: DEFAULT_VERSION_KEY.to_owned(),
                helper_version: helper_version.into(),
                ed25519_public_keys: Vec::new(),
                limits: HelperLimits::default(),
                timeouts: HelperTimeouts::default(),
            }
        }

        /// Strictly validates the configuration and returns `(allowed_teams, bundle_requirement,
        /// peer_requirement)`. Fails closed on any non-`DeveloperId` policy or disabled Gatekeeper
        /// in production builds.
        pub fn validate_and_resolve(&self) -> Result<(Vec<String>, String, String), HelperError> {
            validate_mac_identifier(&self.bundle_id).map_err(HelperError::invalid_request)?;
            validate_mac_identifier(&self.helper_identifier)
                .map_err(HelperError::invalid_request)?;
            validate_bundle_program(&self.bundle_program).map_err(HelperError::invalid_request)?;
            validate_version_str(&self.helper_version)?;
            if self.version_key.trim().is_empty()
                || self.version_key.trim() != self.version_key
                || self
                    .version_key
                    .bytes()
                    .any(|b| b < 0x20 || b == 0x7f || matches!(b, b'\'' | b'"' | b':' | b'\\'))
            {
                return Err(HelperError::invalid_request("invalid Info.plist version_key"));
            }
            if !self.require_gatekeeper && !cfg!(feature = "test-hooks") {
                return Err(HelperError::unauthorized(
                    "privileged helper requires require_gatekeeper = true in production builds",
                ));
            }
            let teams =
                validate_developer_id_teams(&self.team_policy).map_err(HelperError::unauthorized)?;
            let bundle_req = build_privileged_requirement(
                &self.bundle_id,
                &self.team_policy,
                self.require_gatekeeper,
            )
            .map_err(HelperError::unauthorized)?;
            let peer_req = build_privileged_requirement(
                &self.bundle_id,
                &self.team_policy,
                self.require_notarized_xpc_peer,
            )
            .map_err(HelperError::unauthorized)?;

            if self.limits.max_archive_bytes == 0
                || self.limits.max_entry_bytes == 0
                || self.limits.max_total_bytes == 0
                || self.limits.max_entries == 0
                || self.limits.max_connections == 0
                || self.limits.max_connections > HARD_MAX_CONNECTIONS
            {
                return Err(HelperError::invalid_request(
                    "helper resource limits are out of bounds",
                ));
            }
            if self.timeouts.prepare_timeout.is_zero()
                || self.timeouts.prepared_ttl.is_zero()
                || self.timeouts.swap_commit_timeout.is_zero()
                || self.timeouts.idle_exit_timeout.is_zero()
                || self.timeouts.tick_interval.is_zero()
            {
                return Err(HelperError::invalid_request(
                    "helper timeouts must be non-zero",
                ));
            }
            Ok((teams, bundle_req, peer_req))
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub use cfg_types::{
    DEFAULT_VERSION_KEY, HARD_MAX_CONNECTIONS, HelperConfig, HelperLimits, HelperTimeouts,
};
