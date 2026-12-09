#![forbid(unsafe_code)]

//! Versioned manifest schema, bounds validation, and content-addressed hashing for
//! fixture-backed static-first story preview bundles.

use std::collections::BTreeSet;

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

/// Maximum byte size accepted for any single bundled asset (64 MiB).
pub const MAX_SINGLE_ASSET_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum combined byte size accepted across all assets in one bundle (128 MiB).
pub const MAX_TOTAL_BUNDLE_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum byte length allowed for individual metadata string fields.
pub const MAX_TEXT_FIELD_BYTES: usize = 4096;

/// Maximum asset filename length after the `assets/` prefix.
pub const MAX_ASSET_FILENAME_BYTES: usize = 128;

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
    if out.is_empty() {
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

/// Builds a content-addressed relative path under `assets/` from a `blake3` digest, slug, and ext.
pub fn hashed_asset_rel_path(digest: &str, slug: &str, ext: &str) -> String {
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
    let clean_slug = sanitize_slug(slug);
    let clean_ext = sanitize_ext(ext);
    if clean_ext.is_empty() {
        format!("assets/{prefix}-{clean_slug}")
    } else {
        format!("assets/{prefix}-{clean_slug}.{clean_ext}")
    }
}

/// Validates that `path` is a flat, safe relative asset reference (`assets/<safe-filename>`).
///
/// Rejects path traversal (`..`), nested slashes, backslashes, URL schemes, Windows drive letters,
/// leading dots, whitespace, control characters, and query/fragment delimiters.
pub fn is_safe_relative_asset_path(path: &str) -> bool {
    let Some(name) = path.strip_prefix("assets/") else {
        return false;
    };
    if name.is_empty() || name.len() > MAX_ASSET_FILENAME_BYTES {
        return false;
    }
    if name.starts_with('.') || name.contains("..") {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'))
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

/// Deterministic scenario identity shared across baseline and head captures.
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

/// One step in the recorded scripted action sequence applied identically to baseline and head.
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
///
/// Static HTML export performs a visual handoff when an interactive canvas mounts; it is not
/// universal zero-CLS hydration. Unmeasured slots stay `None` rather than asserting zero shift.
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

impl PreviewManifest {
    /// Validates structural invariants, size bounds, digest formatting, and path safety.
    pub fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT_ID {
            return Err(format!(
                "unsupported preview manifest format {:?}; expected {:?}",
                self.format, FORMAT_ID
            ));
        }
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "unsupported preview manifest schema_version {}; expected {}",
                self.schema_version, SCHEMA_VERSION
            ));
        }
        check_non_empty_text("scenario.story", &self.scenario.story)?;
        check_non_empty_text("scenario.title", &self.scenario.title)?;
        check_opt_text("scenario.variant", self.scenario.variant.as_deref())?;
        check_non_empty_text("scenario.fixture_id", &self.scenario.fixture_id)?;
        check_non_empty_text("scenario.font_pack_id", &self.scenario.font_pack_id)?;
        check_non_empty_text("scenario.virtual_clock", &self.scenario.virtual_clock)?;
        check_opt_text(
            "scenario.git.baseline_rev",
            self.scenario.git.baseline_rev.as_deref(),
        )?;
        check_opt_text(
            "scenario.git.head_rev",
            self.scenario.git.head_rev.as_deref(),
        )?;
        check_opt_text(
            "scenario.git.baseline_ref",
            self.scenario.git.baseline_ref.as_deref(),
        )?;
        check_opt_text(
            "scenario.git.head_ref",
            self.scenario.git.head_ref.as_deref(),
        )?;
        if !(self.scenario.scale.is_finite()
            && self.scenario.scale > 0.0
            && self.scenario.scale <= 16.0)
        {
            return Err(format!(
                "scenario.scale must be finite and in (0, 16]; got {}",
                self.scenario.scale
            ));
        }
        if self.scenario.height_px == 0 {
            return Err("scenario.height_px must be greater than 0".to_owned());
        }
        if self.viewports.is_empty() || self.viewports.len() > MAX_VIEWPORTS {
            return Err(format!(
                "viewports length {} must be in 1..={MAX_VIEWPORTS}",
                self.viewports.len()
            ));
        }
        if self.viewport_widths.len() != self.viewports.len() {
            return Err("viewport_widths length must match viewports length".to_owned());
        }
        if self.actions.len() > MAX_ACTIONS {
            return Err(format!(
                "actions length {} exceeds maximum {MAX_ACTIONS}",
                self.actions.len()
            ));
        }
        for action in &self.actions {
            if !(action.t_secs.is_finite() && (0.0..=86_400.0).contains(&action.t_secs)) {
                return Err(format!(
                    "action {} has out-of-range timestamp {}",
                    action.index, action.t_secs
                ));
            }
            check_non_empty_text("action.kind", &action.kind)?;
            check_opt_text("action.target", action.target.as_deref())?;
            check_opt_text("action.detail", action.detail.as_deref())?;
        }
        if self.assets.len() > MAX_ASSETS {
            return Err(format!(
                "assets length {} exceeds maximum {MAX_ASSETS}",
                self.assets.len()
            ));
        }
        let mut asset_paths = BTreeSet::new();
        let mut total_bytes: u64 = 0;
        for asset in &self.assets {
            if !is_safe_relative_asset_path(&asset.path) {
                return Err(format!("unsafe relative asset path {:?}", asset.path));
            }
            if !asset_paths.insert(asset.path.as_str()) {
                return Err(format!("duplicate asset path {:?}", asset.path));
            }
            if !is_valid_blake3_hex(&asset.blake3) {
                return Err(format!(
                    "asset {:?} has invalid blake3 digest {:?}",
                    asset.path, asset.blake3
                ));
            }
            if asset.bytes > MAX_SINGLE_ASSET_BYTES {
                return Err(format!(
                    "asset {:?} size {} exceeds single-asset limit {MAX_SINGLE_ASSET_BYTES}",
                    asset.path, asset.bytes
                ));
            }
            total_bytes = total_bytes
                .checked_add(asset.bytes)
                .ok_or_else(|| "total asset byte count overflowed u64".to_owned())?;
            if total_bytes > MAX_TOTAL_BUNDLE_BYTES {
                return Err(format!(
                    "total bundle asset size {total_bytes} exceeds limit {MAX_TOTAL_BUNDLE_BYTES}"
                ));
            }
            check_non_empty_text("asset.media_type", &asset.media_type)?;
        }

        require_asset(&asset_paths, "chrome_css", &self.chrome_css)?;
        let mut prev_w = 0u32;
        for (idx, vp) in self.viewports.iter().enumerate() {
            if vp.width_px == 0 || vp.height_px == 0 {
                return Err(format!(
                    "viewport {idx} must have non-zero width and height"
                ));
            }
            if vp.width_px <= prev_w {
                return Err(format!(
                    "viewports must be strictly ascending and unique; saw {} after {prev_w}",
                    vp.width_px
                ));
            }
            if self.viewport_widths[idx] != vp.width_px {
                return Err(format!(
                    "viewport_widths[{idx}] ({}) does not match viewports[{idx}].width_px ({})",
                    self.viewport_widths[idx], vp.width_px
                ));
            }
            prev_w = vp.width_px;
            require_asset(&asset_paths, "viewport.head_html", &vp.head_html)?;
            require_asset(&asset_paths, "viewport.head_css", &vp.head_css)?;
            if let Some(p) = vp.head_still.as_deref() {
                require_asset(&asset_paths, "viewport.head_still", p)?;
            }
            if let Some(p) = vp.baseline_html.as_deref() {
                require_asset(&asset_paths, "viewport.baseline_html", p)?;
            }
            if let Some(p) = vp.baseline_css.as_deref() {
                require_asset(&asset_paths, "viewport.baseline_css", p)?;
            }
            if let Some(p) = vp.baseline_still.as_deref() {
                require_asset(&asset_paths, "viewport.baseline_still", p)?;
            }
        }

        for m in &self.handoff {
            if m.viewport_width_px == 0 {
                return Err("handoff measurement viewport_width_px must be > 0".to_owned());
            }
            check_non_empty_text("handoff.font_pack_id", &m.font_pack_id)?;
            check_bounded_text("handoff.note", &m.note)?;
            check_opt_non_neg_finite("handoff.visual_displacement_px", m.visual_displacement_px)?;
            check_opt_non_neg_finite("handoff.browser_cls", m.browser_cls)?;
            check_opt_non_neg_finite("handoff.first_present_ms", m.first_present_ms)?;
        }

        if self.capabilities.requires_network {
            return Err("preview bundles must not require network access".to_owned());
        }
        if self.capabilities.requires_credentials {
            return Err("preview bundles must not require live credentials".to_owned());
        }
        if self.capabilities.baseline_comparison != self.diff.has_baseline {
            return Err("capabilities.baseline_comparison must match diff.has_baseline".to_owned());
        }
        if self.capabilities.interactive_available != self.interactive.is_some() {
            return Err(
                "capabilities.interactive_available must match presence of interactive spec"
                    .to_owned(),
            );
        }
        if let Some(spec) = &self.interactive {
            require_asset(&asset_paths, "interactive.entry_js", &spec.entry_js)?;
            require_asset(&asset_paths, "interactive.wasm_asset", &spec.wasm_asset)?;
            require_asset(&asset_paths, "interactive.loader_js", &spec.loader_js)?;
            if spec.total_bytes > MAX_TOTAL_BUNDLE_BYTES {
                return Err(format!(
                    "interactive.total_bytes {} exceeds limit {MAX_TOTAL_BUNDLE_BYTES}",
                    spec.total_bytes
                ));
            }
            if spec.requires_jspi != self.capabilities.requires_jspi {
                return Err(
                    "capabilities.requires_jspi must match interactive.requires_jspi".to_owned(),
                );
            }
            check_non_empty_text("interactive.mount_id", &spec.mount_id)?;
            if !spec
                .mount_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(format!("unsafe interactive.mount_id {:?}", spec.mount_id));
            }
        }
        for note in &self.notes {
            check_bounded_text("notes[]", note)?;
        }
        Ok(())
    }
}

