use super::*;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
#[test]
fn a_fresh_module_keeps_nothing_above_its_first_page() {
    let w = Wasm::new_patched();
    assert_eq!(w.input_ptr() as u32 as usize, INPUT);
    assert!(w.mem[INPUT..].iter().all(|&b| b == 0));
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

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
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

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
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
    fn check_sorted(name: &str, list: auto::KwSet) {
        for pair in list.iter().collect::<Vec<_>>().windows(2) {
            assert!(pair[0] < pair[1], "{name} out of order: {:?} >= {:?}", pair[0], pair[1]);
        }
    }
    check_sorted("PLAIN_TAGS", auto::PLAIN_TAGS);
    check_sorted("CONTROL_KEYWORDS", auto::CONTROL_KEYWORDS);
    check_sorted("BUILTIN_CONSTANTS", auto::BUILTIN_CONSTANTS);
    check_sorted("KEYWORDS", auto::KEYWORDS);
    check_sorted("BUILTIN_TYPES", auto::BUILTIN_TYPES);
    check_sorted("PREPROC_DIRECTIVES", auto::PREPROC_DIRECTIVES);
}

#[test]
fn lang_auto_resolution_preserves_dedicated_lexers_and_plain_tags() {
    assert_eq!(Lang::AUTO.name(), "auto");
    assert_ne!(Lang::AUTO, Lang::PLAIN);
    assert_eq!(Lang::all().count(), 186, "Lang::all() lists only the 186 active Highlights lexers");
    assert!(!Lang::all().any(|l| l == Lang::AUTO), "Lang::all() lists only the 186 active Highlights lexers");
    assert!(!Lang::aliases().any(|(_, l)| l == Lang::AUTO));
    assert_eq!(Lang::from_name("blood"), Some(Lang::BLOOD));
    assert_eq!(Lang::from_name("capnp"), None);
    assert_eq!(Lang::from_name("auto"), None);

    // Dedicated Pierre wasm lexers take priority over Lang::AUTO.
    for dedicated in [
        "rust", "RS", "typescript", "ts", "python", "c++", "wgsl", "jl", "sol",
        "twig", "bsl", "1c", "jinja", "liquid", "blade", "hbs", "haml", "pug",
        "mojo", "odin", "lean", "prisma", "cue", "nu", "v", "kdl", "ron", "wit",
        "luau", "move", "raku", "templ", "log", "csv", "tsv", "org", "blood", "BLOOD",
    ] {
        let expected = Lang::from_name(dedicated).unwrap();
        assert_ne!(expected, Lang::PLAIN);
        assert_ne!(expected, Lang::AUTO);
        assert_eq!(Lang::from_name_or_auto(dedicated), expected, "{dedicated}");
    }

    // Empty and explicit non-code/plain/math/terminal tags without a dedicated lexer stay Lang::PLAIN.
    for plain in [
        "", "   ", "plain", "PLAIN", "plaintext", "text", "txt", "TEXT", "logs",
        "raw", "none", "output", "ansi", "ascii", "stdout", "stderr", "nohighlight",
        "no-highlight", "off", "math", "MATH", "terminal", "TERMINAL", "rst", "RST",
        "restructuredtext", "RESTRUCTUREDTEXT", "asciidoc", "ASCIIDOC", "adoc", "ADOC", "imba",
        "IMBA", "marko", "MARKO",
    ] {
        assert_eq!(Lang::from_name_or_auto(plain), Lang::PLAIN, "{plain:?} must resolve to PLAIN");
    }

    // Any other non-empty code tag resolves to Lang::AUTO.
    for code_tag in [
        "capnp", "CAPNP", " capnp ", "purs", "jison", "soy", "wy", "auto", "AUTO",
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

fn assert_valid_auto_runs(src: &str, runs: &[(Range<usize>, Token)]) {
    let mut prev_end = 0usize;
    for (range, tok) in runs {
        assert!(range.start < range.end && range.end <= src.len(), "bad range {range:?}");
        assert!(range.start >= prev_end, "overlapping run {range:?} after {prev_end}");
        assert!(src.is_char_boundary(range.start) && src.is_char_boundary(range.end));
        assert!(!src[range.clone()].contains(['\n', '\r']), "run crossed line end: {range:?}");
        assert_ne!(*tok, Token::NONE);
        prev_end = range.end;
    }
}

#[test]
fn auto_adversarial_100kb_single_lines_run_linearly_and_respect_max_bytes() {
    let mut sq = String::with_capacity(100_001);
    sq.push('\'');
    for _ in 0..50_000 {
        sq.push_str("\\'");
    }
    let cases = [
        ("unclosed_hash_attr", "#[".repeat(50_000)),
        ("nested_hash_attr_tail", format!("{}]", "#[".repeat(200)).repeat(250)),
        ("raw_str_spaces", "r#\"\" ".repeat(20_000)),
        ("raw_str_tight", "r#\"".repeat(33_333)),
        ("unclosed_sq_escapes", sq),
        ("lifetimes_before_char", format!("{}'x'", "'a \\'b ".repeat(14_000))),
    ];

    let mut oneshot = Highlighter::new();
    for (label, line) in &cases {
        assert!(line.len() >= 98_000, "{label}: len {}", line.len());
        let _ = auto::take_scan_ops();
        let want = oneshot.highlight(Lang::AUTO, line);
        let oneshot_ops = auto::take_scan_ops();
        assert!(
            oneshot_ops <= line.len() * 6,
            "{label}: one-shot performed {oneshot_ops} scan ops for {} B (expected O(n))",
            line.len()
        );
        assert!(!want.is_empty(), "{label}: expected non-empty runs");
        assert_valid_auto_runs(line, &want);

        let mut session = HighlightSession::with_config(
            Lang::AUTO,
            line,
            SessionConfig::new().with_max_line_bytes(None),
        );
        let _ = auto::take_scan_ops();
        let mut steps = 0usize;
        while session.is_pending() {
            let r = session.step(0..1, StepBudget::new(1, 2_048));
            assert!(
                r.bytes_processed <= 2_048 + 520,
                "{label}: step {steps} processed {} bytes (> budget)",
                r.bytes_processed
            );
            steps += 1;
            assert!(steps <= (line.len() / 1_024) + 8, "{label}: too many steps ({steps})");
        }
        let session_ops = auto::take_scan_ops();
        assert!(
            session_ops <= line.len() * 6,
            "{label}: budgeted session performed {session_ops} scan ops for {} B (expected O(n))",
            line.len()
        );
        assert!(steps >= 40, "{label}: expected sub-line budget preemption (>= 40 steps), got {steps}");
        assert_eq!(session.doc_tokens_in_lines(0..1), want, "{label}: budgeted parity");
    }
}

#[test]
fn auto_multiline_raw_strings_highlight_and_reconverge_across_incremental_edits() {
    assert!(size_of::<auto::LineState>() <= 2);

    let src = concat!(
        "pub const SHADER: &str = r#\"\n",
        "    let inner = \"not closed \\\" here\";\n",
        "    fn still_string() {}\n",
        "\"#;\n",
        "pub const NESTED: &str = r##\"line 1 \"# still raw\n",
        "line 2 \\\"\"##;\n",
        "pub fn after_raw(x: u32) -> u32 { x + 1 }\n",
    );
    let mut h = Highlighter::new();
    let want = h.highlight(Lang::AUTO, src);
    assert_valid_auto_runs(src, &want);

    let pairs: Vec<(&str, &str)> =
        want.iter().map(|(r, t)| (&src[r.clone()], t.name())).collect();
    assert!(pairs.contains(&("r#\"", "string")));
    assert!(pairs.contains(&("    let inner = \"not closed \\\" here\";", "string")));
    assert!(pairs.contains(&("    fn still_string() {}", "string")));
    assert!(pairs.contains(&("\"#", "string")));
    assert!(pairs.contains(&("r##\"line 1 \"# still raw", "string")));
    assert!(pairs.contains(&("line 2 \\\"\"##", "string")));
    assert!(pairs.contains(&("after_raw", "function")));
    assert!(!pairs.iter().any(|&(_, k)| k == "string.escape"), "raw strings have no backslash escapes");

    // 1-byte sub-line preemption parity across `r#" ... "#` and `r##" ... "##`.
    let mut byte_stepped = HighlightSession::new(Lang::AUTO, src);
    while byte_stepped.is_pending() {
        let _ = byte_stepped.step(0..byte_stepped.line_count(), StepBudget::new(1, 1));
    }
    assert_eq!(byte_stepped.doc_tokens_in_lines(0..byte_stepped.line_count()), want);

    // Incremental edits: deleting `"#` on line 3 spills RawDoubleQuote{1} through `after_raw`
    // (remember `r##"..."##` contains `"#` on line 4 which closes 1-hash raw string! So test on a
    // clean single-block doc as well).
    let doc = "let s = r#\"\nalpha\n\"#;\npub fn tail() -> u32 { 7 }\n";
    let mut s = HighlightSession::new(Lang::AUTO, doc);
    s.flush();
    assert!(s.line_tokens(3).unwrap().runs.iter().any(|(_, t)| t.name() == "keyword"));

    // Delete closing `"#` on line 2 -> line 3 becomes `string`.
    s.apply_edit(SessionEdit::from_line_bytes(LineBytePos::new(2, 0), LineBytePos::new(2, 2), "")).unwrap();
    s.flush();
    assert_eq!(s.doc_tokens_in_lines(0..s.line_count()), h.highlight(Lang::AUTO, &s.text()));
    assert!(s.line_tokens(3).unwrap().runs.iter().all(|(_, t)| t.name() == "string"));

    // Re-insert closing `"#` on line 2 -> line 3 reconverges to code.
    s.apply_edit(SessionEdit::from_line_bytes(LineBytePos::new(2, 0), LineBytePos::new(2, 0), "\"#")).unwrap();
    s.flush();
    assert_eq!(s.text(), doc);
    assert_eq!(s.doc_tokens_in_lines(0..s.line_count()), h.highlight(Lang::AUTO, doc));

    // Delete opening `r#"` on line 0 (replace with `0`) -> `alpha` on line 1 is no longer `string`.
    s.apply_edit(SessionEdit::from_line_bytes(LineBytePos::new(0, 8), LineBytePos::new(0, 11), "0")).unwrap();
    s.flush();
    assert_eq!(s.doc_tokens_in_lines(0..s.line_count()), h.highlight(Lang::AUTO, &s.text()));
    assert!(s.line_tokens(1).unwrap().runs.is_empty());
}

#[test]
fn auto_adjacent_single_quoted_strings_lifetimes_char_literals_and_dash_doc_comments() {
    let mut h = Highlighter::new();
    let tok_pairs = |h: &mut Highlighter, s: &str| -> Vec<(String, &'static str)> {
        let runs = h.highlight(Lang::AUTO, s);
        assert_valid_auto_runs(s, &runs);
        runs.into_iter().map(|(r, t)| (s[r].to_owned(), t.name())).collect()
    };

    // Adjacent single-quoted strings without spaces after comma (`','` between them).
    for (src, s1, s2) in [
        ("['hello world','foo']", "'hello world'", "'foo'"),
        ("INSERT INTO t VALUES ('hello world','foo');", "'hello world'", "'foo'"),
        ("['a b','foo']", "'a b'", "'foo'"),
        ("['hello!',';']", "'hello!'", "';'"),
    ] {
        let p = tok_pairs(&mut h, src);
        assert!(p.iter().any(|(s, k)| s == s1 && *k == "string"), "{src}: missing {s1} in {p:?}");
        assert!(p.iter().any(|(s, k)| s == s2 && *k == "string"), "{src}: missing {s2} in {p:?}");
        assert!(p.iter().any(|(s, k)| s == "," && *k == "punctuation.delimiter"), "{src}: {p:?}");
        assert!(!p.iter().any(|(_, k)| *k == "label"), "{src}: false lifetime in {p:?}");
    }

    // Real Rust/Blood lifetimes (`'a`, `'static`, `'outer`) alongside char literals (`'x'`, `','`, `b'x'`).
    let rust_like =
        "pub fn split<'a, 'static>(s: &'a str) -> char { 'outer: loop { break 'outer; } let sep = ','; let c = 'x'; let bch = b'z'; c }";
    let rp = tok_pairs(&mut h, rust_like);
    assert_eq!(rp.iter().filter(|(s, k)| s == "'a" && *k == "label").count(), 2, "{rp:?}");
    assert_eq!(rp.iter().filter(|(s, k)| s == "'static" && *k == "label").count(), 1, "{rp:?}");
    assert_eq!(rp.iter().filter(|(s, k)| s == "'outer" && *k == "label").count(), 2, "{rp:?}");
    assert!(rp.iter().any(|(s, k)| s == "','" && *k == "string"), "{rp:?}");
    assert!(rp.iter().any(|(s, k)| s == "'x'" && *k == "string"), "{rp:?}");
    assert!(rp.iter().any(|(s, k)| s == "b'z'" && *k == "string"), "{rp:?}");

    // Lean / Ada / Haskell `--!` and `--|` doc comments vs `--` comments and `--` operators.
    let dash_src = "--! Lean module doc\n--| Haddock doc\n-- regular comment\nx-- + --y\n";
    let dp = tok_pairs(&mut h, dash_src);
    assert!(dp.iter().any(|(s, k)| s == "--! Lean module doc" && *k == "comment.doc"), "{dp:?}");
    assert!(dp.iter().any(|(s, k)| s == "--| Haddock doc" && *k == "comment.doc"), "{dp:?}");
    assert!(dp.iter().any(|(s, k)| s == "-- regular comment" && *k == "comment"), "{dp:?}");
    assert!(!dp.iter().any(|(s, _)| s.starts_with("--y")), "prefix --y must not be comment: {dp:?}");
}

#[test]
fn auto_apply_edits_coalesces_cr_and_lf_when_emptying_middle_line() {
    let assert_auto_session_eq = |got: &mut HighlightSession, want: &mut HighlightSession, ctx: &str| {
        assert_eq!(got.text(), want.text(), "{ctx}: text");
        assert_eq!(got.byte_len(), want.byte_len(), "{ctx}: byte_len");
        assert_eq!(got.line_count(), want.line_count(), "{ctx}: line_count");
        let lc = want.line_count();
        for line in 0..lc {
            assert_eq!(got.line_text(line), want.line_text(line), "{ctx}: line_text({line})");
            assert_eq!(got.line_ending(line), want.line_ending(line), "{ctx}: line_ending({line})");
            assert_eq!(
                got.line_byte_offset(line),
                want.line_byte_offset(line),
                "{ctx}: line_byte_offset({line})"
            );
            assert_eq!(
                got.line_utf16_len(line),
                want.line_utf16_len(line),
                "{ctx}: line_utf16_len({line})"
            );
            let (glt, wlt) = (got.line_tokens(line).unwrap(), want.line_tokens(line).unwrap());
            assert_eq!((glt.status, glt.runs), (wlt.status, wlt.runs), "{ctx}: line_tokens({line})");
        }
        assert_eq!(
            got.doc_tokens_in_lines(0..lc),
            want.doc_tokens_in_lines(0..lc),
            "{ctx}: doc_tokens"
        );
    };

    let mut fresh = HighlightSession::new(Lang::AUTO, "a\r\nb");
    fresh.flush();
    assert_eq!(fresh.line_count(), 2);
    assert_eq!(fresh.line_ending(0), Some(LineEnding::Crlf));
    assert_eq!(fresh.line_ending(1), Some(LineEnding::None));

    // 1. Delete `"X"` from `"a\rX\nb"` via `SessionEdit::from_line_bytes`.
    let mut by_bytes = HighlightSession::new(Lang::AUTO, "a\rX\nb");
    by_bytes.flush();
    let r_bytes = by_bytes
        .apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(1, 0),
            LineBytePos::new(1, 1),
            "",
        ))
        .unwrap();
    assert!(r_bytes.changed);
    by_bytes.flush();
    assert_auto_session_eq(&mut by_bytes, &mut fresh, "from_line_bytes");

    // 2. Delete `"X"` from `"a\rX\nb"` via `SessionEdit::from_utf16`.
    let mut by_utf16 = HighlightSession::new(Lang::AUTO, "a\rX\nb");
    by_utf16.flush();
    let r_utf16 = by_utf16
        .apply_edit(SessionEdit::from_utf16(Utf16Pos::new(1, 0), Utf16Pos::new(1, 1), ""))
        .unwrap();
    assert!(r_utf16.changed);
    by_utf16.flush();
    assert_auto_session_eq(&mut by_utf16, &mut fresh, "from_utf16");

    // 3. Deleting `"/*"` on the middle line coalesces `\r\n` AND invalidates downstream comment state.
    let mut fresh_code = HighlightSession::new(Lang::AUTO, "pub fn a() {}\r\npub fn b() {}");
    fresh_code.flush();
    let mut comment_mid = HighlightSession::new(Lang::AUTO, "pub fn a() {}\r/*\npub fn b() {}");
    comment_mid.flush();
    assert_eq!(comment_mid.line_tokens(2).unwrap().runs[0].1.name(), "comment");
    comment_mid
        .apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(1, 0),
            LineBytePos::new(1, 2),
            "",
        ))
        .unwrap();
    comment_mid.flush();
    assert_auto_session_eq(&mut comment_mid, &mut fresh_code, "state_reconverge_after_crlf_coalesce");

    // 4. Multi-edit batch touching line 0 AND emptying line 1 between Cr and Lf.
    let mut batch = HighlightSession::new(Lang::AUTO, "z\rX\nb");
    batch.flush();
    let rep_batch = batch
        .apply_edits(&[
            SessionEdit::from_line_bytes(LineBytePos::new(0, 0), LineBytePos::new(0, 1), "a"),
            SessionEdit::from_line_bytes(LineBytePos::new(1, 0), LineBytePos::new(1, 1), ""),
        ])
        .unwrap();
    assert!(rep_batch.changed);
    assert_eq!(rep_batch.line_changes, vec![LineChange { old_lines: 0..2, new_lines: 0..1 }]);
    batch.flush();
    assert_auto_session_eq(&mut batch, &mut fresh, "batch_edit_coalesce");
}

