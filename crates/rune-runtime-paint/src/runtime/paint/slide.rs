//! Loop-only steps for horizontal `LoopSpec::slide` tracks:
//! - Counter-sliding shimmers (`El::clip_fade` on a `LoopSpec::slide`, whose only child slides
//!   the other way): the content stays stationary, so a step updates only `clip` and `fade`.
//! - Translating marquees (`slide/marquee.rs`, a sideways `LoopSpec::slide` child inside a
//!   stationary clipped / `clip_fade` viewport): `clip` and `fade` stay stationary, and
//!   `loop_step` shifts the recorded subtree's instances in place by the exact snapped horizontal
//!   device-pixel delta.
//!
//! Any step that would enter a flat `Easing::Piecewise` dwell segment, show or hide a node or
//! glyph, cross the text-rounding origin, or otherwise change what an ordinary paint emits
//! returns `Err` so the host runs an ordinary frame.

use std::ops::Range;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;
use crate::runtime::paint::helpers::{self, sideways_slide as sideways};

#[path = "slide/marquee.rs"]
#[doc(hidden)] pub mod marquee;

/// Maximum recorded glyphs inside a `SlideKind::Counter` eligible for stationary outer-clip
/// culling (still carrying the moving sheen `clip` and `fade` per glyph).
#[doc(hidden)] pub const COUNTER_SLIDE_MAX_GLYPHS: usize = 128;

#[doc(hidden)] pub struct Slide {
    #[doc(hidden)] pub window: usize,
    /// One past the recorded subtree, in node order.
    #[doc(hidden)] pub end: usize,
    #[doc(hidden)] pub instances: Range<usize>,
    /// The slide offset this paint drew `window` at (points).
    painted: [f32; 2],
    /// Display scale.
    #[doc(hidden)] pub s: f32,
    /// Outer clip, fade widths, and fade origins (`Counter`), or stationary inherited clip/fade (`Marquee`).
    outer: [[f32; 4]; 3],
    #[doc(hidden)] pub vp: [f32; 4],
    /// Range into `CyclePaint::slide_shown`: `(drawn_px, was_seen)` per tracked node.
    shown: Range<usize>,
    /// Range into `CyclePaint::slide_glyphs`: `(quad_px, drew)` per visited glyph.
    #[doc(hidden)] pub glyphs: Range<usize>,
    /// Its instances match this record: verified once on the first step after paint.
    #[doc(hidden)] pub checked: Option<bool>,
    /// Precomputed at record time: true if any node whose `paint.drawn` moves with this slide
    /// carries a `key` or `trace_name` (window for `Counter`; `window..end` for `Marquee`).
    #[doc(hidden)] pub has_rewind_target: bool,
    kind: SlideKind,
}

enum SlideKind {
    Counter {
        counter: usize,
        /// The window's anchor rect (points, ancestors' scale applied) at `offset`.
        rect: [f32; 4],
        offset: [f32; 2],
        /// Its top and bottom (pixels), snapped as a still box's.
        y: [f32; 2],
        /// Sum of window and counter offsets at paint time, which cancels to keep content still.
        net: [f32; 2],
        /// Points of rect per offset point (an ancestor's scale).
        k: f32,
        /// Exact `f64` layout X origin (without `painted[0]`) and unquantized width captured at
        /// paint time, plus parent translation/anchor state for exact `paint.drawn[window]` math.
        base_x64: f64,
        exact_w: f32,
        parent_dx: f32,
        anchor_x: f32,
        anchor_to_x: f32,
        unscaled_2d: bool,
        snap_disabled: bool,
        can_update_drawn: bool,
        counter_has_rewind_target: bool,
        /// Laid-out size on the grid, which paint lands a rect's size on.
        size: [f32; 2],
        /// Its own fade widths (pixels).
        own: [f32; 4],
        /// Which axes this sliding window clips (`Both`, `X`, or `Y`).
        axes: crate::el::ClipAxes,
        spatial_id: u16, spatial_scroll: Option<(NodeId, [u64; 3])>,
    },
    Marquee {
        /// Whole-pixel snap `(painted[0] * s + 0.5).floor()` emitted during ordinary paint.
        painted_snap: f32,
        /// Whole-pixel snap currently reflected in `RuntimeCore::instances`.
        applied_snap: f32,
        /// Horizontal offset (points) currently reflected in `Scene::exact_x_f64`.
        scene_x: f32,
        /// Packed fade of boxes under the stationary viewport (`pack_fade(fade, origin, clip)`).
        fade_exact: [u32; 4],
        /// Packed fade used by cached text quads (`pack_fade(fade, clip, clip)`).
        fade_text: [u32; 4],
    },
}

