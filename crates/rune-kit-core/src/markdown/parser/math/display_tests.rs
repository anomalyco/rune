use crate::markdown::parser::{BlockMap, parse_doc, parse_doc_with};
use crate::markdown::{Block, Dialect, Style};

fn para_text(block: &Block) -> &str {
    match block {
        Block::Para(inl) => &inl.text,
        other => panic!("expected Block::Para, got {other:?}"),
    }
}

fn math_langs(src: &str) -> Vec<Option<String>> {
    parse_doc(src, true).1.into_iter().map(|s| s.lang.as_deref().map(str::to_owned)).collect()
}

fn collect_code_with_lang(src: &str) -> Vec<(String, Option<String>)> {
    let (blocks, sources, ..) = parse_doc(src, true);
    let mut out = Vec::new();
    let mut idx = 0;
    fn go(bs: &[Block], langs: &[Option<&str>], idx: &mut usize, out: &mut Vec<(String, Option<String>)>) {
        for b in bs {
            match b {
                Block::Code(c) => {
                    out.push((c.clone(), langs.get(*idx).and_then(|l| l.map(str::to_owned))));
                    *idx += 1;
                }
                Block::Mermaid(_) => *idx += 1,
                Block::Quote(inner) => go(inner, langs, idx, out),
                Block::List { items, .. } => items.iter().for_each(|it| go(it, langs, idx, out)),
                _ => {}
            }
        }
    }
    let langs: Vec<Option<&str>> = sources.iter().map(|s| s.lang.as_deref()).collect();
    go(&blocks, &langs, &mut idx, &mut out);
    out
}

#[test]
fn multiline_dollar_and_bracket_math_immediately_after_prose() {
    let tex = r"\frac{\alpha_i^2}{1+\beta}";
    for (open, close) in [("$$", "$$"), (r"\[", r"\]")] {
        let src = format!("Estimate:\n{open}\n{tex}\n{close}");
        for hard_breaks in [false, true] {
            let dialect = Dialect { hard_breaks, ..Dialect::default() };
            let (blocks, sources, _, _, starts, maps) = parse_doc_with(&src, dialect);
            assert_eq!(blocks.len(), 2, "{src:?} hard_breaks={hard_breaks}: {blocks:?}");
            assert_eq!(para_text(&blocks[0]), "Estimate:");
            assert_eq!(blocks[1], Block::Code(tex.into()));
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].lang.as_deref(), Some("math"));
            assert_eq!(starts, vec![0, 10]);
            let BlockMap::Inline(pm) = &maps[0] else { panic!("{maps:?}") };
            let BlockMap::Code(cm) = &maps[1] else { panic!("{maps:?}") };
            assert!(!pm.0.is_empty() && !cm.0.is_empty());
            assert!(pm.0.last().unwrap().src().end <= cm.0.first().unwrap().src().start);
        }
    }
}

#[test]
fn tight_display_math_preserves_trailing_prose_and_multiple_blocks() {
    let src = "Estimate:\n$$\nx = 1\n$$\nDone.";
    let (blocks, sources, _, _, starts, maps) = parse_doc(src, true);
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    assert_eq!(para_text(&blocks[0]), "Estimate:");
    assert_eq!(blocks[1], Block::Code("x = 1".into()));
    assert_eq!(para_text(&blocks[2]), "Done.");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].lang.as_deref(), Some("math"));
    assert_eq!(starts, vec![0, 10, 22]);
    assert_eq!(src[starts[0]..starts[1]].trim_end(), "Estimate:");
    assert_eq!(src[starts[1]..starts[2]].trim_end(), "$$\nx = 1\n$$");
    assert_eq!(src[starts[2]..].trim_end(), "Done.");
    let BlockMap::Inline(m0) = &maps[0] else { panic!() };
    let BlockMap::Code(m1) = &maps[1] else { panic!() };
    let BlockMap::Inline(m2) = &maps[2] else { panic!() };
    assert!(m0.0.last().unwrap().src().end <= m1.0.first().unwrap().src().start);
    assert!(m1.0.last().unwrap().src().end <= m2.0.first().unwrap().src().start);

    // Inline math in trailing prose stays parsed as inline math.
    let trailing_math = "Estimate:\n$$\nx\n$$\nwhere $x > 0$.";
    let (blocks, ..) = parse_doc(trailing_math, true);
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    let Block::Para(tail) = &blocks[2] else { panic!() };
    assert!(tail.spans.iter().any(|&(a, b, st)| st == Style::Math && &tail.text[a as usize..b as usize] == "$x > 0$"));

    // Multiple tight display blocks in one paragraph.
    let multi = "A:\n$$\nx\n$$\nB:\n$$\ny\n$$";
    let (blocks, _, _, _, starts, _) = parse_doc(multi, true);
    assert_eq!(blocks.len(), 4, "{blocks:?}");
    assert_eq!(para_text(&blocks[0]), "A:");
    assert_eq!(blocks[1], Block::Code("x".into()));
    assert_eq!(para_text(&blocks[2]), "B:");
    assert_eq!(blocks[3], Block::Code("y".into()));
    assert_eq!(starts, vec![0, 3, 11, 14]);
    assert_eq!(math_langs(multi), vec![Some("math".into()), Some("math".into())]);

    // Back-to-back display block and CRLF.
    assert_eq!(
        collect_code_with_lang("Estimate:\r\n$$\r\nx\r\n$$\r\n$$\r\ny\r\n$$\r\n"),
        vec![("x".into(), Some("math".into())), ("y".into(), Some("math".into()))],
    );
}

