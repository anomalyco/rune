//! Case E regression tests (#7252): upward mouse-wheel notch takeover during a bottom-pinned
//! fold collapse followed by next-frame tail growth.
//!
//! Verifies that clamping both `WheelEase`'s target and active start inside `[0.0, st.max]`
//! prevents a stale `from > st.max` origin from springing downward when `st.max` grows on the
//! following frame, keeps `scroll_pinned == Some(false)` from takeover onward, keeps `upper-marker`
//! screen `y` monotonically non-decreasing, and maintains `0` `PaintKeep` mismatches across curves,
//! scales, refresh rates, unprompted vs animated tail growth, and explicit `release_stick_bottom`.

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
        fold = fold.child(el().key("fold-body").w_full().h(240.0));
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

fn run_case_e_scenario(
    notch_dy: f32,
    animated_tail: bool,
    release_pin: bool,
    curve: WheelCurve,
    scale: f32,
    hz: f64,
) {
    let dt = 1.0 / hz;
    let tag = format!(
        "notch={notch_dy} anim_tail={animated_tail} release={release_pin} curve={curve:?} scale={scale} hz={hz}"
    );
    let mut rt = make_case_e_runtime(scale, curve);
    assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: must start open & pinned");

    // Start animated fold collapse and advance into peak collapse velocity (~25–33 ms).
    rt.update(|s, tx| {
        s.open = false;
        tx.animated();
    });
    rt.frame(0.0);
    let warmup_frames = if hz >= 100.0 { 3 } else { 1 };
    for w in 0..warmup_frames {
        rt.frame(dt);
        assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: lost pin during warmup f={w}");
        assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch during warmup f={w}");
    }

    let max_at_takeover = rt.scroll_max_f64("vp").expect("vp max").1;
    let mut prev_y = rect_of(&rt, "upper-marker")[1];

    // Mid-collapse upward wheel notch takeover (+dy scrolls up, moving content downward).
    rt.wheel_event(WheelEvent::new(0.0, notch_dy).at(200.0, 200.0).notch(true));
    if release_pin {
        rt.update(|_, tx| tx.release_stick_bottom("vp"));
    }

    // Frame T1: collapse shrinks `st.max` underneath the fresh wheel ease.
    rt.frame(dt);
    let max_t1 = rt.scroll_max_f64("vp").expect("vp max t1").1;
    assert!(
        max_t1 < max_at_takeover - 1.0,
        "{tag}: expected collapse to shrink st.max on T1 ({max_at_takeover:.2} -> {max_t1:.2})"
    );
    assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag}: must detach on T1");
    assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch on T1");
    let y_t1 = rect_of(&rt, "upper-marker")[1];
    assert!(
        y_t1 >= prev_y - 1e-4,
        "{tag}: upper-marker reversed on T1 ({prev_y:.4} -> {y_t1:.4})"
    );
    prev_y = y_t1;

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

    let max_frames = (hz * 1.2).round() as usize;
    let mut landing_snap_dips = 0usize;
    let half_px_pt = 0.5 / scale + 1e-3;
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

        let cur_y = rect_of(&rt, "upper-marker")[1];
        // On the small-notch overtaken case (`20.0 pt`) and throughout the entire critical
        // tail-growth window (`f <= 5`), `upper-marker` must never dip even by 1e-4 pt. On the
        // large-notch case (`120.0 pt`), `on_grid_or_end` may snap the resting offset onto the
        // nearest whole device pixel (<= 0.5 px) on the single landing frame.
        if cur_y < prev_y - 1e-4 {
            let dip = prev_y - cur_y;
            let may_be_landing_snap = notch_dy > 20.0 && f >= 6 && dip <= half_px_pt;
            assert!(
                may_be_landing_snap && landing_snap_dips == 0,
                "{tag}: upper-marker reversed at f={f} ({prev_y:.4} -> {cur_y:.4}, dip={dip:.4})"
            );
            landing_snap_dips += 1;
        }

        prev_y = cur_y;
        if !rt.animating && f > 6 {
            break;
        }
    }

    // Confirm the viewport stayed detached and scrolled meaningfully upward on the large notch.
    assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag}: must end detached");
    if notch_dy >= 100.0 {
        let final_off = rt.scroll_offset_f64("vp").expect("final offset").1;
        assert!(
            final_off < max_at_takeover - 90.0,
            "{tag}: large upward notch should settle near target (final={final_off:.2}, start={max_at_takeover:.2})"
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
