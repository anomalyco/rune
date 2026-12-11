#![forbid(unsafe_code)]

//! Deterministic in-memory assembly, symlink-safe bounded disk serialization, and offline
//! `blake3` integrity verification for story preview bundles.

use std::collections::BTreeMap;
use std::path::Path;

use super::diff::{ViewportDiffInput, compute_viewport_diff, count_html_elements};
use super::fs_safe::{
    ByteBudget, check_no_symlink_dir, check_no_symlink_within, ensure_dir_no_symlink,
    read_file_with_budget, read_string_bounded, write_file_no_symlink,
};
use super::manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, FORMAT_ID, HandoffMeasurement,
    HashedAsset, JSPI_MIN_BROWSERS, MAX_ACTIONS, MAX_MANIFEST_BYTES, MAX_NOTES,
    MAX_SINGLE_ASSET_BYTES, MAX_TOTAL_BUNDLE_BYTES, MAX_VIEWPORTS, PreviewManifest, SCHEMA_VERSION,
    ScenarioMetadata, ViewportAssets, content_hash, is_safe_relative_asset_path,
};
use super::render::{
    build_security_policy, render_chrome_css, render_index_html, render_snapshot_frame_html,
};
use super::sanitize::{sanitize_html_fragment, validate_svg_still};
use interactive::insert_interactive_tree;
use pool::AssetPool;

mod interactive;
mod pool;

/// Named raw asset bytes supplied to [`build_bundle`].
///
/// For interactive `wasm-bindgen` trees (`entry_js`, `wasm`, `support_files`), `name` may carry a
/// normalized relative subpath (for example `snippets/rune-abc123/src/platform/web/bridge.js`)
/// preserved under `assets/<tree-hash>-interactive/...` so relative ES imports resolve intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedBytes {
    pub name: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// Head and optional baseline static exports for a single viewport width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportInput {
    pub width_px: u32,
    pub height_px: u32,
    pub head_html: String,
    pub head_css: String,
    pub head_nodes: Option<usize>,
    pub head_still: Option<NamedBytes>,
    pub baseline_html: Option<String>,
    pub baseline_css: Option<String>,
    pub baseline_nodes: Option<usize>,
    pub baseline_still: Option<NamedBytes>,
    pub omitted_input_nodes: usize,
    pub omitted_secure_nodes: usize,
}

/// Optional standalone interactive story web build attached for on-demand activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveInput {
    pub entry_js: NamedBytes,
    pub wasm: NamedBytes,
    pub support_files: Vec<NamedBytes>,
    pub requires_jspi: bool,
    pub requires_webgpu: bool,
    pub supports_webgl2: bool,
}

/// Complete input specification passed to [`build_bundle`].
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewBuildInput {
    pub scenario: ScenarioMetadata,
    pub viewports: Vec<ViewportInput>,
    pub actions: Vec<ActionStep>,
    pub handoff: Vec<HandoffMeasurement>,
    pub extra_assets: Vec<(AssetRole, NamedBytes)>,
    pub interactive: Option<InteractiveInput>,
    pub notes: Vec<String>,
}

