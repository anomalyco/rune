//! Regression tests for `TextLayout::Custom` accessibility export: multiline hard-break run
//! coverage (`#6028`), long-field visible + caret lines (`#6029`), multibyte UTF-8 word starts
//! (`#6030`), `.scale()` coordinate conversion (`#6031`), and linear-time cluster mapping on
//! 65,536-character lines (`#6032`).

use std::rc::Rc;

use rune_a11y::{Node as AkNode, Role, TextDirection};

use super::RUN_MAX_BYTES;
use super::runs;
use super::super::tests_support::ak_node;
use super::super::tree::{LINE_CLASS, LINES_BOX_CLASS};
use crate::text::{
    CaretSide, CaretStop, CustomTextLayout, FontConfig, LineEnd, MeasuredLine, MeasuredText,
    PlainWrap, TextFlow, TextMeasureRequest, TextMeasurer, TextSystem, TextWidth, VisualCluster,
};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text, text_input};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");

struct GridMeasurer {
    cell_w: f32,
    line_h: f32,
}

impl GridMeasurer {
    fn new(cell_w: f32, line_h: f32) -> Rc<Self> {
        Rc::new(Self { cell_w, line_h })
    }
}

impl TextMeasurer for GridMeasurer {
    fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
        let cw = self.cell_w;
        let max_w = match req.width {
            TextWidth::MaxContent => f32::INFINITY,
            TextWidth::MinContent => 0.0,
            TextWidth::AtMost(w) => w.max(0.0),
        };
        let s = req.display;
        let bytes = s.as_bytes();
        let mut lines = Vec::new();
        let mut top = 0.0f32;
        let mut pstart = 0usize;
        loop {
            let nl = bytes[pstart..].iter().position(|&b| b == b'\n').map(|o| pstart + o);
            let raw_end = nl.unwrap_or(s.len());
            let pend = if nl.is_some() && raw_end > pstart && bytes[raw_end - 1] == b'\r' {
                raw_end - 1
            } else {
                raw_end
            };
            let para = &s[pstart..pend];
            let chars: Vec<(usize, usize)> =
                para.char_indices().map(|(i, c)| (i, i + c.len_utf8())).collect();
            if chars.is_empty() {
                lines.push(MeasuredLine {
                    bytes: pstart..pend,
                    end: if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                    top,
                    height: self.line_h,
                    baseline: top + self.line_h * 0.8,
                    advance: 0.0,
                    full_advance: 0.0,
                    clusters: Vec::new(),
                    carets: vec![CaretStop { byte: pstart, side: CaretSide::Downstream, x: 0.0 }],
                });
                top += self.line_h;
            } else {
                let mut i = 0;
                while i < chars.len() {
                    let lstart = chars[i].0;
                    let mut x = 0.0f32;
                    let mut clusters = Vec::new();
                    let mut carets =
                        vec![CaretStop { byte: pstart + lstart, side: CaretSide::Downstream, x: 0.0 }];
                    let mut lend = lstart;
                    let mut wrapped = false;
                    while i < chars.len() {
                        let (cs, ce) = chars[i];
                        if req.wrap != PlainWrap::NoWrap && !clusters.is_empty() && x + cw > max_w + 1e-4 {
                            wrapped = true;
                            break;
                        }
                        clusters.push(VisualCluster {
                            bytes: (pstart + cs)..(pstart + ce),
                            x: x..(x + cw),
                        });
                        x += cw;
                        lend = ce;
                        i += 1;
                    }
                    for (ci, cl) in clusters.iter().enumerate() {
                        let soft_last = wrapped && ci + 1 == clusters.len();
                        carets.push(CaretStop {
                            byte: cl.bytes.end,
                            side: if soft_last { CaretSide::Upstream } else { CaretSide::Downstream },
                            x: cl.x.end,
                        });
                    }
                    lines.push(MeasuredLine {
                        bytes: (pstart + lstart)..(pstart + lend),
                        end: if wrapped {
                            LineEnd::SoftWrap
                        } else if nl.is_some() {
                            LineEnd::HardBreak
                        } else {
                            LineEnd::EndOfText
                        },
                        top,
                        height: self.line_h,
                        baseline: top + self.line_h * 0.8,
                        advance: x,
                        full_advance: x,
                        clusters,
                        carets,
                    });
                    top += self.line_h;
                }
            }
            match nl {
                Some(pos) => pstart = pos + 1,
                None => break,
            }
        }
        Some(MeasuredText { lines })
    }
}

