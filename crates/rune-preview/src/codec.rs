#![forbid(unsafe_code)]

//! Deterministic JSON serialization and bounded parsing for [`PreviewManifest`].

use std::fmt::Display;
use std::io::Write as _;

use serde_json::{Map, Value};

use super::manifest::{
    ActionStep, AssetRole, BundleDiffSummary, CapabilitiesSpec, GitMetadata, HandoffMeasurement,
    HashedAsset, InteractiveSpec, MAX_MANIFEST_BYTES, PreviewManifest, PreviewTheme,
    ScenarioMetadata, SecurityPolicy, ViewportAssets, ViewportDiffStats,
};

impl PreviewManifest {
    fn estimate_json_cap(&self) -> usize {
        2048 + self.viewports.len() * 384
            + self.assets.len() * 192
            + self.actions.len() * 128
            + self.diff.viewports.len() * 384
            + self.notes.iter().map(|n| n.len() + 8).sum::<usize>()
    }

    fn render_json(&self) -> PrettyJson {
        let mut j = PrettyJson {
            buf: Vec::with_capacity(self.estimate_json_cap()),
            depth: 0,
            need_comma: false,
            err: None,
        };
        j.write_manifest(self);
        j
    }

    /// Serializes the manifest to a deterministic `serde_json::Value`.
    pub fn to_json_value(&self) -> Value {
        serde_json::from_slice(&self.render_json().buf).unwrap_or(Value::Null)
    }

    /// Serializes the manifest as deterministic pretty-printed JSON with a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String, String> {
        self.validate()?;
        self.render_json().finish()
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
        let manifest = Self {
            format: req_str(obj, "format")?,
            schema_version: req_u32(obj, "schema_version")?,
            scenario: scenario_from_json(req_obj(obj, "scenario")?)?,
            viewport_widths: vec_of(obj, "viewport_widths", |i, v| {
                let n = v
                    .as_u64()
                    .ok_or_else(|| format!("viewport_widths[{i}] must be a u32"))?;
                u32::try_from(n).map_err(|_| format!("viewport_widths[{i}] out of u32 range"))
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

fn as_object<'a>(val: &'a Value, ctx: &str) -> Result<&'a Map<String, Value>, String> {
    val.as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))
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
        .ok_or_else(|| format!("missing required field '{key}'"))?;
    as_object(val, key)
}

/// Parses every element of the array at `key` with `parse(index, element)`.
fn vec_of<T>(
    obj: &Map<String, Value>,
    key: &str,
    parse: impl Fn(usize, &Value) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let arr = req(obj, key, "array", Value::as_array)?;
    arr.iter().enumerate().map(|(i, v)| parse(i, v)).collect()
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
            .ok_or_else(|| format!("{prefix}{key}[{i}] must be a JSON object"))?;
        parse(item)
    })
}

