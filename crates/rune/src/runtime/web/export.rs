//! A page's static first frame (`--html`): the laid-out scene as HTML elements with CSS taken
//! from each element's flexbox style, paint and text, so the browser draws the same page before
//! the wasm arrives, and readers, crawlers and link previews see real text, headings and links.
//! The layout stays the browser's (flex, percentages, wrapping), so it holds between the widths
//! it was taken at; `page` folds several widths into `@media` rules.

use std::fmt::Write;

use super::*;
use crate::a11y::roles;
use crate::runtime::web_a11y::anchor_id;

mod css;
mod page;
pub(crate) use page::page;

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
    /// Counts visible, non-exiting subtrees omitted by [`Self::export_nodes`] because they are
    /// non-secure editable text inputs or secure elements: `(input_subtrees, secure_subtrees)`.
    pub(crate) fn export_omitted_counts(&self) -> (usize, usize) {
        let mut inputs = 0usize;
        let mut secure = 0usize;
        let mut i = 0usize;
        while i < self.tree.nodes.len() {
            let n = &self.tree.nodes[i];
            let end = self.subtree_end(i);
            if !self.allowed(i) || self.subtree_exiting(i) || n.vis.opacity <= 0.01 {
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
            if !self.allowed(i) || self.subtree_exiting(i) || n.vis.opacity <= 0.01 || n.input.is_some() || n.is_secure() {
                i = end;
                continue;
            }
            let inline = stack.iter().any(|&(_, t)| matches!(t, "a" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "span" | "p"));
            let mut node = self.export_node(i, stack.len(), inline, i == root);
            // A page's text selects as the live mirror's will, once the wasm takes over: not
            // inside a control, unless it's `El::selectable`.
            if let Some(&on) = selects.get(i) {
                let parent = i == root || n.parent.is_none_or(|p| selects[p]);
                let explicit = n.text.as_deref().is_some_and(|t| t.selectable);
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

    fn export_node(&self, i: usize, depth: usize, inline: bool, root: bool) -> ExportNode {
        let n = &self.tree.nodes[i];
        let mut attrs = String::new();
        let mut inner = String::new();
        let href = n.a11y.more.as_ref().and_then(|m| m.href.as_deref()).and_then(|u| crate::open_url::check_href(u).ok());
        let label = n.label.as_deref().filter(|s| !s.trim().is_empty());
        let pixels = n.vis.cold.pixels.as_ref().filter(|_| n.vis.cold.pixels_wrap.is_none() && i + 1 == self.subtree_end(i));
        let web_img = n.vis.cold.web_image.as_deref().filter(|_| i + 1 == self.subtree_end(i));
        let pixels_url = pixels.and_then(|p| p.source_url()).or_else(|| web_img.map(|w| w.url.as_ref()));
        let list_start = (n.role == "list")
            .then(|| n.a11y.more.as_deref().and_then(|m| m.list_start))
            .flatten();
        let tag: &'static str = if list_start.is_some() {
            "ol"
        } else if let Some(t) = roles::container_tag(n.role) {
            t
        } else if href.is_some() {
            "a"
        } else if n.role == "heading" {
            ["h1", "h2", "h3", "h4", "h5", "h6"][n.a11y.level.unwrap_or(2).clamp(1, 6) as usize - 1]
        } else if pixels_url.is_some() {
            "img"
        } else if n.text.is_some() {
            if inline { "span" } else { "p" }
        } else if inline {
            "span"
        } else {
            "div"
        };
        if (matches!(tag, "a" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") || roles::container_tag(n.role).is_some())
            && let Some(id) = anchor_id(n.key.as_deref())
        {
            write!(attrs, " id=\"{id}\"").ok();
        }
        if let Some(start) = list_start.filter(|&s| s != 1) { write!(attrs, " start=\"{start}\"").ok(); }
        let mut has_aria_role = false;
        if let Some(role) = roles::container_aria(n.role) {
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
        } else if let Some(l) = label.filter(|_| n.text.is_none() && tag != "a") {
            let role = if matches!(n.role, "image" | "img") {
                has_aria_role = true;
                " role=\"img\""
            } else {
                ""
            };
            write!(attrs, "{role} aria-label=\"{}\"", escape(l)).ok();
        } else if let Some(h) = help_label.as_deref().filter(|_| {
            n.text.is_none()
                && (tag == "a"
                    || n.role == "button"
                    || matches!(n.role, "image" | "img")
                    || n.role == "progressbar"
                    || roles::web_control_role(n.role).is_some())
                && self.descendant_label(i, self.subtree_end(i)).is_empty()
        }) {
            let role = if matches!(n.role, "image" | "img") {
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
                let extra_role = if n.role == "group" && n.a11y.explicit_group {
                    Some("group")
                } else if n.role == "button" {
                    Some("button")
                } else if n.role == "progressbar" {
                    Some("progressbar")
                } else if matches!(n.role, "image" | "img") {
                    Some("img")
                } else {
                    roles::web_control_role(n.role)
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
        if n.a11y.hidden || n.role == "list-marker" { attrs.push_str(" aria-hidden=\"true\""); }
        let mut decls = css::layout(&self.commit.layout.style(n.taffy).to_style(), root);
        let [x0, y0, x1, y1] = n.target;
        css::paint(&n.vis, (x1 - x0, y1 - y0), self.host.system_reduced_transparency, &mut decls);
        if let Some(spec) = n.text.as_deref().filter(|t| !t.redacted && !n.is_secure()) {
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
        ExportNode { path: n.path.clone(), depth, tag, attrs, inner, decls, width: x1 - x0, text: n.text.is_some() }
    }
}

#[cfg(test)]
mod tests;
