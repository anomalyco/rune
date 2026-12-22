//! Headless Runtime tests for `El::no_wrap_range` / `El::no_wrap_ranges`.

use super::*;
use crate::color::Color;
use crate::el::{col, text, text_input};
use crate::{Direction, Env, Link, Span, TextCase, TextEdit, TextStyle};

fn node_lines<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> Vec<&'a str> {
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).expect("node by key");
    let spec = n.text().expect("text spec");
    let text = spec.display_str(n.input.as_deref());
    let flow = n.text_layout().expect("text layout").view();
    let mut out = Vec::new();
    for piece in flow.pieces_in(0.0, f32::INFINITY) {
        for li in piece.line_range() {
            if let Some(l) = piece.layout.get(li) {
                let r = l.text_range();
                out.push(&text[piece.content(r.start)..piece.content(r.end)]);
            }
        }
    }
    out
}

#[test]
fn span_literal_construction_remains_unchanged() {
    // Compile-time guard: `Span` is literal-built by apps (`AGENTS.md`); adding any field
    // (even private) would break this exact struct literal.
    let s = Span {
        start: 0,
        end: 5,
        weight: Some(600.0),
        mono: false,
        size: Some(14.0),
        color: Some(Color::WHITE),
        bg: None,
        bg_pad: 0.0,
        underline: None,
        italic: false,
    };
    assert_eq!((s.start, s.end), (0, 5));
}

