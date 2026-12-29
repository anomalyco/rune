//! Canonical domain-separated Ed25519 signature verification, key rotation, and monotonic
//! `sequence` anti-rollback / anti-equivocation checks.

#![forbid(unsafe_code)]

pub use crate::crypto::{Ed25519Verifier, SignatureVerifier, SigningKeySet, VerificationKey};
use crate::model::{Checksum, PatchFormat, UpdateError};

/// Domain separator prefix for all canonical `rune-update` signing tuples.
pub const SIGNING_DOMAIN: &str = "rune-update-v1";

/// How Ed25519 manifest signatures are enforced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SignatureMode {
    /// Every target/patch must carry a valid Ed25519 signature matching `ed25519_public_keys`.
    #[default]
    Required,
    /// Verify whenever a signature is present on the manifest; allow unsigned manifests during
    /// gradual key rollout (an invalid signature is still strictly rejected).
    WhenPresent,
    /// Do not verify Ed25519 manifest signatures (rely on OS Authenticode / notarization only).
    Disabled,
}

/// Apple code-signing certificate class enforced by [`MacTeamPolicy::WithCertificate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MacCertificate {
    /// Production Developer ID Application certificate (intermediate OID
    /// `1.2.840.113635.100.6.2.6`, leaf OID `1.2.840.113635.100.6.1.13`).
    #[default]
    DeveloperId,
    /// Apple Development certificate (WWDR intermediate OID `1.2.840.113635.100.6.2.1`,
    /// Apple Development leaf OID `1.2.840.113635.100.6.1.12`).
    AppleDevelopment,
    /// Any Apple-anchored signing certificate matching the allowed Team ID(s)
    /// (`anchor apple generic` + `certificate leaf[subject.OU]`).
    AnyApple,
}

/// macOS code-signing Team ID trust policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MacTeamPolicy {
    #[default]
    Disabled,
    TeamId(String),
    AnyOf(Vec<String>),
    /// Allow one or more Apple Team IDs signed with a specific [`MacCertificate`] class.
    WithCertificate {
        teams: Vec<String>,
        certificate: MacCertificate,
    },
    /// Enforce a custom macOS `codesign -R` designated requirement verbatim while still requiring
    /// `Info.plist` bundle ID equality and post-verify `TeamIdentifier` membership in `teams`.
    Requirement {
        teams: Vec<String>,
        requirement: String,
    },
}

fn validate_mac_teams(teams: &[String]) -> Result<Vec<&str>, String> {
    if teams.is_empty() {
        return Err("macOS Team ID policy requires at least one non-empty Team ID".to_owned());
    }
    let mut out = Vec::with_capacity(teams.len());
    for team in teams {
        let trimmed = team.trim();
        if trimmed.is_empty() {
            return Err(
                "macOS Team ID policy contains an empty or whitespace-only Team ID".to_owned(),
            );
        }
        out.push(trimmed);
    }
    Ok(out)
}

/// Resolved macOS `codesign` verification plan derived from a [`MacTeamPolicy`].
#[cfg(any(all(target_os = "macos", feature = "in-app"), test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MacCodesignPlan<'a> {
    pub(crate) allowed_teams: Vec<&'a str>,
    pub(crate) requirement: Option<String>,
}

#[cfg(any(all(target_os = "macos", feature = "in-app"), test))]
impl MacCodesignPlan<'_> {
    /// Builds the `/usr/bin/codesign` verification arguments preceding the `.app` bundle path.
    pub(crate) fn codesign_verify_args(&self) -> Vec<String> {
        let mut args = vec![
            "--verify".to_owned(),
            "--strict".to_owned(),
            "--deep".to_owned(),
        ];
        if let Some(req) = &self.requirement {
            args.push(format!("-R={req}"));
        }
        args
    }

    /// Enforces that `actual_team` (from `codesign --display`) belongs to `allowed_teams`.
    pub(crate) fn check_team_membership(&self, actual_team: Option<&str>) -> Result<(), String> {
        if self.allowed_teams.is_empty() {
            return Ok(());
        }
        let team_ok = actual_team.is_some_and(|t| self.allowed_teams.contains(&t));
        if !team_ok {
            return Err(format!(
                "update signing team {actual_team:?} did not match policy {:?}",
                self.allowed_teams
            ));
        }
        Ok(())
    }
}

