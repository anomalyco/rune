//! dotLottie (`.lottie` ZIP v1/v2) archive reader, manifest parser, format sniffing, and
//! embedded/external Bodymovin image asset resolution.

use std::sync::Arc;

use serde_json::Value;

use super::limits::{LottieAnimation, LottieError, LottieLimits};
use super::lower::parse_lottie_slice_with_resolver;
use super::parse::{
    field_array, field_f64, field_i64, field_obj, field_str, parse_bounded_json,
};
use super::zip::{ZipEntries, read_zip_archive, validate_relative_path};

/// Strict resource limits enforced when unpacking `.lottie` (dotLottie ZIP) archives and
/// resolving embedded or inline image assets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DotLottieLimits {
    /// Limits applied when parsing and lowering each animation JSON document.
    pub lottie: LottieLimits,
    /// Maximum raw compressed `.lottie` archive byte length (default `16 MiB`).
    pub max_archive_bytes: usize,
    /// Maximum total entries permitted in a `.lottie` ZIP central directory (default `256`).
    pub max_entries: usize,
    /// Maximum decompressed size of any single ZIP entry (default `8 MiB`).
    pub max_entry_bytes: usize,
    /// Maximum cumulative decompressed bytes across all entries in a `.lottie` archive
    /// (default `32 MiB`).
    pub max_total_decompressed_bytes: usize,
    /// Maximum allowed `decompressed / compressed` inflation ratio for entries larger than 1 KiB
    /// (default `100`, guarding against ZIP bombs). Set to `0` to disable ratio checks.
    pub max_compression_ratio: usize,
    /// Maximum decompressed byte length of `manifest.json` (default `256 KiB`).
    pub max_manifest_bytes: usize,
    /// Maximum raster image assets extracted or resolved per animation (default `128`).
    pub max_image_assets: usize,
    /// Maximum decoded byte length of any single inline base64 or archive image asset
    /// (default `8 MiB`).
    pub max_image_bytes: usize,
}

impl Default for DotLottieLimits {
    fn default() -> Self {
        Self {
            lottie: LottieLimits::default(),
            max_archive_bytes: 16 * 1024 * 1024,
            max_entries: 256,
            max_entry_bytes: 8 * 1024 * 1024,
            max_total_decompressed_bytes: 32 * 1024 * 1024,
            max_compression_ratio: 100,
            max_manifest_bytes: 256 * 1024,
            max_image_assets: 128,
            max_image_bytes: 8 * 1024 * 1024,
        }
    }
}

/// dotLottie archive specification version detected from `manifest.json` and archive layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DotLottieVersion {
    /// dotLottie v1 (`animations/<id>.json`, `images/`).
    V1,
    /// dotLottie v2 (`a/<id>.json`, `i/`, `initial`, `themes`, `stateMachines`).
    V2,
}

/// Per-animation metadata entry from a dotLottie `manifest.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct DotLottieAnimationInfo {
    /// Unique animation identifier inside the archive.
    pub id: String,
    /// Optional human-readable title or name.
    pub name: Option<String>,
    /// Optional authored playback speed multiplier.
    pub speed: Option<f64>,
    /// Optional authored loop flag.
    pub loop_animation: Option<bool>,
    /// Optional playback direction (`1` forward, `-1` reverse).
    pub direction: Option<i8>,
    /// Optional dotLottie v2 initial theme id.
    pub initial_theme: Option<String>,
    /// Optional dotLottie v2 theme ids compatible with this animation.
    pub themes: Vec<String>,
}

