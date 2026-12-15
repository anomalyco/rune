//! Tests for coordinate-less external drag leave (`drag_text(None)` / `drag_files_to(None)`):
//! clearing the external text-drag drop caret immediately, dropping superseded positioned hovers,
//! and keeping dirty-tree root drop routing behind `hold_files`.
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

fn first_field_point<S: 'static>(rt: &Runtime<S>) -> (f32, f32) {
    let first = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("first"))
        .expect("first field present");
    (first.rect[0] + 12.0, first.rect[1] + first.rect[3] * 0.5)
}

fn hover_first_field(rt: &mut Runtime<TwoFields>) {
    let pt = first_field_point(rt);
    rt.drag_text(Some(pt));
    let snap = rt.frame_snapshot(1.0 / 60.0).snapshot;
    let (path, _) = rt.core().text_drag_drop_caret().expect("external drop caret painted");
    assert!(path.ends_with("first"));
    assert_eq!(caret_count(&snap), 1);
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

    // Dirty the tree before the next frame (`stale == true`): the stale drop caret is already
    // cleared so only the newly focused field's caret paints, while root-level hover dispatch
    // waits one build for the refreshed tree.
    rt.update(|s, _| s.second.focused = true);
    let snap = rt.frame_snapshot(0.0).snapshot;
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert_eq!(caret_count(&snap), 1, "only the focused field's caret should paint");
    assert!(rt.core().files_held(), "hover dispatch should still wait for the fresh tree");

    let snap2 = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(!rt.core().files_held());
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert_eq!(caret_count(&snap2), 1);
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
    assert!(rt.core().text_drag_drop_caret().is_none());
    assert_eq!(caret_count(&snap), 1);

    let snap2 = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(!rt.core().files_held());
    assert_eq!(caret_count(&snap2), 1);
    assert!(rt.drop_feedback().and_then(|f| f.operation()).is_none());
}

#[test]
fn drag_text_then_none_without_intervening_frame_never_paints_caret() {
    let mut rt = two_fields_runtime();
    let pt = first_field_point(&rt);

    // 1. drag_text(Some(pt)) followed immediately by drag_files_to(None) before any frame runs.
    rt.drag_text(Some(pt));
    assert!(
        rt.drag_files_to(None),
        "drag_files_to(None) must coalesce a queued positioned hover"
    );
    assert!(
        !rt.drag_files_to(None),
        "repeated drag_files_to(None) after coalescing should not wake again"
    );
    let snap = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(
        rt.core().text_drag_drop_caret().is_none(),
        "superseded positioned hover must not recreate a drop caret"
    );
    assert_eq!(caret_count(&snap), 0);
    assert!(rt.drop_feedback().and_then(|f| f.operation()).is_none());

    // 2. drag_text(Some(pt)) followed immediately by drag_text(None) before any frame runs.
    rt.drag_text(Some(pt));
    rt.drag_text(None);
    let snap2 = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(
        rt.core().text_drag_drop_caret().is_none(),
        "drag_text(None) must drop the superseded positioned hover before it paints a caret"
    );
    assert_eq!(caret_count(&snap2), 0);
    assert!(rt.drop_feedback().and_then(|f| f.operation()).is_none());
}

#[test]
fn coordinate_less_hover_waits_for_fresh_root_drop_handler_on_dirty_tree() {
    struct RootDropState {
        first: TextEdit,
        second: TextEdit,
        phase: u8,
        old_root_hovers: usize,
        new_root_hovers: usize,
    }

    fn view(s: &RootDropState, _: &mut Cx<RootDropState>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let root = col()
            .size(280.0, 120.0)
            .gap(8.0)
            .child(
                text_input(&s.first, style)
                    .single_line()
                    .key("first")
                    .size(240.0, 32.0)
                    .color(Color::WHITE)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .on_edit(|st: &mut RootDropState| &mut st.first),
            )
            .child(
                text_input(&s.second, style)
                    .single_line()
                    .key("second")
                    .size(240.0, 32.0)
                    .color(Color::WHITE)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .on_edit(|st: &mut RootDropState| &mut st.second),
            );
        if s.phase == 0 {
            root.on_drop_text(|_: &mut RootDropState, _, _| {})
                .on_drop_hover(|st: &mut RootDropState, over, _| {
                    if over { st.old_root_hovers += 1; }
                })
        } else {
            root.on_drop_text(|_: &mut RootDropState, _, _| {})
                .on_drop_hover(|st: &mut RootDropState, over, _| {
                    if over { st.new_root_hovers += 1; }
                })
        }
    }

    let mut rt = Runtime::new(
        RootDropState {
            first: TextEdit::new("hello world"),
            second: TextEdit::new("abcdef"),
            phase: 0,
            old_root_hovers: 0,
            new_root_hovers: 0,
        },
        view,
        (280.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    let _ = rt.frame_snapshot(0.0);

    // Hover the child text_input so an external drop caret is active (root not yet hovered).
    let pt = first_field_point(&rt);
    rt.drag_text(Some(pt));
    let _ = rt.frame_snapshot(1.0 / 60.0);
    assert!(rt.core().text_drag_drop_caret().is_some());
    assert_eq!((rt.state.old_root_hovers, rt.state.new_root_hovers), (0, 0));

    // Swap root handler + focus second field (dirty tree) and send drag_text(None).
    rt.update(|s, _| {
        s.phase = 1;
        s.second.focused = true;
    });
    rt.drag_text(None);
    assert!(rt.core().text_drag_drop_caret().is_none());

    // First frame builds the fresh tree without invoking the stale phase-0 root handler, while
    // already painting zero stale drop carets.
    let snap = rt.frame_snapshot(0.0).snapshot;
    assert_eq!(caret_count(&snap), 1);
    assert_eq!(rt.state.old_root_hovers, 0, "stale root handler must not run before build");
    assert!(rt.core().files_held());

    // Follow-up frame delivers the held coordinate-less hover to the fresh phase-1 root handler.
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().files_held());
    assert_eq!(rt.state.old_root_hovers, 0);
    assert_eq!(rt.state.new_root_hovers, 1);
}
