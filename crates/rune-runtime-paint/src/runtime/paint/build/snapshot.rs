//! Opt-in pre-rasterization semantic frame snapshot API (`Runtime::frame_snapshot`).
//!
//! Captures the final resolved paint pass in logical view points without emitting GPU `Instance`
//! buffers or rasterizing into the glyph / image atlases. Normal [`Runtime::frame`] calls leave
//! `PaintFastState::snapshot` as `None` and pay zero snapshot allocation or dispatch cost.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod headless_step;
#[doc(hidden)] pub mod layers;
#[doc(hidden)] pub mod masked_layout;
#[doc(hidden)] pub mod node;
#[doc(hidden)] pub mod text;
#[doc(hidden)] pub use rune_runtime::runtime::paint::build::snapshot::types;


use super::*;

pub use types::{
    CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame,
    UnsupportedPaint,
};

/// Active per-pass recorder stored behind `Option<Box<SnapshotRecorder>>` inside
/// `PaintFastState` strictly during [`Runtime::frame_snapshot`].
#[derive(Default)]
#[doc(hidden)] pub struct SnapshotRecorder {
    #[doc(hidden)] pub commands: Vec<PaintCommand>,
    #[doc(hidden)] pub diagnostics: Vec<UnsupportedPaint>,
    #[doc(hidden)] pub scopes: Vec<OpenScope>,
    /// Per-node `(start, end)` range inside `ancestor_ops` recording every `PushTransform` /
    /// `PushClip` opened by node `i`, replayed verbatim when a raised descendant escapes its
    /// ancestors' layers.
    #[doc(hidden)] pub node_op_ranges: Vec<(u32, u32)>,
    #[doc(hidden)] pub ancestor_ops: Vec<PaintCommand>,
    /// Index into `commands` where the current node's own leaf commands began (for brightness
    /// adjustment in `finish_node_paint`).
    #[doc(hidden)] pub node_cmd_start: usize,
    /// Last `PushClip` rect pushed directly by the current node (device px), used to avoid
    /// duplicating an identical rectangular child clip when `clip_rounded` already clipped it.
    #[doc(hidden)] pub node_round_mask: Option<(usize, [f32; 4])>,
    /// Active device-pixel fallback edges for open `NO_CLIP` axes on the current node.
    #[doc(hidden)] pub node_open_bounds_px: [f32; 4],
    /// Whether `build()` is currently running the scratch masked-layout snapshot pass.
    #[doc(hidden)] pub masked_pass: bool,
    /// Per-slot masked layout poses computed by [`RuntimeCore::rebuild_masked_snapshot`] for
    /// present nodes (empty outside a masked snapshot rebuild).
    #[doc(hidden)] pub masked_poses: Vec<Option<masked_layout::MaskedNodePose>>,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct OpenScope {
    #[doc(hidden)] pub ancestor: usize,
    #[doc(hidden)] pub pops: u8,
}