#[test]
fn standalone_highlight_session_tracks_heap_gauge_and_ungauged_skips_it() {
    use crate::session::HIGHLIGHTS_GAUGE;

    assert_eq!(HIGHLIGHTS_GAUGE.name(), "rune.highlights");
    assert_eq!(HIGHLIGHTS_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut session = HighlightSession::new(Lang::from_name("rust").unwrap(), "fn main() { let x = 1; }\n");
    let expected = session.rust_heap_bytes();
    assert!(expected > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(session.leased_bytes(), expected);
        assert!(HIGHLIGHTS_GAUGE.get() >= expected as i64);
    }

    session.flush();
    if procwatch::gauges_enabled() {
        assert_eq!(session.leased_bytes(), session.rust_heap_bytes());
    }

    session.evict();
    assert_eq!(session.memory_bytes(), 0);
    assert_eq!(session.leased_bytes(), 0);

    // Host-wrapped ungauged sessions report 0 on HIGHLIGHTS_GAUGE to avoid double-counting.
    let ungauged = HighlightSession::with_config_ungauged(
        Lang::from_name("rust").unwrap(),
        "let a = 1;\n",
        SessionConfig::default(),
    );
    assert!(ungauged.memory_bytes() > 0);
    assert_eq!(ungauged.leased_bytes(), 0);
}

#[test]
fn twig_and_bsl_highlight_with_dedicated_lexers() {
    let twig = Lang::from_name("twig").expect("twig lexer");
    let bsl = Lang::from_name("bsl").expect("bsl lexer");
    assert_eq!(Lang::from_name("1c"), Some(bsl));

    let twig_src = "{% for item in items %}{{ item.name }}{% endfor %}\n";
    let bsl_src = "Процедура Тест()\n    Сообщить(\"Привет\");\nКонецПроцедуры\n";

    let mut h = Highlighter::new();
    let twig_runs = h.highlight(twig, twig_src);
    let bsl_runs = h.highlight(bsl, bsl_src);
    // RECORDS coalesces trailing whitespace into the preceding token run.
    assert!(twig_runs.iter().any(|(r, t)| twig_src[r.clone()].trim() == "for" && t.name().starts_with("keyword")));
    assert!(bsl_runs.iter().any(|(r, t)| bsl_src[r.clone()].trim() == "Процедура" && t.name().starts_with("keyword")));

    let mut twig_session = HighlightSession::new(twig, twig_src);
    twig_session.flush();
    assert_eq!(twig_session.doc_tokens_in_lines(0..twig_session.line_count()), twig_runs);

    let mut bsl_session = HighlightSession::new(bsl, bsl_src);
    bsl_session.flush();
    assert_eq!(bsl_session.doc_tokens_in_lines(0..bsl_session.line_count()), bsl_runs);
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
#[test]
fn generated_highlights_matches_vendored_wasm_and_translator() {
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};

    const EXPECTED_GENERATED_INC_SHA256: &str = "1134076692942ff3c1f1cc73ad3d9e9b13a3c0d24d5f07c33496112b6e79ba56";
    const EXPECTED_CODEGEN_TREE_SHA256: &str = "cae9918c78d68f616748fc72a672403cb066501e3fc032e1af1ed012f067cccf";

    fn sha256_hex(data: &[u8]) -> String {
        #[rustfmt::skip]
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let bit_len = (data.len() as u64).wrapping_mul(8);
        let mut msg = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
        msg.extend_from_slice(data);
        msg.push(0x80);
        msg.resize((msg.len() + 8).next_multiple_of(64) - 8, 0);
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.as_chunks::<64>().0 {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    chunk[4 * i],
                    chunk[4 * i + 1],
                    chunk[4 * i + 2],
                    chunk[4 * i + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                (hh, g, f, e, d, c, b, a) =
                    (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
            }
            for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
                *slot = slot.wrapping_add(delta);
            }
        }
        let mut out = String::with_capacity(64);
        for b in h.iter().flat_map(|word| word.to_be_bytes()) {
            write!(out, "{b:02x}").ok();
        }
        out
    }

    fn read_lf(path: &Path) -> Vec<u8> {
        let mut bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        bytes.retain(|&b| b != b'\r');
        bytes
    }

    fn collect_files(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
        for entry in entries {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let ft = entry.file_type().expect("file_type");
            if ft.is_dir() {
                collect_files(base, &path, out);
            } else if ft.is_file() {
                let rel = path.strip_prefix(base).expect("strip prefix").to_string_lossy().replace('\\', "/");
                out.push(rel);
            }
        }
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let wasm = std::fs::read(root.join("vendor/highlights.wasm")).expect("read highlights.wasm");
    assert_eq!(
        wasm.len(),
        GENERATED_WASM_LEN,
        "vendor/highlights.wasm length changed; regenerate src/generated_highlights.rs.inc (see header comment)"
    );
    assert_eq!(
        sha256_hex(&wasm),
        GENERATED_WASM_SHA256,
        "vendor/highlights.wasm digest changed; regenerate src/generated_highlights.rs.inc (see header comment)"
    );

    let codegen_dir = root.join("codegen");
    let translator = read_lf(&codegen_dir.join("translate.rs"));
    assert_eq!(
        sha256_hex(&translator),
        GENERATED_TRANSLATE_SHA256,
        "codegen/translate.rs digest changed; regenerate src/generated_highlights.rs.inc (see header comment)"
    );

    let mut codegen_files = Vec::new();
    collect_files(&codegen_dir, &codegen_dir, &mut codegen_files);
    codegen_files.sort_unstable();
    let mut tree_buf = Vec::new();
    for rel in &codegen_files {
        tree_buf.extend_from_slice(rel.as_bytes());
        tree_buf.push(0);
        tree_buf.extend_from_slice(&read_lf(&codegen_dir.join(rel)));
        tree_buf.push(0);
    }
    assert_eq!(
        sha256_hex(&tree_buf),
        EXPECTED_CODEGEN_TREE_SHA256,
        "codegen/ tree changed ({codegen_files:?}); regenerate src/generated_highlights.rs.inc and update EXPECTED_CODEGEN_TREE_SHA256"
    );

    let generated_inc = read_lf(&root.join("src/generated_highlights.rs.inc"));
    assert_eq!(
        sha256_hex(&generated_inc),
        EXPECTED_GENERATED_INC_SHA256,
        "src/generated_highlights.rs.inc digest changed; regenerate from vendor/highlights.wasm (see header comment) and update EXPECTED_GENERATED_INC_SHA256"
    );
}

#[test]
fn disabled_lexers_are_plain_and_do_not_stall() {
    for tag in [
        "rst", "RST", "restructuredtext", "RESTRUCTUREDTEXT", "asciidoc", "ASCIIDOC", "adoc", "ADOC", "imba", "IMBA",
        "marko", "MARKO",
    ] {
        assert_eq!(Lang::from_name(tag), None, "from_name({tag:?})");
        assert_eq!(Lang::from_name_or_auto(tag), Lang::PLAIN, "from_name_or_auto({tag:?})");
    }
    assert!(!Lang::all().any(|l| l.is_disabled()));
    assert!(!Lang::aliases().any(|(_, l)| l.is_disabled()));

    // Direct session/highlighter calls with disabled IDs normalize to PLAIN without allocating Wasm.
    let mut h = Highlighter::new();
    for id in DISABLED_LANG_IDS {
        let disabled = Lang(id);
        assert!(h.highlight(disabled, "\x0c\n\x0b\n").is_empty());
        assert_eq!(h.highlight_checked(disabled, "title\n=====\n"), (Vec::new(), false));
        assert!(h.highlight(disabled, "<[----").is_empty());
        assert!(h.highlight(disabled, "<a ==\x0c").is_empty());
        let mut s = HighlightSession::new(disabled, "\x0c\n");
        assert_eq!(s.lang(), Lang::PLAIN);
        s.flush();
        let mut s2 = HighlightSession::with_config_ungauged(disabled, "\x0b\n", SessionConfig::default());
        assert_eq!(s2.lang(), Lang::PLAIN);
        s2.set_lang(disabled);
        assert_eq!(s2.lang(), Lang::PLAIN);
        s2.reset_with_lang(disabled, "\x0c\n");
        assert_eq!(s2.lang(), Lang::PLAIN);
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
    {
        assert_eq!(h.heap_bytes(), 0);
        assert!(!rt::disable_embedded_aliases(&mut []));
        // Intentionally construct a raw unpatched Wasm instance to test alias-table patching.
        let mut raw = Wasm::new();
        let baseline = raw.mem[rt::ALIAS_TABLE_OFFSET..rt::ALIAS_TABLE_OFFSET + rt::ALIAS_TABLE_LEN].to_vec();
        // Tampering with a tag, adding an extra disabled entry, or corrupting a bucket header must
        // fail closed without mutating any byte.
        let tampers: [fn(&mut [u8]); 4] = [
            |m| m[7307] = b'x',       // "rst" -> "rsx"
            |m| m[7016] = 9,          // extra disabled ID in len-1 bucket
            |m| m[6976 + 38] ^= 0xff, // corrupt trailing header offset
            |m| m[6976 + 4] = 57,     // unaligned len-1 bucket end
        ];
        for tamper in tampers {
            let mut bad = raw.mem.clone();
            tamper(&mut bad);
            let before = bad.clone();
            assert!(!rt::disable_embedded_aliases(&mut bad));
            assert_eq!(bad, before, "failed alias-table patch must not mutate memory");
        }
        assert_eq!(&raw.mem[rt::ALIAS_TABLE_OFFSET..rt::ALIAS_TABLE_OFFSET + rt::ALIAS_TABLE_LEN], baseline.as_slice());
        assert!(rt::disable_embedded_aliases(&mut raw.mem));
        assert!(!rt::disable_embedded_aliases(&mut raw.mem));
        let patched = Wasm::new_patched();
        for addr in [7304, 7755, 7890, 8140, 8788, 9620] {
            assert_eq!(patched.mem[addr], 0, "alias slot {addr} must be zeroed");
        }
    }

    // Nested fences inside markdown, mdx, and org finish cleanly without stalling.
    let md = Lang::from_name("markdown").unwrap();
    let mdx = Lang::from_name("mdx").unwrap();
    let org = Lang::from_name("org").unwrap();
    for (lang, src) in [
        (md, "```rst\n\x0c\n```\n"),
        (md, "```rst\n\x0b\n```\n"),
        (md, "```asciidoc\n\x0c\n```\n"),
        (md, "```adoc\n\x0b\n```\n"),
        (md, "```restructuredtext\n\x0c\n```\n"),
        (mdx, "```rst\n\x0c\n```\n"),
        (md, "```imba\n<[----\n```\n"),
        (md, "```imba\n<[----"),
        (md, "```marko\n<a ==\x0c\n```\n"),
        (md, "```marko\n<a ==\x0c"),
        (mdx, "```imba\n<[----\n```\n"),
        (mdx, "```marko\n<a ==\x0c\n```\n"),
        (org, "#+BEGIN_SRC imba\n<[----\n#+END_SRC\n"),
        (org, "#+BEGIN_SRC marko\n<a ==\x0c\n#+END_SRC\n"),
        (org, "#+BEGIN_SRC rst\n\x0c\n#+END_SRC\n"),
        (org, "#+BEGIN_SRC asciidoc\n\x0b\n#+END_SRC\n"),
    ] {
        let _ = h.highlight(lang, src);
        let mut s = HighlightSession::new(lang, src);
        s.flush();
    }

    // Unrelated nested fences in markdown still highlight normally.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let md_rust = "```rust\nfn x(){}\n```\n";
        let runs = h.highlight(md, md_rust);
        assert!(
            runs.iter().any(|(r, t)| md_rust[r.clone()].trim() == "fn" && t.name() == "keyword.declaration"),
            "expected nested Rust keyword token in markdown, got {runs:?}"
        );
    }

    // Every remaining active lexer finishes cleanly on VT/FF inputs and the known hang inputs.
    for lang in Lang::all() {
        for src in ["\x0c", "\x0b", "\x0ca\n", "\x0ba\n", "<[----", "<a ==\x0c", "<[", "<a =="] {
            let _ = h.highlight(lang, src);
        }
    }
}

/// Runs `id`'s lexer on `src` without the disabled-language guard (so tests can reach the lexers
/// that never return), returning whether it trapped and whether it ran out of fuel.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
fn run_raw_lexer(wasm: &mut Wasm, id: u8, src: &str) -> (bool, bool) {
    let input = wasm.input_ptr() as u32 as usize;
    let need = (input + src.len() + SLACK).div_ceil(PAGE) * PAGE;
    if wasm.mem.len() < need {
        wasm.mem.resize(need, 0);
    }
    wasm.mem[input..input + src.len()].copy_from_slice(src.as_bytes());
    wasm.mem[input + src.len()] = 0;
    wasm.mem[0] = id;
    wasm.mem[1] = RECORDS;
    wasm.mem[2..6].copy_from_slice(&(src.len() as u32).to_le_bytes());
    let trapped = catch_unwind(AssertUnwindSafe(|| wasm.highlight())).is_err();
    (trapped, trapped && wasm.out_of_fuel())
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
#[test]
fn fuel_budget_stops_lexers_that_never_return() {
    // A 1 MB file gets a budget far above what real lexing spends (at most ~8 units per byte
    // across this repository and opencode's), while a small input stops within ~8.4M units.
    assert!(rt::fuel_budget(1 << 20) >= 30 << 20);
    assert!(rt::fuel_budget(2 * PAGE) <= 9_000_000);

    // imba and marko, on raw instances where they are not disabled.
    for (id, src) in [(80u8, "<[----"), (105u8, "<a ==\x0c"), (80u8, "x\n<[----\n"), (105u8, "<a ==\x0c\n")] {
        let mut raw = Wasm::new();
        assert_eq!(run_raw_lexer(&mut raw, id, src), (true, true), "lang {id} on {src:?} must run out of fuel");
    }

    // Running out of fuel settles plain, and the highlighter recovers with fresh memory.
    let rust = Lang::from_name("rust").unwrap();
    let src = "fn main() { let x = 1; }\n".repeat(64);
    let mut h = Highlighter::new();
    rt::FUEL_OVERRIDE_FOR_TEST.set(Some(200));
    assert_eq!(h.highlight_checked(rust, &src), (Vec::new(), false), "out of fuel is settled plain");
    assert_eq!(h.heap_bytes(), 0, "the faulted instance is dropped");
    let mut s = HighlightSession::new(rust, &src);
    s.flush();
    assert!(s.is_faulted(), "a session that runs out of fuel faults instead of hanging");
    rt::FUEL_OVERRIDE_FOR_TEST.set(None);
    let (runs, provisional) = h.highlight_checked(rust, &src);
    assert!(!provisional);
    assert!(!runs.is_empty());
    s.reset(&src);
    s.flush();
    assert!(!s.is_faulted());
}

/// Short inputs that made upstream lexers loop forever (`<[----` for imba, `<a ==` + FF for marko,
/// VT/FF-led lines for rst and asciidoc) and their neighbours. Every active lexer must finish
/// each one well within its fuel budget, so a new hanging lexer fails CI here.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
#[test]
fn no_active_lexer_runs_out_of_fuel_on_adversarial_inputs() {
    let base = [
        "<[----", "<a ==\x0c", "<", "<[", "<a", "<a =", "<a ==", "\x0c", "\x0b", "\x0ca\n", "\x0ba\n",
        "<!", "<!-", "<!--", "<?", "</", "<%", "{{", "{%", "{#", "\"", "'", "`", "/*", "(*", "#|", "[[",
        "\\", "${", "@", "<<", "<<<EOF\n", "#", "--", "{-", "%{", "[", "(", "{", "]]", ")", "=", "==",
        "= =", "- -", "----", "<[--", "\r", "\r\n", "\t", "\0", "\x7f", "\u{a0}", "\u{2028}", "é", "😀",
    ];
    let joiners = ["\x0c", "\x0b", "\n", "\r", " ", "\0", "-", "=", "<", "[", "\""];
    let mut inputs: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    for a in base {
        for b in joiners {
            inputs.push(format!("{a}{b}"));
            inputs.push(format!("{b}{a}"));
        }
    }
    let mut wasm = Wasm::new_patched();
    let mut hung = Vec::new();
    for lang in Lang::all() {
        for src in &inputs {
            let (trapped, out_of_fuel) = run_raw_lexer(&mut wasm, lang.0, src);
            if trapped {
                if out_of_fuel {
                    hung.push(format!("{} on {src:?}", lang.name()));
                }
                wasm = Wasm::new_patched();
            }
        }
    }
    assert!(hung.is_empty(), "lexers that never return (disable them like imba/marko): {hung:?}");
}