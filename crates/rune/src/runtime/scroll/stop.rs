//! Post-layout conditional `stick_bottom` detachment (`El::stick_bottom_stop_at`).
//!
//! While a vertical `ScrollSpec::stick_bottom` viewport is pinned, checks whether clamping to its
//! prospective bottom offset would push the guarded descendant's top edge above
//! `viewport.top + top_offset`. When it would (and no same-frame direct scroll supersedes it),
//! releases bottom-following and clamps `offset` to place the descendant's top edge at
//! `top_offset` in the same frame before paint.
//!
//! One-shot per active target key: once triggered or overridden by manual scroll or explicit
//! `Tx::scroll_to_bottom` while the target is already past `top_offset`, the guard stays disarmed
//! for that key until the key changes or the guard is removed and re-applied. Settled and
//! streaming frames allocate nothing.

use super::*;

/// Minimum prospective overshoot (points) past `stop_offset` required to detach, filtering `f32`
/// layout rounding noise while still firing on sub-point growth.
const STOP_EPS: f64 = 1e-4;

/// Per-viewport one-shot disarm state for [`crate::El::stick_bottom_stop_at`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime) struct StopState {
    /// Active key for which the stop guard is currently disarmed (`None` when armed).
    disarmed_key: Option<Rc<str>>,
}

impl StopState {
    /// Clears any disarmed key so the next `stick_bottom_stop_at` starts armed.
    #[inline]
    pub(in crate::runtime) fn clear(&mut self) {
        if self.disarmed_key.is_some() {
            self.disarmed_key = None;
        }
    }

    /// Re-arms when the viewport's active target key changed away from the disarmed key.
    #[inline]
    pub(in crate::runtime) fn sync_key(&mut self, active_key: &str) {
        if self.disarmed_key.as_deref().is_some_and(|k| k != active_key) {
            self.disarmed_key = None;
        }
    }

    /// Whether the guard is currently disarmed for `active_key`.
    #[inline]
    pub(in crate::runtime) fn disarmed_for(&self, active_key: &str) -> bool {
        self.disarmed_key.as_deref() == Some(active_key)
    }

    /// Disarms the guard for `key` via `Rc::clone` (zero heap allocation).
    #[inline]
    pub(in crate::runtime) fn disarm(&mut self, key: &Rc<str>) {
        if self.disarmed_key.as_deref() != Some(key.as_ref()) {
            self.disarmed_key = Some(Rc::clone(key));
        }
    }

    /// Snapshots the current disarmed key for temporary suppression during bottom probing.
    #[inline]
    pub(in crate::runtime) fn snapshot(&self) -> Option<Rc<str>> {
        self.disarmed_key.as_ref().map(Rc::clone)
    }

    /// Restores a snapshot captured by [`Self::snapshot`].
    #[inline]
    pub(in crate::runtime) fn restore(&mut self, saved: Option<Rc<str>>) {
        self.disarmed_key = saved;
    }
}

fn record_stop_reanchor(reanchors: &mut Vec<(NodeId, f64)>, id: NodeId, offset: f64) {
    if let Some(slot) = reanchors.iter_mut().find(|(existing, _)| *existing == id) {
        slot.1 = offset;
    } else {
        reanchors.push((id, offset));
    }
}

impl RuntimeCore {
    /// Finds the first live, mounted descendant of `viewport` matching `key` without crossing
    /// exiting/unmounted subtrees, floating `above` overlays, or nested vertical scroll viewports.
    fn find_mounted_stop_target(&self, viewport: usize, key: &str, has_slash: bool) -> Option<usize> {
        if key.is_empty() {
            return None;
        }
        let nodes = &self.tree.nodes;
        let mut skip_under: Option<usize> = None;
        for j in viewport + 1..nodes.len() {
            let Some(p) = nodes[j].parent() else { break };
            if p < viewport {
                break;
            }
            if let Some(skip) = skip_under {
                if p >= skip {
                    continue;
                }
                skip_under = None;
            }
            let n = &nodes[j];
            if n.above.is_some() || self.is_exiting(n.id) || !self.scene.contains(n.id) {
                skip_under = Some(j);
                continue;
            }
            if self.live_node_matches(j, key, has_slash) {
                return Some(j);
            }
            // A nested vertical scroll viewport itself scrolls with `viewport` (checked above),
            // whereas its descendants scroll inside the inner viewport.
            if n.scroll.is_some() && n.scroll_axes.y() {
                skip_under = Some(j);
            }
        }
        None
    }

