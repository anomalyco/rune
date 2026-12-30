use std::sync::Arc;

use winit::dpi::PhysicalPosition;
use winit::event::MouseScrollDelta;

use super::*;
use crate::platform::web_math::in_canvas::{InCanvasManager, TITLEBAR_HEIGHT};
use crate::{
    AnyWindowSpec, AppSpec, Cx, El, Env, GesturePhase, Mods, OverscrollBehavior, Runtime,
    ScrollSpec, WindowOptions, WindowSpec, col, el, row,
};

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

fn web_px(dx: f32, dy: f32, wdx: Option<f32>, wdy: Option<f32>) -> WheelInput {
    let delta = MouseScrollDelta::PixelDelta(PhysicalPosition::new(
        f64::from(-dx),
        f64::from(-dy),
    ));
    let meta = WebWheelMeta {
        delta_mode: 0,
        delta_x: dx,
        delta_y: dy,
        wheel_delta_x: wdx,
        wheel_delta_y: wdy,
    };
    web_mouse_wheel_input_with_meta(
        delta,
        GesturePhase::Moved,
        false,
        1.0,
        Mods::default(),
        false,
        40.0,
        Some(meta),
    )
}

fn vertical_only_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(200.0, 200.0).child(
        col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(el().w(200.0).h(1200.0)),
    )
}

