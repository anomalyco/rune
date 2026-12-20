use super::super::{LiveSizeResult, indices};
use super::{
    AvailableSpace, HashMap, LayoutEngine, LiveTextReflow, MRect, Node, NodeId, PresencePhase, RuntimeCore, Size,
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
        || !spec.cold.line_widgets.is_empty();
    let released_prior = released_text
        .as_deref_mut()
        .filter(|m| !m.is_empty())
        .and_then(|m| m.remove(&i));
    let place_inline = |taffy: &mut LayoutEngine, text: &mut TextSystem, nodes: &mut [Node], tables: &types::NodeTables, overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]], released: Option<&mut text_layout::ReleasedTextMap>| {
        if let Some(released) = released {
            inline::place_inline_children_recording(taffy, text, nodes, tables, overrides, origins, i, scale, released);
        } else {
            inline::place_inline_children(taffy, text, nodes, tables, overrides, origins, i, scale);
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
        present_len: usize,
        reflows: &[LiveTextReflow],
    ) -> Option<LiveSizeResult> {
        // Never advance `commit.text_epoch` from a subtree-only pass when the committed tree's
        // font epoch is already behind (for example after a synchronous fallback in `latch_live`),
        // or exterior text nodes would remain stranded on the previous epoch.
        if self.text.text_epoch() != self.commit.text_epoch {
            return None;
        }
        if present_len == self.tree.nodes.len()
            && self.tree.fresh_input_indices().is_some_and(|ix| {
                !ix.above_overlays.is_empty()
                    || ix.has_backdrop_boundary
                    || !ix.span_y_nodes.is_empty()
            })
        {
            self.tree.prepare_key_index(self.commit.commit_gen(), 0);
        }
        let (subroot, sub_end) = find_reflow_subroot(
            &self.commit.layout,
            &self.tree.nodes[..present_len],
            &self.tree.node_index,
            self.tree.fresh_input_indices(),
            self.tree.key_index_for(&self.tree.nodes[..present_len], self.commit.commit_gen()),
            &self.scene,
            reflows,
        )?;
        self.try_run_reflow_subtree(present_len, subroot, sub_end, reflows)
    }

    /// Attempts to run a pure `live_text_reflow` pass strictly inside a fixed-size ancestor
    /// subtree `(subroot..sub_end)`. Returns `None` if a synchronous font fallback bumps
    /// `text_epoch`, letting the caller fall back to a full-root relayout.
    fn try_run_reflow_subtree(
        &mut self,
        present_len: usize,
        subroot: usize,
        sub_end: usize,
        reflows: &[LiveTextReflow],
    ) -> Option<LiveSizeResult> {
        let mut scratch = std::mem::take(&mut self.frame.live_size_scratch);
        let use_indices = {
            let slice = &self.tree.nodes[subroot..sub_end];
            scratch.snapshot_subtree(&self.tree.nodes, slice, self.tree.geom(&self.commit.layout), subroot, self.commit.commit_gen());
            scratch.can_use_subtree_indices(slice, subroot, self.commit.commit_gen())
        };
        let has_auto_widgets = if use_indices {
            scratch.has_auto_line_widgets
        } else {
            self.tree.nodes[subroot..sub_end]
                .iter()
                .any(|n| n.text_spec().is_some_and(inline::has_auto_line_widgets))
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
        let mut all_nodes = std::mem::take(&mut self.tree.nodes);
        scratch.saved_flags.clear(); scratch.saved_flags.extend(all_nodes[subroot..sub_end].iter().map(|n| n.geom_flags));
        scratch.saved_origins.clear(); scratch.saved_origins.extend_from_slice(&self.tree.root_origins[subroot..sub_end]);
        let saved_overrides: Option<HashMap<NodeId, MRect>> = (!self.tree.local_overrides.is_empty()).then(|| self.tree.local_overrides.clone());
        let scale = self.env.scale;
        let viewport = self.viewport;
        let text_epoch = self.text.text_epoch();
        let exiting_any = !self.scene.exiting().is_empty();
        let abort = |nodes_slot: &mut Vec<Node>,
                     overrides_slot: &mut HashMap<NodeId, MRect>,
                     origins_slot: &mut [[f32; 2]],
                     layout: &mut LayoutEngine,
                     frame_scratch: &mut super::super::LiveSizeScratch,
                     mut taffy: LayoutEngine,
                     mut all_nodes: Vec<Node>,
                     mut scratch: super::super::LiveSizeScratch,
                     cur_epoch: u64,
                     restore_geom: bool| {
            taffy.restore_prev_boxes();
            if restore_geom {
                for i in subroot..sub_end {
                    all_nodes[i].geom_flags = scratch.saved_flags[i - subroot];
                }
                origins_slot[subroot..sub_end].copy_from_slice(&scratch.saved_origins);
                match &saved_overrides {
                    Some(prev) => *overrides_slot = prev.clone(),
                    None => overrides_slot.clear(),
                }
            }
            invalidate_aborted_subtree(&mut taffy, &mut all_nodes[..present_len], subroot, sub_end, cur_epoch);
            *nodes_slot = all_nodes;
            *layout = taffy;
            scratch.clear();
            *frame_scratch = scratch;
        };

        for r in reflows {
            if r.snap_only {
                continue;
            }
            let Some(&idx) = self.tree.node_index.get(&r.id) else { continue };
            if idx < subroot
                || idx >= sub_end
                || all_nodes[idx].id != r.id
                || !self.scene.contains(r.id)
                || (exiting_any && matches!(self.scene.phase(r.id), Some(PresencePhase::Exiting { .. })))
                || taffy.mounted_node_index(r.id.0) != Some(idx)
            {
                continue;
            }
            mark_dirty_up_to(&mut taffy, &all_nodes[..present_len], idx, subroot);
        }
        if use_indices {
            for &i in &scratch.text_nodes {
                let n = &all_nodes[i];
                if n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch) {
                    mark_dirty_up_to(&mut taffy, &all_nodes[..present_len], i, subroot);
                }
            }
        } else {
            for i in subroot..sub_end {
                let n = &all_nodes[i];
                if n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch) {
                    mark_dirty_up_to(&mut taffy, &all_nodes[..present_len], i, subroot);
                }
            }
        }
        let sub_id = all_nodes[subroot].taffy;
        let sub_bl = taffy.box_layout(sub_id);
        let sub_room = Size {
            width: AvailableSpace::Definite(sub_bl.w),
            height: AvailableSpace::Definite(sub_bl.h),
        };
        let has_trailing = if use_indices {
            scratch.has_trailing
        } else {
            all_nodes[subroot..sub_end]
                .iter()
                .any(|n| n.text().is_some_and(|t| t.cold.trailing_last_line.is_some()))
        };
        let trailing_sizes = if has_trailing {
            inline::measure_trailing_children(&mut taffy, &all_nodes[..present_len], &self.tree.tables, &mut self.text, scale)
        } else {
            Vec::new()
        };
        if self.text.text_epoch() != text_epoch {
            abort(
                &mut self.tree.nodes,
                &mut self.tree.local_overrides,
                &mut self.tree.root_origins,
                &mut self.commit.layout,
                &mut self.frame.live_size_scratch,
                taffy,
                all_nodes,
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
                &mut all_nodes[..present_len],
                &self.tree.tables,
                &self.tree.local_overrides,
                subroot..sub_end,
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
                &mut self.tree.nodes,
                &mut self.tree.local_overrides,
                &mut self.tree.root_origins,
                &mut self.commit.layout,
                &mut self.frame.live_size_scratch,
                taffy,
                all_nodes,
                scratch,
                self.text.text_epoch(),
                false,
            );
            return None;
        }
        self.stats.layout_nodes = taffy.last_computed_nodes();
        place_subtree(&taffy, &mut all_nodes[..present_len], &mut self.tree.local_overrides, &mut self.tree.root_origins[..present_len], subroot, sub_end);
        let mut released_opt = reuse_text.then_some(&mut scratch.released_text);
        #[cfg(any(test, feature = "test-helpers"))]
        let mut bump_before_relayout = take_subtree_epoch_bump(SUBTREE_BUMP_BEFORE_RELAYOUT);
        if use_indices {
            for &i in &scratch.text_nodes {
                #[cfg(any(test, feature = "test-helpers"))]
                if bump_before_relayout && all_nodes[i].has_text() {
                    bump_before_relayout = false;
                    self.text.invalidate_measurements();
                }
                let (old_local, old_inset) = scratch.prev[i - subroot];
                relayout_text_node(
                    &mut taffy,
                    &mut self.text,
                    &mut all_nodes[..present_len],
                    &self.tree.tables,
                    &mut self.tree.local_overrides,
                    &mut self.tree.root_origins[..present_len],
                    i,
                    old_local,
                    old_inset,
                    released_opt.as_deref_mut(),
                    text_epoch,
                    scale,
                );
                if self.text.text_epoch() != text_epoch {
                    break;
                }
            }
        } else {
            for i in subroot..sub_end {
                #[cfg(any(test, feature = "test-helpers"))]
                if bump_before_relayout && all_nodes[i].has_text() {
                    bump_before_relayout = false;
                    self.text.invalidate_measurements();
                }
                let (old_local, old_inset) = scratch.prev[i - subroot];
                relayout_text_node(
                    &mut taffy,
                    &mut self.text,
                    &mut all_nodes[..present_len],
                    &self.tree.tables,
                    &mut self.tree.local_overrides,
                    &mut self.tree.root_origins[..present_len],
                    i,
                    old_local,
                    old_inset,
                    released_opt.as_deref_mut(),
                    text_epoch,
                    scale,
                );
                if self.text.text_epoch() != text_epoch {
                    break;
                }
            }
        }
        if self.text.text_epoch() != text_epoch {
            abort(
                &mut self.tree.nodes,
                &mut self.tree.local_overrides,
                &mut self.tree.root_origins,
                &mut self.commit.layout,
                &mut self.frame.live_size_scratch,
                taffy,
                all_nodes,
                scratch,
                self.text.text_epoch(),
                true,
            );
            return None;
        }
        let animate_reflow =
            reflows.iter().any(|r| !r.instant) && !self.reduced_motion && !self.settled;
        let mut any_rect_changed = false;
        for i in (subroot + 1)..sub_end {
            let n = &all_nodes[i];
            if n.has_live_rect() {
                continue;
            }
            let nl = types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides).local(&all_nodes, i);
            if nl != scratch.prev[i - subroot].0 {
                any_rect_changed = true;
                if animate_reflow {
                    let anim = reflow_frame_anim(
                        &all_nodes[..present_len],
                        &self.tree.tables,
                        i,
                        &self.commit.virtuals,
                        &self.scene,
                        nl,
                    );
                    self.scene.set_frame(n.id, nl, anim);
                } else {
                    self.scene.land_frame(n.id, nl);
                }
            }
        }
        if !animate_reflow {
            for r in reflows.iter().filter(|r| r.instant) {
                snap_reflow_chain(
                    &taffy,
                    &all_nodes[..present_len],
                    types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides),
                    &self.tree.node_index,
                    &self.commit.virtuals,
                    &mut self.scene,
                    r.id,
                );
            }
        }
        if any_rect_changed && !self.scroll.scrolls.is_empty() {
            for i in subroot..sub_end {
                if all_nodes[i].scroll.is_none() {
                    continue;
                }
                let g = types::NodeGeom::with_overrides(&taffy, &self.tree.local_overrides);
                let moved = g.local(&all_nodes, i) != scratch.prev[i - subroot].0
                    || (i + 1..sub_end)
                        .take_while(|&j| all_nodes[j].parent().is_some_and(|p| p >= i))
                        .any(|j| all_nodes[j].parent() == Some(i) && g.local(&all_nodes, j) != scratch.prev[j - subroot].0);
                if moved && let Some(st) = self.scroll.scrolls.get_mut(&all_nodes[i].id) {
                    st.slack = scroll_bottom::Slack::landed(viewport);
                }
            }
        }
        self.tree.nodes = all_nodes;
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
