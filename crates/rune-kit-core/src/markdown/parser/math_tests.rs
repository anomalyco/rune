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

/// The inline math in `blocks`, as written.
fn maths_in(blocks: &[Block]) -> Vec<String> {
    let mut out = Vec::new();
    walk(blocks, &mut out);
    out
}

fn maths(src: &str) -> Vec<String> {
    maths_in(&parse(src))
}

fn streamed(src: &str) -> Vec<String> {
    maths_in(&crate::markdown::stream::parse_streaming(src, true).0)
}

fn para(src: &str) -> Inline {
    match &parse(src)[..] {
        [Block::Para(i)] => i.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn dollars_around_tex_are_math_and_keep_their_source() {
    assert_eq!(maths("so $e^x$ grows"), ["$e^x$"]);
    assert_eq!(para("so $e^x$ grows").text, "so $e^x$ grows");
    assert_eq!(maths(r"where $e \approx 2.71828$ holds"), [r"$e \approx 2.71828$"]);
    assert_eq!(maths(r"paren \(a+b\) and display $$x^2$$ inline"), [r"\(a+b\)", "$$x^2$$"]);
    // The source shows as written, backslashes and all, until the math renders.
    assert_eq!(para(r"paren \(a_1\) here").text, r"paren \(a_1\) here");
    assert_eq!(maths(r"$a\$b$ ok"), [r"$a\$b$"]);
}

#[test]
fn the_synthetic_paragraph_finds_its_four_equations_and_no_prices() {
    let src = r"Using math.exp(x) computes $e^x$, where $e \approx 2.71828$ (Euler's number). For logits $z_i$, softmax is $\frac{e^{z_i}}{\sum_j e^{z_j}}$, and costs stay at $0.60 to $12.50 with $HOME unchanged.";
    assert_eq!(maths(src), ["$e^x$", r"$e \approx 2.71828$", "$z_i$", r"$\frac{e^{z_i}}{\sum_j e^{z_j}}$"]);
    assert_eq!(para(src).text, src);
}

#[test]
fn prices_shell_variables_and_lone_dollars_stay_text() {
    for src in ["$0.60", "$11,884.62", "$10 to $20", "costs $5 and $6.", "$HOME", "$1", "$5.00/$6.00", "$HOME/$USER", "a$x$ b", "$x$y", "$ x$", "$x $", "$$", "$$$x$$$", r"\$x$ and \$y\$"] {
        assert!(maths(src).is_empty(), "{src:?}: {:?}", maths(src));
    }
    assert_eq!(para("$5.00/$6.00").text, "$5.00/$6.00");
    assert_eq!(maths("$HOME/$USER and $x$"), ["$x$"]);
}

#[test]
fn code_spans_and_fences_hold_no_math() {
    assert!(maths("run `$x$` now").is_empty());
    assert_eq!(maths("`$a` then $b$"), ["$b$"]);
    // A span can't reach into code either.
    assert!(maths("$a `b$`").is_empty());
    let (blocks, ..) = parse_doc("```\n$x$\n```\n", true);
    assert_eq!(blocks, [Block::Code("$x$".into())]);
}

#[test]
fn math_still_arriving_stays_text() {
    assert!(maths("Using $e^x").is_empty());
    assert!(maths(r"so \(a+b").is_empty());
    assert!(maths("so $$x^2").is_empty());
    assert_eq!(para("Using $e^x").text, "Using $e^x");
    // A stream's tail closes an emphasis still arriving, never math.
    assert!(streamed("so *a $e^x").is_empty());
    assert_eq!(streamed("so $e^x$ and *b"), ["$e^x$"]);
}

#[test]
fn several_in_a_line_and_around_emphasis_and_links() {
    assert_eq!(maths(r"$a$ and $b$, then \(c\)"), ["$a$", "$b$", r"\(c\)"]);
    assert_eq!(maths("*$a$* and **b $c$**"), ["$a$", "$c$"]);
    assert_eq!(para("$a$ **b**").text, "$a$ b");
    assert_eq!(maths("[$x$](https://a.b)"), ["$x$"]);
    // Inline math is opaque to emphasis delimiters (matching OpenCode/GFM/KaTeX and code spans),
    // but still never crosses a link's edge.
    assert_eq!(maths("*x $a* b$"), ["$a* b$"]);
    let cross_emph = para("*x $a* b$");
    assert_eq!(cross_emph.text, "*x $a* b$");
    assert!(!cross_emph.spans.iter().any(|&(_, _, st)| st == Style::Em));
    assert!(maths("[a $x](https://a.b) and [y$ b](https://c.d)").is_empty());
    // Emphasis markers inside math are TeX.
    assert_eq!(maths("$a*b*c$ d"), ["$a*b*c$"]);
    assert_eq!(para("$a*b*c$ d").text, "$a*b*c$ d");
    assert_eq!(maths("$a_1 + b_2$ x"), ["$a_1 + b_2$"]);
}

#[test]
fn headings_lists_quotes_and_tables_find_math() {
    assert_eq!(maths("# Euler $e^{i\\pi}$"), [r"$e^{i\pi}$"]);
    assert_eq!(maths("- one $a$\n- two $b$\n"), ["$a$", "$b$"]);
    assert_eq!(maths("> quoted $q$\n"), ["$q$"]);
    assert_eq!(maths("| a | b |\n|---|---|\n| $x$ | $y$ |\n"), ["$x$", "$y$"]);
    assert_eq!(maths("| a | b |\n|---|---|\n|$x$|$y$|\n"), ["$x$", "$y$"]);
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

#[test]
fn a_paragraph_that_is_one_equation_is_display_math() {
    let math = |t: &str| vec![(t.to_owned(), Some("math".to_owned()))];
    assert_eq!(display("$$\nx^2 + y^2\n$$\n"), math("x^2 + y^2"));
    assert_eq!(display("before\n\n$$\na\nb\n$$\n\nafter"), math("a\nb"));
    assert_eq!(display("\\[\n\\int_0^1 x\\,dx\n\\]\n"), math(r"\int_0^1 x\,dx"));
    assert_eq!(display("$$x^2$$\n"), math("x^2"));
    assert_eq!(display("> $$\n> a\n> $$\n"), math("a"));
    // No inline math left behind.
    assert!(maths("$$\nx^2\n$$\n").is_empty());
    // Not closed, or with words around it: text.
    assert!(display("$$\nx^2\n").is_empty());
    assert!(display("so $$x^2$$ here").is_empty());
    assert!(display("$$\nx\n$$ more").is_empty());
}

#[test]
fn display_math_maps_back_to_its_source() {
    let src = "> $$\n> a\n> $$\n";
    let (blocks, _, _, _, _, maps) = parse_doc(src, true);
    let Block::Quote(inner) = &blocks[0] else { panic!("{blocks:?}") };
    assert_eq!(inner[..], [Block::Code("a".into())]);
    let BlockMap::Quote(m, _) = &maps[0] else { panic!() };
    let BlockMap::Code(m) = &m[0] else { panic!() };
    assert_eq!(m.0, [super::super::map::SpanMapEntry::new(7..8, 0..1).unwrap()]);
}

#[test]
fn inline_math_maps_to_its_source() {
    let src = "x *y* $a^2$ z";
    let (_, _, _, _, _, maps) = parse_doc(src, true);
    let BlockMap::Inline(m) = &maps[0] else { panic!() };
    let p = para(src);
    let at = p.text.find('$').unwrap();
    assert!(m.0.iter().any(|e| e.src().contains(&src.find('$').unwrap()) && e.out().contains(&at)), "{m:?}");
}

/// `scan` and `paren_at` as they were before the one-pass change (#1350), kept to check that
/// the change finds exactly the same math.
fn scan_before(src: &str, run: Range<usize>, opaque: &[Range<usize>], out: &mut Vec<Range<usize>>) {
    fn paren_at_before(s: &[u8], i: usize, end: usize) -> Option<usize> {
        let mut j = i + 2;
        while j < end {
            match s[j] {
                b'\n' => return None,
                b'\\' if s.get(j + 1) == Some(&b')') => return s[i + 2..j].iter().any(|c| !c.is_ascii_whitespace()).then_some(j + 2),
                b'\\' => j += 2,
                _ => j += 1,
            }
        }
        None
    }
    let s = src.as_bytes();
    let end = run.end.min(s.len());
    let mut i = run.start;
    while i < end {
        if let Some(o) = opaque.iter().find(|o| o.start <= i && i < o.end) {
            i = o.end;
            continue;
        }
        if i == run.start && escaped(s, i) {
            i += 1;
            continue;
        }
        let found = match s[i] {
            b'\\' if s.get(i + 1) == Some(&b'(') => paren_at_before(s, i, end),
            b'\\' => {
                i += if s.get(i + 1).is_some_and(u8::is_ascii_punctuation) { 2 } else { 1 };
                continue;
            }
            b'$' if s.get(i + 1) == Some(&b'$') => display_at(s, i, end),
            b'$' => inline_at(s, i, end, false),
            _ => None,
        };
        match found {
            Some(e) if !opaque.iter().any(|o| o.start < e && i < o.end) => {
                out.push(i..e);
                i = e;
            }
            _ if s[i] == b'$' => i += s[i..end].iter().take_while(|&&c| c == b'$').count(),
            _ => i += 1,
        }
    }
}

#[test]
fn the_one_pass_scan_finds_what_the_old_scan_found() {
    let alphabet = b"\\\\\\(()$$ a1\n`x";
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for _ in 0..3000 {
        let len = next(160) + 1;
        let src: String = (0..len).map(|_| alphabet[next(alphabet.len())] as char).collect();
        // Code spans, raw HTML and autolinks: in source order, never overlapping.
        let mut opaque = Vec::new();
        let mut at = 0;
        loop {
            let start = at + next(14);
            let stop = start + next(7) + 1;
            if stop > len {
                break;
            }
            opaque.push(start..stop);
            at = stop;
        }
        let run = next(len)..len;
        let (mut now, mut before) = (Vec::new(), Vec::new());
        scan(&src, run.clone(), &opaque, false, &mut now);
        scan_before(&src, run, &opaque, &mut before);
        assert_eq!(now, before, "{src:?} {opaque:?}");
    }
}

#[test]
fn many_code_spans_and_long_lines_keep_their_math() {
    // Prices stay text among code spans; a `$…$` inside a code span is code; real math is math.
    assert_eq!(maths("It costs $5 today, `x` and $7 tomorrow, `$y$` is code, $12 later; $x^2$ is math."), ["$x^2$"]);
    // A thousand code spans with one `$PATH`, and math between them.
    let mut many = String::from("Add it to your $PATH first.\n\n");
    for k in 0..1000 {
        many.push_str(&format!("- call `f_{k}($a$)` then \\(a_{k}\\) done.\n"));
    }
    let expected: Vec<String> = (0..1000).map(|k| format!("\\(a_{k}\\)")).collect();
    assert_eq!(maths(&many), expected);
    // A line of `\(` that never closes, a paragraph opening with `\(` before an empty `\( \)`, then a closed one.
    let src = format!("{}\n\n\\( \\( b \\) and \\( \\)\n\nthen \\(x\\) here", "\\( ".repeat(1000));
    assert_eq!(maths(&src), ["\\( \\( b \\)", "\\(x\\)"]);
}

#[test]
fn a_mebibyte_of_code_spans_or_open_parens_scans_in_one_pass() {
    // Before #1350's follow-up these took seconds (release) to minutes (debug).
    let mut spans = String::from("Set $HOME first.\n\n");
    let mut k = 0;
    while spans.len() < 1 << 20 {
        spans.push_str(&format!("- item {k}: call `fn_{k}(arg)` and keep going with prose here.\n"));
        k += 1;
    }
    let parens = "\\( ".repeat((1 << 20) / 3);
    let t = rune::time::now();
    assert!(maths(&spans).is_empty());
    assert!(maths(&parens).is_empty());
    assert!(t.elapsed() < std::time::Duration::from_secs(30), "{:?}", t.elapsed());
}

#[test]
fn display_math_with_setext_underlines_stays_one_equation() {
    let math = |t: &str| vec![(t.to_owned(), Some("math".to_owned()))];
    // Standalone `=` line inside `\[ ... \]` (regression test).
    let src = "\\[\nP\\bigl(x,\\varphi_2(x)\\bigr)-P\\bigl(x,\\varphi_1(x)\\bigr)\n=\n\\int_{\\varphi_1(x)}^{\\varphi_2(x)}\n\\frac{\\partial P}{\\partial y}\\,\\mathrm dy.\n\\]\n";
    let expected = "P\\bigl(x,\\varphi_2(x)\\bigr)-P\\bigl(x,\\varphi_1(x)\\bigr)\n=\n\\int_{\\varphi_1(x)}^{\\varphi_2(x)}\n\\frac{\\partial P}{\\partial y}\\,\\mathrm dy.";
    let (blocks, sources, _, _, starts, maps) = parse_doc(src, true);
    assert_eq!(blocks, [Block::Code(expected.into())]);
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].lang.as_deref(), Some("math"));
    assert_eq!(starts, [0]);
    let BlockMap::Code(map) = &maps[0] else { panic!("{maps:?}") };
    assert!(map.0.iter().any(|e| &src[e.src()] == "="), "{map:?}");

    // Same for `$$ ... $$`, `$ ... $`, `===`, `-`, `---`, multiple `=`, and `=` on line 1.
    assert_eq!(display("$$\na\n=\nb\n$$\n"), math("a\n=\nb"));
    assert_eq!(display("$\na\n=\nb\n$\n"), math("a\n=\nb"));
    assert_eq!(display("\\[\na\n===\nb\n\\]\n"), math("a\n===\nb"));
    assert_eq!(display("\\[\nf(b)\n-\nf(a)\n\\]\n"), math("f(b)\n-\nf(a)"));
    assert_eq!(display("$$\na\n---\nb\n$$\n"), math("a\n---\nb"));
    assert_eq!(display("\\[\n=\n\\]\n"), math("="));
    assert_eq!(display("$$\na\n=\nb\n=\nc\n$$\n"), math("a\n=\nb\n=\nc"));
    // No trailing newline and CRLF line endings.
    assert_eq!(display("\\[\na\n=\nb\n\\]"), math("a\n=\nb"));
    assert_eq!(display("\\[\r\na\r\n=\r\nb\r\n\\]\r\n"), math("a\n=\nb"));
    // Multi-byte UTF-8 inside masked body preserves exact UTF-8 boundaries.
    assert_eq!(display("\\[\nφ_2(x) - φ_1(x)\n=\n∫ ∂P/∂y\n\\]\n"), math("φ_2(x) - φ_1(x)\n=\n∫ ∂P/∂y"));
}

#[test]
fn display_math_with_block_syntax_and_following_blocks() {
    let math = |t: &str| vec![(t.to_owned(), Some("math".to_owned()))];
    // List markers, quotes, headings, and numbered lines inside display math stay TeX.
    assert_eq!(display("$$\na\n- b\n+ c\n* d\n1. e\n4. f\n> 0\n# g\n$$\n"), math("a\n- b\n+ c\n* d\n1. e\n4. f\n> 0\n# g"));

    // Following prose, list, rule, or another equation without a blank line stays distinct.
    let (blocks, ..) = parse_doc("$$\na\n- b\n$$\n- next item\n", true);
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert!(matches!(&blocks[0], Block::Code(c) if c == "a\n- b"));
    assert!(matches!(&blocks[1], Block::List { items, .. } if items.len() == 1));

    let (blocks, ..) = parse_doc("\\[\na\n=\nb\n\\]\nwhere $a$ is positive.\n", true);
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert!(matches!(&blocks[0], Block::Code(c) if c == "a\n=\nb"));
    assert_eq!(maths("\\[\na\n=\nb\n\\]\nwhere $a$ is positive.\n"), ["$a$"]);

    let (blocks, ..) = parse_doc("\\[\na\n=\nb\n\\]\n---\n", true);
    assert_eq!(blocks, [Block::Code("a\n=\nb".into()), Block::Rule]);

    assert_eq!(
        display("$$\na\n=\nb\n$$\n$$\nc\n=\nd\n$$\n"),
        vec![("a\n=\nb".to_owned(), Some("math".to_owned())), ("c\n=\nd".to_owned(), Some("math".to_owned()))]
    );
}

#[test]
fn display_math_with_equals_inside_quotes_and_lists() {
    let math = |t: &str| vec![(t.to_owned(), Some("math".to_owned()))];
    assert_eq!(display("> \\[\n> a\n> =\n> b\n> \\]\n"), math("a\n=\nb"));
    assert_eq!(display("> > $$\n> > a\n> > =\n> > b\n> > $$\n"), math("a\n=\nb"));
    // Inequality `> 0` inside a quoted display equation keeps its TeX `>`.
    assert_eq!(display("> \\[\n> x^2 + 1\n> > 0\n> \\]\n"), math("x^2 + 1\n> 0"));
    // Loose and tight list items, plus quote + list combinations.
    assert_eq!(display("- intro\n\n  \\[\n  a\n  =\n  b\n  \\]\n"), math("a\n=\nb"));
    assert_eq!(display("- \\[\n  a\n  =\n  b\n  \\]\n"), math("a\n=\nb"));
    assert_eq!(display("> - \\[\n>   a\n>   =\n>   b\n>   \\]\n"), math("a\n=\nb"));
    assert_eq!(display("- > \\[\n  > a\n  > =\n  > b\n  > \\]\n"), math("a\n=\nb"));
}

#[test]
fn display_math_respects_code_blocks_and_non_equations() {
    // Fenced and indented code blocks stay code, not math.
    let fenced = "```\n\\[\na\n=\nb\n\\]\n```\n";
    assert_eq!(display(fenced), vec![("\\[\na\n=\nb\n\\]".to_owned(), None)]);
    let indented = "    \\[\n    a\n    =\n    b\n    \\]\n";
    assert_eq!(display(indented), vec![("\\[\na\n=\nb\n\\]".to_owned(), None)]);
    // Empty, unclosed, 4-space-indented mid-paragraph, or unclosed before a fence are not display math.
    assert_eq!(display("intro\n\\[\na\n=\nb\n\\]\n"), vec![("a\n=\nb".to_owned(), Some("math".to_owned()))]);
    assert!(display("intro\n    \\[\n    a\n    =\n    b\n    \\]\n").is_empty());
    assert!(display("\\[\n\\]\n").is_empty());
    assert!(display("$$\n$$\n").is_empty());
    assert!(display("\\[\na\n=\nb\n").is_empty());
    assert_eq!(display("$$\noops\n```\n$$\n```\n"), vec![("$$".to_owned(), None)]);
    // Single-line display math followed by `===` remains a heading with inline math.
    let (blocks, ..) = parse_doc("$$x^2$$\n===\n", true);
    assert!(matches!(&blocks[..], [Block::Heading(1, _)]), "{blocks:?}");
}

#[test]
fn streaming_display_math_with_equals_resolves_when_closer_arrives() {
    let prefix = "before\n\n";
    for step in [
        format!("{prefix}\\[\na\n"),
        format!("{prefix}\\[\na\n=\n"),
        format!("{prefix}\\[\na\n=\nb\n"),
    ] {
        let _ = crate::markdown::cache::stream_cached(&step);
    }
    let done = format!("{prefix}\\[\na\n=\nb\n\\]\n");
    let (blocks, sources, ..) = crate::markdown::cache::stream_cached(&done);
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert_eq!(blocks[1], Block::Code("a\n=\nb".into()));
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].lang.as_deref(), Some("math"));
}

