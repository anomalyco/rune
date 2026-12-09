#![forbid(unsafe_code)]

//! Versioned manifest schema, bounds validation, canonical security policy, and content-addressed
//! hashing for fixture-backed static-first story preview bundles.
//!
//! Shared across `rune` and `rune-cli` via `#[path]`: must remain free of `crate::` imports
//! (use only `std`, `blake3`, and `super::`).

/// Current preview bundle manifest schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Canonical format identifier stored in `manifest.json`.
pub const FORMAT_ID: &str = "rune.story.preview.bundle";

/// Minimum browser versions implementing both `WebAssembly.Suspending` and
/// `WebAssembly.promising` (MDN browser-compat-data 8.1.12).
pub const JSPI_MIN_BROWSERS: &str = "Chrome/Edge 137+, Firefox 153+, Safari/iOS 27+";

/// Defensive byte cap when reading `manifest.json` from disk.
pub const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

/// Maximum viewport widths stored in a single preview bundle (exceeds the 6-width limit of
/// single-sheet `@media` folding by exporting one isolated static frame per viewport width).
pub const MAX_VIEWPORTS: usize = 16;

/// Maximum content-addressed asset entries tracked in one preview bundle.
pub const MAX_ASSETS: usize = 256;

/// Maximum scripted action trace entries recorded in one preview bundle.
pub const MAX_ACTIONS: usize = 512;

/// Maximum sample text diff lines kept per viewport.
pub const MAX_SAMPLE_CHANGES: usize = 12;

/// Maximum informational notes attached to a manifest.
pub const MAX_NOTES: usize = 64;

/// Maximum recommended HTTP header entries recorded in `security.recommended_headers`.
pub const MAX_RECOMMENDED_HEADERS: usize = 32;

/// Maximum byte size accepted for any single bundled asset (64 MiB).
pub const MAX_SINGLE_ASSET_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum combined byte size accepted across all assets in one bundle (128 MiB).
pub const MAX_TOTAL_BUNDLE_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum byte length allowed for individual metadata string fields.
pub const MAX_TEXT_FIELD_BYTES: usize = 4096;

/// Maximum byte length allowed for any single path segment under `assets/`.
pub const MAX_ASSET_FILENAME_BYTES: usize = 128;

/// Maximum total byte length allowed for any relative asset path (`assets/...`).
pub const MAX_ASSET_PATH_BYTES: usize = 256;

/// Maximum path segment depth beneath `assets/` (supports `wasm-bindgen` `snippets/` trees).
pub const MAX_ASSET_DEPTH: usize = 12;

/// Soft warning threshold for on-demand interactive payload size (2 MiB).
///
/// Standalone story builds should stay small so reviewers do not wait on a multi-megabyte full
/// application download just to inspect one changed interaction.
pub const RECOMMENDED_INTERACTIVE_WARN_BYTES: u64 = 2 * 1024 * 1024;

/// Number of leading hex characters from the 256-bit `blake3` digest used in asset filenames.
pub const HASH_PREFIX_LEN: usize = 16;

