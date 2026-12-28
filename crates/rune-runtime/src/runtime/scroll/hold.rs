//! `Tx::hold_key_at` and `Tx::release_hold`: holding a chosen element, `TextHighlight`, or virtual
//! row at a fixed offset below a vertical scroll viewport's top across commits, virtual-row
//! measurements, and resizes until a user scroll, key scroll, another programmatic scroll on that
//! viewport, or `Tx::release_hold`.
use super::requests::Requests;
use super::*;
use crate::el::virtual_list::VirtualList;

/// One active `Tx::hold_key_at` anchor on a vertical scroll viewport.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct ScrollHold {
    pub viewport_id: NodeId,
    pub viewport: String,
    pub key: String,
    pub at: f64,
}

impl Requests {
    /// Whether viewport `path` currently has an active `Tx::hold_key_at` anchor.
    #[inline]
    #[doc(hidden)]
    pub fn has_hold(&self, path: &str) -> bool {
        !self.holds.is_empty() && self.holds.iter().any(|h| h.viewport == path)
    }

    /// Whether viewport `id` currently has an active `Tx::hold_key_at` anchor.
    #[inline]
    #[doc(hidden)]
    pub fn has_hold_id(&self, id: NodeId) -> bool {
        !self.holds.is_empty() && self.holds.iter().any(|h| h.viewport_id == id)
    }

    /// Installs or replaces the active `Tx::hold_key_at` anchor on `hold`'s viewport.
    #[doc(hidden)]
    pub fn set_hold(&mut self, hold: ScrollHold) {
        self.remove_hold(hold.viewport_id, Some(&hold.viewport));
        self.holds.push(hold);
    }

    /// Removes any active `Tx::hold_key_at` anchor targeting viewport `(id, path)`.
    #[inline]
    #[doc(hidden)]
    pub fn remove_hold(&mut self, id: NodeId, path: Option<&str>) {
        if self.holds.is_empty() {
            return;
        }
        self.holds.retain(|h| {
            h.viewport_id != id && path.is_none_or(|vp| h.viewport != vp)
        });
    }
}