impl Slide {
    /// How many `MotionState` loop tracks this record accounts for.
    #[inline]
    #[doc(hidden)] pub fn loop_count(&self) -> usize {
        match self.kind {
            SlideKind::Counter { .. } => 2,
            SlideKind::Marquee { .. } => 1,
        }
    }

    /// Whether node index `i` is driven by this slide record.
    #[inline]
    #[doc(hidden)] pub fn owns_node(&self, i: usize) -> bool {
        match self.kind {
            SlideKind::Counter { counter, .. } => self.window == i || counter == i,
            SlideKind::Marquee { .. } => self.window == i,
        }
    }

    /// Whether `id` is any node in this slide's subtree (`window..end`).
    #[inline]
    #[doc(hidden)] pub fn owns_subtree_id(&self, tree: &types::TreeState, id: NodeId) -> bool {
        if tree.topo_is_synced() {
            tree.slot_of_id(id).is_some_and(|j| tree.is_present(self.window) == tree.is_present(j) && tree.contains_descendant(self.window, j))
        } else {
            self.end <= tree.slot_cap() && (self.window..self.end).any(|j| tree.is_alive(j) && tree.node(j).id == id)
        }
    }

    /// Stationary outer clip `[x0, y0, x1, y1]` when this slide is a `SlideKind::Counter`.
    #[inline]
    #[doc(hidden)] pub fn counter_outer_clip(&self) -> Option<[f32; 4]> {
        matches!(self.kind, SlideKind::Counter { .. }).then_some(self.outer[0])
    }

    #[inline] pub(crate) fn spatial_scroll(&self) -> Option<(u16, NodeId, [u64; 3])> {
        match self.kind { SlideKind::Counter { spatial_id, spatial_scroll: Some((id, off)), .. } if spatial_id != 0 => Some((spatial_id, id, off)), _ => None }
    }
    #[inline] pub(crate) fn set_spatial_raw_y(&mut self, raw: u64) { if let SlideKind::Counter { spatial_scroll: Some((_, off)), .. } = &mut self.kind { off[2] = raw; } }

    /// Whether `apply_slides` can update `paint.drawn` bit-identically to a full `build()` pass.
    #[inline] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn can_update_drawn(&self) -> bool {
        match self.kind {
            SlideKind::Counter { can_update_drawn, .. } => can_update_drawn,
            SlideKind::Marquee { .. } => true,
        }
    }

    /// Appends node indices in this slide whose `paint.drawn` moved and that carry a `Rewind` tag.
    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn push_rewind_nodes(&self, tree: &types::TreeState, out: &mut Vec<usize>) {
        if !self.has_rewind_target {
            return;
        }
        match self.kind {
            SlideKind::Counter { .. } => {
                let n = tree.node(self.window);
                if n.key.is_some() || n.trace_name.is_some() {
                    out.push(self.window);
                }
            }
            SlideKind::Marquee { .. } => {
                let mut sub = helpers::SameBandSubtree::new(tree, self.window);
                while let Some(j) = sub.next(tree) {
                    let n = tree.node(j);
                    if n.key.is_some() || n.trace_name.is_some() {
                        out.push(j);
                    }
                }
            }
        }
    }
}

/// What a step writes into a `Slide`'s instances and `paint.drawn`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum SlidePose {
    Counter { clip: [f32; 4], fade: [u32; 4], ow_x: f32 },
    Marquee { target_snap: f32, ow_x: f32 },
}

/// Exact horizontal `paint.drawn` `[x, w]` (points) for a sideways-sliding node at slide offset
/// `ow_x`, matching `Scene::present` (`shown_x64`, `snap_rect`) + `build.rs` (`snap_disabled`,
/// `raw_edges + pinh.dx`, 2D `unscaled` ancestor scale, 1/32-px residual snap, and `r_exact / s`).
#[inline]
#[allow(clippy::too_many_arguments)]
fn slide_drawn_x(
    base_x64: f64,
    exact_w: f32,
    ow_x: f32,
    parent_dx: f32,
    k: f32,
    anchor_x: f32,
    anchor_to_x: f32,
    unscaled_2d: bool,
    snap_disabled: bool,
    local_w: f32,
    s: f32,
) -> [f32; 2] {
    let shown_x0 = (base_x64 + f64::from(ow_x)) as f32;
    let shown_x1 = shown_x0 + exact_w;
    let (e0, e2) = if snap_disabled {
        (shown_x0, shown_x1)
    } else {
        let p_rect = rune_motion::Rect::from_edges(grid(shown_x0, s), 0.0, grid(shown_x1, s), 0.0);
        let edges = p_rect.edges();
        (edges[0], edges[2])
    };
    let raw0 = e0 + parent_dx;
    let raw2 = e2 + parent_dx;
    let (x0, mut x1) = if unscaled_2d {
        (raw0, raw2)
    } else {
        (anchor_to_x + (raw0 - anchor_x) * k, anchor_to_x + (raw2 - anchor_x) * k)
    };
    if !snap_disabled {
        let target = grid(local_w, s);
        if ((x1 - x0) - target).abs() * s < 1.0 / 32.0 {
            x1 = x0 + target;
        }
    }
    let rx0 = if snap_disabled { x0 * s } else { grid(x0, s) * s };
    let rx1 = (if snap_disabled { x1 * s } else { grid(x1, s) * s }).max(rx0);
    [rx0 / s, (rx1 - rx0) / s]
}

