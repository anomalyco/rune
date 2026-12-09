//! A page's static first frame (`--html`): the laid-out scene as HTML elements with CSS taken
//! from each element's flexbox style, paint and text, so the browser draws the same page before
//! the wasm arrives, and readers, crawlers and link previews see real text, headings and links.
//! The layout stays the browser's (flex, percentages, wrapping), so it holds between the widths
//! it was taken at; `page` folds several widths into `@media` rules.

use std::fmt::Write;

use taffy::style::{CompactLength, Display, Position, Style};

use super::*;
use crate::a11y::roles;
use crate::runtime::web_a11y::anchor_id;

mod css;
mod deco;
mod page;
pub(crate) use page::{page, page_with_count};

/// One element of the exported tree, in document order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExportNode {
    pub path: String,
    pub depth: usize,
    pub tag: &'static str,
    /// Attributes besides `class`, already escaped: ` id="views" href="…"`.
    pub attrs: String,
    /// Inner HTML for text and shapes; children follow otherwise.
    pub inner: String,
    /// CSS declarations, property then value.
    pub decls: Vec<(&'static str, String)>,
    /// Laid-out width in points, which an image's `sizes` follows across widths.
    pub width: f32,
    /// A text element: its children are inline runs, not elements.
    pub text: bool,
}

pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

impl RuntimeCore {
    /// Counts visible, non-exiting subtrees whose interactive content is omitted by
    /// [`Self::export_nodes`] because they are non-secure editable text inputs (exported only as
    /// inert layout-box placeholders) or secure elements (excluded entirely):
    /// `(input_subtrees, secure_subtrees)`.
    pub(crate) fn export_omitted_counts(&self) -> (usize, usize) {
        let mut inputs = 0usize;
        let mut secure = 0usize;
        let mut i = 0usize;
        while i < self.tree.nodes.len() {
            let n = &self.tree.nodes[i];
            let end = self.subtree_end(i);
            if !self.allowed(i) || n.hidden || self.subtree_exiting(i) || n.vis.opacity <= 0.01 {
                i = end;
                continue;
            }
            if n.is_secure() {
                secure += 1;
                i = end;
                continue;
            }
            if n.input.is_some() {
                inputs += 1;
                i = end;
                continue;
            }
            i += 1;
        }
        (inputs, secure)
    }

    /// The visible scene as `ExportNode`s: what `--html` writes for one width.
    pub(crate) fn export_nodes(&self) -> Vec<ExportNode> {
        self.export_subtree(0)
    }

    /// The staged playground story's subtree as `ExportNode`s (omitting playground chrome),
    /// matching the root styling of [`Self::export_nodes`].
    pub(crate) fn export_stage_nodes(&self) -> Vec<ExportNode> {
        self.export_subtree(self.app_root())
    }

