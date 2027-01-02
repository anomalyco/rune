use super::*;
use std::cell::Cell;

fn cached(lang: Option<&str>, code: &str) -> Rc<[Highlight]> {
    Highlighter::builtin().highlight(lang, code)
}

#[cfg(feature = "syntax")]
fn uncached(lang: Option<&str>, code: &str) -> Vec<Highlight> {
    builtin_rc(lang, &code[..coloured_len(code)]).to_vec()
}

#[test]
fn the_cache_is_keyed_by_highlighter_language_and_source() {
    let a = cached(Some("js"), "let x = 1");
    assert!(Rc::ptr_eq(&a, &cached(Some("js"), "let x = 1")));
    assert!(!Rc::ptr_eq(&a, &cached(Some("sql"), "let x = 1")));
    assert!(!Rc::ptr_eq(&a, &cached(Some("js"), "let x = 2")));
    let mine = Highlighter::new(|_, code| vec![(0..code.len(), Paint::Kind(Syntax::Comment))]);
    assert!(!Rc::ptr_eq(&a, &mine.highlight(Some("js"), "let x = 1")));
}

#[test]
fn an_app_highlighter_runs_once_per_language_and_code() {
    thread_local!(static RUNS: Cell<usize> = const { Cell::new(0) });
    let make = || {
        Highlighter::new(|lang: Option<&str>, code: &str| {
            RUNS.set(RUNS.get() + 1);
            vec![(0..code.len().min(3), Paint::Color(if lang == Some("x") { Color::WHITE } else { Color::BLACK }))]
        })
    };
    for _ in 0..3 {
        // A fresh closure each time, as a view rebuilt every frame makes.
        make().highlight(Some("x"), "abcdef");
    }
    assert_eq!(RUNS.get(), 1);
    make().highlight(None, "abcdef");
    make().highlight(Some("x"), "abcdeg");
    assert_eq!(RUNS.get(), 3);
    make().key("dark").highlight(Some("x"), "abcdef");
    assert_eq!(RUNS.get(), 4, "a keyed highlighter has its own entries");
    let delegating = Highlighter::new(|lang, code| Highlighter::builtin().highlight(lang, code).to_vec());
    assert_eq!(delegating.highlight(Some("rust"), "let x = 1"), cached(Some("rust"), "let x = 1"));
}

#[test]
fn an_app_highlighters_ranges_are_tidied() {
    let h = Highlighter::new(|_, _| {
        let k = |s: Syntax| Paint::Kind(s);
        vec![
            (6..9, k(Syntax::Number)),
            (0..3, k(Syntax::Keyword)),
            (2..5, k(Syntax::String)),
            (4..4, k(Syntax::Type)),
            (9..40, k(Syntax::Comment)),
            (11..12, k(Syntax::Comment)),
            (13..15, k(Syntax::Type)),
        ]
    });
    // "é" is bytes 10..12, so 11..12 starts inside it.
    let got: Vec<_> = h.highlight(None, "let x = 1 é ok").iter().map(|(r, _)| r.clone()).collect();
    assert_eq!(got, [0..3, 6..9, 13..15]);
}

#[cfg(feature = "syntax")]
#[test]
fn builtin_knows_its_languages_and_leaves_the_rest_plain() {
    for (name, code) in [
        ("rust", "x = 1"),
        ("TS", "x = 1"),
        ("tsx", "x = 1"),
        ("py", "x = 1"),
        ("Go", "x = 1"),
        ("json", "1"),
        ("swift", "x = 1"),
        ("bash", "x"),
        ("sql", "1"),
        ("html", "<a>"),
        ("css", "a{b:1}"),
        ("yml", "a: 1"),
        ("diff", "+a"),
        ("twig", "{% if x %}{{ x }}{% endif %}"),
        ("bsl", "Процедура Тест() КонецПроцедуры"),
        ("1c", "Процедура Тест() КонецПроцедуры"),
        ("blood", "pub fn greet(x: u32) -> Option<u32> { .Some(x) }"),
    ] {
        assert!(known(name), "{name}");
        assert!(!uncached(Some(name), code).is_empty(), "{name}");
    }
    for lang in ["capnp", "purs", "jison", "soy", "auto"] {
        assert!(known(lang), "{lang}");
        assert!(!uncached(Some(lang), "pub fn greet(x: u32) -> bool { true }").is_empty(), "{lang}");
    }
    for lang in [
        None, Some(""), Some("   "), Some("text"), Some("txt"), Some("plain"), Some("logs"),
        Some("raw"), Some("math"), Some("MATH"), Some("terminal"), Some("rst"), Some("RST"),
        Some("restructuredtext"), Some("asciidoc"), Some("adoc"), Some("imba"), Some("IMBA"),
        Some("marko"), Some("MARKO"),
    ] {
        if let Some(tag) = lang {
            assert!(!known(tag), "{tag:?}");
        }
        assert!(uncached(lang, "let x = 1").is_empty(), "{lang:?}");
    }
}

#[test]
fn spans_colour_and_offset() {
    let theme = SyntaxTheme::neutral(true).with(Syntax::Keyword, Color::WHITE);
    let spans = theme.spans(&[(0..3, Paint::Kind(Syntax::Keyword)), (4..5, Paint::Color(Color::BLACK))], 10);
    assert_eq!((spans[0].start, spans[0].end, spans[0].color), (10, 13, Some(Color::WHITE)));
    assert_eq!((spans[1].start, spans[1].end, spans[1].color), (14, 15, Some(Color::BLACK)));
    assert!(spans.iter().all(|s| s.weight.is_none() && !s.italic && !s.mono && s.size.is_none() && s.bg.is_none()));
}

#[test]
fn default_token_colours_are_distinct_in_both_themes() {
    for dark in [false, true] {
        let s = SyntaxTheme::neutral(dark).colors;
        for i in 0..s.len() {
            for j in 0..i {
                assert_ne!(s[i], s[j], "dark {dark}: tokens {i} and {j}");
            }
        }
    }
}