/// Builds a macOS `codesign --verify -R` designated requirement for `bundle_id`, `certificate`,
/// one or more trimmed allowed `teams`, and optional Apple notarization.
#[cfg(any(
    all(target_os = "macos", feature = "in-app"),
    all(
        feature = "macos-privileged-core",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ),
    test
))]
pub(crate) fn build_certificate_requirement(
    bundle_id: &str,
    teams: &[&str],
    certificate: MacCertificate,
    notarized: bool,
) -> String {
    let team_clause = if teams.len() == 1 {
        format!("certificate leaf[subject.OU] = \"{}\"", teams[0])
    } else {
        let parts: Vec<String> = teams
            .iter()
            .map(|t| format!("certificate leaf[subject.OU] = \"{t}\""))
            .collect();
        format!("({})", parts.join(" or "))
    };
    let base = match certificate {
        MacCertificate::DeveloperId => format!(
            "anchor apple generic and identifier \"{bundle_id}\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and {team_clause}"
        ),
        MacCertificate::AppleDevelopment => format!(
            "anchor apple generic and identifier \"{bundle_id}\" and certificate 1[field.1.2.840.113635.100.6.2.1] exists and certificate leaf[field.1.2.840.113635.100.6.1.12] exists and {team_clause}"
        ),
        MacCertificate::AnyApple => {
            format!("anchor apple generic and identifier \"{bundle_id}\" and {team_clause}")
        }
    };
    if notarized {
        format!("{base} and notarized")
    } else {
        base
    }
}

impl MacTeamPolicy {
    /// Constructs a policy accepting an Apple Development certificate for a single Team ID.
    pub fn apple_development(team: impl Into<String>) -> Self {
        Self::WithCertificate {
            teams: vec![team.into()],
            certificate: MacCertificate::AppleDevelopment,
        }
    }

    /// Constructs a policy accepting any of `teams` signed with `certificate`.
    pub fn with_certificate(
        teams: impl IntoIterator<Item = impl Into<String>>,
        certificate: MacCertificate,
    ) -> Self {
        Self::WithCertificate {
            teams: teams.into_iter().map(Into::into).collect(),
            certificate,
        }
    }

    /// Constructs a policy enforcing a custom `codesign -R` designated `requirement` alongside
    /// allowed `teams`.
    pub fn requirement(
        teams: impl IntoIterator<Item = impl Into<String>>,
        requirement: impl Into<String>,
    ) -> Self {
        Self::Requirement {
            teams: teams.into_iter().map(Into::into).collect(),
            requirement: requirement.into(),
        }
    }

    /// Validates that non-disabled policies specify at least one non-empty trimmed Team ID and,
    /// for [`Self::Requirement`], a non-empty designated requirement string.
    pub fn validate(&self) -> Result<(), UpdateError> {
        match self {
            Self::Disabled => Ok(()),
            Self::TeamId(team) => validate_mac_teams(std::slice::from_ref(team))
                .map(|_| ())
                .map_err(UpdateError::verification),
            Self::AnyOf(teams) | Self::WithCertificate { teams, .. } => validate_mac_teams(teams)
                .map(|_| ())
                .map_err(UpdateError::verification),
            Self::Requirement { teams, requirement } => {
                validate_mac_teams(teams).map_err(UpdateError::verification)?;
                if requirement.trim().is_empty() {
                    return Err(UpdateError::verification(
                        "macOS custom designated requirement policy requires a non-empty requirement",
                    ));
                }
                Ok(())
            }
        }
    }

    /// Returns whether Gatekeeper (`spctl --assess` and `and notarized`) should run by default
    /// when `MacUpdateConfig::require_gatekeeper` is `None` and `skip_gatekeeper` is `false`.
    pub fn enforces_gatekeeper_by_default(&self) -> bool {
        matches!(
            self,
            Self::TeamId(_)
                | Self::AnyOf(_)
                | Self::WithCertificate {
                    certificate: MacCertificate::DeveloperId,
                    ..
                }
        )
    }

    /// Resolves whether Gatekeeper (`spctl --assess`) should run given an optional explicit
    /// `require_gatekeeper` override and legacy `skip_gatekeeper` flag.
    pub fn should_check_gatekeeper(
        &self,
        require_gatekeeper: Option<bool>,
        skip_gatekeeper: bool,
    ) -> bool {
        if let Some(require) = require_gatekeeper {
            return require;
        }
        !skip_gatekeeper && self.enforces_gatekeeper_by_default()
    }

