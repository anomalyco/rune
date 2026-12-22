use super::super::Flowchart;
use super::{
    NodeRef, eq_byte, exact_shape, find_close, find_unquoted, group_into, ident, ident_str, link,
    run, split_top_commas,
};
use crate::Cur;
use crate::error::SourceLine;
use crate::layout::draw::{Head, Line, NodeShape};

fn parse_flow(header: &str, lines: &[&str]) -> Flowchart {
    let head = SourceLine { line: 1, indent: 0, text: header };
    let body: Vec<SourceLine<'_>> = lines
        .iter()
        .enumerate()
        .map(|(i, &text)| SourceLine { line: i + 2, indent: 0, text })
        .collect();
    super::super::parse(head, &body, 64).expect("valid flowchart")
}

fn edge_pairs(f: &Flowchart) -> Vec<(&str, &str)> {
    f.edges
        .iter()
        .map(|e| (f.nodes[e.from].id.as_str(), f.nodes[e.to].id.as_str()))
        .collect()
}

fn is_subslice(haystack: &str, needle: &str) -> bool {
    let range = haystack.as_bytes().as_ptr_range();
    let ptr = needle.as_ptr();
    range.contains(&ptr) || (needle.is_empty() && ptr == range.end)
}

#[test]
fn ident_str_hyphen_and_unicode_rules_match_owned_ident() {
    let cases = [
        ("", None, 0usize),
        ("-", None, 0usize),
        ("-a", None, 0usize),
        ("_", Some("_"), 1usize),
        ("a-b", Some("a-b"), 3usize),
        ("a-b-c", Some("a-b-c"), 5usize),
        ("a-_1", Some("a-_1"), 4usize),
        ("a-->b", Some("a"), 1usize),
        ("a--b", Some("a"), 1usize),
        ("a-.b", Some("a"), 1usize),
        ("a- b", Some("a"), 1usize),
        ("a-", Some("a"), 1usize),
        ("café-naïve", Some("café-naïve"), "café-naïve".len()),
        ("a-é-9", Some("a-é-9"), "a-é-9".len()),
        ("a-→b", Some("a"), 1usize),
        ("日本語_1", Some("日本語_1"), "日本語_1".len()),
    ];
    for (src, want, want_pos) in cases {
        let mut c1 = Cur::new(src);
        let got = ident_str(&mut c1);
        assert_eq!(got, want, "ident_str({src:?})");
        assert_eq!(c1.i, want_pos, "cursor({src:?})");
        if let Some(s) = got {
            assert!(is_subslice(src, s), "borrowed slice for {src:?}");
        }
        let mut c2 = Cur::new(src);
        assert_eq!(ident(&mut c2).as_deref(), want, "ident({src:?})");
        assert_eq!(c2.i, want_pos, "ident cursor({src:?})");
    }
}

#[test]
fn run_borrows_arrow_chars_without_crossing_other_bytes() {
    let cases = [
        ("--->foo", "---", 3usize),
        ("==.~~x", "==.~~", 5usize),
        ("--é", "--", 2usize),
        ("abc", "", 0usize),
        ("", "", 0usize),
    ];
    for (src, want, want_pos) in cases {
        let mut c = Cur::new(src);
        let got = run(&mut c);
        assert_eq!(got, want, "run({src:?})");
        assert_eq!(c.i, want_pos, "cursor({src:?})");
        assert!(is_subslice(src, got), "borrowed run for {src:?}");
    }
}

#[test]
fn group_into_appends_and_rolls_back_on_failure() {
    let seed = NodeRef { id: "A", shape: None, class: None };
    let mut out = vec![seed];

    let mut bad_tail = Cur::new("B & C &");
    assert!(group_into(&mut bad_tail, &mut out).is_none());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, "A");

    let mut bad_class = Cur::new("B & C:::");
    assert!(group_into(&mut bad_class, &mut out).is_none());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, "A");

    let mut bad_head = Cur::new("-->");
    assert!(group_into(&mut bad_head, &mut out).is_none());
    assert_eq!(out.len(), 1);

    let src = "B:::hot & C(hi) & D";
    let mut ok = Cur::new(src);
    assert!(group_into(&mut ok, &mut out).is_some());
    assert_eq!(out.len(), 4);
    assert_eq!(out[1].id, "B");
    assert_eq!(out[1].class, Some("hot"));
    assert!(is_subslice(src, out[1].id));
    assert!(is_subslice(src, out[1].class.expect("class")));
    assert_eq!(out[2].id, "C");
    assert_eq!(
        out[2].shape.as_ref().map(|(l, s)| (l.as_deref(), *s)),
        Some((Some("hi"), NodeShape::Round))
    );
    assert_eq!(out[3].id, "D");
    assert!(out[3].class.is_none());
}

