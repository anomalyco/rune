#![forbid(unsafe_code)]

//! Deterministic JSON serialization and bounded parsing for [`PreviewManifest`].
//!
//! Shared across `rune` and `rune-cli` via `#[path]`: must remain free of `crate::` imports
//! (use only `std`, `serde_json`, and `super::`).

use serde_json::{Map, Value, json};

use super::manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, GitMetadata, HandoffMeasurement,
    HashedAsset, InteractiveSpec, MAX_MANIFEST_BYTES, PreviewManifest, PreviewTheme,
    ScenarioMetadata, SecurityPolicy, ViewportAssets, ViewportDiffStats,
};

impl PreviewManifest {
    /// Serializes the manifest to a deterministic `serde_json::Value`.
    pub fn to_json_value(&self) -> Value {
        let mut root = Map::new();
        root.insert("format".to_owned(), Value::String(self.format.clone()));
        root.insert(
            "schema_version".to_owned(),
            Value::Number(self.schema_version.into()),
        );
        root.insert("scenario".to_owned(), scenario_to_json(&self.scenario));
        root.insert(
            "viewport_widths".to_owned(),
            Value::Array(
                self.viewport_widths
                    .iter()
                    .map(|&w| Value::Number(w.into()))
                    .collect(),
            ),
        );
        root.insert(
            "viewports".to_owned(),
            Value::Array(self.viewports.iter().map(viewport_to_json).collect()),
        );
        root.insert(
            "actions".to_owned(),
            Value::Array(self.actions.iter().map(action_to_json).collect()),
        );
        root.insert("diff".to_owned(), diff_to_json(&self.diff));
        root.insert(
            "handoff".to_owned(),
            Value::Array(self.handoff.iter().map(handoff_to_json).collect()),
        );
        root.insert(
            "capabilities".to_owned(),
            capabilities_to_json(&self.capabilities),
        );
        root.insert(
            "interactive".to_owned(),
            match &self.interactive {
                Some(spec) => interactive_to_json(spec),
                None => Value::Null,
            },
        );
        root.insert("security".to_owned(), security_to_json(&self.security));
        root.insert(
            "chrome_css".to_owned(),
            Value::String(self.chrome_css.clone()),
        );
        root.insert(
            "assets".to_owned(),
            Value::Array(self.assets.iter().map(asset_to_json).collect()),
        );
        root.insert(
            "notes".to_owned(),
            Value::Array(self.notes.iter().cloned().map(Value::String).collect()),
        );
        Value::Object(root)
    }

