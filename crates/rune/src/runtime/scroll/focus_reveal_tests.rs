//! Focused headless tests for `FocusReveal` (#13203).

use rune::{
    App, AppSpec, Curve, Cx, El, Env, FocusReveal, Key, KeyEvent, Mods, Runtime, ScrollSpec,
    Spring, col, el, row,
};

use super::XMotion;
use crate::app::shared_runtime::SharedWindowDefaults;

fn scroll_state<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a super::ScrollState {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key:?}"))
        .id;
    &rt.scroll.scrolls[&id]
}

fn offset_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    scroll_state(rt, key).offset
}

fn offset_x<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    scroll_state(rt, key).x.offset
}

fn gliding_y<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    scroll_state(rt, key).glide().is_some()
}

fn gliding_x<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    matches!(scroll_state(rt, key).x.motion, XMotion::Glide { .. })
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
    }
}

fn vertical_list_view(override_spec: &Option<FocusReveal>, _: &mut Cx<Option<FocusReveal>>) -> El {
    let mut vp = col()
        .key("vp")
        .w(300.0)
        .h(200.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .directional_focus()
        .children((0..20).map(|i| {
            el().key(format!("r{i}"))
                .w_full()
                .h(50.0)
                .focusable(true)
                .no_focus_ring()
        }));
    if let Some(spec) = *override_spec {
        vp = vp.focus_reveal(spec);
    }
    vp
}

#[test]
fn focus_reveal_defaults_instant_and_overrides_work() {
    // Default is instant everywhere.
    let mut def = App::new(AppSpec::new("fr-def", (300.0, 200.0), || None, vertical_list_view))
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    assert_eq!(def.focus_reveal(), FocusReveal::new());
    def.frame(0.0);
    def.update(|_, tx| tx.focus("r3", true));
    def.frame(0.0);
    press(&mut def, Key::Down); // r4 spans [200, 250) -> offset 50
    def.frame(0.0);
    assert!((offset_y(&def, "vp") - 50.0).abs() < 0.5);
    assert!(!gliding_y(&def, "vp"));

    // App::focus_reveal propagates to SharedWindowDefaults and Runtime.
    let cfg = FocusReveal::smooth();
    let app = App::new(AppSpec::new("fr", (300.0, 200.0), || None, vertical_list_view))
        .focus_reveal(cfg);
    assert_eq!(SharedWindowDefaults::from_app(&app).focus_reveal, cfg);
    let mut rt = app.headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    assert_eq!(rt.focus_reveal(), cfg);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("r3", true));
    rt.frame(0.0);

    press(&mut rt, Key::Down); // r4 -> 50
    rt.frame(0.016);
    let y = offset_y(&rt, "vp");
    assert!(y > 0.0 && y < 50.0, "expected mid-glide in (0, 50), got {y}");
    assert!(gliding_y(&rt, "vp"));
    assert!((scroll_state(&rt, "vp").glide_spring().duration - 0.32).abs() < 1e-4);
    settle(&mut rt);
    assert!((offset_y(&rt, "vp") - 50.0).abs() < 0.5);
    assert!(!gliding_y(&rt, "vp"));

    // Per-viewport El::focus_reveal(new()) disables gliding inside a smooth app.
    rt.update(|s, _| *s = Some(FocusReveal::new()));
    rt.frame(0.0);
    press(&mut rt, Key::Down); // r5 -> 100
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - 100.0).abs() < 0.5);
    assert!(!gliding_y(&rt, "vp"));

    // Tx::set_focus_reveal updates the window default; El::focus_reveal can re-enable gliding.
    let custom = FocusReveal::new().glide(Some(Curve::Spring(Spring::new(0.24, 0.0))));
    rt.update(|s, tx| {
        tx.set_focus_reveal(FocusReveal::new());
        *s = Some(custom);
    });
    rt.frame(0.0);
    assert_eq!(rt.focus_reveal(), FocusReveal::new());
    press(&mut rt, Key::Down); // r6 -> 150
    rt.frame(0.016);
    assert!(gliding_y(&rt, "vp"));
    assert!((scroll_state(&rt, "vp").glide_spring().duration - 0.24).abs() < 1e-4);
    settle(&mut rt);
    assert!((offset_y(&rt, "vp") - 150.0).abs() < 0.5);
}