#[test]
fn repeated_unclosed_display_math_with_equals_scans_linearly() {
    let hostile = "\\[\n=\n".repeat(50_000);
    let t = rune::time::now();
    assert!(display(&hostile).is_empty());
    assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
}

#[test]
fn single_line_trailing_double_dollars_without_opener_stay_prose() {
    // Regression test for #3508: a single-line paragraph ending in `$$` without an opening `$$`
    // previously passed `display_at`, misclassifying ASCII prose and panicking on multibyte UTF-8
    // at `t.start + 2`.
    for src in [
        "你好$$",
        "公式：$$",
        "—$$",
        "€$$",
        "🎉$$",
        "a🎉$$",
        "hello$$",
        "abc$$",
        "  你好$$  ",
    ] {
        assert!(display(src).is_empty(), "{src:?}: {:?}", display(src));
        assert!(maths(src).is_empty(), "{src:?}: {:?}", maths(src));
        assert_eq!(para(src).text, src.trim(), "{src:?}");
    }
    // Escaped opening dollar stays literal text, not display math.
    assert!(display(r"\$x$$").is_empty());
    assert_eq!(para(r"\$x$$").text, "$x$$");
    // Same inside containers (quotes and list items).
    assert!(display("> 你好$$\n").is_empty());
    assert!(display("- 你好$$\n").is_empty());
    // Valid single-line display math (ASCII and multibyte UTF-8) still works.
    assert_eq!(display("$$x^2$$"), vec![("x^2".to_owned(), Some("math".to_owned()))]);
    assert_eq!(display("$$φ + ∫$$"), vec![("φ + ∫".to_owned(), Some("math".to_owned()))]);
    assert_eq!(display("  $$x^2$$  "), vec![("x^2".to_owned(), Some("math".to_owned()))]);
    assert_eq!(display("> $$x^2$$\n"), vec![("x^2".to_owned(), Some("math".to_owned()))]);
    // Delimiter helpers respect `end` bounds and verify their own opening delimiter.
    assert_eq!(display_at("你好$$".as_bytes(), 0, "你好$$".len()), None);
    assert_eq!(display_at(b"$$x$$", 0, 4), None);
    assert_eq!(display_at(b"$$x$$", 0, 2), None);
    assert_eq!(paren_at(b"\\(a\\)", 0, 4), Err(4));
    assert_eq!(inline_at(b"$a$", 0, 2, false), None);
    assert_eq!(inline_at(b"$a$", 0, 2, true), None);
}

