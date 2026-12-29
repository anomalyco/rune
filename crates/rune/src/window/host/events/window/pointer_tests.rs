use std::sync::Arc;

use crate::input::host_events;
use crate::runtime::{TitlebarAction, WindowMenu, WindowMenuTrigger};
use crate::window::DriverBridge;
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::window::host::events::{cancel_os_grab_pointer, finish_host_titlebar_action};
use crate::{
    App, AppSpec, Cursor, Cx, Drag, El, Env, ManualClock, Phase, PointerButton, ResizeEdge,
    Runtime, ScrollSpec, TouchPhase, Tx, col, el, row,
};

use super::Host;
use super::keys::clear_unfocused_blur_pointer;
use super::pointer::{
    ButtonTarget, CursorMoveStep, for_each_cursor_move_step, resolve_button_target,
    should_sync_cursor_after_mouse_button,
};

fn collect_steps(redraw: bool, has_input_time: bool) -> Vec<CursorMoveStep> {
    let mut steps = Vec::new();
    for_each_cursor_move_step(redraw, has_input_time, |step| steps.push(step));
    steps
}

#[derive(Default)]
struct PressState {
    app_focus: Vec<bool>,
    el_focus: Vec<bool>,
    presses: usize,
}

fn press_view(_: &PressState, _: &mut Cx<PressState>) -> El {
    el().key("root")
        .size(120.0, 80.0)
        .cursor(Cursor::Pointer)
        .on_window_focus(|s: &mut PressState, f, _| s.el_focus.push(f))
        .on_press(|s: &mut PressState, _: &mut Tx| s.presses += 1)
}

#[test]
fn cursor_moved_applies_cursor_unconditionally_and_notes_input_before_redraw() {
    assert_eq!(
        collect_steps(true, true),
        [CursorMoveStep::ApplyCursor, CursorMoveStep::NoteInput, CursorMoveStep::RequestRedraw],
    );
    assert_eq!(
        collect_steps(true, false),
        [CursorMoveStep::ApplyCursor, CursorMoveStep::RequestRedraw],
    );
    assert_eq!(collect_steps(false, true), [CursorMoveStep::ApplyCursor]);
    assert_eq!(collect_steps(false, false), [CursorMoveStep::ApplyCursor]);
}

#[test]
fn cursor_moved_and_left_sync_cursor_before_requesting_redraw() {
    let src = include_str!("../../../../../../rune-host/src/window/host/events/window/pointer.rs");
    let moved_start = src.find("fn on_cursor_moved_inner(").expect("find on_cursor_moved_inner");
    let left_start = src.find("pub fn on_cursor_left(").expect("find on_cursor_left");
    let cap_start = src.find("pub fn on_capture_lost(").expect("find on_capture_lost");
    let touch_start = src.find("pub fn on_touch(").expect("find on_touch");

    let moved_body = &src[moved_start..left_start];
    assert!(moved_body.contains("for_each_cursor_move_step("));
    assert!(moved_body.contains("apply_cursor_core("));
    assert!(moved_body.contains("self.note_input_now()"));
    assert!(moved_body.contains("l.request_redraw()"));

    let left_body = &src[left_start..cap_start];
    let leave_pos = left_body.find("pointer_leave()").expect("find pointer_leave");
    let shown_guard = left_body.find("if !shown {").expect("find hidden-window guard");
    let apply_pos = left_body.find("apply_cursor_core(").expect("find apply_cursor_core");
    let redraw_pos = left_body.find("request_redraw()").expect("find request_redraw");
    assert!(leave_pos < shown_guard && shown_guard < apply_pos && apply_pos < redraw_pos);

    let cap_body = &src[cap_start..touch_start];
    let cancel_pos = cap_body.find("cancel_pointer()").expect("find cancel_pointer");
    let cap_apply_pos = cap_body.find("apply_cursor_core(").expect("find apply_cursor_core");
    let cap_redraw_pos = cap_body.find("request_redraw()").expect("find request_redraw");
    assert!(cancel_pos < cap_apply_pos && cap_apply_pos < cap_redraw_pos);

    let mod_src = include_str!("../../../../../../rune-host/src/window/host/events/window/mod.rs");
    assert!(mod_src.contains("WindowEvent::CaptureLost => self.on_capture_lost()"));
}

#[test]
fn capture_lost_cancels_active_press_without_firing_on_press_and_restores_cursor() {
    let mut rt = Runtime::new(PressState::default(), press_view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.window_focus(true);
    rt.frame(0.0);

    rt.pointer_move(40.0, 40.0);
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.0);
    assert!(rt.pressing());
    assert!(rt.core().any_button_down());
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // `on_capture_lost` cancels the active pointer rather than synthesizing `pointer_up`, so
    // losing OS capture never fires a false `on_press` at stale coordinates.
    rt.core_mut().cancel_pointer();
    rt.frame(0.0);
    assert!(!rt.pressing());
    assert!(!rt.core().any_button_down());
    assert_eq!(rt.pointer(), None);
    assert_eq!(rt.cursor(), Cursor::Default);
    assert_eq!(rt.state.presses, 0, "capture loss must not fire on_press");

    // A late `pointer_up` arriving after capture loss also does not trigger `on_press`.
    rt.pointer_up(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 0);
}