impl SnapshotRecorder {
    #[doc(hidden)] pub fn reset_pass(&mut self, n_nodes: usize) {
        self.commands.clear();
        self.diagnostics.clear();
        self.scopes.clear();
        self.ancestor_ops.clear();
        self.node_op_ranges.clear();
        self.node_op_ranges.resize(n_nodes, (0, 0));
        self.node_cmd_start = 0;
        self.node_round_mask = None;
        self.node_open_bounds_px = [0.0; 4];
    }

    #[inline]
    #[doc(hidden)] pub fn masked_pose(&self, i: usize) -> Option<masked_layout::MaskedNodePose> {
        self.masked_poses.get(i).copied().flatten()
    }

    #[inline]
    #[doc(hidden)] pub fn push(&mut self, cmd: PaintCommand) {
        self.commands.push(cmd);
    }

    #[inline]
    #[doc(hidden)] pub fn record_ancestor_op(&mut self, node_idx: usize, cmd: PaintCommand) {
        if let Some(slot) = self.node_op_ranges.get_mut(node_idx) {
            let start = self.ancestor_ops.len() as u32;
            self.ancestor_ops.push(cmd);
            let end = self.ancestor_ops.len() as u32;
            if slot.0 == slot.1 {
                *slot = (start, end);
            } else if slot.1 == start {
                slot.1 = end;
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_scope(&mut self, ancestor: usize, pops: u8) {
        if pops > 0 {
            self.scopes.push(OpenScope { ancestor, pops });
        }
    }

    #[inline]
    #[doc(hidden)] pub fn pop_one(&mut self) {
        if matches!(
            self.commands.last(),
            Some(
                PaintCommand::PushTransform(_)
                    | PaintCommand::PushClip(_)
                    | PaintCommand::PushOpacityGroup(_)
            )
        ) {
            self.commands.pop();
        } else {
            self.commands.push(PaintCommand::Pop);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn pop_scope(&mut self, scope: OpenScope) {
        for _ in 0..scope.pops {
            self.pop_one();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn warn(&mut self, feature: &'static str, key: Option<&str>) {
        self.diagnostics.push(UnsupportedPaint::from_fields(rune_runtime::runtime::paint::build::snapshot::types::UnsupportedPaintFields {
            feature,
            element_key: key.map(str::to_owned),
        }));
    }
}

#[inline]
#[doc(hidden)] pub fn inv_scale(s: f32) -> f32 {
    if s > 0.0 && s.is_finite() { 1.0 / s } else { 1.0 }
}

#[inline]
#[doc(hidden)] pub fn xywh_pt(rect_px: [f32; 4], inv_s: f32) -> [f32; 4] {
    [
        rect_px[0] * inv_s,
        rect_px[1] * inv_s,
        rect_px[2].max(0.0) * inv_s,
        rect_px[3].max(0.0) * inv_s,
    ]
}

#[inline]
#[doc(hidden)] pub fn edges_to_xywh_pt(edges_px: [f32; 4], inv_s: f32) -> [f32; 4] {
    [
        edges_px[0] * inv_s,
        edges_px[1] * inv_s,
        (edges_px[2] - edges_px[0]).max(0.0) * inv_s,
        (edges_px[3] - edges_px[1]).max(0.0) * inv_s,
    ]
}

#[inline]
#[doc(hidden)] pub fn rounded_box_pt(rect_px: [f32; 4], radii_px: [f32; 4], inv_s: f32) -> RoundedBox {
    let rect = xywh_pt(rect_px, inv_s);
    let half = rect[2].min(rect[3]) * 0.5;
    let radii = radii_px.map(|v| (v.abs() * inv_s).clamp(0.0, half));
    RoundedBox { rect, radii }
}

/// True when all four edges of `clip` are finite and at least one edge is closed (inside
/// `NO_CLIP * 0.5`), including single-axis and single-edge half-open clips (`El::clip_x`,
/// `El::clip_y`, `truncate_clip`, `text_clip`, and `row_mask`).
#[inline]
#[doc(hidden)] pub fn is_finite_clip(clip: [f32; 4]) -> bool {
    clip != NO_CLIP
        && clip[0].is_finite()
        && clip[1].is_finite()
        && clip[2].is_finite()
        && clip[3].is_finite()
        && (clip[0] > NO_CLIP[0] * 0.5
            || clip[1] > NO_CLIP[1] * 0.5
            || clip[2] < NO_CLIP[2] * 0.5
            || clip[3] < NO_CLIP[3] * 0.5)
}

/// Replaces any open [`NO_CLIP`] sentinel edge in `clip` with the matching edge of
/// `open_bounds_px` (the snapshot viewport in device pixels, or its inverse-mapped bounding box
/// inside a transformed layer) and converts the resulting edges to logical `[x, y, w, h]`.
#[inline]
#[doc(hidden)] pub fn clip_edges_to_xywh_pt(
    clip: [f32; 4],
    open_bounds_px: [f32; 4],
    inv_s: f32,
) -> [f32; 4] {
    let clamped = [
        if clip[0] <= NO_CLIP[0] * 0.5 { open_bounds_px[0] } else { clip[0] },
        if clip[1] <= NO_CLIP[1] * 0.5 { open_bounds_px[1] } else { clip[1] },
        if clip[2] >= NO_CLIP[2] * 0.5 { open_bounds_px[2] } else { clip[2] },
        if clip[3] >= NO_CLIP[3] * 0.5 { open_bounds_px[3] } else { clip[3] },
    ];
    edges_to_xywh_pt(clamped, inv_s)
}