#[cfg(feature = "syntax")]
fn reference_builtin(lang: Option<&str>, code: &str) -> Vec<Highlight> {
    let Some(lang) = lang.map(Lang::from_name_or_auto).filter(|&l| l != Lang::PLAIN) else {
        return Vec::new();
    };
    let code = &code[..coloured_len(code)];
    let mut h = rune_highlights::Highlighter::new();
    let tokens = h.highlight(lang, code);
    let mut out: Vec<Highlight> = Vec::with_capacity(tokens.len());
    for (r, token) in tokens {
        let Some(k) = kind(token) else { continue };
        if let Some((last, Paint::Kind(prev))) = out.last_mut()
            && last.end == r.start
            && *prev == k
        {
            last.end = r.end;
            continue;
        }
        if out.len() == MAX_TOKENS {
            break;
        }
        out.push((r, Paint::Kind(k)));
    }
    out
}

#[cfg(feature = "syntax")]
const STREAM_SAMPLES: &[(&str, &str)] = &[
    (
        "rust",
        "/* a block\n   comment ✓ */\nfn main() {\n    let s = \"multi\nline 🎉 string\";\n    let r = r#\"raw\n\"#;\n    // done é\n    if a < b { f(x, [1, 2]) }\n}\n",
    ),
    (
        "typescript",
        "/**\n * @param {string} a 日本\n */\nconst t = `one ${ a ? `two ${ {b: 1}.b }` : '😀' }\nthree`;\nconst re = /a+\\/b/g;\nfunction f<T>(x: T): T { return x }\n",
    ),
    ("python", "def f(x):\n    \"\"\"Doc\n    🐍 spans\n    lines\"\"\"\n    return f\"{x!r:>{10}} ü\" + '''a\nb'''\n"),
    ("c", "#define M(a) \\\n    ((a) + 1)\n/* open\n * ∑ */ int main(void) { return M(2); }\n"),
    ("html", "<p class=\"a\">hé</p>\n<script>\nconst x = `a\n${1}`; /* c\n */\n</script>\n<style>\np { color: red; }\n</style>\n"),
    ("markdown", "# Title ✨\n\nSome *em* and `code`.\n\n```rust\nlet a = \"b\nc\";\n```\n\n> quote\n"),
    (
        "capnp",
        "/// Auto doc\n/* outer /* nested 🎉 */ end */\n@derive(Clone)\npub fn run<'a>(s: &'a str) -> Option<u32> {\n    handle { perform Io.log(\"hi\\n\"); Some(0xFF) }\n}\n",
    ),
    (
        "blood",
        "#!/usr/bin/env blood\n/// Blood doc 🎉\n@derive(Clone)\npub fn run(s: str) -> Option<u32> {\n    let r = r#\"raw\n$s\"#;\n    let b = \"\"\"\n      hi $s ${1 + 2} $$\n      \"\"\"\n    /* not comment */ .Some(0xFFu32)\n}\n",
    ),
];

#[cfg(feature = "syntax")]
#[test]
fn streaming_builtin_matches_one_shot_across_languages_and_boundaries() {
    for &(lang, src) in STREAM_SAMPLES {
        // Every UTF-8 char boundary.
        let ends: Vec<usize> = src.char_indices().map(|(i, _)| i).skip(1).chain([src.len()]).collect();
        for &end in &ends {
            let prefix = &src[..end];
            assert_eq!(uncached(Some(lang), prefix), reference_builtin(Some(lang), prefix), "{lang} char {end}");
        }

        // Line-by-line without trailing newline (as Markdown's streaming code fences pass it).
        let mut line_ends = Vec::new();
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_ends.push(i);
            }
        }
        for &end in &line_ends {
            let prefix = &src[..end];
            assert_eq!(uncached(Some(lang), prefix), reference_builtin(Some(lang), prefix), "{lang} line {end}");
            assert_eq!(&*cached(Some(lang), prefix), reference_builtin(Some(lang), prefix).as_slice(), "{lang} cached {end}");
        }
    }
}

#[cfg(feature = "syntax")]
#[test]
fn streaming_handles_edits_truncations_language_switches_and_interleaving() {
    let steps: &[(Option<&str>, &str)] = &[
        (Some("rust"), "let a = 1;\n"),
        (Some("rust"), "let a = 1;\nlet b = 2;\n"),
        (Some("rust"), "let a = 1;\nlet b = 2;\nlet c = \"open"),
        // Truncate unfinished tail only.
        (Some("rust"), "let a = 1;\nlet b = 2;\n"),
        // Interleave an unrelated whole block and a plain/unknown language.
        (Some("ts"), "const unrelated = /abc/g;\n"),
        (Some("text"), "let a = 1;\n"),
        (Some("brainfuck"), "+++"),
        (None, "let a = 1;\n"),
        (Some("rust"), ""),
        // Continue the original rust stream.
        (Some("rust"), "let a = 1;\nlet b = 2;\nlet c = 3;\n"),
        // Switch language on identical text.
        (Some("ts"), "let a = 1;\nlet b = 2;\nlet c = 3;\n"),
        // Edit in the middle of the rust stream.
        (Some("rust"), "let a = 9;\nlet b = 2;\nlet c = 3;\n"),
        // Truncate into settled lines.
        (Some("rust"), "let a = 9;\n"),
        (Some("rust"), "let a = 9;\nlet d = 4;\n"),
    ];
    for (i, &(lang, code)) in steps.iter().enumerate() {
        assert_eq!(uncached(lang, code), reference_builtin(lang, code), "step {i}: {lang:?} {code:?}");
        assert_eq!(&*cached(lang, code), reference_builtin(lang, code).as_slice(), "cached step {i}: {lang:?}");
    }
}

#[cfg(feature = "syntax")]
#[test]
fn streaming_past_max_source_and_max_tokens_matches_one_shot() {
    // 1. Source exceeding MAX_SOURCE (128 KiB): streamed across the cap.
    let line = "let x = 42; // comment\n";
    let mut over_src = String::new();
    let total_lines = (MAX_SOURCE / line.len()) + 20;
    for i in 0..total_lines {
        over_src.push_str(line);
        if i % 250 == 0 || i + 1 == total_lines || (over_src.len() >= MAX_SOURCE.saturating_sub(64) && over_src.len() <= MAX_SOURCE + 128) {
            assert_eq!(uncached(Some("rust"), &over_src), reference_builtin(Some("rust"), &over_src), "over_src line {i}");
        }
    }

    // 2. Source under MAX_SOURCE that exceeds MAX_TOKENS (32,768 highlights).
    // "a+b+c+d+e+f+g+h+\n" is 17 bytes and has 16 alternating Variable/Operator tokens.
    let dense = "a+b+c+d+e+f+g+h+\n";
    let mut over_tok = String::new();
    let dense_lines = (MAX_TOKENS / 16) + 20;
    assert!(dense_lines * dense.len() < MAX_SOURCE);
    for i in 0..dense_lines {
        over_tok.push_str(dense);
        let near_cap = i + 4 >= MAX_TOKENS / 16 && i <= MAX_TOKENS / 16 + 4;
        if i % 256 == 0 || near_cap || i + 1 == dense_lines {
            let got = uncached(Some("rust"), &over_tok);
            let want = reference_builtin(Some("rust"), &over_tok);
            assert_eq!(got, want, "over_tok line {i}");
        }
    }
    assert_eq!(uncached(Some("rust"), &over_tok).len(), MAX_TOKENS);
}

