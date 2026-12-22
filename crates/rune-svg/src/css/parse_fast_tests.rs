use std::borrow::Cow;

use crate::css::PropId;
use crate::limits::{MAX_CSS_EXPANDED_DECLARATIONS, MAX_CSS_RULES};

use super::{
    SWAR_HI, SWAR_LO, SWAR_LO7, SheetBudget, SplitTopLevel, StyleRule, eq_byte, find_any,
    find_unquoted_comment, parse_inline_style, parse_stylesheet, skip_at_rule, skip_quoted,
    strip_css_comments, strip_css_comments_into, validate_inline_style_budget,
};

fn assert_borrowed(input: &str) {
    match strip_css_comments(input) {
        Cow::Borrowed(s) => {
            assert_eq!(s.as_ptr(), input.as_ptr(), "pointer mismatch for {input:?}");
            assert_eq!(s.len(), input.len(), "length mismatch for {input:?}");
        }
        Cow::Owned(s) => panic!("expected Cow::Borrowed for {input:?}, got Cow::Owned({s:?})"),
    }
}

fn assert_stripped(input: &str, want: &str) {
    let got = strip_css_comments(input);
    assert_eq!(got.as_ref(), want, "strip_css_comments({input:?})");
    let mut buf = String::from("stale-contents-before-clear");
    strip_css_comments_into(input, &mut buf);
    assert_eq!(buf.as_str(), want, "strip_css_comments_into({input:?})");
}

fn split_all(input: &str, delim: u8) -> Vec<&str> {
    SplitTopLevel::new(input, delim).collect()
}

fn parse_rules(css: &str) -> (Vec<StyleRule>, SheetBudget) {
    let mut rules = Vec::new();
    let mut budget = SheetBudget::default();
    parse_stylesheet(css, &mut rules, &mut budget).expect("stylesheet should parse");
    (rules, budget)
}

#[test]
fn eq_byte_is_carry_free_across_all_bytes_and_lanes() {
    assert_eq!(SWAR_LO7 & SWAR_HI, 0);
    assert_eq!(SWAR_LO7 | SWAR_HI, u64::MAX);
    assert_eq!(SWAR_LO * 0x7f, SWAR_LO7);
    for target in 0u8..=u8::MAX {
        let fills = [
            0x00u8,
            0x01,
            0x7f,
            0x80,
            0xfe,
            0xff,
            target.wrapping_sub(1),
            target.wrapping_add(1),
        ];
        for fill in fills {
            let mut bytes = [fill; 8];
            let base = if fill == target { SWAR_HI } else { 0u64 };
            assert_eq!(eq_byte(u64::from_le_bytes(bytes), target), base);
            for lane in 0usize..8 {
                bytes[lane] = target;
                let want = base | (0x80u64 << (lane * 8));
                assert_eq!(
                    eq_byte(u64::from_le_bytes(bytes), target),
                    want,
                    "target={target:#x} fill={fill:#x} lane={lane}"
                );
                bytes[lane] = fill;
            }
        }
    }
}

#[test]
fn find_any_and_skip_quoted_cover_swar_alignments() {
    for prefix in 0usize..=24 {
        for suffix in 0usize..=24 {
            let mut buf = vec![b'a'; prefix + 1 + suffix];
            buf[prefix] = b',';
            assert_eq!(find_any(&buf, [b',', b';']), prefix);
            assert_eq!(find_any(&buf, [b'{', b'}']), buf.len());

            // High-bit neighbors around the match must never trigger carry or false hits.
            if prefix > 0 {
                buf[prefix - 1] = 0xff;
            }
            if suffix > 0 {
                buf[prefix + 1] = 0x80;
            }
            assert_eq!(find_any(&buf, [b',', b';', b'(', b')']), prefix);
        }
    }

    assert_eq!(skip_quoted(b"abc\"def", 0, b'"'), 4);
    assert_eq!(skip_quoted(b"ab\\\"cd\"ef", 0, b'"'), 7);
    assert_eq!(skip_quoted(b"ab\\\\\"cd", 0, b'"'), 5);
    assert_eq!(skip_quoted(b"unterminated\\", 0, b'"'), 13);
    assert_eq!(skip_quoted(b"unterminated", 0, b'\''), 12);
    assert_eq!(skip_quoted("x\\\u{00e9}\"".as_bytes(), 0, b'"'), 5);
}

