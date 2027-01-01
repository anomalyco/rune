use winit::dpi::PhysicalPosition;
use winit::event::{MouseScrollDelta, MouseScrollSource};

use super::*;
use crate::{App, AppSpec, Cx, El, Env, GesturePhase, Mods, Runtime, WheelEvent, col, el};

const DT: f64 = 1.0 / 60.0;

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key}"))
        .id;
    let st = rt.core().semantic_view().scroll_state(id).unwrap();
    (st.offset, st.x.offset)
}

fn board_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(200.0, 200.0).child(
        col()
            .key("board")
            .size(200.0, 200.0)
            .scroll_xy()
            .child(el().size(4000.0, 4000.0)),
    )
}

#[test]
fn trackpad_scroll_multiplier_defaults_and_normalizes_invalid_values() {
    let mut rt = App::new(AppSpec::new("tp-default", (200.0, 200.0), || (), board_view))
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    assert_eq!(rt.trackpad_scroll_multiplier(), 1.0);
    assert!(rt.wheel_glide(), "default smooth mouse-wheel glide must stay enabled");

    for bad in [0.0, -0.0, -1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let app_rt = App::new(AppSpec::new("tp-bad", (200.0, 200.0), || (), board_view))
            .trackpad_scroll_multiplier(bad)
            .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
        assert_eq!(app_rt.trackpad_scroll_multiplier(), 1.0, "App rejected {bad:?}");

        rt.set_trackpad_scroll_multiplier(2.5);
        assert_eq!(rt.trackpad_scroll_multiplier(), 2.5);
        rt.set_trackpad_scroll_multiplier(bad);
        assert_eq!(rt.trackpad_scroll_multiplier(), 1.0, "Runtime rejected {bad:?}");

        rt.update_if(|_, tx| {
            tx.set_trackpad_scroll_multiplier(3.0);
            false
        });
        assert_eq!(rt.trackpad_scroll_multiplier(), 3.0);
        rt.update_if(|_, tx| {
            tx.set_trackpad_scroll_multiplier(bad);
            false
        });
        assert_eq!(rt.trackpad_scroll_multiplier(), 1.0, "Tx rejected {bad:?}");
    }
}

#[test]
fn trackpad_scroll_multiplier_scales_pixel_delta_and_leaves_line_delta_unchanged() {
    let mut rt = App::new(AppSpec::new("tp-scale", (200.0, 200.0), || (), board_view))
        .trackpad_scroll_multiplier(2.5)
        .wheel_line(40.0)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    assert!(rt.wheel_glide(), "setting trackpad multiplier must keep wheel glide enabled");
    rt.set_wheel_glide(false);
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // Precise touchpad PixelDelta scales by 2.5x.
    let outcome = wheel_from_delta_with_source(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -20.0)),
        MouseScrollSource::Touchpad,
        GesturePhase::Moved,
        false,
        1.0,
        Mods::default(),
    );
    assert_eq!(outcome, WheelOutcome::Scrolled);
    assert!((scroll_offset(&rt, "board").0 - 50.0).abs() < 1e-3, "got {:?}", scroll_offset(&rt, "board"));

    // Live Tx update changes subsequent precise deltas.
    rt.update_if(|_, tx| {
        tx.set_trackpad_scroll_multiplier(0.5);
        false
    });
    let _ = wheel_from_delta_with_source(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -20.0)),
        MouseScrollSource::Touchpad,
        GesturePhase::Moved,
        false,
        1.0,
        Mods::default(),
    );
    assert!((scroll_offset(&rt, "board").0 - 60.0).abs() < 1e-3, "got {:?}", scroll_offset(&rt, "board"));

    // Discrete mouse-wheel LineDelta is unaffected by the trackpad multiplier.
    rt.set_trackpad_scroll_multiplier(4.0);
    let _ = wheel_from_delta_with_source(
        rt.core_mut(),
        MouseScrollDelta::LineDelta(0.0, -1.0),
        MouseScrollSource::Wheel,
        GesturePhase::Moved,
        false,
        1.0,
        Mods::default(),
    );
    assert!((scroll_offset(&rt, "board").0 - 100.0).abs() < 1e-3, "got {:?}", scroll_offset(&rt, "board"));

    // Page-granularity events are unaffected.
    rt.wheel_event(WheelEvent::new(0.0, -15.0).at(100.0, 100.0).precise(true).page(true));
    assert!((scroll_offset(&rt, "board").0 - 115.0).abs() < 1e-3, "got {:?}", scroll_offset(&rt, "board"));

    // Overflowing multiplication never poisons the scroll offset with NaN/inf.
    rt.set_trackpad_scroll_multiplier(f32::MAX);
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(100.0, 100.0).precise(true));
    assert!(scroll_offset(&rt, "board").0.is_finite());
}

