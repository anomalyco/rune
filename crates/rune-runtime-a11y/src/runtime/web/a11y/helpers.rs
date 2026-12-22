//! Pure, target-independent string and scene-tree helpers shared with static HTML/CSS export
//! (`runtime::web::export`) and native accessibility relations (`a11y::node::relations`).
//!
//! Kept unconditional so native lean builds can omit the browser DOM accessibility mirror
//! (`web/a11y/{tree,text,patch,actions,focus,sync,schedule}.rs`) completely while preserving
//! static export and native AccessKit trees.

use crate::a11y::roles;
use crate::runtime::{Node, RuntimeCore};

const ANCHOR_ID_BYTE_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        lut[i] = b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        i += 1;
    }
    lut
};

/// ASCII bytes permitted in a sanitized CSS font family name (non-ASCII bytes `>= 0x80` are
/// `false` so the fast byte loop falls through to Unicode `char::is_control` handling).
const FONT_FAMILY_SAFE_ASCII: [bool; 256] = {
    let mut lut = [false; 256];
    let mut i = 0x20usize;
    while i < 0x7f {
        let b = i as u8;
        lut[i] = !matches!(b, b'"' | b'\'' | b'\\' | b';' | b'{' | b'}' | b'<' | b'>');
        i += 1;
    }
    lut
};

/// CSS `text-transform` value for `El::text_case`.
#[doc(hidden)] pub fn text_transform_name(case: Option<crate::TextCase>) -> Option<&'static str> {
    match case? {
        crate::TextCase::Uppercase => Some("uppercase"),
        crate::TextCase::Lowercase => Some("lowercase"),
    }
}

/// Whether `key` is a valid HTML5 anchor element id: non-empty ASCII letters, digits, `-` and `_`.
#[inline]
#[doc(hidden)] pub fn is_anchor_id(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| ANCHOR_ID_BYTE_LUT[b as usize])
}

/// An element id from a key, for anchors: non-empty ASCII letters, digits, `-` and `_`.
/// Leading digits are valid HTML5 ids (fragment links match verbatim; CSS selectors escape them).
#[doc(hidden)] pub fn anchor_id(key: Option<&str>) -> Option<String> {
    let key = key?;
    is_anchor_id(key).then(|| key.to_owned())
}

/// Strips control characters and CSS/HTML syntax characters from a font family name so it
/// stays inside a CSS double-quoted string and cannot break out of `<style>` or `cssText`.
#[doc(hidden)] pub fn sanitize_font_family(name: &str) -> String {
    if name.bytes().all(|b| FONT_FAMILY_SAFE_ASCII[b as usize]) {
        return name.trim().to_owned();
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        let ok = if c.is_ascii() {
            FONT_FAMILY_SAFE_ASCII[c as usize]
        } else {
            !c.is_control()
        };
        if ok {
            out.push(c);
        }
    }
    let trimmed = out.trim();
    if trimmed.len() == out.len() {
        out
    } else {
        trimmed.to_owned()
    }
}

/// Authored text of `spec.content[a..b]` for HTML/mirror output: before `El::text_case` (CSS
/// `text-transform` supplies the visual casing), without `El::uncopied` bytes, and with replaced
/// inline images spoken by their `InlineImage::label`.
#[doc(hidden)] pub fn clean_slice(spec: &crate::el::TextSpec, a: usize, b: usize) -> String {
    clean_slice_for(spec, None, a, b)
}

#[doc(hidden)] pub fn clean_slice_for(
    spec: &crate::el::TextSpec,
    input: Option<&crate::el::InputSpec>,
    a: usize,
    b: usize,
) -> String {
    let content = spec.display_str(input);
    let end = b.min(content.len());
    let start = a.min(end);
    if end <= start {
        return String::new();
    }
    spec.extract_slice_for(
        content,
        start as u32,
        end as u32,
        crate::el::Extract::SPOKEN,
    )
    .map(std::borrow::Cow::into_owned)
    .unwrap_or_default()
}

