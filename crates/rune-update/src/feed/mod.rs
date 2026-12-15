//! Update feed trait, manifest cache with ETag `304` validation, safe URL resolution, and built-in
//! feed adapters (`StaticJsonFeed`, `GitHubReleasesFeed`, `ElectronYamlFeed`, `AnomalyFeed`).

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};

use crate::model::{
    BuildChannel, Payload, PayloadFormat, TargetPlatform, UpdateError, UpdateOffer,
};
use crate::transport::{HttpRequest, Transport};

pub mod anomaly;
#[cfg(all(
    feature = "electron-yaml",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod electron_yaml;
pub mod github;
pub mod static_json;

pub use anomaly::{AnomalyFeed, AnomalyProtocol};
#[cfg(all(
    feature = "electron-yaml",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub use electron_yaml::ElectronYamlFeed;
pub use github::{GitHubMode, GitHubReleasesFeed};
pub use static_json::{RequestHook, StaticJsonFeed, VersionPolicy};

/// Hard upper bound on any fetched release manifest (JSON or YAML): 256 KiB.
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// Policy governing how a runtime feed-channel switch compares the new channel's latest release
/// against the currently running build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelSwitch {
    /// When `true`, accept any differing release on the target channel (`VersionPolicy::Different`),
    /// allowing downgrades (e.g. `dev` -> `stable`). When `false`, only accept strictly newer
    /// SemVer releases (`VersionPolicy::SemverNewer`).
    pub allow_downgrade: bool,
}

impl ChannelSwitch {
    /// Converts this switch policy into the [`VersionPolicy`] passed to [`Feed::with_channel`].
    pub const fn version_policy(self) -> VersionPolicy {
        if self.allow_downgrade {
            VersionPolicy::Different
        } else {
            VersionPolicy::SemverNewer
        }
    }
}

/// Validates that a feed channel name is a single safe URL path segment with no whitespace,
/// path separators, query/fragment delimiters, or ASCII control bytes.
pub(crate) fn is_valid_channel_segment(channel: &str) -> bool {
    !channel.is_empty()
        && !channel.chars().any(char::is_whitespace)
        && !channel.contains(['/', '\\', '?', '#'])
        && channel != "."
        && channel != ".."
        && !channel.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Cached manifest response keyed by manifest URL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManifestCacheEntry {
    pub etag: Option<String>,
    pub body: String,
}

/// Process-local ETag manifest cache passed via [`CheckCtx`].
#[derive(Debug, Default)]
pub struct ManifestCache {
    entries: Mutex<HashMap<String, ManifestCacheEntry>>,
}

impl ManifestCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, url: &str) -> Option<ManifestCacheEntry> {
        self.entries
            .lock()
            .ok()
            .and_then(|map| map.get(url).cloned())
    }

    pub fn insert(&self, url: String, entry: ManifestCacheEntry) {
        if let Ok(mut map) = self.entries.lock() {
            if map.len() >= 16 && !map.contains_key(&url) {
                map.clear();
            }
            map.insert(url, entry);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.entries.lock() {
            map.clear();
        }
    }
}

/// Result of fetching a manifest through [`CheckCtx::fetch_manifest_cached`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestFetch {
    pub body: String,
    pub etag: Option<String>,
    pub from_cache: bool,
}

/// A parsed release candidate produced by a [`Feed`] adapter, carrying both the [`UpdateOffer`]
/// and the canonical identity metadata required for Ed25519 signature verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedCandidate {
    pub offer: UpdateOffer,
    pub app: String,
    pub artifact: String,
    pub channel: String,
    pub target_key: String,
    pub fallback: Option<Payload>,
    pub fallback_target_key: Option<String>,
    pub alternate_sha256s: Vec<String>,
    pub required: bool,
    pub rollout_percent: u8,
}

/// Outcome of querying an update [`Feed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedOutcome {
    /// Running build is already current.
    UpToDate,
    /// Server returned `304 Not Modified` and cached manifest matched the current build.
    NotModified,
    /// Feed has no publishable asset for the requested target platform.
    NoTarget,
    /// Release exists but is deferred for this installation's rollout bucket.
    RolloutDeferred { version: String },
    /// A newer or different candidate release is available.
    Available(Box<FeedCandidate>),
}

/// Context passed into [`Feed::check`].
pub struct CheckCtx<'a> {
    pub transport: &'a dyn Transport,
    pub platform: TargetPlatform,
    pub current_version: &'a str,
    pub installed_sha256: Option<&'a str>,
    pub build_channel: BuildChannel,
    pub feed_channel: &'a str,
    pub rollout_bucket: u8,
    pub preferred_targets: &'a [&'a str],
    pub cache: Option<&'a ManifestCache>,
}