fn text_system_with(m: Rc<dyn TextMeasurer>) -> TextSystem {
    TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m))
}

fn text_runs_for<'a>(
    tree: &'a rune_a11y::TreeUpdate,
    key: &str,
) -> (&'a AkNode, Vec<(rune_a11y::NodeId, &'a AkNode)>) {
    let (_, node) = ak_node(tree, key);
    let runs = node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(id, n)| (*id, n)))
        .filter(|(_, n)| n.role() == Role::TextRun)
        .collect();
    (node, runs)
}

#[test]
fn custom_multiline_field_publishes_contiguous_runs_for_lf_and_crlf() {
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 200.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .label("Field")
                .size(240.0, 120.0)
                .on_edit(|st: &mut State| &mut st.edit),
        )
    }

    for &(content, expected_runs, expected_first_lengths) in &[
        ("a\nb", &["a\n", "b"][..], &[1u8, 1][..]),
        ("a\r\nb", &["a\r\n", "b"][..], &[1u8, 2][..]),
        ("a\n\nb", &["a\n", "\n", "b"][..], &[1u8, 1][..]),
    ] {
        let mut edit = TextEdit::new(content);
        edit.focused = true;
        edit.set_selection(content.len(), content.len());
        let ts = text_system_with(GridMeasurer::new(10.0, 20.0));
        let mut rt = Runtime::with_text(State { edit }, view, (300.0, 200.0), Env::new(true, 1.0), ts);
        rt.frame(0.0);
        let tree = rt.accessibility_tree();
        let (field, runs) = text_runs_for(&tree, "field");
        assert_eq!(runs.len(), expected_runs.len(), "run count for {content:?}");
        let values: Vec<&str> = runs.iter().map(|(_, r)| r.value().unwrap_or_default()).collect();
        assert_eq!(values, expected_runs, "run values for {content:?}");
        assert_eq!(runs[0].1.character_lengths(), expected_first_lengths);
        assert_eq!(runs[0].1.character_positions(), Some(&[0.0, 10.0][..]));
        assert_eq!(runs[0].1.character_widths(), Some(&[10.0, 0.0][..]));
        let sel = field.text_selection().expect("caret selection on multiline custom field");
        assert_eq!(sel.focus.node, runs.last().unwrap().0);
        assert_eq!(sel.focus.character_index, 1);
    }

    // Trailing hard break without an explicit trailing empty line also covers full content.
    let trailing_lf = "a\n";
    let custom = CustomTextLayout::new(
        MeasuredText {
            lines: vec![MeasuredLine {
                bytes: 0..1,
                end: LineEnd::HardBreak,
                top: 0.0,
                height: 20.0,
                baseline: 16.0,
                advance: 10.0,
                full_advance: 10.0,
                clusters: vec![VisualCluster { bytes: 0..1, x: 0.0..10.0 }],
                carets: vec![
                    CaretStop { byte: 0, side: CaretSide::Downstream, x: 0.0 },
                    CaretStop { byte: 1, side: CaretSide::Downstream, x: 10.0 },
                ],
            }],
        },
        1.0,
    );
    assert_eq!(runs::layout_end_byte(TextFlow::Custom(&custom), trailing_lf), Some(trailing_lf.len()));
    let lines = runs::lines(TextFlow::Custom(&custom), trailing_lf, &[], 1.0, [0.0, 0.0]);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].range, 0..2);
    assert_eq!(lines[0].lengths, vec![1, 1]);
    assert_eq!(lines[0].positions, vec![0.0, 10.0]);
    assert_eq!(lines[0].widths, vec![10.0, 0.0]);
}