#[test]
fn streaming_unicode_prefixes_around_display_math_never_panic() {
    for full in [
        "公式：$$x^2 + y^2$$",
        "你好$$\nφ_2(x)\n=\n∫ ∂P/∂y\n$$\n",
        "$$φ + ∫$$\n",
        "> 中文：$$a + b$$\n",
    ] {
        for (i, _) in full.char_indices().skip(1) {
            let prefix = &full[..i];
            let _ = parse_doc(prefix, true);
            let _ = crate::markdown::stream::parse_streaming(prefix, true);
            let _ = crate::markdown::cache::stream_cached(prefix);
        }
        let _ = crate::markdown::stream::parse_streaming(full, true);
        let _ = crate::markdown::cache::stream_cached(full);
    }
    assert_eq!(
        display("公式：$$x^2 + y^2$$"),
        Vec::<(String, Option<String>)>::new()
    );
    assert_eq!(maths("公式：$$x^2 + y^2$$"), ["$$x^2 + y^2$$"]);
    assert_eq!(para("公式：$$x^2 + y^2$$").text, "公式：$$x^2 + y^2$$");
}

#[test]
fn inline_dollar_math_before_cjk_text_and_punctuation() {
    // Settled paragraphs: Chinese text, full-width punctuation, and other non-ASCII neighbors.
    for (src, expected) in [
        ("若$x$成立", vec!["$x$"]),
        ("令 $x^2$，再求导", vec!["$x^2$"]),
        ("结果为 $x^2$。", vec!["$x^2$"]),
        ("因此$x^2$是正数", vec!["$x^2$"]),
        ("若 $x$ 成立", vec!["$x$"]),
        ("若$x$和$y$满足$x^2+y^2=1$，则成立。", vec!["$x$", "$y$", "$x^2+y^2=1$"]),
        ("（$x$）与「$y$」—$z$—说明", vec!["$x$", "$y$", "$z$"]),
        ("値は$a+b$です", vec!["$a+b$"]),
    ] {
        assert_eq!(maths(src), expected, "{src:?}");
        assert_eq!(para(src).text, src, "{src:?}");
        assert!(display(src).is_empty(), "{src:?}");
    }

    // Also inside headings, lists, quotes, tables, emphasis, and links.
    assert_eq!(maths("# 若$x$成立"), ["$x$"]);
    assert_eq!(maths("- 令 $x^2$，再求导\n"), ["$x^2$"]);
    assert_eq!(maths("> 结果为 $x^2$。\n"), ["$x^2$"]);
    assert_eq!(maths("| 若$x$成立 |\n|---|\n| $x^2$。 |\n"), ["$x$", "$x^2$"]);
    assert_eq!(maths("**若$x$成立**"), ["$x$"]);
    assert_eq!(maths("[若$x$成立](https://example.com)"), ["$x$"]);

    // Preserves exact source byte positions in SpanMap.
    for (src, needle) in [
        ("若$x$成立", "$x$"),
        ("令 $x^2$，再求导", "$x^2$"),
        ("结果为 $x^2$。", "$x^2$"),
    ] {
        let (blocks, _, _, _, _, maps) = parse_doc(src, true);
        let Block::Para(inl) = &blocks[0] else { panic!("{blocks:?}") };
        let BlockMap::Inline(map) = &maps[0] else { panic!("{maps:?}") };
        let start = src.find(needle).unwrap();
        let end = start + needle.len();
        assert_eq!(inl.text, src);
        assert!(inl.spans.contains(&(start as u32, end as u32, Style::Math)), "{src:?}: {:?}", inl.spans);
        assert!(
            map.0.iter().any(|e| { let (s, o) = (e.src(), e.out()); s.start <= start && end <= s.end && o.start <= start && end <= o.end }),
            "{src:?}: {map:?}",
        );
    }

    // Existing ASCII boundary, price, shell-variable, escaping, whitespace, code-span, and unclosed rules stay intact.
    for literal in [
        "$x$y",
        "$x$1",
        "$x$_",
        "$x$A",
        "若$x$y",
        "a$x$成立",
        "1$x$。",
        "价格从$5到$10元",
        "花费 $5 和 $6。",
        r"若\$x$成立",
        r"若$x\$成立",
        "若$ x$成立",
        "若$x $成立",
        "若`$x$`成立",
        "若$x成立",
    ] {
        assert!(maths(literal).is_empty(), "{literal:?}: {:?}", maths(literal));
    }

    // `inline_at` respects `end` on its right boundary check too.
    assert_eq!(inline_at(b"$x$y", 0, 3, false), Some(3));
    assert_eq!(inline_at(b"$x$y", 0, 4, false), None);
    assert_eq!(inline_at(b"$x$y", 0, 4, true), Some(3));
    assert_eq!(inline_at(b"$x$1", 0, 3, true), Some(3));
    assert_eq!(inline_at(b"$x$1", 0, 4, true), None);
}

