//! Headless and unit tests for [`GutterLineFill`], [`LineFill`] accessors, and opt-in
//! `line_fills_include_gutter` full-bleed alignment across `CodeEditor`, `CodeView`, and
//! `LineNumberGutter`.

use std::cell::RefCell;
use std::rc::Rc;

use rune::text::{
    CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, TextMeasureRequest, TextMeasurer, TextSystem,
    VisualCluster,
};
use rune::{Color, Cx, El, Env, FrameSnapshot, LineFill, PaintCommand, Runtime, TextEdit, col};

use super::plan::{GutterPlanCache, plan_cache_slot};
use super::{GUTTER_PAD_X, GutterLineFill, LineNumberGutter, gutter_width_for_lines};
use crate::Kit;
use crate::code_editor::{CodeEditor, CodeView, FoldRange, PAD_Y, source_line_starts};

const RED: Color = Color { r: 0.92, g: 0.18, b: 0.18, a: 1.0 };
const GREEN: Color = Color { r: 0.14, g: 0.78, b: 0.34, a: 1.0 };
const BLUE: Color = Color { r: 0.22, g: 0.50, b: 0.96, a: 1.0 };
const AMBER: Color = Color { r: 0.95, g: 0.72, b: 0.14, a: 1.0 };
const VIOLET: Color = Color { r: 0.68, g: 0.32, b: 0.94, a: 1.0 };
const BG_ADD: Color = Color { r: 0.14, g: 0.78, b: 0.34, a: 0.18 };
const BG_ERR: Color = Color { r: 0.92, g: 0.18, b: 0.18, a: 0.20 };

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn keys_with_prefix<S: 'static>(rt: &Runtime<S>, prefix: &str) -> Vec<rune::runtime::ElementInfo> {
    rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(prefix))).collect()
}

fn approx_color(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 0.03 && (a.g - b.g).abs() < 0.03 && (a.b - b.b).abs() < 0.03 && (a.a - b.a).abs() < 0.03
}

fn gutter_number_color(snap: &FrameSnapshot, row: usize) -> Color {
    let mut colors = snap.commands.iter().filter_map(|cmd| match cmd {
        PaintCommand::Text(r) if r.key.as_deref() == Some("gutter-numbers") && r.line_index == row => Some(r.color),
        _ => None,
    });
    let first = colors.next().unwrap_or_else(|| panic!("missing gutter-numbers run at visual row {row}"));
    assert!(colors.all(|c| approx_color(c, first)), "non-uniform ink on gutter-numbers row {row}");
    first
}

fn aligned_line_color(snap: &FrameSnapshot, idx: usize) -> Color {
    let want = format!("gutter-line-{idx}");
    snap.commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCommand::Text(r) if r.key.as_deref() == Some(want.as_str()) => Some(r.color),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing aligned gutter line {want}"))
}

fn paint_fill_rect(snap: &FrameSnapshot, key: &str) -> [f32; 4] {
    snap.commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCommand::Fill { key: Some(k), shape, .. } if k.as_ref() == key => Some(shape.rect),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing painted fill for key {key:?}"))
}

fn paint_pos_by_key(snap: &FrameSnapshot, key: &str) -> Option<usize> {
    snap.commands.iter().position(|cmd| match cmd {
        PaintCommand::Fill { key: Some(k), .. } => k.as_ref() == key,
        PaintCommand::Text(r) => r.key.as_deref() == Some(key),
        _ => false,
    })
}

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
            let Some(r) = rel_nl else { break };
            start += r + 1;
        }
        Some(MeasuredText { lines })
    }
}

