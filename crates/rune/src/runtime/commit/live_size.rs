//! In-place layout-only patching for `El::live_width` and `El::live_height`.
//!
//! When a `Live<f32>` (or smoothed / tween binding) attached via `El::live_width` or
//! `El::live_height` changes during a `Tx::live_only` frame (or from another thread), this pass
//! patches only the bound Taffy node's style and re-runs Taffy, placement, anchored-overlay
//! fitting, incremental text re-breaking, virtual/growth height tracking, and `Scene::land_frame`
//! in place—skipping `view()`, flattening, and `apply()` completely (`0` commits).

use super::*;

mod reflow;
pub(in crate::runtime) use reflow::{LiveTextReflow, is_fixed_length};

/// Upper clamp (logical points) for `El::live_width` and `El::live_height`, keeping `f32`
/// arithmetic accurate even at 4× display scale without overflowing Taffy or pixel snapping.
pub(in crate::runtime) const MAX_LIVE_SIZE: f32 = 1_000_000.0;

/// Sanitizes a live layout dimension in logical points.
///
/// Non-finite inputs (`NaN`, `±inf`) return `None` so the node keeps its previous valid width or
/// height. Finite values clamp to `0.0..=MAX_LIVE_SIZE` with `-0.0` normalized to `+0.0`.
#[inline]
pub(in crate::runtime) fn sanitize_live_size(v: f32) -> Option<f32> {
    if !v.is_finite() {
        return None;
    }
    let c = v.clamp(0.0, MAX_LIVE_SIZE);
    Some(if c == 0.0 { 0.0 } else { c })
}

/// One pending Taffy dimension patch queued by `latch_live` or an active `P_LIVE_W`/`P_LIVE_H`
/// spring step. Keyed by stable `NodeId` so an intervening commit can never patch the wrong node.
#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct LiveSizePatch {
    pub(in crate::runtime) id: NodeId,
    pub(in crate::runtime) is_height: bool,
    pub(in crate::runtime) value: f32,
}

/// Outcome of [`RuntimeCore::apply_live_sizes`].
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::runtime) struct LiveSizeResult {
    /// True when at least one Taffy node changed size and an in-place relayout ran.
    pub(in crate::runtime) relaid_out: bool,
    /// True when a virtual list / grid crossed its mounted window or column count and needs a
    /// follow-up virtual remount / relayout commit in this frame.
    pub(in crate::runtime) needs_virtual_commit: bool,
    /// True when a view-registered `Cx::layout*` / `memo::layout_size` read moved during the
    /// in-place relayout so `commit.dirty` was set and a follow-up frame must run.
    pub(in crate::runtime) layout_reads_moved: bool,
}

impl RuntimeCore {
    /// Applies pending unsmoothed/tween `live_width` / `live_height` patches and
    /// `live_text_reflow` updates in place without running `view()`, flattening, or `apply()`.
    pub(in crate::runtime) fn apply_live_sizes(&mut self, app: &dyn ViewDriver) -> LiveSizeResult {
        if self.frame.live_size_patches.is_empty() && self.frame.live_text_reflows.is_empty() {
            return LiveSizeResult::default();
        }
        let mut patches = std::mem::take(&mut self.frame.live_size_patches);
        let mut reflows = std::mem::take(&mut self.frame.live_text_reflows);
        let mut res = self.run_live_size_patches(app, &patches, &reflows);
        patches.clear();
        reflows.clear();
        self.frame.live_size_patches = patches;
        self.frame.live_text_reflows = reflows;
        if res.relaid_out && !self.commit.layout_seen.is_empty() && self.layout_reads_moved() {
            self.commit.dirty = true;
            res.layout_reads_moved = true;
        }
        res
    }

