//! Loop-only steps for horizontal `LoopSpec::slide` tracks:
//! - Counter-sliding shimmers (`El::clip_fade` on a `LoopSpec::slide`, whose only child slides
//!   the other way): the content stays stationary, so a step updates only `clip` and `fade`.
//! - Translating marquees (a sideways `LoopSpec::slide` child inside a stationary clipped /
//!   `clip_fade` viewport): `clip` and `fade` stay stationary, and `loop_step` shifts the
//!   recorded subtree's instances in place by the exact snapped horizontal device-pixel delta.
//!
//! Any step that would enter a flat `Easing::Piecewise` dwell segment, show or hide a node or
//! glyph, cross the text-rounding origin, or otherwise change what an ordinary paint emits
//! returns `Err` so the host runs an ordinary frame.

use std::ops::Range;

use crate::render::Kind;

use super::*;

/// Maximum coordinate magnitude (device px) kept eligible for exact `f32` integer translation.
const MAX_MARQUEE_PX: f32 = 16_384.0;
/// Guard band around `x = 0` (device px) preventing glyph-rounding half-way sign flips.
const ZERO_CROSS_PAD: f32 = 8.0;

pub(in crate::runtime) struct Slide {
    pub(super) window: usize,
    /// One past the recorded subtree, in node order.
    pub(super) end: usize,
    pub(super) instances: Range<usize>,
    /// The slide offset this paint drew `window` at (points).
    painted: [f32; 2],
    /// Display scale.
    s: f32,
    /// Outer clip, fade widths, and fade origins (`Counter`), or stationary inherited clip/fade (`Marquee`).
    outer: [[f32; 4]; 3],
    vp: [f32; 4],
    /// Range into `CyclePaint::slide_shown`: `(drawn_px, was_seen)` per tracked node.
    shown: Range<usize>,
    /// Range into `CyclePaint::slide_glyphs`: `(quad_px, drew)` per visited glyph.
    pub(super) glyphs: Range<usize>,
    /// Its instances match this record: verified once on the first step after paint.
    checked: Option<bool>,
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
        /// Laid-out size on the grid, which paint lands a rect's size on.
        size: [f32; 2],
        /// Its own fade widths (pixels).
        own: [f32; 4],
    },
    Marquee {
        /// Whole-pixel snap `(painted[0] * s + 0.5).floor()` emitted during ordinary paint.
        painted_snap: f32,
        /// Whole-pixel snap currently reflected in `RuntimeCore::instances`.
        applied_snap: f32,
        /// Packed fade of boxes under the stationary viewport (`pack_fade(fade, origin, clip)`).
        fade_exact: [u32; 4],
        /// Packed fade used by cached text quads (`pack_fade(fade, clip, clip)`).
        fade_text: [u32; 4],
    },
}

impl Slide {
    /// How many `MotionState` loop tracks this record accounts for.
    #[inline]
    pub(super) fn loop_count(&self) -> usize {
        match self.kind {
            SlideKind::Counter { .. } => 2,
            SlideKind::Marquee { .. } => 1,
        }
    }

    /// Whether node index `i` is driven by this slide record.
    #[inline]
    pub(super) fn owns_node(&self, i: usize) -> bool {
        match self.kind {
            SlideKind::Counter { counter, .. } => self.window == i || counter == i,
            SlideKind::Marquee { .. } => self.window == i,
        }
    }
}

/// What a step writes into a `Slide`'s instances.
#[derive(Clone, Copy)]
pub(super) enum SlidePose {
    Counter([f32; 4], [u32; 4]),
    Marquee(f32),
}

/// Where a sliding window is posed from, kept across paints while its laid-out place holds: its
/// rect (points) at a slide offset, and the rect's points per offset point, scale and grid size.
/// Paint and a loop-only step both pose the window from it at the offset they draw (`pose_rect`),
/// so the two reach one number for the same offset. Posed from each paint's own rect instead,
/// they would reach it by different float sums (the scene's layout origin plus offset, then the
/// ancestors' translation; against the last paint's rect plus the offset's change), which land a
/// grid step apart where the offset sits on a grid line's half.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::runtime) struct Anchor {
    node: rune_motion::NodeId,
    rect: [f32; 4],
    offset: [f32; 2],
    k: f32,
    s: f32,
    size: [f32; 2],
    /// Its top and bottom as paint snapped them (pixels): across the slide it sits where a still
    /// box does, on whole pixels, as on every other platform.
    y: [f32; 2],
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

