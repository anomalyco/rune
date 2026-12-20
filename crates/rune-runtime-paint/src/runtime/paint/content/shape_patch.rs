//! Fast in-place splice for dirty passive `El::shape_with_rev` leaves and per-paint fast-path
//! flags stored on `PaintState`.
//!
//! When `Gate::QuietTimer` steps a resting window in [`PassiveShapeMode::Hold`] and then decides
//! to draw, [`RuntimeCore::repaint_dirty_versioned_shapes`] must promote dirty `El::shape_with_rev`
//! nodes to [`PassiveShapeMode::Live`]. Rather than running a second full-tree paint walk, a leaf
//! shape whose node geometry, clipping, brightness, fade and layer state are unchanged splices its
//! freshly resolved `Shape` instances directly into `RuntimeCore::instances` and updates the
//! recorded `PaintKeep` ranges, `ShiftRec` bounds, `SurfaceDraw::before_instance`, and
//! `ElementShaderDraw::layer_instance`. Any ineligible node cleanly falls back to a
//! `PaintKeep`-enabled `self.build()`.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[doc(hidden)] pub mod splice;

use super::*;

/// Pure geometry and appearance arguments passed to [`emit_shape_instances`].
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ShapeEmitArgs {
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub origin_pt: [f32; 2],
    #[doc(hidden)] pub shape_size: [f32; 2],
    #[doc(hidden)] pub direct_turn: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub rigid: [f32; 2],
    #[doc(hidden)] pub rigid_shift: [f32; 2],
    #[doc(hidden)] pub snaps: bool,
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub stroke_sc: f32,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub draw: f32,
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub cover_is_none: bool,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub still_exact: Option<[f32; 4]>,
    #[doc(hidden)] pub moving_to_one: bool,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub pos_gliding: bool,
    #[doc(hidden)] pub trim: Option<rune_motion::Vec2>,
}

/// Post-processing applied by `finish_node_paint` to a shape node's emitted instances.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct ShapePostArgs {
    #[doc(hidden)] pub eff_brightness: f32,
    #[doc(hidden)] pub eff_color_matrix: Option<crate::color_matrix::ColorMatrix>,
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub rounded: Option<[f32; 4]>,
    #[doc(hidden)] pub layer_round: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub mark: u32,
}

/// Cached emission descriptor for one mounted versioned shape node, keyed by `NodeId`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct VersionedShapeSlot {
    #[doc(hidden)] pub epoch: u32,
    #[doc(hidden)] pub inh: u64,
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub painted: bool,
    #[doc(hidden)] pub rel_inst: [u32; 2],
    #[doc(hidden)] pub had_overlaps: bool,
    #[doc(hidden)] pub isolate_sensitive: bool,
    #[doc(hidden)] pub in_open_layer: bool,
    #[doc(hidden)] pub in_open_cycle: bool,
    #[doc(hidden)] pub in_retained_capture: bool,
    #[doc(hidden)] pub emit: ShapeEmitArgs,
    #[doc(hidden)] pub post: ShapePostArgs,
}

/// In-flight capture recorded by `paint_box_shape_and_pixels` and finalized by `finish_node_paint`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PendingShapeSlot {
    #[doc(hidden)] pub node_idx: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub abs_inst: [u32; 2],
    #[doc(hidden)] pub had_overlaps: bool,
    #[doc(hidden)] pub emit: ShapeEmitArgs,
}