#[test]
fn trackpad_scroll_multiplier_scales_horizontal_and_release_coasting() {
    fn run_flick(mult: f32) -> (f64, f64) {
        let mut rt = App::new(AppSpec::new("tp-coast", (200.0, 200.0), || (), board_view))
            .trackpad_scroll_multiplier(mult)
            .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
        rt.set_trackpad_momentum(true);
        rt.core_mut().set_host_trackpad_momentum(false);
        rt.core_mut().set_system_reduced_motion(false);
        rt.frame(0.0);
        rt.pointer_move(100.0, 100.0);

        let send = |rt: &mut Runtime<()>, dy: f64, phase: GesturePhase| {
            let _ = wheel_from_delta_with_source(
                rt.core_mut(),
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, dy)),
                MouseScrollSource::Touchpad,
                phase,
                false,
                1.0,
                Mods::default(),
            );
        };
        send(&mut rt, 0.0, GesturePhase::Began);
        for _ in 0..4 {
            rt.frame(DT);
            send(&mut rt, -12.0, GesturePhase::Moved);
        }
        let at_lift = scroll_offset(&rt, "board").0;
        send(&mut rt, 0.0, GesturePhase::Ended);
        for _ in 0..20 {
            rt.frame(DT);
        }
        let after_coast = scroll_offset(&rt, "board").0;
        (at_lift, after_coast - at_lift)
    }

    let (lift_1, coast_1) = run_flick(1.0);
    let (lift_2, coast_2) = run_flick(2.0);
    assert!(lift_1 > 0.0 && coast_1 > 0.0, "expected baseline flick & coast: ({lift_1}, {coast_1})");
    assert!((lift_2 - lift_1 * 2.0).abs() < 1e-2, "pan should scale 2x: {lift_1} vs {lift_2}");
    assert!(coast_2 > coast_1 * 1.5, "coast should scale with velocity: {coast_1} vs {coast_2}");

    // Horizontal precise delta also scales.
    let mut rt = App::new(AppSpec::new("tp-horiz", (200.0, 200.0), || (), board_view))
        .trackpad_scroll_multiplier(3.0)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    let _ = wheel_from_delta_with_source(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(-10.0, 0.0)),
        MouseScrollSource::Touchpad,
        GesturePhase::Moved,
        false,
        1.0,
        Mods::default(),
    );
    assert!((scroll_offset(&rt, "board").1 - 30.0).abs() < 1e-3, "got {:?}", scroll_offset(&rt, "board"));
}

#[test]
fn trackpad_scroll_multiplier_leaves_pinch_zoom_and_touch_pan_unchanged() {
    #[derive(Default)]
    struct S {
        pinches: Vec<f32>,
        touch_dys: Vec<f32>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 200.0)
            .on_magnify(|s: &mut S, ev, _| {
                s.pinches.push(ev.delta);
                true
            })
            .on_wheel(|s: &mut S, ev, _| {
                if ev.touch {
                    s.touch_dys.push(ev.dy);
                    return true;
                }
                false
            })
    }

    fn collect(mult: f32) -> (Vec<f32>, Vec<f32>) {
        let mut rt = App::new(AppSpec::new("tp-pinch", (200.0, 200.0), S::default, view))
            .trackpad_scroll_multiplier(mult)
            .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.pointer_move(100.0, 100.0);

        let ctrl_wheel = WheelInput {
            dx: 0.0,
            dy: 24.0,
            ticks: CompactOptF32::NONE,
            ticks_x: CompactOptF32::NONE,
            unrouted_dy: None,
            page: false,
            mods: Mods { ctrl: true, ..Mods::default() },
            phase: GesturePhase::Moved,
            cancelled: false,
            precise: true,
            notch: false,
            pinch: true,
            source: WheelSourceKind::Known,
        };
        assert_eq!(wheel_core(rt.core_mut(), ctrl_wheel), WheelOutcome::Pinched);
        assert!(magnify(rt.core_mut(), 0.25, GesturePhase::Moved, false));
        rt.wheel_event(
            WheelEvent::new(0.0, -18.0)
                .at(100.0, 100.0)
                .precise(true)
                .touch(true)
                .phase(GesturePhase::Began),
        );
        rt.frame(DT);
        (rt.state.pinches, rt.state.touch_dys)
    }

    let (pinch_1, touch_1) = collect(1.0);
    let (pinch_4, touch_4) = collect(4.0);
    assert_eq!(pinch_1.len(), 2);
    assert_eq!(pinch_1, pinch_4, "pinch zoom must ignore trackpad_scroll_multiplier");
    assert_eq!(touch_1, vec![-18.0]);
    assert_eq!(touch_4, vec![-18.0], "touchscreen pan must ignore trackpad_scroll_multiplier");
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn overlay_and_window_spec_inherit_and_override_trackpad_scroll_multiplier() {
    use crate::{OverlaySpec, WindowSpec};
    fn view(_: &(), _: &mut Cx<()>) -> El { col().size(120.0, 80.0) }

    // Set before App::overlay; explicit OverlaySpec override wins (including resetting to 1.0).
    let mut app = App::new(AppSpec::new("ov-tpm-before", (120.0, 80.0), || (), view))
        .trackpad_scroll_multiplier(2.5);
    let _ = app.overlay(OverlaySpec::new("inherit", (120.0, 80.0), view), ());
    let _ = app.overlay(
        OverlaySpec::new("override", (120.0, 80.0), view)
            .options(Default::default())
            .trackpad_scroll_multiplier(1.0),
        (),
    );
    assert_eq!(app.overlays[0].trackpad_scroll_multiplier(), 2.5);
    assert_eq!(app.overlays[1].trackpad_scroll_multiplier(), 1.0);

    // Set after App::overlay (and via WindowSpec) updates inherited overlays only.
    let window = WindowSpec::from_app("main", app).trackpad_scroll_multiplier(4.0);
    assert_eq!(window.app.overlays[0].trackpad_scroll_multiplier(), 4.0);
    assert_eq!(window.app.overlays[1].trackpad_scroll_multiplier(), 1.0);
}
