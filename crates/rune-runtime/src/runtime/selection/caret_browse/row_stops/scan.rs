//! Scan mounted and virtual rows in Tab order, mounting offscreen rows as needed.

use super::super::pending::{self, Effect, Event, Landing, Scope, Target};
use super::{RowPos, TabFilterCtx};
use crate::runtime::{AppDriver, RuntimeCore, Tx};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    /// Non-virtual mounted row container holding at least one selectable text or Tab-order control.
    Mounted(usize),
    /// Top-level non-empty virtual list belonging to the host, covering logical rows `0..len`.
    Virtual { list_node: usize, list_path: String, len: usize },
}

impl RuntimeCore {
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
            if let Some(len) = self.commit.virtuals.get(lp).map(|v| v.logical_item_count()).filter(|&n| n > 0) {
                out.push(Segment::Virtual { list_node: *ln, list_path: lp.clone(), len });
            }
            return out;
        }

        while j <= host_end {
            if li < lists.len() && j == lists[li].0 {
                let (ln, ref lp) = lists[li];
                if let Some(len) = self.commit.virtuals.get(lp).map(|v| v.logical_item_count()).filter(|&n| n > 0) {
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

    /// Attempts to land on mounted `row_node` entering forward (`!back`) or backward (`back`).
    /// Returns `false` if `row_node` has neither selectable text nor Tab-order controls.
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
                self.focus_host_at_row_start(app, host, ft, ctx.ring);
                return true;
            }
        } else {
            if let Some(ft) = first_text {
                self.focus_host_at_row_start(app, host, ft, ctx.ring);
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
    /// [`pending::step`], returning freshly resolved `(host_idx, row_node_idx, current_row_index)`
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
            let cur = self.edit.selectable.pending_move.target().cloned()?;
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
    #[doc(hidden)] pub fn scan_caret_rows(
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
                    if self
                        .commit
                        .virtuals
                        .get(&list_path)
                        .is_some_and(|v| v.has_unhydrated_prefix() && vrow >= v.keys.len())
                    {
                        self.hydrate_virtual_prefix_to(app, &list_path, vrow.saturating_add(1));
                    }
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
                    let cur_len = self.commit.virtuals.get(&list_path).map_or(0, |v| v.logical_item_count());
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
}