/// Fully rendered, validated, content-addressed preview bundle ready for disk or archive output.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedBundle {
    pub manifest: PreviewManifest,
    pub manifest_json: String,
    pub index_html: String,
    /// Map of relative `assets/...` POSIX paths to exact raw file bytes.
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Assembles, sanitizes, content-addresses, renders, and validates a complete preview bundle in
/// memory.
pub fn build_bundle(mut input: PreviewBuildInput) -> Result<RenderedBundle, String> {
    if input.viewports.is_empty() || input.viewports.len() > MAX_VIEWPORTS {
        return Err(invalid(format_args!(
            "preview bundle requires 1..={MAX_VIEWPORTS} viewports; got {}",
            input.viewports.len()
        )));
    }
    if input.handoff.len() > MAX_VIEWPORTS {
        return Err(invalid(format_args!(
            "handoff length {} exceeds maximum {MAX_VIEWPORTS}",
            input.handoff.len()
        )));
    }
    if input.notes.len() > MAX_NOTES {
        return Err(invalid(format_args!(
            "notes length {} exceeds maximum {MAX_NOTES}",
            input.notes.len()
        )));
    }
    // Duplicate widths are rejected immediately below, so valid inputs have unique keys.
    input.viewports.sort_unstable_by_key(|v| v.width_px);
    for pair in input.viewports.windows(2) {
        if pair[0].width_px == pair[1].width_px {
            return Err(invalid(format_args!("duplicate viewport width {}px", pair[0].width_px)));
        }
    }
    if input.actions.len() > MAX_ACTIONS {
        return Err(invalid(format_args!(
            "action script length {} exceeds maximum {MAX_ACTIONS}",
            input.actions.len()
        )));
    }

    let security = build_security_policy(input.interactive.is_some());
    let mut pool = AssetPool::new();

    let chrome_css_text = render_chrome_css(input.viewports.len(), input.scenario.theme);
    let chrome_css = pool.insert(
        AssetRole::ChromeCss,
        "preview-chrome",
        "css",
        "text/css; charset=utf-8",
        chrome_css_text.into_bytes(),
    )?;

    let mut viewport_widths = Vec::with_capacity(input.viewports.len());
    let mut viewport_assets = Vec::with_capacity(input.viewports.len());
    let mut viewport_diffs = Vec::with_capacity(input.viewports.len());
    let mut has_baseline = false;
    let mut identical_viewports = 0usize;
    let mut changed_viewports = 0usize;

    for vp in input.viewports {
        if vp.width_px == 0 || vp.height_px == 0 {
            return Err("viewport width and height must be greater than 0".to_owned());
        }
        let clean_head_html = sanitize_html_fragment(&vp.head_html);
        let head_nodes = vp
            .head_nodes
            .unwrap_or_else(|| count_html_elements(&clean_head_html));
        let head_css_path = pool.insert(
            AssetRole::HeadCss,
            &format!("style-w{}", vp.width_px),
            "css",
            "text/css; charset=utf-8",
            vp.head_css.as_bytes().to_vec(),
        )?;
        let head_frame = render_snapshot_frame_html(
            &input.scenario.story,
            vp.width_px,
            &vp.head_css,
            &clean_head_html,
            &security.frame_csp,
        );
        let head_html_path = pool.insert(
            AssetRole::HeadHtml,
            &format!("frame-w{}", vp.width_px),
            "html",
            "text/html; charset=utf-8",
            head_frame.into_bytes(),
        )?;
        let head_still = insert_optional_still(&mut pool, vp.head_still, vp.width_px)?;

        let clean_base_html = vp.baseline_html.as_deref().map(sanitize_html_fragment);
        let base_present = clean_base_html.is_some();
        if base_present {
            has_baseline = true;
        }
        let baseline_css_str = vp.baseline_css.as_deref().unwrap_or("");
        let (baseline_html_path, baseline_css_path, baseline_nodes) =
            if let Some(base_body) = clean_base_html.as_deref() {
                let base_nodes = vp
                    .baseline_nodes
                    .unwrap_or_else(|| count_html_elements(base_body));
                let css_path = pool.insert(
                    AssetRole::BaselineCss,
                    &format!("style-w{}", vp.width_px),
                    "css",
                    "text/css; charset=utf-8",
                    baseline_css_str.as_bytes().to_vec(),
                )?;
                let frame = render_snapshot_frame_html(
                    &input.scenario.story,
                    vp.width_px,
                    baseline_css_str,
                    base_body,
                    &security.frame_csp,
                );
                let html_path = pool.insert(
                    AssetRole::BaselineHtml,
                    &format!("frame-w{}", vp.width_px),
                    "html",
                    "text/html; charset=utf-8",
                    frame.into_bytes(),
                )?;
                (Some(html_path), Some(css_path), Some(base_nodes))
            } else {
                (None, None, None)
            };

        let baseline_still = insert_optional_still(&mut pool, vp.baseline_still, vp.width_px)?;

        let diff_stat = compute_viewport_diff(ViewportDiffInput {
            width_px: vp.width_px,
            head_html: &clean_head_html,
            head_css: &vp.head_css,
            head_nodes,
            baseline_html: clean_base_html.as_deref(),
            baseline_css: base_present.then_some(baseline_css_str),
            baseline_nodes,
        });
        if base_present {
            if diff_stat.html_identical && diff_stat.css_identical {
                identical_viewports += 1;
            } else {
                changed_viewports += 1;
            }
        }

        viewport_widths.push(vp.width_px);
        viewport_assets.push(ViewportAssets {
            width_px: vp.width_px,
            height_px: vp.height_px,
            head_html: head_html_path,
            head_css: head_css_path,
            head_still,
            baseline_html: baseline_html_path,
            baseline_css: baseline_css_path,
            baseline_still,
            head_nodes,
            baseline_nodes,
            omitted_input_nodes: vp.omitted_input_nodes,
            omitted_secure_nodes: vp.omitted_secure_nodes,
        });
        viewport_diffs.push(diff_stat);
    }

    for (role, item) in input.extra_assets {
        let (stem, ext) = split_name_ext(&item.name, "asset", "bin");
        if is_svg_asset(&item.media_type, ext) {
            validate_svg_still(&item.bytes)?;
        }
        pool.insert(role, stem, ext, &item.media_type, item.bytes)?;
    }

    let interactive = match input.interactive {
        Some(inter) => Some(insert_interactive_tree(&mut pool, inter)?),
        None => None,
    };

    let assets: Vec<HashedAsset> = pool.entries.into_values().collect();
    let static_transfer_bytes: u64 = assets
        .iter()
        .filter(|a| !a.role.is_on_demand_interactive())
        .fold(0u64, |acc, a| acc.saturating_add(a.bytes));
    let interactive_transfer_bytes = interactive.as_ref().map_or(0, |s| s.total_bytes);

    let handoff = if input.handoff.is_empty() {
        viewport_widths
            .iter()
            .map(|&w| HandoffMeasurement {
                viewport_width_px: w,
                font_pack_id: input.scenario.font_pack_id.clone(),
                visual_displacement_px: None,
                browser_cls: None,
                first_present_ms: None,
                note: "Unmeasured in offline static export; measure aligned element displacement alongside browser CLS for this story, viewport, and font pack.".to_owned(),
            })
            .collect()
    } else {
        input.handoff
    };

    let capabilities = CapabilitiesSpec {
        static_no_js: true,
        baseline_comparison: has_baseline,
        interactive_available: interactive.is_some(),
        requires_network: false,
        requires_credentials: false,
        requires_jspi: interactive.as_ref().is_some_and(|s| s.requires_jspi),
        requires_webgpu: interactive.as_ref().is_some_and(|s| s.requires_webgpu),
        supports_webgl2: interactive.as_ref().is_some_and(|s| s.supports_webgl2),
        multi_window: false,
        jspi_min_browsers: JSPI_MIN_BROWSERS.to_owned(),
    };

    let manifest = PreviewManifest {
        format: FORMAT_ID.to_owned(),
        schema_version: SCHEMA_VERSION,
        scenario: input.scenario,
        viewport_widths,
        viewports: viewport_assets,
        actions: input.actions,
        diff: BundleDiffSummary {
            has_baseline,
            identical_viewports,
            changed_viewports,
            reused_asset_count: pool.reused_count,
            reused_asset_bytes: pool.reused_bytes,
            static_transfer_bytes,
            interactive_transfer_bytes,
            viewports: viewport_diffs,
        },
        handoff,
        capabilities,
        interactive,
        security,
        chrome_css,
        assets,
        notes: input.notes,
    };

    let manifest_json = manifest.to_json_pretty()?;
    let index_html = render_index_html(&manifest);

    Ok(RenderedBundle {
        manifest,
        manifest_json,
        index_html,
        files: pool.files,
    })
}