#[test]
fn line_fill_const_accessors_and_invalid_gutter_fill_inputs() {
    const LF: LineFill = LineFill::new(4, 18).bg(BG_ADD).left_bar(3.0, GREEN).radius(4.0).outset(2.0, 1.5);
    assert_eq!(LF.range(), 4..18);
    assert_eq!(LF.bg_color(), Some(BG_ADD));
    assert_eq!(LF.left_bar_spec(), Some((3.0, GREEN)));
    assert_eq!(LF.corner_radius(), 4.0);
    assert_eq!(LF.outsets(), (2.0, 1.5));

    const DEFAULT_LF: LineFill = LineFill::new(0, 5);
    assert_eq!(DEFAULT_LF.bg_color(), None);
    assert_eq!(DEFAULT_LF.left_bar_spec(), None);
    assert_eq!(DEFAULT_LF.corner_radius(), 6.0);
    assert_eq!(DEFAULT_LF.outsets(), (0.0, 0.0));

    // Invalid left_bar widths are ignored cleanly on GutterLineFill.
    for bad_w in [0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let gf = GutterLineFill::line(0).left_bar(bad_w, RED);
        assert_eq!(gf.left_bar_spec(), None, "bad width {bad_w:?} must be ignored");
    }

    // Reversed (start > end), out-of-bounds, and invalid left_bar inputs emit zero decorative elements.
    const SRC: &str = "line 0\nline 1\nline 2";
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w(360.0).h(140.0).child(
            CodeView::new(SRC)
                .line_fills_include_gutter(true)
                .line_fills([
                    LineFill::new(5, 5).bg(BG_ADD),
                    LineFill::new(10, 2).bg(BG_ERR).left_bar(2.0, RED),
                    LineFill::new(SRC.len(), SRC.len() + 10).bg(BG_ADD),
                    LineFill::new(0, 4).left_bar(f32::NAN, RED),
                ])
                .gutter_line_fills([
                    GutterLineFill::new(2, 0).bg(BG_ERR).left_bar(2.0, RED).dot(RED).number_color(RED),
                    GutterLineFill::new(99, 120).bg(BG_ADD).left_bar(2.0, GREEN).dot(GREEN).number_color(GREEN),
                    GutterLineFill::line(1).left_bar(-3.0, BLUE),
                    GutterLineFill::line(1).left_bar(f32::NAN, BLUE),
                ])
                .build(&k),
        )
    }

    let mut rt = Runtime::new((), view, (360.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(keys_with_prefix(&rt, "gutter-line-fill-").is_empty());
    assert!(keys_with_prefix(&rt, "code-line-fill-").is_empty());
}

#[test]
fn default_line_fills_include_gutter_false_preserves_backwards_compat() {
    const SRC: &str = "alpha\nbeta\ngamma";
    let beta_s = SRC.find("beta").unwrap();
    let fill = LineFill::new(beta_s, beta_s + 4).bg(BG_ADD).left_bar(3.0, GREEN);

    fn ed_view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        let beta_s = SRC.find("beta").unwrap();
        let lf = LineFill::new(beta_s, beta_s + 4).bg(BG_ADD).left_bar(3.0, GREEN);
        col().w(380.0).h(140.0).child(CodeEditor::new(edit).line_fill(lf).on_edit(|e: &mut TextEdit| e).build(&k))
    }

    fn cv_view(lf: &LineFill, _: &mut Cx<LineFill>) -> El {
        let k = Kit::neutral(true);
        col().w(380.0).h(140.0).child(CodeView::new(SRC).line_fill(*lf).build(&k))
    }

    let mut rt_ed = Runtime::new(TextEdit::new(SRC), ed_view, (380.0, 140.0), Env::new(true, 1.0));
    let snap_ed = rt_ed.frame_snapshot(0.0).snapshot;

    let mut rt_cv = Runtime::new(fill, cv_view, (380.0, 140.0), Env::new(true, 1.0));
    let snap_cv = rt_cv.frame_snapshot(0.0).snapshot;

    for (label, has_g, has_c, snap) in [
        ("CodeEditor", !keys_with_prefix(&rt_ed, "gutter-line-fill-").is_empty(), !keys_with_prefix(&rt_ed, "code-line-fill-").is_empty(), &snap_ed),
        ("CodeView", !keys_with_prefix(&rt_cv, "gutter-line-fill-").is_empty(), !keys_with_prefix(&rt_cv, "code-line-fill-").is_empty(), &snap_cv),
    ] {
        assert!(!has_g, "{label}: default must not emit gutter-line-fill-*");
        assert!(!has_c, "{label}: default must not emit code-line-fill-*");
        let text_line_fills = snap
            .commands
            .iter()
            .filter(|cmd| matches!(cmd, PaintCommand::Fill { role: "line_fill", .. }))
            .count();
        assert!(text_line_fills >= 1, "{label}: default must forward LineFill directly to text element");
    }
}

