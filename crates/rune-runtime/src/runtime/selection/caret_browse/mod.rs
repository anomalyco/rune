//! Opt-in keyboard caret browsing on mounted `El::selectable(true)` text,
//! `El::selection_group(true)` containers, and `El::virtual_rows` / `El::virtualize` lists
//! (`El::caret_browsing(true)`).
//!
//! Follows Chrome's caret browsing behaviour and shares `rune-edit`'s grapheme, word, bidi,
//! selection-collapse and platform modifier rules so read-only text fields and caret-browsing
//! selectable documents move identically. Unmounted virtual-row transitions are driven by the
//! explicit [`pending::State`] state machine.

#[doc(hidden)] pub mod pending;
#[doc(hidden)] pub mod row_stops;
#[doc(hidden)] pub use row_stops::TabFilterCtx;
#[doc(hidden)] pub mod steps;
#[doc(hidden)] pub mod virtual_nav;

use super::*;
use crate::edit::CaretMove;
use crate::runtime::input::focus::set::fallback::find_node_at_path;
use crate::runtime::selectable::phase;
use crate::runtime::selectable::virtual_selection::EndRef;

/// Distance from `x` outside horizontal span `[x0, x1]`.
#[doc(hidden)] pub fn horiz_dist(x0: f32, x1: f32, x: f32) -> f32 {
    (x0 - x).max(x - x1).max(0.0)
}

/// Non-bare pill byte ranges on `spec` (including the FSI/LRI/RLI..PDI isolate marks
/// `apply_isolates` wraps around each pill), matching `TextEdit`'s atomic pill chips.
#[doc(hidden)] pub fn pill_ranges(spec: &crate::el::TextSpec) -> Vec<(usize, usize)> {
    let s = spec.content_str();
    let len = s.len();
    spec.cold
        .pills
        .iter()
        .filter(|p| p.bare.is_none() && p.start < p.end)
        .filter_map(|p| {
            let mut a = s.floor_char_boundary((p.start as usize).min(len));
            let mut b = s.floor_char_boundary((p.end as usize).min(len));
            if a >= b {
                return None;
            }
            if a >= 3 && s.get(..a).is_some_and(|pre| pre.ends_with(['\u{2066}', '\u{2067}', '\u{2068}'])) {
                a -= 3;
            }
            if s.get(b..).is_some_and(|suf| suf.starts_with('\u{2069}')) {
                b += 3;
            }
            Some((a, b))
        })
        .collect()
}

/// If `byte` falls strictly inside a pill chip, snaps out in the movement direction `forward`.
#[doc(hidden)] pub fn snap_out_of_pill(pills: &[(usize, usize)], byte: usize, forward: bool) -> usize {
    for &(a, b) in pills {
        if a < byte && byte < b {
            return if forward { b } else { a };
        }
    }
    byte
}

#[doc(hidden)] pub enum StepOut {
    Mounted(usize, usize, crate::text::Affinity),
    Seek(pending::Target),
}