#[test]
fn el_no_wrap_range_moves_suffix_whole_and_keeps_copy_and_a11y_byte_identical() {
    const AUTH: &str = "A long paragraph with enough words before (Edit description)";
    let suffix = AUTH.find("(Edit").unwrap()..AUTH.len();
    let with_space = (suffix.start - 1)..AUTH.len();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    let fit_edit = crate::text::measure("A long paragraph with enough words before (Edit", &[], style, None).0;
    let fit_all = crate::text::measure(AUTH, &[], style, None).0;
    let box_w = ((fit_edit + fit_all) * 0.5).ceil();
    assert!(fit_edit + 2.0 < box_w && box_w + 2.0 < fit_all);

    struct S {
        box_w: f32,
        style: TextStyle,
        suffix: std::ops::Range<usize>,
        with_space: std::ops::Range<usize>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w(s.box_w).gap(8.0)
            .child(
                text(AUTH)
                    .key("plain")
                    .w(s.box_w)
                    .font(s.style)
                    .wrap()
                    .selectable(true)
                    .spans([Span::new(s.suffix.start, s.suffix.end).color(Color::WHITE)]),
            )
            .child(
                text(AUTH)
                    .key("nowrap-parens")
                    .w(s.box_w)
                    .font(s.style)
                    .wrap()
                    .selectable(true)
                    .spans([Span::new(s.suffix.start, s.suffix.end).color(Color::WHITE)])
                    .no_wrap_range(s.suffix.clone()),
            )
            .child(
                text(AUTH)
                    .key("nowrap-space")
                    .w(s.box_w)
                    .font(s.style)
                    .wrap()
                    .selectable(true)
                    .spans([Span::new(s.with_space.start, s.with_space.end).color(Color::WHITE)])
                    .no_wrap_range(s.with_space.clone()),
            )
    }

    let state = S { box_w, style, suffix, with_space };
    let mut rt = Runtime::new(state, view, (420.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Without no_wrap_range, "(Edit" and "description)" split across lines.
    let plain_lines = node_lines(&rt, "plain");
    assert_eq!(plain_lines.len(), 2, "baseline must wrap: {plain_lines:?}");
    assert!(plain_lines[0].contains("(Edit") && plain_lines[1].contains("description)"));

    // With no_wrap_range over "(Edit description)", the whole range moves onto line 1.
    let parens_lines = node_lines(&rt, "nowrap-parens");
    assert_eq!(parens_lines.len(), 2, "expected 2 lines: {parens_lines:?}");
    assert_eq!(parens_lines[1], "(Edit description)", "{parens_lines:?}");

    // With no_wrap_range over " (Edit description)", zero break falls inside that range.
    let space_lines = node_lines(&rt, "nowrap-space");
    assert!(space_lines.len() >= 2, "expected wrapping: {space_lines:?}");
    assert!(
        space_lines.iter().any(|l| l.contains(" (Edit description)")),
        "leading-space suffix must stay intact: {space_lines:?}",
    );

    // Copied text and authored content are byte-for-byte identical (zero U+00A0 NBSPs).
    for key in ["nowrap-parens", "nowrap-space"] {
        let node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
        let spec = node.text().unwrap();
        assert_eq!(spec.content, AUTH);
        let copied = spec.copy_slice(0, spec.content.len() as u32).unwrap();
        assert_eq!(copied, AUTH);
        assert!(!copied.contains('\u{00A0}'), "must never insert NBSPs");
    }

    // Accessible name / text runs stay byte-for-byte identical to authored string (zero NBSPs).
    let tree = rt.accessibility_tree();
    let label_values: Vec<&str> = tree
        .nodes
        .iter()
        .filter_map(|(_, n)| (n.role() == rune_a11y::Role::Label).then(|| n.value()).flatten())
        .collect();
    assert!(
        label_values.iter().filter(|&&v| v == AUTH).count() >= 3,
        "accessible label text must stay byte-for-byte authored: {label_values:?}",
    );
    assert!(
        tree.nodes.iter().all(|(_, n)| n.value().is_none_or(|v| !v.contains('\u{00A0}'))),
        "accessibility tree must contain zero NBSPs",
    );
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn el_no_wrap_range_builder_hygiene() {
    // Plain text and invalid ranges keep `TextCold` unallocated.
    let plain = text("café hello");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());

    let ignored = text("café hello")
        .no_wrap_range(5..5)     // empty
        .no_wrap_range(8..2)     // inverted
        .no_wrap_range(4..7)     // non-char-boundary ('é' is 3..5)
        .no_wrap_range(500..600); // out-of-bounds
    assert!(ignored.text.as_ref().unwrap().cold.is_empty());

    // `text_input` accepts valid `no_wrap_range` and applies the same hygiene rules.
    let edit = TextEdit::new("café hello".to_string());
    let field_ignored = text_input(&edit, TextStyle::new(14.0, 400.0))
        .no_wrap_range(5..5)
        .no_wrap_range(8..2)
        .no_wrap_range(4..7)
        .no_wrap_range(500..600);
    assert!(field_ignored.text.as_ref().unwrap().cold.no_wrap_ranges.is_empty());

    let edit2 = TextEdit::new("hello world".to_string());
    let field = text_input(&edit2, TextStyle::new(14.0, 400.0))
        .no_wrap_ranges([0..5, 3..8, 8..100]);
    // Overlapping 0..5 and 3..8 merge into 0..8; touching 8..11 stays separate.
    assert_eq!(field.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(0, 8), (8, 11)]);

    // `set_content` clears stale no_wrap_ranges.
    let mut el = text("hello world").no_wrap_range(0..11);
    assert_eq!(el.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(0, 11)]);
    el.set_content("short");
    assert!(el.text.as_ref().unwrap().cold.no_wrap_ranges.is_empty());
}

