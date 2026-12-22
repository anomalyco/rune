use crate::color::Color;
use crate::el::{Align, col, text, text_input};
use crate::text::{Span, TextFlow, TextLayout};
use crate::{
    Cx, Direction, El, Env, GrowthSpec, Ime, Runtime, ScrollSpec, TextEdit, TextStyle,
    VirtualSelectionAffinity, VirtualSelectionEndpoint,
};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn mono_style() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(20.0).mono()
}

#[test]
fn nowrap_multiline_input_uses_paragraph_layout_reuses_paragraphs_and_supports_ime_and_single_line_guard() {
    struct App {
        edit: TextEdit,
        single: TextEdit,
    }
    let mut lines: Vec<String> = (0..520).map(|i| format!("let item_{i:03} = {i};")).collect();
    let wide = format!("let wide_line = \"{}\";", "0123456789".repeat(12));
    lines[260] = wide.clone();
    let mut edit = TextEdit::new(lines.join("\n"));
    edit.focused = true;
    let line260_start = edit.text.find(&wide).unwrap();
    edit.set_caret(line260_start + 5);

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let spans = vec![Span::new(0, 3).color(Color::WHITE)];
        col().w_full().h_full().children([
            col().key("vp").size(240.0, 120.0).scroll_xy().child(
                text_input(&s.edit, mono_style())
                    .key("editor")
                    .nowrap()
                    .spans(spans)
                    .on_edit(|s: &mut App| &mut s.edit)
                    .on_submit(|s: &mut App, _| { s.edit.insert("\n"); }),
            ),
            text_input(&s.single, mono_style())
                .key("single-guarded")
                .single_line()
                .by_line()
                .dir_by_paragraph()
                .size(160.0, 24.0)
                .on_edit(|s: &mut App| &mut s.single),
        ])
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        App { edit, single: TextEdit::new("single line stays single") },
        view,
        (320.0, 200.0),
        Env::new(true, 2.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.frame(0.0);

    let editor_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("editor")).unwrap();
    let TextLayout::Paragraphs(pl0) = editor_node.text_layout().expect("editor layout") else {
        panic!("multi-line nowrap input must use ParagraphLayout");
    };
    assert!(pl0.waiting(), "520-line nowrap input defers offscreen ASCII lines on frame 0");
    let editor_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("editor")).unwrap();
    assert!(editor_el.rect[2] > 700.0, "offscreen wide line drives scroll_x natural width: {}", editor_el.rect[2]);
    assert!((editor_el.rect[3] - 520.0 * 20.0).abs() <= 1.0, "exact 520-line height: {}", editor_el.rect[3]);

    // Single-line input must stay TextLayout::Single even with .by_line().dir_by_paragraph().
    let single_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("single-guarded")).unwrap();
    assert!(matches!(single_node.text_layout(), Some(TextLayout::Single(_))), "single_line must remain Single");

    // Fill waiting paragraphs so interactive editing at line 260 tests warm reuse.
    let mut filled = false;
    for step in 1..1000 {
        rt.frame(step as f64 / 60.0);
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("editor")).unwrap();
        if matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if !p.waiting()) {
            filled = true;
            break;
        }
    }
    assert!(filled, "background text fill should finish shaping all 520 paragraphs");

    // Focus editor via click or directly mark focus owner, then type a character on line 260.
    rt.update(|s, _| {
        s.edit.set_caret(line260_start + 5);
        s.edit.insert("Z");
    });
    let shaped_before = rt.text.shaped;
    rt.frame(1.0);
    let shaped_delta = rt.text.shaped - shaped_before;
    assert!(shaped_delta <= 2, "single-character edit on 520-line nowrap input shaped {shaped_delta} (expected <= 2)");

    // IME preedit insert & commit on nowrap ParagraphLayout preserves layout count and text.
    rt.update(|s, _| {
        assert!(!s.edit.ime(&Ime::Preedit("漢字".into(), Some((6, 6)), Vec::new())).submit);
    });
    rt.frame(1.1);
    let preedit_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("editor")).unwrap();
    assert!(matches!(preedit_node.text_layout(), Some(TextLayout::Paragraphs(_))));
    rt.update(|s, _| {
        assert!(!s.edit.ime(&Ime::Commit("漢字".into())).submit);
    });
    rt.frame(1.2);
    assert!(rt.state.edit.text.contains("漢字"));
}