#[test]
fn tight_display_math_in_blockquotes_and_tight_list_items() {
    let quoted = "> Estimate:\n> $$\n> x\n> $$\n> Done.\n";
    let (blocks, sources, _, _, starts, _) = parse_doc(quoted, true);
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert_eq!(starts, vec![0]);
    let Block::Quote(inner) = &blocks[0] else { panic!("{blocks:?}") };
    assert_eq!(inner.len(), 3, "{inner:?}");
    assert_eq!(para_text(&inner[0]), "Estimate:");
    assert_eq!(inner[1], Block::Code("x".into()));
    assert_eq!(para_text(&inner[2]), "Done.");
    assert_eq!(sources[0].lang.as_deref(), Some("math"));

    let item = "- Estimate:\n  $$\n  x\n  $$\n";
    let (blocks, sources, _, _, starts, _) = parse_doc(item, true);
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert_eq!(starts, vec![0]);
    let Block::List { items, .. } = &blocks[0] else { panic!("{blocks:?}") };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].len(), 2, "{items:?}");
    assert_eq!(para_text(&items[0][0]), "Estimate:");
    assert_eq!(items[0][1], Block::Code("x".into()));
    assert_eq!(sources[0].lang.as_deref(), Some("math"));
}

#[test]
fn tight_display_math_negative_cases_and_streaming() {
    // Fenced code blocks, escaped delimiters, unclosed blocks, and bare single `$` after prose stay untouched.
    assert_eq!(
        collect_code_with_lang("```\nEstimate:\n$$\nx\n$$\n```\n"),
        vec![("Estimate:\n$$\nx\n$$".into(), None)],
    );
    assert!(collect_code_with_lang("Estimate:\n\\$$\nx\n\\$$\n").is_empty());
    assert!(collect_code_with_lang("Estimate:\n\\\\[\nx\n\\]\n").is_empty());
    assert!(collect_code_with_lang("Estimate:\n$$\nx").is_empty());
    assert!(collect_code_with_lang("Estimate:\n$\nx\n$\n").is_empty());
    assert!(collect_code_with_lang("Estimate:\n    $$\n    x\n    $$\n").is_empty());

    // Streaming unclosed `$$` with a Setext-like `=` line resolves once the closer arrives.
    for step in [
        "Estimate:\n",
        "Estimate:\n$$\n",
        "Estimate:\n$$\na\n=\n",
        "Estimate:\n$$\na\n=\nb\n",
    ] {
        let _ = crate::markdown::cache::stream_cached(step);
    }
    let (blocks, sources, ..) = crate::markdown::cache::stream_cached("Estimate:\n$$\na\n=\nb\n$$\nDone.\n");
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    assert_eq!(para_text(&blocks[0]), "Estimate:");
    assert_eq!(blocks[1], Block::Code("a\n=\nb".into()));
    assert_eq!(para_text(&blocks[2]), "Done.");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].lang.as_deref(), Some("math"));
}

#[test]
fn tight_display_math_preserves_container_indent_and_blocks_drift() {
    // Top-level: 2 spaces is allowed, chained 4 spaces stays indented code (no masked `aa` leak).
    let top_four = "Intro\n  $$\n  x\n  $$\n    $$\n    y\n    $$";
    assert_eq!(
        collect_code_with_lang(top_four),
        vec![("  x".into(), Some("math".into())), ("$$\ny\n$$".into(), None)],
    );
    // Top-level: 2 spaces followed by 3 spaces stays under the 4-column limit.
    let top_three = "Intro\n  $$\n  x\n  $$\n   $$\n   y\n   $$";
    assert_eq!(
        collect_code_with_lang(top_three),
        vec![("  x".into(), Some("math".into())), ("   y".into(), Some("math".into()))],
    );
    // List item (2-col prefix): +2 extra spaces must not accumulate so +4 stays indented code.
    let list_four = "- Intro\n    $$\n    x\n    $$\n      $$\n      y\n      $$";
    assert_eq!(
        collect_code_with_lang(list_four),
        vec![("  x".into(), Some("math".into())), ("$$\ny\n$$".into(), None)],
    );
    // List item (2-col prefix): +2 followed by +3 stays under the 4-column limit.
    let list_three = "- Intro\n    $$\n    x\n    $$\n     $$\n     y\n     $$";
    assert_eq!(
        collect_code_with_lang(list_three),
        vec![("  x".into(), Some("math".into())), ("   y".into(), Some("math".into()))],
    );
}