/// Computes the canonical 64-character lowercase hex `blake3` digest of `bytes`.
pub fn content_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Returns `true` when `digest` is a 64-character lowercase ASCII hexadecimal string.
pub fn is_valid_blake3_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Converts arbitrary user/story text into a bounded lowercase ASCII kebab-case slug.
pub fn sanitize_slug(raw: &str) -> String {
    const MAX_LEN: usize = 48;
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in raw.chars() {
        if out.len() >= MAX_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() || is_windows_reserved_device_name(&out) {
        "item".to_owned()
    } else {
        out
    }
}

/// Sanitizes a file extension into lowercase ASCII alphanumerics (at most 12 chars).
pub fn sanitize_ext(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('.');
    let mut out = String::new();
    for ch in trimmed.chars() {
        if out.len() >= 12 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// Returns `true` if `seg`'s stem before the first `.` is a reserved Windows device name
/// (`con`, `prn`, `aux`, `nul`, `com1`..=`com9`, `lpt1`..=`lpt9`).
pub fn is_windows_reserved_device_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    let lower = stem.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// Validates a single relative path segment (rejects `.`, `..`, leading/trailing `.`, Windows
/// reserved device names, separators, whitespace, and non-ASCII/special characters).
pub fn is_safe_path_segment(seg: &str, allow_upper: bool) -> bool {
    if seg.is_empty() || seg.len() > MAX_ASSET_FILENAME_BYTES {
        return false;
    }
    if seg.starts_with('.') || seg.ends_with('.') || seg.contains("..") {
        return false;
    }
    if is_windows_reserved_device_name(seg) {
        return false;
    }
    seg.bytes().all(|b| {
        b.is_ascii_lowercase()
            || (allow_upper && b.is_ascii_uppercase())
            || b.is_ascii_digit()
            || matches!(b, b'-' | b'_' | b'.')
    })
}

/// Validates a normalized POSIX relative subpath (such as `snippets/rune-abc/bridge.js`)
/// beneath a content-addressed directory under `assets/`.
pub fn is_safe_relative_subpath(rel: &str, max_segments: usize) -> bool {
    if rel.is_empty()
        || rel.len() > MAX_ASSET_PATH_BYTES
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.contains('\\')
        || rel.contains("//")
    {
        return false;
    }
    let mut count = 0usize;
    for seg in rel.split('/') {
        count += 1;
        if count > max_segments || !is_safe_path_segment(seg, true) {
            return false;
        }
    }
    count > 0
}

/// Builds a content-addressed flat relative path under `assets/` from a `blake3` digest, slug,
/// and extension.
pub fn hashed_asset_rel_path(digest: &str, slug: &str, ext: &str) -> String {
    let prefix = hex_prefix(digest);
    let clean_slug = sanitize_slug(slug);
    let clean_ext = sanitize_ext(ext);
    if clean_ext.is_empty() {
        format!("assets/{prefix}-{clean_slug}")
    } else {
        format!("assets/{prefix}-{clean_slug}.{clean_ext}")
    }
}

/// Extracts a bounded lowercase hex prefix of length [`HASH_PREFIX_LEN`] from `digest`.
pub fn hex_prefix(digest: &str) -> String {
    let mut prefix = String::with_capacity(HASH_PREFIX_LEN);
    for ch in digest.chars() {
        if prefix.len() >= HASH_PREFIX_LEN {
            break;
        }
        if ch.is_ascii_hexdigit() {
            prefix.push(ch.to_ascii_lowercase());
        }
    }
    while prefix.len() < HASH_PREFIX_LEN {
        prefix.push('0');
    }
    prefix
}

/// Validates that `path` is a safe relative asset reference under `assets/`.
///
/// Supports flat lowercase hashed files (`assets/<hash>-<slug>.<ext>`) and bounded nested
/// content-addressed trees (`assets/<hash>-interactive/snippets/.../*.js`). Rejects path
/// traversal (`..`), backslashes, URL schemes, Windows drive letters, leading/trailing dots,
/// Windows reserved device names, whitespace, control characters, and excessive depth.
pub fn is_safe_relative_asset_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("assets/") else {
        return false;
    };
    if rest.is_empty()
        || path.len() > MAX_ASSET_PATH_BYTES
        || rest.starts_with('/')
        || rest.ends_with('/')
        || rest.contains('\\')
        || rest.contains("//")
    {
        return false;
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.is_empty() || segments.len() > MAX_ASSET_DEPTH {
        return false;
    }
    if !is_safe_path_segment(segments[0], false) {
        return false;
    }
    segments[1..]
        .iter()
        .all(|seg| is_safe_path_segment(seg, true))
}

/// Builds the canonical CSP, iframe sandbox, referrer policy, and recommended HTTP isolation
/// headers for a preview bundle.
///
/// Snapshot frames inline their stylesheet under `style-src 'unsafe-inline'` so sandboxed
/// opaque iframes render reliably on both `file://` and HTTP(S) and preserve rich-text/syntax
/// `<span style="...">` highlights while keeping scripts completely disabled (`default-src 'none'`
/// + `sandbox=""`). Recommended HTTP headers use `frame-ancestors 'self'` so same-origin
/// embedded sandboxed snapshot frames are permitted to load.
pub fn canonical_security_policy(has_interactive: bool) -> SecurityPolicy {
    let frame_csp =
        "default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'"
            .to_owned();
    let meta_csp = if has_interactive {
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; font-src 'self'; frame-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'"
            .to_owned()
    } else {
        "default-src 'none'; style-src 'self'; img-src 'self'; font-src 'self'; frame-src 'self'; base-uri 'none'; form-action 'none'"
            .to_owned()
    };
    let page_header_csp = format!("{meta_csp}; frame-ancestors 'none'");
    let frame_header_csp = format!("{frame_csp}; frame-ancestors 'self'");
    let recommended_headers = vec![
        (
            "Content-Security-Policy (index.html)".to_owned(),
            page_header_csp,
        ),
        (
            "Content-Security-Policy (assets/*-frame-*.html)".to_owned(),
            frame_header_csp,
        ),
        ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        (
            "Cross-Origin-Opener-Policy".to_owned(),
            "same-origin".to_owned(),
        ),
        (
            "Cross-Origin-Resource-Policy".to_owned(),
            "same-origin".to_owned(),
        ),
        (
            "Permissions-Policy".to_owned(),
            "camera=(), microphone=(), geolocation=()".to_owned(),
        ),
        (
            "Cache-Control (assets/*)".to_owned(),
            "public, max-age=31536000, immutable".to_owned(),
        ),
        (
            "Cache-Control (index.html, manifest.json)".to_owned(),
            "no-cache".to_owned(),
        ),
    ];
    SecurityPolicy {
        meta_csp,
        frame_csp,
        iframe_sandbox: String::new(),
        referrer_policy: "no-referrer".to_owned(),
        recommended_headers,
        origin_isolation_note: "Host shared PR preview bundles on a dedicated sandbox origin separate from application cookies, storage, and API credentials. Static snapshots render exclusively inside opaque sandboxed iframes (sandbox=\"\") with scripts and external network requests blocked. Apply the scoped Content-Security-Policy headers separately: index.html uses frame-ancestors 'none' (and style-src 'self' when static-only), while assets/*-frame-*.html uses style-src 'unsafe-inline' and frame-ancestors 'self' so embedded snapshot frames render their inlined stylesheet.".to_owned(),
    }
}

/// Color theme recorded for a deterministic story capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewTheme {
    Dark,
    Light,
}

impl PreviewTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            other => Err(format!(
                "invalid theme '{other}'; expected 'dark' or 'light'"
            )),
        }
    }
}

