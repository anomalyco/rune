#![forbid(unsafe_code)]

//! Versioned manifest schema, bounds validation, canonical security policy, and content-addressed
//! hashing for fixture-backed static-first story preview bundles.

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

/// Builds a parse error message off the success path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Computes the canonical 64-character lowercase hex `blake3` digest of `bytes`.
pub fn content_hash(bytes: &[u8]) -> String {
    rune_core::blake3::hash(bytes).to_hex().as_str().to_owned()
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
    let mut out = String::with_capacity(raw.len().min(MAX_LEN));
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
    out.truncate(out.trim_end_matches('-').len());
    if out.is_empty() || is_windows_reserved_device_name(&out) {
        "item".to_owned()
    } else {
        out
    }
}

/// Sanitizes a file extension into lowercase ASCII alphanumerics (at most 12 chars).
pub fn sanitize_ext(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('.');
    let mut out: String = trimmed
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();
    out.make_ascii_lowercase();
    out
}

/// Returns `true` if `seg`'s stem before the first `.` is a reserved Windows device name
/// (`con`, `prn`, `aux`, `nul`, `com1`..=`com9`, `lpt1`..=`lpt9`).
pub fn is_windows_reserved_device_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    let bytes = stem.as_bytes();
    match bytes.len() {
        3 => ["con", "prn", "aux", "nul"]
            .iter()
            .any(|name| stem.eq_ignore_ascii_case(name)),
        4 => {
            matches!(bytes[3], b'1'..=b'9')
                && (bytes[..3].eq_ignore_ascii_case(b"com")
                    || bytes[..3].eq_ignore_ascii_case(b"lpt"))
        }
        _ => false,
    }
}