/// Parsed `manifest.json` from a `.lottie` (dotLottie v1 or v2) archive.
#[derive(Clone, Debug, PartialEq)]
pub struct DotLottieManifest {
    /// Detected dotLottie format version.
    pub version: DotLottieVersion,
    /// Optional authoring tool string (`generator`).
    pub generator: Option<String>,
    /// Optional author string (`author`).
    pub author: Option<String>,
    /// Optional dotLottie v2 `initial.animation` id.
    pub initial_animation: Option<String>,
    /// Optional dotLottie v2 `initial.stateMachine` id.
    pub initial_state_machine: Option<String>,
    /// Animations declared in the archive, in manifest order.
    pub animations: Vec<DotLottieAnimationInfo>,
    /// Optional dotLottie v2 theme ids listed in the manifest.
    pub themes: Vec<String>,
    /// Optional dotLottie v2 state machine ids listed in the manifest.
    pub state_machines: Vec<String>,
}

impl DotLottieManifest {
    /// Default animation identifier: dotLottie v2's `initial.animation` (when present in
    /// `animations`), otherwise the first entry in `animations`.
    pub fn default_animation_id(&self) -> Option<&str> {
        if let Some(init) = self.initial_animation.as_deref()
            && self.animations.iter().any(|a| a.id == init)
        {
            return Some(init);
        }
        self.animations.first().map(|a| a.id.as_str())
    }

    /// Looks up a manifest animation entry by exact id.
    pub fn animation(&self, id: &str) -> Option<&DotLottieAnimationInfo> {
        self.animations.iter().find(|a| a.id == id)
    }
}

/// Raster image asset declared in a Lottie composition's `assets[]` table, along with its
/// resolved bytes when embedded (`data:` base64 or `.lottie` archive) or supplied by an external
/// asset resolver callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LottieImageAsset {
    /// Asset identifier (`id`) referenced by image layers (`refId`).
    pub id: String,
    /// Authored pixel width (`w`), or `0` if omitted.
    pub width: u32,
    /// Authored pixel height (`h`), or `0` if omitted.
    pub height: u32,
    /// Asset directory prefix (`u`), empty for inline data URIs.
    pub dir: String,
    /// Asset file name or `data:` URI (`p`).
    pub path: String,
    /// Whether the asset was marked embedded (`e == 1`) or uses a `data:` URI.
    pub embedded: bool,
    /// Detected MIME type when decoded from an inline `data:` URI (for example `"image/png"`).
    pub mime: Option<String>,
    /// Resolved raw encoded image bytes (PNG, JPEG, WebP, SVG, etc.), ready for `ImageCache`.
    pub bytes: Option<Arc<[u8]>>,
}

impl LottieImageAsset {
    /// Safe archive- or base-relative path (`u + p`) for non-inline assets.
    ///
    /// Returns `None` for inline `data:` URIs or any path containing traversal (`..`), absolute
    /// prefixes, backslashes, drive colons, or control characters.
    pub fn relative_path(&self) -> Option<String> {
        if self
            .path
            .trim()
            .as_bytes()
            .get(..5)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"))
        {
            return None;
        }
        let dir = self.dir.trim().trim_start_matches("./");
        let file = self.path.trim().trim_start_matches("./");
        let joined = if dir.is_empty() {
            file.to_owned()
        } else if dir.ends_with('/') {
            [dir, file].concat()
        } else {
            [dir, "/", file].concat()
        };
        validate_relative_path(&joined).ok()
    }

    /// Whether raw encoded image bytes have been resolved for this asset.
    #[inline]
    pub fn is_resolved(&self) -> bool {
        self.bytes.is_some()
    }
}

/// Returns `true` when `bytes` starts with a ZIP archive signature (`PK\x03\x04` or `PK\x05\x06`),
/// identifying a `.lottie` (dotLottie) container rather than plain Bodymovin JSON.
#[inline]
pub fn is_dotlottie_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06")
}

/// Validates a manifest animation identifier as a safe single path segment.
fn validate_animation_id(id: &str) -> Result<&str, LottieError> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f)
    {
        return Err(LottieError::ArchivePathTraversal(format!(
            "unsafe animation id in .lottie archive: {id:?}"
        )));
    }
    Ok(trimmed)
}