#[cfg(feature = "syntax")]
fn reset_lexers_and_count() {
    LEXERS.with_borrow_mut(|l| *l = Lexers::default());
    MAPPED_TOKENS.with(|c| c.set(0));
}

#[cfg(feature = "syntax")]
fn take_mapped_tokens() -> usize {
    MAPPED_TOKENS.with(|c| c.replace(0))
}

#[cfg(feature = "syntax")]
#[test]
fn streaming_5k_lines_maps_each_settled_token_once() {
    let line = "let x = f(a, 1) + 2;\n";
    assert!(line.len() * 5_000 < MAX_SOURCE);

    // A. Chunks ending in '\n' (500 chunks of 10 lines = 5,000 lines).
    reset_lexers_and_count();
    let mut src = String::with_capacity(line.len() * 5_000);
    let mut last_chunk_mapped = 0usize;
    let mut total_mapped = 0usize;
    for i in 0..5_000 {
        src.push_str(line);
        if i % 10 == 9 {
            take_mapped_tokens();
            let _ = uncached(Some("rust"), &src);
            last_chunk_mapped = take_mapped_tokens();
            total_mapped += last_chunk_mapped;
        }
    }
    let want = reference_builtin(Some("rust"), &src);
    assert_eq!(uncached(Some("rust"), &src), want);
    assert!(want.len() > 20_000, "expected >20k highlights, got {}", want.len());
    assert!(
        total_mapped < want.len() * 2,
        "expected O(N) total mapped tokens (< 2x {}), got {total_mapped}",
        want.len()
    );
    assert!(
        last_chunk_mapped < 200,
        "expected O(chunk) mapped tokens on final 10-line chunk, got {last_chunk_mapped}"
    );

    // B. Markdown-style streaming without trailing '\n' on cached Highlighter::builtin() path.
    reset_lexers_and_count();
    let mut src_md = String::with_capacity(line.len() * 5_000);
    let mut total_md = 0usize;
    let mut last_md = 0usize;
    for i in 0..5_000 {
        src_md.push_str(line);
        if i % 10 == 9 {
            let prefix = &src_md[..src_md.len() - 1];
            take_mapped_tokens();
            let _ = cached(Some("rust"), prefix);
            last_md = take_mapped_tokens();
            total_md += last_md;
        }
    }
    let prefix_final = &src_md[..src_md.len() - 1];
    assert_eq!(&*cached(Some("rust"), prefix_final), reference_builtin(Some("rust"), prefix_final).as_slice());
    assert!(
        total_md < want.len() * 3,
        "expected O(N) total mapped tokens on Markdown-style stream (< 3x {}), got {total_md}",
        want.len()
    );
    assert!(
        last_md < 200,
        "expected O(chunk) mapped tokens on final Markdown-style chunk, got {last_md}"
    );
}

#[cfg(feature = "syntax")]
#[test]
fn streaming_past_max_tokens_maps_zero_further_tokens_and_reuses_rc() {
    reset_lexers_and_count();
    let dense = "a+b+c+d+e+f+g+h+\n";
    let mut src = String::new();
    let cap_lines = (MAX_TOKENS / 16) + 10;
    assert!((cap_lines + 50) * dense.len() < MAX_SOURCE);
    for i in 0..cap_lines {
        src.push_str(dense);
        if i == 0 || i == 1 || i + 1 == cap_lines {
            let _ = cached(Some("rust"), &src);
        }
    }
    let at_cap = cached(Some("rust"), &src);
    assert_eq!(at_cap.len(), MAX_TOKENS);
    assert_eq!(&*at_cap, reference_builtin(Some("rust"), &src).as_slice());

    // Appending further lines past the MAX_TOKENS break must map 0 tokens and reuse the Rc.
    take_mapped_tokens();
    for _ in 0..10 {
        src.push_str(dense);
        let next = cached(Some("rust"), &src);
        assert!(Rc::ptr_eq(&at_cap, &next), "capped stream must reuse its Rc<[Highlight]>");
    }
    assert_eq!(take_mapped_tokens(), 0, "capped stream must map zero tokens on further appends");
    assert_eq!(&*cached(Some("rust"), &src), reference_builtin(Some("rust"), &src).as_slice());
}

#[cfg(feature = "syntax")]
#[test]
fn cached_stream_handles_direct_reset_and_max_tokens_merge_boundary() {
    let mut cs = CachedStream::from_code(Lang::from_name("rust").unwrap(), "let a = 1;\n");
    assert_eq!(cs.highlights, reference_builtin(Some("rust"), "let a = 1;\n"));

    cs.update("let a = 1;\nlet b = 2;\n");
    assert_eq!(cs.highlights, reference_builtin(Some("rust"), "let a = 1;\nlet b = 2;\n"));

    // Direct reset on a diverging source clears settled state cleanly.
    cs.update("fn diverged() {}\n");
    assert_eq!(cs.highlights, reference_builtin(Some("rust"), "fn diverged() {}\n"));

    // MAX_TOKENS merge-before-break boundary: an adjacent same-kind run still extends the
    // MAX_TOKENS-th highlight, then a non-mergeable run sets `capped = true` and stops.
    let kw = Token::from_name("keyword").unwrap();
    let num = Token::from_name("number").unwrap();
    let mut out: Vec<Highlight> = (0..MAX_TOKENS).map(|i| (i * 2..i * 2 + 1, Paint::Kind(Syntax::Keyword))).collect();
    let last_end = out.last().unwrap().0.end;
    let mut capped = false;
    push_highlights(&mut out, &mut capped, &[(last_end..last_end + 3, kw)]);
    assert!(!capped, "merging into the MAX_TOKENS-th highlight does not trip capped");
    assert_eq!(out.len(), MAX_TOKENS);
    assert_eq!(out.last().unwrap().0.end, last_end + 3);
    push_highlights(&mut out, &mut capped, &[
        (last_end + 4..last_end + 5, num),
        (last_end + 3..last_end + 9, kw),
    ]);
    assert!(capped, "a non-mergeable token past MAX_TOKENS trips capped and breaks");
    assert_eq!(out.len(), MAX_TOKENS);
    assert_eq!(out.last().unwrap().0.end, last_end + 3, "tokens after break must not run");
}

