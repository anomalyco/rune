//! Translating marquee eligibility, verification, and rigid horizontal pose stepping for
//! `CyclePaint::loop_step` (split from `slide.rs`).

use crate::render::Kind;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::runtime::anchor::{anchor_index_live_in_tree, boundary_index_live_tree};
use crate::runtime::key_index::KeyIndex;

use super::*;
use crate::runtime::paint::helpers::{self, sideways_slide as sideways};

/// Maximum coordinate magnitude (device px) kept eligible for exact `f32` integer translation.
const MAX_MARQUEE_PX: f32 = 16_384.0;
/// Guard band around `x = 0` (device px) preventing glyph-rounding half-way sign flips.
const ZERO_CROSS_PAD: f32 = 8.0;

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

/// Returns `true` when any overlay in `nodes` anchors (`El::anchored` / `El::anchored_in`)
/// against a node inside `root`'s same-band subtree. Moving `root` in place without rebuilding overlays would
/// freeze and then jump those overlays.
fn has_anchored_overlay_targeting(
    tree: &types::TreeState,
    key_index: Option<&KeyIndex>,
    scene: &Scene,
    root: usize,
) -> bool {
    let root_present = tree.is_present(root);
    let in_sub = |t: usize| tree.is_present(t) == root_present && tree.contains_descendant(root, t);
    let exiting = |idx: usize| -> bool {
        let mut cur = Some(idx);
        while let Some(c) = cur {
            if scene_access::is_exiting_phase_at(scene, c, tree.node(c).id) {
                return true;
            }
            cur = tree.node(c).parent();
        }
        false
    };
    for (ov, m) in tree.walk_nodes() {
        let Some(cold) = m.cold.get() else { continue };
        if let Some(a) = cold.above.as_ref()
            && anchor_index_live_in_tree(tree, key_index, ov, a, exiting)
                .is_some_and(in_sub)
        {
            return true;
        }
        if cold.above_boundary.is_some()
            && boundary_index_live_tree(tree, key_index, ov, exiting)
                .is_some_and(in_sub)
        {
            return true;
        }
    }
    false
}

/// Checks that shifting horizontal bounds `at` by unsnapped `dx` stays comfortably on the `was`
/// side of `build.rs`'s `±2 px` cull/snap boundary even accounting for the `<= 0.5 px` gap
/// between painted snapped `drawn` and unsnapped `r_exact`.
#[inline]
fn x_shows_stable(at: [f32; 4], dx: f32, was: bool, clip: [f32; 4], vp: [f32; 4]) -> bool {
    if !(clip[2] > clip[0] && clip[3] > clip[1]) {
        return !was;
    }
    let m = 2.0;
    let y_in = at[3] >= clip[1].max(vp[1]) - m && at[1] <= clip[3].min(vp[3]) + m;
    let (lo, hi) = (clip[0].max(vp[0]), clip[2].min(vp[2]));
    let mx = if was { m - 1.0 } else { m + 1.0 };
    let x_in = at[2] + dx >= lo - mx && at[0] + dx <= hi + mx;
    (x_in && y_in) == was
}

/// Computes the target whole-pixel snap for marquee `sl` at offset `ow` (points), rejecting when
/// visibility (`total_dx` or unsnapped `exact_dx`), glyph culling, or the text-rounding origin
/// guard could disagree with an ordinary paint.
#[doc(hidden)] pub fn pose(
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
    let exact_dx = (ow[0] - sl.painted[0]) * sl.s;
    if !total_dx.is_finite() || !exact_dx.is_finite() || total_dx.abs() >= MAX_MARQUEE_PX {
        return Err("a marquee out of range");
    }
    if total_dx == 0.0 && exact_dx == 0.0 {
        return Ok(target_snap);
    }
    let clip = sl.outer[0];
    for &(at, was) in &shown[sl.shown.clone()] {
        if shows([at[0] + total_dx, at[1], at[2] + total_dx, at[3]], clip, sl.vp) != was
            || shows([at[0] + exact_dx, at[1], at[2] + exact_dx, at[3]], clip, sl.vp) != was
            || !x_shows_stable(at, exact_dx, was, clip, sl.vp)
        {
            return Err("a slide shows or hides something");
        }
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

#[doc(hidden)] pub struct MarqueeDrawn<'a> {
    #[doc(hidden)] pub drawn: &'a mut [[f32; 4]],
    #[doc(hidden)] pub inh_scratch: &'a [Inh],
    #[doc(hidden)] pub seen: &'a paint_state::BitVec,
}