    /// Reads active `P_LIVE_W` / `P_LIVE_H` smoothed spring values after `Scene::frame()` ticks
    /// and applies any changed dimensions in place.
    pub(in crate::runtime) fn apply_animated_live_sizes(&mut self, app: &dyn ViewDriver) -> LiveSizeResult {
        if !self.frame.live_size_springs {
            return LiveSizeResult::default();
        }
        let lists = self.node_lists();
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let mut any_running = false;
        let store = self.scene.store();
        for &i in &lists.live {
            if i >= present_len {
                continue;
            }
            let Some(n) = self.tree.nodes.get(i) else { continue };
            let Some(cold) = n.cold.get() else { continue };
            for b in &cold.live {
                if b.enter.is_none() {
                    continue;
                }
                let (is_height, prop) = match b.property {
                    crate::live::Property::Width => (false, P_LIVE_W),
                    crate::live::Property::Height => (true, P_LIVE_H),
                    _ => continue,
                };
                if store.is_animating(n.id, prop) {
                    any_running = true;
                }
                if let Some(v) = self.scene.get(n.id, prop).and_then(sanitize_live_size) {
                    self.frame.live_size_patches.push(LiveSizePatch { id: n.id, is_height, value: v });
                }
            }
        }
        self.frame.live_size_springs = any_running;
        self.apply_live_sizes(app)
    }

