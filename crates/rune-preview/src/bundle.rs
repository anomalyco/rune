#![forbid(unsafe_code)]

//! Deterministic in-memory assembly, symlink-safe bounded disk serialization, and offline
//! `blake3` integrity verification for story preview bundles.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use super::diff::{ViewportDiffInput, compute_viewport_diff, count_html_elements};
use super::fs_safe::{
    ByteBudget, check_no_symlink_dir, check_no_symlink_within, ensure_dir_no_symlink,
    read_file_with_budget, read_string_bounded, write_file_no_symlink,
};
use super::manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, FORMAT_ID, HandoffMeasurement,
    HashedAsset, InteractiveSpec, JSPI_MIN_BROWSERS, MAX_ACTIONS, MAX_ASSET_DEPTH, MAX_ASSETS,
    MAX_MANIFEST_BYTES, MAX_NOTES, MAX_SINGLE_ASSET_BYTES, MAX_TOTAL_BUNDLE_BYTES, MAX_VIEWPORTS,
    PreviewManifest, RECOMMENDED_INTERACTIVE_WARN_BYTES, SCHEMA_VERSION, ScenarioMetadata,
    ViewportAssets, content_hash, hashed_asset_rel_path, hex_prefix, is_safe_relative_asset_path,
    is_safe_relative_subpath, sanitize_ext,
};
use super::render::{
    build_security_policy, render_chrome_css, render_index_html, render_interactive_loader_js,
    render_snapshot_frame_html,
};
use super::sanitize::{sanitize_html_fragment, validate_svg_still};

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

struct AssetPool {
    /// Keyed by `(blake3_hex, normalized_ext)` so empty/identical files of distinct MIME types
    /// (for example `.css` vs `.js`) never alias under `X-Content-Type-Options: nosniff`.
    by_digest_ext: BTreeMap<(String, String), String>,
    entries: BTreeMap<String, HashedAsset>,
    lower_paths: BTreeSet<String>,
    files: BTreeMap<String, Vec<u8>>,
    total_bytes: u64,
    reused_count: usize,
    reused_bytes: u64,
}

fn with_ascii_lower<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(s);
    }
    if s.is_ascii() && s.len() <= 256 {
        let mut buf = [0u8; 256];
        for (dst, &src) in buf.iter_mut().zip(s.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..s.len()]) {
            return f(lower);
        }
    }
    f(&s.to_ascii_lowercase())
}

impl AssetPool {
    fn contains_lower_path(&self, path: &str) -> bool {
        with_ascii_lower(path, |k| self.lower_paths.contains(k))
    }

    fn new() -> Self {
        Self {
            by_digest_ext: BTreeMap::new(),
            entries: BTreeMap::new(),
            lower_paths: BTreeSet::new(),
            files: BTreeMap::new(),
            total_bytes: 0,
            reused_count: 0,
            reused_bytes: 0,
        }
    }

    fn insert(
        &mut self,
        role: AssetRole,
        slug: &str,
        ext: &str,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if len > MAX_SINGLE_ASSET_BYTES {
            return Err(format!(
                "asset '{slug}' size {len} bytes exceeds limit {MAX_SINGLE_ASSET_BYTES}"
            ));
        }
        let digest = content_hash(&bytes);
        let clean_ext = sanitize_ext(ext);
        let key = (digest, clean_ext);
        if let Some(existing) = self.by_digest_ext.get(&key) {
            self.reused_count = self.reused_count.saturating_add(1);
            self.reused_bytes = self.reused_bytes.saturating_add(len);
            return Ok(existing.clone());
        }
        let mut path = hashed_asset_rel_path(&key.0, slug, &key.1);
        let mut suffix = 1u32;
        let mut suffixed_slug = String::new();
        while self.entries.contains_key(&path) || self.contains_lower_path(&path) {
            suffixed_slug.clear();
            write!(suffixed_slug, "{slug}-{suffix}").ok();
            path = hashed_asset_rel_path(&key.0, &suffixed_slug, &key.1);
            suffix = suffix.saturating_add(1);
        }
        self.record_asset(role, path.clone(), key.0.clone(), len, media_type, bytes)?;
        self.by_digest_ext.insert(key, path.clone());
        Ok(path)
    }

