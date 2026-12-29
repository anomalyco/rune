//! Focus-group navigation (`Arrow`, `Home`, `End`, `PageUp`/`PageDown`, and type-select) across
//! unmounted virtual list rows (`virtual_rows`, `virtual_cols`, `virtual_grid`, `virtualize`).

use super::*;
use crate::el::virtual_list::VirtualList;
use super::keys::{focus_group_arrow_dir, focus_group_clamped, lower_starts_with};

/// Upper bound on consecutive non-focusable rows (headers, dividers, disabled rows) skipped in a
/// single arrow, Home, End, or Page step so an all-disabled list never loops unboundedly.
const MAX_SKIP_ROWS: usize = 64;

/// Upper bound on matching unmounted rows probed during a single type-select key press when a
/// matching row turns out to have no focusable member in the group.
const MAX_TYPE_SELECT_CANDIDATES: usize = 16;

/// Advances `cur` by one step in `scan_dir` (`+1` or `-1`) over `0..len`, wrapping unless
/// `clamped`, and stopping before revisiting `start`.
fn next_row_in_dir(cur: usize, len: usize, scan_dir: isize, clamped: bool, start: usize) -> Option<usize> {
    if len == 0 || scan_dir == 0 {
        return None;
    }
    let next = if scan_dir > 0 {
        if cur + 1 < len {
            cur + 1
        } else if clamped {
            return None;
        } else {
            0
        }
    } else if cur > 0 {
        cur - 1
    } else if clamped {
        return None;
    } else {
        len - 1
    };
    (next != start).then_some(next)
}

/// Origin of focus when routing a roving `focus_group` key across a virtual list.
pub(super) enum GroupFocusOrigin {
    Mounted(usize),
    Virtual {
        row_key: crate::el::virtual_list::RowKey,
        row_index: usize,
        has_highlight: bool,
        selected: bool,
        prev_sibling: Option<String>,
        next_sibling: Option<String>,
    },
}