/// Per-runtime retained state for in-place versioned-shape splicing and idle-paint skipping.
#[derive(Default)]
#[doc(hidden)] pub struct PaintFastState {
    #[doc(hidden)] pub shape_slots: HashMap<NodeId, VersionedShapeSlot>,
    /// Dedicated O(1) per-window revision table for every mounted versioned shape, keyed by
    /// `NodeId` -> `(node_epoch, painted_rev)`. Maintained independently of `shape_slots` and
    /// `PaintKeep` recording so two windows sharing one `Rc<ShapeBuilder>` remain isolated even
    /// after non-recording or non-spliceable passes.
    #[doc(hidden)] pub painted_revs: HashMap<NodeId, (u32, u64)>,
    /// Uniquely owned, cleared `Rc<Shape>` spare buffers keyed by `NodeId` for double-buffered
    /// staged shape splices in `loop_step` (keeps `VersionedShapeSlot` `Copy` and leaves
    /// `ShapeBuilder::cached` untouched until commit).
    #[doc(hidden)] pub staged_shape_spares: HashMap<NodeId, std::rc::Rc<crate::Shape>>,
    #[doc(hidden)] pub pending_shape_slot: Option<PendingShapeSlot>,
    #[doc(hidden)] pub node_unshiftable_shape: bool,
    #[doc(hidden)] pub retained_unshiftable_shape: bool,
    #[doc(hidden)] pub retained_unquantized_tri: bool,
    #[doc(hidden)] pub retained_parent_rigid: [f32; 2],
    #[doc(hidden)] pub retained_outer_fade: [f32; 4],
    #[doc(hidden)] pub retained_outer_fade_origin: [f32; 4],
    #[doc(hidden)] pub splice_scratch: Vec<Instance>,
    #[doc(hidden)] pub had_any_surface: bool,
    #[doc(hidden)] pub had_unkeepable_image: bool,
    #[doc(hidden)] pub had_painted_loop: bool,
    #[doc(hidden)] pub last_build_tree_order: bool,
    #[doc(hidden)] pub last_build_interaction: bool,
    /// Set when `land_unseen_entrances` called `scene.enter_now` during the prior `build()`,
    /// mutating presence tracks outside `PaintKeep::moved`.
    #[doc(hidden)] pub last_build_landed_entrance: bool,
    /// Set by `frame_step` right before `step_motion` when no commit, input, handler, scroll
    /// request, live wake, or spellcheck mark ran on this frame.
    #[doc(hidden)] pub frame_quiet: bool,
    /// Like `frame_quiet`, allowing a live wake that did not mutate any `Live` / `LiveText`
    /// binding (such as a `Pixels` content update) to take the in-place refresh fast path.
    #[doc(hidden)] pub frame_pixels_candidate: bool,
    /// Strict no-commit/no-input/no-non-shape-live guard permitting active-shape-only splicing.
    #[doc(hidden)] pub frame_active_shape_candidate: bool,
    /// Set when window-level animated image playback resumes (`true -> false`) so the host paints
    /// once without rebuilding the view, re-anchoring clocks and re-arming image frame deadlines.
    #[doc(hidden)] pub image_resume_pending: bool,
    /// Monotonic counter bumped whenever `loop_step` patches `RuntimeCore::instances` in place.
    #[doc(hidden)] pub loop_steps: u64,
    /// Whether the prior non-snapshot paint frame dropped glyphs from atlas overflow, bounding
    /// automatic recovery wakes to one retry so permanently overflowing frames cannot spin idly.
    #[doc(hidden)] pub prev_frame_missed_glyphs: bool,
    #[doc(hidden)] pub idle_stamp: Option<crate::runtime::frame::idle_paint::IdlePaintStamp>,
    /// Per-runtime stream generation and certified unchanged prefix proof for `Uploads`.
    #[doc(hidden)] pub upload_prefix: paint_keep::UploadPrefixTracker,
    /// Active semantic frame snapshot recorder, populated strictly inside `Runtime::frame_snapshot`.
    #[doc(hidden)] pub snapshot: Option<Box<crate::runtime::paint::build::snapshot::SnapshotRecorder>>,
    /// Geometry-only step active inside `Runtime::step_headless` (no GPU instances or snapshot commands).
    #[doc(hidden)] pub headless_step: bool,
    /// Set when the last `build()` omitted GPU `Instance`s (`step_headless` or `frame_snapshot`).
    #[doc(hidden)] pub headless_geom_only: bool,
    /// Set by `try_skip_idle_build` when a zero-patch `idle_quiet` skip bypassed `build()`.
    #[doc(hidden)] pub last_idle_quiet_skip: bool,
    /// Shown `(node_idx, pixels_id, generation)` triples tracked during geometry-only passes.
    #[doc(hidden)] pub headless_pixels: Vec<(usize, u64, u64)>,
    /// Versioned-shape `(NodeId, node_epoch, rev)` triples observed during geometry-only passes.
    #[doc(hidden)] pub headless_shape_revs: Vec<(NodeId, u32, u64)>,
    /// Scale ratio (`target_scale / env.scale`) during isolated `paint_*_at_scale` passes.
    #[doc(hidden)] pub isolated_scale_ratio: Option<f32>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_repaint_spliced: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub idle_build_skips: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub pixels_build_skips: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub active_shape_splices: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub quiet_loop_patches: u64,
}

impl PaintStateShapePatchExt for crate::runtime::paint::state::PaintState {
    #[inline]
    fn fast(&self) -> Option<&PaintFastState> {
        self.fast.get()
    }

    #[inline]
    fn fast_mut(&mut self) -> Option<&mut PaintFastState> {
        self.fast.get_mut()
    }