    /// Resolves and validates this policy into a [`MacCodesignPlan`] for `bundle_id` and
    /// `notarized`.
    #[cfg(any(all(target_os = "macos", feature = "in-app"), test))]
    pub(crate) fn codesign_plan(
        &self,
        bundle_id: &str,
        notarized: bool,
    ) -> Result<MacCodesignPlan<'_>, String> {
        match self {
            Self::Disabled => Ok(MacCodesignPlan {
                allowed_teams: Vec::new(),
                requirement: None,
            }),
            Self::TeamId(team) => {
                let allowed_teams = validate_mac_teams(std::slice::from_ref(team))?;
                let req = build_certificate_requirement(
                    bundle_id,
                    &allowed_teams,
                    MacCertificate::DeveloperId,
                    notarized,
                );
                Ok(MacCodesignPlan {
                    allowed_teams,
                    requirement: Some(req),
                })
            }
            Self::AnyOf(teams) => {
                let allowed_teams = validate_mac_teams(teams)?;
                let req = build_certificate_requirement(
                    bundle_id,
                    &allowed_teams,
                    MacCertificate::DeveloperId,
                    notarized,
                );
                Ok(MacCodesignPlan {
                    allowed_teams,
                    requirement: Some(req),
                })
            }
            Self::WithCertificate { teams, certificate } => {
                let allowed_teams = validate_mac_teams(teams)?;
                let req = build_certificate_requirement(
                    bundle_id,
                    &allowed_teams,
                    *certificate,
                    notarized,
                );
                Ok(MacCodesignPlan {
                    allowed_teams,
                    requirement: Some(req),
                })
            }
            Self::Requirement { teams, requirement } => {
                let allowed_teams = validate_mac_teams(teams)?;
                if requirement.trim().is_empty() {
                    return Err(
                        "macOS custom designated requirement policy requires a non-empty requirement"
                            .to_owned(),
                    );
                }
                Ok(MacCodesignPlan {
                    allowed_teams,
                    requirement: Some(requirement.clone()),
                })
            }
        }
    }
}

/// Windows Authenticode publisher CN trust policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WindowsPublisherPolicy {
    #[default]
    Disabled,
    AnyOf(Vec<String>),
}

/// Persisted high-water mark for monotonic release `sequence` anti-rollback / anti-equivocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceState {
    pub last_sequence: u64,
    pub last_digest: String,
}

/// Complete cryptographic and OS code-signing trust policy for an application.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustPolicy {
    pub ed25519_public_keys: Vec<[u8; 32]>,
    pub signature_mode: SignatureMode,
    pub enforce_monotonic_sequence: bool,
    pub mac_team: MacTeamPolicy,
    pub windows_publisher: WindowsPublisherPolicy,
}

/// Inputs identifying a full release target for canonical 10-field Ed25519 signing/verification.
#[derive(Clone, Copy, Debug)]
pub struct TargetSigningMeta<'a> {
    pub app: &'a str,
    pub artifact: &'a str,
    pub channel: &'a str,
    pub sequence: u64,
    pub version: &'a str,
    pub target_key: &'a str,
    pub size: u64,
    pub checksum: Checksum,
}

/// Inputs identifying a binary delta patch for canonical 11-field Ed25519 signing/verification.
#[derive(Clone, Copy, Debug)]
pub struct PatchSigningMeta<'a> {
    pub app: &'a str,
    pub artifact: &'a str,
    pub channel: &'a str,
    pub sequence: u64,
    pub version: &'a str,
    pub target_key: &'a str,
    pub patch_format: PatchFormat,
    pub from_sha256: &'a str,
    pub target_sha256: &'a str,
    pub patch_size: u64,
    pub patch_checksum: Checksum,
}

fn validate_tuple_field(label: &str, value: &str) -> Result<(), UpdateError> {
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(UpdateError::verification(format!(
            "signing tuple field '{label}' contains NUL or control character"
        )));
    }
    Ok(())
}

fn push_field(out: &mut Vec<u8>, label: &str, value: &str) -> Result<(), UpdateError> {
    validate_tuple_field(label, value)?;
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    Ok(())
}

