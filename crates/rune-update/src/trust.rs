//! Canonical domain-separated Ed25519 signature verification, key rotation, and monotonic
//! `sequence` anti-rollback / anti-equivocation checks.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

use crate::model::{Checksum, PatchFormat, UpdateError};

/// Domain separator prefix for all canonical `rune-update` signing tuples.
pub const SIGNING_DOMAIN: &str = "rune-update-v1";

/// How Ed25519 manifest signatures are enforced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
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

/// macOS code-signing Team ID trust policy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MacTeamPolicy {
    #[default]
    Disabled,
    TeamId(String),
    AnyOf(Vec<String>),
}

/// Windows Authenticode publisher CN trust policy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsPublisherPolicy {
    #[default]
    Disabled,
    AnyOf(Vec<String>),
}

/// Persisted high-water mark for monotonic release `sequence` anti-rollback / anti-equivocation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceState {
    pub last_sequence: u64,
    pub last_digest: String,
}

/// Complete cryptographic and OS code-signing trust policy for an application.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
/// using strict canonical signature verification (`VerifyingKey::verify_strict`).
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
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;
        use ed25519_dalek::{Signature, VerifyingKey};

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
        let sig = Signature::from_bytes(&sig_arr);
        for key_bytes in public_keys {
            let Ok(vk) = VerifyingKey::from_bytes(key_bytes) else {
                continue;
            };
            if vk.verify_strict(message, &sig).is_ok() {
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
        let msg = target_signing_message(meta)?;
        self.verify_message_signature(&msg, signature_b64)?;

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
        self.verify_message_signature(&msg, signature_b64)
    }

    fn verify_message_signature(
        &self,
        message: &[u8],
        signature_b64: Option<&str>,
    ) -> Result<(), UpdateError> {
        match self.signature_mode {
            SignatureMode::Disabled => Ok(()),
            SignatureMode::WhenPresent => match signature_b64.filter(|s| !s.trim().is_empty()) {
                Some(sig) => verify_signature_strict(&self.ed25519_public_keys, message, sig),
                None => Ok(()),
            },
            SignatureMode::Required => {
                let sig = signature_b64
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        UpdateError::verification("manifest is missing required Ed25519 signature")
                    })?;
                verify_signature_strict(&self.ed25519_public_keys, message, sig)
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
    ed25519_dalek::SigningKey::from_bytes(secret_key)
        .verifying_key()
        .to_bytes()
}

/// Signs raw bytes with a 32-byte Ed25519 secret key seed and returns standard base64.
#[cfg(all(
    feature = "ed25519-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub fn sign_message(secret_key: &[u8; 32], message: &[u8]) -> String {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use ed25519_dalek::Signer as _;

    let signing = ed25519_dalek::SigningKey::from_bytes(secret_key);
    let sig = signing.sign(message);
    STANDARD.encode(sig.to_bytes())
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