/// An unpacked, validated `.lottie` (dotLottie v1 or v2) ZIP archive.
///
/// Supports inspecting `manifest.json`, listing animation ids, loading the default or any
/// selected animation by id, and extracting embedded image assets under strict [`DotLottieLimits`].
#[derive(Clone, Debug)]
pub struct DotLottieArchive {
    manifest: DotLottieManifest,
    entries: ZipEntries,
    limits: DotLottieLimits,
}

impl DotLottieArchive {
    /// Opens and validates a `.lottie` archive with default [`DotLottieLimits`].
    pub fn open(bytes: &[u8]) -> Result<Self, LottieError> {
        Self::open_with_limits(bytes, &DotLottieLimits::default())
    }

    /// Opens and validates a `.lottie` archive with explicit [`DotLottieLimits`].
    pub fn open_with_limits(bytes: &[u8], limits: &DotLottieLimits) -> Result<Self, LottieError> {
        let entries = read_zip_archive(bytes, limits)?;
        let manifest_bytes = entries
            .files
            .get("manifest.json")
            .ok_or_else(|| LottieError::InvalidManifest("missing manifest.json in .lottie archive".into()))?;
        if manifest_bytes.len() > limits.max_manifest_bytes {
            return Err(LottieError::ArchiveSizeLimitExceeded {
                bytes: manifest_bytes.len(),
                max: limits.max_manifest_bytes,
            });
        }
        let manifest = parse_manifest(manifest_bytes, &entries, limits)?;
        Ok(Self {
            manifest,
            entries,
            limits: *limits,
        })
    }

    /// Parsed dotLottie manifest.
    #[inline]
    pub fn manifest(&self) -> &DotLottieManifest {
        &self.manifest
    }

    /// Detected dotLottie specification version (`V1` or `V2`).
    #[inline]
    pub const fn version(&self) -> DotLottieVersion {
        self.manifest.version
    }

    /// Animation identifiers declared in `manifest.json`, in manifest order.
    pub fn animation_ids(&self) -> Vec<&str> {
        self.manifest.animations.iter().map(|a| a.id.as_str()).collect()
    }

    /// Default animation identifier (`initial.animation` in v2, or first animation in `animations`).
    #[inline]
    pub fn default_animation_id(&self) -> Option<&str> {
        self.manifest.default_animation_id()
    }

    /// Total decompressed bytes retained by this unpacked archive.
    #[inline]
    pub const fn total_decompressed_bytes(&self) -> usize {
        self.entries.total_decompressed_bytes
    }

    /// Normalized relative paths of all file entries in the archive, in central-directory order.
    #[inline]
    pub fn entry_names(&self) -> &[String] {
        &self.entries.order
    }

    /// Returns the raw UTF-8 JSON bytes for animation `id`.
    pub fn animation_json(&self, id: &str) -> Result<&[u8], LottieError> {
        let clean_id = validate_animation_id(id)?;
        let dirs = match self.manifest.version {
            DotLottieVersion::V2 => ["a/", "animations/"],
            DotLottieVersion::V1 => ["animations/", "a/"],
        };
        // One buffer for both candidates, sized for the longer directory.
        let mut path = String::with_capacity("animations/".len() + clean_id.len() + ".json".len());
        for dir in dirs {
            path.clear();
            path.extend([dir, clean_id, ".json"]);
            if let Some(data) = self.entries.files.get(&path) {
                return Ok(data);
            }
        }
        Err(LottieError::AnimationNotFound(clean_id.to_owned()))
    }

    /// Lists normalized paths of embedded image entries (`i/` or `images/`) in the archive.
    pub fn image_paths(&self) -> Vec<&str> {
        self.entries
            .order
            .iter()
            .filter(|p| p.starts_with("i/") || p.starts_with("images/"))
            .map(String::as_str)
            .collect()
    }

