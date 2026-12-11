use super::*;

#[test]
fn a_fresh_module_keeps_nothing_above_its_first_page() {
    assert!(Wasm::new().mem[INPUT..].iter().all(|&b| b == 0));
}

#[test]
fn names_match_ignoring_ascii_case() {
    for (name, l) in Lang::aliases() {
        assert_eq!(
            Lang::from_name(&name.to_ascii_uppercase()),
            Some(l),
            "{name}"
        );
    }
    assert_eq!(Lang::from_name("TypeScript"), Lang::from_name("ts"));
    assert_eq!(Lang::from_name("C++"), Lang::from_name("cpp"));
    assert_eq!(Lang::from_name("TEXT"), Some(Lang::PLAIN));
    for name in ["", "rusty", "rus", "ruſt", "Rust "] {
        assert_eq!(Lang::from_name(name), None, "{name:?}");
    }
}

#[test]
fn highlighter_allocates_lazily_and_shrink_idle_releases_memory() {
    let rust = Lang::from_name("rust").unwrap();
    let mut h = Highlighter::new();
    assert_eq!(h.heap_bytes(), 0, "fresh Highlighter does not allocate eagerly");
    assert!(h.highlight(Lang::PLAIN, "let x = 1;").is_empty());
    assert!(h.highlight(rust, "").is_empty());
    assert_eq!(h.heap_bytes(), 0, "plain and empty inputs keep heap_bytes at zero");

    let small = "fn main() { let x = 42; }\n";
    let small_tokens = h.highlight(rust, small);
    assert!(!small_tokens.is_empty());
    let base = h.heap_bytes();
    assert!(base > 0 && base <= KEEP_PAGES * PAGE, "base heap {base}");

    // A ~100 KiB normal Rust file grows beyond the initial 3-page baseline yet fits within the
    // 2 MiB keep ceiling so active callers reuse the buffer without reallocating every call.
    let line = "let value = compute(alpha, beta) + 1; // comment\n";
    let medium = line.repeat((100 * 1024) / line.len());
    let medium_tokens = h.highlight(rust, &medium);
    assert!(!medium_tokens.is_empty());
    let grown = h.heap_bytes();
    assert!(grown > base, "expected medium file to grow buffer above {base}, got {grown}");
    assert!(grown <= KEEP_PAGES * PAGE, "expected medium file <= 2 MiB keep ceiling, got {grown}");

    // shrink_idle drops the grown linear memory back to zero and is idempotent.
    h.shrink_idle();
    assert_eq!(h.heap_bytes(), 0);
    h.shrink_idle();
    assert_eq!(h.heap_bytes(), 0);

    // Subsequent highlight re-initializes lazily with identical tokens and baseline memory.
    assert_eq!(h.highlight(rust, small), small_tokens);
    assert_eq!(h.heap_bytes(), base);
    assert_eq!(h.highlight(rust, &medium), medium_tokens);
}

#[test]
fn highlighter_releases_memory_above_keep_pages() {
    let rust = Lang::from_name("rust").unwrap();
    let mut h = Highlighter::new();

    // Dense source whose Wasm linear memory exceeds KEEP_PAGES * PAGE (2 MiB).
    let line = "a+b+c+d+e+f+g+h+i+j+k+l+m+n+o+p+\n";
    let huge = line.repeat(12_000);
    let tokens = h.highlight(rust, &huge);
    assert!(!tokens.is_empty());
    assert_eq!(
        h.heap_bytes(),
        0,
        "buffer exceeding KEEP_PAGES ({} MiB) must be released after highlight",
        (KEEP_PAGES * PAGE) >> 20
    );

    let after = h.highlight(rust, "let ok = true;");
    assert!(!after.is_empty());
    assert!(h.heap_bytes() > 0 && h.heap_bytes() <= KEEP_PAGES * PAGE);
}

const BLOOD_SHOWCASE: &str = r#"//! Module inner doc comment
/// Algebraic effect handler in Blood 🎉
/* Outer block /* nested /* deep */ inner */ still outer */
@derive(Clone, Debug)
#[inline]
pub effect Console {
    fn print(msg: &str) -> void;
}