/// Where a sliding window is posed from, kept across paints while its laid-out place holds: its
/// rect (points) at a slide offset, and the rect's points per offset point, scale and grid size.
/// Paint and a loop-only step both pose the window from it at the offset they draw (`pose_rect`),
/// so the two reach one number for the same offset. Posed from each paint's own rect instead,
/// they would reach it by different float sums (the scene's layout origin plus offset, then the
/// ancestors' translation; against the last paint's rect plus the offset's change), which land a
/// grid step apart where the offset sits on a grid line's half.
#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct Anchor {
    node: rune_motion::NodeId,
    #[doc(hidden)] pub rect: [f32; 4],
    offset: [f32; 2],
    k: f32,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub size: [f32; 2],
    /// Its top and bottom as paint snapped them (pixels): across the slide it sits where a still
    /// box does, on whole pixels, as on every other platform.
    #[doc(hidden)] pub y: [f32; 2],
}

/// The window's rect in pixels at slide offset `ow` (points), posed from `a`.
fn pose_rect(a: &Anchor, ow: [f32; 2]) -> [f32; 4] { posed(a.rect, a.offset, a.k, a.s, a.size, a.y, ow) }

/// Along the slide, on paint's 1/64-pixel grid, moved by the offset's change from `at` (points);
/// across it, `y`.
fn posed(at: [f32; 4], offset: [f32; 2], k: f32, s: f32, size: [f32; 2], y: [f32; 2], ow: [f32; 2]) -> [f32; 4] {
    let d = [(ow[0] - offset[0]) * k, (ow[1] - offset[1]) * k];
    let mut rect = [at[0] + d[0], at[1] + d[1], at[2] + d[0], at[3] + d[1]];
    for axis in 0..2 {
        if ((rect[axis + 2] - rect[axis]) - size[axis]).abs() * s < 1.0 / 32.0 {
            rect[axis + 2] = rect[axis] + size[axis];
        }
    }
    let r = rect.map(|v| grid(v, s) * s);
    [r[0], y[0], r[2], y[1]]
}

/// One past node `i`'s subtree: nodes go depth first, so the first node after it whose parent
/// comes before `i`.
#[inline]
#[doc(hidden)] pub fn subtree_end(tree: &types::TreeState, i: usize) -> usize {
    helpers::tree_subtree_end_excl(tree, i)
}

fn slides(spec: Option<&rune_motion::LoopSpec>) -> bool {
    matches!(
        spec.map(|l| l.kind),
        Some(
            rune_motion::LoopKind::Slide { .. }
                | rune_motion::LoopKind::SlideEased { .. }
                | rune_motion::LoopKind::SlidePaced { .. }
        )
    )
}

/// Paint's test for whether a box at `r` (x0, y0, x1, y1) under `clip` shows (`build`).
fn shows(r: [f32; 4], clip: [f32; 4], vp: [f32; 4]) -> bool {
    let m = 2.0;
    clip[2] > clip[0] && clip[3] > clip[1]
        && r[2] >= clip[0].max(vp[0]) - m && r[0] <= clip[2].min(vp[2]) + m
        && r[3] >= clip[1].max(vp[1]) - m && r[1] <= clip[3].min(vp[3]) + m
}

fn spatial_counter_scope(sp: &spatial::SpatialTree) -> Option<(u16, NodeId, [u64; 3])> {
    let &[(_, sid)] = sp.active_stack.as_slice() else { return None };
    if sid == 0 || sp.needs_retry || sp.active_rigid_sid().is_some() || sp.active_cull_local_rect().is_none() { return None; }
    let e = sp.entries.get(usize::from(sid)).filter(|e| e.parent == 0 && e.is_scroll() && !e.has_soft_fade && e.snap_int == [true, true])?;
    Some((sid, e.node_id, [(-e.offset_pt[0] + 0.0).to_bits(), (e.base_y_pt - e.offset_pt[1] + 0.0).to_bits(), u64::MAX]))
}

impl PaintStateSlideExt for paint_state::PaintState {
    /// Node `i`'s loop glides: its edges land where the slide puts them, not on whole pixels, as
    /// a browser's compositor moves a transformed layer, so that a loop-only step (which moves
    /// only the clip and soft edges) and an ordinary frame draw the same picture. Only for what a
    /// step can move, on desktop targets (where `loop_step` runs): a window sliding sideways over
    /// content that slides back inside it, and that content. What the content holds still snaps.
    /// Any other slide, and every slide on the web, snaps as before. So does a pair reduced
    /// motion holds either half of (`LoopTrack::held`): both halves run, or neither glides, asked
    /// of the window and of its content alike, so a pair with one essential half is drawn by
    /// ordinary frames.
    #[inline]
    fn slide_glides(
        tree: &types::TreeState,
        motion: &crate::runtime::tracks::MotionState,
        reduced_motion: bool,
        i: usize,
    ) -> bool {
        if cfg!(target_arch = "wasm32") || motion.loops_is_empty() { return false; }
        let n = tree.node(i);
        if !slides(n.looping.as_deref()) || !motion.has_loop(n.id) { return false; }
        let window = if Self::slide_pair(tree, motion, i) { Some(i) } else { n.parent().filter(|&p| helpers::is_first_child(tree, p, i) && Self::slide_pair(tree, motion, p)) };
        window.is_some_and(|w| !motion.loop_held(tree.node(w).id, reduced_motion) && helpers::tree_sole_child(tree, w).is_some_and(|c| !motion.loop_held(tree.node(c).id, reduced_motion)))
    }

