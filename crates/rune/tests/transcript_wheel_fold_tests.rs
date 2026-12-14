//! Case E regression tests (#7252): upward mouse-wheel notch takeover during a bottom-pinned
//! fold collapse followed by next-frame tail growth, plus explicit `Tx::release_stick_bottom`
//! detachment through wheel landing and delayed tail growth.

use rune::{
    Color, Cx, El, Env, FontSmoothing, GrowthSpec, Runtime, ScrollSpec, Spring, WheelCurve,
    WheelEvent, col, el, row, text,
};

const UPPER_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const FOLD_COLOR: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
const TAIL_COLOR: Color = Color { r: 0.0, g: 0.7, b: 1.0, a: 1.0 };

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

#[derive(Clone, Copy)]
struct CaseEState {
    open: bool,
    tail_h: f32,
}

fn case_e_view(s: &CaseEState, _: &mut Cx<CaseEState>) -> El {
    let mut fold = col()
        .key("collapsing-fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(
            row()
                .key("fold-hdr")
                .w_full()
                .h(32.0)
                .center_y()
                .child(text("Collapsing tool output").color(FOLD_COLOR)),
        );
    if s.open {
        fold = fold.child(el().key("fold-body").w_full().h(260.0));
    }

    let stack = col()
        .key("stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("top-history").w_full().h(460.0))
        .child(
            row()
                .key("upper-marker")
                .w_full()
                .h(40.0)
                .center_y()
                .child(text("Upper marker row").color(UPPER_COLOR)),
        )
        .child(fold)
        .child(el().key("tail").w_full().h(s.tail_h).fill(TAIL_COLOR));

    col()
        .key("vp")
        .size(400.0, 420.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(stack)
}

fn make_case_e_runtime(scale: f32, curve: WheelCurve) -> Runtime<CaseEState> {
    let mut rt = Runtime::new(
        CaseEState { open: true, tail_h: 40.0 },
        case_e_view,
        (400.0, 420.0),
        Env::new(true, scale),
    );
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.set_paint_keep_strict(true);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(curve);
    rt.frame(0.0);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_move(200.0, 200.0);
    rt
}

fn device_pixel_f64(offset: f64, scale: f64) -> f64 {
    (offset * scale).round() / scale
}

fn run_case_e_scenario(
    notch_dy: f32,
    animated_tail: bool,
    release_pin: bool,
    curve: WheelCurve,
    scale: f32,
    hz: f64,
) {
    let dt = 1.0 / hz;
    let scale_f64 = f64::from(scale);
    let tag = format!(
        "notch={notch_dy} anim_tail={animated_tail} release={release_pin} curve={curve:?} scale={scale} hz={hz}"
    );
    let mut rt = make_case_e_runtime(scale, curve);
    assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: must start open & pinned");

    // Start animated fold collapse and advance to ~42–50 ms where single-frame drop exceeds
    // 20 pt at both 60/120 Hz while the 120 pt wheel target stays strictly below st.max across
    // collapse, speed-capped animated tail growth, and settlement.
    rt.update(|s, tx| {
        s.open = false;
        tx.animated();
    });
    rt.frame(0.0);
    let warmup_frames = if hz >= 100.0 { 5 } else { 3 };
    for w in 0..warmup_frames {
        rt.frame(dt);
        assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: lost pin during warmup f={w}");
        assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch during warmup f={w}");
    }

    let max_at_takeover = rt.scroll_max_f64("vp").expect("vp max").1;
    let off_at_takeover = rt.scroll_offset_f64("vp").expect("vp off").1;
    let wheel_target = (off_at_takeover - f64::from(notch_dy)).clamp(0.0, max_at_takeover);
    let mut prev_y = rect_of(&rt, "upper-marker")[1];
    let mut prev_off = off_at_takeover;

    // Mid-collapse upward wheel notch takeover (+dy scrolls up, moving content downward).
    rt.wheel_event(WheelEvent::new(0.0, notch_dy).at(200.0, 200.0).notch(true));
    if release_pin {
        rt.update(|_, tx| tx.release_stick_bottom("vp"));
    }

    // Frame T1: collapse shrinks `st.max` underneath the fresh wheel ease.
    rt.frame(dt);
    let max_t1 = rt.scroll_max_f64("vp").expect("vp max t1").1;
    let off_t1 = rt.scroll_offset_f64("vp").expect("vp off t1").1;
    if notch_dy <= 20.0 {
        assert!(
            max_t1 <= wheel_target,
            "{tag}: expected collapse to overtake 20 pt wheel target on T1 (max_t1={max_t1:.2} > target={wheel_target:.2}, start={max_at_takeover:.2})"
        );
    } else {
        assert!(
            max_t1 < max_at_takeover - 1.0 && max_t1 > wheel_target,
            "{tag}: expected collapse to partially overtake 120 pt wheel ease on T1 (start={max_at_takeover:.2}, max_t1={max_t1:.2}, target={wheel_target:.2})"
        );
    }
    assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag}: must detach on T1");
    assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch on T1");
    assert!(
        off_t1 <= prev_off + 1e-6,
        "{tag}: offset reversed on T1 ({prev_off:.6} -> {off_t1:.6})"
    );
    let y_t1 = rect_of(&rt, "upper-marker")[1];
    assert!(
        y_t1 >= prev_y - 1e-4,
        "{tag}: upper-marker reversed on T1 ({prev_y:.4} -> {y_t1:.4})"
    );
    prev_y = y_t1;
    prev_off = off_t1;

    // Frame T2: grow `tail` by +96.0 pt right after T1, then run until settled.
    if animated_tail {
        rt.update(|s, tx| {
            s.tail_h += 96.0;
            tx.animated();
        });
    } else {
        rt.update(|s, _| {
            s.tail_h += 96.0;
        });
    }

    let expected_land_off = device_pixel_f64(wheel_target, scale_f64);
    let mut saw_landing_grid_snap = false;
    let max_frames = (hz * 1.2).round() as usize;
    for f in 0..max_frames {
        rt.frame(dt);
        assert_eq!(
            rt.scroll_pinned("vp"),
            Some(false),
            "{tag}: must stay detached on post-growth f={f}"
        );
        assert_eq!(
            rt.paint_keep_mismatches(),
            0,
            "{tag}: PaintKeep mismatch on post-growth f={f}"
        );

        let cur_off = rt.scroll_offset_f64("vp").expect("vp off").1;
        let cur_y = rect_of(&rt, "upper-marker")[1];
        // The only legitimate upward offset adjustment is the single exact `on_grid_or_end`
        // whole-device-pixel snap on the large-notch landing frame when `wheel_target` rounds up
        // to the nearest device pixel (`wheel_target <= prev_off < expected_land_off`). Every
        // other frame (all active glide frames, all 20 pt overtaken frames, and all post-landing
        // frames) must be strictly monotonic (`off[t+1] <= off[t]`, `y[t+1] >= y[t] - 1e-4`).
        let is_exact_landing_snap = notch_dy > 20.0
            && !saw_landing_grid_snap
            && expected_land_off > wheel_target + 1e-9
            && prev_off >= wheel_target - 1e-4
            && prev_off < expected_land_off
            && (cur_off - expected_land_off).abs() <= 1e-6;
        if is_exact_landing_snap {
            let expected_y = 460.0 - expected_land_off;
            assert!(
                (f64::from(cur_y) - expected_y).abs() <= 1.0 / (64.0 * scale_f64) + 1e-4,
                "{tag}: landing snap y mismatch at f={f} (cur_y={cur_y:.4}, expected={expected_y:.4})"
            );
            saw_landing_grid_snap = true;
        } else {
            assert!(
                cur_off <= prev_off + 1e-6,
                "{tag}: scroll offset reversed at f={f} ({prev_off:.6} -> {cur_off:.6})"
            );
            assert!(
                cur_y >= prev_y - 1e-4,
                "{tag}: upper-marker reversed at f={f} ({prev_y:.4} -> {cur_y:.4})"
            );
        }

        prev_y = cur_y;
        prev_off = cur_off;
        if !rt.animating && f > 6 {
            break;
        }
    }

    // Confirm the viewport stayed detached and settled at the reachable target on the large notch.
    assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag}: must end detached");
    if notch_dy >= 100.0 {
        let settled_max = rt.scroll_max_f64("vp").expect("settled max").1;
        assert!(
            wheel_target < settled_max - 1.0,
            "{tag}: 120 pt wheel target must stay strictly below settled_max (target={wheel_target:.2}, settled_max={settled_max:.2})"
        );
        let final_off = rt.scroll_offset_f64("vp").expect("final offset").1;
        assert!(
            (final_off - expected_land_off).abs() <= 1e-3,
            "{tag}: large upward notch should settle at snapped target (final={final_off:.4}, expected={expected_land_off:.4})"
        );
    }
}

