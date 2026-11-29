use super::*;

fn lang(name: &str) -> Lang {
    Lang::from_name(name).unwrap()
}

/// Sources whose constructs span lines (block comments, strings, template literals, embedded
/// languages), with characters of one to four UTF-8 bytes and UTF-16 surrogate pairs.
const SOURCES: &[(&str, &str)] = &[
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
];

#[test]
fn a_stream_matches_one_shot_lexing_at_every_prefix() {
    let mut h = Highlighter::new();
    for &(name, src) in SOURCES {
        let mut s = Stream::new(lang(name));
        let ends: Vec<usize> = src.char_indices().map(|(i, _)| i).skip(1).chain([src.len()]).collect();
        for &end in &ends {
            let prefix = &src[..end];
            assert_eq!(s.highlight(prefix), h.highlight(lang(name), prefix), "{name}, {prefix:?}");
        }
        assert!(!s.highlight(src).is_empty(), "{name} has tokens");
    }
}

#[test]
fn a_stream_matches_one_shot_lexing_in_chunks_of_several_lines() {
    let mut h = Highlighter::new();
    for &(name, src) in SOURCES {
        for stride in [5, 17, 41, 97] {
            let mut s = Stream::new(lang(name));
            let mut end = 0;
            while end < src.len() {
                end = (end + stride).min(src.len());
                while !src.is_char_boundary(end) {
                    end += 1;
                }
                let prefix = &src[..end];
                assert_eq!(s.highlight(prefix), h.highlight(lang(name), prefix), "{name}, stride {stride}, {prefix:?}");
            }
        }
    }
}

#[test]
fn a_stream_starts_over_on_a_source_that_does_not_continue_its_own() {
    let mut h = Highlighter::new();
    let mut s = Stream::new(lang("rust"));
    let _ = s.highlight("/* never\nclosed\nlet a");
    for src in ["let b = 1;\nfn f() {}\n", "fn", "/* never\nclosed\nlet a = 2;\n"] {
        assert_eq!(s.highlight(src), h.highlight(lang("rust"), src), "{src:?}");
    }
}

#[test]
fn a_fresh_module_keeps_nothing_above_its_first_page() {
    assert!(Wasm::new().mem[INPUT..].iter().all(|&b| b == 0));
}

#[test]
fn a_stream_keeps_its_memory_bounded_and_its_state_past_a_large_source() {
    let line = "let a = [1, 2, 3]; let b = \"x\" + f(c, d);\n";
    let mut src = line.repeat(48_000);
    src.push_str("let s = \"open\n");
    // Lexing this much at once grows the module past what a stream keeps.
    let mut w = Wasm::new();
    let _ = records(&mut w, lang("rust"), &src, Some(true));
    assert!(w.mem.len() > KEEP_PAGES * PAGE, "the source grows memory past the cap");
    drop(w);

    let mut s = Stream::new(lang("rust"));
    let _ = s.highlight(&src);
    assert!(s.wasm.mem.len() <= KEEP_PAGES * PAGE, "{} pages", s.wasm.mem.len() / PAGE);

    // The string opened on the last line carries over the trim, and a long unfinished line
    // keeps the tail's memory bounded too.
    src.push_str("still the string\";\nlet v = [");
    src.push_str(&"1, a, \"s\", ".repeat(200_000));
    let got = s.highlight(&src);
    assert!(s.wasm.mem.len() <= KEEP_PAGES * PAGE);
    assert!(s.tail.as_ref().is_some_and(|t| t.mem.len() <= KEEP_PAGES * PAGE));
    assert!(got == Highlighter::new().highlight(lang("rust"), &src), "the stream lexes as one shot does");
}

#[test]
fn names_match_ignoring_ascii_case() {
    for (name, l) in Lang::aliases() {
        assert_eq!(Lang::from_name(&name.to_ascii_uppercase()), Some(l), "{name}");
    }
    assert_eq!(Lang::from_name("TypeScript"), Some(lang("ts")));
    assert_eq!(Lang::from_name("C++"), Some(lang("cpp")));
    assert_eq!(Lang::from_name("TEXT"), Some(Lang::PLAIN));
    for name in ["", "rusty", "rus", "ruſt", "Rust "] {
        assert_eq!(Lang::from_name(name), None, "{name:?}");
    }
}

#[test]
fn stream_plain_empty_repeat_and_truncation_match_one_shot() {
    let mut plain = Stream::new(Lang::PLAIN);
    for src in ["", "let x = 1;\n", "let x = 1;\nlet y = 2"] {
        assert!(plain.highlight(src).is_empty());
    }

    let mut h = Highlighter::new();
    let mut s = Stream::new(lang("rust"));
    let steps = [
        "",
        "let a = \"🎉\";\n",
        "let a = \"🎉\";\n",
        "let a = \"🎉\";\nlet b = \"é日\"",
        "let a = \"🎉\";\nlet b = \"é日\"",
        "let a = \"🎉\";\n",
        "let a = \"🎉\";\nlet b = \"é日\";\nlet c = 3;\n",
        "let a = \"🎉\";\n",
        "",
        "fn ok() { let x = 1; }\n",
    ];
    for src in steps {
        assert_eq!(s.highlight(src), h.highlight(lang("rust"), src), "{src:?}");
    }
}