    #[inline]
    fn fast_or_insert(&mut self) -> &mut PaintFastState {
        self.fast.or_insert()
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateShapePatchExt {
    fn fast(&self) -> Option<&PaintFastState>;
    fn fast_mut(&mut self) -> Option<&mut PaintFastState>;
    fn fast_or_insert(&mut self) -> &mut PaintFastState;
}

impl PaintFastState {
    #[inline]
    #[doc(hidden)] pub fn begin_build(&mut self, tree_order: bool) {
        self.pending_shape_slot = None;
        self.node_unshiftable_shape = false;
        self.retained_unshiftable_shape = false;
        self.retained_unquantized_tri = false;
        self.retained_parent_rigid = [0.0; 2];
        self.retained_outer_fade = [0.0; 4];
        self.retained_outer_fade_origin = crate::render::NO_CLIP;
        self.had_any_surface = false;
        self.had_unkeepable_image = false;
        self.had_painted_loop = false;
        self.image_resume_pending = false;
        self.last_build_tree_order = tree_order;
        self.last_build_interaction = false;
        self.last_build_landed_entrance = false;
        self.headless_geom_only = self.headless_step || self.snapshot.is_some();
        self.headless_pixels.clear();
        self.headless_shape_revs.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn has_snapshot_recorder(&self) -> bool {
        self.snapshot.is_some()
    }

    /// Whether a follow-up `build()` in the same frame may advance `PaintKeep::frame` and reuse
    /// clean subtrees from the immediately preceding pass without risking stale interaction or
    /// presence-entrance state.
    #[inline]
    #[doc(hidden)] pub fn can_reuse_keep_same_frame(&self) -> bool {
        !self.last_build_interaction && !self.last_build_landed_entrance
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate_idle(&mut self) {
        self.idle_stamp = None;
        let t = &mut self.upload_prefix;
        // Preserve `upload_prefix` whenever the CPU stream still matches the last GPU-uploaded
        // generation (so `latch_post_acquire_live` and idle-skip promotions keep certified
        // prefixes), invalidating whenever the CPU stream diverged or was never tracked on GPU.
        if t.uploaded_stream_gen == 0
            || t.active_stream_gen != t.uploaded_stream_gen
            || t.active_len != t.uploaded_len
        {
            t.invalidate();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_idle_stamp(&mut self) {
        self.idle_stamp = None;
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate_upload_prefix(&mut self) {
        self.upload_prefix.invalidate();
    }

    /// Keeps a valid `idle_stamp` (and headless tracking slices) on active trims (`!idle_rest`) so
    /// quiet follow-up frames—including paragraph-retirement drains—stay on `IdleBuildSkip::Skipped`.
    /// Explicit invalidations (e.g. idle atlas reclaim) call [`Self::invalidate_idle`] first.
    #[doc(hidden)] pub fn rest(&mut self, idle_rest: bool, tree: &types::TreeState) {
        if idle_rest { self.idle_stamp = None; }
        self.upload_prefix.invalidate();
        self.pending_shape_slot = None;
        self.shape_slots.retain(|id, _| tree.node_index.contains_key(id));
        self.painted_revs.retain(|id, _| tree.node_index.contains_key(id));
        self.staged_shape_spares.clear();
        crate::runtime::rest::shrink_map(&mut self.staged_shape_spares, 0);
        crate::runtime::rest::shrink_clear(&mut self.splice_scratch, 32);
        if self.idle_stamp.is_some() && self.headless_geom_only {
            crate::runtime::rest::shrink_vec(&mut self.headless_pixels, 16);
            crate::runtime::rest::shrink_vec(&mut self.headless_shape_revs, 16);
        } else {
            crate::runtime::rest::shrink_clear(&mut self.headless_pixels, 16);
            crate::runtime::rest::shrink_clear(&mut self.headless_shape_revs, 16);
        }
    }

    #[doc(hidden)] pub fn release_hidden(&mut self) {
        self.idle_stamp = None;
        self.upload_prefix.invalidate();
        self.pending_shape_slot = None;
        self.shape_slots = HashMap::default();
        self.painted_revs = HashMap::default();
        self.staged_shape_spares = HashMap::default();
        self.splice_scratch = Vec::new();
        self.headless_pixels = Vec::new();
        self.headless_shape_revs = Vec::new();
    }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let spare_shapes = self.staged_shape_spares.values().fold(0usize, |acc, rc| {
            acc.saturating_add(rc_hdr)
                .saturating_add(std::mem::size_of::<crate::Shape>())
                .saturating_add(rc.retained_bytes())
        });
        self.shape_slots.capacity().saturating_mul(std::mem::size_of::<(NodeId, VersionedShapeSlot)>() + 1)
            .saturating_add(self.painted_revs.capacity().saturating_mul(std::mem::size_of::<(NodeId, (u32, u64))>() + 1))
            .saturating_add(self.staged_shape_spares.capacity().saturating_mul(std::mem::size_of::<(NodeId, std::rc::Rc<crate::Shape>)>() + 1))
            .saturating_add(spare_shapes)
            .saturating_add(self.splice_scratch.capacity().saturating_mul(std::mem::size_of::<Instance>()))
    }

    #[inline]
    #[doc(hidden)] pub fn painted_rev(&self, id: NodeId, epoch: u32) -> Option<u64> {
        self.painted_revs
            .get(&id)
            .and_then(|&(stored_epoch, rev)| (stored_epoch == epoch).then_some(rev))
    }

    #[inline]
    #[doc(hidden)] pub fn record_painted_rev(&mut self, id: NodeId, epoch: u32, rev: u64) {
        self.painted_revs.insert(id, (epoch, rev));
    }

    /// Advances a local `painted_revs` entry from `old_epoch` to `new_epoch` when a commit rebuilds
    /// `id` with a `ShapeBuilder` bound to the same revision source, returning this window's stored
    /// painted revision (or `None` when absent or from a different epoch).
    #[inline]
    #[doc(hidden)] pub fn carry_painted_rev_epoch(
        &mut self,
        id: NodeId,
        old_epoch: u32,
        new_epoch: u32,
    ) -> Option<u64> {
        let entry = self.painted_revs.get_mut(&id)?;
        if entry.0 == old_epoch {
            entry.0 = new_epoch;
            Some(entry.1)
        } else {
            None
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn has_shape_slot(&self, id: NodeId) -> bool {
        self.shape_slots.contains_key(&id)
    }
}

/// Maximum `Shape::ops` capacity retained per node in `PaintFastState::staged_shape_spares`
/// (~768 KiB at `size_of::<Op>() == 48`) so oversized one-off paths do not stay pinned.
const MAX_STAGED_SHAPE_SPARE_OPS: usize = 16_384;

/// Clears `rc` and returns it only when uniquely owned (no other strong or weak references)
/// with a non-empty, bounded `ops` buffer worth recycling on the next staged resolve.
#[inline]
fn take_recyclable_shape_spare(mut rc: std::rc::Rc<crate::Shape>) -> Option<std::rc::Rc<crate::Shape>> {
    let sh = std::rc::Rc::get_mut(&mut rc)?;
    sh.clear();
    let cap = sh.ops.capacity();
    (cap > 0 && cap <= MAX_STAGED_SHAPE_SPARE_OPS).then_some(rc)
}

#[inline]
fn recycle_staged_shape(
    spares: &mut HashMap<NodeId, std::rc::Rc<crate::Shape>>,
    node_id: NodeId,
    shape: Option<std::rc::Rc<crate::Shape>>,
) {
    if let Some(rc) = shape.and_then(take_recyclable_shape_spare) {
        spares.insert(node_id, rc);
    }
}

/// Whether `shape` contains any operation that writes to or reads from `OutlineStore`
/// (currently `Op::FillDiagram`). Speculative splice validation rejects these before emitting so
/// a fallback to full `build()` never mutates the live outline store or consumes texel budget.
#[inline]
#[doc(hidden)] pub fn shape_uses_outlines(shape: &crate::Shape) -> bool {
    shape.ops.iter().any(|op| matches!(op, crate::shape::Op::FillDiagram { .. }))
}

