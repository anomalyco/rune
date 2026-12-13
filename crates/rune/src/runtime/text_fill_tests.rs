use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::{
    App, AppSpec, Color, Cx, El, Env, FrameStage, PointerButton, Runtime, ScrollSpec,
    StageBoundary, TextStyle, col, el, text,
};

struct DocState {
    body: String,
}

fn assert_balanced(events: &[(FrameStage, StageBoundary)]) {
    let mut stack = Vec::new();
    for &(stage, boundary) in events {
        match boundary {
            StageBoundary::Begin => stack.push(stage),
            StageBoundary::End => {
                assert_eq!(
                    stack.pop(),
                    Some(stage),
                    "unbalanced stage events: {events:?}"
                );
            }
        }
    }
    assert!(stack.is_empty(), "unclosed stages: {stack:?} in {events:?}");
}

fn shaped_count(rt: &Runtime<DocState>, key: &str) -> usize {
    let node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .expect("named text node");
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        panic!("expected ParagraphLayout for {key}");
    };
    p.paragraphs.iter().filter(|q| q.is_shaped()).count()
}

fn waiting_in_reach(rt: &Runtime<DocState>, key: &str) -> bool {
    let node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .expect("named text node");
    let Some(rows) = rt.core().paint.text_rows.get(&node.id).copied() else {
        return false;
    };
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        return false;
    };
    let eff_reach = effective_reach(node.input.is_some(), rows, Some(1.0));
    has_waiting_in_reach(p, rows, eff_reach)
}

fn two_doc_view(s: &DocState, _: &mut Cx<DocState>) -> El {
    let make_doc = |wrap_key: &'static str, scroll_key: &'static str, doc_key: &'static str| {
        el().key(wrap_key)
            .size(280.0, 100.0)
            .on_press(|_: &mut DocState| {})
            .child(
                col()
                    .key(scroll_key)
                    .size(280.0, 100.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        text(s.body.as_str())
                            .key(doc_key)
                            .font(TextStyle::new(12.0, 400.0).mono())
                            .w(260.0)
                            .wrap()
                            .by_line(),
                    ),
            )
    };
    let sidebar_btn = el()
        .key("sidebar-btn")
        .size(120.0, 28.0)
        .fill(Color::WHITE)
        .on_press(|_: &mut DocState| {});
    col()
        .size(320.0, 240.0)
        .child(sidebar_btn)
        .child(make_doc("wrap-a", "scroll-a", "doc-a"))
        .child(make_doc("wrap-b", "scroll-b", "doc-b"))
}

