#![forbid(unsafe_code)]

//! Fixture-backed, static-first story preview bundles (`rune preview --story <name>`).
//!
//! Captures a single-window story across one or more logical viewport widths without a GPU,
//! emits one isolated static frame per viewport width (preserving wide-only elements and
//! supporting more than six widths without changing single-sheet `@media` folding), stores all
//! assets content-addressed by `blake3` digest under `assets/`, renders a comparison page usable
//! with JavaScript disabled, and optionally attaches a standalone story WASM artifact tree loaded
//! strictly on explicit reviewer activation.
//!
//! Zero runtime overhead in normal apps: none of these types live inside `App`, `Runtime`, or the
//! per-frame hot path.

use std::collections::BTreeMap;
use std::path::Path;

pub use rune_preview::bundle::{
    InteractiveInput, NamedBytes, PreviewBuildInput, RenderedBundle, ViewportInput, build_bundle,
    load_manifest, parse_action_script_json, verify_bundle_assets, write_bundle,
};
pub use rune_preview::diff::{
    ViewportDiffInput, compute_viewport_diff, count_html_elements, extract_visible_text_tokens,
    split_exported_html, strip_script_tags,
};
pub use rune_preview::fs_safe::ByteBudget;
pub use rune_preview::manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, FORMAT_ID, GitMetadata,
    HandoffMeasurement, HashedAsset, InteractiveSpec, JSPI_MIN_BROWSERS, MAX_ACTIONS,
    MAX_ASSET_DEPTH, MAX_ASSET_PATH_BYTES, MAX_ASSETS, MAX_MANIFEST_BYTES, MAX_NOTES,
    MAX_RECOMMENDED_HEADERS, MAX_SAMPLE_CHANGES, MAX_SINGLE_ASSET_BYTES, MAX_TOTAL_BUNDLE_BYTES,
    MAX_VIEWPORTS, PreviewManifest, PreviewTheme, RECOMMENDED_INTERACTIVE_WARN_BYTES,
    SCHEMA_VERSION, ScenarioMetadata, SecurityPolicy, ViewportAssets, ViewportDiffStats,
    canonical_security_policy, content_hash, hashed_asset_rel_path, is_safe_path_segment,
    is_safe_relative_asset_path, is_safe_relative_subpath, is_valid_blake3_hex,
    is_windows_reserved_device_name, sanitize_slug,
};
pub use rune_preview::mode::{
    BrowserCapabilities, FallbackReason, PreviewEffect, PreviewEvent, PreviewMode,
    check_interactive_capabilities, step_preview_mode,
};
pub use rune_preview::render::{
    build_security_policy, escape_html, format_bytes, render_chrome_css, render_index_html,
    render_interactive_loader_js, render_snapshot_frame_html,
};
pub use rune_preview::sanitize::{escape_style_text, sanitize_html_fragment, validate_svg_still};
pub use rune_preview::{
    assets, bundle, codec, diff, fs_safe, manifest, mode, render, sanitize, script_summary,
    validate,
};

/// Base stylesheet matching `tooling::html`'s `DEFAULT_TEMPLATE` so direct `capture_app` exports
/// render identically to `--html` CLI exports.
const DEFAULT_CAPTURE_BASE_CSS: &str =
    ":root{--rune-sans:system-ui,sans-serif;--rune-mono:ui-monospace,monospace}body{margin:0}\n";

/// Options describing a deterministic story preview capture.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureOptions {
    pub story: String,
    pub title: Option<String>,
    pub scene: Option<String>,
    pub variant: Option<String>,
    pub fixture_id: String,
    pub font_pack_id: String,
    pub seed: u64,
    pub virtual_clock: String,
    pub widths: Vec<u32>,
    pub height_px: Option<u32>,
    pub scale: f32,
    pub theme: PreviewTheme,
    pub git: GitMetadata,
    pub actions: Vec<ActionStep>,
    pub handoff: Vec<HandoffMeasurement>,
    pub notes: Vec<String>,
}

impl CaptureOptions {
    /// Creates deterministic defaults for a single named story.
    #[inline]
    pub fn new(story: impl Into<String>) -> Self {
        Self::new_inner(story.into())
    }

    fn new_inner(story: String) -> Self {
        let fixture_id = sanitize_slug(&story);
        Self {
            story,
            title: None,
            scene: None,
            variant: None,
            fixture_id,
            font_pack_id: "builtin-inter".to_owned(),
            seed: 0,
            virtual_clock: "1970-01-01T00:00:00Z".to_owned(),
            widths: vec![1024],
            height_px: None,
            scale: 2.0,
            theme: PreviewTheme::Dark,
            git: GitMetadata::default(),
            actions: Vec::new(),
            handoff: Vec::new(),
            notes: Vec::new(),
        }
    }
}

/// Static HTML/CSS captured at a single logical viewport width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedViewport {
    pub width_px: u32,
    pub height_px: u32,
    pub html: String,
    pub css: String,
    pub node_count: usize,
    pub omitted_input_nodes: usize,
    pub omitted_secure_nodes: usize,
}

/// Set of captured viewports for one side (`head` or `baseline`) of a story comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedSide {
    pub viewports: Vec<CapturedViewport>,
}

