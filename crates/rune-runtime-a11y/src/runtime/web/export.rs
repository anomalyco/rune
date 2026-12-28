//! A page's static first frame (`--html`): the laid-out scene as HTML elements with CSS taken
//! from each element's flexbox style, paint and text, so the browser draws the same page before
//! the wasm arrives, and readers, crawlers and link previews see real text, headings and links.
//! The layout stays the browser's (flex, percentages, wrapping), so it holds between the widths
//! it was taken at; `page` folds several widths into `@media` rules.

use std::borrow::Cow;
use std::fmt::Write;


use super::*;
use crate::a11y::roles;
#[allow(unused_imports)]
use super::ext::*;
use crate::runtime::web_a11y::anchor_id;

#[doc(hidden)] pub mod css;
#[doc(hidden)] pub mod deco;
#[doc(hidden)] pub mod page;
#[doc(hidden)] pub mod snapshot;
#[cfg(any(any(test, feature = "test-helpers"), feature = "devtools"))]
#[doc(hidden)] pub use page::page;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use page::page_with_count;
#[doc(hidden)] pub use page::page_with_limit;
pub use super::hooks::{
    DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use snapshot::{BODY_MARK, CSS_MARK};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use snapshot::static_html_snapshot_hook_registered;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use snapshot::fill_template;
#[doc(hidden)] pub use snapshot::dispatch_static_html_snapshot;

#[doc(hidden)]
pub use super::hooks::ExportNode;

const HTML_ESCAPE_LUT: [u8; 256] = {
    let mut lut = [0u8; 256];
    lut[b'&' as usize] = 1;
    lut[b'<' as usize] = 2;
    lut[b'>' as usize] = 3;
    lut[b'"' as usize] = 4;
    lut[b'\'' as usize] = 5;
    lut
};

const HTML_ESCAPES: [&str; 6] = ["", "&amp;", "&lt;", "&gt;", "&quot;", "&#39;"];

#[doc(hidden)] pub fn write_escaped(out: &mut String, s: &str) {
    let mut last = 0;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        let idx = HTML_ESCAPE_LUT[b as usize];
        if idx == 0 {
            continue;
        }
        out.push_str(&s[last..i]);
        out.push_str(HTML_ESCAPES[idx as usize]);
        last = i + 1;
    }
    out.push_str(&s[last..]);
}

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebExportCoreExt {
    #[cfg(any(any(test, feature = "test-helpers"), feature = "devtools"))]
    fn export_omitted_counts(&self) -> (usize, usize);
    fn export_nodes(&self) -> Vec<ExportNode>;
    fn export_nodes_with_limit(
        &self,
        exclude_secure: bool,
        max_bytes: Option<usize>,
        base_bytes: usize,
    ) -> Result<(Vec<ExportNode>, usize), usize>;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    fn export_stage_nodes(&self) -> Vec<ExportNode>;
}

impl WebExportCoreExt for RuntimeCore {
    /// Counts visible, non-exiting subtrees whose interactive content is omitted by
    /// [`Self::export_nodes`] because they are non-secure editable text inputs (exported only as
    /// inert layout-box placeholders) or secure elements (excluded entirely):
    /// `(input_subtrees, secure_subtrees)`.
    #[cfg(any(any(test, feature = "test-helpers"), feature = "devtools"))]
    fn export_omitted_counts(&self) -> (usize, usize) {
        let (mut inputs, mut secure) = (0usize, 0usize);
        let mut step = |i: usize| -> bool {
            let n = self.tree.node(i);
            if !self.allowed(i) || n.hidden() || self.subtree_exiting(i) || n.vis.opacity <= 0.01 { return false; }
            if n.is_secure() { secure += 1; return false; }
            if n.input.is_some() { inputs += 1; return false; }
            true
        };
        if self.tree.topo_is_synced() {
            if let Some(root) = self.tree.root_slot() {
                let (rp, mut cur) = (self.tree.is_present(root), self.tree.walk_preorder_skip(root));
                while let Some(i) = cur.next() {
                    if (rp && self.tree.is_exiting(i)) || !step(i) { cur.skip_subtree(i); }
                }
            }
        } else {
            let (cap, mut i) = (self.tree.slot_cap(), 0usize);
            while i < cap {
                if !self.tree.is_alive(i) { i += 1; continue; }
                i = if step(i) { i + 1 } else { super::a11y::helpers::core_skip_subtree_unsynced(self, i, cap) };
            }
        }
        (inputs, secure)
    }