pub fn greet<'a, 'b>(name: &'a str, alt: &'b [u8], count: u32) -> Option<&'a str> {
    const MAX_RETRIES: usize = 0xFF_00;
    let mask = 0b1010_0101 + 0o755 + 3.14 + 1e-9 + 64usize;
    if count == 0 {
        return None;
    }
    let ch = 'x';
    let nl = '\n';
    let banner = "hello\n\u{1F389}\"done";
    let multi = """
        line one \t
        line two
    """;
    let raw = `template
        body`;
    'outer: loop {
        if true && !false {
            break 'outer;
        }
    }
    let field_ok = self.handle + item.type;
    handle {
        perform Console.print(banner);
        format!(banner);
        alloc::<GrowTrack>(mask);
        Some(name)
    } with Console {
        print(m) => resume(Ok(m))
    }
}
"#;

#[test]
fn auto_tables_are_strictly_sorted() {
    fn check_sorted(name: &str, list: &[&str]) {
        for pair in list.windows(2) {
            assert!(pair[0] < pair[1], "{name} out of order: {:?} >= {:?}", pair[0], pair[1]);
        }
    }
    check_sorted("PLAIN_TAGS", &auto::PLAIN_TAGS);
    check_sorted("CONTROL_KEYWORDS", &auto::CONTROL_KEYWORDS);
    check_sorted("BUILTIN_CONSTANTS", &auto::BUILTIN_CONSTANTS);
    check_sorted("KEYWORDS", &auto::KEYWORDS);
    check_sorted("BUILTIN_TYPES", &auto::BUILTIN_TYPES);
    check_sorted("PREPROC_DIRECTIVES", &auto::PREPROC_DIRECTIVES);
}

#[test]
fn lang_auto_resolution_preserves_dedicated_lexers_and_plain_tags() {
    assert_eq!(Lang::AUTO.name(), "auto");
    assert_ne!(Lang::AUTO, Lang::PLAIN);
    assert!(!Lang::all().any(|l| l == Lang::AUTO), "Lang::all() lists only the 80 Highlights lexers");
    assert!(!Lang::aliases().any(|(_, l)| l == Lang::AUTO));
    assert_eq!(Lang::from_name("blood"), None);
    assert_eq!(Lang::from_name("auto"), None);

    // Dedicated Pierre wasm lexers take priority over Lang::AUTO.
    for dedicated in ["rust", "RS", "typescript", "ts", "python", "c++", "wgsl", "jl", "sol"] {
        let expected = Lang::from_name(dedicated).unwrap();
        assert_ne!(expected, Lang::PLAIN);
        assert_ne!(expected, Lang::AUTO);
        assert_eq!(Lang::from_name_or_auto(dedicated), expected, "{dedicated}");
    }

    // Empty and explicit non-code/plain tags stay Lang::PLAIN.
    for plain in [
        "", "   ", "plain", "PLAIN", "plaintext", "text", "txt", "TEXT", "log", "logs", "csv",
        "tsv", "raw", "none", "output", "ansi", "ascii", "stdout", "stderr", "nohighlight",
        "no-highlight", "off",
    ] {
        assert_eq!(Lang::from_name_or_auto(plain), Lang::PLAIN, "{plain:?} must resolve to PLAIN");
    }

    // Any other non-empty code tag resolves to Lang::AUTO.
    for code_tag in [
        "blood", "BLOOD", " blood ", "mojo", "odin", "lean", "prisma", "cue", "nu", "v", "kdl",
        "ron", "wit", "capnp", "luau", "move", "purs", "raku", "templ", "auto", "AUTO",
    ] {
        assert_eq!(Lang::from_name_or_auto(code_tag), Lang::AUTO, "{code_tag:?} must resolve to AUTO");
    }
}