fn require_asset(known: &BTreeSet<&str>, field: &str, path: &str) -> Result<(), String> {
    if !is_safe_relative_asset_path(path) {
        return Err(format!("{field} has unsafe relative asset path {path:?}"));
    }
    if !known.contains(path) {
        return Err(format!("{field} references missing asset {path:?}"));
    }
    Ok(())
}

fn check_non_empty_text(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    check_bounded_text(field, value)
}

fn check_bounded_text(field: &str, value: &str) -> Result<(), String> {
    if value.len() > MAX_TEXT_FIELD_BYTES {
        return Err(format!(
            "{field} length {} exceeds limit {MAX_TEXT_FIELD_BYTES}",
            value.len()
        ));
    }
    if value.contains('\0') {
        return Err(format!("{field} must not contain NUL bytes"));
    }
    Ok(())
}

fn check_opt_text(field: &str, value: Option<&str>) -> Result<(), String> {
    if let Some(v) = value {
        check_bounded_text(field, v)?;
    }
    Ok(())
}

fn check_opt_non_neg_finite(field: &str, value: Option<f64>) -> Result<(), String> {
    if let Some(v) = value
        && !(v.is_finite() && v >= 0.0)
    {
        return Err(format!("{field} must be finite and >= 0; got {v}"));
    }
    Ok(())
}
