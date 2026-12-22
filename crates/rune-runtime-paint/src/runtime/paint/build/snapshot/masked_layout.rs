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
#[doc(hidden)] pub fn is_unmasked_secure_text(tree: &crate::runtime::types::TreeState, i: usize) -> bool {
    let n = tree.node(i);
    tree.node_is_secure(i)
        && n.has_unmasked_text_if_secure()
        && n.text()
            .is_some_and(|t| t.positioned().is_none() && !t.display_str(n.input.as_deref()).is_empty())
}

/// Whether `nodes[i]` needs constant-mask Taffy layout during `frame_snapshot`: either an
/// unmasked `.secure()` leaf or a focused / drop-caret hidden single-line secure input whose
/// auto-sized bounds (e.g. inside `items_center()` or `items_end()`) would otherwise shift `x0`.
#[inline]
fn is_masked_snapshot_node(tree: &crate::runtime::types::TreeState, i: usize, drop_path: Option<&str>, menu_held: Option<usize>) -> bool {
    if is_unmasked_secure_text(tree, i) {
        return true;
    }
    let n = tree.node(i);
    let Some(inp) = n.input.as_ref() else { return false };
    inp.single_line
        && (tree.node_is_secure(i) || inp.edit.is_secure())
        && (inp.edit.focused || menu_held == Some(i) || drop_path == Some(n.path.as_str()))
        && n.text()
            .is_some_and(|t| t.positioned().is_none() && !t.display_str(Some(inp)).is_empty())
}

fn taffy_ancestors(tree: &crate::runtime::types::TreeState, parent: Option<usize>) -> impl Iterator<Item = SlotId> + '_ {
    std::iter::successors(parent, |&p| tree.parent_of(p)).map(|p| tree.node(p).taffy)
}

