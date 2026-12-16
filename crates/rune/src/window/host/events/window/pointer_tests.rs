use crate::{Cursor, Cx, El, Env, Runtime, Tx, el};

use super::Host;
use super::keys::clear_unfocused_blur_pointer;
use super::pointer::{CursorMoveStep, for_each_cursor_move_step};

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
