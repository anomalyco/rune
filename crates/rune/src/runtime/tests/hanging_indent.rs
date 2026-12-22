//! Headless Runtime and CPU-boot pixel tests for `El::hanging_indent`, `El::set_hanging_indent`,
//! `El::hanging_indent_chars`, and `El::set_hanging_indent_chars`.

use super::*;
use crate::color::Color;
use crate::el::{col, text};
use crate::memo;
use crate::render::cpu_boot::{self, Scene, Target};
use crate::text::HangingIndent;
use crate::{Direction, Env, Family, Span, TextStyle};

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn ink_in_rect(px: &[u8], w: u32, [x0, y0, x1, y1]: [u32; 4]) -> usize {
    let mut lit = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * w + x) * 4) as usize;
            if px[i] > 16 || px[i + 1] > 16 || px[i + 2] > 16 {
                lit += 1;
            }
        }
    }
    lit
}

fn mono() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(18.0).family(Family::Mono)
}

#[test]
fn el_hanging_indent_builders_and_setters_keep_plain_cold_empty_and_validate_inputs() {
    let plain = text("plain");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());
    assert_eq!(plain.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::None);

    // Zero, negative, non-finite, and 0-char values leave `cold` unallocated.
    let zero = text("zero")
        .hanging_indent(0.0)
        .hanging_indent(-0.0)
        .hanging_indent(-24.0)
        .hanging_indent(f32::NAN)
        .hanging_indent(f32::INFINITY)
        .hanging_indent(f32::NEG_INFINITY)
        .hanging_indent_chars(0);
    assert!(zero.text.as_ref().unwrap().cold.is_empty());
    assert_eq!(zero.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::None);

    // Switching between points, chars, non-finite (ignored), and clearing works cleanly.
    let mut el = text("logs").hanging_indent(56.0);
    assert_eq!(el.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::Points(56.0));
    el.set_hanging_indent(f32::NAN);
    assert_eq!(el.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::Points(56.0));
    el.set_hanging_indent_chars(9);
    assert_eq!(el.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::Chars(9));
    el.set_hanging_indent(0.0);
    assert_eq!(el.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::None);
    el.set_hanging_indent_chars(6);
    assert_eq!(el.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::Chars(6));
    el.set_hanging_indent_chars(0);
    assert_eq!(el.text.as_ref().unwrap().cold.hanging_indent, HangingIndent::None);
}