impl RuntimeCore {
    /// Whether node `n` is an opt-in caret-browsing host: a non-input `El::caret_browsing(true)`
    /// element that has not opted out of focus and is either a `selection_group` or selectable,
    /// non-redacted text, outside an `El::selection_enabled(false)` subtree.
    #[inline]
    #[doc(hidden)] pub fn is_caret_browsing_node(&self, n: &Node) -> bool {
        !n.focus.opt_out
            && n.focus.caret_browsing
            && !n.selection_off()
            && n.input.is_none()
            && (n.selection_group() || n.text().is_some_and(|t| t.selectable && !t.redacted))
    }

    /// Whether node `n` is a `selection_group(true).caret_browsing(true)` host with opt-in
    /// per-row `Tab` / `Shift+Tab` caret stops (`El::caret_row_stops(true)`).
    #[inline]
    #[doc(hidden)] pub fn is_caret_row_stops_host(&self, n: &Node) -> bool {
        self.is_caret_browsing_node(n) && n.selection_group() && n.focus.caret_row_stops
    }

    /// The caret-browsing host owning selectable text (or group) node `i`, if any.
    #[doc(hidden)] pub fn caret_browsing_host_of(&self, i: usize) -> Option<usize> {
        if self.is_selectable(i) {
            if let Some(g) = self.group_of(i)
                && self.is_caret_browsing_node(self.tree.node(g))
            {
                return Some(g);
            }
            if self.is_caret_browsing_node(self.tree.node(i)) {
                return Some(i);
            }
            return None;
        }
        self.is_caret_browsing_node(self.tree.node(i)).then_some(i)
    }

    /// The currently focused caret-browsing host, when mounted, focusable and not disabled.
    #[doc(hidden)] pub fn caret_browsing_focused_host(&self) -> Option<usize> {
        let f = self.focused_index()?;
        (self.is_caret_browsing_node(self.tree.node(f)) && self.can_focus(f) && !self.node_disabled(f))
            .then_some(f)
    }

    /// Mounted selectable texts belonging to caret-browsing host `host`, in tree order.
    #[doc(hidden)] pub fn caret_browsing_texts(&self, host: usize) -> Vec<usize> {
        if self.tree.node(host).selection_group() {
            self.group_texts(host)
        } else if self.is_selectable(host) && !self.subtree_exiting(host) && self.allowed(host) {
            vec![host]
        } else {
            Vec::new()
        }
    }

    /// Whether selectable text node `text_node` belongs to caret-browsing host `host`.
    #[doc(hidden)] pub fn caret_browsing_contains(&self, host: usize, text_node: usize) -> bool {
        if self.tree.node(host).selection_group() {
            self.member(text_node, host)
        } else {
            text_node == host && self.is_selectable(host) && !self.subtree_exiting(host) && self.allowed(host)
        }
    }

    /// Whether an `EndRef` (mounted or offscreen pinned virtual row) belongs to `host`.
    fn caret_browsing_end_in(&self, host: usize, end: EndRef) -> bool {
        match end {
            EndRef::Mounted(j) => self.caret_browsing_contains(host, j),
            EndRef::Offscreen(..) => {
                self.tree.node(host).selection_group()
                    && self.end_group_path(end) == Some(self.tree.node(host).path.as_str())
            }
        }
    }

    /// Whether the current selection already lives inside caret-browsing host `host`.
    #[doc(hidden)] pub fn caret_browsing_selection_in(&self, host: usize) -> bool {
        let Some(h) = self.selection_holder_end() else { return false };
        let Some(f) = self.focus_holder_end(h) else { return false };
        self.caret_browsing_end_in(host, h) && self.caret_browsing_end_in(host, f)
    }

    /// Sets a caret-browsing selection across mounted selectable texts, called from assistive
    /// technology (`AccessKit::Action::SetTextSelection`).
    #[doc(hidden)] pub fn set_caret_browse_selection_impl(
        &mut self,
        app: &mut dyn AppDriver,
        host_path: &str,
        anchor_path: String,
        anchor: usize,
        focus_path: String,
        focus: usize,
    ) -> bool {
        if self.kbd.focus.path() != Some(host_path) {
            self.set_focus(app, Some(host_path.to_owned()), true);
        } else {
            self.kbd.focus.step(crate::runtime::focus_machine::FocusEvent::Navigated);
        }
        let (Some(ai), Some(fi)) = (self.live(&anchor_path), self.live(&focus_path)) else {
            return false;
        };
        if self.tree.has_released_text_layouts {
            for idx in ai.min(fi)..=ai.max(fi) {
                self.ensure_text_layout(idx);
            }
        }
        let a_content = self.content_of(ai).to_owned();
        let a = a_content.floor_char_boundary(anchor.min(a_content.len()));
        let f_content = self.content_of(fi).to_owned();
        let f = f_content.floor_char_boundary(focus.min(f_content.len()));
        let mut sel = phase::Selection::new(
            anchor_path,
            a_content,
            (a, if ai == fi { f } else { a }),
            (a, a),
        );
        if ai != fi {
            sel.focus = f;
            sel.far = Some(phase::Far::new(focus_path, f_content));
        }
        self.select_step(phase::Event::Select(sel));
        self.edit.caret_follow = true;
        self.edit.caret_blink.activity();
        true
    }

    /// Ensures a newly focused caret-browsing host has a collapsed caret when focus enters it
    /// (e.g. via Tab, `Tx::focus`, or assistive tech) without an existing selection inside it.
    #[doc(hidden)] pub fn enter_caret_browsing_focus(&mut self, host: usize) {
        if !self.is_caret_browsing_node(self.tree.node(host)) || self.caret_browsing_selection_in(host) {
            return;
        }
        let texts = self.caret_browsing_texts(host);
        let Some(&first) = texts.first() else { return };
        self.ensure_text_layout(first);
        let path = self.tree.node(first).path.clone();
        let content = self.content_of(first).to_owned();
        self.select_step(phase::Event::Select(phase::Selection::new(path.to_string(), content, (0, 0), (0, 0))));
    }

    /// Focused caret-browsing host's mounted focus text node, clamped focus byte and affinity in
    /// `nodes`, when a caret-browsing host holds focus.
    #[doc(hidden)] pub fn caret_browse_focus_in_tree(&self) -> Option<(usize, usize, crate::text::Affinity)> {
        let host = self.tree.find_path(self.kbd.focus.path()?, |_| true)?;
        let hn = self.tree.node(host);
        if !self.is_caret_browsing_node(hn) || !self.takes_focus(hn) || !self.can_focus(host) || self.node_disabled(host)
            || std::iter::successors(hn.parent(), |&p| self.tree.parent_of(p)).any(|p| self.tree.node(p).a11y.disabled && self.tree.node(p).focus.opt_out)
        {
            return None;
        }
        let sel = self.edit.selectable.phase.selection()?;
        let EndRef::Mounted(focus_i) = self.focus_holder_end(self.selection_holder_end()?)? else { return None };
        if !self.caret_browsing_contains(host, focus_i) { return None; }
        let content = self.tree.node(focus_i).text()?.content_str();
        Some((focus_i, content.floor_char_boundary(sel.focus.min(content.len())), self.edit.selectable.affinity))
    }

    #[doc(hidden)] pub fn caret_browse_focus_in(&self, nodes: &[Node]) -> Option<(usize, usize, crate::text::Affinity)> {
        if self.normalize_slice_nodes(nodes).is_none() { return self.caret_browse_focus_in_tree(); }
        let host = find_node_at_path(&self.tree, nodes, self.kbd.focus.path()?)?;
        if !self.is_caret_browsing_node(&nodes[host]) || !self.takes_focus(&nodes[host])
            || std::iter::successors(nodes[host].parent(), |&p| nodes[p].parent()).any(|p| nodes[p].a11y.disabled && nodes[p].focus.opt_out)
        {
            return None;
        }
        let sel = self.edit.selectable.phase.selection()?;
        let target_path = sel.far.as_ref().map_or(sel.path.as_str(), |f| f.path.as_str());
        let focus_i = find_node_at_path(&self.tree, nodes, target_path)?;
        let fn_node = &nodes[focus_i];
        if fn_node.input.is_some() || !fn_node.text().is_some_and(|t| t.selectable && !t.redacted) { return None; }
        let in_host = if nodes[host].selection_group() {
            std::iter::successors(fn_node.parent(), |&p| nodes[p].parent()).find(|&p| nodes[p].selection_group()) == Some(host)
        } else {
            focus_i == host
        };
        if !in_host { return None; }
        let content = fn_node.text()?.content_str();
        Some((focus_i, content.floor_char_boundary(sel.focus.min(content.len())), self.edit.selectable.affinity))
    }

    /// Whether the painted collapsed caret is visible for caret-browsing host `host`: `true`
    /// under keyboard focus modality or when the host opted into [`crate::El::caret_on_pointer_focus`].
    #[inline]
    #[doc(hidden)] pub fn caret_browse_caret_visible(&self, host: usize) -> bool {
        self.kbd.focus.keyboard()
            || self.tree.get_node(host).is_some_and(|n| n.focus.caret_on_pointer_focus)
    }

    /// The collapsed caret `(byte, affinity)` to paint on selectable text node `i`, if node `i`
    /// holds a collapsed caret inside the currently focused caret-browsing host and its painted
    /// caret is visible under the current focus modality (or [`crate::El::caret_on_pointer_focus`]).
    #[doc(hidden)] pub fn caret_browse_collapsed_on(&self, i: usize) -> Option<(usize, crate::text::Affinity)> {
        let host = self.caret_browsing_focused_host()?;
        if !self.caret_browse_caret_visible(host) {
            return None;
        }
        let sel = self.edit.selectable.phase.selection()?;
        if sel.far.is_some() || sel.anchor != sel.focus {
            return None;
        }
        let (fi, byte, affinity) = self.caret_browse_focus_in_tree()?;
        (fi == i).then_some((byte, affinity))
    }

    /// Mounted `(host, anchor_node, anchor_byte, focus_node, focus_byte)` for the currently
    /// focused caret-browsing host, for AccessKit and the web accessibility mirror. When the
    /// selection's anchor is pinned in an offscreen virtual row, projects the anchor onto the
    /// first or last mounted selectable text edge in `host` so every AccessKit endpoint remains
    /// a live `Role::TextRun`.
    #[doc(hidden)] pub fn caret_browse_endpoints(&self) -> Option<(usize, usize, usize, usize, usize)> {
        self.selection_endpoints_in(self.caret_browsing_focused_host()?)
    }

    /// Mounted `(group, anchor_node, anchor_byte, focus_node, focus_byte)` for a non-empty
    /// selection inside a non-`caret_browsing` `El::selection_group(true)`, so one-shot
    /// accessibility selection queries (such as macOS Speak Selection) can read drag selections
    /// when no screen reader is active.
    #[doc(hidden)] pub fn selection_group_endpoints(&self) -> Option<(usize, usize, usize, usize, usize)> {
        let _ = self.edit.selectable.phase.selection()?;
        let h = self.selection_holder_end()?;
        let EndRef::Mounted(fi) = self.focus_holder_end(h)? else { return None };
        let host = self.group_of(fi)?;
        let hn = self.tree.node(host);
        if hn.selection_off() || hn.input.is_some() || self.is_caret_browsing_node(hn) {
            return None;
        }
        let (host, ai, a, fi, f) = self.selection_endpoints_in(host)?;
        (ai != fi || a != f).then_some((host, ai, a, fi, f))
    }

    fn selection_endpoints_in(&self, host: usize) -> Option<(usize, usize, usize, usize, usize)> {
        let sel = self.edit.selectable.phase.selection()?;
        let h = self.selection_holder_end()?;
        let EndRef::Mounted(fi) = self.focus_holder_end(h)? else { return None };
        if !self.caret_browsing_contains(host, fi) {
            return None;
        }
        let f_str = self.content_of(fi);
        let f = f_str.floor_char_boundary(sel.focus.min(f_str.len()));
        let (ai, a) = match h {
            EndRef::Mounted(ai) => {
                if !self.caret_browsing_contains(host, ai) {
                    return None;
                }
                let a_str = self.content_of(ai);
                (ai, a_str.floor_char_boundary(sel.anchor.min(a_str.len())))
            }
            EndRef::Offscreen(..) => {
                if !self.caret_browsing_end_in(host, h) {
                    return None;
                }
                let texts = self.caret_browsing_texts(host);
                let first = texts.first().copied()?;
                let last = texts.last().copied().unwrap_or(first);
                if self.tree_order(h) < self.tree_order(EndRef::Mounted(fi)) {
                    (first, 0)
                } else {
                    (last, self.content_of(last).len())
                }
            }
        };
        Some((host, ai, a, fi, f))
    }

    /// Window-point caret line `[x, y, 1.5, h]` for caret-browsing selectable text node `i` at
    /// `(byte, affinity)` after scrolling, sticky shifts and growth stack deltas.
    pub(crate) fn caret_browse_node_rect_in_tree(&self, i: usize, byte: usize, affinity: crate::text::Affinity) -> Option<[f32; 4]> {
        self.caret_browse_node_rect_opt(None, i, byte, affinity)
    }

    pub(crate) fn caret_browse_node_rect_opt(
        &self, nodes: Option<&[Node]>, i: usize, byte: usize, affinity: crate::text::Affinity,
    ) -> Option<[f32; 4]> {
        let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        let spec = n.text()?;
        let win = self.anchor_window_bounds(false);
        let (t, dy) = match nodes {
            None => (self.anchored_target_tree(i, win), self.stack_row_dy_in_tree(i)),
            Some(ns) => (sticky::anchored_target(ns, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, i, self.viewport, win), self.stack_row_dy(ns, i)),
        };
        let y = t[1] + dy;
        let style = spec.cold.caret_style;
        let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
        let half = crate::runtime::paint::state::caret_center_offset_px(style, width_pt);
        let ins = self.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let rect = [t[0], y, t[2], y + (t[3] - t[1])];
            let tf = super::super::positioned::PositionedTransform::from_window_box(ins, pt, rect, 1.0);
            let c = pt.caret(byte)?;
            let lx = if half > 0.0 { (c[0] * tf.sx - half).max(0.0) } else { c[0] * tf.sx };
            return Some([tf.ox + lx, tf.oy + c[1] * tf.sy, width_pt, (c[3] * tf.sy).max(1.0)]);
        }
        let laid = n.text_layout()?;
        let flow = laid.view();
        let s = self.env.scale;
        let (x0, x1) = (t[0] + ins[0], t[2] - ins[2]);
        let (y0, y1) = (y + ins[1], y + (t[3] - t[1]) - ins[3]);
        let ox = text_x_flow(spec, x0, x1, text_width(flow.full_width()) / s, flow, 1.0 / s);
        let oy = text_y(spec, y0, y1, text_height(spec, flow, s) / s);
        let drawn_byte = n.elided.map_or(byte, |e| e.range(byte, byte).0);
        let bb = flow.caret(drawn_byte, affinity, width_pt * s);
        let h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) / s } else { spec.style.line_px() };
        let lx = if half > 0.0 { (bb.x0 / s - half).max(0.0) } else { bb.x0 / s };
        Some([ox + lx, oy + bb.y0 / s, width_pt, h])
    }

    /// Unscrolled root-space text origin `[x, y]` in points for node `i`.
    #[doc(hidden)] pub fn text_unscrolled_origin(&self, i: usize) -> Option<[f32; 2]> {
        let n = self.tree.node(i);
        let (spec, laid) = (n.text()?, n.text_layout()?);
        let flow = laid.view();
        let s = self.env.scale;
        let ins = self.node_inset(n);
        let nt = self.node_target(i);
        let (x0, x1) = (nt[0] + ins[0], nt[2] - ins[2]);
        let (y0, y1) = (nt[1] + ins[1], nt[3] - ins[3]);
        let ox = text_x_flow(spec, x0, x1, text_width(flow.full_width()) / s, flow, 1.0 / s);
        let oy = text_y(spec, y0, y1, text_height(spec, flow, s) / s);
        Some([ox, oy])
    }

    /// Unscrolled root-space `[caret_x, caret_mid_y, line_h]` in points for `(i, byte, affinity)`.
    #[doc(hidden)] pub fn caret_unscrolled_pos(&self, i: usize, byte: usize, affinity: crate::text::Affinity) -> Option<[f32; 3]> {
        let n = self.tree.node(i);
        let spec = n.text()?;
        if let Some(pt) = spec.positioned() {
            let tf = super::super::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, self.node_target(i), 1.0);
            let c = pt.caret(byte)?;
            let h = (c[3] * tf.sy).max(1.0);
            return Some([tf.ox + c[0] * tf.sx, tf.oy + (c[1] + c[3] * 0.5) * tf.sy, h]);
        }
        let laid = n.text_layout()?;
        let [ox, oy] = self.text_unscrolled_origin(i)?;
        let s = self.env.scale;
        let drawn_byte = n.elided.map_or(byte, |e| e.range(byte, byte).0);
        let bb = laid.view().caret(drawn_byte, affinity, 0.0);
        let h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) / s } else { spec.style.line_px() };
        let mid_y = oy + ((bb.y0 + bb.y1) * 0.5) / s;
        Some([ox + bb.x0 / s, mid_y, h])
    }

    /// Hit-tests unscrolled point `(x, y)` against node `i`'s laid-out text.
    #[doc(hidden)] pub fn hit_unscrolled(&self, i: usize, x: f32, y: f32) -> (usize, crate::text::Affinity) {
        let n = self.tree.node(i);
        let Some(spec) = n.text() else { return (0, crate::text::Affinity::Downstream) };
        if let Some(pt) = spec.positioned() {
            let tf = super::super::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, self.node_target(i), 1.0);
            let Some([sx, sy]) = tf.to_source(x, y) else { return (0, crate::text::Affinity::Downstream) };
            return (pt.hit(sx, sy).0, crate::text::Affinity::Downstream);
        }
        let Some(laid) = n.text_layout() else { return (0, crate::text::Affinity::Downstream) };
        let Some([ox, oy]) = self.text_unscrolled_origin(i) else { return (0, crate::text::Affinity::Downstream) };
        let s = self.env.scale;
        let hit = laid.view().hit((x - ox) * s, (y - oy) * s);
        let byte = n.elided.map_or(hit.index, |e| e.content(hit.index)).min(spec.content.len());
        (spec.content.floor_char_boundary(byte), hit.side)
    }

    /// Hit-tests unscrolled x on node `i`'s first (`first`) or last (`!first`) visual line.
    #[doc(hidden)] pub fn edge_hit_unscrolled(&self, i: usize, x: f32, first: bool) -> (usize, crate::text::Affinity) {
        let n = self.tree.node(i);
        let Some(spec) = n.text() else { return (0, crate::text::Affinity::Downstream) };
        if let Some(pt) = spec.positioned() {
            let tf = super::super::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, self.node_target(i), 1.0);
            let sx = if tf.sx > 1e-6 { (x - tf.ox) / tf.sx } else { 0.0 };
            return (pt.edge_line_hit(sx, first), crate::text::Affinity::Downstream);
        }
        let Some(laid) = n.text_layout() else {
            return (if first { 0 } else { spec.content_str().len() }, crate::text::Affinity::Downstream);
        };
        let Some([ox, _]) = self.text_unscrolled_origin(i) else {
            return (if first { 0 } else { spec.content.len() }, crate::text::Affinity::Downstream);
        };
        let s = self.env.scale;
        let (idx, aff) = laid.view().edge_line_hit((x - ox) * s, first);
        let byte = n.elided.map_or(idx, |e| e.content(idx)).min(spec.content.len());
        (spec.content.floor_char_boundary(byte), aff)
    }

    /// Mounted focus `(node, byte, affinity)` of an active selectable text selection, for
    /// `follow_caret` to scroll the moving selection end into view without exposing a caret.
    #[doc(hidden)] pub fn selectable_focus_mounted(&self) -> Option<(usize, usize, crate::text::Affinity)> {
        let sel = self.edit.selectable.phase.selection()?;
        let h = self.selection_holder_end()?;
        let EndRef::Mounted(fi) = self.focus_holder_end(h)? else { return None };
        let content = self.content_of(fi);
        let byte = content.floor_char_boundary(sel.focus.min(content.len()));
        Some((fi, byte, self.edit.selectable.affinity))
    }

    /// Handles a keyboard navigation key while a `caret_browsing(true)` host holds focus.
    /// Never intercepts when a text input is focused.
    #[doc(hidden)] pub fn caret_browse_key_impl(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> bool {
        if self.focused_input().is_some() {
            return false;
        }
        let Some(host) = self.caret_browsing_focused_host() else { return false };
        let key_platform = self.kbd.key_platform;
        if !one.key_repeat && matches!(ev.edit_command_on(key_platform), Some('a' | 'c')) && self.selection_key(app, ev, one) {
            one.live_only();
            return true;
        }
        let Some((mov, shift)) = crate::edit::classify_caret_key_on(ev, key_platform, false) else {
            return false;
        };
        if !self.kbd.focus.keyboard() {
            self.kbd.focus.step(crate::runtime::focus_machine::FocusEvent::Navigated);
            self.edit.caret_blink.activity();
        }
        self.move_selection_in_host(app, host, mov, shift, pending::Scope::FocusedCaretHost, one)
    }

    /// Extends or shrinks an active selection on plain `El::selectable(true)` text (or a
    /// `selection_group`) with `Shift` + navigation keys (arrows, word steps, Home/End,
    /// PageUp/PageDown), matching Chrome's page-selection behaviour without requiring
    /// `El::caret_browsing(true)`. Leaves keys untouched when no selection is active or when a
    /// text input holds focus.
    #[doc(hidden)] pub fn selection_extend_key_impl(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> bool {
        if self.focused_input().is_some() {
            return false;
        }
        let Some((mov, true)) = crate::edit::classify_caret_key_on(ev, self.kbd.key_platform, false) else {
            return false;
        };
        if !self.has_nonempty_selection() && !self.edit.selectable.phase.keyboard_extended() {
            return false;
        }
        let Some(h) = self.selection_holder_end() else { return false };
        if self.focus_holder_end(h).is_none() {
            return false;
        }
        let host = match self.end_group_path(h) {
            Some(gp) => match self.live(gp) {
                Some(g) => g,
                None => return false,
            },
            None => match h {
                EndRef::Mounted(i) if self.is_selectable(i) && !self.subtree_exiting(i) && self.allowed(i) => i,
                _ => return false,
            },
        };
        self.move_selection_in_host(app, host, mov, true, pending::Scope::ActiveSelection, one)
    }

    fn hydrate_caret_host_virtuals(&mut self, app: &dyn crate::runtime::ViewDriver, host: usize, mov: CaretMove) {
        let focus_end = self.selection_holder_end().and_then(|h| self.focus_holder_end(h));
        let focus_virt = focus_end.and_then(|e| self.virtual_end_of(e, 0));
        let focus_node = match focus_end {
            Some(EndRef::Mounted(fi)) => Some(fi),
            _ => None,
        };
        for (ln, lp) in self.host_virtual_lists(host) {
            let Some(v) = self.commit.virtuals.get(&lp) else { continue };
            if !v.has_unhydrated_prefix() {
                continue;
            }
            let target = match mov {
                CaretMove::DocEnd => usize::MAX,
                CaretMove::PageDown => {
                    let off = match focus_virt.as_ref() {
                        Some(ve) if ve.list_path == lp && ve.row_index < v.keys.len() => {
                            v.pad_start_f64() + v.item_offset(ve.row_index) + v.item_extent_f64(ve.row_index)
                        }
                        _ => v.pad_start_f64(),
                    };
                    v.prefix_hydration_target(off)
                }
                CaretMove::Right | CaretMove::WordRight | CaretMove::Down | CaretMove::ParagraphDown => {
                    match focus_virt.as_ref() {
                        Some(ve) if ve.list_path == lp && ve.row_index.saturating_add(2) >= v.keys.len() => {
                            ve.row_index.saturating_add(4)
                        }
                        _ => continue,
                    }
                }
                CaretMove::Left | CaretMove::WordLeft | CaretMove::Up | CaretMove::ParagraphUp => {
                    if focus_node.is_some_and(|fi| crate::runtime::selectable::virtual_selection::order::is_after_subtree(&self.tree, fi, ln)) {
                        usize::MAX
                    } else {
                        continue;
                    }
                }
                _ => continue,
            };
            self.hydrate_virtual_prefix_to(app, &lp, target);
        }
    }

    fn move_selection_in_host(
        &mut self,
        app: &mut dyn AppDriver,
        host: usize,
        mov: CaretMove,
        shift: bool,
        scope: pending::Scope,
        one: &mut Tx,
    ) -> bool {
        self.cancel_pending_caret();

        let texts = self.caret_browsing_texts(host);
        if texts.is_empty() && self.host_virtual_lists(host).is_empty() {
            return false;
        }
        if self.has_unhydrated_virtual_prefix() {
            self.hydrate_caret_host_virtuals(app, host, mov);
        }

        // If the selection's focus itself scrolled offscreen (e.g. via mouse wheel), drive a
        // virtual seek directly from its pinned row identity.
        if let Some((h, EndRef::Offscreen(vi, ti), sel)) = self
            .selection_holder_end()
            .and_then(|h| Some((h, self.focus_holder_end(h)?, self.edit.selectable.phase.selection()?)))
            && self.caret_browsing_end_in(host, h)
            && self.caret_browsing_end_in(host, EndRef::Offscreen(vi, ti))
        {
            let focus_byte = sel.focus;
            let anchor_byte = sel.anchor;
            // Same-node collapse falls through to `StepFromOffset` so the row remounts and
            // reuses `collapse_caret_selection` (preserving bidi/RTL visual edges and elision).
            if !shift && h != EndRef::Offscreen(vi, ti) && matches!(mov, CaretMove::Left | CaretMove::Right) {
                let right = mov == CaretMove::Right;
                let anchor_first = self.tree_order(h) < self.tree_order(EndRef::Offscreen(vi, ti));
                let forward = right == (self.tree.node(host).flow() == crate::el::Flow::Ltr);
                let pick_focus = forward == anchor_first;
                let target_end = if pick_focus { EndRef::Offscreen(vi, ti) } else { h };
                let target_off = if pick_focus { focus_byte } else { anchor_byte };
                match target_end {
                    EndRef::Mounted(mi) => {
                        let p = self.tree.node(mi).path.clone();
                        let c = self.content_of(mi).to_owned();
                        let b = c.floor_char_boundary(target_off.min(c.len()));
                        self.select_step(phase::Event::Select(phase::Selection::new(p.to_string(), c, (b, b), (b, b))));
                        self.edit.caret_follow = true;
                        one.live_only();
                        return true;
                    }
                    EndRef::Offscreen(tvi, tti) => {
                        if let Some(target) = self.virtual_offscreen_collapse_target(host, tvi, tti, target_off) {
                            self.request_and_drive_pending_caret(app, target, scope);
                            one.live_only();
                            return true;
                        }
                    }
                }
            }
            if let Some(target) = self.virtual_offscreen_focus_target(host, &texts, (vi, ti), focus_byte, mov, shift) {
                self.request_and_drive_pending_caret(app, target, scope);
                one.live_only();
                return true;
            }
            return false;
        }

        if texts.is_empty() {
            if let Some(target) = self.virtual_doc_edge_target(host, &texts, matches!(mov, CaretMove::DocEnd), shift) {
                self.request_and_drive_pending_caret(app, target, scope);
                one.live_only();
                return true;
            }
            return false;
        }

        // Resolve current anchor and focus inside `host`. Caret browsing initializes a collapsed
        // caret at `texts[0]` byte 0 if focus arrived without one; plain selection extension only
        // steps an existing selection.
        let (anchor_end, focus_pos, focus_node, focus_byte, has_selection) = match self
            .selection_holder_end()
            .and_then(|h| Some((h, self.focus_holder_end(h)?, self.edit.selectable.phase.selection()?)))
        {
            Some((h, EndRef::Mounted(fi), sel)) if self.caret_browsing_contains(host, fi) => {
                let pos = texts.iter().position(|&t| t == fi).unwrap_or(0);
                let content = self.content_of(fi);
                let fb = content.floor_char_boundary(sel.focus.min(content.len()));
                let has_sel = h != EndRef::Mounted(fi) || sel.anchor != sel.focus;
                (h, pos, fi, fb, has_sel)
            }
            _ if scope == pending::Scope::FocusedCaretHost => {
                let first = texts[0];
                let path = self.tree.node(first).path.clone();
                let content = self.content_of(first).to_owned();
                self.select_step(phase::Event::Select(phase::Selection::new(path.to_string(), content, (0, 0), (0, 0))));
                (EndRef::Mounted(first), 0, first, 0, false)
            }
            _ => return false,
        };
        let affinity = self.edit.selectable.affinity;
        self.ensure_text_layout(focus_node);

        let (dest_node, dest_byte, dest_aff, next_goal_x) = match mov {
            CaretMove::Left | CaretMove::Right if !shift && has_selection => {
                let right = mov == CaretMove::Right;
                match self.collapse_caret_selection(host, anchor_end, focus_node, focus_byte, right) {
                    StepOut::Mounted(dn, db, da) => (dn, db, da, None),
                    StepOut::Seek(target) => {
                        self.request_and_drive_pending_caret(app, target, scope);
                        one.live_only();
                        return true;
                    }
                }
            }
            CaretMove::Left | CaretMove::Right | CaretMove::WordLeft | CaretMove::WordRight => {
                let right = matches!(mov, CaretMove::Right | CaretMove::WordRight);
                let word = matches!(mov, CaretMove::WordLeft | CaretMove::WordRight);
                match self.step_horizontal(host, &texts, focus_pos, focus_byte, affinity, right, word, shift) {
                    StepOut::Mounted(dn, db, da) => (dn, db, da, None),
                    StepOut::Seek(target) => {
                        self.request_and_drive_pending_caret(app, target, scope);
                        one.live_only();
                        return true;
                    }
                }
            }
            CaretMove::LineStart | CaretMove::LineEnd => {
                let end = mov == CaretMove::LineEnd;
                let (db, da) = self.step_line_edge(focus_node, focus_byte, affinity, end);
                (focus_node, db, da, None)
            }
            CaretMove::DocStart => {
                if let Some(target) = self.virtual_doc_edge_target(host, &texts, false, shift) {
                    self.request_and_drive_pending_caret(app, target, scope);
                    one.live_only();
                    return true;
                }
                (texts[0], 0, crate::text::Affinity::Downstream, None)
            }
            CaretMove::DocEnd => {
                if let Some(target) = self.virtual_doc_edge_target(host, &texts, true, shift) {
                    self.request_and_drive_pending_caret(app, target, scope);
                    one.live_only();
                    return true;
                }
                let last = texts.last().copied().unwrap_or(texts[0]);
                (last, self.content_of(last).len(), crate::text::Affinity::Downstream, None)
            }
            CaretMove::Up | CaretMove::Down => {
                let down = mov == CaretMove::Down;
                let gx = self
                    .edit
                    .selectable
                    .goal_x
                    .or_else(|| self.caret_unscrolled_pos(focus_node, focus_byte, affinity).map(|p| p[0]))
                    .unwrap_or_else(|| self.node_target(focus_node)[0]);
                match self.step_vertical(host, &texts, focus_pos, focus_byte, affinity, down, shift, gx) {
                    StepOut::Mounted(dn, db, da) => (dn, db, da, Some(gx)),
                    StepOut::Seek(target) => {
                        self.request_and_drive_pending_caret(app, target, scope);
                        one.live_only();
                        return true;
                    }
                }
            }
            CaretMove::ParagraphUp | CaretMove::ParagraphDown => {
                let down = mov == CaretMove::ParagraphDown;
                match self.step_paragraph(host, &texts, focus_pos, focus_byte, down, shift) {
                    StepOut::Mounted(dn, db, da) => (dn, db, da, None),
                    StepOut::Seek(target) => {
                        self.request_and_drive_pending_caret(app, target, scope);
                        one.live_only();
                        return true;
                    }
                }
            }
            CaretMove::PageUp | CaretMove::PageDown => {
                let down = mov == CaretMove::PageDown;
                let gx = self
                    .edit
                    .selectable
                    .goal_x
                    .or_else(|| self.caret_unscrolled_pos(focus_node, focus_byte, affinity).map(|p| p[0]))
                    .unwrap_or_else(|| self.node_target(focus_node)[0]);
                if let Some(target) = self.virtual_page_target(host, &texts, focus_node, focus_byte, affinity, down, shift, gx) {
                    self.request_and_drive_pending_caret(app, target, scope);
                    one.live_only();
                    return true;
                }
                match self.step_page(host, &texts, focus_pos, focus_byte, affinity, down, shift, gx) {
                    StepOut::Mounted(dn, db, da) => (dn, db, da, Some(gx)),
                    StepOut::Seek(target) => {
                        self.request_and_drive_pending_caret(app, target, scope);
                        one.live_only();
                        return true;
                    }
                }
            }
        };

        self.land_caret(dest_node, dest_byte, dest_aff, next_goal_x, shift.then_some(anchor_end));
        one.live_only();
        true
    }

    /// Puts the caret at `dest_byte` of text `dest_node` (clamped to the text it has now) with
    /// affinity `dest_aff` and goal `goal_x`, extending from `extend_from` when given (Shift) and
    /// replacing the selection otherwise; then it follows the caret.
    #[doc(hidden)] pub fn land_caret(&mut self, dest_node: usize, dest_byte: usize, dest_aff: crate::text::Affinity, goal_x: Option<f32>, extend_from: Option<EndRef>) {
        self.ensure_text_layout(dest_node);
        let dest_path = self.tree.node(dest_node).path.clone();
        let dest_content = self.content_of(dest_node).to_owned();
        let dest_byte = dest_content.floor_char_boundary(dest_byte.min(dest_content.len()));
        if let Some(anchor_end) = extend_from {
            let far = (EndRef::Mounted(dest_node) != anchor_end).then(|| phase::Far::new(dest_path.to_string(), dest_content));
            self.select_step(phase::Event::SetFocus { focus: dest_byte, far });
            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
            if self.has_nonempty_selection() {
                self.primary_selection_changed();
            }
        } else {
            self.select_step(phase::Event::Select(phase::Selection::new(
                dest_path.to_string(),
                dest_content,
                (dest_byte, dest_byte),
                (dest_byte, dest_byte),
            )));
        }
        self.edit.selectable.goal_x = goal_x;
        self.edit.selectable.affinity = dest_aff;
        self.edit.caret_follow = true;
    }
}