#[test]
fn link_handles_v11_ids_rollback_prefixes_and_labels() {
    let named = "e1@--> B";
    let mut c = Cur::new(named);
    let l = link(&mut c).expect("named link");
    assert_eq!(l.id, Some("e1"));
    assert!(is_subslice(named, l.id.expect("id")));
    assert_eq!((l.line, l.start, l.end, l.minlen), (Line::Solid, Head::None, Head::Arrow, 1));
    assert_eq!(l.label.as_deref(), None);
    assert_eq!(c.i, 6);

    let mut c = Cur::new("e2@-.->|go| B");
    let l = link(&mut c).expect("dotted pipe link");
    assert_eq!(l.id, Some("e2"));
    assert_eq!((l.line, l.start, l.end), (Line::Dotted, Head::None, Head::Arrow));
    assert_eq!(l.label.as_deref(), Some("go"));

    let mut c = Cur::new("o--> B");
    let l = link(&mut c).expect("circle start rolls back id probe");
    assert_eq!(l.id, None);
    assert_eq!((l.start, l.end), (Head::Circle, Head::Arrow));

    let mut c = Cur::new("x==x B");
    let l = link(&mut c).expect("cross thick rolls back id probe");
    assert_eq!(l.id, None);
    assert_eq!((l.line, l.start, l.end), (Line::Thick, Head::Cross, Head::Cross));

    for bad in ["foo --> B", "foo@bar"] {
        let mut c = Cur::new(bad);
        assert!(link(&mut c).is_none(), "expected None for {bad:?}");
        assert_eq!(c.i, 0, "cursor rolled back for {bad:?}");
    }
    let mut unclosed = Cur::new("e1@-- unclosed");
    assert!(link(&mut unclosed).is_none());

    let labeled = [
        ("-- \"label\" --> B", Line::Solid, Head::Arrow, "label"),
        ("-. label .-> B", Line::Dotted, Head::Arrow, "label"),
        ("== \"a == b\" ==> B", Line::Thick, Head::Arrow, "a == b"),
        ("-->|label| B", Line::Solid, Head::Arrow, "label"),
        ("-- \"x -- \\\"y\\\"\" --> B", Line::Solid, Head::Arrow, "x -- \"y\""),
    ];
    for (src, want_line, want_end, want_label) in labeled {
        let mut c = Cur::new(src);
        let l = link(&mut c).expect("labeled link");
        assert_eq!((l.line, l.end), (want_line, want_end), "{src:?}");
        assert_eq!(l.label.as_deref(), Some(want_label), "{src:?}");
    }
}

#[test]
fn exact_shape_handles_unquoted_quoted_nested_and_at_shapes() {
    let mut c = Cur::new("[items[0]]");
    assert_eq!(exact_shape(&mut c), Some((Some(String::from("items[0]")), NodeShape::Rect)));
    assert!(c.done());

    let mut c = Cur::new("[  hello <br/> world  ]");
    assert_eq!(exact_shape(&mut c), Some((Some(String::from("hello\nworld")), NodeShape::Rect)));

    let mut c = Cur::new("(\"a\\\"b\")");
    assert_eq!(exact_shape(&mut c), Some((Some(String::from("a\"b")), NodeShape::Round)));

    let mut c = Cur::new("@{ shape: \"CYL\", label: \"a, b\" }");
    assert_eq!(exact_shape(&mut c), Some((Some(String::from("a, b")), NodeShape::Cylinder)));

    let mut c = Cur::new("[/trap\\]");
    assert_eq!(exact_shape(&mut c), Some((Some(String::from("trap")), NodeShape::TrapBottom)));

    let mut c = Cur::new("[/unclosed]");
    assert!(exact_shape(&mut c).is_none());
}

