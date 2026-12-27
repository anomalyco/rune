use crate::compat::{Align, Color, TextStyle};

use super::super::Canvas;
use super::super::model::{Code, Label, Scene};
use super::super::parts::{Kind, Names, Part, pieces, push_usize};
use super::super::svg::{push_xml_escaped, render};
use super::{CODE_LUT, IDENT, PATH, PUNCT, has_mark, reads_as_code, split, trim_word};
use crate::layout::draw::{Edge, Head, Line};
use crate::{DiagramStyle, EdgeStyle};

fn legacy_push_xml_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c < '\x20' && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
}

fn legacy_has_mark(t: &str) -> bool {
    let b = t.as_bytes();
    let call = b
        .windows(2)
        .any(|w| w[1] == b'(' && (w[0].is_ascii_alphanumeric() || w[0] == b'_' || w[0] == b'$'));
    call || t.contains("=>")
        || t.contains(" = ")
        || t.contains("...")
        || t.contains("[]")
        || t.contains("::")
        || t.contains("{ ")
}

fn legacy_trim_word(w: &str) -> &str {
    let mut w = w.trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';' | '?' | '!'));
    w = w.trim_end_matches(['.', ':']);
    let opens = |s: &str| s.matches(['(', '[', '{']).count();
    let closes = |s: &str| s.matches([')', ']', '}']).count();
    while w.starts_with(['(', '[']) && opens(w) > closes(w) {
        w = &w[1..];
    }
    while w.ends_with([')', ']']) && closes(w) > opens(w) {
        w = &w[..w.len() - 1];
    }
    w.trim_end_matches([',', '.', ':'])
}

fn make_edge(from: usize, to: usize) -> Edge {
    Edge {
        from,
        to,
        label: None,
        line: Line::Solid,
        start: Head::None,
        end: Head::Arrow,
        minlen: 1,
        style: EdgeStyle::default(),
        on_cluster: [None, None],
    }
}

fn make_label(text: &str) -> Label {
    Label {
        text: text.to_owned(),
        code: Code::default(),
        at: [0.0, 0.0],
        size: [80.0, 16.0],
        font: TextStyle::new(13.0, 400.0),
        color: Color::WHITE,
        wrap: false,
        align: Align::Start,
    }
}

fn code_slices(s: &str) -> Vec<String> {
    let (text, code) = split(s);
    code.ranges.iter().map(|r| text[r.clone()].to_owned()).collect()
}

#[test]
fn code_lut_matches_reference_byte_predicates() {
    for b in 0u8..=u8::MAX {
        let flags = CODE_LUT[usize::from(b)];
        let is_punct = b"()[]{}=<>.:_$*+/&|!".contains(&b);
        let is_ident = b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
        let is_path = b.is_ascii_alphanumeric() || b"._-/@~$*".contains(&b);
        assert_eq!(flags & PUNCT != 0, is_punct, "PUNCT mismatch for byte {b:#04x}");
        assert_eq!(flags & IDENT != 0, is_ident, "IDENT mismatch for byte {b:#04x}");
        assert_eq!(flags & PATH != 0, is_path, "PATH mismatch for byte {b:#04x}");
        assert_eq!(flags & !(PUNCT | IDENT | PATH), 0, "unexpected bits for byte {b:#04x}");
        if b >= 0x80 {
            assert_eq!(flags, 0, "non-ASCII byte {b:#04x} must be 0");
        }
    }
}

#[test]
fn code_split_has_mark_and_trim_word_cover_edges_and_backticks() {
    for s in [
        "",
        "(",
        "a(",
        "_(",
        "$(",
        "0(",
        "-(",
        "é(",
        "=",
        "=>",
        "= ",
        " =",
        " = ",
        "{= ",
        ".",
        "..",
        "...",
        "[",
        "[]",
        ":",
        "::",
        "{",
        "{ ",
        "x = 1",
        "map(x => x)",
        "std::fmt::Write",
        "é=>",
        "plain prose words",
    ] {
        assert_eq!(has_mark(s), legacy_has_mark(s), "has_mark mismatch for {s:?}");
    }

    for w in [
        "",
        "()",
        "((foo.ts)",
        "((foo.ts}",
        "foo.ts))",
        "([bar_baz]",
        "[foo.ts])",
        "(a(b)c.ts)",
        "\"(src/lib.rs),\"",
        "[[fetch()]]",
        "{{{a}}}",
        "(((",
        ")))",
        "fetch():",
        "([Self::new]):",
    ] {
        assert_eq!(trim_word(w), legacy_trim_word(w), "trim_word mismatch for {w:?}");
    }

    assert!(!reads_as_code(""));
    assert!(!reads_as_code("   \t\n "));
    assert!(!reads_as_code("Plain prose title"));
    assert!(!reads_as_code("x = 1"));
    assert!(reads_as_code("é=>"));
    assert!(reads_as_code("Self::new"));
    assert!(reads_as_code("lowerCamelCase"));
    assert!(reads_as_code("snake_case_id"));
    assert!(reads_as_code("a.b = c.d"));

    assert_eq!(code_slices("Use ((lowerCamelCase and snake_case_id)) via Self::new."), [
        "lowerCamelCase",
        "snake_case_id",
        "Self::new",
    ]);
    assert_eq!(code_slices("Prose with `alpha` and `beta` plus `trailing"), ["alpha", "beta"]);
    assert_eq!(split("Prose with `alpha` and `beta` plus `trailing").0, "Prose with alpha and beta plus `trailing");
    assert_eq!(split("``"), ("``".to_owned(), Code { ranges: Vec::new(), whole: false }));
    assert_eq!(split("`"), ("`".to_owned(), Code { ranges: Vec::new(), whole: false }));
    assert_eq!(split("```a```"), ("a".to_owned(), Code { ranges: vec![0..1], whole: true }));
    assert_eq!(split("```a````"), ("a`".to_owned(), Code { ranges: vec![0..1], whole: false }));
    assert_eq!(split("`` `x`"), (" x".to_owned(), Code { ranges: vec![1..2], whole: false }));
    assert_eq!(split("é`ok`").0, "éok");
    assert_eq!(split("é`ok`").1, Code { ranges: vec![2..4], whole: false });
    assert_eq!(split("`whole`"), ("whole".to_owned(), Code { ranges: vec![0..5], whole: true }));
}