#[test]
fn blood_showcase_highlights_effects_lifetimes_nested_comments_and_escapes() {
    let mut h = Highlighter::new();
    let runs = h.highlight(Lang::AUTO, BLOOD_SHOWCASE);
    assert_eq!(h.heap_bytes(), 0, "Lang::AUTO must not allocate WebAssembly linear memory");
    assert!(!runs.is_empty());

    // Every token range must be non-empty, sorted, non-overlapping, on UTF-8 char boundaries,
    // and never span a line break.
    let mut prev_end = 0usize;
    for (range, tok) in &runs {
        assert!(range.start < range.end && range.end <= BLOOD_SHOWCASE.len());
        assert!(range.start >= prev_end, "overlapping run {range:?}");
        assert!(BLOOD_SHOWCASE.is_char_boundary(range.start));
        assert!(BLOOD_SHOWCASE.is_char_boundary(range.end));
        assert!(!BLOOD_SHOWCASE[range.clone()].contains(['\n', '\r']), "run crossed line end: {range:?}");
        assert_ne!(*tok, Token::NONE);
        prev_end = range.end;
    }

    let pairs: Vec<(&str, &str)> =
        runs.iter().map(|(r, t)| (&BLOOD_SHOWCASE[r.clone()], t.name())).collect();
    let has = |snippet: &str, kind: &str| pairs.iter().any(|&(s, k)| s == snippet && k == kind);

    // Doc comments & nested block comments (`still outer` stays inside the outer block comment).
    assert!(has("//! Module inner doc comment", "comment.doc"));
    assert!(has("/// Algebraic effect handler in Blood 🎉", "comment.doc"));
    assert!(has("/* Outer block /* nested /* deep */ inner */ still outer */", "comment"));
    assert!(!pairs.iter().any(|&(s, _)| s == "still" || s == "outer"));

    // Attributes, Blood effect keywords, control keywords, builtin constants.
    assert!(has("@derive", "attribute"));
    assert!(has("#[inline]", "attribute"));
    for kw in ["pub", "effect", "fn", "const", "let", "with"] {
        assert!(has(kw, "keyword"), "expected keyword {kw:?} in {pairs:?}");
    }
    for ctrl in ["if", "return", "loop", "break", "handle", "perform", "resume"] {
        assert!(has(ctrl, "keyword.control"), "expected keyword.control {ctrl:?} in {pairs:?}");
    }
    for builtin in ["None", "Some", "Ok", "true", "false"] {
        assert!(has(builtin, "constant.builtin"), "expected constant.builtin {builtin:?}");
    }

    // Lifetimes & labels never leak into unterminated strings, even with 3 lifetimes on one line!
    assert_eq!(pairs.iter().filter(|&&(s, k)| s == "'a" && k == "label").count(), 3);
    assert_eq!(pairs.iter().filter(|&&(s, k)| s == "'b" && k == "label").count(), 2);
    assert_eq!(pairs.iter().filter(|&&(s, k)| s == "'outer" && k == "label").count(), 2);

    // Char literals, string escapes, numbers, constants, types, and function calls.
    assert!(has("'x'", "string"));
    assert!(has("\\n", "string.escape"));
    assert!(has("\\n\\u{1F389}\\\"", "string.escape"));
    for num in ["0xFF_00", "0b1010_0101", "0o755", "3.14", "1e-9", "64usize", "0"] {
        assert!(has(num, "number"), "expected number {num:?} in {pairs:?}");
    }
    assert!(has("MAX_RETRIES", "constant"));
    for ty in ["Clone", "Debug", "Console", "Option", "GrowTrack", "str", "u8", "u32", "usize", "void"] {
        assert!(has(ty, "type"), "expected type {ty:?} in {pairs:?}");
    }
    for func in ["greet", "print", "format", "alloc"] {
        assert!(has(func, "function"), "expected function {func:?} in {pairs:?}");
    }

    // Member access `.handle` and `.type` after `.` must not falsely trigger keywords.
    assert!(!has("type", "keyword"));

    // Additional universal syntax forms: `#` comments vs `#![...]` / `#include` / `#00ff00`, `--` comments vs `x--`.
    let extra = "#![forbid(unsafe_code)]\n#include <stdio.h>\nlet tint = #00ff00; # python comment\nx-- + 1 -- lean comment\nlet v = $env;\n";
    let ep: Vec<(&str, &str)> = h
        .highlight(Lang::AUTO, extra)
        .into_iter()
        .map(|(r, t)| (&extra[r], t.name()))
        .collect();
    assert!(ep.contains(&("#![forbid(unsafe_code)]", "attribute")));
    assert!(ep.contains(&("#include", "preproc")));
    assert!(ep.contains(&("#00ff00", "number")));
    assert!(ep.contains(&("# python comment", "comment")));
    assert!(ep.contains(&("--", "operator")), "postfix x-- must stay operator: {ep:?}");
    assert!(ep.contains(&("-- lean comment", "comment")));
    assert!(ep.contains(&("$env", "variable")));
}

