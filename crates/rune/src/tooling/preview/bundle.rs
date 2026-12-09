#![forbid(unsafe_code)]

//! Deterministic in-memory assembly, bounded disk serialization, and offline `blake3` integrity
//! verification for story preview bundles.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use super::diff::{
    ViewportDiffInput, compute_viewport_diff, count_html_elements, strip_script_tags,
};
use super::manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, FORMAT_ID, HandoffMeasurement,
    HashedAsset, InteractiveSpec, JSPI_MIN_BROWSERS, MAX_ACTIONS, MAX_ASSETS, MAX_MANIFEST_BYTES,
    MAX_SINGLE_ASSET_BYTES, MAX_TEXT_FIELD_BYTES, MAX_TOTAL_BUNDLE_BYTES, MAX_VIEWPORTS,
    PreviewManifest, RECOMMENDED_INTERACTIVE_WARN_BYTES, SCHEMA_VERSION, ScenarioMetadata,
    ViewportAssets, content_hash, hashed_asset_rel_path, is_safe_relative_asset_path,
};
use super::render::{
    build_security_policy, render_chrome_css, render_index_html, render_interactive_loader_js,
    render_snapshot_frame_html,
};

/// Named raw asset bytes supplied to [`build_bundle`].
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
    /// Map of relative `assets/<hash>-<slug>.<ext>` paths to exact raw file bytes.
    pub files: BTreeMap<String, Vec<u8>>,
}

struct AssetPool {
    by_digest: BTreeMap<String, String>,
    entries: BTreeMap<String, HashedAsset>,
    files: BTreeMap<String, Vec<u8>>,
    total_bytes: u64,
    reused_count: usize,
    reused_bytes: u64,
}

