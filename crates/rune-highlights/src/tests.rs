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