#[cfg(feature = "syntax")]
#[test]
fn lexers_interleave_concurrent_streams_and_bound_cache_and_rest() {
    reset_lexers_and_count();

    // 1. Two concurrently streaming blocks stay incremental without thrashing each other.
    let mut a = String::from("let alpha = 0;\n");
    let mut b = String::from("const beta = 0;\n");
    let _ = uncached(Some("rust"), &a);
    let _ = uncached(Some("ts"), &b);
    for i in 1..=200 {
        a.push_str(&format!("let a_{i} = {i};\n"));
        b.push_str(&format!("const b_{i} = {i};\n"));
        let _ = uncached(Some("rust"), &a);
        let _ = uncached(Some("ts"), &b);
    }
    take_mapped_tokens();
    a.push_str("let a_final = 999;\n");
    b.push_str("const b_final = 999;\n");
    let got_a = uncached(Some("rust"), &a);
    let got_b = uncached(Some("ts"), &b);
    let last_mapped = take_mapped_tokens();
    assert_eq!(got_a, reference_builtin(Some("rust"), &a));
    assert_eq!(got_b, reference_builtin(Some("ts"), &b));
    assert!(last_mapped < 40, "two interleaved streams must both stay O(chunk), mapped {last_mapped}");

    // 2. Promoting many distinct blocks keeps streams and last bounded, and avoids double-counting
    //    `SyntaxSession`'s own `procwatch::Lease`.
    for n in 0..12 {
        let p1 = format!("// block {n}\nlet x = {n};\n");
        let p2 = format!("{p1}let y = {n};\n");
        let _ = uncached(Some("rust"), &p1);
        let _ = uncached(Some("rust"), &p2);
    }
    LEXERS.with_borrow(|l| {
        assert!(l.streams.len() <= MAX_STREAMS, "streams len {}", l.streams.len());
        assert!(l.last.len() <= MAX_LAST, "last len {}", l.last.len());
        if l.streams.len() > 1 {
            assert!(l.stream_bytes() <= STREAM_CACHE_BYTES, "stream bytes {}", l.stream_bytes());
        }
        if procwatch::gauges_enabled() {
            let expected_lease: usize = l.whole.heap_bytes()
                + l.streams.iter().map(CachedStream::extra_bytes).sum::<usize>()
                + l.last.iter().map(|(_, s)| s.capacity()).sum::<usize>()
                + l.single_line_bytes();
            assert_eq!(l.gauge.bytes(), expected_lease, "Lexers.gauge must not double-count SyntaxSession");
        }
    });

    // 3. rest() drops settled streams unconditionally even on the active commit, clears `last`,
    //    and releases `whole`.
    reset_lexers_and_count();
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.invalidate();
    rt.frame(0.01);
    let keep1 = "// keep\nlet k = 1;\n";
    let keep2 = "// keep\nlet k = 1;\nlet k2 = 2;\n";
    let _ = uncached(Some("rust"), keep1);
    let _ = uncached(Some("rust"), keep2);
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), 1));
    LEXERS.with_borrow_mut(Lexers::rest);
    LEXERS.with_borrow(|l| {
        assert!(l.streams.is_empty(), "rest() drops settled streams unconditionally");
        assert!(l.last.is_empty(), "last is cleared at rest");
        assert_eq!(l.whole.heap_bytes(), 0, "whole linear memory is released at rest");
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0, "empty Lexers reports zero leased bytes");
        }
    });
}

#[cfg(feature = "syntax")]
#[test]
fn lexers_rest_releases_whole_highlighter_memory_and_updates_gauge() {
    reset_lexers_and_count();
    LEXERS.with_borrow(|l| {
        assert_eq!(l.whole.heap_bytes(), 0, "fresh Lexers starts with zero whole memory");
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0);
        }
    });

    // Highlight a ~100 KiB one-shot snippet (within MAX_SOURCE) that grows Wasm linear memory
    // well above the 3-page (192 KiB) module baseline without promoting into a streaming session.
    let line = "let value = compute(alpha, beta) + 1; // comment\n";
    let big = line.repeat((100 * 1024) / line.len());
    assert!(big.len() < MAX_SOURCE);
    let before = uncached(Some("rust"), &big);
    assert!(!before.is_empty());

    let peak_whole = LEXERS.with_borrow(|l| {
        assert!(l.streams.is_empty(), "single call stays on one-shot whole path");
        let whole = l.whole.heap_bytes();
        assert!(whole > 3 * 65536, "expected whole linear memory > 192 KiB baseline, got {whole}");
        assert!(whole <= 2 << 20, "expected whole linear memory <= 2 MiB keep ceiling, got {whole}");
        if procwatch::gauges_enabled() {
            let last_bytes: usize = l.last.iter().map(|(_, s)| s.capacity()).sum();
            assert_eq!(l.gauge.bytes(), whole + last_bytes, "SYNTAX_GAUGE lease tracks whole + last");
            assert!(SYNTAX_GAUGE.get() >= l.gauge.bytes() as i64);
        }
        whole
    });

    // rest() drops whole's grown linear memory back to zero and syncs the heap gauge.
    LEXERS.with_borrow_mut(Lexers::rest);
    LEXERS.with_borrow(|l| {
        assert_eq!(l.whole.heap_bytes(), 0, "rest() must release whole linear memory");
        assert!(l.last.is_empty());
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0, "rest() must drop Lexers lease to zero");
        }
    });

    // Subsequent small highlight allocates only minimal baseline memory and matches reference.
    let small = "fn ok() -> bool { true }\n";
    assert_eq!(uncached(Some("rust"), small), reference_builtin(Some("rust"), small));
    LEXERS.with_borrow(|l| {
        let small_whole = l.whole.heap_bytes();
        assert!(small_whole > 0 && small_whole < peak_whole, "expected {small_whole} < {peak_whole}");
    });

    // Re-highlighting the large snippet produces identical tokens and re-leases the gauge.
    let after = uncached(Some("rust"), &big);
    assert_eq!(after, before);
    LEXERS.with_borrow(|l| {
        assert!(l.whole.heap_bytes() > 0);
        if procwatch::gauges_enabled() {
            let last_bytes: usize = l.last.iter().map(|(_, s)| s.capacity()).sum();
            assert_eq!(l.gauge.bytes(), l.whole.heap_bytes() + last_bytes);
        }
    });
}

