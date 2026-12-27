use super::*;
use crate::markdown::parser::parse_doc;

fn take(i: &Inline, out: &mut Vec<String>) {
    for &(a, b, st) in &i.spans {
        if st == Style::Math {
            out.push(i.text[a as usize..b as usize].to_owned());
        }
    }
}

fn walk(bs: &[Block], out: &mut Vec<String>) {
    for b in bs {
        match b {
            Block::Para(i) | Block::Heading(_, i) => take(i, out),
            Block::List { items, .. } => items.iter().for_each(|it| walk(it, out)),
            Block::Quote(inner) => walk(inner, out),
            Block::Table(t) => t.head.iter().chain(t.rows.iter().flatten()).for_each(|i| take(i, out)),
            _ => {}
        }
    }
}

fn maths_in(blocks: &[Block]) -> Vec<String> {
    let mut out = Vec::new();
    walk(blocks, &mut out);
    out
}

fn maths(src: &str) -> Vec<String> {
    maths_in(&parse(src))
}

fn display(src: &str) -> Vec<(String, Option<String>)> {
    let (blocks, sources, ..) = parse_doc(src, true);
    let mut out = Vec::new();
    let mut n = 0;
    fn go(bs: &[Block], srcs: &[Source], n: &mut usize, out: &mut Vec<(String, Option<String>)>) {
        for b in bs {
            match b {
                Block::Code(c) => {
                    out.push((c.clone(), srcs.get(*n).and_then(|s| s.lang.as_deref().map(str::to_owned))));
                    *n += 1;
                }
                Block::Mermaid(_) => *n += 1,
                Block::Quote(inner) => go(inner, srcs, n, out),
                Block::List { items, .. } => items.iter().for_each(|it| go(it, srcs, n, out)),
                _ => {}
            }
        }
    }
    go(&blocks, &sources, &mut n, &mut out);
    out
}

