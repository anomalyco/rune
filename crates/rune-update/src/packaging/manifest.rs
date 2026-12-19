//! Pure-Rust Ed25519 key generation and deterministic `schema: 1` `latest.json` manifest
//! builder/signer verified by [`crate::feed::StaticJsonFeed`] and [`crate::trust::TrustPolicy`].

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

use rune_base64::STANDARD;
use rune_json::JsonWriter;
use rune_sha::Sha256;

use crate::crypto::{DigestProvider, ShaDigestProvider, finish_sha256};
use crate::model::{Checksum, PatchFormat, UpdateError, encode_hex};
use crate::trust::{
    PatchSigningMeta, TargetSigningMeta, public_key_from_secret, sign_patch, sign_target,
};
use crate::zeroize::Zeroizing;

/// Ed25519 signing/verifying keypair for signing release manifests.
///
/// The 32-byte signing seed is wrapped in [`Zeroizing`] and intentionally does not implement
/// `Clone` so secret key material is scrubbed on drop and never silently duplicated.
#[derive(PartialEq, Eq)]
pub struct Ed25519Keypair {
    secret_key: Zeroizing<[u8; 32]>,
    /// 32-byte Ed25519 public verifying key.
    pub public_key: [u8; 32],
}

impl fmt::Debug for Ed25519Keypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ed25519Keypair")
            .field("secret_key", &"<redacted>")
            .field("public_key", &self.public_key_hex())
            .finish()
    }
}

impl Ed25519Keypair {
    /// Derives the verifying key from an existing zeroizing 32-byte Ed25519 signing seed.
    pub fn from_secret(secret_key: Zeroizing<[u8; 32]>) -> Self {
        let public_key = public_key_from_secret(&secret_key);
        Self {
            secret_key,
            public_key,
        }
    }

    /// Borrows the 32-byte Ed25519 signing seed without copying it onto the stack.
    pub fn secret_key(&self) -> &[u8; 32] {
        &self.secret_key
    }

    /// Encodes the 32-byte public verifying key as standard base64.
    pub fn public_key_base64(&self) -> String {
        STANDARD.encode(self.public_key)
    }

    /// Encodes the 32-byte secret signing seed as standard base64 inside a [`Zeroizing`] buffer.
    pub fn secret_key_base64(&self) -> Zeroizing<String> {
        Zeroizing::new(STANDARD.encode(&*self.secret_key))
    }

    /// Encodes the 32-byte public verifying key as lowercase hexadecimal.
    pub fn public_key_hex(&self) -> String {
        encode_hex(&self.public_key)
    }
}

/// Generates a fresh Ed25519 keypair from OS cryptographic randomness (`rune-rand`), keeping the
/// seed inside [`Zeroizing`] from creation through drop.
pub fn generate_keypair() -> Result<Ed25519Keypair, UpdateError> {
    let mut secret_key = Zeroizing::new([0u8; 32]);
    rune_rand::fill_os_random(&mut *secret_key)
        .map_err(|e| UpdateError::io(format!("generating Ed25519 keypair from OS CSPRNG: {e}")))?;
    Ok(Ed25519Keypair::from_secret(secret_key))
}

/// Computes a [`Checksum::Sha256`] over `bytes` for manifest target or delta entries.
pub fn sha256_checksum(bytes: &[u8]) -> Checksum {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    Checksum::Sha256(hasher.finalize())
}

/// Like [`sha256_checksum`], hashing `bytes` through `digest`.
pub fn sha256_checksum_with_digest(
    bytes: &[u8],
    digest: &dyn DigestProvider,
) -> Result<Checksum, UpdateError> {
    let mut hasher = digest.sha256()?;
    hasher.update(bytes);
    Ok(Checksum::Sha256(finish_sha256(hasher)?))
}

const STREAM_HASH_CHUNK_BYTES: usize = 64 * 1024;

