//! Zero-rasterization geometry-and-interaction frame stepping (`Runtime::step_headless`).
//!
//! Advances the full runtime frame pipeline (clock, timers, polls, input, commits, layout, motion,
//! scroll, hit-testing, hover, `ime_area`, `keep_on_screen`, `on_drawn_layout`, `on_visible`)
//! without emitting GPU `Instance`s, allocating [`SnapshotFrame`] commands, running the masked
//! `SecretInput` rebuild pass, or rasterizing into the glyph / image atlases.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use super::super::*;

#[allow(clippy::too_many_arguments)]
fn observe_animated_icon_state(
    text: &mut crate::text::TextSystem,
    paint: &mut paint_state::PaintState,
    node_id: NodeId,
    ic: &crate::text::IconSource,
    icon_playback: crate::AnimPlayback,
    live_visible: bool,
    t: f64,
    time_scale: f32,
    reduced_motion: bool,
) {
    if reduced_motion && icon_playback.is_auto() {
        return;
    }
    let Some((dur, is_indef)) = text.icon_anim_clip_info_source(ic) else {
        return;
    };
    let ic_key = ic.cache_key();
    let has_clock = paint.has_icon_playback_clock(node_id, node_id.0, ic_key);
    let probe = if !live_visible {
        paint.icon_playback_clock(node_id, node_id.0, ic_key)
    } else if icon_playback.is_auto() && is_indef && !has_clock {
        crate::PlaybackClock::new()
    } else {
        let mut c = paint.icon_playback_clock(node_id, node_id.0, ic_key);
        let _ = c.advance(icon_playback, dur, is_indef, t, reduced_motion);
        c
    };
    let input = crate::text::PlaybackInput {
        playback: icon_playback,
        clock: probe,
        reduced_motion,
    };
    let is_live = text.icon_anim_live_with_playback_source(ic, t, input);
    if live_visible
        && (!icon_playback.is_auto() || !is_indef || has_clock)
        && (is_live || has_clock)
    {
        *paint.icon_playback_clock_mut(node_id, node_id.0, ic_key) = probe;
    }
    if is_live {
        paint.animated_icons_shown = true;
        paint.node_animated_icon = true;
        if live_visible && time_scale > 0.0 {
            paint.animated_icons = true;
        }
    }
}

