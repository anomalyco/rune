//! Standalone, inline and animated icon painting and animated-image wake scheduling.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// Resting square icon origin on one axis inside a box starting at `lo` with exact extent `span`
/// and square side `exact` (all device px), snapped against rigid translation `c`.
fn icon_on_grid(lo: f32, span: f32, exact: f32, c: f32, shift: f32) -> f32 {
    let round = |x: f32| (x + 0.5).floor();
    let grid = |x: f32| (x * 64.0).round() / 64.0;
    round(grid(lo - c) + (grid(span) - grid(exact)) * 0.5) + shift
}

impl PaintContentIconCoreExt for RuntimeCore {
    fn paint_leaf_icon(
        &mut self,
        i: usize,
        b: &LeafBox,
        ic: &crate::text::IconSource,
        group: f32,
        text_color: Color,
    ) {
        let s = self.env.scale;
        let srgb = self.paint.srgb_blend;
        let LeafBox {
            r,
            r_exact,
            raw_size,
            rigid,
            rigid_shift,
            snaps,
            sc,
            o,
            clip,
            fade,
            pressed,
            press_to,
            loop_value,
            cover,
            scale_motion,
            rest,
            still_exact,
            moving_to_one,
            gliding,
            pos_gliding,
            ..
        } = *b;
        let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
        let (w_exact, h_exact) = ((r_exact[2] - r_exact[0]).max(0.0), (r_exact[3] - r_exact[1]).max(0.0));
        let n = &self.tree.nodes[i];
        let color = text_tint(n, text_color, group, press_to, pressed);
        let has_rot_loop = matches!(
            n.looping.as_ref().map(|l| l.kind),
            Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. })
        );
        let looped = if has_rot_loop {
            loop_value.unwrap_or(0.0)
        } else {
            0.0
        };
        let base_turn = if self.scene.store().has(n.id, P_ICON_TURN) {
            self.scene.get(n.id, P_ICON_TURN).unwrap_or(n.vis.icon_turn)
        } else {
            n.vis.icon_turn
        };
        let turn = looped + base_turn;
        let node_id = n.id;
        let rotating = has_rot_loop
            && self.motion.loop_runs(node_id, self.scene.store().node_time(node_id), self.reduced_motion);
        // `El::mirror_in_rtl`: the drawing mirrors (its turn already runs the other way).
        let facing = match (n.flow(), n.vis.mirror_rtl) {
            (crate::el::Flow::Rtl, true) => crate::text::Facing::Mirrored,
            _ => crate::text::Facing::Upright,
        };
        let stroke_scale = n.vis.icon_stroke_scale;
        let anim_rate = n.vis.icon_anim_rate;
        let icon_playback = self
            .scene
            .get(node_id, P_ICON_PROGRESS)
            .map(crate::AnimPlayback::progress)
            .unwrap_or(n.vis.icon_playback);
        let icon_one_color = n.vis.icon_one_color;
        let tk = if cover.is_some() { 1.0 } else { sc };
        let raster = if cover.is_some() { 1.0 } else { scale_motion.raster(sc, rest) };
        if cover.is_none() && scale_motion == ScaleMotion::Live {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        let zoom = tk / raster.max(1e-4);
        let exact_side = w_exact.min(h_exact);
        let raw_side = raw_size[0].min(raw_size[1]).max(0.0) * s;
        let snap_u = if snaps && cover.is_none() && (raw_side - raw_side.round()).abs() < 1.0 / 512.0 {
            (1.0 - (sc - 1.0).abs() * 32.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let drawn = exact_side + (w.min(h) - exact_side) * snap_u;
        let px = if cover.is_none() && scale_motion != ScaleMotion::Still {
            (raw_side * raster).round().max(1.0) as u32
        } else {
            (drawn / zoom.max(1e-4)).round().max(1.0) as u32
        };
        let pos = [(r[0] + r[2] - drawn) * 0.5, (r[1] + r[3] - drawn) * 0.5];
        // At rest, a monochrome icon draws as Chromium paints an inline SVG: its box's own
        // origin rounded to the device grid (not the box a centring snap shrank by a pixel,
        // which redrew it at another scale), and the drawing at its exact scale on a canvas
        // the size rounded up, 1:1 on the grid. A 1 pt stroke at 1.875x covers two pixels
        // at 94% instead of one whole and two at 40%. Moving, turned or scaled icons keep
        // the sub-pixel path below.
        let resting = snaps && cover.is_none() && scale_motion == ScaleMotion::Still && !gliding && turn == 0.0 && !rotating && (sc - 1.0).abs() < 1e-5;
        let exact = w_exact.min(h_exact);
        // A monochrome icon inside a transient scale animation settling to 1.0 rasterizes at its
        // resting `(canvas, rest_side)` and eases continuously onto `icon_on_grid` so neither
        // `|sc - 1| <= 1e-5` nor `ScaleMotion::Moving -> Still` shifts or re-rasterizes it.
        let settling_mono = (snaps && cover.is_none() && moving_to_one && !pos_gliding && turn == 0.0 && !rotating)
            .then_some(still_exact)
            .flatten()
            .and_then(|se| {
                let (sw, sh) = ((se[2] - se[0]).max(0.0), (se[3] - se[1]).max(0.0));
                let side = sw.min(sh);
                (side > 1e-4).then(|| {
                    let canvas = (side - 1.0 / 64.0).ceil().max(1.0) as u32;
                    let rest_at = [icon_on_grid(se[0], sw, side, rigid[0], rigid_shift[0]), icon_on_grid(se[1], sh, side, rigid[1], rigid_shift[1])];
                    let dx = rest_at[0] - (se[0] + (sw - side) * 0.5);
                    let dy = rest_at[1] - (se[1] + (sh - side) * 0.5);
                    let at = [
                        r_exact[0] + (w_exact - exact) * 0.5 + dx * sc,
                        r_exact[1] + (h_exact - exact) * 0.5 + dy * sc,
                    ];
                    (canvas, side, at, canvas as f32 * sc)
                })
            });
        let kind = self.text.icon_kind_source(ic);
        if cfg!(any(feature = "animated-icons", test, feature = "test-helpers"))
            && kind == crate::text::IconKind::AnimatedMono
            && (!self.reduced_motion || !icon_playback.is_auto())
            && drawn > 1e-4
        {
            let (canvas, scale_side, at, draw_side) = if resting && exact > 1e-4 {
                let canvas = (exact - 1.0 / 64.0).ceil().max(1.0) as u32;
                let at = [icon_on_grid(r_exact[0], w_exact, exact, rigid[0], rigid_shift[0]), icon_on_grid(r_exact[1], h_exact, exact, rigid[1], rigid_shift[1])];
                (canvas, exact, at, canvas as f32)
            } else if let Some(sm) = settling_mono {
                sm
            } else {
                (px, px as f32, pos, drawn)
            };
            let mut icons = IconPaint {
                text: &mut self.text,
                paint: &mut self.paint,
                instances: &mut self.instances,
                reduced_motion: self.reduced_motion,
                live_visible: self.frame.live.visible(),
                t: self.t,
                time_scale: self.time_scale,
                node_id,
                o,
                srgb,
                clip,
                fade,
            };
            if !icons.animated(ic, (canvas, scale_side), at, draw_side, (turn, facing), stroke_scale, anim_rate, icon_playback, node_id.0, color)
                && let Some(q) = self.text.icon_quad_sized_scaled_source(ic, (canvas, scale_side), at, facing, stroke_scale)
            {
                self.push_icon(icon_inst(&q, at, draw_side, turn, premul(color, o, srgb), clip, fade));
            }
        } else if resting && exact > 1e-4 && kind != crate::text::IconKind::Color {
            let canvas = (exact - 1.0 / 64.0).ceil().max(1.0) as u32;
            let at = [icon_on_grid(r_exact[0], w_exact, exact, rigid[0], rigid_shift[0]), icon_on_grid(r_exact[1], h_exact, exact, rigid[1], rigid_shift[1])];
            if let Some(q) = self.text.icon_quad_sized_scaled_source(ic, (canvas, exact), at, facing, stroke_scale) {
                self.push_icon(icon_inst(&q, at, canvas as f32, 0.0, premul(color, o, srgb), clip, fade));
            }
        } else if let Some((canvas, side, at, draw_side)) = settling_mono && kind != crate::text::IconKind::Color {
            if let Some(q) = self.text.icon_quad_sized_scaled_source(ic, (canvas, side), at, facing, stroke_scale) {
                self.push_icon(icon_inst(&q, at, draw_side, 0.0, premul(color, o, srgb), clip, fade));
            }
        // An icon that paints its own colours draws as its image (or its silhouette in
        // `color`, `El::icon_one_color`), upright, faded only by the
        // element's opacity and its colour's alpha.
        } else if kind == crate::text::IconKind::Color && drawn > 1e-4
            && let Some(pixels) = self.text.color_icon_scaled_source(ic, px, color, icon_one_color, stroke_scale)
        {
            if rotating {
                self.paint.keep.or_insert().cycles.note_missed("a rotation on a colour icon");
            }
            if let Some(image) = self.images.place(pixels, [drawn, drawn]) {
                self.instances.push(Instance {
                    rect: [pos[0], pos[1], drawn, drawn],
                    radii: [0.0; 4],
                    fill: [0.0, 0.0, 0.0, premul(color, o, srgb)[3]],
                    border: [0.0; 4],
                    params: [image.page as f32, KIND_IMAGE, placed_image_flags(&image) as f32, 1.0],
                    uv: image.rect.map(|v| v as f32),
                    clip,
                    fade: crate::render::pack_fade(fade, clip, clip),
                });
            }
        } else if drawn > 1e-4 && let Some(q) = self.text.icon_quad_facing_scaled_source(ic, px, pos, facing, stroke_scale) {
            let inst = if rotating {
                icon_inst_filtered(&q, pos, drawn, turn, premul(color, o, srgb), clip, fade)
            } else {
                icon_inst(&q, pos, drawn, turn, premul(color, o, srgb), clip, fade)
            };
            if rotating {
                if b.rot_eligible && !self.scene.store().is_animating(node_id, P_ICON_TURN) {
                    self.paint.keep.or_insert().cycles.record_rotation(i, node_id, self.instances.len(), base_turn, inst.rect, inst.uv);
                } else if b.rot_in_layer {
                    self.paint.keep.or_insert().cycles.note_missed("a rotation in a layer");
                }
            }
            self.push_icon(inst);
        }
    }

    #[inline]
    fn wake_clock(&self, now: f64) -> WakeClock {
        WakeClock { live_visible: self.frame.live.visible(), clock: self.clock, time_scale: self.time_scale, now }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentIconCoreExt {
    fn paint_leaf_icon(&mut self, i: usize, b: &LeafBox, ic: &crate::text::IconSource, group: f32, text_color: Color);
    fn wake_clock(&self, now: f64) -> WakeClock;
}

/// What an animated image's wake reads of the frame: whether the window shows, its clock and
/// time scale, and animation time `now`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct WakeClock {
    live_visible: bool,
    clock: f64,
    time_scale: f32,
    now: f64,
}

impl WakeClock {
    /// Wakes a shown window for an animated image's next frame at animation time `at`.
    #[doc(hidden)] pub fn arm_image_wake(self, paint: &mut state::PaintState, motion: &mut crate::runtime::tracks::MotionState, at: f64) {
        let WakeClock { live_visible, clock, time_scale, now } = self;
        if live_visible && time_scale > 0.0 {
            let wake = clock + (at - now).max(0.0) / time_scale as f64;
            paint.keep.or_insert().cycles.other_deadline();
            motion.arm_image_wake(wake, at);
        }
    }
}

/// Where a node's inline and animated icons paint: the text system and paint state they draw
/// through, the stream they push to, the node's clock, and the look they share with its text.
#[doc(hidden)] pub struct IconPaint<'a> {
    #[doc(hidden)] pub text: &'a mut TextSystem,
    #[doc(hidden)] pub paint: &'a mut state::PaintState,
    #[doc(hidden)] pub instances: &'a mut Vec<Instance>,
    #[doc(hidden)] pub reduced_motion: bool,
    #[doc(hidden)] pub live_visible: bool,
    #[doc(hidden)] pub t: f64,
    #[doc(hidden)] pub time_scale: f32,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
}

