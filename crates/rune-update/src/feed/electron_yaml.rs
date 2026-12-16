//! Zero-dependency `electron-updater` YAML feed parser (`latest.yml`, `latest-mac.yml`,
//! `latest-linux.yml`).
//!
//! Enforces strict safety bounds: `<= 256 KiB` manifest cap, `<= 128` `files:` entries, rejects
//! YAML anchors (`&`), aliases (`*`), merge keys (`<<:`), and custom tags (`!` / `!!`), decodes
//! base64 SHA-512 to an exact 64-byte [`Checksum::Sha512`], ignores `.blockmap` sidecars, and
//! rejects path traversal or insecure URLs.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::sync::Arc;

use rune_base64::STANDARD;

use crate::model::{
    Checksum, DeliveryMode, Payload, TargetArch, TargetOs, UpdateError, UpdateOffer,
};

use super::{
    CheckCtx, Feed, FeedCandidate, FeedOutcome, MAX_MANIFEST_BYTES, VersionPolicy, compare_semver,
    infer_payload_format, is_valid_channel_segment, resolve_asset_url,
};

/// Maximum number of `files:` entries accepted in an `electron-updater` YAML manifest.
pub const MAX_FILES_ENTRIES: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElectronFileEntry {
    pub url: String,
    pub sha512: String,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElectronYamlManifest {
    pub version: String,
    pub files: Vec<ElectronFileEntry>,
    pub path: Option<String>,
    pub sha512: Option<String>,
    pub size: Option<u64>,
    pub release_date: Option<String>,
    pub release_notes: Option<String>,
    pub staging_percentage: Option<u8>,
}

/// Built-in `electron-updater` YAML feed (`latest.yml`, `latest-mac.yml`, `latest-linux.yml`).
#[derive(Clone, Debug)]
pub struct ElectronYamlFeed {
    id: String,
    base_url: String,
    channel_prefix: String,
    version_policy: VersionPolicy,
}

impl ElectronYamlFeed {
    /// Creates an Electron YAML feed rooted at `base_url` (e.g. `https://releases.example.com`).
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            id: "electron-yaml".to_owned(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            channel_prefix: "latest".to_owned(),
            version_policy: VersionPolicy::SemverNewer,
        }
    }

    pub fn with_channel_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.channel_prefix = prefix.into();
        self
    }

    pub fn with_version_policy(mut self, policy: VersionPolicy) -> Self {
        self.version_policy = policy;
        self
    }

    /// Computes the platform-specific manifest filename (`latest.yml`, `latest-mac.yml`,
    /// `latest-linux.yml`).
    pub fn manifest_url_for(&self, os: TargetOs) -> String {
        let suffix = match os {
            TargetOs::Windows => "",
            TargetOs::Macos => "-mac",
            TargetOs::Linux => "-linux",
        };
        format!("{}/{}{suffix}.yml", self.base_url, self.channel_prefix)
    }

    /// Parses and selects a verified release candidate from a raw YAML manifest string.
    pub fn parse_and_select(
        &self,
        yaml: &str,
        manifest_url: &str,
        ctx: &CheckCtx<'_>,
        from_cache: bool,
    ) -> Result<FeedOutcome, UpdateError> {
        let parsed = parse_electron_yaml(yaml)?;
        let is_current = match self.version_policy {
            VersionPolicy::Different => parsed.version == ctx.current_version,
            VersionPolicy::SemverNewer => {
                match compare_semver(&parsed.version, ctx.current_version) {
                    Some(Ordering::Greater) => false,
                    Some(Ordering::Equal | Ordering::Less) => true,
                    None => parsed.version == ctx.current_version,
                }
            }
        };
        if is_current {
            return Ok(if from_cache {
                FeedOutcome::NotModified
            } else {
                FeedOutcome::UpToDate
            });
        }

        let rollout = parsed.staging_percentage.unwrap_or(100);
        if rollout == 0 || ctx.rollout_bucket >= rollout {
            return Ok(FeedOutcome::RolloutDeferred {
                version: parsed.version,
            });
        }

        let entry = select_file_entry(&parsed, ctx.platform.os, ctx.platform.arch)?;
        let Some(entry) = entry else {
            return Ok(FeedOutcome::NoTarget);
        };

        let size = entry
            .size
            .filter(|&s| s > 0)
            .ok_or_else(|| UpdateError::format("electron YAML entry missing non-zero size"))?;
        let checksum = decode_base64_sha512(&entry.sha512)?;
        let url = resolve_asset_url(manifest_url, &entry.url, false)?;
        let format = infer_payload_format(ctx.platform.target_key(), &url);

        Ok(FeedOutcome::Available(Box::new(FeedCandidate {
            offer: UpdateOffer {
                version: parsed.version,
                channel: ctx.build_channel,
                sequence: None,
                notes: parsed.release_notes,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(Payload {
                    format,
                    url,
                    size,
                    checksum,
                    signature: None,
                    deltas: Vec::new(),
                }),
            },
            app: String::new(),
            artifact: String::new(),
            channel: ctx.feed_channel.to_owned(),
            target_key: ctx.platform.target_key().to_owned(),
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: rollout,
        })))
    }
}