#[cfg(feature = "syntax")]
#[test]
fn highlight_streaming_matches_reference_reuses_midline_rc_and_never_evicts_settled_cache() {
    reset_lexers_and_count();
    CACHE.with_borrow_mut(|c| {
        let keys: Vec<u64> = c.keys().copied().collect();
        for k in keys {
            c.remove(&k);
        }
    });

    // Seed the settled CACHE close to its 2 MiB budget with settled blocks.
    let mut settled_blocks = Vec::new();
    let mut settled_rcs = Vec::new();
    let filler = "let item = compute(alpha, beta) + 1; // settled line\n".repeat(120);
    for i in 0..160 {
        let code = format!("// settled block {i}\n{filler}");
        let rc = Highlighter::builtin().highlight(Some("rust"), &code);
        settled_blocks.push(code);
        settled_rcs.push(rc);
        if cache_stats().1 > (CACHE_BYTES * 3) / 4 {
            break;
        }
    }
    let (entries_before, bytes_before) = cache_stats();
    assert!(bytes_before > CACHE_BYTES / 2, "expected settled cache seeded > 1 MiB, got {bytes_before}");

    // Stream a growing code block across 220 lines (would exceed 2 MiB cumulative if every
    // superseded prefix were inserted into CACHE).
    let mut live = String::new();
    let mut prev_rc: Option<Rc<[Highlight]>> = None;
    for i in 0..220 {
        live.push_str(&format!("fn step_{i}(x: usize) -> usize {{ x + {i} }} // line {i}\n"));
        let hl = Highlighter::builtin().highlight_streaming(Some("rust"), &live);
        if i == 0 || i == 1 || i == 50 || i == 219 {
            assert_eq!(hl.as_ref(), reference_builtin(Some("rust"), &live).as_slice(), "parity at line {i}");
        }
        // Repeated mid-line frames with the exact same coloured prefix reuse `Rc<[Highlight]>`
        // directly from CachedStream without re-lexing or reallocating.
        let again = Highlighter::builtin().highlight_streaming(Some("rust"), &live);
        assert!(Rc::ptr_eq(&hl, &again), "unchanged prefix at line {i} must reuse Rc<[Highlight]>");
        if let Some(prev) = prev_rc.take() {
            assert!(!Rc::ptr_eq(&prev, &hl), "new line {i} must produce updated highlights");
        }
        prev_rc = Some(hl);
    }

    // Streaming prefixes must NOT pollute CACHE or evict ANY settled block.
    assert_eq!(
        cache_stats(),
        (entries_before, bytes_before),
        "highlight_streaming must not insert superseded prefixes into CACHE"
    );
    for (code, expected_rc) in settled_blocks.iter().zip(&settled_rcs) {
        assert!(cache_contains(Some("rust"), code), "settled block must remain in CACHE");
        let hit = Highlighter::builtin().highlight(Some("rust"), code);
        assert!(Rc::ptr_eq(&hit, expected_rc), "settled block must return original cached Rc");
    }

    // Custom highlighters still delegate through highlight() so repeated mid-line prefixes cache.
    let calls = Rc::new(Cell::new(0usize));
    let calls_c = calls.clone();
    let custom = Highlighter::new(move |_, code| {
        calls_c.set(calls_c.get() + 1);
        vec![(0..code.len().min(2), Paint::Kind(Syntax::Keyword))]
    });
    let a = custom.highlight_streaming(Some("custom"), "let a = 1;\n");
    let b = custom.highlight_streaming(Some("custom"), "let a = 1;\n");
    assert!(Rc::ptr_eq(&a, &b));
    assert_eq!(calls.get(), 1);
}