/// Builds the canonical 10-field NUL-delimited target signing payload:
/// `rune-update-v1\0target\0{app}\0{artifact}\0{channel}\0{sequence_dec}\0{version}\0{target_key}\0{size_dec}\0{alg}:{lower_hex}\0`
pub fn target_signing_message(meta: TargetSigningMeta<'_>) -> Result<Vec<u8>, UpdateError> {
    let seq = meta.sequence.to_string();
    let size = meta.size.to_string();
    let digest = meta.checksum.to_tagged_string();
    let mut out = Vec::with_capacity(
        SIGNING_DOMAIN.len()
            + 6
            + meta.app.len()
            + meta.artifact.len()
            + meta.channel.len()
            + seq.len()
            + meta.version.len()
            + meta.target_key.len()
            + size.len()
            + digest.len()
            + 10,
    );
    push_field(&mut out, "domain", SIGNING_DOMAIN)?;
    push_field(&mut out, "kind", "target")?;
    push_field(&mut out, "app", meta.app)?;
    push_field(&mut out, "artifact", meta.artifact)?;
    push_field(&mut out, "channel", meta.channel)?;
    push_field(&mut out, "sequence", &seq)?;
    push_field(&mut out, "version", meta.version)?;
    push_field(&mut out, "target_key", meta.target_key)?;
    push_field(&mut out, "size", &size)?;
    push_field(&mut out, "digest", &digest)?;
    Ok(out)
}

/// Builds the canonical 11-field NUL-delimited patch signing payload:
/// `rune-update-v1\0patch\0{app}\0{artifact}\0{channel}\0{sequence_dec}\0{version}\0{target_key}\0{patch_format}\0sha256:{from_hex}->sha256:{target_hex}\0{patch_size_dec}:{alg}:{lower_hex}\0`
pub fn patch_signing_message(meta: PatchSigningMeta<'_>) -> Result<Vec<u8>, UpdateError> {
    let from = Checksum::from_hex_sha256(meta.from_sha256)?.to_hex();
    let target = Checksum::from_hex_sha256(meta.target_sha256)?.to_hex();
    let seq = meta.sequence.to_string();
    let edge = format!("sha256:{from}->sha256:{target}");
    let patch_spec = format!(
        "{}:{}",
        meta.patch_size,
        meta.patch_checksum.to_tagged_string()
    );
    let mut out = Vec::with_capacity(
        SIGNING_DOMAIN.len()
            + 5
            + meta.app.len()
            + meta.artifact.len()
            + meta.channel.len()
            + seq.len()
            + meta.version.len()
            + meta.target_key.len()
            + meta.patch_format.as_str().len()
            + edge.len()
            + patch_spec.len()
            + 11,
    );
    push_field(&mut out, "domain", SIGNING_DOMAIN)?;
    push_field(&mut out, "kind", "patch")?;
    push_field(&mut out, "app", meta.app)?;
    push_field(&mut out, "artifact", meta.artifact)?;
    push_field(&mut out, "channel", meta.channel)?;
    push_field(&mut out, "sequence", &seq)?;
    push_field(&mut out, "version", meta.version)?;
    push_field(&mut out, "target_key", meta.target_key)?;
    push_field(&mut out, "patch_format", meta.patch_format.as_str())?;
    push_field(&mut out, "edge", &edge)?;
    push_field(&mut out, "patch_spec", &patch_spec)?;
    Ok(out)
}

/// Verifies a standard-base64 Ed25519 signature over `message` against any key in `public_keys`
/// using strict canonical RFC 8032 signature verification.
pub fn verify_signature_strict(
    public_keys: &[[u8; 32]],
    message: &[u8],
    signature_b64: &str,
) -> Result<(), UpdateError> {
    #[cfg(all(
        feature = "ed25519",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ))]
    {
        use rune_base64::STANDARD;

        if public_keys.is_empty() {
            return Err(UpdateError::verification(
                "no Ed25519 public keys configured in TrustPolicy",
            ));
        }
        let sig_bytes = STANDARD
            .decode(signature_b64.trim())
            .map_err(|_| UpdateError::verification("Ed25519 signature is not valid base64"))?;
        let sig_arr: [u8; 64] = sig_bytes.try_into().map_err(|v: Vec<u8>| {
            UpdateError::verification(format!(
                "Ed25519 signature must be 64 bytes, got {}",
                v.len()
            ))
        })?;
        for key_bytes in public_keys {
            if crate::ed25519::verify_strict(key_bytes, message, &sig_arr) {
                return Ok(());
            }
        }
        Err(UpdateError::verification(
            "Ed25519 signature verification failed against all trusted public keys",
        ))
    }

    #[cfg(not(all(
        feature = "ed25519",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    )))]
    {
        let _ = (public_keys, message, signature_b64);
        Err(UpdateError::unsupported(
            "Ed25519 signature verification is unavailable on this build/target",
        ))
    }
}