#[test]
fn nowrap_by_line_end_aligned_gutter_uses_paragraph_layout_and_reuses_prefix() {
    struct GutterDoc {
        lines: usize,
    }
    fn view(s: &GutterDoc, _: &mut Cx<GutterDoc>) -> El {
        let nums = (1..=s.lines).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        col().w(64.0).child(
            text(nums)
                .key("nums")
                .font(mono_style())
                .align(Align::End)
                .w_full()
                .by_line(),
        )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        GutterDoc { lines: 400 },
        view,
        (200.0, 200.0),
        Env::new(true, 2.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.frame(0.0);

    let nums_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("nums")).unwrap();
    let TextLayout::Paragraphs(pl0) = nums_node.text_layout().expect("nums layout") else {
        panic!("nowrap by_line text must use ParagraphLayout");
    };
    let h0 = TextFlow::Paragraphs(pl0).height();
    assert!((h0 - 400.0 * 20.0 * 2.0).abs() <= 1.0, "400-line gutter height: {h0}");

    // Finish background lazy paragraph fill before measuring the incremental 1-line append.
    for step in 1..1000 {
        rt.frame(step as f64 / 60.0);
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("nums")).unwrap();
        if matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if !p.waiting()) {
            break;
        }
    }

    // Appending one line (400 -> 401) reuses prefix paragraphs instead of reshaping all 401.
    let shaped_before = rt.text.shaped;
    rt.update(|s, _| s.lines = 401);
    rt.frame(1.0 / 60.0);
    let delta = rt.text.shaped - shaped_before;
    assert!(delta <= 4, "appending 1 gutter line should reshape <= 4 paragraphs, got {delta}");
    let nums_after = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("nums")).unwrap();
    let TextLayout::Paragraphs(pl1) = nums_after.text_layout().unwrap() else {
        panic!("still ParagraphLayout");
    };
    assert!((TextFlow::Paragraphs(pl1).height() - 401.0 * 20.0 * 2.0).abs() <= 1.0);
}

#[test]
fn nowrap_rtl_short_line_virtual_selection_line_x_bounds_aligns_with_caret() {
    struct RtlApp {
        doc: String,
    }
    let doc = "שלום עולם שורה ארוכה מאוד שלא אמורה להישבר\nקצר\nשורה".to_owned();
    let short_start = doc.find("קצר").unwrap();

    fn view(_s: &RtlApp, _: &mut Cx<RtlApp>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .key("root")
            .size(640.0, 200.0)
            .child(
                col()
                    .key("scroll")
                    .size(640.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .selection_group(true)
                            .virtual_rows(
                                1,
                                80.0,
                                |_: &RtlApp, _| "row-0".into(),
                                move |s, _| {
                                    text(s.doc.clone())
                                        .font(style)
                                        .dir(Direction::Rtl)
                                        .by_line()
                                        .selectable(true)
                                },
                            ),
                    ),
            )
    }

    let mut rt = Runtime::new(RtlApp { doc }, view, (640.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.016);

    let row_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path.as_str() == "root/scroll/list/row-0").expect("row-0 node");
    let TextLayout::Paragraphs(pl) = row_node.text_layout().expect("row-0 layout") else {
        panic!("RTL nowrap by_line text must use ParagraphLayout");
    };
    let short_piece = TextFlow::Paragraphs(pl).piece_at(short_start);
    assert!(short_piece.x > 10.0, "short RTL nowrap paragraph must shift right, got x={}", short_piece.x);

    let long_ep = VirtualSelectionEndpoint::new("root/scroll/list", "row-0", "", 0);
    let short_ep = VirtualSelectionEndpoint::new("root/scroll/list", "row-0", "", short_start);
    let long_geo = rt
        .virtual_selection_endpoint_geometry(&long_ep, VirtualSelectionAffinity::Downstream)
        .ready()
        .expect("long RTL line geometry");
    let short_geo = rt
        .virtual_selection_endpoint_geometry(&short_ep, VirtualSelectionAffinity::Downstream)
        .ready()
        .expect("short RTL line geometry");

    assert!(short_geo.visible, "short RTL endpoint must be visible");
    assert!(short_geo.line_rect[2] > 0.0, "short RTL line_rect must have positive width");
    let caret_x = short_geo.caret_rect[0];
    let line_x0 = short_geo.line_rect[0];
    let line_x1 = short_geo.line_rect[0] + short_geo.line_rect[2];
    assert!(
        caret_x >= line_x0 - 2.0 && caret_x <= line_x1 + 2.0,
        "short RTL nowrap line_rect [{line_x0}, {line_x1}] must align with caret x={caret_x}",
    );
    assert!(
        line_x0 > long_geo.line_rect[0] + 10.0,
        "short RTL line_rect.x ({line_x0}) must be shifted right of long line ({})",
        long_geo.line_rect[0],
    );
}
