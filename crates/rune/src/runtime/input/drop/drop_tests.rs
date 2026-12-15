//! Tests for coordinate-less external drag leave (`drag_text(None)` / `drag_files_to(None)`)
//! clearing the external text-drag drop caret immediately and bypassing `hold_files` stalls.
use std::num::NonZeroU64;

use super::*;
use crate::{Color, Cx, El, Env, PaintCommand, Runtime, TextEdit, TextStyle, col, text_input};

const CARET_COLOR: Color = Color { r: 1.0, g: 0.2, b: 0.2, a: 1.0 };
const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };

struct TwoFields {
    first: TextEdit,
    second: TextEdit,
}

fn two_fields_view(s: &TwoFields, _: &mut Cx<TwoFields>) -> El {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    col()
        .size(280.0, 120.0)
        .gap(8.0)
        .child(
            text_input(&s.first, style)
                .single_line()
                .key("first")
                .size(240.0, 32.0)
                .color(Color::WHITE)
                .caret(CARET_COLOR, SEL_COLOR)
                .on_edit(|st: &mut TwoFields| &mut st.first),
        )
        .child(
            text_input(&s.second, style)
                .single_line()
                .key("second")
                .size(240.0, 32.0)
                .color(Color::WHITE)
                .caret(CARET_COLOR, SEL_COLOR)
                .on_edit(|st: &mut TwoFields| &mut st.second),
        )
}

fn two_fields_runtime() -> Runtime<TwoFields> {
    let mut rt = Runtime::new(
        TwoFields {
            first: TextEdit::new("hello world"),
            second: TextEdit::new("abcdef"),
        },
        two_fields_view,
        (280.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    let _ = rt.frame_snapshot(0.0);
    rt
}

fn caret_count(snap: &crate::FrameSnapshot) -> usize {
    snap.commands
        .iter()
        .filter(|c| matches!(c, PaintCommand::Caret { .. }))
        .count()
}

fn hover_first_field(rt: &mut Runtime<TwoFields>) {
    let first = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("first"))
        .expect("first field present");
    rt.drag_text(Some((first.rect[0] + 12.0, first.rect[1] + first.rect[3] * 0.5)));
    let snap = rt.frame_snapshot(1.0 / 60.0).snapshot;
    let (path, _) = rt.core().text_drag_drop_caret().expect("external drop caret painted");
    assert!(path.ends_with("first"));
    assert_eq!(caret_count(&snap), 1);
}

fn queued(action: Action) -> Queued {
    Queued {
        action,
        at: None,
        input: true,
        press_activation: None,
        a11y_fence: None,
        mods_snapshot: None,
    }
}

fn hover_action(at: Option<(f32, f32)>) -> Action {
    Action::Files(FileEvent::Hover(Box::new(FileHover {
        id: FileDragId::from_non_zero(NonZeroU64::new(1).unwrap()),
        payload: DragPayload::Text,
        at,
        meta: DragMeta::copy_default(),
    })))
}

fn hold_tags(queued: impl IntoIterator<Item = Queued>) -> Vec<&'static str> {
    queued
        .into_iter()
        .map(|q| match &q.action {
            Action::Files(FileEvent::Hover(h)) if h.at.is_some() => "hover-at",
            Action::Files(FileEvent::Hover(_)) => "hover-none",
            Action::WindowFocus(true) => "focus",
            _ => "other",
        })
        .collect()
}

#[test]
fn drag_text_none_clears_external_drop_caret_immediately_and_survives_dirty_frame() {
    let mut rt = two_fields_runtime();
    hover_first_field(&mut rt);

    rt.drag_text(None);
    assert!(
        rt.core().text_drag_drop_caret().is_none(),
        "drag_text(None) must clear external drop caret immediately"
    );

    // Dirty the tree before the next frame (`stale == true`): coordinate-less hover must not stall
    // behind the build or leave a stale drop caret painted alongside the newly focused field.
    rt.update(|s, _| s.second.focused = true);
    let snap = rt.frame_snapshot(0.0).snapshot;
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert!(!rt.core().files_held(), "coordinate-less drag_text(None) must not be held");
    assert_eq!(caret_count(&snap), 1, "only the focused field's caret should paint");
    assert!(rt.drop_feedback().and_then(|f| f.operation()).is_none());
}

#[test]
fn drag_files_to_none_clears_external_drop_caret_immediately() {
    let mut rt = two_fields_runtime();
    hover_first_field(&mut rt);

    assert!(
        rt.drag_files_to(None),
        "leaving a text_input drop caret via drag_files_to(None) should wake a frame"
    );
    assert!(
        rt.core().text_drag_drop_caret().is_none(),
        "drag_files_to(None) must clear external drop caret immediately"
    );
    assert!(
        !rt.drag_files_to(None),
        "repeated drag_files_to(None) with no active drop caret should not wake another frame"
    );

    rt.update(|s, _| s.second.focused = true);
    let snap = rt.frame_snapshot(0.0).snapshot;
    assert!(!rt.core().files_held());
    assert_eq!(caret_count(&snap), 1);
    assert!(rt.drop_feedback().and_then(|f| f.operation()).is_none());
}

#[test]
fn hold_files_does_not_stall_coordinate_less_hover_on_stale_tree() {
    let mut pointer = capture::PointerState::new();
    let none_queue: ActionQueue = [queued(hover_action(None)), queued(Action::WindowFocus(true))]
        .into_iter()
        .collect();
    assert_eq!(
        hold_tags(pointer.hold_files(none_queue, true)),
        ["hover-none", "focus"],
        "coordinate-less hover needs no layout hit-test and must run immediately even when stale"
    );
    assert!(!pointer.files_held());
    assert!(pointer.take_held_files().is_none());

    // Positioned hovers still wait for the frame's build on a stale tree.
    let positioned_queue: ActionQueue =
        [queued(hover_action(Some((10.0, 20.0)))), queued(Action::WindowFocus(true))]
            .into_iter()
            .collect();
    assert_eq!(hold_tags(pointer.hold_files(positioned_queue, true)), ["focus"]);
    assert_eq!(pointer.take_held_files().map(hold_tags), Some(vec!["hover-at"]));
    assert!(pointer.files_held());

    // When a positioned hover and a coordinate-less hover share a stale frame, both stay held
    // together so ordering is preserved.
    let mut mixed_pointer = capture::PointerState::new();
    let mixed_queue: ActionQueue = [
        queued(hover_action(Some((10.0, 20.0)))),
        queued(hover_action(None)),
        queued(Action::WindowFocus(true)),
    ]
    .into_iter()
    .collect();
    assert_eq!(hold_tags(mixed_pointer.hold_files(mixed_queue, true)), ["focus"]);
    assert_eq!(
        mixed_pointer.take_held_files().map(hold_tags),
        Some(vec!["hover-at", "hover-none"])
    );
}