fn insert_optional_still(
    pool: &mut AssetPool,
    still: Option<NamedBytes>,
    width_px: u32,
) -> Result<Option<String>, String> {
    let Some(still) = still else {
        return Ok(None);
    };
    let (stem, ext) = split_name_ext(&still.name, "still", "png");
    if is_svg_asset(&still.media_type, ext) {
        validate_svg_still(&still.bytes)?;
    }
    pool.insert(
        AssetRole::StillImage,
        &format!("{stem}-w{width_px}"),
        ext,
        &still.media_type,
        still.bytes,
    )
    .map(Some)
}

fn is_svg_asset(media_type: &str, ext: &str) -> bool {
    ext.eq_ignore_ascii_case("svg")
        || media_type
            .as_bytes()
            .windows(3)
            .any(|w| w.eq_ignore_ascii_case(b"svg"))
}

/// Writes a rendered preview bundle (`index.html`, `manifest.json`, and `assets/...`) to
/// `out_dir`, rejecting symlinks/junctions for `out_dir`, `assets/`, any nested interactive
/// subdirectories, and every destination file.
pub fn write_bundle(out_dir: &Path, bundle: &RenderedBundle) -> Result<(), String> {
    bundle.manifest.validate()?;
    ensure_dir_no_symlink(out_dir, "assets")?;

    for (rel_path, bytes) in &bundle.files {
        if !is_safe_relative_asset_path(rel_path) {
            return Err(invalid(format_args!("refusing to write unsafe asset path {rel_path:?}")));
        }
        let (parent_rel, file_name) = match rel_path.rsplit_once('/') {
            Some((dir, name)) if !dir.is_empty() && !name.is_empty() => (dir, name),
            _ => {
                return Err(invalid(format_args!(
                    "refusing to write malformed asset path {rel_path:?}"
                )));
            }
        };
        let parent_dir = ensure_dir_no_symlink(out_dir, parent_rel)?;
        let dest = parent_dir.join(file_name);
        write_file_no_symlink(&dest, bytes)?;
    }

    write_file_no_symlink(
        &out_dir.join("manifest.json"),
        bundle.manifest_json.as_bytes(),
    )?;
    write_file_no_symlink(&out_dir.join("index.html"), bundle.index_html.as_bytes())?;
    Ok(())
}

