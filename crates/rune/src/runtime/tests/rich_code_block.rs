//! Layout, painting, line-number gutter, wrapped line numbering, and hit-test/caret/selection
//! alignment tests for `Block::Code` spacing and line numbers (`CodeBlockStyle`,
//! `El::code_line_numbers`, `El::code_padding`, `El::code_spacing`).

use crate::text::Affinity;

use super::*;
use crate::el::{col, text_input};
use crate::{Block, CodeBlockStyle, Color, RichStyle, TextEdit, TextStyle};

struct CodeApp {
    edit: TextEdit,
    style: CodeBlockStyle,
    width: f32,
    height: f32,
    code_bg: Color,
}

impl CodeApp {
    fn new(edit: TextEdit, style: CodeBlockStyle) -> Self {
        Self {
            edit,
            style,
            width: 320.0,
            height: 260.0,
            code_bg: Color { r: 0.12, g: 0.28, b: 0.52, a: 0.9 },
        }
    }
}

fn code_view(s: &CodeApp, _: &mut Cx<CodeApp>) -> El {
    let body = TextStyle::new(14.0, 400.0);
    col().size(s.width, s.height).child(
        text_input(&s.edit, body)
            .key("editor")
            .label("Editor")
            .size(s.width, s.height)
            .color(Color::WHITE)
            .rich_style(RichStyle {
                code_block_bg: s.code_bg,
                ..RichStyle::default()
            })
            .code_block_style(s.style)
            .on_edit(|s: &mut CodeApp| &mut s.edit),
    )
}

fn editor_node(rt: &Runtime<CodeApp>) -> &Node {
    rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("editor")).expect("editor node")
}

#[test]
fn rich_code_block_padding_and_spacing_layout_and_background_geometry() {
    let text = "Before\nlet x = 1;\nlet y = 2;\nAfter";
    let blocks = vec![Block::Paragraph, Block::Code, Block::Code, Block::Paragraph];

    // 1. Default style keeps legacy indent (11 pt at 14 pt body), 0 outer margin, 2 pt bg overhang.
    let mut def_rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts(text, vec![], blocks.clone()), CodeBlockStyle::DEFAULT),
        code_view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    def_rt.frame(0.0);
    let def_node = editor_node(&def_rt);
    let def_spec = def_node.text().unwrap();
    let def_flow = def_node.text_layout().unwrap().view();
    let def_lines = def_flow.block_lines(def_spec.style.line_px());
    assert_eq!(def_lines.len(), 4);
    let def_top_gap = def_lines[1].top - def_lines[0].bottom;
    let def_inner_gap = def_lines[2].top - def_lines[1].bottom;
    let def_bot_gap = def_lines[3].top - def_lines[2].bottom;
    assert!(def_top_gap.abs() <= 1.0, "default has no extra top gap, got {def_top_gap}");
    assert!(def_bot_gap.abs() <= 1.0, "default has no extra bottom gap, got {def_bot_gap}");
    let def_code_x = def_flow.caret("Before\n".len(), Affinity::Downstream, 1.5).x0 as f32;
    assert_eq!(def_code_x, Block::Code.indent_pt(14.0).round());

    // 2. Explicit padding (16, 10) and outer vertical spacing (8) shift layout, height, and bg rect.
    let spaced_style = CodeBlockStyle::new().padding(16.0, 10.0).spacing(8.0);
    let mut rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts(text, vec![], blocks), spaced_style),
        code_view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let node = editor_node(&rt);
    let spec = node.text().unwrap();
    let flow = node.text_layout().unwrap().view();
    let lines = flow.block_lines(spec.style.line_px());
    assert_eq!(lines.len(), 4);

    // Top gap adds margin_y (8) + pad_y (10) = 18; interior code lines add 0; bottom gap adds 18.
    let top_delta = (lines[1].top - lines[0].bottom) - def_top_gap;
    let inner_delta = (lines[2].top - lines[1].bottom) - def_inner_gap;
    let bot_delta = (lines[3].top - lines[2].bottom) - def_bot_gap;
    assert!((top_delta - 18.0).abs() < 0.01, "expected top gap delta 18.0, got {top_delta}");
    assert!(inner_delta.abs() < 0.01, "contiguous code lines should add 0 gap, got {inner_delta}");
    assert!((bot_delta - 18.0).abs() < 0.01, "expected bottom gap delta 18.0, got {bot_delta}");

    // Total laid-out height grows by 2 * (margin_y + pad_y) = 36.0.
    let height_delta = flow.height() - def_flow.height();
    assert!((height_delta - 36.0).abs() < 0.5, "expected height delta 36.0, got {height_delta}");

    // Code text starts at pad_x = 16.0.
    let code_x = flow.caret("Before\n".len(), Affinity::Downstream, 1.5).x0 as f32;
    assert_eq!(code_x, 16.0, "code caret x should match configured pad_x");

    // Painted code background rect spans [lines[1].top - 10, lines[2].bottom + 10], leaving 8 px margin.
    let bg = rt
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.rect[2] >= 200.0 && q.fill[2] > q.fill[0] + 0.1)
        .expect("code block background rect");
    let expected_bg_top = lines[1].top - 10.0;
    let expected_bg_bot = lines[2].bottom + 10.0;
    assert!((bg.rect[1] - expected_bg_top).abs() < 0.5, "bg top {} != {expected_bg_top}", bg.rect[1]);
    assert!(
        ((bg.rect[1] + bg.rect[3]) - expected_bg_bot).abs() < 0.5,
        "bg bot {} != {expected_bg_bot}",
        bg.rect[1] + bg.rect[3]
    );
    assert!(((bg.rect[1] - lines[0].bottom) - (def_top_gap + 8.0)).abs() < 0.5, "outer top margin should be 8 px");
    assert!(((lines[3].top - (bg.rect[1] + bg.rect[3])) - (def_bot_gap + 8.0)).abs() < 0.5, "outer bottom margin should be 8 px");
}