#[test]
fn custom_long_field_publishes_visible_lines_and_offscreen_caret_line() {
    struct State {
        edit: TextEdit,
        scale: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 200.0).child(
            col().size(200.0, 100.0).scale(s.scale).origin(0.0, 0.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("long")
                    .label("Long")
                    .size(200.0, 100.0)
                    .on_edit(|st: &mut State| &mut st.edit),
            ),
        )
    }

    let line_str = "0123456789\n";
    let line_len = line_str.len();
    let total_lines = 6_500usize;
    let big = line_str.repeat(total_lines);
    assert!(big.len() > RUN_MAX_BYTES);

    let caret_line = 6_000usize;
    let caret_start = caret_line * line_len;
    let caret_end = caret_start + line_len;
    let caret_byte = caret_start + 4;

    let mut edit = TextEdit::new(big);
    edit.focused = true;
    edit.set_selection(caret_byte, caret_byte);

    let ts = text_system_with(GridMeasurer::new(8.0, 20.0));
    let mut rt = Runtime::with_text(
        State { edit, scale: 1.0 },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
        ts,
    );
    rt.frame(0.0);

    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("long")).unwrap();
    assert!(rt.core().a11y_uses_long_field(i), "custom >64KB field must use long-field path");

    let tree = rt.accessibility_tree();
    let (_, lines_box) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.class_name() == Some(LINES_BOX_CLASS))
        .expect("long custom field publishes lines box");
    let drawn_lines: Vec<&AkNode> = lines_box
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.class_name() == Some(LINE_CLASS))
        .collect();
    assert!(!drawn_lines.is_empty(), "visible custom lines must be published");
    assert!(drawn_lines.len() <= 32, "windowed long custom field must not publish all {total_lines} lines");

    // First visible line covers bytes 0..11 with exact geometry.
    assert_eq!(drawn_lines[0].author_id(), Some("0:11"));
    assert_eq!(drawn_lines[0].character_lengths().len(), line_len);
    assert_eq!(drawn_lines[0].character_widths().unwrap()[0], 8.0);
    assert_eq!(drawn_lines[0].character_widths().unwrap()[line_len - 1], 0.0);
    let h1 = drawn_lines[0].bounds().map(|b| (b.y1 - b.y0) as f32).expect("line bounds at 1x");
    assert!((h1 - 20.0).abs() < 0.5, "line height at 1x: {h1}");

    // Off-screen focused caret line (line 6000) is included for magnifier tracking.
    let expected_caret_id = format!("{caret_start}:{caret_end}");
    assert!(
        drawn_lines.iter().any(|n| n.author_id() == Some(expected_caret_id.as_str())),
        "expected focused caret line {expected_caret_id:?} among {:?}",
        drawn_lines.iter().map(|n| n.author_id()).collect::<Vec<_>>(),
    );

    // Scaling the long custom field scales published line bounds 2x.
    rt.update(|s, tx| {
        s.scale = 2.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let tree2 = rt.accessibility_tree();
    let h2 = tree2
        .nodes
        .iter()
        .find(|(_, n)| n.class_name() == Some(LINE_CLASS))
        .and_then(|(_, n)| n.bounds())
        .map(|b| (b.y1 - b.y0) as f32)
        .expect("line bounds at 2x");
    assert!((h2 - 40.0).abs() < 0.5, "long custom field line height scales 2x: {h1} -> {h2}");
}

#[test]
fn custom_multibyte_word_starts_use_char_indices_not_byte_limits() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(400.0, 120.0)
            .child(text("éé x").key("accent").selectable(true).font(TextStyle::new(14.0, 400.0)))
            .child(
                text("café 🦀 world")
                    .key("emoji")
                    .selectable(true)
                    .font(TextStyle::new(14.0, 400.0)),
            )
    }

    let ts = text_system_with(GridMeasurer::new(10.0, 20.0));
    let mut rt = Runtime::with_text((), view, (400.0, 120.0), Env::new(true, 1.0), ts);
    rt.frame(0.0);
    let tree = rt.accessibility_tree();

    // "éé x": char 0='é'(2B), 1='é'(2B), 2=' '(1B), 3='x'(1B) -> word starts at char 2 and 3.
    let (_, accent_runs) = text_runs_for(&tree, "accent");
    assert_eq!(accent_runs.len(), 1);
    let accent = accent_runs[0].1;
    assert_eq!(accent.character_lengths(), &[2, 2, 1, 1]);
    assert!(accent.word_starts().contains(&2), "space boundary at char 2: {:?}", accent.word_starts());
    assert!(accent.word_starts().contains(&3), "'x' word start at char 3: {:?}", accent.word_starts());
    for &ws in accent.word_starts() {
        assert!((ws as usize) < accent.character_lengths().len(), "word_start {ws} out of bounds");
    }

    // "café 🦀 world": "café" (4 chars) + ' ' (4) + '🦀' (5) + ' ' (6) + "world" (7..12).
    let (_, emoji_runs) = text_runs_for(&tree, "emoji");
    assert_eq!(emoji_runs.len(), 1);
    let emoji = emoji_runs[0].1;
    assert_eq!(emoji.character_lengths(), &[1, 1, 1, 2, 1, 4, 1, 1, 1, 1, 1, 1]);
    assert!(emoji.word_starts().contains(&5), "emoji at char 5: {:?}", emoji.word_starts());
    assert!(emoji.word_starts().contains(&7), "'world' at char 7: {:?}", emoji.word_starts());
    for w in emoji.word_starts().windows(2) {
        assert!(w[0] < w[1], "word_starts strictly ascending: {:?}", emoji.word_starts());
    }
    for &ws in emoji.word_starts() {
        assert!((ws as usize) < emoji.character_lengths().len());
    }
}