/// Logical role of a content-addressed asset inside `assets/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetRole {
    ChromeCss,
    HeadHtml,
    HeadCss,
    BaselineHtml,
    BaselineCss,
    StillImage,
    Font,
    InteractiveLoader,
    InteractiveGlue,
    InteractiveWasm,
    InteractiveSupport,
}

impl AssetRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChromeCss => "chrome_css",
            Self::HeadHtml => "head_html",
            Self::HeadCss => "head_css",
            Self::BaselineHtml => "baseline_html",
            Self::BaselineCss => "baseline_css",
            Self::StillImage => "still_image",
            Self::Font => "font",
            Self::InteractiveLoader => "interactive_loader",
            Self::InteractiveGlue => "interactive_glue",
            Self::InteractiveWasm => "interactive_wasm",
            Self::InteractiveSupport => "interactive_support",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "chrome_css" => Ok(Self::ChromeCss),
            "head_html" => Ok(Self::HeadHtml),
            "head_css" => Ok(Self::HeadCss),
            "baseline_html" => Ok(Self::BaselineHtml),
            "baseline_css" => Ok(Self::BaselineCss),
            "still_image" => Ok(Self::StillImage),
            "font" => Ok(Self::Font),
            "interactive_loader" => Ok(Self::InteractiveLoader),
            "interactive_glue" => Ok(Self::InteractiveGlue),
            "interactive_wasm" => Ok(Self::InteractiveWasm),
            "interactive_support" => Ok(Self::InteractiveSupport),
            other => Err(format!("unknown asset role '{other}'")),
        }
    }

    /// Returns `true` when this asset is downloaded only after the reviewer clicks
    /// "Try interactive" rather than during the initial static comparison view.
    pub fn is_on_demand_interactive(self) -> bool {
        matches!(
            self,
            Self::InteractiveGlue | Self::InteractiveWasm | Self::InteractiveSupport
        )
    }
}

/// Content-addressed asset entry stored under `assets/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashedAsset {
    pub path: String,
    pub blake3: String,
    pub bytes: u64,
    pub media_type: String,
    pub role: AssetRole,
}

/// Git metadata comparing baseline and head revisions (informational only; no network required).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitMetadata {
    pub baseline_rev: Option<String>,
    pub head_rev: Option<String>,
    pub baseline_ref: Option<String>,
    pub head_ref: Option<String>,
}