#[test]
fn auto_session_parity_incremental_edits_subline_budgets_utf8_and_memory() {
    let mut oneshot = Highlighter::new();
    let want = oneshot.highlight(Lang::AUTO, BLOOD_SHOWCASE);

    // 1. Exact parity even under 1-byte sub-line preemption (`StepBudget::new(1, 1)`).
    let mut byte_stepped = HighlightSession::new(Lang::AUTO, BLOOD_SHOWCASE);
    assert!(byte_stepped.is_pending());
    assert!(byte_stepped.memory_bytes() > 0 && byte_stepped.memory_bytes() < 32 * 1024);
    let mut saw_mid_line = false;
    while byte_stepped.is_pending() {
        let _ = byte_stepped.step(0..byte_stepped.line_count(), StepBudget::new(1, 1));
        if matches!(byte_stepped.phase(), SessionPhase::Pending { mid_line: true, .. }) {
            saw_mid_line = true;
        }
    }
    assert!(saw_mid_line, "1-byte step budget must exercise mid-line preemption");
    assert_eq!(byte_stepped.doc_tokens_in_lines(0..byte_stepped.line_count()), want);
    assert_eq!(byte_stepped.text(), BLOOD_SHOWCASE);

    // 2. CRLF and standalone CR parity.
    let crlf = BLOOD_SHOWCASE.replace('\n', "\r\n");
    let mut s_crlf = HighlightSession::new(Lang::AUTO, &crlf);
    s_crlf.flush();
    assert_eq!(s_crlf.doc_tokens_in_lines(0..s_crlf.line_count()), oneshot.highlight(Lang::AUTO, &crlf));
    assert_eq!(s_crlf.text(), crlf);

    // 3. Incremental nested `/*` block-comment edit, stale pending runs, and early convergence.
    let mut body = String::new();
    for i in 0..80 {
        body.push_str(&format!("pub fn item_{i}(x: u32) -> u32 {{ x + {i} }}\n"));
    }
    let mut session = HighlightSession::new(Lang::AUTO, &body);
    session.flush();
    let l10_ready = session.line_tokens(10).unwrap().runs;
    assert!(!l10_ready.is_empty());

    // Local non-multiline edit on line 2: untouched line 10 keeps stale tokens while Pending,
    // and stepping 1 line converges lines 2..81 immediately without re-lexing lines 3..80!
    let rep = session
        .apply_edit(SessionEdit::from_line_bytes(LineBytePos::new(2, 7), LineBytePos::new(2, 13), "renamed"))
        .unwrap();
    assert!(rep.changed && rep.next_pending_line == Some(2));
    assert_eq!(session.line_tokens(2).unwrap().runs, Vec::new(), "edited line clears stale runs");
    assert_eq!(session.line_tokens(10).unwrap().runs, l10_ready, "untouched pending line keeps stale runs");
    let step1 = session.step(0..10, StepBudget::lines(1));
    assert_eq!(step1.lines_processed, 1);
    assert!(!step1.pending, "non-state-changing edit must converge immediately");
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        oneshot.highlight(Lang::AUTO, &session.text())
    );

    // Opening `/*` at byte 0 turns the entire file into a comment; closing `*/` on line 1 restores code.
    session.apply_byte_edit(0..0, "/* ").unwrap();
    session.flush();
    assert!(
        session.line_tokens(40).unwrap().runs.iter().all(|(_, t)| t.name() == "comment"),
        "unclosed `/*` must propagate comment state downstream"
    );
    let end_l0 = session.line_byte_len(0).unwrap();
    session
        .apply_edit(SessionEdit::from_line_bytes(LineBytePos::new(0, end_l0), LineBytePos::new(0, end_l0), " */"))
        .unwrap();
    session.flush();
    let full = session.text();
    assert_eq!(session.doc_tokens_in_lines(0..session.line_count()), oneshot.highlight(Lang::AUTO, &full));

    // 4. Oversized line reports Plain while propagating multiline `/*`, and `set_config(None)` reveals runs.
    let long_comment_open = format!("let x = {}0; /* open\nstill comment */ pub fn after() {{}}\n", "1 + ".repeat(80));
    let mut capped = HighlightSession::with_config(
        Lang::AUTO,
        &long_comment_open,
        SessionConfig::new().with_max_line_bytes(Some(128)),
    );
    capped.flush();
    assert_eq!(capped.line_status(0), Some(LineStatus::Plain));
    assert!(capped.line_tokens(0).unwrap().runs.is_empty());
    assert_eq!(capped.line_tokens(1).unwrap().runs[0].1.name(), "comment");
    capped.set_config(SessionConfig::new().with_max_line_bytes(None));
    assert_eq!(capped.line_status(0), Some(LineStatus::Ready));
    assert_eq!(
        capped.doc_tokens_in_lines(0..capped.line_count()),
        oneshot.highlight(Lang::AUTO, &long_comment_open)
    );

    // 5. Evict drops memory_bytes to exact 0.
    capped.evict();
    assert!(capped.is_evicted());
    assert_eq!(capped.memory_bytes(), 0);
}