#[test]
fn custom_lines_scale_bounds_and_character_rects_under_el_scale() {
    fn view(scale: &f32, _: &mut Cx<f32>) -> El {
        col().size(500.0, 200.0).child(
            col().size(200.0, 60.0).scale(*scale).origin(0.0, 0.0).child(
                text("abcd")
                    .key("t")
                    .selectable(true)
                    .font(TextStyle::new(14.0, 400.0))
                    .padding(10.0),
            ),
        )
    }

    for dpi in [1.0f32, 2.0f32] {
        let measure_at = |el_scale: f32| {
            let ts = text_system_with(GridMeasurer::new(10.0, 20.0));
            let mut rt = Runtime::with_text(el_scale, view, (500.0, 200.0), Env::new(true, dpi), ts);
            rt.frame(0.0);
            let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("t")).unwrap();
            rt.core().a11y_lines(i).expect("custom a11y_lines").1
        };

        let l1 = measure_at(1.0);
        let l2 = measure_at(2.0);
        assert_eq!(l1.len(), 1);
        assert_eq!(l2.len(), 1);
        assert!((l1[0].rect[2] - 40.0).abs() < 1e-3, "dpi={dpi} 1x width: {:?}", l1[0].rect);
        assert!((l1[0].rect[3] - 20.0).abs() < 1e-3, "dpi={dpi} 1x height: {:?}", l1[0].rect);
        assert!((l2[0].rect[0] - l1[0].rect[0] * 2.0).abs() < 1e-3, "dpi={dpi} scaled origin x");
        assert!((l2[0].rect[1] - l1[0].rect[1] * 2.0).abs() < 1e-3, "dpi={dpi} scaled origin y");
        assert!((l2[0].rect[2] - 80.0).abs() < 1e-3, "dpi={dpi} 2x width: {:?}", l2[0].rect);
        assert!((l2[0].rect[3] - 40.0).abs() < 1e-3, "dpi={dpi} 2x height: {:?}", l2[0].rect);
        assert_eq!(l1[0].positions, vec![0.0, 10.0, 20.0, 30.0]);
        assert_eq!(l1[0].widths, vec![10.0; 4]);
        assert_eq!(l2[0].positions, vec![0.0, 20.0, 40.0, 60.0]);
        assert_eq!(l2[0].widths, vec![20.0; 4]);
    }
}