/// Whether any spliced instance in `slice` overlaps an active Core Animation `DotCycle`
/// (`host_dot_cycles`), which requires `resolve_ca_dot_cycles` in a full `build()` to demote the
/// covered `CALayer` back to GPU dots.
#[inline]
fn slice_overlaps_clips<T>(slice: &[Instance], items: &[T], clip_of: impl Fn(&T) -> [f32; 4]) -> bool {
    if items.is_empty() {
        return false;
    }
    slice.iter().any(|q| {
        // Spatial-tagged instances use content-local coords while `dots` are in window space.
        if q.spatial_id() != 0 { return true; }
        let Some((x0, y0, x1, y1)) = q.damage_quad_bounds() else { return false; };
        let b = intersect([x0, y0, x1, y1], q.clip);
        b[2] > b[0]
            && b[3] > b[1]
            && items.iter().any(|it| {
                let c = clip_of(it);
                b[2] > c[0] && b[0] < c[0] + c[2] && b[3] > c[1] && b[1] < c[1] + c[3]
            })
    })
}

#[inline]
#[doc(hidden)] pub fn slice_overlaps_host_dot_cycles(
    slice: &[Instance],
    dots: &[HostDotCycleDraw],
) -> bool {
    slice_overlaps_clips(slice, dots, |dc| dc.clip)
}

#[inline]
#[doc(hidden)] pub fn slice_overlaps_host_carets(
    slice: &[Instance],
    carets: &[crate::runtime::paint::state::HostCaretDraw],
) -> bool {
    slice_overlaps_clips(slice, carets, |c| c.clip)
}

/// Emits GPU instances for a resolved `Shape` using the exact snapping, view-box, trim, and draw
/// rules shared between [`RuntimeCore::paint_box_shape_and_pixels`] and
/// [`RuntimeCore::try_splice_dirty_versioned_shapes`].
#[inline]
#[doc(hidden)] pub fn emit_shape_instances(
    out: &mut Vec<Instance>,
    shape: &crate::Shape,
    a: &ShapeEmitArgs,
    s: f32,
    srgb: bool,
    outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> crate::runtime::paint::shape::ShapeEmitFlags {
    let (w, h) = ((a.r[2] - a.r[0]).max(0.0), (a.r[3] - a.r[1]).max(0.0));
    let (w_exact, h_exact) = ((a.r_exact[2] - a.r_exact[0]).max(0.0), (a.r_exact[3] - a.r_exact[1]).max(0.0));
    let k_px = a.sc * s;
    let stroke_k_px = a.stroke_sc * s;
    let still = a.cover_is_none && a.scale_motion == ScaleMotion::Still && !a.gliding && (a.sc - 1.0).abs() < 1e-5;
    let settled_snap = still || (a.cover_is_none && a.moving_to_one && !a.pos_gliding && (a.sc - 1.0).abs() <= 1e-5);
    let at = if a.snaps && still {
        [on_grid(a.r_exact[0], a.rigid[0], a.rigid_shift[0]), on_grid(a.r_exact[1], a.rigid[1], a.rigid_shift[1])]
    } else if a.snaps && a.cover_is_none() && a.moving_to_one && !a.pos_gliding
        && let Some(se) = a.still_exact
    {
        let dx = on_grid(se[0], a.rigid[0], a.rigid_shift[0]) - se[0];
        let dy = on_grid(se[1], a.rigid[1], a.rigid_shift[1]) - se[1];
        [a.r_exact[0] + dx * a.sc, a.r_exact[1] + dy * a.sc]
    } else {
        [a.r[0] + (w - w_exact) * 0.5, a.r[1] + (h - h_exact) * 0.5]
    };
    let (origin, k) = match shape.view_box {
        Some([vw, vh]) => ([a.r[0], a.r[1]], [w / vw, h / vh]),
        None => (at, [k_px, k_px]),
    };
    let rect_snap = if a.snaps && settled_snap {
        paint::shape::RectSnap::Window {
            origin_pt: shape.view_box.is_none().then_some(a.origin_pt),
            s,
            rigid: if shape.view_box.is_some() { a.rigid_shift } else { a.rigid },
            shift: a.rigid_shift,
        }
    } else {
        let exact_origin = match shape.view_box {
            Some(_) => [a.r[0], a.r[1]],
            None if still => [a.r_exact[0], a.r_exact[1]],
            None => at,
        };
        paint::shape::RectSnap::Exact { origin: exact_origin }
    };
    if let Some(t) = a.trim {
        let end = t.x + (t.y - t.x) * a.draw;
        paint::shape::push_shape(out, &shape.trimmed(t.x, end), origin, k, k_px, stroke_k_px, rect_snap, a.direct_turn, a.o, srgb, a.clip, a.fade, outlines)
    } else if a.draw < 1.0 {
        paint::shape::push_shape(out, &shape.drawn(a.draw), origin, k, k_px, stroke_k_px, rect_snap, a.direct_turn, a.o, srgb, a.clip, a.fade, outlines)
    } else {
        paint::shape::push_shape(out, shape, origin, k, k_px, stroke_k_px, rect_snap, a.direct_turn, a.o, srgb, a.clip, a.fade, outlines)
    }
}

impl ShapeEmitArgs {
    #[inline(always)]
    fn cover_is_none(&self) -> bool {
        self.cover_is_none
    }
}

impl Default for ShapeEmitArgs {
    fn default() -> Self {
        Self {
            r: [0.0; 4], r_exact: [0.0; 4], origin_pt: [0.0; 2], shape_size: [0.0; 2],
            direct_turn: None, rigid: [0.0; 2], rigid_shift: [0.0; 2], snaps: false,
            sc: 1.0, stroke_sc: 1.0, o: 1.0, draw: 1.0, clip: [0.0; 4], fade: [0.0; 4],
            cover_is_none: true, scale_motion: ScaleMotion::Still, still_exact: None,
            moving_to_one: false, gliding: false, pos_gliding: false, trim: None,
        }
    }
}