/// Reads and validates `manifest.json` inside `bundle_dir`, rejecting symlinks and enforcing
/// [`MAX_MANIFEST_BYTES`] using a TOCTOU-safe bounded read (`O_NOFOLLOW` + `Read::take`).
pub fn load_manifest(bundle_dir: &Path) -> Result<PreviewManifest, String> {
    check_no_symlink_dir(bundle_dir)?;
    let manifest_path = check_no_symlink_within(bundle_dir, "manifest.json")?;
    let limit = u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX);
    let raw = read_string_bounded(&manifest_path, limit)?;
    PreviewManifest::from_json_str(&raw)
}

/// Verifies every content-addressed asset declared in `manifest` exists as a regular non-symlink
/// file under real non-symlink directories in `bundle_dir`, stays within the running
/// [`MAX_TOTAL_BUNDLE_BYTES`] read budget, and matches both declared byte size and `blake3`.
pub fn verify_bundle_assets(bundle_dir: &Path, manifest: &PreviewManifest) -> Result<(), String> {
    manifest.validate()?;
    check_no_symlink_dir(bundle_dir)?;
    check_no_symlink_dir(&bundle_dir.join("assets"))?;
    let mut budget = ByteBudget::new(MAX_TOTAL_BUNDLE_BYTES);
    for asset in &manifest.assets {
        let full = check_no_symlink_within(bundle_dir, &asset.path)?;
        let bytes = read_file_with_budget(&full, MAX_SINGLE_ASSET_BYTES, &mut budget)?;
        let actual_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if actual_len != asset.bytes {
            return Err(invalid(format_args!(
                "asset {} size mismatch: expected {} bytes, found {actual_len}",
                asset.path, asset.bytes
            )));
        }
        let actual = content_hash(&bytes);
        if actual != asset.blake3 {
            return Err(invalid(format_args!(
                "asset {} blake3 digest mismatch: expected {}, found {actual}",
                asset.path, asset.blake3
            )));
        }
    }
    Ok(())
}

pub use super::script_summary::parse_action_script_json;

fn split_name_ext<'a>(
    raw: &'a str,
    fallback_stem: &'a str,
    fallback_ext: &'a str,
) -> (&'a str, &'a str) {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, ext),
        _ if !base.is_empty() => (base, fallback_ext),
        _ => (fallback_stem, fallback_ext),
    }
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
