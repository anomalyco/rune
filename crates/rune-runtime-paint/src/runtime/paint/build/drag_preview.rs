//! In-app payload drag preview layout, source snapshotting, and raised non-hit-tested painting.
//!
//! Supports all three preview modes through one unified `PreparedDragPreview` representation:
//! 1. Custom `El::drag_preview(|s: &S| -> El)` builder (percent root size resolved against source).
//! 2. `El::drag_preview_label(label)` compact system-styled pill following `pointer + ghost_offset`.
//! 3. Default source-element ghost snapshot at `DEFAULT_DRAG_PREVIEW_OPACITY` (or
//!    `El::drag_preview_opacity`).
//!
//! Previews paint at the end of `RuntimeCore::build()` (after all tree layers and tooltips) without
//! registering pointer/drop/wheel/help hits, invalidating `PaintKeep`, or mutating the live tree.


#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::app_drag::DEFAULT_DRAG_PREVIEW_OPACITY;
use crate::el::{El, el, text as el_text};
use crate::runtime::commit::{flatten, inline, memo_reuse, relayout, text_layout};

#[doc(hidden)] pub mod paint_carry;

/// Default opacity for the built-in `El::drag_preview_label` pill when no explicit
/// `El::drag_preview_opacity` override is configured.
const DEFAULT_LABEL_PREVIEW_OPACITY: f32 = 0.95;

#[doc(hidden)] pub use crate::runtime::paint::state::{AppDragPreviewState, PreparedDragPreview};

/// Resolves a root `Percent` dimension against `source_dim` (when positive), leaving `Auto` and
/// `Length` untouched. Returns `(resolved, was_auto)`.
fn resolve_preview_dim(d: Dimension, source_dim: f32) -> (Dimension, bool) {
    if d.is_auto() { return (d, true); }
    if d.maybe_resolve(None).is_some() { return (d, false); }
    if source_dim > 0.0 && let Some(px) = d.maybe_resolve(Some(source_dim)) {
        return (length(px), false);
    }
    (auto(), true)
}

/// Clones only the visual, layout, and text state of `old` for a standalone preview subtree.
///
/// Snapshot rects already come from `self.paint.drawn` (post-scale), so baked-in positive uniform
/// scales (`NodeCold::static_scale` and uniform positive `VisualRare::affine`) are reset to `1.0`
/// so `paint_preview_nodes` preserves the exact drawn size without double-scaling. Corner and clip
/// radii are scaled by `baked_scale` to match what live paint drew before the scale was stripped;
/// border/outline/stroke widths stay unscaled on `vis` and receive their scale via
/// `NodePaint::baked_stroke_scale` so `pixel_snap::line_width` snaps before scaling, matching live
/// paint.
fn clone_visual_node(
    old: &Node,
    inset: [f32; 4],
    exiting_boxes: &mut HashMap<NodeId, rune_layout::BoxLayout>,
    id: NodeId,
    parent: Option<usize>,
    local: MRect,
    baked_scale: f32,
) -> Node {
    let mut cold = old.cold.clone();
    if let Some(ex) = cold.extra_mut()
        && let Some(c) = ex.cold.get_mut_if_some()
    {
        c.focus = Default::default();
        if c.static_scale > 0.0 {
            c.static_scale = 1.0;
        }
        c.time_scale = 1.0;
        c.scroll = None;
        if let Some(r) = c.rare.get_mut_if_some() {
            // Materialize direct-borrowed input text before dropping `r.input` so standalone preview
            // nodes stay self-contained (zero extra allocation by moving the cloned `edit.text`).
            if let Some(mut inp) = r.input.take()
                && ex.text.as_ref().is_some_and(|tn| tn.spec.is_input_plain_content())
                && let Some(tn) = ex.text.as_mut()
            {
                tn.spec.content = std::mem::take(&mut inp.edit.text).into();
                tn.spec.set_input_plain_content(false);
            }
            r.live.clear();
            r.retired_size_frac = 0;
            (r.looping, r.above, r.above_boundary, r.portal, r.span_y_of, r.resolved_anchor) = (None, None, None, None, None, None);
            (r.sticky, r.growth, r.glide, r.matched, r.matched_motion, r.native_view) = (None, None, None, None, None, None);
            (r.motion_overflow, r.hover_within_overflow, r.lang_overflow) = (None, None, None);
        }
    }
    let mut node_flags = types::NodeFlags::default();
    node_flags.set(types::NodeFlags::INSTANT_CHANGES, true);
    node_flags.set(types::NodeFlags::INSTANT_ENTRANCES, true);
    node_flags.set(types::NodeFlags::DIRECTED, old.directed());
    node_flags.set_pin(old.pin());
    node_flags.set(types::NodeFlags::HIDDEN, old.hidden());
    node_flags.set(types::NodeFlags::INERT, true);
    node_flags.set_flow(old.flow());
    node_flags.set(types::NodeFlags::SELECTION_OFF, true);
    node_flags.set(types::NodeFlags::IN_FLOW, old.in_flow());
    let mut vis = old.vis.clone();
    if vis.uniform_scale_xy() != 1.0
        && let Some(r) = vis.cold.rare_get_mut_if_some()
    {
        r.affine = None;
    }
    if baked_scale > 0.0 && (baked_scale - 1.0).abs() > 1e-5 {
        let radii = vis.radii();
        if radii != [0.0; 4] {
            vis.set_radii(radii.map(|v| v * baked_scale));
        }
        if let Some(c) = vis.cold.get_mut_if_some() {
            if let Some(cr) = &mut c.clip_radius {
                *cr *= baked_scale;
            }
            if let Some(r) = c.rare.get_mut_if_some()
                && let Some(corners) = &mut r.clip_corners
            {
                for v in corners {
                    *v *= baked_scale;
                }
            }
        }
    }
    exiting_boxes.insert(id, rune_layout::BoxLayout { x: local.x, y: local.y, w: local.w, h: local.h, inset });
    Node {
        id, path: old.path.clone(), key: old.key.clone(),
        handlers: Default::default(), cold,
        vis,
        taffy: old.taffy, epoch: old.epoch,
        flags: node_flags, parent_idx: types::ParentIdx::from_option(parent), role_tag: crate::el::RoleTag::GROUP,
        vis_flags: old.vis_flags, layout_flags: old.layout_flags,
        hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
        motion_idx: types::NodeTables::NONE_MOTION,
        geom_flags: types::NodeGeomFlags(types::NodeGeomFlags::EXITING), lang_idx: types::NodeTables::NO_LANG,
    }
}