#[test]
fn web_sideways_swipe_with_wobble_over_vertical_scroller_stays_unclaimed_and_preserves_delta_kind() {
    let mut rt = Runtime::new((), vertical_only_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // 1. Opening sideways swipe over a vertical-only scroller is unclaimed (browser Back/Forward).
    let swipe_start = web_px(-18.0, 0.0, Some(54.0), Some(0.0));
    assert_eq!(web_wheel(rt.core_mut(), swipe_start, false, false), (false, Some(false)));
    assert_eq!(scroll_offset(&rt, "list"), (0.0, 0.0));

    // 2. Diagonal wobble and pure-vertical trackpad wobble within WHEEL_IDLE stay unclaimed
    //    and never scroll the vertical viewport or poison DeltaKind.
    rt.frame(DT);
    let diag_wobble = web_px(-12.0, 4.0, Some(36.0), Some(-12.0));
    assert_eq!(web_wheel(rt.core_mut(), diag_wobble, false, false), (false, Some(false)));
    assert_eq!(scroll_offset(&rt, "list"), (0.0, 0.0));

    rt.frame(DT);
    let vert_wobble = web_px(0.0, 3.0, Some(0.0), Some(-9.0));
    assert_eq!(web_wheel(rt.core_mut(), vert_wobble, false, false), (false, Some(false)));
    assert_eq!(scroll_offset(&rt, "list"), (0.0, 0.0));

    // 3. A discrete perpendicular vertical mouse-wheel notch restarts WheelLock immediately
    //    and eases smoothly because unclaimed sideways wobble did not mutate DeltaKind.
    rt.frame(DT);
    let vert_notch = web_px(0.0, 100.0, Some(0.0), Some(-120.0));
    assert!(vert_notch.notch && !vert_notch.precise);
    assert_eq!(web_wheel(rt.core_mut(), vert_notch, false, false), (true, Some(true)));
    assert!(rt.frame(DT), "discrete vertical notch after unclaimed swipe must start WheelEase");
    assert!(rt.frame(DT));
    let mid = scroll_offset(&rt, "list").0;
    assert!(mid > 0.0 && mid < 100.0, "expected eased vertical offset in (0, 100), got {mid}");
}

#[test]
fn web_horizontal_scroller_holds_claim_across_mid_swipe_edge_hit_and_respects_overscroll_at_edge() {
    let make_rt = |behavior: OverscrollBehavior| {
        let mut rt = Runtime::new(
            behavior,
            |&b: &OverscrollBehavior, _| {
                row()
                    .key("strip")
                    .size(200.0, 100.0)
                    .scroll_x()
                    .overscroll_behavior_x(b)
                    .child(el().w(800.0).h(100.0))
            },
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.pointer_move(100.0, 50.0);
        rt
    };

    // Start at x = 15, swipe left past 0.0 mid-gesture: both events stay claimed so hitting 0.0
    // mid-swipe never triggers accidental browser Back navigation.
    let mut auto_rt = make_rt(OverscrollBehavior::Auto);
    let scroll_right = web_px(15.0, 0.0, Some(-45.0), Some(0.0));
    assert_eq!(web_wheel(auto_rt.core_mut(), scroll_right, false, false), (true, Some(true)));
    assert!((scroll_offset(&auto_rt, "strip").1 - 15.0).abs() < 1e-3);

    auto_rt.frame(0.2);
    let swipe_to_edge = web_px(-20.0, 0.0, Some(60.0), Some(0.0));
    assert_eq!(web_wheel(auto_rt.core_mut(), swipe_to_edge, false, false), (true, Some(true)));
    assert_eq!(scroll_offset(&auto_rt, "strip").1, 0.0);

    // Pure vertical trackpad wobble mid-swipe must not reset WheelLock or break the Claimed
    // horizontal gesture, so subsequent outward horizontal deltas at 0.0 stay claimed (Some(true)).
    auto_rt.frame(DT);
    let vert_wobble = web_px(0.0, 2.0, Some(0.0), Some(-6.0));
    assert_eq!(web_wheel(auto_rt.core_mut(), vert_wobble, false, false), (false, Some(true)));
    assert_eq!(scroll_offset(&auto_rt, "strip"), (0.0, 0.0));

    auto_rt.frame(DT);
    let continue_past_edge = web_px(-20.0, 0.0, Some(60.0), Some(0.0));
    assert_eq!(web_wheel(auto_rt.core_mut(), continue_past_edge, false, false), (true, Some(true)));

    // pointer_leave() triggers wheel_lost(), clearing the latched Claimed state immediately
    // without waiting for WHEEL_IDLE.
    auto_rt.pointer_leave();
    auto_rt.pointer_move(100.0, 50.0);
    assert_eq!(web_wheel(auto_rt.core_mut(), continue_past_edge, false, false), (false, Some(false)));

    // After WHEEL_IDLE expires, a fresh swipe left starting at x = 0.0 also obeys overscroll-behavior-x.
    auto_rt.frame(0.2);
    assert_eq!(web_wheel(auto_rt.core_mut(), continue_past_edge, false, false), (false, Some(false)));

    let mut contain_rt = make_rt(OverscrollBehavior::Contain);
    assert_eq!(web_wheel(contain_rt.core_mut(), continue_past_edge, false, false), (true, Some(true)));

    let mut none_rt = make_rt(OverscrollBehavior::None);
    assert_eq!(web_wheel(none_rt.core_mut(), continue_past_edge, false, false), (true, Some(true)));
}

#[test]
fn web_wheel_claims_on_wheel_modal_scroll_x_wheel_pointer_lock_and_clears_on_wheel_lost() {
    // 1. on_wheel handler claims even sideways swipes over non-scrollable surfaces.
    let mut handler_rt = Runtime::new(
        0usize,
        |_: &usize, _| {
            el().size(200.0, 200.0).hit().on_wheel(|n: &mut usize, _, _| {
                *n += 1;
                true
            })
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    handler_rt.frame(0.0);
    handler_rt.pointer_move(100.0, 100.0);
    let sideways = web_px(-20.0, 0.0, Some(60.0), Some(0.0));
    assert_eq!(web_wheel(handler_rt.core_mut(), sideways, false, false), (true, Some(true)));
    handler_rt.frame(0.0);
    assert_eq!(handler_rt.state, 1);

    // 2. Active modal claims sideways and zero-delta wheel events.
    let mut modal_rt = Runtime::new(
        true,
        |&open: &bool, _| {
            let mut root = el().size(200.0, 200.0);
            if open {
                root = root.child(
                    el().key("sheet")
                        .size(120.0, 80.0)
                        .modal(true, |s: &mut bool| *s = false),
                );
            }
            root
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    modal_rt.frame(0.0);
    modal_rt.pointer_move(50.0, 50.0);
    let zero = web_px(0.0, 0.0, None, None);
    assert_eq!(web_wheel(modal_rt.core_mut(), zero, false, false), (false, Some(true)));
    assert_eq!(web_wheel(modal_rt.core_mut(), sideways, false, false), (true, Some(true)));

    // 3. El::scroll_x_wheel claims discrete vertical notches (and contained edges).
    let mut strip_rt = Runtime::new(
        (),
        |_: &(), _| {
            row()
                .key("strip")
                .size(200.0, 100.0)
                .scroll_x()
                .scroll_x_wheel(true)
                .overscroll_behavior_x(OverscrollBehavior::Contain)
                .child(el().w(600.0).h(100.0))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    strip_rt.frame(0.0);
    strip_rt.pointer_move(50.0, 50.0);
    let down_notch = web_px(0.0, 100.0, Some(0.0), Some(-120.0));
    let up_notch = web_px(0.0, -100.0, Some(0.0), Some(120.0));
    assert_eq!(web_wheel(strip_rt.core_mut(), up_notch, false, false), (true, Some(true)));
    assert_eq!(web_wheel(strip_rt.core_mut(), down_notch, false, false), (true, Some(true)));

    // 4. Pointer lock claims sideways and zero-delta wheel events.
    let mut lock_rt = Runtime::new(
        (),
        |_: &(), _| el().key("cam").size(200.0, 200.0).hit().pointer_lock(|_: &mut (), _, _| {}),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    lock_rt.frame(0.0);
    lock_rt.pointer_move(100.0, 100.0);
    lock_rt.pointer_down(100.0, 100.0);
    lock_rt.pointer_up(100.0, 100.0);
    assert!(lock_rt.pointer_locked());
    assert_eq!(web_wheel(lock_rt.core_mut(), zero, false, false), (false, Some(true)));
    assert_eq!(web_wheel(lock_rt.core_mut(), sideways, false, false), (true, Some(true)));
}

#[test]
fn web_page_wheel_and_in_canvas_window_propagate_claim_status() {
    let mut rt = Runtime::new((), vertical_only_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    let sideways_page = wheel_page_input(rt.core(), 1.0, 0.0, Mods::default(), false);
    assert_eq!(web_wheel(rt.core_mut(), sideways_page, false, false), (false, Some(false)));

    let vertical_page = wheel_page_input(rt.core(), 0.0, -1.0, Mods::default(), false);
    assert_eq!(web_wheel(rt.core_mut(), vertical_page, false, false), (true, Some(true)));

    // InCanvasManager::mouse_wheel forwards content claim status and claims window chrome.
    let mut mgr = InCanvasManager::new(
        "main",
        (600.0, 400.0),
        1.0,
        true,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let spec = WindowSpec::new(
        "panel",
        AppSpec::new("Panel", (200.0, 200.0), || (), vertical_only_view),
    )
    .options(WindowOptions::default().position((40, 50)));
    assert!(mgr.open_spec(AnyWindowSpec::from(spec)).is_some());
    let _ = mgr.step_all(0.0);

    // Inside panel content (x=40..240, y=50+TITLEBAR..250+TITLEBAR): sideways swipe is unclaimed,
    // while vertical scroll is claimed.
    let _ = mgr.pointer_move((120.0, 50.0 + TITLEBAR_HEIGHT + 60.0));
    let sideways = web_px(-20.0, 0.0, Some(60.0), Some(0.0));
    assert_eq!(mgr.mouse_wheel(sideways, false, false), Some((false, Some(false))));
    let vert_notch = web_px(0.0, 100.0, Some(0.0), Some(-120.0));
    assert_eq!(mgr.mouse_wheel(vert_notch, false, false), Some((true, Some(true))));

    // Over panel titlebar chrome: claimed even on sideways swipe.
    let _ = mgr.pointer_move((120.0, 50.0 + TITLEBAR_HEIGHT * 0.5));
    assert_eq!(mgr.mouse_wheel(sideways, false, false), Some((false, Some(true))));
}

#[test]
fn web_wheel_at_scrolls_without_tracked_pointer_and_after_blur_without_hover() {
    fn two_panes_view(_: &(), _: &mut Cx<()>) -> El {
        row().size(400.0, 200.0).children([
            col()
                .key("left")
                .size(200.0, 200.0)
                .scroll(ScrollSpec::default())
                .child(el().w(200.0).h(1200.0)),
            col()
                .key("right")
                .size(200.0, 200.0)
                .scroll(ScrollSpec::default())
                .child(el().w(200.0).h(1200.0)),
        ])
    }

    let mut rt = Runtime::new((), two_panes_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.pointer(), None);

    // Without a prior pointermove, `web_wheel` (no point) drops the event, while `web_wheel_at`
    // scrolls the pane under the event's coordinate without storing a tracked pointer.
    let down = web_px(0.0, 40.0, None, None);
    assert_eq!(web_wheel(rt.core_mut(), down, false, false), (false, Some(false)));
    assert_eq!(
        web_wheel_at(rt.core_mut(), down, false, false, None, Some((100.0, 100.0))),
        (true, Some(true)),
    );
    rt.frame(DT);
    assert!(scroll_offset(&rt, "left").0 > 0.0);
    assert_eq!(scroll_offset(&rt, "right").0, 0.0);
    assert_eq!(rt.pointer(), None);

    // Simulate focus -> hover left -> blur (clears pointer) -> wheel over right pane with no
    // intervening pointermove (macOS inactive browser window).
    rt.window_focus(true);
    rt.pointer_move(100.0, 100.0);
    rt.frame(DT);
    rt.window_focus(false);
    rt.frame(1.0);
    assert_eq!(rt.pointer(), None);
    let left_before = scroll_offset(&rt, "left").0;
    assert_eq!(
        web_wheel_at(rt.core_mut(), down, false, false, None, Some((300.0, 100.0))),
        (true, Some(true)),
    );
    rt.frame(DT);
    assert_eq!(scroll_offset(&rt, "left").0, left_before);
    assert!(scroll_offset(&rt, "right").0 > 0.0);
    assert_eq!(rt.pointer(), None);

    // Explicit event point also overrides a stale tracked pointer after a new gesture begins, and
    // non-finite points fall back to the tracked pointer.
    rt.pointer_move(100.0, 100.0);
    rt.frame(1.0);
    let right_before = scroll_offset(&rt, "right").0;
    assert_eq!(
        web_wheel_at(rt.core_mut(), down, false, false, None, Some((300.0, 100.0))),
        (true, Some(true)),
    );
    rt.frame(DT);
    assert!(scroll_offset(&rt, "right").0 > right_before);
    rt.frame(1.0);
    assert_eq!(
        web_wheel_at(rt.core_mut(), down, false, false, None, Some((f32::NAN, 100.0))),
        (true, Some(true)),
    );
    rt.frame(DT);
    assert!(scroll_offset(&rt, "left").0 > left_before);

    // `fit_height` horizontal wheel also uses the explicit point when `rt.pointer()` is `None`.
    fn strip_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 100.0).child(
            row()
                .key("strip")
                .size(200.0, 100.0)
                .scroll_x()
                .child(el().w(1000.0).h(100.0)),
        )
    }
    let mut fit_rt = Runtime::new((), strip_view, (200.0, 100.0), Env::new(true, 1.0));
    fit_rt.frame(0.0);
    assert_eq!(
        web_wheel_at(fit_rt.core_mut(), web_px(0.0, 40.0, None, None), false, true, None, Some((50.0, 50.0))),
        (false, None),
    );
    assert_eq!(
        web_wheel_at(fit_rt.core_mut(), web_px(40.0, 0.0, None, None), false, true, None, Some((50.0, 50.0))),
        (true, None),
    );
    fit_rt.frame(DT);
    assert!(scroll_offset(&fit_rt, "strip").1 > 0.0);
    assert_eq!(fit_rt.pointer(), None);

    // InCanvasManager::mouse_wheel_at routes without a prior pointer_move (and falls through
    // outside the panel even when a stale pointer was tracked inside it).
    let mut mgr = InCanvasManager::new("main", (600.0, 400.0), 1.0, true, Arc::new(|| {}), Arc::new(|| {}));
    let spec = WindowSpec::new("panel", AppSpec::new("Panel", (200.0, 200.0), || (), vertical_only_view))
        .options(WindowOptions::default().position((40, 50)));
    assert!(mgr.open_spec(AnyWindowSpec::from(spec)).is_some());
    let _ = mgr.step_all(0.0);
    let inside = (120.0, 50.0 + TITLEBAR_HEIGHT + 60.0);
    assert_eq!(mgr.mouse_wheel_at(down, false, false, None, Some(inside)), Some((true, Some(true))));
    let _ = mgr.pointer_move(inside);
    assert_eq!(mgr.mouse_wheel_at(down, false, false, None, Some((500.0, 300.0))), None);
}
