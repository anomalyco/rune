//! Unit tests for [`El::wheel_passes_below`]: overlays keep blocking pointer clicks, extra
//! buttons, middle-click autoscroll, edge drags, and hover while wheel, trackpad scroll, and
//! pinch/rotate gestures pass through to what lies beneath.

use crate::{
    Align, Color, Cx, El, Env, GesturePhase, MagnifyEvent, PointerButton, RotateEvent, Runtime,
    ScrollSpec, Side, SwipeEdge, Tx, WheelEvent, col, el, row,
};

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key}"))
        .id;
    let st = &rt.scroll.scrolls[&id];
    (st.offset, st.x.offset)
}

#[test]
fn el_and_tx_sizes_unchanged_and_plain_el_stays_unallocated() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    let plain = el();
    assert!(plain.handlers.is_empty(), "fresh El must not allocate Cold<Handlers>");
    assert!(!plain.handlers.wheel_passes_below);
    let opted = el().wheel_passes_below();
    assert!(opted.handlers.wheel_passes_below);
}

#[test]
fn overlay_blocks_clicks_buttons_autoscroll_edge_drag_and_hover_while_passing_scroll_beneath() {
    #[derive(Default)]
    struct S {
        passes: bool,
        below_press: u32,
        below_secondary: u32,
        below_button: u32,
        below_hover: u32,
        below_hover_changes: Vec<bool>,
        below_edge_drag: u32,
        overlay_press: u32,
        overlay_hover: u32,
        overlay_hover_changes: Vec<bool>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut overlay = el()
            .key("overlay")
            .absolute(0.0, 0.0)
            .size(160.0, 120.0)
            .hit()
            .on_press(|s: &mut S| s.overlay_press += 1)
            .on_hover(|s: &mut S| s.overlay_hover += 1)
            .on_hover_change(|s: &mut S, inside, _| s.overlay_hover_changes.push(inside));
        if s.passes {
            overlay = overlay.wheel_passes_below();
        }
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("viewport")
                    .absolute(0.0, 0.0)
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .scroll_xy()
                    .on_button(|s: &mut S, btn, _| {
                        if btn == PointerButton::Back {
                            s.below_button += 1;
                            return true;
                        }
                        false
                    })
                    .on_edge_drag(SwipeEdge::Left, 32.0, |s: &mut S, _, _| {
                        s.below_edge_drag += 1;
                    })
                    .child(
                        el()
                            .key("under-btn")
                            .size(600.0, 600.0)
                            .on_press(|s: &mut S| s.below_press += 1)
                            .on_secondary_press(|s: &mut S, _, _| s.below_secondary += 1)
                            .on_hover(|s: &mut S| s.below_hover += 1)
                            .on_hover_change(|s: &mut S, inside, _| s.below_hover_changes.push(inside)),
                    ),
            )
            .child(overlay)
    }

    // 1. With wheel_passes_below(): clicks, secondary clicks, extra buttons, middle-click
    //    autoscroll, edge drags, and hover stay blocked while vertical & horizontal scroll pass.
    let mut rt = Runtime::new(S { passes: true, ..S::default() }, view, (240.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Hover over overlay (12, 40): overlay hovers; beneath does NOT.
    rt.pointer_move(12.0, 40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.overlay_hover, 1);
    assert_eq!(rt.state.overlay_hover_changes, vec![true]);
    assert_eq!(rt.state.below_hover, 0);
    assert!(rt.state.below_hover_changes.is_empty());

    // Primary click hits overlay, NOT under-btn.
    rt.pointer_down(12.0, 40.0);
    rt.pointer_up(12.0, 40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.overlay_press, 1);
    assert_eq!(rt.state.below_press, 0);

    // Secondary click is blocked from under-btn.
    rt.secondary_down(12.0, 40.0);
    rt.secondary_up(12.0, 40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.below_secondary, 0);

    // Extra mouse button (Back) is blocked from viewport's on_button.
    rt.button_down(12.0, 40.0, PointerButton::Back);
    rt.button_up(12.0, 40.0, PointerButton::Back);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.below_button, 0);

    // Middle-click autoscroll does not latch onto occluded viewport beneath.
    if cfg!(any(target_os = "windows", target_os = "linux")) {
        rt.button_down(12.0, 40.0, PointerButton::Middle);
        assert!(rt.core().autoscroll_cursor().is_none(), "middle-click autoscroll must remain blocked");
        rt.button_up(12.0, 40.0, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
    }

    // Left-edge drag candidates stay blocked over overlay.
    assert!(
        rt.core().edge_drag_candidates(8.0, 40.0).iter().all(Option::is_none),
        "edge drag must remain blocked by wheel_passes_below overlay"
    );
    assert_eq!(rt.state.below_edge_drag, 0);

    // Vertical & horizontal wheel pass through overlay to viewport beneath.
    rt.wheel(12.0, 40.0, -48.0);
    rt.frame(0.2);
    assert_eq!(scroll_offset(&rt, "viewport"), (48.0, 0.0));

    rt.wheel_xy(12.0, 40.0, -32.0, 0.0);
    rt.frame(0.2);
    assert_eq!(scroll_offset(&rt, "viewport"), (48.0, 32.0));

    // WheelEvent also passes through while keeping hover blocked underneath.
    rt.wheel_event(WheelEvent::new(0.0, -20.0).at(12.0, 40.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_offset(&rt, "viewport"), (68.0, 32.0));
    assert_eq!(rt.state.below_hover, 0);

    // 2. Normal overlay without wheel_passes_below() is unchanged: blocks clicks, hover, AND wheel.
    let mut plain = Runtime::new(S { passes: false, ..S::default() }, view, (240.0, 220.0), Env::new(true, 1.0));
    plain.frame(0.0);
    plain.pointer_move(12.0, 40.0);
    plain.pointer_down(12.0, 40.0);
    plain.pointer_up(12.0, 40.0);
    plain.wheel(12.0, 40.0, -48.0);
    plain.wheel_xy(12.0, 40.0, -32.0, 0.0);
    plain.frame(1.0 / 60.0);
    assert_eq!(plain.state.overlay_press, 1);
    assert_eq!(plain.state.below_press, 0);
    assert_eq!(plain.state.below_hover, 0);
    assert_eq!(scroll_offset(&plain, "viewport"), (0.0, 0.0));
}

#[test]
fn stacked_overlays_and_raised_anchored_layers_pass_wheel_until_blocking_layer() {
    #[derive(Default)]
    struct S {
        under_press: u32,
        top_press: u32,
        popover_press: u32,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("list")
                    .absolute(0.0, 0.0)
                    .size(260.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        el()
                            .key("content")
                            .size(260.0, 800.0)
                            .on_press(|s: &mut S| s.under_press += 1),
                    ),
            )
            // Stacked pass-through layers: hit backdrop + raised pressable HUD + anchored overlay.
            .child(
                el()
                    .key("backdrop")
                    .absolute(0.0, 0.0)
                    .size(260.0, 200.0)
                    .hit()
                    .wheel_passes_below(),
            )
            .child(
                row()
                    .key("hud")
                    .absolute(0.0, 0.0)
                    .size(200.0, 80.0)
                    .raise()
                    .hit()
                    .fill(Color::WHITE)
                    .wheel_passes_below()
                    .child(el().key("decor").size(40.0, 80.0).fill(Color::WHITE))
                    .child(
                        el()
                            .key("pass-btn")
                            .size(50.0, 80.0)
                            .on_press(|s: &mut S| s.top_press += 1)
                            .wheel_passes_below(),
                    )
                    .child(
                        el()
                            .key("block-btn")
                            .size(50.0, 80.0)
                            .on_press(|s: &mut S| s.top_press += 1),
                    ),
            )
            .child(el().key("anchor").absolute(0.0, 100.0).size(10.0, 10.0))
            .child(
                el()
                    .key("popover-pass")
                    .size(80.0, 60.0)
                    .fill(Color::WHITE)
                    .anchored("anchor", Side::Bottom, Align::Start, 0.0)
                    .hit()
                    .on_press(|s: &mut S| s.popover_press += 1)
                    .wheel_passes_below(),
            )
            // Non-opted-in sibling menu covering (160..240, 100..180): must still block wheel.
            .child(
                el()
                    .key("blocking-menu")
                    .absolute(160.0, 100.0)
                    .size(80.0, 80.0)
                    .hit(),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (260.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Over bare decorative child inside raised wheel_passes_below HUD + backdrop: scrolls.
    rt.wheel(20.0, 40.0, -25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_offset(&rt, "list"), (25.0, 0.0));

    // Over opted-in button inside raised HUD: clicks go to button, wheel scrolls list beneath.
    rt.pointer_down(60.0, 40.0);
    rt.pointer_up(60.0, 40.0);
    rt.wheel(60.0, 40.0, -25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.top_press, 1);
    assert_eq!(rt.state.under_press, 0);
    assert_eq!(scroll_offset(&rt, "list"), (50.0, 0.0));

    // Over non-opted-in child button inside HUD: blocks wheel.
    rt.wheel(115.0, 40.0, -25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_offset(&rt, "list"), (50.0, 0.0));

    // Over anchored popover with wheel_passes_below stacked over backdrop: scrolls, takes clicks.
    rt.pointer_down(30.0, 130.0);
    rt.pointer_up(30.0, 130.0);
    rt.wheel(30.0, 130.0, -30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.popover_press, 1);
    assert_eq!(rt.state.under_press, 0);
    assert_eq!(scroll_offset(&rt, "list"), (80.0, 0.0));

    // Over blocking sibling menu above backdrop: wheel stays blocked.
    rt.wheel(200.0, 140.0, -30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_offset(&rt, "list"), (80.0, 0.0));
}

#[test]
fn canvas_wheel_magnify_and_rotate_pass_through_and_memo_toggle_updates() {
    #[derive(Default)]
    struct S {
        passes: bool,
        wheel_dy: f32,
        magnify_delta: f32,
        rotate_deg: f32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let passes = s.passes;
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                el()
                    .key("canvas")
                    .absolute(0.0, 0.0)
                    .size(200.0, 200.0)
                    .on_wheel(|s: &mut S, ev, _| {
                        s.wheel_dy += ev.dy;
                        true
                    })
                    .on_magnify(|s: &mut S, ev, _| {
                        s.magnify_delta += ev.delta;
                        true
                    })
                    .on_rotate(|s: &mut S, ev, _| {
                        s.rotate_deg += ev.degrees;
                        true
                    }),
            )
            .child(crate::memo("hud", passes, move || {
                let mut hud = el().absolute(0.0, 0.0).size(200.0, 200.0).hit();
                if passes {
                    hud = hud.wheel_passes_below();
                }
                hud
            }))
    }

    let mut rt = Runtime::new(S { passes: false, ..S::default() }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().has_magnify_or_rotate(50.0, 50.0));

    // Toggle on through memo: handlers beneath now receive wheel, pinch (magnify + Ctrl+wheel), and rotate.
    rt.update(|s, _| s.passes = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().has_magnify_or_rotate(50.0, 50.0));

    rt.wheel_event(WheelEvent::new(0.0, -15.0).at(50.0, 50.0));
    rt.magnify_event(MagnifyEvent::new(0.25).at(50.0, 50.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(0.0).at(50.0, 50.0).phase(GesturePhase::Ended));
    assert!(rt.core_mut().pinch_wheel(50.0, 50.0, 100.0, None));
    rt.rotate_event(RotateEvent::new(12.0).at(50.0, 50.0).phase(GesturePhase::Began));
    rt.rotate_event(RotateEvent::new(0.0).at(50.0, 50.0).phase(GesturePhase::Ended));
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.wheel_dy, -15.0);
    assert!((rt.state.magnify_delta - 0.75).abs() < 1e-4, "got {}", rt.state.magnify_delta);
    assert_eq!(rt.state.rotate_deg, 12.0);

    // Toggle back off: immediate hit queries block on the next frame, and a fresh unphased wheel
    // gesture (past WHEEL_IDLE = 0.1 s so WheelLock releases canvas's owner latch) is blocked too.
    rt.update(|s, _| s.passes = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_magnify_or_rotate(50.0, 50.0));
    assert!(!rt.core_mut().pinch_wheel(50.0, 50.0, 100.0, None));
    rt.frame(0.2);
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(50.0, 50.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheel_dy, -15.0);
}

#[test]
fn composes_with_hover_passes_below_and_respects_modal_isolation() {
    #[derive(Default)]
    struct S {
        modal_open: bool,
        bg_press: u32,
        bg_hover: u32,
        scrim_press: u32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("bg-scroll")
                    .absolute(0.0, 0.0)
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        el()
                            .key("bg-item")
                            .size(200.0, 600.0)
                            .on_press(|s: &mut S| s.bg_press += 1)
                            .on_hover(|s: &mut S| s.bg_hover += 1),
                    ),
            )
            .child(
                el()
                    .key("both-pass")
                    .absolute(0.0, 0.0)
                    .size(200.0, 200.0)
                    .on_press(|s: &mut S| s.scrim_press += 1)
                    .hover_passes_below()
                    .wheel_passes_below(),
            );
        if s.modal_open {
            root = root.child(
                col()
                    .key("dialog")
                    .absolute(100.0, 20.0)
                    .size(100.0, 120.0)
                    .modal(true, |_: &mut S| {})
                    .child(
                        col()
                            .key("modal-scroll")
                            .absolute(0.0, 0.0)
                            .size(100.0, 120.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(el().size(100.0, 400.0)),
                    )
                    .child(
                        el()
                            .key("modal-hud")
                            .absolute(0.0, 0.0)
                            .size(100.0, 60.0)
                            .hit()
                            .wheel_passes_below(),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Combining hover_passes_below + wheel_passes_below passes both while keeping presses on scrim.
    rt.pointer_move(30.0, 30.0);
    rt.pointer_down(30.0, 30.0);
    rt.pointer_up(30.0, 30.0);
    rt.wheel(30.0, 30.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.scrim_press, 1);
    assert_eq!(rt.state.bg_press, 0);
    assert_eq!(rt.state.bg_hover, 1);
    assert_eq!(scroll_offset(&rt, "bg-scroll"), (40.0, 0.0));

    // Active modal blocks outside wheel even over wheel_passes_below layer, while inside the modal
    // a wheel_passes_below HUD scrolls the modal's own viewport without leaking outside.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.2);

    rt.wheel(30.0, 30.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_offset(&rt, "bg-scroll"), (40.0, 0.0));

    rt.wheel(140.0, 40.0, -35.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_offset(&rt, "modal-scroll"), (35.0, 0.0));
    assert_eq!(scroll_offset(&rt, "bg-scroll"), (40.0, 0.0));
}

#[test]
fn non_finite_wheel_inputs_and_bounds_are_ignored_and_sanitized() {
    use crate::Mods;
    use crate::runtime::gesture_dispatch::WheelStart;
    use crate::runtime::scroll::mode::ScrollMode;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_xy()
            .child(el().size(800.0, 800.0).min_w(800.0).min_h(800.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let idx = rt.tree.nodes.iter().position(|n| n.named("vp")).expect("vp");
    let id = rt.tree.nodes[idx].id;
    assert!(rt.core().wheel_target(50.0, 50.0, -20.0, WheelStart::Unknown).is_some());
    assert!(rt.core().wheel_x_target(50.0, 50.0, -20.0, 0.0, WheelStart::Unknown).is_some());

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(rt.core().wheel_target(bad, 50.0, -20.0, WheelStart::Unknown), None);
        assert_eq!(rt.core().wheel_target(50.0, bad, -20.0, WheelStart::Unknown), None);
        assert_eq!(rt.core().wheel_target(50.0, 50.0, bad, WheelStart::At(Some(idx))), None);
        assert_eq!(rt.core().wheel_x_target(bad, 50.0, -20.0, 0.0, WheelStart::Unknown), None);
        assert_eq!(rt.core().wheel_x_target(50.0, bad, -20.0, 0.0, WheelStart::Unknown), None);
        assert_eq!(rt.core().wheel_x_target(50.0, 50.0, bad, 0.0, WheelStart::Unknown), None);
        assert_eq!(rt.core().wheel_x_target(50.0, 50.0, -20.0, bad, WheelStart::Unknown), None);
        rt.wheel(bad, 50.0, -20.0);
        rt.wheel(50.0, bad, -20.0);
        rt.wheel(50.0, 50.0, bad);
        rt.core_mut().wheel_from(50.0, 50.0, bad, Mods::default(), false, false, WheelStart::Unknown);
        rt.core_mut().wheel_notch(50.0, 50.0, bad, Mods::default(), false, WheelStart::Unknown);
    }
    assert_eq!(scroll_offset(&rt, "vp"), (0.0, 0.0));

    // Lock a vertical wheel run, then exercise direct wheel against corrupted offset/max bounds.
    rt.wheel(50.0, 50.0, -20.0);
    assert_eq!(scroll_offset(&rt, "vp").0, 20.0);
    for bad_max in [-5.0, f64::NAN, f64::INFINITY] {
        for bad_off in [f64::NAN, f64::INFINITY, 20.0] {
            let st = rt.scroll.scrolls.get_mut(&id).expect("state");
            st.max = bad_max;
            st.offset = bad_off;
            rt.wheel(50.0, 50.0, -10.0);
            assert_eq!(scroll_offset(&rt, "vp").0, 0.0);
        }
    }
    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.max = 600.0;
    st.offset = f64::NAN;
    rt.wheel(50.0, 50.0, -15.0);
    assert_eq!(scroll_offset(&rt, "vp").0, 15.0);

    // Lock a gliding wheel_notch run and verify corrupted bounds never panic or leak NaN.
    let mut rt_n = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt_n.frame(0.0);
    let id_n = rt_n.tree.nodes.iter().find(|n| n.named("vp")).expect("vp").id;
    assert!(rt_n.core().wheel_glides());
    rt_n.core_mut().wheel_notch(50.0, 50.0, -20.0, Mods::default(), false, WheelStart::Unknown);
    for bad_max in [-5.0, f64::NAN, f64::INFINITY] {
        let st = rt_n.scroll.scrolls.get_mut(&id_n).expect("state");
        st.max = bad_max;
        st.offset = f64::NAN;
        rt_n.core_mut().wheel_notch(50.0, 50.0, -10.0, Mods::default(), false, WheelStart::Unknown);
        assert_eq!(scroll_offset(&rt_n, "vp").0, 0.0);
        match rt_n.scroll.scrolls[&id_n].mode {
            ScrollMode::Wheel { curve, .. } => assert_eq!(curve.target(), 0.0),
            ScrollMode::Rest(_) => {}
            _ => panic!("unexpected scroll mode after wheel_notch"),
        }
    }
    let st = rt_n.scroll.scrolls.get_mut(&id_n).expect("state");
    st.max = 600.0;
    st.offset = f64::NAN;
    rt_n.core_mut().wheel_notch(50.0, 50.0, -100.0, Mods::default(), false, WheelStart::Unknown);
    assert_eq!(scroll_offset(&rt_n, "vp").0, 0.0);
    assert!(matches!(rt_n.scroll.scrolls[&id_n].mode, ScrollMode::Wheel { curve, .. } if curve.target() == 100.0));

    // Active glide with nonzero target repairs NaN st.offset to base without shifting the curve back.
    rt_n.frame(1.0 / 60.0);
    rt_n.scroll.scrolls.get_mut(&id_n).expect("state").offset = f64::NAN;
    rt_n.core_mut().wheel_notch(50.0, 50.0, -15.0, Mods::default(), false, WheelStart::Unknown);
    assert_eq!(scroll_offset(&rt_n, "vp").0, 100.0);
    assert!(matches!(rt_n.scroll.scrolls[&id_n].mode, ScrollMode::Wheel { curve, .. } if curve.target() == 115.0));
}

#[test]
fn fling_rejects_non_finite_coords_and_sanitizes_velocity() {
    use crate::runtime::scroll::mode::ScrollMode;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().size(200.0, 800.0).min_h(800.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = rt.tree.nodes.iter().find(|n| n.named("vp")).expect("vp").id;

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        rt.fling(bad, 50.0, -500.0);
        assert!(matches!(rt.scroll.scrolls[&id].mode, ScrollMode::Rest(_)));
        rt.fling(50.0, bad, -500.0);
        assert!(matches!(rt.scroll.scrolls[&id].mode, ScrollMode::Rest(_)));
    }
    for bad_v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        rt.fling(50.0, 50.0, bad_v);
        assert!(matches!(rt.scroll.scrolls[&id].mode, ScrollMode::Momentum { v, .. } if v == 0.0));
    }
    rt.fling(50.0, 50.0, 50_000.0);
    assert!(matches!(rt.scroll.scrolls[&id].mode, ScrollMode::Momentum { v, .. } if v == -8000.0));
    rt.fling(50.0, 50.0, -50_000.0);
    assert!(matches!(rt.scroll.scrolls[&id].mode, ScrollMode::Momentum { v, .. } if v == 8000.0));
}