#[test]
fn custom_lines_65536_char_line_uses_linear_cluster_scan() {
    let n = RUN_MAX_BYTES;
    let content = "a".repeat(n);
    let cw = 8.0f32;
    let clusters: Vec<VisualCluster> = (0..n)
        .map(|i| VisualCluster {
            bytes: i..(i + 1),
            x: (i as f32 * cw)..((i + 1) as f32 * cw),
        })
        .collect();
    let custom = CustomTextLayout::new(
        MeasuredText {
            lines: vec![MeasuredLine {
                bytes: 0..n,
                end: LineEnd::EndOfText,
                top: 0.0,
                height: 20.0,
                baseline: 16.0,
                advance: n as f32 * cw,
                full_advance: n as f32 * cw,
                clusters,
                carets: Vec::new(),
            }],
        },
        1.0,
    );
    let lines = runs::lines(TextFlow::Custom(&custom), &content, &[], 1.0, [0.0, 0.0]);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].range, 0..n);
    assert_eq!(lines[0].lengths.len(), n);
    assert_eq!(lines[0].positions.len(), n);
    assert_eq!(lines[0].widths.len(), n);
    assert_eq!(lines[0].positions[0], 0.0);
    assert_eq!(lines[0].positions[n - 1], (n - 1) as f32 * cw);
    assert_eq!(lines[0].widths[0], cw);
    assert_eq!(lines[0].widths[n - 1], cw);
    assert_eq!(lines[0].rect, [0.0, 0.0, n as f32 * cw, 20.0]);

    // Unsorted (visual-order) RTL clusters, multi-byte clusters, and gaps also map accurately.
    let mixed = "abcd";
    let unsorted = CustomTextLayout::new(
        MeasuredText {
            lines: vec![MeasuredLine {
                bytes: 0..4,
                end: LineEnd::EndOfText,
                top: 0.0,
                height: 20.0,
                baseline: 16.0,
                advance: 40.0,
                full_advance: 40.0,
                clusters: vec![
                    VisualCluster { bytes: 3..4, x: 0.0..10.0 },
                    VisualCluster { bytes: 0..2, x: 20.0..40.0 },
                ],
                carets: Vec::new(),
            }],
        },
        1.0,
    );
    let ulines = runs::lines(TextFlow::Custom(&unsorted), mixed, &[], 1.0, [0.0, 0.0]);
    assert_eq!(ulines.len(), 1);
    // Visual progression 0..2 at x=20..40 and 3..4 at x=0..10 is RTL, so TextRun positions are
    // measured from the run's right edge (x1=40): 0..2 -> 40-40=0 (w=20), 3..4 -> 40-10=30 (w=10).
    assert!(ulines[0].rtl);
    assert_eq!(ulines[0].positions, vec![0.0, 0.0, 0.0, 30.0]);
    assert_eq!(ulines[0].widths, vec![20.0, 0.0, 0.0, 10.0]);

    // Unsorted LTR clusters (out of byte order, still progressing left-to-right).
    let unsorted_ltr = single_custom_line(
        0..4,
        LineEnd::EndOfText,
        40.0,
        vec![VisualCluster { bytes: 3..4, x: 30.0..40.0 }, VisualCluster { bytes: 0..2, x: 0.0..20.0 }],
        Vec::new(),
    );
    let ltr = runs::lines(TextFlow::Custom(&unsorted_ltr), mixed, &[], 1.0, [0.0, 0.0]);
    assert_eq!(ltr.len(), 1);
    assert!(!ltr[0].rtl);
    assert_eq!(ltr[0].positions, vec![0.0, 0.0, 0.0, 30.0]);
    assert_eq!(ltr[0].widths, vec![20.0, 0.0, 0.0, 10.0]);
}