/// Node `n` takes the pointer: a press, drag, gesture or pointer handler, a control, or a field.
/// Hover alone doesn't count; the page's mirror forwards hover to the canvas.
#[doc(hidden)] pub fn takes_pointer(n: &Node) -> bool {
    let h = &n.handlers;
    h.on_press.is_some()
        || h.on_double_press.is_some()
        || h.on_secondary_press.is_some()
        || h.on_middle_press.is_some()
        || h.on_pointer_move.is_some()
        || h.on_drag.is_some()
        || h.drag_out.is_some()
        || h.on_drag_start.is_some()
        || h.gestures
            .as_ref()
            .is_some_and(|g| g.takes_pointer_gestures())
        || n.input.is_some()
        || n.window_drag().is_drag()
        || matches!(n.window_drag(), crate::el::WindowDrag::Resize(_))
        || n.a11y.more.as_ref().is_some_and(|m| m.href.is_some())
        || roles::takes_pointer(n.role())
}

/// Whether slot `i` is an elided inline child of a text node (zeroed target box under a parent
/// text node carrying inline boxes or line widgets), matching `commit::inline::is_elided_inline_child`.
#[inline]
#[allow(dead_code)]
pub(crate) fn core_is_elided_inline_child(core: &RuntimeCore, i: usize) -> bool {
    core.node_target(i) == [0.0; 4]
        && core.tree.node(i).parent().is_some_and(|p| {
            core.tree
                .node(p)
                .text()
                .is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty())
        })
}

/// Whether slot `i` has at least one direct child inside the same presence domain (skipping
/// retained exiting tail slots when `i` is present), falling back to an `i + 1` probe when
/// `SlotTopo` is stale.
#[inline]
#[allow(dead_code)]
pub(crate) fn core_has_present_child(core: &RuntimeCore, i: usize) -> bool {
    if core.tree.topo_is_synced() {
        let rp = core.tree.is_present(i);
        core.tree.children(i).any(|c| !(rp && core.tree.is_exiting(c)))
    } else {
        i.checked_add(1)
            .and_then(|next| core.tree.get_node(next))
            .is_some_and(|c| c.parent() == Some(i))
    }
}

/// Visits every present slot in pre-order followed by retained exiting slots (or `0..len` when
/// `SlotTopo` is stale).
#[inline]
#[allow(dead_code)]
pub(crate) fn core_for_each_preorder_all(core: &RuntimeCore, mut visit: impl FnMut(usize)) {
    if core.tree.topo_is_synced() {
        for i in core.tree.walk_present().chain(core.tree.exiting_slots()) {
            visit(i);
        }
    } else {
        for i in 0..core.tree.live_len() {
            visit(i);
        }
    }
}

/// Exclusive pre-order subtree end for `root`, using `SlotTopo::subtree_skip_next` when synced
/// and falling back to an ancestor-bounded contiguous scan when exiting slots or stale topology
/// intervene.
#[inline]
#[allow(dead_code)]
pub(crate) fn core_preorder_subtree_end(core: &RuntimeCore, root: usize) -> usize {
    if core.tree.topo_is_synced() && core.tree.is_present(root) {
        match core.tree.subtree_skip_next(root) {
            Some(next) if next > root && !core.tree.is_exiting(next) => return next,
            None if core.tree.exiting_slots().is_empty() => return core.tree.live_len(),
            _ => {}
        }
    }
    let mut j = root + 1;
    while j < core.tree.live_len() && core.tree.contains_descendant(root, j) {
        j += 1;
    }
    j
}

/// Stackless pre-order walk across the primary root and any detached exiting root (when
/// `SlotTopo` is synced), skipping `k`'s subtree whenever `visit(k)` returns `false`.
#[inline]
#[allow(dead_code)]
pub(crate) fn core_walk_forest_skip(core: &RuntimeCore, mut visit: impl FnMut(usize) -> bool) {
    let primary = core.tree.root_slot();
    let roots = primary.into_iter().chain(
        core.tree
            .exiting_slots()
            .filter(|&e| primary != Some(e) && core.tree.node(e).parent().is_none()),
    );
    for root in roots {
        let mut cur = core.tree.walk_preorder_skip(root);
        while let Some(k) = cur.next() {
            if !visit(k) {
                cur.skip_subtree(k);
            }
        }
    }
}

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yHelpersCoreExt {
    fn subtree_end(&self, root: usize) -> usize;
    fn page_text_selects(&self) -> Vec<bool>;
    fn fill_page_text_selects(&self, out: &mut Vec<bool>);
    fn descendant_label(&self, root: usize, end: usize) -> String;
    fn descendant_label_with_mask(
        &self,
        root: usize,
        end: usize,
        mask: Option<&crate::a11y::node::A11yModalMask>,
    ) -> String;
    fn descendant_label_subtree(
        &self,
        root: usize,
        mask: Option<&crate::a11y::node::A11yModalMask>,
    ) -> String;
}