/// Streams `reader` in 64 KiB chunks, returning its exact byte length and [`Checksum::Sha256`]
/// without allocating a buffer proportional to the full file size.
pub fn sha256_reader(reader: &mut dyn std::io::Read) -> Result<(u64, Checksum), UpdateError> {
    sha256_reader_with_digest(reader, &ShaDigestProvider)
}

/// Like [`sha256_reader`], streaming `reader` through `digest`.
pub fn sha256_reader_with_digest(
    reader: &mut dyn std::io::Read,
    digest: &dyn DigestProvider,
) -> Result<(u64, Checksum), UpdateError> {
    let mut hasher = digest.sha256()?;
    let mut buf = vec![0u8; STREAM_HASH_CHUNK_BYTES];
    let mut total: u64 = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total = total.checked_add(n as u64).ok_or_else(|| {
                    UpdateError::format("artifact byte length overflow while computing SHA-256")
                })?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(UpdateError::io(format!(
                    "reading artifact while computing SHA-256: {e}"
                )));
            }
        }
    }
    Ok((total, Checksum::Sha256(finish_sha256(hasher)?)))
}

/// Input describing a binary delta patch (`rnpatch-v1` or `ocpatch-v1`) attached to a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeltaArtifactInput {
    pub format: PatchFormat,
    pub url: String,
    pub size: u64,
    pub checksum: Checksum,
    /// Hexadecimal SHA-256 digest of the source build this patch upgrades from.
    pub from_sha256: String,
    /// Optional explicit destination SHA-256 digest; defaults to the parent target's SHA-256.
    pub to_sha256: Option<String>,
}

/// Input describing a single platform target artifact inside a `schema: 1` release manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetArtifactInput {
    /// Canonical target key (e.g. `"darwin-aarch64"`, `"windows-x86_64"`, `"linux-x86_64"`).
    pub target_key: String,
    /// Relative or absolute download URL for the release payload.
    pub url: String,
    /// Exact byte length of the release payload.
    pub size: u64,
    /// Verified cryptographic digest (`Sha256` or `Sha512`) of the release payload.
    pub checksum: Checksum,
    /// Optional binary delta patches upgrading prior builds to this target (requires SHA-256 target).
    pub patches: Vec<DeltaArtifactInput>,
}

/// Complete release metadata used to build and sign a canonical `schema: 1` `latest.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestBuildInput {
    pub app: String,
    pub artifact: String,
    pub channel: String,
    pub sequence: u64,
    pub version: String,
    pub rollout_percent: u8,
    pub required: bool,
    pub notes: Option<String>,
    pub targets: Vec<TargetArtifactInput>,
}

struct ManifestDoc<'a> {
    schema: u64,
    app: &'a str,
    artifact: &'a str,
    channel: &'a str,
    sequence: u64,
    release: ReleaseDoc<'a>,
}

struct ReleaseDoc<'a> {
    version: &'a str,
    rollout_percent: u8,
    required: bool,
    notes: Option<&'a str>,
    targets: BTreeMap<String, TargetDoc>,
}

struct TargetDoc {
    url: String,
    size: u64,
    sha256: Option<String>,
    sha512: Option<String>,
    signature: Option<String>,
    patches: Vec<PatchDoc>,
}

struct PatchDoc {
    format: &'static str,
    url: String,
    size: u64,
    sha256: Option<String>,
    sha512: Option<String>,
    from_sha256: String,
    signature: Option<String>,
}

