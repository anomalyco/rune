//! Strict input validation and code-signing requirement builders for the opt-in macOS privileged
//! updater helper.
//!
//! Rejects any character that could inject into a macOS code-signing requirement string or traverse
//! filesystem paths when an identifier is embedded in a state/staging directory name.

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::trust::{MacCertificate, MacTeamPolicy, build_certificate_requirement};

/// Maximum byte length of a macOS bundle or helper Mach-service identifier.
pub const MAX_IDENTIFIER_LEN: usize = 128;
/// Maximum byte length of a SemVer version string on the XPC wire.
pub const MAX_VERSION_LEN: usize = 128;
/// Maximum byte length of a relative `BundleProgram` path.
pub const MAX_BUNDLE_PROGRAM_LEN: usize = 256;
/// Maximum byte length of a standard-base64 Ed25519 signature (64 bytes encodes to 88 chars).
pub const MAX_SIG_B64_LEN: usize = 128;
/// Maximum byte length of a single Ed25519 signing-tuple metadata field.
pub const MAX_META_FIELD_LEN: usize = 128;
/// Maximum byte length of an error message returned across XPC.
pub const MAX_ERROR_LEN: usize = 512;

/// Default IPC timeout for `prepare` (streaming unpack + `SecStaticCode` + `spctl`).
pub const DEFAULT_PREPARE_TIMEOUT: Duration = Duration::from_secs(120);
/// Default IPC timeout for control operations (`status`, `cancel`, `swap`, `commit`, `rollback`).
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);

/// Validates a macOS bundle ID or helper identifier against strict `[A-Za-z0-9.-]` rules.
///
/// Rejects empty strings, lengths above [`MAX_IDENTIFIER_LEN`], leading/trailing dots, and `..`
/// so validated identifiers are safe in both code-signing requirement strings and single-component
/// directory names (such as `/Library/Application Support/<helper_id>`).
pub fn validate_mac_identifier(id: &str) -> Result<&str, String> {
    if id.is_empty() {
        return Err("macOS identifier must not be empty".to_owned());
    }
    if id.len() > MAX_IDENTIFIER_LEN {
        return Err(format!(
            "macOS identifier exceeds {MAX_IDENTIFIER_LEN} bytes"
        ));
    }
    if id.starts_with('.') || id.ends_with('.') || id.contains("..") {
        return Err(format!(
            "macOS identifier {id:?} must not start/end with '.' or contain '..'"
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(format!(
            "macOS identifier {id:?} contains disallowed characters (expected ASCII [A-Za-z0-9.-])"
        ));
    }
    Ok(id)
}

/// Validates an Apple Developer Team ID: strictly 10 uppercase ASCII alphanumeric characters
/// (`[A-Z0-9]{10}`), with no surrounding whitespace.
pub fn validate_mac_team_id(team: &str) -> Result<&str, String> {
    if team.len() != 10
        || !team
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(format!(
            "macOS Team ID {team:?} must be exactly 10 uppercase ASCII alphanumeric characters"
        ));
    }
    Ok(team)
}

/// Validates a LaunchDaemon property-list file name inside `Contents/Library/LaunchDaemons/`.
pub fn validate_plist_name(name: &str) -> Result<&str, String> {
    let stem = name
        .strip_suffix(".plist")
        .ok_or_else(|| format!("LaunchDaemon plist name {name:?} must end with '.plist'"))?;
    validate_mac_identifier(stem)?;
    Ok(name)
}

/// Validates a relative `BundleProgram` path inside a `.app` bundle.
///
/// Allows only `Contents/MacOS/<bin>` or `Contents/Library/LaunchServices/<bin>` where `<bin>` is
/// a single filename matching `[A-Za-z0-9._-]` (not `.` or `..`, no leading `.`, no slashes).
pub fn validate_bundle_program(rel: &str) -> Result<&str, String> {
    if rel.len() > MAX_BUNDLE_PROGRAM_LEN {
        return Err(format!(
            "BundleProgram exceeds {MAX_BUNDLE_PROGRAM_LEN} bytes"
        ));
    }
    let bin = rel
        .strip_prefix("Contents/MacOS/")
        .or_else(|| rel.strip_prefix("Contents/Library/LaunchServices/"))
        .ok_or_else(|| {
            format!(
                "BundleProgram {rel:?} must be under 'Contents/MacOS/' or 'Contents/Library/LaunchServices/'"
            )
        })?;
    if bin.is_empty()
        || bin == "."
        || bin == ".."
        || bin.starts_with('.')
        || bin.contains("..")
        || !bin
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "BundleProgram executable name {bin:?} contains disallowed characters"
        ));
    }
    Ok(rel)
}