#[test]
fn focus_reveal_retarget_keeps_velocity_and_scales_spring_duration() {
    let mut rt = App::new(AppSpec::new("fr-rt", (300.0, 200.0), || None, vertical_list_view))
        .focus_reveal(FocusReveal::smooth())
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("r3", true));
    rt.frame(0.0);

    // First reveal uses full GLIDE duration (0.32 s).
    press(&mut rt, Key::Down); // r4 -> 50
    rt.frame(0.016);
    rt.frame(0.016);
    let y_before = offset_y(&rt, "vp");
    let v_before = scroll_state(&rt, "vp").glide().expect("first glide active");
    assert!(y_before > 0.0 && y_before < 50.0);
    assert!(v_before > 0.0);
    assert!((scroll_state(&rt, "vp").glide_spring().duration - 0.32).abs() < 1e-4);

    // Repeat mid-glide keeps offset & positive velocity and scales duration into (0.16, 0.32).
    press(&mut rt, Key::Down); // r5 -> 100
    rt.frame(0.0);
    let st = scroll_state(&rt, "vp");
    assert!((st.offset - y_before).abs() < 1e-3, "retarget must keep current position");
    let v_after = st.glide().expect("retargeted glide active");
    assert!((v_after - v_before).abs() < 1e-3, "retarget must keep current velocity ({v_before} vs {v_after})");
    let d1 = st.glide_spring().duration;
    assert!(d1 > 0.16 && d1 < 0.32, "expected scaled duration in (0.16, 0.32), got {d1}");
    assert_eq!(st.glide_to(), Some(100.0));

    // A third repeat while still gliding stays in [0.16, 0.32) instead of compounding below half.
    rt.frame(0.016);
    press(&mut rt, Key::Down); // r6 -> 150
    rt.frame(0.0);
    let d2 = scroll_state(&rt, "vp").glide_spring().duration;
    assert!((0.16..0.32).contains(&d2), "expected scaled duration in [0.16, 0.32), got {d2}");
    assert_eq!(scroll_state(&rt, "vp").glide_to(), Some(150.0));

    // Once settled, the next reveal starts fresh at 0.32 s.
    settle(&mut rt);
    assert!((offset_y(&rt, "vp") - 150.0).abs() < 0.5);
    assert!(!gliding_y(&rt, "vp"));
    press(&mut rt, Key::Down); // r7 -> 200
    rt.frame(0.0);
    assert!(gliding_y(&rt, "vp"));
    assert!((scroll_state(&rt, "vp").glide_spring().duration - 0.32).abs() < 1e-4);

    // Custom spring curves scale relative to their own duration rather than GLIDE's 0.32 s.
    settle(&mut rt);
    rt.set_focus_reveal(FocusReveal::new().glide(Some(Curve::Spring(Spring::new(0.40, 0.0)))));
    press(&mut rt, Key::Down); // r8 -> 250
    rt.frame(0.016);
    rt.frame(0.016);
    press(&mut rt, Key::Down); // r9 -> 300
    rt.frame(0.0);
    let dc = scroll_state(&rt, "vp").glide_spring().duration;
    assert!((0.20..0.40).contains(&dc), "expected custom duration in [0.20, 0.40), got {dc}");
}

#[test]
fn focus_reveal_repeated_taps_keep_even_pace() {
    let mut rt = App::new(AppSpec::new("fr-taps", (300.0, 200.0), || None, vertical_list_view))
        .focus_reveal(FocusReveal::smooth())
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("r3", true));
    rt.frame(0.0);

    // Taps every 300 ms land in the dying tail of the previous 0.32 s glide. Previously this
    // alternated 0.32 / 0.16 / 0.32 / 0.16; now every tap stays near the full duration.
    let mut durations = Vec::new();
    let mut caught_tail = false;
    for step in 0..8 {
        if step > 0 && gliding_y(&rt, "vp") {
            caught_tail = true;
        }
        press(&mut rt, Key::Down);
        rt.frame(0.0);
        durations.push(scroll_state(&rt, "vp").glide_spring().duration);
        for _ in 0..18 {
            rt.frame(1.0 / 60.0);
        }
    }
    assert!(caught_tail, "expected 300 ms taps to catch the tail of an active glide");
    for &d in &durations {
        assert!(d > 0.30 && d <= 0.32 + 1e-6, "tail-end tap should stay near 0.32 s: {durations:?}");
    }
    for pair in durations.windows(2) {
        assert!(
            (pair[1] - pair[0]).abs() < 0.01,
            "repeated taps must not alternate slow/fast: {durations:?}"
        );
    }
}

