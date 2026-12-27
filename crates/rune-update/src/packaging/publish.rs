//! Host-agnostic release publisher for `schema: 1` `rune-update` manifests.
//!
//! Enforces safe publish ordering:
//! 1. Validates the local manifest and hashes every referenced artifact (plus any extra installer
//!    files) against the manifest's declared `size` and `sha256`.
//! 2. Fetches the currently published manifest (if present) and refuses identity mismatches, older
//!    versions, older sequences, or overwriting the same sequence with different bytes. Returns
//!    idempotently when the live manifest already matches byte-for-byte.
//! 3. Probes every remote artifact before uploading and refuses to replace an existing versioned
//!    file whose size or checksum differs. Matching artifacts are skipped so interrupted publishes
//!    resume cleanly.
//! 4. Uploads missing artifacts via a caller-supplied [`Uploader`] (such as [`CommandUploader`],
//!    which inherits credentials strictly from the environment), verifies each uploaded artifact's
//!    public size (and optional checksum header or full SHA-256), and uploads the manifest last.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use rune_base64::STANDARD;
use rune_json::Node;

use crate::feed::{MAX_MANIFEST_BYTES, compare_semver, resolve_asset_url};
use crate::model::{Checksum, UpdateError};
use crate::packaging::manifest::sha256_reader;
use crate::transport::{HttpRequest, Transport};

const ARTIFACT_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const MANIFEST_CACHE_CONTROL: &str = "no-cache, must-revalidate";

/// How remote artifacts are verified for immutability and post-upload integrity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VerifyMode {
    /// Checks `Content-Range` (via `Range: bytes=0-0`) or `Content-Length`, plus
    /// `x-amz-checksum-sha256` (single-part base64) or `x-checksum-sha256` (hex) when exposed.
    #[default]
    Size,
    /// Streams the full remote artifact body and verifies both exact byte length and SHA-256.
    Sha256,
}

/// Metadata passed to [`Uploader::upload`] for a single artifact or the final manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadItem<'a> {
    pub local_path: &'a Path,
    pub remote_key: &'a str,
    pub content_type: &'a str,
    pub cache_control: &'a str,
    pub size: u64,
    pub sha256_hex: &'a str,
}

/// Host-agnostic upload sink (S3, R2, GCS, CDN, or custom script).
pub trait Uploader {
    fn upload(&mut self, item: &UploadItem<'_>) -> Result<(), UpdateError>;
}

/// [`Uploader`] that invokes an external command directly (no shell), passing credentials strictly
/// through the inherited process environment.
///
/// Appends four positional arguments (`<local-path> <remote-key> <content-type> <cache-control>`)
/// after `args`, and also sets `RUNE_UPDATE_LOCAL_PATH`, `RUNE_UPDATE_REMOTE_KEY`,
/// `RUNE_UPDATE_CONTENT_TYPE`, `RUNE_UPDATE_CACHE_CONTROL`, `RUNE_UPDATE_SIZE`, and
/// `RUNE_UPDATE_SHA256`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandUploader {
    pub program: String,
    pub args: Vec<String>,
}

impl Uploader for CommandUploader {
    fn upload(&mut self, item: &UploadItem<'_>) -> Result<(), UpdateError> {
        let status = Command::new(&self.program)
            .args(&self.args)
            .arg(item.local_path)
            .arg(item.remote_key)
            .arg(item.content_type)
            .arg(item.cache_control)
            .env("RUNE_UPDATE_LOCAL_PATH", item.local_path)
            .env("RUNE_UPDATE_REMOTE_KEY", item.remote_key)
            .env("RUNE_UPDATE_CONTENT_TYPE", item.content_type)
            .env("RUNE_UPDATE_CACHE_CONTROL", item.cache_control)
            .env("RUNE_UPDATE_SIZE", item.size.to_string())
            .env("RUNE_UPDATE_SHA256", item.sha256_hex)
            .status()
            .map_err(|e| {
                UpdateError::io(format!(
                    "spawning upload command '{}' for '{}': {e}",
                    self.program, item.remote_key
                ))
            })?;
        if !status.success() {
            return Err(UpdateError::io(format!(
                "upload command '{}' failed for '{}' with status {status}",
                self.program, item.remote_key
            )));
        }
        Ok(())
    }
}

/// Inputs to [`publish_release`].
#[derive(Clone, Debug)]
pub struct PublishRequest {
    pub manifest_path: PathBuf,
    pub manifest_url: String,
    pub manifest_key: String,
    pub artifacts_dir: Option<PathBuf>,
    /// Explicit `(remote_key_or_url, local_path)` mappings for manifest assets or extra installers.
    pub files: Vec<(String, PathBuf)>,
    pub verify: VerifyMode,
    pub dry_run: bool,
}

