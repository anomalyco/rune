//! Scratch constant-mask Taffy layout pass for [`Runtime::frame_snapshot`].
//!
//! Whenever the presented tree contains any non-empty unmasked `.secure()` text node (a revealed
//! secure input, a revealed secure label, or text inside a `.secure()` ancestor), running the
//! snapshot paint walk on live geometry would leak the revealed secret's character width or line
//! count through auto-sized boxes, container sizes, and following siblings' coordinates.
//!
//! This module clones the retained Taffy `LayoutEngine`, marks every unmasked secure text leaf
//! dirty, re-solves layout with the constant-length bullet mask (`MULTILINE_SECURE_MASK`) using
//! uncached `Keep::Secret` shaping, and runs one side-effect-free snapshot paint pass over the
//! masked geometry before restoring all live layout, text, paint, scroll, and IME state.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[allow(unused_imports)]
use super::*;
use super::super::*;

/// Masked root-space layout pose for a presented node during [`RuntimeCore::rebuild_masked_snapshot`].
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct MaskedNodePose {
    #[doc(hidden)] pub exact: rune_motion::Rect,
    #[doc(hidden)] pub snapped: rune_motion::Rect,
    #[doc(hidden)] pub anchor: rune_motion::Vec2,
}

/// Whether `nodes[i]` is a non-empty unmasked `.secure()` text leaf (excluding positioned text)
/// whose live layout depends on secret plaintext dimensions.
#[inline]
#[doc(hidden)] pub fn is_unmasked_secure_text(nodes: &[Node], i: usize) -> bool {
    crate::runtime::types::TreeState::node_is_secure_in(nodes, i)
        && nodes[i].has_unmasked_text_if_secure()
        && nodes[i]
            .text()
            .is_some_and(|t| t.positioned().is_none() && !t.display_str(nodes[i].input.as_deref()).is_empty())
}

/// Whether `nodes[i]` needs constant-mask Taffy layout during `frame_snapshot`: either an
/// unmasked `.secure()` leaf or a focused / drop-caret hidden single-line secure input whose
/// auto-sized bounds (e.g. inside `items_center()` or `items_end()`) would otherwise shift `x0`.
#[inline]
fn is_masked_snapshot_node(nodes: &[Node], i: usize, drop_path: Option<&str>, menu_held: Option<usize>) -> bool {
    if is_unmasked_secure_text(nodes, i) {
        return true;
    }
    let n = &nodes[i];
    let Some(inp) = n.input.as_ref() else { return false };
    inp.single_line
        && (crate::runtime::types::TreeState::node_is_secure_in(nodes, i) || inp.edit.is_secure())
        && (inp.edit.focused || menu_held == Some(i) || drop_path == Some(n.path.as_str()))
        && n.text()
            .is_some_and(|t| t.positioned().is_none() && !t.display_str(Some(inp)).is_empty())
}

fn taffy_ancestors(nodes: &[Node], parent: Option<usize>) -> impl Iterator<Item = SlotId> + '_ {
    std::iter::successors(parent, |&p| nodes[p].parent()).map(|p| nodes[p].taffy)
}

fn node_in_subtree(nodes: &[Node], mut candidate: usize, root: usize) -> bool {
    while let Some(p) = nodes[candidate].parent() {
        if p == root {
            return true;
        }
        candidate = p;
    }
    false
}

fn apply_masked_span_y(nodes: &mut [Node], layout: &LayoutEngine, overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]], i: usize) {
    let Some(parent) = nodes[i].parent() else { return };
    let Some(key) = nodes[i].cold.get().and_then(|c| c.span_y_of.as_deref()) else { return };
    let mut found = None;
    let mut j = parent + 1;
    while j < nodes.len() && nodes[j].parent().is_some_and(|p| p >= parent) {
        if j != i && !node_in_subtree(nodes, j, i) && nodes[j].key.as_deref() == Some(key) {
            found = Some(j);
            break;
        }
        j += 1;
    }
    let Some(j) = found else { return };
    let g = crate::runtime::types::NodeGeom::with_overrides(layout, overrides).with_origins(origins);
    let py = g.origin(parent)[1];
    let jt = g.target(nodes, j);
    let y0 = jt[1];
    let h = (jt[3] - y0).max(0.0);
    let dy = y0 - g.origin(i)[1];
    let cur = g.local(nodes, i);
    crate::runtime::types::set_local_override(overrides, &mut nodes[i], MRect::new(cur.x, y0 - py, cur.w, h));
    origins[i][1] = y0;
    if dy != 0.0 {
        let mut k = i + 1;
        while k < nodes.len() && nodes[k].parent().is_some_and(|p| p >= i) {
            origins[k][1] += dy;
            k += 1;
        }
    }
}