#[test]
fn focus_reveal_held_key_shortens_spring_and_stays_under_a_row_behind() {
    let run = |interval_frames: usize| -> (Vec<f32>, Vec<f64>) {
        let mut rt = App::new(AppSpec::new("fr-held", (300.0, 200.0), || None, vertical_list_view))
            .focus_reveal(FocusReveal::smooth())
            .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("r3", true));
        rt.frame(0.0);

        let mut durations = Vec::new();
        let mut lags = Vec::new();
        for step in 1..=10 {
            press(&mut rt, Key::Down);
            rt.frame(0.0);
            durations.push(scroll_state(&rt, "vp").glide_spring().duration);
            for _ in 0..interval_frames {
                rt.frame(1.0 / 60.0);
            }
            let target = (step as f64) * 50.0;
            lags.push(target - offset_y(&rt, "vp"));
        }
        (durations, lags)
    };

    // ~12 Hz repeat (5 frames at 60 Hz): spring tightens and stays under one 50 pt row behind.
    let (durs_12hz, lags_12hz) = run(5);
    let steady_12hz = *durs_12hz.last().expect("non-empty");
    assert!(
        (0.16..0.29).contains(&steady_12hz),
        "expected held 12 Hz repeat to tighten spring: {durs_12hz:?}"
    );
    for &lag in &lags_12hz {
        assert!(lag < 50.0, "held 12 Hz repeat should stay under one row behind: {lags_12hz:?}");
    }

    // Faster 20 Hz repeat (3 frames at 60 Hz) tightens further without dropping below 0.16 s.
    let (durs_20hz, _) = run(3);
    let steady_20hz = *durs_20hz.last().expect("non-empty");
    assert!(
        steady_20hz >= 0.16 && steady_20hz < steady_12hz,
        "expected faster repeat to tighten further ({steady_20hz} vs {steady_12hz})"
    );
}

#[test]
fn focus_reveal_same_frame_retarget_and_reversal_keep_full_duration() {
    let mut rt = App::new(AppSpec::new("fr-edge", (300.0, 200.0), || None, vertical_list_view))
        .focus_reveal(FocusReveal::smooth())
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("r3", true));
    rt.frame(0.0);

    // Second request in the frame that started a glide (v == 0) keeps the full 0.32 s duration.
    press(&mut rt, Key::Down); // r4 -> 50
    rt.frame(0.0);
    assert_eq!(scroll_state(&rt, "vp").glide(), Some(0.0));
    press(&mut rt, Key::Down); // r5 -> 100
    rt.frame(0.0);
    assert_eq!(scroll_state(&rt, "vp").glide_to(), Some(100.0));
    assert!((scroll_state(&rt, "vp").glide_spring().duration - 0.32).abs() < 1e-6);

    // Reversing direction past the current offset mid-glide also keeps the full 0.32 s duration.
    let mut rev = Runtime::new(None, vertical_list_view, (300.0, 200.0), Env::new(true, 1.0));
    rev.set_focus_reveal(FocusReveal::smooth());
    rev.frame(0.0);
    rev.update(|_, tx| tx.focus_and_reveal("r7", true)); // -> 200
    for _ in 0..3 {
        rev.frame(0.016);
    }
    let y_mid = offset_y(&rev, "vp");
    let v_mid = scroll_state(&rev, "vp")
        .glide()
        .unwrap_or_else(|| panic!("downward glide active (y_mid={y_mid})"));
    assert!(y_mid > 0.0 && y_mid < 200.0 && v_mid > 0.0);
    rev.update(|_, tx| tx.focus_and_reveal("r0", true)); // -> 0 (opposite direction)
    rev.frame(0.0);
    assert_eq!(scroll_state(&rev, "vp").glide_to(), Some(0.0));
    assert!((scroll_state(&rev, "vp").glide_spring().duration - 0.32).abs() < 1e-6);

    // Near-minimum spring duration does not panic when scaling would dip below Spring's floor.
    settle(&mut rev);
    rev.set_focus_reveal(FocusReveal::new().glide(Some(Curve::Spring(Spring::new(1.5e-6, 0.0)))));
    rev.update(|_, tx| tx.focus_and_reveal("r4", true));
    rev.frame(0.0);
    rev.update(|_, tx| tx.focus_and_reveal("r5", true));
    rev.frame(0.0);
    assert!(scroll_state(&rev, "vp").glide_spring().duration.is_finite());
}