#[test]
fn container_logs_hanging_indent_points_and_chars_paint_and_select_across_lines() {
    const LOGS: &str = "web    | GET /api/v2/health/status/very-long-segment-that-wraps-cleanly 200 OK\n\
                        api    | POST /v1/deployments/trigger/another-long-request-path 201 Created";
    struct S {
        use_chars: bool,
        max_lines: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut t = text(LOGS)
            .key("logs")
            .w(240.0)
            .font(mono())
            .color(Color::WHITE)
            .wrap_anywhere()
            .selectable(true);
        t = if s.use_chars {
            t.hanging_indent_chars(9)
        } else {
            t.hanging_indent(64.0)
        };
        if s.max_lines > 0 {
            t = t.max_lines(s.max_lines);
        }
        col().key("root").padding(12.0).child(t)
    }

    let mut rt = Runtime::new(S { use_chars: false, max_lines: 0 }, view, (320.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let logs_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("logs")).unwrap();
    let [bx, by, _, _] = logs_el.rect;

    // 1. Fixed points (64pt): line 0 of paragraph 0 has ink in 0..50 ("web"), line 1 (continuation)
    // has ZERO ink in 0..60 and ink after 64; paragraph 1 line 0 ("api") starts back at 0..50 and
    // its continuation line has ZERO ink in 0..60.
    let px = render_cpu(&rt, 320, 180);
    let node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("logs")).unwrap();
    let layout = node.text_layout().unwrap().single().unwrap();
    let api_byte = LOGS.find('\n').unwrap() + 1;
    let api_line_ix = layout.lines().position(|l| l.text_range().contains(&api_byte)).unwrap();
    assert!(api_line_ix >= 2, "paragraph 0 must wrap before paragraph 1 (api_line_ix={api_line_ix})");
    assert!(layout.len() > api_line_ix + 1, "paragraph 1 must also wrap");

    let line_band = |li: usize| {
        let m = layout.get(li).unwrap().metrics();
        ((by + m.block_min_coord) as u32, (by + m.block_max_coord) as u32)
    };

    let (y0a, y0b) = line_band(0);
    let (y1a, y1b) = line_band(1);
    let (ya0, ya1) = line_band(api_line_ix);
    let (yc0, yc1) = line_band(api_line_ix + 1);

    assert!(ink_in_rect(&px, 320, [bx as u32, y0a, (bx + 56.0) as u32, y0b]) > 15, "para 0 prefix 'web' must draw at left edge");
    assert_eq!(ink_in_rect(&px, 320, [bx as u32, y1a, (bx + 60.0) as u32, y1b]), 0, "para 0 continuation must stay blank inside 64pt hanging indent");
    assert!(ink_in_rect(&px, 320, [(bx + 64.0) as u32, y1a, (bx + 220.0) as u32, y1b]) > 15, "para 0 continuation must draw starting at 64pt");
    assert!(ink_in_rect(&px, 320, [bx as u32, ya0, (bx + 56.0) as u32, ya1]) > 15, "para 1 prefix 'api' must draw flush at left edge");
    assert_eq!(ink_in_rect(&px, 320, [bx as u32, yc0, (bx + 60.0) as u32, yc1]), 0, "para 1 continuation must stay blank inside 64pt hanging indent");

    // 2. Drag selection across wrapped continuation line and into paragraph 1 selects one continuous range.
    rt.pointer_down(bx + 2.0, (y0a + y0b) as f32 * 0.5);
    rt.pointer_move(bx + 120.0, (ya0 + ya1) as f32 * 0.5);
    rt.pointer_up(bx + 120.0, (ya0 + ya1) as f32 * 0.5);
    rt.frame(1.0 / 60.0);
    let (sel_path, sel_range) = rt.text_selection().expect("dragging across wrapped hanging lines must select");
    assert!(sel_path.ends_with("logs"));
    let selected = &LOGS[sel_range];
    assert!(selected.starts_with("web"), "selection should start at web, got {:?}", selected);
    assert!(selected.contains('\n') && selected.contains("api"), "selection must span across newline into api: {:?}", selected);

    // 3. Switch to `hanging_indent_chars(9)`: continuation lines align right under column 9 ("GET" / "POST").
    rt.state.use_chars = true;
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    let px_chars = render_cpu(&rt, 320, 180);
    let node_c = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("logs")).unwrap();
    let layout_c = node_c.text_layout().unwrap().single().unwrap();
    let l1_x = layout_c.get(1).unwrap().metrics().offset + layout_c.get(1).unwrap().metrics().inline_min_coord;
    assert!(l1_x > 40.0, "9-char mono hanging indent must exceed 40px, got {l1_x}");
    let m1_c = layout_c.get(1).unwrap().metrics();
    assert_eq!(
        ink_in_rect(&px_chars, 320, [bx as u32, (by + m1_c.block_min_coord) as u32, (bx + l1_x - 2.0) as u32, (by + m1_c.block_max_coord) as u32]),
        0,
        "chars(9) continuation must leave prefix column blank",
    );

    // 4. Combining `max_lines(2)` with `hanging_indent` elides cleanly and preserves line 1's hanging indent.
    rt.state.max_lines = 2;
    rt.invalidate();
    rt.frame(3.0 / 60.0);
    let node_m = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("logs")).unwrap();
    assert!(node_m.elided.is_some(), "expected 4+ line log to elide under max_lines(2)");
    let l_m = node_m.text_layout().unwrap().single().unwrap();
    assert_eq!(l_m.len(), 2);
    let m1_m = l_m.get(1).unwrap().metrics();
    assert!(m1_m.offset + m1_m.inline_min_coord > 40.0, "elided continuation line must preserve hanging indent");
}

#[test]
fn rtl_hanging_indent_leaves_right_margin_blank_on_continuation_lines() {
    const ARABIC: &str = "مرحبا بالعالم هذه رسالة عربية طويلة تلتف إلى السطر الثاني مع مسافة بادئة معلقة";
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").padding(12.0).child(
            text(ARABIC)
                .key("rtl-hang")
                .dir(Direction::Rtl)
                .w(240.0)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(Color::WHITE)
                .wrap()
                .hanging_indent(44.0),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("rtl-hang")).unwrap();
    let [bx, by, bw, _] = el.rect;
    let right_x0 = (bx + bw - 40.0) as u32;
    let right_x1 = (bx + bw) as u32;

    let px = render_cpu(&rt, 320, 140);
    let line0_right = ink_in_rect(&px, 320, [right_x0, by as u32, right_x1, (by + 20.0) as u32]);
    let line1_right = ink_in_rect(&px, 320, [right_x0, (by + 20.0) as u32, right_x1, (by + 40.0) as u32]);
    assert!(line0_right > 15, "RTL line 0 must draw flush against right edge (ink={line0_right})");
    assert_eq!(line1_right, 0, "RTL continuation line 1 must stay indented from right edge (ink={line1_right})");
}