/// Populates a settled `Scene` for `nodes`, optionally copying live presented values from
/// `live_scene` (when snapshotting a live source subtree, along with per-node baked scales).
fn populate_preview_scene(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    root_opacity_override: Option<f32>,
    live_scene: Option<(&Scene, &[NodeId], &[f32])>,
) -> Scene {
    let mut scene = Scene::new();
    scene.set_reduced_motion(true);
    for (i, n) in nodes.iter().enumerate() {
        let live_id = live_scene.and_then(|(_, ids, _)| ids.get(i).copied());
        let src_scene = live_scene.map(|(s, _, _)| s);
        let baked_scale = live_scene.and_then(|(_, _, scales)| scales.get(i).copied()).unwrap_or(1.0);
        let live_presented = src_scene.zip(live_id).and_then(|(s, id)| s.presented(id));
        let opacity = if i == 0 && let Some(ov) = root_opacity_override { ov } else { live_presented.map_or(n.vis.opacity, |p| p.opacity) };
        let radii = match live_presented {
            Some(p) if baked_scale > 0.0 && (baked_scale - 1.0).abs() > 1e-5 => p.radius.0.map(|v| v * baked_scale),
            Some(p) => p.radius.0,
            None => n.vis.radii(),
        };
        let mut spec = NodeSpec::new(geom.local(nodes, i)).opacity(opacity).radius(Corners(radii)).transition(Transition::none());
        if let Some(p) = n.parent() { spec = spec.parent(nodes[p].id); }
        scene.insert(n.id, spec, Mount::Initial);

        if n.vis.offset != [0.0; 2] && live_scene.is_none() {
            scene.set(n.id, prop::OFFSET, rune_motion::Vec2::new(n.vis.offset[0], n.vis.offset[1]));
        }
        if n.static_scale != 1.0 && live_scene.is_none() { scene.set(n.id, P_SCALE, n.static_scale); }
        let rot = live_presented.map_or(n.vis.rotate, |p| p.transform.rotate);
        if rot != 0.0 { scene.set(n.id, prop::ROTATION, rot); }
        let ry = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_ROTATE_Y)).unwrap_or(n.vis.rotate_y);
        if ry != 0.0 { scene.set(n.id, P_ROTATE_Y, ry); }
        let rx = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_ROTATE_X)).unwrap_or(n.vis.rotate_x);
        if rx != 0.0 { scene.set(n.id, P_ROTATE_X, rx); }
        let blur = live_presented.map_or(n.vis.blur, |p| p.blur);
        if blur != 0.0 { scene.set(n.id, prop::BLUR, blur); }
        let fill = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_FILL)).unwrap_or(n.vis.fill);
        if fill.a > 0.0 { scene.set(n.id, P_FILL, fill); }
        if n.vis.border_width() > 0.0 {
            let border = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_BORDER)).unwrap_or_else(|| n.vis.border());
            scene.set(n.id, P_BORDER, border);
            if let Some(bb) = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_BORDER_BOTTOM)).or(n.vis.border_bottom) {
                scene.set(n.id, P_BORDER_BOTTOM, bb);
            }
        }
        if let Some(tc) = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_TEXT)).or_else(|| paint_tracks::text_color(n)) {
            scene.set(n.id, P_TEXT, tc);
        }
        if n.vis.icon_turn != 0.0 { scene.set(n.id, P_ICON_TURN, n.vis.icon_turn); }
        if let Some(ca) = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_CONIC_ANGLE)) { scene.set(n.id, P_CONIC_ANGLE, ca); }
        if let Some(dp) = src_scene.zip(live_id).and_then(|(s, id)| scene_access::get_custom(s, id, P_DASH_PHASE)) { scene.set(n.id, P_DASH_PHASE, dp); }
        if n.vis.effect.is_some() {
            if let Some((s, id)) = src_scene.zip(live_id) {
                for p in P_EFFECT_DATA {
                    if let Some(v) = scene_access::get_custom(s, id, p) { scene.set(n.id, p, v); }
                }
            } else {
                for b in n.live.iter() {
                    if let crate::live::Property::EffectData(lane) = b.property && let Some(v) = b.peek_f32() {
                        scene.set(n.id, P_EFFECT_DATA[usize::from(lane & 3)], if v.is_finite() { v } else { 0.0 });
                    }
                }
            }
        }
        if !n.vis.cutouts.is_empty() {
            crate::runtime::motion::props::copy_live_cutouts(src_scene.zip(live_id), n, &mut scene);
        }
    }
    let _ = scene.frame();
    scene
}

impl PaintBuildDragPreviewCoreExt for RuntimeCore {

    /// Current pointer position in this window's logical points while inside the viewport and not
    /// left/covered, used both for `ActiveAppDragInfo::pointer` and drag preview placement.
    #[inline]
    fn app_drag_window_pointer(&self) -> Option<(f32, f32)> {
        if self.pointer.left() || self.pointer.app_drag.preview.pointer_left() { return None; }
        self.pointer.pos.filter(|&(x, y)| self.in_viewport(x, y))
    }

    /// True when the last view commit read `Cx::is_app_dragging` or `Cx::active_app_drag` and the
    /// observed drag session or window pointer changed since that commit.
    fn app_drag_view_dirty(&self) -> bool {
        let mask = self.pointer.app_drag.preview.view_read();
        if mask == 0 { return false; }
        let now_id = crate::app_drag::global_id();
        let prev = self.pointer.app_drag.preview.last_committed();
        if now_id != prev.map(|(id, _)| id) { return true; }
        if (mask & cx::APP_DRAG_READ_POINTER) != 0 && now_id.is_some() {
            return self.app_drag_window_pointer().map(|(x, y)| [x, y]) != prev.and_then(|(_, p)| p);
        }
        false
    }