#[test]
fn streaming_inline_dollar_math_before_cjk_stays_recognized() {
    for (full, needle) in [
        ("若$x$成立", "$x$"),
        ("令 $x^2$，再求导", "$x^2$"),
        ("结果为 $x^2$。", "$x^2$"),
        ("因此$x^2$是正数", "$x^2$"),
        ("前文\n\n若$x$成立", "$x$"),
    ] {
        let close_end = full.find(needle).unwrap() + needle.len();
        for (i, _) in full.char_indices().skip(1).chain(std::iter::once((full.len(), '\0'))) {
            let prefix = &full[..i];
            let expected: Vec<String> = if i >= close_end { vec![needle.to_owned()] } else { Vec::new() };
            assert_eq!(streamed(prefix), expected, "parse_streaming({prefix:?})");
            let cached_blocks = crate::markdown::cache::stream_cached(prefix).0;
            assert_eq!(maths_in(&cached_blocks), expected, "stream_cached({prefix:?})");
        }
    }
}

fn maths_with(src: &str, dialect: Dialect) -> Vec<String> {
    maths_in(&parse_with(src, dialect))
}

#[test]
fn math_allow_suffix_is_opt_in_and_follows_pandoc_closing_rule() {
    let opt_in = Dialect::new().math_allow_suffix(true);
    let default = Dialect::default();

    // Default keeps OpenCode-compatible closing rule: ASCII word suffix stays plain text.
    for src in [
        "Implement a $(2+1)$D UPPE solver.",
        "$(2+1)$D",
        "$n$th order",
        "$x$s",
        "$x$y",
        "$x$_",
        "$HOME/$USER",
        "$PATH:$HOME",
    ] {
        assert!(maths(src).is_empty(), "default parse({src:?}): {:?}", maths(src));
        assert!(maths_with(src, default).is_empty(), "default parse_with({src:?})");
    }

    // Opt-in allows non-digit ASCII suffixes immediately after closing `$` with no inserted space.
    for (src, expected) in [
        ("Implement a $(2+1)$D UPPE solver.", vec!["$(2+1)$"]),
        ("$(2+1)$D", vec!["$(2+1)$"]),
        ("The $n$th term and $x$s in $(3+1)$D.", vec!["$n$", "$x$", "$(3+1)$"]),
        ("$k$th-order and $x$_0", vec!["$k$", "$x$"]),
    ] {
        let bs = parse_with(src, opt_in);
        assert_eq!(maths_in(&bs), expected, "opt-in {src:?}");
        let [Block::Para(inl)] = bs.as_slice() else { panic!("{bs:?}") };
        assert_eq!(inl.text, src, "suffix stays immediately adjacent with no space: {src:?}");
    }

    // Exact SpanMap byte positions for `Implement a $(2+1)$D UPPE solver.`
    let repro = "Implement a $(2+1)$D UPPE solver.";
    let (blocks, _, _, _, _, maps) = parse_doc_with(repro, opt_in);
    let Block::Para(inl) = &blocks[0] else { panic!("{blocks:?}") };
    let BlockMap::Inline(map) = &maps[0] else { panic!("{maps:?}") };
    let start = repro.find("$(2+1)$").unwrap();
    let end = start + "$(2+1)$".len();
    assert_eq!(inl.text, repro);
    assert_eq!(inl.spans, vec![(start as u32, end as u32, Style::Math)]);
    assert_eq!(&inl.text[end..end + 1], "D");
    assert!(
        map.0.iter().any(|e| { let (s, o) = (e.src(), e.out()); s.start <= start && end <= s.end && o.start <= start && end <= o.end }),
        "SpanMap covers math span: {map:?}",
    );

    // Works across headings, lists, block quotes, tables, pending tables, emphasis, and links.
    assert_eq!(maths_with("# $(2+1)$D solver", opt_in), ["$(2+1)$"]);
    assert_eq!(maths_with("- $n$th item\n", opt_in), ["$n$"]);
    assert_eq!(maths_with("> $(2+1)$D\n", opt_in), ["$(2+1)$"]);
    assert_eq!(maths_with("| a | b |\n|---|---|\n| $(2+1)$D | $n$th |\n", opt_in), ["$(2+1)$", "$n$"]);
    assert_eq!(maths_with("| $(2+1)$D | $n$th |", opt_in), ["$(2+1)$", "$n$"]);
    assert_eq!(maths_with("**$(2+1)$D** and *$n$th*", opt_in), ["$(2+1)$", "$n$"]);
    assert_eq!(maths_with("[$(2+1)$D](https://example.com)", opt_in), ["$(2+1)$"]);

    // Currency, trailing digits, opening-delimiter, escaping, whitespace, code-span, and unclosed rules stay literal.
    for literal in [
        "$0.60",
        "$5",
        "$10",
        "$5 and $6",
        "costs $5 and $10.",
        "$10 to $20",
        "$5.00/$6.00",
        "$5$10",
        "$x$0",
        "$x$1",
        "a$x$ b",
        "a$(2+1)$D",
        "1$(2+1)$D",
        r"\$(2+1)$D",
        r"$(2+1)\$D",
        "$ (2+1)$D",
        "$(2+1) $D",
        "`$(2+1)$D`",
        "$(2+1)D",
        "$$",
        "$$$x$$$",
    ] {
        assert!(maths_with(literal, opt_in).is_empty(), "opt-in literal {literal:?}: {:?}", maths_with(literal, opt_in));
    }
    assert_eq!(maths_with("costs $5 and $10 for $(2+1)$D", opt_in), ["$(2+1)$"]);
}