    /// Serializes the manifest as deterministic pretty-printed JSON with a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String, String> {
        self.validate()?;
        let mut text = serde_json::to_string_pretty(&self.to_json_value())
            .map_err(|e| format!("failed to serialize preview manifest: {e}"))?;
        text.push('\n');
        Ok(text)
    }

    /// Parses and validates `manifest.json` text under [`MAX_MANIFEST_BYTES`].
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_MANIFEST_BYTES {
            return Err(format!(
                "manifest size {} bytes exceeds maximum {MAX_MANIFEST_BYTES}",
                raw.len()
            ));
        }
        let val: Value =
            serde_json::from_str(raw).map_err(|e| format!("invalid preview manifest JSON: {e}"))?;
        let obj = as_object(&val, "manifest")?;
        let format = req_str(obj, "format")?;
        let schema_version = req_u32(obj, "schema_version")?;
        let scenario = scenario_from_json(req_obj(obj, "scenario")?)?;
        let viewport_widths = req_array(obj, "viewport_widths")?
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let n = v
                    .as_u64()
                    .ok_or_else(|| format!("viewport_widths[{i}] must be a u32"))?;
                u32::try_from(n).map_err(|_| format!("viewport_widths[{i}] out of u32 range"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let viewports = req_array(obj, "viewports")?
            .iter()
            .enumerate()
            .map(|(i, v)| viewport_from_json(as_object(v, &format!("viewports[{i}]"))?))
            .collect::<Result<Vec<_>, _>>()?;
        let actions = req_array(obj, "actions")?
            .iter()
            .enumerate()
            .map(|(i, v)| action_from_json(as_object(v, &format!("actions[{i}]"))?))
            .collect::<Result<Vec<_>, _>>()?;
        let diff = diff_from_json(req_obj(obj, "diff")?)?;
        let handoff = req_array(obj, "handoff")?
            .iter()
            .enumerate()
            .map(|(i, v)| handoff_from_json(as_object(v, &format!("handoff[{i}]"))?))
            .collect::<Result<Vec<_>, _>>()?;
        let capabilities = capabilities_from_json(req_obj(obj, "capabilities")?)?;
        let interactive = match obj.get("interactive") {
            None | Some(Value::Null) => None,
            Some(v) => Some(interactive_from_json(as_object(v, "interactive")?)?),
        };
        let security = security_from_json(req_obj(obj, "security")?)?;
        let chrome_css = req_str(obj, "chrome_css")?;
        let assets = req_array(obj, "assets")?
            .iter()
            .enumerate()
            .map(|(i, v)| asset_from_json(as_object(v, &format!("assets[{i}]"))?))
            .collect::<Result<Vec<_>, _>>()?;
        let notes = req_array(obj, "notes")?
            .iter()
            .enumerate()
            .map(|(i, v)| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("notes[{i}] must be a string"))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let manifest = Self {
            format,
            schema_version,
            scenario,
            viewport_widths,
            viewports,
            actions,
            diff,
            handoff,
            capabilities,
            interactive,
            security,
            chrome_css,
            assets,
            notes,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

fn num_f64(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn opt_f64_val(value: Option<f64>) -> Value {
    value.map_or(Value::Null, num_f64)
}

fn scenario_to_json(s: &ScenarioMetadata) -> Value {
    json!({
        "story": s.story,
        "title": s.title,
        "variant": s.variant,
        "fixture_id": s.fixture_id,
        "font_pack_id": s.font_pack_id,
        "seed": s.seed,
        "virtual_clock": s.virtual_clock,
        "theme": s.theme.as_str(),
        "scale": num_f64(f64::from(s.scale)),
        "height_px": s.height_px,
        "git": {
            "baseline_rev": s.git.baseline_rev,
            "head_rev": s.git.head_rev,
            "baseline_ref": s.git.baseline_ref,
            "head_ref": s.git.head_ref,
        },
    })
}

fn viewport_to_json(v: &ViewportAssets) -> Value {
    json!({
        "width_px": v.width_px,
        "height_px": v.height_px,
        "head_html": v.head_html,
        "head_css": v.head_css,
        "head_still": v.head_still,
        "baseline_html": v.baseline_html,
        "baseline_css": v.baseline_css,
        "baseline_still": v.baseline_still,
        "head_nodes": v.head_nodes,
        "baseline_nodes": v.baseline_nodes,
        "omitted_input_nodes": v.omitted_input_nodes,
        "omitted_secure_nodes": v.omitted_secure_nodes,
    })
}

fn action_to_json(a: &ActionStep) -> Value {
    json!({
        "index": a.index,
        "t_secs": num_f64(a.t_secs),
        "kind": a.kind,
        "target": a.target,
        "detail": a.detail,
    })
}

fn vp_diff_to_json(d: &ViewportDiffStats) -> Value {
    json!({
        "width_px": d.width_px,
        "head_nodes": d.head_nodes,
        "baseline_nodes": d.baseline_nodes,
        "node_delta": d.node_delta,
        "head_html_bytes": d.head_html_bytes,
        "baseline_html_bytes": d.baseline_html_bytes,
        "html_byte_delta": d.html_byte_delta,
        "head_css_bytes": d.head_css_bytes,
        "baseline_css_bytes": d.baseline_css_bytes,
        "css_byte_delta": d.css_byte_delta,
        "html_identical": d.html_identical,
        "css_identical": d.css_identical,
        "added_lines": d.added_lines,
        "removed_lines": d.removed_lines,
        "text_added": d.text_added,
        "text_removed": d.text_removed,
        "sample_changes": d.sample_changes,
    })
}

fn diff_to_json(d: &BundleDiffSummary) -> Value {
    json!({
        "has_baseline": d.has_baseline,
        "identical_viewports": d.identical_viewports,
        "changed_viewports": d.changed_viewports,
        "reused_asset_count": d.reused_asset_count,
        "reused_asset_bytes": d.reused_asset_bytes,
        "static_transfer_bytes": d.static_transfer_bytes,
        "interactive_transfer_bytes": d.interactive_transfer_bytes,
        "viewports": d.viewports.iter().map(vp_diff_to_json).collect::<Vec<_>>(),
    })
}

fn handoff_to_json(h: &HandoffMeasurement) -> Value {
    json!({
        "viewport_width_px": h.viewport_width_px,
        "font_pack_id": h.font_pack_id,
        "visual_displacement_px": opt_f64_val(h.visual_displacement_px),
        "browser_cls": opt_f64_val(h.browser_cls),
        "first_present_ms": opt_f64_val(h.first_present_ms),
        "note": h.note,
    })
}

fn capabilities_to_json(c: &CapabilitiesSpec) -> Value {
    json!({
        "static_no_js": c.static_no_js,
        "baseline_comparison": c.baseline_comparison,
        "interactive_available": c.interactive_available,
        "requires_network": c.requires_network,
        "requires_credentials": c.requires_credentials,
        "requires_jspi": c.requires_jspi,
        "requires_webgpu": c.requires_webgpu,
        "supports_webgl2": c.supports_webgl2,
        "multi_window": c.multi_window,
        "jspi_min_browsers": c.jspi_min_browsers,
    })
}

fn interactive_to_json(s: &InteractiveSpec) -> Value {
    json!({
        "entry_js": s.entry_js,
        "wasm_asset": s.wasm_asset,
        "loader_js": s.loader_js,
        "total_bytes": s.total_bytes,
        "requires_jspi": s.requires_jspi,
        "requires_webgpu": s.requires_webgpu,
        "supports_webgl2": s.supports_webgl2,
        "oversized_warning": s.oversized_warning,
        "mount_id": s.mount_id,
    })
}

fn security_to_json(s: &SecurityPolicy) -> Value {
    let headers: Vec<Value> = s
        .recommended_headers
        .iter()
        .map(|(k, v)| json!({ "name": k, "value": v }))
        .collect();
    json!({
        "meta_csp": s.meta_csp,
        "frame_csp": s.frame_csp,
        "iframe_sandbox": s.iframe_sandbox,
        "referrer_policy": s.referrer_policy,
        "recommended_headers": headers,
        "origin_isolation_note": s.origin_isolation_note,
    })
}

fn asset_to_json(a: &HashedAsset) -> Value {
    json!({
        "path": a.path,
        "blake3": a.blake3,
        "bytes": a.bytes,
        "media_type": a.media_type,
        "role": a.role.as_str(),
    })
}

fn as_object<'a>(val: &'a Value, ctx: &str) -> Result<&'a Map<String, Value>, String> {
    val.as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))
}

