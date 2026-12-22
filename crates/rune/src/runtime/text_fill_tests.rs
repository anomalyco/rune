#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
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

fn doc_layout<S: 'static>(rt: &Runtime<S>, key: &str) -> Rc<crate::text::ParagraphLayout> {
    let node = rt
        .core()
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.named(key))
        .expect("named text node");
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        panic!("expected ParagraphLayout for {key}");
    };
    p.clone()
}

fn shaped_count<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    doc_layout(rt, key)
        .paragraphs
        .iter()
        .filter(|q| q.is_shaped())
        .count()
}

fn waiting_in_reach(rt: &Runtime<DocState>, key: &str) -> bool {
    let node = rt
        .core()
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.named(key))
        .expect("named text node");
    let Some(rows) = rt.core().paint.text_rows.get(&node.id).copied() else {
        return false;
    };
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        return false;
    };
    let eff_reach = effective_reach(node.input.is_some(), false, rows, Some(1.0));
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
            .walk_nodes()
            .map(|(_, n)| n)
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
        .walk_nodes()
        .map(|(_, n)| n)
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
        .walk_nodes()
        .map(|(_, n)| n)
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
        .walk_nodes()
        .map(|(_, n)| n)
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

fn linear_rows_oracle(p: &crate::text::ParagraphLayout, top: f32, bottom: f32) -> bool {
    p.waiting()
        && p.resolved_paragraphs()
            .any(|q| !q.is_shaped() && q.y + q.height >= top && q.y <= bottom)
}

fn linear_reach_oracle(
    p: &crate::text::ParagraphLayout,
    rows: (f32, f32),
    eff_reach: f32,
) -> bool {
    if !p.waiting() {
        return false;
    }
    if eff_reach.is_infinite() {
        return true;
    }
    linear_rows_oracle(p, rows.0 - eff_reach, rows.1 + eff_reach)
}

fn build_by_line_layout(
    ts: &mut TextSystem,
    content: &str,
    scale: f32,
    max_width: Option<f32>,
) -> Rc<crate::text::ParagraphLayout> {
    let style = TextStyle::new(12.0, 400.0).mono();
    let mut input = crate::text::TextInput::plain(content, &[], style);
    input.by_line = true;
    input.by_paragraph = true;
    match ts.layout_text(&input, false, scale, max_width, crate::text::Alignment::Start, None) {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout for by_line text"),
    }
}

fn assert_layout_matches_linear_oracle(p: &crate::text::ParagraphLayout, label: &str) {
    assert!(p.waiting(), "{label}: fixture must retain waiting paragraphs");
    let mut seen_rows = (false, false);
    let mut seen_reach = (false, false);

    let mut check_rows = |top: f32, bottom: f32| {
        let actual = has_waiting_in_rows(p, top, bottom);
        let expected = linear_rows_oracle(p, top, bottom);
        assert_eq!(actual, expected, "{label}: rows=({top}, {bottom})");
        seen_rows.0 |= !actual;
        seen_rows.1 |= actual;
    };
    let mut check_reach = |rows: (f32, f32), eff_reach: f32| {
        let actual = has_waiting_in_reach(p, rows, eff_reach);
        let expected = linear_reach_oracle(p, rows, eff_reach);
        assert_eq!(actual, expected, "{label}: rows={rows:?}, reach={eff_reach}");
        seen_reach.0 |= !actual;
        seen_reach.1 |= actual;
    };

    let reaches = [0.0_f32, 0.5, 1.0, f32::INFINITY];
    for q in p.resolved_paragraphs() {
        let y0 = q.y;
        let y1 = q.y + q.height;
        for (top, bottom) in [
            (y0, y0),
            (y1, y1),
            (y0 - 0.25, y0 - 0.25),
            (y0 + 0.25, y0 + 0.25),
            (y1 - 0.25, y1 - 0.25),
            (y1 + 0.25, y1 + 0.25),
            (y0 - 0.25, y0 + 0.25),
            (y1 - 0.25, y1 + 0.25),
            (y0, y1),
            (y0 + 0.25, y1 - 0.25),
            (y0 - 0.25, y1 + 0.25),
            (y0 + 40.0, y0 - 40.0),
            (y1 + 40.0, y1 - 40.0),
        ] {
            check_rows(top, bottom);
        }
        for &reach in &reaches {
            check_reach((y0, y0), reach);
            check_reach((y1, y1), reach);
            check_reach((y0 - 0.25, y1 + 0.25), reach);
            check_reach((y0 + 40.0, y0 - 40.0), reach);
        }
    }

    let last_end = p.paragraphs.len().checked_sub(1).and_then(|i| p.paragraph(i)).map_or(0.0, |q| q.y + q.height);
    let specials = [
        (-100.0, -0.25),
        (last_end + 0.25, last_end + 100.0),
        (0.0, last_end),
        (f32::NEG_INFINITY, f32::INFINITY),
        (f32::INFINITY, f32::INFINITY),
        (f32::NEG_INFINITY, f32::NEG_INFINITY),
        (f32::INFINITY, f32::NEG_INFINITY),
        (f32::NEG_INFINITY, 0.0),
        (last_end + 1.0, f32::INFINITY),
        (f32::NAN, 0.0),
        (0.0, f32::NAN),
        (f32::NAN, f32::NAN),
        (f32::NAN, f32::INFINITY),
        (f32::NEG_INFINITY, f32::NAN),
    ];
    for (top, bottom) in specials {
        check_rows(top, bottom);
        for &reach in &reaches {
            check_reach((top, bottom), reach);
        }
    }
    check_reach((0.0, last_end), f32::NAN);

    assert!(
        seen_rows.0 && seen_rows.1,
        "{label}: has_waiting_in_rows must observe both false and true",
    );
    assert!(
        seen_reach.0 && seen_reach.1,
        "{label}: has_waiting_in_reach must observe both false and true",
    );
}