#[test]
fn streaming_math_allow_suffix_stays_math_as_suffix_arrives() {
    let opt_in = Dialect::new().math_allow_suffix(true);
    let default = Dialect::default();
    for (full, needle) in [
        ("Implement a $(2+1)$D UPPE solver.", "$(2+1)$"),
        ("Before\n\nImplement a $(2+1)$D UPPE solver.", "$(2+1)$"),
        ("The $n$th order term.", "$n$"),
        ("**$(2+1)$D solver**", "$(2+1)$"),
    ] {
        let close_end = full.find(needle).unwrap() + needle.len();
        for (i, _) in full.char_indices().skip(1).chain(std::iter::once((full.len(), '\0'))) {
            let prefix = &full[..i];
            let expected: Vec<String> = if i >= close_end { vec![needle.to_owned()] } else { Vec::new() };
            let (raw_blocks, ..) = crate::markdown::stream::parse_streaming_with(prefix, opt_in);
            assert_eq!(maths_in(&raw_blocks), expected, "parse_streaming_with(opt_in, {prefix:?})");
            let (cached_blocks, ..) = crate::markdown::cache::stream_cached_with_meta(prefix, opt_in).0;
            assert_eq!(maths_in(&cached_blocks), expected, "stream_cached_with_meta(opt_in, {prefix:?})");
        }
    }

    // Default mode reverts `$(2+1)$` to plain text once `D` arrives.
    let before_suffix = "Implement a $(2+1)$";
    let with_suffix = "Implement a $(2+1)$D";
    assert_eq!(maths_in(&crate::markdown::stream::parse_streaming_with(before_suffix, default).0), ["$(2+1)$"]);
    assert!(maths_in(&crate::markdown::stream::parse_streaming_with(with_suffix, default).0).is_empty());
}