impl RuntimeCore {
    /// Handles focus-group navigation (`Arrow`, `Home`, `End`, `PageUp`/`PageDown`, and
    /// type-select with `El::virtual_row_labels`) when focus group `g` wraps a single live
    /// virtual list whose rows hold all of the group's items.
    ///
    /// Returns:
    /// - `None` when `g` is not a pure virtual focus group (or on type-select without
    ///   `El::virtual_row_labels`, so the existing mounted-item path runs unchanged).
    /// - `Some(FocusKeyOutcome::Local | Handled)` when the key was handled.
    /// - `Some(FocusKeyOutcome::Ignored)` when `g` is a virtual focus group but this key is not a handled group
    ///   navigation / matching type-select key (so Space/Enter, scroll, or fallback keys still
    ///   run).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn virtual_focus_group_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        shown: bool,
        focused: usize,
        g: usize,
        items: &[usize],
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> Option<FocusKeyOutcome> {
        self.virtual_focus_group_key_from(app, ev, shown, GroupFocusOrigin::Mounted(focused), g, items, physical_key, tx)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn virtual_focus_group_key_from(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        shown: bool,
        origin: GroupFocusOrigin,
        g: usize,
        items: &[usize],
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> Option<FocusKeyOutcome> {
        let outcome = |cb: bool| if cb { FocusKeyOutcome::Handled } else { FocusKeyOutcome::Local };
        let (vl, list_path) = self.group_virtual_list(g, items)?;
        let (len, row_labels, cur_row) = {
            let v = self.commit.virtuals.get(&list_path)?;
            let len = v.logical_item_count();
            if len == 0 {
                return None;
            }
            let cur_row = match &origin {
                GroupFocusOrigin::Mounted(focused) => (*focused != g)
                    .then(|| self.virtual_row_of_node(vl, v, *focused))
                    .flatten(),
                GroupFocusOrigin::Virtual { row_key, row_index, .. } => {
                    v.index_of(row_key.as_str()).or(Some((*row_index).min(len - 1)))
                }
            };
            (len, v.row_labels.clone(), cur_row)
        };
        let mounted_focused = match &origin {
            GroupFocusOrigin::Mounted(f) => Some(*f),
            GroupFocusOrigin::Virtual { .. } => None,
        };
        let (has_highlight, is_selected, prev_sibling, next_sibling) = match origin {
            GroupFocusOrigin::Mounted(f) => {
                let n = self.tree.node(f);
                (n.focus.highlight.is_some(), n.focus.selected, None, None)
            }
            GroupFocusOrigin::Virtual { has_highlight, selected, prev_sibling, next_sibling, .. } => {
                (has_highlight, selected, prev_sibling, next_sibling)
            }
        };
        let has_move_cb = self.tree.node(g).focus.on_group_move.is_some();
        let prev_focus = has_move_cb.then(|| self.kbd.focus.owned()).flatten();
        let group_path = self.tree.node(g).path.to_string();
        let role = self.tree.node(g).role();
        let (backward, forward) = focus_group_arrow_dir(self.tree.node(g), &ev.key);
        let page = matches!(ev.key, Key::PageUp | Key::PageDown) && PAGED_ROLES.contains(&role);
        let clamped = focus_group_clamped(self.tree.node(g));
        let wrap_disabled = self.tree.node(g).focus.group_wrap == Some(false);

        if !(backward || forward || page || matches!(ev.key, Key::Home | Key::End)) {
            if let Key::Text(t) = &ev.key
                && TYPE_SELECT_ROLES.contains(&role)
                && (!t.trim().is_empty() || (t == " " && self.kbd.type_select.is_active(self.now_clock())))
            {
                let labels = row_labels?;
                let matched = self.virtual_type_select(
                    app,
                    &group_path,
                    &list_path,
                    prev_focus.as_deref(),
                    cur_row,
                    &labels,
                    t,
                    physical_key,
                    tx,
                );
                if matched.is_none() && t == " " {
                    tx.local_only = true;
                    return Some(FocusKeyOutcome::Local);
                }
                return Some(matched.map_or(FocusKeyOutcome::Ignored, outcome));
            }
            return Some(FocusKeyOutcome::Ignored);
        }

        self.kbd.type_select.reset();
        let mut target_path: Option<String> = None;
        let (target_row, prefer_last, scan_dir, clamp_scan) = match (cur_row, &ev.key) {
            (_, Key::Home) => (0, false, 1, true),
            (_, Key::End) => (len - 1, true, -1, true),
            (None, Key::PageUp) => (0, false, 1, true),
            (None, Key::PageDown) => (len - 1, true, -1, true),
            (None, _) if forward => (0, false, 1, clamped),
            (None, _) => (len - 1, true, -1, clamped),
            (Some(row), Key::PageUp | Key::PageDown) => {
                let down = ev.key == Key::PageDown;
                let multi_in_row = self
                    .commit
                    .virtuals
                    .get(&list_path)
                    .and_then(|v| v.keys.get(row).map(|k| k.as_str().to_owned()))
                    .and_then(|rk| self.mounted_row_group_items(&group_path, &list_path, &rk))
                    .is_some_and(|(a, b)| a != b);
                if multi_in_row
                    && let Some(focused) = mounted_focused
                    && let Some(pos) = items.iter().position(|&j| j == focused)
                {
                    let paged = self.page_item(items, pos, down);
                    let at_mounted_edge = self.commit.virtuals.get(&list_path).is_some_and(|v| {
                        (down && paged + 1 == items.len() && v.range.end < len)
                            || (!down && paged == 0 && v.range.start > 0)
                    });
                    if !at_mounted_edge {
                        let cb = self.focus_group_item(
                            app,
                            &group_path,
                            &list_path,
                            prev_focus.as_deref(),
                            items[paged],
                            physical_key,
                            tx,
                        );
                        return Some(outcome(cb));
                    }
                }
                if down
                    && let Some(need) = self
                        .commit
                        .virtuals
                        .get(&list_path)
                        .filter(|v| v.has_unhydrated_prefix() && row < v.keys.len())
                        .map(|v| v.prefix_hydration_target(v.pad_start_f64() + v.item_offset(row) + 0.5))
                {
                    self.hydrate_virtual_prefix_to(app, &list_path, need);
                }
                let target = self
                    .commit
                    .virtuals
                    .get(&list_path)
                    .map_or(row, |v| self.page_virtual_row(v, row, down));
                if down {
                    (target, false, 1, true)
                } else {
                    (target, true, -1, true)
                }
            }
            (Some(row), _) if has_highlight && !shown => {
                if backward && !is_selected && !wrap_disabled {
                    (len - 1, true, -1, clamped)
                } else if let Some(focused) = mounted_focused {
                    let cb = self.focus_group_item(
                        app, &group_path, &list_path, prev_focus.as_deref(), focused, physical_key, tx,
                    );
                    return Some(outcome(cb));
                } else {
                    (row, false, 1, clamped)
                }
            }
            (Some(row), _) => {
                let same_row = if let Some(focused) = mounted_focused {
                    let row_key = self.commit.virtuals.get(&list_path)
                        .and_then(|v| v.keys.get(row).map(|k| k.as_str().to_owned()));
                    if let Some(rk) = row_key.as_deref()
                        && let Some(sibling) = self.sibling_in_mounted_row(&group_path, &list_path, rk, focused, forward)
                    {
                        let cb = self.focus_group_item(
                            app, &group_path, &list_path, prev_focus.as_deref(), sibling, physical_key, tx,
                        );
                        return Some(outcome(cb));
                    }
                    None
                } else if forward {
                    next_sibling
                } else {
                    prev_sibling
                };
                if let Some(sibling) = same_row {
                    target_path = Some(sibling);
                    (row, !forward, if forward { 1 } else { -1 }, clamped)
                } else if backward {
                    if row == 0 {
                        if clamped {
                            if let Some(focused) = mounted_focused {
                                let cb = self.focus_group_item(
                                    app, &group_path, &list_path, prev_focus.as_deref(), focused, physical_key, tx,
                                );
                                return Some(outcome(cb));
                            }
                            (0, false, 1, true)
                        } else {
                            (len - 1, true, -1, clamped)
                        }
                    } else {
                        (row - 1, true, -1, clamped)
                    }
                } else if row + 1 >= len {
                    if clamped {
                        if let Some(focused) = mounted_focused {
                            let cb = self.focus_group_item(
                                app, &group_path, &list_path, prev_focus.as_deref(), focused, physical_key, tx,
                            );
                            return Some(outcome(cb));
                        }
                        (len - 1, true, -1, true)
                    } else {
                        (0, false, 1, clamped)
                    }
                } else {
                    (row + 1, false, 1, clamped)
                }
            }
        };

        let cb = self
            .focus_virtual_row(
                app,
                &group_path,
                &list_path,
                prev_focus.as_deref(),
                target_row,
                target_path,
                prefer_last,
                scan_dir,
                clamp_scan,
                physical_key,
                tx,
            )
            .unwrap_or_else(|| {
                tx.local_only = true;
                false
            });
        Some(outcome(cb))
    }

    /// Returns the virtual list node index when focus group `g` wraps a single live, reachable
    /// virtual list and has no mounted focusable group items outside that list.
    fn group_virtual_list_index(&self, g: usize, items: &[usize]) -> Option<usize> {
        if self.commit.virtuals.is_empty() {
            return None;
        }
        let g_present = self.tree.is_present(g);
        let mut found: Option<usize> = None;
        for j in self.tree.walk_preorder(g) {
            if g_present && self.tree.is_exiting(j) {
                continue;
            }
            let nj = self.tree.node(j);
            if !self.commit.virtuals.contains_key(nj.path.as_str()) {
                continue;
            }
            let owned_by_g = j == g
                || (!nj.focus.group
                    && !self.takes_focus(nj)
                    && self.focus_group(j) == Some(g));
            if !owned_by_g {
                continue;
            }
            if !self.allowed(j)
                || self.subtree_exiting(j)
                || self.subtree_unmounted(j)
                || nj.hidden()
                || nj.focus.disabled
                || ancestor_disabled_tree(&self.tree, j)
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(j);
        }
        let vl = found?;
        if !items.iter().all(|&j| path_inside(&self.tree, j, vl)) {
            return None;
        }
        Some(vl)
    }

    /// Returns `(vl_idx, list_path)` when focus group `g` wraps a single live, reachable virtual
    /// list and has no mounted focusable group items outside that list.
    fn group_virtual_list(&self, g: usize, items: &[usize]) -> Option<(usize, String)> {
        let vl = self.group_virtual_list_index(g, items)?;
        Some((vl, self.tree.node(vl).path.to_string()))
    }

    /// Returns the logical item index in `v` whose direct row child of `vl` contains `node_idx`.
    fn virtual_row_of_node(&self, vl: usize, v: &VirtualList, node_idx: usize) -> Option<usize> {
        let row_node = ancestor_indices(&self.tree, Some(node_idx))
            .find(|&p| self.tree.parent_of(p) == Some(vl))?;
        let key = self.tree.node(row_node).key.as_deref()?;
        v.index_of(key)
    }

    /// Returns `(first, last)` focusable group members of `group_path` inside the currently
    /// mounted row `row_key` of `list_path`.
    fn mounted_row_group_items(
        &self,
        group_path: &str,
        list_path: &str,
        row_key: &str,
    ) -> Option<(usize, usize)> {
        let g = self.live(group_path)?;
        let row_path = crate::runtime::commit::path::node_path(list_path, Some(row_key), 0);
        let anchor = self.live(&row_path)?;
        let a_present = self.tree.is_present(anchor);
        let mut first = None;
        let mut last = None;
        for j in self.tree.walk_preorder(anchor) {
            if !(a_present && self.tree.is_exiting(j))
                && self.can_focus(j)
                && self.focus_group(j) == Some(g)
            {
                if first.is_none() {
                    first = Some(j);
                }
                last = Some(j);
            }
        }
        Some((first?, last?))
    }

    /// Next (`forward == true`) or previous focusable member of `group_path` inside the same
    /// mounted virtual row as `focused`, if any (for multi-item banded rows).
    fn sibling_in_mounted_row(
        &self,
        group_path: &str,
        list_path: &str,
        row_key: &str,
        focused: usize,
        forward: bool,
    ) -> Option<usize> {
        let g = self.live(group_path)?;
        let row_path = crate::runtime::commit::path::node_path(list_path, Some(row_key), 0);
        let anchor = self.live(&row_path)?;
        let a_present = self.tree.is_present(anchor);
        let mut seen_focused = false;
        let mut prev = None;
        for j in self.tree.walk_preorder(anchor) {
            if a_present && self.tree.is_exiting(j) {
                continue;
            }
            if j == focused {
                seen_focused = true;
                if !forward {
                    break;
                }
                continue;
            }
            if !self.can_focus(j) || self.focus_group(j) != Some(g) {
                continue;
            }
            if forward {
                if seen_focused {
                    return Some(j);
                }
            } else {
                prev = Some(j);
            }
        }
        prev
    }

    /// Logical target row index for `PageDown` (`down == true`) or `PageUp` across the full
    /// `0..len` virtual list, matching [`Self::page_item`]'s viewport-span semantics in O(log N).
    fn page_virtual_row(&self, v: &VirtualList, cur_row: usize, down: bool) -> usize {
        let len = v.logical_item_count();
        let hydrated = v.keys.len();
        if len <= 1 {
            return 0;
        }
        let vp_extent = self
            .live(&v.scroll_path)
            .map(|s| {
                let n = self.tree.node(s);
                f64::from(if v.horizontal { self.node_w(n) } else { self.node_h(n) })
            })
            .filter(|&e| e > 0.0)
            .unwrap_or_else(|| f64::from(v.viewport));
        if vp_extent <= 0.0 || !vp_extent.is_finite() {
            return if down { len - 1 } else { 0 };
        }
        let pad = v.pad_start_f64();
        if down {
            let at_start = v.item_offset(cur_row);
            let limit = at_start + vp_extent + 0.5;
            let mut cand = v.row_at(pad + limit).unwrap_or(len - 1);
            while cand > cur_row && v.item_offset(cand) + v.item_extent_f64(cand) > limit {
                cand -= 1;
            }
            while cand + 1 < hydrated && v.item_offset(cand + 1) + v.item_extent_f64(cand + 1) <= limit {
                cand += 1;
            }
            if cand <= cur_row {
                (cur_row + 1).min(len - 1)
            } else {
                cand
            }
        } else {
            let at_end = v.item_offset(cur_row) + v.item_extent_f64(cur_row);
            let limit = at_end - vp_extent - 0.5;
            let mut cand = v.row_at(pad + limit.max(0.0)).unwrap_or(0).min(cur_row);
            while cand < cur_row && v.item_offset(cand) < limit {
                cand += 1;
            }
            while cand > 0 && v.item_offset(cand - 1) >= limit {
                cand -= 1;
            }
            if cand >= cur_row {
                cur_row.saturating_sub(1)
            } else {
                cand
            }
        }
    }

    /// Builds the [`FocusGroupMove`] payload for mounted `target` inside virtual list `vl`.
    fn virtual_focus_group_move_at(
        &self,
        vl: usize,
        list_path: &str,
        target: usize,
    ) -> Option<crate::FocusGroupMove> {
        let v = self.commit.virtuals.get(list_path)?;
        let index = self.virtual_row_of_node(vl, v, target)?;
        let key = self.tree.node(target)
            .key
            .as_deref()
            .map(str::to_owned)
            .or_else(|| v.keys.get(index).map(|k| k.as_str().to_owned()));
        Some(crate::FocusGroupMove::from_parts(index, key))
    }

    /// Builds the [`FocusGroupMove`] payload for mounted `target` inside virtual list `list_path`.
    fn virtual_focus_group_move(
        &self,
        list_path: &str,
        target: usize,
    ) -> Option<crate::FocusGroupMove> {
        let vl = self.live(list_path)?;
        self.virtual_focus_group_move_at(vl, list_path, target)
    }

    /// Maps `target` in focus group `g` to its logical virtual row [`FocusGroupMove`] when `g`
    /// wraps a single virtual list (used when eager fallback handles type-select without
    /// `El::virtual_row_labels`).
    #[doc(hidden)] pub fn virtual_focus_group_move_in_group(
        &self,
        g: usize,
        items: &[usize],
        target: usize,
    ) -> Option<crate::FocusGroupMove> {
        let vl = self.group_virtual_list_index(g, items)?;
        self.virtual_focus_group_move_at(vl, self.tree.node(vl).path.as_str(), target)
    }

    /// Focuses mounted group member `target`, reveals it, and triggers `focus_follows` (`on_press`)
    /// and `El::on_focus_group_move` when applicable.
    #[allow(clippy::too_many_arguments)]
    fn focus_group_item(
        &mut self,
        app: &mut dyn AppDriver,
        group_path: &str,
        list_path: &str,
        prev_focus: Option<&str>,
        target: usize,
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> bool {
        let moved = self
            .live(group_path)
            .is_some_and(|g| self.tree.node(g).focus.on_group_move.is_some())
            && prev_focus != Some(self.tree.node(target).path.as_str());
        let move_info = moved
            .then(|| self.virtual_focus_group_move(list_path, target))
            .flatten();
        let (changed, cb_changed) = self.focus_and_reveal_inner(app, target, true, link_focus::LinkFocusEntry::None, tx);
        let ran = if let Some(g) = self.live(group_path) {
            self.run_focus_group_callbacks(app, g, target, moved, move_info, physical_key, tx)
        } else {
            tx.local_only = true;
            false
        };
        changed || cb_changed || ran
    }

    /// Completes a virtual focus transfer whose focus already landed inside `row_path` during
    /// `commit_virtual_scroll`: ensures a nested target inside a tall row is scrolled into view
    /// and runs `focus_follows` (`on_press`) and `El::on_focus_group_move` if enabled.
    #[allow(clippy::too_many_arguments)]
    fn finish_landed_virtual_focus(
        &mut self,
        app: &mut dyn AppDriver,
        group_path: &str,
        list_path: &str,
        row_path: &str,
        prev_focus: Option<&str>,
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> bool {
        if let Some(target) = self.focused_index()
            && let Some(anchor) = self.live(row_path)
            && path_inside(&self.tree, target, anchor)
        {
            if target != anchor {
                let target_path = self.tree.node(target).path.to_string();
                tx.cold_mut()
                    .scroll_to
                    .push(crate::runtime::ScrollReveal::for_focus(None, target_path));
            }
            if let Some(g) = self.live(group_path) {
                let moved = self.tree.node(g).focus.on_group_move.is_some()
                    && prev_focus != Some(self.tree.node(target).path.as_str());
                let move_info = moved
                    .then(|| self.virtual_focus_group_move(list_path, target))
                    .flatten();
                return self.run_focus_group_callbacks(app, g, target, moved, move_info, physical_key, tx);
            }
        }
        tx.local_only = true;
        false
    }

    /// Scrolls to, mounts (if unmounted), and focuses row `start_row` of virtual list `list_path`
    /// in focus group `group_path`. When `scan_dir != 0` and a row has no focusable member in the
    /// group, steps across subsequent rows up to `MAX_SKIP_ROWS`.
    #[allow(clippy::too_many_arguments)]
    fn focus_virtual_row(
        &mut self,
        app: &mut dyn AppDriver,
        group_path: &str,
        list_path: &str,
        prev_focus: Option<&str>,
        start_row: usize,
        mut target_path: Option<String>,
        mut prefer_last: bool,
        scan_dir: isize,
        clamped: bool,
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> Option<bool> {
        let (mut cur, mut sync_cb, prev_cb_dirty) = (start_row, false, self.kbd.focus_cb_dirty);
        for _ in 0..MAX_SKIP_ROWS {
            if self
                .commit
                .virtuals
                .get(list_path)
                .is_some_and(|v| v.has_unhydrated_prefix() && cur >= v.keys.len())
            {
                self.hydrate_virtual_prefix_to(app, list_path, cur.saturating_add(1));
            }
            let Some((len, row_key, mounted)) = self.commit.virtuals.get(list_path).and_then(|v| {
                let key = v.keys.get(cur)?.as_str().to_owned();
                Some((v.logical_item_count(), key, v.is_mounted(cur)))
            }) else {
                break;
            };
            let pick_target = |this: &Self, tp: Option<&str>, first: usize, last: usize, prefer_last: bool| {
                tp.and_then(|p| {
                    let g = this.live(group_path)?;
                    this.live(p).filter(|&j| this.can_focus(j) && this.focus_group(j) == Some(g))
                })
                .unwrap_or(if prefer_last { last } else { first })
            };
            if mounted {
                if let Some((first, last)) = self.mounted_row_group_items(group_path, list_path, &row_key) {
                    let target = pick_target(self, target_path.as_deref(), first, last, prefer_last);
                    return Some(sync_cb | self.focus_group_item(app, group_path, list_path, prev_focus, target, physical_key, tx));
                }
                let Some(next) = next_row_in_dir(cur, len, scan_dir, clamped, start_row) else {
                    break;
                };
                cur = next;
                target_path = None;
                prefer_last = scan_dir < 0;
                continue;
            }

            let row_path = crate::runtime::commit::path::node_path(list_path, Some(&row_key), 0);
            self.kbd.pending_virtual_focus = Some(focus_machine::PendingVirtualFocus {
                group_path: group_path.to_owned(),
                list_path: list_path.to_owned(),
                row_key: row_key.clone(),
                target_path: target_path.clone(),
                prefer_last,
                ring: true,
            });
            self.kbd.focus_cb_dirty = false;
            let prev_in_move = std::mem::replace(&mut self.kbd.in_virtual_focus_move, true);
            self.reveal_row_resolved(
                app,
                &crate::runtime::ScrollReveal::for_focus(None, row_path.clone()),
                true,
                &[],
                Some((list_path, &row_key)),
            );
            if self.kbd.pending_virtual_focus.is_some()
                && !self.commit.virtuals.get(list_path).is_some_and(|v| {
                    v.index_of(&row_key).is_some_and(|idx| v.is_mounted(idx))
                })
            {
                self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            }
            self.kbd.in_virtual_focus_move = prev_in_move;
            sync_cb |= self.kbd.focus_cb_dirty;
            self.kbd.focus_cb_dirty = prev_cb_dirty || sync_cb;
            if self.kbd.pending_virtual_focus.is_none() {
                return Some(sync_cb | self.finish_landed_virtual_focus(
                    app, group_path, list_path, &row_path, prev_focus, physical_key, tx,
                ));
            }
            if let Some((first, last)) = self.mounted_row_group_items(group_path, list_path, &row_key) {
                self.kbd.pending_virtual_focus = None;
                let target = pick_target(self, target_path.as_deref(), first, last, prefer_last);
                return Some(sync_cb | self.focus_group_item(app, group_path, list_path, prev_focus, target, physical_key, tx));
            }
            if self.live(&row_path).is_some() {
                self.kbd.pending_virtual_focus = None;
                let Some(next) = next_row_in_dir(cur, len, scan_dir, clamped, start_row) else {
                    break;
                };
                cur = next;
                target_path = None;
                prefer_last = scan_dir < 0;
                continue;
            }
            if !sync_cb { tx.local_only = true; }
            return Some(sync_cb);
        }
        self.kbd.pending_virtual_focus = None;
        sync_cb.then_some(true)
    }

    /// Type-select across all `0..len` rows of virtual list `list_path` using `El::virtual_row_labels`.
    #[allow(clippy::too_many_arguments)]
    fn virtual_type_select(
        &mut self,
        app: &mut dyn AppDriver,
        group_path: &str,
        list_path: &str,
        prev_focus: Option<&str>,
        cur_row: Option<usize>,
        labels: &crate::el::virtual_rows::RowLabels,
        typed: &str,
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> Option<bool> {
        let now = self.now_clock();
        let buffer = self.kbd.type_select.typed(typed, now).to_owned();
        let first = buffer.chars().next()?;
        let cycle = buffer.chars().all(|c| c == first);
        let mut one = [0u8; 4];
        let prefix: &str = if cycle {
            first.encode_utf8(&mut one)
        } else {
            buffer.as_str()
        };

        let candidates: Vec<usize> = {
            let v = self.commit.virtuals.get(list_path)?;
            let len = v.logical_item_count();
            let state = app.states_ref();
            let mut out = Vec::new();
            for k in 0..len {
                let row_idx = match cur_row {
                    Some(p) if cycle => (p + 1 + k) % len,
                    _ => k,
                };
                let label = labels.get(state, row_idx);
                if label.is_empty() || !lower_starts_with(&label, prefix) {
                    continue;
                }
                if v.is_mounted(row_idx) {
                    if self
                        .mounted_row_group_items(group_path, list_path, v.keys[row_idx].as_str())
                        .is_none()
                    {
                        continue;
                    }
                    out.push(row_idx);
                    break;
                }
                out.push(row_idx);
                if out.len() >= MAX_TYPE_SELECT_CANDIDATES {
                    break;
                }
            }
            out
        };

        for row_idx in candidates {
            if let Some(cb) = self.focus_virtual_row(
                app,
                group_path,
                list_path,
                prev_focus,
                row_idx,
                None,
                false,
                0,
                true,
                physical_key,
                tx,
            ) {
                return Some(cb);
            }
        }
        None
    }
}