fn para(src: &str) -> Inline {
    match &parse(src)[..] {
        [Block::Para(i)] => i.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn numeric_bracket_citations_stay_text_while_formulas_stay_math() {
    let repro = r"The lamp stays on for 30 seconds \[1\]. Two tests cover it \[1, 2\].";
    let expected_text = "The lamp stays on for 30 seconds [1]. Two tests cover it [1, 2].";
    for dialect in [Dialect::default(), Dialect::new().math_allow_suffix(true)] {
        let blocks = parse_with(repro, dialect);
        assert!(maths_in(&blocks).is_empty(), "{dialect:?}: {:?}", maths_in(&blocks));
        let [Block::Para(inl)] = blocks.as_slice() else { panic!("{blocks:?}") };
        assert_eq!(inl.text, expected_text, "{dialect:?}");
        assert!(!find_with(repro, "[1]", Case::Sensitive, dialect).is_empty());
        assert!(!find_with(repro, "[1, 2]", Case::Sensitive, dialect).is_empty());
    }

    // Inline, leading, adjacent, standalone single-line, and container-nested numeric citations.
    for (src, shown) in [
        (r"\[1\]", "[1]"),
        (r"\[12\]", "[12]"),
        (r"\[1, 2\]", "[1, 2]"),
        (r"\[1,2,3\]", "[1,2,3]"),
        (r"\[ 1, 2 \]", "[ 1, 2 ]"),
        (r"\[1\] is cited first.", "[1] is cited first."),
        (r"Refs \[1\]\[2\] apply.", "Refs [1][2] apply."),
    ] {
        assert!(display(src).is_empty(), "display({src:?}): {:?}", display(src));
        assert!(maths(src).is_empty(), "maths({src:?}): {:?}", maths(src));
        assert_eq!(para(src).text, shown, "{src:?}");
    }
    for container in [
        r"# Heading \[1\]",
        "- item \\[1, 2\\]\n",
        "> quote \\[1\\]\n",
        "| col |\n|---|\n| cell \\[1, 2\\] |\n",
        r"**bold \[1\]** and *em \[2, 3\]*",
        r"[label \[1\]](https://example.com)",
    ] {
        assert!(display(container).is_empty(), "display({container:?})");
        assert!(maths(container).is_empty(), "maths({container:?})");
    }

    // Citations and real bracket formulas coexist on the same line (including adjacent).
    let mixed = r"See \[1\] for \[x^2\] and \[1, 2\].";
    assert_eq!(maths(mixed), [r"\[x^2\]"]);
    assert_eq!(para(mixed).text, r"See [1] for \[x^2\] and [1, 2].");

    let adjacent = r"\[1\]\[x^2\]";
    assert_eq!(maths(adjacent), [r"\[x^2\]"]);
    assert_eq!(para(adjacent).text, r"[1]\[x^2\]");

    // Non-citation bracket formulas remain math (both inline and standalone single-line).
    let math_block = |t: &str| vec![(t.to_owned(), Some("math".to_owned()))];
    for (expr, inner) in [
        (r"\[x\]", "x"),
        (r"\[1.5\]", "1.5"),
        (r"\[x^2 + 1\]", "x^2 + 1"),
        (r"\[1 + 2\]", "1 + 2"),
        (r"\[1 - 2\]", "1 - 2"),
        (r"\[[0, 1]\]", "[0, 1]"),
        (r"\[1 \\ 2\]", r"1 \\ 2"),
    ] {
        assert_eq!(display(expr), math_block(inner), "display({expr:?})");
        let sentence = format!("Value {expr} holds.");
        assert_eq!(maths(&sentence), [expr], "inline({sentence:?})");
    }

    // Other delimiters and multi-line display blocks are unaffected.
    assert_eq!(maths("$1$ and $1, 2$"), ["$1$", "$1, 2$"]);
    assert_eq!(maths(r"\(1\) and \(1, 2\)"), [r"\(1\)", r"\(1, 2\)"]);
    assert_eq!(maths("inline $$1$$ here"), ["$$1$$"]);
    assert_eq!(display("$$1$$"), math_block("1"));
    assert_eq!(display("\\[\n1\n\\]\n"), math_block("1"));
    assert_eq!(display("\\[\n1, 2\n\\]\n"), math_block("1, 2"));

    // Direct helper checks.
    assert_eq!(bracket_at(b"\\[1\\]", 0, 5), Ok(None));
    assert_eq!(bracket_at(b"\\[1, 2\\]", 0, 8), Ok(None));
    assert_eq!(bracket_at(b"\\[1.5\\]", 0, 7), Ok(Some(7)));
    assert_eq!(bracket_at(b"\\[x\\]", 0, 5), Ok(Some(5)));
    assert_eq!(bracket_at(b"\\[1 \\\\ 2\\]", 0, 10), Ok(Some(10)));
}

#[test]
fn streaming_numeric_bracket_citations_never_flash_as_math() {
    for full in [
        r"The lamp stays on for 30 seconds \[1\]. Two tests cover it \[1, 2\].",
        r"\[1\] First reference.",
    ] {
        for (i, _) in full.char_indices().skip(1).chain(std::iter::once((full.len(), '\0'))) {
            let prefix = &full[..i];
            let (raw_blocks, ..) = crate::markdown::stream::parse_streaming(prefix, true);
            assert!(maths_in(&raw_blocks).is_empty(), "parse_streaming({prefix:?})");
            assert!(
                !raw_blocks.iter().any(|b| matches!(b, Block::Code(_))),
                "display flash in parse_streaming({prefix:?}): {raw_blocks:?}"
            );
            let (cached_blocks, ..) = crate::markdown::cache::stream_cached(prefix);
            assert!(maths_in(&cached_blocks).is_empty(), "stream_cached({prefix:?})");
            assert!(
                !cached_blocks.iter().any(|b| matches!(b, Block::Code(_))),
                "display flash in stream_cached({prefix:?}): {cached_blocks:?}"
            );
        }
    }
}