#[inline]
#[doc(hidden)] pub fn turn_matrix_pt(angle: f32, pivot_px: [f32; 2], inv_s: f32) -> [f32; 6] {
    let px = pivot_px[0] * inv_s;
    let py = pivot_px[1] * inv_s;
    let (sn, c) = angle.sin_cos();
    [c, -sn, sn, c, px - c * px + sn * py, py - sn * px - c * py]
}

#[doc(hidden)] pub use crate::runtime::paint::blend::unpremul_to_color;

#[inline]
#[doc(hidden)] pub fn scale_color_alpha(c: Color, alpha: f32) -> Color {
    Color { a: (c.a * alpha).clamp(0.0, 1.0), ..c }
}

#[inline]
#[doc(hidden)] pub fn icon_view_box(ic: &'static crate::text::Icon) -> [f32; 4] {
    ic.view_box().unwrap_or([0.0, 0.0, ic.view, ic.view])
}

#[inline]
#[doc(hidden)] pub fn icon_source_view_box(ic: &crate::text::IconSource) -> [f32; 4] {
    let v = ic.view();
    ic.view_box().unwrap_or([0.0, 0.0, v, v])
}

#[inline]
#[doc(hidden)] pub fn pixels_to_rgba_arc(pixels: &crate::pixels::Pixels) -> Option<([u32; 2], Arc<[u8]>)> {
    let (w, h, rgba) = pixels.to_rgba()?;
    (w > 0 && h > 0).then(|| ([w, h], Arc::<[u8]>::from(rgba)))
}

impl PaintStateBuildSnapshotExt for paint_state::PaintState {
    /// Whether this runtime is currently executing inside [`Runtime::frame_snapshot`] or
    /// [`Runtime::step_headless`].
    #[inline(always)]
    fn is_snapshot(&self) -> bool {
        self.fast.get().is_some_and(|fast| fast.snapshot.is_some() || fast.headless_step)
    }

    /// Whether `build()` is currently running the scratch masked-layout snapshot rebuild.
    #[inline(always)]
    fn is_masked_snapshot_pass(&self) -> bool {
        self.fast.get().and_then(|fast| fast.snapshot.as_deref()).is_some_and(|rec| rec.masked_pass)
    }

    #[inline]
    fn snapshot_reset_pass(&mut self, n_nodes: usize) {
        if let Some(rec) = self.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            rec.reset_pass(n_nodes);
        }
    }

    #[inline]
    fn snapshot_warn(&mut self, feature: &'static str, key: Option<&str>) {
        if let Some(rec) = self.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            rec.warn(feature, key);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateBuildSnapshotExt {
    fn is_snapshot(&self) -> bool;
    fn is_masked_snapshot_pass(&self) -> bool;
    fn snapshot_reset_pass(&mut self, n_nodes: usize);
    fn snapshot_warn(&mut self, feature: &'static str, key: Option<&str>);
}

#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub fn open_turned_or_snapshot(
    paint: &mut paint_state::PaintState,
    instances: &mut Vec<Instance>,
    layers: &mut Vec<(usize, usize, usize)>,
    (i, key, surfaces): (usize, Option<&str>, usize),
    rect: [f32; 4],
    turn: crate::render::LayerTransform,
    clips: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>),
    s: f32,
) -> Option<usize> {
    if paint.is_snapshot() {
        paint.snapshot_open_turned_layer(i, key, turn, clips, s);
        None
    } else {
        Some(open_turned_layer(instances, layers, (i, surfaces), rect, turn, clips))
    }
}

impl PaintBuildSnapshotCoreExt for RuntimeCore {
    /// Linear sRGB straight-alpha window clear colour (matches `blend::clear_color` prior to
    /// optional sRGB encoding).
    fn snapshot_clear_color(&self) -> Color {
        if self.transparent {
            if !self.host.backdrop_opaque_fallback {
                return Color::TRANSPARENT;
            }
            let root_fill = self
                .tree
                .get_node(self.app_root())
                .map_or(Color::TRANSPARENT, |n| self.color(n.id, P_FILL, n.vis.fill));
            let c = if root_fill.a >= 1.0 {
                root_fill
            } else {
                crate::system_material::fallback_fill(Color::TRANSPARENT, self.env.system_dark)
            };
            return Color { a: 1.0, ..c };
        }
        self.tree
            .get_node(self.app_root())
            .map_or(Color::BLACK, |n| Color { a: 1.0, ..self.color(n.id, P_FILL, n.vis.fill) })
    }