#[test]
fn el_no_wrap_range_survives_max_lines_case_isolate_dir_by_paragraph_and_html_export() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    // 1. max_lines + no_wrap_range elides without breaking surviving range.
    const CLAMP_TXT: &str = "Intro words (Keep Whole) followed by many more words that overflow two lines easily";
    let keep = CLAMP_TXT.find("(Keep Whole)").unwrap()..CLAMP_TXT.find(" followed").unwrap();

    // 2. text_case(Uppercase) changes byte lengths ('ﬁ' 3 bytes -> "FI" 2 bytes) and remaps range.
    const CASE_TXT: &str = "ﬁle prefix words (Edit description)";
    let case_suffix = CASE_TXT.find("(Edit").unwrap()..CASE_TXT.len();
    let fit_case_edit = crate::text::measure("FILE PREFIX WORDS (EDIT", &[], style, None).0;
    let fit_case_all = crate::text::measure("FILE PREFIX WORDS (EDIT DESCRIPTION)", &[], style, None).0;
    let case_w = ((fit_case_edit + fit_case_all) * 0.5).ceil();

    // 3. isolate + no_wrap_range remaps across inserted bidi marks.
    const ISO_TXT: &str = "Run cmd/tool now before (Edit description)";
    let iso_code = ISO_TXT.find("cmd/tool").unwrap()..ISO_TXT.find(" now").unwrap();
    let iso_suffix = ISO_TXT.find("(Edit").unwrap()..ISO_TXT.len();
    let fit_iso_edit = crate::text::measure("Run cmd/tool now before (Edit", &[], style, None).0;
    let fit_iso_all = crate::text::measure(ISO_TXT, &[], style, None).0;
    let iso_w = ((fit_iso_edit + fit_iso_all) * 0.5).ceil();

    // 4. dir_by_paragraph splits ranges into each paragraph.
    const BIDI_TXT: &str = "First line (Keep A)\nمرحبا بالعالم";
    let bidi_r = BIDI_TXT.find("(Keep A)").unwrap()..BIDI_TXT.find('\n').unwrap();

    // 5. HTML export emits white-space:pre around the range cleanly nested with links/spans.
    const EXP_TXT: &str = "Details (Edit description)";
    let exp_r = EXP_TXT.find("(Edit").unwrap()..EXP_TXT.len();

    #[derive(Clone)]
    struct S {
        style: TextStyle,
        keep: std::ops::Range<usize>,
        case_suffix: std::ops::Range<usize>,
        case_w: f32,
        iso_code: std::ops::Range<usize>,
        iso_suffix: std::ops::Range<usize>,
        iso_w: f32,
        bidi_r: std::ops::Range<usize>,
        exp_r: std::ops::Range<usize>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w(360.0).gap(8.0)
            .child(
                text(CLAMP_TXT)
                    .key("clamped")
                    .w(150.0)
                    .font(s.style)
                    .max_lines(2)
                    .no_wrap_range(s.keep.clone()),
            )
            .child(
                text(CASE_TXT)
                    .key("cased")
                    .w(s.case_w)
                    .font(s.style)
                    .wrap()
                    .text_case(TextCase::Uppercase)
                    .no_wrap_range(s.case_suffix.clone()),
            )
            .child(
                text(ISO_TXT)
                    .key("isolated")
                    .w(s.iso_w)
                    .font(s.style)
                    .wrap()
                    .isolate(s.iso_code.clone(), Direction::Ltr)
                    .no_wrap_range(s.iso_suffix.clone()),
            )
            .child(
                text(BIDI_TXT)
                    .key("bidi")
                    .w(240.0)
                    .font(s.style)
                    .wrap()
                    .no_wrap_range(s.bidi_r.clone())
                    .dir_by_paragraph(),
            )
            .child(
                text(EXP_TXT)
                    .key("exported")
                    .w(240.0)
                    .font(s.style)
                    .wrap()
                    .link(Link::new(s.exp_r.clone(), "https://example.com/edit"))
                    .spans([Span::new(s.exp_r.start, s.exp_r.end).bold()])
                    .no_wrap_range(s.exp_r.clone()),
            )
    }

    let state = S { style, keep, case_suffix, case_w, iso_code, iso_suffix, iso_w, bidi_r: bidi_r.clone(), exp_r };
    let mut rt = Runtime::new(state.clone(), view, (400.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // max_lines elided cleanly and kept "(Keep Whole)" intact on one line.
    let clamp_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("clamped")).unwrap();
    assert!(clamp_node.elided.is_some(), "clamped text should elide");
    let e = clamp_node.elided.unwrap();
    let drawn = format!("{}{}{}", &CLAMP_TXT[..e.head], "…", &CLAMP_TXT[e.tail..]);
    let clamp_layout = clamp_node.text_layout().unwrap().single().unwrap();
    let clamp_lines: Vec<&str> = clamp_layout.lines().map(|l| &drawn[l.text_range()]).collect();
    assert!(
        clamp_lines.iter().any(|l| l.contains("(Keep Whole)")),
        "max_lines cut must preserve no_wrap_range: {clamp_lines:?}",
    );

    // text_case(Uppercase) kept "(EDIT DESCRIPTION)" together on line 1.
    let case_lines = node_lines(&rt, "cased");
    assert_eq!(case_lines.len(), 2, "{case_lines:?}");
    assert_eq!(case_lines[1], "(EDIT DESCRIPTION)", "{case_lines:?}");

    // isolate kept "(Edit description)" together on line 1.
    let iso_lines = node_lines(&rt, "isolated");
    assert_eq!(iso_lines.len(), 2, "{iso_lines:?}");
    assert_eq!(iso_lines[1], "(Edit description)", "{iso_lines:?}");

    // dir_by_paragraph carried the range to paragraph 0 and left paragraph 1 empty.
    let p0 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("p0")).unwrap();
    let p1 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("p1")).unwrap();
    assert_eq!(p0.text().unwrap().cold.no_wrap_ranges, vec![(bidi_r.start as u32, bidi_r.end as u32)]);
    assert!(p1.text().unwrap().cold.no_wrap_ranges.is_empty());

    // HTML export wraps the no-wrap range with `white-space:pre` nested cleanly inside `<a>`.
    let mut export_rt = Runtime::new(state, view, (400.0, 360.0), Env::default());
    export_rt.page_mode();
    export_rt.frame(0.0);
    let nodes = export_rt.export_nodes();
    let exp_node = nodes.iter().find(|n| n.inner.contains("Details ")).unwrap();
    assert!(
        exp_node.inner.contains(r#"<a href="https://example.com/edit"><span style="white-space:pre"><span style="font-weight:600">(Edit description)</span></span></a>"#),
        "unexpected HTML export: {}",
        exp_node.inner,
    );
}