    /// Looks up raw bytes for an embedded image entry by relative path or filename.
    ///
    /// Rejects path traversal (`..`, absolute paths, backslashes, colons, control chars).
    pub fn image_bytes(&self, path: &str) -> Result<Option<Arc<[u8]>>, LottieError> {
        let clean = validate_relative_path(path)?;
        if let Some(bytes) = self.entries.files.get(&clean) {
            return Ok(Some(Arc::clone(bytes)));
        }
        let file_name = clean.rsplit('/').next().unwrap_or(&clean);
        let prefixes = match self.manifest.version {
            DotLottieVersion::V2 => ["i/", "images/"],
            DotLottieVersion::V1 => ["images/", "i/"],
        };
        let mut candidate = String::with_capacity("images/".len() + file_name.len());
        for prefix in prefixes {
            candidate.clear();
            candidate.extend([prefix, file_name]);
            if let Some(bytes) = self.entries.files.get(&candidate) {
                return Ok(Some(Arc::clone(bytes)));
            }
        }
        Ok(None)
    }

    /// Parses and lowers the archive's default animation using the archive's [`LottieLimits`].
    pub fn load_default(&self) -> Result<LottieAnimation, LottieError> {
        self.load_default_with_limits(&self.limits.lottie)
    }

    /// Parses and lowers the archive's default animation with explicit [`LottieLimits`].
    pub fn load_default_with_limits(
        &self,
        limits: &LottieLimits,
    ) -> Result<LottieAnimation, LottieError> {
        let id = self
            .default_animation_id()
            .ok_or_else(|| LottieError::InvalidManifest("manifest declares no animations".into()))?;
        self.load_animation_with_limits(id, limits)
    }

    /// Parses and lowers animation `id` using the archive's [`LottieLimits`].
    pub fn load_animation(&self, id: &str) -> Result<LottieAnimation, LottieError> {
        self.load_animation_with_limits(id, &self.limits.lottie)
    }

    /// Parses and lowers animation `id` with explicit [`LottieLimits`].
    pub fn load_animation_with_limits(
        &self,
        id: &str,
        limits: &LottieLimits,
    ) -> Result<LottieAnimation, LottieError> {
        self.load_animation_with_resolver(id, limits, |_| None)
    }

    /// Parses and lowers animation `id`, resolving embedded images from the archive first and
    /// falling back to `resolver` for any remaining external image assets.
    pub fn load_animation_with_resolver<F>(
        &self,
        id: &str,
        limits: &LottieLimits,
        mut resolver: F,
    ) -> Result<LottieAnimation, LottieError>
    where
        F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>>,
    {
        let json_bytes = self.animation_json(id)?;
        let max_assets = self.limits.max_image_assets;
        let max_img_bytes = self.limits.max_image_bytes;
        let max_total_img_bytes = self.limits.max_total_decompressed_bytes;
        parse_lottie_slice_with_resolver(
            json_bytes,
            limits,
            max_assets,
            max_img_bytes,
            max_total_img_bytes,
            |asset| {
                if let Some(rel) = asset.relative_path()
                    && let Ok(Some(bytes)) = self.image_bytes(&rel)
                {
                    return Some(bytes);
                }
                if !asset.path.is_empty()
                    && !asset
                        .path
                        .trim()
                        .as_bytes()
                        .get(..5)
                        .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"))
                    && let Ok(Some(bytes)) = self.image_bytes(&asset.path)
                {
                    return Some(bytes);
                }
                resolver(asset)
            },
        )
    }
}