#[test]
fn focus_reveal_visible_at_destination_keeps_glide_and_reversal_retargets() {
    let mut rt = Runtime::new(None, vertical_list_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_focus_reveal(FocusReveal::smooth());
    rt.frame(0.0);

    // Start gliding from 0 to 200 (r7 spans [350, 400)).
    rt.update(|_, tx| tx.focus_and_reveal("r7", true));
    rt.frame(0.016);
    rt.frame(0.016);
    let y_mid = offset_y(&rt, "vp");
    assert!(y_mid > 0.0 && y_mid < 200.0);
    assert_eq!(scroll_state(&rt, "vp").glide_to(), Some(200.0));

    // r5 spans [250, 300), already visible at destination [200, 400): must not halt or retarget.
    rt.update(|_, tx| tx.focus_and_reveal("r5", true));
    rt.frame(0.0);
    assert!(gliding_y(&rt, "vp"), "already-visible target must not halt active glide");
    assert_eq!(scroll_state(&rt, "vp").glide_to(), Some(200.0));
    assert!((scroll_state(&rt, "vp").glide_spring().duration - 0.32).abs() < 1e-4);
    settle(&mut rt);
    assert!((offset_y(&rt, "vp") - 200.0).abs() < 0.5);

    // Reversal: glide 0 -> 200, then focus r2 ([100, 150)) which is visible mid-glide but would
    // be scrolled off the top at 200; must retarget to 100 and stay there on settle.
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to("vp", 0.0, 0.0);
        tx.focus("r0", true);
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_and_reveal("r7", true));
    rt.frame(0.016);
    assert!(offset_y(&rt, "vp") < 100.0);
    rt.update(|_, tx| tx.focus_and_reveal("r2", true));
    rt.frame(0.0);
    assert_eq!(scroll_state(&rt, "vp").glide_to(), Some(100.0));
    settle(&mut rt);
    assert!((offset_y(&rt, "vp") - 100.0).abs() < 0.5);
}

#[test]
fn focus_reveal_respects_reduced_motion_tx_instant_and_instant_curve() {
    let mut rt = Runtime::new(None, vertical_list_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_focus_reveal(FocusReveal::smooth());
    rt.frame(0.0);

    // Reduced motion jumps immediately.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_and_reveal("r6", true)); // [300, 350) -> 150
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - 150.0).abs() < 0.5);
    assert!(!gliding_y(&rt, "vp"));

    // Tx::instant jumps immediately even with reduced motion off.
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.focus_and_reveal("r10", true); // [500, 550) -> 350
    });
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - 350.0).abs() < 0.5);
    assert!(!gliding_y(&rt, "vp"));

    // Curve::Instant jumps immediately.
    rt.set_focus_reveal(FocusReveal::new().glide(Some(Curve::Instant)));
    rt.update(|_, tx| tx.focus_and_reveal("r12", true)); // [600, 650) -> 450
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - 450.0).abs() < 0.5);
    assert!(!gliding_y(&rt, "vp"));
}