fn req_obj<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Map<String, Value>, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| format!("missing required field '{key}'"))?;
    as_object(val, key)
}

fn req_array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>, String> {
    obj.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing or non-array field '{key}'"))
}

fn req_str(obj: &Map<String, Value>, key: &str) -> Result<String, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing or non-string field '{key}'"))
}

fn opt_str(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("field '{key}' must be a string or null")),
    }
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("missing or non-boolean field '{key}'"))
}

fn req_u64(obj: &Map<String, Value>, key: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing or non-unsigned-integer field '{key}'"))
}

fn req_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, String> {
    obj.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("missing or non-integer field '{key}'"))
}

fn req_u32(obj: &Map<String, Value>, key: &str) -> Result<u32, String> {
    let n = req_u64(obj, key)?;
    u32::try_from(n).map_err(|_| format!("field '{key}' out of u32 range: {n}"))
}

fn req_usize(obj: &Map<String, Value>, key: &str) -> Result<usize, String> {
    let n = req_u64(obj, key)?;
    usize::try_from(n).map_err(|_| format!("field '{key}' out of usize range: {n}"))
}

fn opt_usize(obj: &Map<String, Value>, key: &str) -> Result<Option<usize>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| format!("field '{key}' must be an unsigned integer or null"))?;
            usize::try_from(n)
                .map(Some)
                .map_err(|_| format!("field '{key}' out of usize range: {n}"))
        }
    }
}

