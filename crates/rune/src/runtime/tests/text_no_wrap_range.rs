//! Headless Runtime tests for `El::no_wrap_range` / `El::no_wrap_ranges`.

use super::*;
use crate::color::Color;
use crate::el::{col, text, text_input};
use crate::{Direction, Env, Link, Span, TextCase, TextEdit, TextStyle};

fn node_lines<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> Vec<&'a str> {
    let n = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("node by key");
    let spec = n.text.as_ref().expect("text spec");
    let layout = n.text_layout.as_ref().expect("text layout").single().expect("single layout");
    layout.lines().map(|l| &spec.content[l.text_range()]).collect()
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
        let node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap();
        let spec = node.text.as_ref().unwrap();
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
        .filter_map(|(_, n)| (n.role() == accesskit::Role::Label).then(|| n.value()).flatten())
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
fn el_no_wrap_range_builder_hygiene_and_input_noop() {
    // Plain text and invalid ranges keep `TextCold` unallocated.
    let plain = text("café hello");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());

    let ignored = text("café hello")
        .no_wrap_range(5..5)     // empty
        .no_wrap_range(8..2)     // inverted
        .no_wrap_range(4..7)     // non-char-boundary ('é' is 3..5)
        .no_wrap_range(500..600); // out-of-bounds
    assert!(ignored.text.as_ref().unwrap().cold.is_empty());

    // `text_input` ignores `no_wrap_range`.
    let edit = TextEdit::new("hello world".to_string());
    let field = text_input(&edit, TextStyle::new(14.0, 400.0)).no_wrap_range(0..11);
    assert!(field.text.as_ref().unwrap().cold.no_wrap_ranges.is_empty());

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
    let clamp_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("clamped")).unwrap();
    assert!(clamp_node.elided.is_some(), "clamped text should elide");
    let e = clamp_node.elided.unwrap();
    let drawn = format!("{}{}{}", &CLAMP_TXT[..e.head], "…", &CLAMP_TXT[e.tail..]);
    let clamp_layout = clamp_node.text_layout.as_ref().unwrap().single().unwrap();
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
    let p0 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("p0")).unwrap();
    let p1 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("p1")).unwrap();
    assert_eq!(p0.text.as_ref().unwrap().cold.no_wrap_ranges, vec![(bidi_r.start as u32, bidi_r.end as u32)]);
    assert!(p1.text.as_ref().unwrap().cold.no_wrap_ranges.is_empty());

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