#[test]
fn rich_code_block_line_numbers_gutter_glyphs_divider_and_colors() {
    let text = "fn main() {\n    println!(\"hi\");\n}";
    let blocks = vec![Block::Code; 3];
    let num_color = Color { r: 0.9, g: 0.35, b: 0.15, a: 1.0 };
    let div_color = Color { r: 0.15, g: 0.85, b: 0.45, a: 1.0 };
    let style = CodeBlockStyle::new()
        .line_numbers(true)
        .padding(12.0, 8.0)
        .spacing(6.0)
        .line_number_color(num_color)
        .gutter_divider(div_color);

    let mut rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts(text, vec![], blocks.clone()), style),
        code_view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let node = editor_node(&rt);
    let flow = node.text_layout().unwrap().view();
    let geom = style.layout().line_geometry(14.0, 1.0, crate::text::code_digits_for_count(3));
    let div_x = geom.divider_x.expect("divider_x when line_numbers is true");
    assert!(geom.number_right_x > 12.0 && div_x > geom.number_right_x && geom.text_x > div_x);

    // Every line's caret x0 sits cleanly at geom.text_x (right of the gutter and divider).
    for offset in [0, "fn main() {\n".len(), "fn main() {\n    println!(\"hi\");\n".len()] {
        let cx = flow.caret(offset, Affinity::Downstream, 1.5).x0 as f32;
        assert_eq!(cx, geom.text_x, "caret at byte {offset} should start at geom.text_x");
    }

    // Gutter divider rect is emitted at div_x, 1px wide, spanning the background height.
    let bg = rt
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.rect[2] >= 200.0 && q.fill[2] > q.fill[0] + 0.1)
        .expect("code block background rect");
    let divider = rt
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && (q.rect[2] - 1.0).abs() < 0.5 && q.fill[1] > q.fill[0] + 0.3)
        .expect("gutter divider rect");
    assert!((divider.rect[0] - div_x).abs() < 0.5, "divider x {} != {div_x}", divider.rect[0]);
    assert!((divider.rect[1] - bg.rect[1]).abs() < 0.5, "divider top matches bg top");
    assert!((divider.rect[3] - bg.rect[3]).abs() < 0.5, "divider height matches bg height");

    // Line-number glyphs tinted in num_color sit inside [12.0, number_right_x], strictly left of divider.
    let gutter_glyphs: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Glyph) && q.fill[0] > q.fill[1] + 0.3 && q.fill[0] > q.fill[2] + 0.3)
        .collect();
    assert_eq!(gutter_glyphs.len(), 3, "3 single-digit line numbers ('1', '2', '3') -> 3 gutter glyphs");
    for g in &gutter_glyphs {
        assert!(g.rect[0] >= 12.0 - 1.0, "gutter glyph left {} inside pad_x", g.rect[0]);
        assert!(
            g.rect[0] + g.rect[2] <= geom.number_right_x + 1.5,
            "gutter glyph right {} <= number_right_x {}",
            g.rect[0] + g.rect[2],
            geom.number_right_x
        );
        assert!(g.rect[0] + g.rect[2] < div_x, "gutter glyph must stay left of divider");
    }

    // All code body glyphs (white ink) sit strictly to the right of the divider (>= geom.text_x).
    let code_glyphs: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Glyph) && q.fill[0] > 0.95 && q.fill[1] > 0.95 && q.fill[2] > 0.95)
        .collect();
    assert!(!code_glyphs.is_empty(), "expected code body glyphs");
    for g in &code_glyphs {
        assert!(
            g.rect[0] >= geom.text_x - 2.0,
            "code glyph left {} must stay right of geom.text_x {}",
            g.rect[0],
            geom.text_x
        );
    }

    // Passing Color::TRANSPARENT hides the gutter divider while preserving line-number glyphs.
    let no_div = style.gutter_divider(Color::TRANSPARENT);
    let mut rt_no_div = Runtime::new(
        CodeApp::new(TextEdit::from_parts(text, vec![], blocks), no_div),
        code_view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt_no_div.frame(0.0);
    let has_div = rt_no_div
        .instances
        .iter()
        .any(|q| q.kind() == Some(crate::render::Kind::Rect) && (q.rect[2] - 1.0).abs() < 0.5 && (q.rect[0] - div_x).abs() < 1.0);
    assert!(!has_div, "Color::TRANSPARENT should suppress the gutter divider");
    let num_glyphs_no_div = rt_no_div
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Glyph) && q.fill[0] > q.fill[1] + 0.3 && q.fill[0] > q.fill[2] + 0.3)
        .count();
    assert_eq!(num_glyphs_no_div, 3, "line numbers still emit without a divider");
}