#[test]
fn text_input_no_wrap_range_keeps_prefix_with_wrap_anywhere_and_preserves_copy_and_a11y() {
    const CONTENT: &str = "- https://example.com/a/very/long/path/without/spaces/0123456789";
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let fit_start = crate::text::measure("- https://example.com", &[], style, None).0;
    let fit_all = crate::text::measure(CONTENT, &[], style, None).0;
    let box_w = ((fit_start + fit_all * 0.5) * 0.5).ceil();
    assert!(fit_start + 2.0 < box_w && box_w + 2.0 < fit_all);

    struct S {
        box_w: f32,
        style: TextStyle,
        plain: TextEdit,
        nowrap: TextEdit,
        multi: TextEdit,
        newline_inside: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let line2 = CONTENT.len() + 1;
        col().key("root").w(s.box_w).gap(8.0)
            .child(
                text_input(&s.plain, s.style)
                    .key("plain")
                    .w(s.box_w)
                    .wrap_anywhere(),
            )
            .child(
                text_input(&s.nowrap, s.style)
                    .key("nowrap")
                    .w(s.box_w)
                    .wrap_anywhere()
                    .no_wrap_range(0..3),
            )
            .child(
                text_input(&s.multi, s.style)
                    .key("multi")
                    .w(s.box_w)
                    .wrap_anywhere()
                    .no_wrap_ranges([0..3, line2..line2 + 3]),
            )
            .child(
                text_input(&s.newline_inside, s.style)
                    .key("newline-inside")
                    .w(s.box_w)
                    .wrap_anywhere()
                    .no_wrap_range(0..s.newline_inside.text.len()),
            )
    }

    let multi_src = format!("{CONTENT}\n{CONTENT}");
    let state = S {
        box_w,
        style,
        plain: TextEdit::new(CONTENT),
        nowrap: TextEdit::new(CONTENT),
        multi: TextEdit::new(multi_src),
        newline_inside: TextEdit::new("line one\nline two"),
    };
    let mut rt = Runtime::new(state, view, (420.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Baseline without no_wrap_range breaks after "- " so the URL starts on row 1.
    let plain_lines = node_lines(&rt, "plain");
    assert!(plain_lines.len() >= 2, "baseline must wrap: {plain_lines:?}");
    assert_eq!(plain_lines[0].trim_end(), "-", "baseline should break after prefix: {plain_lines:?}");
    assert!(plain_lines[1].starts_with("https://"), "baseline URL starts on row 1: {plain_lines:?}");

    // With no_wrap_range(0..3), "- h" stays together on row 0 and the URL wraps below.
    let nowrap_lines = node_lines(&rt, "nowrap");
    assert!(nowrap_lines.len() >= 2, "wrapped URL should span multiple rows: {nowrap_lines:?}");
    assert!(
        nowrap_lines[0].starts_with("- https://"),
        "no_wrap_range(0..3) must keep '- h' together on row 0: {nowrap_lines:?}",
    );

    // Caret geometry and pointer hit-testing stay in sync with the wrapped layout.
    let plain_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("plain")).unwrap();
    let nowrap_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("nowrap")).unwrap();
    let plain_flow = plain_node.text_layout().unwrap().view();
    let nowrap_flow = nowrap_node.text_layout().unwrap().view();
    let p_c0 = plain_flow.caret(0, crate::text::Affinity::Downstream, 1.0);
    let p_c2 = plain_flow.caret(2, crate::text::Affinity::Downstream, 1.0);
    assert!(p_c2.y0 > p_c0.y0 + 1.0, "baseline byte 2 should sit on row 1");
    let n_c0 = nowrap_flow.caret(0, crate::text::Affinity::Downstream, 1.0);
    let n_c2 = nowrap_flow.caret(2, crate::text::Affinity::Downstream, 1.0);
    assert!((n_c2.y0 - n_c0.y0).abs() < 1.0, "no_wrap_range byte 2 must sit on row 0");

    let plain_r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("plain")).unwrap().rect;
    let nowrap_r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("nowrap")).unwrap().rect;
    let plain_hit = rt.text_offset_at("plain", plain_r[0] + plain_r[2] - 4.0, plain_r[1] + 8.0).unwrap();
    let nowrap_hit = rt.text_offset_at("nowrap", nowrap_r[0] + nowrap_r[2] - 4.0, nowrap_r[1] + 8.0).unwrap();
    assert!(plain_hit <= 2, "baseline row 0 ends at prefix: {plain_hit}");
    assert!(nowrap_hit > 3, "no_wrap_range row 0 extends into URL: {nowrap_hit}");

    // Multi-line ParagraphLayout honors no_wrap_ranges on every paragraph.
    let multi_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("multi")).unwrap();
    assert!(matches!(multi_node.text_layout(), Some(crate::text::TextLayout::Paragraphs(_))));
    let multi_lines = node_lines(&rt, "multi");
    assert_eq!(
        multi_lines.iter().filter(|l| l.starts_with("- https://")).count(),
        2,
        "both paragraphs must keep '- h' together: {multi_lines:?}",
    );

    // Explicit `\n` inside a no_wrap_range still breaks.
    let nl_lines = node_lines(&rt, "newline-inside");
    assert_eq!(nl_lines, vec!["line one", "line two"]);

    // Source text and accessibility value remain byte-for-byte authored (zero U+00A0 NBSPs).
    assert_eq!(rt.state.nowrap.text, CONTENT);
    let tree = rt.accessibility_tree();
    let input_values: Vec<&str> = tree
        .nodes
        .iter()
        .filter_map(|(_, n)| {
            matches!(n.role(), rune_a11y::Role::MultilineTextInput | rune_a11y::Role::TextInput)
                .then(|| n.value())
                .flatten()
        })
        .collect();
    assert!(
        input_values.iter().filter(|&&v| v == CONTENT).count() >= 2,
        "accessible value must match authored text: {input_values:?}",
    );
    assert!(
        tree.nodes.iter().all(|(_, n)| n.value().is_none_or(|v| !v.contains('\u{00A0}'))),
        "accessibility tree must contain zero NBSPs",
    );
}