fn parse_manifest(
    bytes: &[u8],
    entries: &ZipEntries,
    limits: &DotLottieLimits,
) -> Result<DotLottieManifest, LottieError> {
    let manifest_limits = LottieLimits {
        max_bytes: limits.max_manifest_bytes,
        max_json_depth: 32,
        max_json_values: 32_768,
        ..limits.lottie
    };
    let clean_bytes = strip_utf8_bom(bytes);
    let val = parse_bounded_json(clean_bytes, &manifest_limits)
        .map_err(|e| LottieError::InvalidManifest(e.to_string()))?;
    let root = val
        .as_object()
        .ok_or_else(|| LottieError::InvalidManifest("manifest.json root must be an object".into()))?;

    let raw_animations = field_array(root, "animations")
        .ok_or_else(|| LottieError::InvalidManifest("manifest.json missing `animations` array".into()))?;
    if raw_animations.is_empty() {
        return Err(LottieError::InvalidManifest(
            "manifest.json `animations` array is empty".into(),
        ));
    }
    if raw_animations.len() > limits.max_entries {
        return Err(LottieError::ArchiveEntryLimitExceeded {
            count: raw_animations.len(),
            max: limits.max_entries,
        });
    }

    let mut animations = Vec::with_capacity(raw_animations.len());
    for entry in raw_animations {
        let obj = entry
            .as_object()
            .ok_or_else(|| LottieError::InvalidManifest("animation entry must be an object".into()))?;
        let raw_id = field_str(obj, "id")
            .ok_or_else(|| LottieError::InvalidManifest("animation entry missing string `id`".into()))?;
        let id = validate_animation_id(raw_id)?.to_owned();
        if animations.iter().any(|a: &DotLottieAnimationInfo| a.id == id) {
            return Err(LottieError::InvalidManifest(format!(
                "duplicate animation id in manifest.json: {id}"
            )));
        }
        let name = field_str(obj, "name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let speed = field_f64(obj, "speed").filter(|s| s.is_finite() && *s > 0.0);
        let loop_animation = obj.get("loop").map(|v| match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_i64().is_some_and(|i| i != 0),
            _ => false,
        });
        let direction = field_i64(obj, "direction").and_then(|d| match d {
            1 => Some(1i8),
            -1 => Some(-1i8),
            _ => None,
        });
        let initial_theme = field_str(obj, "initialTheme")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut themes = Vec::new();
        if let Some(arr) = field_array(obj, "themes") {
            for t in arr {
                if let Some(s) = t.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    themes.push(s.to_owned());
                }
            }
        }
        animations.push(DotLottieAnimationInfo {
            id,
            name,
            speed,
            loop_animation,
            direction,
            initial_theme,
            themes,
        });
    }

    let initial_obj = field_obj(root, "initial");
    let initial_animation = initial_obj
        .and_then(|o| field_str(o, "animation"))
        .map(validate_animation_id)
        .transpose()?
        .map(str::to_owned);
    let initial_state_machine = initial_obj
        .and_then(|o| field_str(o, "stateMachine"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let themes = parse_id_list(root.get("themes"));
    let state_machines = parse_id_list(root.get("stateMachines"));

    let version_is_v2 = match root.get("version") {
        Some(Value::String(s)) => s.trim().starts_with('2'),
        Some(Value::Number(n)) => n.as_u64() == Some(2) || n.as_f64().is_some_and(|v| v >= 2.0),
        _ => false,
    };
    let layout_is_v2 = entries.order.iter().any(|p| p.starts_with("a/"));
    let version = if version_is_v2 || initial_obj.is_some() || layout_is_v2 {
        DotLottieVersion::V2
    } else {
        DotLottieVersion::V1
    };

    let generator = field_str(root, "generator")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let author = field_str(root, "author")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok(DotLottieManifest {
        version,
        generator,
        author,
        initial_animation,
        initial_state_machine,
        animations,
        themes,
        state_machines,
    })
}

fn parse_id_list(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    // At most one id per entry, and entries are almost always valid ids.
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            out.push(s.to_owned());
        } else if let Some(id) = item
            .as_object()
            .and_then(|o| field_str(o, "id"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(id.to_owned());
        }
    }
    out
}

/// Strips a leading UTF-8 BOM (`0xEF 0xBB 0xBF`) if present.
#[inline]
pub(super) fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes)
}

