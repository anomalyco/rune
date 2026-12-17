use std::rc::Rc;

use rune::text::{
    CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, TextMeasureRequest, TextMeasurer,
    TextSystem, VisualCluster, lend,
};
use rune::{
    Color, Cx, El, Env, FrameSnapshot, PaintCommand, Runtime, TextEdit, TextHighlight, TextStyle,
    col,
};

use super::{
    CodeEditor, CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot, CodeView, FoldRange,
    PAD_X, PAD_Y, SourceAnchor, gutter_width_for_lines,
};
use crate::{Kit, State};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn find_text<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    find(rt, key)
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("no text on element {key:?}"))
}

fn highlight_fills(snap: &FrameSnapshot) -> Vec<(Color, [f32; 4])> {
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Fill { role: "highlight", color, shape, .. } => {
                Some((*color, shape.rect))
            }
            _ => None,
        })
        .collect()
}

/// Deterministic variable-height measurer for verifying real measured vertical bounds and custom
/// caret stops in [`CodeLayoutSnapshot`].
struct VariableHeightMeasurer {
    heights: &'static [f32],
    cell_w: f32,
}

impl TextMeasurer for VariableHeightMeasurer {
    fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
        let mut lines = Vec::new();
        let mut y = 0.0f32;
        let mut start = 0usize;
        let bytes = req.display.as_bytes();
        let mut idx = 0usize;
        loop {
            let rel_nl = bytes[start..].iter().position(|&b| b == b'\n');
            let end = rel_nl.map_or(bytes.len(), |r| start + r);
            let h = *self.heights.get(idx).unwrap_or(&req.style.line_px());
            let slice = &req.display[start..end];
            let mut x = 0.0f32;
            let mut clusters = Vec::new();
            let mut carets = vec![CaretStop { byte: start, side: CaretSide::Downstream, x: 0.0 }];
            for (rel, ch) in slice.char_indices() {
                let b0 = start + rel;
                let b1 = b0 + ch.len_utf8();
                let adv = if ch == '\t' { self.cell_w * 4.0 } else { self.cell_w };
                clusters.push(VisualCluster { bytes: b0..b1, x: x..x + adv });
                x += adv;
                carets.push(CaretStop { byte: b1, side: CaretSide::Downstream, x });
            }
            let line_end = if rel_nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText };
            lines.push(MeasuredLine {
                bytes: start..end,
                end: line_end,
                top: y,
                height: h,
                baseline: y + h * 0.75,
                advance: x,
                full_advance: x,
                clusters,
                carets,
            });
            y += h;
            idx += 1;
            let Some(r) = rel_nl else {
                break;
            };
            start += r + 1;
        }
        Some(MeasuredText { lines })
    }
}

