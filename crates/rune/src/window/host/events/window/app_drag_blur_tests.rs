use std::sync::Arc;

use crate::app_drag::{PayloadDragOutcome, PayloadHoverPhase, reset_global_for_test};
use crate::window::DriverBridge;
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::{App, AppSpec, Cx, El, Env, ManualClock, TouchPhase, Tx, col, el};

use super::keys::{clear_unfocused_blur_pointer, clear_unfocused_blur_pointer_keep_app_drag};

struct DragGuard;

impl DragGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Card(u32);

#[derive(Default)]
struct DragBlurState {
    app_focus: Vec<bool>,
    el_focus: Vec<bool>,
    hovers: Vec<PayloadHoverPhase>,
    drops: Vec<u32>,
    ends: Vec<PayloadDragOutcome>,
    cancel_in_on_focus: bool,
}

fn drag_blur_view(_: &DragBlurState, _: &mut Cx<DragBlurState>) -> El {
    col()
        .w_full()
        .h_full()
        .on_window_focus(|s: &mut DragBlurState, focused, _| s.el_focus.push(focused))
        .child(
            el().key("source")
                .absolute(10.0, 10.0)
                .size(80.0, 40.0)
                .drag_threshold(5.0)
                .drag_payload(Card(7))
                .on_payload_drag_end(|s: &mut DragBlurState, outcome, _| s.ends.push(outcome)),
        )
        .child(
            el().key("target")
                .absolute(150.0, 10.0)
                .size(120.0, 120.0)
                .on_payload_hover(|s: &mut DragBlurState, h, _| s.hovers.push(h.phase()))
                .on_payload_drop_as::<DragBlurState, Card>(|s, card, _, _| s.drops.push(card.0)),
        )
}

fn make_app() -> TypedWindowApp<DragBlurState> {
    let spec = AppSpec::new("drag-blur", (320.0, 200.0), DragBlurState::default, drag_blur_view);
    let mut app = TypedWindowApp::from_app(
        App::new(spec).on_focus(|s: &mut DragBlurState, focused, tx: &mut Tx| {
            s.app_focus.push(focused);
            if !focused && s.cancel_in_on_focus {
                tx.cancel_pointer();
            }
        }),
        Arc::new(|| {}),
    );
    app.rt.core_mut().frame.set_test_clock(ManualClock::new(10.0));
    app.rt.frame(0.0);
    app
}