#[doc(hidden)] pub fn apply_shape_post(slice: &mut [Instance], post: &ShapePostArgs, srgb: bool) {
    if (post.eff_brightness - 1.0).abs() > 1e-6 {
        blend::apply_instances_brightness(slice, post.eff_brightness, srgb);
    }
    if let Some(matrix) = post.eff_color_matrix {
        blend::apply_instances_color_matrix(slice, matrix, srgb);
    }
    let packed_fade = crate::render::pack_fade(post.fade, post.fade_origin, post.clip);
    for inst in slice.iter_mut() {
        inst.fade = if inst.clip == post.clip {
            packed_fade
        } else {
            crate::render::pack_fade(post.fade, post.fade_origin, inst.clip)
        };
    }
    if let Some(radii) = post.rounded {
        for inst in slice.iter_mut() {
            super::clip::apply_rounded_clip_to_instance(inst, radii);
        }
    } else if let Some(lr) = post.layer_round {
        super::clip::strip_layer_round_radii(slice, &mut [], lr);
    }
}

impl PaintContentShapePatchCoreExt for RuntimeCore {
    /// Finalizes a `VersionedShapeSlot` for node `i` after `finish_node_paint` computes its
    /// post-processing parameters (`eff_brightness`, `fade`, `rounded`, `mark`).
    #[allow(clippy::too_many_arguments)]
    fn finish_versioned_shape_slot(
        &mut self,
        i: usize,
        eff_brightness: f32,
        eff_color_matrix: Option<crate::color_matrix::ColorMatrix>,
        fade: [f32; 4],
        fade_origin: [f32; 4],
        clip: [f32; 4],
        rounded: Option<[f32; 4]>,
        layer_round: Option<([f32; 4], [f32; 4])>,
        mark: u32,
        isolate: bool,
        own_faded: bool,
        in_open_layer: bool,
    ) {
        let pending = self.paint.fast.get_mut().and_then(|fast| fast.pending_shape_slot.take());
        let n = self.tree.node(i);
        let is_versioned = n
            .vis
            .cold
            .get()
            .and_then(|vc| vc.shape_builder.as_ref())
            .is_some_and(|sb| sb.is_versioned());
        if !is_versioned {
            return;
        }
        let node_id = n.id;
        let node_epoch = n.epoch;
        if self.paint.keep.or_init().in_lifted {
            if let Some(fast) = self.paint.fast.get_mut() { fast.shape_slots.remove(&node_id); }
            return;
        }
        let Some((rec_inst0, rec_inh)) = self.paint.keep.or_init().recording_header(i) else {
            if let Some(fast) = self.paint.fast.get_mut() { fast.shape_slots.remove(&node_id); }
            return;
        };
        let in_open_cycle = self.paint.keep.or_init().cycles.has_open_cycle();
        let in_retained_capture = self.paint.is_capturing_retained();
        let isolate_sensitive = isolate || own_faded || n.vis.layer_opacity < 1.0 || n.looping.is_some();
        let slot = match pending.filter(|p| p.node_idx == i && p.node_id == node_id) {
            Some(p) if p.abs_inst[0] >= rec_inst0 && p.abs_inst[1] >= p.abs_inst[0] => VersionedShapeSlot {
                epoch: node_epoch,
                inh: rec_inh,
                scale_bits: self.env.scale.to_bits(),
                srgb: self.paint.srgb_blend,
                painted: true,
                rel_inst: [p.abs_inst[0] - rec_inst0, p.abs_inst[1] - rec_inst0],
                had_overlaps: p.had_overlaps,
                isolate_sensitive,
                in_open_layer,
                in_open_cycle,
                in_retained_capture,
                emit: p.emit,
                post: ShapePostArgs { eff_brightness, eff_color_matrix, fade, fade_origin, clip, rounded, layer_round, mark },
            },
            _ => VersionedShapeSlot {
                epoch: node_epoch,
                inh: rec_inh,
                scale_bits: self.env.scale.to_bits(),
                srgb: self.paint.srgb_blend,
                painted: false,
                rel_inst: [0, 0],
                had_overlaps: false,
                isolate_sensitive,
                in_open_layer,
                in_open_cycle,
                in_retained_capture,
                emit: ShapeEmitArgs::default(),
                post: ShapePostArgs::default(),
            },
        };
        self.paint.fast.or_insert().shape_slots.insert(node_id, slot);
    }