#[test]
fn case_e_wheel_notch_takeover_during_pinned_collapse_stays_monotonic_across_tail_growth() {
    for notch_dy in [120.0_f32, 20.0_f32] {
        for animated_tail in [false, true] {
            for release_pin in [false, true] {
                for curve in [WheelCurve::Chromium, WheelCurve::FastStart] {
                    for scale in [1.0_f32, 1.5, 1.98] {
                        for hz in [60.0_f64, 120.0] {
                            run_case_e_scenario(
                                notch_dy,
                                animated_tail,
                                release_pin,
                                curve,
                                scale,
                                hz,
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn released_downward_wheel_ease_reaching_old_bottom_stays_detached_across_delayed_tail_growth() {
    let dt = 1.0 / 60.0;
    for curve in [WheelCurve::Chromium, WheelCurve::FastStart] {
        for scale in [1.0_f32, 1.5, 1.98] {
            for animated_tail in [false, true] {
                let tag = format!("curve={curve:?} scale={scale} anim_tail={animated_tail}");
                let mut rt = make_case_e_runtime(scale, curve);
                assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: must start pinned");

                // Move away from bottom without latching a Precise wheel run.
                rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 180.0));
                rt.frame(0.0);
                assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag}: must detach after jump up");
                let old_max = rt.scroll_max_f64("vp").expect("old max").1;

                // Start a downward wheel ease aimed at the bottom, then release stick_bottom
                // BEFORE any tail growth arrives.
                rt.wheel_event(WheelEvent::new(0.0, -400.0).at(200.0, 200.0).notch(true));
                rt.update(|_, tx| tx.release_stick_bottom("vp"));

                // Let the downward wheel ease reach and land at `old_max`, plus idle frames there.
                for f in 0..80 {
                    rt.frame(dt);
                    assert_eq!(
                        rt.scroll_pinned("vp"),
                        Some(false),
                        "{tag}: released downward wheel ease must never re-pin at f={f}"
                    );
                    assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch at f={f}");
                    if !rt.animating && f > 6 {
                        break;
                    }
                }
                let landed_off = rt.scroll_offset_f64("vp").expect("landed offset").1;
                assert!(
                    (landed_off - old_max).abs() <= 1e-3,
                    "{tag}: downward ease must land at old_max (landed={landed_off:.4}, old_max={old_max:.4})"
                );
                for idle in 0..4 {
                    rt.frame(dt);
                    assert_eq!(
                        rt.scroll_pinned("vp"),
                        Some(false),
                        "{tag}: must stay detached while resting at old_max (idle={idle})"
                    );
                }

                // Now deliver delayed tail growth (+96 pt): viewport must stay detached at old_max.
                if animated_tail {
                    rt.update(|s, tx| {
                        s.tail_h += 96.0;
                        tx.animated();
                    });
                } else {
                    rt.update(|s, _| {
                        s.tail_h += 96.0;
                    });
                }
                for f in 0..80 {
                    rt.frame(dt);
                    assert_eq!(
                        rt.scroll_pinned("vp"),
                        Some(false),
                        "{tag}: must stay detached during delayed tail growth f={f}"
                    );
                    let cur_off = rt.scroll_offset_f64("vp").expect("post-growth off").1;
                    assert!(
                        cur_off <= old_max + 1e-3,
                        "{tag}: detached viewport chased delayed tail growth at f={f} ({cur_off:.4} > {old_max:.4})"
                    );
                    assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch post-growth f={f}");
                    if !rt.animating && f > 6 {
                        break;
                    }
                }
                let new_max = rt.scroll_max_f64("vp").expect("new max").1;
                assert!(
                    new_max >= old_max + 90.0,
                    "{tag}: delayed tail growth must expand st.max ({old_max:.2} -> {new_max:.2})"
                );
            }
        }
    }
}