/// Validates a single relative path segment (rejects `.`, `..`, leading/trailing `.`, Windows
/// reserved device names, separators, whitespace, and non-ASCII/special characters).
pub fn is_safe_path_segment(seg: &str, allow_upper: bool) -> bool {
    if seg.is_empty()
        || seg.len() > MAX_ASSET_FILENAME_BYTES
        || seg.starts_with('.')
        || seg.ends_with('.')
        || seg.contains("..")
        || is_windows_reserved_device_name(seg)
    {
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
    is_safe_segments(rel, rel.len(), max_segments, true)
}

/// Rejects empty, over-long (`total_len`), absolute, trailing-slash, backslash, and `//` paths,
/// then checks at most `max_segments` segments (uppercase in the first only with `upper_first`).
fn is_safe_segments(rel: &str, total_len: usize, max_segments: usize, upper_first: bool) -> bool {
    if rel.is_empty()
        || total_len > MAX_ASSET_PATH_BYTES
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.contains('\\')
        || rel.contains("//")
    {
        return false;
    }
    let mut segments = rel.split('/').enumerate();
    segments.all(|(i, seg)| i < max_segments && is_safe_path_segment(seg, upper_first || i > 0))
}

/// Builds a content-addressed flat relative path under `assets/` from a `blake3` digest, slug,
/// and extension.
pub fn hashed_asset_rel_path(digest: &str, slug: &str, ext: &str) -> String {
    let prefix = hex_prefix(digest);
    let clean_slug = sanitize_slug(slug);
    let clean_ext = sanitize_ext(ext);
    if clean_ext.is_empty() {
        ["assets/", prefix.as_str(), "-", clean_slug.as_str()].concat()
    } else {
        ["assets/", prefix.as_str(), "-", clean_slug.as_str(), ".", clean_ext.as_str()].concat()
    }
}

/// Extracts a bounded lowercase hex prefix of length [`HASH_PREFIX_LEN`] from `digest`.
pub fn hex_prefix(digest: &str) -> String {
    let hex = digest.chars().filter(char::is_ascii_hexdigit);
    let mut prefix: String = hex.take(HASH_PREFIX_LEN).collect();
    prefix.make_ascii_lowercase();
    prefix.extend(std::iter::repeat_n('0', HASH_PREFIX_LEN - prefix.len()));
    prefix
}

/// Validates that `path` is a safe relative asset reference under `assets/`.
///
/// Supports flat lowercase hashed files (`assets/<hash>-<slug>.<ext>`) and bounded nested
/// content-addressed trees (`assets/<hash>-interactive/snippets/.../*.js`). Rejects path
/// traversal (`..`), backslashes, URL schemes, Windows drive letters, leading/trailing dots,
/// Windows reserved device names, whitespace, control characters, and excessive depth.
pub fn is_safe_relative_asset_path(path: &str) -> bool {
    // The leading content-addressed directory or file stays lowercase; nested segments may not.
    let rest = path.strip_prefix("assets/");
    rest.is_some_and(|rest| is_safe_segments(rest, path.len(), MAX_ASSET_DEPTH, false))
}

/// Builds the canonical CSP, iframe sandbox, referrer policy, and recommended HTTP isolation
/// headers for a preview bundle.
///
/// Snapshot frames inline their stylesheet under `style-src 'unsafe-inline'` so sandboxed
/// opaque iframes render reliably on both `file://` and HTTP(S) and preserve rich-text/syntax
/// `<span style="...">` highlights while keeping scripts completely disabled (`default-src 'none'`
/// and `sandbox=""`). Recommended HTTP headers use `frame-ancestors 'self'` so same-origin
/// embedded sandboxed snapshot frames are permitted to load.
pub fn canonical_security_policy(has_interactive: bool) -> SecurityPolicy {
    const FRAME: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'";
    const LIVE: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; font-src 'self'; frame-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'";
    const STATIC: &str = "default-src 'none'; style-src 'self'; img-src 'self'; font-src 'self'; frame-src 'self'; base-uri 'none'; form-action 'none'";
    let meta = if has_interactive { LIVE } else { STATIC };
    let page_header_csp = [meta, "; frame-ancestors 'none'"].concat();
    let frame_header_csp = [FRAME, "; frame-ancestors 'self'"].concat();
    let frame_csp = FRAME.to_owned();
    let meta_csp = meta.to_owned();
    let recommended_headers = [
        (
            "Content-Security-Policy (index.html)",
            page_header_csp.as_str(),
        ),
        (
            "Content-Security-Policy (assets/*-frame-*.html)",
            frame_header_csp.as_str(),
        ),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("Cross-Origin-Opener-Policy", "same-origin"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
        (
            "Permissions-Policy",
            "camera=(), microphone=(), geolocation=()",
        ),
        (
            "Cache-Control (assets/*)",
            "public, max-age=31536000, immutable",
        ),
        ("Cache-Control (index.html, manifest.json)", "no-cache"),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .into();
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
            other => Err(invalid(format_args!(
                "invalid theme '{other}'; expected 'dark' or 'light'"
            ))),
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
    /// Every role in declaration order with its stable wire name.
    const NAMES: [(Self, &'static str); 11] = [
        (Self::ChromeCss, "chrome_css"),
        (Self::HeadHtml, "head_html"),
        (Self::HeadCss, "head_css"),
        (Self::BaselineHtml, "baseline_html"),
        (Self::BaselineCss, "baseline_css"),
        (Self::StillImage, "still_image"),
        (Self::Font, "font"),
        (Self::InteractiveLoader, "interactive_loader"),
        (Self::InteractiveGlue, "interactive_glue"),
        (Self::InteractiveWasm, "interactive_wasm"),
        (Self::InteractiveSupport, "interactive_support"),
    ];

    pub fn as_str(self) -> &'static str {
        Self::NAMES[self as usize].1
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        Self::NAMES
            .iter()
            .find(|&&(_, name)| name == raw)
            .map(|&(role, _)| role)
            .ok_or_else(|| invalid(format_args!("unknown asset role '{raw}'")))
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