impl Feed for ElectronYamlFeed {
    fn id(&self) -> &str {
        &self.id
    }

    fn check(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        let manifest_url = self.manifest_url_for(ctx.platform.os);
        let fetched = ctx.fetch_manifest_cached(&manifest_url, &[])?;
        self.parse_and_select(&fetched.body, &manifest_url, ctx, fetched.from_cache)
    }

    fn with_channel(&self, channel: &str, version_policy: VersionPolicy) -> Option<Arc<dyn Feed>> {
        if !is_valid_channel_segment(channel) {
            return None;
        }
        let prefix = match channel.trim() {
            "stable" => "latest",
            other => other,
        };
        Some(Arc::new(Self {
            id: self.id.clone(),
            base_url: self.base_url.clone(),
            channel_prefix: prefix.to_owned(),
            version_policy,
        }))
    }
}

/// Decodes a standard base64-encoded SHA-512 digest, requiring exact 64 decoded bytes.
pub fn decode_base64_sha512(b64: &str) -> Result<Checksum, UpdateError> {
    let trimmed = b64.trim();
    let decoded = STANDARD
        .decode(trimmed)
        .map_err(|_| UpdateError::format("electron YAML sha512 is not valid base64"))?;
    let bytes: [u8; 64] = decoded.try_into().map_err(|v: Vec<u8>| {
        UpdateError::format(format!(
            "electron YAML sha512 must decode to 64 bytes, got {}",
            v.len()
        ))
    })?;
    Ok(Checksum::Sha512(bytes))
}