impl<'a> CheckCtx<'a> {
    /// Fetches a manifest over `self.transport`, enforcing HTTPS-only (plus debug-only loopback
    /// `http://`), the `256 KiB` body cap, `If-None-Match` ETag revalidation, control-character
    /// stripping on `ETag`, and cold-`304` refusal.
    pub fn fetch_manifest_cached(
        &self,
        url: &str,
        extra_headers: &[(String, String)],
    ) -> Result<ManifestFetch, UpdateError> {
        if !allowed_update_url(url) {
            return Err(UpdateError::verification(format!(
                "refusing insecure manifest URL: {url}"
            )));
        }
        let cached = self.cache.and_then(|c| c.get(url));
        let mut headers = Vec::with_capacity(extra_headers.len() + 1);
        for (k, v) in extra_headers {
            headers.push((k.clone(), v.clone()));
        }
        if let Some(ref entry) = cached
            && let Some(ref etag) = entry.etag
        {
            let clean = sanitize_etag(etag);
            if !clean.is_empty() {
                headers.push(("If-None-Match".to_owned(), clean));
            }
        }
        let resp = self
            .transport
            .get(&HttpRequest {
                url: url.to_owned(),
                headers,
                timeout: None,
            })
            .map_err(UpdateError::from)?;

        if resp.status == 304 {
            let Some(entry) = cached else {
                return Err(UpdateError::format(
                    "refusing 304 Not Modified without a cached manifest",
                ));
            };
            let new_etag = resp
                .header("etag")
                .map(sanitize_etag)
                .filter(|s| !s.is_empty())
                .or(entry.etag.clone());
            if let Some(cache) = self.cache {
                cache.insert(
                    url.to_owned(),
                    ManifestCacheEntry {
                        etag: new_etag.clone(),
                        body: entry.body.clone(),
                    },
                );
            }
            return Ok(ManifestFetch {
                body: entry.body,
                etag: new_etag,
                from_cache: true,
            });
        }

        if resp.status != 200 {
            return Err(UpdateError::io(format!(
                "manifest fetch failed with HTTP status {}",
                resp.status
            )));
        }

        let etag = resp
            .header("etag")
            .map(sanitize_etag)
            .filter(|s| !s.is_empty());
        let raw = read_capped_bytes(resp.body, MAX_MANIFEST_BYTES)?;
        let body = String::from_utf8(raw)
            .map_err(|_| UpdateError::format("manifest response is not valid UTF-8"))?;
        if let Some(cache) = self.cache {
            cache.insert(
                url.to_owned(),
                ManifestCacheEntry {
                    etag: etag.clone(),
                    body: body.clone(),
                },
            );
        }
        Ok(ManifestFetch {
            body,
            etag,
            from_cache: false,
        })
    }

    /// Resolves a relative, origin-absolute, or full HTTPS asset URL against `manifest_url`.
    pub fn resolve_asset_url(
        &self,
        manifest_url: &str,
        raw_asset: &str,
        allow_origin_absolute: bool,
    ) -> Result<String, UpdateError> {
        resolve_asset_url(manifest_url, raw_asset, allow_origin_absolute)
    }
}