    /// Node `i` is a window a step could move, by its shape alone: it clips and slides sideways,
    /// and its only child holds everything under it and slides back, sideways. Shape only (never
    /// whether reduced motion holds a half, which `slide_glides` asks), decided before paint: a
    /// pair `slide_fits` then refuses (in a layer, over input, out of sight) still glides, drawn
    /// by ordinary frames, so its picture doesn't change with whether a step ran.
    #[inline]
    fn slide_pair(tree: &types::TreeState, motion: &crate::runtime::tracks::MotionState, i: usize) -> bool {
        helpers::is_slide_pair(tree, motion, i)
    }

    /// Parent index of a counter-sliding shimmer child inside a `slide_pair` window.
    #[inline]
    fn slide_counter_parent_in(tree: &types::TreeState, motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize> {
        if motion.loops_is_empty() || !sideways(tree.node(i).looping.as_deref()) { return None; }
        tree.node(i).parent().filter(|&p| helpers::is_first_child(tree, p, i) && Self::slide_pair(tree, motion, p))
    }

    /// Slice-backed compatibility wrapper retained for external callers.
    #[inline]
    fn slide_counter_parent(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize> {
        let p = nodes.get(i).and_then(Node::parent)?;
        if motion.loops_is_empty() || p + 1 != i || !sideways(nodes[i].looping.as_deref()) || !sideways(nodes[p].looping.as_deref()) || nodes[p].vis.clip.is_none() || !motion.has_loop(nodes[p].id) || !motion.has_loop(nodes[i].id) { return None; }
        let is_desc = |anc: usize, mut cur: usize| {
            for _ in 0..nodes.len() {
                let Some(pr) = nodes.get(cur).and_then(Node::parent) else { return false };
                if pr == anc { return true; } else if pr == cur { return false; }
                cur = pr;
            }
            false
        };
        let end = |r: usize| (r + 1..nodes.len()).find(|&j| !is_desc(r, j)).unwrap_or(nodes.len());
        (end(i) == end(p)).then_some(p)
    }

    /// Paint reached node `i`: a window whose subtree it has passed is complete.
    fn slide_node_opens(&mut self, i: usize, instances_len: usize, scale: f32) {
        let c = &mut self.keep.or_insert().cycles;
        c.opened = (i, instances_len);
        // A subtree paints in one run, in tree order or the layers' (`update_layer_paint_order`),
        // as long as nothing in it is lifted or raised out to paint later.
        if c.open.is_some_and(|k| i < c.slides[k].window || i >= c.slides[k].end) {
            self.close_slide(instances_len, scale);
        }
    }

    /// The rect, in pixels, that sliding window `i` clips and fades what it holds with: drawn at
    /// `exact` (`rect` in points, `k` points per offset point) and snapped to `r` as a still box
    /// is. Across the slide, `r`'s top and bottom; along it, posed from its anchor, kept from an
    /// earlier paint while its top and bottom hold and this paint's exact edges land within a grid
    /// step of the anchor's pose (its laid-out place held), else anchored here. Any other node
    /// keeps `r`.
    #[allow(clippy::too_many_arguments)]
    fn slide_anchor(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        s: f32,
        reduced_motion: bool,
        i: usize,
        rect: [f32; 4],
        exact: [f32; 4],
        r: [f32; 4],
        k: f32,
    ) -> [f32; 4] {
        if !Self::slide_glides(tree, motion, reduced_motion, i) || !Self::slide_pair(tree, motion, i) { return r; }
        let n = tree.node(i);
        let ow = scene_access::get_offset_or_zero(scene, n.id);
        let ow = [ow.x, ow.y];
        let here = Anchor { node: n.id, rect, offset: ow, k, s, size: { let (w, h) = geom.size(n); [grid(w, s), grid(h, s)] }, y: [r[1], r[3]] };
        let c = &mut self.keep.or_insert().cycles;
        let kept = c.anchors.iter().copied().find(|a| a.node == here.node && (a.k, a.s, a.size, a.y) == (here.k, here.s, here.size, here.y)
            && { let p = pose_rect(a, ow); [0, 2].iter().all(|&e| (p[e] - exact[e]).abs() <= 1.0 / 64.0 + 1e-4) });
        let a = kept.unwrap_or(here);
        c.next_anchors.push(a);
        c.anchor = Some((i, a));
        pose_rect(&a, ow)
    }

    /// Node `i` clipped what it holds to `r` under `outer` (clip, fade widths, fade origins),
    /// from `rect` (points) at `k` points of rect per point of offset and ancestors' scale `sc`:
    /// recorded if it is a sliding window a loop-only step can move.
    #[allow(clippy::too_many_arguments)]
    fn note_slide(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances_len: usize,
        s: f32,
        viewport: (f32, f32),
        reduced_motion: bool,
        root_inh: Inh,
        i: usize,
        outer: [[f32; 4]; 3],
        rect: [f32; 4],
        r: [f32; 4],
        (k, sc): (f32, f32),
    ) {
        if !Self::slide_glides(tree, motion, reduced_motion, i) { return; }
        let vp = self.spatial.active_cull_vp([0.0, 0.0, viewport.0 * s, viewport.1 * s]);
        let (counter, end, f) = match self.slide_fits(tree, geom, motion, scene, instances_len, root_inh, i, r, outer[0], vp) {
            Ok(fits) => fits,
            Err(why) => { self.keep.or_insert().cycles.missed = Some(why); return; }
        };
        let n = tree.node(i);
        let off = |j: usize| scene_access::get_offset_or_zero(scene, tree.node(j).id);
        let (ow, oc) = (off(i), off(counter));
        let parent = n.parent().map_or(root_inh, |p| self.inh_scratch[p]);
        let pcold = self.inh_cold_of(&parent);
        let (parent_dx, anchor_x, anchor_to_x) = (parent.dx, pcold.anchor[0], pcold.anchor_to[0]);
        let unscaled_2d = (k - 1.0).abs() <= 1e-5 && pcold.anchor == pcold.anchor_to;
        let snap_disabled = parent.snap_off() || n.vis_flags.no_pixel_snap();
        let sctx = scene_access::SceneReadCtx::from_geom(tree, geom, scene);
        let exact_x64 = scene_access::exact_x_f64(sctx, n.id);
        let exact_r = scene_access::exact_rect(sctx, n.id);
        let presented_scale_ok = scene_access::presented_at(sctx, i, n.id).is_some_and(|p| (p.transform.scale.x - 1.0).abs() <= 1e-5);
        let screen_units_ok = !n.vis.resolve_screen_units(pcold.screen_units).screen_text && !n.vis.screen_box();
        let can_update_drawn = exact_x64.is_some()
            && exact_r.is_some()
            && n.static_scale == 1.0
            && !n.scale_track()
            && n.live.is_empty()
            && crate::runtime::paint::build::pose::size_frac(scene, n)[0].is_none()
            && presented_scale_ok
            && screen_units_ok;
        let base_x64 = exact_x64.map_or(0.0, |x| x - f64::from(ow.x));
        let exact_w = exact_r.map_or(0.0, |er| er.w);
        let has_rewind_target = n.key.is_some() || n.trace_name.is_some();
        let counter_has_rewind_target = (counter..end).any(|j| { let m = tree.node(j); m.key.is_some() || m.trace_name.is_some() });
        // Posed from its anchor (`slide_anchor`, this paint's), else from this paint's own rect.
        let (rect, offset, y) = match self.keep.or_init().cycles.anchor { Some((j, a)) if j == i => (a.rect, a.offset, a.y), _ => (rect, [ow.x, ow.y], [r[1], r[3]]) };
        let (spatial_id, spatial_scroll) = spatial_counter_scope(&self.spatial).map_or((0, None), |(sid, id, off)| (sid, Some((id, off)))); let c = &mut self.keep.or_insert().cycles;
        let glyph_start = c.slide_glyphs.len();
        let shown_start = c.slide_shown.len();
        let slide = Slide {
            window: i,
            end,
            instances: instances_len..instances_len,
            painted: [ow.x, ow.y],
            s,
            outer,
            vp,
            shown: shown_start..shown_start,
            glyphs: glyph_start..glyph_start,
            checked: None,
            has_rewind_target,
            kind: SlideKind::Counter {
                counter, spatial_id, spatial_scroll,
                rect,
                offset,
                y,
                net: [ow.x + oc.x, ow.y + oc.y],
                k,
                base_x64,
                exact_w,
                parent_dx,
                anchor_x,
                anchor_to_x,
                unscaled_2d,
                snap_disabled,
                can_update_drawn,
                counter_has_rewind_target,
                size: { let (w, h) = geom.size(n); [grid(w, s), grid(h, s)] },
                own: n.vis.clip_axes.mask_fade(f).map(|v| (v * sc * s).clamp(-65504.0, 65504.0)),
                axes: n.child_clip_axes(),
            },
        };
        c.open = Some(c.slides.len());
        c.slides.push(slide);
    }

    /// Whether sliding node `i`, drawn at `r` under `clip`, is a window a step can move: its only
    /// child slides back and holds everything under it, nothing under it takes input, clips,
    /// blurs, sticks or moves on its own, and it shows. Its child, one past its subtree, and its
    /// fade widths; or why not.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn slide_fits(
        &self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances_len: usize,
        root_inh: Inh,
        i: usize,
        r: [f32; 4],
        clip: [f32; 4],
        vp: [f32; 4],
    ) -> Result<(usize, usize, [f32; 4]), &'static str> {
        let c = &self.keep.or_init().cycles;
        if !motion.flying.is_empty() { return Err("a slide while something flies"); }
        if self.spatial.has_open() && spatial_counter_scope(&self.spatial).is_none() { return Err("a slide in a spatial scope"); }
        if c.open.is_some() { return Err("a slide inside a slide"); }
        if c.open_cycle.is_some() { return Err("a slide inside a cycle"); }
        if c.opened != (i, instances_len) { return Err("a slide that draws itself"); }
        let n = tree.node(i);
        if n.vis.cold.get().is_some_and(|vc| vc.clip_fade_while_moving) { return Err("a slide with motion-gated fade"); }
        let Some(f) = n.vis.clip else { return Err("a slide that doesn't clip") };
        let Some(counter) = helpers::tree_sole_child(tree, i).filter(|&c| {
            slides(tree.node(c).looping.as_deref()) && motion.has_loop(tree.node(c).id)
        }) else { return Err("a slide whose child doesn't slide back") };
        if !sideways(n.looping.as_deref()) || !sideways(tree.node(counter).looping.as_deref()) { return Err("a slide up or down"); }
        if n.scroll.is_some() || self.row_h_at(i) >= 0.0 || self.row_mask_at(i) >= 0.0 { return Err("a slide that scrolls or folds"); }
        let parent = n.parent().map_or(root_inh, |p| self.inh_scratch[p]);
        let pcold = self.inh_cold_of(&parent);
        if parent.in_cache() || parent.skip_paint() || self.inh_mod_of(&parent).turn != 0 || pcold.rounded.is_some() || pcold.blur != 0.0 { return Err("a slide in a layer"); }
        let (mut end, mut sub) = (i, helpers::SameBandSubtree::new(tree, i));
        let mut still = true;
        while let Some(j) = sub.next(tree) {
            if j != end { return Err("a slide on a non-contiguous subtree"); }
            end = end.saturating_add(1);
            let m = tree.node(j);
            let plain = m.handlers.get().is_none() && m.focus.get().is_none() && !m.vis_flags.hit() && m.input.is_none() && m.sticky.is_none()
                && !m.collapsing() && m.elided.is_none()
                && m.vis.effect.is_none() && m.material.is_none() && m.native_view.is_none() && m.help.is_none()
                && m.text_spec().is_none_or(|t| !t.selectable && !t.truncate && !t.truncate_fade
                    && t.cold.helps.is_empty() && t.cold.span_hovers.is_empty() && t.cold.live.is_none() && t.cold.middle_truncate.is_none() && t.cold.middle_truncate_options.is_none() && t.cold.ellipsis.is_none() && t.cold.ellipsis_el.is_none()
                    && t.cold.pills.is_empty() && t.cold.inline_boxes.is_empty() && t.cold.line_widgets.is_empty())
                && m.above.is_none() && m.matched.is_none() && !m.vis_flags.raise();
            if !plain { return Err("a slide over input"); }
            still &= scene_access::presented_at(scene_access::SceneReadCtx::from_geom(tree, geom, scene), j, m.id).is_some_and(|p| p.blur == 0.0 && p.mask.is_none() && p.transform.rotate == 0.0) && !m.vis.has_affine() && !has_presented_3d(scene, m)
                && m.vis.clip_radius.is_none() && m.vis.clip_corners.is_none()
                && (j == i || (m.vis.clip.is_none() && m.scroll.is_none() && (j == counter || m.looping.is_none())));
        }
        if !still { return Err("a slide over clips or motion"); }
        if !shows([r[0], r[1], r[2].max(r[0]), r[3].max(r[1])], clip, vp) { return Err("a slide out of sight"); }
        Ok((counter, end, f))
    }