#[test]
fn repeat_blur_keys_lost_path_cancels_active_pointer_without_refiring_focus() {
    let mut rt = Runtime::new(PressState::default(), press_view, (120.0, 80.0), Env::new(true, 1.0));
    rt.hooks.on_focus = Some(|s, f, _| s.app_focus.push(f));
    rt.frame(0.0);

    rt.window_focus(true);
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert!(!Host::should_deliver_native_focus(rt.window_focused(), false));

    // Unfocused press enters `Host::on_focus_prologue`'s `else` branch on repeat `Focused(false)`.
    rt.pointer_move(40.0, 40.0);
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.0);
    assert!(rt.pressing());
    assert_eq!(rt.cursor(), Cursor::Pointer);

    assert!(clear_unfocused_blur_pointer(rt.core_mut()));
    rt.keys_lost();
    rt.frame(0.0);
    assert!(!rt.pressing());
    assert!(!rt.core().any_button_down());
    assert!(!rt.core().has_active_pointer_interaction());
    assert_eq!(rt.pointer(), None);
    assert_eq!(rt.cursor(), Cursor::Default);
    assert!(!clear_unfocused_blur_pointer(rt.core_mut()), "clean repeat blur is a no-op");

    rt.pointer_up(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 0, "cancelled unfocused press must not fire on_press");
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);

    let keys_src = include_str!("../../../../../../rune-host/src/window/host/events/window/keys.rs");
    let prol_start = keys_src.find("fn on_focus_prologue(").expect("find on_focus_prologue");
    let mod_start = keys_src.find("fn on_modifiers_changed(").expect("find on_modifiers_changed");
    let prol_body = &keys_src[prol_start..mod_start];
    let else_pos = prol_body.find("} else {").expect("find repeat-blur else branch");
    let else_body = &prol_body[else_pos..];
    let clear_pos = else_body.find("clear_unfocused_blur_pointer(").expect("find clear_unfocused_blur_pointer");
    let keys_pos = else_body.find("self.app.keys_lost();").expect("find self.app.keys_lost");
    let apply_pos = else_body.find("apply_cursor_core(").expect("find apply_cursor_core");
    assert!(clear_pos < keys_pos && keys_pos < apply_pos);
}

#[derive(Default)]
struct TitlebarState {
    presses: usize,
    drags: Vec<(Phase, bool)>,
}

fn titlebar_view(_: &TitlebarState, _: &mut Cx<TitlebarState>) -> El {
    row().key("bar").size(400.0, 200.0).window_drag()
        .child(
            el().key("handle")
                .size(100.0, 200.0)
                .cursor(Cursor::Grab)
                .on_drag(|s: &mut TitlebarState, d: &mut Drag, tx: &mut Tx| {
                    s.drags.push((d.phase, d.cancelled()));
                    if d.phase == Phase::Down {
                        tx.drag_window();
                    }
                }),
        )
        .child(
            el().key("btn")
                .size(100.0, 200.0)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut TitlebarState, _: &mut Tx| s.presses += 1),
        )
}

fn touch_chrome_view(_: &(), _: &mut Cx<()>) -> El {
    row().size(300.0, 100.0)
        .child(el().key("bar").size(200.0, 100.0).window_drag())
        .child(el().key("grip").size(100.0, 100.0).window_resize(ResizeEdge::SouthEast))
}