#[test]
fn focus_reveal_glides_horizontal_shelves_and_nested_ancestors() {
    // TV-style vertical page of horizontal shelves.
    fn tv_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("page")
            .w(200.0)
            .h(200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .directional_focus()
            .children((0..6).map(|r| {
                col()
                    .key(format!("shelf-{r}"))
                    .w(200.0)
                    .h(100.0)
                    .scroll_x()
                    .child(row().children((0..8).map(|c| {
                        el().key(format!("c-{r}-{c}"))
                            .w(80.0)
                            .h(100.0)
                            .focusable(true)
                            .no_focus_ring()
                    })))
            }))
    }

    let mut rt = Runtime::new((), tv_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_focus_reveal(FocusReveal::smooth());
    rt.frame(0.0);

    // Focusing c-3-4 (y [300, 400) -> page 200, x [320, 400) -> shelf-3 200) glides both axes.
    rt.update(|_, tx| tx.focus_and_reveal("c-3-4", true));
    rt.frame(0.016);
    assert!(gliding_y(&rt, "page"), "page y should glide");
    assert!(gliding_x(&rt, "shelf-3"), "shelf x should glide");
    assert!(offset_y(&rt, "page") > 0.0 && offset_y(&rt, "page") < 200.0);
    assert!(offset_x(&rt, "shelf-3") > 0.0 && offset_x(&rt, "shelf-3") < 200.0);

    // Moving right to c-3-5 while the page is still gliding down keeps the page glide running
    // and retargets the horizontal shelf glide with a scaled spring duration.
    rt.update(|_, tx| tx.focus_and_reveal("c-3-5", true)); // x [400, 480) -> 280
    rt.frame(0.0);
    assert!(gliding_y(&rt, "page"), "horizontal step must not halt page y glide");
    assert_eq!(scroll_state(&rt, "page").glide_to(), Some(200.0));
    assert!(gliding_x(&rt, "shelf-3"));
    let shelf_dur = scroll_state(&rt, "shelf-3").glide_spring().duration;
    assert!((0.16..0.32).contains(&shelf_dur), "expected scaled shelf duration, got {shelf_dur}");
    settle(&mut rt);
    assert!((offset_y(&rt, "page") - 200.0).abs() < 0.5);
    assert!((offset_x(&rt, "shelf-3") - 280.0).abs() < 0.5);

    // Nested vertical viewports: inner sits at y=[250, 350) in outer (h=200), and item i5 sits at
    // y=[250, 300) inside inner (h=100). Inner glides to 200; outer must glide to 150 (not 350!).
    fn nested_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .w(200.0)
            .h(200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(250.0))
            .child(
                col()
                    .key("inner")
                    .w_full()
                    .h(100.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..8).map(|i| {
                        el().key(format!("i{i}"))
                            .w_full()
                            .h(50.0)
                            .focusable(true)
                            .no_focus_ring()
                    })),
            )
            .child(el().w_full().h(400.0))
    }

    let mut nested = Runtime::new((), nested_view, (200.0, 200.0), Env::new(true, 1.0));
    nested.set_focus_reveal(FocusReveal::smooth());
    nested.frame(0.0);
    nested.update(|_, tx| tx.focus_and_reveal("i5", true));
    nested.frame(0.016);
    assert!(gliding_y(&nested, "inner"), "inner viewport should glide");
    assert!(gliding_y(&nested, "outer"), "outer ancestor viewport should glide");
    assert_eq!(scroll_state(&nested, "inner").glide_to(), Some(200.0));
    assert_eq!(scroll_state(&nested, "outer").glide_to(), Some(150.0));
    settle(&mut nested);
    assert!((offset_y(&nested, "inner") - 200.0).abs() < 0.5);
    assert!((offset_y(&nested, "outer") - 150.0).abs() < 0.5);
}

#[test]
fn focus_reveal_glides_focus_group_and_tab() {
    fn group_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .w(200.0)
            .h(100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("grp")
                    .w_full()
                    .focus_group()
                    .children((0..6).map(|i| {
                        el().key(format!("g{i}"))
                            .w_full()
                            .h(50.0)
                            .focusable(true)
                            .no_focus_ring()
                    })),
            )
            .child(
                el().key("after")
                    .w_full()
                    .h(50.0)
                    .focusable(true)
                    .no_focus_ring(),
            )
    }

    let mut rt = App::new(AppSpec::new("fr-grp", (200.0, 100.0), || (), group_view))
        .focus_reveal(FocusReveal::smooth())
        .tab_visits_controls(true)
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("g1", true));
    rt.frame(0.0);

    // focus_group Down -> g2 ([100, 150) -> 50)
    press(&mut rt, Key::Down);
    rt.frame(0.016);
    assert!(gliding_y(&rt, "vp"), "focus_group move should glide");
    settle(&mut rt);
    assert!((offset_y(&rt, "vp") - 50.0).abs() < 0.5);

    // Tab -> after ([300, 350) -> 250)
    press(&mut rt, Key::Tab);
    rt.frame(0.016);
    assert!(gliding_y(&rt, "vp"), "Tab focus move should glide");
    settle(&mut rt);
    assert!((offset_y(&rt, "vp") - 250.0).abs() < 0.5);
}