/// Summary returned by [`publish_release`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishReport {
    pub already_published: bool,
    pub uploaded: Vec<String>,
    pub skipped_existing: Vec<String>,
    pub manifest_uploaded: bool,
}

struct ParsedManifest {
    app: String,
    artifact: String,
    channel: String,
    sequence: u64,
    version: String,
    assets: Vec<ManifestAsset>,
}

struct ManifestAsset {
    raw_url: String,
    size: u64,
    sha256_hex: Option<String>,
}

struct PlannedArtifact {
    remote_key: String,
    public_url: String,
    local_path: PathBuf,
    size: u64,
    sha256_bytes: [u8; 32],
    sha256_hex: String,
    content_type: &'static str,
}

enum RemoteState {
    Missing,
    Matches,
    Mismatch(String),
}

/// Publishes a signed `schema: 1` release by uploading and verifying all artifacts before
/// switching the manifest.
pub fn publish_release(
    req: &PublishRequest,
    transport: &dyn Transport,
    uploader: &mut dyn Uploader,
) -> Result<PublishReport, UpdateError> {
    if req.manifest_url.trim().is_empty() {
        return Err(UpdateError::format("manifest_url must not be empty"));
    }
    if req.manifest_key.trim().is_empty() {
        return Err(UpdateError::format("manifest_key must not be empty"));
    }

    let manifest_bytes = read_bounded_file(&req.manifest_path, MAX_MANIFEST_BYTES)?;
    let manifest_text = std::str::from_utf8(&manifest_bytes)
        .map_err(|e| UpdateError::format(format!("manifest is not valid UTF-8: {e}")))?;
    let new_manifest = parse_manifest(manifest_text)?;
    let manifest_sum = crate::packaging::manifest::sha256_checksum(&manifest_bytes);
    let manifest_sha_hex = manifest_sum.to_hex();

    let planned = plan_artifacts(req, &new_manifest)?;

    // 1. Check currently published manifest for identity, idempotency, and monotonicity.
    if let Some(live_bytes) = fetch_live_manifest(transport, &req.manifest_url)? {
        if live_bytes == manifest_bytes {
            return Ok(PublishReport {
                already_published: true,
                ..PublishReport::default()
            });
        }
        let live_text = std::str::from_utf8(&live_bytes).map_err(|e| {
            UpdateError::format(format!("published manifest is not valid UTF-8: {e}"))
        })?;
        let live = parse_manifest(live_text)?;
        check_monotonic(&live, &new_manifest)?;
    }

    // 2. Probe all remote artifacts up front so any immutability conflict fails before uploading.
    let mut to_upload = Vec::new();
    let mut report = PublishReport::default();
    for item in &planned {
        match probe_remote(transport, item, req.verify)? {
            RemoteState::Missing => to_upload.push(item),
            RemoteState::Matches => report.skipped_existing.push(item.remote_key.clone()),
            RemoteState::Mismatch(reason) => {
                return Err(UpdateError::verification(format!(
                    "refusing to replace existing artifact '{}' ({}): {reason}",
                    item.remote_key, item.public_url
                )));
            }
        }
    }

    if req.dry_run {
        return Ok(report);
    }

    // 3. Upload every missing artifact and verify its public size/hash before touching the manifest.
    for item in to_upload {
        uploader.upload(&UploadItem {
            local_path: &item.local_path,
            remote_key: &item.remote_key,
            content_type: item.content_type,
            cache_control: ARTIFACT_CACHE_CONTROL,
            size: item.size,
            sha256_hex: &item.sha256_hex,
        })?;
        match probe_remote(transport, item, req.verify)? {
            RemoteState::Matches => report.uploaded.push(item.remote_key.clone()),
            RemoteState::Missing => {
                return Err(UpdateError::verification(format!(
                    "uploaded artifact '{}' is not yet reachable at {} (HTTP 404)",
                    item.remote_key, item.public_url
                )));
            }
            RemoteState::Mismatch(reason) => {
                return Err(UpdateError::verification(format!(
                    "uploaded artifact '{}' failed verification at {}: {reason}",
                    item.remote_key, item.public_url
                )));
            }
        }
    }

    // 4. Upload the manifest last.
    uploader.upload(&UploadItem {
        local_path: &req.manifest_path,
        remote_key: &req.manifest_key,
        content_type: "application/json",
        cache_control: MANIFEST_CACHE_CONTROL,
        size: manifest_bytes.len() as u64,
        sha256_hex: &manifest_sha_hex,
    })?;
    report.manifest_uploaded = true;
    Ok(report)
}

