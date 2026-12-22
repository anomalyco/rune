//! Opt-in per-row `Tab` / `Shift+Tab` caret stops inside a
//! `selection_group(true).caret_browsing(true).caret_row_stops(true)` host.
//!
//! Focus stays on the `selection_group` host at each row's caret stop (byte 0 of the row's first
//! selectable text). Mounted focusable controls and inline links inside a row are interleaved
//! immediately after that row's caret stop in document order (and mirrored in reverse on
//! `Shift+Tab`). Unmounted `virtual_rows` / `virtualize` rows are scrolled in and mounted through
//! [`super::pending::step`], skipping non-selectable rows that have no focusable controls.

#[doc(hidden)] pub mod scan;

use crate::runtime::selectable::phase;
use crate::runtime::selectable::virtual_selection::EndRef;
use crate::runtime::types::TreeState;
use crate::runtime::{AppDriver, RuntimeCore, Tx, focus_machine};

#[inline]
fn tab_sort_key_tree(tree: &TreeState, i: usize) -> (i32, usize) {
    let n = tree.node(i).focus.order;
    (if n > 0 { n } else { i32::MAX }, i)
}

#[inline]
fn path_inside_tree(tree: &TreeState, j: usize, i: usize) -> bool {
    let (Some(nj), Some(ni)) = (tree.get_node(j), tree.get_node(i)) else { return false };
    let (p, root) = (nj.path.as_str(), ni.path.as_str());
    p == root || root.is_empty() || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
}

/// Active Tab-order scoping captured as paths so `filtered_tab_order` can be recomputed safely
/// after a synchronous virtual-scroll commit shifts node indices.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct TabFilterCtx {
    pub trap_modal_path: Option<String>,
    pub layer_scope_path: Option<String>,
    pub clamp_scope_path: Option<String>,
    pub option_tab: bool,
    pub ring: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RowPos {
    Mounted(usize),
    Virtual { list_path: String, row_index: usize },
}