#[test]
fn math_allow_suffix_cache_keys_and_dialect_search_stay_isolated() {
    let src = "Unique cache suffix $(2+1)$D and $n$th.";
    let default = Dialect::default();
    let opt_in = Dialect::new().math_allow_suffix(true);

    // Document cache keeps default and opt-in parses distinct for the exact same source string.
    let off_blocks = parse_cached_with(src, default);
    let on_blocks = parse_cached_with(src, opt_in);
    assert!(maths_in(&off_blocks).is_empty(), "default cached parse must not gain math");
    assert_eq!(maths_in(&on_blocks), ["$(2+1)$", "$n$"], "opt-in cached parse must find math");
    // Re-reading default after opt-in still returns the default parse (no cache poisoning).
    assert!(maths_in(&parse_cached_with(src, default)).is_empty());
    CACHE.with_borrow(|c| {
        assert!(c.peek(src, default).is_some(), "default entry cached");
        assert!(c.peek(src, opt_in).is_some(), "opt-in entry cached");
    });

    // Stream cache keeps default and opt-in parses distinct too.
    let stream_src = "Unique stream suffix\n\nImplement a $(2+1)$D solver.";
    let s_off = crate::markdown::cache::stream_cached_with_meta(stream_src, default).0.0;
    let s_on = crate::markdown::cache::stream_cached_with_meta(stream_src, opt_in).0.0;
    assert!(maths_in(&s_off).is_empty());
    assert_eq!(maths_in(&s_on), ["$(2+1)$"]);
    assert!(maths_in(&crate::markdown::cache::stream_cached_with_meta(stream_src, default).0.0).is_empty());
    STREAMS.with_borrow(|c| {
        assert!(c.peek(stream_src, default).is_some());
        assert!(c.peek(stream_src, opt_in).is_some());
    });

    // find_with and Rendered::new_with share CACHE with parse_cached_with(src, opt_in).
    let p0 = PARSES.get();
    let found = find_with(src, "UPPE", Case::Sensitive, opt_in);
    assert!(found.is_empty());
    let d_at = src.find('D').unwrap();
    assert_eq!(find_with(src, "D", Case::Sensitive, opt_in), vec![vec![d_at..d_at + 1]]);
    let rendered = Rendered::new_with(src, opt_in);
    assert_eq!(rendered.texts().collect::<Vec<_>>(), [src]);
    assert_eq!(PARSES.get(), p0, "find_with and Rendered::new_with reuse opt-in CACHE entry");

    // Toggling math_allow_suffix on a live streaming Runtime forces a full re-parse instead of
    // extending the other dialect's cached prefix.
    struct Live { src: String, allow: bool }
    let mut rt = rune::Runtime::new(
        Live { src: "Settled $(2+1)$D block.\n\nTail ".into(), allow: false },
        |s: &Live, _: &mut rune::Cx<Live>| {
            col().w(480.0).child(
                Markdown::new(&s.src)
                    .streaming(true)
                    .math_allow_suffix(s.allow)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let p_before = PARSES.get();
    rt.update(|s, tx| {
        tx.instant();
        s.allow = true;
        s.src.push_str("more");
    });
    rt.frame(1.0 / 60.0);
    let p_after = PARSES.get();
    assert_eq!((p_after.0 - p_before.0, p_after.1 - p_before.1), (1, 0), "toggling math_allow_suffix forces full parse");
    let final_src = "Settled $(2+1)$D block.\n\nTail more";
    STREAMS.with_borrow(|c| {
        let entry = c.peek(final_src, opt_in).expect("opt-in stream entry cached");
        assert_eq!(maths_in(&entry.doc.0), ["$(2+1)$"]);
    });
}

#[test]
fn single_line_bracket_display_math_block_and_inline() {
    let math = |t: &str| vec![(t.to_owned(), Some("math".to_owned()))];

    // Standalone single-line `\[…\]` paragraphs (including spaces, quotes, loose lists, UTF-8, TeX `\\`).
    assert_eq!(display(r"\[E = mc^2\]"), math("E = mc^2"));
    assert_eq!(display("\\[E = mc^2\\]\n"), math("E = mc^2"));
    assert_eq!(display("  \\[E = mc^2\\]  \n"), math("E = mc^2"));
    assert_eq!(display(r"\[ E = mc^2 \]"), math(" E = mc^2 "));
    assert_eq!(display(r"\[φ + ∫\]"), math("φ + ∫"));
    assert_eq!(display(r"\[a \\ b\]"), math(r"a \\ b"));
    assert_eq!(display(r"\[[0, 1]\]"), math("[0, 1]"));
    assert_eq!(display("> \\[E = mc^2\\]\n"), math("E = mc^2"));
    assert_eq!(display("- intro\n\n  \\[E = mc^2\\]\n"), math("E = mc^2"));
    assert_eq!(display("before\n\n\\[E = mc^2\\]\n\nafter"), math("E = mc^2"));
    // No duplicate inline span when claimed as a standalone display block.
    assert!(maths(r"\[E = mc^2\]").is_empty());

    // Inline `\[…\]` mid-line, at start of paragraph, adjacent, and inside containers.
    assert_eq!(maths(r"Einstein wrote \[E = mc^2\] here."), [r"\[E = mc^2\]"]);
    assert_eq!(para(r"Einstein wrote \[E = mc^2\] here.").text, r"Einstein wrote \[E = mc^2\] here.");
    assert_eq!(maths(r"\[E = mc^2\] is famous."), [r"\[E = mc^2\]"]);
    assert_eq!(para(r"\[E = mc^2\] is famous.").text, r"\[E = mc^2\] is famous.");
    assert_eq!(maths(r"\[a\] and \[b\]"), [r"\[a\]", r"\[b\]"]);
    assert_eq!(maths(r"\[a\]\[b\]"), [r"\[a\]", r"\[b\]"]);
    assert_eq!(maths("- \\[E = mc^2\\]\n"), [r"\[E = mc^2\]"]);
    assert_eq!(maths("# \\[E = mc^2\\]"), [r"\[E = mc^2\]"]);
    assert_eq!(maths("| a |\n|---|\n| \\[E = mc^2\\] |\n"), [r"\[E = mc^2\]"]);
    assert_eq!(maths(r"**\[E = mc^2\]**"), [r"\[E = mc^2\]"]);
    assert_eq!(maths(r"[\[E = mc^2\]](https://example.com)"), [r"\[E = mc^2\]"]);
    assert_eq!(maths("foo\n\\[E = mc^2\\]"), [r"\[E = mc^2\]"]);
    assert_eq!(maths("\\[E = mc^2\\]\nNext"), [r"\[E = mc^2\]"]);
    assert_eq!(maths(r"\\\[E = mc^2\]"), [r"\[E = mc^2\]"]);
    assert_eq!(maths(r"\\\[E = mc^2\] text"), [r"\[E = mc^2\]"]);
    assert_eq!(maths(r"**bold**\\\[E = mc^2\]"), [r"\[E = mc^2\]"]);
    assert_eq!(maths(r"\( \[E = mc^2\]"), [r"\[E = mc^2\]"]);
    assert_eq!(maths(r"\[ \(a+b\)"), [r"\(a+b\)"]);

    // Escaped brackets, links, code spans, empty/unclosed/multiline-opener-with-text stay literal.
    for literal in [
        r"\[escaped bracket",
        r"\[not a link](https://example.com)",
        r"[click](https://example.com)",
        r"[foo\]](https://example.com)",
        r"\\[E = mc^2\]",
        r"\\[E = mc^2\] text",
        r"**bold**\\[E = mc^2\]",
        r"\[a \\]",
        r"\[\]",
        r"\[   \]",
        "你好\\]",
        "`\\[E = mc^2\\]`",
        "\\[a `b\\]`",
        "\\[a\nb\\]",
        "\\[a\\\nb\\]",
    ] {
        assert!(display(literal).is_empty(), "display({literal:?}): {:?}", display(literal));
        assert!(maths(literal).is_empty(), "maths({literal:?}): {:?}", maths(literal));
    }
    assert_eq!(para(r"\[not a link](https://example.com)").text, "[not a link](https://example.com)");
    let p_link = para("See [docs](https://example.com) for \\[E = mc^2\\]");
    assert_eq!(maths("See [docs](https://example.com) for \\[E = mc^2\\]"), [r"\[E = mc^2\]"]);
    assert_eq!(p_link.text, r"See docs for \[E = mc^2\]");
    assert!(p_link.links.iter().any(|(_, _, url)| url == "https://example.com"), "{:?}", p_link.links);

    // Multi-line `\[\n...\n\]` display blocks remain intact.
    assert_eq!(display("\\[\nE = mc^2\n\\]\n"), math("E = mc^2"));

    // Streaming prefixes (including multibyte UTF-8) never panic and settle cleanly.
    for full in ["\\[E = mc^2\\]", "公式：\\[x^2 + y^2\\]", "before\n\n\\[E = mc^2\\]"] {
        for (i, _) in full.char_indices().skip(1) {
            let prefix = &full[..i];
            let _ = parse_doc(prefix, true);
            let _ = crate::markdown::stream::parse_streaming(prefix, true);
            let _ = crate::markdown::cache::stream_cached(prefix);
        }
    }

    // Linear scan on repeated unclosed `\[` and bounds-checked `bracket_at`.
    let brackets = "\\[ ".repeat((1 << 18) / 3);
    let t = rune::time::now();
    assert!(maths(&brackets).is_empty());
    assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
    assert_eq!(bracket_at(b"\\[a\\]", 0, 4), Err(4));
    assert_eq!(bracket_at("你好\\]".as_bytes(), 0, "你好\\]".len()), Ok(None));
    assert_eq!(bracket_at(b"\\[a\\\nb\\]", 0, 8), Err(4));
    assert_eq!(bracket_at(b"\\\\[a\\]", 1, 6), Ok(None));
}

#[test]
fn inline_math_is_opaque_to_emphasis_strong_and_strikethrough() {
    for (src, expected) in [
        ("$a^*$ and $b^*$", vec!["$a^*$", "$b^*$"]),
        ("$a^{**}$ and $b^{**}$", vec!["$a^{**}$", "$b^{**}$"]),
        (r"$\dot{x}_i$ and $u_{nj}$", vec![r"$\dot{x}_i$", "$u_{nj}$"]),
        (r"see \(a^*\) and \(b^*\)", vec![r"\(a^*\)", r"\(b^*\)"]),
        ("$$a^*$$ and $$b^*$$", vec!["$$a^*$$", "$$b^*$$"]),
        ("$a^*$ and $b^*$ and $c^*$", vec!["$a^*$", "$b^*$", "$c^*$"]),
        ("$a~~b$ and $c~~d$", vec!["$a~~b$", "$c~~d$"]),
    ] {
        assert_eq!(maths(src), expected, "{src:?}");
        let p = para(src);
        assert_eq!(p.text, src, "{src:?}");
        assert!(
            !p.spans.iter().any(|&(_, _, st)| matches!(st, Style::Em | Style::Strong | Style::Strike)),
            "{src:?}: {:?}",
            p.spans
        );
    }

    // Surrounding emphasis and strikethrough stay intact when TeX delimiters sit inside math.
    let wrapped = para("*$a^*$*");
    assert_eq!(maths("*$a^*$*"), ["$a^*$"]);
    assert_eq!(wrapped.text, "$a^*$");
    assert!(wrapped.spans.iter().any(|&(_, _, st)| st == Style::Em), "{:?}", wrapped.spans);

    let wrapped_pair = para("*$a^*$ and $b^*$*");
    assert_eq!(maths("*$a^*$ and $b^*$*"), ["$a^*$", "$b^*$"]);
    assert_eq!(wrapped_pair.text, "$a^*$ and $b^*$");
    assert!(
        wrapped_pair.spans.iter().any(|&(a, b, st)| st == Style::Em && a == 0 && b as usize == wrapped_pair.text.len()),
        "{:?}",
        wrapped_pair.spans
    );

    let struck = para("~~$a~b$~~");
    assert_eq!(maths("~~$a~b$~~"), ["$a~b$"]);
    assert_eq!(struck.text, "$a~b$");
    assert!(struck.spans.iter().any(|&(_, _, st)| st == Style::Strike), "{:?}", struck.spans);

    // Masking all kept spans when triggered prevents a third span from stealing later emphasis.
    let third = para("$a^*$ and $b^*$ and $c^*$ *d*");
    assert_eq!(maths("$a^*$ and $b^*$ and $c^*$ *d*"), ["$a^*$", "$b^*$", "$c^*$"]);
    assert_eq!(third.text, "$a^*$ and $b^*$ and $c^*$ d");
    assert!(
        third.spans.iter().any(|&(a, b, st)| st == Style::Em && &third.text[a as usize..b as usize] == "d"),
        "{:?}",
        third.spans
    );

    // Multi-byte UTF-8 inside masked math preserves exact source text and SpanMap byte offsets.
    let utf8 = "$α^*$ and $β^*$";
    assert_eq!(maths(utf8), ["$α^*$", "$β^*$"]);
    let p_utf8 = para(utf8);
    assert_eq!(p_utf8.text, utf8);
    assert!(!p_utf8.spans.iter().any(|&(_, _, st)| st == Style::Em));
    let (_, _, _, _, _, maps) = parse_doc(utf8, true);
    let BlockMap::Inline(m) = &maps[0] else { panic!("{maps:?}") };
    let second = utf8.find("$β").unwrap();
    assert!(m.0.iter().any(|e| e.src().contains(&second) && e.out().contains(&second)), "{m:?}");

    // Link/image destinations and titles stay verbatim (not scanned or masked), while link labels
    // containing math still render as math.
    let link_src = "[go](https://example.org/$a^*$) and $b^*$ and $c^*$";
    assert_eq!(maths(link_src), ["$b^*$", "$c^*$"]);
    let link_p = para(link_src);
    assert_eq!(link_p.text, "go and $b^*$ and $c^*$");
    assert!(link_p.links.iter().any(|(_, _, url)| url == "https://example.org/$a^*$"), "{:?}", link_p.links);

    let labeled_src = "[label $a^*$](https://example.org/$b^*$) and $c^*$ and $d^*$";
    assert_eq!(maths(labeled_src), ["$a^*$", "$c^*$", "$d^*$"]);
    let labeled_p = para(labeled_src);
    assert_eq!(labeled_p.text, "label $a^*$ and $c^*$ and $d^*$");
    assert!(labeled_p.links.iter().any(|(_, _, url)| url == "https://example.org/$b^*$"), "{:?}", labeled_p.links);

    let img_src = "![alt](https://example.org/$a^*$ \"$b^*$\")\n\n$c^*$ and $d^*$";
    assert_eq!(maths(img_src), ["$c^*$", "$d^*$"]);
    let img_blocks = parse(img_src);
    assert!(
        img_blocks.iter().any(|b| matches!(
            b,
            Block::Image { src, alt, title }
                if src == "https://example.org/$a^*$" && alt == "alt" && title == "$b^*$"
        )),
        "{img_blocks:?}"
    );

    let img_x_blocks = parse("![alt](https://example.org/$x$)\n\n$a^*$ and $b^*$");
    assert!(
        img_x_blocks.iter().any(|b| matches!(
            b,
            Block::Image { src, alt, .. } if src == "https://example.org/$x$" && alt == "alt"
        )),
        "{img_x_blocks:?}"
    );

    // Masking only `*`, `_`, `~` preserves `$` so `<$x$>` and `<$a^*$>` never become raw HTML tags.
    for (src, expected) in [
        ("see <$x$> and $a^*$ and $b^*$", vec!["$x$", "$a^*$", "$b^*$"]),
        ("see <$a^*$> and $b^*$", vec!["$a^*$", "$b^*$"]),
    ] {
        assert_eq!(maths(src), expected, "{src:?}");
        assert_eq!(para(src).text, src, "{src:?}");
    }

    // NUL bytes replaced with U+FFFD by `rune-markdown` must not bypass `Math::claim` and leak masks.
    let nul_src = "hi\0$a^*$ and $b^*$";
    assert_eq!(maths(nul_src), ["$a^*$", "$b^*$"]);
    let nul_p = para(nul_src);
    assert_eq!(nul_p.text, "hi\u{FFFD}$a^*$ and $b^*$");
    assert!(!nul_p.spans.iter().any(|&(_, _, st)| st == Style::Em), "{:?}", nul_p.spans);

    // Normal emphasis outside math remains unaffected.
    let normal = para("$a$ *b* $c$");
    assert_eq!(maths("$a$ *b* $c$"), ["$a$", "$c$"]);
    assert_eq!(normal.text, "$a$ b $c$");
    assert!(
        normal.spans.iter().any(|&(a, b, st)| st == Style::Em && &normal.text[a as usize..b as usize] == "b"),
        "{:?}",
        normal.spans
    );
}

#[test]
fn leading_inline_paren_math_in_blocks_and_escape_parity() {
    for src in [
        r"see \(x\)", r"\(x\)", r"\(x\) starts", "# \\(x\\)\n", "- \\(x\\)\n", "- [ ] \\(x\\)\n",
        "- intro\n\n  \\(x\\)\n", "> \\(x\\)\n", r"**\(x\)**", r"[\(x\)](https://example.com)",
        r"\\\(x\)", r"\\\(x\) starts", r"**bold**\\\(x\)",
    ] {
        assert_eq!(maths(src), [r"\(x\)"], "{src:?}");
        assert!(display(src).is_empty(), "display({src:?}): {:?}", display(src));
    }
    assert_eq!(maths("| \\(a\\) | b |\n|---|---|\n| \\(x\\) | \\(y\\) |\n"), [r"\(a\)", r"\(x\)", r"\(y\)"]);
    assert_eq!(maths("| \\(x\\) | \\(y\\) |"), [r"\(x\)", r"\(y\)"]);
    assert_eq!(maths(r"\(a^*\) and \(b^*\)"), [r"\(a^*\)", r"\(b^*\)"]);
    assert_eq!(maths(r"\( \) and \(b\)"), [r"\(b\)"]);
    let p = para(r"\(x\) starts");
    assert_eq!((p.text.as_str(), &p.spans[..]), (r"\(x\) starts", &[(0, 5, Style::Math)][..]));
    assert_eq!(streamed(r"\(x\) starts"), [r"\(x\)"]);
    assert_eq!(maths_in(&crate::markdown::cache::stream_cached(r"\(x\) starts").0), [r"\(x\)"]);
    for literal in [r"\\(x\)", r"\\(x\) starts", r"\\\\(x\)", r"**bold**\\(x\)", r"\(x", r"\(\)", r"\(   \)"] {
        assert!(maths(literal).is_empty(), "literal {literal:?}: {:?}", maths(literal));
    }
    assert_eq!(para(r"\\(x\)").text, r"\(x)");
}