#[test]
fn text_input_no_wrap_ranges_map_across_conceal_replacements_pills_secure_and_ime() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    // Conceal + no_wrap_range produce identical display ranges regardless of builder order.
    let conceal_edit = TextEdit::new("a **b** c");
    let c1 = text_input(&conceal_edit, style)
        .conceal([2..4, 5..7])
        .no_wrap_range(0..7);
    let c2 = text_input(&conceal_edit, style)
        .no_wrap_range(0..7)
        .conceal([2..4, 5..7]);
    assert_eq!(c1.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(0, 3)]);
    assert_eq!(c2.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(0, 3)]);

    // Replacement + no_wrap_range remap cleanly regardless of builder order.
    let rep_edit = TextEdit::new("- [x] item");
    let r1 = text_input(&rep_edit, style)
        .replace_range(2..5, "X")
        .no_wrap_ranges([0..6, 6..10]);
    let r2 = text_input(&rep_edit, style)
        .no_wrap_ranges([0..6, 6..10])
        .replace_range(2..5, "X");
    assert_eq!(r1.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(0, 4), (4, 8)]);
    assert_eq!(r2.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(0, 4), (4, 8)]);

    // Masked secure fields drop no_wrap_ranges regardless of builder order; revealed restores them.
    let sec_edit = TextEdit::new("secret value");
    let s1 = text_input(&sec_edit, style).no_wrap_range(0..6).secure();
    let s2 = text_input(&sec_edit, style).secure().no_wrap_range(0..6);
    let s3 = text_input(&sec_edit, style).no_wrap_range(0..6).secure().revealed(true);
    assert!(s1.text.as_ref().unwrap().cold.no_wrap_ranges.is_empty());
    assert!(s2.text.as_ref().unwrap().cold.no_wrap_ranges.is_empty());
    assert_eq!(s3.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(0, 6)]);

    // Pills + IME preedit remap cleanly in a live Runtime without panicking.
    struct App {
        style: TextStyle,
        edit: TextEdit,
        pill_edit: TextEdit,
        range: std::ops::Range<usize>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w(200.0).gap(8.0)
            .child(
                text_input(&s.edit, s.style)
                    .key("ime")
                    .w(200.0)
                    .no_wrap_range(s.range.clone()),
            )
            .child(
                text_input(&s.pill_edit, s.style)
                    .key("pill")
                    .w(160.0)
                    .wrap_anywhere()
                    .no_wrap_range(0..8),
            )
    }
    let mut pill_edit = TextEdit::new("- @alice https://example.com/a/long/path/without/spaces").rich();
    pill_edit.replace_with_pill(2..8, "user:alice", "@alice");

    let mut rt = Runtime::new(
        App { style, edit: TextEdit::new("hello world"), pill_edit, range: 2..8 },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let ranges_of = |rt: &Runtime<App>, key: &str| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap()
            .text().unwrap().cold.no_wrap_ranges.clone()
    };
    assert_eq!(ranges_of(&rt, "ime"), vec![(2, 8)]);
    assert_eq!(ranges_of(&rt, "pill"), vec![(0, 8)]);
    let pill_lines = node_lines(&rt, "pill");
    assert!(
        pill_lines[0].starts_with("- @alice"),
        "pill field must keep '- @alice' intact on row 0: {pill_lines:?}",
    );

    // Preedit before 2..8 shifts right by 3 bytes.
    rt.update(|s, _| {
        s.edit.focused = true;
        s.edit.set_caret(0);
        s.edit.ime(&crate::Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(ranges_of(&rt, "ime"), vec![(5, 11)]);

    // Preedit inside 2..8 splits cleanly around the preedit without panicking.
    rt.update(|s, _| {
        s.edit.ime(&crate::Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_caret(5);
        s.edit.ime(&crate::Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(ranges_of(&rt, "ime"), vec![(2, 5), (8, 11)]);

    // Preedit replacing a selection covering 2..8 drops the range cleanly without panicking.
    rt.update(|s, _| {
        s.edit.ime(&crate::Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_selection(1, 9);
        s.edit.ime(&crate::Ime::Preedit("xy".into(), Some((2, 2)), Vec::new()));
    });
    rt.frame(0.0);
    assert!(ranges_of(&rt, "ime").is_empty());

    // Editing before the range and passing updated ranges next frame never leaves stale ranges.
    rt.update(|s, _| {
        s.edit.ime(&crate::Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_caret(0);
        s.edit.insert("ZZ ");
        s.range = 5..11;
    });
    rt.frame(0.0);
    assert_eq!(ranges_of(&rt, "ime"), vec![(5, 11)]);
}

#[test]
fn text_input_no_wrap_ranges_mutation_invalidates_layout_and_memo() {
    const CONTENT: &str = "- https://example.com/a/very/long/path/without/spaces/0123456789";
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let fit_start = crate::text::measure("- https://example.com", &[], style, None).0;
    let fit_all = crate::text::measure(CONTENT, &[], style, None).0;
    let box_w = ((fit_start + fit_all * 0.5) * 0.5).ceil();

    struct App {
        box_w: f32,
        style: TextStyle,
        single: TextEdit,
        multi: TextEdit,
        ranges: Vec<std::ops::Range<usize>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w(s.box_w).gap(8.0)
            .child(crate::memo("single", &s.ranges, || {
                text_input(&s.single, s.style)
                    .w(s.box_w)
                    .wrap_anywhere()
                    .no_wrap_ranges(s.ranges.clone())
            }))
            .child(
                text_input(&s.multi, s.style)
                    .key("multi")
                    .w(s.box_w)
                    .wrap_anywhere()
                    .no_wrap_ranges(s.ranges.clone()),
            )
    }

    let mut rt = Runtime::new(
        App {
            box_w,
            style,
            single: TextEdit::new(CONTENT),
            multi: TextEdit::new(format!("{CONTENT}\nsecond line")),
            ranges: Vec::new(),
        },
        view,
        (420.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let layout_addr = |rt: &Runtime<App>, key: &str| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap()
            .text_layout().unwrap().address()
    };

    // Frame 1 (empty ranges): both fields break after "- ".
    let single_addr_0 = layout_addr(&rt, "single");
    let multi_addr_0 = layout_addr(&rt, "multi");
    assert_eq!(node_lines(&rt, "single")[0].trim_end(), "-");
    assert_eq!(node_lines(&rt, "multi")[0].trim_end(), "-");

    // Frame 2 (add 0..3): both Single (inside memo) and Paragraphs layouts invalidate and keep "- h".
    rt.update(|s, _| s.ranges = vec![0..3]);
    rt.frame(0.0);
    let single_addr_1 = layout_addr(&rt, "single");
    let multi_addr_1 = layout_addr(&rt, "multi");
    assert_ne!(single_addr_1, single_addr_0);
    assert_ne!(multi_addr_1, multi_addr_0);
    assert!(node_lines(&rt, "single")[0].starts_with("- https://"));
    assert!(node_lines(&rt, "multi")[0].starts_with("- https://"));

    // Frame 3 (clear ranges): both layouts revert to breaking after "- ".
    rt.update(|s, _| s.ranges.clear());
    rt.frame(0.0);
    assert_eq!(node_lines(&rt, "single")[0].trim_end(), "-");
    assert_eq!(node_lines(&rt, "multi")[0].trim_end(), "-");
}
