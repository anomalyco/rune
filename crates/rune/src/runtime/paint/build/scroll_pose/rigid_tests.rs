//! Unit and runtime tests for high-velocity fallback `WheelEase` pixel snapping (with per-axis
//! hysteresis and `time_scale` scaling), low-velocity sub-pixel settle-tail continuity, and
//! `loop_step_checked` parity across `slow -> fast` and `fast -> slow` mode transitions.

use super::{
    FAST_WHEEL_SNAP_ENTER_PX_PER_SEC, FAST_WHEEL_SNAP_EXIT_PX_PER_SEC, TEST_SCROLL_PIXEL_SNAP,
    should_snap_fast_wheel_axis,
};
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, GesturePhase, Runtime, ScrollSpec, TextStyle, WheelCurve,
    WheelEvent, col, el, row, text,
};

struct ScopedScrollPixelSnap(Option<Option<bool>>);

impl ScopedScrollPixelSnap {
    fn set(val: Option<bool>) -> Self {
        let prev = TEST_SCROLL_PIXEL_SNAP.with(|c| c.replace(Some(val)));
        Self(prev)
    }
}

impl Drop for ScopedScrollPixelSnap {
    fn drop(&mut self) {
        TEST_SCROLL_PIXEL_SNAP.with(|c| c.set(self.0));
    }
}

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

fn fill_coord_by_alpha<S: 'static>(rt: &Runtime<S>, alpha: f32, axis: usize) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.params[1] == KIND_RECT && (i.fill[3] - alpha).abs() < 0.02)
        .unwrap_or_else(|| panic!("missing KIND_RECT with alpha ~ {alpha}"))
        .rect[axis]
}

#[test]
fn should_snap_fast_wheel_axis_respects_hysteresis_time_scale_and_env_override() {
    assert_eq!(FAST_WHEEL_SNAP_ENTER_PX_PER_SEC, 320.0);
    assert_eq!(FAST_WHEEL_SNAP_EXIT_PX_PER_SEC, 200.0);

    // Entering from smooth (`was_snapped = false`) requires >= 320 px/s.
    assert!(!should_snap_fast_wheel_axis(0.0, 1.0, 1.5, None, false));
    assert!(!should_snap_fast_wheel_axis(240.0, 1.0, 1.0, None, false));
    assert!(!should_snap_fast_wheel_axis(212.0, 1.0, 1.5, None, false)); // 318 px/s
    assert!(should_snap_fast_wheel_axis(320.0, 1.0, 1.0, None, false));
    assert!(should_snap_fast_wheel_axis(-256.0, 1.0, 1.25, None, false)); // 320 px/s

    // Staying snapped (`was_snapped = true`) holds across the 200..320 px/s hysteresis band.
    assert!(should_snap_fast_wheel_axis(246.7, 1.0, 1.0, None, true));
    assert!(should_snap_fast_wheel_axis(237.1, 1.0, 1.0, None, true));
    assert!(should_snap_fast_wheel_axis(200.0, 1.0, 1.0, None, true));
    assert!(!should_snap_fast_wheel_axis(199.0, 1.0, 1.0, None, true));
    assert!(!should_snap_fast_wheel_axis(-132.0, 1.0, 1.5, None, true)); // 198 px/s

    // `time_scale` scales curve velocity to real-time screen speed.
    assert!(!should_snap_fast_wheel_axis(400.0, 0.25, 1.5, None, false)); // 150 px/s
    assert!(!should_snap_fast_wheel_axis(400.0, 0.25, 1.5, None, true)); // 150 px/s < 200
    assert!(should_snap_fast_wheel_axis(200.0, 2.0, 1.0, None, false)); // 400 px/s >= 320

    // Explicit RUNE_SCROLL_PIXEL_SNAP=0 disables fast-wheel snapping for A/B testing.
    assert!(!should_snap_fast_wheel_axis(2000.0, 1.0, 2.0, Some(false), false));
    assert!(!should_snap_fast_wheel_axis(2000.0, 1.0, 2.0, Some(false), true));
    assert!(should_snap_fast_wheel_axis(320.0, 1.0, 1.0, Some(true), false));

    // Non-finite or non-positive scale, time_scale, or velocity fail closed to false.
    assert!(!should_snap_fast_wheel_axis(f64::NAN, 1.0, 1.5, None, true));
    assert!(!should_snap_fast_wheel_axis(f64::INFINITY, 1.0, 1.5, None, true));
    assert!(!should_snap_fast_wheel_axis(500.0, 0.0, 1.5, None, true));
    assert!(!should_snap_fast_wheel_axis(500.0, -1.0, 1.5, None, true));
    assert!(!should_snap_fast_wheel_axis(500.0, f32::NAN, 1.5, None, true));
    assert!(!should_snap_fast_wheel_axis(500.0, 1.0, 0.0, None, true));
    assert!(!should_snap_fast_wheel_axis(500.0, 1.0, -1.5, None, true));
    assert!(!should_snap_fast_wheel_axis(500.0, 1.0, f32::NAN, None, true));
}