    /// The visible scene as `ExportNode`s: what `--html` writes for one width.
    fn export_nodes(&self) -> Vec<ExportNode> {
        let Some(root) = self.tree.root_slot() else { return Vec::new(); };
        self.export_subtree_with_options(root, true, None, 0)
            .expect("unbounded export cannot exceed byte limit")
            .0
    }

    /// The visible scene as `ExportNode`s together with the count of redacted visible
    /// `El::secure` subtrees. Secure text, values, masks, labels, and descendants are
    /// unconditionally redacted whether `exclude_secure` is `true` or `false`.
    ///
    /// When `max_bytes` is `Some(cap)`, aborts early with `Err(running_bytes)` as soon as
    /// `base_bytes` plus the strict minimum serialized HTML length of emitted nodes exceeds `cap`.
    fn export_nodes_with_limit(
        &self,
        exclude_secure: bool,
        max_bytes: Option<usize>,
        base_bytes: usize,
    ) -> Result<(Vec<ExportNode>, usize), usize> {
        let Some(root) = self.tree.root_slot() else { return Ok((Vec::new(), 0)); };
        self.export_subtree_with_options(root, exclude_secure, max_bytes, base_bytes)
    }

    /// The staged playground story's subtree as `ExportNode`s (omitting playground chrome),
    /// matching the root styling of [`Self::export_nodes`].
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn export_stage_nodes(&self) -> Vec<ExportNode> {
        self.export_subtree_with_options(self.app_root(), true, None, 0)
            .expect("unbounded export cannot exceed byte limit")
            .0
    }
}

trait WebExportHelpers {
    fn export_root_box(&self, root: usize) -> css::RootBox;
    fn inert_spacer_occupies_flow(&self, i: usize) -> bool;
    fn is_inert_layout_spacer(&self, i: usize) -> bool;
    fn export_style(&self, i: usize) -> Style;
    fn export_inert_spacer(
        &self,
        i: usize,
        depth: usize,
        inline: bool,
        root_box: css::RootBox,
    ) -> ExportNode;
    fn export_subtree_with_options(
        &self,
        root: usize,
        exclude_secure: bool,
        max_bytes: Option<usize>,
        base_bytes: usize,
    ) -> Result<(Vec<ExportNode>, usize), usize>;
    fn export_input_placeholder(&self, i: usize, depth: usize, inline: bool, root_box: css::RootBox) -> ExportNode;
    fn export_node(
        &self,
        i: usize,
        depth: usize,
        inline: bool,
        root_box: css::RootBox,
        writer: &mut page::BoundedWriter,
    ) -> Result<ExportNode, usize>;
}

impl WebExportHelpers for RuntimeCore {
    fn export_root_box(&self, root: usize) -> css::RootBox {
        if self.host.content_sizing.fits_height() || self.host.page.is_some() {
            return css::RootBox::FitHeight;
        }
        // A scrollable playground stage (`Stage::Scroll`) wraps the story inside
        // `playground-margin` so it grows vertically with its content.
        if self.tree.root_slot() != Some(root)
            && self.tree.node(root)
                .parent()
                .and_then(|p| self.tree.node(p).key.as_deref())
                == Some("playground-margin")
        {
            return css::RootBox::FitHeight;
        }
        let h = self.viewport.1;
        if h.is_finite() && h > 0.0 {
            css::RootBox::FixedHeight(h)
        } else {
            css::RootBox::FitHeight
        }
    }

    /// Whether inert node `i` is an in-flow element that occupies space in the exported frame.
    fn inert_spacer_occupies_flow(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        let style = self.commit.layout.style(n.taffy);
        if matches!(style.display(), Display::None)
            || matches!(style.position(), Position::Absolute | Position::Fixed)
        {
            return false;
        }
        let [x0, y0, x1, y1] = self.node_target(i);
        (x1 - x0) > 0.0 || (y1 - y0) > 0.0 || has_positive_margin(style.margin())
    }