    fn export_subtree(&self, root: usize) -> Vec<ExportNode> {
        let mut out = Vec::new();
        if root >= self.tree.nodes.len() { return out; }
        let limit = if root == 0 { self.tree.nodes.len() } else { self.subtree_end(root) };
        // Ancestors' tags, to keep inline content inside links, headings and buttons.
        let mut stack: Vec<(usize, &'static str)> = Vec::new();
        let selects = self.page_text_selects();
        let mut i = root;
        while i < limit {
            let n = &self.tree.nodes[i];
            let end = self.subtree_end(i);
            while stack.last().is_some_and(|&(e, _)| i >= e) { stack.pop(); }
            if !self.allowed(i) || n.hidden || self.subtree_exiting(i) || n.vis.opacity <= 0.01 || n.is_secure() {
                i = end;
                continue;
            }
            let inline = stack.iter().any(|&(_, t)| matches!(t, "a" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "span" | "p"));
            if n.input.is_some() {
                out.push(self.export_input_placeholder(i, stack.len(), inline, i == root));
                i = end;
                continue;
            }
            let mut node = self.export_node(i, stack.len(), inline, i == root);
            // A page's text selects as the live mirror's will, once the wasm takes over: not
            // inside a control, unless it's `El::selectable`.
            if let Some(&on) = selects.get(i) {
                let parent = i == root || n.parent().is_none_or(|p| selects[p]);
                let explicit = n.text_spec().is_some_and(|t| t.selectable);
                let value = match (on, parent, explicit) {
                    (false, true, false) => Some("none"),
                    (false, false, true) => Some("text"),
                    _ => None,
                };
                if let Some(v) = value {
                    node.decls.push(("-webkit-user-select", v.into()));
                    node.decls.push(("user-select", v.into()));
                }
            }
            stack.push((end, node.tag));
            out.push(node);
            // Shapes and text carry their content; an image has none.
            if out.last().is_some_and(|e| e.tag == "img") { i = end; stack.pop(); continue; }
            i += 1;
        }
        out
    }

    /// Exports a visible, non-secure text field as an inert, non-focusable, size/style-only
    /// placeholder box so sibling layout stays aligned before the live canvas takes over.
    /// Never reads model text, preedit, placeholder text, children, or measured layout size.
    fn export_input_placeholder(&self, i: usize, depth: usize, inline: bool, root: bool) -> ExportNode {
        let n = &self.tree.nodes[i];
        let tag = if inline { "span" } else { "div" };
        let style = self.commit.layout.style(n.taffy).to_style();
        let mut decls = css::layout(&style, root);
        let fallback_h = if root {
            None
        } else if let Some((h, css_val)) = input_fallback_min_height(&style, n.text_spec()) {
            decls.push(("min-height", css_val));
            Some(h)
        } else {
            None
        };
        let paint_size = (
            public_box_dim(
                style.size.width.into_raw(),
                style.min_size.width.into_raw(),
                style.max_size.width.into_raw(),
            ),
            public_box_dim(
                style.size.height.into_raw(),
                style.min_size.height.into_raw(),
                style.max_size.height.into_raw(),
            )
            .max(fallback_h.unwrap_or(0.0)),
        );
        css::paint(&n.vis, paint_size, self.host.system_reduced_transparency, &mut decls);
        ExportNode {
            path: n.path.to_string(),
            depth,
            tag,
            attrs: " aria-hidden=\"true\"".to_owned(),
            inner: String::new(),
            decls,
            width: 0.0,
            text: false,
        }
    }

    fn export_node(&self, i: usize, depth: usize, inline: bool, root: bool) -> ExportNode {
        let n = &self.tree.nodes[i];
        let mut attrs = String::new();
        let mut inner = String::new();
        let href = n.a11y.more.as_ref().and_then(|m| m.href.as_deref()).and_then(|u| crate::open_url::check_href(u).ok());
        let label = n.label.as_deref().filter(|s| !s.trim().is_empty());
        let pixels = n.vis.cold.pixels.as_ref().filter(|_| n.vis.cold.pixels_wrap.is_none() && i + 1 == self.subtree_end(i));
        let web_img = n.vis.cold.web_image.as_deref().filter(|_| i + 1 == self.subtree_end(i));
        let pixels_url = pixels.and_then(|p| p.source_url()).or_else(|| web_img.map(|w| w.url.as_ref()));
        let list_start = (n.role() == "list")
            .then(|| n.a11y.more.as_deref().and_then(|m| m.list_start))
            .flatten();
        let tag: &'static str = if list_start.is_some() {
            "ol"
        } else if let Some(t) = roles::container_tag(n.role()) {
            t
        } else if href.is_some() {
            "a"
        } else if n.role() == "heading" {
            ["h1", "h2", "h3", "h4", "h5", "h6"][n.a11y.level.unwrap_or(2).clamp(1, 6) as usize - 1]
        } else if pixels_url.is_some() {
            "img"
        } else if n.text().is_some() {
            if inline { "span" } else { "p" }
        } else if inline {
            "span"
        } else {
            "div"
        };
        if (matches!(tag, "a" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") || roles::container_tag(n.role()).is_some())
            && let Some(id) = anchor_id(n.key.as_deref())
        {
            write!(attrs, " id=\"{id}\"").ok();
        }
        if let Some(start) = list_start.filter(|&s| s != 1) { write!(attrs, " start=\"{start}\"").ok(); }
        let mut has_aria_role = false;
        if let Some(role) = roles::container_aria(n.role()) {
            write!(attrs, " role=\"{role}\"").ok();
            has_aria_role = true;
        }
        if let Some(h) = &href { write!(attrs, " href=\"{}\"", escape(h)).ok(); }
        let help_label = label.is_none()
            .then(|| self.a11y_help_name(i))
            .flatten();
        if let Some(url) = pixels_url {
            let [x0, y0, x1, y1] = n.target;
            let alt = label.or(help_label.as_deref()).unwrap_or("");
            write!(attrs, " src=\"{}\" alt=\"{}\" width=\"{}\" height=\"{}\" decoding=\"async\"",
                escape(url), escape(alt), (x1 - x0).round(), (y1 - y0).round()).ok();
            // `page` adds `sizes`, which needs every width.
            if let Some(set) = pixels.and_then(|p| p.source_set()) { write!(attrs, " srcset=\"{}\"", escape(set)).ok(); }
            // Images below the first screen wait until the reader scrolls near them.
            if y0 > 900.0 { attrs.push_str(" loading=\"lazy\""); }
        } else if let Some(l) = label.filter(|_| n.text().is_none() && tag != "a") {
            let role = if matches!(n.role(), "image" | "img") {
                has_aria_role = true;
                " role=\"img\""
            } else {
                ""
            };
            write!(attrs, "{role} aria-label=\"{}\"", escape(l)).ok();
        } else if let Some(h) = help_label.as_deref().filter(|_| {
            n.text().is_none()
                && (tag == "a"
                    || n.role() == "button"
                    || matches!(n.role(), "image" | "img")
                    || n.role() == "progressbar"
                    || roles::web_control_role(n.role()).is_some())
                && self.descendant_label(i, self.subtree_end(i)).is_empty()
        }) {
            let role = if matches!(n.role(), "image" | "img") {
                has_aria_role = true;
                " role=\"img\""
            } else {
                ""
            };
            write!(attrs, "{role} aria-label=\"{}\"", escape(h)).ok();
        }
        if !n.a11y.hidden && let Some(rd) = self.a11y_role_description(i) {
            let implicit_role = !matches!(tag, "div" | "span");
            if !implicit_role && !has_aria_role {
                let extra_role = if n.role() == "group" && n.a11y.explicit_group {
                    Some("group")
                } else if n.role() == "button" {
                    Some("button")
                } else if n.role() == "progressbar" {
                    Some("progressbar")
                } else if matches!(n.role(), "image" | "img") {
                    Some("img")
                } else {
                    roles::web_control_role(n.role())
                };
                if let Some(role) = extra_role {
                    write!(attrs, " role=\"{role}\"").ok();
                    has_aria_role = true;
                }
            }
            if implicit_role || has_aria_role {
                write!(attrs, " aria-roledescription=\"{}\"", escape(rd)).ok();
            }
        }
        if !n.a11y.hidden && let Some(cur) = n.a11y.more.as_deref().and_then(|m| m.current) {
            write!(attrs, " aria-current=\"{}\"", cur.as_aria()).ok();
        }
        if !n.a11y.hidden
            && let Some(ti) = n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty())
        {
            write!(attrs, " {}=\"{}\"", self.test_id_attribute(), escape(ti)).ok();
        }
        if n.a11y.hidden || n.role() == "list-marker" { attrs.push_str(" aria-hidden=\"true\""); }
        let mut decls = css::layout(&self.commit.layout.style(n.taffy).to_style(), root);
        let [x0, y0, x1, y1] = n.target;
        css::paint(&n.vis, (x1 - x0, y1 - y0), self.host.system_reduced_transparency, &mut decls);
        if let Some(spec) = n.text_spec().filter(|t| !t.redacted && !n.is_secure()) {
            css::text(spec, &mut decls);
            inner = css::text_html(spec, n.input.as_deref());
        } else if let Some(shape) = n.vis.resolve_shape([x1 - x0, y1 - y0], self.env.scale, crate::el::PassiveShapeMode::Peek) {
            inner = css::svg(&shape, (x1 - x0, y1 - y0));
        }
        if tag == "img" {
            let fit = if let Some(w) = web_img {
                crate::web_image::css_fit(w.fit, n.vis.cold.surface_place.unscaled)
            } else {
                crate::web_image::css_fit(n.vis.cold.pixels_fit, n.vis.cold.surface_place.unscaled)
            };
            decls.push(("object-fit", fit.into()));
            let pos = crate::web_image::css_position(n.vis.cold.surface_place.anchor);
            if pos != "50% 50%" {
                decls.push(("object-position", pos.into()));
            }
            if n.vis.cold.image_filter == crate::ImageFilter::Nearest {
                decls.push(("image-rendering", "pixelated".into()));
            }
        }
        ExportNode { path: n.path.to_string(), depth, tag, attrs, inner, decls, width: x1 - x0, text: n.text().is_some() }
    }
}

fn fixed_px(raw: CompactLength) -> Option<f32> {
    if raw.tag() == CompactLength::LENGTH_TAG {
        let v = raw.value();
        if v.is_finite() {
            return Some(v.max(0.0));
        }
    }
    None
}

/// Box dimension derived strictly from authored fixed lengths so `css::paint` (radial
/// gradients, `slant`) never reflects content-measured input width or height.
fn public_box_dim(size: CompactLength, min_size: CompactLength, max_size: CompactLength) -> f32 {
    let mut v = fixed_px(size).unwrap_or(0.0);
    if let Some(cap) = fixed_px(max_size) {
        v = v.min(cap);
    }
    v.max(fixed_px(min_size).unwrap_or(0.0))
}

/// Single-line public fallback `min-height` for auto-sized non-secure text fields whose exported
/// placeholder carries no inner text. Uses only `TextStyle::line_px()` and authored vertical
/// padding/border lengths — never model text, preedit, or measured layout size.
fn input_fallback_min_height(style: &Style, spec: Option<&crate::el::TextSpec>) -> Option<(f32, String)> {
    if matches!(style.display, Display::None) || style.aspect_ratio.is_some() {
        return None;
    }
    let h_tag = style.size.height.into_raw().tag();
    if h_tag != CompactLength::AUTO_TAG && h_tag != CompactLength::FIT_CONTENT_KEYWORD_TAG {
        return None;
    }
    if style.min_size.height.into_raw().tag() != CompactLength::AUTO_TAG {
        return None;
    }
    if matches!(style.position, Position::Absolute | Position::Fixed)
        && style.inset.top.into_raw().tag() != CompactLength::AUTO_TAG
        && style.inset.bottom.into_raw().tag() != CompactLength::AUTO_TAG
    {
        return None;
    }
    let line_h = spec.map(|s| s.style.line_px()).filter(|v| v.is_finite() && *v > 0.0)?;
    let inset_y = [
        style.padding.top.into_raw(),
        style.padding.bottom.into_raw(),
        style.border.top.into_raw(),
        style.border.bottom.into_raw(),
    ]
    .into_iter()
    .filter_map(fixed_px)
    .sum::<f32>();
    let mut h = line_h + inset_y;
    let max_h = style.max_size.height.into_raw();
    if let Some(cap) = fixed_px(max_h) {
        h = h.min(cap);
    }
    if !h.is_finite() || h <= 0.0 {
        return None;
    }
    let css_val = if max_h.tag() == CompactLength::PERCENT_TAG
        && let Some(pct) = css::len(max_h)
    {
        format!("min({},{pct})", css::px(h))
    } else {
        css::px(h)
    };
    Some((h, css_val))
}

#[cfg(test)]
mod tests;