    /// Builds a `PreparedDragPreview` from a custom or label `El`.
    fn build_el_drag_preview(
        &mut self,
        mut el: El,
        source_size: [f32; 2],
        use_grab_offset: bool,
        opacity: f32,
    ) -> PreparedDragPreview {
        let sz = el.style.size();
        let (w_dim, w_auto) = resolve_preview_dim(sz.width, source_size[0]);
        let (h_dim, _) = resolve_preview_dim(sz.height, source_size[1]);
        el.style.set_size(Size { width: w_dim, height: h_dim });
        let _ = crate::input::key_diagnostics::repair(&mut el);

        let scale = self.env.scale;
        let mut taffy = LayoutEngine::new();
        taffy.begin_commit();
        let mut preview_tree = types::TreeState::new();
        let (mut delta, mut undo) = Default::default();
        let (mut path_buf, empty_committed, empty_lists) = (String::new(), HashMap::default(), HashMap::default());
        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            committing: false, committed: &empty_committed, committed_lists: &empty_lists, committed_siblings: None, parked: None, retained: None,
            pending: Vec::new(),
            foreground: self.commit.defaults.foreground, live_clock: Some((&self.frame.live_clock, self.clock)), lands: false, missed_virtual_memo: false, frozen_texts: None, frozen_applied: 0,
            reused_count: 0, scope_parent: None,
        };
        let (root_id, _) = flatten::flatten_with_buf(
            el,
            flatten::Place::root(),
            &mut flatten::FlattenTarget { path_buf: &mut path_buf, taffy: &mut taffy, tree: &mut preview_tree, delta: &mut delta, undo: &mut undo, scale, memo_ctx: &mut memo_ctx },
        );
        taffy.finish_flatten();
        let tables = std::mem::take(&mut preview_tree.tables);
        let mut topo = std::mem::take(&mut preview_tree.topo);
        let mut root_origins = std::mem::take(&mut preview_tree.root_origins);
        let mut local_overrides = std::mem::take(&mut preview_tree.local_overrides);
        let mut nodes = preview_tree.into_dense_nodes();
        if topo.len() != nodes.len() { types::rebuild_topo(&nodes, &mut topo); }

