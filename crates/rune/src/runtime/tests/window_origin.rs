//! Unit tests for `Runtime::window_origin` and `Runtime::set_window_origin` (#4078).

use super::*;
use crate::{App, AppSpec, Drag, Env, Phase, Runtime, SharedWindowSpec, col, el};

#[derive(Default)]
struct LayoutLog {
    local: Vec<[f32; 4]>,
    screen: Vec<[f32; 4]>,
}

fn layout_view(_: &LayoutLog, _: &mut Cx<LayoutLog>) -> El {
    col().w_full().h_full().padding(10.0).child(
        el().key("card")
            .w(100.0)
            .h(40.0)
            .on_layout(|s: &mut LayoutLog, r| s.local.push(r))
            .on_screen_layout(|s: &mut LayoutLog, r| s.screen.push(r)),
    )
}

#[test]
fn default_window_origin_is_zero_and_pre_layout_set_stores_without_queueing() {
    let mut standalone = Runtime::new(LayoutLog::default(), layout_view, (300.0, 200.0), Env::new(true, 1.0));
    assert_eq!(standalone.window_origin(), (0.0, 0.0));
    assert!(!standalone.set_window_origin((0.0, 0.0)), "unchanged default origin queues nothing");

    assert!(!standalone.set_window_origin((120.0, 80.0)), "nothing laid out yet");
    assert_eq!(standalone.window_origin(), (120.0, 80.0));

    standalone.frame(0.0);
    standalone.frame(0.0);
    assert_eq!(standalone.state.local, [[10.0, 10.0, 100.0, 40.0]]);
    assert_eq!(standalone.state.screen, [[130.0, 90.0, 100.0, 40.0]]);

    let spec = AppSpec::new("OriginDefault", (300.0, 200.0), LayoutLog::default, layout_view);
    let app_rt = App::new(spec).headless_runtime((300.0, 200.0), Env::new(true, 2.0));
    assert_eq!(app_rt.window_origin(), (0.0, 0.0));
}

#[test]
fn negative_and_multi_monitor_origins_update_screen_layout_without_relayout() {
    let mut rt = Runtime::new(LayoutLog::default(), layout_view, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.screen, [[10.0, 10.0, 100.0, 40.0]]);
    assert_eq!(rt.state.local.len(), 1);

    // Move to a display positioned left of and above the primary monitor.
    assert!(rt.set_window_origin((-1920.0, -480.0)));
    assert_eq!(rt.window_origin(), (-1920.0, -480.0));
    rt.frame(0.0);
    assert_eq!(rt.state.screen.last(), Some(&[-1910.0, -470.0, 100.0, 40.0]));
    assert_eq!(rt.state.local.len(), 1, "window-local on_layout must not re-fire on move");

    // Repeating the same origin is a no-op.
    assert!(!rt.set_window_origin((-1920.0, -480.0)));
    rt.frame(0.0);
    assert_eq!(rt.state.screen.len(), 2);

    // Move to a right-hand secondary display.
    assert!(rt.set_window_origin((2560.0, 144.0)));
    assert_eq!(rt.window_origin(), (2560.0, 144.0));
    rt.frame(0.0);
    assert_eq!(rt.state.screen.last(), Some(&[2570.0, 154.0, 100.0, 40.0]));
    assert_eq!(rt.state.local.len(), 1);
}