#[test]
fn comment_free_and_quoted_only_inputs_borrow_without_allocating() {
    let cases = [
        "",
        "/",
        "//",
        "*/",
        "a */ b",
        "rect { fill: #ff0000; stroke-width: 2; }",
        r#"text { font-family: "/* not a comment */", '/* also quoted */'; }"#,
        r#"text { content: "\"/* still quoted */\""; }"#,
        r#"text { font-family: "日本語 /* 中文 */", '🎨'; }"#,
        r#"text { content: "unclosed /*"#,
        r#"text { content: "trailing escape \" /*"#,
    ];
    for case in cases {
        assert_borrowed(case);
        assert_eq!(find_unquoted_comment(case.as_bytes()), None, "{case:?}");
    }

    // Inline budget check must not touch `comment_buf` when no unquoted comment exists.
    let mut sb = SheetBudget::default();
    let mut buf = String::from("untouched");
    let raw = r#"fill: red; font-family: "/* safe */";"#;
    let count = validate_inline_style_budget(raw, &mut sb, &mut buf).expect("valid inline style");
    assert_eq!(count, 2);
    assert_eq!(buf.as_str(), "untouched");
}

#[test]
fn strip_css_comments_handles_delimiters_quotes_escapes_and_eof() {
    let cases = [
        ("/*", " "),
        ("/*/", " "),
        ("/**/", " "),
        ("/***/", " "),
        ("/**//**/", "  "),
        ("/**//**//**/", "   "),
        ("/* /* nested */ tail */", "  tail */"),
        ("a/*b*/c", "a c"),
        ("a /*/ b", "a  "),
        ("a /*/ */ b", "a   b"),
        ("a /* unclosed", "a  "),
        ("a /* *", "a  "),
        ("/* lead */ a /* mid */ b /* trail */", "  a   b  "),
        (r#"a "/* keep */" /* drop */ b"#, r#"a "/* keep */"   b"#),
        ("a '/* keep */' /* drop */ b", "a '/* keep */'   b"),
        (r#"a "x\"/* keep */" /* drop */"#, r#"a "x\"/* keep */"  "#),
        (r#"a "x\\" /* drop */"#, r#"a "x\\"  "#),
        (r#"a "Café \é /*" /* drop */"#, r#"a "Café \é /*"  "#),
        (r#"a "/* only" b/c d/"#, r#"a "/* only" b/c d/"#),
        ("a '/*' /* unclosed", "a '/*'  "),
    ];
    for (input, want) in cases {
        assert_stripped(input, want);
    }

    // `strip_css_comments_into` reuses capacity across repeated calls.
    let mut buf = String::with_capacity(128);
    let ptr_before = buf.as_ptr();
    strip_css_comments_into("/* a */ rect { fill: red; }", &mut buf);
    assert_eq!(buf.as_str(), "  rect { fill: red; }");
    assert_eq!(buf.as_ptr(), ptr_before);
    strip_css_comments_into("rect { fill: blue; }", &mut buf);
    assert_eq!(buf.as_str(), "rect { fill: blue; }");
    assert_eq!(buf.as_ptr(), ptr_before);

    // Inline parser agrees on quoted and unquoted comments.
    let decls = parse_inline_style(r#"/* c */ fill: red; font-family: "/* q */";"#)
        .expect("inline parse");
    assert_eq!(decls.len(), 2);
    assert_eq!(decls[0].prop, Some(PropId::Fill));
    assert_eq!(decls[0].value.as_ref(), "red");
    assert_eq!(decls[1].value.as_ref(), r#""/* q */""#);
}

#[test]
fn single_and_last_selector_move_declarations_without_cloning() {
    let body = "fill: red; stroke: blue; opacity: 0.5;";

    // 1 selector moves `Vec<Declaration>` directly (3 pushes grow cap > 3; clone shrinks to 3).
    let (single, budget) = parse_rules(&format!("rect {{ {body} }}"));
    assert_eq!(single.len(), 1);
    assert_eq!(budget.rules, 1);
    assert_eq!(budget.expanded_decls, 3);
    assert_eq!(single[0].declarations.len(), 3);
    assert!(single[0].declarations.capacity() > single[0].declarations.len());

    // 5 declarations (5 pushes grow to capacity > 5).
    let (five, _) = parse_rules(
        "circle { fill: red; stroke: blue; opacity: 1; visibility: visible; display: inline; }",
    );
    assert_eq!(five[0].declarations.len(), 5);
    assert!(five[0].declarations.capacity() > five[0].declarations.len());

    // Multi-selector clones the first N - 1 and moves into the final selector.
    let (multi, mbudget) = parse_rules(&format!("rect, circle, path {{ {body} }}"));
    assert_eq!(multi.len(), 3);
    assert_eq!(mbudget.rules, 3);
    assert_eq!(mbudget.expanded_decls, 9);
    for (idx, tag) in [(0u32, "rect"), (1, "circle"), (2, "path")] {
        let rule = &multi[idx as usize];
        assert_eq!(rule.source_order, idx);
        assert_eq!(rule.selector.parts[0].tag.as_deref(), Some(tag));
        assert_eq!(rule.declarations.len(), 3);
        assert_eq!(rule.declarations[0].value.as_ref(), "red");
    }
    assert_eq!(multi[0].declarations.capacity(), 3);
    assert_eq!(multi[1].declarations.capacity(), 3);
    assert!(multi[2].declarations.capacity() > 3);

    // Leading/trailing empty or invalid selectors are ignored; sole valid selector still moves.
    for css in [
        format!("rect, , {{ {body} }}"),
        format!(" , rect {{ {body} }}"),
        format!("rect, ., #, rect > {{ {body} }}"),
        format!("., rect, , /* gone */ {{ {body} }}"),
    ] {
        let (rules, sb) = parse_rules(&css);
        assert_eq!(rules.len(), 1, "{css}");
        assert_eq!(sb.rules, 1, "{css}");
        assert_eq!(rules[0].selector.parts[0].tag.as_deref(), Some("rect"));
        assert!(rules[0].declarations.capacity() > 3, "{css}");
    }
}

#[test]
fn empty_selectors_empty_bodies_and_budgets_match_contract() {
    let (empty_body, b1) = parse_rules("rect, circle { }");
    assert!(empty_body.is_empty());
    assert_eq!(b1.rules, 2);
    assert_eq!(b1.expanded_decls, 0);

    let (blank_sel, b2) = parse_rules("   { fill: red; } , , { stroke: blue; }");
    assert!(blank_sel.is_empty());
    assert_eq!(b2.rules, 1);

    let mut rules = Vec::new();
    let mut cap_rules = SheetBudget {
        rules: MAX_CSS_RULES - 1,
        ..SheetBudget::default()
    };
    assert!(parse_stylesheet("a, b { fill: red; }", &mut rules, &mut cap_rules).is_err());

    let mut cap_exp = SheetBudget {
        expanded_decls: MAX_CSS_EXPANDED_DECLARATIONS - 2,
        ..SheetBudget::default()
    };
    assert!(
        parse_stylesheet("a, b { fill: red; stroke: blue; }", &mut rules, &mut cap_exp).is_err()
    );
}

#[test]
fn split_top_level_and_at_rule_scanners_handle_nesting_and_quotes() {
    assert_eq!(split_all("", b',').as_slice(), [""]);
    assert_eq!(split_all("a,", b',').as_slice(), ["a", ""]);
    assert_eq!(split_all(",a", b',').as_slice(), ["", "a"]);
    assert_eq!(
        split_all(
            r#"a[data-x="1,2"], b:not(c, d[e='3,4']), f[g="\"quoted\","], h"#,
            b','
        )
        .as_slice(),
        [
            r#"a[data-x="1,2"]"#,
            " b:not(c, d[e='3,4'])",
            r#" f[g="\"quoted\","]"#,
            " h",
        ]
    );
    // Unmatched closers saturate at zero; braces do not group inside `SplitTopLevel`.
    assert_eq!(split_all("a),b],{c,d}", b',').as_slice(), ["a)", "b]", "{c", "d}"]);
    assert_eq!(
        split_all(r#"a: "x;y"; b: url(a;b); c: "unclosed;tail"#, b';').as_slice(),
        [r#"a: "x;y""#, " b: url(a;b)", r#" c: "unclosed;tail"#]
    );

    // `skip_at_rule` preserves quoted semicolons/braces, nested blocks, and back-to-back `@`.
    let at_import = br#"@import "a@b;c}d"; rect { fill: red; }"#;
    assert_eq!(skip_at_rule(at_import, 0), 18);
    let at_media = b"@media (min-width: 1px) { a { fill: red; } } rect {}";
    assert_eq!(skip_at_rule(at_media, 0), 44);
    let at_adj = b"@first @second; rect {}";
    let next_at = skip_at_rule(at_adj, 0);
    assert_eq!(&at_adj[next_at..next_at + 7], b"@second");

    // Quoted/escaped braces and stray closing braces in `parse_stylesheet`.
    let (rules, _) = parse_rules(
        r#"stray } @import "x;y"; rect { font-family: "a}b\"c{d"; fill: #123456; }"#,
    );
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].declarations[0].value.as_ref(), r#""a}b\"c{d""#);
    assert_eq!(rules[0].declarations[1].value.as_ref(), "#123456");
}

#[test]
fn comments_and_splits_hold_across_swar_alignments_and_utf8() {
    for pad in 0usize..=24 {
        let spaces = " ".repeat(pad);
        let no_comment = format!("{spaces}rect {{ fill: red; font-family: \"日本語\"; }}");
        assert_borrowed(&no_comment);

        let with_comment = format!("{spaces}rect /* 🎨 日本語 */ {{ fill: blue; }}");
        let expected = format!("{spaces}rect   {{ fill: blue; }}");
        assert_stripped(&with_comment, &expected);

        let split_in = format!("{spaces}αβγ,\"日本語,🎨\",é(1,2),ω");
        let first = format!("{spaces}αβγ");
        assert_eq!(
            split_all(&split_in, b',').as_slice(),
            [
                first.as_str(),
                "\"日本語,🎨\"",
                "é(1,2)",
                "ω",
            ]
        );
    }
}