#[test]
fn internal_scroll_false_omits_inner_scrollers_and_lets_outer_scroll_xy_own_both_axes() {
    struct S {
        src: String,
        edit: TextEdit,
        internal_scroll: bool,
    }

    let wide = format!("let wide = \"{}\";", "0123456789".repeat(16));
    let many_lines: String =
        (0..24).map(|i| if i == 2 { wide.clone() } else { format!("let row_{i:02} = {i};") }).collect::<Vec<_>>().join("\n");

    // 1. CodeView inside app-owned scroll_xy() viewport.
    fn view_code_view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().key("outer").size(220.0, 120.0).scroll_xy().child(
            CodeView::new(&s.src)
                .plain()
                .height(100.0)
                .internal_scroll(s.internal_scroll)
                .build(&k)
                .key("cv"),
        )
    }

    let mut rt_cv = Runtime::new(
        S { src: many_lines.clone(), edit: TextEdit::new(&many_lines), internal_scroll: false },
        view_code_view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_cv.frame(0.0);

    assert!(find(&rt_cv, "scroll-x").is_none(), "internal_scroll(false) omits inner scroll-x");
    assert!(find(&rt_cv, "scroll").is_none(), "internal_scroll(false) omits inner vertical scroll");
    let outer_cv = find(&rt_cv, "outer").unwrap().rect;
    let code_cv = find(&rt_cv, "code").unwrap().rect;
    assert!(
        code_cv[2] > outer_cv[2] * 2.0,
        "unwrapped CodeView expands to full natural width for outer scroll_xy: code={code_cv:?} outer={outer_cv:?}"
    );
    assert!(
        code_cv[3] > outer_cv[3] * 2.0,
        "CodeView expands vertically for outer scroll_xy even with height(): code={code_cv:?} outer={outer_cv:?}"
    );

    // Default internal_scroll(true) preserves existing inner scroll-x and scroll viewports.
    rt_cv.update(|s, _| s.internal_scroll = true);
    rt_cv.frame(0.0);
    assert!(find(&rt_cv, "scroll-x").is_some(), "internal_scroll(true) restores inner scroll-x");
    assert!(find(&rt_cv, "scroll").is_some(), "internal_scroll(true) restores inner vertical scroll");

    // 2. CodeEditor inside app-owned scroll_xy() viewport.
    fn view_code_editor(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().key("outer").size(220.0, 120.0).scroll_xy().child(
            CodeEditor::new(&s.edit)
                .plain()
                .max_height(100.0)
                .internal_scroll(s.internal_scroll)
                .on_edit(|st: &mut S| &mut st.edit)
                .build(&k)
                .key("ed"),
        )
    }

    let mut rt_ed = Runtime::new(
        S { src: many_lines.clone(), edit: TextEdit::new(&many_lines), internal_scroll: false },
        view_code_editor,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_ed.frame(0.0);

    assert!(find(&rt_ed, "scroll-x").is_none(), "CodeEditor internal_scroll(false) omits scroll-x");
    assert!(find(&rt_ed, "scroll").is_none(), "CodeEditor internal_scroll(false) omits vertical scroll");
    let outer_ed = find(&rt_ed, "outer").unwrap().rect;
    let input_ed = find(&rt_ed, "input").unwrap().rect;
    assert!(
        input_ed[2] > outer_ed[2] * 2.0,
        "unwrapped CodeEditor expands horizontally for outer scroll_xy: input={input_ed:?} outer={outer_ed:?}"
    );
    assert!(
        input_ed[3] > outer_ed[3] * 2.0,
        "CodeEditor expands vertically for outer scroll_xy: input={input_ed:?} outer={outer_ed:?}"
    );

    rt_ed.update(|s, _| s.internal_scroll = true);
    rt_ed.frame(0.0);
    assert!(find(&rt_ed, "scroll-x").is_some());
    assert!(find(&rt_ed, "scroll").is_some());
}

#[test]
fn layout_snapshot_uses_measured_line_bounds_and_binary_searches_variable_row_heights() {
    let style = TextStyle::new(13.0, 400.0).mono().lh(19.6);
    let src = "line0\nline1\nline2\nline3";

    // 1. Parley real vertical bounds match measure_line_metrics_with directly.
    let snap = CodeLayoutSnapshot::build(src, &[], CodeLayoutOptions::new(style));
    let expected = rune::text::measure_line_metrics_with(
        src,
        style,
        None,
        rune::text::RichLayoutOptions::new().direction(rune::Direction::Ltr),
    );
    assert_eq!(snap.visual_row_count(), expected.len());
    for (vr, m) in snap.visual_rows().iter().zip(&expected) {
        assert!((vr.y - m.block_min).abs() < 1e-4, "vr.y={} vs block_min={}", vr.y, m.block_min);
        assert!(
            (vr.height - (m.block_max - m.block_min)).abs() < 1e-4,
            "vr.height={} vs measured={}",
            vr.height,
            m.block_max - m.block_min
        );
    }

    // 2. Variable-height TextMeasurer populates distinct VisualRow & VisibleLineMetrics heights
    //    and visual_row_at_y / anchor round-trips stay exact across non-uniform rows.
    let mut ts = TextSystem::default()
        .with_measurer(Rc::new(VariableHeightMeasurer { heights: &[22.0, 31.0, 15.0, 27.0], cell_w: 8.0 }));
    let var_snap = lend(&mut ts, || {
        CodeLayoutSnapshot::build(
            src,
            &[],
            CodeLayoutOptions { pad_y: 6.0, ..CodeLayoutOptions::new(style) },
        )
    });
    assert_eq!(var_snap.visual_row_count(), 4);
    assert_eq!(var_snap.visual_rows()[0].y, 0.0);
    assert_eq!(var_snap.visual_rows()[0].height, 22.0);
    assert_eq!(var_snap.visual_rows()[1].y, 22.0);
    assert_eq!(var_snap.visual_rows()[1].height, 31.0);
    assert_eq!(var_snap.visual_rows()[2].y, 53.0);
    assert_eq!(var_snap.visual_rows()[2].height, 15.0);
    assert_eq!(var_snap.visual_rows()[3].y, 68.0);
    assert_eq!(var_snap.visual_rows()[3].height, 27.0);
    assert_eq!(var_snap.visible_line(1).unwrap().y, 22.0);
    assert_eq!(var_snap.visible_line(1).unwrap().height, 31.0);
    assert_eq!(var_snap.total_height(), 95.0);

    // visual_row_at_y binary-searches real row tops rather than dividing by constant line_height.
    assert_eq!(var_snap.visual_row_at_y(21.5).unwrap().source_line, 0);
    assert_eq!(var_snap.visual_row_at_y(22.0).unwrap().source_line, 1);
    assert_eq!(var_snap.visual_row_at_y(52.5).unwrap().source_line, 1);
    assert_eq!(var_snap.visual_row_at_y(53.0).unwrap().source_line, 2);
    assert_eq!(var_snap.visual_row_at_y(68.0).unwrap().source_line, 3);

    // Anchor capture & restore round-trip across non-uniform row heights.
    for sy in [6.0f32, 20.0, 28.0, 55.0, 62.0, 80.0] {
        let a = var_snap.anchor_at_scroll_y(sy);
        let back = var_snap.scroll_y_for_anchor(a);
        assert!((back - sy).abs() < 0.01, "sy={sy} anchor={a:?} back={back}");
    }

    // 3. Empty source falls back cleanly to synthetic style.line_px().
    let empty = CodeLayoutSnapshot::build("", &[], CodeLayoutOptions::new(style));
    assert_eq!(empty.visual_row_count(), 1);
    assert_eq!(empty.visual_rows()[0].y, 0.0);
    assert_eq!(empty.visual_rows()[0].height, style.line_px());
    assert_eq!(empty.total_height(), style.line_px());
}

#[test]
fn layout_snapshot_and_handle_expose_xy_position_for_bytes_tabs_cjk_wraps_and_folds() {
    let k = Kit::neutral(true);
    let style = k.ty.mono;

    // Empty source returns [0.0, 0.0].
    let empty = CodeLayoutSnapshot::build("", &[], CodeLayoutOptions::new(style));
    assert_eq!(empty.position_for_byte(0), [0.0, 0.0]);
    assert_eq!(empty.position_for_byte(99), [0.0, 0.0]);
    assert_eq!(empty.x_for_byte(0), 0.0);
    assert_eq!(empty.position_for_line_col(5, 5), [0.0, 0.0]);

    // Unwrapped source with wide line, tabs, CRLF, and CJK.
    let wide = format!("let prefix = \"{}\"; let target = 42;", "a".repeat(60));
    let src = format!("{wide}\n\t\tindented\r\n你好世界\nfooter");
    let snap = CodeLayoutSnapshot::build(&src, &[], CodeLayoutOptions::new(style));

    let target_byte = src.find("target").unwrap();
    let target_pos = snap.position_for_byte(target_byte);
    assert!(target_pos[0] > 300.0, "off-screen match must have large x: {target_pos:?}");
    assert_eq!(target_pos[1], snap.y_for_byte(target_byte));
    assert_eq!(snap.x_for_byte(target_byte), target_pos[0]);
    assert_eq!(snap.position_for_line_col(0, target_byte), target_pos);
    assert_eq!(snap.x_for_line_col(0, target_byte), target_pos[0]);

    // Line 1 starts with two tabs: column 0 -> 0.0, after 1 tab -> 4 cols, after 2 tabs -> 8 cols.
    let l1_x0 = snap.x_for_line_col(1, 0);
    let l1_x1 = snap.x_for_line_col(1, 1);
    let l1_x2 = snap.x_for_line_col(1, 2);
    let l1_end = snap.x_for_line_col(1, 999);
    assert_eq!(l1_x0, 0.0);
    assert!(l1_x1 > 0.0 && l1_x2 > l1_x1 && l1_end > l1_x2);
    assert!((l1_x2 - 2.0 * l1_x1).abs() < 0.5);
    assert_eq!(snap.position_for_line_col(1, 2)[1], snap.y_for_line_col(1, 2));

    // Line 2 CJK: mid-UTF-8 column floors cleanly and advances monotonically.
    let c0 = snap.x_for_line_col(2, 0);
    let c_mid = snap.x_for_line_col(2, 1);
    let c1 = snap.x_for_line_col(2, 3);
    let c2 = snap.x_for_line_col(2, 6);
    assert_eq!(c0, 0.0);
    assert_eq!(c_mid, 0.0);
    assert!(c1 > 0.0 && c2 > c1);

    // Wrapped continuation sub-row resets x to 0.0 at its start and advances within the sub-row.
    let wrapped = CodeLayoutSnapshot::build(
        &src,
        &[],
        CodeLayoutOptions { wrap_width: Some(120.0), wrap_anywhere: true, ..CodeLayoutOptions::new(style) },
    );
    let sub1 = wrapped.visual_rows()[1];
    assert_eq!(sub1.source_line, 0);
    assert_eq!(sub1.sub_row, 1);
    assert_eq!(wrapped.position_for_byte(sub1.byte_start), [0.0, sub1.y]);
    let sub1_inner = wrapped.position_for_byte(sub1.byte_start + 4);
    assert!(sub1_inner[0] > 0.0);
    assert_eq!(sub1_inner[1], sub1.y);

    // Collapsed fold: hidden body byte snaps to [0.0, header.y]; visible line after fold measures accurately.
    let folded = CodeLayoutSnapshot::build(
        &src,
        &[FoldRange::collapsed(0, 2)],
        CodeLayoutOptions::new(style),
    );
    let hidden_byte = folded.line_col_to_byte(1, 3);
    assert_eq!(folded.position_for_byte(hidden_byte), [0.0, folded.y_for_byte(0)]);
    let footer_start = src.find("footer").unwrap();
    let footer_mid = folded.position_for_byte(footer_start + 3);
    assert!(footer_mid[0] > 0.0);
    assert_eq!(footer_mid[1], folded.y_for_byte(footer_start));

    // CodeLayoutHandle forwards position_for_* / x_for_* cleanly (None before build, Some after).
    let handle = CodeLayoutHandle::new();
    assert_eq!(handle.position_for_byte(0), None);
    assert_eq!(handle.position_for_line_col(0, 0), None);
    assert_eq!(handle.x_for_byte(0), None);
    assert_eq!(handle.x_for_line_col(0, 0), None);

    let mut rt = Runtime::new(
        (src.clone(), handle.clone()),
        |s, _| {
            let k = Kit::neutral(true);
            CodeView::new(&s.0).layout_handle(&s.1).build(&k)
        },
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let live_pos = handle.snapshot().expect("snapshot published").position_for_byte(target_byte);
    assert!(live_pos[0] > 300.0, "live handle match x should be off-screen: {live_pos:?}");
    assert_eq!(handle.position_for_byte(target_byte), Some(live_pos));
    assert_eq!(handle.position_for_line_col(0, target_byte), Some(live_pos));
    assert_eq!(handle.x_for_byte(target_byte), Some(live_pos[0]));
    assert_eq!(handle.x_for_line_col(0, target_byte), Some(live_pos[0]));
}

#[test]
fn code_editor_padding_and_pad_y_match_code_view_with_zero_jump() {
    let src = "fn main() {\n    println!(\"hi\");\n}";

    let mut rt_cv = Runtime::new(
        (src.to_owned(), CodeLayoutHandle::new()),
        |s, _| {
            let k = Kit::neutral(true);
            CodeView::new(&s.0)
                .plain()
                .width(Some(260.0))
                .padding(16.0, 4.0)
                .active_line(Some(0))
                .layout_handle(&s.1)
                .build(&k)
                .key("cv")
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_cv.frame(0.0);

    let mut rt_ed = Runtime::new(
        (TextEdit::new(src), CodeLayoutHandle::new()),
        |s, _| {
            let k = Kit::neutral(true);
            CodeEditor::new(&s.0)
                .plain()
                .width(Some(260.0))
                .rows(3)
                .padding(16.0, 4.0)
                .layout_handle(&s.1)
                .on_edit(|st: &mut (TextEdit, CodeLayoutHandle)| &mut st.0)
                .build(&k)
                .key("ed")
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_ed.frame(0.0);

    let cv_code = find(&rt_cv, "code").unwrap().rect;
    let ed_input = find(&rt_ed, "input").unwrap().rect;
    assert!((cv_code[0] - ed_input[0]).abs() < 0.5, "x mismatch: cv={cv_code:?} ed={ed_input:?}");
    assert!((cv_code[1] - ed_input[1]).abs() < 0.5, "y mismatch: cv={cv_code:?} ed={ed_input:?}");

    let cv_pane = find(&rt_cv, "code-pane").unwrap().rect;
    let ed_pane = find(&rt_ed, "code-pane").unwrap().rect;
    assert!((ed_input[0] - (ed_pane[0] + 16.0)).abs() < 0.5);
    assert!((ed_input[1] - (ed_pane[1] + 4.0)).abs() < 0.5);
    assert!((cv_pane[0] - ed_pane[0]).abs() < 0.5);
    assert!((cv_pane[1] - ed_pane[1]).abs() < 0.5);
    assert_eq!(rt_ed.state.1.snapshot().unwrap().pad_y(), 4.0);

    // pad_y(0.0) keeps default PAD_X while zeroing vertical padding and clamps invalid values.
    let handle_zero = CodeLayoutHandle::new();
    let mut rt_zero = Runtime::new(
        (TextEdit::new("one"), handle_zero.clone()),
        |s, _| {
            let k = Kit::neutral(true);
            CodeEditor::new(&s.0)
                .plain()
                .rows(1)
                .pad_y(0.0)
                .layout_handle(&s.1)
                .build(&k)
        },
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_zero.frame(0.0);
    let pane0 = find(&rt_zero, "code-pane").unwrap().rect;
    let inp0 = find(&rt_zero, "input").unwrap().rect;
    assert!((inp0[0] - (pane0[0] + PAD_X)).abs() < 0.5);
    assert!((inp0[1] - pane0[1]).abs() < 0.5);
    assert_eq!(handle_zero.snapshot().unwrap().pad_y(), 0.0);

    // Default padding stays (PAD_X, PAD_Y).
    let handle_def = CodeLayoutHandle::new();
    let mut rt_def = Runtime::new(
        (TextEdit::new("one"), handle_def.clone()),
        |s, _| {
            let k = Kit::neutral(true);
            CodeEditor::new(&s.0).plain().layout_handle(&s.1).build(&k)
        },
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_def.frame(0.0);
    assert_eq!(handle_def.snapshot().unwrap().pad_y(), PAD_Y);
    assert_eq!(handle_def.snapshot().unwrap().scroll_y_for_anchor(SourceAnchor::at_line(0)), PAD_Y);
}

#[test]
fn code_editor_explicit_wrap_width_aligns_gutter_and_snapshot_on_first_frame() {
    struct S {
        code: TextEdit,
        outer_w: f32,
        shared_gutter: f32,
        text_w: f32,
        layout: CodeLayoutHandle,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .plain()
            .pad_y(0.0)
            .width(Some(s.outer_w))
            .first_line(10_001)
            .gutter_width(s.shared_gutter)
            .wrap_anywhere(true)
            .wrap_width(Some(s.text_w))
            .layout_handle(&s.layout)
            .on_edit(|st: &mut S| &mut st.code)
            .build(&k)
    }

    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let shared_gutter = gutter_width_for_lines(100_000, style);
    let outer_w = 240.0;
    let text_w = outer_w - shared_gutter - 2.0 * PAD_X;
    let src = format!("{}\nline_two", "m".repeat(80));
    let layout = CodeLayoutHandle::new();

    let mut rt = Runtime::new(
        S { code: TextEdit::new(&src), outer_w, shared_gutter, text_w, layout: layout.clone() },
        view,
        (280.0, 260.0),
        Env::new(true, 1.0),
    );
    // Single frame only: explicit wrap_width aligns gutter & snapshot on Frame 0; the follow-up
    // frame delivers the positive layout callback (live-only) to confirm is_wrap_settled().
    rt.frame(0.0);

    let gutter = find_text(&rt, "gutter-numbers");
    assert!(gutter.starts_with("10001\n\n"), "first frame must already align: {gutter:?}");
    assert!(gutter.ends_with("\n10002"));
    let snap = layout.snapshot().unwrap();
    assert_eq!(snap.wrap_width(), Some(text_w));
    assert!(snap.visible_line(0).unwrap().visual_row_count >= 3);
    rt.frame(1.0 / 60.0);
    assert!(layout.is_wrap_settled(), "explicit wrap_width settles CodeLayoutHandle once layout confirms width");
}

#[test]
fn code_editor_text_highlights_compose_with_matching_bracket_highlights() {
    struct S {
        code: TextEdit,
        match_brackets: bool,
        disabled: bool,
    }

    let search_color = Color::p3(0.95, 0.72, 0.12).alpha(0.45);
    let active_search = Color::p3(0.20, 0.75, 0.35).alpha(0.55);

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let search_color = Color::p3(0.95, 0.72, 0.12).alpha(0.45);
        let active_search = Color::p3(0.20, 0.75, 0.35).alpha(0.55);
        let mut ed = CodeEditor::new(&s.code)
            .width(Some(320.0))
            .highlight_matching_brackets(s.match_brackets)
            .text_highlight(TextHighlight::new(0..2, search_color))
            .text_highlights([TextHighlight::new(3..7, active_search)])
            .on_edit(|st: &mut S| &mut st.code);
        if s.disabled {
            ed = ed.state(State::Disabled);
        }
        ed.build(&k)
    }

    // Caret right next to '(' so matching brackets '(' and ')' also emit 2 bracket highlights.
    let mut edit = TextEdit::new("fn main() {}");
    edit.set_caret(7);

    let mut rt = Runtime::new(
        S { code: edit, match_brackets: true, disabled: false },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    let snap_both = rt.frame_snapshot(0.0).snapshot;
    let fills_both = highlight_fills(&snap_both);
    assert!(
        fills_both.len() >= 4,
        "expected 2 caller highlights + 2 matching-bracket highlights, got {}",
        fills_both.len()
    );
    assert!(
        fills_both.iter().any(|(c, _)| (c.r - search_color.r).abs() < 0.05 && (c.g - search_color.g).abs() < 0.05),
        "missing first caller text_highlight: {fills_both:?}"
    );
    assert!(
        fills_both.iter().any(|(c, _)| (c.r - active_search.r).abs() < 0.05 && (c.g - active_search.g).abs() < 0.05),
        "missing second caller text_highlights entry: {fills_both:?}"
    );

    // Disabling matching brackets keeps the 2 caller highlights intact.
    rt.update(|s, _| s.match_brackets = false);
    let snap_user_only = rt.frame_snapshot(0.0).snapshot;
    let fills_user_only = highlight_fills(&snap_user_only);
    assert_eq!(fills_user_only.len(), 2, "expected only caller highlights: {fills_user_only:?}");

    // Disabled editor still renders caller-supplied highlights while suppressing bracket matching.
    rt.update(|s, _| {
        s.match_brackets = true;
        s.disabled = true;
    });
    let snap_disabled = rt.frame_snapshot(0.0).snapshot;
    let fills_disabled = highlight_fills(&snap_disabled);
    assert_eq!(fills_disabled.len(), 2, "disabled editor keeps caller highlights: {fills_disabled:?}");
}

fn push_clips(snap: &FrameSnapshot) -> Vec<[f32; 4]> {
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::PushClip(rb) => Some(rb.rect),
            _ => None,
        })
        .collect()
}

fn has_rounded_clip(snap: &FrameSnapshot) -> bool {
    snap.commands
        .iter()
        .any(|cmd| matches!(cmd, PaintCommand::PushClip(rb) if rb.radii.iter().any(|&r| r > 0.0)))
}

fn has_surface_fill(snap: &FrameSnapshot) -> bool {
    snap.commands
        .iter()
        .any(|cmd| matches!(cmd, PaintCommand::Fill { role: "surface", .. }))
}

#[test]
fn non_plain_internal_scroll_false_avoids_root_clip_for_overflowing_code_view_and_editor() {
    struct S {
        src: String,
        edit: TextEdit,
        internal_scroll: bool,
    }

    let wide = format!("let wide = \"{}\";", "0123456789".repeat(16));
    let many_lines: String = (0..24)
        .map(|i| if i == 2 { wide.clone() } else { format!("let row_{i:02} = {i};") })
        .collect::<Vec<_>>()
        .join("\n");

    // 1. Non-plain CodeView inside an external scroll_xy() viewport.
    fn view_non_plain_code_view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().key("outer").size(220.0, 120.0).scroll_xy().child(
            CodeView::new(&s.src)
                .width(Some(220.0))
                .height(100.0)
                .internal_scroll(s.internal_scroll)
                .build(&k)
                .key("cv"),
        )
    }

    let mut rt_cv = Runtime::new(
        S { src: many_lines.clone(), edit: TextEdit::new(&many_lines), internal_scroll: false },
        view_non_plain_code_view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    let snap_cv_off = rt_cv.frame_snapshot(0.0).snapshot;
    assert!(find(&rt_cv, "scroll-x").is_none());
    assert!(find(&rt_cv, "scroll").is_none());
    let outer_cv = find(&rt_cv, "outer").unwrap().rect;
    let code_cv = find(&rt_cv, "code").unwrap().rect;
    assert!(
        code_cv[2] > outer_cv[2] * 2.0 && code_cv[3] > outer_cv[3] * 2.0,
        "non-plain CodeView overflows into outer scroll_xy: code={code_cv:?} outer={outer_cv:?}"
    );
    assert!(has_surface_fill(&snap_cv_off), "non-plain CodeView still paints surface chrome");
    assert!(
        !has_rounded_clip(&snap_cv_off),
        "non-plain CodeView with internal_scroll(false) must not clip its rounded root"
    );
    assert_eq!(
        push_clips(&snap_cv_off).len(),
        1,
        "only outer scroll_xy viewport may clip when CodeView internal_scroll(false): {:?}",
        push_clips(&snap_cv_off)
    );

    rt_cv.update(|s, _| s.internal_scroll = true);
    let snap_cv_on = rt_cv.frame_snapshot(0.0).snapshot;
    assert!(find(&rt_cv, "scroll-x").is_some());
    assert!(find(&rt_cv, "scroll").is_some());
    assert!(
        has_rounded_clip(&snap_cv_on),
        "non-plain CodeView with internal_scroll(true) restores rounded root clip"
    );

    // 2. Non-plain CodeEditor inside an external scroll_xy() viewport.
    fn view_non_plain_code_editor(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().key("outer").size(220.0, 120.0).scroll_xy().child(
            CodeEditor::new(&s.edit)
                .width(Some(220.0))
                .max_height(100.0)
                .internal_scroll(s.internal_scroll)
                .on_edit(|st: &mut S| &mut st.edit)
                .build(&k)
                .key("ed"),
        )
    }

    let mut rt_ed = Runtime::new(
        S { src: many_lines.clone(), edit: TextEdit::new(&many_lines), internal_scroll: false },
        view_non_plain_code_editor,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    let snap_ed_off = rt_ed.frame_snapshot(0.0).snapshot;
    assert!(find(&rt_ed, "scroll-x").is_none());
    assert!(find(&rt_ed, "scroll").is_none());
    let outer_ed = find(&rt_ed, "outer").unwrap().rect;
    let input_ed = find(&rt_ed, "input").unwrap().rect;
    assert!(
        input_ed[2] > outer_ed[2] * 2.0 && input_ed[3] > outer_ed[3] * 2.0,
        "non-plain CodeEditor overflows into outer scroll_xy: input={input_ed:?} outer={outer_ed:?}"
    );
    assert!(has_surface_fill(&snap_ed_off), "non-plain CodeEditor still paints surface chrome");
    assert!(
        !has_rounded_clip(&snap_ed_off),
        "non-plain CodeEditor with internal_scroll(false) must not clip its rounded root"
    );
    assert_eq!(
        push_clips(&snap_ed_off).len(),
        1,
        "only outer scroll_xy viewport may clip when CodeEditor internal_scroll(false): {:?}",
        push_clips(&snap_ed_off)
    );

    rt_ed.update(|s, _| s.internal_scroll = true);
    let snap_ed_on = rt_ed.frame_snapshot(0.0).snapshot;
    assert!(find(&rt_ed, "scroll-x").is_some());
    assert!(find(&rt_ed, "scroll").is_some());
    assert!(
        has_rounded_clip(&snap_ed_on),
        "non-plain CodeEditor with internal_scroll(true) restores rounded root clip"
    );
}

#[test]
fn layout_snapshot_retains_build_measurer_for_out_of_scope_position_queries() {
    let style = TextStyle::new(13.0, 400.0).mono().lh(19.6);
    let src = "abcdef\n\txy";

    let mut ts_a = TextSystem::default()
        .with_measurer(Rc::new(VariableHeightMeasurer { heights: &[22.0, 31.0], cell_w: 17.5 }));
    let engine_snap = CodeLayoutSnapshot::build(src, &[], CodeLayoutOptions::new(style));
    let engine_x3 = engine_snap.x_for_byte(3);
    let snap_a = lend(&mut ts_a, || CodeLayoutSnapshot::build(src, &[], CodeLayoutOptions::new(style)));

    // Outside the originating lend() scope, snap_a must still measure with ts_a's measurer.
    assert_eq!(snap_a.position_for_byte(3), [52.5, 0.0]);
    assert_eq!(snap_a.x_for_line_col(1, 1), 70.0);
    assert_eq!(snap_a.position_for_line_col(1, 2), [87.5, 22.0]);

    // Inside a different lend() scope with another measurer, both snap_a and engine_snap stay
    // bound to the measurers that built them.
    let mut ts_b = TextSystem::default()
        .with_measurer(Rc::new(VariableHeightMeasurer { heights: &[18.0, 18.0], cell_w: 29.0 }));
    lend(&mut ts_b, || {
        assert_eq!(snap_a.x_for_byte(3), 52.5);
        assert_eq!(snap_a.position_for_line_col(1, 2), [87.5, 22.0]);
        assert_eq!(engine_snap.x_for_byte(3).to_bits(), engine_x3.to_bits());
    });

    // Live Runtime::with_text + CodeLayoutHandle queried after frame() returns keeps the same
    // custom measurer.
    let handle = CodeLayoutHandle::new();
    let ts_rt = TextSystem::default()
        .with_measurer(Rc::new(VariableHeightMeasurer { heights: &[20.0, 24.0], cell_w: 19.0 }));
    let mut rt = Runtime::with_text(
        (src.to_owned(), handle.clone()),
        |s, _| {
            let k = Kit::neutral(true);
            CodeView::new(&s.0).layout_handle(&s.1).build(&k)
        },
        (240.0, 160.0),
        Env::new(true, 1.0),
        ts_rt,
    );
    rt.frame(0.0);
    assert_eq!(handle.position_for_byte(4), Some([76.0, 0.0]));
    assert_eq!(handle.position_for_line_col(1, 2), Some([95.0, 20.0]));
}