#[cold]
#[inline(never)]
fn apply_masked_span_y(tree: &mut crate::runtime::types::TreeState, layout: &LayoutEngine, present_len: usize, i: usize) {
    let Some(parent) = tree.parent_of(i) else { return };
    let Some(key) = tree.node(i).cold.get().and_then(|c| c.span_y_of.as_deref()) else { return };
    let mut found = None;
    if tree.topo_is_synced() {
        let parent_present = tree.is_present(parent);
        let mut cur = tree.walk_preorder_skip(parent);
        while let Some(j) = cur.next() {
            if j == i || j >= present_len || (parent_present && tree.is_exiting(j)) {
                cur.skip_subtree(j);
                continue;
            }
            if j != parent && tree.node(j).key.as_deref() == Some(key) {
                found = Some(j);
                break;
            }
        }
    } else {
        let mut j = parent + 1;
        while j < present_len && tree.contains_descendant(parent, j) {
            if j != i && !tree.contains_descendant(i, j) && tree.node(j).key.as_deref() == Some(key) {
                found = Some(j);
                break;
            }
            j += 1;
        }
    }
    let Some(j) = found else { return };
    let (py, y0, h, dy, cur) = {
        let g = crate::runtime::types::NodeGeom::with_overrides(layout, &tree.local_overrides)
            .with_origins(&tree.root_origins[..present_len]);
        let py = g.origin(parent)[1];
        let jt = g.target_of(tree.node(j), g.origin(j));
        let y0 = jt[1];
        let h = (jt[3] - y0).max(0.0);
        let dy = y0 - g.origin(i)[1];
        let ni = tree.node(i);
        let cur = g.local_with_parent(ni, ni.parent().and_then(|p| tree.get_node(p)));
        (py, y0, h, dy, cur)
    };
    let mut overrides = std::mem::take(&mut tree.local_overrides);
    crate::runtime::types::set_local_override(&mut overrides, tree.node_mut(i), MRect::new(cur.x, y0 - py, cur.w, h));
    tree.local_overrides = overrides;
    tree.root_origins[i][1] = y0;
    if dy != 0.0 {
        let mut origins = std::mem::take(&mut tree.root_origins);
        if tree.topo_is_synced() {
            let root_present = tree.is_present(i);
            let mut cur = tree.walk_preorder_skip(i);
            while let Some(k) = cur.next() {
                if k >= present_len || (root_present && tree.is_exiting(k)) {
                    cur.skip_subtree(k);
                    continue;
                }
                if k != i {
                    origins[k][1] += dy;
                }
            }
        } else {
            let mut k = i + 1;
            while k < present_len && tree.contains_descendant(i, k) {
                origins[k][1] += dy;
                k += 1;
            }
        }
        tree.root_origins = origins;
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

impl<'a> MaskedSnapshotGuard<'a> {
    #[cold]
    #[inline(never)]
    fn enter(rt: &'a mut RuntimeCore, present_len: usize, taffy: LayoutEngine) -> Self {
        let cur_geom = rt.geom();
        let saved_geom = (0..present_len)
            .map(|i| {
                let n = rt.tree.node(i);
                (n.geom_flags, cur_geom.origin(i), cur_geom.local_with_parent(n, n.parent().and_then(|p| rt.tree.get_node(p))), cur_geom.inset(n))
            })
            .collect();
        let saved_layout = std::mem::replace(&mut rt.commit.layout, taffy);
        let saved_overrides = std::mem::take(&mut rt.tree.local_overrides);
        let saved_hidden = std::mem::take(&mut rt.tree.hidden_boxes);
        let saved_inh = std::mem::take(&mut rt.paint.inh_scratch);
        let saved_inh_clips = std::mem::take(&mut rt.paint.inh_clips);
        let saved_inh_cold = std::mem::take(&mut rt.paint.inh_cold);
        let saved_inh_mods = std::mem::take(&mut rt.paint.inh_mods);
        let saved_inh_mods_anim_base = rt.paint.inh_mods_anim_base.take();
        let saved_turn_scratch = std::mem::take(&mut rt.paint.turn_scratch);
        let saved_self_origin_delta = std::mem::take(&mut rt.paint.self_origin_delta);
        let saved_offset_snap_now = std::mem::take(&mut rt.paint.offset_snap_now);
        // Clear live growth-row offsets, heights, feather masks, and fold lifts for the masked
        // pass so revealed `.secure()` nodes inside a `.growth(...)` stack emit settled masked
        // Taffy heights rather than live revealed `GrowTrack` heights or spring offsets.
        let saved_row_dy = std::mem::take(&mut rt.paint.row_dy);
        let saved_row_h = std::mem::take(&mut rt.paint.row_h);
        let saved_row_mask = std::mem::take(&mut rt.paint.row_mask);
        let saved_row_phase_pt = std::mem::take(&mut rt.paint.row_phase_pt);
        let saved_row_after_phase_pt = std::mem::take(&mut rt.paint.row_after_phase_pt);
        let saved_row_dy_exact = std::mem::take(&mut rt.paint.row_dy_exact);
        let saved_growth_dirty = std::mem::take(&mut rt.paint.growth_dirty_nodes);
        let saved_growth_dirty_overflow = std::mem::take(&mut rt.paint.growth_dirty_overflow);
        let saved_row_lifts = std::mem::take(&mut rt.paint.row_lifts);
        let saved_scale_frame = rt.paint.scale_frame.take();
        let saved_drawn = std::mem::take(&mut rt.paint.drawn);
        let saved_drawn_scale = std::mem::take(&mut rt.paint.drawn_scale);
        let saved_seen = std::mem::take(&mut rt.paint.seen);
        let saved_unturned_drawn = std::mem::take(&mut rt.paint.unturned_drawn);
        let saved_pixel_snap = std::mem::take(&mut rt.paint.pixel_snap);
        let saved_static_scales = rt.paint.static_scales.get().cloned();
        let saved_material_fallbacks = std::mem::take(&mut rt.paint.material_fallbacks);
        let saved_last_anchors = rt.paint.last_anchor_targets.clone();
        let saved_text_rows = rt.paint.text_rows.clone();
        let saved_stuck = std::mem::take(&mut rt.scroll.stuck);
        let saved_sticky_frame = std::mem::take(&mut rt.scroll.sticky_frame);
        let saved_sticky_bands = std::mem::take(&mut rt.scroll.sticky_bands);
        let saved_ime = (rt.ime_area, rt.edit.ime_option_as_alt, rt.edit.ime_purpose);
        let saved_input_scroll = rt.edit.input_scroll.clone();
        Self {
            core: rt, saved_geom, saved_layout, saved_overrides, saved_hidden,
            saved_text: Vec::new(), saved_inh, saved_inh_clips, saved_inh_cold, saved_inh_mods,
            saved_inh_mods_anim_base, saved_turn_scratch, saved_self_origin_delta,
            saved_offset_snap_now, saved_row_dy, saved_row_h, saved_row_mask, saved_row_phase_pt,
            saved_row_after_phase_pt, saved_row_dy_exact, saved_growth_dirty,
            saved_growth_dirty_overflow, saved_row_lifts, saved_scale_frame, saved_drawn,
            saved_drawn_scale, saved_seen, saved_unturned_drawn, saved_pixel_snap,
            saved_static_scales, saved_material_fallbacks, saved_last_anchors, saved_text_rows,
            saved_stuck, saved_sticky_frame, saved_sticky_bands, saved_ime, saved_input_scroll,
        }
    }
}

#[cold]
#[inline(never)]
fn prepare_masked_taffy_cold(rt: &RuntimeCore, taffy: &mut LayoutEngine, present_len: usize, drop_path: Option<&str>, menu_held: Option<usize>) -> bool {
    for &(i, ref orig) in &rt.commit.reuse.above_fit_styles {
        if i < present_len && taffy.mounted_node_index(rt.tree.node(i).id.0) == Some(i) {
            let n = rt.tree.node(i);
            taffy.set_style_and_mark_ancestors(n.taffy, orig.clone(), taffy_ancestors(&rt.tree, n.parent()));
        }
    }
    for i in 0..present_len {
        let n = rt.tree.node(i);
        if let Some(fit) = n.cold.get().and_then(|c| c.aspect_fit.as_deref()) && taffy.mounted_node_index(n.id.0) == Some(i) {
            let parent_row = n.parent().is_some_and(|p| matches!(taffy.style(rt.tree.node(p).taffy).flex_direction(), FlexDirection::Row | FlexDirection::RowReverse));
            taffy.set_style_and_mark_ancestors(n.taffy, fit_room(&fit.1, parent_row), taffy_ancestors(&rt.tree, n.parent()));
        }
    }
    let mut any_marked = false;
    for i in 0..present_len {
        if is_masked_snapshot_node(&rt.tree, i, drop_path, menu_held) && taffy.mounted_node_index(rt.tree.node(i).id.0) == Some(i) {
            let n = rt.tree.node(i);
            taffy.mark_dirty_and_ancestors(n.taffy, taffy_ancestors(&rt.tree, n.parent()));
            any_marked = true;
        }
    }
    any_marked
}

#[cold]
#[inline(never)]
fn run_masked_compute_layout_cold(rt: &mut RuntimeCore, taffy: &mut LayoutEngine, present_len: usize, room: Size<AvailableSpace>, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    let root_id = rt.tree.node(0).taffy;
    compute_layout_with_trailing_masked(taffy, root_id, room, &rt.tree.nodes[..present_len], &rt.tree.tables, &mut rt.text, scale, trailing_sizes);
}

#[cold]
#[inline(never)]
fn wrap_and_refit_masked_taffy_cold(rt: &mut RuntimeCore, taffy: &mut LayoutEngine, present_len: usize, room: Size<AvailableSpace>, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    let content_sizing = rt.host.content_sizing;
    let zoom_k = rt.host.zoom.k;
    let max_limit = rt.host.content_limits.1.map(|(w, h)| (w / zoom_k, h / zoom_k));
    let root_id = rt.tree.node(0).taffy;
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
        run_masked_compute_layout_cold(rt, taffy, present_len, wrapped_room, scale, trailing_sizes);
    }
    let mut refit = false;
    for i in 0..present_len {
        let n = rt.tree.node(i);
        if let Some(fit) = n.cold.get().and_then(|c| c.aspect_fit.as_deref()) && taffy.mounted_node_index(n.id.0) == Some(i) {
            let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
            taffy.set_style_and_mark_ancestors(n.taffy, style, taffy_ancestors(&rt.tree, n.parent()));
            refit = true;
        }
    }
    if refit {
        run_masked_compute_layout_cold(rt, taffy, present_len, room, scale, trailing_sizes);
    }
}

#[cold]
#[inline(never)]
fn apply_masked_geometry_cold(rt: &mut RuntimeCore, present_len: usize) {
    let mut span_y = Vec::new();
    let RuntimeCore { tree, commit, .. } = rt;
    let taffy = &commit.layout;
    let mut overrides = std::mem::take(&mut tree.local_overrides);
    for i in 0..present_len {
        let mut l = taffy.box_layout(tree.node(i).taffy);
        let rtl_parent = tree.node(i).parent().is_some_and(|p| tree.node(p).flow() == crate::el::Flow::Rtl && tree.node(i).pin() == crate::el::Pin::Flowing);
        if rtl_parent && let Some(p) = tree.node(i).parent() {
            let pw = crate::runtime::types::NodeGeom::with_overrides(taffy, &overrides).w(tree.node(p));
            l.x = pw - l.x - l.w;
        }
        crate::runtime::types::set_placed_geom(&mut overrides, tree.node_mut(i), rtl_parent);
        let [px, py] = tree.node(i).parent().map_or([0.0, 0.0], |p| tree.root_origins[p]);
        tree.root_origins[i] = [px + l.x, py + l.y];
        if tree.node(i).cold.get().is_some_and(|c| c.span_y_of.is_some()) { span_y.push(i); }
    }
    tree.local_overrides = overrides;
    for i in span_y {
        apply_masked_span_y(tree, taffy, present_len, i);
    }
}

#[cold]
#[inline(never)]
fn relayout_shifted_text_cold(guard: &mut MaskedSnapshotGuard<'_>, present_len: usize, scale: f32, drop_path: Option<&str>, menu_held: Option<usize>) {
    for i in 0..present_len {
        if is_masked_snapshot_node(&guard.core.tree, i, drop_path, menu_held) { continue; }
        let Some((width_sensitive, has_inline)) = guard.core.tree.node(i).text_spec().map(|sp| (sp.wrap || sp.truncate || sp.max_lines > 0, needs_inline_placement(sp))) else { continue; };
        let (_, _, old_local, old_ins) = guard.saved_geom[i];
        let new_geom = guard.core.geom();
        let new_ins = new_geom.inset(guard.core.tree.node(i));
        let old_w = (old_local.w - old_ins[0] - old_ins[2]).max(0.0);
        let new_w = (new_geom.w(guard.core.tree.node(i)) - new_ins[0] - new_ins[2]).max(0.0);
        if width_sensitive && (new_w - old_w).abs() > 1e-4 {
            let n = guard.core.tree.node(i);
            guard.saved_text.push(SavedNodeText { index: i, layout: n.text_layout().cloned(), layout_released: n.layout_released(), elided: n.elided, epoch: n.text_epoch() });
            let RuntimeCore { text, tree, commit, .. } = &mut *guard.core;
            let g = crate::runtime::types::NodeGeom::curr(&commit.layout, &tree.local_overrides, &tree.exiting_boxes, &tree.hidden_boxes, &tree.root_origins);
            crate::runtime::commit::relayout::lay_out_text(text, &mut tree.nodes[i], &tree.tables, g, new_w, scale);
        }
        if has_inline {
            let RuntimeCore { text, tree, commit, .. } = &mut *guard.core;
            crate::runtime::commit::inline::place_inline_children(&mut commit.layout, text, &mut tree.nodes[..present_len], &tree.tables, &mut tree.local_overrides, &mut tree.root_origins[..present_len], i, scale);
        }
    }
}

#[cold]
#[inline(never)]
fn build_masked_poses_cold(rt: &RuntimeCore, present_len: usize, scale: f32) -> Vec<MaskedNodePose> {
    let mut acc_off: Vec<[f32; 2]> = Vec::with_capacity(present_len);
    let mut masked_poses: Vec<MaskedNodePose> = Vec::with_capacity(present_len);
    for i in 0..present_len {
        let n = rt.tree.node(i);
        let parent_off = n.parent().and_then(|p| acc_off.get(p).copied()).unwrap_or([0.0, 0.0]);
        let own_off = rt.scene.get(n.id, prop::OFFSET).map_or([0.0, 0.0], |v| [v.x, v.y]);
        let virtual_before = n.parent()
            .filter(|&p| { let pn = rt.tree.node(p); pn.virtual_list() && pn.growth.is_some() })
            .and_then(|p| rt.commit.virtuals.get(rt.tree.node(p).path.as_str()))
            .filter(|v| v.uses_growth_rows())
            .map_or(0.0, |v| v.scene_before() as f32);
        let off = [parent_off[0] + own_off[0], parent_off[1] + own_off[1] - virtual_before];
        acc_off.push(off);
        let (nw, nh) = rt.node_size(n);
        let [ox, oy] = rt.node_origin(i);
        let exact = rune_motion::Rect::new(ox + off[0], oy + off[1], nw, nh);
        let snapped = rune_motion::snap::snap_rect(exact, scale);
        let af = rt.scene.anchor_frac(n.id).unwrap_or(rune_motion::Vec2::new(0.5, 0.5));
        let anchor = rune_motion::Vec2::new(exact.x + af.x * exact.w, exact.y + af.y * exact.h);
        masked_poses.push(MaskedNodePose { exact, snapped, anchor });
    }
    masked_poses
}

impl Drop for MaskedSnapshotGuard<'_> {
    #[cold]
    #[inline(never)]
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
            if let Some(n) = tree.get_node_mut(i) {
                n.geom_flags = geom_flags;
            }
            if let Some(o) = tree.root_origins.get_mut(i) {
                *o = origin;
            }
        }
        for saved in self.saved_text.drain(..) {
            if let Some(n) = tree.get_node_mut(saved.index) {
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
        let present_len = self.commit.memo.present_len.min(self.tree.live_len());
        let drop_path = self.edit.text_drag.drop_caret().map(|c| c.path.as_str());
        let menu_held = self.menu_held_input();
        if self.tree.topo_is_synced() {
            self.tree.walk_present().any(|i| is_masked_snapshot_node(&self.tree, i, drop_path, menu_held))
        } else {
            (0..present_len).any(|i| is_masked_snapshot_node(&self.tree, i, drop_path, menu_held))
        }
    }

    /// Recomputes layout on a cloned Taffy engine with every non-empty unmasked `.secure()` leaf
    /// measured as the constant-length bullet mask (`MULTILINE_SECURE_MASK`), runs one
    /// side-effect-free snapshot paint pass over the masked geometry, and restores all live state.
    #[cold]
    #[inline(never)]
    fn rebuild_masked_snapshot(&mut self) {
        let present_len = self.commit.memo.present_len.min(self.tree.live_len());
        if present_len == 0
            || self.commit.layout.mounted_node_index(self.tree.node(0).id.0) != Some(0)
        {
            return;
        }
        let mut taffy = self.commit.layout.clone();
        let drop_path = self.edit.text_drag.drop_caret().map(|c| c.path.clone());
        let menu_held = self.menu_held_input();
        if !prepare_masked_taffy_cold(self, &mut taffy, present_len, drop_path.as_deref(), menu_held) {
            return;
        }
        let scale = self.env.scale;
        let content_sizing = self.host.content_sizing;
        let room = Size {
            width: if content_sizing.fits_width() { AvailableSpace::MaxContent } else { AvailableSpace::Definite(self.viewport.0) },
            height: if content_sizing.fits_height() { AvailableSpace::MaxContent } else { AvailableSpace::Definite(self.viewport.1) },
        };
        let trailing_sizes = crate::runtime::commit::inline::measure_trailing_children(
            &mut taffy, &self.tree.nodes[..present_len], &self.tree.tables, &mut self.text, scale,
        );
        run_masked_compute_layout_cold(self, &mut taffy, present_len, room, scale, &trailing_sizes);
        wrap_and_refit_masked_taffy_cold(self, &mut taffy, present_len, room, scale, &trailing_sizes);

        let preserved_flights: Vec<UnsupportedPaint> = self.paint.fast.get()
            .and_then(|fast| fast.snapshot.as_deref())
            .map(|rec| rec.diagnostics.iter().filter(|d| d.feature == "text_flight").cloned().collect())
            .unwrap_or_default();

        let mut guard = MaskedSnapshotGuard::enter(self, present_len, taffy);
        apply_masked_geometry_cold(guard.core, present_len);
        relayout_shifted_text_cold(&mut guard, present_len, scale, drop_path.as_deref(), menu_held);
        let masked_poses = build_masked_poses_cold(guard.core, present_len, scale);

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