#[test]
fn rich_code_block_wrapped_lines_number_once_per_logical_line() {
    let long_line = "let very_long_identifier_name = compute_something(first_arg, second_arg, third_arg);";
    let text = format!("{long_line}\nlet short = 1;");
    let blocks = vec![Block::Code, Block::Code];
    let num_color = Color { r: 0.9, g: 0.35, b: 0.15, a: 1.0 };
    let style = CodeBlockStyle::new()
        .line_numbers(true)
        .padding(10.0, 6.0)
        .line_number_color(num_color);

    let mut app = CodeApp::new(TextEdit::from_parts(&text, vec![], blocks), style);
    app.width = 200.0;
    let mut rt = Runtime::new(app, code_view, (200.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let node = editor_node(&rt);
    let spec = node.text().unwrap();
    let flow = node.text_layout().unwrap().view();
    let blines = flow.block_lines(spec.style.line_px());
    assert!(
        blines.len() >= 3,
        "long code line should soft-wrap so total visual lines >= 3, got {}",
        blines.len()
    );

    // Wrapped continuation visual lines remain indented at geom.text_x.
    let geom = style.layout().line_geometry(14.0, 1.0, crate::text::code_digits_for_count(2));
    let mut seen_wrapped_row = false;
    for byte in 0..long_line.len() {
        let bb = flow.caret(byte, Affinity::Downstream, 1.5);
        assert!(
            bb.x0 as f32 >= geom.text_x - 0.5,
            "byte {byte} caret x {} fell into gutter (< {})",
            bb.x0,
            geom.text_x
        );
        if bb.y0 as f32 > blines[0].bottom - 1.0 {
            seen_wrapped_row = true;
        }
    }
    assert!(seen_wrapped_row, "expected caret positions on wrapped continuation visual line");

    // Exactly 2 line-number glyphs ('1' and '2'), one per logical line — NOT on wrapped visual lines.
    let mut gutter_ys: Vec<i32> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Glyph) && q.fill[0] > q.fill[1] + 0.3 && q.fill[0] > q.fill[2] + 0.3)
        .map(|q| q.rect[1].round() as i32)
        .collect();
    gutter_ys.sort_unstable();
    gutter_ys.dedup();
    assert_eq!(
        gutter_ys.len(),
        2,
        "wrapped 2-paragraph code block must draw exactly 2 line numbers, got y rows: {gutter_ys:?}"
    );
    // Line 1 sits near visual line 0; line 2 sits near the last visual line (skipping continuation lines).
    assert!((gutter_ys[0] as f32 - blines[0].top).abs() < 10.0);
    assert!((gutter_ys[1] as f32 - blines.last().unwrap().top).abs() < 10.0);
}

