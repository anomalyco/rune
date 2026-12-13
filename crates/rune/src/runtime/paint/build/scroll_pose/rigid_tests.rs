//! Unit and runtime tests for high-velocity fallback `WheelEase` pixel snapping and low-velocity
//! sub-pixel settle-tail continuity.

use super::{FAST_WHEEL_SNAP_PX_PER_SEC, TEST_SCROLL_PIXEL_SNAP, should_snap_fast_wheel_axis};
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, Runtime, ScrollSpec, TextStyle, WheelCurve, WheelEvent, col,
    el, row, text,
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
fn should_snap_fast_wheel_axis_respects_speed_threshold_scale_and_env_override() {
    assert_eq!(FAST_WHEEL_SNAP_PX_PER_SEC, 240.0);

    // Below threshold stays continuous sub-pixel.
    assert!(!should_snap_fast_wheel_axis(0.0, 1.5, None));
    assert!(!should_snap_fast_wheel_axis(100.0, 1.0, None));
    assert!(!should_snap_fast_wheel_axis(159.0, 1.5, None));
    assert!(!should_snap_fast_wheel_axis(-119.0, 2.0, None));

    // At or above threshold snaps to whole physical pixels (sign-agnostic).
    assert!(should_snap_fast_wheel_axis(240.0, 1.0, None));
    assert!(should_snap_fast_wheel_axis(-240.0, 1.0, None));
    assert!(should_snap_fast_wheel_axis(160.0, 1.5, None));
    assert!(should_snap_fast_wheel_axis(-200.0, 1.25, None));
    assert!(should_snap_fast_wheel_axis(120.0, 2.0, None));

    // Explicit RUNE_SCROLL_PIXEL_SNAP=0 disables fast-wheel snapping for A/B testing.
    assert!(!should_snap_fast_wheel_axis(2000.0, 2.0, Some(false)));
    assert!(should_snap_fast_wheel_axis(200.0, 1.5, Some(true)));

    // Non-finite or non-positive scale/velocity fail closed to false.
    assert!(!should_snap_fast_wheel_axis(f64::NAN, 1.5, None));
    assert!(!should_snap_fast_wheel_axis(f64::INFINITY, 1.5, None));
    assert!(!should_snap_fast_wheel_axis(500.0, 0.0, None));
    assert!(!should_snap_fast_wheel_axis(500.0, -1.5, None));
    assert!(!should_snap_fast_wheel_axis(500.0, f32::NAN, None));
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
        let mut prev_was_fast = false;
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

            let is_fast = wheel_vel_px >= FAST_WHEEL_SNAP_PX_PER_SEC;
            if is_fast {
                fast_frames += 1;
                assert!(
                    whole(y),
                    "scale={scale} curve={curve:?} step={step}: fast WheelEase row y={y} must snap to whole device pixel"
                );
                if prev_was_fast {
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
            } else if !whole(y)
                && rt
                    .scroll
                    .scrolls
                    .get(&scroll_id)
                    .is_some_and(|st| st.mode.wheel().is_some())
            {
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
            prev_was_fast = is_fast;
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
        assert!(
            tail_frac_frames >= 2,
            "scale={scale} curve={curve:?}: slow settle tail must preserve sub-pixel gliding ({tail_frac_frames} frames)"
        );
        assert!(
            tail_outline_frames >= 2,
            "scale={scale} curve={curve:?}: slow settle tail must preserve Windfoil outline gliding ({tail_outline_frames} frames)"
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
        if vel_px >= FAST_WHEEL_SNAP_PX_PER_SEC && !whole(fill_coord_by_alpha(&rt_cont, 0.85, 1)) {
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
    rt.frame(0.0);
    rt.pointer_move(110.0, 110.0);
    rt.frame(1.0 / 120.0);

    let board_id = rt.tree.nodes.iter().find(|n| n.named("board")).unwrap().id;
    // Start a slow horizontal glide while delivering a fast vertical WheelEase notch.
    rt.update(|_, tx| tx.scroll_to("board", 41.0, 0.0));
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
        if vel_y_px >= FAST_WHEEL_SNAP_PX_PER_SEC {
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