#[test]
fn tight_display_math_stops_at_html_blocks_and_keeps_inequalities() {
    // HTML comment / block terminates the scan instead of consuming HTML as math.
    assert!(collect_code_with_lang("Intro\n$$\n<!--\nhidden\n$$\n-->").is_empty());
    assert!(collect_code_with_lang("$$\n<!--\nhidden\n$$\n-->").is_empty());
    assert!(collect_code_with_lang("Intro\n$$\n<div>\n$$\n</div>").is_empty());
    // Following display math after the HTML block still parses normally.
    assert_eq!(
        collect_code_with_lang("Intro\n$$\n<!--\nhidden\n$$\n-->\n$$\ny\n$$"),
        vec![("y".into(), Some("math".into()))],
    );
    // Raw inequalities inside math do not trigger HTML block boundaries.
    assert_eq!(
        collect_code_with_lang("Intro\n$$\na < b\n$$"),
        vec![("a < b".into(), Some("math".into()))],
    );
}

#[test]
fn tight_display_math_handles_standalone_cr_line_breaks() {
    let mixed = "Intro\r$$\nx\n$$";
    let (blocks, sources, _, _, starts, _) = parse_doc(mixed, true);
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert_eq!(para_text(&blocks[0]), "Intro");
    assert_eq!(blocks[1], Block::Code("x".into()));
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].lang.as_deref(), Some("math"));
    assert_eq!(starts, vec![0, 6]);
    assert_eq!(mixed[starts[0]..starts[1]].trim_end(), "Intro");
    assert_eq!(mixed[starts[1]..].trim_end(), "$$\nx\n$$");

    let all_cr = "Intro\r$$\rx\r$$\rDone.";
    let (blocks, sources, _, _, starts, _) = parse_doc(all_cr, true);
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    assert_eq!(para_text(&blocks[0]), "Intro");
    assert_eq!(blocks[1], Block::Code("x".into()));
    assert_eq!(para_text(&blocks[2]), "Done.");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].lang.as_deref(), Some("math"));
    assert_eq!(starts, vec![0, 6, 14]);
}

#[test]
fn single_pass_with_angle_brackets_handles_html_and_claimed_lines() {
    // `<` before a display block containing a Setext-like `=` or `#` heading exercises deferred
    // draining so closer lines claimed by the outer block are skipped.
    assert_eq!(
        collect_code_with_lang("Intro <x>\n$$\na\n=\nb\n$$\nDone.\n"),
        vec![("a\n=\nb".into(), Some("math".into()))],
    );
    assert_eq!(
        collect_code_with_lang("$$\n# heading\n$$\n<p>after</p>\n"),
        vec![("# heading".into(), Some("math".into()))],
    );
    // HTML block before display math and back-to-back display blocks with `<` in the document.
    assert_eq!(
        collect_code_with_lang("<div>hi</div>\n\n$$\nx < y\n$$\n$$\nz\n$$\n"),
        vec![("x < y".into(), Some("math".into())), ("z".into(), Some("math".into()))],
    );
    // Display math containing an inequality still ends unclosed at a later HTML block.
    assert!(collect_code_with_lang("$$\na < b\n<div>\n$$\n</div>\n").is_empty());
}

#[test]
fn inline_bracket_numeric_citations_stay_text() {
    for dialect in [Dialect::default(), Dialect::new().math_allow_suffix(true)] {
        let src = r"The lamp stays on for 30 seconds \[1\]. Two tests cover it \[1, 2\].";
        let (blocks, ..) = parse_doc_with(src, dialect);
        let [Block::Para(p)] = blocks.as_slice() else { panic!("{blocks:?}") };
        assert_eq!(p.text, "The lamp stays on for 30 seconds [1]. Two tests cover it [1, 2].");
        assert!(p.spans.iter().all(|s| s.2 != Style::Math), "{:?}", p.spans);
    }
    for (src, expected) in [
        (r"See \[x\].", r"\[x\]"),
        (r"See \[1.5\].", r"\[1.5\]"),
        (r"See \[x^2 + 1\].", r"\[x^2 + 1\]"),
        (r"See \[1\] and \[x^2\].", r"\[x^2\]"),
        (r"See \[1\,2\].", r"\[1\,2\]"),
    ] {
        let (blocks, ..) = parse_doc(src, true);
        let [Block::Para(p)] = blocks.as_slice() else { panic!("{blocks:?}") };
        let got: Vec<&str> = p
            .spans
            .iter()
            .filter(|s| s.2 == Style::Math)
            .map(|&(a, b, _)| &p.text[a as usize..b as usize])
            .collect();
        assert_eq!(got, [expected], "{src:?}");
    }
    // Standalone numeric citation stays text, while multi-line display blocks remain math.
    assert!(collect_code_with_lang(r"\[1\]").is_empty());
    assert_eq!(collect_code_with_lang("\\[\n1\n\\]\n"), vec![("1".into(), Some("math".into()))]);
}