    /// Presented top edge of mounted descendant `target` relative to `viewport.target[1]`,
    /// including any active `GrowthSpec` row shifts strictly inside `viewport`.
    fn presented_top_in_viewport(&self, viewport: usize, target: usize) -> f64 {
        let nodes = &self.tree.nodes;
        let mut y = f64::from(nodes[target].target[1]) - f64::from(nodes[viewport].target[1])
            + self.virtual_layout_origin_between(target, viewport);
        if self.motion.stacks.is_empty() {
            return y;
        }
        for r in std::iter::successors(Some(target), |&p| {
            nodes[p].parent().filter(|&par| par != viewport && nodes[p].above.is_none())
        }) {
            let Some(c) = nodes[r].parent().filter(|&c| nodes[c].growth.is_some()) else { continue };
            let Some(stack) = self.motion.stacks.get(&nodes[c].id) else { continue };
            let rid = nodes[r].id;
            if let Some(&top) = stack.tops.get(&rid) {
                let mut before_r = 0.0f64;
                let mut count = 0usize;
                let mut found = false;
                for &id in &stack.order {
                    if id == rid {
                        found = true;
                        break;
                    }
                    if let Some(g) = self.motion.grows.get(&id) {
                        before_r += f64::from(g.h);
                        count += 1;
                    }
                }
                if found {
                    before_r += f64::from(stack.gap) * count as f64;
                    y += f64::from(stack.pad_top) + before_r - f64::from(top);
                }
            } else if stack.moving {
                for j in (c + 1..r).filter(|&j| nodes[j].parent() == Some(c)) {
                    if let Some(g) = self.motion.grows.get(&nodes[j].id) {
                        y += f64::from(g.h) - f64::from(nodes[j].local.h);
                    }
                }
            }
        }
        y
    }

    /// Zero-allocation lookup of an unmounted vertical `VirtualList` row matching `key` inside
    /// `viewport` (used when a large single-frame append pushes `key` above the bottom window).
    fn find_unmounted_virtual_stop_top(&self, viewport: usize, key: &str, has_slash: bool) -> Option<f64> {
        if key.is_empty() || self.commit.virtuals.is_empty() {
            return None;
        }
        let nodes = &self.tree.nodes;
        let vp_path = nodes[viewport].path.as_str();
        let vp_top = nodes[viewport].target[1];
        let scan = |descendant_pass: bool| -> Option<f64> {
            let mut skip_under: Option<usize> = None;
            for j in viewport + 1..nodes.len() {
                let Some(p) = nodes[j].parent() else { break };
                if p < viewport {
                    break;
                }
                if let Some(skip) = skip_under {
                    if p >= skip {
                        continue;
                    }
                    skip_under = None;
                }
                let n = &nodes[j];
                if n.above.is_some() || self.is_exiting(n.id) || !self.scene.contains(n.id) {
                    skip_under = Some(j);
                    continue;
                }
                if let Some(v) = self.commit.virtuals.get(n.path.as_str())
                    && !v.horizontal
                    && v.scroll_path == vp_path
                {
                    let row_idx = if !descendant_pass {
                        v.index_of(key)
                    } else {
                        let single = [(n.path.as_str(), v)];
                        super::reveal::resolve_virtual_row_in(&single, Some(vp_path), key)
                            .map(|(_, idx)| idx)
                            .filter(|&idx| !v.mounted_indices().any(|m| m == idx))
                    };
                    if let Some(idx) = row_idx {
                        let list_top = f64::from((n.target[1] - vp_top).max(0.0));
                        return Some(list_top + f64::from(v.pad_top) + v.item_offset(idx));
                    }
                }
                if n.scroll.is_some() && n.scroll_axes.y() {
                    skip_under = Some(j);
                }
            }
            None
        };
        scan(false).or_else(|| has_slash.then(|| scan(true)).flatten())
    }