fn req_f64(obj: &Map<String, Value>, key: &str) -> Result<f64, String> {
    obj.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing or non-numeric field '{key}'"))
}

fn opt_f64(obj: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("field '{key}' must be a number or null")),
    }
}

fn scenario_from_json(obj: &Map<String, Value>) -> Result<ScenarioMetadata, String> {
    let git_obj = req_obj(obj, "git")?;
    let scale_f64 = req_f64(obj, "scale")?;
    Ok(ScenarioMetadata {
        story: req_str(obj, "story")?,
        title: req_str(obj, "title")?,
        variant: opt_str(obj, "variant")?,
        fixture_id: req_str(obj, "fixture_id")?,
        font_pack_id: req_str(obj, "font_pack_id")?,
        seed: req_u64(obj, "seed")?,
        virtual_clock: req_str(obj, "virtual_clock")?,
        theme: PreviewTheme::parse(&req_str(obj, "theme")?)?,
        scale: scale_f64 as f32,
        height_px: req_u32(obj, "height_px")?,
        git: GitMetadata {
            baseline_rev: opt_str(git_obj, "baseline_rev")?,
            head_rev: opt_str(git_obj, "head_rev")?,
            baseline_ref: opt_str(git_obj, "baseline_ref")?,
            head_ref: opt_str(git_obj, "head_ref")?,
        },
    })
}

fn viewport_from_json(obj: &Map<String, Value>) -> Result<ViewportAssets, String> {
    Ok(ViewportAssets {
        width_px: req_u32(obj, "width_px")?,
        height_px: req_u32(obj, "height_px")?,
        head_html: req_str(obj, "head_html")?,
        head_css: req_str(obj, "head_css")?,
        head_still: opt_str(obj, "head_still")?,
        baseline_html: opt_str(obj, "baseline_html")?,
        baseline_css: opt_str(obj, "baseline_css")?,
        baseline_still: opt_str(obj, "baseline_still")?,
        head_nodes: req_usize(obj, "head_nodes")?,
        baseline_nodes: opt_usize(obj, "baseline_nodes")?,
        omitted_input_nodes: req_usize(obj, "omitted_input_nodes")?,
        omitted_secure_nodes: req_usize(obj, "omitted_secure_nodes")?,
    })
}

fn action_from_json(obj: &Map<String, Value>) -> Result<ActionStep, String> {
    Ok(ActionStep {
        index: req_usize(obj, "index")?,
        t_secs: req_f64(obj, "t_secs")?,
        kind: req_str(obj, "kind")?,
        target: opt_str(obj, "target")?,
        detail: opt_str(obj, "detail")?,
    })
}