/// Decodes a `data:image/<type>;base64,<payload>` URI under `max_bytes`.
///
/// Returns:
/// - `Ok(Some((mime, bytes)))` for a valid supported image data URI within `max_bytes`
/// - `Ok(None)` for non-`data:` strings or unsupported/non-base64 MIME types
/// - `Err(LottieError::ImageAssetLimitExceeded)` when the decoded payload exceeds `max_bytes`
pub(super) fn decode_data_uri_image(
    uri: &str,
    max_bytes: usize,
) -> Result<Option<(String, Arc<[u8]>)>, LottieError> {
    let trimmed = uri.trim();
    if !trimmed.as_bytes().get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"data:")) {
        return Ok(None);
    }
    let rest = &trimmed[5..];
    let Some((header, payload)) = rest.split_once(',') else {
        return Ok(None);
    };
    const SUPPORTED_MIMES: [&str; 9] = [
        "image/png",
        "image/jpeg",
        "image/jpg",
        "image/webp",
        "image/gif",
        "image/bmp",
        "image/avif",
        "image/jxl",
        "image/svg+xml",
    ];
    let mut parts = header.split(';');
    let raw_mime = parts.next().unwrap_or("").trim();
    let Some(mime) = SUPPORTED_MIMES.into_iter().find(|&m| raw_mime.eq_ignore_ascii_case(m)) else {
        return Ok(None);
    };
    if !parts.any(|p| p.trim().eq_ignore_ascii_case("base64")) {
        return Ok(None);
    }
    let decoded = decode_base64_bounded(payload, max_bytes)?;
    Ok(decoded.map(|bytes| (mime.to_owned(), Arc::from(bytes))))
}

/// Bounded RFC 4648 standard base64 decoder (ignores ASCII whitespace, rejects invalid chars).
fn decode_base64_bounded(input: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, LottieError> {
    let mut non_ws = 0usize;
    for &b in input.as_bytes() {
        if !b.is_ascii_whitespace() {
            non_ws += 1;
        }
    }
    if non_ws == 0 {
        return Ok(Some(Vec::new()));
    }
    if !non_ws.is_multiple_of(4) {
        return Ok(None);
    }
    let upper_bound = (non_ws / 4).saturating_mul(3);
    if upper_bound > max_bytes.saturating_add(2) {
        return Err(LottieError::ImageAssetLimitExceeded { max: max_bytes });
    }

    let mut out = Vec::with_capacity(upper_bound.min(max_bytes));
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut seen_pad = false;

    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        quad[qlen] = b;
        qlen += 1;
        if qlen < 4 {
            continue;
        }
        qlen = 0;
        if seen_pad {
            return Ok(None);
        }
        let Some(v0) = b64_val(quad[0]) else { return Ok(None) };
        let Some(v1) = b64_val(quad[1]) else { return Ok(None) };
        let pad2 = quad[2] == b'=';
        let pad3 = quad[3] == b'=';
        if pad2 && !pad3 {
            return Ok(None);
        }
        let add = if pad2 { 1 } else if pad3 { 2 } else { 3 };
        if out.len().saturating_add(add) > max_bytes {
            return Err(LottieError::ImageAssetLimitExceeded { max: max_bytes });
        }
        out.push((v0 << 2) | (v1 >> 4));
        if pad2 {
            seen_pad = true;
            continue;
        }
        let Some(v2) = b64_val(quad[2]) else { return Ok(None) };
        out.push((v1 << 4) | (v2 >> 2));
        if pad3 {
            seen_pad = true;
            continue;
        }
        let Some(v3) = b64_val(quad[3]) else { return Ok(None) };
        out.push((v2 << 6) | v3);
    }

    Ok(Some(out))
}

#[inline]
fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

impl LottieAnimation {
    /// Returns `true` when `bytes` starts with a ZIP signature (`.lottie` archive).
    #[inline]
    pub fn is_dotlottie_bytes(bytes: &[u8]) -> bool {
        is_dotlottie_bytes(bytes)
    }