impl WebA11yHelpersCoreExt for RuntimeCore {
    fn subtree_end(&self, root: usize) -> usize {
        let mut j = root + 1;
        while j < self.tree.live_len() && self.tree.contains_descendant(root, j) {
            j += 1;
        }
        j
    }

    /// In a page, which nodes' text the browser selects without `El::selectable`, as a web page's
    /// text selects: all of it but text inside something that takes the pointer (mirrored text
    /// takes the pointer from the canvas, so it would swallow that control's press) or inside
    /// `El::unselectable` or an `El::selection_enabled(false)` subtree (where only
    /// `El::selectable` text a descendant's `true` reopens selects). Empty outside a page. A
    /// parent always comes before its children.
    fn page_text_selects(&self) -> Vec<bool> {
        let mut out = Vec::new();
        self.fill_page_text_selects(&mut out);
        out
    }

    /// Reuses `out` to compute [`Self::page_text_selects`] without reallocating across syncs.
    fn fill_page_text_selects(&self, out: &mut Vec<bool>) {
        out.clear();
        if self.host.page.is_none() {
            return;
        }
        out.resize(self.tree.live_len(), false);
        core_for_each_preorder_all(self, |i| {
            let n = self.tree.node(i);
            let inherited = n.parent().is_none_or(|p| out[p]);
            out[i] = inherited && !n.a11y.unselectable && !n.selection_off() && !takes_pointer(n);
        });
    }

    fn descendant_label(&self, root: usize, end: usize) -> String {
        self.descendant_label_with_mask(root, end, None)
    }

    fn descendant_label_subtree(
        &self,
        root: usize,
        mask: Option<&crate::a11y::node::A11yModalMask>,
    ) -> String {
        let end = if self.tree.topo_is_synced() {
            self.tree.live_len()
        } else {
            self.subtree_end(root)
        };
        self.descendant_label_with_mask(root, end, mask)
    }

    fn descendant_label_with_mask(
        &self,
        root: usize,
        end: usize,
        mask: Option<&crate::a11y::node::A11yModalMask>,
    ) -> String {
        let mut out = String::new();
        // Returns true to descend into children, false to skip subtree.
        let visit = |j: usize, out: &mut String| -> bool {
            let n = self.tree.node(j);
            if n.is_secure() {
                return false;
            }
            let modal_ok = match mask {
                Some(m) => !n.inert() && m.visible(j),
                None => self.allowed(j),
            };
            if !modal_ok
                || n.hidden()
                || self.subtree_exiting(j)
                || n.vis.opacity <= 0.01
                || (j != root
                    && (n.a11y.hidden
                        || n.handlers.on_press.is_some()
                        || n.role() == "button"
                        || roles::web_control_role(n.role()).is_some()))
            {
                return j == root;
            }
            if let Some(lbl) = n.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(lbl);
                return true;
            }
            if let Some(spec) = n.text_spec().filter(|t| !t.redacted && n.input.is_none()) {
                let s = clean_slice(spec, 0, spec.content_str().len());
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(trimmed);
                }
            }
            true
        };
        if self.tree.topo_is_synced() {
            if root >= end || self.tree.get_node(root).is_none() {
                return out;
            }
            let rp = self.tree.is_present(root);
            let mut cur = self.tree.walk_preorder_skip(root);
            while let Some(j) = cur.next() {
                if rp && self.tree.is_exiting(j) {
                    cur.skip_subtree(j);
                    continue;
                }
                if j >= end {
                    break;
                }
                if j != root {
                    let id = self.tree.node(j).id;
                    if self.is_exiting(id) || !self.scene.contains(id) {
                        cur.skip_subtree(j);
                        continue;
                    }
                }
                if !visit(j, &mut out) {
                    cur.skip_subtree(j);
                }
            }
        } else {
            let mut j = root;
            while j < end {
                j = if visit(j, &mut out) {
                    j + 1
                } else {
                    self.subtree_end(j).min(end)
                };
            }
        }
        out
    }
}