/// Applies a validated marquee pose in place into `instances`, invalidates `PaintKeep` recs on
/// shift, and keeps `drawn` synchronized for `Rewind` and inspection tools.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn apply(
    nodes_range: std::ops::Range<usize>,
    inst_range: std::ops::Range<usize>,
    s: f32,
    (target_snap, ow_x, scene_offset_current): (f32, f32, bool),
    applied_snap: &mut f32,
    scene_x: &mut f32,
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    scene: &Scene,
    instances: &mut [Instance],
    recs: &mut [PaintRec],
    drawn_ctx: Option<MarqueeDrawn<'_>>,
    patched: &mut Vec<u32>,
) -> bool {
    let mut drawn_changed = false;
    if scene_offset_current {
        *scene_x = ow_x;
    }
    let step_dx = target_snap - *applied_snap;
    if step_dx != 0.0 {
        for at in inst_range {
            instances[at].translate_geometry(step_dx, 0.0);
            patched.push(at as u32);
        }
        *applied_snap = target_snap;
        // Prevent the next ordinary frame's `PaintKeep` from copying instances that `loop_step`
        // shifted in place if the marquee wraps back to the painted pose.
        if let Some(recs) = recs.get_mut(nodes_range.clone()) {
            for rec in recs {
                rec.set_keep(false);
            }
        }
    }
    if let Some(MarqueeDrawn { drawn, inh_scratch, seen }) = drawn_ctx {
        for j in nodes_range {
            let nj = tree.node(j);
            if nj.hidden() || !seen.get(j).copied().unwrap_or(false) {
                continue;
            }
            let sctx = scene_access::SceneReadCtx::from_geom(tree, geom, scene);
            let (Some(ex_x64), Some(ex)) = (scene_access::exact_x_f64(sctx, nj.id), scene_access::exact_rect(sctx, nj.id)) else {
                continue;
            };
            let base_x64 = ex_x64 - f64::from(*scene_x);
            let parent_dx = nj.parent().map_or(0.0, |p| inh_scratch[p].dx);
            let [dx0, dw] = slide_drawn_x(
                base_x64,
                ex.w,
                ow_x,
                parent_dx,
                1.0,
                0.0,
                0.0,
                true,
                false,
                geom.w(nj),
                s,
            );
            if drawn[j][0].to_bits() != dx0.to_bits() || drawn[j][2].to_bits() != dw.to_bits() {
                drawn[j][0] = dx0;
                drawn[j][2] = dw;
                drawn_changed = true;
            }
        }
    }
    drawn_changed
}

/// Verifies once per paint that every emitted instance of marquee `sl` shares the stationary
/// viewport clip/fade, has a translatable non-layer kind, contains no outline glyphs
/// (`radii[3] > 0.0`), stays within `MAX_MARQUEE_PX`, and matches the recorded drawn glyph count.
#[doc(hidden)] pub fn checked(
    sl: &Slide,
    here: &[Instance],
    glyphs: &[([f32; 4], bool)],
    fade_exact: [u32; 4],
    fade_text: [u32; 4],
) -> bool {
    let clip = sl.outer[0];
    here.iter().all(|q| {
        // Spatial-tagged instances use content-local coords while `sl.vp` is in window space.
        q.spatial_id() == 0
            && q.clip == clip
            && (q.fade == fade_exact || (q.kind() == Some(Kind::Glyph) && q.fade == fade_text))
            && translatable_kind(q)
            && !(q.kind() == Some(Kind::Glyph) && q.radii[3] > 0.0)
            && q.rect.iter().all(|v| v.is_finite() && v.abs() < MAX_MARQUEE_PX)
    }) && here.iter().filter(|q| q.kind() == Some(Kind::Glyph)).count()
        == glyphs.iter().filter(|g| g.1).count()
}

impl PaintStateSlideMarqueeExt for paint_state::PaintState {
    /// Whether node `i` is a sideways-sliding marquee child under a stationary clipped ancestor
    /// (and not part of a counter-sliding shimmer pair), so paint snaps its slide offset rigidly
    /// onto whole device pixels (`offset_delta_px`) matching `loop_step`'s in-place translation.
    #[inline]
    fn marquee_snaps(
        tree: &types::TreeState,
        motion: &crate::runtime::tracks::MotionState,
        reduced_motion: bool,
        i: usize,
    ) -> bool {
        if cfg!(target_arch = "wasm32") { return false; }
        let n = tree.node(i);
        if !sideways(n.looping.as_deref()) || !motion.has_loop(n.id) || motion.loop_held(n.id, reduced_motion) { return false; }
        if Self::slide_pair(tree, motion, i)
            || n.parent().is_some_and(|p| helpers::is_first_child(tree, p, i) && Self::slide_pair(tree, motion, p))
        {
            return false;
        }
        helpers::has_stationary_clip_ancestor(tree, n.parent())
    }