    /// Fallback device-pixel bounds for open [`NO_CLIP`] clip edges in [`Self::frame_snapshot`].
    /// Uses `[0, 0, viewport.w * s, viewport.h * s]` for upright nodes, or its inverse-mapped
    /// local bounding box inside a transformed (`Turn`) layer so visible rotated ink is not
    /// cropped against upright viewport edges.
    #[inline]
    fn snapshot_open_bounds_px(&self, turn: Option<&Turn>, s: f32) -> [f32; 4] {
        let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let Some(turn) = turn else { return vp };
        let Some(mapped) = turn.inverse_bounds(vp) else { return vp };
        if mapped.iter().all(|v| v.is_finite()) { mapped } else { vp }
    }

    /// Advances one frame identically to [`Self::frame`] with GPU instance emission and
    /// glyph/image atlas rasterization suppressed strictly for the duration of this call.
    fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame {
        struct Guard<'a> {
            core: &'a mut RuntimeCore,
            completed: bool,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                let fast = self.core.paint.fast.or_insert();
                fast.snapshot = None;
                fast.headless_geom_only = true;
                if self.completed {
                    fast.invalidate_upload_prefix();
                } else {
                    fast.invalidate_idle();
                }
                self.core.paint.keep.or_insert().off_once = true;
                self.core.paint.keep.or_insert().cycles.begin(0);
            }
        }
        self.paint.fast.or_insert().snapshot = Some(Box::default());
        let mut guard = Guard { core: self, completed: false };
        let animating = guard.core.frame(app, dt);
        if guard.core.has_unmasked_secure_text() {
            guard.core.rebuild_masked_snapshot();
        }
        guard.completed = true;
        let mut rec = guard.core.paint.fast.get_mut().and_then(|fast| fast.snapshot.take()).unwrap_or_default();
        while let Some(scope) = rec.scopes.pop() {
            rec.pop_scope(scope);
        }
        // Remap tree-node slot indices to presented `Runtime::elements()` indices whenever a slot
        // is displaced from its traversal position or any tree node is unpresented.
        let n_nodes = guard.core.tree.slot_cap();
        if crate::runtime::paint::helpers::iter_all_slots(&guard.core.tree)
            .enumerate()
            .any(|(pos, i)| i != pos || guard.core.scene_presented_at(i, guard.core.tree.node(i).id).is_none())
        {
            let mut next_elem = 0usize;
            let mut remap: Vec<Option<usize>> = vec![None; n_nodes];
            for i in crate::runtime::paint::helpers::iter_all_slots(&guard.core.tree) {
                if guard.core.scene_presented_at(i, guard.core.tree.node(i).id).is_some() {
                    remap[i] = Some(next_elem);
                    next_elem += 1;
                }
            }
            let map_idx = |slot: &mut Option<usize>| {
                *slot = slot.and_then(|i| remap.get(i).copied().flatten());
            };
            for cmd in &mut rec.commands {
                match cmd {
                    PaintCommand::Fill { element_index, .. }
                    | PaintCommand::Border { element_index, .. }
                    | PaintCommand::Outline { element_index, .. }
                    | PaintCommand::Caret { element_index, .. }
                    | PaintCommand::Icon { element_index, .. }
                    | PaintCommand::Image { element_index, .. } => map_idx(element_index),
                    PaintCommand::Text(run) => map_idx(&mut run.element_index),
                    PaintCommand::PushTransform(_)
                    | PaintCommand::PushClip(_)
                    | PaintCommand::PushOpacityGroup(_)
                    | PaintCommand::Pop => {}
                    _ => {}
                }
            }
        }
        let snapshot = FrameSnapshot::from_fields(rune_runtime::runtime::paint::build::snapshot::types::FrameSnapshotFields {
            viewport: [guard.core.viewport.0, guard.core.viewport.1],
            device_scale: guard.core.env.scale,
            clear_color: guard.core.snapshot_clear_color(),
            srgb_blend: guard.core.paint.srgb_blend,
            commands: rec.commands,
            diagnostics: rec.diagnostics,
        });
        drop(guard);
        SnapshotFrame::from_fields(rune_runtime::runtime::paint::build::snapshot::types::SnapshotFrameFields { animating, snapshot })
    }

    #[inline]
    fn paint_or_snapshot_node_box(
        &mut self,
        node: primitives::NodePaint<'_>,
    ) -> (Option<usize>, Option<usize>, [f32; 4]) {
        let sel = node.sel_ranges;
        paint_or_snapshot_node_box_with(self, node, crate::runtime::paint::content::SelRanges::Unsorted(sel))
    }



    /// Snapshot stand-in for `paint_app_drag_preview` (emits no GPU instances).
    #[cold]
    #[inline(never)]
    fn snapshot_drag_preview(&mut self) {
        self.pointer.app_drag.preview.clear_drawn();
        if crate::app_drag::peek_global().is_some() && self.app_drag_window_pointer().is_some() {
            self.paint.snapshot_warn("drag_preview", None);
        }
    }

    /// Snapshot stand-in for `help::draw_tooltip` (emits card fill/border and a diagnostic for
    /// tooltip text/arrow/shadows without rasterizing into the glyph atlas).
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn snapshot_tooltip(
        &mut self,
        r_px: [f32; 4],
        bounds_pt: [f32; 4],
        radius_pt: f32,
        fill: Color,
        ring: Option<(f32, Color)>,
        alpha: f32,
        s: f32,
        has_shadow: bool,
        has_arrow: bool,
        has_content: bool,
    ) -> [f32; 4] {
        let inv_s = inv_scale(s);
        let shape = rounded_box_pt(r_px, [radius_pt * s; 4], inv_s);
        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            if has_shadow {
                rec.warn("shadow", None);
            }
            let fc = scale_color_alpha(fill, alpha);
            if shape.rect[2] > 0.0 && shape.rect[3] > 0.0 && fc.a > 0.0005 {
                rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                    element_index: None,
                    key: None,
                    role: "tooltip",
                    shape,
                    color: fc,
                    text_line_index: None,
                    text_bytes: None,
                    decoration_style: None,
                    composition_target: false,
                }));
            }
            if let Some((rw, rc)) = ring {
                let bc = scale_color_alpha(rc, alpha);
                if rw > 0.0 && bc.a > 0.0005 {
                    rec.push(PaintCommand::border(rune_runtime::runtime::paint::build::snapshot::types::PaintBorderFields {
                        element_index: None,
                        shape,
                        widths: [rw; 4],
                        color: bc,
                        dash: None,
                    }));
                }
            }
            if has_arrow || has_content {
                rec.warn("tooltip", None);
            }
        }
        bounds_pt
    }
}

