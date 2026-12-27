//! Ingestion of `rune bundle` `<stem>.bundle.json` packaging receipts into
//! [`TargetArtifactInput`] entries for `latest.json` manifest assembly (`rune-update-sign
//! manifest --from-bundle <path>`).

#![forbid(unsafe_code)]

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::model::{Checksum, PatchFormat, UpdateError};

use super::manifest::{DeltaArtifactInput, TargetArtifactInput, sha256_reader};

/// Parsed `<stem>.bundle.json` receipt emitted by `rune bundle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleReceiptDoc {
    pub schema: u32,
    pub app_id: String,
    pub name: String,
    pub executable: String,
    pub version: String,
    pub build_version: String,
    pub target: String,
    pub signed: bool,
    pub notarized: bool,
    pub artifacts: Vec<BundleReceiptArtifact>,
}

/// One artifact entry inside a `<stem>.bundle.json` receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleReceiptArtifact {
    pub format: String,
    pub path: String,
    pub bytes: u64,
    pub sha256: Option<String>,
    pub blake3: Option<String>,
    /// Optional explicit manifest target key overriding format-derived naming.
    pub target_key: Option<String>,
    /// Optional delta patches targeting this artifact from previous release payloads.
    pub patches: Vec<BundleReceiptPatch>,
}

/// One delta patch entry attached to a [`BundleReceiptArtifact`] inside a `<stem>.bundle.json`
/// receipt (for example emitted by `rune-update-pack`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleReceiptPatch {
    pub format: String,
    pub path: String,
    pub bytes: u64,
    pub sha256: Option<String>,
    pub from_sha256: String,
    pub to_sha256: Option<String>,
}

/// Result of ingesting one `<stem>.bundle.json` receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestedBundleReceipt {
    pub receipt: BundleReceiptDoc,
    pub targets: Vec<TargetArtifactInput>,
}

/// Parsed `--from-bundle <path>[@<url-base>]` CLI specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FromBundleSpec {
    pub path: PathBuf,
    pub url_base: Option<String>,
}

/// Parses a `--from-bundle <path>[@<url-base>]` value, preserving `@` characters inside
/// filesystem paths unless followed by a URL scheme or pointing to an existing prefix file.
pub fn parse_from_bundle_spec(raw: &str) -> Result<FromBundleSpec, String> {
    if raw.trim().is_empty() {
        return Err("--from-bundle requires a path to a .bundle.json receipt".to_owned());
    }
    let at_positions: Vec<usize> = raw.match_indices('@').map(|(idx, _)| idx).collect();
    if at_positions.is_empty() {
        return Ok(FromBundleSpec {
            path: PathBuf::from(raw),
            url_base: None,
        });
    }
    if let Some(&pos) = at_positions
        .iter()
        .rev()
        .find(|&&pos| starts_with_scheme(&raw[pos + 1..]))
    {
        if pos == 0 {
            return Err(format!("invalid --from-bundle specification '{raw}'"));
        }
        return Ok(FromBundleSpec {
            path: PathBuf::from(&raw[..pos]),
            url_base: Some(raw[pos + 1..].to_owned()),
        });
    }
    if Path::new(raw).is_file() {
        return Ok(FromBundleSpec {
            path: PathBuf::from(raw),
            url_base: None,
        });
    }
    if let Some(&pos) = at_positions
        .iter()
        .rev()
        .find(|&&pos| pos > 0 && Path::new(&raw[..pos]).is_file())
    {
        let after = &raw[pos + 1..];
        if after.trim().is_empty() {
            return Err(format!("invalid --from-bundle specification '{raw}'"));
        }
        return Ok(FromBundleSpec {
            path: PathBuf::from(&raw[..pos]),
            url_base: Some(after.to_owned()),
        });
    }
    Ok(FromBundleSpec {
        path: PathBuf::from(raw),
        url_base: None,
    })
}

fn starts_with_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once("://") else {
        return false;
    };
    let bytes = scheme.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