impl RuntimeCore {
    /// Nearest enclosing live, focusable, enabled `caret_row_stops(true)` host owning node `i`
    /// (including `i` itself).
    #[doc(hidden)] pub fn caret_row_stops_host_of(&self, i: usize) -> Option<usize> {
        let mut cur = Some(i);
        while let Some(idx) = cur {
            if self.is_caret_row_stops_host(self.tree.node(idx))
                && self.can_focus(idx)
                && !self.node_disabled(idx)
            {
                return Some(idx);
            }
            cur = self.tree.node(idx).parent();
        }
        None
    }

    /// Top-level live, non-empty virtual lists belonging to `host`, in pre-order tree order
    /// (excluding virtual lists nested inside rows of an outer virtual list of `host`).
    fn top_level_virtual_lists(&self, host: usize) -> Vec<(usize, String)> {
        let lists = self.host_virtual_lists(host);
        let mut out: Vec<(usize, String)> = Vec::with_capacity(lists.len());
        let mut last_outer: Option<usize> = None;
        for (ln, lp) in lists {
            if last_outer.is_some_and(|outer| self.tree.contains_descendant(outer, ln)) {
                continue;
            }
            last_outer = Some(ln);
            out.push((ln, lp));
        }
        out
    }

    /// Mounted row container inside `caret_row_stops` host `host` that owns descendant `node`.
    ///
    /// - For nodes inside a top-level virtual list belonging to `host`: the direct row child of
    ///   that virtual list.
    /// - For non-virtual descendants: the highest ancestor strictly under `host` whose parent is
    ///   either `host` or a wrapper strictly containing one of `host`'s top-level virtual lists
    ///   (so headers/footers beside a virtual list inside a shared scroll column stay separate).
    #[doc(hidden)] pub fn caret_row_owner(&self, host: usize, node: usize) -> Option<usize> {
        if node == host || !self.tree.contains_descendant(host, node) {
            return None;
        }
        let lists = self.top_level_virtual_lists(host);
        for &(ln, _) in &lists {
            if node != ln && self.tree.contains_descendant(ln, node) {
                let mut cur = node;
                while let Some(p) = self.tree.parent_of(cur) {
                    if p == ln {
                        return Some(cur);
                    }
                    cur = p;
                }
                return None;
            }
        }
        let mut cur = node;
        while let Some(p) = self.tree.parent_of(cur) {
            if p == host {
                return Some(cur);
            }
            if lists.iter().any(|&(ln, _)| ln != p && self.tree.contains_descendant(p, ln)) {
                return Some(cur);
            }
            cur = p;
        }
        None
    }

    /// Logical row position for selection endpoint `end` inside `host` (works for both mounted
    /// and offscreen pinned virtual rows).
    fn row_pos_of_end(&self, host: usize, end: EndRef) -> Option<RowPos> {
        if let Some(ve) = self.virtual_end_of(end, 0) {
            let lists = self.top_level_virtual_lists(host);
            if lists.iter().any(|(_, lp)| lp == &ve.list_path) {
                return Some(RowPos::Virtual { list_path: ve.list_path, row_index: ve.row_index });
            }
        }
        match end {
            EndRef::Mounted(mi) => self.caret_row_owner(host, mi).map(RowPos::Mounted),
            EndRef::Offscreen(..) => None,
        }
    }

    /// Logical row position for a mounted node strictly inside `host`.
    fn row_pos_of_node(&self, host: usize, node: usize) -> Option<RowPos> {
        let lists = self.top_level_virtual_lists(host);
        for (ln, lp) in lists {
            if node != ln && self.tree.contains_descendant(ln, node) {
                let mut cur = node;
                while let Some(p) = self.tree.parent_of(cur) {
                    if p == ln {
                        let key = self.tree.node(cur).key.as_deref()?;
                        let idx = self.commit.virtuals.get(&lp)?.index_of(key)?;
                        return Some(RowPos::Virtual { list_path: lp, row_index: idx });
                    }
                    cur = p;
                }
                return None;
            }
        }
        self.caret_row_owner(host, node).map(RowPos::Mounted)
    }

    /// First live selectable text belonging to `host` inside mounted row `row_node`.
    fn first_row_text(&self, host: usize, row_node: usize) -> Option<usize> {
        self.tree.walk_preorder(row_node).find(|&j| self.caret_browsing_contains(host, j))
    }

    /// Focusable controls from filtered Tab `order` inside mounted row `row_node`, preserving
    /// `order`'s sequence.
    fn row_controls(&self, row_node: usize, order: &[usize]) -> Vec<usize> {
        order.iter().copied().filter(|&j| self.tree.contains_descendant(row_node, j)).collect()
    }

    /// Collapses any active non-empty selection inside `host` to its trailing edge (`!back`) or
    /// leading edge (`back`) and returns the logical row of that edge (or of the existing
    /// collapsed caret).
    fn collapse_selection_for_tab(&mut self, host: usize, back: bool) -> Option<RowPos> {
        let sel = self.edit.selectable.phase.selection()?;
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        if !self.caret_browsing_end_in(host, h) || !self.caret_browsing_end_in(host, f) {
            return None;
        }
        let has_sel = h != f || sel.anchor != sel.focus;
        let (chosen, chosen_byte) = if has_sel {
            let anchor_first = if h == f {
                sel.anchor <= sel.focus
            } else {
                self.tree_order(h) < self.tree_order(f)
            };
            let pick_anchor = back == anchor_first;
            if pick_anchor { (h, sel.anchor) } else { (f, sel.focus) }
        } else {
            (f, sel.focus)
        };
        let row_pos = self.row_pos_of_end(host, chosen);
        if has_sel {
            match chosen {
                EndRef::Mounted(mi) => {
                    let path = self.tree.node(mi).path.clone();
                    let content = self.content_of(mi).to_owned();
                    let b = content.floor_char_boundary(chosen_byte.min(content.len()));
                    self.select_step(phase::Event::Select(phase::Selection::new(
                        path.to_string(),
                        content,
                        (b, b),
                        (b, b),
                    )));
                }
                EndRef::Offscreen(..) => {
                    self.select_step(phase::Event::Clear);
                }
            }
        }
        row_pos
    }

    /// Focuses `host` (keeping focus when already there and updating focus modality per `ring`)
    /// and lands a collapsed caret at byte 0 of `first_text`.
    fn focus_host_at_row_start(
        &mut self,
        app: &mut dyn AppDriver,
        host: usize,
        first_text: usize,
        ring: bool,
    ) {
        let host_path = self.tree.node(host).path.clone();
        if self.kbd.focus.path() != Some(host_path.as_str()) {
            self.set_focus(app, Some(host_path.to_string()), ring);
        } else if ring {
            self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
        } else {
            self.kbd.focus.step(focus_machine::FocusEvent::Pointed);
        }
        self.land_caret(first_text, 0, crate::text::Affinity::Downstream, None, None);
        self.edit.caret_blink.activity();
    }

    /// Focuses and reveals inner control `ctrl`, entering its inline links at the appropriate end.
    fn focus_row_control(
        &mut self,
        app: &mut dyn AppDriver,
        ctrl: usize,
        back: bool,
        ring: bool,
        tx: &mut Tx,
    ) {
        self.focus_and_reveal_links_ring(app, ctrl, back, ring, tx);
    }

    fn focus_control_or_nested(
        &mut self,
        app: &mut dyn AppDriver,
        host: usize,
        ctrl: usize,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) {
        if let Some(inner) = self.caret_row_stops_host_of(ctrl).filter(|&h| h != host) {
            self.enter_caret_row_stops_host(app, inner, back, ctx, tx);
        } else {
            self.focus_row_control(app, ctrl, back, ctx.ring, tx);
        }
    }

    /// Moves focus out of `caret_row_stops` host `host_path` to the next (`!back`) or previous
    /// (`back`) Tab stop outside its subtree, supporting nested and adjacent `caret_row_stops`
    /// hosts, host-boundary exit under `preserve_host_focus(true)`, and wrap-around when no
    /// outside stop exists.
    fn exit_caret_row_stops_host(
        &mut self,
        app: &mut dyn AppDriver,
        host_path: &str,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) -> crate::runtime::input::focus::FocusKeyOutcome {
        use crate::runtime::input::focus::FocusKeyOutcome;
        let Some(host) = self.live(host_path) else { return FocusKeyOutcome::Local };
        let clamped = ctx.clamp_scope_path.is_some();
        let clamp_scope = ctx.clamp_scope_path.as_deref().and_then(|p| self.clamp_scope_node(p));
        let host_allowed = |cand: usize| {
            (!clamped
                || clamp_scope.is_some_and(|s| {
                    cand != s && self.tree.contains_descendant(s, cand)
                }))
                && ctx.layer_scope_path.as_deref().is_none_or(|lp| {
                    self.live(lp)
                        .is_some_and(|l| path_inside_tree(&self.tree, cand, l))
                })
        };
        // If nested inside an outer `caret_row_stops` host that stays within the active scope/layer,
        // continue stepping inside the outer one from `host`'s own position as an inner control.
        if let Some(outer) = self.tree.node(host)
            .parent()
            .and_then(|p| self.caret_row_stops_host_of(p))
            .filter(|&o| host_allowed(o))
        {
            return self.step_from_inner_control(app, outer, host, back, ctx, tx);
        }
        let exit_at_boundary = !clamped && self.tab_ctx_exits_host(ctx);
        let no_wrap = clamped || exit_at_boundary;
        let order = self.filtered_tab_order(ctx);
        let outside = |&j: &usize| !self.tree.contains_descendant(host, j);
        let host_key = tab_sort_key_tree(&self.tree, host);
        let host_pos = order
            .iter()
            .position(|&j| j == host)
            .unwrap_or_else(|| order.iter().position(|&j| tab_sort_key_tree(&self.tree, j) > host_key).unwrap_or(order.len()));
        let picked = if back {
            if no_wrap {
                order[..host_pos].iter().rev().copied().find(outside)
            } else {
                order[..host_pos]
                    .iter()
                    .rev()
                    .chain(order[host_pos..].iter().rev())
                    .copied()
                    .find(outside)
            }
        } else if no_wrap {
            order[host_pos..].iter().copied().find(outside)
        } else {
            order[host_pos..]
                .iter()
                .chain(order[..host_pos].iter())
                .copied()
                .find(outside)
        };
        match picked {
            Some(next) => {
                if let Some(other) = self.caret_row_stops_host_of(next) {
                    if host_allowed(other) {
                        self.enter_caret_row_stops_host(app, other, back, ctx, tx);
                    } else if clamped {
                        // Do not re-enter an enclosing caret host outside the clamped scope; focus
                        // the sibling control directly if it is a distinct focusable node, else clamp.
                        if next != other {
                            self.focus_row_control(app, next, back, ctx.ring, tx);
                        }
                    } else {
                        self.focus_row_control(app, next, back, ctx.ring, tx);
                    }
                } else {
                    self.focus_row_control(app, next, back, ctx.ring, tx);
                }
                tx.local_only = true;
                FocusKeyOutcome::Local
            }
            None if clamped => {
                tx.local_only = true;
                FocusKeyOutcome::Handled
            }
            None if exit_at_boundary => {
                let exit = if back { crate::FocusExit::Backward } else { crate::FocusExit::Forward };
                if self.exit_host_focus(app, exit, tx) {
                    FocusKeyOutcome::Handled
                } else {
                    FocusKeyOutcome::FocusExited
                }
            }
            None => {
                self.enter_caret_row_stops_host(app, host, back, ctx, tx);
                tx.local_only = true;
                FocusKeyOutcome::Local
            }
        }
    }

    /// Advances Tab / Shift+Tab from a focused inner control `ctrl` strictly inside `host`.
    fn step_from_inner_control(
        &mut self,
        app: &mut dyn AppDriver,
        host: usize,
        ctrl: usize,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) -> crate::runtime::input::focus::FocusKeyOutcome {
        use crate::runtime::input::focus::FocusKeyOutcome;
        let host_path = self.tree.node(host).path.clone();
        // Collapse any lingering non-empty selection inside `host` before moving.
        self.collapse_selection_for_tab(host, back);
        let order = self.filtered_tab_order(ctx);
        let Some(row_node) = self.caret_row_owner(host, ctrl) else {
            return self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
        };
        let controls = self.row_controls(row_node, &order);
        let ctrl_pos = controls.iter().position(|&j| j == ctrl);
        let next_ctrl = match ctrl_pos {
            Some(p) if back => p.checked_sub(1).map(|k| controls[k]),
            Some(p) => controls.get(p + 1).copied(),
            None => {
                let key = tab_sort_key_tree(&self.tree, ctrl);
                if back {
                    controls
                        .iter()
                        .rev()
                        .copied()
                        .find(|&j| tab_sort_key_tree(&self.tree, j) < key)
                } else {
                    controls
                        .iter()
                        .copied()
                        .find(|&j| tab_sort_key_tree(&self.tree, j) > key)
                }
            }
        };
        if let Some(nc) = next_ctrl {
            self.focus_control_or_nested(app, host, nc, back, ctx, tx);
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        // Shift+Tab before the row's first inner control returns to that row's caret stop (if any).
        if back && let Some(ft) = self.first_row_text(host, row_node) {
            self.focus_host_at_row_start(app, host, ft, ctx.ring);
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let start = self.row_pos_of_node(host, ctrl);
        if !self.scan_caret_rows(app, &host_path, start, false, back, ctx, tx) {
            return self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
        }
        tx.local_only = true;
        FocusKeyOutcome::Local
    }

    /// Enters `caret_row_stops` host `host` from outside (`!back`: first row's caret stop or
    /// control; `back`: last row's last control or caret stop).
    #[doc(hidden)] pub fn enter_caret_row_stops_host(
        &mut self,
        app: &mut dyn AppDriver,
        host: usize,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) {
        let host_path = self.tree.node(host).path.clone();
        if !self.scan_caret_rows(app, &host_path, None, true, back, ctx, tx) {
            if let Some(h) = self.live(&host_path) {
                self.focus_and_reveal_ring(app, h, ctx.ring, tx);
            }
        }
    }

    /// Handles `Tab` (`!back`) or `Shift+Tab` (`back`) when keyboard focus is currently on or
    /// inside a `caret_row_stops(true)` host. Returns `Ignored` when focus is outside all such hosts.
    #[doc(hidden)] pub fn caret_row_tab(
        &mut self,
        app: &mut dyn AppDriver,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) -> crate::runtime::input::focus::FocusKeyOutcome {
        use crate::runtime::input::focus::FocusKeyOutcome;
        let Some(focused) = self.focused_index() else { return FocusKeyOutcome::Ignored };
        let Some(host) = self.caret_row_stops_host_of(focused) else { return FocusKeyOutcome::Ignored };
        if let Some(lp) = ctx.layer_scope_path.as_deref()
            && self.live(lp).is_none_or(|layer| {
                !path_inside_tree(&self.tree, host, layer)
            })
        {
            return FocusKeyOutcome::Ignored;
        }
        if let Some(sp) = ctx.clamp_scope_path.as_deref()
            && self.clamp_scope_node(sp).is_none_or(|scope| {
                host == scope || !self.tree.contains_descendant(scope, host)
            })
        {
            return FocusKeyOutcome::Ignored;
        }
        let host_path = self.tree.node(host).path.clone();

        if focused != host {
            return self.step_from_inner_control(app, host, focused, back, ctx, tx);
        }

        // Focus is on `host` at a message caret stop (possibly with an active selection).
        let current_row = self.collapse_selection_for_tab(host, back);
        let Some(cur_pos) = current_row else {
            if !self.scan_caret_rows(app, &host_path, None, true, back, ctx, tx) {
                return self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
            }
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        };

        // Forward Tab from a row's caret stop visits that row's mounted inner controls first.
        if !back {
            let mounted_row = match &cur_pos {
                RowPos::Mounted(rn) => Some(*rn),
                RowPos::Virtual { list_path, row_index } => self
                    .commit
                    .virtuals
                    .get(list_path)
                    .filter(|v| v.range.contains(row_index))
                    .and_then(|v| v.keys.get(*row_index))
                    .and_then(|k| self.mounted_row_node(list_path, k)),
            };
            if let Some(rn) = mounted_row {
                let order = self.filtered_tab_order(ctx);
                if let Some(&first_ctrl) = self.row_controls(rn, &order).first() {
                    self.focus_control_or_nested(app, host, first_ctrl, false, ctx, tx);
                    tx.local_only = true;
                    return FocusKeyOutcome::Local;
                }
            }
        }

        if !self.scan_caret_rows(app, &host_path, Some(cur_pos), false, back, ctx, tx) {
            return self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
        }
        tx.local_only = true;
        FocusKeyOutcome::Local
    }
}