#[cfg(feature = "syntax")]
#[test]
fn highlight_streaming_fast_paths_edits_samples_cap_and_rest() {
    reset_lexers_and_count();
    let (entries_start, bytes_start) = cache_stats();

    // 1. Single-line prefix (no '\n'): repeated redraws reuse Rc with 0 mapped tokens;
    //    growing or switching language updates output cleanly.
    let s1 = Highlighter::builtin().highlight_streaming(Some("rust"), "let x = 1");
    assert_eq!(s1.as_ref(), reference_builtin(Some("rust"), "let x = 1").as_slice());
    take_mapped_tokens();
    let s1_again = Highlighter::builtin().highlight_streaming(Some("rust"), "let x = 1");
    assert!(Rc::ptr_eq(&s1, &s1_again), "unchanged single-line prefix must reuse Rc");
    assert_eq!(take_mapped_tokens(), 0, "unchanged single-line prefix must map 0 tokens");

    let s1_ts = Highlighter::builtin().highlight_streaming(Some("ts"), "let x = 1");
    assert_eq!(s1_ts.as_ref(), reference_builtin(Some("ts"), "let x = 1").as_slice());
    assert!(!Rc::ptr_eq(&s1, &s1_ts), "language switch must not reuse wrong-language Rc");

    // 2. Non-'\n'-terminated multiline prefix (as Markdown passes `code[..src.coloured]`):
    //    repeated mid-line frames reuse Rc with 0 mapped tokens, while same-length edits re-lex.
    let ml = "fn a() {}\nfn b()";
    let m1 = Highlighter::builtin().highlight_streaming(Some("rust"), ml);
    assert_eq!(m1.as_ref(), reference_builtin(Some("rust"), ml).as_slice());
    take_mapped_tokens();
    let m1_again = Highlighter::builtin().highlight_streaming(Some("rust"), ml);
    assert!(Rc::ptr_eq(&m1, &m1_again), "unchanged non-newline multiline prefix must reuse Rc");
    assert_eq!(take_mapped_tokens(), 0, "unchanged non-newline multiline prefix must map 0 tokens");

    let ml_edited = "fn a() {}\nlet c1";
    assert_eq!(ml_edited.len(), ml.len());
    let m2 = Highlighter::builtin().highlight_streaming(Some("rust"), ml_edited);
    assert_eq!(m2.as_ref(), reference_builtin(Some("rust"), ml_edited).as_slice());
    assert!(!Rc::ptr_eq(&m1, &m2), "same-length tail edit must re-lex");

    // 3. Direct highlight_streaming over STREAM_SAMPLES (char-by-char and non-'\n' line prefixes).
    for &(lang, src) in STREAM_SAMPLES {
        let ends: Vec<usize> = src.char_indices().map(|(i, _)| i).skip(1).chain([src.len()]).collect();
        for &end in &ends {
            let prefix = &src[..end];
            let got = Highlighter::builtin().highlight_streaming(Some(lang), prefix);
            assert_eq!(got.as_ref(), reference_builtin(Some(lang), prefix).as_slice(), "stream {lang} char {end}");
        }
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' && i > 0 {
                let prefix = &src[..i];
                let got = Highlighter::builtin().highlight_streaming(Some(lang), prefix);
                assert_eq!(got.as_ref(), reference_builtin(Some(lang), prefix).as_slice(), "stream {lang} line {i}");
            }
        }
    }

    // 4. Non-append edit / truncation when streams are at the count or byte bound reuses the
    //    existing same-language stream in place without evicting other active languages.
    reset_lexers_and_count();
    let seed = [
        ("ts", "const a = 1;\nconst b = 2;"),
        ("python", "def a():\n    return 1"),
        ("c", "int a = 1;\nint b = 2;"),
        ("rust", "fn first() {}\nfn second() {}"),
    ];
    for &(lang, src) in &seed {
        let _ = Highlighter::builtin().highlight_streaming(Some(lang), src);
    }
    let langs_before: Vec<&'static str> = LEXERS.with_borrow(|l| {
        assert!(l.streams.len() >= 2 && l.streams.len() <= MAX_STREAMS);
        l.streams.iter().map(|s| s.lang().name()).collect()
    });
    assert!(langs_before.contains(&"rust"));
    let replaced_rust = "fn replaced() {}\nlet z = 9;";
    let got_replaced = Highlighter::builtin().highlight_streaming(Some("rust"), replaced_rust);
    assert_eq!(got_replaced.as_ref(), reference_builtin(Some("rust"), replaced_rust).as_slice());
    LEXERS.with_borrow(|l| {
        let mut langs_after: Vec<&'static str> = l.streams.iter().map(|s| s.lang().name()).collect();
        let mut expected = langs_before.clone();
        langs_after.sort_unstable();
        expected.sort_unstable();
        assert_eq!(langs_after, expected, "same-language non-append edit must reuse its stream without evicting other languages");
    });

    // 5. MAX_SOURCE steady reuse: repeated calls past 128 KiB return Rc::ptr_eq with 0 mapped tokens.
    let line = "let value = compute(alpha, beta) + 1;\n";
    let huge = line.repeat((MAX_SOURCE / line.len()) + 10);
    assert!(huge.len() > MAX_SOURCE);
    let h1 = Highlighter::builtin().highlight_streaming(Some("rust"), &huge);
    take_mapped_tokens();
    let h2 = Highlighter::builtin().highlight_streaming(Some("rust"), &huge);
    assert!(Rc::ptr_eq(&h1, &h2), "repeated >MAX_SOURCE streaming prefix must reuse Rc");
    assert_eq!(take_mapped_tokens(), 0, "repeated >MAX_SOURCE streaming prefix must map 0 tokens");

    // Zero CACHE entries added across all streaming calls above.
    assert_eq!(cache_stats(), (entries_start, bytes_start));

    // 6. Account CachedStream::rc + single_line in gauge and clear on Lexers::rest().
    let _ = Highlighter::builtin().highlight_streaming(Some("rust"), "let single = 42;");
    LEXERS.with_borrow(|l| {
        assert!(l.single_line.is_some());
        assert!(l.single_line_bytes() > 0);
        if procwatch::gauges_enabled() {
            let expected: usize = l.whole.heap_bytes()
                + l.streams.iter().map(CachedStream::extra_bytes).sum::<usize>()
                + l.last.iter().map(|(_, s)| s.capacity()).sum::<usize>()
                + l.single_line_bytes();
            assert_eq!(l.gauge.bytes(), expected);
        }
    });
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.invalidate();
    rt.frame(0.01);
    rt.invalidate();
    rt.frame(0.01);
    LEXERS.with_borrow_mut(Lexers::rest);
    LEXERS.with_borrow(|l| {
        assert!(l.single_line.is_none(), "rest() clears single_line slot");
        assert!(l.streams.is_empty(), "rest() drops stale streams");
        assert_eq!(l.single_line_bytes(), 0);
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0);
        }
    });
}

#[cfg(feature = "syntax")]
#[test]
fn streaming_reset_and_trim_unused_shrink_oversized_buffers_keeping_active_stream_warm() {
    LEXERS.with_borrow_mut(Lexers::rest);
    let big: String = (0..300)
        .map(|i| format!("let v{i} = compute(alpha_{i}, beta_{i}) + {i};\n"))
        .collect();
    let theme = SyntaxTheme::neutral(true);
    let spans = Highlighter::builtin().certified_spans_streaming(Some("rust"), &big, &theme, 0);
    assert!(!spans.is_empty());
    let (peak_cap, peak_extra) = LEXERS.with_borrow(|l| {
        let s = l.streams.last().expect("stream created");
        (s.highlights.capacity(), s.extra_bytes())
    });
    assert!(peak_cap > 512, "expected large highlight capacity, got {peak_cap}");

    // trim_unused preserves the active stream and shrinks temporary scratch without hurting incremental reuse.
    crate::syntax::trim_unused();
    let appended = format!("{big}let tail = 99;\n");
    let next_spans = Highlighter::builtin().certified_spans_streaming(Some("rust"), &appended, &theme, 0);
    assert!(next_spans.len() > spans.len());

    // Resetting the same stream to a small fence shrinks highlights capacity and drops old themed buffer.
    LEXERS.with_borrow_mut(|l| {
        let s = l.streams.last_mut().expect("active stream");
        s.update("let small = 1;\n");
        assert!(
            s.highlights.capacity() < peak_cap,
            "reset to small fence must shrink highlights capacity (peak={peak_cap}, now={})",
            s.highlights.capacity()
        );
        assert!(
            s.extra_bytes() < peak_extra,
            "reset must reclaim old highlight/themed buffer bytes (peak={peak_extra}, now={})",
            s.extra_bytes()
        );
    });
    LEXERS.with_borrow_mut(Lexers::rest);
}