/// Extracts and validates the allowed Team IDs from a production `DeveloperId` [`MacTeamPolicy`].
///
/// Rejects `Disabled`, `AppleDevelopment`, `AnyApple`, and arbitrary `Requirement` policies so a
/// privileged helper can never accept unsigned, development, or unvalidated requirement strings.
pub fn validate_developer_id_teams(policy: &MacTeamPolicy) -> Result<Vec<String>, String> {
    let raw: &[String] = match policy {
        MacTeamPolicy::TeamId(team) => std::slice::from_ref(team),
        MacTeamPolicy::AnyOf(teams) => teams.as_slice(),
        MacTeamPolicy::WithCertificate {
            teams,
            certificate: MacCertificate::DeveloperId,
        } => teams.as_slice(),
        MacTeamPolicy::Disabled => {
            return Err("privileged helper requires a Developer ID MacTeamPolicy (got Disabled)".to_owned());
        }
        MacTeamPolicy::WithCertificate { certificate, .. } => {
            return Err(format!(
                "privileged helper requires MacCertificate::DeveloperId (got {certificate:?})"
            ));
        }
        MacTeamPolicy::Requirement { .. } => {
            return Err(
                "privileged helper rejects arbitrary MacTeamPolicy::Requirement strings".to_owned(),
            );
        }
    };
    if raw.is_empty() {
        return Err("privileged helper requires at least one Apple Team ID".to_owned());
    }
    let mut out = Vec::with_capacity(raw.len());
    for team in raw {
        validate_mac_team_id(team)?;
        if !out.iter().any(|existing: &String| existing == team) {
            out.push(team.clone());
        }
    }
    Ok(out)
}

/// Builds a validated Developer ID code-signing requirement string for `identifier` and `policy`.
///
/// Uses [`build_certificate_requirement`] after strictly validating `identifier` and every Team ID
/// to prevent requirement-string injection.
pub fn build_privileged_requirement(
    identifier: &str,
    policy: &MacTeamPolicy,
    notarized: bool,
) -> Result<String, String> {
    let id = validate_mac_identifier(identifier)?;
    let teams = validate_developer_id_teams(policy)?;
    let refs: Vec<&str> = teams.iter().map(String::as_str).collect();
    Ok(build_certificate_requirement(
        id,
        &refs,
        MacCertificate::DeveloperId,
        notarized,
    ))
}

/// Client-side configuration for opting `MacPlatform` into an `SMAppService` privileged helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivilegedHelperConfig {
    /// Helper Mach service name, `LaunchDaemon` `Label`, and code-signing identifier.
    pub helper_identifier: String,
    /// Property list filename inside `Contents/Library/LaunchDaemons/` (e.g. `<id>.plist`).
    pub plist_name: String,
    /// Bundle-relative helper executable path (e.g. `Contents/MacOS/app-updater`).
    pub bundle_program: String,
    /// Developer ID Team ID policy required on the helper XPC peer.
    pub team_policy: MacTeamPolicy,
    /// Whether to append `and notarized` to the dynamic XPC peer code-signing requirement.
    ///
    /// Defaults to `true`. Staged-bundle verification in the daemon always enforces
    /// `and notarized` + Gatekeeper (`spctl`) in production builds regardless of this flag.
    pub require_notarized_xpc_peer: bool,
    /// Timeout applied to `prepare` XPC requests.
    pub prepare_timeout: Duration,
    /// Timeout applied to `status`, `cancel`, `swap`, `commit`, `rollback`, and `commit_pending`.
    pub control_timeout: Duration,
}

impl PrivilegedHelperConfig {
    /// Creates a new configuration with `plist_name = "<helper_identifier>.plist"`,
    /// `require_notarized_xpc_peer = true`, and bounded default timeouts.
    pub fn new(
        helper_identifier: impl Into<String>,
        bundle_program: impl Into<String>,
        team_policy: MacTeamPolicy,
    ) -> Self {
        let helper_identifier = helper_identifier.into();
        let plist_name = format!("{helper_identifier}.plist");
        Self {
            helper_identifier,
            plist_name,
            bundle_program: bundle_program.into(),
            team_policy,
            require_notarized_xpc_peer: true,
            prepare_timeout: DEFAULT_PREPARE_TIMEOUT,
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
        }
    }

    /// Validates all fields and ensures `team_policy` is a strict Developer ID policy.
    pub fn validate(&self) -> Result<(), String> {
        validate_mac_identifier(&self.helper_identifier)?;
        validate_plist_name(&self.plist_name)?;
        validate_bundle_program(&self.bundle_program)?;
        validate_developer_id_teams(&self.team_policy)?;
        if self.prepare_timeout.is_zero() || self.control_timeout.is_zero() {
            return Err("privileged helper IPC timeouts must be non-zero".to_owned());
        }
        Ok(())
    }

    /// Builds the XPC peer code-signing requirement matching the privileged helper daemon.
    pub fn peer_requirement(&self) -> Result<String, String> {
        build_privileged_requirement(
            &self.helper_identifier,
            &self.team_policy,
            self.require_notarized_xpc_peer,
        )
    }
}