/// Checks monotonic `sequence` rules against `previous`, returning the new [`SequenceState`] on
/// success. Must only be invoked *after* cryptographic signature verification succeeds.
pub fn check_monotonic_sequence(
    previous: Option<&SequenceState>,
    offered_sequence: u64,
    offered_digest: &str,
) -> Result<SequenceState, UpdateError> {
    if let Some(prev) = previous {
        if offered_sequence < prev.last_sequence {
            return Err(UpdateError::downgrade(prev.last_sequence, offered_sequence));
        }
        if offered_sequence == prev.last_sequence
            && !prev.last_digest.eq_ignore_ascii_case(offered_digest)
        {
            return Err(UpdateError::equivocation(offered_sequence));
        }
    }
    Ok(SequenceState {
        last_sequence: offered_sequence,
        last_digest: offered_digest.to_ascii_lowercase(),
    })
}

impl TrustPolicy {
    /// Verifies a full release target's Ed25519 signature (according to [`SignatureMode`]) and
    /// monotonic `sequence` rule (only *after* signature verification succeeds). Returns the next
    /// [`SequenceState`] to persist when `enforce_monotonic_sequence` is enabled.
    pub fn verify_target(
        &self,
        meta: TargetSigningMeta<'_>,
        signature_b64: Option<&str>,
        previous_sequence: Option<&SequenceState>,
    ) -> Result<Option<SequenceState>, UpdateError> {
        self.verify_target_inner(meta, signature_b64, previous_sequence, |m, sig| {
            verify_signature_strict(&self.ed25519_public_keys, m, sig)
        })
    }

    /// Resolves `self.ed25519_public_keys` into the non-empty active [`VerificationKey`] set
    /// passed to [`SignatureVerifier::verify`], failing closed when no keys are configured.
    pub fn resolve_active_keys(&self) -> Result<Vec<VerificationKey>, UpdateError> {
        if self.ed25519_public_keys.is_empty() {
            return Err(UpdateError::verification(
                "no active trusted signing keys configured in TrustPolicy",
            ));
        }
        Ok(self
            .ed25519_public_keys
            .iter()
            .copied()
            .map(VerificationKey::ed25519)
            .collect())
    }

    /// Like [`Self::verify_target`], delegating cryptographic verification to `verifier`.
    ///
    /// Preserves canonical tuple construction, [`Self::signature_mode`] enforcement (rejecting
    /// missing or blank signatures under [`SignatureMode::Required`] before invoking `verifier`),
    /// active-key resolution from `self.ed25519_public_keys` (failing closed when empty before
    /// invoking `verifier`), and post-verification monotonic `sequence` checks. Threshold
    /// semantics follow [`TrustPolicy`] (currently 1-of-N: any single active key satisfies
    /// verification).
    ///
    /// For non-Ed25519 keys, explicit key-ID lookup, or revocation filtering, use
    /// [`Self::verify_target_with_keys`] with a [`SigningKeySet`].
    pub fn verify_target_with(
        &self,
        meta: TargetSigningMeta<'_>,
        signature: Option<&str>,
        previous_sequence: Option<&SequenceState>,
        verifier: &dyn SignatureVerifier,
    ) -> Result<Option<SequenceState>, UpdateError> {
        self.verify_target_inner(meta, signature, previous_sequence, |m, sig| {
            let allowed_keys = self.resolve_active_keys()?;
            verifier.verify(&allowed_keys, m, sig)
        })
    }

    /// Like [`Self::verify_target_with`], performing key-ID lookup and revocation filtering
    /// against `keys` *before* invoking `verifier`.
    ///
    /// Blank, unknown, or revoked `key_id` values, revoked key bytes, and empty active key sets
    /// fail closed without calling `verifier`. Threshold semantics follow [`TrustPolicy`]
    /// (currently 1-of-N across the resolved non-revoked slice; narrowed to the matching key ID
    /// when `key_id` is `Some`).
    pub fn verify_target_with_keys(
        &self,
        meta: TargetSigningMeta<'_>,
        key_id: Option<&str>,
        signature: Option<&str>,
        previous_sequence: Option<&SequenceState>,
        keys: &SigningKeySet,
        verifier: &dyn SignatureVerifier,
    ) -> Result<Option<SequenceState>, UpdateError> {
        self.verify_target_inner(meta, signature, previous_sequence, |m, sig| {
            let allowed_keys = keys.resolve(key_id)?;
            verifier.verify(&allowed_keys, m, sig)
        })
    }