#[test]
fn by_line_memo_invalidation_and_dynamic_hanging_indent_update_and_settle_idle() {
    const LOGS: &str = "web    | First wrapped log line with enough words to spill across continuation lines cleanly.\n\
                        worker | Second wrapped log line with enough words to spill across continuation lines cleanly.";
    struct S {
        indent: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let indent = s.indent;
        col().key("root").padding(12.0).gap(8.0)
            .child(
                memo("memo-hang", indent.to_bits(), move || {
                    text(LOGS)
                        .w(240.0)
                        .font(mono())
                        .color(Color::WHITE)
                        .wrap_anywhere()
                        .by_line()
                        .hanging_indent(indent)
                }),
            )
            .child(
                memo("memo-root-hang", 1u32, || {
                    text(LOGS)
                        .w(240.0)
                        .font(mono())
                        .color(Color::WHITE)
                        .wrap_anywhere()
                })
                .hanging_indent(indent),
            )
    }

    let mut rt = Runtime::new(S { indent: 0.0 }, view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let cont_x = |rt: &Runtime<S>, key: &str, piece_ix: usize| {
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
        let piece = n.text_layout().unwrap().view().pieces().nth(piece_ix).unwrap();
        let m = piece.layout.get(1).unwrap().metrics();
        m.inline_min_coord + m.offset
    };

    assert_eq!(cont_x(&rt, "memo-hang", 0), 0.0);
    assert_eq!(cont_x(&rt, "memo-hang", 1), 0.0);
    assert_eq!(cont_x(&rt, "memo-root-hang", 0), 0.0);

    rt.state.indent = 52.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!((cont_x(&rt, "memo-hang", 0) - 52.0).abs() < 0.5);
    assert!((cont_x(&rt, "memo-hang", 1) - 52.0).abs() < 0.5);
    assert!((cont_x(&rt, "memo-root-hang", 0) - 52.0).abs() < 0.5);

    rt.state.indent = 0.0;
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    assert_eq!(cont_x(&rt, "memo-hang", 0), 0.0);
    assert_eq!(cont_x(&rt, "memo-hang", 1), 0.0);
    assert_eq!(cont_x(&rt, "memo-root-hang", 0), 0.0);
    // Changing hanging_indent changes wrapped line count (shifting sibling y), so settle layout motion first.
    for _ in 0..4 {
        rt.frame(0.5);
    }
    assert!(!rt.frame(1.0 / 60.0), "idle window with settled hanging_indent must ask for no frame");
}

#[test]
fn accessibility_tree_html_export_and_dir_by_paragraph_respect_hanging_indent() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").w(320.0).padding(12.0).gap(8.0)
            .child(
                text("web | First line flush while the wrapped continuation line starts indented.")
                    .key("hang-pts")
                    .w(220.0)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .wrap()
                    .selectable(true)
                    .hanging_indent(36.0),
            )
            .child(
                text("api | Character-based hanging indent for CSS export check.")
                    .key("hang-chars")
                    .w(220.0)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .wrap()
                    .hanging_indent_chars(6),
            )
            .child(
                text("First English paragraph\nمرحبا بالعالم")
                    .key("bidi-hang")
                    .w(220.0)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .wrap()
                    .spans([Span::new(0, 5).bold()])
                    .hanging_indent(28.0)
                    .dir_by_paragraph(),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Accessibility tree reflects line 0 flush and continuation line shifted by 36pt.
    let tree = rt.accessibility_tree();
    let runs: Vec<_> = tree.nodes.iter()
        .filter(|(_, n)| n.role() == rune_a11y::Role::TextRun)
        .filter(|(_, n)| n.value().is_some_and(|v| v.contains("web |") || v.contains("continuation") || v.contains("indented")))
        .collect();
    let first_run = runs.iter().find(|(_, n)| n.value().is_some_and(|v| v.starts_with("web |"))).unwrap();
    let cont_run = runs.iter().find(|(_, n)| n.value().is_some_and(|v| !v.starts_with("web |"))).unwrap();
    let x0_first = first_run.1.bounds().unwrap().x0;
    let x0_cont = cont_run.1.bounds().unwrap().x0;
    assert!((x0_cont - x0_first - 36.0).abs() < 1.5, "a11y cont run x0={x0_cont} vs line 0 x0={x0_first}");

    // `dir_by_paragraph` preserves `hanging_indent` on EVERY paragraph (unlike first-line `text_indent`).
    let p0 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("p0")).unwrap();
    let p1 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("p1")).unwrap();
    assert_eq!(p0.text().unwrap().cold.hanging_indent, HangingIndent::Points(28.0));
    assert_eq!(p1.text().unwrap().cold.hanging_indent, HangingIndent::Points(28.0));

    // HTML/CSS export emits CSS Text 3 `text-indent: <len> hanging each-line`.
    let mut export_rt = Runtime::new((), view, (360.0, 260.0), Env::default());
    export_rt.page_mode();
    export_rt.frame(0.0);
    let nodes = export_rt.export_nodes();
    let pts_node = nodes.iter().find(|n| n.inner.starts_with("web |")).unwrap();
    let chars_node = nodes.iter().find(|n| n.inner.starts_with("api |")).unwrap();
    assert!(pts_node.decls.contains(&("text-indent", "36px hanging each-line".into())), "{:?}", pts_node.decls);
    assert!(chars_node.decls.contains(&("text-indent", "6ch hanging each-line".into())), "{:?}", chars_node.decls);
}