#[test]
fn non_finite_origins_are_ignored_and_preserve_previous_origin() {
    let mut rt = Runtime::new(LayoutLog::default(), layout_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_window_origin((40.0, -25.0));
    rt.frame(0.0);
    rt.frame(0.0);
    let delivered = rt.state.screen.len();

    for bad in [
        (f32::NAN, 0.0),
        (0.0, f32::NAN),
        (f32::INFINITY, 10.0),
        (10.0, f32::NEG_INFINITY),
        (f32::NEG_INFINITY, f32::INFINITY),
    ] {
        assert!(!rt.set_window_origin(bad), "non-finite origin {bad:?} must be ignored");
        assert_eq!(rt.window_origin(), (40.0, -25.0));
    }

    rt.frame(0.0);
    assert_eq!(rt.state.screen.len(), delivered);
}

#[test]
fn sub_half_point_drift_accumulates_and_burst_moves_coalesce_to_latest() {
    let mut rt = Runtime::new(LayoutLog::default(), layout_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.screen.len(), 1);

    assert!(!rt.set_window_origin((0.3, 0.0)));
    assert_eq!(rt.window_origin(), (0.3, 0.0));
    assert!(rt.set_window_origin((0.6, 0.0)));
    assert_eq!(rt.window_origin(), (0.6, 0.0));
    rt.frame(0.0);
    assert_eq!(rt.state.screen.len(), 2);
    assert!((rt.state.screen[1][0] - 10.6).abs() < 1e-3);

    // Burst moves before a single frame deliver only the latest origin.
    assert!(rt.set_window_origin((100.0, 20.0)));
    assert!(rt.set_window_origin((220.0, -30.0)));
    rt.frame(0.0);
    assert_eq!(rt.state.screen.len(), 3);
    assert_eq!(rt.state.screen[2], [230.0, -20.0, 100.0, 40.0]);

    // Moving away and back before a frame still delivers the final origin once.
    assert!(rt.set_window_origin((500.0, 50.0)));
    assert!(rt.set_window_origin((220.0, -30.0)));
    rt.frame(0.0);
    assert_eq!(rt.state.screen.len(), 4);
    assert_eq!(rt.state.screen[3], [230.0, -20.0, 100.0, 40.0]);
}

#[test]
fn zoom_scales_element_rect_while_keeping_window_origin_in_screen_points() {
    fn zoomed_view(_: &LayoutLog, cx: &mut Cx<LayoutLog>) -> El {
        cx.zoom(1.5);
        layout_view(&LayoutLog::default(), cx)
    }

    let mut rt = Runtime::new(LayoutLog::default(), zoomed_view, (300.0, 200.0), Env::new(true, 2.0));
    rt.set_window_origin((100.0, -50.0));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.local, [[10.0, 10.0, 100.0, 40.0]]);
    assert_eq!(rt.state.screen, [[115.0, -35.0, 150.0, 60.0]]);

    assert!(rt.set_window_origin((-200.0, 300.0)));
    rt.frame(0.0);
    assert_eq!(rt.state.screen.last(), Some(&[-185.0, 315.0, 150.0, 60.0]));
}

#[test]
fn titlebar_drag_vs_click_distinguished_by_on_any_press_and_on_screen_layout() {
    #[derive(Default)]
    struct ClickGuard {
        origin: [f32; 2],
        down_origin: Option<[f32; 2]>,
        clicks: u32,
        suppressed: u32,
    }

    fn view(_: &ClickGuard, _: &mut Cx<ClickGuard>) -> El {
        el().key("window-root")
            .w_full()
            .h_full()
            .on_screen_layout(|s: &mut ClickGuard, r| {
                s.origin = [r[0], r[1]];
            })
            .on_any_press(|s: &mut ClickGuard, _, _, _| {
                s.down_origin = Some(s.origin);
            })
            .on_press(|s: &mut ClickGuard| {
                if s.down_origin.take() == Some(s.origin) {
                    s.clicks += 1;
                } else {
                    s.suppressed += 1;
                }
            })
    }

    let spec = AppSpec::new("TitlebarGuard", (320.0, 200.0), ClickGuard::default, view);
    let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::new(true, 2.0));
    rt.set_window_origin((200.0, 100.0));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.origin, [200.0, 100.0]);

    // 1. Plain click at (80, 16): origin does not change.
    rt.pointer_down(80.0, 16.0);
    rt.frame(0.0);
    rt.pointer_up(80.0, 16.0);
    rt.frame(0.0);
    assert_eq!((rt.state.clicks, rt.state.suppressed), (1, 0));

    // 2. Title-bar drag across frames: pointer stays at (80, 16) in window coords, origin moves.
    rt.pointer_down(80.0, 16.0);
    rt.frame(0.0);
    assert!(rt.set_window_origin((340.0, 160.0)));
    rt.frame(0.0);
    rt.pointer_up(80.0, 16.0);
    rt.frame(0.0);
    assert_eq!(rt.state.origin, [340.0, 160.0]);
    assert_eq!((rt.state.clicks, rt.state.suppressed), (1, 1));

    // 3. Same-frame burst (down -> window move -> up before frame): FIFO preserves ordering.
    rt.pointer_down(80.0, 16.0);
    assert!(rt.set_window_origin((-40.0, 20.0)));
    rt.pointer_up(80.0, 16.0);
    rt.frame(0.0);
    assert_eq!(rt.state.origin, [-40.0, 20.0]);
    assert_eq!((rt.state.clicks, rt.state.suppressed), (1, 2));
}