    /// Drops cached slots and per-window painted revisions for unmounted or non-versioned nodes at
    /// end of paint in O(N) time.
    #[inline]
    fn prune_versioned_shape_slots(&mut self) {
        if self.paint.fast.get().is_none_or(|fast| {
            fast.shape_slots.is_empty()
                && fast.painted_revs.is_empty()
                && fast.staged_shape_spares.is_empty()
        }) {
            return;
        }
        self.prune_versioned_shape_slots_cold();
    }
    #[cold]
    #[inline(never)]
    fn prune_versioned_shape_slots_cold(&mut self) {
        if !self.tree.has_versioned_shapes() {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.shape_slots.clear();
                fast.painted_revs.clear();
                fast.staged_shape_spares.clear();
            }
            return;
        }
        let tree = &self.tree;
        let is_mounted_versioned = |id: &NodeId| {
            tree.node_index
                .get(id)
                .and_then(|&i| tree.get_node(i))
                .and_then(|n| n.vis.cold.get())
                .and_then(|vc| vc.shape_builder.as_ref())
                .is_some_and(|sb| sb.is_versioned())
        };
        if let Some(fast) = self.paint.fast.get_mut() {
            fast.shape_slots.retain(|id, _| is_mounted_versioned(id));
            fast.painted_revs.retain(|id, _| is_mounted_versioned(id));
            fast.staged_shape_spares.retain(|id, _| is_mounted_versioned(id));
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn last_repaint_spliced(&self) -> bool {
        self.paint.fast.get().is_some_and(|fast| fast.last_repaint_spliced)
    }

    fn splice_frame_preconditions(&self) -> bool {
        self.paint.fast.get().is_none_or(|fast| fast.can_reuse_keep_same_frame() && !fast.had_painted_loop)
            && self.quiet_splice_frame_preconditions()
            && !self.paint.animated_icons_shown()
    }

    /// Frame preconditions for `try_splice_dirty_versioned_shapes` on a quiet fallback draw
    /// (`Hold` -> `Live` promotion). Permits `last_build_tree_order`, `.raise()`, lifted anchors,
    /// active painted loops, animated icons, and post-build interaction/entrance mutations
    /// (`last_build_interaction` / `last_build_landed_entrance`, which take effect on the next
    /// frame in a normal `Live` build) when every spliced leaf is zero-shift (`delta == 0`) and
    /// disjoint from `CyclePaint` slots; shifting (`delta != 0`) splices still require storage
    /// order and no lifted or looping passes inside `splice.rs`.
    fn quiet_splice_frame_preconditions(&self) -> bool {
        self.loop_shape_splice_preconditions()
    }

    /// Frame preconditions for zero-shift (`delta == 0`) in-place `VersionedShapeSlot` splicing
    /// inside `RuntimeCore::loop_step`. Permits `last_build_tree_order` (`paint_order`, `sticky`,
    /// `exit_slots`), `.raise()`, lifted anchors, active painted loops, and animated icons because
    /// Pass-1 lifted nodes never record `PaintKeep` entries (`keep == false` and no `shape_slots`
    /// entry) and same-length overwrites never shift any sibling, layer, lifted, or cycle range.
    fn loop_shape_splice_preconditions(&self) -> bool {
        self.tree.built
            && self.tree.built_matches()
            && self.paint.keep.or_init().is_recording()
            && self.motion.flights().is_empty()
            && self.motion.flying.is_empty()
            && self.paint.paint_rank.is_none()
            && !self.paint.has_busy_retained_layers()
            && crate::app_drag::peek_global().is_none()
            && self.paint.keep.or_init().recs_len() == self.tree.nodes.len()
            && (!self.track_marks || self.marks.len() == self.instances.len())
    }

    /// Validates and prepares same-length in-place splices for every dirty `El::shape_with_rev`
    /// leaf under the current `PassiveShapeMode` without mutating `self.instances`, `marks`,
    /// `painted_revs`, or `PaintKeep`. Returns `Err("versioned shape changed")` on any length
    /// change, cached/culled/wrapped/conflicting shape, or failed precondition.
    fn plan_loop_shape_splices_impl(
        &mut self,
    ) -> Result<LoopShapePlan, &'static str> {
        if !self.tree.has_versioned_shapes() || !self.loop_shape_splice_preconditions() {
            return Err("versioned shape changed");
        }
        let retained_active = self.paint.has_active_retained_layers();
        let base_len = if retained_active {
            let Some(bridge) = self.paint.present.as_deref() else {
                return Err("versioned shape changed");
            };
            if self.track_marks
                && bridge.base_marks.as_ref().is_none_or(|m| m.len() != bridge.base_instances.len())
            {
                return Err("versioned shape changed");
            }
            bridge.base_instances.len()
        } else {
            self.instances.len()
        };
        let _blend = crate::theme::scope(self.paint.srgb_blend);
        self.begin_versioned_shape_frame();
        let mode = self.paint.passive_shape_mode;
        let s = self.env.scale;
        let scale_bits = s.to_bits();
        let srgb = self.paint.srgb_blend;
        let inst_len = self.instances.len();
        let (mut scratch, mut spares) = match self.paint.fast.get_mut() {
            Some(fast) => (
                std::mem::take(&mut fast.splice_scratch),
                std::mem::take(&mut fast.staged_shape_spares),
            ),
            None => (Vec::new(), HashMap::default()),
        };
        scratch.clear();
        let mut patches = Vec::with_capacity(self.tree.versioned_shape_nodes.len());
        let mut ok = true;

        for &i in &self.tree.versioned_shape_nodes {
            let Some(n) = self.tree.get_node(i) else { ok = false; break };
            let Some(sb) = n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()) else {
                ok = false; break;
            };
            if mode != crate::el::PassiveShapeMode::Live && !sb.is_active() {
                continue;
            }
            let snapped_rev = sb.frame_rev().unwrap_or_else(|| sb.current_rev());
            if self.shape_painted_rev(n.id, n.epoch) == Some(snapped_rev) {
                continue;
            }
            let Some((rec_id, rec_end, rec_inst, rec_inh, rec_keep)) = self.paint.keep.or_init().leaf_splice_info(i) else {
                ok = false; break;
            };
            let Some(&slot) = self.paint.fast.get().and_then(|fast| fast.shape_slots.get(&n.id)) else { ok = false; break };
            let Some(inh) = self.paint.inh_scratch.get(i).copied() else { ok = false; break };
            let in_cached_subtree = self.tree.has_cache
                && self.paint.cache_inside_scratch.get(i).copied().unwrap_or(true);
            // `slot.in_open_layer` is safe for zero-shift overwrites: turned, blurred, cached,
            // retained, open-cycle, and self-isolated layers are rejected in this condition,
            // folded ancestor layers clear `rec_keep` via `unmark_after`, `slot.emit`/`slot.post`
            // replay exact post-layer clip/fade/rounded/`layer_round`, and `arm_loop_inline` /
            // `prepare_ui` re-render plain touched layer scopes (or fall back to `Damage::plan`
            // for shader/mask/motion-blur/scroll-fade-blur scopes).
            if rec_id != n.id || rec_end as usize != i + 1 || !slot.painted || !rec_keep
                || slot.epoch != n.epoch || slot.inh != rec_inh || slot.scale_bits != scale_bits
                || slot.srgb != srgb || slot.in_open_cycle
                || slot.in_retained_capture || slot.isolate_sensitive
                || slot.emit.direct_turn.is_some() || !slot.emit.cover_is_none
                || self.paint.inh_mod_of(&inh).turn != 0 || inh.in_cache() || inh.skip_paint() || inh.anchor_hidden()
                || self.paint.inh_cold_of(&inh).blur != 0.0 || in_cached_subtree
                || !self.scene.presented(n.id).is_some_and(|p| p.draw.to_bits() == slot.emit.draw.to_bits())
                || self.scene.get(n.id, P_TRIM) != slot.emit.trim
            {
                ok = false; break;
            }
            let (Some(base_start), Some(base_end)) = (
                rec_inst[0].checked_add(slot.rel_inst[0]).map(|v| v as usize),
                rec_inst[0].checked_add(slot.rel_inst[1]).map(|v| v as usize),
            ) else {
                ok = false; break;
            };
            if base_start > base_end || base_end > rec_inst[1] as usize || rec_inst[1] as usize > base_len {
                ok = false; break;
            }
            let old_len = base_end - base_start;
            let (abs_start, abs_end) = if retained_active {
                let Some(bridge) = self.paint.present.as_deref() else { ok = false; break };
                if old_len == 0 {
                    (0, 0)
                } else {
                    if !bridge.shifts.range_is_contiguous(base_start, base_end) { ok = false; break; }
                    let cs = bridge.shifts.offset_for(base_start as u32) as usize;
                    let ce = cs.saturating_add(old_len);
                    if ce > inst_len { ok = false; break; }
                    (cs, ce)
                }
            } else {
                (base_start, base_end)
            };
            if self.paint.spatial.cur_sid_of(i) != 0 || self.paint.keep.or_init().cycles.shape_conflicts_with_step_slots(i, abs_start, abs_end) {
                ok = false; break;
            }
            let base_insts = if retained_active {
                self.paint.present.as_deref().map_or(self.instances.as_slice(), |b| b.base_instances.as_slice())
            } else {
                self.instances.as_slice()
            };
            // Reject a lone primitive directly wrapped by `KIND_LAYER..KIND_LAYER_END` because
            // `apply_rounded_clip_to_instance` (`residual_clip_radii`) can flip `inst.fade[3]`
            // between zero and non-zero, changing `end_layer`'s `primitives == 1` fold decision.
            // Multi-primitive (`old_len >= 2`) layers never fold on `delta == 0`.
            let wrapped_single_in_layer = old_len == 1
                && base_start > 0
                && base_insts.get(base_start - 1).is_some_and(|q| q.kind() == Some(crate::render::Kind::Layer))
                && base_insts.get(base_end).is_some_and(|q| q.kind() == Some(crate::render::Kind::LayerEnd));
            if wrapped_single_in_layer {
                ok = false; break;
            }
            let spare = spares.remove(&n.id);
            let (spliced_rev, new_shape) = sb.resolve_staged_into(slot.emit.shape_size, s, mode, spare);
            if new_shape.as_deref().is_some_and(shape_uses_outlines) {
                recycle_staged_shape(&mut spares, n.id, new_shape);
                ok = false; break;
            }
            let new_overlaps = new_shape.as_deref().is_some_and(crate::Shape::overlaps);
            let scratch_start = scratch.len();
            let shape_flags = new_shape
                .as_deref()
                .map_or_else(Default::default, |shape| emit_shape_instances(&mut scratch, shape, &slot.emit, s, srgb, None));
            let scratch_end = scratch.len();
            let has_outline_glyph = scratch[scratch_start..scratch_end]
                .iter()
                .any(|q| q.kind() == Some(crate::render::Kind::Glyph) && q.radii[3] > 0.0);
            if has_outline_glyph || scratch_end - scratch_start != old_len {
                recycle_staged_shape(&mut spares, n.id, new_shape);
                ok = false; break;
            }
            apply_shape_post(&mut scratch[scratch_start..scratch_end], &slot.post, srgb);
            if slice_overlaps_host_dot_cycles(
                &scratch[scratch_start..scratch_end],
                self.paint.host_dot_cycles(),
            ) || slice_overlaps_host_carets(
                &scratch[scratch_start..scratch_end],
                self.paint.host_carets(),
            ) {
                recycle_staged_shape(&mut spares, n.id, new_shape);
                ok = false; break;
            }
            patches.push(LoopShapePatch {
                node_idx: i, node_id: n.id, node_epoch: n.epoch, rev: spliced_rev,
                shape_size: slot.emit.shape_size, staged_shape: new_shape, new_overlaps,
                shape_flags, abs_start, abs_end, scratch_start, scratch_end, mark: slot.post.mark,
            });
        }