#[test]
fn has_waiting_in_rows_and_reach_match_linear_oracle_across_edges_and_special_floats() {
    let mut ts = TextSystem::default();

    // 1. Separated 512-line `by_line` layout (blank lines prevent run coalescing), partially
    //    filled in the middle so shaped and waiting records alternate around a shaped interior.
    let separated_src = (0..=512)
        .map(|i| format!("line {i:03} ok"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let separated_base = build_by_line_layout(&mut ts, &separated_src, 1.0, Some(360.0));
    let mid_sep = separated_base.paragraph(separated_base.paragraphs.len() / 2).unwrap();
    let (separated, _) = ts
        .fill_paragraphs(
            &separated_base,
            std::time::Duration::MAX,
            (mid_sep.y, mid_sep.y + 80.0),
            0.0,
        )
        .expect("partial fill separated layout");
    assert_eq!(separated.paragraphs.len(), 1_025);
    assert_layout_matches_linear_oracle(&separated, "separated-512");

    // 2. Dense multi-run `by_line` layout (> RUN_LINES = 512), partially filled in the middle so a
    //    waiting run splits between remaining multi-line waiting runs.
    let dense_src = (0..1_200)
        .map(|i| format!("dense {i:04} ok"))
        .collect::<Vec<_>>()
        .join("\n");
    let dense_base = build_by_line_layout(&mut ts, &dense_src, 1.0, Some(360.0));
    assert!(
        dense_base
            .paragraphs
            .iter()
            .filter(|q| !q.is_shaped() && q.lines > 1)
            .count()
            >= 2,
        "dense layout must contain multiple waiting runs",
    );
    let dense_mid_y = dense_base
        .paragraphs
        .len()
        .checked_sub(1)
        .and_then(|i| dense_base.paragraph(i))
        .map_or(0.0, |q| (q.y + q.height) * 0.5);
    let (dense, _) = ts
        .fill_paragraphs(
            &dense_base,
            std::time::Duration::MAX,
            (dense_mid_y, dense_mid_y + 80.0),
            0.0,
        )
        .expect("partial fill dense multi-run layout");
    assert_layout_matches_linear_oracle(&dense, "dense-multi-run");

    // Explicit inverted band (`top > bottom`) strictly inside a tall waiting run: both the legacy
    // linear oracle and `has_waiting_in_rows` must return `true`.
    let tall_run = dense
        .resolved_paragraphs()
        .find(|q| !q.is_shaped() && q.height > 100.0)
        .expect("dense layout must retain a tall waiting run");
    let inv_top = tall_run.y + tall_run.height * 0.75;
    let inv_bottom = tall_run.y + tall_run.height * 0.25;
    assert!(inv_top > inv_bottom);
    assert!(linear_rows_oracle(&dense, inv_top, inv_bottom));
    assert!(has_waiting_in_rows(&dense, inv_top, inv_bottom));

    // 3. Wrapped multi-line `by_line` layout at fractional 1.333_333_4x scale, partially filled in
    //    the middle to exercise `y.floor()` vs `y.round()` fractional-phase boundaries.
    let scale = 1.333_333_4_f32;
    let wrapped_src = (0..256)
        .map(|i| {
            if i % 8 == 0 {
                format!(
                    "wrapped paragraph {i:03} with enough words to break across multiple visual lines at narrow width"
                )
            } else {
                format!("row {i:03} ok")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let wrapped_base = build_by_line_layout(&mut ts, &wrapped_src, scale, Some(160.0 * scale));
    let wrapped_mid_y = wrapped_base
        .paragraphs
        .len()
        .checked_sub(1)
        .and_then(|i| wrapped_base.paragraph(i))
        .map_or(0.0, |q| (q.y + q.height) * 0.5);
    let (wrapped, _) = ts
        .fill_paragraphs(
            &wrapped_base,
            std::time::Duration::MAX,
            (wrapped_mid_y, wrapped_mid_y + 80.0),
            0.0,
        )
        .expect("partial fill wrapped fractional-scale layout");
    assert!(
        wrapped
            .paragraphs
            .iter()
            .any(|q| q.is_shaped() && q.layout.len() > 1),
        "wrapped fractional-scale layout must contain multi-line shaped paragraphs",
    );
    assert_layout_matches_linear_oracle(&wrapped, "wrapped-1.333x");

    // 4. Fully filled layout (`!waiting()`) must short-circuit to false across all queries.
    let (filled, _) = ts
        .fill_paragraphs(
            &wrapped,
            std::time::Duration::MAX,
            (0.0, f32::INFINITY),
            f32::INFINITY,
        )
        .expect("full fill layout");
    assert!(!filled.waiting());
    assert!(!has_waiting_in_rows(&filled, f32::NEG_INFINITY, f32::INFINITY));
    assert!(!has_waiting_in_reach(&filled, (0.0, 100.0), f32::INFINITY));
    assert!(!has_waiting_in_rows(&filled, f32::NAN, f32::NAN));
}

#[test]
fn has_waiting_in_rows_handles_large_f32_rounding_and_zero_height_neighbors() {
    let src = (0..=24)
        .map(|i| format!("line {i:02} ok"))
        .collect::<Vec<_>>()
        .join("\n\n");

    // 1. Large `f32` coordinates (`y >= 2^28`) where `q.y + q.height` rounds non-monotonically:
    //    waiting record `268_439_072.0 + 465.0 -> 268_439_552.0` followed by shaped record
    //    `268_439_520.0 + 15.0 -> 268_439_520.0`.
    let mut ts_large = TextSystem::default();
    let mut large = build_by_line_layout(&mut ts_large, &src, 1.0, Some(360.0));
    drop(ts_large);
    let p_large = Rc::get_mut(&mut large).expect("exclusive ParagraphLayout after dropping ts");
    let w_idx = 22usize;
    {
        let paras = Rc::make_mut(&mut p_large.paragraphs);
        assert!(!paras[w_idx].is_shaped());
        assert!(paras[w_idx + 1].is_shaped());
        paras[w_idx].set_raw_y_for_test(268_439_072.0);
        paras[w_idx].height = 465.0;
        paras[w_idx + 1].set_raw_y_for_test(268_439_520.0);
        paras[w_idx + 1].height = 15.0;
        for (k, q) in paras[w_idx + 2..].iter_mut().enumerate() {
            q.set_raw_y_for_test(268_440_000.0 + (k as f32) * 64.0);
            q.height = 32.0;
        }
    }
    assert!(
        p_large.paragraph(w_idx).unwrap().y + p_large.paragraphs[w_idx].height
            > p_large.paragraph(w_idx + 1).unwrap().y + p_large.paragraphs[w_idx + 1].height,
        "f32 rounding must make q.y + q.height non-monotonic across w_idx..=w_idx+1",
    );
    assert!(linear_rows_oracle(p_large, 268_439_536.0, 268_439_552.0));
    assert!(has_waiting_in_rows(p_large, 268_439_536.0, 268_439_552.0));
    for (top, bottom) in [
        (268_439_520.0, 268_439_552.0),
        (268_439_536.0, 268_439_552.0),
        (268_439_552.0, 268_439_552.0),
        (268_439_568.0, 268_439_900.0),
    ] {
        assert_eq!(
            has_waiting_in_rows(p_large, top, bottom),
            linear_rows_oracle(p_large, top, bottom),
            "large-f32 band ({top}, {bottom})",
        );
    }

    // 2. Small-coordinate synthetic `0.0`-height neighbor after a waiting record: `partition_point`
    //    lands past the `0.0`-height record and the backup loop must step back onto the waiting
    //    record so `has_waiting_in_rows` matches `linear_rows_oracle` bit-for-bit.
    let mut ts_zero = TextSystem::default();
    let mut zero = build_by_line_layout(&mut ts_zero, &src, 1.0, Some(360.0));
    drop(ts_zero);
    let p_zero = Rc::get_mut(&mut zero).expect("exclusive ParagraphLayout after dropping ts");
    {
        let paras = Rc::make_mut(&mut p_zero.paragraphs);
        assert!(!paras[w_idx].is_shaped());
        assert!(paras[w_idx + 1].is_shaped());
        for (i, q) in paras[..w_idx].iter_mut().enumerate() {
            q.set_raw_y_for_test((i as f32) * 16.0);
            q.height = 16.0;
        }
        paras[w_idx].set_raw_y_for_test(400.0);
        paras[w_idx].height = 16.0;
        paras[w_idx + 1].set_raw_y_for_test(415.0);
        paras[w_idx + 1].height = 0.0;
        for (k, q) in paras[w_idx + 2..].iter_mut().enumerate() {
            q.set_raw_y_for_test(440.0 + (k as f32) * 16.0);
            q.height = 16.0;
        }
    }
    assert!(linear_rows_oracle(p_zero, 415.5, 415.75));
    assert!(has_waiting_in_rows(p_zero, 415.5, 415.75));
    for (top, bottom) in [
        (352.25, 399.75),
        (415.0, 415.5),
        (415.5, 415.75),
        (416.0, 416.0),
        (416.25, 439.75),
    ] {
        assert_eq!(
            has_waiting_in_rows(p_zero, top, bottom),
            linear_rows_oracle(p_zero, top, bottom),
            "zero-height neighbor band ({top}, {bottom})",
        );
    }
}

struct SeparatedScrollState {
    sibling: &'static str,
    body: String,
}

fn separated_scroll_view(s: &SeparatedScrollState, _: &mut Cx<SeparatedScrollState>) -> El {
    let sibling = el()
        .key("sibling")
        .size(if s.sibling == "A" { 100.0 } else { 140.0 }, 20.0)
        .fill(if s.sibling == "A" {
            Color::WHITE
        } else {
            Color::BLACK
        });
    let scroll = col()
        .key("scroll")
        .size(300.0, 220.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text(s.body.as_str())
                .key("doc")
                .font(TextStyle::new(12.0, 400.0).mono())
                .w(280.0)
                .wrap()
                .by_line(),
        );
    col().size(300.0, 260.0).child(sibling).child(scroll)
}

fn scroll_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.core()
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.named(key))
        .expect("named scroll node")
        .id
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = scroll_id(rt, key);
    rt.core().scroll.scrolls[&id].offset
}

#[test]
fn settled_separated_by_line_view_stays_idle_and_preserves_offscreen_waiting_across_sibling_updates()
{
    let body = (0..=2_048)
        .map(|i| format!("line {i:04} ok"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut rt = Runtime::new(
        SeparatedScrollState { sibling: "A", body },
        separated_scroll_view,
        (300.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let settle = |rt: &mut Runtime<SeparatedScrollState>| {
        for _ in 0..256 {
            if !rt.core().text_fill_due() {
                break;
            }
            rt.frame(1.0 / 60.0);
        }
        assert!(
            !rt.core().text_fill_due(),
            "visible viewport and margin must settle cleanly",
        );
    };
    settle(&mut rt);

    let p_top = doc_layout(&rt, "doc");
    assert_eq!(p_top.paragraphs.len(), 4_097);
    assert!(
        p_top.waiting(),
        "settled top view must preserve off-screen waiting records",
    );
    let shaped_top = shaped_count(&rt, "doc");
    assert!(
        shaped_top < 2_400,
        "settled top view must leave off-screen waiting lines unshaped: shaped={shaped_top}",
    );

    let events = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
    let sink = events.clone();
    let spec = AppSpec::new("text-fill-separated", (300.0, 260.0), || (), |_, _| el());
    let mut app =
        App::new(spec).on_frame_stage(move |e| sink.borrow_mut().push((e.stage(), e.boundary())));
    let obs = crate::frame::stage::new_host_observability(app.observability.take(), Some("main"));
    let mut seq = 1u64;

    let mut assert_sibling_toggles_idle = |rt: &mut Runtime<SeparatedScrollState>, phase: &str| {
        let expected_shaped = shaped_count(rt, "doc");
        let expected_gen = rt.core().tree.text_fill_gen;
        let expected_offset = scroll_offset(rt, "scroll");
        for next in ["B", "A"] {
            rt.update(|s, _| s.sibling = next);
            events.borrow_mut().clear();
            {
                let _scope = obs.scope_stages(Some(seq));
                let _rt_guard = crate::frame::stage::StageGuard::enter(FrameStage::Runtime);
                rt.frame(1.0 / 60.0);
            }
            seq += 1;
            let captured = events.borrow().clone();
            assert_balanced(&captured);
            assert!(
                !captured.iter().any(|&(s, _)| s == FrameStage::Text),
                "{phase} toggle -> {next} must emit 0 FrameStage::Text spans: {captured:?}",
            );
            assert_eq!(
                shaped_count(rt, "doc"),
                expected_shaped,
                "{phase} toggle -> {next} must not shape off-screen paragraphs",
            );
            assert_eq!(
                rt.core().tree.text_fill_gen,
                expected_gen,
                "{phase} toggle -> {next} must not advance text_fill_gen",
            );
            assert_eq!(
                scroll_offset(rt, "scroll").to_bits(),
                expected_offset.to_bits(),
                "{phase} toggle -> {next} must preserve scroll offset",
            );
            assert!(
                !rt.core().text_fill_due(),
                "{phase} toggle -> {next} must keep text_fill_due false",
            );
            assert!(
                doc_layout(rt, "doc").waiting(),
                "{phase} toggle -> {next} must preserve off-screen waiting paragraphs",
            );
        }
    };

    assert_sibling_toggles_idle(&mut rt, "top");

    // Jump scroll to the middle of the 4,097-record document, shape visible + margin, settle,
    // and verify sibling toggles stay completely idle there too.
    let total_h = p_top.paragraphs.len().checked_sub(1).and_then(|i| p_top.paragraph(i)).map_or(0.0, |q| q.y + q.height);
    let mid_offset = f64::from(total_h * 0.5).floor();
    let sid = scroll_id(&rt, "scroll");
    rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = mid_offset;
    rt.frame(1.0 / 60.0);
    settle(&mut rt);

    let p_mid = doc_layout(&rt, "doc");
    assert_eq!(p_mid.paragraphs.len(), 4_097);
    assert!(
        p_mid.waiting(),
        "settled middle view must still preserve off-screen waiting records",
    );
    let shaped_mid = shaped_count(&rt, "doc");
    assert!(
        shaped_mid > shaped_top,
        "scrolling to middle must shape newly visible/margin records: mid={shaped_mid}, top={shaped_top}",
    );
    assert!(
        shaped_mid < 2_600,
        "settled middle view must keep distant records unshaped: shaped={shaped_mid}",
    );
    assert_eq!(scroll_offset(&rt, "scroll").to_bits(), mid_offset.to_bits());

    assert_sibling_toggles_idle(&mut rt, "middle");
}

fn single_doc_view(s: &DocState, _: &mut Cx<DocState>) -> El {
    col()
        .key("scroll-solo")
        .size(280.0, 100.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text(s.body.as_str())
                .key("doc-solo")
                .font(TextStyle::new(12.0, 400.0).mono())
                .w(260.0)
                .wrap()
                .by_line(),
        )
}

#[test]
fn fill_text_mutates_sole_owner_in_place_and_restores_layout_on_stale_epoch() {
    let mut rt = Runtime::new(
        lazy_doc_state(),
        single_doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let scroll_id = rt
        .core()
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.named("scroll-solo"))
        .unwrap()
        .id;
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 1400.0;
    rt.frame(1.0 / 60.0);
    assert!(waiting_in_reach(&rt, "doc-solo"));

    let doc_idx = rt
        .core()
        .tree
        .find_slot(|n| n.named("doc-solo"))
        .expect("doc-solo node");
    let (ptr0, id0) = match rt.core().tree.node(doc_idx).text_layout() {
        Some(crate::text::TextLayout::Paragraphs(p)) => (Rc::as_ptr(p), p.id()),
        _ => panic!("expected ParagraphLayout on doc-solo"),
    };
    let shaped0 = shaped_count(&rt, "doc-solo");

    // Single-owner background fill mutates the `ParagraphLayout` allocation in place while
    // stamping a fresh `ParagraphLayoutId`.
    assert!(
        rt.core_mut()
            .fill_text_within(std::time::Duration::ZERO, Some(1.0), TextFillScope::All)
    );
    let (ptr1, id1) = match rt.core().tree.node(doc_idx).text_layout() {
        Some(crate::text::TextLayout::Paragraphs(p)) => (Rc::as_ptr(p), p.id()),
        _ => panic!("expected ParagraphLayout on doc-solo after in-place fill"),
    };
    assert_eq!(ptr1, ptr0, "sole-owner fill_text_within must mutate ParagraphLayout in place");
    assert!(id1 > id0, "in-place fill must advance ParagraphLayoutId");
    assert!(shaped_count(&rt, "doc-solo") > shaped0);

    // Stale `shaped_epoch` (font/feature invalidation) makes `fill_paragraphs_in_place` return
    // `None`; `fill_text_within` must still restore the node's `TextLayout` intact.
    assert!(rt.core_mut().text.set_family_features("Inter", "'ss01' 1"));
    let _ = rt
        .core_mut()
        .fill_text_within(std::time::Duration::MAX, Some(1.0), TextFillScope::All);
    assert!(
        rt.core().tree.node(doc_idx).text_layout().is_some(),
        "stale-epoch fill_text_within must restore taken TextLayout onto the node"
    );
    let _ = rt.core_mut().text.clear_family_features("Inter");
}

#[test]
fn focused_multiline_input_shapes_visible_rows_on_frame_zero_and_defers_offscreen() {
    struct InputState {
        edit: crate::TextEdit,
    }
    let body = (0..320)
        .map(|i| format!("line {i:03} ok"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut edit = crate::TextEdit::new(body);
    edit.focused = true;
    fn view(s: &InputState, _: &mut Cx<InputState>) -> El {
        col()
            .size(280.0, 100.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                crate::text_input(&s.edit, TextStyle::new(12.0, 400.0).lh(16.0).mono())
                    .key("editor")
                    .w(260.0)
                    .wrap()
                    .by_line()
                    .on_edit(|s: &mut InputState| &mut s.edit),
            )
    }
    let mut rt = Runtime::new(InputState { edit }, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let pl0 = doc_layout(&rt, "editor");
    let visible: Vec<_> = pl0.resolved_paragraphs().filter(|q| q.y < 100.0).collect();
    assert!(
        visible.len() > 4 && visible.iter().all(|q| q.is_shaped()),
        "frame 0 must shape all visible rows inside the viewport beyond the 4 eager leading lines",
    );
    assert!(
        pl0.waiting(),
        "offscreen lines beyond viewport + reach must stay deferred on frame 0",
    );
    let mut filled = false;
    for _ in 0..1_000 {
        rt.frame(1.0 / 60.0);
        if !doc_layout(&rt, "editor").waiting() {
            filled = true;
            break;
        }
    }
    assert!(filled, "background fill must finish shaping focused text_input on frame 1+");
}