#[test]
fn push_usize_names_and_pieces_keys_match_decimal_and_exact_capacity() {
    for value in [
        0usize,
        1,
        9,
        10,
        11,
        99,
        100,
        999,
        1_000,
        123_456_789,
        u32::MAX as usize,
        usize::MAX,
    ] {
        let mut buf = String::from("p:");
        push_usize(&mut buf, value);
        assert_eq!(buf, format!("p:{value}"));
    }

    let mut edges = vec![
        make_edge(0, 1),
        make_edge(0, 1),
        make_edge(9, 10),
        make_edge(9, 10),
        make_edge(usize::MAX, 0),
    ];
    for _ in 0..10usize {
        edges.push(make_edge(1, 0));
    }
    let names = Names::new(vec!["A".to_owned(), "B".to_owned()], &edges, vec!["F".to_owned()]);
    assert_eq!(names.edges[0], "A>B");
    assert_eq!(names.edges[1], "A>B~1");
    assert_eq!(names.edges[2], "#9>#10");
    assert_eq!(names.edges[3], "#9>#10~1");
    assert_eq!(names.edges[4], format!("#{}>A", usize::MAX));
    assert_eq!(names.edges[5], "B>A");
    assert_eq!(names.edges[14], "B>A~9");
    for key in &names.edges {
        assert_eq!(key.capacity(), key.len(), "edge key capacity not exact for {key:?}");
    }

    let tri = || vec![[0.0f32, 0.0], [10.0, 0.0], [5.0, 10.0]];
    let mut canvas = Canvas { names, ..Canvas::default() };

    assert_eq!(canvas.part_key(&Part::Index(Kind::Node, 0)), ("n:A".to_owned(), Kind::Node));
    assert_eq!(canvas.part_key(&Part::Index(Kind::Node, 99)), ("n:#99".to_owned(), Kind::Node));
    assert_eq!(canvas.part_key(&Part::Index(Kind::Edge, 100)), ("e:#100".to_owned(), Kind::Edge));
    assert_eq!(canvas.part_key(&Part::Index(Kind::Frame, 0)), ("g:F".to_owned(), Kind::Frame));
    assert_eq!(
        canvas.part_key(&Part::Key(Kind::Frame, "custom".to_owned())),
        ("g:custom".to_owned(), Kind::Frame),
    );

    canvas.fill(tri(), Color::WHITE);
    canvas.labels.push(make_label("u0"));

    canvas.part(Some(Part::Index(Kind::Node, 0)));
    canvas.fill(tri(), Color::WHITE);
    canvas.labels.push(make_label("a0"));
    canvas.labels.push(make_label("a1"));

    canvas.part(Some(Part::Index(Kind::Node, 0)));
    canvas.fill(tri(), Color::WHITE);
    canvas.labels.push(make_label("a_dup"));

    canvas.part(Some(Part::Index(Kind::Node, 10)));
    canvas.fill(tri(), Color::WHITE);

    canvas.part(None);
    canvas.fill(tri(), Color::WHITE);
    canvas.labels.push(make_label("u1"));

    let (built, label_keys) = pieces(&canvas, |p| p, None);
    let piece_keys: Vec<&str> = built.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(piece_keys, ["shape", "n:A", "n:A~1", "n:#10", "shape2"]);
    assert_eq!(label_keys, [
        ("t0".to_owned(), None),
        ("n:A.t0".to_owned(), Some(Kind::Node)),
        ("n:A.t1".to_owned(), Some(Kind::Node)),
        ("n:A~1.t0".to_owned(), Some(Kind::Node)),
        ("t1".to_owned(), None),
    ]);
    for p in &built {
        assert_eq!(p.key.capacity(), p.key.len(), "piece key capacity not exact for {:?}", p.key);
    }
    for (lk, _) in &label_keys {
        assert_eq!(lk.capacity(), lk.len(), "label key capacity not exact for {lk:?}");
    }
}