    /// Whether inert subtree `i..end` is a layout-only spacer occupying in-flow flex/grid space
    /// (no text, inputs, images, shapes, semantic controls, or secure nodes).
    fn is_inert_layout_spacer(&self, i: usize) -> bool {
        if !self.inert_spacer_occupies_flow(i) { return false; }
        if self.tree.topo_is_synced() {
            let (rp, mut cur) = (self.tree.is_present(i), self.tree.walk_preorder_skip(i));
            while let Some(j) = cur.next() {
                if rp && self.tree.is_exiting(j) { cur.skip_subtree(j); continue; }
                let m = self.tree.node(j);
                if j != i && (m.hidden() || self.subtree_exiting(j) || m.vis.opacity <= 0.01) {
                    cur.skip_subtree(j); continue;
                }
                if !is_layout_only_node(m) { return false; }
            }
        } else {
            let (end, mut j) = (super::a11y::helpers::core_skip_subtree_unsynced(self, i, self.tree.slot_cap()), i);
            while j < end {
                if !self.tree.is_alive(j) { j += 1; continue; }
                let m = self.tree.node(j);
                if j != i && (m.hidden() || self.subtree_exiting(j) || m.vis.opacity <= 0.01) {
                    j = super::a11y::helpers::core_skip_subtree_unsynced(self, j, end); continue;
                }
                if !is_layout_only_node(m) { return false; }
                j += 1;
            }
        }
        true
    }

    #[inline]
    fn export_style(&self, i: usize) -> Style {
        let mut style = self.commit.layout.style(self.tree.node(i).taffy).to_style();
        if self.tree.root_slot() == Some(i) && let Some(h) = self.commit.root_authored_height() {
            style.size.height = h;
        }
        style
    }

    /// Exports an inert layout-only spacer as a non-interactive `aria-hidden="true"` box carrying
    /// its authored layout and paint CSS so sibling flex/grid geometry matches the live frame.
    fn export_inert_spacer(
        &self,
        i: usize,
        depth: usize,
        inline: bool,
        root_box: css::RootBox,
    ) -> ExportNode {
        let n = self.tree.node(i);
        let tag = if inline { "span" } else { "div" };
        let style = self.export_style(i);
        let mut decls = css::layout(&style, root_box);
        let [x0, y0, x1, y1] = self.node_target(i);
        css::paint(&n.vis, (x1 - x0, y1 - y0), self.host.system_reduced_transparency, &mut decls);
        decls.push(("pointer-events", Cow::Borrowed("none")));
        ExportNode {
            path: n.path.to_string(),
            depth,
            tag,
            attrs: Cow::Borrowed(" aria-hidden=\"true\""),
            inner: String::new(),
            decls,
            width: 0.0,
            text: false,
        }
    }