    /// Debug-mode `Tx::live_only` verification helper: applies pending unsmoothed/tween
    /// `live_width`/`live_height` sources (matching `flatten.rs`'s seeding rule, where in-flight
    /// `enter.is_some()` smoothed bindings keep their previous laid-out length) before
    /// snapshotting `view_print` so a legitimate live-size drag never triggers a false-positive
    /// stale-view warning while real state mutations are still caught.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) fn sync_live_sizes_for_check(&mut self, app: &dyn ViewDriver) -> bool {
        let lists = self.node_lists();
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let clock = self.clock;
        for &i in &lists.live {
            if i >= present_len {
                continue;
            }
            let Some(id) = self.tree.nodes.get(i).map(|n| n.id) else { continue };
            if !self.scene.contains(id) || self.is_exiting(id) {
                continue;
            }
            let n = &mut self.tree.nodes[i];
            if !crate::runtime::selectable::freeze::has_frozen_live_node(&self.edit.selectable.frozen_texts, n)
                && let Some(tn) = n.text_node.as_deref_mut()
                && tn.spec.cold.live_reflow
                && let Some(live) = tn.spec.cold.live.clone()
                && live.is_dirty(n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.live_text_seen))
                && let Some((cur, _)) = live.read_mode(&mut n.cold.rare_mut().live_text_seen)
                && tn.spec.source_text() != &*cur
            {
                tn.spec.replace_content(cur.to_string());
                tn.spec.remap_inline_boxes_for_live();
                tn.spec.apply_case();
                let cold = &mut *n.cold;
                if let Some(rare) = cold.rare.get_mut_if_some() {
                    rare.tabular_layout = None;
                }
                cold.elided = None;
                tn.layout = None;
                self.frame.live_text_reflows.push(LiveTextReflow {
                    id: n.id,
                    instant: true,
                    snap_only: false,
                });
            }
            let Some(cold) = n.cold.get() else { continue };
            for b in &cold.live {
                if !b.property.is_layout_size() || b.enter.is_some() {
                    continue;
                }
                let is_height = b.property == crate::live::Property::Height;
                if let Some(v) = sanitize_live_size(b.peek_f32_at(&self.frame.live_clock, clock)) {
                    self.frame.live_size_patches.push(LiveSizePatch { id: n.id, is_height, value: v });
                }
            }
        }
        self.apply_live_sizes(app).relaid_out
    }

    fn run_live_size_patches(
        &mut self,
        app: &dyn ViewDriver,
        patches: &[LiveSizePatch],
        reflows: &[LiveTextReflow],
    ) -> LiveSizeResult {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        if present_len == 0 || self.commit.commits == 0 {
            return LiveSizeResult::default();
        }
        let fits_w = self.host.content_sizing.fits_width();
        let fits_h = self.host.content_sizing.fits_height();

        // Check whether any valid patch changes a node's authored/current Taffy dimension before
        // touching `prev_above_fit` or running layout.
        let mut would_dirty = false;
        for &patch in patches {
            let Some(&idx) = self.tree.node_index.get(&patch.id) else { continue };
            if idx >= present_len || (idx == 0 && ((!patch.is_height && !fits_w) || (patch.is_height && !fits_h))) {
                continue;
            }
            let n = &self.tree.nodes[idx];
            if n.id != patch.id
                || !self.scene.contains(n.id)
                || self.is_exiting(n.id)
                || self.commit.layout.mounted_node_index(n.id.0) != Some(idx)
            {
                continue;
            }
            let dim = length(patch.value);
            let cur = self
                .commit
                .reuse
                .above_fit_styles
                .iter()
                .find_map(|(i, st)| (*i == idx).then_some(st))
                .unwrap_or_else(|| self.commit.layout.style(n.taffy));
            let same = if patch.is_height { cur.size().height == dim } else { cur.size().width == dim };
            if !same {
                would_dirty = true;
                break;
            }
        }
        let has_live_reflow = reflows.iter().any(|r| {
            !r.snap_only
                && self.tree.node_index.get(&r.id).is_some_and(|&idx| {
                    idx < present_len
                        && self.tree.nodes[idx].id == r.id
                        && self.scene.contains(r.id)
                        && !self.is_exiting(r.id)
                        && self.commit.layout.mounted_node_index(r.id.0) == Some(idx)
                })
        });
        if !would_dirty && !has_live_reflow {
            for r in reflows.iter().filter(|r| r.snap_only) {
                reflow::snap_reflow_chain(
                    &self.commit.layout,
                    &self.tree.nodes[..present_len],
                    &self.tree.node_index,
                    &self.commit.virtuals,
                    &mut self.scene,
                    r.id,
                );
            }
            return LiveSizeResult::default();
        }
        if !would_dirty
            && has_live_reflow
            && self.commit.reuse.above_fit_styles.is_empty()
            && self.commit.virtuals.is_empty()
            && self.commit.virtual_items.is_empty()
            && self.motion.stacks.is_empty()
            && let Some((subroot, sub_end)) = reflow::find_reflow_subroot(
                &self.commit.layout,
                &self.tree.nodes[..present_len],
                &self.tree.node_index,
                &self.scene,
                reflows,
            )
            && let Some(res) = self.try_run_reflow_subtree(present_len, subroot, sub_end, reflows)
        {
            return res;
        }

        let content_sizing = self.host.content_sizing;
        let content_limits = (
            self.host.content_limits.0.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k)),
            self.host.content_limits.1.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k)),
        );

        let has_virtual_lists = !self.commit.virtuals.is_empty();
        let has_virtual_items = !self.commit.virtual_items.is_empty();
        // Record previous `v.before` per growth-row virtual list by `NodeId` (inline up to 8 lists:
        // zero `String` clones and zero heap allocations on steady live-resize frames).
        let mut prev_before_inline = [(NodeId(0), 0.0f32); 8];
        let mut prev_before_len = 0usize;
        let mut prev_before_extra: Vec<(NodeId, f32)> = Vec::new();
        if has_virtual_lists {
            for (p, v) in &self.commit.virtuals {
                if !v.uses_growth_rows() {
                    continue;
                }
                let Some(&lid) = self.tree.path_ids.get(p.as_str()) else { continue };
                let tb = v.taffy_before();
                if prev_before_len < prev_before_inline.len() {
                    prev_before_inline[prev_before_len] = (lid, tb);
                    prev_before_len += 1;
                } else {
                    prev_before_extra.push((lid, tb));
                }
            }
        }
        // Reuse `Measurement::anchor_virtuals` before swapping `self.tree.nodes` out.
        if has_virtual_lists {
            self.light_measurement(app, content_sizing, content_limits).anchor_virtuals();
        }

        let mut prev = std::mem::take(&mut self.frame.live_size_prev);
        prev.clear();
        prev.reserve(present_len);
        for n in &self.tree.nodes[..present_len] {
            prev.push((n.local, n.inset));
        }

        let mut prev_above_fit = std::mem::take(&mut self.commit.reuse.above_fit_styles);
        // Restore authored unclamped styles on fitted anchored overlays *before* patching
        // `live_width`/`live_height`, so a live-sized `anchored_fit` popover keeps its new size.
        for (i, orig) in &prev_above_fit {
            if let Some(n) = self.tree.nodes[..present_len].get(*i) {
                self.commit.layout.set_style_and_mark_ancestors(
                    n.taffy,
                    orig.clone(),
                    std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent())
                        .map(|p| self.tree.nodes[p].taffy),
                );
            }
        }

        // Apply the live dimension patches onto the restored Taffy styles.
        for &patch in patches {
            let Some(&idx) = self.tree.node_index.get(&patch.id) else { continue };
            if idx >= present_len || (idx == 0 && ((!patch.is_height && !fits_w) || (patch.is_height && !fits_h))) {
                continue;
            }
            let n = &self.tree.nodes[idx];
            if n.id != patch.id
                || !self.scene.contains(n.id)
                || self.is_exiting(n.id)
                || self.commit.layout.mounted_node_index(n.id.0) != Some(idx)
            {
                continue;
            }
            let dim = length(patch.value);
            let cur = self.commit.layout.style(n.taffy);
            let same = if patch.is_height { cur.size().height == dim } else { cur.size().width == dim };
            if same {
                continue;
            }
            let mut style = cur.clone();
            if patch.is_height {
                style.set_height(dim);
            } else {
                style.set_width(dim);
            }
            self.commit.layout.set_style_and_mark_ancestors(
                n.taffy,
                style,
                std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent())
                    .map(|p| self.tree.nodes[p].taffy),
            );
        }
        for r in reflows {
            if r.snap_only {
                continue;
            }
            let Some(&idx) = self.tree.node_index.get(&r.id) else { continue };
            if idx >= present_len {
                continue;
            }
            let n = &self.tree.nodes[idx];
            if n.id != r.id
                || !self.scene.contains(n.id)
                || self.is_exiting(n.id)
                || self.commit.layout.mounted_node_index(r.id.0) != Some(idx)
            {
                continue;
            }
            reflow::mark_dirty_up_to(&mut self.commit.layout, &self.tree.nodes[..present_len], idx, 0);
        }

        let mut taffy = std::mem::replace(&mut self.commit.layout, LayoutEngine::with_capacity(0));
        let mut all_nodes = std::mem::take(&mut self.tree.nodes);

        let scale = self.env.scale;
        let viewport = self.viewport;
        let root_id = all_nodes[0].taffy;
        let orig_root_style = fits_w.then(|| taffy.style(root_id).clone());

        for i in 0..present_len {
            if let Some(fit) = all_nodes[i].cold.get().and_then(|c| c.aspect_fit.as_deref()) {
                let parent_row = all_nodes[i].parent().is_some_and(|p| {
                    matches!(taffy.style(all_nodes[p].taffy).flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
                });
                taffy.set_style_and_mark_ancestors(
                    all_nodes[i].taffy,
                    fit_room(&fit.1, parent_row),
                    std::iter::successors(all_nodes[i].parent(), |&p| all_nodes[p].parent()).map(|p| all_nodes[p].taffy),
                );
            }
        }
        let mut text_epoch = self.text.text_epoch();
        for n in all_nodes[..present_len].iter().filter(|n| {
            n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch)
        }) {
            taffy.mark_dirty_and_ancestors(
                n.taffy,
                std::iter::successors(n.parent(), |&p| all_nodes[p].parent()).map(|p| all_nodes[p].taffy),
            );
        }

        let room = Size {
            width: if fits_w { AvailableSpace::MaxContent } else { AvailableSpace::Definite(viewport.0) },
            height: if fits_h { AvailableSpace::MaxContent } else { AvailableSpace::Definite(viewport.1) },
        };
        prev_above_fit.clear();
        let mut above_fit_styles = prev_above_fit;
        let mut needs_virtual_commit = false;

        for attempt in 0..2 {
            let nodes = &mut all_nodes[..present_len];
            let mut trailing_sizes = inline::measure_trailing_children(&mut taffy, nodes, &mut self.text, scale);
            {
                let _layout_time = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Layout);
                text_layout::compute_layout_with_trailing(&mut taffy, root_id, room, nodes, &mut self.text, scale, &trailing_sizes);
                for _ in 0..2 {
                    let now_epoch = self.text.text_epoch();
                    if now_epoch == text_epoch {
                        break;
                    }
                    text_epoch = now_epoch;
                    for n in nodes.iter().filter(|n| n.text().is_some()) {
                        taffy.mark_dirty_and_ancestors(
                            n.taffy,
                            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                        );
                    }
                    trailing_sizes = inline::measure_trailing_children(&mut taffy, nodes, &mut self.text, scale);
                    text_layout::compute_layout_with_trailing(&mut taffy, root_id, room, nodes, &mut self.text, scale, &trailing_sizes);
                }
                if fits_w
                    && let Some((max_w, _)) = content_limits.1
                    && max_w.is_finite()
                    && max_w > 0.0
                    && taffy.box_layout(root_id).size().width >= max_w - 0.5
                {
                    let mut style = taffy.style(root_id).clone();
                    style.set_width(length(max_w));
                    taffy.set_style_and_mark_ancestors(root_id, style, std::iter::empty());
                    let wrapped_room = Size { width: AvailableSpace::Definite(max_w), ..room };
                    text_layout::compute_layout_with_trailing(&mut taffy, root_id, wrapped_room, nodes, &mut self.text, scale, &trailing_sizes);
                }
                let mut refit = false;
                for n in nodes.iter() {
                    if let Some(fit) = &n.aspect_fit {
                        let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
                        taffy.set_style_and_mark_ancestors(
                            n.taffy,
                            style,
                            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                        );
                        refit = true;
                    }
                }
                if refit {
                    text_layout::compute_layout_with_trailing(&mut taffy, root_id, room, nodes, &mut self.text, scale, &trailing_sizes);
                }
            }
            self.stats.layout_nodes = taffy.last_computed_nodes();
            #[cfg(debug_assertions)]
            layout_diagnostics::collapsed_scrolls(&taffy, nodes);

            above_fit_styles.clear();
            let refit_above = {
                let mut m = self.light_measurement(app, content_sizing, content_limits);
                m.place(&taffy, nodes);
                m.fit_anchored(&mut taffy, nodes, &mut above_fit_styles)
            };
            if refit_above {
                text_layout::compute_layout_with_trailing(&mut taffy, root_id, room, nodes, &mut self.text, scale, &trailing_sizes);
                let mut m = self.light_measurement(app, content_sizing, content_limits);
                m.place(&taffy, nodes);
            }

            // Re-insert any retained exiting nodes past `present_len` into `node_index`.
            for (i, n) in all_nodes.iter().enumerate().skip(present_len) {
                self.tree.node_index.insert(n.id, i);
            }

            let nodes = &mut all_nodes[..present_len];
            let cur_epoch = self.text.text_epoch();
            for i in 0..present_len {
                if nodes[i].text().is_none() {
                    continue;
                }
                let (old_local, old_inset) = prev[i];
                reflow::relayout_text_node(&mut taffy, &mut self.text, nodes, i, old_local, old_inset, cur_epoch, scale);
            }

            if self.text.text_epoch() == text_epoch || attempt == 1 {
                break;
            }
            text_epoch = self.text.text_epoch();
            if let Some(orig) = &orig_root_style {
                taffy.set_style_and_mark_ancestors(root_id, orig.clone(), std::iter::empty());
            }
            for (i, orig) in above_fit_styles.drain(..) {
                if let Some(n) = nodes.get(i) {
                    taffy.set_style_and_mark_ancestors(
                        n.taffy,
                        orig,
                        std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
            }
            for i in 0..present_len {
                if let Some(fit) = nodes[i].cold.get().and_then(|c| c.aspect_fit.as_deref()) {
                    let parent_row = nodes[i].parent().is_some_and(|p| {
                        matches!(taffy.style(nodes[p].taffy).flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
                    });
                    taffy.set_style_and_mark_ancestors(
                        nodes[i].taffy,
                        fit_room(&fit.1, parent_row),
                        std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
                if nodes[i].text().is_some() {
                    taffy.mark_dirty_and_ancestors(
                        nodes[i].taffy,
                        std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
            }
        }

        if has_virtual_lists || has_virtual_items {
            let mut m = self.light_measurement(app, content_sizing, content_limits);
            let retry = has_virtual_lists && m.measure_virtuals(&all_nodes[..present_len], false, None);
            if retry || m.windows_move(&all_nodes[..present_len]) {
                needs_virtual_commit = true;
            }
        }

        // Sync growth stack row heights and top offsets when rows rewrap during live resize.
        if !self.motion.stacks.is_empty() {
            for (&cid, stack) in &mut self.motion.stacks {
                let Some(&ci) = self.tree.node_index.get(&cid) else { continue };
                if ci >= present_len {
                    continue;
                }
                let ctop = all_nodes[ci].target[1];
                let width = all_nodes[ci].local.w;
                let resized = (width - stack.width).abs() > 0.01;
                stack.width = width;
                stack.gap = crate::el::virtual_list::gap_y(taffy.style(all_nodes[ci].taffy));
                if let Some(v) = self.commit.virtuals.get(all_nodes[ci].path.as_str()) {
                    stack.viewport_height = v.viewport;
                }
                let mut first_row = None;
                let mut last_row = None;
                for j in ci + 1..present_len {
                    let Some(p) = all_nodes[j].parent() else { break };
                    if p < ci {
                        break;
                    }
                    if p != ci {
                        continue;
                    }
                    if first_row.is_none() {
                        first_row = Some(j);
                    }
                    last_row = Some(j);
                    let id = all_nodes[j].id;
                    let h = all_nodes[j].target[3] - all_nodes[j].target[1];
                    stack.tops.insert(id, all_nodes[j].target[1] - ctop);
                    if let Some(g) = self.motion.grows.get_mut(&id)
                        && !g.shut()
                        && (h - g.target).abs() > 1e-4
                    {
                        if resized || !all_nodes[j].streaming() {
                            *g = g.restarted(h);
                            stack.pending_heights.remove(&id);
                            stack.slides.land(id);
                        } else {
                            g.retarget(h);
                        }
                    }
                }
                let pad_top = first_row.map_or(stack.pad_top, |j| all_nodes[j].target[1] - ctop);
                stack.pad_bottom = last_row.map_or(
                    all_nodes[ci].target[3] - ctop - pad_top,
                    |j| all_nodes[ci].target[3] - all_nodes[j].target[3],
                );
                stack.pad_top = pad_top;
            }
        }

        // Sync only changed node frames (and direct children of growth-row virtual lists whose
        // `before` spacer shifted) so unrelated in-flight frame springs stay untouched.
        let animate_reflow = !would_dirty
            && has_live_reflow
            && reflows.iter().any(|r| !r.instant)
            && !self.reduced_motion
            && !self.settled;
        let mut any_rect_changed = false;
        for i in 0..present_len {
            let n = &all_nodes[i];
            if n.has_live_rect() {
                continue;
            }
            let mut scene_rect = n.local;
            let mut before_changed = false;
            if has_virtual_lists
                && let Some(p) = n.parent()
                && let Some(v) = self.commit.virtuals.get(all_nodes[p].path.as_str())
                && v.uses_growth_rows()
            {
                let tb = v.taffy_before();
                scene_rect.y -= tb;
                let pid = all_nodes[p].id;
                let prev_b = prev_before_inline[..prev_before_len]
                    .iter()
                    .chain(&prev_before_extra)
                    .find(|&&(id, _)| id == pid)
                    .map(|&(_, b)| b);
                before_changed = prev_b.is_none_or(|old_b| old_b.to_bits() != tb.to_bits());
            }
            if n.local != prev[i].0 || before_changed {
                any_rect_changed = true;
                if animate_reflow {
                    let anim = reflow::reflow_frame_anim(
                        &all_nodes[..present_len],
                        i,
                        &self.commit.virtuals,
                        &self.scene,
                        scene_rect,
                    );
                    self.scene.set_frame(n.id, scene_rect, anim);
                } else {
                    self.scene.land_frame(n.id, scene_rect);
                }
            }
        }
        if !animate_reflow {
            for r in reflows.iter().filter(|r| r.instant) {
                reflow::snap_reflow_chain(
                    &taffy,
                    &all_nodes[..present_len],
                    &self.tree.node_index,
                    &self.commit.virtuals,
                    &mut self.scene,
                    r.id,
                );
            }
        }

        // Land bottom-follow slack only on scroll viewports whose own box or direct content changed.
        if !self.scroll.scrolls.is_empty() {
            for i in 0..present_len {
                if all_nodes[i].scroll.is_none() {
                    continue;
                }
                let moved = all_nodes[i].local != prev[i].0
                    || (i + 1..present_len)
                        .take_while(|&j| all_nodes[j].parent().is_some_and(|p| p >= i))
                        .any(|j| all_nodes[j].parent() == Some(i) && all_nodes[j].local != prev[j].0);
                if moved
                    && let Some(st) = self.scroll.scrolls.get_mut(&all_nodes[i].id)
                {
                    st.slack = scroll_bottom::Slack::landed(viewport);
                }
            }
        }

        let root_size = (all_nodes[0].local.w, all_nodes[0].local.h);
        self.tree.nodes = all_nodes;
        self.commit.layout = taffy;
        self.commit.reuse.above_fit_styles = above_fit_styles;
        prev.clear();
        self.frame.live_size_prev = prev;

        if content_sizing.fits_any() {
            self.fit_window(root_size, &Tx::default(), false);
        }
        // Advance text cache generation so consecutive 1 px drag frames can re-break wrapped text
        // in place and stay within the stale cache byte budget.
        self.text.end_commit();
        self.commit.text_epoch = self.text.text_epoch();
        // Notify AccessKit, idle-paint stamp, and `El::cache()` layers of updated layout geometry.
        self.frame.live_text_gen = self.frame.live_text_gen.wrapping_add(1);
        let relaid_out = would_dirty || any_rect_changed;
        if relaid_out {
            self.frame.live_layout_gen = self.frame.live_layout_gen.wrapping_add(1);
        }

        LiveSizeResult { relaid_out, needs_virtual_commit, layout_reads_moved: false }
    }

    /// Zero-allocation `Measurement` view used only for `anchor_virtuals`, `place`, `fit_anchored`,
    /// `measure_virtuals`, and `windows_move` during in-place live resizing.
    fn light_measurement<'a>(
        &'a mut self,
        app: &'a dyn ViewDriver,
        content_sizing: crate::ContentSizing,
        content_limits: crate::overlay::sizing::SizeLimits,
    ) -> Measurement<'a> {
        Measurement {
            env: self.env,
            window_key: None,
            system_reduced_motion: self.host.system_reduced_motion,
            pointer_locked: false,
            pointer_mode: self.pointer_mode(),
            titlebar_inset: 0.0,
            chrome: self.host.titlebar.insets.zoomed(self.host.zoom.k),
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            keyboard_cues: false,
            popup_fallback_open: self.host.popup_fallback_open.clone(),
            keymap: self.kbd.keymap.cx_cell(),
            edr_headroom: self.host.edr_headroom.clone(),
            display_features: None,
            maximized: self.host.maximized,
            full_screen: self.host.full_screen,
            keep_awake: self.host.keep_awake,
            window_backdrop: self.host.window_backdrop,
            window_backdrop_supported: self.host.window_backdrop_supported,
            renderer_kind: self.host.renderer_kind,
            caption: None,
            caption_dark: false,
            server_resize_edges: None,
            system_accent: self.host.system_accent,
            system_contrast: self.host.system_contrast,
            system_increased_contrast: self.host.system_increased_contrast,
            system_text_scale: self.host.system_text_scale,
            system_reduced_transparency: self.host.system_reduced_transparency,
            system_scroll_bars: self.host.scroll_bars.state,
            system_languages: None,
            languages_gen: self.host.languages_gen,
            text_epoch: self.text.text_epoch(),
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.host.zoom.k,
            defaults: cx::ViewDefaults::default(),
            titlebar: self.titlebar_set(),
            commits: self.commit.commits,
            clock: self.clock,
            live_clock: &self.frame.live_clock,
            app,
            viewport: self.viewport,
            window_size: self.cx_window_size(),
            viewport_metrics: cx::viewport::ViewportMetrics::from_window_size(self.cx_window_size()),
            content_sizing,
            content_limits,
            caret: None,
            caret_read: false,
            window_size_read: false,
            wm_state: self.host.wm_state,
            wm_state_read: false,
            primary_pointer: self.host.primary_pointer,
            primary_pointer_read: false,
            edr_headroom_read: false,
            app_drag_pointer: None,
            app_drag_read: 0,
            layout_seen: Default::default(),
            layout_reads: Vec::new(),
            a11y_active: false,
            a11y_view: None,
            nodes: &mut self.tree.nodes,
            committing: true,
            spare_nodes: &mut self.tree.spare_nodes,
            layout: &mut self.commit.layout,
            node_index: &mut self.tree.node_index,
            path_ids: &mut self.tree.path_ids,
            memo: &mut self.commit.memo,
            next_id: &mut self.tree.next_id,
            scrolls: &mut self.scroll.scrolls,
            scroll_requests: &self.scroll.requests,
            resize_proportions: &mut self.commit.resize_proportions,
            touch_scroll: self.pointer.touch_scroll_mut(),
            virtuals: &mut self.commit.virtuals,
            recent_virtuals: &mut self.commit.recent_virtuals,
            virtual_items: &mut self.commit.virtual_items,
            retained: &mut self.commit.retained,
            virtual_culled: &mut self.commit.virtual_culled,
            virtual_inputs: &mut self.commit.virtual_inputs,
            stats: &mut self.stats,
            key_warnings: &mut self.commit.key_warnings,
            portal_warnings: None,
            focused: self.kbd.focus.path(),
            state_unchanged: true,
            pass: measure::Pass::First,
            hold_windows: false,
            windowed: HashMap::default(),
            kept_lists: Vec::new(),
            released_layouts: &mut self.commit.apply_scratch.released_layouts,
            panic: &mut self.commit.panic,
            frozen_texts: None,
        }
    }
}

#[cfg(test)]
#[path = "live_size_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "live_size_review_tests.rs"]
mod review_tests;
#[cfg(test)]
#[path = "live_text_reflow_tests.rs"]
mod live_text_reflow_tests;