    /// The open window's subtree is painted: its instances, and what each node under it showed.
    fn close_slide(&mut self, len: usize, s: f32) {
        let Some(k) = self.keep.or_insert().cycles.open.take() else { return };
        let (drawn, seen) = (&self.drawn, &self.seen);
        let c = &mut self.keep.or_insert().cycles;
        let sl = &mut c.slides[k];
        sl.instances.end = len;
        let shown_start = c.slide_shown.len();
        let first = match sl.kind {
            SlideKind::Counter { .. } => sl.window + 1,
            SlideKind::Marquee { .. } => sl.window,
        };
        for j in first..sl.end {
            let at = drawn.get(j).map_or([0.0; 4], |d| [d[0] * s, d[1] * s, (d[0] + d[2]) * s, (d[1] + d[3]) * s]);
            c.slide_shown.push((at, seen.get(j).copied().unwrap_or(false)));
        }
        sl.shown = shown_start..c.slide_shown.len();
    }

    fn counter_pose(
        sl: &Slide,
        shown: &[([f32; 4], bool)],
        glyphs: &[([f32; 4], bool)],
        glyph_outer: &[bool],
        ow: [f32; 2],
    ) -> Option<([f32; 4], [u32; 4])> {
        let SlideKind::Counter { rect, offset, y, k, size, own, axes, .. } = sl.kind else { return None };
        let r = posed(rect, offset, k, sl.s, size, y, ow);
        if !shows([r[0], r[1], r[2].max(r[0]), r[3].max(r[1])], sl.outer[0], sl.vp) { return None; }
        let clip = axes.intersect(sl.outer[0], r);
        let (mut fade, mut origin) = (sl.outer[1], sl.outer[2]);
        if crate::runtime::paint::soft_edges::mixed_fade_overlap(fade, origin, clip, r, own) {
            return None;
        }
        inherit_fade(&mut fade, &mut origin, clip, r, own);
        if shown[sl.shown.clone()].iter().any(|&(at, was)| shows(at, clip, sl.vp) != was) { return None; }
        let outer_cull = [sl.outer[0][0], clip[1], sl.outer[0][2], clip[3]];
        if glyphs[sl.glyphs.clone()].iter().zip(&glyph_outer[sl.glyphs.clone()]).any(|(&(q, drew), &use_outer)| {
            let c = if use_outer { outer_cull } else { clip };
            (q[1] > c[3] || q[3] < c[1] || q[0] > c[2] || q[2] < c[0]) == drew
        }) {
            return None;
        }
        Some((clip, crate::render::pack_fade(fade, origin, clip)))
    }