    /// Opens a translating marquee record right before node `i` paints its own primitives so
    /// both `i`'s instances/glyphs and its descendants' are captured inside `i..end`.
    /// Caller must gate on [`Self::marquee_snaps`].
    #[allow(clippy::too_many_arguments)]
    fn note_marquee(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        anchors: (bool, Option<&KeyIndex>),
        motion: &crate::runtime::tracks::MotionState,
        scene: &Scene,
        instances_len: usize,
        s: f32,
        viewport: (f32, f32),
        pinh: &Inh,
        pcold: &InhCold,
        i: usize,
        pose_ok: bool,
        outer: [[f32; 4]; 3],
    ) {
        let [clip, fade, fade_origin] = outer;
        let end = match self.marquee_fits(tree, geom, anchors, motion, scene, instances_len, s, pinh, pcold, i, pose_ok, clip) {
            Ok(end) => end,
            Err(why) => {
                self.keep.or_insert().cycles.missed = Some(why);
                return;
            }
        };
        let ow = scene_access::get_offset_or_zero(scene, tree.node(i).id);
        if !ow.x.is_finite() || !ow.y.is_finite() || (ow.x * s).abs() >= MAX_MARQUEE_PX {
            self.keep.or_insert().cycles.missed = Some("a marquee out of range");
            return;
        }
        let painted_snap = snap_slide_px(ow.x, s);
        let vp = [0.0, 0.0, viewport.0 * s, viewport.1 * s];
        let fade_exact = crate::render::pack_fade(fade, fade_origin, clip);
        let fade_text = crate::render::pack_fade(fade, clip, clip);
        let has_rewind_target = (i..end).any(|j| { let m = tree.node(j); m.key.is_some() || m.trace_name.is_some() });
        let c = &mut self.keep.or_insert().cycles;
        let glyph_start = c.slide_glyphs.len();
        let shown_start = c.slide_shown.len();
        c.open = Some(c.slides.len());
        c.slides.push(Slide {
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
            kind: SlideKind::Marquee { painted_snap, applied_snap: painted_snap, scene_x: ow.x, fade_exact, fade_text },
        });
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn marquee_fits(
        &self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        (has_above, key_index): (bool, Option<&KeyIndex>),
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
        let c = &self.keep.or_init().cycles;
        if !motion.flying.is_empty() { return Err("a slide while something flies"); }
        if self.spatial.has_open() { return Err("a slide in a spatial scope"); }
        if c.open.is_some() { return Err("a slide inside a slide"); }
        if c.open_cycle.is_some() { return Err("a slide inside a cycle"); }
        if c.opened != (i, instances_len) { return Err("a marquee with prior instances"); }
        if !(s > 0.0 && s.is_finite()) || !(clip[2] > clip[0] && clip[3] > clip[1]) {
            return Err("a marquee out of sight");
        }
        let pmod = self.inh_mod_of(pinh);
        if !pose_ok || pinh.in_cache() || pinh.skip_paint() || pmod.turn != 0
            || (pmod.scale - 1.0).abs() > 1e-5 || pcold.anchor != pcold.anchor_to
            || pcold.snap_layer != 0 || pcold.rounded.is_some() || pcold.blur != 0.0
        {
            return Err("a marquee in a transformed or cached layer");
        }
        if has_above && has_anchored_overlay_targeting(tree, key_index, scene, i) {
            return Err("a marquee holds an anchor");
        }
        let (mut end, mut sub) = (i, helpers::SameBandSubtree::new(tree, i));
        while let Some(j) = sub.next(tree) {
            if j != end { return Err("a marquee on a non-contiguous subtree"); }
            end = end.saturating_add(1);
            let m = tree.node(j);
            if m.handlers.get().is_some() || m.focus.get().is_some() || m.vis_flags.hit()
                || m.vis_flags.hover_group() || m.vis.tracks_hover_paint() || m.vis.tracks_hover_scale() || m.vis.tracks_press()
                || m.input.is_some() || m.sticky.is_some() || m.help.is_some()
                || m.ime_cursor() || m.window_drag() != crate::el::WindowDrag::None
            {
                return Err("a marquee over input");
            }
            if m.vis_flags.cache() || m.vis_flags.no_pixel_snap() || m.vis.effect.is_some()
                || m.vis.backdrop_blur > 0.0 || m.material.is_some() || m.native_view.is_some() || m.vis.has_surface()
                || m.vis.web_image.is_some() || m.vis.pixels.is_some() || m.vis.pixels_wrap.is_some()
                || m.vis.icon.is_some() || !m.vis.shadows.is_empty() || motion.has_retreating_shadows(m.id)
                || m.vis.outline.is_some() || m.vis.has_shape() || m.vis.grid.is_some()
                || !m.vis.cutouts.is_empty() || m.vis.clip_radius.is_some() || m.vis.clip_corners.is_some()
                || m.vis.layer_opacity != 1.0 || m.vis.group_opacity.is_some() || m.group_fade() || m.collapsing()
                || m.vis.cold.get().is_some_and(|vc| {
                    vc.shader.is_some() || vc.mask.is_some() || vc.motion_blur.is_some() || vc.render_effect.is_some() || vc.hairline || vc.paint_contain.is_some()
                        || vc.motion_snaps || vc.clip_in_scroll || vc.clip_fade_while_moving || vc.slant != 0.0 || vc.affine.is_some() || vc.rotate_y != 0.0 || vc.rotate_x != 0.0 || vc.transform_3d.is_some()
                })
            {
                return Err("a marquee over unsupported layer or surface");
            }
            if m.above.is_some() || m.matched.is_some() || m.vis_flags.raise() || self.is_lifted_anchor(j)
                || m.vis.clip.is_some() || m.scroll.is_some() || self.row_h_at(j) >= 0.0 || self.row_mask_at(j) >= 0.0
                || (j != i && (m.looping.is_some() || motion.has_loop(m.id)))
                || m.cold.get().is_some_and(|nc| !nc.live.is_empty() || nc.help_open)
                || m.elided.is_some() || motion.reveal_fading(m.id)
            {
                return Err("a marquee over clips or nested motion");
            }
            if let Some(t) = m.text_spec()
                && (t.selectable || t.truncate || t.truncate_fade || t.has_text_gradient() || t.has_glyph_effects()
                    || t.spans.iter().any(|sp| sp.bg.is_some() || sp.underline.is_some())
                    || t.cold.get().is_some_and(|tc| {
                        !tc.helps.is_empty() || !tc.links.is_empty() || !tc.line_layouts.is_empty()
                            || tc.live.is_some() || tc.advance_in.is_some() || !tc.highlights.is_empty()
                            || !tc.pills.is_empty() || !tc.inline_boxes.is_empty() || tc.text_gradient.is_some() || tc.text_path.is_some()
                            || !tc.strikes.is_empty() || !tc.double_strikes.is_empty()
                            || !tc.double_underlines.is_empty() || !tc.overlines.is_empty()
                            || !tc.text_decorations.is_empty()
                            || !tc.span_boxes.is_empty() || !tc.rings.is_empty() || !tc.line_fills.is_empty()
                            || tc.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph)
                    }))
            {
                return Err("a marquee over dynamic or clipped text");
            }
            let Some(p) = scene_access::presented_at(scene_access::SceneReadCtx::from_geom(tree, geom, scene), j, m.id) else { return Err("a marquee missing presented state") };
            if p.blur != 0.0 || !p.mask.is_none() || p.transform.rotate != 0.0 || has_presented_3d(scene, m)
                || m.static_scale != 1.0 || m.scale_track()
                || crate::runtime::paint::build::pose::size_frac(scene, m)[0].is_some()
                || m.vis.resolve_screen_units(pcold.screen_units).screen_text
                || m.vis.screen_box()
                || (!m.hidden() && scene_access::exact_x_f64(scene_access::SceneReadCtx::from_geom(tree, geom, scene), m.id).is_none())
                || (p.transform.scale.x - 1.0).abs() > 1e-5 || (p.transform.scale.y - 1.0).abs() > 1e-5
                || (j == i && p.opacity != 1.0)
                || (j != i && scene_access::get_offset_or_zero(scene, m.id) != rune_motion::Vec2::ZERO)
                || (p.rect.x * s).abs() >= MAX_MARQUEE_PX || ((p.rect.x + p.rect.w) * s).abs() >= MAX_MARQUEE_PX
            {
                return Err("a marquee over nested transforms");
            }
        }
        Ok(end)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateSlideMarqueeExt {
    fn marquee_snaps(tree: &types::TreeState, motion: &crate::runtime::tracks::MotionState, reduced_motion: bool, i: usize) -> bool;
    fn note_marquee(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, anchors: (bool, Option<&KeyIndex>), motion: &crate::runtime::tracks::MotionState, scene: &Scene, instances_len: usize, s: f32, viewport: (f32, f32), pinh: &Inh, pcold: &InhCold, i: usize, pose_ok: bool, outer: [[f32; 4]; 3]);
    fn marquee_fits(&self, tree: &types::TreeState, geom: types::NodeGeom<'_>, anchors: (bool, Option<&KeyIndex>), motion: &crate::runtime::tracks::MotionState, scene: &Scene, instances_len: usize, s: f32, pinh: &Inh, pcold: &InhCold, i: usize, pose_ok: bool, clip: [f32; 4]) -> Result<usize, &'static str>;
}