struct SavedNodeText {
    index: usize,
    layout: Option<TextLayout>,
    layout_released: bool,
    elided: Option<Elision>,
    epoch: u64,
}

struct MaskedSnapshotGuard<'a> {
    core: &'a mut RuntimeCore,
    saved_geom: Vec<(crate::runtime::types::NodeGeomFlags, [f32; 2], MRect, [f32; 4])>,
    saved_layout: LayoutEngine,
    saved_overrides: HashMap<NodeId, MRect>,
    saved_hidden: Vec<(NodeId, rune_layout::BoxLayout)>,
    saved_text: Vec<SavedNodeText>,
    saved_inh: Vec<Inh>,
    saved_inh_clips: Vec<([f32; 4], [f32; 4])>,
    saved_inh_cold: Vec<InhCold>,
    saved_inh_mods: Vec<inh::InhMod>,
    saved_inh_mods_anim_base: Option<usize>,
    saved_turn_scratch: Vec<Turn>,
    saved_self_origin_delta: Vec<([f32; 2], [f32; 2])>,
    saved_offset_snap_now: Vec<Option<([f32; 2], [f32; 2])>>,
    saved_row_dy: Vec<f32>,
    saved_row_h: Vec<f32>,
    saved_row_mask: Vec<f32>,
    saved_row_phase_pt: Vec<f64>,
    saved_row_after_phase_pt: Vec<f64>,
    saved_row_dy_exact: Vec<f64>,
    saved_growth_dirty: Vec<u32>,
    saved_growth_dirty_overflow: bool,
    saved_row_lifts: Vec<(usize, f32)>,
    saved_scale_frame: Option<AnotherFrame>,
    saved_drawn: Vec<[f32; 4]>,
    saved_drawn_scale: Vec<f32>,
    saved_seen: paint_state::BitVec,
    saved_unturned_drawn: Vec<([f32; 4], [f32; 4])>,
    saved_pixel_snap: paint_state::PixelSnapSlot,
    saved_static_scales: Option<HashMap<NodeId, ScaleSettle>>,
    saved_material_fallbacks: Vec<NodeId>,
    saved_last_anchors: HashMap<NodeId, ([f32; 4], f32, [f32; 4])>,
    saved_text_rows: HashMap<NodeId, (f32, f32)>,
    saved_stuck: Vec<[f32; 2]>,
    saved_sticky_frame: inh::StickyFrameTable,
    saved_sticky_bands: Vec<crate::runtime::scroll::edge::StickyBand>,
    saved_ime: (Option<[f32; 4]>, crate::OptionAsAlt, crate::ImePurpose),
    saved_input_scroll: HashMap<String, f32>,
}