#[inline(always)]
fn snap_slide_px(v_pt: f32, s: f32) -> f32 {
    if v_pt == 0.0 { 0.0 } else { (v_pt * s + 0.5).floor() }
}

#[inline(always)]
fn same_sign_away_from_zero(x0: f32, x1: f32, nx0: f32, nx1: f32) -> bool {
    (x0 > ZERO_CROSS_PAD && nx0 > ZERO_CROSS_PAD)
        || (x1 < -ZERO_CROSS_PAD && nx1 < -ZERO_CROSS_PAD)
}

#[inline]
fn translatable_kind(inst: &Instance) -> bool {
    matches!(
        inst.kind(),
        Some(
            Kind::Rect
                | Kind::Glyph
                | Kind::Gradient
                | Kind::Dashed
                | Kind::Image
                | Kind::Segment
                | Kind::Triangle
                | Kind::Radial
                | Kind::Inset
                | Kind::Shadow
        )
    )
}

/// One past node `i`'s subtree: nodes go depth first, so the first node after it whose parent
/// comes before `i`.
pub(super) fn subtree_end(nodes: &[Node], i: usize) -> usize {
    (i + 1..nodes.len()).find(|&j| nodes[j].parent.is_none_or(|p| p < i)).unwrap_or(nodes.len())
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

/// A slide that moves only sideways. Text paints only the lines in its clip's band, plus two ems
/// either side (`content.rs`), so a window moving up or down could uncover a line paint never
/// drew, which no step can draw.
fn sideways(spec: Option<&rune_motion::LoopSpec>) -> bool {
    matches!(
        spec.map(|l| l.kind),
        Some(
            rune_motion::LoopKind::Slide { from, to }
                | rune_motion::LoopKind::SlideEased { from, to, .. }
                | rune_motion::LoopKind::SlidePaced { from, to, .. }
        ) if from[1] == 0.0 && to[1] == 0.0
    )
}

fn has_stationary_clip_ancestor(nodes: &[Node], mut cur: Option<usize>) -> bool {
    while let Some(p) = cur {
        let pn = &nodes[p];
        if pn.looping.is_some() {
            return false;
        }
        if pn.vis.clip.is_some() {
            return true;
        }
        cur = pn.parent;
    }
    false
}

/// Paint's test for whether a box at `r` (x0, y0, x1, y1) under `clip` shows (`build`).
fn shows(r: [f32; 4], clip: [f32; 4], vp: [f32; 4]) -> bool {
    let m = 2.0;
    clip[2] > clip[0] && clip[3] > clip[1]
        && r[2] >= clip[0].max(vp[0]) - m && r[0] <= clip[2].min(vp[2]) + m
        && r[3] >= clip[1].max(vp[1]) - m && r[1] <= clip[3].min(vp[3]) + m
}

impl paint_state::PaintState {
    /// Node `i`'s loop glides: its edges land where the slide puts them, not on whole pixels, as
    /// a browser's compositor moves a transformed layer, so that a loop-only step (which moves
    /// only the clip and soft edges) and an ordinary frame draw the same picture. Only for what a
    /// step can move, on desktop targets (where `loop_step` runs): a window sliding sideways over
    /// content that slides back inside it, and that content. What the content holds still snaps.
    /// Any other slide, and every slide on the web, snaps as before.
    #[inline]
    pub(in crate::runtime::paint) fn slide_glides(
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        reduced_motion: bool,
        i: usize,
    ) -> bool {
        if cfg!(target_arch = "wasm32") || reduced_motion { return false; }
        let n = &nodes[i];
        if !slides(n.looping.as_deref()) || !motion.has_loop(n.id) { return false; }
        Self::slide_pair(nodes, motion, i) || n.parent.is_some_and(|p| p + 1 == i && Self::slide_pair(nodes, motion, p))
    }

    /// Whether node `i` is a sideways-sliding marquee child under a stationary clipped ancestor
    /// (and not part of a counter-sliding shimmer pair), so paint snaps its slide offset rigidly
    /// onto whole device pixels (`offset_delta_px`) matching `loop_step`'s in-place translation.
    #[inline]
    pub(in crate::runtime::paint) fn marquee_snaps(
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        reduced_motion: bool,
        i: usize,
    ) -> bool {
        if cfg!(target_arch = "wasm32") || reduced_motion { return false; }
        let n = &nodes[i];
        if !sideways(n.looping.as_deref()) || !motion.has_loop(n.id) { return false; }
        if Self::slide_pair(nodes, motion, i)
            || n.parent.is_some_and(|p| p + 1 == i && Self::slide_pair(nodes, motion, p))
        {
            return false;
        }
        has_stationary_clip_ancestor(nodes, n.parent)
    }

    /// Node `i` is a window a step could move, by its shape alone: it clips and slides sideways,
    /// and its only child holds everything under it and slides back, sideways. Shape only, decided
    /// before paint: a pair `slide_fits` then refuses (in a layer, over input, out of sight) still
    /// glides, drawn by ordinary frames, so its picture doesn't change with whether a step ran.
    #[inline]
    pub(in crate::runtime::paint) fn slide_pair(
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        i: usize,
    ) -> bool {
        let n = &nodes[i];
        let (counter, end) = (i + 1, subtree_end(nodes, i));
        n.vis.clip.is_some() && counter < end && subtree_end(nodes, counter) == end
            && sideways(n.looping.as_deref()) && sideways(nodes[counter].looping.as_deref())
            && motion.has_loop(n.id) && motion.has_loop(nodes[counter].id)
    }

    /// Paint reached node `i`: a window whose subtree it has passed is complete.
    pub(super) fn slide_node_opens(&mut self, i: usize, instances_len: usize, scale: f32) {
        let c = &mut self.keep.cycles;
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
    pub(in crate::runtime::paint) fn slide_anchor(
        &mut self,
        nodes: &[Node],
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
        if !Self::slide_glides(nodes, motion, reduced_motion, i) || !Self::slide_pair(nodes, motion, i) { return r; }
        let n = &nodes[i];
        let ow = scene.get(n.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let ow = [ow.x, ow.y];
        let here = Anchor { node: n.id, rect, offset: ow, k, s, size: [grid(n.local.w, s), grid(n.local.h, s)], y: [r[1], r[3]] };
        let c = &mut self.keep.cycles;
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
    pub(in crate::runtime::paint) fn note_slide(
        &mut self,
        nodes: &[Node],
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
        if !Self::slide_glides(nodes, motion, reduced_motion, i) { return; }
        let vp = [0.0, 0.0, viewport.0 * s, viewport.1 * s];
        let (counter, end, f) = match self.slide_fits(nodes, motion, scene, instances_len, root_inh, i, r, outer[0], vp) {
            Ok(fits) => fits,
            Err(why) => { self.keep.cycles.missed = Some(why); return; }
        };
        let n = &nodes[i];
        let off = |j: usize| scene.get(nodes[j].id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let (ow, oc) = (off(i), off(counter));
        // Posed from its anchor (`slide_anchor`, this paint's), else from this paint's own rect.
        let (rect, offset, y) = match self.keep.cycles.anchor { Some((j, a)) if j == i => (a.rect, a.offset, a.y), _ => (rect, [ow.x, ow.y], [r[1], r[3]]) };
        let c = &mut self.keep.cycles;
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
            kind: SlideKind::Counter {
                counter,
                rect,
                offset,
                y,
                net: [ow.x + oc.x, ow.y + oc.y],
                k,
                size: [grid(n.local.w, s), grid(n.local.h, s)],
                own: f.map(|v| v * sc * s),
            },
        };
        c.open = Some(c.slides.len());
        c.slides.push(slide);
    }

    /// Opens a translating marquee record right before node `i` paints its own primitives so
    /// both `i`'s instances/glyphs and its descendants' are captured inside `i..end`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::paint) fn note_marquee(
        &mut self,
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances_len: usize,
        s: f32,
        viewport: (f32, f32),
        reduced_motion: bool,
        pinh: &Inh,
        pcold: &InhCold,
        i: usize,
        pose_ok: bool,
        clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
    ) {
        if !Self::marquee_snaps(nodes, motion, reduced_motion, i) {
            return;
        }
        let end = match self.marquee_fits(nodes, motion, scene, instances_len, s, pinh, pcold, i, pose_ok, clip) {
            Ok(end) => end,
            Err(why) => {
                self.keep.cycles.missed = Some(why);
                return;
            }
        };
        let ow = scene.get(nodes[i].id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        if !ow.x.is_finite() || !ow.y.is_finite() || (ow.x * s).abs() >= MAX_MARQUEE_PX {
            self.keep.cycles.missed = Some("a marquee out of range");
            return;
        }
        let painted_snap = snap_slide_px(ow.x, s);
        let vp = [0.0, 0.0, viewport.0 * s, viewport.1 * s];
        let fade_exact = crate::render::pack_fade(fade, fade_origin, clip);
        let fade_text = crate::render::pack_fade(fade, clip, clip);
        let c = &mut self.keep.cycles;
        let glyph_start = c.slide_glyphs.len();
        let shown_start = c.slide_shown.len();
        let slide = Slide {
            window: i,
            end,
            instances: instances_len..instances_len,
            painted: [ow.x, ow.y],
            s,
            outer: [clip, fade, fade_origin],
            vp,
            shown: shown_start..shown_start,
            glyphs: glyph_start..glyph_start,
            checked: None,
            kind: SlideKind::Marquee {
                painted_snap,
                applied_snap: painted_snap,
                fade_exact,
                fade_text,
            },
        };
        c.open = Some(c.slides.len());
        c.slides.push(slide);
    }

    #[allow(clippy::too_many_arguments)]
    fn marquee_fits(
        &self,
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances_len: usize,
        s: f32,
        pinh: &Inh,
        pcold: &InhCold,
        i: usize,
        pose_ok: bool,
        clip: [f32; 4],
    ) -> Result<usize, &'static str> {
        let c = &self.keep.cycles;
        if !motion.flying.is_empty() { return Err("a slide while something flies"); }
        if c.open.is_some() { return Err("a slide inside a slide"); }
        if c.open_cycle.is_some() { return Err("a slide inside a cycle"); }
        if c.opened != (i, instances_len) { return Err("a marquee with prior instances"); }
        if !(s > 0.0 && s.is_finite()) || !(clip[2] > clip[0] && clip[3] > clip[1]) {
            return Err("a marquee out of sight");
        }
        if !pose_ok || pinh.in_cache() || pinh.skip_paint() || pinh.turn != 0
            || (pinh.scale - 1.0).abs() > 1e-5 || pcold.anchor != pcold.anchor_to
            || pcold.snap_layer != 0 || pcold.rounded.is_some() || pcold.blur != 0.0
        {
            return Err("a marquee in a transformed or cached layer");
        }
        let end = subtree_end(nodes, i);
        for (j, m) in nodes.iter().enumerate().take(end).skip(i) {
            if m.handlers.get().is_some() || m.focus.get().is_some() || m.vis_flags.hit()
                || m.vis_flags.hover_group() || m.vis.tracks_hover_paint() || m.vis.tracks_press()
                || m.input.is_some() || m.sticky.is_some() || m.help.is_some()
            {
                return Err("a marquee over input");
            }
            if m.vis_flags.cache() || m.vis_flags.no_pixel_snap() || m.vis.effect.is_some()
                || m.vis.backdrop_blur > 0.0 || m.material.is_some() || m.vis.surface.is_some()
                || m.vis.web_image.is_some() || m.vis.icon.is_some() || !m.vis.shadows.is_empty()
                || m.vis.outline.is_some() || m.vis.has_shape() || m.vis.grid.is_some()
                || !m.vis.cutouts.is_empty() || m.vis.clip_radius.is_some() || m.vis.clip_corners.is_some()
                || m.vis.layer_opacity != 1.0 || m.vis.group_opacity.is_some() || m.group_fade || m.collapsing
                || m.vis.cold.get().is_some_and(|vc| {
                    vc.shader.is_some() || vc.hairline || vc.paint_contain.is_some()
                        || vc.motion_snaps || vc.clip_in_scroll || vc.slant != 0.0
                })
            {
                return Err("a marquee over unsupported layer or surface");
            }
            if m.above.is_some() || m.matched.is_some() || m.vis_flags.raise() || self.is_lifted_anchor(j)
                || m.vis.clip.is_some() || m.scroll.is_some() || self.row_h[j] >= 0.0 || self.row_mask[j] >= 0.0
                || (j != i && (m.looping.is_some() || motion.has_loop(m.id)))
                || m.cold.get().is_some_and(|nc| !nc.live.is_empty() || nc.help_open)
                || m.elided.is_some() || motion.reveal_fading(m.id)
            {
                return Err("a marquee over clips or nested motion");
            }
            if let Some(t) = m.text.as_deref()
                && (t.selectable || t.truncate || t.truncate_fade || t.has_text_gradient() || t.has_glyph_effects()
                    || t.cold.get().is_some_and(|tc| {
                        !tc.helps.is_empty() || !tc.links.is_empty() || !tc.line_layouts.is_empty()
                            || tc.live.is_some() || tc.advance_in.is_some() || !tc.highlights.is_empty()
                            || !tc.pills.is_empty() || !tc.inline_boxes.is_empty() || tc.text_gradient.is_some()
                    }))
            {
                return Err("a marquee over dynamic or clipped text");
            }
            let Some(p) = scene.presented(m.id) else { return Err("a marquee missing presented state") };
            if p.blur != 0.0 || !p.mask.is_none() || p.transform.rotate != 0.0
                || (p.transform.scale.x - 1.0).abs() > 1e-5 || (p.transform.scale.y - 1.0).abs() > 1e-5
                || (j == i && p.opacity != 1.0)
                || (j != i && scene.get(m.id, prop::OFFSET).is_some_and(|o| o != rune_motion::Vec2::ZERO))
                || (p.rect.x * s).abs() >= MAX_MARQUEE_PX || ((p.rect.x + p.rect.w) * s).abs() >= MAX_MARQUEE_PX
            {
                return Err("a marquee over nested transforms");
            }
        }
        Ok(end)
    }

    /// Whether sliding node `i`, drawn at `r` under `clip`, is a window a step can move: its only
    /// child slides back and holds everything under it, nothing under it takes input, clips,
    /// blurs, sticks or moves on its own, and it shows. Its child, one past its subtree, and its
    /// fade widths; or why not.
    #[allow(clippy::too_many_arguments)]
    fn slide_fits(
        &self,
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances_len: usize,
        root_inh: Inh,
        i: usize,
        r: [f32; 4],
        clip: [f32; 4],
        vp: [f32; 4],
    ) -> Result<(usize, usize, [f32; 4]), &'static str> {
        let c = &self.keep.cycles;
        if !motion.flying.is_empty() { return Err("a slide while something flies"); }
        if c.open.is_some() { return Err("a slide inside a slide"); }
        if c.open_cycle.is_some() { return Err("a slide inside a cycle"); }
        if c.opened != (i, instances_len) { return Err("a slide that draws itself"); }
        let n = &nodes[i];
        let (counter, end) = (i + 1, subtree_end(nodes, i));
        let Some(f) = n.vis.clip else { return Err("a slide that doesn't clip") };
        if counter >= end || subtree_end(nodes, counter) != end || !slides(nodes[counter].looping.as_deref())
            || !motion.has_loop(nodes[counter].id) { return Err("a slide whose child doesn't slide back"); }
        if !sideways(n.looping.as_deref()) || !sideways(nodes[counter].looping.as_deref()) { return Err("a slide up or down"); }
        if n.scroll.is_some() || self.row_h[i] >= 0.0 || self.row_mask[i] >= 0.0 { return Err("a slide that scrolls or folds"); }
        let parent = n.parent.map_or(root_inh, |p| self.inh_scratch[p]);
        let pcold = self.inh_cold_of(&parent);
        if parent.in_cache() || parent.skip_paint() || parent.turn != 0 || pcold.rounded.is_some() || pcold.blur != 0.0 { return Err("a slide in a layer"); }
        let plain = (i..end).all(|j| {
            let m = &nodes[j];
            m.handlers.get().is_none() && m.focus.get().is_none() && !m.vis_flags.hit() && m.input.is_none() && m.sticky.is_none()
                && m.vis.effect.is_none() && m.material.is_none() && m.help.is_none() && m.text.as_deref().is_none_or(|t| t.cold.helps.is_empty()) && m.above.is_none() && m.matched.is_none() && !m.vis_flags.raise()
        });
        if !plain { return Err("a slide over input"); }
        let still = (i..end).all(|j| {
            let m = &nodes[j];
            scene.presented(m.id).is_some_and(|p| p.blur == 0.0 && p.mask.is_none() && p.transform.rotate == 0.0)
                && (j == i || (m.vis.clip.is_none() && m.scroll.is_none() && (j == counter || m.looping.is_none())))
        });
        if !still { return Err("a slide over clips or motion"); }
        if !shows([r[0], r[1], r[2].max(r[0]), r[3].max(r[1])], clip, vp) { return Err("a slide out of sight"); }
        Ok((counter, end, f))
    }

    /// The open window's subtree is painted: its instances, and what each node under it showed.
    pub(super) fn close_slide(&mut self, len: usize, s: f32) {
        let Some(k) = self.keep.cycles.open.take() else { return };
        let (drawn, seen) = (&self.drawn, &self.seen);
        let c = &mut self.keep.cycles;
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
        ow: [f32; 2],
    ) -> Option<([f32; 4], [u32; 4])> {
        let SlideKind::Counter { rect, offset, y, k, size, own, .. } = sl.kind else { return None };
        let r = posed(rect, offset, k, sl.s, size, y, ow);
        if !shows([r[0], r[1], r[2].max(r[0]), r[3].max(r[1])], sl.outer[0], sl.vp) { return None; }
        let clip = intersect(r, sl.outer[0]);
        let (mut fade, mut origin) = (sl.outer[1], sl.outer[2]);
        inherit_fade(&mut fade, &mut origin, r, own);
        if shown[sl.shown.clone()].iter().any(|&(at, was)| shows(at, clip, sl.vp) != was) { return None; }
        if glyphs[sl.glyphs.clone()].iter().any(|&(q, drew)| (q[1] > clip[3] || q[3] < clip[1] || q[0] > clip[2] || q[2] < clip[0]) == drew) { return None; }
        Some((clip, crate::render::pack_fade(fade, origin, clip)))
    }

    fn marquee_pose(
        sl: &Slide,
        shown: &[([f32; 4], bool)],
        glyphs: &[([f32; 4], bool)],
        ow: [f32; 2],
    ) -> Result<f32, &'static str> {
        let SlideKind::Marquee { painted_snap, .. } = sl.kind else {
            return Err("a slide drew otherwise");
        };
        if !ow[0].is_finite() || ow[1] != sl.painted[1] {
            return Err("a slide up or down");
        }
        let target_snap = snap_slide_px(ow[0], sl.s);
        let total_dx = target_snap - painted_snap;
        if !total_dx.is_finite() || total_dx.abs() >= MAX_MARQUEE_PX {
            return Err("a marquee out of range");
        }
        let clip = sl.outer[0];
        if shown[sl.shown.clone()].iter().any(|&(at, was)| {
            shows([at[0] + total_dx, at[1], at[2] + total_dx, at[3]], clip, sl.vp) != was
        }) {
            return Err("a slide shows or hides something");
        }
        for &(q, drew) in &glyphs[sl.glyphs.clone()] {
            let (gx0, gx1) = (q[0] + total_dx, q[2] + total_dx);
            let out = q[1] > clip[3] || q[3] < clip[1] || gx0 > clip[2] || gx1 < clip[0];
            if out == drew {
                return Err("a slide shows or hides something");
            }
            if drew && total_dx != 0.0 && !same_sign_away_from_zero(q[0], q[2], gx0, gx1) {
                return Err("a marquee crossed origin");
            }
        }
        Ok(target_snap)
    }

    /// Computes each recorded slide's pose at animation time `t` into `CyclePaint::slide_poses`,
    /// reusing its buffer with zero allocations in steady state.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn slide_poses(
        &mut self,
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances: &[Instance],
        now_t: f64,
        reduced_motion: bool,
        t: f64,
    ) -> Result<(), &'static str> {
        let at = |j: usize| -> Result<[f32; 2], &'static str> {
            let n = &nodes[j];
            let store = scene.store();
            let time = store.node_time(n.id) + (t - now_t) * f64::from(store.node_time_scale(n.id));
            if !motion.loop_active(n.id, time) {
                return Err("a slide stopped");
            }
            if motion.loop_track(n.id).is_some_and(|tr| tr.dwell_remaining(time).is_some()) {
                return Err("a slide dwelling");
            }
            let [x, y] = motion.loop_offset(n.id, time, reduced_motion).ok_or("a slide stopped")?;
            Ok([x * n.local.w, y * n.local.h])
        };
        let count = self.keep.cycles.slides.len();
        self.keep.cycles.slide_poses.clear();
        for k in 0..count {
            if !self.slide_checked(k, instances) {
                return Err("a slide drew otherwise");
            }
            let c = &self.keep.cycles;
            let sl = &c.slides[k];
            let pose = match sl.kind {
                SlideKind::Counter { counter, net, .. } => {
                    let ow = at(sl.window)?;
                    let oc = at(counter)?;
                    if (ow[0] + oc[0] - net[0]).abs() > 1e-3 || (ow[1] + oc[1] - net[1]).abs() > 1e-3 {
                        return Err("a slide's content moves");
                    }
                    let (clip, fade) = Self::counter_pose(sl, &c.slide_shown, &c.slide_glyphs, ow)
                        .ok_or("a slide shows or hides something")?;
                    SlidePose::Counter(clip, fade)
                }
                SlideKind::Marquee { .. } => {
                    let ow = at(sl.window)?;
                    let target_snap = Self::marquee_pose(sl, &c.slide_shown, &c.slide_glyphs, ow)?;
                    SlidePose::Marquee(target_snap)
                }
            };
            self.keep.cycles.slide_poses.push(pose);
        }
        Ok(())
    }

    /// Slide `k`'s instances are what its record says: verified once per paint.
    fn slide_checked(&mut self, k: usize, instances: &[Instance]) -> bool {
        let c = &self.keep.cycles;
        let sl = &c.slides[k];
        if let Some(ok) = sl.checked { return ok; }
        let range = sl.instances.clone();
        let ok = range.end <= instances.len() && match sl.kind {
            SlideKind::Counter { .. } => {
                Self::counter_pose(sl, &c.slide_shown, &c.slide_glyphs, sl.painted).is_some_and(|(clip, fade)| {
                    let here = &instances[range.clone()];
                    here.iter().all(|q| q.clip == clip && q.fade == fade && q.params[1] != crate::render::KIND_LAYER && q.params[1] != crate::render::KIND_LAYER_END)
                        && here.iter().filter(|q| q.params[1] == KIND_GLYPH).count() == c.slide_glyphs[sl.glyphs.clone()].iter().filter(|g| g.1).count()
                })
            }
            SlideKind::Marquee { fade_exact, fade_text, .. } => {
                let clip = sl.outer[0];
                let here = &instances[range.clone()];
                here.iter().all(|q| {
                    q.clip == clip
                        && (q.fade == fade_exact || (q.params[1] == KIND_GLYPH && q.fade == fade_text))
                        && translatable_kind(q)
                        && q.rect.iter().all(|v| v.is_finite() && v.abs() < MAX_MARQUEE_PX)
                }) && here.iter().filter(|q| q.params[1] == KIND_GLYPH).count()
                    == c.slide_glyphs[sl.glyphs.clone()].iter().filter(|g| g.1).count()
            }
        };
        self.keep.cycles.slides[k].checked = Some(ok);
        ok
    }

    /// Writes each slide's computed pose into `predicted` for `RUNE_LOOP_CHECK=1`.
    pub(super) fn predict_slides(&self, predicted: &mut [Instance]) {
        let c = &self.keep.cycles;
        for (sl, &pose) in c.slides.iter().zip(&c.slide_poses) {
            match (pose, &sl.kind) {
                (SlidePose::Counter(clip, fade), SlideKind::Counter { .. }) => {
                    for q in &mut predicted[sl.instances.clone()] {
                        q.clip = clip;
                        q.fade = fade;
                    }
                }
                (SlidePose::Marquee(target_snap), SlideKind::Marquee { applied_snap, .. }) => {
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

    /// Applies each slide's computed pose into `instances` and appends patched indices.
    pub(super) fn apply_slides(&mut self, instances: &mut [Instance], patched: &mut Vec<u32>) {
        let keep = &mut self.keep;
        let c = &mut keep.cycles;
        for (sl, &pose) in c.slides.iter_mut().zip(&c.slide_poses) {
            match (pose, &mut sl.kind) {
                (SlidePose::Counter(clip, fade), SlideKind::Counter { .. }) => {
                    for at in sl.instances.clone() {
                        let q = &mut instances[at];
                        q.clip = clip;
                        q.fade = fade;
                        patched.push(at as u32);
                    }
                }
                (SlidePose::Marquee(target_snap), SlideKind::Marquee { applied_snap, .. }) => {
                    let step_dx = target_snap - *applied_snap;
                    if step_dx != 0.0 {
                        for at in sl.instances.clone() {
                            instances[at].translate_geometry(step_dx, 0.0);
                            patched.push(at as u32);
                        }
                        *applied_snap = target_snap;
                        // Prevent the next ordinary frame's `PaintKeep` from copying instances that
                        // `loop_step` shifted in place if the marquee wraps back to the painted pose.
                        if let Some(recs) = keep.recs.get_mut(sl.window..sl.end) {
                            for rec in recs {
                                rec.keep = false;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
#[path = "slide_tests.rs"]
mod tests;