/// 300 short single-line ASCII lines (`< 260 px` wide so `AsciiLine::one_line` defers the middle
/// interior beyond the 48-line eager head/tail).
fn lazy_doc_state() -> DocState {
    DocState {
        body: (0..300)
            .map(|i| format!("line {i:03} ok"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Scrolls both `by_line` containers into their deferred interior (`> 48` eager leading lines,
/// `< 252` trailing eager lines) and paints one frame so `paint.text_rows` holds the scrolled clip
/// while the surrounding margin remains unshaped.
fn setup_deferred_interior() -> Runtime<DocState> {
    let mut rt = Runtime::new(
        lazy_doc_state(),
        two_doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for scroll_key in ["scroll-a", "scroll-b"] {
        let id = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.named(scroll_key))
            .unwrap()
            .id;
        rt.core_mut().scroll.scrolls.get_mut(&id).unwrap().offset = 1400.0;
    }
    // `fill_text()` runs before `build()` against the pre-scroll rows (inside eager lines 0..48),
    // then `build()` shapes only the visible 100 pt clip at y = 1400 and leaves the 1-viewport
    // margin around y = 1400 unshaped and waiting in `paint.text_rows`.
    rt.frame(1.0 / 60.0);
    rt
}

#[test]
fn fill_text_near_for_scopes_to_target_subtree_and_emits_text_stage() {
    let mut rt = setup_deferred_interior();

    assert!(waiting_in_reach(&rt, "doc-a"));
    assert!(waiting_in_reach(&rt, "doc-b"));
    let a0 = shaped_count(&rt, "doc-a");
    let b0 = shaped_count(&rt, "doc-b");
    let gen0 = rt.core().tree.text_fill_gen;

    let events = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
    let sink = events.clone();
    let spec = AppSpec::new("text-fill-scope", (320.0, 240.0), || (), |_, _| el());
    let mut app =
        App::new(spec).on_frame_stage(move |e| sink.borrow_mut().push((e.stage(), e.boundary())));
    let obs = crate::frame::stage::new_host_observability(app.observability.take(), Some("main"));

    // 1. Pressing an unrelated sidebar button must not shape either off-target `by_line` doc or
    //    emit a spurious `FrameStage::Text` span.
    let btn_path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named("sidebar-btn"))
        .unwrap()
        .path
        .to_string();
    {
        let _scope = obs.scope_stages(Some(1));
        rt.core_mut().fill_text_near_for(&Action::Press(
            btn_path,
            PointerButton::Primary,
            false,
            None,
            0,
        ));
    }
    assert_eq!(shaped_count(&rt, "doc-a"), a0);
    assert_eq!(shaped_count(&rt, "doc-b"), b0);
    assert_eq!(rt.core().tree.text_fill_gen, gen0);
    assert!(
        events.borrow().is_empty(),
        "off-target press must not enter FrameStage::Text: {:?}",
        *events.borrow()
    );

    // 2. Pressing `wrap-a` shapes waiting margin paragraphs inside `doc-a` under `FrameStage::Text`
    //    while leaving unrelated `doc-b` completely untouched.
    let wrap_a_path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named("wrap-a"))
        .unwrap()
        .path
        .to_string();
    {
        let _scope = obs.scope_stages(Some(2));
        rt.core_mut().fill_text_near_for(&Action::Press(
            wrap_a_path,
            PointerButton::Primary,
            false,
            None,
            0,
        ));
    }
    assert!(shaped_count(&rt, "doc-a") > a0);
    assert!(!waiting_in_reach(&rt, "doc-a"));
    assert_eq!(
        shaped_count(&rt, "doc-b"),
        b0,
        "off-target doc-b must remain untouched by targeted fill_text_near_for"
    );
    assert!(waiting_in_reach(&rt, "doc-b"));
    assert!(rt.core().tree.text_fill_gen > gen0);
    let captured = events.borrow().clone();
    assert_balanced(&captured);
    assert!(
        captured
            .iter()
            .any(|&(s, b)| s == FrameStage::Text && b == StageBoundary::Begin),
        "targeted fill_text_near_for must bracket shaping in FrameStage::Text: {captured:?}"
    );
}

#[test]
fn frame_emits_input_motion_and_nested_text_stages_and_skips_idle_text_fill() {
    let mut rt = setup_deferred_interior();
    assert!(waiting_in_reach(&rt, "doc-a"));
    assert!(waiting_in_reach(&rt, "doc-b"));

    let events = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
    let sink = events.clone();
    let spec = AppSpec::new("text-fill-stages", (320.0, 240.0), || (), |_, _| el());
    let mut app =
        App::new(spec).on_frame_stage(move |e| sink.borrow_mut().push((e.stage(), e.boundary())));
    let obs = crate::frame::stage::new_host_observability(app.observability.take(), Some("main"));

    // Queue an action so `run_action_queue` enters `FrameStage::Input`, while `step_motion`
    // enters `FrameStage::Motion` and nests `FrameStage::Text` inside `fill_text`.
    let btn_path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named("sidebar-btn"))
        .unwrap()
        .path
        .to_string();
    rt.core_mut()
        .frame
        .queue
        .push(Action::Press(btn_path, PointerButton::Primary, false, None, 0));
    {
        let _scope = obs.scope_stages(Some(1));
        let _rt_guard = crate::frame::stage::StageGuard::enter(FrameStage::Runtime);
        rt.frame(1.0 / 60.0);
    }
    let frame1 = events.borrow().clone();
    assert_balanced(&frame1);
    for required in [FrameStage::Input, FrameStage::Motion, FrameStage::Text] {
        assert!(
            frame1
                .iter()
                .any(|&(s, b)| s == required && b == StageBoundary::Begin),
            "frame with queued input + waiting text must emit {required:?}: {frame1:?}"
        );
    }

    // Drain remaining background margin fill, then verify an idle frame with an empty queue emits
    // neither `FrameStage::Input` nor `FrameStage::Text`.
    for _ in 0..64 {
        if !waiting_in_reach(&rt, "doc-a") && !waiting_in_reach(&rt, "doc-b") {
            break;
        }
        rt.frame(1.0 / 60.0);
    }
    assert!(!waiting_in_reach(&rt, "doc-a"));
    assert!(!waiting_in_reach(&rt, "doc-b"));

    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(2));
        let _rt_guard = crate::frame::stage::StageGuard::enter(FrameStage::Runtime);
        rt.frame(1.0 / 60.0);
    }
    let idle = events.borrow().clone();
    assert_balanced(&idle);
    assert!(
        idle.iter()
            .any(|&(s, b)| s == FrameStage::Motion && b == StageBoundary::Begin),
        "idle step_motion still reports FrameStage::Motion: {idle:?}"
    );
    assert!(
        !idle.iter().any(|&(s, _)| s == FrameStage::Input),
        "empty action queue must not emit FrameStage::Input: {idle:?}"
    );
    assert!(
        !idle.iter().any(|&(s, _)| s == FrameStage::Text),
        "idle frame with no waiting in-reach paragraphs must not emit FrameStage::Text: {idle:?}"
    );
}

#[test]
fn budgeted_fill_text_rotates_cursor_so_later_visible_blocks_are_not_starved() {
    let mut rt = setup_deferred_interior();
    assert!(waiting_in_reach(&rt, "doc-a"));
    assert!(waiting_in_reach(&rt, "doc-b"));
    let a0 = shaped_count(&rt, "doc-a");
    let b0 = shaped_count(&rt, "doc-b");

    // A zero-duration budget simulates a saturated frame where the first candidate consumes the
    // entire budget: frame 1 shapes `doc-a` and advances `text_fill_cursor`, so frame 2 rotates to
    // `doc-b` and guarantees forward progress for later visible fields.
    assert!(
        rt.core_mut()
            .fill_text_within(std::time::Duration::ZERO, None, TextFillScope::All)
    );
    let a1 = shaped_count(&rt, "doc-a");
    let b1 = shaped_count(&rt, "doc-b");
    assert!(a1 > a0, "first budgeted pass must advance doc-a");
    assert_eq!(
        b1, b0,
        "zero budget stops before second candidate on pass 1"
    );
    assert_eq!(rt.core().paint.text_fill_cursor, 1);

    assert!(
        rt.core_mut()
            .fill_text_within(std::time::Duration::ZERO, None, TextFillScope::All)
    );
    assert!(
        shaped_count(&rt, "doc-b") > b1,
        "second budgeted pass must rotate cursor and advance doc-b instead of starving it"
    );
}