#[test]
fn push_xml_escaped_matches_reference_across_controls_utf8_and_alignments() {
    let mut all_ascii = String::new();
    for b in 0u8..=0x7fu8 {
        all_ascii.push(char::from(b));
    }
    let mut got = String::new();
    let mut want = String::new();
    push_xml_escaped(&mut got, &all_ascii);
    legacy_push_xml_escaped(&mut want, &all_ascii);
    assert_eq!(got, want);
    assert!(got.contains('\t') && got.contains('\n') && got.contains('\r'));
    assert!(got.contains('\x7f'));
    assert!(!got.bytes().any(|b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')));

    let samples = [
        "",
        "plain clean text longer than sixteen bytes",
        "system-ui, -apple-system, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif",
        "&<>\"'&<>\"'",
        "a\x00b\x08c\td\ne\x0bf\x0cg\rh\x0ei\x1fj\x7fk",
        "日本語🎉&テスト<tag>\"quote\"'apos'\x01終わり",
        "trailing\x00",
        "\x01leading",
        "\t\n\r",
    ];
    for s in samples {
        got.clear();
        want.clear();
        push_xml_escaped(&mut got, s);
        legacy_push_xml_escaped(&mut want, s);
        assert_eq!(got, want, "mismatch for {s:?}");
    }
    let mut family = String::new();
    push_xml_escaped(&mut family, "'Segoe UI'");
    assert_eq!(family, "&#39;Segoe UI&#39;");

    for align in 0usize..=24usize {
        let pad = "a".repeat(align);
        for special in [b'\x00', b'\t', b'\n', b'\r', b'\x1f', b'&', b'<', b'>', b'"', b'\'', b'\x7f'] {
            let input = format!("{pad}{}{pad}", char::from(special));
            got.clear();
            want.clear();
            push_xml_escaped(&mut got, &input);
            legacy_push_xml_escaped(&mut want, &input);
            assert_eq!(got, want, "align={align}, special={special:#04x}");
        }
    }
}

#[test]
fn svg_render_borrows_title_with_code_and_escapes_xml() {
    let style = DiagramStyle::neutral(false);
    let scene = Scene {
        turned: false,
        title: Some("A `b&c` <'d'>\x02".to_owned()),
        title_size: None,
        size: [120.0, 40.0],
        full: [120.0, 40.0],
        scale: 1.0,
        pieces: Vec::new(),
        labels: vec![Label {
            text: "use self::run()\nsecond line".to_owned(),
            code: Code { ranges: vec![4..15], whole: false },
            at: [4.0, 4.0],
            size: [112.0, 32.0],
            font: TextStyle::new(13.0, 400.0),
            color: style.text,
            wrap: false,
            align: Align::Center,
        }],
        label_keys: Vec::new(),
        hovers: Vec::new(),
        lit: style.text,
        pill: style.surface,
        ops: Vec::new(),
        ops_offset: [0.0, 0.0],
    };
    let framed = render(&scene, &style, true);
    let bare = render(&scene, &style, false);
    for svg in [&framed, &bare] {
        assert!(svg.contains("A <tspan font-family=\"ui-monospace, SFMono-Regular, Menlo, Consolas, monospace\""));
        assert!(svg.contains(">b&amp;c</tspan> &lt;&#39;d&#39;&gt;</text>"), "{svg}");
        assert!(!svg.contains('\x02'), "control byte leaked into svg: {svg}");
        assert!(svg.contains("&#39;Segoe UI&#39;"), "sans font family apostrophes preserved: {svg}");
        assert!(svg.contains(">self::run()</tspan>"), "{svg}");
        assert!(svg.contains("second line"), "{svg}");
    }
    assert!(framed.contains("<rect ") && !bare.contains("<rect "));
}

#[test]
fn sanitize_font_clamps_tracking_and_measure_balanced_terminates() {
    use super::super::measure_balanced;
    use super::super::model::sanitize_font;

    let base = TextStyle::new(13.0, 400.0);
    assert_eq!(sanitize_font(base.tracking(1e37)).tracking, 1024.0);
    assert_eq!(sanitize_font(base.tracking(-1e37)).tracking, -1024.0);
    assert_eq!(sanitize_font(base.tracking(f32::INFINITY)).tracking, 0.0);
    assert_eq!(sanitize_font(base.tracking(f32::NEG_INFINITY)).tracking, 0.0);
    assert_eq!(sanitize_font(base.tracking(f32::NAN)).tracking, 0.0);
    assert_eq!(sanitize_font(base.tracking(0.5)).tracking, 0.5);

    for tracking in [1e37, -1e37, f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        let m = measure_balanced("hello world from mermaid", base.tracking(tracking));
        assert!(m.size[0].is_finite() && m.size[1].is_finite(), "tracking={tracking}: {:?}", m.size);
    }
}