impl Drop for MaskedSnapshotGuard<'_> {
    fn drop(&mut self) {
        if let Some(rec) = self.core.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            rec.masked_pass = false;
            rec.masked_poses.clear();
        }
        self.core.commit.layout = std::mem::replace(&mut self.saved_layout, LayoutEngine::with_capacity(0));
        let tree = &mut self.core.tree;
        tree.local_overrides = std::mem::take(&mut self.saved_overrides);
        tree.hidden_boxes = std::mem::take(&mut self.saved_hidden);
        for (i, (geom_flags, origin, _, _)) in self.saved_geom.drain(..).enumerate() {
            if let Some(n) = tree.nodes.get_mut(i) {
                n.geom_flags = geom_flags;
            }
            if let Some(o) = tree.root_origins.get_mut(i) {
                *o = origin;
            }
        }
        for saved in self.saved_text.drain(..) {
            if let Some(n) = tree.nodes.get_mut(saved.index) {
                n.set_text_layout(saved.layout);
                n.set_layout_released(saved.layout_released);
                n.set_elided(saved.elided);
                n.set_text_epoch(saved.epoch);
            }
        }
        self.core.paint.inh_scratch = std::mem::take(&mut self.saved_inh);
        self.core.paint.inh_clips = std::mem::take(&mut self.saved_inh_clips);
        self.core.paint.inh_cold = std::mem::take(&mut self.saved_inh_cold);
        self.core.paint.inh_mods = std::mem::take(&mut self.saved_inh_mods);
        self.core.paint.inh_mods_anim_base = self.saved_inh_mods_anim_base;
        self.core.paint.turn_scratch = std::mem::take(&mut self.saved_turn_scratch);
        self.core.paint.self_origin_delta = std::mem::take(&mut self.saved_self_origin_delta);
        self.core.paint.offset_snap_now = std::mem::take(&mut self.saved_offset_snap_now);
        self.core.paint.row_dy = std::mem::take(&mut self.saved_row_dy);
        self.core.paint.row_h = std::mem::take(&mut self.saved_row_h);
        self.core.paint.row_mask = std::mem::take(&mut self.saved_row_mask);
        self.core.paint.row_phase_pt = std::mem::take(&mut self.saved_row_phase_pt);
        self.core.paint.row_after_phase_pt = std::mem::take(&mut self.saved_row_after_phase_pt);
        self.core.paint.row_dy_exact = std::mem::take(&mut self.saved_row_dy_exact);
        self.core.paint.growth_dirty_nodes = std::mem::take(&mut self.saved_growth_dirty);
        self.core.paint.growth_dirty_overflow = self.saved_growth_dirty_overflow;
        self.core.paint.row_lifts = std::mem::take(&mut self.saved_row_lifts);
        self.core.paint.scale_frame = self.saved_scale_frame;
        self.core.paint.drawn = std::mem::take(&mut self.saved_drawn);
        self.core.paint.drawn_scale = std::mem::take(&mut self.saved_drawn_scale);
        self.core.paint.seen = std::mem::take(&mut self.saved_seen);
        self.core.paint.unturned_drawn = std::mem::take(&mut self.saved_unturned_drawn);
        self.core.paint.pixel_snap = std::mem::take(&mut self.saved_pixel_snap);
        if let Some(saved) = self.saved_static_scales.take() {
            *self.core.paint.static_scales.or_insert() = saved;
        } else {
            self.core.paint.static_scales = Default::default();
        }
        self.core.paint.material_fallbacks = std::mem::take(&mut self.saved_material_fallbacks);
        self.core.paint.last_anchor_targets = std::mem::take(&mut self.saved_last_anchors);
        self.core.paint.text_rows = std::mem::take(&mut self.saved_text_rows);
        self.core.scroll.stuck = std::mem::take(&mut self.saved_stuck);
        self.core.scroll.sticky_frame = std::mem::take(&mut self.saved_sticky_frame);
        self.core.scroll.sticky_bands = std::mem::take(&mut self.saved_sticky_bands);
        (self.core.ime_area, self.core.edit.ime_option_as_alt, self.core.edit.ime_purpose) = self.saved_ime;
        self.core.edit.input_scroll = std::mem::take(&mut self.saved_input_scroll);
    }
}

impl PaintBuildSnapshotMaskedLayoutCoreExt for RuntimeCore {
    /// Whether the currently presented tree contains any non-empty unmasked `.secure()` text leaf.
    fn has_unmasked_secure_text(&self) -> bool {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let drop_path = self.edit.text_drag.drop_caret().map(|c| c.path.as_str());
        let menu_held = self.menu_held_input();
        if self.tree.topo_is_synced() {
            self.tree.walk_present().any(|i| is_masked_snapshot_node(&self.tree.nodes, i, drop_path, menu_held))
        } else {
            (0..present_len).any(|i| is_masked_snapshot_node(&self.tree.nodes, i, drop_path, menu_held))
        }
    }