#[test]
fn line_fills_include_gutter_flush_alignment_across_dpi_single_bar_z_order_and_hidden_gutter() {
    const SRC: &str = "line 0\nline 1\nline 2\nline 3";
    let l1_s = SRC.find("line 1").unwrap();
    let l2_e = SRC.find("line 2").unwrap() + 6;

    struct S {
        edit: TextEdit,
        line_numbers: bool,
    }

    fn ed_view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let l1_s = SRC.find("line 1").unwrap();
        let l2_e = SRC.find("line 2").unwrap() + 6;
        col().w(400.0).h(180.0).child(
            CodeEditor::new(&s.edit)
                .plain()
                .line_numbers(s.line_numbers)
                .line_fills_include_gutter(true)
                .line_fill(LineFill::new(l1_s, l2_e).bg(BG_ADD).left_bar(3.0, GREEN))
                .gutter_line_fill(GutterLineFill::line(1).dot(AMBER))
                .fold(FoldRange::expanded(0, 3))
                .on_edit(|s: &mut S| &mut s.edit)
                .build(&k),
        )
    }

    fn cv_view(line_numbers: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let l1_s = SRC.find("line 1").unwrap();
        let l2_e = SRC.find("line 2").unwrap() + 6;
        col().w(400.0).h(180.0).child(
            CodeView::new(SRC)
                .plain()
                .active_line((*line_numbers).then_some(1))
                .line_numbers(*line_numbers)
                .line_fills_include_gutter(true)
                .line_fill(LineFill::new(l1_s, l2_e).bg(BG_ADD).left_bar(3.0, GREEN))
                .gutter_line_fill(GutterLineFill::line(1).dot(AMBER))
                .fold(FoldRange::expanded(0, 3))
                .build(&k),
        )
    }

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();

    // Flush alignment across 1.0 / 1.25 / 1.5 / 1.75 DPI + single outer left_bar + Z-order.
    for scale in [1.0f32, 1.25, 1.5, 1.75] {
        let mut rt_ed = Runtime::new(S { edit: TextEdit::new(SRC), line_numbers: true }, ed_view, (400.0, 180.0), Env::new(true, scale));
        let snap_ed = rt_ed.frame_snapshot(0.0).snapshot;

        let mut rt_cv = Runtime::new(true, cv_view, (400.0, 180.0), Env::new(true, scale));
        let snap_cv = rt_cv.frame_snapshot(0.0).snapshot;

        for (label, g, cp, g_bg, c_bg, g_bars, c_bars, snap) in [
            (
                "CodeEditor",
                find(&rt_ed, "gutter").unwrap(),
                find(&rt_ed, "code-pane").unwrap(),
                find(&rt_ed, "gutter-line-fill-bg-0").unwrap(),
                find(&rt_ed, "code-line-fill-bg-0").unwrap(),
                keys_with_prefix(&rt_ed, "gutter-line-fill-bar-"),
                keys_with_prefix(&rt_ed, "code-line-fill-bar-"),
                &snap_ed,
            ),
            (
                "CodeView",
                find(&rt_cv, "gutter").unwrap(),
                find(&rt_cv, "code-pane").unwrap(),
                find(&rt_cv, "gutter-line-fill-bg-0").unwrap(),
                find(&rt_cv, "code-line-fill-bg-0").unwrap(),
                keys_with_prefix(&rt_cv, "gutter-line-fill-bar-"),
                keys_with_prefix(&rt_cv, "code-line-fill-bar-"),
                &snap_cv,
            ),
        ] {
            assert!(g_bg.inert && c_bg.inert, "{label}@{scale}: fill bands must be inert");
            assert!((g_bg.rect[1] - c_bg.rect[1]).abs() < 0.01, "{label}@{scale}: flush top y ({:?} vs {:?})", g_bg.rect, c_bg.rect);
            assert!((g_bg.rect[3] - c_bg.rect[3]).abs() < 0.01, "{label}@{scale}: flush height ({:?} vs {:?})", g_bg.rect, c_bg.rect);
            assert!((g_bg.rect[3] - 2.0 * line_px).abs() < 0.5, "{label}@{scale}: 2-line band height");
            assert!((g_bg.rect[0] - g.rect[0]).abs() < 0.01, "{label}@{scale}: gutter fill flush left");
            assert!(((g_bg.rect[0] + g_bg.rect[2]) - c_bg.rect[0]).abs() < 0.01, "{label}@{scale}: seamless seam across gutter -> code-pane");
            assert!((c_bg.rect[0] - cp.rect[0]).abs() < 0.01, "{label}@{scale}: code-pane fill flush left");
            let pg = paint_fill_rect(snap, "gutter-line-fill-bg-0");
            let pc = paint_fill_rect(snap, "code-line-fill-bg-0");
            assert!((pg[1] - pc[1]).abs() < 0.01, "{label}@{scale}: painted top y flush ({pg:?} vs {pc:?})");
            assert!((pg[3] - pc[3]).abs() < 0.01, "{label}@{scale}: painted height flush ({pg:?} vs {pc:?})");
            assert!(((pg[0] + pg[2]) - pc[0]).abs() <= 1.0 / scale + 0.01, "{label}@{scale}: painted seam flush ({pg:?} vs {pc:?})");

            // left_bar drawn ONCE on gutter outer left edge, never duplicated on code-pane.
            assert_eq!(g_bars.len(), 1, "{label}@{scale}: exactly 1 left_bar on gutter");
            assert!(c_bars.is_empty(), "{label}@{scale}: zero left_bars on code-pane when gutter visible");
            assert!((g_bars[0].rect[0] - g.rect[0]).abs() < 0.01);
            assert!((g_bars[0].rect[2] - 3.0).abs() < 0.01);
            assert!((g_bars[0].rect[1] - g_bg.rect[1]).abs() < 0.01);
            assert!((g_bars[0].rect[3] - g_bg.rect[3]).abs() < 0.01);

            // Z-order: active-line -> line-fill bg -> left_bar / dot -> digits / fold buttons.
            let p_g_act = paint_pos_by_key(snap, "gutter-active-line").unwrap();
            let p_g_bg = paint_pos_by_key(snap, "gutter-line-fill-bg-0").unwrap();
            let p_g_bar = paint_pos_by_key(snap, "gutter-line-fill-bar-0").unwrap();
            let p_g_dot = paint_pos_by_key(snap, "gutter-line-fill-dot-0").unwrap();
            let p_g_num = paint_pos_by_key(snap, "gutter-numbers").unwrap();
            let p_c_act = paint_pos_by_key(snap, "active-line").unwrap();
            let p_c_bg = paint_pos_by_key(snap, "code-line-fill-bg-0").unwrap();
            assert!(p_g_act < p_g_bg && p_g_bg < p_g_bar && p_g_bar < p_g_dot && p_g_dot < p_g_num);
            assert!(p_c_act < p_c_bg);
        }
    }

    // Fallback when line_numbers(false): left_bar moves once onto code-pane outer left edge.
    let mut rt_hidden = Runtime::new(false, cv_view, (400.0, 180.0), Env::new(true, 1.0));
    rt_hidden.frame(0.0);
    assert!(find(&rt_hidden, "gutter").is_none());
    let cp = find(&rt_hidden, "code-pane").unwrap();
    let c_bg = find(&rt_hidden, "code-line-fill-bg-0").unwrap();
    let c_bars = keys_with_prefix(&rt_hidden, "code-line-fill-bar-");
    assert_eq!(c_bars.len(), 1, "hidden gutter must draw left_bar once on code-pane");
    assert!((c_bars[0].rect[0] - cp.rect[0]).abs() < 0.01);
    assert!((c_bars[0].rect[2] - 3.0).abs() < 0.01);
    assert!((c_bars[0].rect[1] - c_bg.rect[1]).abs() < 0.01);
    assert!((c_bars[0].rect[3] - c_bg.rect[3]).abs() < 0.01);
    assert!((l2_e - l1_s) > 0);
}