impl AssetPool {
    fn new() -> Self {
        Self {
            by_digest: BTreeMap::new(),
            entries: BTreeMap::new(),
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
        if let Some(existing) = self.by_digest.get(&digest) {
            self.reused_count = self.reused_count.saturating_add(1);
            self.reused_bytes = self.reused_bytes.saturating_add(len);
            return Ok(existing.clone());
        }
        if self.entries.len() >= MAX_ASSETS {
            return Err(format!("bundle asset count exceeds maximum {MAX_ASSETS}"));
        }
        let next_total = self
            .total_bytes
            .checked_add(len)
            .ok_or_else(|| "bundle asset byte total overflowed u64".to_owned())?;
        if next_total > MAX_TOTAL_BUNDLE_BYTES {
            return Err(format!(
                "bundle total size {next_total} bytes exceeds limit {MAX_TOTAL_BUNDLE_BYTES}"
            ));
        }
        let mut path = hashed_asset_rel_path(&digest, slug, ext);
        let mut suffix = 1u32;
        while self.entries.contains_key(&path) {
            path = hashed_asset_rel_path(&digest, &format!("{slug}-{suffix}"), ext);
            suffix = suffix.saturating_add(1);
        }
        self.total_bytes = next_total;
        self.by_digest.insert(digest.clone(), path.clone());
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
        self.files.insert(path.clone(), bytes);
        Ok(path)
    }
}

/// Assembles, content-addresses, renders, and validates a complete preview bundle in memory.
pub fn build_bundle(mut input: PreviewBuildInput) -> Result<RenderedBundle, String> {
    if input.viewports.is_empty() || input.viewports.len() > MAX_VIEWPORTS {
        return Err(format!(
            "preview bundle requires 1..={MAX_VIEWPORTS} viewports; got {}",
            input.viewports.len()
        ));
    }
    input.viewports.sort_by_key(|v| v.width_px);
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
        let clean_head_html = strip_script_tags(&vp.head_html);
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
        let head_css_name = asset_filename(&head_css_path);
        let head_frame = render_snapshot_frame_html(
            &input.scenario.story,
            vp.width_px,
            head_css_name,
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
        let head_still = match vp.head_still {
            Some(still) => {
                let (stem, ext) = split_name_ext(&still.name, "still", "png");
                Some(pool.insert(
                    AssetRole::StillImage,
                    &format!("{stem}-w{}", vp.width_px),
                    ext,
                    &still.media_type,
                    still.bytes,
                )?)
            }
            None => None,
        };

        let clean_base_html = vp.baseline_html.as_deref().map(strip_script_tags);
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
                let css_name = asset_filename(&css_path);
                let frame = render_snapshot_frame_html(
                    &input.scenario.story,
                    vp.width_px,
                    css_name,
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

        let baseline_still = match vp.baseline_still {
            Some(still) => {
                let (stem, ext) = split_name_ext(&still.name, "still", "png");
                Some(pool.insert(
                    AssetRole::StillImage,
                    &format!("{stem}-w{}", vp.width_px),
                    ext,
                    &still.media_type,
                    still.bytes,
                )?)
            }
            None => None,
        };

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
        pool.insert(role, stem, ext, &item.media_type, item.bytes)?;
    }

    let interactive = if let Some(inter) = input.interactive {
        let loader_text = render_interactive_loader_js();
        let loader_js = pool.insert(
            AssetRole::InteractiveLoader,
            "preview-loader",
            "js",
            "text/javascript; charset=utf-8",
            loader_text.into_bytes(),
        )?;
        let mut inter_bytes = 0u64;
        let (wasm_stem, wasm_ext) = split_name_ext(&inter.wasm.name, "story", "wasm");
        inter_bytes = inter_bytes
            .checked_add(u64::try_from(inter.wasm.bytes.len()).unwrap_or(u64::MAX))
            .ok_or_else(|| "interactive payload byte size overflowed u64".to_owned())?;
        let wasm_asset = pool.insert(
            AssetRole::InteractiveWasm,
            wasm_stem,
            wasm_ext,
            &inter.wasm.media_type,
            inter.wasm.bytes,
        )?;
        let (js_stem, js_ext) = split_name_ext(&inter.entry_js.name, "story", "js");
        inter_bytes = inter_bytes
            .checked_add(u64::try_from(inter.entry_js.bytes.len()).unwrap_or(u64::MAX))
            .ok_or_else(|| "interactive payload byte size overflowed u64".to_owned())?;
        let entry_js = pool.insert(
            AssetRole::InteractiveGlue,
            js_stem,
            js_ext,
            &inter.entry_js.media_type,
            inter.entry_js.bytes,
        )?;
        let mut support = inter.support_files;
        support.sort_by(|a, b| a.name.cmp(&b.name));
        for file in support {
            inter_bytes = inter_bytes
                .checked_add(u64::try_from(file.bytes.len()).unwrap_or(u64::MAX))
                .ok_or_else(|| "interactive payload byte size overflowed u64".to_owned())?;
            let (stem, ext) = split_name_ext(&file.name, "support", "bin");
            pool.insert(
                AssetRole::InteractiveSupport,
                stem,
                ext,
                &file.media_type,
                file.bytes,
            )?;
        }
        Some(InteractiveSpec {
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
    } else {
        None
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

/// Writes a rendered preview bundle (`index.html`, `manifest.json`, and `assets/*`) to `out_dir`.
pub fn write_bundle(out_dir: &Path, bundle: &RenderedBundle) -> Result<(), String> {
    bundle.manifest.validate()?;
    let assets_dir = out_dir.join("assets");
    fs::create_dir_all(&assets_dir)
        .map_err(|e| format!("failed to create {}: {e}", assets_dir.display()))?;

    for (rel_path, bytes) in &bundle.files {
        if !is_safe_relative_asset_path(rel_path) {
            return Err(format!("refusing to write unsafe asset path {rel_path:?}"));
        }
        let Some(name) = rel_path.strip_prefix("assets/") else {
            return Err(format!("refusing to write non-assets path {rel_path:?}"));
        };
        let dest = assets_dir.join(name);
        fs::write(&dest, bytes).map_err(|e| format!("failed to write {}: {e}", dest.display()))?;
    }

    let manifest_path = out_dir.join("manifest.json");
    fs::write(&manifest_path, &bundle.manifest_json)
        .map_err(|e| format!("failed to write {}: {e}", manifest_path.display()))?;

    let index_path = out_dir.join("index.html");
    fs::write(&index_path, &bundle.index_html)
        .map_err(|e| format!("failed to write {}: {e}", index_path.display()))?;

    Ok(())
}

/// Reads and validates `manifest.json` inside `bundle_dir`, enforcing [`MAX_MANIFEST_BYTES`]
/// before loading the file into memory.
pub fn load_manifest(bundle_dir: &Path) -> Result<PreviewManifest, String> {
    let manifest_path = bundle_dir.join("manifest.json");
    let meta = fs::symlink_metadata(&manifest_path)
        .map_err(|e| format!("failed to stat {}: {e}", manifest_path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "{} must be a regular file (symlinks are rejected)",
            manifest_path.display()
        ));
    }
    if meta.len() > u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX) {
        return Err(format!(
            "{} size {} bytes exceeds maximum {MAX_MANIFEST_BYTES}",
            manifest_path.display(),
            meta.len()
        ));
    }
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    PreviewManifest::from_json_str(&raw)
}

/// Verifies every content-addressed asset declared in `manifest` exists as a regular non-symlink
/// file under `bundle_dir` and matches both its declared byte size and `blake3` digest.
pub fn verify_bundle_assets(bundle_dir: &Path, manifest: &PreviewManifest) -> Result<(), String> {
    manifest.validate()?;
    for asset in &manifest.assets {
        let Some(name) = asset.path.strip_prefix("assets/") else {
            return Err(format!("unsafe asset path {:?}", asset.path));
        };
        let full = bundle_dir.join("assets").join(name);
        let meta = fs::symlink_metadata(&full)
            .map_err(|e| format!("missing asset {}: {e}", full.display()))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(format!(
                "asset {} must be a regular file (symlinks are rejected)",
                full.display()
            ));
        }
        if meta.len() != asset.bytes {
            return Err(format!(
                "asset {} size mismatch: expected {} bytes, found {}",
                asset.path,
                asset.bytes,
                meta.len()
            ));
        }
        if meta.len() > MAX_SINGLE_ASSET_BYTES {
            return Err(format!(
                "asset {} size {} exceeds limit {MAX_SINGLE_ASSET_BYTES}",
                asset.path,
                meta.len()
            ));
        }
        let bytes =
            fs::read(&full).map_err(|e| format!("failed to read {}: {e}", full.display()))?;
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

/// Parses a Rune `--script` JSON document (`[...]` or `{"events": [...]}`) into bounded
/// human-readable [`ActionStep`] summaries recorded in the preview bundle.
pub fn parse_action_script_json(raw: &str) -> Result<Vec<ActionStep>, String> {
    if raw.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "script JSON size {} exceeds maximum {MAX_MANIFEST_BYTES}",
            raw.len()
        ));
    }
    let parsed: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid action script JSON: {e}"))?;
    let items = match &parsed {
        Value::Array(arr) => arr,
        Value::Object(map) => map
            .get("events")
            .and_then(Value::as_array)
            .ok_or_else(|| "script JSON object must contain an \"events\" array".to_owned())?,
        _ => {
            return Err("script JSON must be an array of events or {\"events\": [...]}".to_owned());
        }
    };
    if items.len() > MAX_ACTIONS {
        return Err(format!(
            "script contains {} events, exceeding maximum {MAX_ACTIONS}",
            items.len()
        ));
    }

    let mut steps = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("script event [{index}] must be a JSON object"))?;
        let t_secs = match obj.get("t") {
            None | Some(Value::Null) => 0.0,
            Some(v) => v
                .as_f64()
                .ok_or_else(|| format!("script event [{index}] \"t\" must be a number"))?,
        };
        if !(t_secs.is_finite() && (0.0..=86_400.0).contains(&t_secs)) {
            return Err(format!(
                "script event [{index}] \"t\" must be in 0..=86400 seconds; got {t_secs}"
            ));
        }
        let kind = infer_action_kind(obj);
        let target = ["target", "key", "path", "selector", "window"]
            .into_iter()
            .find_map(|k| obj.get(k).and_then(Value::as_str))
            .map(bound_field);
        let detail = summarize_action_detail(obj).map(|s| bound_field(&s));
        steps.push(ActionStep {
            index,
            t_secs,
            kind: bound_field(&kind),
            target,
            detail,
        });
    }
    Ok(steps)
}