#[test]
fn rich_code_block_hit_test_drag_selection_and_caret_alignment() {
    let text = "Header\nalpha beta\ngamma delta\nFooter";
    let blocks = vec![Block::Paragraph, Block::Code, Block::Code, Block::Paragraph];
    let style = CodeBlockStyle::new().line_numbers(true).padding(14.0, 10.0).spacing(8.0);
    let mut rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts(text, vec![], blocks), style),
        code_view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (line1_start, line2_start, footer_start) = (
        "Header\n".len(),
        "Header\nalpha beta\n".len(),
        "Header\nalpha beta\ngamma delta\n".len(),
    );
    let geom = style.layout().line_geometry(14.0, 1.0, crate::text::code_digits_for_count(2));

    // Collect exact character click targets from laid-out caret boxes inside the code block.
    type ClickTargets = (Vec<(f32, f32, usize)>, f32, f32, ((f32, f32), (f32, f32)));
    let (char_targets, line2_y, code_bot_pad_y, beta_drag): ClickTargets = {
        let node = editor_node(&rt);
        let spec = node.text().unwrap();
        let flow = node.text_layout().unwrap().view();
        let blines = flow.block_lines(spec.style.line_px());
        let mut targets = Vec::new();
        for (start, end) in [(line1_start, line1_start + "alpha beta".len()), (line2_start, line2_start + "gamma delta".len())] {
            for b in start..end {
                let bb0 = flow.caret(b, Affinity::Downstream, 0.0);
                let bb1 = flow.caret(b + 1, Affinity::Downstream, 0.0);
                assert!(bb0.x0 as f32 >= geom.text_x - 0.5);
                // Click in the leading quarter of character b -> lands at byte b.
                let click_x = (bb0.x0 + (bb1.x0 - bb0.x0) * 0.25) as f32;
                let click_y = ((bb0.y0 + bb0.y1) * 0.5) as f32;
                targets.push((click_x, click_y, b));
            }
        }
        let b_start = line1_start + "alpha ".len();
        let b_end = line1_start + "alpha beta".len();
        let bb_start = flow.caret(b_start, Affinity::Downstream, 0.0);
        let bb_end = flow.caret(b_end, Affinity::Downstream, 0.0);
        let drag_y = ((bb_start.y0 + bb_start.y1) * 0.5) as f32;
        (
            targets,
            (blines[2].top + blines[2].bottom) * 0.5,
            blines[2].bottom + 4.0, // inside the 10px bottom code padding
            ((bb_start.x0 as f32 + 0.5, drag_y), (bb_end.x0 as f32 + 0.5, drag_y)),
        )
    };

    // 1. Clicking every character on both code lines places the caret at that exact byte offset.
    for (x, y, expected_byte) in char_targets {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(
            rt.state.edit.range(),
            (expected_byte, expected_byte),
            "click at ({x:.1}, {y:.1}) should land at byte {expected_byte}"
        );
    }

    // 2. Clicking inside the left gutter on line 2 clamps cleanly to line 2's start byte.
    rt.pointer_down(4.0, line2_y);
    rt.pointer_up(4.0, line2_y);
    rt.frame(0.2);
    assert_eq!(rt.state.edit.range(), (line2_start, line2_start), "gutter click lands at code line start");

    // 3. Clicking inside the code block's bottom padding hits the last code line, not Footer.
    rt.pointer_down(geom.text_x + 2.0, code_bot_pad_y);
    rt.pointer_up(geom.text_x + 2.0, code_bot_pad_y);
    rt.frame(0.3);
    assert!(
        rt.state.edit.focus >= line2_start && rt.state.edit.focus < footer_start,
        "bottom padding click should stay in last code line, got byte {}",
        rt.state.edit.focus
    );

    // 4. Drag-selecting "beta" inside the line-numbered code block selects exact text and paints
    //    its selection rect strictly to the right of the gutter.
    let ((dx0, dy0), (dx1, dy1)) = beta_drag;
    rt.pointer_down(dx0, dy0);
    rt.pointer_move(dx1, dy1);
    rt.pointer_up(dx1, dy1);
    rt.frame(0.4);
    assert_eq!(rt.state.edit.selected(), "beta");

    let node = editor_node(&rt);
    let flow = node.text_layout().unwrap().view();
    let (sa, sb) = rt.state.edit.range();
    let boxes = flow.range_boxes(sa, sb, false);
    assert_eq!(boxes.len(), 1);
    assert!(
        boxes[0].0.x0 as f32 > geom.text_x,
        "selection rect x0 {} should lie strictly past gutter text_x {}",
        boxes[0].0.x0,
        geom.text_x
    );
}