fn str_vec(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    vec_of(obj, key, |i, v| {
        v.as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{key}[{i}] must be a string"))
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

struct PrettyJson {
    buf: Vec<u8>,
    depth: usize,
    need_comma: bool,
    err: Option<serde_json::Error>,
}

impl PrettyJson {
    fn finish(mut self) -> Result<String, String> {
        if let Some(e) = self.err {
            return Err(format!("failed to serialize preview manifest: {e}"));
        }
        self.buf.push(b'\n');
        String::from_utf8(self.buf)
            .map_err(|e| format!("failed to serialize preview manifest: {e}"))
    }

    fn newline_indent(&mut self) {
        self.buf.push(b'\n');
        self.buf.resize(self.buf.len() + 2 * self.depth, b' ');
    }

    fn obj(&mut self, f: impl FnOnce(&mut Self)) {
        self.buf.push(b'{');
        self.depth += 1;
        let prev = std::mem::replace(&mut self.need_comma, false);
        f(self);
        let had = std::mem::replace(&mut self.need_comma, prev);
        self.depth -= 1;
        if had {
            self.newline_indent();
        }
        self.buf.push(b'}');
    }

    fn arr<T>(&mut self, items: &[T], mut f: impl FnMut(&mut Self, &T)) {
        if items.is_empty() {
            self.buf.extend_from_slice(b"[]");
            return;
        }
        self.buf.push(b'[');
        self.depth += 1;
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.buf.push(b',');
            }
            self.newline_indent();
            f(self, item);
        }
        self.depth -= 1;
        self.newline_indent();
        self.buf.push(b']');
    }

    fn field(&mut self, key: &str) {
        if std::mem::replace(&mut self.need_comma, true) {
            self.buf.push(b',');
        }
        self.newline_indent();
        self.buf.push(b'"');
        self.buf.extend_from_slice(key.as_bytes());
        self.buf.extend_from_slice(b"\": ");
    }

    fn write_str(&mut self, s: &str) {
        if let Err(e) = serde_json::to_writer(&mut self.buf, s) {
            self.err.get_or_insert(e);
        }
    }

    fn write_int(&mut self, v: impl Display) {
        write!(self.buf, "{v}").ok();
    }

    fn write_f64(&mut self, v: f64) {
        if !v.is_finite() {
            self.buf.extend_from_slice(b"null");
        } else if let Err(e) = serde_json::to_writer(&mut self.buf, &v) {
            self.err.get_or_insert(e);
        }
    }

    fn str_f(&mut self, k: &str, v: &str) {
        self.field(k);
        self.write_str(v);
    }
    fn opt_f<T>(&mut self, k: &str, v: Option<T>, write: impl FnOnce(&mut Self, T)) {
        self.field(k);
        match v {
            Some(v) => write(self, v),
            None => self.buf.extend_from_slice(b"null"),
        }
    }
    fn opt_str_f(&mut self, k: &str, v: Option<&str>) {
        self.opt_f(k, v, Self::write_str);
    }
    fn int_f(&mut self, k: &str, v: impl Display) {
        self.field(k);
        self.write_int(v);
    }
    fn opt_usize_f(&mut self, k: &str, v: Option<usize>) {
        self.opt_f(k, v, Self::write_int);
    }
    fn bool_f(&mut self, k: &str, v: bool) {
        self.int_f(k, v); // `bool` displays as JSON `true` / `false`.
    }
    fn f64_f(&mut self, k: &str, v: f64) {
        self.field(k);
        self.write_f64(v);
    }
    fn opt_f64_f(&mut self, k: &str, v: Option<f64>) {
        self.opt_f(k, v, Self::write_f64);
    }
    fn obj_f(&mut self, k: &str, f: impl FnOnce(&mut Self)) {
        self.field(k);
        self.obj(f);
    }
    fn arr_f<T>(&mut self, k: &str, items: &[T], f: impl FnMut(&mut Self, &T)) {
        self.field(k);
        self.arr(items, f);
    }

    fn write_manifest(&mut self, m: &PreviewManifest) {
        self.obj(|j| {
            j.arr_f("actions", &m.actions, |j, a| {
                j.obj(|j| {
                    j.opt_str_f("detail", a.detail.as_deref());
                    j.int_f("index", a.index);
                    j.str_f("kind", &a.kind);
                    j.f64_f("t_secs", a.t_secs);
                    j.opt_str_f("target", a.target.as_deref());
                });
            });
            j.arr_f("assets", &m.assets, |j, a| {
                j.obj(|j| {
                    j.str_f("blake3", &a.blake3);
                    j.int_f("bytes", a.bytes);
                    j.str_f("media_type", &a.media_type);
                    j.str_f("path", &a.path);
                    j.str_f("role", a.role.as_str());
                });
            });
            j.obj_f("capabilities", |j| {
                let c = &m.capabilities;
                j.bool_f("baseline_comparison", c.baseline_comparison);
                j.bool_f("interactive_available", c.interactive_available);
                j.str_f("jspi_min_browsers", &c.jspi_min_browsers);
                j.bool_f("multi_window", c.multi_window);
                j.bool_f("requires_credentials", c.requires_credentials);
                j.bool_f("requires_jspi", c.requires_jspi);
                j.bool_f("requires_network", c.requires_network);
                j.bool_f("requires_webgpu", c.requires_webgpu);
                j.bool_f("static_no_js", c.static_no_js);
                j.bool_f("supports_webgl2", c.supports_webgl2);
            });
            j.str_f("chrome_css", &m.chrome_css);
            j.obj_f("diff", |j| write_diff(j, &m.diff));
            j.str_f("format", &m.format);
            j.arr_f("handoff", &m.handoff, |j, h| {
                j.obj(|j| {
                    j.opt_f64_f("browser_cls", h.browser_cls);
                    j.opt_f64_f("first_present_ms", h.first_present_ms);
                    j.str_f("font_pack_id", &h.font_pack_id);
                    j.str_f("note", &h.note);
                    j.int_f("viewport_width_px", h.viewport_width_px);
                    j.opt_f64_f("visual_displacement_px", h.visual_displacement_px);
                });
            });
            j.opt_f("interactive", m.interactive.as_ref(), |j, s| {
                j.obj(|j| {
                    j.str_f("entry_js", &s.entry_js);
                    j.str_f("loader_js", &s.loader_js);
                    j.str_f("mount_id", &s.mount_id);
                    j.bool_f("oversized_warning", s.oversized_warning);
                    j.bool_f("requires_jspi", s.requires_jspi);
                    j.bool_f("requires_webgpu", s.requires_webgpu);
                    j.bool_f("supports_webgl2", s.supports_webgl2);
                    j.int_f("total_bytes", s.total_bytes);
                    j.str_f("wasm_asset", &s.wasm_asset);
                });
            });
            j.arr_f("notes", &m.notes, |j, s| j.write_str(s));
            j.obj_f("scenario", |j| write_scenario(j, &m.scenario));
            j.int_f("schema_version", m.schema_version);
            j.obj_f("security", |j| {
                let s = &m.security;
                j.str_f("frame_csp", &s.frame_csp);
                j.str_f("iframe_sandbox", &s.iframe_sandbox);
                j.str_f("meta_csp", &s.meta_csp);
                j.str_f("origin_isolation_note", &s.origin_isolation_note);
                j.arr_f(
                    "recommended_headers",
                    &s.recommended_headers,
                    |j, (k, v)| {
                        j.obj(|j| {
                            j.str_f("name", k);
                            j.str_f("value", v);
                        });
                    },
                );
                j.str_f("referrer_policy", &s.referrer_policy);
            });
            j.arr_f("viewport_widths", &m.viewport_widths, |j, &w| {
                j.write_int(w)
            });
            j.arr_f("viewports", &m.viewports, write_viewport);
        });
    }
}

fn write_scenario(j: &mut PrettyJson, s: &ScenarioMetadata) {
    j.str_f("fixture_id", &s.fixture_id);
    j.str_f("font_pack_id", &s.font_pack_id);
    j.obj_f("git", |j| {
        j.opt_str_f("baseline_ref", s.git.baseline_ref.as_deref());
        j.opt_str_f("baseline_rev", s.git.baseline_rev.as_deref());
        j.opt_str_f("head_ref", s.git.head_ref.as_deref());
        j.opt_str_f("head_rev", s.git.head_rev.as_deref());
    });
    j.int_f("height_px", s.height_px);
    j.f64_f("scale", f64::from(s.scale));
    j.int_f("seed", s.seed);
    j.str_f("story", &s.story);
    j.str_f("theme", s.theme.as_str());
    j.str_f("title", &s.title);
    j.opt_str_f("variant", s.variant.as_deref());
    j.str_f("virtual_clock", &s.virtual_clock);
}

fn write_viewport(j: &mut PrettyJson, v: &ViewportAssets) {
    j.obj(|j| {
        j.opt_str_f("baseline_css", v.baseline_css.as_deref());
        j.opt_str_f("baseline_html", v.baseline_html.as_deref());
        j.opt_usize_f("baseline_nodes", v.baseline_nodes);
        j.opt_str_f("baseline_still", v.baseline_still.as_deref());
        j.str_f("head_css", &v.head_css);
        j.str_f("head_html", &v.head_html);
        j.int_f("head_nodes", v.head_nodes);
        j.opt_str_f("head_still", v.head_still.as_deref());
        j.int_f("height_px", v.height_px);
        j.int_f("omitted_input_nodes", v.omitted_input_nodes);
        j.int_f("omitted_secure_nodes", v.omitted_secure_nodes);
        j.int_f("width_px", v.width_px);
    });
}

fn write_diff(j: &mut PrettyJson, d: &BundleDiffSummary) {
    j.int_f("changed_viewports", d.changed_viewports);
    j.bool_f("has_baseline", d.has_baseline);
    j.int_f("identical_viewports", d.identical_viewports);
    j.int_f("interactive_transfer_bytes", d.interactive_transfer_bytes);
    j.int_f("reused_asset_bytes", d.reused_asset_bytes);
    j.int_f("reused_asset_count", d.reused_asset_count);
    j.int_f("static_transfer_bytes", d.static_transfer_bytes);
    j.arr_f("viewports", &d.viewports, |j, v| {
        j.obj(|j| {
            j.int_f("added_lines", v.added_lines);
            j.int_f("baseline_css_bytes", v.baseline_css_bytes);
            j.int_f("baseline_html_bytes", v.baseline_html_bytes);
            j.int_f("baseline_nodes", v.baseline_nodes);
            j.int_f("css_byte_delta", v.css_byte_delta);
            j.bool_f("css_identical", v.css_identical);
            j.int_f("head_css_bytes", v.head_css_bytes);
            j.int_f("head_html_bytes", v.head_html_bytes);
            j.int_f("head_nodes", v.head_nodes);
            j.int_f("html_byte_delta", v.html_byte_delta);
            j.bool_f("html_identical", v.html_identical);
            j.int_f("node_delta", v.node_delta);
            j.int_f("removed_lines", v.removed_lines);
            j.arr_f("sample_changes", &v.sample_changes, |j, s| j.write_str(s));
            j.int_f("text_added", v.text_added);
            j.int_f("text_removed", v.text_removed);
            j.int_f("width_px", v.width_px);
        });
    });
}
