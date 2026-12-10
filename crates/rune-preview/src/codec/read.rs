//! Bounded manifest parsing for [`PreviewManifest`].

use serde_json::{Map, Value};

use crate::manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, GitMetadata, HandoffMeasurement,
    HashedAsset, InteractiveSpec, MAX_MANIFEST_BYTES, PreviewManifest, PreviewTheme,
    ScenarioMetadata, SecurityPolicy, ViewportAssets, ViewportDiffStats,
};

impl PreviewManifest {
    /// Parses and validates `manifest.json` text under [`MAX_MANIFEST_BYTES`].
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_MANIFEST_BYTES {
            return Err(read_err(format_args!(
                "manifest size {} bytes exceeds maximum {MAX_MANIFEST_BYTES}",
                raw.len()
            )));
        }
        let val: Value =
            serde_json::from_str(raw).map_err(|e| read_err(format_args!("invalid preview manifest JSON: {e}")))?;
        let obj = as_object(&val, "manifest")?;
        let manifest = Self {
            format: req_str(obj, "format")?,
            schema_version: req_u32(obj, "schema_version")?,
            scenario: scenario_from_json(req_obj(obj, "scenario")?)?,
            viewport_widths: vec_of(obj, "viewport_widths", |i, v| {
                let n = v
                    .as_u64()
                    .ok_or_else(|| read_err(format_args!("viewport_widths[{i}] must be a u32")))?;
                u32::try_from(n).map_err(|_| read_err(format_args!("viewport_widths[{i}] out of u32 range")))
            })?,
            viewports: obj_vec(obj, "", "viewports", viewport_from_json)?,
            actions: obj_vec(obj, "", "actions", action_from_json)?,
            diff: diff_from_json(req_obj(obj, "diff")?)?,
            handoff: obj_vec(obj, "", "handoff", handoff_from_json)?,
            capabilities: capabilities_from_json(req_obj(obj, "capabilities")?)?,
            interactive: opt(obj, "interactive", "", Some)?
                .map(|v| interactive_from_json(as_object(v, "interactive")?))
                .transpose()?,
            security: security_from_json(req_obj(obj, "security")?)?,
            chrome_css: req_str(obj, "chrome_css")?,
            assets: obj_vec(obj, "", "assets", asset_from_json)?,
            notes: str_vec(obj, "notes")?,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

/// Formats a rejected manifest value out of line: only a bad manifest pays for the message.
#[cold]
#[inline(never)]
fn read_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

fn as_object<'a>(val: &'a Value, ctx: &str) -> Result<&'a Map<String, Value>, String> {
    val.as_object()
        .ok_or_else(|| read_err(format_args!("{ctx} must be a JSON object")))
}

#[cold]
#[inline(never)]
fn missing_field_err(kind: &str, key: &str) -> String {
    format!("missing or non-{kind} field '{key}'")
}

#[cold]
#[inline(never)]
fn nullable_field_err(key: &str, kind: &str) -> String {
    format!("field '{key}' must be {kind} or null")
}

#[cold]
#[inline(never)]
fn out_of_range_err(key: &str, ty: &str, n: u64) -> String {
    format!("field '{key}' out of {ty} range: {n}")
}

fn req_obj<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Map<String, Value>, String> {
    let val = obj
        .get(key)
        .ok_or_else(|| read_err(format_args!("missing required field '{key}'")))?;
    as_object(val, key)
}

/// Parses every element of the array at `key` with `parse(index, element)`.
fn vec_of<T>(
    obj: &Map<String, Value>,
    key: &str,
    parse: impl Fn(usize, &Value) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let arr = req(obj, key, "array", Value::as_array)?;
    let mut out = Vec::with_capacity(arr.len());
    for (i, v) in arr.iter().enumerate() {
        out.push(parse(i, v)?);
    }
    Ok(out)
}

/// Parses the object array at `key`, labelling element errors `{prefix}{key}[i]`.
fn obj_vec<T>(
    obj: &Map<String, Value>,
    prefix: &str,
    key: &str,
    parse: impl Fn(&Map<String, Value>) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    vec_of(obj, key, |i, v| {
        // Label the element only on failure: no per-element `format!` on the success path.
        let item = v
            .as_object()
            .ok_or_else(|| read_err(format_args!("{prefix}{key}[{i}] must be a JSON object")))?;
        parse(item)
    })
}

fn str_vec(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    vec_of(obj, key, |i, v| {
        v.as_str()
            .map(str::to_owned)
            .ok_or_else(|| read_err(format_args!("{key}[{i}] must be a string")))
    })
}

fn req<'a, T>(
    obj: &'a Map<String, Value>,
    key: &str,
    kind: &str,
    get: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<T, String> {
    obj.get(key)
        .and_then(get)
        .ok_or_else(|| missing_field_err(kind, key))
}

fn req_str(obj: &Map<String, Value>, key: &str) -> Result<String, String> {
    req(obj, key, "string", |v| v.as_str().map(str::to_owned))
}

fn opt<'a, T>(
    obj: &'a Map<String, Value>,
    key: &str,
    kind: &str,
    get: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<Option<T>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => get(v)
            .map(Some)
            .ok_or_else(|| nullable_field_err(key, kind)),
    }
}

fn opt_str(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    opt(obj, key, "a string", |v| v.as_str().map(str::to_owned))
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, String> {
    req(obj, key, "boolean", Value::as_bool)
}

fn req_u64(obj: &Map<String, Value>, key: &str) -> Result<u64, String> {
    req(obj, key, "unsigned-integer", Value::as_u64)
}

fn req_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, String> {
    req(obj, key, "integer", Value::as_i64)
}

fn req_u32(obj: &Map<String, Value>, key: &str) -> Result<u32, String> {
    let n = req_u64(obj, key)?;
    u32::try_from(n).map_err(|_| out_of_range_err(key, "u32", n))
}

fn req_usize(obj: &Map<String, Value>, key: &str) -> Result<usize, String> {
    let n = req_u64(obj, key)?;
    usize::try_from(n).map_err(|_| out_of_range_err(key, "usize", n))
}

fn opt_usize(obj: &Map<String, Value>, key: &str) -> Result<Option<usize>, String> {
    opt(obj, key, "an unsigned integer", Value::as_u64)?
        .map(|n| usize::try_from(n).map_err(|_| out_of_range_err(key, "usize", n)))
        .transpose()
}

fn req_f64(obj: &Map<String, Value>, key: &str) -> Result<f64, String> {
    req(obj, key, "numeric", Value::as_f64)
}

fn opt_f64(obj: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    opt(obj, key, "a number", Value::as_f64)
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
    let sample_changes = str_vec(obj, "sample_changes")?;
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
    let viewports = obj_vec(obj, "diff.", "viewports", vp_diff_from_json)?;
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
    let recommended_headers = obj_vec(obj, "security.", "recommended_headers", |h| {
        Ok((req_str(h, "name")?, req_str(h, "value")?))
    })?;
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