#[test]
fn rich_code_block_single_line_empty_and_multi_run_digit_scaling() {
    // 1. Single-line (no newline) Block::Code still honours vertical padding, spacing & line numbers.
    let style = CodeBlockStyle::new().line_numbers(true).padding(12.0, 10.0).spacing(6.0);
    let mut single_rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts("let solo = 42;", vec![], vec![Block::Code]), style),
        code_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    single_rt.frame(0.0);
    let s_node = editor_node(&single_rt);
    let s_flow = s_node.text_layout().unwrap().view();
    let s_lines = s_flow.block_lines(14.0 * 1.35);
    assert_eq!(s_lines.len(), 1);
    assert!((s_lines[0].top - 16.0).abs() < 0.5, "single-line code top = margin(6) + pad_y(10) = 16");
    let geom_2 = style.layout().line_geometry(14.0, 1.0, 2);
    assert_eq!(s_flow.caret(0, Affinity::Downstream, 1.5).x0 as f32, geom_2.text_x);

    // 2. Empty Block::Code field places caret past the gutter and below margin + pad_y.
    let mut empty_rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts("", vec![], vec![Block::Code]), style),
        code_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    empty_rt.frame(0.0);
    let e_flow = editor_node(&empty_rt).text_layout().unwrap().view();
    let e_bb = e_flow.caret(0, Affinity::Downstream, 1.5);
    assert_eq!(e_bb.x0 as f32, geom_2.text_x, "empty code block caret x aligns with gutter");
    assert!((e_bb.y0 as f32 - 16.0).abs() < 0.5, "empty code block caret y honours margin + pad_y");

    // 3. Two separate code runs (2 lines vs 105 lines) scale gutter width independently (2 vs 3 digits).
    let mut lines = vec!["a", "b", "between"];
    let mut blocks = vec![Block::Code, Block::Code, Block::Paragraph];
    for _ in 0..105 {
        lines.push("x");
        blocks.push(Block::Code);
    }
    let multi = lines.join("\n");
    let second_run_byte = "a\nb\nbetween\n".len();
    let mut multi_rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts(&multi, vec![], blocks), style),
        code_view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    multi_rt.frame(0.0);
    let m_flow = editor_node(&multi_rt).text_layout().unwrap().view();
    let x_run1 = m_flow.caret(0, Affinity::Downstream, 1.5).x0 as f32;
    let x_run2 = m_flow.caret(second_run_byte, Affinity::Downstream, 1.5).x0 as f32;
    let geom_3 = style.layout().line_geometry(14.0, 1.0, 3);
    assert_eq!(x_run1, geom_2.text_x, "2-line run uses 2-digit gutter");
    assert_eq!(x_run2, geom_3.text_x, "105-line run widens to 3-digit gutter");
    assert!(x_run2 > x_run1, "3-digit gutter must be wider than 2-digit gutter");

    // 4. Chained El::code_* builders match CodeBlockStyle identically.
    fn chained_view(s: &CodeApp, _: &mut Cx<CodeApp>) -> El {
        col().size(s.width, s.height).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("editor")
                .size(s.width, s.height)
                .code_line_numbers(true)
                .code_padding(12.0, 10.0)
                .code_spacing(6.0)
                .on_edit(|s: &mut CodeApp| &mut s.edit),
        )
    }
    let mut chained_rt = Runtime::new(
        CodeApp::new(TextEdit::from_parts("let solo = 42;", vec![], vec![Block::Code]), CodeBlockStyle::DEFAULT),
        chained_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    chained_rt.frame(0.0);
    let c_flow = editor_node(&chained_rt).text_layout().unwrap().view();
    assert_eq!(c_flow.caret(0, Affinity::Downstream, 1.5), s_flow.caret(0, Affinity::Downstream, 1.5));
    assert_eq!(c_flow.height(), s_flow.height());
}