fn write_manifest_json_pretty(doc: &ManifestDoc<'_>) -> Result<String, rune_json::JsonError> {
    let mut out = String::with_capacity(512);
    let mut w = JsonWriter::pretty(&mut out);
    w.begin_object()?;
    w.field_u64("schema", doc.schema)?;
    w.field_str("app", doc.app)?;
    w.field_str("artifact", doc.artifact)?;
    w.field_str("channel", doc.channel)?;
    w.field_u64("sequence", doc.sequence)?;
    w.key("release")?;
    w.begin_object()?;
    w.field_str("version", doc.release.version)?;
    w.field_u64("rollout_percent", u64::from(doc.release.rollout_percent))?;
    if doc.release.required {
        w.field_bool("required", true)?;
    }
    if let Some(notes) = doc.release.notes {
        w.field_str("notes", notes)?;
    }
    w.key("targets")?;
    w.begin_object()?;
    for (key, target) in &doc.release.targets {
        w.key(key)?;
        w.begin_object()?;
        w.field_str("url", &target.url)?;
        w.field_u64("size", target.size)?;
        if let Some(sha256) = &target.sha256 {
            w.field_str("sha256", sha256)?;
        }
        if let Some(sha512) = &target.sha512 {
            w.field_str("sha512", sha512)?;
        }
        if let Some(signature) = &target.signature {
            w.field_str("signature", signature)?;
        }
        if !target.patches.is_empty() {
            w.key("patches")?;
            w.begin_array()?;
            for patch in &target.patches {
                w.begin_object()?;
                w.field_str("format", patch.format)?;
                w.field_str("url", &patch.url)?;
                w.field_u64("size", patch.size)?;
                if let Some(sha256) = &patch.sha256 {
                    w.field_str("sha256", sha256)?;
                }
                if let Some(sha512) = &patch.sha512 {
                    w.field_str("sha512", sha512)?;
                }
                w.field_str("from_sha256", &patch.from_sha256)?;
                if let Some(signature) = &patch.signature {
                    w.field_str("signature", signature)?;
                }
                w.end_object()?;
            }
            w.end_array()?;
        }
        w.end_object()?;
    }
    w.end_object()?;
    w.end_object()?;
    w.end_object()?;
    w.finish()?;
    Ok(out)
}