fn vp_diff_from_json(obj: &Map<String, Value>) -> Result<ViewportDiffStats, String> {
    let sample_changes = req_array(obj, "sample_changes")?
        .iter()
        .enumerate()
        .map(|(i, v)| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("sample_changes[{i}] must be a string"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ViewportDiffStats {
        width_px: req_u32(obj, "width_px")?,
        head_nodes: req_usize(obj, "head_nodes")?,
        baseline_nodes: req_usize(obj, "baseline_nodes")?,
        node_delta: req_i64(obj, "node_delta")?,
        head_html_bytes: req_u64(obj, "head_html_bytes")?,
        baseline_html_bytes: req_u64(obj, "baseline_html_bytes")?,
        html_byte_delta: req_i64(obj, "html_byte_delta")?,
        head_css_bytes: req_u64(obj, "head_css_bytes")?,
        baseline_css_bytes: req_u64(obj, "baseline_css_bytes")?,
        css_byte_delta: req_i64(obj, "css_byte_delta")?,
        html_identical: req_bool(obj, "html_identical")?,
        css_identical: req_bool(obj, "css_identical")?,
        added_lines: req_usize(obj, "added_lines")?,
        removed_lines: req_usize(obj, "removed_lines")?,
        text_added: req_usize(obj, "text_added")?,
        text_removed: req_usize(obj, "text_removed")?,
        sample_changes,
    })
}

fn diff_from_json(obj: &Map<String, Value>) -> Result<BundleDiffSummary, String> {
    let viewports = req_array(obj, "viewports")?
        .iter()
        .enumerate()
        .map(|(i, v)| vp_diff_from_json(as_object(v, &format!("diff.viewports[{i}]"))?))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(BundleDiffSummary {
        has_baseline: req_bool(obj, "has_baseline")?,
        identical_viewports: req_usize(obj, "identical_viewports")?,
        changed_viewports: req_usize(obj, "changed_viewports")?,
        reused_asset_count: req_usize(obj, "reused_asset_count")?,
        reused_asset_bytes: req_u64(obj, "reused_asset_bytes")?,
        static_transfer_bytes: req_u64(obj, "static_transfer_bytes")?,
        interactive_transfer_bytes: req_u64(obj, "interactive_transfer_bytes")?,
        viewports,
    })
}

fn handoff_from_json(obj: &Map<String, Value>) -> Result<HandoffMeasurement, String> {
    Ok(HandoffMeasurement {
        viewport_width_px: req_u32(obj, "viewport_width_px")?,
        font_pack_id: req_str(obj, "font_pack_id")?,
        visual_displacement_px: opt_f64(obj, "visual_displacement_px")?,
        browser_cls: opt_f64(obj, "browser_cls")?,
        first_present_ms: opt_f64(obj, "first_present_ms")?,
        note: req_str(obj, "note")?,
    })
}

fn capabilities_from_json(obj: &Map<String, Value>) -> Result<CapabilitiesSpec, String> {
    Ok(CapabilitiesSpec {
        static_no_js: req_bool(obj, "static_no_js")?,
        baseline_comparison: req_bool(obj, "baseline_comparison")?,
        interactive_available: req_bool(obj, "interactive_available")?,
        requires_network: req_bool(obj, "requires_network")?,
        requires_credentials: req_bool(obj, "requires_credentials")?,
        requires_jspi: req_bool(obj, "requires_jspi")?,
        requires_webgpu: req_bool(obj, "requires_webgpu")?,
        supports_webgl2: req_bool(obj, "supports_webgl2")?,
        multi_window: req_bool(obj, "multi_window")?,
        jspi_min_browsers: req_str(obj, "jspi_min_browsers")?,
    })
}

fn interactive_from_json(obj: &Map<String, Value>) -> Result<InteractiveSpec, String> {
    Ok(InteractiveSpec {
        entry_js: req_str(obj, "entry_js")?,
        wasm_asset: req_str(obj, "wasm_asset")?,
        loader_js: req_str(obj, "loader_js")?,
        total_bytes: req_u64(obj, "total_bytes")?,
        requires_jspi: req_bool(obj, "requires_jspi")?,
        requires_webgpu: req_bool(obj, "requires_webgpu")?,
        supports_webgl2: req_bool(obj, "supports_webgl2")?,
        oversized_warning: req_bool(obj, "oversized_warning")?,
        mount_id: req_str(obj, "mount_id")?,
    })
}

fn security_from_json(obj: &Map<String, Value>) -> Result<SecurityPolicy, String> {
    let recommended_headers = req_array(obj, "recommended_headers")?
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let h = as_object(v, &format!("security.recommended_headers[{i}]"))?;
            Ok((req_str(h, "name")?, req_str(h, "value")?))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(SecurityPolicy {
        meta_csp: req_str(obj, "meta_csp")?,
        frame_csp: req_str(obj, "frame_csp")?,
        iframe_sandbox: req_str(obj, "iframe_sandbox")?,
        referrer_policy: req_str(obj, "referrer_policy")?,
        recommended_headers,
        origin_isolation_note: req_str(obj, "origin_isolation_note")?,
    })
}

fn asset_from_json(obj: &Map<String, Value>) -> Result<HashedAsset, String> {
    Ok(HashedAsset {
        path: req_str(obj, "path")?,
        blake3: req_str(obj, "blake3")?,
        bytes: req_u64(obj, "bytes")?,
        media_type: req_str(obj, "media_type")?,
        role: AssetRole::parse(&req_str(obj, "role")?)?,
    })
}