/// Reads and parses a `<stem>.bundle.json` receipt file and converts its publishable file
/// artifacts (including `win-setup` -> `windows-<arch>-setup`) into [`TargetArtifactInput`]
/// entries suitable for [`super::manifest::build_and_sign_manifest`].
///
/// If an artifact already records non-zero `bytes` and a valid `sha256` digest in the receipt,
/// those values are used directly; otherwise the artifact file is resolved relative to
/// `receipt_path`'s parent directory and streamed through SHA-256.
pub fn load_bundle_receipt(
    receipt_path: &Path,
    url_base: Option<&str>,
) -> Result<IngestedBundleReceipt, UpdateError> {
    let text = std::fs::read_to_string(receipt_path).map_err(|e| {
        UpdateError::io(format!(
            "reading bundle receipt '{}': {e}",
            receipt_path.display()
        ))
    })?;
    let base_dir = receipt_path.parent().unwrap_or_else(|| Path::new("."));
    parse_bundle_receipt_str(&text, Some(base_dir), url_base)
}

/// Parses a `<stem>.bundle.json` JSON string into [`IngestedBundleReceipt`].
pub fn parse_bundle_receipt_str(
    json_str: &str,
    artifact_base_dir: Option<&Path>,
    url_base: Option<&str>,
) -> Result<IngestedBundleReceipt, UpdateError> {
    let receipt: BundleReceiptDoc = crate::json::from_str(json_str)
        .map_err(|e| UpdateError::format(format!("malformed bundle receipt JSON: {e}")))?;
    if receipt.schema != 1 {
        return Err(UpdateError::format(format!(
            "unsupported bundle receipt schema {} (expected 1)",
            receipt.schema
        )));
    }
    let (os, arch_canon, arch_short) = parse_receipt_target(&receipt.target)?;
    let mut targets = Vec::new();
    for art in &receipt.artifacts {
        let Some(target_key) = map_artifact_target_key(art, os, arch_canon, arch_short)? else {
            continue;
        };
        let (size, checksum) = resolve_file_size_and_sha256(
            &art.path,
            art.bytes,
            art.sha256.as_deref(),
            artifact_base_dir,
        )?;
        let url = join_artifact_url(url_base, &art.path)?;
        let mut patches = Vec::with_capacity(art.patches.len());
        for patch in &art.patches {
            let format = match patch.format.trim() {
                "rnpatch-v1" => PatchFormat::RunePatchV1,
                "ocpatch-v1" => PatchFormat::OcPatchV1,
                other => {
                    return Err(UpdateError::format(format!(
                        "unsupported bundle receipt patch format '{other}'"
                    )));
                }
            };
            let from_sha256 = Checksum::from_hex_sha256(patch.from_sha256.trim())?.to_hex();
            let to_sha256 = match patch.to_sha256.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(hex) => Some(Checksum::from_hex_sha256(hex)?.to_hex()),
                None => None,
            };
            let (p_size, p_checksum) = resolve_file_size_and_sha256(
                &patch.path,
                patch.bytes,
                patch.sha256.as_deref(),
                artifact_base_dir,
            )?;
            let p_url = join_artifact_url(url_base, &patch.path)?;
            patches.push(DeltaArtifactInput {
                format,
                url: p_url,
                size: p_size,
                checksum: p_checksum,
                from_sha256,
                to_sha256,
            });
        }
        targets.push(TargetArtifactInput {
            target_key,
            url,
            size,
            checksum,
            patches,
        });
    }
    if targets.is_empty() {
        return Err(UpdateError::format(format!(
            "bundle receipt for target '{}' contained no publishable file artifacts",
            receipt.target
        )));
    }
    Ok(IngestedBundleReceipt { receipt, targets })
}

fn parse_receipt_target(target: &str) -> Result<(&'static str, &'static str, &'static str), UpdateError> {
    let lower = target.trim().to_ascii_lowercase();
    let os = if lower.contains("windows") || lower.contains("win32") {
        "windows"
    } else if lower.contains("darwin") || lower.contains("macos") {
        "darwin"
    } else if lower.contains("linux") && !lower.contains("android") {
        "linux"
    } else {
        return Err(UpdateError::format(format!(
            "unsupported bundle receipt target OS in '{target}'"
        )));
    };
    let (arch_canon, arch_short) = if lower.contains("aarch64") || lower.contains("arm64") {
        ("aarch64", "arm64")
    } else if lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x64") {
        ("x86_64", "x64")
    } else {
        return Err(UpdateError::format(format!(
            "unsupported bundle receipt architecture in '{target}'"
        )));
    };
    Ok((os, arch_canon, arch_short))
}