#[test]
fn window_focus_keep_app_drag_preserves_mouse_drag_hover_and_drop_across_blur() {
    let _g = DragGuard::acquire();
    let mut app = make_app();

    // 1. Focus, start mouse payload drag, hover drop target.
    app.rt.window_focus(true);
    app.rt.frame(0.0);
    app.rt.pointer_move(30.0, 25.0);
    app.rt.pointer_down(30.0, 25.0);
    app.rt.pointer_move(60.0, 25.0);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    assert!(app.rt.is_app_dragging());

    app.rt.pointer_move(180.0, 50.0);
    app.rt.frame(1.0 / 60.0);
    assert_eq!(app.rt.app_drag_hovered().as_deref(), Some("target"));
    assert_eq!(app.rt.state.hovers, [PayloadHoverPhase::Enter]);

    // 2. Wayland compositor DnD grab sends `wl_keyboard.leave` -> `window_focus_keep_app_drag(false)`.
    //    Keyboard focus drops and focus callbacks run, while the active drag and its hover survive.
    (&mut app as &mut dyn WindowApp).window_focus_keep_app_drag(false);
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.window_focused());
    assert_eq!(app.rt.state.app_focus, [true, false]);
    assert_eq!(app.rt.state.el_focus, [true, false]);
    assert!(app.rt.core().owns_active_app_drag());
    assert!(app.rt.is_app_dragging());
    assert!(app.rt.core().any_button_down(), "primary button stays held during drag");
    assert_eq!(app.rt.app_drag_hovered().as_deref(), Some("target"));
    assert!(app.rt.state.ends.is_empty());

    // 3. Repeat unfocused blur also preserves the active drag without re-firing focus callbacks.
    assert!(clear_unfocused_blur_pointer_keep_app_drag(app.rt.core_mut()));
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    assert_eq!(app.rt.app_drag_hovered().as_deref(), Some("target"));
    assert_eq!(app.rt.state.app_focus, [true, false]);
    assert!(app.rt.state.ends.is_empty());

    // 4. Subsequent Wayland `wl_data_device.drop` (`pointer_up`) delivers the drop cleanly.
    app.rt.pointer_up(185.0, 55.0);
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.is_app_dragging());
    assert!(!app.rt.core().any_button_down());
    assert_eq!(app.rt.app_drag_hovered(), None);
    assert_eq!(app.rt.state.drops, [7]);
    assert_eq!(app.rt.state.ends, [PayloadDragOutcome::Dropped]);
    assert_eq!(app.rt.state.hovers, [PayloadHoverPhase::Enter, PayloadHoverPhase::Leave]);

    // 5. Default behavior must not move: ordinary `window_focus(false)` (non-Wayland or no
    //    active Wayland `wl_data_source`) still cancels the active drag cleanly.
    app.rt.state.drops.clear();
    app.rt.state.ends.clear();
    app.rt.state.hovers.clear();
    app.rt.window_focus(true);
    app.rt.frame(0.0);
    app.rt.pointer_move(30.0, 25.0);
    app.rt.pointer_down(30.0, 25.0);
    app.rt.pointer_move(180.0, 50.0);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    assert_eq!(app.rt.app_drag_hovered().as_deref(), Some("target"));

    app.rt.window_focus(false);
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.is_app_dragging());
    assert!(!app.rt.core().any_button_down());
    assert_eq!(app.rt.app_drag_hovered(), None);
    assert_eq!(app.rt.state.ends, [PayloadDragOutcome::Cancelled]);
    assert_eq!(app.rt.state.hovers, [PayloadHoverPhase::Enter, PayloadHoverPhase::Leave]);

    // 6. Ordinary repeat blur (`clear_unfocused_blur_pointer`) also still cancels an unfocused drag.
    app.rt.state.ends.clear();
    app.rt.pointer_move(30.0, 25.0);
    app.rt.pointer_down(30.0, 25.0);
    app.rt.pointer_move(60.0, 25.0);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    assert!(clear_unfocused_blur_pointer(app.rt.core_mut()));
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.is_app_dragging());
    assert_eq!(app.rt.state.ends, [PayloadDragOutcome::Cancelled]);

    // 7. If `App::on_focus(false)` explicitly calls `tx.cancel_pointer()`,
    //    `window_focus_keep_app_drag(false)` respects that cancellation.
    app.rt.state.ends.clear();
    app.rt.state.cancel_in_on_focus = true;
    app.rt.window_focus(true);
    app.rt.frame(0.0);
    app.rt.pointer_move(30.0, 25.0);
    app.rt.pointer_down(30.0, 25.0);
    app.rt.pointer_move(60.0, 25.0);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    (&mut app as &mut dyn WindowApp).window_focus_keep_app_drag(false);
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.is_app_dragging());
    assert_eq!(app.rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn cancel_pointer_keep_app_drag_preserves_touch_lifted_drag_and_clears_touch_state() {
    let _g = DragGuard::acquire();
    let mut rt = crate::Runtime::new(
        DragBlurState::default(),
        drag_blur_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.window_focus(true);
    rt.frame(0.0);

    // Long-press lifts touch payload drag and hovers target.
    rt.touch(1, TouchPhase::Started, 30.0, 25.0, 0.0);
    rt.frame(0.55);
    assert!(rt.core().owns_active_app_drag());
    assert!(rt.touching());
    rt.touch(1, TouchPhase::Moved, 180.0, 50.0, 0.60);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("target"));

    // Wayland `wl_touch.cancel` (and `wl_keyboard.leave`) on `wl_data_device.start_drag`:
    // clears touch contacts and touch button bit while keeping the active drag and hover intact.
    rt.core_mut().cancel_pointer_keep_app_drag();
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching(), "touch contact must reset to idle after wl_touch.cancel");
    assert!(!rt.core().any_button_down(), "BTN_TOUCH_PRIMARY must not remain stuck");
    assert!(rt.core().owns_active_app_drag());
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("target"));
    assert!(rt.state.ends.is_empty());

    // Subsequent Wayland drop (`pointer_up`) delivers the drop cleanly.
    rt.pointer_up(185.0, 55.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(!rt.core().any_button_down());
    assert_eq!(rt.state.drops, [7]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);
}