    /// Recomputes layout on a cloned Taffy engine with every non-empty unmasked `.secure()` leaf
    /// measured as the constant-length bullet mask (`MULTILINE_SECURE_MASK`), runs one
    /// side-effect-free snapshot paint pass over the masked geometry, and restores all live state.
    fn rebuild_masked_snapshot(&mut self) {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        if present_len == 0
            || self.commit.layout.mounted_node_index(self.tree.node(0).id.0) != Some(0)
        {
            return;
        }

        let mut taffy = self.commit.layout.clone();
        for &(i, ref orig) in &self.commit.reuse.above_fit_styles {
            if i < present_len && taffy.mounted_node_index(self.tree.node(i).id.0) == Some(i) {
                let n = self.tree.node(i);
                taffy.set_style_and_mark_ancestors(
                    n.taffy,
                    orig.clone(),
                    taffy_ancestors(&self.tree.nodes, n.parent()),
                );
            }
        }
        for i in 0..present_len {
            let n = self.tree.node(i);
            if let Some(fit) = n.cold.get().and_then(|c| c.aspect_fit.as_deref())
                && taffy.mounted_node_index(n.id.0) == Some(i)
            {
                let parent_row = n.parent().is_some_and(|p| {
                    matches!(
                        taffy.style(self.tree.node(p).taffy).flex_direction(),
                        FlexDirection::Row | FlexDirection::RowReverse
                    )
                });
                taffy.set_style_and_mark_ancestors(
                    n.taffy,
                    fit_room(&fit.1, parent_row),
                    taffy_ancestors(&self.tree.nodes, n.parent()),
                );
            }
        }
        let drop_path = self.edit.text_drag.drop_caret().map(|c| c.path.clone());
        let menu_held = self.menu_held_input();
        let mut any_marked = false;
        for i in 0..present_len {
            if is_masked_snapshot_node(&self.tree.nodes, i, drop_path.as_deref(), menu_held)
                && taffy.mounted_node_index(self.tree.node(i).id.0) == Some(i)
            {
                let n = self.tree.node(i);
                taffy.mark_dirty_and_ancestors(
                    n.taffy,
                    taffy_ancestors(&self.tree.nodes, n.parent()),
                );
                any_marked = true;
            }
        }
        if !any_marked {
            return;
        }

        let scale = self.env.scale;
        let content_sizing = self.host.content_sizing;
        let zoom_k = self.host.zoom.k;
        let max_limit = self.host.content_limits.1.map(|(w, h)| (w / zoom_k, h / zoom_k));
        let room = Size {
            width: if content_sizing.fits_width() {
                AvailableSpace::MaxContent
            } else {
                AvailableSpace::Definite(self.viewport.0)
            },
            height: if content_sizing.fits_height() {
                AvailableSpace::MaxContent
            } else {
                AvailableSpace::Definite(self.viewport.1)
            },
        };
        let root_id = self.tree.node(0).taffy;
        let trailing_sizes = crate::runtime::commit::inline::measure_trailing_children(
            &mut taffy,
            &self.tree.nodes[..present_len],
            &self.tree.tables,
            &mut self.text,
            scale,
        );
        compute_layout_with_trailing_masked(
            &mut taffy,
            root_id,
            room,
            &self.tree.nodes[..present_len],
            &self.tree.tables,
            &mut self.text,
            scale,
            &trailing_sizes,
        );
        if content_sizing.fits_width()
            && let Some((max_w, _)) = max_limit
            && max_w.is_finite()
            && max_w > 0.0
            && taffy.box_layout(root_id).size().width >= max_w - 0.5
        {
            let mut style = taffy.style(root_id).clone();
            style.set_width(length(max_w));
            taffy.set_style_and_mark_ancestors(root_id, style, std::iter::empty());
            let wrapped_room = Size { width: AvailableSpace::Definite(max_w), ..room };
            compute_layout_with_trailing_masked(
                &mut taffy,
                root_id,
                wrapped_room,
                &self.tree.nodes[..present_len],
                &self.tree.tables,
                &mut self.text,
                scale,
                &trailing_sizes,
            );
        }
        let mut refit = false;
        for i in 0..present_len {
            let n = self.tree.node(i);
            if let Some(fit) = n.cold.get().and_then(|c| c.aspect_fit.as_deref())
                && taffy.mounted_node_index(n.id.0) == Some(i)
            {
                let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
                taffy.set_style_and_mark_ancestors(
                    n.taffy,
                    style,
                    taffy_ancestors(&self.tree.nodes, n.parent()),
                );
                refit = true;
            }
        }
        if refit {
            compute_layout_with_trailing_masked(
                &mut taffy,
                root_id,
                room,
                &self.tree.nodes[..present_len],
                &self.tree.tables,
                &mut self.text,
                scale,
                &trailing_sizes,
            );
        }

        let preserved_flights: Vec<UnsupportedPaint> = self
            .paint
            .fast
            .get()
            .and_then(|fast| fast.snapshot.as_deref())
            .map(|rec| {
                rec.diagnostics
                    .iter()
                    .filter(|d| d.feature == "text_flight")
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let cur_geom = self.geom();
        let saved_geom: Vec<(crate::runtime::types::NodeGeomFlags, [f32; 2], MRect, [f32; 4])> = self.tree.nodes[..present_len]
            .iter()
            .enumerate()
            .map(|(i, n)| (n.geom_flags, cur_geom.origin(i), cur_geom.local(&self.tree.nodes, i), cur_geom.inset(n)))
            .collect();
        let saved_layout = std::mem::replace(&mut self.commit.layout, taffy);
        let saved_overrides = std::mem::take(&mut self.tree.local_overrides);
        let saved_hidden = std::mem::take(&mut self.tree.hidden_boxes);
        let saved_inh = std::mem::take(&mut self.paint.inh_scratch);
        let saved_inh_clips = std::mem::take(&mut self.paint.inh_clips);
        let saved_inh_cold = std::mem::take(&mut self.paint.inh_cold);
        let saved_inh_mods = std::mem::take(&mut self.paint.inh_mods);
        let saved_inh_mods_anim_base = self.paint.inh_mods_anim_base.take();
        let saved_turn_scratch = std::mem::take(&mut self.paint.turn_scratch);
        let saved_self_origin_delta = std::mem::take(&mut self.paint.self_origin_delta);
        let saved_offset_snap_now = std::mem::take(&mut self.paint.offset_snap_now);
        // Clear live growth-row offsets, heights, feather masks, and fold lifts for the masked
        // pass so revealed `.secure()` nodes inside a `.growth(...)` stack emit settled masked
        // Taffy heights rather than live revealed `GrowTrack` heights or spring offsets.
        let saved_row_dy = std::mem::take(&mut self.paint.row_dy);
        let saved_row_h = std::mem::take(&mut self.paint.row_h);
        let saved_row_mask = std::mem::take(&mut self.paint.row_mask);
        let saved_row_phase_pt = std::mem::take(&mut self.paint.row_phase_pt);
        let saved_row_after_phase_pt = std::mem::take(&mut self.paint.row_after_phase_pt);
        let saved_row_dy_exact = std::mem::take(&mut self.paint.row_dy_exact);
        let saved_growth_dirty = std::mem::take(&mut self.paint.growth_dirty_nodes);
        let saved_growth_dirty_overflow = std::mem::take(&mut self.paint.growth_dirty_overflow);
        let saved_row_lifts = std::mem::take(&mut self.paint.row_lifts);
        let saved_scale_frame = self.paint.scale_frame.take();
        let saved_drawn = std::mem::take(&mut self.paint.drawn);
        let saved_drawn_scale = std::mem::take(&mut self.paint.drawn_scale);
        let saved_seen = std::mem::take(&mut self.paint.seen);
        let saved_unturned_drawn = std::mem::take(&mut self.paint.unturned_drawn);
        let saved_pixel_snap = std::mem::take(&mut self.paint.pixel_snap);
        let saved_static_scales = self.paint.static_scales.get().cloned();
        let saved_material_fallbacks = std::mem::take(&mut self.paint.material_fallbacks);
        let saved_last_anchors = self.paint.last_anchor_targets.clone();
        let saved_text_rows = self.paint.text_rows.clone();
        let saved_stuck = std::mem::take(&mut self.scroll.stuck);
        let saved_sticky_frame = std::mem::take(&mut self.scroll.sticky_frame);
        let saved_sticky_bands = std::mem::take(&mut self.scroll.sticky_bands);
        let saved_ime = (self.ime_area, self.edit.ime_option_as_alt, self.edit.ime_purpose);
        let saved_input_scroll = self.edit.input_scroll.clone();

        let mut guard = MaskedSnapshotGuard {
            core: self,
            saved_geom,
            saved_layout,
            saved_overrides,
            saved_hidden,
            saved_text: Vec::new(),
            saved_inh,
            saved_inh_clips,
            saved_inh_cold,
            saved_inh_mods,
            saved_inh_mods_anim_base,
            saved_turn_scratch,
            saved_self_origin_delta,
            saved_offset_snap_now,
            saved_row_dy,
            saved_row_h,
            saved_row_mask,
            saved_row_phase_pt,
            saved_row_after_phase_pt,
            saved_row_dy_exact,
            saved_growth_dirty,
            saved_growth_dirty_overflow,
            saved_row_lifts,
            saved_scale_frame,
            saved_drawn,
            saved_drawn_scale,
            saved_seen,
            saved_unturned_drawn,
            saved_pixel_snap,
            saved_static_scales,
            saved_material_fallbacks,
            saved_last_anchors,
            saved_text_rows,
            saved_stuck,
            saved_sticky_frame,
            saved_sticky_bands,
            saved_ime,
            saved_input_scroll,
        };

        // Apply masked Taffy geometry to `nodes[..present_len]` (restored on guard drop).
        let mut span_y = Vec::new();
        {
            let RuntimeCore { tree, commit, .. } = &mut *guard.core;
            let taffy = &commit.layout;
            for i in 0..present_len {
                let mut l = taffy.box_layout(tree.node(i).taffy);
                let rtl_parent = tree.node(i)
                    .parent()
                    .is_some_and(|p| tree.node(p).flow() == crate::el::Flow::Rtl && tree.node(i).pin() == crate::el::Pin::Flowing);
                if rtl_parent && let Some(p) = tree.node(i).parent() {
                    let pw = crate::runtime::types::NodeGeom::with_overrides(taffy, &tree.local_overrides).w(tree.node(p));
                    l.x = pw - l.x - l.w;
                }
                crate::runtime::types::set_placed_geom(&mut tree.local_overrides, &mut tree.nodes[i], rtl_parent);
                let [px, py] = tree.node(i).parent().map_or([0.0, 0.0], |p| tree.root_origins[p]);
                tree.root_origins[i] = [px + l.x, py + l.y];
                if tree.node(i).cold.get().is_some_and(|c| c.span_y_of.is_some()) {
                    span_y.push(i);
                }
            }
            for i in span_y {
                apply_masked_span_y(&mut tree.nodes[..present_len], taffy, &mut tree.local_overrides, &mut tree.root_origins[..present_len], i);
            }
        }

        // Re-lay out any non-secure wrapping/truncating/clamped text leaf whose content width
        // shifted under the masked layout (e.g. a flex-grow sibling next to an auto-sized
        // revealed `.secure()` field), and re-place inline children.
        for i in 0..present_len {
            if is_masked_snapshot_node(&guard.core.tree.nodes, i, drop_path.as_deref(), menu_held) {
                continue;
            }
            let Some((width_sensitive, has_inline)) = guard.core.tree.node(i)
                .text_spec()
                .map(|sp| (sp.wrap || sp.truncate || sp.max_lines > 0, needs_inline_placement(sp)))
            else {
                continue;
            };
            let (_, _, old_local, old_ins) = guard.saved_geom[i];
            let new_geom = guard.core.geom();
            let new_ins = new_geom.inset(guard.core.tree.node(i));
            let old_w = (old_local.w - old_ins[0] - old_ins[2]).max(0.0);
            let new_w = (new_geom.w(guard.core.tree.node(i)) - new_ins[0] - new_ins[2]).max(0.0);
            if width_sensitive && (new_w - old_w).abs() > 1e-4 {
                let n = guard.core.tree.node(i);
                guard.saved_text.push(SavedNodeText {
                    index: i,
                    layout: n.text_layout().cloned(),
                    layout_released: n.layout_released(),
                    elided: n.elided,
                    epoch: n.text_epoch(),
                });
                let RuntimeCore { text, tree, commit, .. } = &mut *guard.core;
                let g = crate::runtime::types::NodeGeom::curr(&commit.layout, &tree.local_overrides, &tree.exiting_boxes, &tree.hidden_boxes, &tree.root_origins);
                crate::runtime::commit::relayout::lay_out_text(
                    text,
                    &mut tree.nodes[i],
                    &tree.tables,
                    g,
                    new_w,
                    scale,
                );
            }
            if has_inline {
                let RuntimeCore { text, tree, commit, .. } = &mut *guard.core;
                crate::runtime::commit::inline::place_inline_children(
                    &mut commit.layout,
                    text,
                    &mut tree.nodes[..present_len],
                    &tree.tables,
                    &mut tree.local_overrides,
                    &mut tree.root_origins[..present_len],
                    i,
                    scale,
                );
            }
        }

        // Build per-node masked poses combining masked Taffy geometry with non-layout `OFFSET`
        // tracks so `build()` emits every box, clip, caret, selection, ancestor, and sibling from
        // the constant-mask layout (never from live revealed widths or in-flight FRAME springs).
        let mut acc_off: Vec<[f32; 2]> = Vec::with_capacity(present_len);
        let mut masked_poses: Vec<MaskedNodePose> = Vec::with_capacity(present_len);
        for i in 0..present_len {
            let n = guard.core.tree.node(i);
            let parent_off = n.parent().and_then(|p| acc_off.get(p).copied()).unwrap_or([0.0, 0.0]);
            let own_off = guard
                .core
                .scene
                .get(n.id, prop::OFFSET)
                .map_or([0.0, 0.0], |v| [v.x, v.y]);
            let virtual_before = n
                .parent()
                .filter(|&p| {
                    let pn = guard.core.tree.node(p);
                    pn.virtual_list() && pn.growth.is_some()
                })
                .and_then(|p| guard.core.commit.virtuals.get(guard.core.tree.node(p).path.as_str()))
                .filter(|v| v.uses_growth_rows())
                .map_or(0.0, |v| v.scene_before() as f32);
            let off = [parent_off[0] + own_off[0], parent_off[1] + own_off[1] - virtual_before];
            acc_off.push(off);
            let (nw, nh) = guard.core.node_size(n);
            let [ox, oy] = guard.core.node_origin(i);
            let exact = rune_motion::Rect::new(
                ox + off[0],
                oy + off[1],
                nw,
                nh,
            );
            let snapped = rune_motion::snap::snap_rect(exact, scale);
            let af = guard
                .core
                .scene
                .anchor_frac(n.id)
                .unwrap_or(rune_motion::Vec2::new(0.5, 0.5));
            let anchor = rune_motion::Vec2::new(exact.x + af.x * exact.w, exact.y + af.y * exact.h);
            masked_poses.push(MaskedNodePose { exact, snapped, anchor });
        }

        if let Some(rec) = guard.core.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            rec.masked_pass = true;
            rec.masked_poses = masked_poses;
        }
        let _ = guard.core.build();
        if !preserved_flights.is_empty()
            && let Some(rec) = guard.core.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
        {
            rec.diagnostics.extend(preserved_flights);
        }
        drop(guard);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotMaskedLayoutCoreExt {
    fn has_unmasked_secure_text(&self) -> bool;
    fn rebuild_masked_snapshot(&mut self);
}