#[test]
fn swar_eq_byte_is_carry_free_across_all_lanes() {
    let targets = [0x00u8, 0x01u8, b'"', b'\\', b',', b'[', b']', b'|', 0x7fu8, 0x80u8, 0xffu8];
    let fills = [0x00u8, 0x01u8, 0x7eu8, 0x7fu8, 0x80u8, 0x81u8, 0xfeu8, 0xffu8];
    for target in targets {
        for fill in fills {
            if fill == target {
                continue;
            }
            assert_eq!(eq_byte(u64::from_le_bytes([fill; 8]), target), 0u64);
            for lane in 0usize..8usize {
                let mut buf = [fill; 8];
                buf[lane] = target;
                let mask = eq_byte(u64::from_le_bytes(buf), target);
                assert_eq!(mask, 0x80u64 << (lane * 8));
            }
        }
        assert_eq!(eq_byte(u64::from_le_bytes([target; 8]), target), 0x8080_8080_8080_8080u64);
    }
}

#[test]
fn swar_scans_match_across_0_to_24_byte_alignments_and_utf8() {
    for pad in 0usize..=24usize {
        let p = "x".repeat(pad);

        assert_eq!(find_close(&format!("{p}]tail"), "[", "]"), Some(pad));
        assert_eq!(find_close(&format!("{p}[in]]tail"), "[", "]"), Some(pad + 4));
        assert_eq!(find_close(&format!("{p}\"a]b\\\"]c\"]tail"), "[", "]"), Some(pad + 9));
        assert_eq!(find_close(&format!("{p}))a)))"), "(((", ")))"), Some(pad + 3));
        assert_eq!(find_close(&format!("{p}a>b]"), ">", "]"), Some(pad + 3));
        assert_eq!(find_close(&format!("{p}\"\\é\"]"), "[", "]"), Some(pad + 5));
        assert_eq!(find_close(&format!("{p}\\\"b]"), "[", "]"), None);

        assert_eq!(find_unquoted(&format!("{p}--"), "--"), Some(pad));
        assert_eq!(find_unquoted(&format!("{p}\"--\"\\--"), "--"), Some(pad + 5));
        assert_eq!(find_unquoted(&format!("{p}..-.->"), ".-"), Some(pad + 1));
        assert_eq!(find_unquoted(&format!("{p}\"a|b\"|c"), "|"), Some(pad + 5));
        assert_eq!(find_unquoted(&format!("{p}\"unclosed--"), "--"), None);

        let key = format!("{p}k");
        let csv = format!("{key}, \"a\\\",b\", {key}");
        let parts = split_top_commas(&csv);
        assert_eq!(parts, [key.as_str(), "\"a\\\",b\"", key.as_str()]);

        let unclosed_csv = format!("{key}, \"open, {key}");
        let tail = format!("\"open, {key}");
        assert_eq!(split_top_commas(&unclosed_csv), [key.as_str(), tail.as_str()]);
    }

    assert!(split_top_commas("").is_empty());
    assert!(split_top_commas(" , , ").is_empty());
    let utf8 = "αβγδεζηθ\"≈,]\"]ok";
    let close_at = utf8.len() - 3;
    assert_eq!(find_close(utf8, "[", "]"), Some(close_at));
}

#[test]
fn parser_reuses_scratch_and_rolls_back_failed_chains_and_edge_ids() {
    let f = parse_flow(
        "LR",
        &[
            "A & B --> C & D -.-> E",
            "A e1@--> B",
            "B e1@--> C",
            "e1@{ animate: true }",
            "X e2@--> Y &",
            "e2@{ animate: true }",
            "BAD &",
            "S1 & S2",
            "Z[ok]",
            "classDef hot fill:#f00",
            "A:::hot --> A",
        ],
    );
    let ids: Vec<&str> = f.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["A", "B", "C", "D", "E", "e2", "S1", "S2", "Z"]);
    assert_eq!(
        edge_pairs(&f),
        [
            ("A", "C"),
            ("A", "D"),
            ("B", "C"),
            ("B", "D"),
            ("C", "E"),
            ("D", "E"),
            ("A", "B"),
            ("B", "C"),
            ("A", "A"),
        ]
    );
    assert!(f.nodes[0].style.fill.is_some());

    // Distinct owned strings for header and body verify `Parser<'a>` borrows cleanly.
    let f2 = {
        let hdr = String::from("LR; A --> B");
        let row = String::from("B --> C");
        let body = [SourceLine { line: 2, indent: 0, text: &row }];
        super::super::parse(SourceLine { line: 1, indent: 0, text: &hdr }, &body, 64)
            .expect("header and body parsed")
    };
    assert_eq!(edge_pairs(&f2), [("A", "B"), ("B", "C")]);
}