        let mut solve_room = Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent };
        let preview_root = (!nodes.is_empty()).then_some(0);
        let trailing = inline::measure_trailing_children(&mut taffy, &nodes, &topo, preview_root, &tables, &mut self.text, scale);
        text_layout::compute_layout_with_trailing(&mut taffy, root_id, solve_room, &nodes, &tables, &mut self.text, scale, &trailing);
        if w_auto && self.viewport.0 > 0.0 && taffy.box_layout(root_id).size().width > self.viewport.0 {
            solve_room.width = AvailableSpace::Definite(self.viewport.0);
            text_layout::compute_layout_with_trailing(&mut taffy, root_id, solve_room, &nodes, &tables, &mut self.text, scale, &trailing);
        }
        for _ in 0..3 {
            if !inline::measure_auto_line_widgets_mut(&mut taffy, &mut nodes, &topo, preview_root, &tables, &mut self.text, scale, &trailing, None) { break; }
            text_layout::compute_layout_with_trailing(&mut taffy, root_id, solve_room, &nodes, &tables, &mut self.text, scale, &trailing);
        }

        root_origins.resize(nodes.len(), [0.0; 2]);
        let mut node_index = NodeIndex::default();
        node_index.rebuild(nodes.len());
        for i in 0..nodes.len() {
            node_index.insert(nodes[i].id, i);
            let mut l = taffy.box_layout(nodes[i].taffy);
            let rtl_parent = nodes[i].parent().is_some_and(|p| nodes[p].flow() == crate::el::Flow::Rtl && nodes[i].pin() == crate::el::Pin::Flowing);
            let root_shifted = i == 0 && (l.x.to_bits() != 0 || l.y.to_bits() != 0);
            if i == 0 { l.x = 0.0; l.y = 0.0; }
            if rtl_parent && let Some(p) = nodes[i].parent() {
                let pw = types::NodeGeom::with_overrides(&taffy, &local_overrides).w(&nodes[p]);
                l.x = pw - l.x - l.w;
            }
            if root_shifted {
                types::set_local_override(&mut local_overrides, &mut nodes[i], MRect::new(0.0, 0.0, l.w, l.h));
            } else {
                types::set_placed_geom(&mut local_overrides, &mut nodes[i], rtl_parent);
            }
            let [px, py] = nodes[i].parent().map_or([0.0, 0.0], |p| root_origins[p]);
            root_origins[i] = [px + l.x, py + l.y];
            nodes[i].set_inert(true);
            nodes[i].set_selection_off(true);
        }
        for i in 0..nodes.len() {
            if nodes[i].text().is_none() { continue; }
            let geom = types::NodeGeom::with_overrides(&taffy, &local_overrides);
            let ins = geom.inset(&nodes[i]);
            let w = (geom.w(&nodes[i]) - ins[0] - ins[2]).max(0.0);
            relayout::lay_out_text(&mut self.text, &mut nodes[i], &tables, geom, w, scale);
            if nodes[i].text().is_some_and(|t| {
                !t.cold.inline_boxes.is_empty() || t.cold.trailing_last_line.is_some() || t.cold.ellipsis_el.is_some() || !t.cold.line_widgets.is_empty()
            }) {
                inline::place_inline_children(&mut taffy, &mut self.text, &mut nodes, &topo, &tables, &mut local_overrides, &mut root_origins, i, scale);
            }
        }

        let g = types::NodeGeom::with_overrides(&taffy, &local_overrides).with_origins(&root_origins);
        let size = if nodes.is_empty() { [0.0, 0.0] } else { let r = g.target(&nodes, 0); [(r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0)] };
        let scene = populate_preview_scene(&nodes, g, None, None);
        PreparedDragPreview { nodes, tables, layout: taffy, root_origins, local_overrides, exiting_boxes: HashMap::default(), node_index, scene, baked_stroke_scales: Vec::new(), size, scale, use_grab_offset, opacity: opacity.clamp(0.0, 1.0) }
    }

    /// Builds a compact system-styled pill `PreparedDragPreview` for `El::drag_preview_label`.
    #[cfg(any(test, feature = "test-helpers"))]
    fn label_drag_preview_fill(&mut self, label: &str) -> Color {
        self.build_label_drag_preview(label, None).nodes[0].vis.fill
    }

    fn build_label_drag_preview(&mut self, label: &str, opacity: Option<f32>) -> PreparedDragPreview {
        let dark = self.surface_dark();
        let look = super::super::HelpLook::system(dark);
        let border_color = look.ring.map_or(Color::TRANSPARENT, |(_, c)| c);
        let shadow_alpha = if dark { 0.36 } else { 0.16 };
        let pill = el()
            .fill(look.fill)
            .radius(6.0)
            .border(1.0, border_color)
            .shadow(4.0, 12.0, Color::BLACK.alpha(shadow_alpha))
            .px(10.0)
            .py(5.0)
            .child(el_text(label).color(look.ink).font(crate::TextStyle::new(13.0, 500.0).lh(18.0)));
        self.build_el_drag_preview(pill, [0.0, 0.0], false, opacity.unwrap_or(DEFAULT_LABEL_PREVIEW_OPACITY))
    }

    /// Snapshots the live source subtree at `root_idx` into a `PreparedDragPreview` so the ghost
    /// keeps rendering cleanly even if the source row dims, scrolls out, or crosses windows.
    fn snapshot_source_drag_preview(&self, root_idx: usize, opacity: Option<f32>) -> Option<PreparedDragPreview> {
        let live_order: Vec<usize> = subtree::collect_subtree_order_tree(&self.tree, &self.paint.layer_paint_order, root_idx)
            .into_iter()
            .filter(|&i| !self.subtree_exiting(i))
            .collect();
        if live_order.is_empty() { return None; }
        let root_rect = self.source_drag_rect(root_idx)?;
        if root_rect[2] <= 0.0 && root_rect[3] <= 0.0 { return None; }

        let mut old_to_new: HashMap<usize, usize> = HashMap::default();
        let mut nodes: Vec<Node> = Vec::with_capacity(live_order.len());
        let mut root_origins: Vec<[f32; 2]> = Vec::with_capacity(live_order.len());
        let mut old_ids = Vec::with_capacity(live_order.len());
        let mut baked_scales = Vec::with_capacity(live_order.len());
        let mut baked_stroke_scales = Vec::new();
        let mut node_index = NodeIndex::default();
        node_index.rebuild(live_order.len());

        let tables = types::NodeTables::default();
        let mut exiting_boxes = HashMap::default();
        for (new_idx, &old_idx) in live_order.iter().enumerate() {
            let old = self.tree.node(old_idx);
            let new_parent = if new_idx == 0 { None } else { old.parent().and_then(|p| old_to_new.get(&p).copied()) };
            let drawn = self
                .paint
                .drawn
                .get(old_idx)
                .copied()
                .filter(|d| d[2] > 0.0 || d[3] > 0.0)
                .map(|d| self.spatial_offset_xywh(old_idx, d));
            let rect = drawn.unwrap_or_else(|| {
                let ot = self.node_target(old_idx);
                [ot[0], ot[1], (ot[2] - ot[0]).max(0.0), (ot[3] - ot[1]).max(0.0)]
            });
            let baked_scale = drawn
                .map(|_| self.paint.drawn_scale_at(old_idx))
                .filter(|&sc| sc.is_finite() && sc > 0.0)
                .unwrap_or(1.0);
            let non_scaling_strokes = self.paint.inh_scratch.get(old_idx).map_or_else(
                || old.vis.resolve_screen_units(crate::el::ScreenScale::NONE).non_scaling_strokes,
                |inh| self.paint.inh_cold_of(inh).screen_units.non_scaling_strokes,
            );
            let baked_stroke_scale = if non_scaling_strokes { 1.0 } else { baked_scale };
            if (baked_stroke_scale - 1.0).abs() > 1e-5 {
                if baked_stroke_scales.is_empty() {
                    baked_stroke_scales.resize(live_order.len(), 1.0);
                }
                baked_stroke_scales[new_idx] = baked_stroke_scale;
            }
            let (rx, ry) = (rect[0] - root_rect[0], rect[1] - root_rect[1]);
            let [px, py] = new_parent.map_or([0.0, 0.0], |p| root_origins[p]);
            let local = MRect::new(rx - px, ry - py, rect[2], rect[3]);
            let id = NodeId(new_idx as u64 + 1);
            old_to_new.insert(old_idx, new_idx);
            node_index.insert(id, new_idx);
            old_ids.push(old.id);
            baked_scales.push(baked_scale);
            let old_inset = self.node_inset(old);
            nodes.push(clone_visual_node(old, old_inset, &mut exiting_boxes, id, new_parent, local, baked_scale));
            root_origins.push([rx, ry]);
        }

        let layout = LayoutEngine::with_capacity(0);
        let local_overrides = HashMap::default();
        let scene = populate_preview_scene(&nodes, types::NodeGeom::curr(&layout, &local_overrides, &exiting_boxes, &[], &root_origins), Some(1.0), Some((&self.scene, &old_ids, &baked_scales)));
        Some(PreparedDragPreview {
            nodes, tables, layout, root_origins, local_overrides, exiting_boxes, node_index, scene, baked_stroke_scales,
            size: [root_rect[2], root_rect[3]],
            scale: self.env.scale,
            use_grab_offset: true,
            opacity: opacity.unwrap_or(DEFAULT_DRAG_PREVIEW_OPACITY).clamp(0.0, 1.0),
        })
    }


    /// Computes grab offset, source size, and initial `PreparedDragPreview` when a drag starts.
    fn init_app_drag_preview(
        &mut self,
        node_idx: usize,
        origin: (f32, f32),
        spec: &crate::app_drag::AppDragSourceSpec,
    ) -> ([f32; 2], [f32; 2], std::rc::Rc<std::cell::RefCell<Option<PreparedDragPreview>>>) {
        self.pointer.app_drag.preview.set_pointer_left(false);
        let rect = self.pointer.app_drag.preview.take_armed_rect().or_else(|| self.source_drag_rect(node_idx));
        let (grab_offset, source_size) = match rect {
            Some(r) if r[2] > 0.0 || r[3] > 0.0 => ([origin.0 - r[0], origin.1 - r[1]], [r[2], r[3]]),
            _ => ([0.0, 0.0], [0.0, 0.0]),
        };
        let prepared = if spec.preview_el.is_some() {
            self.pointer.app_drag.preview.set_builder(spec.preview_el.clone());
            None
        } else {
            self.pointer.app_drag.preview.set_builder(None);
            if let Some(label) = spec.preview.text() {
                Some(self.build_label_drag_preview(label, spec.preview.preview_opacity()))
            } else {
                self.snapshot_source_drag_preview(node_idx, spec.preview.preview_opacity())
            }
        };
        (grab_offset, source_size, std::rc::Rc::new(std::cell::RefCell::new(prepared)))
    }

    /// Builds or refreshes the custom `El::drag_preview` element after actions and commits run
    /// (so state mutations in `on_payload_drag_start` / `on_payload_hover` are reflected immediately
    /// while plain pointer-move frames pay zero rebuild cost).
    fn sync_app_drag_preview(&mut self, app: &dyn ViewDriver, committed: bool) {
        if !self.pointer.app_drag.owns_active() { return; }
        let Some(builder) = self.pointer.app_drag.preview.take_builder_if_due(committed) else { return };
        let Some(active) = crate::app_drag::peek_global() else { return };
        let el = {
            let _blend = crate::theme::scope(self.paint.srgb_blend);
            crate::text::lend(&mut self.text, || builder(app.states_ref()))
        };
        let opacity = active.preview.preview_opacity().unwrap_or(1.0);
        let prepared = self.build_el_drag_preview(el, active.source_size, true, opacity);
        *active.prepared.borrow_mut() = Some(prepared);
    }

    /// Paints the active in-app drag preview above the entire tree at the current pointer
    /// position, without registering hits or touching `PaintKeep`.
    #[cold]
    #[inline(never)]
    fn paint_app_drag_preview(&mut self) {
        let Some(active) = crate::app_drag::peek_global() else { self.pointer.app_drag.preview.clear_drawn(); return; };
        let Some((px, py)) = self.app_drag_window_pointer() else { self.pointer.app_drag.preview.clear_drawn(); return; };
        let mut slot = active.prepared.borrow_mut();
        let Some(prepared) = slot.as_mut() else { self.pointer.app_drag.preview.clear_drawn(); return; };
        if prepared.opacity <= 0.001 || (prepared.size[0] <= 0.0 && prepared.size[1] <= 0.0) || prepared.nodes.is_empty() {
            self.pointer.app_drag.preview.clear_drawn();
            return;
        }

        let s = self.env.scale;
        // Cross-window Retina <-> non-Retina drags: re-shape preview text at this window's scale.
        if (prepared.scale - s).abs() > 1e-4 {
            let geom = types::NodeGeom::curr(&prepared.layout, &prepared.local_overrides, &prepared.exiting_boxes, &[], &prepared.root_origins);
            for n in &mut prepared.nodes {
                if n.text().is_some() {
                    let ins = geom.inset(n);
                    let w = (geom.w(n) - ins[0] - ins[2]).max(0.0);
                    relayout::lay_out_text(&mut self.text, n, &prepared.tables, geom, w, s);
                }
            }
            prepared.scale = s;
        }

        let [gx, gy] = active.preview.offset();
        let [raw_ox, raw_oy] = if prepared.use_grab_offset {
            [px - active.grab_offset[0].clamp(0.0, prepared.size[0]) + gx,
             py - active.grab_offset[1].clamp(0.0, prepared.size[1]) + gy]
        } else {
            [px + gx, py + gy]
        };
        let (ox, oy) = (grid(raw_ox, s), grid(raw_oy, s));
        self.pointer.app_drag.preview.set_drawn(active.id, [ox, oy, prepared.size[0], prepared.size[1]]);
        self.paint_prepared_drag_preview(prepared, [ox, oy], s);
    }

    /// Swaps in `prepared`'s standalone tree & scene, paints it translated to `origin` into
    /// `self.instances`, and restores the live window state untouched.
    fn paint_prepared_drag_preview(&mut self, prepared: &mut PreparedDragPreview, origin: [f32; 2], s: f32) {
        let n_nodes = prepared.nodes.len();
        let root_inh = self.root_inh();
        let saved = self.tree.swap_in_dense_preview(&mut prepared.nodes);
        let saved_tables = std::mem::replace(&mut self.tree.tables, std::mem::take(&mut prepared.tables));
        let saved_layout = std::mem::replace(&mut self.commit.layout, std::mem::replace(&mut prepared.layout, LayoutEngine::with_capacity(0)));
        let saved_origins = std::mem::replace(&mut self.tree.root_origins, std::mem::take(&mut prepared.root_origins));
        let saved_overrides = std::mem::replace(&mut self.tree.local_overrides, std::mem::take(&mut prepared.local_overrides));
        let saved_exiting = std::mem::replace(&mut self.tree.exiting_boxes, std::mem::take(&mut prepared.exiting_boxes));
        let saved_hidden = std::mem::take(&mut self.tree.hidden_boxes);
        let saved_index = std::mem::replace(&mut self.tree.node_index, std::mem::take(&mut prepared.node_index));
        let saved_scene = std::mem::replace(&mut self.scene, std::mem::take(&mut prepared.scene));
        let saved_has_sticky = std::mem::replace(&mut self.tree.has_sticky, false);
        let saved_has_dissolve = std::mem::replace(&mut self.tree.has_dissolve, false);
        let saved_inh = std::mem::replace(&mut self.paint.inh_scratch, vec![root_inh; n_nodes]);
        let saved_drawn = std::mem::replace(&mut self.paint.drawn, vec![[0.0; 4]; n_nodes]);
        let saved_drawn_scale = std::mem::take(&mut self.paint.drawn_scale);
        let mut preview_seen = paint_state::BitVec::new();
        preview_seen.clear_and_resize(n_nodes);
        let saved_seen = std::mem::replace(&mut self.paint.seen, preview_seen);
        let saved_row_dy = std::mem::take(&mut self.paint.row_dy);
        let saved_row_h = std::mem::take(&mut self.paint.row_h);
        let saved_row_mask = std::mem::take(&mut self.paint.row_mask);
        let saved_row_phase_pt = std::mem::take(&mut self.paint.row_phase_pt);
        let saved_row_after_phase_pt = std::mem::take(&mut self.paint.row_after_phase_pt);
        let saved_row_dy_exact = std::mem::take(&mut self.paint.row_dy_exact);
        let saved_growth_dirty = std::mem::take(&mut self.paint.growth_dirty_nodes);
        let saved_growth_dirty_overflow = std::mem::take(&mut self.paint.growth_dirty_overflow);

        let (outer_start, outer_surfaces, wrap_layer) = (self.instances.len(), self.surfaces.len(), prepared.opacity < 1.0);
        if wrap_layer {
            let bounds = [origin[0] * s, origin[1] * s, (prepared.size[0] * s).max(1.0), (prepared.size[1] * s).max(1.0)];
            self.instances.push(Instance::begin_layer(
                bounds, NO_CLIP, crate::render::LayerSpec { opacity: prepared.opacity, ..Default::default() },
            ));
        }

        // Emissive outputs and per-node scratch are restored when the guard drops at the end of this
        // statement, so a preview with material content can't leak draws into the live window frame.
        // The preview's layers stay in `instances`, so its element shaders, shader-clock wake, icon
        // aprons and compositor markers stay paired with them.
        let off_mode = if self.paint.passive_shape_mode == crate::el::PassiveShapeMode::Hold {
            crate::el::PassiveShapeMode::Hold
        } else {
            crate::el::PassiveShapeMode::Peek
        };
        let drawn_occluders = RuntimeCore::with_passive_shape_mode_in(self, |rt| rt, off_mode, |rt| {
            let mut carry = rt.carry_paint(true);
            carry.paint_preview_nodes(origin, s, &prepared.baked_stroke_scales);
            carry.collect_preview_occluders(prepared.opacity)
        });

        if wrap_layer {
            let before = self.instances.len();
            crate::render::end_layer(&mut self.instances, &mut self.surfaces, &mut self.marks, outer_start, outer_surfaces);
            if let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(outer_start); }
            if self.instances.len() < before {
                self.paint.shift_selection_rect_indices_signed(outer_start + 1, -1);
                crate::runtime::paint::slots::shift_effect_backdrops_folded(&mut self.paint.effect_backdrops, outer_start);
                crate::runtime::paint::slots::shift_backdrop_filters_folded(&mut self.paint.backdrop_filters, &self.instances, outer_start);
            }
        }

        (self.paint.row_mask, self.paint.row_h, self.paint.row_dy) = (saved_row_mask, saved_row_h, saved_row_dy);
        (self.paint.row_phase_pt, self.paint.row_after_phase_pt, self.paint.row_dy_exact) =
            (saved_row_phase_pt, saved_row_after_phase_pt, saved_row_dy_exact);
        self.paint.growth_dirty_nodes = saved_growth_dirty;
        self.paint.growth_dirty_overflow = saved_growth_dirty_overflow;
        (self.paint.seen, self.paint.drawn_scale, self.paint.drawn) = (saved_seen, saved_drawn_scale, saved_drawn);
        self.paint.inh_scratch = saved_inh;
        (self.tree.has_dissolve, self.tree.has_sticky) = (saved_has_dissolve, saved_has_sticky);
        prepared.scene = std::mem::replace(&mut self.scene, saved_scene);
        prepared.node_index = std::mem::replace(&mut self.tree.node_index, saved_index);
        self.tree.hidden_boxes = saved_hidden;
        prepared.exiting_boxes = std::mem::replace(&mut self.tree.exiting_boxes, saved_exiting);
        prepared.local_overrides = std::mem::replace(&mut self.tree.local_overrides, saved_overrides);
        prepared.root_origins = std::mem::replace(&mut self.tree.root_origins, saved_origins);
        prepared.layout = std::mem::replace(&mut self.commit.layout, saved_layout);
        prepared.tables = std::mem::replace(&mut self.tree.tables, saved_tables);
        self.tree.restore_after_dense_preview(&mut prepared.nodes, saved);
        self.pointer.app_drag.preview.set_drawn_occluders(drawn_occluders);
    }

    fn paint_preview_nodes(&mut self, origin: [f32; 2], s: f32, baked_stroke_scales: &[f32]) {
        let _blend = crate::theme::scope(self.paint.srgb_blend);
        let snap_px = |v: f32| grid(v, s) * s;
        #[cfg(feature = "media")]
        let video_clock = crate::native_surface::Clock::Virtual(self.clock);
        #[cfg(not(feature = "media"))]
        let video_clock = super::finish::VideoClock;
        let (n_nodes, now, blur_allowed) = (self.tree.slot_cap(), self.t, self.host.blur_allowed());
        let (mut video_signature, mut glyph_count) = (0u64, 0usize);
        let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let (mut layers, mut active_cache): (Vec<(usize, usize, usize)>, Option<ActiveCache>) = (Vec::new(), None);

        for i in 0..n_nodes {
            let (is_root, node_id, node_parent) = (i == 0, self.tree.node(i).id, self.tree.node(i).parent());
            if !is_root { self.close_layers(Some(node_parent), &mut layers, &mut active_cache, &mut glyph_count); }
            let Some(mut p) = self.scene_presented_at(i, node_id) else { continue };
            if !blur_allowed { p.blur = 0.0; }
            let mut pinh = if is_root {
                let mut h = self.root_inh();
                (h.dx, h.dy, h.clip_id) = (origin[0], origin[1], inh::CLIP_DEFAULT);
                h
            } else {
                node_parent.map_or_else(|| self.root_inh(), |pr| self.paint.inh_scratch[pr])
            };
            let parent_cold = pinh.cold;
            let parent_clip_id = pinh.clip_id;
            if pinh.anchor_hidden() || super::super::super::commit::inline::is_elided_inline_child_tree(&self.tree, self.tree.geom(&self.commit.layout), i) {
                pinh.set_anchor_hidden(true);
                self.paint.inh_scratch[i] = pinh;
                continue;
            }
            let mut pinh_clips = if is_root { (NO_CLIP, NO_CLIP) } else { self.paint.inh_clips_of(&pinh) };
            let mut pcold = *self.paint.inh_cold_of(&pinh);
            let n = self.tree.node(i);
            let own = p.opacity;
            let effective_opacity = (own * pinh.opacity).clamp(0.0, 1.0);
            let next = (i + 1 < n_nodes).then_some(i + 1);
            let paint_own = own * n.vis.layer_opacity;
            let size_frac = pose::size_frac(&self.scene, n);
            let shape_size = [p.rect.w.max(0.0) * size_frac[0].unwrap_or(1.0), p.rect.h.max(0.0) * size_frac[1].unwrap_or(1.0)];
            let mut isolate = effective_opacity > 0.001
                && (p.blur > 0.0
                    || (paint_own > 0.001 && paint_own < 1.0
                        && (next.is_some_and(|j| self.tree.node(j).parent() == Some(i))
                            || n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode).is_some_and(|sh| sh.overlaps())
                            || (n.vis.layer_opacity < 1.0 && own_paints(n) + usize::from(n.vis.shadows.is_empty() && self.motion.has_retreating_shadows(n.id)) >= 2))));
            let (mut clip, mut fade, mut fade_origin, mut rounded) =
                (pinh_clips.1, pcold.paint_fade, pcold.paint_fade_origin, pcold.rounded);

            let pmod = *self.paint.inh_mod_of(&pinh);
            let screen_units = n.vis.resolve_screen_units(pcold.screen_units);
            let (screen_fit, own_sc, sc, _) = pose::resolve_screen_scale(
                n, screen_units, false, pmod.scale, p.transform.scale.x * n.static_scale * n.vis.uniform_scale_xy(), ScaleMotion::Still, ScaleMotion::Still,
            );
            let pivot = match n.vis.origin {
                Some([ox, oy]) => [p.rect.x + ox * p.rect.w, p.rect.y + oy * p.rect.h],
                None => [p.anchor.x, p.anchor.y],
            };
            let centre = [pivot[0] + pinh.dx, pivot[1] + pinh.dy];
            let centre_to = [
                pcold.anchor_to[0] + (centre[0] - pcold.anchor[0]) * pmod.scale,
                pcold.anchor_to[1] + (centre[1] - pcold.anchor[1]) * pmod.scale,
            ];
            let (anchor, anchor_to) = if screen_fit == pose::ScreenFit::Box {
                pose::rebase_screen_box(&mut self.paint.inh_mods, &mut pinh, &mut pcold, centre, centre_to, sc, 1.0)
            } else if (own_sc - 1.0).abs() > 1e-5 { (centre, centre_to) } else { (pcold.anchor, pcold.anchor_to) };
            let blur = pcold.blur + p.blur * sc;
            let text_bleed = n.text_spec().map_or(0.0, TextSpec::paint_bleed_pt);
            let shadow_margin = self.shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, sc * s);
            let filter_margin = blur * s * 3.0 + shadow_margin + (n.vis.effect.map_or(0.0, |e| e.bleed) + text_bleed) * sc * s;

            let mut raw_edges = p.rect.edges();
            (raw_edges[0], raw_edges[2], raw_edges[1], raw_edges[3]) =
                (raw_edges[0] + pinh.dx, raw_edges[2] + pinh.dx, raw_edges[1] + pinh.dy, raw_edges[3] + pinh.dy);
            raw_edges = pose::apply_size_frac(raw_edges, n.vis.origin, size_frac);
            let rect_pt = if (sc - 1.0).abs() > 1e-5 || anchor != anchor_to {
                [
                    anchor_to[0] + (raw_edges[0] - anchor[0]) * sc, anchor_to[1] + (raw_edges[1] - anchor[1]) * sc,
                    anchor_to[0] + (raw_edges[2] - anchor[0]) * sc, anchor_to[1] + (raw_edges[3] - anchor[1]) * sc,
                ]
            } else { raw_edges };
            let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
            let r_exact = if snap_disabled { rect_pt.map(|v| v * s) } else { rect_pt.map(snap_px) };
            let (own_rotate_x, own_rotate_y) = (presented_rotate_x(&self.scene, n), presented_rotate_y(&self.scene, n));
            let can_snap = !snap_disabled && p.transform.rotate == 0.0 && own_rotate_x == 0.0 && own_rotate_y == 0.0 && !n.vis.has_transform_3d() && !n.vis.has_layer_affine();
            let unscaled = (sc - 1.0).abs() <= 1e-5 && anchor == anchor_to;
            let mut r = if can_snap && unscaled { r_exact.map(f32::round) } else { r_exact };
            let hairline_alpha = if n.vis.cold.get().is_some_and(|c| c.hairline) {
                let (hr, a) = pixel_snap::hairline(r, r_exact);
                r = hr;
                a
            } else { 1.0 };
            let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));

            let turn_pivot = pose::turn_pivot(None, n.vis.origin, rect_pt, centre_to, s);
            let size_px = [((rect_pt[2] - rect_pt[0]) * s).max(0.0), ((rect_pt[3] - rect_pt[1]) * s).max(0.0)];
            let own_turn = resolve_own_turn(p.transform.rotate, own_rotate_x, own_rotate_y, &n.vis, None, turn_pivot, size_px, sc * s);
            let (node_turn, turn_index) = if pmod.turn == 0 && own_turn.is_none() {
                (None, 0)
            } else {
                let mut outer_clip = intersect(pinh_clips.0, clip);
                if let Some((mask, _)) = rounded { outer_clip = intersect(outer_clip, mask); }
                compose_turn(&mut self.paint.turn_scratch, pmod.turn, own_turn, ([r[0], r[1], w, h], outer_clip))
            };
            let mut screen_r = [r[0], r[1], r[2].max(r[0]), r[3].max(r[1])];
            if let Some(t) = node_turn { screen_r = t.bbox(screen_r); }
            let mut turned_layer_idx = None;
            if let Some(lt) = own_turn {
                if !node_turn.is_some_and(Turn::is_singular) {
                    turned_layer_idx = Some(open_turned_layer(
                        &mut self.instances, &mut layers, (i, self.surfaces.len()), [r[0], r[1], w, h],
                        lt, (&mut clip, &mut fade, &mut fade_origin, &mut rounded),
                    ));
                } else {
                    (clip, fade, fade_origin, rounded) = (NO_CLIP, [0.0; 4], NO_CLIP, None);
                }
                pinh_clips.0 = NO_CLIP;
            }
            self.paint.drawn[i] = [screen_r[0] / s, screen_r[1] / s, (screen_r[2] - screen_r[0]) / s, (screen_r[3] - screen_r[1]) / s];
            self.paint.set_drawn_scale(i, sc, self.tree.slot_cap());
            let radii = p.radius.0.map(|v| v * sc * s);
            let m = filter_margin + 2.0;
            let visible = !node_turn.is_some_and(Turn::is_singular) && clip[2] > clip[0] && clip[3] > clip[1]
                && screen_r[2] >= clip[0].max(vp[0]) - m && screen_r[0] <= clip[2].min(vp[2]) + m
                && screen_r[3] >= clip[1].max(vp[1]) - m && screen_r[1] <= clip[3].min(vp[3]) + m;
            self.paint.seen.set(i, visible);

            let layers::LayerScope {
                o, skip_paint, in_cache, blur_hole, effect_emitted, glyphs_clear, hit_clip,
                mut hit_fade, mut hit_origin, primitive_start, surface_start, own_round, layer_round, ring_clip, ..
            } = self.open_node_layers(layers::NodeLayers {
                i, s, now, p: &p, pinh: &pinh, pinh_clips, pcold_buf: Some(&pcold), r, r_exact, radii, w, h, sc,
                scale_target: None, m, base_own: 1.0, base_opacity: effective_opacity, effective_opacity, paint_own, loop_value: None, loop_vis: false, hairline_alpha, mark: 0, visible,
                dissolve: false, additive_parent: false, is_flight: false, allow_cache: false, own_turn, gpu_presence_k: None, turned_layer_idx,
                node_turn: node_turn.as_ref(), next, scale_motion: ScaleMotion::Still, vp,
                paint_state_hash: 0, glyph_count, clip: &mut clip, fade: &mut fade,
                fade_origin: &mut fade_origin, rounded: &mut rounded, isolate: &mut isolate,
                mixed_mask_fade: None, layers: &mut layers, active_cache: &mut active_cache,
            });

            let first_instance = self.instances.len();
            let painted = !skip_paint && effective_opacity > 0.001 && o > 0.001 && visible;
            let (faded_slot, text_start, border_inset) = if painted {
                primitives::paint_node_box_with(self, primitives::NodePaint {
                    i, s, now, pinh: &pinh, pinh_clip: pinh_clips.0, pcold_buf: Some(&pcold), r, r_exact, raw_edges,
                    shape: (can_snap, [rect_pt[0], rect_pt[1]], shape_size), radii, w, h, sc, scale_ratio: 1.0,
                    baked_stroke_scale: baked_stroke_scales.get(i).copied().unwrap_or(1.0),
                    o: o * hairline_alpha, base_own: 1.0, hairline_alpha, effective_opacity, base_opacity: effective_opacity,
                    draw: p.draw, m, clip, ring_clip, hit_clip, fade, fade_origin, rounded, vp, pressed: 0.0, press_to: None,
                    loop_value: None, blur_hole, effect_emitted, cover: None,
                    scale_motion: ScaleMotion::Still, scale_lands_at_one: false, snap_rest: None, next, default_ring: None,
                    primitive_start, mark: 0, isolate, in_cache, skip_paint, in_open_layer: true, loop_vis: false,
                    gliding: false, pos_gliding: false, unscaled, un_snapped_offset: self.tree.node(i).vis.offset != [0.0; 2] && !(unscaled && self.tree.node(i).vis.cold.get().is_some_and(|c| c.no_offset_snap)),
                    turn_index, direct_shape_turn: None, caret: None, video_clock,
                    sel_ranges: &[], mark_ranges: &[],
                    video_signature: &mut video_signature, glyph_count: &mut glyph_count,
                }, crate::runtime::paint::content::SelRanges::Sorted(crate::runtime::selectable::SortedSelectionRanges::EMPTY))
            } else { (None, None, [0.0; 4]) };
            let (eff_brightness, smart_invert_exempt, eff_color_matrix) = self.node_eff_color_filters(i, &pcold);
            let eff_font_smoothing = self.tree.node(i).vis.cold.rare_extra_get().and_then(|e| e.font_smoothing).or(pcold.font_smoothing);
            if first_instance < self.instances.len() && let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(first_instance); }
            if (eff_brightness - 1.0).abs() > 1e-6 { blend::apply_instances_brightness(&mut self.instances[first_instance..], eff_brightness, self.paint.srgb_blend); }
            if let Some(matrix) = eff_color_matrix { blend::apply_instances_color_matrix(&mut self.instances[first_instance..], matrix, self.paint.srgb_blend); }
            let packed_fade = crate::render::pack_fade(fade, fade_origin, clip);
            for inst in &mut self.instances[first_instance..] { inst.fade = if inst.clip == clip { packed_fade } else { crate::render::pack_fade(fade, fade_origin, inst.clip) }; }
            self.clip_text_instances(i, text_start, (r, r_exact), sc, clip, fade, fade_origin);
            paint_content::clip::apply_node_rounded_clip(&mut self.instances[primitive_start..], &mut self.surfaces[surface_start..], clip, rounded, layer_round, glyphs_clear, text_start.and_then(|ts| ts.checked_sub(primitive_start)));
            if let Some(at) = faded_slot { for inst in &mut self.instances[at..at + 2] { inst.fade = [0; 4]; } }
            if let Some(matrix) = eff_color_matrix && self.tree.node(i).vis.pixels.is_some() { self.wrap_untinted_image_color_matrix_cold(i, first_instance, text_start, matrix, smart_invert_exempt); }
            border_paint::apply_border_child_clip(r, own_round, border_inset, &mut clip, &mut rounded);
            if self.tree.node(i).vis.clip.is_some() { clip = self.tree.node(i).clip_axes().unwrap_or(crate::el::ClipAxes::Both).intersect(clip, r); }
            let full_clip = intersect(hit_clip, clip);
            inherit_fade(&mut hit_fade, &mut hit_origin, full_clip, fade_origin, fade);
            let mut next_cold = pcold;
            (next_cold.fade, next_cold.fade_origin, next_cold.paint_fade, next_cold.paint_fade_origin) = (hit_fade, hit_origin, fade, fade_origin);
            (next_cold.rounded, next_cold.anchor, next_cold.anchor_to, next_cold.blur, next_cold.screen_units, next_cold.brightness, next_cold.color_matrix, next_cold.smart_invert_exempt) = (rounded, anchor, anchor_to, blur, screen_units, eff_brightness, eff_color_matrix, smart_invert_exempt);
            next_cold.font_smoothing = eff_font_smoothing;
            let clip_id = self.paint.store_inh_clips(if is_root { inh::CLIP_DEFAULT } else { parent_clip_id }, full_clip, clip, &mut next_cold);
            let cold_idx = self.paint.store_inh_cold(if is_root { 0 } else { parent_cold }, next_cold);
            let mod_id = self.paint.store_inh_mod(if is_root { 0 } else { pinh.mod_id }, inh::InhMod { paint_opacity: o, hit_opacity: 0.0, scale: sc, group: 0.0, mark: 0, turn: turn_index });
            self.paint.inh_scratch[i] = Inh {
                opacity: effective_opacity, dx: pinh.dx, dy: pinh.dy, rigid: pinh.rigid,
                cold: cold_idx, mod_id, clip_id, scale_motion: ScaleMotion::Still,
                flags: Inh::pack_flags(false, false, false, skip_paint, false, snap_disabled || turn_index != 0, false, false),
            };
        }

        self.close_layers(None, &mut layers, &mut active_cache, &mut glyph_count);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildDragPreviewCoreExt {
    fn app_drag_window_pointer(&self) -> Option<(f32, f32)>;
    fn app_drag_view_dirty(&self) -> bool;
    fn build_el_drag_preview(&mut self, el: El, source_size: [f32; 2], use_grab_offset: bool, opacity: f32) -> PreparedDragPreview;
    #[cfg(any(test, feature = "test-helpers"))]
    fn label_drag_preview_fill(&mut self, label: &str) -> Color;
    fn build_label_drag_preview(&mut self, label: &str, opacity: Option<f32>) -> PreparedDragPreview;
    fn snapshot_source_drag_preview(&self, root_idx: usize, opacity: Option<f32>) -> Option<PreparedDragPreview>;
    fn init_app_drag_preview(&mut self, node_idx: usize, origin: (f32, f32), spec: &crate::app_drag::AppDragSourceSpec) -> ([f32; 2], [f32; 2], std::rc::Rc<std::cell::RefCell<Option<PreparedDragPreview>>>);
    fn sync_app_drag_preview(&mut self, app: &dyn ViewDriver, committed: bool);
    fn paint_app_drag_preview(&mut self);
    fn paint_prepared_drag_preview(&mut self, prepared: &mut PreparedDragPreview, origin: [f32; 2], s: f32);
    fn paint_preview_nodes(&mut self, origin: [f32; 2], s: f32, baked_stroke_scales: &[f32]);
}