#[test]
fn capture_lost_keep_app_drag_preserves_mouse_drag_through_leave_blur_drop_and_outside_end() {
    let _g = DragGuard::acquire();
    let mut app = make_app();

    // 1. Start a mouse payload drag.
    app.rt.window_focus(true);
    app.rt.frame(0.0);
    app.rt.pointer_move(30.0, 25.0);
    app.rt.pointer_down(30.0, 25.0);
    app.rt.pointer_move(60.0, 25.0);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    assert!(app.rt.core().any_button_down());

    // 2. Wayland compositor DnD grab sends `wl_pointer.leave` with the button still held
    //    (`CaptureLost` -> `CursorLeft`) and then `wl_keyboard.leave` (`Focused(false)`).
    app.rt.core_mut().cancel_pointer_keep_app_drag();
    app.rt.pointer_leave();
    (&mut app as &mut dyn WindowApp).window_focus_keep_app_drag(false);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    assert!(app.rt.is_app_dragging());
    assert!(app.rt.core().any_button_down(), "primary button stays held until DnD finishes");
    assert!(app.rt.state.ends.is_empty());

    // 3. `wl_data_device.enter` / `motion` and `drop` move onto the target and complete the drop.
    app.rt.pointer_move(180.0, 50.0);
    app.rt.frame(1.0 / 60.0);
    assert_eq!(app.rt.app_drag_hovered().as_deref(), Some("target"));
    app.rt.pointer_up(185.0, 55.0);
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.is_app_dragging());
    assert!(!app.rt.core().any_button_down());
    assert_eq!(app.rt.state.drops, [7]);
    assert_eq!(app.rt.state.ends, [PayloadDragOutcome::Dropped]);

    // 4. A subsequent drag released outside the window still ends cleanly and clears the button.
    app.rt.state.drops.clear();
    app.rt.state.ends.clear();
    app.rt.window_focus(true);
    app.rt.frame(0.0);
    app.rt.pointer_move(30.0, 25.0);
    app.rt.pointer_down(30.0, 25.0);
    app.rt.pointer_move(60.0, 25.0);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());

    app.rt.core_mut().cancel_pointer_keep_app_drag();
    app.rt.pointer_leave();
    assert!(app.rt.core_mut().finish_covered_app_drag_release(true, None));
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.is_app_dragging());
    assert!(!app.rt.core().any_button_down());
    assert!(app.rt.state.drops.is_empty());
    assert_eq!(app.rt.state.ends, [PayloadDragOutcome::ReleasedOutside { screen: None }]);

    // 5. Ordinary capture loss (without a Wayland-owned `wl_data_source`) still cancels the drag.
    app.rt.state.ends.clear();
    app.rt.pointer_move(30.0, 25.0);
    app.rt.pointer_down(30.0, 25.0);
    app.rt.pointer_move(60.0, 25.0);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.core().owns_active_app_drag());
    app.rt.core_mut().cancel_pointer();
    app.rt.frame(1.0 / 60.0);
    assert!(!app.rt.is_app_dragging());
    assert!(!app.rt.core().any_button_down());
    assert_eq!(app.rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn wayland_host_focus_pointer_and_touch_wire_up_app_drag_preservation() {
    let keys_src = include_str!("../../../../../../rune-host/src/window/host/events/window/keys.rs");
    let prol_start = keys_src.find("fn on_focus_prologue(").expect("find on_focus_prologue");
    let mod_start = keys_src.find("fn on_modifiers_changed(").expect("find on_modifiers_changed");
    let prol_body = &keys_src[prol_start..mod_start];
    assert!(prol_body.contains("crate::platform::wayland::drop::owns_active_app_drag("));
    assert!(prol_body.contains("self.app.window_focus_keep_app_drag("));
    assert!(prol_body.contains("clear_unfocused_blur_pointer_keep_app_drag("));

    let ptr_src = include_str!("../../../../../../rune-host/src/window/host/events/window/pointer.rs");
    let left_start = ptr_src.find("pub fn on_cursor_left(").expect("find on_cursor_left");
    let cap_start = ptr_src.find("pub fn on_capture_lost(").expect("find on_capture_lost");
    let touch_start = ptr_src.find("pub fn on_touch(").expect("find on_touch");
    let div_start = ptr_src.find("pub fn on_mouse_diverted(").expect("find on_mouse_diverted");

    let left_body = &ptr_src[left_start..cap_start];
    assert!(left_body.contains("crate::platform::wayland::drop::is_app_drag_hovering_window("));

    let cap_body = &ptr_src[cap_start..touch_start];
    assert!(cap_body.contains("crate::platform::wayland::drop::owns_active_app_drag("));
    assert!(cap_body.contains("cancel_pointer_keep_app_drag()"));
    assert!(cap_body.contains("cancel_pointer()"));

    let touch_body = &ptr_src[touch_start..div_start];
    assert!(touch_body.contains("crate::platform::wayland::drop::owns_active_app_drag("));
    assert!(touch_body.contains("cancel_pointer_keep_app_drag()"));
}