impl RuntimeCore {
    /// Applies queued `Tx::hold_key_at` (`Some((key, at))`) and `Tx::release_hold` (`None`)
    /// operations in transaction order, landing newly installed holds against the current tree.
    #[doc(hidden)]
    pub fn apply_scroll_hold_ops(
        &mut self,
        app: &mut dyn AppDriver,
        ops: Vec<(String, Option<(String, f64)>)>,
    ) {
        let mut installed: Vec<NodeId> = Vec::new();
        for (viewport, op) in ops {
            let Some(i) = self.scroll_viewport_on(&viewport, false, true) else {
                continue;
            };
            let id = self.tree.node(i).id;
            let path = self.tree.node(i).path.as_str().to_owned();
            match op {
                None => {
                    self.scroll.requests.remove_hold(id, Some(&path));
                    installed.retain(|&cur| cur != id);
                }
                Some((key, at)) => {
                    if !at.is_finite() || key.is_empty() {
                        continue;
                    }
                    self.scroll.cancel_viewport(&path, Some(id));
                    self.interrupt_scroll_coast(Some((id, false)));
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.halt();
                        st.release_pin();
                    }
                    self.scroll.requests.set_hold(ScrollHold {
                        viewport_id: id,
                        viewport: path,
                        key,
                        at,
                    });
                    if !installed.contains(&id) {
                        installed.push(id);
                    }
                }
            }
        }
        if installed.is_empty() {
            return;
        }
        let reqs: Vec<ScrollRequest> = self
            .scroll
            .requests
            .holds
            .iter()
            .filter(|h| installed.contains(&h.viewport_id))
            .map(|h| ScrollRequest::anchored(h.key.clone(), h.at, ScrollKeyAnchor::Top))
            .collect();
        self.hydrate_virtual_prefixes_for_offsets(app, &reqs);
        self.resolve_stale_virtuals_for_holds(app, Some(&installed));
        self.place_scroll_holds(app, Some(&installed), true);
    }

    /// Re-places all active `Tx::hold_key_at` anchors after a commit, remounting virtual rows
    /// brought into view by the adjustment.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply_scroll_holds(&mut self, app: &mut dyn AppDriver) {
        if self.scroll.requests.holds.is_empty() {
            return;
        }
        self.resolve_stale_virtuals_for_holds(app, None);
        self.place_scroll_holds(app, None, false);
    }

    /// Compensates drawn displacement of mounted `Tx::hold_key_at` targets (for example while
    /// layout or growth springs animate rows above the held target).
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn follow_scroll_holds(&mut self) -> bool {
        if self.scroll.requests.holds.is_empty() {
            return false;
        }
        let mut moved = false;
        let count = self.scroll.requests.holds.len();
        for idx in 0..count {
            let (vp_id, at) = {
                let h = &self.scroll.requests.holds[idx];
                (h.viewport_id, h.at)
            };
            let Some(s) = self.live_vertical_viewport_slot(vp_id) else {
                continue;
            };
            let scale = self.paint.drawn_scale_at(s);
            if scale <= 1e-4 {
                continue;
            }
            let target = {
                let key = &self.scroll.requests.holds[idx].key;
                self.resolve_hold_mounted(s, key)
            };
            let Some((i, target_y, is_whole)) = target else {
                continue;
            };
            let drawn_rel = if is_whole {
                f64::from(super::sticky::keeps::keep_y_at(&self.paint, self.env.scale, i, s))
            } else {
                let di = self.spatial_offset_xywh(i, self.paint.drawn[i]);
                let ds = self.spatial_offset_xywh(s, self.paint.drawn[s]);
                let iscale = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
                let dy = (target_y - self.node_target(i)[1]) * iscale;
                f64::from((di[1] + dy - ds[1]) / scale)
            };
            let delta = drawn_rel - at;
            if !delta.is_finite() || delta.abs() < 1.0 / 64.0 {
                continue;
            }
            let Some(st) = self.scroll.scrolls.get_mut(&vp_id) else {
                continue;
            };
            let max = super::snap::clamp_max(st.max);
            let before = st.offset;
            let to = scroll_offset::clamp_axis_offset(before + delta, max);
            let actual = to - before;
            if actual.abs() < 1e-5 {
                continue;
            }
            st.offset = to;
            st.note_anchor_shift(actual);
            st.land(false);
            st.let_down = true;
            st.keep_moved();
            st.note_source(crate::ScrollSource::Programmatic);
            moved = true;
        }
        moved
    }

    fn live_vertical_viewport_slot(&self, id: NodeId) -> Option<usize> {
        let s = self.tree.slot_of_id(id)?;
        if !self.tree.is_present(s) {
            return None;
        }
        let n = self.tree.node(s);
        (n.scroll.is_some() && n.scroll_axes.y()).then_some(s)
    }

    fn resolve_stale_virtuals_for_holds(
        &mut self,
        app: &mut dyn AppDriver,
        filter: Option<&[NodeId]>,
    ) {
        if !self.commit.virtuals.values().any(|v| v.has_stale_extents()) {
            return;
        }
        let state = app.states_ref();
        let mut changed = false;
        for h in &self.scroll.requests.holds {
            if filter.is_some_and(|ids| !ids.contains(&h.viewport_id)) {
                continue;
            }
            for (path, v) in self.commit.virtuals.iter_mut() {
                if !v.has_stale_extents() || v.horizontal || v.scroll_path.as_str() != h.viewport {
                    continue;
                }
                if let Some(row) = v.resolve_selector_row(path, &h.key) {
                    if row.saturating_add(64) >= v.row_count() {
                        changed |= v.resolve_all_stale(state);
                    } else {
                        changed |= v.resolve_prefix_through(row, state);
                    }
                }
            }
        }
        if changed {
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            self.step_scroll(0.0);
        }
    }

    fn place_scroll_holds(
        &mut self,
        app: &mut dyn AppDriver,
        filter: Option<&[NodeId]>,
        initial: bool,
    ) {
        // Keep viewport paths synced with their live node IDs.
        for h in &mut self.scroll.requests.holds {
            if let Some(s) = self.tree.slot_of_id(h.viewport_id).filter(|&s| self.tree.is_present(s)) {
                let cur = self.tree.node(s).path.as_str();
                if h.viewport != cur {
                    h.viewport.clear();
                    h.viewport.push_str(cur);
                }
            }
        }
        let targets: Vec<ScrollHold> = self
            .scroll
            .requests
            .holds
            .iter()
            .filter(|h| filter.is_none_or(|ids| ids.contains(&h.viewport_id)))
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        let now = self.now_clock();
        let mut all_moved: Vec<NodeId> = Vec::new();
        let mut moved_ids: Vec<NodeId> = Vec::new();
        for pass in 0..4 {
            // Keep `stick_bottom` detached before `step_scroll(0.0)` so content growth never
            // snaps the viewport to the bottom while a hold is active.
            for h in &targets {
                if let Some(st) = self.scroll.scrolls.get_mut(&h.viewport_id) {
                    if st.pinned() || matches!(st.mode, ScrollMode::Glide { to: GlideTo::Bottom, .. }) {
                        st.release_pin();
                    } else {
                        st.let_down = true;
                    }
                }
            }
            self.step_scroll(0.0);
            moved_ids.clear();
            let mut any_unmounted = false;
            for h in &targets {
                let Some(s) = self.live_vertical_viewport_slot(h.viewport_id) else {
                    continue;
                };
                if pass == 0 {
                    let scope_key = self.tree.node(s).key.as_deref().map(str::to_owned);
                    self.materialize_deferred_for_reveal(scope_key.as_deref(), &h.key, None);
                }
                let Some((raw_to, mounted)) = self.hold_anchor_offset(s, &h.viewport, &h.key, h.at) else {
                    continue;
                };
                any_unmounted |= !mounted;
                let Some(st) = self.scroll.scrolls.get_mut(&h.viewport_id) else {
                    continue;
                };
                let max = super::snap::clamp_max(st.max);
                let to = scroll_offset::clamp_axis_offset(raw_to, max);
                let before = st.offset;
                let actual = to - before;
                if actual.abs() < 1.0 / 64.0 {
                    if st.pinned() {
                        st.release_pin();
                    } else {
                        st.let_down = true;
                    }
                    continue;
                }
                st.slack.cancel_negative();
                st.drop_slack_away_from_end(to);
                st.offset = to;
                st.land(false);
                st.let_down = true;
                if initial {
                    st.moved();
                    if actual.abs() > 1e-3 {
                        let _ = st.nudge.arm(now);
                    }
                } else {
                    st.keep_moved();
                    st.note_anchor_shift(actual);
                }
                st.note_source(crate::ScrollSource::Programmatic);
                moved_ids.push(h.viewport_id);
                if !all_moved.contains(&h.viewport_id) {
                    all_moved.push(h.viewport_id);
                }
            }
            if pass == 3 || moved_ids.is_empty() {
                break;
            }
            let need = if pass == 0 {
                let deferred_any = self
                    .commit
                    .virtuals
                    .values()
                    .any(VirtualList::has_deferred_overscan_fill);
                if deferred_any {
                    any_unmounted
                        || self.virtual_viewport_uncovered()
                        || self.commit.virtuals.iter().any(|(p, v)| {
                            !v.has_deferred_overscan_fill() && self.wants_window(p, v)
                        })
                } else {
                    any_unmounted || self.virtual_window_changed()
                }
            } else {
                any_unmounted || self.virtual_viewport_uncovered()
            };
            if !need {
                break;
            }
            if self.scroll.scoped_anchors_skipped {
                self.restore_scoped_anchor_keeps();
            }
            for v in self.commit.virtuals.values_mut() {
                let jumped = self
                    .tree
                    .id_of_path(&v.scroll_path)
                    .is_some_and(|sid| moved_ids.contains(&sid));
                v.set_instant_pose_fill(jumped);
            }
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            for v in self.commit.virtuals.values_mut() {
                v.set_instant_pose_fill(false);
            }
        }
        if !all_moved.is_empty() {
            self.materialize_eager_scroll_culls();
            if initial && self.paint.pixel_snap.as_slot().is_some() {
                for id in all_moved {
                    crate::runtime::hooks::paint::snap_rigid(&mut self.paint, id);
                }
            }
        }
    }

    /// Resolves `(unclamped_offset, is_mounted)` placing `key`'s top `at` points below
    /// `viewport_idx`'s top, scoped strictly to `viewport_idx`.
    fn hold_anchor_offset(
        &self,
        viewport_idx: usize,
        viewport_path: &str,
        key: &str,
        at: f64,
    ) -> Option<(f64, bool)> {
        if !at.is_finite() || key.is_empty() {
            return None;
        }
        if let Some((i, y, _)) = self.resolve_hold_mounted(viewport_idx, key) {
            let origin = self.virtual_layout_origin_between(i, viewport_idx);
            let raw = (f64::from(y - self.node_target(viewport_idx)[1]) + origin - at).max(0.0);
            return Some((raw, true));
        }
        let (list, index) = self.resolve_hold_virtual(viewport_path, key)?;
        let raw = (list.top + list.pad_start_f64() + list.prefix(list.row_of_item(index)) - at)
            .max(0.0);
        Some((raw, false))
    }

    /// Resolves a live mounted element or `TextHighlight` matching `key` (including `"row/mark"`)
    /// whose nearest vertical scroll viewport is `viewport_idx`. Returns `(node_idx, y0, is_whole)`.
    fn resolve_hold_mounted(&self, viewport_idx: usize, key: &str) -> Option<(usize, f32, bool)> {
        if key.is_empty() {
            return None;
        }
        let in_root = |root: usize, i: usize| {
            !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
                && self.viewport_of(i) == Some(viewport_idx)
                && (root == viewport_idx || self.tree.contains_descendant(root, i))
        };
        let find_node = |root: usize, k: &str| {
            self.find_named_node(k, |i| in_root(root, i)).or_else(|| {
                k.contains('/').then(|| {
                    self.tree
                        .walk_present()
                        .find(|&i| in_root(root, i) && self.live_node_matches(i, k, true))
                })?
            })
        };
        let find_any = |root: usize, k: &str| {
            if let Some(i) = find_node(root, k) {
                return Some((i, self.node_target(i)[1], true));
            }
            let scope = self.tree.node(root).key.as_deref();
            let (i, [_, y0, _, _]) = self.highlight_target_in_tree(scope, k)?;
            in_root(root, i).then_some((i, y0, false))
        };
        if let Some(hit) = find_any(viewport_idx, key) {
            return Some(hit);
        }
        key.rmatch_indices('/').find_map(|(slash, _)| {
            let row = find_node(viewport_idx, &key[..slash])?;
            find_any(row, &key[slash + 1..])
        })
    }

    /// Resolves an unmounted vertical virtual row owned strictly by `viewport_path`.
    fn resolve_hold_virtual(&self, viewport_path: &str, key: &str) -> Option<(&VirtualList, usize)> {
        if key.is_empty() || self.commit.virtuals.is_empty() {
            return None;
        }
        let mut indexed: Vec<(usize, &str, &VirtualList)> = Vec::new();
        for (path, list) in &self.commit.virtuals {
            if list.horizontal || list.scroll_path.as_str() != viewport_path {
                continue;
            }
            if let Some(idx) = self.tree.find_path(path.as_str(), |_| true) {
                indexed.push((idx, path.as_str(), list));
            }
        }
        if indexed.is_empty() {
            return None;
        }
        indexed.sort_unstable_by_key(|&(idx, _, _)| idx);
        let lists: Vec<(&str, &VirtualList)> =
            indexed.iter().map(|&(_, p, l)| (p, l)).collect();
        let (list_idx, row_idx) = super::reveal::resolve_virtual_row_in(&lists, None, key)?;
        Some((lists[list_idx].1, row_idx))
    }
}