#[test]
fn fast_fallback_wheel_ease_snaps_to_pixels_for_paint_keep_while_slow_tail_glides_outlines() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..48).map(|i| {
                let alpha = if i == 6 { 0.85 } else { 0.25 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color {
                        r: 0.2,
                        g: 0.3,
                        b: 0.4,
                        a: alpha,
                    })
                    .child(
                        text(format!("Timeline row {i:02} fallback wheel"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let _default_env = ScopedScrollPixelSnap::set(None);

    for (scale, curve) in [
        (1.25_f32, WheelCurve::Chromium),
        (1.5_f32, WheelCurve::Chromium),
        (1.5_f32, WheelCurve::FastStart),
    ] {
        let mut rt = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
        rt.set_system_reduced_motion(false);
        rt.set_wheel_glide(true);
        rt.set_wheel_curve(curve);
        rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
        rt.text.atlas.outlines.set_support(Support::Drawn);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        assert!(rt.outline_gliding(), "discrete GPU default has outline_gliding=true");
        rt.frame(0.0);
        rt.pointer_move(120.0, 120.0);
        rt.frame(1.0 / 120.0);

        let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
        let scroll_id = rt.tree.nodes[scroll_idx].id;

        rt.wheel_event(WheelEvent::new(0.0, -100.0).at(120.0, 120.0).notch(true));

        let mut prev_y = fill_coord_by_alpha(&rt, 0.85, 1);
        let mut prev_fast = false;
        let mut entered_fast = false;
        let mut fast_frames = 0usize;
        let mut fast_kept_frames = 0usize;
        let mut fast_atlas_frames = 0usize;
        let mut tail_frac_frames = 0usize;
        let mut tail_outline_frames = 0usize;

        for step in 1..=160 {
            let moving = rt.frame(1.0 / 120.0);
            let y = fill_coord_by_alpha(&rt, 0.85, 1);
            let dy = y - prev_y;
            let wheel_vel_px = rt
                .scroll
                .scrolls
                .get(&scroll_id)
                .and_then(|st| st.mode.wheel())
                .map_or(0.0, |c| c.velocity().abs() * f64::from(scale));

            let is_fast = should_snap_fast_wheel_axis(
                wheel_vel_px / f64::from(scale),
                1.0,
                scale,
                None,
                prev_fast,
            );
            if is_fast {
                entered_fast = true;
                fast_frames += 1;
                assert!(
                    whole(y),
                    "scale={scale} curve={curve:?} step={step}: fast WheelEase row y={y} must snap to whole device pixel"
                );
                if prev_fast {
                    assert!(
                        whole(dy),
                        "scale={scale} curve={curve:?} step={step}: consecutive fast WheelEase dy={dy} must be integer px"
                    );
                }
                if rt.paint_keep_last_kept() > 0 {
                    fast_kept_frames += 1;
                }
                let glyphs: Vec<_> = rt
                    .instances
                    .iter()
                    .filter(|q| q.params[1] == KIND_GLYPH)
                    .collect();
                assert!(!glyphs.is_empty());
                if glyphs.iter().all(|g| g.radii[3] == 0.0) {
                    fast_atlas_frames += 1;
                }
            } else if entered_fast
                && !whole(y)
                && rt
                    .scroll
                    .scrolls
                    .get(&scroll_id)
                    .is_some_and(|st| st.mode.wheel().is_some())
            {
                // Count settle-tail frames strictly after entering fast mode (excluding ramp-in).
                tail_frac_frames += 1;
                let glyphs: Vec<_> = rt
                    .instances
                    .iter()
                    .filter(|q| q.params[1] == KIND_GLYPH)
                    .collect();
                assert!(!glyphs.is_empty());
                if glyphs.iter().all(|g| g.radii[3] == 1.0) {
                    tail_outline_frames += 1;
                }
            }

            assert_eq!(
                rt.paint_keep_mismatches(),
                0,
                "scale={scale} curve={curve:?} step={step}: PaintKeep mismatch"
            );
            prev_y = y;
            prev_fast = is_fast;
            if !moving {
                break;
            }
        }

        assert!(
            fast_frames >= 10,
            "scale={scale} curve={curve:?}: expected >= 10 fast snapped frames, got {fast_frames}"
        );
        assert!(
            fast_kept_frames * 100 >= fast_frames * 70,
            "scale={scale} curve={curve:?}: fast snapped frames must reuse PaintKeep ({fast_kept_frames}/{fast_frames})"
        );
        assert!(
            fast_atlas_frames >= fast_frames.saturating_sub(2),
            "scale={scale} curve={curve:?}: fast snapped frames must stay on Emit::Atlas ({fast_atlas_frames}/{fast_frames})"
        );
        let min_tail = if curve == WheelCurve::FastStart { 8 } else { 1 };
        assert!(
            tail_frac_frames >= min_tail,
            "scale={scale} curve={curve:?}: post-fast settle tail must preserve sub-pixel gliding ({tail_frac_frames} frames)"
        );
        assert!(
            tail_outline_frames >= min_tail,
            "scale={scale} curve={curve:?}: post-fast settle tail must preserve Windfoil outline gliding ({tail_outline_frames} frames)"
        );

        let settled_y = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(
            whole(settled_y),
            "scale={scale} curve={curve:?}: resting row must land on integer pixel ({settled_y})"
        );
        assert!(
            rt.instances
                .iter()
                .filter(|q| q.params[1] == KIND_GLYPH)
                .all(|g| g.radii[3] == 0.0),
            "scale={scale} curve={curve:?}: settled text must return to Emit::Atlas"
        );
    }

    // Explicit `RUNE_SCROLL_PIXEL_SNAP=0` keeps fast WheelEase continuous sub-pixel.
    let _force_continuous = ScopedScrollPixelSnap::set(Some(false));
    let mut rt_cont = Runtime::new((), view, (280.0, 240.0), Env::new(true, 1.5));
    rt_cont.set_system_reduced_motion(false);
    rt_cont.set_wheel_glide(true);
    rt_cont.set_wheel_curve(WheelCurve::Chromium);
    rt_cont.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt_cont.frame(0.0);
    rt_cont.pointer_move(120.0, 120.0);
    rt_cont.frame(1.0 / 120.0);
    let scroll_id = rt_cont
        .tree
        .nodes
        .iter()
        .find(|n| n.named("scroll"))
        .unwrap()
        .id;
    rt_cont.wheel_event(WheelEvent::new(0.0, -100.0).at(120.0, 120.0).notch(true));

    let mut fast_frac = 0usize;
    for _ in 0..40 {
        let moving = rt_cont.frame(1.0 / 120.0);
        let vel_px = rt_cont
            .scroll
            .scrolls
            .get(&scroll_id)
            .and_then(|st| st.mode.wheel())
            .map_or(0.0, |c| c.velocity().abs() * 1.5);
        if vel_px >= FAST_WHEEL_SNAP_ENTER_PX_PER_SEC
            && !whole(fill_coord_by_alpha(&rt_cont, 0.85, 1))
        {
            fast_frac += 1;
        }
        if !moving {
            break;
        }
    }
    assert!(
        fast_frac >= 3,
        "RUNE_SCROLL_PIXEL_SNAP=0 must keep fast WheelEase continuous sub-pixel (got {fast_frac})"
    );
}

#[test]
fn consecutive_chromium_notches_hold_fast_snap_across_hysteresis_band_without_chatter() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..64).map(|i| {
                let alpha = if i == 6 { 0.85 } else { 0.25 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: alpha })
                    .child(
                        text(format!("Retarget row {i:02}"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let scale = 1.5_f32;
    let mut rt = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::Chromium);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    rt.pointer_move(120.0, 120.0);
    rt.frame(1.0 / 120.0);

    let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;

    // First notch (-40 pt @ 1.5x = 60 px) peaks ~490 px/s, then decelerates into the 200..320 px/s
    // hysteresis band around step 19..20 where a second notch retargets the curve upward again.
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(120.0, 120.0).notch(true));

    let mut band_snapped_frames = 0usize;
    let mut fast_mode_transitions = 0usize;
    let mut prev_gliding = false;
    let mut saw_fast = false;
    let mut retargeted = false;

    for step in 1..=80 {
        let moving = rt.frame(1.0 / 120.0);
        let vel_px = rt
            .scroll
            .scrolls
            .get(&scroll_id)
            .and_then(|st| st.mode.wheel())
            .map_or(0.0, |c| c.velocity().abs() * f64::from(scale));
        let gliding = rt.paint.inh_cold_of(&rt.paint.inh_scratch[scroll_idx]).rigid_gliding[1];

        if step > 1 && gliding != prev_gliding {
            fast_mode_transitions += 1;
        }
        if !gliding && vel_px >= FAST_WHEEL_SNAP_EXIT_PX_PER_SEC {
            saw_fast = true;
            assert!(
                whole(fill_coord_by_alpha(&rt, 0.85, 1)),
                "step={step}: snapped row must stay on whole pixel"
            );
            if vel_px < FAST_WHEEL_SNAP_ENTER_PX_PER_SEC {
                band_snapped_frames += 1;
                if !retargeted {
                    retargeted = true;
                    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(120.0, 120.0).notch(true));
                }
            }
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "step={step}: PaintKeep mismatch");
        prev_gliding = gliding;
        if !moving {
            break;
        }
    }

    assert!(saw_fast && retargeted, "expected notch retarget while velocity was inside 200..320 px/s hysteresis band");
    assert!(
        band_snapped_frames >= 2,
        "hysteresis band must hold fast-snap across retarget dip (got {band_snapped_frames} frames)"
    );
    // At most 4 gliding toggles across the entire two-notch gesture: rest->ramp, ramp->fast,
    // fast->tail, tail->rest (never chattering across the retarget dip).
    assert!(
        fast_mode_transitions <= 4,
        "consecutive Chromium notches must not chatter snap mode (got {fast_mode_transitions} transitions)"
    );
}

#[test]
fn slow_motion_time_scale_keeps_wheel_ease_smooth_subpixel_with_outlines() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.time_scale(0.25);
        col()
            .key("scroll")
            .size(280.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..40).map(|i| {
                let alpha = if i == 6 { 0.85 } else { 0.25 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: alpha })
                    .child(
                        text(format!("Slow-mo row {i:02}"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let mut rt = Runtime::new((), view, (280.0, 240.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::Chromium);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.pointer_move(120.0, 120.0);
    rt.frame(1.0 / 120.0);

    // -60 pt @ 1.5x = 90 px -> peak unscaled speed ~675 px/s, but under `time_scale(0.25)` real
    // screen speed peaks at ~169 px/s (< 320 px/s) so it must glide smoothly sub-pixel throughout.
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(120.0, 120.0).notch(true));

    let mut frac_outline_frames = 0usize;
    let mut fast_snapped_mid_curve = 0usize;
    let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;

    for _ in 0..80 {
        let moving = rt.frame(1.0 / 120.0);
        if rt
            .scroll
            .scrolls
            .get(&scroll_id)
            .is_some_and(|st| st.mode.wheel().is_some())
        {
            let gliding = rt.paint.inh_cold_of(&rt.paint.inh_scratch[scroll_idx]).rigid_gliding[1];
            if !gliding {
                fast_snapped_mid_curve += 1;
            }
            if !whole(fill_coord_by_alpha(&rt, 0.85, 1))
                && rt
                    .instances
                    .iter()
                    .filter(|q| q.params[1] == KIND_GLYPH)
                    .all(|g| g.radii[3] == 1.0)
            {
                frac_outline_frames += 1;
            }
        }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        if !moving {
            break;
        }
    }
    assert_eq!(
        fast_snapped_mid_curve, 0,
        "time_scale(0.25) slow-motion wheel must never enter fast pixel snap"
    );
    assert!(
        frac_outline_frames >= 10,
        "time_scale(0.25) slow-motion wheel must glide smoothly on Windfoil outlines (got {frac_outline_frames})"
    );
}

#[test]
fn fast_fallback_wheel_ease_snaps_only_active_axis_on_scroll_xy() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let grid = col().key("grid").children((0..30).map(|r| {
            row().key(format!("r{r}")).children((0..20).map(move |c| {
                let alpha = if r == 6 && c == 2 { 0.85 } else { 0.25 };
                el().key(format!("c{c}"))
                    .size(48.0, 24.0)
                    .fill(Color::WHITE.alpha(alpha))
            }))
        }));
        col().key("board").size(220.0, 220.0).scroll_xy().child(grid)
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let scale = 1.5_f32;
    let mut rt = Runtime::new((), view, (220.0, 220.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::Chromium);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.frame(0.0);
    rt.pointer_move(110.0, 110.0);
    rt.frame(1.0 / 120.0);

    let board_id = rt.tree.nodes.iter().find(|n| n.named("board")).unwrap().id;
    // Start a slow horizontal glide (< 320 px/s peak) while delivering a fast vertical WheelEase notch.
    rt.update(|_, tx| tx.scroll_to("board", 20.0, 0.0));
    rt.frame(1.0 / 120.0);
    rt.wheel_event(WheelEvent::new(0.0, -100.0).at(110.0, 110.0).notch(true));

    let mut both_checked = 0usize;
    for _ in 0..40 {
        let moving = rt.frame(1.0 / 120.0);
        let vel_y_px = rt
            .scroll
            .scrolls
            .get(&board_id)
            .and_then(|st| st.mode.wheel())
            .map_or(0.0, |c| c.velocity().abs() * f64::from(scale));
        if vel_y_px >= FAST_WHEEL_SNAP_ENTER_PX_PER_SEC {
            let x = fill_coord_by_alpha(&rt, 0.85, 0);
            let y = fill_coord_by_alpha(&rt, 0.85, 1);
            assert!(whole(y), "fast vertical WheelEase must snap Y: y={y}");
            if !whole(x) {
                both_checked += 1;
            }
        }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        if !moving {
            break;
        }
    }
    assert!(
        both_checked >= 3,
        "vertical fast-wheel snap must preserve independent horizontal sub-pixel glide (got {both_checked})"
    );
}

#[test]
fn wheel_ease_loop_step_checked_bails_and_matches_across_slow_to_fast_and_fast_to_slow() {
    const DT: f64 = 1.0 / 120.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .w_full()
            .pt(120.0)
            .gap(12.0)
            .child(
                el().key("card-a")
                    .size(260.0, 36.0)
                    .fill(Color { r: 0.25, g: 0.45, b: 0.75, a: 0.85 }),
            )
            .child(
                el().key("card-b")
                    .size(260.0, 36.0)
                    .fill(Color { r: 0.35, g: 0.55, b: 0.45, a: 0.65 }),
            )
            .child(el().key("spacer").size(10.0, 320.0))
            .child(el().key("off-1").size(260.0, 48.0).fill(Color::WHITE.alpha(0.3)))
            .child(el().key("off-2").size(260.0, 120.0).fill(Color::WHITE.alpha(0.3)));
        col().size(340.0, 360.0).child(
            col().key("vp")
                .size(300.0, 340.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let scale = 1.5_f32;
    let mut rt = Runtime::new((), view, (340.0, 360.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::Chromium);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt.frame(DT);

    let vp_idx = rt.tree.nodes.iter().position(|n| n.named("vp")).unwrap();
    // -75 pt @ 1.5x = 112.5 px on Chromium: ramps smoothly (< 320 px/s), crosses slow -> fast
    // (>= 320 px/s), cruises fast-snapped (>= 200 px/s), crosses fast -> slow (< 200 px/s), and
    // finishes in a smooth sub-pixel settle tail while keeping all visible cards in the safe band.
    rt.wheel_event(WheelEvent::new(0.0, -75.0).at(150.0, 150.0).notch(true));
    rt.frame(DT); // fresh t = 0 frame seeds ScrollSlot in smooth mode

    let mut smooth_before_hits = 0usize;
    let mut fast_hits = 0usize;
    let mut smooth_after_hits = 0usize;
    let mut saw_slow_to_fast_bail = false;
    let mut saw_fast_to_slow_bail = false;
    let mut prev_gliding = rt.paint.inh_cold_of(&rt.paint.inh_scratch[vp_idx]).rigid_gliding[1];
    assert!(prev_gliding, "Chromium t=0 frame starts in smooth gliding mode");

    for step in 1..=36 {
        let res = rt.core_mut().loop_step_checked(DT);
        let moving = rt.frame(DT);
        let cur_gliding = rt.paint.inh_cold_of(&rt.paint.inh_scratch[vp_idx]).rigid_gliding[1];

        if res == Err("checked against an ordinary frame") {
            assert_eq!(
                rt.core_mut().loop_checked(),
                Some((0, 0.0)),
                "step={step}: loop_step_checked prediction diverged from ordinary build"
            );
            assert_eq!(
                cur_gliding, prev_gliding,
                "step={step}: accepted loop_step must never disagree with build's rigid_gliding"
            );
            if cur_gliding {
                if !saw_slow_to_fast_bail {
                    smooth_before_hits += 1;
                } else {
                    smooth_after_hits += 1;
                }
            } else {
                fast_hits += 1;
            }
        } else {
            if prev_gliding && !cur_gliding {
                saw_slow_to_fast_bail = true;
            }
            if !prev_gliding && cur_gliding {
                saw_fast_to_slow_bail = true;
            }
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "step={step}: PaintKeep mismatch");
        prev_gliding = cur_gliding;
        if !moving {
            break;
        }
    }

    assert!(
        smooth_before_hits >= 1,
        "expected loop_step_checked hits during smooth ramp-in (got {smooth_before_hits})"
    );
    assert!(
        saw_slow_to_fast_bail,
        "cached scroll slot must bail out cleanly on slow -> fast snap transition"
    );
    assert!(
        fast_hits >= 10,
        "expected loop_step_checked hits during fast snapped cruise (got {fast_hits})"
    );
    assert!(
        saw_fast_to_slow_bail,
        "cached scroll slot must bail out cleanly on fast -> slow settle-tail transition"
    );
    assert!(
        smooth_after_hits >= 1,
        "expected loop_step_checked hits during smooth settle tail (got {smooth_after_hits})"
    );
}

#[test]
fn scroll_translations_stay_on_atlas_and_snap_across_wheel_glide_and_momentum_from_frame_zero() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..90).map(|i| {
                let alpha = if i == 6 { 0.85 } else { 0.25 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: alpha })
                    .child(
                        text(format!("Scroll row {i:02} atlas snap"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let scale = 1.5_f32;
    let assert_all_atlas = |rt: &Runtime<()>, label: &str| {
        let glyphs: Vec<_> = rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty(), "{label}: must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "{label}: 1:1 scroll translation must stay on Emit::Atlas without Outline thrash"
        );
    };

    // 1. Frame 0 FastStart WheelEase: snaps immediately on Frame 0 (even when
    //    `st.mode.hand().scrolling` is false) and persists hysteresis on `RigidTrack`.
    {
        let mut rt = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
        rt.set_system_reduced_motion(false);
        rt.set_wheel_glide(true);
        rt.set_wheel_curve(WheelCurve::FastStart);
        rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
        rt.text.atlas.outlines.set_support(Support::Drawn);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        rt.frame(0.0);
        rt.pointer_move(120.0, 120.0);
        rt.frame(1.0 / 120.0);

        let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
        rt.wheel_event(WheelEvent::new(0.0, -100.0).at(120.0, 120.0).notch(true));
        rt.frame(1.0 / 120.0); // Frame 0 of wheel_notch
        assert!(
            !rt.paint.inh_cold_of(&rt.paint.inh_scratch[scroll_idx]).rigid_gliding[1],
            "FastStart notch must enter whole-pixel fast-snap immediately on Frame 0"
        );
        assert!(whole(fill_coord_by_alpha(&rt, 0.85, 1)), "Frame 0 row must be whole-pixel snapped");
        assert_all_atlas(&rt, "wheel frame 0");

        let (mut snapped_atlas, mut kept_frames) = (1usize, 0usize);
        for step in 2..=60 {
            let moving = rt.frame(1.0 / 120.0);
            let snapped = !rt.paint.inh_cold_of(&rt.paint.inh_scratch[scroll_idx]).rigid_gliding[1];
            if snapped {
                assert_all_atlas(&rt, &format!("wheel snapped step={step}"));
                snapped_atlas += 1;
            }
            if rt.paint_keep_last_kept() > 0 {
                kept_frames += 1;
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "wheel step={step}");
            if !moving {
                break;
            }
        }
        assert_all_atlas(&rt, "wheel settled");
        assert!(snapped_atlas >= 10, "wheel cruise must snap on Emit::Atlas (got {snapped_atlas})");
        assert!(kept_frames >= 8, "wheel cruise must reuse PaintKeep (got {kept_frames})");
    }

    // 2. Programmatic ScrollMode::Glide: snaps during fast cruise on Emit::Atlas and releases cleanly.
    {
        let mut rt = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
        rt.set_system_reduced_motion(false);
        rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
        rt.text.atlas.outlines.set_support(Support::Drawn);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        rt.frame(0.0);

        let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
        rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 420.0));
        let (mut snapped_frames, mut snapped_atlas, mut kept_frames) = (0usize, 0usize, 0usize);
        for step in 1..=140 {
            let moving = rt.frame(1.0 / 120.0);
            if !rt.paint.inh_cold_of(&rt.paint.inh_scratch[scroll_idx]).rigid_gliding[1] {
                snapped_frames += 1;
                if rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 0.0) {
                    snapped_atlas += 1;
                }
            }
            if rt.paint_keep_last_kept() > 0 {
                kept_frames += 1;
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "glide step={step}");
            if !moving {
                break;
            }
        }
        assert_all_atlas(&rt, "glide settled");
        assert!(snapped_frames >= 10, "fast Glide must whole-pixel snap (got {snapped_frames})");
        assert!(snapped_atlas >= snapped_frames.saturating_sub(2), "fast Glide must cruise on Emit::Atlas ({snapped_atlas}/{snapped_frames})");
        assert!(kept_frames >= 10, "fast Glide must reuse PaintKeep (got {kept_frames})");
    }

    // 3. ScrollMode::Momentum coast: preserves Frame 1 handoff, then whole-pixel snaps with
    //    Emit::Atlas + PaintKeep reuse and settles cleanly on integer pixels.
    {
        let mut rt = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
        rt.set_system_reduced_motion(false);
        rt.set_trackpad_momentum(true);
        rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
        rt.text.atlas.outlines.set_support(Support::Drawn);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        rt.frame(0.0);
        rt.pointer_move(120.0, 120.0);
        rt.wheel_event(WheelEvent::new(0.0, -30.0).at(120.0, 120.0).phase(GesturePhase::Began).precise(true));
        rt.frame(1.0 / 60.0);
        rt.wheel_event(WheelEvent::new(0.0, -30.0).at(120.0, 120.0).phase(GesturePhase::Moved).precise(true));
        rt.frame(1.0 / 60.0);
        rt.wheel_event(WheelEvent::new(0.0, 0.0).at(120.0, 120.0).phase(GesturePhase::Ended).precise(true));

        let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
        let (mut snapped_frames, mut snapped_atlas, mut kept_frames) = (0usize, 0usize, 0usize);
        for step in 1..=520 {
            let moving = rt.frame(1.0 / 120.0);
            if !rt.paint.inh_cold_of(&rt.paint.inh_scratch[scroll_idx]).rigid_gliding[1] {
                snapped_frames += 1;
                if rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 0.0) {
                    snapped_atlas += 1;
                }
            }
            if rt.paint_keep_last_kept() > 0 {
                kept_frames += 1;
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "momentum step={step}");
            if !moving {
                break;
            }
        }
        assert_all_atlas(&rt, "momentum settled");
        assert!(snapped_frames >= 10, "fast Momentum must whole-pixel snap (got {snapped_frames})");
        assert!(snapped_atlas >= snapped_frames.saturating_sub(2), "fast Momentum must cruise on Emit::Atlas ({snapped_atlas}/{snapped_frames})");
        assert!(kept_frames >= 10, "fast Momentum must reuse PaintKeep (got {kept_frames})");
    }
}

#[test]
fn direct_trackpad_pan_engages_fast_snap_when_fast_and_stays_smooth_when_slow() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..90).map(|i| {
                let alpha = if i == 8 { 0.85 } else { 0.25 };
                el().key(format!("pan-row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: alpha })
                    .child(text(format!("Direct pan row {i:02}")).font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
            }))
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let scale = 1.5_f32;
    // 1. Sustained fast 60 Hz direct trackpad pan (>= 320 px/s) under ScrollMode::Rest engages FastSnap.
    let mut fast = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
    fast.set_system_reduced_motion(false);
    fast.set_font_smoothing(FontSmoothing::WindfoilChromium);
    fast.text.atlas.outlines.set_support(Support::Drawn);
    fast.set_paint_keep_strict(true);
    fast.set_paint_keep_copies(true);
    fast.frame(0.0);
    fast.pointer_move(120.0, 120.0);
    fast.frame(1.0 / 60.0);

    let scroll_idx = fast.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let scroll_id = fast.tree.nodes[scroll_idx].id;
    let (mut snapped_frames, mut snapped_atlas, mut kept_frames) = (0usize, 0usize, 0usize);
    for step in 0..14 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        fast.wheel_event(WheelEvent::new(0.0, -14.5).at(120.0, 120.0).precise(true).phase(phase));
        fast.frame(1.0 / 60.0);
        assert!(matches!(fast.scroll.scrolls[&scroll_id].mode, crate::runtime::scroll_mode::ScrollMode::Rest(_)));
        let gliding = fast.paint.inh_cold_of(&fast.paint.inh_scratch[scroll_idx]).rigid_gliding[1];
        if !gliding {
            snapped_frames += 1;
            assert!(whole(fill_coord_by_alpha(&fast, 0.85, 1)), "step={step}: fast direct pan must snap to whole px");
            if fast.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 0.0) {
                snapped_atlas += 1;
            }
        }
        if fast.paint_keep_last_kept() > 0 { kept_frames += 1; }
        assert_eq!(fast.paint_keep_mismatches(), 0, "fast pan step={step}");
    }
    assert!(snapped_frames >= 8, "fast direct pan must engage FastSnap::Active (got {snapped_frames})");
    assert!(snapped_atlas >= snapped_frames.saturating_sub(1), "fast direct pan must stay on Emit::Atlas ({snapped_atlas}/{snapped_frames})");
    assert!(kept_frames >= 6, "fast direct pan must reuse PaintKeep (got {kept_frames})");

    // 2. 60 Hz trackpad cadence on a 120 Hz display (interleaved 0-delta frames within 50 ms)
    //    must preserve confirmation progress and still engage FastSnap::Active.
    let mut mixed = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
    mixed.set_system_reduced_motion(false);
    mixed.set_font_smoothing(FontSmoothing::WindfoilChromium);
    mixed.text.atlas.outlines.set_support(Support::Drawn);
    mixed.set_paint_keep_strict(true);
    mixed.set_paint_keep_copies(true);
    mixed.frame(0.0);
    mixed.pointer_move(120.0, 120.0);
    mixed.frame(1.0 / 120.0);

    let mixed_idx = mixed.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let (mut mixed_snapped, mut mixed_atlas) = (0usize, 0usize);
    for tick in 0..24 {
        if tick % 2 == 0 {
            let phase = if tick == 0 { GesturePhase::Began } else { GesturePhase::Moved };
            mixed.wheel_event(WheelEvent::new(0.0, -14.5).at(120.0, 120.0).precise(true).phase(phase));
        }
        mixed.frame(1.0 / 120.0);
        if !mixed.paint.inh_cold_of(&mixed.paint.inh_scratch[mixed_idx]).rigid_gliding[1] {
            mixed_snapped += 1;
            assert!(whole(fill_coord_by_alpha(&mixed, 0.85, 1)), "tick={tick}: 60Hz-on-120Hz fast pan must snap");
            if mixed.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 0.0) {
                mixed_atlas += 1;
            }
        }
        assert_eq!(mixed.paint_keep_mismatches(), 0, "mixed pan tick={tick}");
    }
    assert!(mixed_snapped >= 12, "60Hz trackpad on 120Hz display must engage and hold FastSnap (got {mixed_snapped})");
    assert!(mixed_atlas >= mixed_snapped.saturating_sub(1), "60Hz-on-120Hz fast pan must stay on Emit::Atlas ({mixed_atlas}/{mixed_snapped})");

    // 3. Slow direct trackpad pan (< 200 px/s) preserves continuous sub-pixel gliding and cleanly
    //    lands through PlaceMasks (reusing glyph_scratch) back onto Emit::Atlas.
    let mut slow = Runtime::new((), view, (280.0, 240.0), Env::new(true, scale));
    slow.set_system_reduced_motion(false);
    slow.set_font_smoothing(FontSmoothing::WindfoilChromium);
    slow.text.atlas.outlines.set_support(Support::Drawn);
    slow.set_paint_keep_strict(true);
    slow.frame(0.0);
    slow.pointer_move(120.0, 120.0);
    slow.frame(1.0 / 60.0);

    let slow_idx = slow.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let mut frac_frames = 0usize;
    for step in 0..10 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        slow.wheel_event(WheelEvent::new(0.0, -0.5).at(120.0, 120.0).precise(true).phase(phase));
        slow.frame(1.0 / 60.0);
        assert!(slow.paint.inh_cold_of(&slow.paint.inh_scratch[slow_idx]).rigid_gliding[1]);
        if !whole(fill_coord_by_alpha(&slow, 0.85, 1)) { frac_frames += 1; }
        assert_eq!(slow.paint_keep_mismatches(), 0, "slow pan step={step}");
    }
    assert!(frac_frames >= 5, "slow direct pan must remain smoothly sub-pixel (got {frac_frames})");
    slow.wheel_event(WheelEvent::new(0.0, 0.0).at(120.0, 120.0).precise(true).phase(GesturePhase::Ended));
    for _ in 0..40 {
        if !slow.frame(1.0 / 120.0) { break; }
    }
    assert!(slow.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 0.0));
    assert_eq!(slow.paint_keep_mismatches(), 0, "slow pan settled");
}

#[test]
fn atlas_smoothing_snaps_scroll_pose_while_windfoil_keeps_subpixel_outlines() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..32).map(|i| {
                let alpha = if i == 4 { 0.85 } else { 0.25 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: alpha })
                    .child(text(format!("Atlas snap row {i:02}")).font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
            }))
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let mut atlas_rt = Runtime::new((), view, (280.0, 220.0), Env::new(true, 1.5));
    atlas_rt.set_system_reduced_motion(false);
    atlas_rt.set_font_smoothing(FontSmoothing::On);
    atlas_rt.text.atlas.outlines.set_support(Support::Drawn);
    atlas_rt.set_paint_keep_strict(true);
    atlas_rt.set_paint_keep_copies(true);
    atlas_rt.frame(0.0);
    atlas_rt.pointer_move(120.0, 110.0);
    atlas_rt.frame(1.0 / 60.0);

    let atlas_idx = atlas_rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let mut atlas_kept = 0usize;
    for step in 0..10 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        atlas_rt.wheel_event(WheelEvent::new(0.0, -0.5).at(120.0, 110.0).precise(true).phase(phase));
        atlas_rt.frame(1.0 / 60.0);
        assert!(!atlas_rt.paint.inh_cold_of(&atlas_rt.paint.inh_scratch[atlas_idx]).rigid_gliding[1]);
        assert!(whole(fill_coord_by_alpha(&atlas_rt, 0.85, 1)), "FontSmoothing::On step={step} must snap to whole px");
        assert!(atlas_rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 0.0));
        if atlas_rt.paint_keep_last_kept() > 0 { atlas_kept += 1; }
        assert_eq!(atlas_rt.paint_keep_mismatches(), 0, "FontSmoothing::On step={step}");
    }
    assert!(atlas_kept >= 4, "FontSmoothing::On snapped scroll must reuse PaintKeep (got {atlas_kept})");

    let mut wf_rt = Runtime::new((), view, (280.0, 220.0), Env::new(true, 1.5));
    wf_rt.set_system_reduced_motion(false);
    wf_rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    wf_rt.text.atlas.outlines.set_support(Support::Drawn);
    wf_rt.set_paint_keep_strict(true);
    wf_rt.frame(0.0);
    wf_rt.pointer_move(120.0, 110.0);
    wf_rt.frame(1.0 / 60.0);

    let wf_idx = wf_rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let mut frac_outlines = 0usize;
    for step in 0..10 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        wf_rt.wheel_event(WheelEvent::new(0.0, -0.5).at(120.0, 110.0).precise(true).phase(phase));
        wf_rt.frame(1.0 / 60.0);
        assert!(wf_rt.paint.inh_cold_of(&wf_rt.paint.inh_scratch[wf_idx]).rigid_gliding[1]);
        if !whole(fill_coord_by_alpha(&wf_rt, 0.85, 1))
            && wf_rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 1.0)
        {
            frac_outlines += 1;
        }
        assert_eq!(wf_rt.paint_keep_mismatches(), 0, "WindfoilChromium step={step}");
    }
    assert!(frac_outlines >= 4, "WindfoilChromium slow scroll must keep subpixel outline gliding (got {frac_outlines})");
}