fn single_custom_line(
    bytes: std::ops::Range<usize>,
    end: LineEnd,
    advance: f32,
    clusters: Vec<VisualCluster>,
    carets: Vec<CaretStop>,
) -> CustomTextLayout {
    CustomTextLayout::new(
        MeasuredText {
            lines: vec![MeasuredLine {
                bytes,
                end,
                top: 0.0,
                height: 20.0,
                baseline: 16.0,
                advance,
                full_advance: advance,
                clusters,
                carets,
            }],
        },
        1.0,
    )
}

fn drawn_line_ids(tree: &rune_a11y::TreeUpdate) -> Vec<String> {
    let (_, bx) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.class_name() == Some(LINES_BOX_CLASS))
        .expect("lines box");
    bx.children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.class_name() == Some(LINE_CLASS))
        .filter_map(|n| n.author_id().map(str::to_owned))
        .collect()
}

#[test]
fn custom_long_field_full_512_viewport_reserves_offscreen_caret_and_honors_soft_wrap_affinity() {
    struct State {
        edit: TextEdit,
    }
    fn view_tall(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 1400.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("long512")
                .label("Long512")
                .size(200.0, 1400.0)
                .on_edit(|st: &mut State| &mut st.edit),
        )
    }

    let line_str = "0123456789\n";
    let line_len = line_str.len();
    let big = line_str.repeat(6_500);
    assert!(big.len() > RUN_MAX_BYTES);
    let caret_start = 6_000 * line_len;
    let caret_end = caret_start + line_len;
    let mut edit = TextEdit::new(big);
    edit.focused = true;
    edit.set_selection(caret_start + 3, caret_start + 3);

    // 2pt line height in a 1400pt clip band yields 700 visible rows (> 512 budget).
    let ts = text_system_with(GridMeasurer::new(8.0, 2.0));
    let mut rt = Runtime::with_text(State { edit }, view_tall, (400.0, 1400.0), Env::new(true, 1.0), ts);
    rt.frame(0.0);
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("long512")).unwrap();
    assert!(rt.core().a11y_uses_long_field(i));

    let ids = drawn_line_ids(&rt.accessibility_tree());
    assert_eq!(ids.len(), 512, "viewport must stay within the 512-row budget");
    assert_eq!(ids[0], "0:11");
    let expected_caret = format!("{caret_start}:{caret_end}");
    assert_eq!(
        ids.last().map(String::as_str),
        Some(expected_caret.as_str()),
        "off-screen caret line must be published even when 512 visible rows fill the viewport",
    );

    // Soft-wrap caret affinity: shift line 0 (bytes 0..10, y=0..20) above clip_y=[0, 120] while
    // line 1 (bytes 10..20, y=20..40) stays visible.
    fn view_wrapped(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 120.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("wrap_long")
                .label("WrapLong")
                .absolute(0.0, -25.0)
                .size(100.0, 200.0)
                .on_edit(|st: &mut State| &mut st.edit),
        )
    }

    let mut wedit = TextEdit::new("a".repeat(RUN_MAX_BYTES + 100));
    wedit.focused = true;
    wedit.set_selection(10, 10);
    wedit.affinity = rune_core::Affinity::Downstream;

    let ts2 = text_system_with(GridMeasurer::new(10.0, 20.0));
    let mut rt2 = Runtime::with_text(State { edit: wedit }, view_wrapped, (400.0, 120.0), Env::new(true, 1.0), ts2);
    rt2.frame(0.0);
    let downstream_ids = drawn_line_ids(&rt2.accessibility_tree());
    assert!(downstream_ids.iter().any(|id| id == "10:20"), "line 1 visible: {downstream_ids:?}");
    assert!(
        !downstream_ids.iter().any(|id| id == "0:10"),
        "downstream caret at byte 10 is already covered by visible line 1: {downstream_ids:?}",
    );

    rt2.update(|s, _| {
        s.edit.set_selection(10, 10);
        s.edit.affinity = rune_core::Affinity::Upstream;
    });
    rt2.frame(1.0 / 60.0);
    let upstream_ids = drawn_line_ids(&rt2.accessibility_tree());
    assert!(
        upstream_ids.iter().any(|id| id == "0:10"),
        "upstream caret at soft wrap must publish off-screen line 0: {upstream_ids:?}",
    );
    assert!(upstream_ids.iter().any(|id| id == "10:20"));
}