/// Strictly parses a subset of YAML used by `electron-updater` manifests (`<= 256 KiB`,
/// `<= 128` `files:` entries, no anchors/aliases/merge/tags).
pub fn parse_electron_yaml(input: &str) -> Result<ElectronYamlManifest, UpdateError> {
    if input.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::format(format!(
            "electron YAML exceeds {MAX_MANIFEST_BYTES} byte limit"
        )));
    }
    let mut out = ElectronYamlManifest::default();
    let mut in_files = false;
    let mut current_file: Option<ElectronFileEntry> = None;
    let mut block_notes: Option<(usize, String)> = None;

    for raw_line in input.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.bytes().any(|b| b == 0 || (b < 0x20 && b != b'\t')) {
            return Err(UpdateError::format("electron YAML contains control bytes"));
        }

        if let Some((min_indent, ref mut buf)) = block_notes {
            let indent = line.bytes().take_while(|&b| b == b' ').count();
            if line.trim().is_empty() {
                buf.push('\n');
                continue;
            }
            if indent >= min_indent {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line[min_indent..]);
                continue;
            }
            let finished = block_notes.take().map(|(_, s)| s);
            out.release_notes = finished;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.bytes().take_while(|&b| b == b' ').count();

        if in_files && indent == 0 && !trimmed.starts_with('-') {
            if let Some(entry) = current_file.take() {
                push_file_entry(&mut out.files, entry)?;
            }
            in_files = false;
        }

        if in_files {
            if let Some(after_dash) = trimmed.strip_prefix('-') {
                if let Some(entry) = current_file.take() {
                    push_file_entry(&mut out.files, entry)?;
                }
                current_file = Some(ElectronFileEntry::default());
                let rest = after_dash.trim();
                if !rest.is_empty() {
                    let (k, v) = split_kv(rest)?;
                    apply_file_kv(current_file.as_mut().unwrap(), k, v)?;
                }
            } else {
                let Some(entry) = current_file.as_mut() else {
                    return Err(UpdateError::format("unexpected key inside files list"));
                };
                let (k, v) = split_kv(trimmed)?;
                apply_file_kv(entry, k, v)?;
            }
            continue;
        }

        if indent != 0 {
            return Err(UpdateError::format(
                "unexpected indentation in electron YAML",
            ));
        }
        let (key, val) = split_kv(trimmed)?;
        match key {
            "version" => out.version = unquote_scalar(val)?,
            "path" => out.path = Some(unquote_scalar(val)?),
            "sha512" => out.sha512 = Some(unquote_scalar(val)?),
            "size" => out.size = Some(parse_u64(val, "size")?),
            "releaseDate" => out.release_date = Some(unquote_scalar(val)?),
            "releaseNotes" => {
                let s = val.trim();
                if s == "|" || s == "|-" || s == ">" || s == ">-" {
                    block_notes = Some((2, String::new()));
                } else {
                    out.release_notes = Some(unquote_scalar(s)?);
                }
            }
            "stagingPercentage" => {
                let pct = parse_u64(val, "stagingPercentage")?;
                let pct_u8 = u8::try_from(pct)
                    .ok()
                    .filter(|&p| p <= 100)
                    .ok_or_else(|| UpdateError::format("stagingPercentage out of range"))?;
                out.staging_percentage = Some(pct_u8);
            }
            "files" => {
                reject_yaml_features(val)?;
                if !val.trim().is_empty() {
                    return Err(UpdateError::format("inline files value is not supported"));
                }
                in_files = true;
            }
            _ => {
                reject_yaml_features(val)?;
            }
        }
    }

    if let Some((_, s)) = block_notes.take() {
        out.release_notes = Some(s);
    }
    if let Some(entry) = current_file.take() {
        push_file_entry(&mut out.files, entry)?;
    }
    if out.version.is_empty() {
        return Err(UpdateError::format("electron YAML missing version"));
    }
    Ok(out)
}

fn push_file_entry(
    files: &mut Vec<ElectronFileEntry>,
    entry: ElectronFileEntry,
) -> Result<(), UpdateError> {
    if files.len() >= MAX_FILES_ENTRIES {
        return Err(UpdateError::format(format!(
            "electron YAML exceeds maximum {MAX_FILES_ENTRIES} files entries"
        )));
    }
    files.push(entry);
    Ok(())
}

fn split_kv(line: &str) -> Result<(&str, &str), UpdateError> {
    let Some((raw_k, raw_v)) = line.split_once(':') else {
        return Err(UpdateError::format(format!(
            "malformed YAML line (missing ':'): {line}"
        )));
    };
    let key = raw_k.trim();
    if key == "<<" {
        return Err(UpdateError::format("YAML merge keys ('<<:') are forbidden"));
    }
    reject_yaml_features(key)?;
    let val = strip_unquoted_comment(raw_v.trim());
    reject_yaml_features(val)?;
    Ok((key, val))
}

fn reject_yaml_features(token: &str) -> Result<(), UpdateError> {
    let t = token.trim();
    if t.is_empty() {
        return Ok(());
    }
    let quoted = (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
        || (t.starts_with('"') && t.ends_with('"') && t.len() >= 2);
    if quoted {
        return Ok(());
    }
    if t.starts_with('&') || t.contains(" &") {
        return Err(UpdateError::format("YAML anchors ('&') are forbidden"));
    }
    if t.starts_with('*') || t.contains(" *") {
        return Err(UpdateError::format("YAML aliases ('*') are forbidden"));
    }
    if t.starts_with('!') || t.contains(" !!") {
        return Err(UpdateError::format("YAML custom tags ('!') are forbidden"));
    }
    if t.starts_with('{') || t.starts_with('[') {
        return Err(UpdateError::format(
            "YAML flow collections ('{' / '[') are forbidden",
        ));
    }
    Ok(())
}

fn strip_unquoted_comment(val: &str) -> &str {
    if val.starts_with('\'') || val.starts_with('"') {
        return val;
    }
    match val.find(" #") {
        Some(idx) => val[..idx].trim_end(),
        None => val,
    }
}

fn unquote_scalar(val: &str) -> Result<String, UpdateError> {
    let t = val.trim();
    reject_yaml_features(t)?;
    if let Some(inner) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Ok(inner.replace("''", "'"));
    }
    if let Some(inner) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    _ => return Err(UpdateError::format("unsupported escape in YAML string")),
                }
            } else {
                out.push(c);
            }
        }
        return Ok(out);
    }
    Ok(t.to_owned())
}

