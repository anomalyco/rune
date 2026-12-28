use std::sync::Arc;

use crate::window::DriverBridge;
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::{App, AppSpec, Cursor, Cx, Drag, El, Phase, col, el};

use super::keys::{SameAppBlurAction, SameAppBlurState, should_keep_same_app_blur_pointer};

#[derive(Default)]
struct BlurState {
    hovered: bool,
    presses: u32,
    drags: Vec<(Phase, bool)>,
    app_focus: Vec<bool>,
    el_focus: Vec<bool>,
}

fn blur_view(_: &BlurState, _: &mut Cx<BlurState>) -> El {
    col()
        .size(400.0, 300.0)
        .on_window_focus(|s: &mut BlurState, focused, _| s.el_focus.push(focused))
        .child(
            el().key("row")
                .size(200.0, 40.0)
                .cursor(Cursor::Pointer)
                .on_hover_change(|s: &mut BlurState, on, _| s.hovered = on)
                .on_press(|s: &mut BlurState| s.presses += 1),
        )
        .child(
            el().key("grip")
                .size(200.0, 40.0)
                .on_drag(|s: &mut BlurState, d: &mut Drag, _| {
                    s.drags.push((d.phase, d.cancelled()));
                }),
        )
}

fn focused_app() -> TypedWindowApp<BlurState> {
    let spec = AppSpec::new("same-app-blur", (400.0, 300.0), BlurState::default, blur_view);
    let mut app = TypedWindowApp::from_app(
        App::new(spec).on_focus(|s, focused, _| s.app_focus.push(focused)),
        Arc::new(|| {}),
    );
    app.rt.window_focus(true);
    app.rt.frame(0.0);
    app.rt.pointer_move(50.0, 20.0);
    app.rt.frame(0.0);
    assert!(app.rt.state.hovered);
    assert_eq!(app.rt.cursor(), Cursor::Pointer);
    app
}

#[test]
fn window_focus_keep_pointer_preserves_hover_and_delivers_focus_loss() {
    let mut app = focused_app();

    (&mut app as &mut dyn WindowApp).window_focus_keep_pointer(false);
    app.rt.frame(0.0);
    assert!(!app.rt.window_focused());
    assert!(app.rt.state.hovered, "stationary pointer stays hovered on same-app blur");
    assert_eq!(app.rt.cursor(), Cursor::Pointer);
    assert_eq!(app.rt.state.app_focus, [true, false]);
    assert_eq!(app.rt.state.el_focus, [true, false]);

    // A real pointer leave still clears hover while unfocused.
    app.rt.pointer_leave();
    app.rt.frame(0.0);
    assert!(!app.rt.state.hovered);

    // Ordinary cross-app blur still clears hover immediately.
    app.rt.window_focus(true);
    app.rt.pointer_move(50.0, 20.0);
    app.rt.frame(0.0);
    assert!(app.rt.state.hovered);
    app.rt.window_focus(false);
    app.rt.frame(0.0);
    assert!(!app.rt.state.hovered);
}

#[test]
fn window_focus_keep_pointer_lets_started_press_and_drag_finish_until_deactivation() {
    let mut app = focused_app();

    // 1. A press started before a same-app blur completes on mouse-up.
    app.rt.pointer_down(50.0, 20.0);
    app.rt.frame(0.0);
    (&mut app as &mut dyn WindowApp).window_focus_keep_pointer(false);
    app.rt.frame(0.0);
    assert!(app.rt.pressing());
    app.rt.pointer_up(50.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.presses, 1);
    assert!(app.rt.state.hovered);
    assert!(!app.rt.core().any_button_down());

    // 2. If the app deactivates later while a kept press is in flight, `finish_blur_pointer`
    //    cancels the press and clears hover without re-firing focus callbacks.
    app.rt.window_focus(true);
    app.rt.frame(0.0);
    app.rt.pointer_down(50.0, 20.0);
    app.rt.frame(0.0);
    (&mut app as &mut dyn WindowApp).window_focus_keep_pointer(false);
    app.rt.core_mut().finish_blur_pointer();
    app.rt.frame(0.0);
    assert!(!app.rt.pressing());
    assert!(!app.rt.core().any_button_down());
    assert!(!app.rt.state.hovered);
    assert_eq!(app.rt.pointer(), None);
    app.rt.pointer_up(50.0, 20.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.presses, 1);
    assert_eq!(app.rt.state.app_focus, [true, false, true, false]);

    // 3. A drag started before a same-app blur completes cleanly, while `finish_blur_pointer`
    //    delivers a cancelled `Phase::Up`.
    app.rt.window_focus(true);
    app.rt.pointer_move(50.0, 60.0);
    app.rt.pointer_down(50.0, 60.0);
    app.rt.pointer_move(90.0, 60.0);
    app.rt.frame(0.0);
    (&mut app as &mut dyn WindowApp).window_focus_keep_pointer(false);
    app.rt.pointer_up(90.0, 60.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.drags.last().copied(), Some((Phase::Up, false)));

    app.rt.state.drags.clear();
    app.rt.window_focus(true);
    app.rt.pointer_move(50.0, 60.0);
    app.rt.pointer_down(50.0, 60.0);
    app.rt.pointer_move(90.0, 60.0);
    app.rt.frame(0.0);
    (&mut app as &mut dyn WindowApp).window_focus_keep_pointer(false);
    app.rt.core_mut().finish_blur_pointer();
    app.rt.frame(0.0);
    assert_eq!(app.rt.state.drags.last().copied(), Some((Phase::Up, true)));
}

