use std::sync::Arc;

use crate::input::host_events;
use crate::runtime::{TitlebarAction, WindowMenu, WindowMenuTrigger};
use crate::window::DriverBridge;
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::window::host::events::finish_host_titlebar_action;
use crate::{
    App, AppSpec, Cursor, Cx, Drag, El, Env, ManualClock, Phase, PointerButton, ResizeEdge,
    Runtime, ScrollSpec, Tx, col, el, row,
};

use super::Host;
use super::keys::clear_unfocused_blur_pointer;
use super::pointer::{
    CursorMoveStep, cancel_touch_for_os_grab, for_each_cursor_move_step,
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
    let src = include_str!("pointer.rs");
    let moved_start = src.find("fn on_cursor_moved_inner(").expect("find on_cursor_moved_inner");
    let left_start = src.find("pub(super) fn on_cursor_left(").expect("find on_cursor_left");
    let cap_start = src.find("pub(super) fn on_capture_lost(").expect("find on_capture_lost");
    let touch_start = src.find("pub(super) fn on_touch(").expect("find on_touch");

    let moved_body = &src[moved_start..left_start];
    assert!(moved_body.contains("for_each_cursor_move_step("));
    assert!(moved_body.contains("apply_cursor_core("));
    assert!(moved_body.contains("self.note_input_now()"));
    assert!(moved_body.contains("l.request_redraw()"));

    let left_body = &src[left_start..cap_start];
    let leave_pos = left_body.find("pointer_leave()").expect("find pointer_leave");
    let apply_pos = left_body.find("apply_cursor_core(").expect("find apply_cursor_core");
    let redraw_pos = left_body.find("request_redraw()").expect("find request_redraw");
    assert!(leave_pos < apply_pos && apply_pos < redraw_pos);

    let cap_body = &src[cap_start..touch_start];
    let cancel_pos = cap_body.find("cancel_pointer()").expect("find cancel_pointer");
    let cap_apply_pos = cap_body.find("apply_cursor_core(").expect("find apply_cursor_core");
    let cap_redraw_pos = cap_body.find("request_redraw()").expect("find request_redraw");
    assert!(cancel_pos < cap_apply_pos && cap_apply_pos < cap_redraw_pos);

    let mod_src = include_str!("mod.rs");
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

    let keys_src = include_str!("keys.rs");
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

    // 5. All six host `run_titlebar_action` call sites invoke `finish_host_titlebar_action`.
    let sites = [
        ("pointer.rs", include_str!("pointer.rs"), 3usize, "finish_host_titlebar_action(app, action);"),
        ("events/mod.rs", include_str!("../mod.rs"), 1, "finish_host_titlebar_action(&mut *self.app, action);"),
        ("events/window/mod.rs", include_str!("mod.rs"), 1, "finish_host_titlebar_action(&mut *self.app, action);"),
        ("stepping.rs", include_str!("../../stepping.rs"), 1, "finish_host_titlebar_action(&mut *self.app, action);"),
    ];
    for (name, src, expected, call) in sites {
        assert_eq!(src.matches("run_titlebar_action(").count(), expected, "{name} run_titlebar_action count");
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
    //    the host cancels the touch before calling `cancel_pointer()`.
    let resize_start = touch_ev(1, winit::event::TouchPhase::Started, 250.0, 50.0);
    {
        let dyn_app: &mut dyn WindowApp = &mut app;
        dyn_app.touch(&resize_start);
    }
    assert_eq!(app.rt.take_resize_action(), Some(ResizeEdge::SouthEast));
    assert!(app.rt.touching());
    assert!(host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0);

    cancel_touch_for_os_grab(&mut app, resize_start);
    assert!(!app.rt.touching(), "touch resize OS grab must clear active touch state");
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert_eq!(app.rt.pointer(), None);
    assert!(
        !host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0,
        "mouse input must not remain suppressed after a touch resize grab",
    );

    // 2. Touch drag past slop on a bare titlebar emits `TitlebarAction::Drag` and clears cleanly.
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

    cancel_touch_for_os_grab(&mut app, drag_move);
    assert!(!app.rt.touching(), "touch titlebar drag OS grab must clear active touch state");
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.core().has_active_pointer_interaction());
    assert_eq!(app.rt.pointer(), None);
    assert!(
        !host_events::drop_touch_promoted_mouse(app.rt.core_mut(), true).0,
        "mouse input must not remain suppressed after a touch window-drag grab",
    );

    // 3. Verify `cancel_touch_for_os_grab` cancels the touch before `cancel_pointer()`, and
    //    `Host::on_touch` invokes it for both `TitlebarAction::Drag` and `drag_resize_window`
    //    before syncing the OS cursor.
    let src = include_str!("pointer.rs");
    let helper_start = src.find("fn cancel_touch_for_os_grab(").expect("find cancel_touch_for_os_grab");
    let drain_start = src.find("fn drain_wayland_serial(").expect("find drain_wayland_serial");
    let helper_body = &src[helper_start..drain_start];
    let phase_pos = helper_body.find("TouchPhase::Cancelled").expect("set Cancelled phase");
    let dispatch_pos = helper_body.find("app.touch(&cancel)").expect("dispatch cancelled touch");
    let cancel_pos = helper_body.find("app.rt_mut().cancel_pointer()").expect("cancel_pointer");
    assert!(phase_pos < dispatch_pos && dispatch_pos < cancel_pos);

    let touch_start = src.find("pub(super) fn on_touch(").expect("find on_touch");
    let diverted_start = src.find("pub(super) fn on_mouse_diverted(").expect("find on_mouse_diverted");
    let touch_body = &src[touch_start..diverted_start];
    assert!(touch_body.contains("action == crate::runtime::TitlebarAction::Drag"));
    assert!(touch_body.contains("l.drag_resize_window(edge)"));
    assert_eq!(touch_body.matches("cancel_touch_for_os_grab(app, touch)").count(), 2);
    let last_cancel = touch_body.rfind("cancel_touch_for_os_grab(").expect("last touch cancel");
    let apply_pos = touch_body.find("apply_cursor_core(").expect("apply_cursor_core in on_touch");
    assert!(last_cancel < apply_pos);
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
    let src = include_str!("pointer.rs");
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
