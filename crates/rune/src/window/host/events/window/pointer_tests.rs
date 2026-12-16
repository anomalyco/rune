use super::pointer::{CursorMoveStep, for_each_cursor_move_step};

fn collect_steps(redraw: bool, has_input_time: bool) -> Vec<CursorMoveStep> {
    let mut steps = Vec::new();
    for_each_cursor_move_step(redraw, has_input_time, |step| steps.push(step));
    steps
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
    let touch_start = src.find("pub(super) fn on_touch(").expect("find on_touch");

    let moved_body = &src[moved_start..left_start];
    assert!(moved_body.contains("for_each_cursor_move_step("));
    assert!(moved_body.contains("apply_cursor_core("));
    assert!(moved_body.contains("self.note_input_now()"));
    assert!(moved_body.contains("l.request_redraw()"));

    let left_body = &src[left_start..touch_start];
    let leave_pos = left_body.find("pointer_leave()").expect("find pointer_leave");
    let apply_pos = left_body.find("apply_cursor_core(").expect("find apply_cursor_core");
    let redraw_pos = left_body.find("request_redraw()").expect("find request_redraw");
    assert!(leave_pos < apply_pos && apply_pos < redraw_pos);
}