#[cfg(feature = "syntax")]
#[test]
fn shared_spans_caches_rc_distinguishes_theme_and_offset_evicts_and_rests_gauge() {
    rest_syntax_cache();
    assert_eq!(shared_span_cache_stats(), (0, 0, 0));

    let hl = Highlighter::builtin();
    let dark = SyntaxTheme::neutral(true);
    let light = SyntaxTheme::neutral(false);
    let src = "fn add(a: i32, b: i32) -> i32 { a + b }\n";

    // Cache hit returns the exact same Rc<[Span]> allocation.
    let s1 = hl.shared_spans(Some("rust"), src, &dark, 0);
    let s2 = hl.shared_spans(Some("rust"), src, &dark, 0);
    assert!(!s1.is_empty());
    assert!(Rc::ptr_eq(&s1, &s2), "shared_spans cache hit must return same Rc<[Span]>");

    // Different theme and different byte offset produce distinct cached entries without colliding.
    let s_light = hl.shared_spans(Some("rust"), src, &light, 0);
    let s_off = hl.shared_spans(Some("rust"), src, &dark, 12);
    assert!(!Rc::ptr_eq(&s1, &s_light));
    assert!(!Rc::ptr_eq(&s1, &s_off));
    assert_eq!(s_off[0].start, s1[0].start + 12);
    let (entries, bytes, gauge) = shared_span_cache_stats();
    let (gauge_payload, table_bytes) =
        SHARED_SPAN_CACHE.with_borrow(|c| (c.gauge_payload_bytes(), c.table_bytes()));
    assert_eq!(entries, 3);
    assert!(bytes > gauge_payload, "budget bytes must include shared src.len() to bound eviction");
    assert!(table_bytes > 0, "populated shared span cache must account for bucket table capacity");
    assert_eq!(gauge, gauge_payload + table_bytes);
    assert!(SYNTAX_GAUGE.get() >= (gauge + src.len()) as i64);

    // Filling past SHARED_SPAN_CACHE_BYTES evicts older entries so retained bytes stay bounded.
    for i in 0..40 {
        let block: String = (0..180)
            .map(|j| format!("let v_{i}_{j}: usize = compute_{j}(alpha_{i}, beta_{j}) + {j};\n"))
            .collect();
        let _ = hl.shared_spans(Some("rust"), &block, &dark, 0);
    }
    let (entries_after, bytes_after, gauge_after) = shared_span_cache_stats();
    let (payload_after, table_after) =
        SHARED_SPAN_CACHE.with_borrow(|c| (c.gauge_payload_bytes(), c.table_bytes()));
    assert!(entries_after > 0 && entries_after < 43, "expected LRU eviction under budget, got {entries_after} entries");
    assert_eq!(gauge_after, payload_after + table_after);
    assert!(
        bytes_after <= SHARED_SPAN_CACHE_BYTES,
        "shared span cache must evict under budget (got {bytes_after} B, budget {SHARED_SPAN_CACHE_BYTES} B)",
    );

    // trim_unused preserves warm entries while rest_syntax_cache drops them and releases gauge bytes.
    trim_unused();
    let (_, bytes_trim, gauge_trim) = shared_span_cache_stats();
    let (payload_trim, table_trim) =
        SHARED_SPAN_CACHE.with_borrow(|c| (c.gauge_payload_bytes(), c.table_bytes()));
    assert_eq!(bytes_trim, bytes_after);
    assert_eq!(gauge_trim, payload_trim + table_trim);
    rest_syntax_cache();
    assert_eq!(shared_span_cache_stats(), (0, 0, 0));
}

#[cfg(feature = "syntax")]
#[test]
fn lexers_trim_unused_evicts_idle_streams_after_two_ticks_and_rest_drops_unconditionally() {
    reset_lexers_and_count();
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.invalidate();
    rt.frame(0.01);

    // Promote a streaming fence on `rt`'s live commit. Soft trim_unused ticks (such as sibling
    // overlay rests) preserve active sibling streams while their commit remains live.
    let s1 = "fn stream() {\n    let a = 1;\n";
    let _ = Highlighter::builtin().highlight_streaming(Some("rust"), s1);
    for _ in 0..3 {
        crate::syntax::trim_unused();
    }
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), 1, "live sibling stream survives trim_unused"));

    // Once `rt` advances to a newer commit without touching the stream, one idle trim keeps it
    // warm (idle_trims: 0 -> 1) and extending resets idle_trims back to 0.
    rt.invalidate();
    rt.frame(0.01);
    crate::syntax::trim_unused();
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), 1, "non-live stream survives one idle trim tick"));

    let s2 = "fn stream() {\n    let a = 1;\n    let b = 2;\n";
    let _ = Highlighter::builtin().highlight_streaming(Some("rust"), s2);
    rt.invalidate();
    rt.frame(0.01);
    crate::syntax::trim_unused();
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), 1, "extend resets idle_trims"));

    // A second consecutive idle trim tick without extension evicts the non-live stream.
    crate::syntax::trim_unused();
    LEXERS.with_borrow(|l| {
        assert!(l.streams.is_empty(), "non-live stream un-extended for >= 2 trim ticks must evict");
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0);
        }
    });

    // rest() drops settled streams immediately even on the active live commit.
    let _ = Highlighter::builtin().highlight_streaming(Some("rust"), s2);
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), 1));
    LEXERS.with_borrow_mut(Lexers::rest);
    LEXERS.with_borrow(|l| {
        assert!(l.streams.is_empty(), "rest() must drop settled streams unconditionally");
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0);
        }
    });
}