/// Deterministic non-zero scope id for a pill or inline icon at `pill_start` inside `node_id`,
/// keeping sibling icons in one text element independent in both playback clocks and atlas slots.
#[inline]
#[doc(hidden)] pub fn pill_icon_scope(node_id: NodeId, pill_start: u32) -> u64 {
    (node_id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((u64::from(pill_start) + 1) << 32) ^ 0xA5A5_5A5A) | 1
}

impl IconPaint<'_> {
    /// An icon inside text (a pill's or an inline one), `drawn` points square at `at`, rasterized
    /// at `px`: animated while motion isn't reduced (or playback is explicitly controlled), else
    /// its static quad.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn inline(
        &mut self,
        icon: &'static crate::text::Icon,
        px: u32,
        drawn: f32,
        at: [f32; 2],
        fg: Color,
        rate: crate::AnimRate,
        playback: crate::AnimPlayback,
        scope_id: u64,
    ) {
        let source = crate::text::IconSource::Static(icon);
        if cfg!(any(feature = "animated-icons", test, feature = "test-helpers"))
            && (!self.reduced_motion || !playback.is_auto())
            && self.text.icon_kind(icon) == crate::text::IconKind::AnimatedMono
            && self.animated(&source, (px, px as f32), at, drawn, (0.0, crate::text::Facing::Upright), 1.0, rate, playback, scope_id, fg)
        {
            return;
        }
        let IconPaint { ref mut text, ref mut paint, ref mut instances, o, srgb, clip, fade, .. } = *self;
        if let Some(q) = text.icon_quad(icon, px, at) {
            let inst = icon_inst(&q, at, drawn, 0.0, premul(fg, o, srgb), clip, fade);
            if paint.paint_rank.is_some() && inst.uv[2] > 0.0 {
                paint.icon_aprons.push(apron_key(&inst));
            }
            instances.push(inst);
        }
    }

    /// Paints a monochrome animated icon via its double-buffered glyph-atlas tile pair, gating wakes
    /// on visibility (`live_visible`), non-zero alpha (`> 1/255`), and active state. Returns `false`
    /// when the caller should fall back to the static `t = 0` quad.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn animated(
        &mut self,
        ic: &crate::text::IconSource,
        sized: (u32, f32),
        at: [f32; 2],
        draw_side: f32,
        (turn, facing): (f32, crate::text::Facing),
        stroke_scale: f32,
        rate: crate::AnimRate,
        playback: crate::AnimPlayback,
        scope_id: u64,
        color: Color,
    ) -> bool {
        let IconPaint {
            ref mut text, ref mut paint, ref mut instances, reduced_motion, live_visible, t, time_scale, node_id, o, srgb, clip, fade,
        } = *self;
        const ALPHA_MIN: f32 = 1.0 / 255.0;
        if o <= ALPHA_MIN || color.a <= ALPHA_MIN {
            return false;
        }
        let Some((dur, is_indef)) = text.icon_anim_clip_info_source(ic) else {
            return false;
        };
        let ic_key = ic.cache_key();
        // Occluded, minimised, or hidden windows must not rasterize or keep the frame loop awake
        // (`loop_sleep.rs:153`), but still report `animated_icons_shown` so Windows occlusion polling
        // (`look.rs:88`) wakes when uncovered.
        if !live_visible {
            let clock = paint.icon_playback_clock(node_id, scope_id, ic_key);
            let input = crate::text::PlaybackInput { playback, clock, reduced_motion };
            if text.icon_anim_live_with_playback_source(ic, t, input) {
                paint.animated_icons_shown = true;
                paint.node_animated_icon = true;
            }
            return false;
        }
        let (mount_t, clock_snap) = if playback.is_auto() && is_indef && !paint.has_icon_playback_clock(node_id, scope_id, ic_key) {
            (0.0, crate::PlaybackClock::new())
        } else {
            let clock = paint.icon_playback_clock_mut(node_id, scope_id, ic_key);
            let sample = clock.advance(playback, dur, is_indef, t, reduced_motion);
            let mt = if playback.is_auto() && !is_indef { t - sample.sample_t } else { 0.0 };
            (mt, *clock)
        };
        let input = crate::text::PlaybackInput { playback, clock: clock_snap, reduced_motion };
        let Some(anim) = text.animated_icon_quad_with_playback_source(ic, sized, at, facing, stroke_scale, rate, t, mount_t, input, scope_id) else {
            return false;
        };
        match anim.state {
            crate::text::AnimState::Moving => {
                paint.animated_icons_shown = true;
                paint.node_animated_icon = true;
                if time_scale > 0.0 {
                    paint.animated_icons = true;
                }
            }
            crate::text::AnimState::WaitingUntil(wake_at) => {
                paint.animated_icons_shown = true;
                paint.node_animated_icon = true;
                if time_scale > 0.0 {
                    paint.note_icon_anim_wake(wake_at);
                }
            }
            crate::text::AnimState::Finished => {}
        }
        let inst = icon_inst(&anim.quad, at, draw_side, turn, premul(color, o, srgb), clip, fade);
        let slot_index = instances.len();
        if paint.paint_rank.is_some() && inst.uv[2] > 0.0 {
            paint.icon_aprons.push(apron_key(&inst));
        }
        if !matches!(anim.state, crate::text::AnimState::Finished) {
            paint.keep.or_insert().cycles.record_icon(super::super::keep::cycle::IconSlot {
                at: slot_index,
                node_id,
                scope_id,
                ic: ic.clone(),
                sized,
                origin: at,
                draw_side,
                turn,
                facing,
                stroke_scale,
                rate,
                playback,
                rect: inst.rect,
            });
        }
        instances.push(inst);
        true
    }
}
