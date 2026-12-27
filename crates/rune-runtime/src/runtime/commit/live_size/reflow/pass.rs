use super::super::{LiveSizeResult, indices};
use super::{
    AvailableSpace, CompactLength, HashMap, LayoutEngine, LiveTextReflow, MRect, Node, NodeId, PresencePhase, RuntimeCore, Size,
    TextLayout, TextSystem, find_reflow_subroot, inline, invalidate_aborted_subtree,
    mark_dirty_up_to, place_subtree, reflow_frame_anim, relayout, scroll_bottom,
    snap_reflow_chain, text_layout, types,
};

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub const SUBTREE_BUMP_AFTER_COMPUTE: u8 = 1;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub const SUBTREE_BUMP_BEFORE_RELAYOUT: u8 = 2;

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static SUBTREE_EPOCH_BUMP_STAGE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn arm_subtree_epoch_bump(stage: u8) -> u8 {
    SUBTREE_EPOCH_BUMP_STAGE.with(|c| c.replace(stage))
}

#[cfg(any(test, feature = "test-helpers"))]
fn take_subtree_epoch_bump(expected: u8) -> bool {
    SUBTREE_EPOCH_BUMP_STAGE.with(|c| {
        if c.get() == expected {
            c.set(0);
            true
        } else {
            false
        }
    })
}

/// Re-lays out a single text node during an in-place live-size or `live_text_reflow` pass when
/// its layout was deferred, its font epoch changed, sequential-column height changed, or its
/// wrap/truncation width moved.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn relayout_text_node(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    i: usize,
    old_local: MRect,
    old_inset: [f32; 4],
    mut released_text: Option<&mut text_layout::ReleasedTextMap>,
    cur_epoch: u64,
    scale: f32,
) -> bool {
    let Some(spec) = nodes[i].text_spec() else { return false };
    let (new_w_raw, new_h_raw, new_inset) = {
        let g = types::NodeGeom::with_overrides(taffy, overrides);
        let (w, h) = g.size(&nodes[i]);
        (w, h, g.inset(&nodes[i]))
    };
    let old_w = (old_local.w - old_inset[0] - old_inset[2]).max(0.0);
    let new_w = (new_w_raw - new_inset[0] - new_inset[2]).max(0.0);
    let prev_text_epoch = nodes[i].text_epoch();
    let epoch_stale = prev_text_epoch != cur_epoch;
    let width_sensitive = spec.wrap || spec.truncate || spec.max_lines > 0;
    let seq_cols_h_changed = spec.wrap
        && !spec.truncate
        && !spec.truncate_fade
        && spec.cold.text_columns.is_active()
        && spec.cold.text_columns.column_policy() == crate::text::ColumnPolicy::Sequential
        && (old_local.h - old_inset[1] - old_inset[3]).max(0.0)
            != (new_h_raw - new_inset[1] - new_inset[3]).max(0.0);
    let needs_inline = !spec.cold.inline_boxes.is_empty()
        || spec.cold.trailing_last_line.is_some()
        || spec.cold.ellipsis_el.is_some()
        || !spec.cold.line_widgets.is_empty();
    let released_prior = released_text
        .as_deref_mut()
        .filter(|m| !m.is_empty())
        .and_then(|m| m.remove(&i));
    let place_inline = |taffy: &mut LayoutEngine, text: &mut TextSystem, nodes: &mut [Node], tables: &types::NodeTables, overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]], released: Option<&mut text_layout::ReleasedTextMap>| {
        if let Some(released) = released {
            inline::place_inline_children_recording(taffy, text, nodes, topo, tables, overrides, origins, i, scale, released);
        } else {
            inline::place_inline_children(taffy, text, nodes, topo, tables, overrides, origins, i, scale);
        }
    };
    let expected_para_wrap = spec.wrap.then_some(new_w * scale + text_layout::FIT_SLACK);
    let expected_para_align = text_layout::line_alignment(spec);
    let para_layout_stale = matches!(
        nodes[i].text_layout(),
        Some(TextLayout::Paragraphs(p))
            if p.max_width() != expected_para_wrap || p.align() != expected_para_align
    );
    if nodes[i].text_layout().is_some()
        && released_prior.is_none()
        && !para_layout_stale
        && !epoch_stale
        && !seq_cols_h_changed
        && (!width_sensitive || new_w == old_w)
    {
        // Inline children are detached from Taffy so `place()` resets them to `(0, 0)`:
        // always re-place them, even when the enclosing paragraph's size stayed fixed.
        if needs_inline {
            place_inline(taffy, text, nodes, tables, overrides, origins, released_text);
        }
        return true;
    }
    if spec.cold.live.is_some() {
        if nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some()) {
            relayout::lay_out_live_text_in_place(text, &mut nodes[i], tables, types::NodeGeom::with_overrides(taffy, overrides), scale);
        } else {
            relayout::lay_out_text(text, &mut nodes[i], tables, types::NodeGeom::with_overrides(taffy, overrides), new_w, scale);
        }
        nodes[i].epoch = crate::runtime::paint::state::next_epoch();
        if needs_inline {
            place_inline(taffy, text, nodes, tables, overrides, origins, released_text);
        }
        return false;
    }
    let (old_lid, old_elided) = match released_prior {
        Some(prior) => prior,
        None => (
            nodes[i]
                .text_layout()
                .and_then(TextLayout::single)
                .and_then(|l| text.layout_id(l)),
            nodes[i].elided.as_ref().map(|e| (e.head, e.tail)),
        ),
    };
    // Drop unique non-paragraph layout before re-laying out so Parley can re-break in place.
    text_layout::release_non_paragraph_layout(&mut nodes[i]);
    relayout::lay_out_text(text, &mut nodes[i], tables, types::NodeGeom::with_overrides(taffy, overrides), new_w, scale);
    let new_lid = nodes[i]
        .text_layout()
        .and_then(TextLayout::single)
        .and_then(|l| text.layout_id(l));
    let new_elided = nodes[i].elided.as_ref().map(|e| (e.head, e.tail));
    let unchanged = old_lid.is_some()
        && new_lid == old_lid
        && new_elided == old_elided
        && nodes[i].text_epoch() == prev_text_epoch;
    if !unchanged {
        nodes[i].epoch = crate::runtime::paint::state::next_epoch();
    }
    if needs_inline {
        place_inline(taffy, text, nodes, tables, overrides, origins, released_text);
    }
    false
}