#[test]
fn stream_highlight_runs_matches_one_shot_and_reports_deltas() {
    let mut h = Highlighter::new();
    for &(name, src) in SOURCES {
        for stride in [1, 7, 29, 73] {
            let mut s = Stream::new(lang(name));
            let mut settled: Vec<(Range<usize>, Token)> = Vec::new();
            let mut end = 0;
            while end < src.len() {
                end = (end + stride).min(src.len());
                while !src.is_char_boundary(end) {
                    end += 1;
                }
                let prefix = &src[..end];
                let step = s.highlight_runs(prefix);
                assert!(step.kept() <= step.settled().len());
                assert_eq!(step.settled().len() + step.tail().len(), step.all().len());
                assert_eq!(step.kept() + step.newly_settled().len(), step.settled().len());
                if step.reset() {
                    assert_eq!(step.kept(), 0);
                    settled.clear();
                } else {
                    assert_eq!(step.kept(), settled.len());
                }
                settled.extend_from_slice(step.newly_settled());
                let mut rebuilt = settled.clone();
                rebuilt.extend_from_slice(step.tail());
                let want = h.highlight(lang(name), prefix);
                assert_eq!(step.all(), want.as_slice(), "{name} stride {stride} end {end}");
                assert_eq!(rebuilt, want, "{name} delta rebuild stride {stride} end {end}");
            }
            assert_eq!(s.settled_bytes(), src.rfind('\n').map_or(0, |i| i + 1));
        }
    }
}

#[test]
fn stream_highlight_runs_reset_plain_and_truncation() {
    let mut plain = Stream::new(Lang::PLAIN);
    let p = plain.highlight_runs("let x = 1;\n");
    assert!(p.reset() && p.kept() == 0 && p.all().is_empty() && p.settled().is_empty() && p.newly_settled().is_empty() && p.tail().is_empty());

    let mut s = Stream::new(lang("rust"));
    let r1 = s.highlight_runs("let a = 1;\nlet b = 2");
    assert!(r1.reset());
    assert_eq!(r1.kept(), 0);
    let settled1 = r1.settled().len();
    assert!(settled1 > 0 && !r1.tail().is_empty());

    // Truncating the unfinished tail keeps settled runs without resetting.
    let r2 = s.highlight_runs("let a = 1;\n");
    assert!(!r2.reset());
    assert_eq!(r2.kept(), settled1);
    assert!(r2.newly_settled().is_empty());
    assert!(r2.tail().is_empty());

    // Exact repeat is a zero-delta continuation.
    let r3 = s.highlight_runs("let a = 1;\n");
    assert!(!r3.reset());
    assert_eq!(r3.kept(), settled1);
    assert!(r3.newly_settled().is_empty());
    assert!(r3.tail().is_empty());

    // Extending adds only the new line.
    let r4 = s.highlight_runs("let a = 1;\nlet c = 3;\n");
    assert!(!r4.reset());
    assert_eq!(r4.kept(), settled1);
    assert!(!r4.newly_settled().is_empty());
    assert!(r4.tail().is_empty());

    // Truncating into settled lines resets the stream.
    let r5 = s.highlight_runs("let a = 1;\n");
    assert!(r5.reset());
    assert_eq!(r5.kept(), 0);
    assert_eq!(r5.settled().len(), settled1);
    assert_eq!(r5.newly_settled().len(), settled1);

    // Empty source resets cleanly.
    let r6 = s.highlight_runs("");
    assert!(r6.reset() && r6.kept() == 0 && r6.all().is_empty());
}

#[test]
fn stream_highlight_runs_5k_lines_reports_linear_deltas() {
    let line = "let x = f(a, 1) + 2;\n";
    let mut src = String::with_capacity(line.len() * 5_000);
    let mut s = Stream::new(lang("rust"));
    let mut delta_runs = 0usize;
    let mut final_runs = 0usize;
    for i in 0..5_000 {
        src.push_str(line);
        // Step every 10 lines (500 chunks), Markdown-style without trailing \n on the last line.
        if i % 10 == 9 {
            let slice = if i + 1 == 5_000 { src.as_str() } else { &src[..src.len() - 1] };
            let step = s.highlight_runs(slice);
            if i > 10 {
                assert!(!step.reset(), "chunk {i} must continue the stream");
            }
            delta_runs += step.newly_settled().len() + step.tail().len();
            final_runs = step.all().len();
        }
    }
    let want = Highlighter::new().highlight(lang("rust"), &src);
    assert_eq!(s.highlight_runs(&src).all(), want.as_slice());
    assert!(final_runs > 20_000, "expected >20k runs, got {final_runs}");
    // Each settled run is emitted once in newly_settled; at most one line per chunk is also in tail.
    assert!(
        delta_runs < final_runs * 2,
        "expected linear delta runs (< 2x final {final_runs}), got {delta_runs}"
    );
}