        self.clear_versioned_shape_frame_revs();
        if !ok {
            for p in patches {
                recycle_staged_shape(&mut spares, p.node_id, p.staged_shape);
            }
            scratch.clear();
            if scratch.capacity() > 0 || spares.capacity() > 0 {
                let fast = self.paint.fast.or_insert();
                if scratch.capacity() > 0 { fast.splice_scratch = scratch; }
                if spares.capacity() > 0 { fast.staged_shape_spares = spares; }
            }
            return Err("versioned shape changed");
        }
        if spares.capacity() > 0 { self.paint.fast.or_insert().staged_shape_spares = spares; }
        Ok(LoopShapePlan { patches, scratch })
    }

    /// Writes planned same-length shape splices into `predicted` for `RUNE_LOOP_CHECK=1` and
    /// restores the reusable scratch buffer and staged shape spares without mutating runtime state
    /// or builder caches.
    fn predict_loop_shape_splices_impl(
        &mut self,
        mut plan: LoopShapePlan,
        predicted: &mut [Instance],
    ) {
        for p in plan.patches {
            let new_slice = &plan.scratch[p.scratch_start..p.scratch_end];
            if !new_slice.is_empty() {
                predicted[p.abs_start..p.abs_end].copy_from_slice(new_slice);
            }
            if let Some(rc) = p.staged_shape.and_then(take_recyclable_shape_spare) {
                self.paint.fast.or_insert().staged_shape_spares.insert(p.node_id, rc);
            }
        }
        plan.scratch.clear();
        if plan.scratch.capacity() > 0 { self.paint.fast.or_insert().splice_scratch = plan.scratch; }
    }

    /// Commits planned same-length shape splices into `self.instances` inside `loop_step`,
    /// publishes staged shapes into `ShapeBuilder`, records spliced ranges on `CyclePaint` so a
    /// missed drawable never desyncs `held` while keeping `held_paint` valid for `arm_loop_inline`,
    /// and restores the reusable scratch buffer.
    fn apply_loop_shape_splices_impl(
        &mut self,
        mut plan: LoopShapePlan,
    ) {
        let s = self.env.scale;
        for p in &mut plan.patches {
            let new_slice = &plan.scratch[p.scratch_start..p.scratch_end];
            if !new_slice.is_empty() {
                self.instances[p.abs_start..p.abs_end].copy_from_slice(new_slice);
                self.paint
                    .keep.or_insert()
                    .cycles
                    .record_spliced_shape_range((p.abs_start as u32)..(p.abs_end as u32));
                if self.track_marks {
                    self.marks[p.abs_start..p.abs_end].fill(p.mark);
                    if p.mark != 0 { self.paint.has_compositor_markers = true; }
                }
            }
            if let Some(slot) = self.paint.fast.get_mut().and_then(|fast| fast.shape_slots.get_mut(&p.node_id)) {
                slot.had_overlaps = p.new_overlaps;
            }
            self.paint.fast.or_insert().record_painted_rev(p.node_id, p.node_epoch, p.rev);
            self.apply_keep_leaf_splice(p.node_idx, 0, new_slice, p.rev, p.shape_flags);
            let staged = p.staged_shape.take();
            let evicted = if let Some(sb) = self.tree.get_node(p.node_idx)
                .and_then(|n| n.vis.cold.get())
                .and_then(|vc| vc.shape_builder.as_ref())
            {
                sb.commit_staged_returning(p.shape_size, s, p.rev, staged)
            } else {
                staged
            };
            if let Some(rc) = evicted.and_then(take_recyclable_shape_spare) {
                self.paint.fast.or_insert().staged_shape_spares.insert(p.node_id, rc);
            }
        }
        if !plan.patches.is_empty() {
            // Keep `cycles.paint` unchanged so `Renderer::arm_loop_inline` keeps matching
            // `held_paint` instead of falling back to full `Damage::plan`; missed-drawable safety
            // is preserved by re-including `cycles.spliced_shape_ranges` in `patched` until the
            // next full paint or `bump_paint`. Preserve `upload_prefix` for the enclosing loop step.
            if let Some(fast) = self.paint.fast.get_mut() { fast.clear_idle_stamp(); }
        }
        plan.scratch.clear();
        if plan.scratch.capacity() > 0 { self.paint.fast.or_insert().splice_scratch = plan.scratch; }
        if self.has_dirty_active_shape() {
            self.frame.live.waker().notify();
            if !self.frame.live.visible() { self.frame.live.set(); }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentShapePatchCoreExt {
    fn finish_versioned_shape_slot(&mut self, i: usize, eff_brightness: f32, eff_color_matrix: Option<crate::color_matrix::ColorMatrix>, fade: [f32; 4], fade_origin: [f32; 4], clip: [f32; 4], rounded: Option<[f32; 4]>, layer_round: Option<([f32; 4], [f32; 4])>, mark: u32, isolate: bool, own_faded: bool, in_open_layer: bool);
    fn prune_versioned_shape_slots(&mut self);
    fn prune_versioned_shape_slots_cold(&mut self);
    #[cfg(any(test, feature = "test-helpers"))]
    fn last_repaint_spliced(&self) -> bool;
    fn splice_frame_preconditions(&self) -> bool;
    fn quiet_splice_frame_preconditions(&self) -> bool;
    fn loop_shape_splice_preconditions(&self) -> bool;
    fn plan_loop_shape_splices_impl(&mut self) -> Result<LoopShapePlan, &'static str>;
    fn predict_loop_shape_splices_impl(&mut self, plan: LoopShapePlan, predicted: &mut [Instance]);
    fn apply_loop_shape_splices_impl(&mut self, plan: LoopShapePlan);
}

struct LoopShapePatch {
    node_idx: usize,
    node_id: NodeId,
    node_epoch: u32,
    #[doc(hidden)] pub rev: u64,
    shape_size: [f32; 2],
    staged_shape: Option<std::rc::Rc<crate::Shape>>,
    new_overlaps: bool,
    shape_flags: crate::runtime::paint::shape::ShapeEmitFlags,
    abs_start: usize,
    abs_end: usize,
    scratch_start: usize,
    scratch_end: usize,
    mark: u32,
}

/// Validated zero-shift in-place splice plan for dirty `El::shape_with_rev` leaves in `loop_step`.
#[doc(hidden)] pub struct LoopShapePlan {
    patches: Vec<LoopShapePatch>,
    scratch: Vec<Instance>,
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
impl LoopShapePlan {
    /// Invokes `f` for each validated in-place splice instance range planned for this step.
    #[inline]
    #[doc(hidden)] pub fn for_each_range(&self, mut f: impl FnMut(std::ops::Range<usize>)) {
        for p in &self.patches {
            f(p.abs_start..p.abs_end);
        }
    }
}
