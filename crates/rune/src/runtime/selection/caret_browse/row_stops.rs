//! Opt-in per-row `Tab` / `Shift+Tab` caret stops inside a
//! `selection_group(true).caret_browsing(true).caret_row_stops(true)` host.
//!
//! Focus stays on the `selection_group` host at each row's caret stop (byte 0 of the row's first
//! selectable text). Mounted focusable controls and inline links inside a row are interleaved
//! immediately after that row's caret stop in document order (and mirrored in reverse on
//! `Shift+Tab`). Unmounted `virtual_rows` / `virtualize` rows are scrolled in and mounted through
//! [`super::pending::step`], skipping non-selectable rows that have no focusable controls.

use super::pending::{self, Effect, Event, Landing, Scope, Target};
use crate::runtime::selectable::phase;
use crate::runtime::selectable::virtual_selection::EndRef;
use crate::runtime::{AppDriver, RuntimeCore, Tx, focus_machine};

/// Active Tab-order scoping captured as paths so `filtered_tab_order` can be recomputed safely
/// after a synchronous virtual-scroll commit shifts node indices.
#[derive(Clone, Debug)]
pub(in crate::runtime) struct TabFilterCtx {
    pub trap_modal_path: Option<String>,
    pub layer_scope_path: Option<String>,
    pub option_tab: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    /// Non-virtual mounted row container holding at least one selectable text or Tab-order control.
    Mounted(usize),
    /// Top-level non-empty virtual list belonging to the host, covering logical rows `0..len`.
    Virtual { list_node: usize, list_path: String, len: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RowPos {
    Mounted(usize),
    Virtual { list_path: String, row_index: usize },
}

impl RuntimeCore {
    /// Nearest enclosing live, focusable, enabled `caret_row_stops(true)` host owning node `i`
    /// (including `i` itself).
    pub(in crate::runtime) fn caret_row_stops_host_of(&self, i: usize) -> Option<usize> {
        let mut cur = Some(i);
        while let Some(idx) = cur {
            if self.is_caret_row_stops_host(&self.tree.nodes[idx])
                && self.can_focus(idx)
                && !self.node_disabled(idx)
            {
                return Some(idx);
            }
            cur = self.tree.nodes[idx].parent();
        }
        None
    }

    /// Top-level live, non-empty virtual lists belonging to `host`, in pre-order tree order
    /// (excluding virtual lists nested inside rows of an outer virtual list of `host`).
    fn top_level_virtual_lists(&self, host: usize) -> Vec<(usize, String)> {
        let lists = self.host_virtual_lists(host);
        let mut out: Vec<(usize, String)> = Vec::with_capacity(lists.len());
        let mut skip_end: Option<usize> = None;
        for (ln, lp) in lists {
            if skip_end.is_some_and(|end| ln <= end) {
                continue;
            }
            skip_end = Some(self.tree.subtree_end(ln));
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
    pub(crate) fn caret_row_owner(&self, host: usize, node: usize) -> Option<usize> {
        let host_end = self.tree.subtree_end(host);
        if node <= host || node > host_end {
            return None;
        }
        let lists = self.top_level_virtual_lists(host);
        for &(ln, _) in &lists {
            let lend = self.tree.subtree_end(ln);
            if node > ln && node <= lend {
                let mut cur = node;
                while let Some(p) = self.tree.nodes[cur].parent() {
                    if p == ln {
                        return Some(cur);
                    }
                    cur = p;
                }
                return None;
            }
        }
        let mut cur = node;
        while let Some(p) = self.tree.nodes[cur].parent() {
            if p == host {
                return Some(cur);
            }
            let p_end = self.tree.subtree_end(p);
            if lists.iter().any(|&(ln, _)| ln > p && ln <= p_end) {
                return Some(cur);
            }
            cur = p;
        }
        None
    }

    /// Ordered document segments inside `host` (non-virtual row containers interleaved with
    /// top-level virtual lists). Skips over virtual list subtrees in O(1) so large lists never
    /// allocate per-row entries.
    fn host_segments(&self, host: usize, order: &[usize]) -> Vec<Segment> {
        let host_end = self.tree.subtree_end(host);
        let lists = self.top_level_virtual_lists(host);
        let mut out = Vec::new();
        let mut li = 0usize;
        let mut j = host + 1;
        let mut last_mounted: Option<usize> = None;

        // If `host` itself is a virtual list, it is the sole segment.
        if let Some((ln, lp)) = lists.first()
            && *ln == host
        {
            if let Some(len) = self.commit.virtuals.get(lp).map(|v| v.keys.len()).filter(|&n| n > 0) {
                out.push(Segment::Virtual { list_node: *ln, list_path: lp.clone(), len });
            }
            return out;
        }

        while j <= host_end {
            if li < lists.len() && j == lists[li].0 {
                let (ln, ref lp) = lists[li];
                if let Some(len) = self.commit.virtuals.get(lp).map(|v| v.keys.len()).filter(|&n| n > 0) {
                    out.push(Segment::Virtual { list_node: ln, list_path: lp.clone(), len });
                    last_mounted = None;
                }
                j = self.tree.subtree_end(ln) + 1;
                li += 1;
                continue;
            }
            let interesting = self.caret_browsing_contains(host, j) || order.contains(&j);
            if interesting
                && let Some(owner) = self.caret_row_owner(host, j)
                && last_mounted != Some(owner)
            {
                out.push(Segment::Mounted(owner));
                last_mounted = Some(owner);
                j = self.tree.subtree_end(owner) + 1;
                continue;
            }
            j += 1;
        }
        out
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
            let lend = self.tree.subtree_end(ln);
            if node > ln && node <= lend {
                let mut cur = node;
                while let Some(p) = self.tree.nodes[cur].parent() {
                    if p == ln {
                        let key = self.tree.nodes[cur].key.as_deref()?;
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
        let row_end = self.tree.subtree_end(row_node);
        (row_node..=row_end).find(|&j| self.caret_browsing_contains(host, j))
    }

    /// Focusable controls from filtered Tab `order` inside mounted row `row_node`, preserving
    /// `order`'s sequence.
    fn row_controls(&self, row_node: usize, order: &[usize]) -> Vec<usize> {
        let row_end = self.tree.subtree_end(row_node);
        order.iter().copied().filter(|&j| j >= row_node && j <= row_end).collect()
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
                    let path = self.tree.nodes[mi].path.clone();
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

    /// Focuses `host` (keeping focus when already there and marking keyboard navigation) and lands
    /// a collapsed caret at byte 0 of `first_text`.
    fn focus_host_at_row_start(&mut self, app: &mut dyn AppDriver, host: usize, first_text: usize) {
        let host_path = self.tree.nodes[host].path.clone();
        if self.kbd.focus.path() != Some(host_path.as_str()) {
            self.set_focus(app, Some(host_path.to_string()), true);
        } else {
            self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
        }
        self.land_caret(first_text, 0, parley::Affinity::Downstream, None, None);
        self.edit.caret_blink.activity();
    }

    /// Focuses and reveals inner control `ctrl`, entering its inline links at the appropriate end.
    fn focus_row_control(&mut self, app: &mut dyn AppDriver, ctrl: usize, back: bool, tx: &mut Tx) {
        self.focus_and_reveal(app, ctrl, tx);
        self.edit.enter_links(&self.tree.nodes[ctrl], back);
    }

    /// Attempts to land on mounted `row_node` entering forward (`!back`) or backward (`back`).
    /// Returns `false` if `row_node` has neither selectable text nor Tab-order controls.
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
            self.focus_row_control(app, ctrl, back, tx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn enter_mounted_row(
        &mut self,
        app: &mut dyn AppDriver,
        host: usize,
        row_node: usize,
        back: bool,
        order: &[usize],
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) -> bool {
        let first_text = self.first_row_text(host, row_node);
        let controls = self.row_controls(row_node, order);
        if back {
            if let Some(&last_ctrl) = controls.last() {
                self.focus_control_or_nested(app, host, last_ctrl, true, ctx, tx);
                return true;
            }
            if let Some(ft) = first_text {
                self.focus_host_at_row_start(app, host, ft);
                return true;
            }
        } else {
            if let Some(ft) = first_text {
                self.focus_host_at_row_start(app, host, ft);
                return true;
            }
            if let Some(&first_ctrl) = controls.first() {
                self.focus_control_or_nested(app, host, first_ctrl, false, ctx, tx);
                return true;
            }
        }
        false
    }

    /// Scrolls and mounts unmounted virtual row `(row_index, row_key)` through
    /// [`super::pending::step`], returning freshly resolved `(host_idx, row_node_idx, current_row_index)`
    /// once mounted. Always leaves `pending_move` in `State::Idle`.
    fn mount_virtual_row_for_tab(
        &mut self,
        app: &mut dyn AppDriver,
        host_path: &str,
        list_path: &str,
        row_index: usize,
        row_key: &str,
        back: bool,
    ) -> Option<(usize, usize, usize)> {
        self.cancel_pending_caret();
        let target = Target {
            scope: Scope::FocusedCaretHost,
            host_path: host_path.to_owned(),
            list_path: list_path.to_owned(),
            row_index,
            row_key: row_key.to_owned(),
            rel_path: None,
            landing: Landing::Start,
            shift: false,
            goal_x: None,
            scan_dir: if back { -1 } else { 1 },
        };
        let initial = pending::step(&mut self.edit.selectable.pending_move, Event::Request(target));
        for eff in initial {
            if let Effect::ScrollAndMount { list_path: lp, row_index: ri, row_key: rk, page_y, down } = eff {
                self.scroll_and_mount_virtual_row(app, &lp, ri, &rk, page_y, down);
            }
        }
        for _ in 0..=pending::MAX_SEEK_HOPS + 1 {
            let Some(cur) = self.edit.selectable.pending_move.target().cloned() else {
                return None;
            };
            let host_valid = self
                .live(&cur.host_path)
                .is_some_and(|h| self.is_caret_row_stops_host(&self.tree.nodes[h]) && self.can_focus(h) && !self.node_disabled(h));
            let current_index = self
                .commit
                .virtuals
                .get(&cur.list_path)
                .filter(|_| self.virtual_list_allowed(&cur.list_path))
                .and_then(|v| v.index_of(&cur.row_key));
            let mounted = current_index.is_some_and(|idx| {
                self.commit.virtuals.get(&cur.list_path).is_some_and(|v| v.range.contains(&idx))
                    && self.mounted_row_node(&cur.list_path, &cur.row_key).is_some()
            });
            let ev = Event::Check {
                host_valid,
                current_index,
                mounted,
                // Treat any mounted row as ready so `enter_mounted_row` can inspect both
                // selectable texts and focusable controls (e.g. a button on a divider row).
                has_selectable: mounted,
                next_in_scan: None,
            };
            let effects = pending::step(&mut self.edit.selectable.pending_move, ev);
            if effects.is_empty() {
                return None;
            }
            for eff in effects {
                match eff {
                    Effect::ScrollAndMount { list_path: lp, row_index: ri, row_key: rk, page_y, down } => {
                        self.scroll_and_mount_virtual_row(app, &lp, ri, &rk, page_y, down);
                    }
                    Effect::Land(landed) => {
                        let host = self.live(&landed.host_path)?;
                        let row_node = self.mounted_row_node(&landed.list_path, &landed.row_key)?;
                        return Some((host, row_node, landed.row_index));
                    }
                }
            }
        }
        self.cancel_pending_caret();
        None
    }

    /// Scans logical rows inside `host_path` starting from `start` (inclusive when
    /// `include_start`) in direction `!back` (forward) or `back` (backward). Returns `true` if a
    /// caret stop or inner control took focus, or `false` when the end of `host` was reached.
    #[allow(clippy::too_many_arguments)]
    fn scan_caret_rows(
        &mut self,
        app: &mut dyn AppDriver,
        host_path: &str,
        start: Option<RowPos>,
        include_start: bool,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) -> bool {
        let Some(mut host) = self.live(host_path) else { return false };
        let mut order = self.filtered_tab_order(ctx);
        let mut segments = self.host_segments(host, &order);
        if segments.is_empty() {
            return false;
        }
        let (mut seg_idx, mut vrow) = match start {
            None if back => {
                let s = segments.len() - 1;
                let vr = match &segments[s] {
                    Segment::Mounted(_) => 0,
                    Segment::Virtual { len, .. } => len.saturating_sub(1),
                };
                (s, vr)
            }
            None => (0, 0),
            Some(RowPos::Mounted(m)) => {
                let Some(s) = segments.iter().position(|seg| matches!(seg, Segment::Mounted(x) if *x == m)) else {
                    return false;
                };
                if include_start {
                    (s, 0)
                } else if back {
                    let Some(ps) = s.checked_sub(1) else { return false };
                    let vr = match &segments[ps] {
                        Segment::Mounted(_) => 0,
                        Segment::Virtual { len, .. } => len.saturating_sub(1),
                    };
                    (ps, vr)
                } else {
                    if s + 1 >= segments.len() { return false; }
                    (s + 1, 0)
                }
            }
            Some(RowPos::Virtual { list_path, row_index }) => {
                let Some(s) = segments.iter().position(|seg| matches!(seg, Segment::Virtual { list_path: lp, .. } if lp == &list_path)) else {
                    return false;
                };
                let len = match &segments[s] {
                    Segment::Virtual { len, .. } => *len,
                    Segment::Mounted(_) => unreachable!(),
                };
                if include_start {
                    if row_index >= len { return false; }
                    (s, row_index)
                } else if back {
                    if let Some(prev) = row_index.checked_sub(1) {
                        (s, prev.min(len.saturating_sub(1)))
                    } else {
                        let Some(ps) = s.checked_sub(1) else { return false };
                        let vr = match &segments[ps] {
                            Segment::Mounted(_) => 0,
                            Segment::Virtual { len: plen, .. } => plen.saturating_sub(1),
                        };
                        (ps, vr)
                    }
                } else if row_index + 1 < len {
                    (s, row_index + 1)
                } else {
                    if s + 1 >= segments.len() { return false; }
                    (s + 1, 0)
                }
            }
        };

        let mut remount_hops = 0u8;
        loop {
            match segments.get(seg_idx).cloned() {
                None => return false,
                Some(Segment::Mounted(row_node)) => {
                    if self.enter_mounted_row(app, host, row_node, back, &order, ctx, tx) {
                        return true;
                    }
                    if back {
                        let Some(ps) = seg_idx.checked_sub(1) else { return false };
                        seg_idx = ps;
                        vrow = match &segments[seg_idx] {
                            Segment::Mounted(_) => 0,
                            Segment::Virtual { len, .. } => len.saturating_sub(1),
                        };
                    } else {
                        seg_idx += 1;
                        vrow = 0;
                    }
                }
                Some(Segment::Virtual { list_path, .. }) => {
                    let row_key = self
                        .commit
                        .virtuals
                        .get(&list_path)
                        .and_then(|v| v.keys.get(vrow).cloned());
                    let Some(row_key) = row_key else {
                        if back {
                            let Some(ps) = seg_idx.checked_sub(1) else { return false };
                            seg_idx = ps;
                            vrow = match &segments[seg_idx] {
                                Segment::Mounted(_) => 0,
                                Segment::Virtual { len, .. } => len.saturating_sub(1),
                            };
                        } else {
                            seg_idx += 1;
                            vrow = 0;
                        }
                        continue;
                    };
                    let mounted_node = self
                        .commit
                        .virtuals
                        .get(&list_path)
                        .filter(|v| v.range.contains(&vrow))
                        .and_then(|_| self.mounted_row_node(&list_path, &row_key));
                    let row_node = match mounted_node {
                        Some(rn) => rn,
                        None => {
                            if remount_hops >= pending::MAX_SEEK_HOPS {
                                return false;
                            }
                            remount_hops += 1;
                            let Some((new_host, rn, cur_idx)) =
                                self.mount_virtual_row_for_tab(app, host_path, &list_path, vrow, &row_key, back)
                            else {
                                return false;
                            };
                            host = new_host;
                            vrow = cur_idx;
                            order = self.filtered_tab_order(ctx);
                            segments = self.host_segments(host, &order);
                            let Some(new_s) = segments
                                .iter()
                                .position(|seg| matches!(seg, Segment::Virtual { list_path: lp, .. } if lp == &list_path))
                            else {
                                return false;
                            };
                            seg_idx = new_s;
                            rn
                        }
                    };
                    if self.enter_mounted_row(app, host, row_node, back, &order, ctx, tx) {
                        return true;
                    }
                    let cur_len = self.commit.virtuals.get(&list_path).map_or(0, |v| v.keys.len());
                    if back {
                        if let Some(prev) = vrow.checked_sub(1) {
                            vrow = prev.min(cur_len.saturating_sub(1));
                        } else {
                            let Some(ps) = seg_idx.checked_sub(1) else { return false };
                            seg_idx = ps;
                            vrow = match &segments[seg_idx] {
                                Segment::Mounted(_) => 0,
                                Segment::Virtual { len, .. } => len.saturating_sub(1),
                            };
                        }
                    } else if vrow + 1 < cur_len {
                        vrow += 1;
                    } else {
                        seg_idx += 1;
                        vrow = 0;
                    }
                }
            }
        }
    }

    /// Moves focus out of `caret_row_stops` host `host_path` to the next (`!back`) or previous
    /// (`back`) Tab stop outside its subtree, supporting nested and adjacent `caret_row_stops`
    /// hosts and wrap-around when no outside stop exists.
    fn exit_caret_row_stops_host(
        &mut self,
        app: &mut dyn AppDriver,
        host_path: &str,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) {
        let Some(host) = self.live(host_path) else { return };
        // If nested inside an outer `caret_row_stops` host, continue stepping inside the outer one
        // from `host`'s own position as an inner control.
        if let Some(outer) = self.tree.nodes[host].parent().and_then(|p| self.caret_row_stops_host_of(p)) {
            self.step_from_inner_control(app, outer, host, back, ctx, tx);
            return;
        }
        let order = self.filtered_tab_order(ctx);
        let host_end = self.tree.subtree_end(host);
        let outside = |&j: &usize| !(j >= host && j <= host_end);
        let host_key = crate::runtime::input::focus::tab_sort_key(&self.tree.nodes, host);
        let host_pos = order
            .iter()
            .position(|&j| j == host)
            .unwrap_or_else(|| order.iter().position(|&j| crate::runtime::input::focus::tab_sort_key(&self.tree.nodes, j) > host_key).unwrap_or(order.len()));
        let picked = if back {
            order[..host_pos]
                .iter()
                .rev()
                .chain(order[host_pos..].iter().rev())
                .copied()
                .find(outside)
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
                    self.enter_caret_row_stops_host(app, other, back, ctx, tx);
                } else {
                    self.focus_row_control(app, next, back, tx);
                }
            }
            None => {
                self.enter_caret_row_stops_host(app, host, back, ctx, tx);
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
    ) {
        let host_path = self.tree.nodes[host].path.clone();
        // Collapse any lingering non-empty selection inside `host` before moving.
        self.collapse_selection_for_tab(host, back);
        let order = self.filtered_tab_order(ctx);
        let Some(row_node) = self.caret_row_owner(host, ctrl) else {
            self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
            return;
        };
        let controls = self.row_controls(row_node, &order);
        let ctrl_pos = controls.iter().position(|&j| j == ctrl);
        let next_ctrl = match ctrl_pos {
            Some(p) if back => p.checked_sub(1).map(|k| controls[k]),
            Some(p) => controls.get(p + 1).copied(),
            None => {
                let key = crate::runtime::input::focus::tab_sort_key(&self.tree.nodes, ctrl);
                if back {
                    controls
                        .iter()
                        .rev()
                        .copied()
                        .find(|&j| crate::runtime::input::focus::tab_sort_key(&self.tree.nodes, j) < key)
                } else {
                    controls
                        .iter()
                        .copied()
                        .find(|&j| crate::runtime::input::focus::tab_sort_key(&self.tree.nodes, j) > key)
                }
            }
        };
        if let Some(nc) = next_ctrl {
            self.focus_control_or_nested(app, host, nc, back, ctx, tx);
            return;
        }
        // Shift+Tab before the row's first inner control returns to that row's caret stop (if any).
        if back && let Some(ft) = self.first_row_text(host, row_node) {
            self.focus_host_at_row_start(app, host, ft);
            return;
        }
        let start = self.row_pos_of_node(host, ctrl);
        if !self.scan_caret_rows(app, &host_path, start, false, back, ctx, tx) {
            self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
        }
    }

    /// Enters `caret_row_stops` host `host` from outside (`!back`: first row's caret stop or
    /// control; `back`: last row's last control or caret stop).
    pub(in crate::runtime) fn enter_caret_row_stops_host(
        &mut self,
        app: &mut dyn AppDriver,
        host: usize,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) {
        let host_path = self.tree.nodes[host].path.clone();
        if !self.scan_caret_rows(app, &host_path, None, true, back, ctx, tx) {
            if let Some(h) = self.live(&host_path) {
                self.focus_and_reveal(app, h, tx);
            }
        }
    }

    /// Handles `Tab` (`!back`) or `Shift+Tab` (`back`) when keyboard focus is currently on or
    /// inside a `caret_row_stops(true)` host. Returns `false` when focus is outside all such hosts.
    pub(in crate::runtime) fn caret_row_tab(
        &mut self,
        app: &mut dyn AppDriver,
        back: bool,
        ctx: &TabFilterCtx,
        tx: &mut Tx,
    ) -> bool {
        let Some(focused) = self.focused_index() else { return false };
        let Some(host) = self.caret_row_stops_host_of(focused) else { return false };
        if let Some(lp) = ctx.layer_scope_path.as_deref()
            && let Some(layer) = self.live(lp)
            && !crate::runtime::input::focus::path_inside(&self.tree.nodes, host, layer)
        {
            return false;
        }
        let host_path = self.tree.nodes[host].path.clone();

        if focused != host {
            self.step_from_inner_control(app, host, focused, back, ctx, tx);
            return true;
        }

        // Focus is on `host` at a message caret stop (possibly with an active selection).
        let current_row = self.collapse_selection_for_tab(host, back);
        let Some(cur_pos) = current_row else {
            if !self.scan_caret_rows(app, &host_path, None, true, back, ctx, tx) {
                self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
            }
            return true;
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
                    return true;
                }
            }
        }

        if !self.scan_caret_rows(app, &host_path, Some(cur_pos), false, back, ctx, tx) {
            self.exit_caret_row_stops_host(app, &host_path, back, ctx, tx);
        }
        true
    }
}