impl RuntimeCore {
    /// Finds a safe fixed-size ancestor subroot for `reflows` and runs a subtree-scoped
    /// `live_text_reflow` pass when eligible, preparing `KeyIndex` on demand so external overlay
    /// and `span_y_of` target checks stay O(1) per node across repeated live reflow frames.
    #[doc(hidden)] pub fn try_reflow_subtree(
        &mut self,
        reflows: &[LiveTextReflow],
    ) -> Option<LiveSizeResult> {
        // Never advance `commit.text_epoch` from a subtree-only pass when the committed tree's
        // font epoch is already behind (for example after a synchronous fallback in `latch_live`),
        // or exterior text nodes would remain stranded on the previous epoch.
        if self.text.text_epoch() != self.commit.text_epoch || self.tree.present_count() == 0 {
            return None;
        }
        if !self.tree.topo_is_synced() {
            self.tree.sync_topo();
        }
        if self.tree.fresh_input_indices().is_some_and(|ix| {
            !ix.above_overlays.is_empty()
                || ix.has_backdrop_boundary
                || !ix.span_y_nodes.is_empty()
        }) {
            self.tree.prepare_key_index(self.commit.commit_gen(), 0);
        }
        let subroot = find_reflow_subroot(
            &self.commit.layout,
            &self.tree,
            self.tree.fresh_input_indices(),
            self.tree.key_index_at(self.commit.commit_gen()),
            &self.scene,
            reflows,
        )?;
        self.try_run_reflow_subtree(subroot, reflows)
    }

    /// Attempts to run a pure `live_text_reflow` pass strictly inside a fixed-size ancestor
    /// subtree rooted at `subroot`. Returns `None` if a synchronous font fallback bumps
    /// `text_epoch`, letting the caller fall back to a full-root relayout.
    fn try_run_reflow_subtree(
        &mut self,
        subroot: usize,
        reflows: &[LiveTextReflow],
    ) -> Option<LiveSizeResult> {
        self.tree.ensure_origins();
        let mut scratch = std::mem::take(&mut self.frame.live_size_scratch);
        let commit_gen = self.commit.commit_gen();
        scratch.snapshot_subtree(&self.tree, self.tree.geom(&self.commit.layout), subroot, commit_gen);
        let use_indices = scratch.can_use_subtree_indices(&self.tree, subroot, commit_gen);
        let has_auto_widgets = if use_indices {
            scratch.has_auto_line_widgets
        } else {
            scratch
                .subtree_slots
                .iter()
                .any(|&i| self.tree.node(i).text_spec().is_some_and(inline::has_auto_line_widgets))
        };
        // Check before dirtying `subroot` so we never leave an empty `CompactCache` under cached
        // ancestors (which would make `mark_dirty_and_ancestors` stop early on fallback).
        if has_auto_widgets {
            scratch.clear();
            self.frame.live_size_scratch = scratch;
            return None;
        }
        let mut taffy = std::mem::replace(&mut self.commit.layout, LayoutEngine::with_capacity(0));
        taffy.clear_box_written();
        scratch.saved_flags.clear();
        scratch.saved_flags.extend(scratch.subtree_slots.iter().map(|&i| self.tree.node(i).geom_flags));
        scratch.saved_origins.clear();
        scratch.saved_origins.extend(scratch.subtree_slots.iter().map(|&i| self.tree.root_origins[i]));
        let saved_overrides: Option<HashMap<NodeId, MRect>> =
            (!self.tree.local_overrides.is_empty()).then(|| self.tree.local_overrides.clone());
        let scale = self.env.scale;
        let viewport = self.viewport;
        let text_epoch = self.text.text_epoch();
        let exiting_any = !self.scene.exiting().is_empty();
        let abort = |tree: &mut types::TreeState,
                     layout: &mut LayoutEngine,
                     frame_scratch: &mut super::super::LiveSizeScratch,
                     mut taffy: LayoutEngine,
                     mut scratch: super::super::LiveSizeScratch,
                     cur_epoch: u64,
                     restore_geom: bool| {
            taffy.restore_prev_boxes();
            if restore_geom {
                for (k, &i) in scratch.subtree_slots.iter().enumerate() {
                    tree.node_mut(i).geom_flags = scratch.saved_flags[k];
                    tree.root_origins[i] = scratch.saved_origins[k];
                }
                match &saved_overrides {
                    Some(prev) => tree.local_overrides = prev.clone(),
                    None => tree.local_overrides.clear(),
                }
            }
            invalidate_aborted_subtree(&mut taffy, tree, subroot, cur_epoch);
            *layout = taffy;
            scratch.clear();
            *frame_scratch = scratch;
        };

        for r in reflows {
            if r.snap_only {
                continue;
            }
            let Some(idx) = self.tree.slot_of_id(r.id) else { continue };
            if !self.tree.is_present(idx)
                || !self.tree.contains_descendant(subroot, idx)
                || self.tree.node(idx).id != r.id
                || !self.scene_contains_at(idx, r.id)
                || (exiting_any && matches!(self.scene_phase_at(idx, r.id), Some(PresencePhase::Exiting { .. })))
                || taffy.mounted_node_index(r.id.0) != Some(idx)
            {
                continue;
            }
            mark_dirty_up_to(&mut taffy, &self.tree, idx, subroot);
        }
        let scan_slots = if use_indices {
            scratch.text_nodes.as_slice()
        } else {
            scratch.subtree_slots.as_slice()
        };
        for &i in scan_slots {
            let n = self.tree.node(i);
            if n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch) {
                mark_dirty_up_to(&mut taffy, &self.tree, i, subroot);
            }
        }
        let sub_id = self.tree.node(subroot).taffy;
        let sub_bl = taffy.box_layout(sub_id);
        let auto_height = taffy
            .mounted_style(self.tree.node(subroot).id.0, sub_id)
            .is_some_and(|st| st.size().height.into_raw().tag() == CompactLength::AUTO_TAG);
        let sub_room = Size {
            width: AvailableSpace::Definite(sub_bl.w),
            height: if auto_height { AvailableSpace::MaxContent } else { AvailableSpace::Definite(sub_bl.h) },
        };
        let has_trailing = if use_indices {
            scratch.has_trailing
        } else {
            scratch
                .subtree_slots
                .iter()
                .any(|&i| self.tree.node(i).text().is_some_and(|t| t.cold.trailing_last_line.is_some()))
        };
        let trailing_sizes = if has_trailing {
            let root_slot = self.tree.root_slot().filter(|&r| self.tree.is_present(r));
            inline::measure_trailing_children(&mut taffy, self.tree.slots_slice(), self.tree.topo(), root_slot, &self.tree.tables, &mut self.text, scale)
        } else {
            Vec::new()
        };
        if self.text.text_epoch() != text_epoch {
            abort(
                &mut self.tree,
                &mut self.commit.layout,
                &mut self.frame.live_size_scratch,
                taffy,
                scratch,
                self.text.text_epoch(),
                false,
            );
            return None;
        }
        let reuse_text = scratch.reuse_text_layouts();
        {
            let _layout_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
            indices::compute_layout(
                &mut taffy,
                sub_id,
                sub_room,
                true,
                &mut self.tree,
                Some(subroot),
                use_indices.then_some(scratch.text_nodes.as_slice()),
                &mut self.text,
                scale,
                &trailing_sizes,
                &mut scratch.released_text,
                &mut scratch.measure,
                reuse_text,
            );
        }
        #[cfg(any(test, feature = "test-helpers"))]
        if take_subtree_epoch_bump(SUBTREE_BUMP_AFTER_COMPUTE) {
            self.text.invalidate_measurements();
        }
        let new_bl = taffy.box_layout(sub_id);
        let box_shifted = !new_bl.w.is_finite()
            || !new_bl.h.is_finite()
            || (new_bl.w - sub_bl.w).abs() > 1e-3
            || (new_bl.h - sub_bl.h).abs() > 1e-3
            || (0..4).any(|k| {
                !new_bl.inset[k].is_finite() || (new_bl.inset[k] - sub_bl.inset[k]).abs() > 1e-3
            });
        if self.text.text_epoch() != text_epoch || box_shifted {
            // Invalidate subtree and ancestor caches on font fallback or unexpected box shift.
            abort(
                &mut self.tree,
                &mut self.commit.layout,
                &mut self.frame.live_size_scratch,
                taffy,
                scratch,
                self.text.text_epoch(),
                false,
            );
            return None;
        }
        self.stats.layout_nodes = taffy.last_computed_nodes();
        place_subtree(&taffy, &mut self.tree, subroot);
        {
            let types::TreeLayoutMut { nodes, topo, tables, local_overrides, root_origins, .. } =
                self.tree.split_layout_mut();
            let prev = scratch.prev.as_slice();
            let mut released_opt = reuse_text.then_some(&mut scratch.released_text);
            #[cfg(any(test, feature = "test-helpers"))]
            let mut bump_before_relayout = take_subtree_epoch_bump(SUBTREE_BUMP_BEFORE_RELAYOUT);
            let mut run_one = |i: usize, k: usize| {
                #[cfg(any(test, feature = "test-helpers"))]
                if bump_before_relayout && nodes[i].has_text() {
                    bump_before_relayout = false;
                    self.text.invalidate_measurements();
                }
                let (old_local, old_inset) = prev[k];
                relayout_text_node(
                    &mut taffy,
                    &mut self.text,
                    nodes,
                    topo,
                    tables,
                    local_overrides,
                    root_origins,
                    i,
                    old_local,
                    old_inset,
                    released_opt.as_deref_mut(),
                    text_epoch,
                    scale,
                );
                self.text.text_epoch() != text_epoch
            };
            if use_indices {
                for (&i, &k) in scratch.text_nodes.iter().zip(&scratch.subtree_text_pos) {
                    if run_one(i, k) { break; }
                }
            } else {
                for (k, &i) in scratch.subtree_slots.iter().enumerate() {
                    if run_one(i, k) { break; }
                }
            }
        }
        if self.text.text_epoch() != text_epoch {
            abort(
                &mut self.tree,
                &mut self.commit.layout,
                &mut self.frame.live_size_scratch,
                taffy,
                scratch,
                self.text.text_epoch(),
                true,
            );
            return None;
        }
        let animate_reflow =
            reflows.iter().any(|r| !r.instant) && !self.reduced_motion && !self.settled;
        let mut any_rect_changed = false;
        let mut to_mount_frames: Vec<(usize, NodeId, MRect, MRect, rune_motion::LayoutAnim)> = Vec::new();
        {
        let geom = types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides);
        for (k, &i) in scratch.subtree_slots.iter().enumerate().skip(1) {
            let n = self.tree.node(i);
            if n.has_live_rect() {
                continue;
            }
            let nl = geom.local_tree(&self.tree, i);
            if nl != scratch.prev[k].0 {
                any_rect_changed = true;
                let nid = n.id;
                let prev_r = scratch.prev[k].0;
                if animate_reflow {
                    let anim = reflow_frame_anim(&self.tree, i, &self.commit.virtuals, &self.scene, nl);
                    if self.tree.is_implicit_static(i) {
                        to_mount_frames.push((i, nid, prev_r, nl, anim));
                    } else {
                        self.scene.set_frame(nid, nl, anim);
                    }
                } else if self.tree.is_implicit_static(i) {
                    crate::runtime::hooks::paint::record_moved_one(&mut self.paint, nid);
                    if nl.x.to_bits() != prev_r.x.to_bits() || nl.y.to_bits() != prev_r.y.to_bits() {
                        crate::runtime::hooks::paint::record_origin_moved_one(&mut self.paint, nid);
                    }
                } else {
                    self.scene.land_frame(nid, nl);
                }
            }
        }
        }
        for (i, nid, prev_r, nl, anim) in to_mount_frames {
            crate::runtime::motion::scene_access::ensure_scene_mounted_with_rect(&mut self.tree, &taffy, &mut self.scene, i, prev_r);
            self.scene.set_frame(nid, nl, anim);
        }
        let geom = types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides);
        if !animate_reflow {
            for r in reflows.iter().filter(|r| r.instant) {
                snap_reflow_chain(&taffy, &self.tree, geom, &self.commit.virtuals, &mut self.scene, r.id);
            }
        }
        if any_rect_changed && !self.scroll.scrolls.is_empty() {
            let slots = self.tree.slots_slice();
            let topo = self.tree.topo();
            for (k, &i) in scratch.subtree_slots.iter().enumerate() {
                if slots[i].scroll.is_none() {
                    continue;
                }
                let stop = indices::next_present_skip_in(slots, topo, subroot, i);
                let moved = geom.local(slots, i) != scratch.prev[k].0
                    || scratch.subtree_slots[k + 1..]
                        .iter()
                        .enumerate()
                        .take_while(|&(_, &j)| Some(j) != stop)
                        .any(|(off, &j)| {
                            slots[j].parent() == Some(i)
                                && geom.local(slots, j) != scratch.prev[k + 1 + off].0
                        });
                if moved && let Some(st) = self.scroll.scrolls.get_mut(&slots[i].id) {
                    st.slack = scroll_bottom::Slack::landed(viewport);
                }
            }
        }
        taffy.clear_box_written();
        self.commit.layout = taffy;
        scratch.clear();
        self.frame.live_size_scratch = scratch;
        self.text.touch_kept_layouts();
        self.text.end_commit();
        self.commit.text_epoch = self.text.text_epoch();
        if any_rect_changed {
            self.frame.live_layout_gen = self.frame.live_layout_gen.wrapping_add(1);
        }
        Some(LiveSizeResult {
            relaid_out: any_rect_changed,
            needs_virtual_commit: false,
            layout_reads_moved: false,
        })
    }
}