#[test]
fn set_window_origin_and_set_window_pixels_stay_independent() {
    #[derive(Default)]
    struct DragAndScreen {
        screen_rect: Option<[f32; 4]>,
        drag_screens: Vec<(Phase, Option<(i32, i32)>)>,
    }

    fn view(_: &DragAndScreen, _: &mut Cx<DragAndScreen>) -> El {
        el().key("pad")
            .w_full()
            .h_full()
            .on_screen_layout(|s: &mut DragAndScreen, r| s.screen_rect = Some(r))
            .on_drag(|s: &mut DragAndScreen, d: &mut Drag, _| {
                s.drag_screens.push((d.phase, d.screen_point()));
            })
    }

    let mut rt = Runtime::new(DragAndScreen::default(), view, (200.0, 100.0), Env::new(true, 2.0));
    rt.set_window_origin((150.0, 75.0));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.screen_rect, Some([150.0, 75.0, 200.0, 100.0]));

    // Without set_window_pixels, Drag::screen_point stays None even with window_origin set.
    rt.pointer_down(20.0, 10.0);
    rt.pointer_move(30.0, 10.0);
    rt.pointer_up(30.0, 10.0);
    rt.frame(0.0);
    assert!(rt.state.drag_screens.iter().all(|(_, p)| p.is_none()));

    // Pairing set_window_origin and set_window_pixels updates each coordinate space cleanly.
    rt.state.drag_screens.clear();
    assert!(rt.set_window_origin((-200.0, 50.0)));
    rt.set_window_pixels(Some((-400, 100)));
    rt.frame(0.0);
    assert_eq!(rt.state.screen_rect, Some([-200.0, 50.0, 200.0, 100.0]));

    rt.pointer_down(20.0, 10.0);
    rt.pointer_move(35.0, 15.0);
    rt.pointer_up(35.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drag_screens.last(), Some(&(Phase::Up, Some((-330, 130)))));
}

#[test]
fn shared_secondary_window_keeps_independent_window_origin() {
    #[derive(Default)]
    struct Multi {
        main_rect: Option<[f32; 4]>,
        aux_rect: Option<[f32; 4]>,
    }

    fn main_view(_: &Multi, _: &mut Cx<Multi>) -> El {
        el().key("main")
            .w_full()
            .h_full()
            .on_screen_layout(|s: &mut Multi, r| s.main_rect = Some(r))
    }

    fn aux_view(_: &Multi, _: &mut Cx<Multi>) -> El {
        el().key("aux")
            .w_full()
            .h_full()
            .on_screen_layout(|s: &mut Multi, r| s.aux_rect = Some(r))
    }

    let mut app = App::new(AppSpec::new("Main", (200.0, 120.0), Multi::default, main_view));
    let _aux = app.shared_window(SharedWindowSpec::new("aux", "Aux", (160.0, 90.0), aux_view));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));

    rt.set_window_origin((10.0, 20.0));
    rt.frame(0.0);
    rt.frame(0.0);
    rt.with_window("aux", |w| {
        assert_eq!(w.window_origin(), (0.0, 0.0));
        w.set_window_origin((-800.0, 40.0));
        w.frame(0.0);
        w.frame(0.0);
        assert_eq!(w.window_origin(), (-800.0, 40.0));
    })
    .unwrap();

    assert_eq!(rt.window_origin(), (10.0, 20.0));
    assert_eq!(rt.state.main_rect, Some([10.0, 20.0, 200.0, 120.0]));
    assert_eq!(rt.state.aux_rect, Some([-800.0, 40.0, 160.0, 90.0]));
}

#[test]
fn move_without_screen_layout_observer_updates_origin_and_returns_false() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().key("plain").w(80.0).h(40.0),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.set_window_origin((640.0, -120.0)));
    assert_eq!(rt.window_origin(), (640.0, -120.0));
}