    fn insert_exact(
        &mut self,
        role: AssetRole,
        path: String,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        if !is_safe_relative_asset_path(&path) {
            return Err(format!("unsafe relative asset path {path:?}"));
        }
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if len > MAX_SINGLE_ASSET_BYTES {
            return Err(format!(
                "asset {path:?} size {len} bytes exceeds limit {MAX_SINGLE_ASSET_BYTES}"
            ));
        }
        if self.entries.contains_key(&path) || self.contains_lower_path(&path) {
            return Err(format!(
                "duplicate or case-colliding interactive asset path {path:?}"
            ));
        }
        let digest = content_hash(&bytes);
        self.record_asset(role, path.clone(), digest, len, media_type, bytes)?;
        Ok(path)
    }

    fn record_asset(
        &mut self,
        role: AssetRole,
        path: String,
        digest: String,
        len: u64,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        if self.entries.len() >= MAX_ASSETS {
            return Err(asset_count_err_cold());
        }
        let next_total = self
            .total_bytes
            .checked_add(len)
            .ok_or_else(|| "bundle asset byte total overflowed u64".to_owned())?;
        if next_total > MAX_TOTAL_BUNDLE_BYTES {
            return Err(bundle_total_err_cold(next_total));
        }
        self.total_bytes = next_total;
        self.lower_paths.insert(path.to_ascii_lowercase());
        self.entries.insert(
            path.clone(),
            HashedAsset {
                path: path.clone(),
                blake3: digest,
                bytes: len,
                media_type: media_type.to_owned(),
                role,
            },
        );
        self.files.insert(path, bytes);
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn asset_count_err_cold() -> String {
    format!("bundle asset count exceeds maximum {MAX_ASSETS}")
}

#[cold]
#[inline(never)]
fn bundle_total_err_cold(next_total: u64) -> String {
    format!("bundle total size {next_total} bytes exceeds limit {MAX_TOTAL_BUNDLE_BYTES}")
}

/// Assembles, sanitizes, content-addresses, renders, and validates a complete preview bundle in
/// memory.
pub fn build_bundle(mut input: PreviewBuildInput) -> Result<RenderedBundle, String> {
    if input.viewports.is_empty() || input.viewports.len() > MAX_VIEWPORTS {
        return Err(format!(
            "preview bundle requires 1..={MAX_VIEWPORTS} viewports; got {}",
            input.viewports.len()
        ));
    }
    if input.handoff.len() > MAX_VIEWPORTS {
        return Err(format!(
            "handoff length {} exceeds maximum {MAX_VIEWPORTS}",
            input.handoff.len()
        ));
    }
    if input.notes.len() > MAX_NOTES {
        return Err(format!(
            "notes length {} exceeds maximum {MAX_NOTES}",
            input.notes.len()
        ));
    }
    // Duplicate widths are rejected immediately below, so valid inputs have unique keys.
    input.viewports.sort_unstable_by_key(|v| v.width_px);
    for pair in input.viewports.windows(2) {
        if pair[0].width_px == pair[1].width_px {
            return Err(format!("duplicate viewport width {}px", pair[0].width_px));
        }
    }
    if input.actions.len() > MAX_ACTIONS {
        return Err(format!(
            "action script length {} exceeds maximum {MAX_ACTIONS}",
            input.actions.len()
        ));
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

/// Inserts an interactive `wasm-bindgen` artifact tree under a single content-addressed root
/// `assets/<tree-hash>-interactive/...`, preserving nested relative paths (such as
/// `snippets/<hash>/src/platform/web/bridge.js`) so relative ES module imports resolve intact.
fn insert_interactive_tree(
    pool: &mut AssetPool,
    mut inter: InteractiveInput,
) -> Result<InteractiveSpec, String> {
    let loader_text = render_interactive_loader_js();
    let loader_js = pool.insert(
        AssetRole::InteractiveLoader,
        "preview-loader",
        "js",
        "text/javascript; charset=utf-8",
        loader_text.into_bytes(),
    )?;

    // One segment is used by `<tree-hash>-interactive` directly beneath `assets/`.
    let max_sub_depth = MAX_ASSET_DEPTH.saturating_sub(1);
    let entry_rel = normalize_interactive_rel(&inter.entry_js.name, max_sub_depth)?;
    let wasm_rel = normalize_interactive_rel(&inter.wasm.name, max_sub_depth)?;
    let mut normalized_support: Vec<(String, NamedBytes)> =
        Vec::with_capacity(inter.support_files.len());
    for file in inter.support_files.drain(..) {
        let rel = normalize_interactive_rel(&file.name, max_sub_depth)?;
        if is_svg_asset(&file.media_type, split_name_ext(&rel, "asset", "").1) {
            validate_svg_still(&file.bytes)?;
        }
        normalized_support.push((rel, file));
    }
    normalized_support.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.name.cmp(&b.1.name))
            .then_with(|| a.1.bytes.cmp(&b.1.bytes))
    });

    let mut digest_items: Vec<(&str, &[u8])> = Vec::with_capacity(2 + normalized_support.len());
    digest_items.push((&entry_rel, &inter.entry_js.bytes));
    digest_items.push((&wasm_rel, &inter.wasm.bytes));
    for (rel, file) in &normalized_support {
        digest_items.push((rel.as_str(), &file.bytes));
    }
    digest_items.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));

    let mut hasher = blake3::Hasher::new();
    for (rel, bytes) in digest_items {
        let rlen = u64::try_from(rel.len()).unwrap_or(u64::MAX);
        let blen = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        hasher.update(&rlen.to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update(&blen.to_le_bytes());
        hasher.update(bytes);
    }
    let tree_root = format!(
        "assets/{}-interactive",
        hex_prefix(hasher.finalize().to_hex().as_str())
    );

    let mut inter_bytes = 0u64;
    inter_bytes = checked_add_len(inter_bytes, inter.wasm.bytes.len())?;
    let wasm_asset = pool.insert_exact(
        AssetRole::InteractiveWasm,
        [tree_root.as_str(), "/", wasm_rel.as_str()].concat(),
        &inter.wasm.media_type,
        inter.wasm.bytes,
    )?;
    inter_bytes = checked_add_len(inter_bytes, inter.entry_js.bytes.len())?;
    let entry_js = pool.insert_exact(
        AssetRole::InteractiveGlue,
        [tree_root.as_str(), "/", entry_rel.as_str()].concat(),
        &inter.entry_js.media_type,
        inter.entry_js.bytes,
    )?;
    for (rel, file) in normalized_support {
        inter_bytes = checked_add_len(inter_bytes, file.bytes.len())?;
        pool.insert_exact(
            AssetRole::InteractiveSupport,
            [tree_root.as_str(), "/", rel.as_str()].concat(),
            &file.media_type,
            file.bytes,
        )?;
    }

    Ok(InteractiveSpec {
        entry_js,
        wasm_asset,
        loader_js,
        total_bytes: inter_bytes,
        requires_jspi: inter.requires_jspi,
        requires_webgpu: inter.requires_webgpu,
        supports_webgl2: inter.supports_webgl2,
        oversized_warning: inter_bytes > RECOMMENDED_INTERACTIVE_WARN_BYTES,
        mount_id: "rune-interactive-stage".to_owned(),
    })
}