    /// Loads either a plain Bodymovin `.json` file or a `.lottie` (dotLottie v1/v2) ZIP archive
    /// by sniffing `bytes`, using default [`DotLottieLimits`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, LottieError> {
        Self::from_bytes_with_limits(bytes, &DotLottieLimits::default())
    }

    /// Loads either `.json` or `.lottie` bytes with explicit [`DotLottieLimits`].
    pub fn from_bytes_with_limits(
        bytes: &[u8],
        limits: &DotLottieLimits,
    ) -> Result<Self, LottieError> {
        Self::from_bytes_with_resolver(bytes, limits, None, |_| None)
    }

    /// Loads either `.json` or `.lottie` bytes with an optional dotLottie `animation_id` and an
    /// external image asset resolver callback.
    pub fn from_bytes_with_resolver<F>(
        bytes: &[u8],
        limits: &DotLottieLimits,
        animation_id: Option<&str>,
        resolver: F,
    ) -> Result<Self, LottieError>
    where
        F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>>,
    {
        if is_dotlottie_bytes(bytes) {
            let archive = DotLottieArchive::open_with_limits(bytes, limits)?;
            let id = match animation_id {
                Some(id) => id,
                None => archive
                    .default_animation_id()
                    .ok_or_else(|| LottieError::InvalidManifest("manifest declares no animations".into()))?,
            };
            archive.load_animation_with_resolver(id, &limits.lottie, resolver)
        } else {
            if let Some(id) = animation_id {
                return Err(LottieError::AnimationNotFound(format!(
                    "animation id `{id}` requested, but input is a plain Lottie JSON document"
                )));
            }
            parse_lottie_slice_with_resolver(
                bytes,
                &limits.lottie,
                limits.max_image_assets,
                limits.max_image_bytes,
                limits.max_total_decompressed_bytes,
                resolver,
            )
        }
    }

    /// Parses a `.lottie` (dotLottie v1/v2) archive and loads its default animation with default
    /// [`DotLottieLimits`].
    pub fn from_dotlottie(bytes: &[u8]) -> Result<Self, LottieError> {
        Self::from_dotlottie_with_limits(bytes, &DotLottieLimits::default())
    }

    /// Parses a `.lottie` archive and loads its default animation with explicit [`DotLottieLimits`].
    pub fn from_dotlottie_with_limits(
        bytes: &[u8],
        limits: &DotLottieLimits,
    ) -> Result<Self, LottieError> {
        DotLottieArchive::open_with_limits(bytes, limits)?.load_default()
    }

    /// Parses a `.lottie` archive and loads animation `id` with default [`DotLottieLimits`].
    pub fn from_dotlottie_id(bytes: &[u8], id: &str) -> Result<Self, LottieError> {
        Self::from_dotlottie_id_with_limits(bytes, id, &DotLottieLimits::default())
    }

    /// Parses a `.lottie` archive and loads animation `id` with explicit [`DotLottieLimits`].
    pub fn from_dotlottie_id_with_limits(
        bytes: &[u8],
        id: &str,
        limits: &DotLottieLimits,
    ) -> Result<Self, LottieError> {
        DotLottieArchive::open_with_limits(bytes, limits)?.load_animation(id)
    }

    /// Parses Bodymovin / Lottie JSON bytes while resolving external image assets via `resolver`.
    pub fn from_json_with_resolver<F>(
        bytes: &[u8],
        limits: &LottieLimits,
        resolver: F,
    ) -> Result<Self, LottieError>
    where
        F: FnMut(&LottieImageAsset) -> Option<Arc<[u8]>>,
    {
        let defaults = DotLottieLimits::default();
        parse_lottie_slice_with_resolver(
            bytes,
            limits,
            defaults.max_image_assets,
            defaults.max_image_bytes,
            defaults.max_total_decompressed_bytes,
            resolver,
        )
    }
}