    /// Computes each recorded slide's pose at animation time `t` into `CyclePaint::slide_poses`,
    /// reusing its buffer with zero allocations in steady state.
    #[allow(clippy::too_many_arguments)]
    fn slide_poses(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances: &[Instance],
        now_t: f64,
        reduced_motion: bool,
        rewind_active: bool,
        t: f64,
    ) -> Result<(), &'static str> {
        let at = |j: usize| -> Result<[f32; 2], &'static str> {
            let n = tree.node(j);
            let store = scene.store();
            let time = store.node_time(n.id) + (t - now_t) * f64::from(store.node_time_scale(n.id));
            if !motion.loop_active(n.id, time) {
                return Err("a slide stopped");
            }
            if motion.loop_track(n.id).is_some_and(|tr| tr.dwell_remaining(time).is_some()) {
                return Err("a slide dwelling");
            }
            let [x, y] = motion.loop_offset(n.id, time, reduced_motion).ok_or("a slide stopped")?;
            let x = if x != 0.0 && n.flow() == crate::el::Flow::Rtl && n.vis.mirror_rtl { -x } else { x };
            let (nw, nh) = geom.size(n); Ok([x * nw, y * nh])
        };
        let count = self.keep.or_init().cycles.slides.len();
        self.keep.or_insert().cycles.slide_poses.clear();
        for k in 0..count {
            if !self.slide_checked(k, instances) {
                return Err("a slide drew otherwise");
            }
            let c = &self.keep.or_init().cycles;
            let sl = &c.slides[k];
            let pose = match sl.kind {
                SlideKind::Counter { counter, net, counter_has_rewind_target, .. } => {
                    let ow = at(sl.window)?;
                    let oc = at(counter)?;
                    let dx_err = (ow[0] + oc[0] - net[0]).abs();
                    let dy_err = (ow[1] + oc[1] - net[1]).abs();
                    if dx_err > 1e-3 || dy_err > 1e-3 {
                        return Err("a slide's content moves");
                    }
                    if rewind_active && counter_has_rewind_target && (dx_err > 1e-5 || dy_err > 1e-5) {
                        return Err("rewind: slide");
                    }
                    let (clip, fade) = Self::counter_pose(sl, &c.slide_shown, &c.slide_glyphs, &c.slide_glyph_outer, ow)
                        .ok_or("a slide shows or hides something")?;
                    SlidePose::Counter { clip, fade, ow_x: ow[0] }
                }
                SlideKind::Marquee { .. } => {
                    let ow = at(sl.window)?;
                    let target_snap = marquee::pose(sl, &c.slide_shown, &c.slide_glyphs, ow)?;
                    SlidePose::Marquee { target_snap, ow_x: ow[0] }
                }
            };
            self.keep.or_insert().cycles.slide_poses.push(pose);
        }
        Ok(())
    }

    /// Slide `k`'s instances are what its record says: verified once per paint.
    fn slide_checked(&mut self, k: usize, instances: &[Instance]) -> bool {
        let c = &self.keep.or_init().cycles;
        let sl = &c.slides[k];
        if let Some(ok) = sl.checked { return ok; }
        let range = sl.instances.clone();
        let ok = range.end <= instances.len() && match sl.kind {
            SlideKind::Counter { spatial_id, .. } => Self::counter_pose(sl, &c.slide_shown, &c.slide_glyphs, &c.slide_glyph_outer, sl.painted).is_some_and(|(clip, fade)| {
                let here = &instances[range.clone()];
                here.iter().all(|q| q.spatial_id() == spatial_id && q.clip == clip && q.fade == fade && !matches!(q.kind(), Some(crate::render::Kind::Layer | crate::render::Kind::LayerEnd)))
                    && here.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).count() == c.slide_glyphs[sl.glyphs.clone()].iter().filter(|g| g.1).count()
            }),
            SlideKind::Marquee { fade_exact, fade_text, .. } => {
                marquee::checked(sl, &instances[range], &c.slide_glyphs[sl.glyphs.clone()], fade_exact, fade_text)
            }
        };
        self.keep.or_insert().cycles.slides[k].checked = Some(ok);
        ok
    }

    /// Writes each slide's computed pose into `predicted` for `RUNE_LOOP_CHECK=1`.
    fn predict_slides(&self, predicted: &mut [Instance]) {
        let c = &self.keep.or_init().cycles;
        for (sl, &pose) in c.slides.iter().zip(&c.slide_poses) {
            match (pose, &sl.kind) {
                (SlidePose::Counter { clip, fade, .. }, SlideKind::Counter { .. }) => {
                    for q in &mut predicted[sl.instances.clone()] {
                        q.clip = clip;
                        q.fade = fade;
                    }
                }
                (SlidePose::Marquee { target_snap, .. }, SlideKind::Marquee { applied_snap, .. }) => {
                    let step_dx = target_snap - *applied_snap;
                    if step_dx != 0.0 {
                        for q in &mut predicted[sl.instances.clone()] {
                            q.translate_geometry(step_dx, 0.0);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Applies each slide's computed pose into `instances`, keeps `paint.drawn` current for
    /// `Rewind` and hit/inspection tools, and appends patched indices.
    fn apply_slides(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        scene: &Scene,
        instances: &mut [Instance],
        patched: &mut Vec<u32>,
        scene_offset_current: bool,
    ) {
        let keep = self.keep.or_insert();
        let drawn = &mut self.drawn;
        let inh_scratch = &self.inh_scratch;
        let seen = &self.seen;
        let has_drawn = drawn.len() == tree.slot_cap();
        let has_inh = inh_scratch.len() == tree.slot_cap();
        let mut drawn_changed = false;
        let c = &mut keep.cycles;
        for (sl, &pose) in c.slides.iter_mut().zip(&c.slide_poses) {
            match (pose, &mut sl.kind) {
                (
                    SlidePose::Counter { clip, fade, ow_x },
                    SlideKind::Counter {
                        k,
                        base_x64,
                        exact_w,
                        parent_dx,
                        anchor_x,
                        anchor_to_x,
                        unscaled_2d,
                        snap_disabled,
                        can_update_drawn,
                        ..
                    },
                ) => {
                    for at in sl.instances.clone() {
                        let q = &mut instances[at];
                        q.clip = clip;
                        q.fade = fade;
                        patched.push(at as u32);
                    }
                    if *can_update_drawn && has_drawn {
                        let [dx0, dw] = slide_drawn_x(
                            *base_x64,
                            *exact_w,
                            ow_x,
                            *parent_dx,
                            *k,
                            *anchor_x,
                            *anchor_to_x,
                            *unscaled_2d,
                            *snap_disabled,
                            geom.w(tree.node(sl.window)),
                            sl.s,
                        );
                        if drawn[sl.window][0].to_bits() != dx0.to_bits()
                            || drawn[sl.window][2].to_bits() != dw.to_bits()
                        {
                            drawn[sl.window][0] = dx0;
                            drawn[sl.window][2] = dw;
                            drawn_changed = true;
                        }
                    }
                }
                (SlidePose::Marquee { target_snap, ow_x }, SlideKind::Marquee { applied_snap, scene_x, .. }) => {
                    drawn_changed |= marquee::apply(
                        sl.window..sl.end,
                        sl.instances.clone(),
                        sl.s,
                        (target_snap, ow_x, scene_offset_current),
                        applied_snap,
                        scene_x,
                        tree,
                        geom,
                        scene,
                        instances,
                        &mut keep.recs,
                        (has_drawn && has_inh).then_some(marquee::MarqueeDrawn {
                            drawn: drawn.as_mut_slice(),
                            inh_scratch: inh_scratch.as_slice(),
                            seen,
                        }),
                        patched,
                    );
                }
                _ => {}
            }
        }
        if drawn_changed {
            self.bump_drawn_gen();
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateSlideExt {
    fn slide_glides(tree: &types::TreeState, motion: &crate::runtime::tracks::MotionState, reduced_motion: bool, i: usize) -> bool;
    fn slide_pair(tree: &types::TreeState, motion: &crate::runtime::tracks::MotionState, i: usize) -> bool;
    fn slide_counter_parent_in(tree: &types::TreeState, motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize>;
    fn slide_counter_parent(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize>;
    fn slide_node_opens(&mut self, i: usize, instances_len: usize, scale: f32);
    fn slide_anchor(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, motion: &crate::runtime::tracks::MotionState, scene: &Scene, s: f32, reduced_motion: bool, i: usize, rect: [f32; 4], exact: [f32; 4], r: [f32; 4], k: f32) -> [f32; 4];
    fn note_slide(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, motion: &crate::runtime::tracks::MotionState, scene: &Scene, instances_len: usize, s: f32, viewport: (f32, f32), reduced_motion: bool, root_inh: Inh, i: usize, outer: [[f32; 4]; 3], rect: [f32; 4], r: [f32; 4], scales: (f32, f32));
    fn slide_fits(&self, tree: &types::TreeState, geom: types::NodeGeom<'_>, motion: &crate::runtime::tracks::MotionState, scene: &Scene, instances_len: usize, root_inh: Inh, i: usize, r: [f32; 4], clip: [f32; 4], vp: [f32; 4]) -> Result<(usize, usize, [f32; 4]), &'static str>;
    fn close_slide(&mut self, len: usize, s: f32);
    fn counter_pose(sl: &Slide, shown: &[([f32; 4], bool)], glyphs: &[([f32; 4], bool)], glyph_outer: &[bool], ow: [f32; 2]) -> Option<([f32; 4], [u32; 4])>;
    fn slide_poses(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, motion: &crate::runtime::tracks::MotionState, scene: &Scene, instances: &[Instance], now_t: f64, reduced_motion: bool, rewind_active: bool, t: f64) -> Result<(), &'static str>;
    fn slide_checked(&mut self, k: usize, instances: &[Instance]) -> bool;
    fn predict_slides(&self, predicted: &mut [Instance]);
    fn apply_slides(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, scene: &Scene, instances: &mut [Instance], patched: &mut Vec<u32>, scene_offset_current: bool);
}