fn map_artifact_target_key(
    art: &BundleReceiptArtifact,
    os: &str,
    arch_canon: &str,
    arch_short: &str,
) -> Result<Option<String>, UpdateError> {
    if let Some(ref explicit) = art.target_key {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_owned()));
        }
    }
    let fmt = art.format.trim().to_ascii_lowercase();
    let key = match fmt.as_str() {
        // Directory outputs are staging layouts, not single downloadable update files.
        "win-dir" | "app" | "linux-dir" => return Ok(None),
        "win-setup" => format!("windows-{arch_canon}-setup"),
        "win-zip" => format!("windows-{arch_canon}"),
        "win-tar-zst" => format!("windows-{arch_short}-zst"),
        "msix" => format!("windows-{arch_canon}-msix"),
        "app-zip" => format!("darwin-{arch_canon}"),
        "dmg" => format!("darwin-{arch_canon}-dmg"),
        "appimage" => format!("linux-{arch_short}-appimage"),
        "tar-gz" => format!("linux-{arch_canon}-tar-gz"),
        "deb" => format!("linux-{arch_canon}-deb"),
        "tar-zst" => {
            if os == "windows" {
                format!("windows-{arch_short}-zst")
            } else {
                format!("{os}-{arch_canon}-zst")
            }
        }
        other => {
            return Err(UpdateError::format(format!(
                "unsupported bundle receipt artifact format '{other}'"
            )));
        }
    };
    Ok(Some(key))
}

fn join_artifact_url(url_base: Option<&str>, raw_path: &str) -> Result<String, UpdateError> {
    let file_name = artifact_file_name(raw_path)?;
    Ok(match url_base.map(str::trim).filter(|s| !s.is_empty()) {
        Some(base) => format!("{}/{}", base.trim_end_matches('/'), file_name),
        None => file_name,
    })
}

fn resolve_file_size_and_sha256(
    path: &str,
    bytes: u64,
    sha256: Option<&str>,
    artifact_base_dir: Option<&Path>,
) -> Result<(u64, Checksum), UpdateError> {
    if bytes > 0
        && let Some(sha_hex) = sha256
        && !sha_hex.trim().is_empty()
    {
        let checksum = Checksum::from_hex_sha256(sha_hex.trim())?;
        return Ok((bytes, checksum));
    }
    let raw_path = Path::new(path);
    let resolved = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else if let Some(base) = artifact_base_dir {
        let candidate = base.join(raw_path);
        if candidate.is_file() {
            candidate
        } else if let Some(name) = raw_path.file_name() {
            let beside = base.join(name);
            if beside.is_file() { beside } else { raw_path.to_path_buf() }
        } else {
            raw_path.to_path_buf()
        }
    } else {
        raw_path.to_path_buf()
    };
    let mut file = File::open(&resolved).map_err(|e| {
        UpdateError::io(format!(
            "opening bundle artifact '{}' to compute sha256: {e}",
            resolved.display()
        ))
    })?;
    sha256_reader(&mut file)
}

fn artifact_file_name(raw_path: &str) -> Result<String, UpdateError> {
    let trimmed = raw_path.trim();
    let name = trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            UpdateError::format(format!(
                "cannot derive filename URL from bundle artifact path '{raw_path}'"
            ))
        })?;
    Ok(name.to_owned())
}

/// Loads and merges multiple `--from-bundle` receipt specifications, returning all deduplicated
/// [`TargetArtifactInput`] entries and the first non-empty receipt version string.
pub fn ingest_bundle_specs(
    specs: &[FromBundleSpec],
) -> Result<(Vec<TargetArtifactInput>, Option<String>), UpdateError> {
    let mut seen = std::collections::HashSet::new();
    let mut targets = Vec::new();
    let mut version: Option<String> = None;
    for spec in specs {
        let ingested = load_bundle_receipt(&spec.path, spec.url_base.as_deref())?;
        let receipt_ver = ingested.receipt.version.trim();
        if !receipt_ver.is_empty() {
            match &version {
                None => version = Some(receipt_ver.to_owned()),
                Some(prev) if prev != receipt_ver => {
                    return Err(UpdateError::format(format!(
                        "conflicting release versions across --from-bundle receipts: '{prev}' vs '{receipt_ver}' (in '{}')",
                        spec.path.display()
                    )));
                }
                Some(_) => {}
            }
        }
        for target in ingested.targets {
            if !seen.insert(target.target_key.clone()) {
                return Err(UpdateError::format(format!(
                    "duplicate target key '{}' from --from-bundle",
                    target.target_key
                )));
            }
            targets.push(target);
        }
    }
    Ok((targets, version))
}

#[cfg(test)]
#[path = "bundle_receipt_tests.rs"]
mod tests;