fn parse_u64(val: &str, field: &str) -> Result<u64, UpdateError> {
    unquote_scalar(val)?
        .parse::<u64>()
        .map_err(|_| UpdateError::format(format!("electron YAML invalid integer for {field}")))
}

fn apply_file_kv(entry: &mut ElectronFileEntry, key: &str, val: &str) -> Result<(), UpdateError> {
    match key {
        "url" => entry.url = unquote_scalar(val)?,
        "sha512" => entry.sha512 = unquote_scalar(val)?,
        "size" => entry.size = Some(parse_u64(val, "size")?),
        _ => {}
    }
    Ok(())
}

fn select_file_entry(
    manifest: &ElectronYamlManifest,
    os: TargetOs,
    arch: TargetArch,
) -> Result<Option<ElectronFileEntry>, UpdateError> {
    let mut candidates: Vec<ElectronFileEntry> = manifest
        .files
        .iter()
        .filter(|e| !e.url.is_empty() && !e.url.to_ascii_lowercase().ends_with(".blockmap"))
        .cloned()
        .collect();

    if candidates.is_empty()
        && let (Some(path), Some(sha512)) = (&manifest.path, &manifest.sha512)
        && !path.to_ascii_lowercase().ends_with(".blockmap")
    {
        candidates.push(ElectronFileEntry {
            url: path.clone(),
            sha512: sha512.clone(),
            size: manifest.size,
        });
    }

    // Strictly exclude artifacts tagged for an incompatible CPU architecture while retaining
    // exact-arch, universal, and arch-neutral artifacts.
    candidates.retain(|entry| is_arch_compatible(&entry.url, arch));
    if candidates.is_empty() {
        return Ok(None);
    }

    let score = |entry: &ElectronFileEntry| -> i32 {
        let lower = entry.url.to_ascii_lowercase();
        let mut s = 0;
        match os {
            TargetOs::Macos => {
                if lower.ends_with(".tar.zst") {
                    s += 40;
                } else if lower.ends_with(".zip") {
                    s += 30;
                } else if lower.ends_with(".dmg") {
                    s += 10;
                }
            }
            TargetOs::Linux => {
                if lower.ends_with(".appimage") {
                    s += 40;
                } else if lower.ends_with(".tar.zst") {
                    s += 30;
                }
            }
            TargetOs::Windows => {
                if lower.ends_with(".tar.zst") {
                    s += 40;
                } else if lower.ends_with(".zip") {
                    s += 30;
                } else if lower.ends_with(".exe") {
                    s += 20;
                }
            }
        }
        let (has_arm, has_x64, has_universal) = arch_markers(&lower);
        match arch {
            TargetArch::Aarch64 if has_arm => s += 20,
            TargetArch::X86_64 if has_x64 => s += 20,
            _ if has_universal => s += 10,
            _ => {}
        }
        s
    };

    let mut ranked: Vec<(std::cmp::Reverse<i32>, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, c)| (std::cmp::Reverse(score(c)), idx))
        .collect();
    ranked.sort_unstable();
    Ok(ranked.first().map(|&(_, idx)| candidates.swap_remove(idx)))
}

fn arch_markers(lower: &str) -> (bool, bool, bool) {
    let has_arm = lower.contains("arm64") || lower.contains("aarch64");
    let has_x64 = lower.contains("x64") || lower.contains("x86_64") || lower.contains("amd64");
    let has_universal = lower.contains("universal");
    (has_arm, has_x64, has_universal)
}

fn is_arch_compatible(url: &str, arch: TargetArch) -> bool {
    let lower = url.to_ascii_lowercase();
    let (has_arm, has_x64, has_universal) = arch_markers(&lower);
    if has_universal {
        return true;
    }
    match arch {
        TargetArch::X86_64 => !(has_arm && !has_x64),
        TargetArch::Aarch64 => !(has_x64 && !has_arm),
    }
}