#[inline]
pub(crate) fn paint_or_snapshot_node_box_with(
    core: &mut RuntimeCore,
    node: primitives::NodePaint<'_>,
    sel_ranges: crate::runtime::paint::content::SelRanges<'_>,
) -> (Option<usize>, Option<usize>, [f32; 4]) {
    if core.paint.fast.get().is_some_and(|fast| fast.headless_step) {
        (None, None, core.headless_step_node_box(node))
    } else if core.paint.is_snapshot() {
        (None, None, self::node::snapshot_node_box_with(core, node, sel_ranges))
    } else {
        primitives::paint_node_box_with(core, node, sel_ranges)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotCoreExt {
    fn snapshot_clear_color(&self) -> Color;
    fn snapshot_open_bounds_px(&self, turn: Option<&Turn>, s: f32) -> [f32; 4];
    fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame;
    fn paint_or_snapshot_node_box(&mut self, node: primitives::NodePaint<'_>) -> (Option<usize>, Option<usize>, [f32; 4]);
    fn snapshot_drag_preview(&mut self);
    fn snapshot_tooltip(&mut self, r_px: [f32; 4], bounds_pt: [f32; 4], radius_pt: f32, fill: Color, ring: Option<(f32, Color)>, alpha: f32, s: f32, has_shadow: bool, has_arrow: bool, has_content: bool) -> [f32; 4];
}