#[test]
fn wrapped_and_wrap_anywhere_multi_row_height_and_dot_first_subrow_centering() {
    let long_unbroken = format!("{}\nshort", "A".repeat(72));
    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    let base_gutter_w = gutter_width_for_lines(2, k.ty.mono);

    struct S {
        src: String,
        with_dot: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut cv = CodeView::new(&s.src)
            .plain()
            .wrap_anywhere(true)
            .wrap_width(Some(140.0))
            .line_fills_include_gutter(true)
            .line_fill(LineFill::new(0, 72).bg(BG_ADD).left_bar(2.0, GREEN));
        if s.with_dot {
            cv = cv.gutter_line_fill(GutterLineFill::line(0).dot(RED));
        }
        col().w(240.0).h(220.0).child(cv.build(&k))
    }

    let mut rt = Runtime::new(S { src: long_unbroken, with_dot: false }, view, (240.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let w_without_dot = find(&rt, "gutter").unwrap().rect[2];

    rt.update(|s, _| s.with_dot = true);
    rt.frame(1.0 / 60.0);
    let g = find(&rt, "gutter").unwrap().rect;
    assert_eq!(g[2], w_without_dot, ".dot must add zero extra gutter width");
    assert_eq!(g[2], base_gutter_w, "gutter width stays strictly at base width");

    let g_bg = find(&rt, "gutter-line-fill-bg-0").unwrap().rect;
    let c_bg = find(&rt, "code-line-fill-bg-0").unwrap().rect;
    let g_bar = find(&rt, "gutter-line-fill-bar-0").unwrap().rect;
    let dot = find(&rt, "gutter-line-fill-dot-0").unwrap().rect;

    // Wrapped line 0 spans >= 2 visual rows; bg and left_bar cover all wrapped subrows.
    assert!(g_bg[3] >= 2.0 * line_px - 0.5, "wrapped bg height {} must span >= 2 rows", g_bg[3]);
    assert!((g_bg[3] - c_bg[3]).abs() < 0.01);
    assert!((g_bar[3] - g_bg[3]).abs() < 0.01);

    // Dot is 5.0 x 5.0 pt, horizontally centered in pad_l (GUTTER_PAD_X = 10.0), vertically centered
    // on first_subrow_h (line_px), NOT the full wrapped height!
    assert!((dot[2] - 5.0).abs() < 0.01 && (dot[3] - 5.0).abs() < 0.01);
    let want_dot_x = g[0] + (GUTTER_PAD_X - 5.0) * 0.5;
    let want_dot_y = g[1] + PAD_Y + (line_px - 5.0) * 0.5;
    assert!((dot[0] - want_dot_x).abs() < 0.05, "dot x {} != {want_dot_x}", dot[0]);
    assert!((dot[1] - want_dot_y).abs() < 0.05, "dot y {} != {want_dot_y}", dot[1]);

    // Word wrap (wrap(true)) also spans full wrapped height while centering .dot on first_subrow_h.
    let word_src = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu
tail";
    let mut rt_w = Runtime::new(
        word_src.to_string(),
        |src, _| {
            let k = Kit::neutral(true);
            col().w(240.0).h(220.0).child(
                CodeView::new(src)
                    .plain()
                    .wrap(true)
                    .wrap_width(Some(140.0))
                    .gutter_line_fill(GutterLineFill::line(0).bg(BG_ADD).dot(RED))
                    .build(&k),
            )
        },
        (240.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_w.frame(0.0);
    let gw = find(&rt_w, "gutter").unwrap().rect;
    let bg_w = find(&rt_w, "gutter-line-fill-bg-0").unwrap().rect;
    let dot_w = find(&rt_w, "gutter-line-fill-dot-0").unwrap().rect;
    assert!(bg_w[3] >= 2.0 * line_px - 0.5, "word-wrapped bg must span >= 2 rows");
    assert!((dot_w[1] - (gw[1] + PAD_Y + (line_px - 5.0) * 0.5)).abs() < 0.05);
}

#[test]
fn folds_first_line_and_nonzero_line_starts_subslice_projection() {
    // Full parent file: lines 0..8; take chunk of lines 2..7 starting at 1-based line 4201.
    const FULL: &str = "hdr0\nhdr1\nfn a() {\n    let x = 1;\n    let y = 2;\n}\nfn b() {}\ntail";
    let all_starts = source_line_starts(FULL);
    let chunk_starts = &all_starts[2..7]; // non-zero leading offset (chunk_starts[0] > 0)!
    assert!(chunk_starts[0] > 0);
    let chunk_src = &FULL[chunk_starts[0]..all_starts[7] - 1];
    // Chunk logical lines: 0:"fn a() {", 1:"    let x = 1;", 2:"    let y = 2;", 3:"}", 4:"fn b() {}"

    struct S {
        collapsed: bool,
        chunk_src: &'static str,
        chunk_starts: Vec<usize>,
    }

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let fold = if s.collapsed { FoldRange::collapsed(0, 3) } else { FoldRange::expanded(0, 3) };
        let l1_s = s.chunk_src.find("let x").unwrap();
        let l4_s = s.chunk_src.find("fn b").unwrap();
        col().w(420.0).h(220.0).child(
            CodeView::new(s.chunk_src)
                .plain()
                .first_line(4201)
                .line_starts(&s.chunk_starts)
                .fold(fold)
                .line_fills_include_gutter(true)
                .line_fills([
                    LineFill::new(l1_s, l1_s + 5).bg(BG_ERR).left_bar(2.0, RED),
                    LineFill::new(l4_s, s.chunk_src.len()).bg(BG_ADD).left_bar(2.0, GREEN),
                ])
                .gutter_line_fills([
                    GutterLineFill::line(2).dot(RED).number_color(RED),
                    GutterLineFill::line(4).dot(GREEN).number_color(BLUE),
                ])
                .build(&k),
        )
    }

    let mut rt = Runtime::new(
        S { collapsed: true, chunk_src, chunk_starts: chunk_starts.to_vec() },
        view,
        (420.0, 220.0),
        Env::new(true, 1.0),
    );
    let snap_col = rt.frame_snapshot(0.0).snapshot;

    // Collapsed fold hides body lines 1..=3: only line 4 ("4205") remains visible at vis_idx = 1.
    assert_eq!(keys_with_prefix(&rt, "gutter-line-fill-bg-").len(), 1, "collapsed body bg suppressed");
    assert_eq!(keys_with_prefix(&rt, "code-line-fill-bg-").len(), 1, "collapsed body code bg suppressed");
    assert_eq!(keys_with_prefix(&rt, "gutter-line-fill-dot-").len(), 1, "collapsed body dot suppressed");
    let g = find(&rt, "gutter").unwrap().rect;
    let bg_col = find(&rt, "gutter-line-fill-bg-0").unwrap().rect;
    assert!((bg_col[1] - (g[1] + PAD_Y + line_px)).abs() < 0.5, "line 4 sits at vis row 1 when collapsed");
    assert!(approx_color(gutter_number_color(&snap_col, 1), BLUE), "4205 colored BLUE at vis row 1");

    // Expanding restores hidden body fills (line 1 bg + line 2 dot/number_color) and shifts line 4 to row 4.
    rt.update(|s, _| s.collapsed = false);
    let snap_exp = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert_eq!(keys_with_prefix(&rt, "gutter-line-fill-bg-").len(), 2);
    assert_eq!(keys_with_prefix(&rt, "code-line-fill-bg-").len(), 2);
    assert_eq!(keys_with_prefix(&rt, "gutter-line-fill-dot-").len(), 2);
    let bg_l4_exp = find(&rt, "gutter-line-fill-bg-1").unwrap().rect;
    assert!((bg_l4_exp[1] - (g[1] + PAD_Y + 4.0 * line_px)).abs() < 0.5);
    assert!(approx_color(gutter_number_color(&snap_exp, 2), RED), "4203 colored RED when expanded");
    assert!(approx_color(gutter_number_color(&snap_exp, 4), BLUE), "4205 colored BLUE at row 4");

    // Standalone LineNumberGutter also honors first_line + non-zero line_starts + GutterLineFill.
    let mut rt_standalone = Runtime::new(
        (chunk_src, chunk_starts.to_vec()),
        |s, _| {
            let k = Kit::neutral(true);
            LineNumberGutter::new(s.0)
                .first_line(4201)
                .line_starts(&s.1)
                .gutter_line_fill(GutterLineFill::line(0).bg(BG_ADD).number_color(VIOLET).dot(AMBER))
                .build(&k)
        },
        (160.0, 160.0),
        Env::new(true, 1.0),
    );
    let snap_st = rt_standalone.frame_snapshot(0.0).snapshot;
    assert_eq!(keys_with_prefix(&rt_standalone, "gutter-line-fill-bg-").len(), 1);
    assert_eq!(keys_with_prefix(&rt_standalone, "gutter-line-fill-dot-").len(), 1);
    assert!(approx_color(gutter_number_color(&snap_st, 0), VIOLET));
}

#[test]
fn number_color_dedup_uniform_cjk_inflated_and_plan_cache_reuse() {
    const SRC: &str = "alpha\n日本語\ngamma\ndelta";
    let k = Kit::neutral(true);

    // 1. Uniform rows: overlapping number_color + active_line deduplicate cleanly (last fill wins,
    //    explicit number_color overrides active_line, untouched active_line keeps text_base), AND
    //    mutating fills reuses the exact same GutterPlanCache entry without bloating cache bytes.
    struct CacheApp {
        step: u8,
        plan_cache: Rc<RefCell<Option<Rc<RefCell<GutterPlanCache>>>>>,
    }

    fn uniform_view(s: &CacheApp, _: &mut Cx<CacheApp>) -> El {
        let k = Kit::neutral(true);
        let fills = if s.step == 0 {
            vec![
                GutterLineFill::new(0, 2).number_color(RED),
                GutterLineFill::line(1).number_color(GREEN),
            ]
        } else {
            vec![GutterLineFill::line(2).bg(BG_ADD).number_color(BLUE)]
        };
        let out = CodeView::new(SRC).active_line(Some(1)).gutter_line_fills(fills).build(&k);
        *s.plan_cache.borrow_mut() = Some(plan_cache_slot());
        out
    }

    let cache_ref = Rc::new(RefCell::new(None));
    let mut rt_u = Runtime::new(
        CacheApp { step: 0, plan_cache: Rc::clone(&cache_ref) },
        uniform_view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    let snap0 = rt_u.frame_snapshot(0.0).snapshot;
    assert!(approx_color(gutter_number_color(&snap0, 0), RED));
    assert!(approx_color(gutter_number_color(&snap0, 1), GREEN), "explicit later fill beats earlier fill & active_line");
    assert!(approx_color(gutter_number_color(&snap0, 2), RED));
    assert!(approx_color(gutter_number_color(&snap0, 3), k.c.text_faint));
    let bytes0 = cache_ref.borrow().as_ref().unwrap().borrow().bytes();
    assert!(bytes0 > 0);

    rt_u.update(|s, _| s.step = 1);
    let snap1 = rt_u.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(approx_color(gutter_number_color(&snap1, 1), k.c.text_base), "active_line keeps text_base when no number_color");
    assert!(approx_color(gutter_number_color(&snap1, 2), BLUE));
    let bytes1 = cache_ref.borrow().as_ref().unwrap().borrow().bytes();
    assert_eq!(bytes0, bytes1, "changing gutter fills must reuse CachedGutterPlan without extra entries");

    // 2. CJK-inflated rows via VariableHeightMeasurer exercise build_aligned_gutter_lines!
    let ts = TextSystem::default()
        .with_measurer(Rc::new(VariableHeightMeasurer { heights: &[20.0, 34.0, 20.0, 20.0], cell_w: 8.0 }));
    let mut rt_cjk = Runtime::with_text(
        (),
        |_, _| {
            let k = Kit::neutral(true);
            CodeView::new(SRC)
                .plain()
                .active_line(Some(2))
                .gutter_line_fills([
                    GutterLineFill::new(0, 1).number_color(RED),
                    GutterLineFill::line(1).number_color(VIOLET).dot(AMBER),
                ])
                .build(&k)
        },
        (360.0, 200.0),
        Env::new(true, 1.0),
        ts,
    );
    let snap_cjk = rt_cjk.frame_snapshot(0.0).snapshot;
    assert!(approx_color(aligned_line_color(&snap_cjk, 0), RED));
    assert!(approx_color(aligned_line_color(&snap_cjk, 1), VIOLET));
    assert!(approx_color(aligned_line_color(&snap_cjk, 2), k.c.text_base));
    assert!(approx_color(aligned_line_color(&snap_cjk, 3), k.c.text_faint));

    // Dot on CJK-inflated row 1 centers vertically inside its 34pt first_subrow_h.
    let g = find(&rt_cjk, "gutter").unwrap().rect;
    let dot = find(&rt_cjk, "gutter-line-fill-dot-0").unwrap().rect;
    let want_y = g[1] + PAD_Y + 20.0 + (34.0 - 5.0) * 0.5;
    assert!((dot[1] - want_y).abs() < 0.1, "CJK dot y {} != {want_y}", dot[1]);
}

#[test]
fn concealed_text_projects_line_fills_onto_display_rows() {
    // Model text "a\nb\nc": line 0 = "a\n" (0..2), line 1 = "b\n" (2..4), line 2 = "c" (4..5).
    // Concealing "b\n" (2..4) collapses display text to "a\nc" (2 rows: row 0 = "a", row 1 = "c").
    // Verify BOTH without folds AND with an expanded fold (FoldRange::expanded(0, 2)).
    struct S {
        edit: TextEdit,
        with_expanded_fold: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.edit)
            .plain()
            .line_fills_include_gutter(true)
            .line_fills([
                // Fully concealed range: must be suppressed (never bleed onto "c").
                LineFill::new(2, 4).bg(BG_ERR).left_bar(2.0, RED),
                // Trailing line "c": must project onto display row 1 (not be dropped as OOB row 2).
                LineFill::new(4, 5).bg(BG_ADD).left_bar(3.0, GREEN),
            ])
            .on_edit(|s: &mut S| &mut s.edit);
        if s.with_expanded_fold {
            ed = ed.fold(FoldRange::expanded(0, 2));
        }
        col().w(360.0).h(140.0).child(ed.build(&k))
    }

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    for with_expanded_fold in [false, true] {
        let mut edit = TextEdit::new("a\nb\nc");
        edit.set_concealed([2..4]);
        let mut rt = Runtime::new(S { edit, with_expanded_fold }, view, (360.0, 140.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let g = find(&rt, "gutter").unwrap().rect;
        let g_bgs = keys_with_prefix(&rt, "gutter-line-fill-bg-");
        let c_bgs = keys_with_prefix(&rt, "code-line-fill-bg-");
        let g_bars = keys_with_prefix(&rt, "gutter-line-fill-bar-");
        assert_eq!(
            g_bgs.len(),
            1,
            "with_expanded_fold={with_expanded_fold}: concealed 'b' fill must not survive while 'c' stays visible",
        );
        assert_eq!(c_bgs.len(), 1);
        assert_eq!(g_bars.len(), 1);
        assert!(
            (g_bgs[0].rect[1] - (g[1] + PAD_Y + line_px)).abs() < 0.5,
            "with_expanded_fold={with_expanded_fold}: 'c' fill must sit on display row 1",
        );
        assert!((g_bgs[0].rect[1] - c_bgs[0].rect[1]).abs() < 0.01);
        assert!((g_bgs[0].rect[3] - line_px).abs() < 0.5);
        assert!((g_bars[0].rect[2] - 3.0).abs() < 0.01);
    }
}

#[test]
fn multiline_replacement_with_expanded_fold_aligns_trailing_line_fill() {
    // Model text "a\nb\nc" with an expanded fold and multiline display replacement 0..1 -> "a\nx"
    // expands display text to 4 lines ("a\nx\nb\nc") while source line count is 3; the fill
    // targeting "c" (bytes 4..5) must stay visible and align with "c"'s rendered visual row (row 3).
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        col().w(360.0).h(180.0).child(
            CodeEditor::new(edit)
                .plain()
                .fold(FoldRange::expanded(0, 2))
                .line_fills_include_gutter(true)
                .line_fill(LineFill::new(4, 5).bg(BG_ADD).left_bar(3.0, GREEN))
                .on_edit(|e: &mut TextEdit| e)
                .build(&k),
        )
    }

    let mut edit = TextEdit::new("a\nb\nc");
    edit.set_replacements([(0..1, "a\nx")]);
    let mut rt = Runtime::new(edit, view, (360.0, 180.0), Env::new(true, 1.0));
    let snap = rt.frame_snapshot(0.0).snapshot;

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    let g = find(&rt, "gutter").unwrap().rect;
    let g_bgs = keys_with_prefix(&rt, "gutter-line-fill-bg-");
    let c_bgs = keys_with_prefix(&rt, "code-line-fill-bg-");
    let g_bars = keys_with_prefix(&rt, "gutter-line-fill-bar-");
    assert_eq!(g_bgs.len(), 1, "trailing 'c' fill must not be dropped when replacement adds display rows");
    assert_eq!(c_bgs.len(), 1);
    assert_eq!(g_bars.len(), 1);
    let want_y = g[1] + PAD_Y + 3.0 * line_px;
    assert!((g_bgs[0].rect[1] - want_y).abs() < 0.5, "'c' fill y {} must align on display row 3 ({want_y})", g_bgs[0].rect[1]);
    assert!((g_bgs[0].rect[1] - c_bgs[0].rect[1]).abs() < 0.01);
    assert!((g_bgs[0].rect[3] - line_px).abs() < 0.5);
    assert!((g_bars[0].rect[2] - 3.0).abs() < 0.01);

    // Verify the painted "c" text run's baseline sits directly inside the projected code-pane band.
    let c_run = snap
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCommand::Text(r) if r.line_index == 3 && &r.display[r.bytes.clone()] == "c" => Some(r),
            _ => None,
        })
        .expect("missing painted 'c' text run on display row 3");
    assert!(
        c_run.baseline_origin[1] >= c_bgs[0].rect[1] && c_run.baseline_origin[1] <= c_bgs[0].rect[1] + c_bgs[0].rect[3],
        "painted 'c' baseline {} must lie within code fill band {:?}",
        c_run.baseline_origin[1],
        c_bgs[0].rect,
    );
}

#[test]
fn secure_code_editor_suppresses_gutter_line_fills_and_line_fills_include_gutter() {
    const SECRET: &str = "secret-line-0\nsecret-line-1";

    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let k = Kit::neutral(true);
        col().w(360.0).h(140.0).child(
            CodeEditor::new(edit)
                .plain()
                .line_fills_include_gutter(true)
                .line_fill(LineFill::new(0, 13).bg(BG_ADD).left_bar(3.0, GREEN))
                .gutter_line_fill(GutterLineFill::new(0, 1).bg(BG_ERR).left_bar(2.0, RED).dot(AMBER).number_color(RED))
                .on_edit(|e: &mut TextEdit| e)
                .build(&k),
        )
    }

    // TextEdit::new places the caret at the end of SECRET (line 1 is active).
    let mut rt = Runtime::new(TextEdit::new(SECRET), view, (360.0, 140.0), Env::new(true, 1.0));
    let snap_plain = rt.frame_snapshot(0.0).snapshot;
    assert!(!keys_with_prefix(&rt, "gutter-line-fill-").is_empty());
    assert!(!keys_with_prefix(&rt, "code-line-fill-").is_empty());
    assert!(approx_color(gutter_number_color(&snap_plain, 0), RED));
    assert!(approx_color(gutter_number_color(&snap_plain, 1), RED));

    let k = Kit::neutral(true);
    // Masked secure mode collapses multiline display to 1 bullet row ("1", active) and suppresses
    // BOTH gutter_line_fills (including number_color) and line_fills_include_gutter.
    rt.update(|e, _| e.set_secure(true));
    let snap_sec = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(keys_with_prefix(&rt, "gutter-line-fill-").is_empty(), "secure editor must suppress gutter fills");
    assert!(keys_with_prefix(&rt, "code-line-fill-").is_empty(), "secure editor must suppress projected row fills");
    assert_eq!(find(&rt, "gutter-numbers").and_then(|e| e.text).as_deref(), Some("1"));
    assert!(
        approx_color(gutter_number_color(&snap_sec, 0), k.c.text_base),
        "masked 1-row secure editor must suppress RED override and keep active-line text_base",
    );

    // Revealed secure mode shows both lines ("1\n2") with active caret still on line 1, while
    // edit.is_secure() remains true so fills and number_color stay suppressed.
    rt.update(|e, _| e.set_revealed(true));
    let snap_rev = rt.frame_snapshot(2.0 / 60.0).snapshot;
    assert!(keys_with_prefix(&rt, "gutter-line-fill-").is_empty());
    assert!(keys_with_prefix(&rt, "code-line-fill-").is_empty());
    assert_eq!(find(&rt, "gutter-numbers").and_then(|e| e.text).as_deref(), Some("1\n2"));
    assert!(approx_color(gutter_number_color(&snap_rev, 0), k.c.text_faint), "inactive row 0 uses text_faint");
    assert!(approx_color(gutter_number_color(&snap_rev, 1), k.c.text_base), "active row 1 uses text_base");
}