/// Builds and optionally Ed25519-signs a deterministic canonical `schema: 1` `latest.json`
/// manifest.
///
/// When `signing_key` is `Some`, every target is signed over its canonical 10-field tuple via
/// [`crate::trust::sign_target`] and every delta patch (`rnpatch-v1` / `ocpatch-v1`) is signed
/// over its canonical 11-field tuple via [`crate::trust::sign_patch`]. Targets are ordered by
/// `target_key` and patches are sorted deterministically so repeated invocations emit identical
/// bytes. Delta patches require a SHA-256 target checksum because `schema: 1` readers resolve
/// patch destination hashes from the target's `sha256` field.
pub fn build_and_sign_manifest(
    input: &ManifestBuildInput,
    signing_key: Option<&[u8; 32]>,
) -> Result<String, UpdateError> {
    validate_non_empty("app", &input.app)?;
    validate_non_empty("artifact", &input.artifact)?;
    validate_non_empty("channel", &input.channel)?;
    validate_non_empty("version", &input.version)?;
    if input.rollout_percent > 100 {
        return Err(UpdateError::format(format!(
            "manifest rollout_percent {} exceeds 100",
            input.rollout_percent
        )));
    }
    if input.targets.is_empty() {
        return Err(UpdateError::format(
            "manifest must contain at least one target",
        ));
    }

    let mut targets = BTreeMap::new();
    for target in &input.targets {
        validate_non_empty("target_key", &target.target_key)?;
        validate_non_empty("target.url", &target.url)?;
        if target.size == 0 {
            return Err(UpdateError::format(format!(
                "target '{}' must have non-zero size",
                target.target_key
            )));
        }
        if targets.contains_key(&target.target_key) {
            return Err(UpdateError::format(format!(
                "duplicate target_key '{}' in manifest",
                target.target_key
            )));
        }

        let target_sha256 = match target.checksum {
            Checksum::Sha256(_) => Some(target.checksum.to_hex()),
            Checksum::Sha512(_) => {
                if !target.patches.is_empty() {
                    return Err(UpdateError::format(format!(
                        "target '{}' cannot carry delta patches with a SHA-512 target checksum (schema 1 deltas require SHA-256 targets)",
                        target.target_key
                    )));
                }
                None
            }
        };

        let signature = match signing_key {
            Some(secret) => Some(sign_target(
                secret,
                TargetSigningMeta {
                    app: &input.app,
                    artifact: &input.artifact,
                    channel: &input.channel,
                    sequence: input.sequence,
                    version: &input.version,
                    target_key: &target.target_key,
                    size: target.size,
                    checksum: target.checksum,
                },
            )?),
            None => None,
        };

        let mut patches = Vec::with_capacity(target.patches.len());
        for patch in &target.patches {
            validate_non_empty("patch.url", &patch.url)?;
            if patch.size == 0 {
                return Err(UpdateError::format(format!(
                    "delta patch for '{}' must have non-zero size",
                    target.target_key
                )));
            }
            let from_hex = Checksum::from_hex_sha256(&patch.from_sha256)?.to_hex();
            let target_hex = target_sha256.as_deref().ok_or_else(|| {
                UpdateError::format(format!(
                    "delta patch for '{}' requires a SHA-256 target checksum",
                    target.target_key
                ))
            })?;
            let to_hex = match patch.to_sha256.as_deref() {
                Some(explicit) => Checksum::from_hex_sha256(explicit)?.to_hex(),
                None => target_hex.to_owned(),
            };
            if target_hex != to_hex {
                return Err(UpdateError::format(format!(
                    "delta patch to_sha256 does not match target '{}' sha256",
                    target.target_key
                )));
            }
            let patch_hex = patch.checksum.to_hex();
            if from_hex == to_hex || patch_hex == to_hex || patch_hex == from_hex {
                return Err(UpdateError::format(format!(
                    "degenerate delta patch edge on target '{}'",
                    target.target_key
                )));
            }

            let patch_sig = match signing_key {
                Some(secret) => Some(sign_patch(
                    secret,
                    PatchSigningMeta {
                        app: &input.app,
                        artifact: &input.artifact,
                        channel: &input.channel,
                        sequence: input.sequence,
                        version: &input.version,
                        target_key: &target.target_key,
                        patch_format: patch.format,
                        from_sha256: &from_hex,
                        target_sha256: &to_hex,
                        patch_size: patch.size,
                        patch_checksum: patch.checksum,
                    },
                )?),
                None => None,
            };

            let (sha256, sha512) = split_checksum(patch.checksum);
            patches.push(PatchDoc {
                format: patch.format.as_str(),
                url: patch.url.clone(),
                size: patch.size,
                sha256,
                sha512,
                from_sha256: from_hex,
                signature: patch_sig,
            });
        }

        patches.sort_by(|a, b| {
            a.from_sha256
                .cmp(&b.from_sha256)
                .then_with(|| a.format.cmp(b.format))
                .then_with(|| a.url.cmp(&b.url))
        });

        let (sha256, sha512) = split_checksum(target.checksum);
        targets.insert(
            target.target_key.clone(),
            TargetDoc {
                url: target.url.clone(),
                size: target.size,
                sha256,
                sha512,
                signature,
                patches,
            },
        );
    }

    let doc = ManifestDoc {
        schema: 1,
        app: &input.app,
        artifact: &input.artifact,
        channel: &input.channel,
        sequence: input.sequence,
        release: ReleaseDoc {
            version: &input.version,
            rollout_percent: input.rollout_percent,
            required: input.required,
            notes: input.notes.as_deref(),
            targets,
        },
    };

    let mut json = write_manifest_json_pretty(&doc)
        .map_err(|e| UpdateError::format(format!("serializing manifest JSON: {e}")))?;
    json.push('\n');
    Ok(json)
}

fn split_checksum(checksum: Checksum) -> (Option<String>, Option<String>) {
    match checksum {
        Checksum::Sha256(_) => (Some(checksum.to_hex()), None),
        Checksum::Sha512(_) => (None, Some(checksum.to_hex())),
    }
}

fn validate_non_empty(label: &str, value: &str) -> Result<(), UpdateError> {
    if value.trim().is_empty() {
        return Err(UpdateError::format(format!(
            "manifest field '{label}' must not be empty"
        )));
    }
    Ok(())
}