    /// Unclamped non-negative scroll offset placing `key`'s top edge at `top_offset` inside
    /// `viewport`, paired with whether it came from an unmounted `VirtualList` estimate.
    fn raw_stick_bottom_stop_offset(&self, viewport: usize, key: &str, top_offset: f32) -> Option<(f64, bool)> {
        let has_slash = key.contains('/');
        let (top, from_virtual) = if let Some(target) = self.find_mounted_stop_target(viewport, key, has_slash) {
            (self.presented_top_in_viewport(viewport, target), false)
        } else {
            (self.find_unmounted_virtual_stop_top(viewport, key, has_slash)?, true)
        };
        let raw = (top - f64::from(top_offset)).max(0.0);
        raw.is_finite().then_some((raw, from_virtual))
    }

    /// Steps a pinned vertical `stick_bottom` viewport that declares `El::stick_bottom_stop_at`.
    pub(in crate::runtime) fn step_pinned_with_stop(
        &mut self,
        viewport: usize,
        laid: Option<f64>,
        was_direct: bool,
    ) {
        let id = self.tree.nodes[viewport].id;
        let stack_growing = laid.is_some() && self.viewport_growing(viewport);
        let (before, max, bottom, disarmed) = {
            let active_key = self.tree.nodes[viewport]
                .stick_bottom_stop
                .as_ref()
                .map(|(k, _)| k.as_ref());
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
            let bottom = st
                .collapse_tail_end(laid, stack_growing)
                .map_or(st.max, |end| st.max.min(end));
            let disarmed = match active_key {
                Some(k) => {
                    st.stop.sync_key(k);
                    st.stop.disarmed_for(k)
                }
                None => {
                    st.stop.clear();
                    true
                }
            };
            (st.offset, st.max, bottom, disarmed)
        };

        let trigger = if !disarmed {
            self.tree.nodes[viewport].stick_bottom_stop.as_ref().and_then(|(key, top_offset)| {
                let (raw_stop, from_virtual) =
                    self.raw_stick_bottom_stop_offset(viewport, key.as_ref(), *top_offset)?;
                let stop_offset = raw_stop.min(max);
                (bottom > stop_offset + STOP_EPS)
                    .then(|| (Rc::clone(key), stop_offset, from_virtual))
            })
        } else {
            None
        };

        let mut reanchor: Option<f64> = None;
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            if let Some((key, stop_offset, from_virtual)) = trigger {
                st.stop.disarm(&key);
                if was_direct {
                    // Explicit same-frame scroll input supersedes automatic detachment.
                    st.offset = bottom;
                } else {
                    st.release_pin();
                    st.slack = scroll_bottom::Slack::landed(self.viewport);
                    st.offset = stop_offset;
                    if from_virtual || !self.commit.virtuals.is_empty() {
                        reanchor = Some(stop_offset);
                    }
                }
            } else {
                st.offset = bottom;
            }
            if (st.offset - before).abs() > 1e-6 {
                st.note_source(crate::ScrollSource::Programmatic);
            }
        }
        if let Some(stop_offset) = reanchor {
            record_stop_reanchor(&mut self.scroll.stop_reanchor, id, stop_offset);
        }
    }

    /// Disarms `viewport`'s active `stick_bottom_stop_at` guard when its current bottom `max`
    /// already pushes the guarded descendant above `viewport.top + top_offset`.
    pub(in crate::runtime) fn disarm_stop_if_past(&mut self, viewport: usize) {
        let id = self.tree.nodes[viewport].id;
        let Some(max) = self.scroll.scrolls.get(&id).map(|st| st.max) else { return };
        let disarm_key = self.tree.nodes[viewport].stick_bottom_stop.as_ref().and_then(|(key, top_offset)| {
            if self.scroll.scrolls.get(&id).is_some_and(|st| st.stop.disarmed_for(key.as_ref())) {
                return None;
            }
            let (raw_stop, _) = self.raw_stick_bottom_stop_offset(viewport, key.as_ref(), *top_offset)?;
            (max > raw_stop + STOP_EPS).then(|| Rc::clone(key))
        });
        if let Some(key) = disarm_key
            && let Some(st) = self.scroll.scrolls.get_mut(&id)
        {
            st.stop.disarm(&key);
        }
    }

    /// Keeps `viewport`'s `StopState` synchronized with its declared `stick_bottom_stop_at` key
    /// (clearing when removed or `stick_bottom` is off; re-arming when the key changes).
    pub(in crate::runtime) fn sync_stop_state(&mut self, viewport: usize, stick_bottom: bool) {
        let n = &self.tree.nodes[viewport];
        let Some(st) = self.scroll.scrolls.get_mut(&n.id) else { return };
        if stick_bottom && n.scroll_axes.y()
            && let Some((key, _)) = n.stick_bottom_stop.as_ref()
        {
            st.stop.sync_key(key.as_ref());
        } else {
            st.stop.clear();
        }
    }

    /// Mounts virtual rows and refines `offset` when a `stick_bottom_stop_at` guard fired on this
    /// frame in a tree containing virtual lists, so the guarded descendant paints aligned at
    /// exact `top_offset` on the very same frame with zero intermediate over-scroll.
    pub(in crate::runtime) fn settle_stick_bottom_stops(&mut self, app: &mut dyn AppDriver) {
        if self.scroll.stop_reanchor.is_empty() {
            return;
        }
        let mut pending = std::mem::take(&mut self.scroll.stop_reanchor);
        if !self.commit.virtuals.is_empty() {
            pending.retain(|&(id, expected)| {
                self.scroll.scrolls.get(&id).is_some_and(|st| {
                    !st.pinned() && (st.offset - expected).abs() <= 1e-6
                })
            });
            if !pending.is_empty() {
                let mut repinned = false;
                for pass in 0..3 {
                    let need = if pass == 0 {
                        self.virtual_window_changed()
                    } else {
                        self.virtual_viewport_uncovered()
                    };
                    if !need {
                        break;
                    }
                    self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
                    self.step_scroll(0.0);
                    let mut idx = 0;
                    while idx < pending.len() {
                        let (vp_id, _) = pending[idx];
                        let Some(&vi) = self.tree.node_index.get(&vp_id) else {
                            pending.swap_remove(idx);
                            continue;
                        };
                        let Some(max) = self.scroll.scrolls.get(&vp_id).map(|st| st.max) else {
                            pending.swap_remove(idx);
                            continue;
                        };
                        let stop = self.tree.nodes[vi]
                            .stick_bottom_stop
                            .as_ref()
                            .map(|(k, off)| (Rc::clone(k), *off));
                        let measured = stop.as_ref().and_then(|(k, off)| {
                            self.raw_stick_bottom_stop_offset(vi, k.as_ref(), *off)
                        });
                        match measured {
                            Some((raw_stop, _)) if max > raw_stop + STOP_EPS => {
                                let exact = raw_stop.min(max);
                                if let Some(st) = self.scroll.scrolls.get_mut(&vp_id) {
                                    st.offset = exact;
                                    st.let_down = st.offset >= st.max - 0.5;
                                }
                                pending[idx].1 = exact;
                                idx += 1;
                            }
                            Some(_) => {
                                // Actual measured heights fit without pushing the target past
                                // `top_offset`: restore bottom-pinned follow and re-arm.
                                if let Some(st) = self.scroll.scrolls.get_mut(&vp_id) {
                                    st.offset = st.max;
                                    st.pin();
                                    st.stop.clear();
                                }
                                repinned = true;
                                pending.swap_remove(idx);
                            }
                            None => {
                                // Row mounted and descendant key was absent (e.g. `row/missing`):
                                // keep `disarmed_key` set so restoring the bottom window cannot
                                // bounce on the same missing descendant key next frame.
                                if let Some(st) = self.scroll.scrolls.get_mut(&vp_id) {
                                    st.offset = st.max;
                                    st.pin();
                                    if let Some((ref k, _)) = stop {
                                        st.stop.disarm(k);
                                    }
                                }
                                repinned = true;
                                pending.swap_remove(idx);
                            }
                        }
                    }
                }
                if repinned && self.virtual_window_changed() {
                    self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
                    self.step_scroll(0.0);
                }
            }
        }
        pending.clear();
        self.scroll.stop_reanchor = pending;
    }
}

#[cfg(test)]
#[path = "stop_tests.rs"]
mod tests;