#[test]
fn shared_spans_reuses_cache_rc_str_without_double_counting_source_bytes() {
    std::thread::spawn(|| {
        rest_syntax_cache();
        let hl = Highlighter::new(|_, code| vec![(0..code.len().min(4), Paint::Kind(Syntax::Keyword))]);
        let dark = SyntaxTheme::neutral(true);
        let light = SyntaxTheme::neutral(false);
        let src = "let x = 1;\n".repeat(1500);
        assert!(src.len() > 16 * 1024);

        let _ = hl.shared_spans(Some("rust"), &src, &dark, 0);
        let _ = hl.shared_spans(Some("rust"), &src, &light, 0);
        let _ = hl.shared_spans(Some("rust"), &src, &dark, 16);

        let cache_src = cached_src(hl.id, Some("rust"), &src).expect("CACHE entry present");
        let dark_src = shared_span_cached_src(hl.id, Some("rust"), &dark, 0, &src).expect("dark span entry present");
        let light_src = shared_span_cached_src(hl.id, Some("rust"), &light, 0, &src).expect("light span entry present");
        let off_src = shared_span_cached_src(hl.id, Some("rust"), &dark, 16, &src).expect("offset span entry present");
        assert!(Rc::ptr_eq(&cache_src, &dark_src), "SHARED_SPAN_CACHE must share SharedSource with CACHE");
        assert!(Rc::ptr_eq(&cache_src, &light_src), "light theme entry must share SharedSource with CACHE");
        assert!(Rc::ptr_eq(&cache_src, &off_src), "offset entry must share SharedSource with CACHE");
        assert_eq!(cache_src.leased_bytes(), src.len(), "SharedSource leases src.len() once on SYNTAX_GAUGE");

        // SHARED_SPAN_CACHE charges src.len() against its 1 MiB eviction cap while excluding it
        // from its Budget lease (already leased once by SharedSource).
        let (span_budget, span_gauge_payload, span_gauge) =
            SHARED_SPAN_CACHE.with_borrow(|c| (c.bytes(), c.gauge_payload_bytes(), c.gauge_bytes()));
        assert!(span_budget >= 3 * src.len(), "eviction budget must bound shared src.len() per entry");
        assert!(span_gauge_payload < src.len(), "Budget lease must not double-count SharedSource");

        let weak_src = Rc::downgrade(&cache_src);
        drop((cache_src, dark_src, light_src, off_src));

        // Evicting CACHE first keeps SharedSource and its SYNTAX_GAUGE lease alive while
        // SHARED_SPAN_CACHE still retains the Rc, then releases it once SHARED_SPAN_CACHE rests.
        CACHE.with_borrow_mut(Budget::rest);
        assert_eq!(CACHE.with_borrow(Budget::gauge_bytes), 0);
        let pinned = weak_src.upgrade().expect("SharedSource stays alive while SHARED_SPAN_CACHE holds it");
        assert_eq!(pinned.leased_bytes(), src.len());
        if procwatch::gauges_enabled() {
            assert!(SYNTAX_GAUGE.get() >= (src.len() + span_gauge) as i64);
        }
        drop(pinned);
        SHARED_SPAN_CACHE.with_borrow_mut(Budget::rest);
        assert_eq!(SHARED_SPAN_CACHE.with_borrow(Budget::gauge_bytes), 0);
        assert!(weak_src.upgrade().is_none(), "SharedSource lease must drop once all caches evict it");

        // Reverse eviction order: resting SHARED_SPAN_CACHE first keeps SharedSource alive in CACHE.
        let _ = hl.shared_spans(Some("rust"), &src, &dark, 0);
        let weak_rev = Rc::downgrade(&cached_src(hl.id, Some("rust"), &src).unwrap());
        SHARED_SPAN_CACHE.with_borrow_mut(Budget::rest);
        assert!(weak_rev.upgrade().is_some_and(|s| s.leased_bytes() == src.len()));
        CACHE.with_borrow_mut(Budget::rest);
        assert!(weak_rev.upgrade().is_none());

        // Builtin highlighter skips caching plain/non-code tags in SHARED_SPAN_CACHE.
        for lang in [None, Some(""), Some("plain"), Some("text"), Some("logs"), Some("raw")] {
            assert!(Highlighter::builtin().shared_spans(lang, &src, &dark, 0).is_empty());
        }
        assert_eq!(SHARED_SPAN_CACHE.with_borrow(|c| c.keys().count()), 0);
    })
    .join()
    .unwrap();
}

#[cfg(feature = "syntax")]
#[test]
fn cached_stream_continues_handles_append_mid_edit_shrink_and_line_endings() {
    let lang = Lang::from_name("rust").unwrap();
    let head = "// head_segment ".repeat(6);
    let mid = "// middle_segment ".repeat(6);
    let tail = "// tail_segment ".repeat(6);
    let base = format!("{head}\n{mid}\n{tail}\n");
    assert!(base.len() > 192, "exercise head, middle-only hash, and tail sentinels");

    let mut cs = CachedStream::from_code(lang, &base);
    let appended = format!("{base}let tail = 42;");
    assert!(cs.continues(&appended), "extending settled prefix must continue");
    cs.update(&appended);
    let grown = format!("{base}let tail = 42;\nlet next = 99;");
    assert!(cs.continues(&grown));
    cs.update(&grown);
    assert_eq!(cs.highlights, reference_builtin(Some("rust"), &grown));

    // Mutating head, middle (outside both 64-byte sentinels), or tail bytes must reject.
    let mut head_edit = grown.clone().into_bytes();
    head_edit[4] ^= 1;
    assert!(!cs.continues(std::str::from_utf8(&head_edit).unwrap()));

    let mut mid_edit = grown.clone().into_bytes();
    mid_edit[head.len() + 20] ^= 1;
    assert!(!cs.continues(std::str::from_utf8(&mid_edit).unwrap()));

    let mut tail_edit = grown.clone().into_bytes();
    tail_edit[base.len() - 4] ^= 1;
    assert!(!cs.continues(std::str::from_utf8(&tail_edit).unwrap()));

    // Changing a settled line ending (`\n` -> `\r\n`), shrinking, or crossing UTF-8 boundaries rejects.
    let lf_to_crlf = grown.replacen('\n', "\r\n", 1);
    assert!(lf_to_crlf.len() >= base.len());
    assert!(!cs.continues(&lf_to_crlf));
    assert!(!cs.continues(&base[..32]));
    assert!(!cs.continues(""));
    let settled_len = base.len() + "let tail = 42;\n".len();
    let utf8_cross = if settled_len % 2 == 0 {
        format!("a{}", "é".repeat(settled_len))
    } else {
        "é".repeat(settled_len)
    };
    assert!(!utf8_cross.is_char_boundary(settled_len));
    assert!(!cs.continues(&utf8_cross));

    // CRLF-settled streams continue on CRLF appends and reject LF conversion even when long enough.
    let crlf = format!("{head}\r\n{mid}\r\n");
    let mut cs_crlf = CachedStream::from_code(lang, &crlf);
    assert!(cs_crlf.continues(&format!("{crlf}let x = 1;")));
    let crlf_to_lf = format!("{}let x = 1;", crlf.replace("\r\n", "\n"));
    assert!(crlf_to_lf.len() >= crlf.len());
    assert!(!cs_crlf.continues(&crlf_to_lf));
}