    fn export_subtree_with_options(
        &self,
        root: usize,
        exclude_secure: bool,
        max_bytes: Option<usize>,
        base_bytes: usize,
    ) -> Result<(Vec<ExportNode>, usize), usize> {
        let mut out = Vec::new();
        let mut redacted_secure = 0usize;
        let mut writer = page::BoundedWriter::new(base_bytes, max_bytes);
        if self.tree.get_node(root).is_none() { return Ok((out, redacted_secure)); }
        let root_box = self.export_root_box(root);
        // Open ancestor (slot, tag) pairs, to keep inline content inside links, headings and buttons.
        let mut stack: Vec<(usize, &'static str)> = Vec::new();
        let selects = self.page_text_selects();
        let mut inert_spacer_root: Option<usize> = None;
        let mut step = |i: usize| -> Result<bool, usize> {
            let n = self.tree.node(i);
            while stack.last().is_some_and(|&(a, _)| !self.tree.contains_descendant(a, i)) { stack.pop(); }
            if !self.modal_member(i) || n.hidden() || self.subtree_exiting(i) || n.vis.opacity <= 0.01 { return Ok(false); }
            let inline = stack.iter().any(|&(_, t)| matches!(t, "a" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "span" | "p"));
            let node_root = if i == root { root_box } else { css::RootBox::Child };
            // Minimum UTF-8 bytes any emitted node adds (`<img>` = 5; root adds ` data-rune-static` = 17).
            let min_node = if stack.is_empty() { 22 } else { 5 };
            if n.is_secure() {
                redacted_secure += 1;
                if !exclude_secure {
                    writer.would_fit(min_node)?;
                    let node = self.export_input_placeholder(i, stack.len(), inline, node_root);
                    writer.reserve(export_node_min_bytes(&node))?;
                    out.push(node);
                }
                return Ok(false);
            }
            if n.inert() {
                let ok = if inert_spacer_root.is_some_and(|r| self.tree.contains_descendant(r, i)) {
                    self.inert_spacer_occupies_flow(i)
                } else if self.is_inert_layout_spacer(i) {
                    inert_spacer_root = Some(i);
                    true
                } else {
                    false
                };
                if !ok { return Ok(false); }
                writer.would_fit(min_node)?;
                let node = self.export_inert_spacer(i, stack.len(), inline, node_root);
                writer.reserve(export_node_min_bytes(&node))?;
                stack.push((i, node.tag));
                out.push(node);
                return Ok(true);
            }
            if n.input.is_some() {
                writer.would_fit(min_node)?;
                let node = self.export_input_placeholder(i, stack.len(), inline, node_root);
                writer.reserve(export_node_min_bytes(&node))?;
                out.push(node);
                return Ok(false);
            }
            writer.would_fit(min_node)?;
            let mut node = self.export_node(i, stack.len(), inline, node_root, &mut writer)?;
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
                    node.decls.push(("-webkit-user-select", Cow::Borrowed(v)));
                    node.decls.push(("user-select", Cow::Borrowed(v)));
                }
            }
            stack.push((i, node.tag));
            out.push(node);
            // Shapes and text carry their content; an image has none.
            if out.last().is_some_and(|e| e.tag == "img") { stack.pop(); return Ok(false); }
            Ok(true)
        };
        if self.tree.topo_is_synced() {
            let (rp, mut cur) = (self.tree.is_present(root), self.tree.walk_preorder_skip(root));
            while let Some(i) = cur.next() {
                if (rp && self.tree.is_exiting(i)) || !step(i)? { cur.skip_subtree(i); }
            }
        } else {
            let cap = self.tree.slot_cap();
            let limit = if self.tree.root_slot() == Some(root) { cap } else { super::a11y::helpers::core_skip_subtree_unsynced(self, root, cap) };
            let mut i = root;
            while i < limit {
                if !self.tree.is_alive(i) { i += 1; continue; }
                i = if step(i)? { i + 1 } else { super::a11y::helpers::core_skip_subtree_unsynced(self, i, limit) };
            }
        }
        Ok((out, redacted_secure))
    }

    /// Exports a visible, non-secure text field as an inert, non-focusable, size/style-only
    /// placeholder box so sibling layout stays aligned before the live canvas takes over.
    /// Never reads model text, preedit, placeholder text, children, or measured layout size.
    fn export_input_placeholder(&self, i: usize, depth: usize, inline: bool, root_box: css::RootBox) -> ExportNode {
        let n = self.tree.node(i);
        let tag = if inline { "span" } else { "div" };
        let style = self.export_style(i);
        let mut decls = css::layout(&style, root_box);
        let fallback_h = if !matches!(root_box, css::RootBox::Child) {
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
            attrs: Cow::Borrowed(" aria-hidden=\"true\""),
            inner: String::new(),
            decls,
            width: 0.0,
            text: false,
        }
    }

    fn export_node(
        &self,
        i: usize,
        depth: usize,
        inline: bool,
        root_box: css::RootBox,
        writer: &mut page::BoundedWriter,
    ) -> Result<ExportNode, usize> {
        let n = self.tree.node(i);
        let mut attrs = String::new();
        let mut inner = String::new();
        let href = n.a11y.more.as_ref().and_then(|m| m.href.as_deref()).and_then(|u| crate::open_url::check_href(u).ok());
        let label = n.label.as_deref().filter(|s| !s.trim().is_empty());
        let is_leaf = !super::a11y::helpers::core_has_present_child(self, i);
        let pixels = n.vis.cold.pixels.as_ref().filter(|_| n.vis.cold.pixels_wrap.is_none() && is_leaf);
        let web_img = n.vis.cold.web_image.as_deref().filter(|_| is_leaf);
        let pixels_url: Option<Cow<'_, str>> = pixels
            .and_then(|p| p.source_url())
            .and_then(|u| crate::open_url::check_image_url(u).ok().map(Cow::Owned))
            .or_else(|| web_img.map(|w| Cow::Borrowed(w.url.as_ref())));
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
            attrs.push_str(" id=\"");
            attrs.push_str(&id);
            attrs.push('"');
        }
        if let Some(start) = list_start.filter(|&s| s != 1) {
            attrs.push_str(" start=\"");
            css::write_u64(&mut attrs, start);
            attrs.push('"');
        }
        let mut has_aria_role = false;
        if let Some(role) = roles::container_aria(n.role()) {
            attrs.push_str(" role=\"");
            attrs.push_str(role);
            attrs.push('"');
            has_aria_role = true;
        }
        if let Some(h) = &href {
            attrs.push_str(" href=\"");
            write_escaped(&mut attrs, h);
            attrs.push('"');
        }
        let help_label = label.is_none()
            .then(|| self.a11y_help_name(i))
            .flatten();
        if let Some(url) = pixels_url {
            let [x0, y0, x1, y1] = self.node_target(i);
            let alt = label.or(help_label.as_deref()).unwrap_or("");
            attrs.push_str(" src=\"");
            write_escaped(&mut attrs, &url);
            attrs.push_str("\" alt=\"");
            write_escaped(&mut attrs, alt);
            write!(
                attrs,
                "\" width=\"{}\" height=\"{}\" decoding=\"async\"",
                (x1 - x0).round(),
                (y1 - y0).round(),
            )
            .ok();
            // `page` adds `sizes`, which needs every width.
            if let Some(set) = pixels.and_then(|p| p.source_set()).and_then(sanitize_srcset) {
                attrs.push_str(" srcset=\"");
                write_escaped(&mut attrs, &set);
                attrs.push('"');
            }
            // Images below the first screen wait until the reader scrolls near them.
            if y0 > 900.0 { attrs.push_str(" loading=\"lazy\""); }
        } else if let Some(l) = label.filter(|_| n.text().is_none() && tag != "a") {
            if matches!(n.role(), "image" | "img") {
                has_aria_role = true;
                attrs.push_str(" role=\"img\"");
            }
            attrs.push_str(" aria-label=\"");
            write_escaped(&mut attrs, l);
            attrs.push('"');
        } else if let Some(h) = help_label.as_deref().filter(|_| {
            n.text().is_none()
                && (tag == "a"
                    || n.role() == "button"
                    || matches!(n.role(), "image" | "img")
                    || n.role() == "progressbar"
                    || roles::web_control_role(n.role()).is_some())
                && self.descendant_label_subtree(i, None).is_empty()
        }) {
            if matches!(n.role(), "image" | "img") {
                has_aria_role = true;
                attrs.push_str(" role=\"img\"");
            }
            attrs.push_str(" aria-label=\"");
            write_escaped(&mut attrs, h);
            attrs.push('"');
        }
        if !n.a11y.hidden && let Some(rd) = self.a11y_role_description(i) {
            let implicit_role = !matches!(tag, "div" | "span");
            if !implicit_role && !has_aria_role {
                let extra_role = if n.role() == "group" && n.explicit_group() {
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
                    attrs.push_str(" role=\"");
                    attrs.push_str(role);
                    attrs.push('"');
                    has_aria_role = true;
                }
            }
            if implicit_role || has_aria_role {
                attrs.push_str(" aria-roledescription=\"");
                write_escaped(&mut attrs, rd);
                attrs.push('"');
            }
        }
        if !n.a11y.hidden && let Some(cur) = n.a11y.more.as_deref().and_then(|m| m.current) {
            attrs.push_str(" aria-current=\"");
            attrs.push_str(cur.as_aria());
            attrs.push('"');
        }
        if !n.a11y.hidden
            && let Some(ti) = n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty())
        {
            attrs.push(' ');
            attrs.push_str(self.test_id_attribute());
            attrs.push_str("=\"");
            write_escaped(&mut attrs, ti);
            attrs.push('"');
        }
        let attrs = if n.a11y.hidden || n.role() == "list-marker" {
            if attrs.is_empty() {
                Cow::Borrowed(" aria-hidden=\"true\"")
            } else {
                attrs.push_str(" aria-hidden=\"true\"");
                Cow::Owned(attrs)
            }
        } else if attrs.is_empty() {
            Cow::Borrowed("")
        } else {
            Cow::Owned(attrs)
        };
        writer.reserve(export_shell_min_bytes(tag, depth, attrs.len()))?;
        let [x0, y0, x1, y1] = self.node_target(i);
        let mut decls = if n.is_contents_active() {
            vec![("display", Cow::Borrowed("contents"))]
        } else {
            let mut d = css::layout(&self.export_style(i), root_box);
            css::paint(&n.vis, (x1 - x0, y1 - y0), self.host.system_reduced_transparency, &mut d);
            d
        };
        if let Some(spec) = n.text_spec().filter(|t| !t.redacted && !n.is_secure()) {
            css::text(spec, &mut decls);
            if tag != "img" {
                inner = css::text_html_bounded(spec, n.input.as_deref(), writer)?;
            }
        } else if tag != "img"
            && let Some(shape) = n.vis.resolve_shape([x1 - x0, y1 - y0], self.env.scale, crate::el::PassiveShapeMode::Peek)
        {
            inner = css::svg(&shape, (x1 - x0, y1 - y0));
            writer.reserve(inner.len())?;
        }
        if tag == "img" {
            let fit = if let Some(w) = web_img {
                crate::web_image::css_fit(w.fit, n.vis.cold.surface_place.unscaled)
            } else {
                crate::web_image::css_fit(n.vis.cold.pixels_fit, n.vis.cold.surface_place.unscaled)
            };
            decls.push(("object-fit", Cow::Borrowed(fit)));
            let pos = crate::web_image::css_position(n.vis.cold.surface_place.anchor);
            if pos != "50% 50%" {
                decls.push(("object-position", Cow::Borrowed(pos)));
            }
            if n.vis.cold.image_filter == crate::ImageFilter::Nearest {
                decls.push(("image-rendering", Cow::Borrowed("pixelated")));
            }
        }
        Ok(ExportNode { path: n.path.to_string(), depth, tag, attrs, inner, decls, width: x1 - x0, text: n.text().is_some() })
    }
}