/// Deterministic scenario identity declared for baseline and head captures.
#[derive(Debug, Clone, PartialEq)]
pub struct ScenarioMetadata {
    pub story: String,
    pub title: String,
    pub variant: Option<String>,
    pub fixture_id: String,
    pub font_pack_id: String,
    pub seed: u64,
    pub virtual_clock: String,
    pub theme: PreviewTheme,
    pub scale: f32,
    pub height_px: u32,
    pub git: GitMetadata,
}

/// One step in a declared scripted action sequence attached to the bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionStep {
    pub index: usize,
    pub t_secs: f64,
    pub kind: String,
    pub target: Option<String>,
    pub detail: Option<String>,
}

/// Content-addressed static snapshot assets for a single logical viewport width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportAssets {
    pub width_px: u32,
    pub height_px: u32,
    pub head_html: String,
    pub head_css: String,
    pub head_still: Option<String>,
    pub baseline_html: Option<String>,
    pub baseline_css: Option<String>,
    pub baseline_still: Option<String>,
    pub head_nodes: usize,
    pub baseline_nodes: Option<usize>,
    pub omitted_input_nodes: usize,
    pub omitted_secure_nodes: usize,
}

/// Per-viewport static diff statistics between baseline and head captures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportDiffStats {
    pub width_px: u32,
    pub head_nodes: usize,
    pub baseline_nodes: usize,
    pub node_delta: i64,
    pub head_html_bytes: u64,
    pub baseline_html_bytes: u64,
    pub html_byte_delta: i64,
    pub head_css_bytes: u64,
    pub baseline_css_bytes: u64,
    pub css_byte_delta: i64,
    pub html_identical: bool,
    pub css_identical: bool,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub text_added: usize,
    pub text_removed: usize,
    pub sample_changes: Vec<String>,
}

/// Bundle-wide diff and transfer-size summary separating static cold load from interactive size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleDiffSummary {
    pub has_baseline: bool,
    pub identical_viewports: usize,
    pub changed_viewports: usize,
    pub reused_asset_count: usize,
    pub reused_asset_bytes: u64,
    pub static_transfer_bytes: u64,
    pub interactive_transfer_bytes: u64,
    pub viewports: Vec<ViewportDiffStats>,
}

/// Optional measured visual handoff metrics scoped to one `(story, viewport, font_pack)` tuple.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffMeasurement {
    pub viewport_width_px: u32,
    pub font_pack_id: String,
    pub visual_displacement_px: Option<f64>,
    pub browser_cls: Option<f64>,
    pub first_present_ms: Option<f64>,
    pub note: String,
}

/// Explicit capability flags describing what a reviewer's browser needs for this bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilitiesSpec {
    pub static_no_js: bool,
    pub baseline_comparison: bool,
    pub interactive_available: bool,
    pub requires_network: bool,
    pub requires_credentials: bool,
    pub requires_jspi: bool,
    pub requires_webgpu: bool,
    pub supports_webgl2: bool,
    pub multi_window: bool,
    pub jspi_min_browsers: String,
}

/// Optional standalone interactive story build loaded strictly on explicit reviewer activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveSpec {
    pub entry_js: String,
    pub wasm_asset: String,
    pub loader_js: String,
    pub total_bytes: u64,
    pub requires_jspi: bool,
    pub requires_webgpu: bool,
    pub supports_webgl2: bool,
    pub oversized_warning: bool,
    pub mount_id: String,
}

/// CSP, iframe sandbox, referrer policy, and recommended isolation headers for shared previews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityPolicy {
    pub meta_csp: String,
    pub frame_csp: String,
    pub iframe_sandbox: String,
    pub referrer_policy: String,
    pub recommended_headers: Vec<(String, String)>,
    pub origin_isolation_note: String,
}

/// Top-level versioned manifest (`manifest.json`) for a story preview bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewManifest {
    pub format: String,
    pub schema_version: u32,
    pub scenario: ScenarioMetadata,
    pub viewport_widths: Vec<u32>,
    pub viewports: Vec<ViewportAssets>,
    pub actions: Vec<ActionStep>,
    pub diff: BundleDiffSummary,
    pub handoff: Vec<HandoffMeasurement>,
    pub capabilities: CapabilitiesSpec,
    pub interactive: Option<InteractiveSpec>,
    pub security: SecurityPolicy,
    pub chrome_css: String,
    pub assets: Vec<HashedAsset>,
    pub notes: Vec<String>,
}