impl PaintBuildSnapshotHeadlessStepCoreExt for RuntimeCore {
    /// Advances one frame without emitting GPU instances or snapshot commands, returning `true`
    /// whenever state, layout, animation, or visual geometry changed (or another frame is
    /// requested), including the final landing frame of exit or spring animations.
    fn step_headless(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool {
        struct Guard<'a> {
            core: &'a mut RuntimeCore,
            build_gen0: u64,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                if let Some(fast) = self.core.paint.fast.get_mut() { fast.headless_step = false; }
                if self.core.tree.build_gen != self.build_gen0 {
                    self.core.paint.keep.or_insert().off_once = true;
                    self.core.paint.keep.or_insert().cycles.begin(0);
                }
            }
        }
        let was_built = self.tree.built && self.tree.built_matches();
        let build_gen0 = self.tree.build_gen;
        let commits0 = self.commit.commits;
        let splices0 = self.commit.retained.stats.splices;
        let pre_stamp = {
            let fast = self.paint.fast.or_insert();
            let pre = fast.idle_stamp;
            fast.last_idle_quiet_skip = false;
            fast.headless_step = true;
            pre
        };
        let guard = Guard {
            core: self,
            build_gen0,
        };
        let animating = guard.core.frame(app, dt);
        let (last_idle_quiet_skip, cur_stamp) = guard.core.paint.fast.get().map_or((false, None), |fast| (fast.last_idle_quiet_skip, fast.idle_stamp));
        let quiet_skip = last_idle_quiet_skip
            && !animating
            && !guard.core.stale()
            && !guard.core.has_immediate_wake_pending()
            && !guard.core.wake_deadline().is_some_and(|due| due <= guard.core.clock)
            && was_built
            && guard.core.tree.build_gen == build_gen0
            && guard.core.commit.commits == commits0
            && guard.core.commit.retained.stats.splices == splices0
            && pre_stamp.is_some()
            && cur_stamp == pre_stamp;
        drop(guard);
        !quiet_skip
    }

    /// Whether every `Pixels` handle observed during the last geometry-only pass (`step_headless`
    /// or `frame_snapshot`) still matches its recorded `(id, generation)` signature.
    #[inline]
    fn headless_shown_pixels_current(&self) -> bool {
        self.paint.fast.get().is_none_or(|fast| fast.headless_pixels.iter().all(|&(idx, pid, pgen)| {
            self.tree
                .get_node(idx)
                .and_then(|n| n.vis.pixels.as_ref())
                .is_some_and(|p| p.signature() == (pid, pgen))
        }))
    }

    /// Whether any mounted versioned shape has a revision newer than what the last geometry-only
    /// pass (`step_headless` / `frame_snapshot`) observed in `headless_shape_revs`.
    ///
    /// Both `finish_versioned_shape_frame` and this check walk `tree.versioned_shape_nodes` in
    /// identical order, so a single monotonic cursor validates every mounted shape in `O(n)`.
    #[inline]
    fn has_dirty_headless_shape(&self, active_only: bool) -> bool {
        let recorded = self.paint.fast.get().map_or(&[][..], |fast| fast.headless_shape_revs.as_slice());
        let mut cur = 0usize;
        for &i in &self.tree.versioned_shape_nodes {
            let Some(n) = self.tree.get_node(i) else {
                continue;
            };
            let Some(sb) = n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()) else {
                continue;
            };
            let relevant = if active_only { sb.is_active() } else { sb.is_versioned() };
            if !relevant {
                continue;
            }
            let target = (n.id, n.epoch, sb.current_rev());
            while cur < recorded.len() && recorded[cur] != target {
                cur += 1;
            }
            if cur >= recorded.len() {
                return true;
            }
            cur += 1;
        }
        false
    }

    /// Updates animated SVG wake/activity flags for `ic` on node `i` during `frame_snapshot`
    /// without rasterizing into the glyph atlas.
    #[cold]
    #[inline(never)]
    fn observe_headless_animated_icon(
        &mut self,
        i: usize,
        ic: &crate::text::IconSource,
        o: f32,
        color: Color,
    ) {
        if o <= 1.0 / 255.0 || color.a <= 1.0 / 255.0 {
            return;
        }
        let node_id = self.tree.node(i).id;
        let icon_playback = self
            .scene
            .get(node_id, P_ICON_PROGRESS)
            .map(crate::AnimPlayback::progress)
            .unwrap_or(self.tree.node(i).vis.icon_playback);
        observe_animated_icon_state(
            &mut self.text,
            &mut self.paint,
            node_id,
            ic,
            icon_playback,
            self.frame.live.visible(),
            self.t,
            self.time_scale,
            self.reduced_motion,
        );
    }

    #[cold]
    #[inline(never)]
    fn observe_headless_node_icon(
        &mut self,
        i: usize,
        o: f32,
        pinh: &Inh,
        pressed: f32,
        press_to: Option<Color>,
    ) {
        if o <= 1.0 / 255.0 {
            return;
        }
        let n = self.tree.node(i);
        let node_id = n.id;
        let icon_playback = self
            .scene
            .get(node_id, P_ICON_PROGRESS)
            .map(crate::AnimPlayback::progress)
            .unwrap_or(n.vis.icon_playback);
        if self.reduced_motion && icon_playback.is_auto() {
            return;
        }
        let base_color = n.vis.icon.as_ref().map_or(Color::TRANSPARENT, |(_, c)| *c);
        let group = group_lit(&self.scene, n, self.paint.inh_mod_of(pinh).group);
        let text_color = self.color(node_id, P_TEXT, base_color);
        let color = paint_tracks::press_tint(
            paint_tracks::group_tint(self.tree.node(i), text_color, group),
            press_to,
            pressed,
        );
        if color.a <= 1.0 / 255.0 {
            return;
        }
        let live_visible = self.frame.live.visible();
        let t = self.t;
        let time_scale = self.time_scale;
        let reduced_motion = self.reduced_motion;
        let RuntimeCore { tree, text, paint, .. } = self;
        if let Some((ic, _)) = tree.node(i).vis.icon.as_ref()
            && crate::runtime::hooks::icon_kind_source(text, ic)
                == crate::text::IconKind::AnimatedMono
        {
            observe_animated_icon_state(
                text,
                paint,
                node_id,
                ic,
                icon_playback,
                live_visible,
                t,
                time_scale,
                reduced_motion,
            );
        }
    }

    /// Geometry-and-wake stand-in for [`Self::snapshot_node_box`] during [`Self::step_headless`]:
    /// computes exact `border_inset` (so `clip_rounded` child `hit_clip` matches bit-for-bit),
    /// preserves `caret_blink_seen`, tracks shown `Pixels` revisions, and updates video,
    /// dot-cycle, and animated-SVG wake flags with zero GPU `Instance`s, zero `SnapshotFrame`
    /// commands, and zero glyph/image atlas rasterization (reusing scratch buffers rather than
    /// building GPU material/web-image/snapshot command lists).
    #[cold]
    #[inline(never)]
    fn headless_step_node_box(&mut self, node: primitives::NodePaint<'_>) -> [f32; 4] {
        let primitives::NodePaint {
            i, s, now, pinh, pcold_buf, r, r_exact, shape: (snaps, _, _),
            w, h, sc, o, base_opacity, m, clip, vp, pressed, press_to, cover, scale_motion,
            scale_lands_at_one, snap_rest, turn_index, caret, video_clock,
            video_signature, loop_vis, gliding, unscaled, un_snapped_offset,
            ..
        } = node;
        let n = self.tree.node(i);
        let node_id = n.id;
        let o = (o * n.vis.paint_alpha).clamp(0.0, 1.0);
        let has_area = w > 0.0 && h > 0.0;

        self.paint.caret_blink_seen |= caret.is_some();

        if has_area
            && let Some(pixels) = n.vis.pixels.as_ref()
        {
            let (pid, pgen) = pixels.signature();
            self.paint.fast.or_insert().headless_pixels.push((i, pid, pgen));
        }

        #[cfg(feature = "media")]
        if self.tree.node(i).vis.has_surface() {
            crate::runtime::paint::hooks::snapshot_surface_leaf(
                self,
                i,
                (w, h, now),
                None,
                video_clock,
                video_signature,
            );
        }
        #[cfg(not(feature = "media"))]
        let _ = (now, video_clock, video_signature);

        let border_inset = if has_area && self.tree.node(i).vis.border_width() > 0.0 {
            let stroke_user_sc = if self.tree.node(i)
                .vis
                .resolve_screen_units(
                    pcold_buf
                        .unwrap_or_else(|| self.paint.inh_cold_of(pinh))
                        .screen_units,
                )
                .non_scaling_strokes
                && sc > 1e-6
            {
                1.0
            } else {
                sc
            };
            let bw_px =
                pixel_snap::line_width(self.tree.node(i).vis.border_width() * s) * stroke_user_sc;
            let focus_flat = self.tree.node(i).focus.flat_within && self.focus_within(i);
            let focus_border = self.tree.node(i).focus.border.filter(|_| self.focus_ring_visible(i));
            let n = self.tree.node(i);
            let hov_v = if !focus_flat
                && (n.vis.tracks_hover_paint() || self.scene.store().is_animating(node_id, P_HOVER_C))
            {
                self.scene.get(node_id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let prs_v =
                if n.vis.tracks_press() || self.scene.store().is_animating(node_id, P_PRESS_C) {
                    self.scene.get(node_id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
                } else {
                    0.0
                };
            let group_border = n.vis.cold.get().and_then(|c| c.group_border);
            let grp_v = if group_border.is_some() {
                group_paint_lit(
                    &self.scene,
                    self.kbd.focus.keyboard(),
                    self.kbd.focus.path(),
                    n,
                    self.paint.inh_mod_of(pinh).group,
                )
            } else {
                0.0
            };
            let resolve_border = |rest| {
                paint_tracks::replace_color(
                    rest,
                    (group_border, grp_v),
                    (if focus_flat { None } else { n.vis.hover_border }, hov_v),
                    (n.vis.press_border, prs_v),
                )
            };
            let resolved_border = if let Some(fb) = focus_border {
                fb
            } else if bw_px > 0.0 {
                resolve_border(self.color(node_id, P_BORDER, n.vis.border())).0
            } else {
                Color::TRANSPARENT
            };
            let store = self.scene.store();
            let springing = store.has(node_id, P_BORDER_BOTTOM)
                && (store.is_animating(node_id, P_BORDER_BOTTOM)
                    || store.is_animating(node_id, P_BORDER));
            let mut border_bot_a = 0.0f32;
            if bw_px > 0.0 && focus_border.is_none() && (n.vis.border_bottom.is_some() || springing)
            {
                let rest_bot = self.color(
                    node_id,
                    P_BORDER_BOTTOM,
                    n.vis.border_bottom.unwrap_or(n.vis.border()),
                );
                border_bot_a = resolve_border(rest_bot).0.a * o;
            }
            if bw_px > 0.0 && focus_border.is_none() && let Some(rg) = n.vis.border_linear.as_deref() {
                border_bot_a = border_bot_a.max(rg.stops.iter().fold(0.0f32, |m, &(_, c)| m.max(c.a)) * o);
            }
            let sides_px = n
                .vis
                .border_sides
                .filter(|_| bw_px > 0.0)
                .map(|ws| ws.map(|v| pixel_snap::line_width(v * s) * stroke_user_sc));
            let padding_px = sides_px.unwrap_or([bw_px; 4]);
            let border_c = scale_color_alpha(resolved_border, o);
            if bw_px > 0.0 && border_c.a.max(border_bot_a) > 0.0005 {
                padding_px
            } else {
                [0.0; 4]
            }
        } else {
            [0.0; 4]
        };

        let content_clip = if self.tree.node(i).collapsing()
            && !self.tree.node(i).clips_both_axes()
        {
            intersect(clip, r)
        } else {
            clip
        };

        self.ensure_text_layout(i);
        if self.tree.node(i)
            .text_layout()
            .is_some_and(|l| matches!(l, crate::text::TextLayout::Paragraphs(p) if p.waiting()))
        {
            let shown = if turn_index == 0 {
                [content_clip[1].max(vp[1] - m), content_clip[3].min(vp[3] + m)]
            } else {
                [content_clip[1], content_clip[3]]
            };
            let (pc_rigid_err, pc_phase, pc_phase_err, pc_still_0, pc_contain, pc_steady, pc_corr, pc_gliding) = {
                let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                (pc.scroll_rigid_err, pc.snap_phase, pc.snap_phase_err, pc.still.0, pc.snap_contain, pc.snap_steady, pc.rigid_corr, pc.rigid_gliding)
            };
            let rigid = [
                pixel_snap::quantize_px(pinh.rigid[0] * s),
                scroll_pose::quantize_rigid_y(pinh.rigid[1], pc_rigid_err, pc_phase, pc_phase_err, s),
            ];
            let snap_disabled = pinh.snap_off() || self.tree.node(i).vis_flags.no_pixel_snap();
            let moving_to_one = scale_motion == ScaleMotion::Moving
                && scale_lands_at_one
                && (pc_still_0 - 1.0).abs() <= 1e-5;
            let contain_px = pc_contain.map(|v| v * s);
            let contain_shift = [
                (contain_px[0] + 0.5).floor() - contain_px[0],
                (contain_px[1] + 0.5).floor() - contain_px[1],
            ];
            let steady = pc_steady.map(|v| pixel_snap::quantize_px(v * s));
            let exact_off = if pinh.snap_shifted() || un_snapped_offset {
                [0.0; 2]
            } else if let Some(sr) = snap_rest.filter(|_| unscaled) {
                let eo = sr.exact_off(steady);
                [eo[0] + contain_shift[0], eo[1] + contain_shift[1]]
            } else if snaps && !snap_disabled && moving_to_one {
                let eff_shift = pixel_snap::rigid_shift_px(rigid, pc_corr, pc_gliding);
                let rigid_shift: [f32; 2] = core::array::from_fn(|a| {
                    let (rg, st) = (rigid[a], steady[a]);
                    (eff_shift[a] - rg) - ((st + 0.5).floor() - st) + contain_shift[a]
                });
                core::array::from_fn(|a| {
                    let q = pixel_snap::quantize_px(r_exact[a] - rigid[a]) + rigid[a];
                    q - r[a] + rigid_shift[a]
                })
            } else {
                contain_shift
            };
            self.fill_visible_by_line(
                i, r, exact_off, sc, cover, scale_motion, pc_still_0, moving_to_one, gliding, shown,
            );
        }

        if self.tree.node(i).vis.icon.is_some() {
            if cover.is_none() && scale_motion == ScaleMotion::Live {
                self.paint.scale_frame = Some(AnotherFrame);
            }
            self.observe_headless_node_icon(i, o, pinh, pressed, press_to);
        }

        if let Some(spec) = self.tree.node(i)
            .vis
            .cold
            .get()
            .and_then(|c| c.dot_cycle.as_deref())
            .copied()
            && spec.view.is_finite()
            && spec.view > 0.0
            && has_area
            && spec.color.a.is_finite()
            && spec.color.a > 0.0
        {
            let node_time_scale = self.scene.store().node_time_scale(node_id);
            let held = spec.held(self.reduced_motion);
            let wakes = !held
                && loop_vis
                && base_opacity >= 1.0 / 255.0
                && spec.has_animated_dots();
            self.arm_dot_cycle_wake(&spec, wakes, node_time_scale, None);
        }

        border_inset
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotHeadlessStepCoreExt {
    fn step_headless(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool;
    fn headless_shown_pixels_current(&self) -> bool;
    fn has_dirty_headless_shape(&self, active_only: bool) -> bool;
    fn observe_headless_animated_icon(&mut self, i: usize, ic: &crate::text::IconSource, o: f32, color: Color);
    fn observe_headless_node_icon(&mut self, i: usize, o: f32, pinh: &Inh, pressed: f32, press_to: Option<Color>);
    fn headless_step_node_box(&mut self, node: primitives::NodePaint<'_>) -> [f32; 4];
}