/// Strict lower bound on the UTF-8 byte length of `tag`'s opening/closing tags and attributes
/// (excluding `inner`, classes, and CSS).
fn export_shell_min_bytes(tag: &'static str, depth: usize, attrs_len: usize) -> usize {
    let open = 2
        + tag.len()
        + if depth == 0 { " data-rune-static".len() } else { 0 }
        + attrs_len;
    if tag == "img" { open } else { open + 3 + tag.len() }
}

/// Strict lower bound on the UTF-8 byte length `node` contributes to single-width static HTML
/// `body` (tags, root `data-rune-static`, attributes, and inner HTML; omits classes and CSS).
fn export_node_min_bytes(node: &ExportNode) -> usize {
    let shell = export_shell_min_bytes(node.tag, node.depth, node.attrs.len());
    if node.tag == "img" { shell } else { shell + node.inner.len() }
}

fn sanitize_srcset(raw: &str) -> Option<String> {
    let mut out = String::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut iter = trimmed.split_ascii_whitespace();
        let Some(url) = iter.next() else { continue };
        let Ok(safe_url) = crate::open_url::check_image_url(url) else { continue };
        let desc = iter.next();
        if iter.next().is_some() {
            continue;
        }
        if let Some(d) = desc
            && !d.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
        {
            continue;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&safe_url);
        if let Some(d) = desc {
            out.push(' ');
            out.push_str(d);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn positive_len(raw: CompactLength) -> bool {
    matches!(raw.tag(), CompactLength::LENGTH_TAG | CompactLength::PERCENT_TAG)
        && raw.value().is_finite()
        && raw.value() > 0.0
}

fn has_positive_margin(margin: Rect<LengthPercentageAuto>) -> bool {
    [
        margin.left.into_raw(),
        margin.right.into_raw(),
        margin.top.into_raw(),
        margin.bottom.into_raw(),
    ]
    .into_iter()
    .any(positive_len)
}

fn is_layout_only_node(n: &Node) -> bool {
    !n.is_secure()
        && n.input.is_none()
        && n.text().is_none()
        && n.native_view.is_none()
        && matches!(n.role(), "group" | "none" | "presentation")
        && !n.explicit_group()
        && n.label.as_deref().is_none_or(|s| s.trim().is_empty())
        && n.a11y.more.as_deref().is_none_or(|m| m.href.is_none())
        && n.vis.cold.get().is_none_or(|c| {
            c.pixels.is_none()
                && c.web_image.is_none()
                && c.shape.is_none()
                && c.shape_builder.is_none()
                && c.icon.is_none()
                && !c.has_surface()
                && c.grid.is_none()
                && c.dot_cycle.is_none()
        })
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
fn input_fallback_min_height(style: &Style, spec: Option<&crate::el::TextSpec>) -> Option<(f32, Cow<'static, str>)> {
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
        let mut s = String::with_capacity(14 + pct.len());
        s.push_str("min(");
        css::write_px(&mut s, h);
        s.push(',');
        s.push_str(&pct);
        s.push(')');
        Cow::Owned(s)
    } else {
        css::px(h)
    };
    Some((h, css_val))
}