#[test]
fn same_app_blur_state_machine_transitions() {
    assert!(should_keep_same_app_blur_pointer(true, true, false));
    assert!(!should_keep_same_app_blur_pointer(false, true, false));
    assert!(!should_keep_same_app_blur_pointer(true, false, false));
    assert!(!should_keep_same_app_blur_pointer(true, true, true));

    let mut st = SameAppBlurState::default();
    assert!(!st.is_kept());
    assert_eq!(st.on_blur(false, 1), SameAppBlurAction::None);
    assert_eq!(st.reconcile(false, true, false, true, 1), SameAppBlurAction::None);

    // Same-app blur stays kept until deactivation.
    assert_eq!(st.on_blur(true, 1), SameAppBlurAction::None);
    assert!(st.is_kept());
    assert_eq!(st.reconcile(false, true, true, false, 1), SameAppBlurAction::None);
    assert!(st.is_kept());

    // Deactivation cancels once and returns to Idle.
    assert_eq!(st.reconcile(false, true, true, true, 2), SameAppBlurAction::CancelPointer);
    assert!(!st.is_kept());
    assert_eq!(st.reconcile(false, true, false, true, 2), SameAppBlurAction::None);

    // Fast deactivate + reactivate before reconcile still cancels via generation mismatch.
    assert_eq!(st.on_blur(true, 2), SameAppBlurAction::None);
    assert_eq!(st.reconcile(false, true, true, false, 3), SameAppBlurAction::CancelPointer);
    assert!(!st.is_kept());

    // Becoming ineligible (hidden/minimized/file dialog) cancels.
    assert_eq!(st.on_blur(true, 3), SameAppBlurAction::None);
    assert_eq!(st.reconcile(false, false, true, false, 3), SameAppBlurAction::CancelPointer);

    // Regaining focus clears without cancelling.
    assert_eq!(st.on_blur(true, 3), SameAppBlurAction::None);
    assert_eq!(st.reconcile(true, true, true, false, 3), SameAppBlurAction::None);
    assert!(!st.is_kept());

    // Repeat blur while kept when app is no longer active requests cancellation.
    assert_eq!(st.on_blur(true, 3), SameAppBlurAction::None);
    assert_eq!(st.on_blur(false, 4), SameAppBlurAction::CancelPointer);
    assert!(!st.is_kept());

    // Explicit focus gain clears kept state.
    assert_eq!(st.on_blur(true, 4), SameAppBlurAction::None);
    st.on_focus_gained();
    assert!(!st.is_kept());
}

#[test]
fn macos_host_focus_wires_same_app_blur() {
    let keys_src = include_str!("../../../../../../rune-host/src/window/host/events/window/keys.rs");
    let prol_start = keys_src.find("fn on_focus_prologue(").expect("find on_focus_prologue");
    let mod_start = keys_src.find("fn on_modifiers_changed(").expect("find on_modifiers_changed");
    let prol_body = &keys_src[prol_start..mod_start];
    assert!(prol_body.contains("self.app.window_focus_keep_pointer("));
    assert!(prol_body.contains("w.native.same_app_blur.on_blur("));
    assert!(prol_body.contains("self.app.rt_mut().finish_blur_pointer()"));

    let turn_src = include_str!("../../../../../../rune-host/src/window/host/any_host/turn.rs");
    assert!(turn_src.contains("self.reconcile_macos_same_app_blur();"));
}