/// Captures a settled `App<S>` across `widths` without creating a GPU device.
///
/// Scopes headless runtime state to the calling thread via `HeadlessScopeGuard` (restored on
/// return or unwind). Calls the static HTML exporter independently for each width
/// (`page(&[(w, nodes)])`) so wide-only elements stay in the exported tree and bundles can
/// capture up to [`MAX_VIEWPORTS`] widths cleanly without relying on 6-width single-sheet
/// `@media` folding. Prepends the same `:root` font custom properties and `body{margin:0}` reset
/// as `--html` CLI exports, and counts visible input/secure subtrees skipped by static export.
pub fn capture_app<S: 'static>(
    app: crate::app::App<S>,
    scene: Option<&str>,
    widths: &[u32],
    height_px: Option<u32>,
    scale: f32,
    theme: PreviewTheme,
) -> Result<CapturedSide, String> {
    if !(scale.is_finite() && scale > 0.0 && scale <= 16.0) {
        return Err(invalid(format_args!("scale must be finite and in (0, 16]; got {scale}")));
    }
    let mut normalized = if widths.is_empty() {
        vec![app.spec.size.0.round().max(1.0) as u32]
    } else {
        widths.to_vec()
    };
    rune_core::sort::sort_u32(&mut normalized);
    normalized.dedup();
    if normalized.is_empty() || normalized.len() > MAX_VIEWPORTS {
        return Err(invalid(format_args!(
            "widths count {} must be in 1..={MAX_VIEWPORTS}",
            normalized.len()
        )));
    }
    if normalized.contains(&0) {
        return Err("viewport widths must be greater than 0".to_owned());
    }
    let height = height_px.unwrap_or_else(|| app.spec.size.1.round().max(1.0) as u32);
    if height == 0 {
        return Err("viewport height must be greater than 0".to_owned());
    }

    let _scope = super::HeadlessScopeGuard::enter();
    let primary_key = app.primary_window_key().to_owned();
    let (fit_height, document) = (app.fit_content_height, app.web_document);
    let dark = theme == PreviewTheme::Dark;
    let (spec, state, _shared, mut runtime) = app.try_into_parts(scene)?;
    runtime.respect_user_font_smoothing = false;
    let mut rt = super::runtime_for_configured(
        &spec,
        state,
        (normalized[0] as f32, height as f32),
        crate::runtime::Env::new(dark, scale),
        std::sync::Arc::new(|| {}),
        Some(runtime),
    );
    rt.core_mut().set_window_key(Some(&primary_key));
    let (core, mut driver) = rt.split_mut();
    core.host.set_fit_height(fit_height);
    if document {
        core.page_mode();
    }

    let mut viewports = Vec::with_capacity(normalized.len());
    for width_px in normalized {
        core.set_viewport((width_px as f32, height as f32), scale);
        super::html::settle_core(core, &mut driver);
        let (omitted_input_nodes, omitted_secure_nodes) = core.export_omitted_counts();
        let nodes = core.export_nodes();
        let node_count = nodes.len();
        let (html, raw_css) = crate::runtime::web_export::page(&[(width_px as f32, nodes)]);
        let css = [DEFAULT_CAPTURE_BASE_CSS, raw_css.as_str()].concat();
        viewports.push(CapturedViewport {
            width_px,
            height_px: height,
            html,
            css,
            node_count,
            omitted_input_nodes,
            omitted_secure_nodes,
        });
    }
    Ok(CapturedSide { viewports })
}

/// Combines captured head (and optional baseline) viewports with scenario metadata into a
/// validated, content-addressed [`RenderedBundle`].
pub fn build_story_bundle(
    options: CaptureOptions,
    head: CapturedSide,
    baseline: Option<CapturedSide>,
    interactive: Option<InteractiveInput>,
) -> Result<RenderedBundle, String> {
    let mut base_by_width: BTreeMap<u32, CapturedViewport> = BTreeMap::new();
    if let Some(base) = baseline {
        for vp in base.viewports {
            base_by_width.insert(vp.width_px, vp);
        }
    }
    let default_height = options
        .height_px
        .or_else(|| head.viewports.first().map(|v| v.height_px))
        .unwrap_or(720);
    let title = options.title.unwrap_or_else(|| options.story.clone());
    let viewports = head
        .viewports
        .into_iter()
        .map(|h| {
            let b = base_by_width.remove(&h.width_px);
            let (baseline_html, baseline_css, baseline_nodes) = match b {
                Some(bv) => (Some(bv.html), Some(bv.css), Some(bv.node_count)),
                None => (None, None, None),
            };
            ViewportInput {
                width_px: h.width_px,
                height_px: h.height_px,
                head_html: h.html,
                head_css: h.css,
                head_nodes: Some(h.node_count),
                head_still: None,
                baseline_html,
                baseline_css,
                baseline_nodes,
                baseline_still: None,
                omitted_input_nodes: h.omitted_input_nodes,
                omitted_secure_nodes: h.omitted_secure_nodes,
            }
        })
        .collect();

    build_bundle(PreviewBuildInput {
        scenario: ScenarioMetadata {
            story: options.story,
            title,
            variant: options.variant,
            fixture_id: options.fixture_id,
            font_pack_id: options.font_pack_id,
            seed: options.seed,
            virtual_clock: options.virtual_clock,
            theme: options.theme,
            scale: options.scale,
            height_px: default_height,
            git: options.git,
        },
        viewports,
        actions: options.actions,
        handoff: options.handoff,
        extra_assets: Vec::new(),
        interactive,
        notes: options.notes,
    })
}

/// Captures `app` offline, pairs it with an optional baseline and interactive story build, and
/// writes the preview bundle directory to `out_dir`.
pub fn export_story_bundle<S: 'static>(
    app: crate::app::App<S>,
    options: CaptureOptions,
    baseline: Option<CapturedSide>,
    interactive: Option<InteractiveInput>,
    out_dir: &Path,
) -> Result<RenderedBundle, String> {
    let head = capture_app(
        app,
        options.scene.as_deref(),
        &options.widths,
        options.height_px,
        options.scale,
        options.theme,
    )?;
    let bundle = build_story_bundle(options, head, baseline, interactive)?;
    write_bundle(out_dir, &bundle)?;
    Ok(bundle)
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "preview_tests.rs"]
mod tests;