fn infer_action_kind(obj: &serde_json::Map<String, Value>) -> String {
    for key in ["kind", "type", "action", "event"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str)
            && !val.trim().is_empty()
        {
            return val.trim().to_owned();
        }
    }
    for known in [
        "mark", "click", "press", "release", "move", "drag", "scroll", "wheel", "text", "paste",
        "resize", "prefer", "wait", "trigger", "key",
    ] {
        if obj.contains_key(known) {
            return known.to_owned();
        }
    }
    "event".to_owned()
}

fn summarize_action_detail(obj: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(mark) = obj.get("mark").and_then(Value::as_str) {
        return Some(format!("mark: {mark}"));
    }
    if let Some(text) = obj.get("text").and_then(Value::as_str) {
        return Some(format!("text: {text:?}"));
    }
    if let (Some(x), Some(y)) = (
        obj.get("x").and_then(Value::as_f64),
        obj.get("y").and_then(Value::as_f64),
    ) && x.is_finite()
        && y.is_finite()
    {
        return Some(format!("({x:.0}, {y:.0})"));
    }
    if let (Some(dx), Some(dy)) = (
        obj.get("dx").and_then(Value::as_f64),
        obj.get("dy").and_then(Value::as_f64),
    ) && dx.is_finite()
        && dy.is_finite()
    {
        return Some(format!("delta ({dx:.0}, {dy:.0})"));
    }
    if let (Some(w), Some(h)) = (
        obj.get("w").and_then(Value::as_f64),
        obj.get("h").and_then(Value::as_f64),
    ) && w.is_finite()
        && h.is_finite()
    {
        return Some(format!("{w:.0}x{h:.0}"));
    }
    if let Some(note) = obj.get("detail").and_then(Value::as_str) {
        return Some(note.to_owned());
    }
    None
}

fn bound_field(raw: &str) -> String {
    let cleaned = raw.replace('\0', "");
    if cleaned.len() <= MAX_TEXT_FIELD_BYTES {
        return cleaned;
    }
    let mut end = 0;
    for (idx, ch) in cleaned.char_indices() {
        let next = idx + ch.len_utf8();
        if next > MAX_TEXT_FIELD_BYTES {
            break;
        }
        end = next;
    }
    cleaned[..end].to_owned()
}

fn asset_filename(rel_path: &str) -> &str {
    rel_path.strip_prefix("assets/").unwrap_or(rel_path)
}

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