#[test]
fn custom_lines_union_duplicate_and_overlapping_byte_clusters() {
    // Exact duplicate byte spans (0..1 split across [4..10] and [0..6] -> union [0..10]) and
    // partially overlapping byte spans (1..3 at [10..18] + 2..4 at [18..34] -> union 1..4 [10..34]).
    let custom = single_custom_line(
        0..4,
        LineEnd::EndOfText,
        34.0,
        vec![
            VisualCluster { bytes: 0..1, x: 4.0..10.0 },
            VisualCluster { bytes: 0..1, x: 0.0..6.0 },
            VisualCluster { bytes: 1..3, x: 10.0..18.0 },
            VisualCluster { bytes: 2..4, x: 18.0..34.0 },
        ],
        Vec::new(),
    );
    let lines = runs::lines(TextFlow::Custom(&custom), "abcd", &[], 1.0, [0.0, 0.0]);
    assert_eq!(lines.len(), 1);
    assert!(!lines[0].rtl);
    assert_eq!(lines[0].positions, vec![0.0, 10.0, 10.0, 10.0]);
    assert_eq!(lines[0].widths, vec![10.0, 24.0, 0.0, 0.0]);

    // Multi-byte UTF-8 character with split duplicate byte spans ('🦀' = 0..4, 'a' = 4..5).
    let emoji = single_custom_line(
        0..5,
        LineEnd::EndOfText,
        30.0,
        vec![
            VisualCluster { bytes: 0..4, x: 0.0..12.0 },
            VisualCluster { bytes: 0..4, x: 12.0..20.0 },
            VisualCluster { bytes: 4..5, x: 20.0..30.0 },
        ],
        Vec::new(),
    );
    let elines = runs::lines(TextFlow::Custom(&emoji), "🦀a", &[], 1.0, [0.0, 0.0]);
    assert_eq!(elines.len(), 1);
    assert!(!elines[0].rtl);
    assert_eq!(elines[0].lengths, vec![4, 1]);
    assert_eq!(elines[0].positions, vec![0.0, 20.0]);
    assert_eq!(elines[0].widths, vec![20.0, 10.0]);
}