    fn verify_target_inner(
        &self,
        meta: TargetSigningMeta<'_>,
        signature: Option<&str>,
        previous_sequence: Option<&SequenceState>,
        verify: impl FnOnce(&[u8], &str) -> Result<(), UpdateError>,
    ) -> Result<Option<SequenceState>, UpdateError> {
        let msg = target_signing_message(meta)?;
        self.verify_message_signature_with(&msg, signature, verify)?;

        if self.enforce_monotonic_sequence {
            let digest = meta.checksum.to_tagged_string();
            let next = check_monotonic_sequence(previous_sequence, meta.sequence, &digest)?;
            Ok(Some(next))
        } else {
            Ok(None)
        }
    }

    /// Verifies a binary delta patch's 11-field Ed25519 signature.
    pub fn verify_patch(
        &self,
        meta: PatchSigningMeta<'_>,
        signature_b64: Option<&str>,
    ) -> Result<(), UpdateError> {
        let msg = patch_signing_message(meta)?;
        self.verify_message_signature_with(&msg, signature_b64, |m, sig| {
            verify_signature_strict(&self.ed25519_public_keys, m, sig)
        })
    }

    /// Like [`Self::verify_patch`], resolving `self.ed25519_public_keys` first and delegating
    /// cryptographic verification to `verifier` (failing closed when empty).
    pub fn verify_patch_with(
        &self,
        meta: PatchSigningMeta<'_>,
        signature: Option<&str>,
        verifier: &dyn SignatureVerifier,
    ) -> Result<(), UpdateError> {
        let msg = patch_signing_message(meta)?;
        self.verify_message_signature_with(&msg, signature, |m, sig| {
            let allowed_keys = self.resolve_active_keys()?;
            verifier.verify(&allowed_keys, m, sig)
        })
    }

    /// Like [`Self::verify_patch_with`], performing key-ID lookup and revocation filtering against
    /// `keys` *before* invoking `verifier` (preserving [`TrustPolicy`]'s 1-of-N threshold).
    pub fn verify_patch_with_keys(
        &self,
        meta: PatchSigningMeta<'_>,
        key_id: Option<&str>,
        signature: Option<&str>,
        keys: &SigningKeySet,
        verifier: &dyn SignatureVerifier,
    ) -> Result<(), UpdateError> {
        let msg = patch_signing_message(meta)?;
        self.verify_message_signature_with(&msg, signature, |m, sig| {
            let allowed_keys = keys.resolve(key_id)?;
            verifier.verify(&allowed_keys, m, sig)
        })
    }

    fn verify_message_signature_with(
        &self,
        message: &[u8],
        signature: Option<&str>,
        verify: impl FnOnce(&[u8], &str) -> Result<(), UpdateError>,
    ) -> Result<(), UpdateError> {
        match self.signature_mode {
            SignatureMode::Disabled => Ok(()),
            SignatureMode::WhenPresent => match signature.map(str::trim).filter(|s| !s.is_empty()) {
                Some(sig) => verify(message, sig),
                None => Ok(()),
            },
            SignatureMode::Required => {
                let sig = signature
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        UpdateError::verification("manifest is missing required Ed25519 signature")
                    })?;
                verify(message, sig)
            }
        }
    }
}

/// Derives the 32-byte Ed25519 verifying key from a 32-byte signing key seed.
#[cfg(all(
    feature = "ed25519-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub fn public_key_from_secret(secret_key: &[u8; 32]) -> [u8; 32] {
    crate::ed25519::public_key_from_secret(secret_key)
}

/// Signs raw bytes with a 32-byte Ed25519 secret key seed and returns standard base64.
#[cfg(all(
    feature = "ed25519-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub fn sign_message(secret_key: &[u8; 32], message: &[u8]) -> String {
    use rune_base64::STANDARD;

    STANDARD.encode(crate::ed25519::sign_message(secret_key, message))
}

/// Signs a canonical 10-field target tuple and returns its standard-base64 Ed25519 signature.
#[cfg(all(
    feature = "ed25519-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub fn sign_target(
    secret_key: &[u8; 32],
    meta: TargetSigningMeta<'_>,
) -> Result<String, UpdateError> {
    let msg = target_signing_message(meta)?;
    Ok(sign_message(secret_key, &msg))
}

/// Signs a canonical 11-field patch tuple and returns its standard-base64 Ed25519 signature.
#[cfg(all(
    feature = "ed25519-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub fn sign_patch(
    secret_key: &[u8; 32],
    meta: PatchSigningMeta<'_>,
) -> Result<String, UpdateError> {
    let msg = patch_signing_message(meta)?;
    Ok(sign_message(secret_key, &msg))
}
