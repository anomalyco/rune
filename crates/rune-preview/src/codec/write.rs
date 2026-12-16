//! Deterministic pretty-printed JSON serialization for [`PreviewManifest`].

use std::fmt::Display;
use std::io::Write as _;

use rune_json::{JsonError, JsonWriter, Value, write_escaped_str};

use crate::manifest::{BundleDiffSummary, PreviewManifest, ScenarioMetadata, ViewportAssets};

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

    /// Serializes the manifest to a deterministic [`Value`].
    pub fn to_json_value(&self) -> Value {
        let rendered = self.render_json();
        if rendered.err.is_some() {
            return Value::Null;
        }
        std::str::from_utf8(&rendered.buf)
            .ok()
            .and_then(|s| rune_json::parse_owned(s).ok())
            .unwrap_or(Value::Null)
    }

    /// Serializes the manifest as deterministic pretty-printed JSON with a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String, String> {
        self.validate()?;
        self.render_json().finish()
    }
}

/// Formats the serialize failure out of line: only a failed write pays for the message.
#[cold]
#[inline(never)]
fn serialize_err(e: &dyn Display) -> String {
    format!("failed to serialize preview manifest: {e}")
}

struct PrettyJson {
    buf: Vec<u8>,
    depth: usize,
    need_comma: bool,
    err: Option<JsonError>,
}

impl PrettyJson {
    fn finish(mut self) -> Result<String, String> {
        if let Some(e) = self.err {
            return Err(serialize_err(&e));
        }
        self.buf.push(b'\n');
        String::from_utf8(self.buf).map_err(|e| serialize_err(&e))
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
        write_escaped_str(&mut self.buf, s);
    }

    fn write_int(&mut self, v: impl Display) {
        write!(self.buf, "{v}").ok();
    }

    fn write_f64(&mut self, v: f64) {
        if !v.is_finite() {
            self.buf.extend_from_slice(b"null");
        } else if let Err(e) = JsonWriter::compact(&mut self.buf).f64(v) {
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