fn read_bounded_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, UpdateError> {
    let file = File::open(path)
        .map_err(|e| UpdateError::io(format!("opening manifest '{}': {e}", path.display())))?;
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| UpdateError::io(format!("reading manifest '{}': {e}", path.display())))?;
    if buf.len() > max_bytes {
        return Err(UpdateError::format(format!(
            "manifest '{}' exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    Ok(buf)
}

fn req_str(node: Node<'_>, key: &str) -> Result<String, UpdateError> {
    node.get(key)
        .and_then(Node::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| UpdateError::format(format!("manifest missing non-empty '{key}'")))
}

fn parse_asset(node: Node<'_>, label: &str) -> Result<ManifestAsset, UpdateError> {
    let raw_url = req_str(node, "url")?;
    let size = node
        .get("size")
        .and_then(Node::as_u64)
        .filter(|&s| s > 0)
        .ok_or_else(|| UpdateError::format(format!("{label} missing non-zero 'size'")))?;
    let sha256_hex = match node.get("sha256").and_then(Node::as_str) {
        Some(hex) => Some(Checksum::from_hex_sha256(hex)?.to_hex()),
        None => None,
    };
    Ok(ManifestAsset {
        raw_url,
        size,
        sha256_hex,
    })
}

fn parse_manifest(text: &str) -> Result<ParsedManifest, UpdateError> {
    let doc = rune_json::parse(text)
        .map_err(|e| UpdateError::format(format!("malformed manifest JSON: {e}")))?;
    let root = doc.root();
    if root.get("schema").and_then(Node::as_u64) != Some(1) {
        return Err(UpdateError::format(
            "publish only supports schema: 1 manifests",
        ));
    }
    let app = req_str(root, "app")?;
    let artifact = req_str(root, "artifact")?;
    let channel = req_str(root, "channel")?;
    let sequence = root
        .get("sequence")
        .and_then(Node::as_u64)
        .ok_or_else(|| UpdateError::format("manifest missing 'sequence'"))?;
    let rel = root
        .get("release")
        .ok_or_else(|| UpdateError::format("manifest missing 'release'"))?;
    let version = req_str(rel, "version")?;
    let targets = rel
        .get("targets")
        .and_then(Node::iter_object)
        .ok_or_else(|| UpdateError::format("manifest missing 'release.targets' object"))?;
    let mut assets = Vec::new();
    for (key, target) in targets {
        assets.push(parse_asset(target, key)?);
        if let Some(patches) = target.get("patches").and_then(Node::iter_array) {
            for patch in patches {
                assets.push(parse_asset(patch, key)?);
            }
        }
    }
    if assets.is_empty() {
        return Err(UpdateError::format(
            "manifest must contain at least one target",
        ));
    }
    Ok(ParsedManifest {
        app,
        artifact,
        channel,
        sequence,
        version,
        assets,
    })
}

fn check_monotonic(live: &ParsedManifest, next: &ParsedManifest) -> Result<(), UpdateError> {
    if live.app != next.app || live.artifact != next.artifact || live.channel != next.channel {
        return Err(UpdateError::verification(format!(
            "manifest identity mismatch: published {}/{}/{}, candidate {}/{}/{}",
            live.app, live.artifact, live.channel, next.app, next.artifact, next.channel
        )));
    }
    if next.sequence < live.sequence {
        return Err(UpdateError::verification(format!(
            "refusing to publish older sequence {} (published is {})",
            next.sequence, live.sequence
        )));
    }
    if next.sequence == live.sequence {
        return Err(UpdateError::verification(format!(
            "refusing to overwrite published sequence {} with different manifest contents",
            next.sequence
        )));
    }
    if compare_semver(&next.version, &live.version) == Some(Ordering::Less) {
        return Err(UpdateError::verification(format!(
            "refusing to publish older version '{}' (published is '{}')",
            next.version, live.version
        )));
    }
    Ok(())
}

fn fetch_live_manifest(
    transport: &dyn Transport,
    url: &str,
) -> Result<Option<Vec<u8>>, UpdateError> {
    let mut resp = transport.get(&HttpRequest {
        url: url.to_owned(),
        headers: Vec::new(),
        timeout: None,
    })?;
    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status != 200 {
        return Err(UpdateError::io(format!(
            "fetching published manifest {url} returned HTTP {}",
            resp.status
        )));
    }
    let mut buf = Vec::new();
    (&mut resp.body)
        .take((MAX_MANIFEST_BYTES as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| UpdateError::io(format!("reading published manifest {url}: {e}")))?;
    if buf.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::format(format!(
            "published manifest {url} exceeds {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    Ok(Some(buf))
}

fn remote_key_from_url(raw_url: &str, public_url: &str) -> String {
    let clean = raw_url.split(['?', '#']).next().unwrap_or(raw_url);
    if !clean.contains("://") && !clean.starts_with('/') {
        return clean.trim_start_matches("./").to_owned();
    }
    let pub_clean = public_url.split(['?', '#']).next().unwrap_or(public_url);
    if let Some((_, rest)) = pub_clean.split_once("://")
        && let Some((_, path)) = rest.split_once('/')
    {
        return path.trim_start_matches('/').to_owned();
    }
    clean.trim_start_matches('/').to_owned()
}

fn file_name_of(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

fn content_type_for(key: &str) -> &'static str {
    let lower = key.to_ascii_lowercase();
    if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".zst") {
        "application/zstd"
    } else if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".dmg") {
        "application/x-apple-diskimage"
    } else if lower.ends_with(".exe") || lower.ends_with(".msi") {
        "application/vnd.microsoft.portable-executable"
    } else {
        "application/octet-stream"
    }
}

fn hash_local_file(path: &Path) -> Result<(u64, [u8; 32], String), UpdateError> {
    let mut file = File::open(path)
        .map_err(|e| UpdateError::io(format!("opening artifact '{}': {e}", path.display())))?;
    let (size, sum) = sha256_reader(&mut file)?;
    let bytes = match sum {
        Checksum::Sha256(b) => b,
        Checksum::Sha512(_) => {
            return Err(UpdateError::format("unexpected SHA-512 from sha256_reader"));
        }
    };
    Ok((size, bytes, sum.to_hex()))
}

fn plan_artifacts(
    req: &PublishRequest,
    manifest: &ParsedManifest,
) -> Result<Vec<PlannedArtifact>, UpdateError> {
    let mut used_explicit: HashSet<usize> = HashSet::new();
    let mut by_key: BTreeMap<String, PlannedArtifact> = BTreeMap::new();

    for asset in &manifest.assets {
        let public_url = resolve_asset_url(&req.manifest_url, &asset.raw_url, true)?;
        let remote_key = remote_key_from_url(&asset.raw_url, &public_url);
        let fname = file_name_of(&remote_key);
        let local_path = if let Some((idx, (_, path))) = req.files.iter().enumerate().find(|(_, (k, _))| {
            k == &remote_key || k == &asset.raw_url || k == fname
        }) {
            used_explicit.insert(idx);
            path.clone()
        } else if let Some(dir) = &req.artifacts_dir {
            let rel = dir.join(&remote_key);
            if rel.is_file() {
                rel
            } else {
                let flat = dir.join(fname);
                if flat.is_file() {
                    flat
                } else {
                    return Err(UpdateError::io(format!(
                        "local artifact for '{}' not found under '{}'",
                        asset.raw_url,
                        dir.display()
                    )));
                }
            }
        } else {
            return Err(UpdateError::io(format!(
                "no local file mapped for manifest asset '{}' (pass --artifacts-dir or --file)",
                asset.raw_url
            )));
        };

        let (size, sha256_bytes, sha256_hex) = hash_local_file(&local_path)?;
        if size != asset.size {
            return Err(UpdateError::verification(format!(
                "local file '{}' is {size} bytes, manifest expects {} for '{}'",
                local_path.display(),
                asset.size,
                asset.raw_url
            )));
        }
        if let Some(ref expected_hex) = asset.sha256_hex
            && &sha256_hex != expected_hex
        {
            return Err(UpdateError::verification(format!(
                "local file '{}' sha256 {sha256_hex} does not match manifest {expected_hex}",
                local_path.display()
            )));
        }
        insert_planned(
            &mut by_key,
            PlannedArtifact {
                content_type: content_type_for(&remote_key),
                remote_key,
                public_url,
                local_path,
                size,
                sha256_bytes,
                sha256_hex,
            },
        )?;
    }

    for (idx, (key, path)) in req.files.iter().enumerate() {
        if used_explicit.contains(&idx) {
            continue;
        }
        let remote_key = key.trim_start_matches("./").trim_start_matches('/').to_owned();
        let public_url = resolve_asset_url(&req.manifest_url, &remote_key, true)?;
        let (size, sha256_bytes, sha256_hex) = hash_local_file(path)?;
        insert_planned(
            &mut by_key,
            PlannedArtifact {
                content_type: content_type_for(&remote_key),
                remote_key,
                public_url,
                local_path: path.clone(),
                size,
                sha256_bytes,
                sha256_hex,
            },
        )?;
    }

    Ok(by_key.into_values().collect())
}

fn insert_planned(
    map: &mut BTreeMap<String, PlannedArtifact>,
    item: PlannedArtifact,
) -> Result<(), UpdateError> {
    if let Some(prev) = map.get(&item.remote_key) {
        if prev.size != item.size || prev.sha256_bytes != item.sha256_bytes {
            return Err(UpdateError::verification(format!(
                "conflicting local files mapped to remote key '{}'",
                item.remote_key
            )));
        }
        return Ok(());
    }
    map.insert(item.remote_key.clone(), item);
    Ok(())
}

fn probe_remote(
    transport: &dyn Transport,
    item: &PlannedArtifact,
    mode: VerifyMode,
) -> Result<RemoteState, UpdateError> {
    let headers = match mode {
        VerifyMode::Size => vec![("Range".to_owned(), "bytes=0-0".to_owned())],
        VerifyMode::Sha256 => Vec::new(),
    };
    let mut resp = transport.get(&HttpRequest {
        url: item.public_url.clone(),
        headers,
        timeout: None,
    })?;
    if resp.status == 404 {
        return Ok(RemoteState::Missing);
    }
    match mode {
        VerifyMode::Size => {
            let remote_size = match resp.status {
                206 => {
                    let cr = resp.header("content-range").ok_or_else(|| {
                        UpdateError::verification(format!(
                            "HTTP 206 from {} missing Content-Range header",
                            item.public_url
                        ))
                    })?;
                    let total = cr.rsplit('/').next().unwrap_or("").trim();
                    total.parse::<u64>().map_err(|_| {
                        UpdateError::verification(format!(
                            "unparseable Content-Range '{cr}' from {}",
                            item.public_url
                        ))
                    })?
                }
                200 => {
                    let cl = resp.header("content-length").ok_or_else(|| {
                        UpdateError::verification(format!(
                            "HTTP 200 from {} missing Content-Length header",
                            item.public_url
                        ))
                    })?;
                    cl.trim().parse::<u64>().map_err(|_| {
                        UpdateError::verification(format!(
                            "unparseable Content-Length '{cl}' from {}",
                            item.public_url
                        ))
                    })?
                }
                other => {
                    return Err(UpdateError::io(format!(
                        "probing {} returned HTTP {other}",
                        item.public_url
                    )));
                }
            };
            if remote_size != item.size {
                return Ok(RemoteState::Mismatch(format!(
                    "size {remote_size} != expected {}",
                    item.size
                )));
            }
            if let Some(amz) = resp.header("x-amz-checksum-sha256").map(str::trim)
                && !amz.is_empty()
                && !amz.contains('-')
            {
                let decoded = STANDARD.decode(amz).map_err(|_| {
                    UpdateError::verification(format!(
                        "invalid x-amz-checksum-sha256 header from {}",
                        item.public_url
                    ))
                })?;
                if decoded.as_slice() != item.sha256_bytes.as_slice() {
                    return Ok(RemoteState::Mismatch(
                        "x-amz-checksum-sha256 mismatch".to_owned(),
                    ));
                }
            }
            if let Some(hex) = resp.header("x-checksum-sha256").map(str::trim)
                && !hex.is_empty()
                && !hex.eq_ignore_ascii_case(&item.sha256_hex)
            {
                return Ok(RemoteState::Mismatch(
                    "x-checksum-sha256 mismatch".to_owned(),
                ));
            }
            Ok(RemoteState::Matches)
        }
        VerifyMode::Sha256 => {
            if resp.status != 200 {
                return Err(UpdateError::io(format!(
                    "downloading {} for sha256 verification returned HTTP {}",
                    item.public_url, resp.status
                )));
            }
            let (got_size, got_sum) = sha256_reader(&mut resp.body)?;
            if got_size != item.size {
                return Ok(RemoteState::Mismatch(format!(
                    "size {got_size} != expected {}",
                    item.size
                )));
            }
            let got_hex = got_sum.to_hex();
            if got_hex != item.sha256_hex {
                return Ok(RemoteState::Mismatch(format!(
                    "sha256 {got_hex} != expected {}",
                    item.sha256_hex
                )));
            }
            Ok(RemoteState::Matches)
        }
    }
}

#[cfg(test)]
#[path = "publish_tests.rs"]
mod tests;