#[test]
fn finish_host_titlebar_drag_cancels_element_capture_while_preserving_bare_double_click_pair() {
    let spec = AppSpec::new("titlebar", (400.0, 200.0), TitlebarState::default, titlebar_view);
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    app.rt.core_mut().frame.set_test_clock(ManualClock::new(60.0));
    app.rt.core_mut().set_system_double_click_interval(0.3);
    app.rt.core_mut().set_defer_titlebar_drag(false);
    app.rt.frame(0.0);

    // 1. Immediate bare-titlebar drag: clears held button and hover without discarding the armed
    //    double-click pair when the OS swallows the intervening release.
    app.rt.core_mut().frame.test_clock_mut().unwrap().seek(1.0);
    app.rt.pointer_move(300.0, 20.0);
    app.rt.pointer_down(300.0, 20.0);
    assert_eq!(app.rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert!(app.rt.core().any_button_down());

    finish_host_titlebar_action(&mut app, TitlebarAction::Drag);
    assert!(!app.rt.core().any_button_down(), "bare titlebar drag must clear held primary button");
    assert_eq!(app.rt.pointer(), None, "bare titlebar drag must clear pointer hover");

    app.rt.core_mut().frame.test_clock_mut().unwrap().seek(1.15);
    app.rt.pointer_move(300.0, 20.0);
    app.rt.pointer_down(300.0, 20.0);
    assert_eq!(
        app.rt.take_titlebar_action(),
        Some(TitlebarAction::DoubleClick),
        "second quick press after bare titlebar drag must still pair for double-click zoom",
    );
    finish_host_titlebar_action(&mut app, TitlebarAction::DoubleClick);
    assert!(app.rt.core().any_button_down(), "DoubleClick must leave pointer state untouched");
    app.rt.pointer_up(300.0, 20.0);

    // 2. Deferred bare-titlebar drag (Linux): preserves the armed pair past the drag threshold.
    app.rt.core_mut().set_defer_titlebar_drag(true);
    app.rt.core_mut().frame.test_clock_mut().unwrap().seek(2.0);
    app.rt.pointer_move(300.0, 20.0);
    app.rt.pointer_down(300.0, 20.0);
    assert_eq!(app.rt.take_titlebar_action(), None);
    app.rt.pointer_move(310.0, 20.0);
    assert_eq!(app.rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    finish_host_titlebar_action(&mut app, TitlebarAction::Drag);
    assert!(!app.rt.core().any_button_down());
    assert_eq!(app.rt.pointer(), None);

    app.rt.core_mut().frame.test_clock_mut().unwrap().seek(2.15);
    app.rt.pointer_move(300.0, 20.0);
    app.rt.pointer_down(300.0, 20.0);
    assert_eq!(app.rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    app.rt.pointer_up(300.0, 20.0);

    // 3. Element capture (on_drag calling Tx::drag_window): cancels outright with cancelled Up.
    app.rt.core_mut().frame.test_clock_mut().unwrap().seek(3.0);
    app.rt.pointer_move(40.0, 20.0);
    app.rt.pointer_down(40.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    assert!(app.rt.core().has_active_pointer_interaction());

    finish_host_titlebar_action(&mut app, TitlebarAction::Drag);
    app.rt.frame(0.0);
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert!(!app.rt.core().any_button_down());
    assert_eq!(app.rt.pointer(), None);
    assert_eq!(app.rt.cursor(), Cursor::Default);
    assert_eq!(app.rt.state.drags, [(Phase::Down, false), (Phase::Up, true)]);
    app.rt.pointer_up(40.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.drags.len(), 2, "late release after cancelled drag must be ignored");

    // 4. Held pressable button cancelled by a drag must not fire a spurious on_press.
    app.rt.pointer_move(140.0, 20.0);
    app.rt.pointer_down(140.0, 20.0);
    assert!(app.rt.core().has_active_pointer_interaction());
    finish_host_titlebar_action(&mut app, TitlebarAction::Drag);
    app.rt.pointer_up(140.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.presses, 0);

    // 5. All six host `run_titlebar_action` call sites gate `finish_host_titlebar_action` on its
    //    `bool` result and never discard it.
    let sites = [
        (
            "pointer.rs",
            include_str!("../../../../../../rune-host/src/window/host/events/window/pointer.rs"),
            3usize,
            "&& l.run_titlebar_action(app.rt_mut(), action)",
            "finish_host_titlebar_action(app, action);",
        ),
        (
            "events/mod.rs",
            include_str!("../../../../../../rune-host/src/window/host/events/mod.rs"),
            1,
            "&& l.run_titlebar_action(self.app.rt_mut(), action)",
            "finish_host_titlebar_action(&mut *self.app, action);",
        ),
        (
            "events/window/mod.rs",
            include_str!("../../../../../../rune-host/src/window/host/events/window/mod.rs"),
            1,
            "&& l.run_titlebar_action(self.app.rt_mut(), action)",
            "finish_host_titlebar_action(&mut *self.app, action);",
        ),
        (
            "stepping.rs",
            include_str!("../../../../../../rune-host/src/window/host/stepping.rs"),
            1,
            "&& w.run_titlebar_action(self.app.rt_mut(), action)",
            "finish_host_titlebar_action(&mut *self.app, action)",
        ),
    ];
    for (name, src, expected, guard, call) in sites {
        assert_eq!(src.matches("run_titlebar_action(").count(), expected, "{name} run_titlebar_action count");
        assert_eq!(src.matches(guard).count(), expected, "{name} gated run_titlebar_action count");
        assert!(
            !src.contains("run_titlebar_action(app.rt_mut(), action);")
                && !src.contains("run_titlebar_action(self.app.rt_mut(), action);"),
            "{name} must not ignore run_titlebar_action return",
        );
        assert_eq!(src.matches(call).count(), expected, "{name} finish_host_titlebar_action count");
    }
}

#[test]
fn touch_window_resize_and_drag_cancel_active_touch_so_mouse_input_is_not_dropped() {
    let spec = AppSpec::new("touch-chrome", (300.0, 100.0), || (), touch_chrome_view);
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    app.rt.frame(0.0);

    let touch_ev = |id: u64, phase: winit::event::TouchPhase, x: f64, y: f64| winit::event::Touch {
        device_id: winit::event::DeviceId::dummy(),
        phase,
        location: winit::dpi::PhysicalPosition::new(x, y),
        force: None,
        id,
    };

    // 1. Touch on a window-resize grip emits the resize edge and leaves `touching()` true until
    //    the host cancels active touches before calling `cancel_pointer()`.
    let resize_start = touch_ev(1, winit::event::TouchPhase::Started, 250.0, 50.0);
    {
        let dyn_app: &mut dyn WindowApp = &mut app;
        dyn_app.touch(&resize_start);
    }
    assert_eq!(app.rt.take_resize_action(), Some(ResizeEdge::SouthEast));
    assert!(app.rt.touching());
    assert!(host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0);

    cancel_os_grab_pointer(&mut app);
    assert!(!app.rt.touching(), "touch resize OS grab must clear active touch state");
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert_eq!(app.rt.pointer(), None);
    assert!(
        !host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0,
        "mouse input must not remain suppressed after a touch resize grab",
    );

    // 2. Touch drag past slop on a bare titlebar emits `TitlebarAction::Drag` and clears cleanly
    //    via `finish_host_titlebar_action`; `DoubleClick` returns `false` and keeps touch intact.
    let drag_down = touch_ev(2, winit::event::TouchPhase::Started, 50.0, 50.0);
    let drag_move = touch_ev(2, winit::event::TouchPhase::Moved, 70.0, 50.0);
    {
        let dyn_app: &mut dyn WindowApp = &mut app;
        dyn_app.touch(&drag_down);
        assert_eq!(dyn_app.rt_mut().take_titlebar_action(), None);
        dyn_app.touch(&drag_move);
    }
    assert_eq!(app.rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    assert!(app.rt.touching());
    assert!(!finish_host_titlebar_action(&mut app, TitlebarAction::DoubleClick));
    assert!(app.rt.touching(), "DoubleClick must leave active touch state untouched");

    assert!(finish_host_titlebar_action(&mut app, TitlebarAction::Drag));
    assert!(!app.rt.touching(), "touch titlebar drag OS grab must clear active touch state");
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert_eq!(app.rt.pointer(), None);
    assert!(
        !host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0,
        "mouse input must not remain suppressed after a touch window-drag grab",
    );

    // 3. Verify `cancel_os_grab_pointer` cancels touches before `cancel_pointer()`, and
    //    `Host::on_touch` gates `finish_host_titlebar_action` on `run_titlebar_action` and
    //    `cancel_os_grab_pointer` on `drag_resize_window` before syncing the OS cursor.
    let ev_src = include_str!("../../../../../../rune-host/src/window/host/events/mod.rs");
    let helper_start = ev_src.find("pub fn cancel_os_grab_pointer(").expect("find cancel_os_grab_pointer");
    let finish_start = ev_src.find("pub fn finish_os_grab(").expect("find finish_os_grab");
    let helper_body = &ev_src[helper_start..finish_start];
    let touch_pos = helper_body.find("rt.cancel_touch(").expect("cancel_touch");
    let ptr_pos = helper_body.find("app.rt_mut().cancel_pointer()").expect("cancel_pointer");
    assert!(touch_pos < ptr_pos);

    let src = include_str!("../../../../../../rune-host/src/window/host/events/window/pointer.rs");
    let touch_start = src.find("pub fn on_touch(").expect("find on_touch");
    let diverted_start = src.find("pub fn on_mouse_diverted(").expect("find on_mouse_diverted");
    let touch_body = &src[touch_start..diverted_start];
    assert!(touch_body.contains("&& l.run_titlebar_action(app.rt_mut(), action)"));
    assert!(touch_body.contains("os_grab = finish_host_titlebar_action(app, action);"));
    assert!(touch_body.contains("&& l.drag_resize_window(edge)"));
    let resize_cancel = touch_body.find("cancel_os_grab_pointer(app);").expect("resize touch cancel");
    let apply_pos = touch_body.find("apply_cursor_core(").expect("apply_cursor_core in on_touch");
    assert!(resize_cancel < apply_pos);
}

#[test]
fn rejected_drag_window_leaves_mouse_and_touch_state_untouched() {
    let win_src = include_str!("../../../../../../rune-host/src/window/surface/win.rs");
    let ta_start = win_src.find("pub fn titlebar_action(").expect("find titlebar_action");
    let rta_start = win_src.find("pub fn run_titlebar_action(").expect("find run_titlebar_action");
    let toggle_start = win_src.find("pub fn toggle_maximized(").expect("find toggle_maximized");
    let ta_body = &win_src[ta_start..rta_start];
    let rta_body = &win_src[rta_start..toggle_start];
    assert!(ta_body.contains("action: crate::runtime::TitlebarAction) -> bool"));
    assert!(ta_body.contains("self.window.drag_window().is_ok()"));
    assert!(!ta_body.contains("drag_window().ok()"));
    assert!(rta_body.contains(") -> bool"));

    // 1. Mouse element drag calling `Tx::drag_window`: when the OS rejects `drag_window()`
    //    (`false`), the active capture remains intact and finishes cleanly as uncancelled `Up`.
    let spec = AppSpec::new("rejected-drag", (400.0, 200.0), TitlebarState::default, titlebar_view);
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    app.rt.core_mut().set_defer_titlebar_drag(false);
    app.rt.frame(0.0);

    app.rt.pointer_move(40.0, 20.0);
    app.rt.pointer_down(40.0, 20.0);
    app.rt.frame(0.0);
    let action = app.rt.take_titlebar_action().expect("drag action");
    let mut started = true;
    app.rt.core_mut().run_titlebar_action_with(action, |_| started = false);
    assert!(!started);
    if started {
        finish_host_titlebar_action(&mut app, action);
    }
    assert!(app.rt.core().has_active_pointer_interaction());
    assert!(app.rt.core().any_button_down());
    assert!(app.rt.pointer().is_some());
    assert_eq!(app.rt.state.drags, [(Phase::Down, false)]);

    app.rt.pointer_up(40.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.drags, [(Phase::Down, false), (Phase::Up, false)]);

    // 2. Touch drag past slop on a bare titlebar: when `drag_window()` returns `false`,
    //    `touching()` stays true until the real `TouchPhase::Ended` arrives.
    app.rt.touch(1, TouchPhase::Started, 300.0, 20.0, 0.0);
    app.rt.touch(1, TouchPhase::Moved, 320.0, 20.0, 0.02);
    let action = app.rt.take_titlebar_action().expect("touch drag action");
    let mut touch_started = true;
    app.rt.core_mut().run_titlebar_action_with(action, |_| touch_started = false);
    assert!(!touch_started);
    if touch_started {
        finish_host_titlebar_action(&mut app, action);
    }
    assert!(app.rt.touching(), "rejected drag_window must leave active touch intact");
    app.rt.touch(1, TouchPhase::Ended, 320.0, 20.0, 0.04);
    assert!(!app.rt.touching());
}

#[test]
fn deferred_tx_drag_and_resize_cancel_active_touch_contacts() {
    #[derive(Default)]
    struct TxGrabState {
        drags: Vec<(Phase, bool)>,
        resizes: Vec<(Phase, bool)>,
    }

    fn view(_: &TxGrabState, _: &mut Cx<TxGrabState>) -> El {
        row().size(300.0, 100.0)
            .child(el().key("drag").size(100.0, 100.0).on_drag(|s: &mut TxGrabState, d: &mut Drag, tx: &mut Tx| {
                s.drags.push((d.phase, d.cancelled()));
                if d.phase == Phase::Down { tx.drag_window(); }
            }))
            .child(
                el().key("resize")
                    .size(100.0, 100.0)
                    .touch_drags_at_once()
                    .on_drag(|s: &mut TxGrabState, d: &mut Drag, tx: &mut Tx| {
                        s.resizes.push((d.phase, d.cancelled()));
                        if d.phase == Phase::Down { tx.drag_resize_window(ResizeEdge::SouthEast); }
                    }),
            )
            .child(el().key("pad").size(100.0, 100.0))
    }

    let spec = AppSpec::new("tx-touch-grab", (300.0, 100.0), TxGrabState::default, view);
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    app.rt.frame(0.0);

    // 1. Deferred `Tx::drag_window()` fired from a touch drag cancels the active touch and
    //    delivers a cancelled `Up` so later mouse input is not suppressed.
    app.rt.touch(1, TouchPhase::Started, 40.0, 40.0, 0.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    assert!(app.rt.touching());
    assert!(finish_host_titlebar_action(&mut app, TitlebarAction::Drag));
    assert!(!app.rt.touching(), "deferred Tx::drag_window must clear active touch state");
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert_eq!(app.rt.pointer(), None);
    assert!(!host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.drags, [(Phase::Down, false), (Phase::Up, true)]);
    app.rt.touch(1, TouchPhase::Ended, 40.0, 40.0, 0.05);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.drags.len(), 2);

    // 2. Deferred `Tx::drag_resize_window()` with a second finger also down cancels every active
    //    touch contact (not only the primary finger).
    app.rt.touch(2, TouchPhase::Started, 140.0, 40.0, 0.1);
    app.rt.frame(0.0);
    assert_eq!(app.rt.core_mut().take_window_resize_drag(), Some(ResizeEdge::SouthEast));
    app.rt.touch(3, TouchPhase::Started, 250.0, 40.0, 0.11);
    assert!(app.rt.touching());
    cancel_os_grab_pointer(&mut app);
    assert!(!app.rt.touching(), "deferred Tx::drag_resize_window must clear all active touches");
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert_eq!(app.rt.pointer(), None);
    assert!(!host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.resizes, [(Phase::Down, false), (Phase::Up, true)]);
    app.rt.touch(2, TouchPhase::Ended, 140.0, 40.0, 0.15);
    app.rt.touch(3, TouchPhase::Ended, 250.0, 40.0, 0.16);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.resizes.len(), 2);

    // 3. Verify `events/mod.rs`, `events/window/mod.rs`, and `stepping.rs` all invoke
    //    `cancel_os_grab_pointer` / `finish_os_grab` on deferred `Tx` resize grabs.
    for (name, src) in [("events/mod.rs", include_str!("../../../../../../rune-host/src/window/host/events/mod.rs")), ("events/window/mod.rs", include_str!("../../../../../../rune-host/src/window/host/events/window/mod.rs"))] {
        let pos = src.find("take_window_resize_drag()").expect(name);
        let tail = &src[pos..pos + 200];
        assert!(tail.contains("l.drag_resize_window(edge)"), "{name} gates resize drag");
        assert!(tail.contains("cancel_os_grab_pointer(&mut *self.app);"), "{name} cancels touch + pointer");
    }
    let step_src = include_str!("../../../../../../rune-host/src/window/host/stepping.rs");
    let frame_req = step_src.find("fn take_frame_request(").expect("find take_frame_request");
    let resize_pos = step_src[frame_req..].find("request.resize_drag").expect("find request.resize_drag") + frame_req;
    let resize_tail = &step_src[resize_pos..resize_pos + 220];
    assert!(resize_tail.contains("w.drag_resize_window(edge)"));
    assert!(resize_tail.contains("super::events::finish_os_grab(&mut *self.app, w);"));
}

#[test]
fn lifecycle_long_press_window_menu_cancels_touch_and_pointer_state() {
    let spec = AppSpec::new("long-press-menu", (300.0, 100.0), || (), touch_chrome_view);
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    app.rt.core_mut().frame.set_test_clock(ManualClock::new(60.0));
    app.rt.core_mut().set_window_menu_trigger(WindowMenuTrigger::OnPress);
    app.rt.frame(0.0);

    app.rt.touch(1, TouchPhase::Started, 50.0, 20.0, 0.0);
    assert_eq!(app.rt.core_mut().take_window_menu(), None);
    assert!(app.rt.touching());

    app.rt.core_mut().frame.test_clock_mut().unwrap().seek(0.55);
    app.rt.frame(0.55);
    assert_eq!(app.rt.core_mut().take_window_menu(), Some(WindowMenu::Pointer));
    assert!(app.rt.touching(), "long-press menu fires while finger is still down");
    assert!(host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0);

    cancel_os_grab_pointer(&mut app);
    assert!(!app.rt.touching(), "opening window menu from long press must clear active touch");
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert_eq!(app.rt.pointer(), None);
    assert!(!host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0);

    app.rt.touch(1, TouchPhase::Moved, 80.0, 20.0, 0.6);
    app.rt.touch(1, TouchPhase::Ended, 80.0, 20.0, 0.65);
    assert_eq!(app.rt.take_titlebar_action(), None);
    assert!(!app.rt.touching());

    let life_src = include_str!("../../../../../../rune-host/src/window/host/lifecycle.rs");
    let menu_start = life_src.find("take_window_menu()").expect("find take_window_menu in lifecycle.rs");
    let menu_tail = &life_src[menu_start..menu_start + 420];
    assert!(menu_tail.contains("self.life.shown()"));
    let open_pos = menu_tail.find("chrome::window_menu(&w.window, menu, at);").expect("find chrome::window_menu");
    let finish_pos = menu_tail.find("super::events::finish_os_grab(&mut *self.app, w);").expect("find finish_os_grab");
    assert!(open_pos < finish_pos);

    let ev_src = include_str!("../../../../../../rune-host/src/window/host/events/mod.rs");
    let fg_start = ev_src.find("pub fn finish_os_grab(").expect("find finish_os_grab");
    let fg_end = ev_src.find("pub fn finish_host_titlebar_action(").expect("find finish_host_titlebar_action");
    let fg_body = &ev_src[fg_start..fg_end];
    let c_pos = fg_body.find("cancel_os_grab_pointer(app);").expect("cancel in finish_os_grab");
    let a_pos = fg_body.find("apply_cursor_core(").expect("cursor sync in finish_os_grab");
    assert!(c_pos < a_pos);
}

#[test]
fn mouse_button_release_and_autoscroll_sync_cursor_before_redraw_under_batched_dispatch() {
    #[derive(Default)]
    struct CursorState {
        clicks: usize,
    }

    fn view(_: &CursorState, _: &mut Cx<CursorState>) -> El {
        col().size(200.0, 200.0)
            .child(
                row().size(200.0, 40.0)
                    .child(
                        el().key("btn")
                            .size(80.0, 40.0)
                            .cursor(Cursor::Pointer)
                            .on_press(|s: &mut CursorState, _: &mut Tx| s.clicks += 1),
                    )
                    .child(el().key("plain").size(120.0, 40.0).window_drag()),
            )
            .child(
                col().key("vp")
                    .size(200.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(600.0)),
            )
    }

    // Immediate pointer dispatch already calls `sync_platform_core` only when the window is shown;
    // batched dispatch, off-plane events, no-op immediate turns, and hidden windows still sync.
    assert!(should_sync_cursor_after_mouse_button(false, true));
    assert!(should_sync_cursor_after_mouse_button(false, false));
    assert!(should_sync_cursor_after_mouse_button(true, false));
    assert!(!should_sync_cursor_after_mouse_button(true, true));

    let mut rt = Runtime::new(CursorState::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_autoscroll_enabled(true);
    rt.core_mut().set_window_menu_trigger(WindowMenuTrigger::OnPress);
    rt.frame(0.0);

    // 1. Releasing a held button dragged onto a plain region changes `rt.cursor()` immediately
    //    before the deferred redraw runs.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(140.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Pointer, "held press keeps origin cursor while dragged");
    rt.pointer_up(140.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Default, "release restores cursor before next frame");

    // 2. Starting and dismissing middle-click autoscroll updates `rt.cursor()` before a redraw.
    rt.pointer_move(100.0, 100.0);
    assert_eq!(rt.cursor(), Cursor::Default);
    rt.button_down(100.0, 100.0, PointerButton::Middle);
    assert!(rt.core().autoscroll_active());
    assert!(matches!(rt.cursor(), Cursor::Image(_)), "autoscroll sets pan cursor before next frame");
    rt.button_up(100.0, 100.0, PointerButton::Middle);
    assert!(rt.core().autoscroll_active());
    rt.pointer_down(100.0, 100.0);
    assert!(!rt.core().autoscroll_active());
    assert_eq!(rt.cursor(), Cursor::Default, "dismissing autoscroll restores cursor before next frame");
    rt.pointer_up(100.0, 100.0);

    // 3. Opening the system window menu on secondary press (Wayland `OnPress`) cancels the held
    //    secondary button and hover immediately.
    rt.pointer_move(140.0, 20.0);
    rt.secondary_down(140.0, 20.0);
    assert_eq!(rt.core_mut().take_window_menu(), Some(WindowMenu::Pointer));
    assert!(rt.core().any_button_down());
    rt.core_mut().cancel_pointer();
    assert!(!rt.core().any_button_down());
    assert_eq!(rt.pointer(), None);

    // 4. Verify `Host::dispatch_mouse_button` gates resize cancel, cancels on `window_menu`, and
    //    calls `apply_cursor_core` via `should_sync_cursor_after_mouse_button` before redraw.
    let src = include_str!("../../../../../../rune-host/src/window/host/events/window/pointer.rs");
    let btn_start = src.find("fn dispatch_mouse_button(").expect("find dispatch_mouse_button");
    let target_start = src.find("enum ButtonTarget").expect("find ButtonTarget");
    let btn_body = &src[btn_start..target_start];
    assert!(btn_body.contains("l.drag_resize_window(edge)"));
    assert!(!btn_body.contains("let _ = l.drag_resize_window(edge);"));
    let menu_pos = btn_body.find("chrome::window_menu(").expect("find chrome::window_menu");
    let menu_cancel_rel = btn_body[menu_pos..].find("rt.cancel_pointer();").expect("cancel_pointer after window_menu");
    let imm_pos = btn_body.find("self.dispatch_immediate_pointer(event_loop)").expect("dispatch_immediate_pointer");
    let gate_pos = btn_body.find("should_sync_cursor_after_mouse_button(").expect("cursor sync gate");
    let apply_pos = btn_body.find("apply_cursor_core(").expect("apply_cursor_core in dispatch_mouse_button");
    let redraw_pos = btn_body.find("l.request_redraw()").expect("request_redraw in dispatch_mouse_button");
    assert!(menu_pos + menu_cancel_rel < imm_pos);
    assert!(imm_pos < gate_pos && gate_pos < apply_pos && apply_pos < redraw_pos);
}

#[test]
fn wayland_button_target_recovers_stationary_press_after_blur_without_reviving_release_hover() {
    let spec = AppSpec::new("wl-blur-press", (120.0, 80.0), PressState::default, press_view);
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    app.rt.frame(0.0);
    app.rt.window_focus(true);
    app.rt.frame(0.0);

    // Hover the button, then lose keyboard focus while the pointer stays stationary.
    app.rt.pointer_move(40.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.pointer(), Some((40.0, 20.0)));
    app.rt.window_focus(false);
    app.rt.frame(0.0);
    assert_eq!(app.rt.pointer(), None);
    // `pointer_left()` only tracks leaving while a press holds capture.
    assert!(!app.rt.core().pointer_left());

    // 1. Orphaned Wayland release after blur returns ReleaseOffPlane without sampling or moving.
    let mut sampled = 0usize;
    let release = resolve_button_target(&mut app, None, true, false, || {
        sampled += 1;
        Some((40.0, 20.0))
    });
    assert_eq!(release, ButtonTarget::ReleaseOffPlane);
    assert_eq!(sampled, 0, "Wayland release with cleared pointer must not sample");
    assert_eq!(app.rt.pointer(), None, "Wayland release after blur must not revive hover");
    assert_eq!(app.rt.state.presses, 0);

    // 2. Stationary Wayland press after blur samples entered position, scales by zoom, and lands.
    assert!(app.rt.core_mut().host.set_zoom(2.0).is_some());
    assert_eq!(app.rt.core().zoom(), 2.0);
    let press = resolve_button_target(&mut app, None, true, true, || {
        sampled += 1;
        Some((80.0, 40.0))
    });
    assert_eq!(press, ButtonTarget::At(40.0, 20.0));
    assert_eq!(sampled, 1);
    assert_eq!(app.rt.pointer(), Some((40.0, 20.0)), "press must restore hover before pointer_down");
    app.rt.pointer_down(40.0, 20.0);
    app.rt.frame(0.0);
    assert!(app.rt.pressing());

    // 3. Subsequent stationary release uses the live runtime pointer and completes the click.
    let up = resolve_button_target(&mut app, None, true, false, || {
        sampled += 1;
        None
    });
    assert_eq!(up, ButtonTarget::At(40.0, 20.0));
    assert_eq!(sampled, 1, "live runtime pointer skips fallback sampling on release");
    app.rt.pointer_up(40.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.presses, 1);

    // 4. Wayland press with no entered pointer or non-finite coordinates stays OffPlane.
    let _ = app.rt.core_mut().host.set_zoom(1.0);
    assert_eq!(app.rt.core().zoom(), 1.0);
    app.rt.pointer_leave();
    assert_eq!(resolve_button_target(&mut app, None, true, true, || None), ButtonTarget::OffPlane);
    assert_eq!(
        resolve_button_target(&mut app, None, true, true, || Some((f32::NAN, 10.0))),
        ButtonTarget::OffPlane,
    );
    assert_eq!(app.rt.pointer(), None);

    // 5. Pointer-map surface: press after blur recovers mapped point; off-plane stays OffPlane;
    //    release stays ReleaseOffPlane without sampling.
    app.rt.set_pointer_map(|_, (x, y)| (x < 100.0).then_some((x * 0.5, y * 0.5)));
    assert!(!app.rt.core().pointer_left());
    let mapped_rel = resolve_button_target(&mut app, None, true, false, || {
        panic!("release on pointer-map after pointer_left must not sample");
    });
    assert_eq!(mapped_rel, ButtonTarget::ReleaseOffPlane);
    assert_eq!(
        resolve_button_target(&mut app, None, true, true, || Some((110.0, 20.0))),
        ButtonTarget::OffPlane,
    );
    assert_eq!(app.rt.pointer(), None);
    assert_eq!(
        resolve_button_target(&mut app, None, true, true, || Some((60.0, 30.0))),
        ButtonTarget::At(30.0, 15.0),
    );
    assert_eq!(app.rt.pointer(), Some((30.0, 15.0)));

    // 6. Non-Wayland fallback keeps sampling on release when no pointer map is installed.
    app.rt.clear_pointer_map();
    app.rt.pointer_leave();
    assert_eq!(
        resolve_button_target(&mut app, None, false, false, || Some((10.0, 12.0))),
        ButtonTarget::At(10.0, 12.0),
    );
    assert_eq!(app.rt.pointer(), Some((10.0, 12.0)));

    // 7. Verify `drop_pointer.rs` checks `is_wayland()` before `Self::new()` / X11 connect.
    let dp_src = include_str!("../../../../../../rune-host/src/input/drop_pointer.rs");
    let once_start = dp_src.find("pub fn sample_window_once(").expect("find sample_window_once");
    let once_end =
        dp_src[once_start..].find("Self::new().sample_window(window)").expect("find Self::new");
    assert!(dp_src[once_start..once_start + once_end].contains("wayland_pointer_position(window)"));
    assert!(dp_src.contains("window.is_wayland().then("));
}