#[test]
fn custom_lines_detect_rtl_direction_for_runs_and_long_fields() {
    let content = "אבג\n";
    let rtl_custom = single_custom_line(
        0..6,
        LineEnd::HardBreak,
        30.0,
        vec![
            VisualCluster { bytes: 4..6, x: 10.0..20.0 },
            VisualCluster { bytes: 2..4, x: 20.0..30.0 },
            VisualCluster { bytes: 0..2, x: 30.0..40.0 },
        ],
        Vec::new(),
    );

    // Role::TextRun path: rtl = true, positions measured from right edge (x1 = 40) leftward.
    let run_lines = runs::lines(TextFlow::Custom(&rtl_custom), content, &[], 1.0, [0.0, 0.0]);
    assert_eq!(run_lines.len(), 1);
    assert!(run_lines[0].rtl);
    assert_eq!(run_lines[0].rect, [10.0, 0.0, 30.0, 20.0]);
    assert_eq!(run_lines[0].lengths, vec![2, 2, 2, 1]);
    assert_eq!(run_lines[0].positions, vec![0.0, 10.0, 20.0, 30.0]);
    assert_eq!(run_lines[0].widths, vec![10.0, 10.0, 10.0, 0.0]);

    // Long-field path: rtl = true, positions measured from left edge (x0 = 10) rightward, break at 0.
    let lf = runs::build_custom_line(&rtl_custom, 0, content, 1.0, [0.0, 0.0], false)
        .expect("long-field custom RTL line");
    assert!(lf.rtl);
    assert_eq!(lf.rect, [10.0, 0.0, 30.0, 20.0]);
    assert_eq!(lf.positions, vec![20.0, 10.0, 0.0, 0.0]);
    assert_eq!(lf.widths, vec![10.0, 10.0, 10.0, 0.0]);

    // Single-cluster RTL inferred from caret progression or inverted cluster x span.
    let single_caret = single_custom_line(
        0..2,
        LineEnd::EndOfText,
        10.0,
        vec![VisualCluster { bytes: 0..2, x: 0.0..10.0 }],
        vec![
            CaretStop { byte: 0, side: CaretSide::Downstream, x: 10.0 },
            CaretStop { byte: 2, side: CaretSide::Downstream, x: 0.0 },
        ],
    );
    assert!(runs::lines(TextFlow::Custom(&single_caret), "א", &[], 1.0, [0.0, 0.0])[0].rtl);

    let single_inv = single_custom_line(
        0..2,
        LineEnd::EndOfText,
        10.0,
        vec![VisualCluster { bytes: 0..2, x: 10.0..0.0 }],
        Vec::new(),
    );
    assert!(runs::lines(TextFlow::Custom(&single_inv), "א", &[], 1.0, [0.0, 0.0])[0].rtl);

    // End-to-end AccessKit tree publishes TextDirection::RightToLeft on custom RTL TextRun.
    struct RtlGridMeasurer;
    impl TextMeasurer for RtlGridMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            let chars: Vec<(usize, usize)> =
                req.display.char_indices().map(|(i, c)| (i, i + c.len_utf8())).collect();
            let total_w = chars.len() as f32 * 10.0;
            let clusters = chars
                .iter()
                .enumerate()
                .map(|(k, &(s, e))| {
                    let right = total_w - k as f32 * 10.0;
                    VisualCluster { bytes: s..e, x: (right - 10.0)..right }
                })
                .collect();
            Some(MeasuredText {
                lines: vec![MeasuredLine {
                    bytes: 0..req.display.len(),
                    end: LineEnd::EndOfText,
                    top: 0.0,
                    height: 20.0,
                    baseline: 16.0,
                    advance: total_w,
                    full_advance: total_w,
                    clusters,
                    carets: Vec::new(),
                }],
            })
        }
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 80.0).child(
            text("אבג").key("rtl_custom").selectable(true).font(TextStyle::new(14.0, 400.0)),
        )
    }

    let ts = text_system_with(Rc::new(RtlGridMeasurer));
    let mut rt = Runtime::with_text((), view, (300.0, 80.0), Env::new(true, 1.0), ts);
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, rtl_runs) = text_runs_for(&tree, "rtl_custom");
    assert_eq!(rtl_runs.len(), 1);
    let run = rtl_runs[0].1;
    assert_eq!(run.text_direction(), Some(TextDirection::RightToLeft));
    assert_eq!(run.character_lengths(), &[2, 2, 2]);
    assert_eq!(run.character_positions(), Some(&[0.0, 10.0, 20.0][..]));
    assert_eq!(run.character_widths(), Some(&[10.0, 10.0, 10.0][..]));
}