fn normalize_interactive_rel(raw: &str, max_segments: usize) -> Result<String, String> {
    if raw.contains('\\') {
        return Err(format!(
            "interactive asset relative path must use '/' separators: {raw:?}"
        ));
    }
    let trimmed = raw.strip_prefix("./").unwrap_or(raw);
    if !is_safe_relative_subpath(trimmed, max_segments) {
        return Err(format!("unsafe interactive asset relative path {raw:?}"));
    }
    Ok(trimmed.to_owned())
}

fn checked_add_len(acc: u64, len: usize) -> Result<u64, String> {
    let add = u64::try_from(len).unwrap_or(u64::MAX);
    acc.checked_add(add)
        .ok_or_else(|| "interactive payload byte size overflowed u64".to_owned())
}

/// Writes a rendered preview bundle (`index.html`, `manifest.json`, and `assets/...`) to
/// `out_dir`, rejecting symlinks/junctions for `out_dir`, `assets/`, any nested interactive
/// subdirectories, and every destination file.
pub fn write_bundle(out_dir: &Path, bundle: &RenderedBundle) -> Result<(), String> {
    bundle.manifest.validate()?;
    ensure_dir_no_symlink(out_dir, "assets")?;

    for (rel_path, bytes) in &bundle.files {
        if !is_safe_relative_asset_path(rel_path) {
            return Err(format!("refusing to write unsafe asset path {rel_path:?}"));
        }
        let (parent_rel, file_name) = match rel_path.rsplit_once('/') {
            Some((dir, name)) if !dir.is_empty() && !name.is_empty() => (dir, name),
            _ => {
                return Err(format!(
                    "refusing to write malformed asset path {rel_path:?}"
                ));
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
            return Err(format!(
                "asset {} size mismatch: expected {} bytes, found {actual_len}",
                asset.path, asset.bytes
            ));
        }
        let actual = content_hash(&bytes);
        if actual != asset.blake3 {
            return Err(format!(
                "asset {} blake3 digest mismatch: expected {}, found {actual}",
                asset.path, asset.blake3
            ));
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