/// Pluggable release feed checked by the updater engine.
pub trait Feed: Send + Sync {
    fn id(&self) -> &str;
    fn check(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError>;

    /// Optional external download URL for manual browser installation of `target_slug`.
    fn external_artifact_url(&self, _ctx: &CheckCtx<'_>, _target_slug: &str) -> Option<String> {
        None
    }

    /// Derives a new feed targeting `channel` with `version_policy` for runtime channel switches.
    /// Returns `None` when this feed cannot synthesize a replacement feed for another channel.
    fn with_channel(
        &self,
        _channel: &str,
        _version_policy: VersionPolicy,
    ) -> Option<Arc<dyn Feed>> {
        None
    }
}

/// Strips ASCII control bytes (`< 0x20` and `0x7f`) from an `ETag` header value.
pub fn sanitize_etag(raw: &str) -> String {
    raw.chars()
        .filter(|&c| {
            let b = c as u32;
            b >= 0x20 && b != 0x7f
        })
        .collect()
}

/// Reads at most `cap` bytes from `reader`, failing immediately if byte `cap + 1` arrives.
pub(crate) fn read_capped_bytes(
    mut reader: Box<dyn Read + Send>,
    cap: usize,
) -> Result<Vec<u8>, UpdateError> {
    let mut out = Vec::new();
    let mut limited = (&mut reader).take((cap as u64).saturating_add(1));
    limited
        .read_to_end(&mut out)
        .map_err(|e| UpdateError::io(format!("reading manifest body: {e}")))?;
    if out.len() > cap {
        return Err(UpdateError::format(format!(
            "manifest exceeds maximum allowed size ({cap} bytes)"
        )));
    }
    Ok(out)
}

/// True for an `http://` URL whose authority targets loopback (`127.0.0.1`, `localhost`, `[::1]`)
/// with no userinfo (`@`).
pub fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after) = authority.strip_prefix('[') {
        let Some((h, tail)) = after.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        h
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// True when `url` is allowed for update manifest or payload fetches: `https://` everywhere (no
/// control characters, no userinfo), plus loopback `http://` in debug builds only.
pub fn allowed_update_url(url: &str) -> bool {
    if url.is_empty() || has_control_or_backslash(url) {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        return !authority.is_empty() && !authority.contains('@');
    }
    cfg!(debug_assertions) && is_loopback_http(url)
}

/// True when `url` must use HTTPS (including across redirects).
pub fn requires_https(url: &str) -> bool {
    !(cfg!(debug_assertions) && is_loopback_http(url))
}

fn has_control_or_backslash(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\')
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn pct_decode_once(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn contains_forbidden_decoded(decoded: &str) -> bool {
    decoded
        .bytes()
        .any(|b| matches!(b, b'/' | b'\\' | 0x00 | 0x0a | 0x0d))
}

fn validate_path_segments(path: &str, allow_single_dot: bool) -> Result<(), UpdateError> {
    let path_only = path.split(['?', '#']).next().unwrap_or(path);
    for seg in path_only.split('/') {
        if seg == ".." {
            return Err(UpdateError::verification(format!(
                "refusing path traversal segment in asset URL: {path}"
            )));
        }
        if seg == "." && !allow_single_dot {
            return Err(UpdateError::verification(format!(
                "refusing path traversal segment in asset URL: {path}"
            )));
        }
        if seg.contains('%') {
            let once = pct_decode_once(seg);
            let twice = pct_decode_once(&once);
            if contains_forbidden_decoded(&once)
                || contains_forbidden_decoded(&twice)
                || once == ".."
                || twice == ".."
                || once == "."
                || twice == "."
            {
                return Err(UpdateError::verification(format!(
                    "refusing percent-encoded path traversal in asset URL: {path}"
                )));
            }
        }
    }
    Ok(())
}

fn normalize_relative_path(raw: &str) -> Result<String, UpdateError> {
    let (path_only, suffix) = match raw.find(['?', '#']) {
        Some(idx) => (&raw[..idx], &raw[idx..]),
        None => (raw, ""),
    };
    if path_only.contains("//") {
        return Err(UpdateError::verification(format!(
            "refusing empty path segment in relative asset URL: {raw}"
        )));
    }
    let trailing_slash = path_only.ends_with('/');
    let mut parts = Vec::new();
    for seg in path_only.split('/') {
        if seg == "." || seg.is_empty() {
            continue;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(UpdateError::verification(format!(
            "refusing empty relative asset URL: {raw}"
        )));
    }
    let mut normalized = parts.join("/");
    if trailing_slash {
        normalized.push('/');
    }
    normalized.push_str(suffix);
    Ok(normalized)
}

/// Resolves an asset URL from a manifest against `manifest_url`, trimming surrounding whitespace,
/// normalizing leading `./` single-dot segments, and refusing schemes other than `https://` (or
/// debug loopback `http://`), userinfo (`@`), backslashes, control chars, `..` segments, and
/// percent-encoded traversal or path separators.
pub fn resolve_asset_url(
    manifest_url: &str,
    raw_asset: &str,
    allow_origin_absolute: bool,
) -> Result<String, UpdateError> {
    if !allowed_update_url(manifest_url) {
        return Err(UpdateError::verification(format!(
            "refusing insecure manifest URL: {manifest_url}"
        )));
    }
    if has_control_or_backslash(raw_asset) {
        return Err(UpdateError::verification(format!(
            "refusing invalid asset URL: {raw_asset:?}"
        )));
    }
    let raw_asset = raw_asset.trim();
    if raw_asset.is_empty() {
        return Err(UpdateError::verification(
            "refusing empty asset URL".to_owned(),
        ));
    }
    if raw_asset.starts_with("//") {
        return Err(UpdateError::verification(format!(
            "refusing protocol-relative asset URL: {raw_asset}"
        )));
    }
    let before_qf = raw_asset.split(['?', '#']).next().unwrap_or(raw_asset);
    if before_qf.contains("://") {
        if !allowed_update_url(raw_asset) {
            return Err(UpdateError::verification(format!(
                "refusing insecure or invalid asset URL: {raw_asset}"
            )));
        }
        if let Some((_, after_scheme)) = raw_asset.split_once("://")
            && let Some((_, path)) = after_scheme.split_once('/')
        {
            validate_path_segments(path, true)?;
        }
        return Ok(raw_asset.to_owned());
    }
    // Query-only relative references (`?token=abc`) replace the query on `manifest_url`
    // per RFC 3986 section 5.2.2 while keeping the manifest's scheme, authority, and path intact.
    if raw_asset.starts_with('?') {
        let base_no_query = manifest_url
            .split(['?', '#'])
            .next()
            .unwrap_or(manifest_url);
        let resolved = format!("{base_no_query}{raw_asset}");
        if !allowed_update_url(&resolved) {
            return Err(UpdateError::verification(format!(
                "refusing resolved insecure asset URL: {resolved}"
            )));
        }
        return Ok(resolved);
    }
    // Reject any non-HTTP scheme like `file:`, `javascript:`, `data:` in relative URLs.
    let first_seg = raw_asset.split(['/', '?', '#']).next().unwrap_or(raw_asset);
    if first_seg.contains(':') || first_seg.contains('@') {
        return Err(UpdateError::verification(format!(
            "refusing scheme or userinfo in relative asset URL: {raw_asset}"
        )));
    }

    validate_path_segments(raw_asset, true)?;

    let (scheme, rest) = manifest_url
        .split_once("://")
        .ok_or_else(|| UpdateError::format(format!("invalid manifest URL: {manifest_url}")))?;
    let rest_no_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, manifest_path) = match rest_no_query.split_once('/') {
        Some((auth, path)) => (auth, path),
        None => (rest_no_query, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(UpdateError::format(format!(
            "manifest URL missing valid authority: {manifest_url}"
        )));
    }

    let resolved = if raw_asset.starts_with('/') {
        if !allow_origin_absolute {
            return Err(UpdateError::verification(format!(
                "origin-absolute asset URL is disallowed for this feed: {raw_asset}"
            )));
        }
        format!("{scheme}://{authority}{raw_asset}")
    } else {
        let normalized = normalize_relative_path(raw_asset)?;
        let dir = match manifest_path.rsplit_once('/') {
            Some((prefix, _)) if !prefix.is_empty() => format!("/{prefix}/"),
            _ => "/".to_owned(),
        };
        format!("{scheme}://{authority}{dir}{normalized}")
    };

    if !allowed_update_url(&resolved) {
        return Err(UpdateError::verification(format!(
            "refusing resolved insecure asset URL: {resolved}"
        )));
    }
    Ok(resolved)
}

/// Infers a payload's container format from target key and URL path extension.
pub(crate) fn infer_payload_format(target_key: &str, url: &str) -> PayloadFormat {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let lower = path.to_ascii_lowercase();
    if target_key.ends_with("-zst") || lower.ends_with(".tar.zst") {
        PayloadFormat::TarZst
    } else if lower.ends_with(".appimage") {
        PayloadFormat::AppImage
    } else if lower.ends_with(".zip") {
        PayloadFormat::Zip
    } else if lower.ends_with(".exe")
        || lower.ends_with(".msi")
        || lower.ends_with(".dmg")
        || lower.ends_with(".pkg")
        || lower.ends_with(".deb")
        || lower.ends_with(".rpm")
    {
        PayloadFormat::Installer
    } else {
        PayloadFormat::RawBinary
    }
}

/// Compares two semantic version strings (`v`-prefixed allowed, numeric `major.minor.patch` plus
/// optional prerelease comparison per SemVer 2.0.0). Returns `None` if either string is not valid
/// numeric semver.
pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    let pa = parse_semver(a)?;
    let pb = parse_semver(b)?;
    let core = pa.0.cmp(&pb.0);
    if core != Ordering::Equal {
        return Some(core);
    }
    Some(match (pa.1, pb.1) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pre_a), Some(pre_b)) => compare_prerelease(pre_a, pre_b),
    })
}

fn parse_semver(raw: &str) -> Option<((u64, u64, u64), Option<&str>)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(((major, minor, patch), pre))
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}
