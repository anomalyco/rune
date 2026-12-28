//! Tests for buffer-reusing [`Highlighter::highlight_into`] / [`Highlighter::highlight_checked_into`]
//! and Rust/JS parity for the embedded alias-table constants.

use super::{DISABLED_LANG_IDS, Highlighter, Lang, Token, rt};

#[test]
fn highlight_into_reuses_buffer_and_matches_highlight() {
    let rust = Lang::from_name("rust").unwrap();
    let mut h = Highlighter::new();
    let mut buf = Vec::with_capacity(256);
    let ptr = buf.as_ptr();
    let cap = buf.capacity();

    let snippet = "fn main() { let x = 1; }";
    let (want_runs, want_prov) = h.highlight_checked(rust, snippet);
    let prov = h.highlight_checked_into(rust, snippet, &mut buf);
    assert_eq!(prov, want_prov);
    assert_eq!(buf, want_runs);
    assert_eq!(buf.as_ptr(), ptr, "existing capacity must be reused");
    assert_eq!(buf.capacity(), cap);

    // Shorter snippet clears trailing runs from the previous call without reallocating.
    let shorter = "let y = 2;";
    let want_short = h.highlight(rust, shorter);
    h.highlight_into(rust, shorter, &mut buf);
    assert_eq!(buf, want_short);
    assert_eq!(buf.as_ptr(), ptr);
    assert_eq!(buf.capacity(), cap);

    // `Lang::AUTO` and `Lang::BLOOD` write directly into the caller's buffer.
    let auto_src = "fn foo(x: Int) -> Int { x + 1 }";
    let want_auto = h.highlight(Lang::AUTO, auto_src);
    assert!(!h.highlight_checked_into(Lang::AUTO, auto_src, &mut buf));
    assert_eq!(buf, want_auto);
    assert!(!buf.is_empty());
    assert_eq!(buf.as_ptr(), ptr);
    assert_eq!(buf.capacity(), cap);

    let blood_src = "pub fn foo(x: u32) -> Option<u32> { .Some(x + 1) }";
    let want_blood = h.highlight(Lang::BLOOD, blood_src);
    assert!(!h.highlight_checked_into(Lang::BLOOD, blood_src, &mut buf));
    assert_eq!(buf, want_blood);
    assert!(!buf.is_empty());
    assert_eq!(buf.as_ptr(), ptr);
    assert_eq!(buf.capacity(), cap);

    // Plain, disabled, and empty inputs clear stale entries and return settled (`false`).
    for (lang, src) in [
        (Lang::PLAIN, snippet),
        (Lang(DISABLED_LANG_IDS[0]), snippet),
        (rust, ""),
    ] {
        buf.clear();
        buf.push((0..1, Token::NONE));
        assert!(!h.highlight_checked_into(lang, src, &mut buf));
        assert!(buf.is_empty(), "stale tokens must be cleared for {lang:?} {src:?}");
        assert_eq!(buf.as_ptr(), ptr);
        assert_eq!(buf.capacity(), cap);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn highlight_checked_into_clears_buffer_on_out_of_fuel_and_recovers() {
    let rust = Lang::from_name("rust").unwrap();
    let src = "fn main() { let x = 1; }\n".repeat(64);
    let mut h = Highlighter::new();
    let mut buf = vec![(0..2, Token::NONE)];

    rt::FUEL_OVERRIDE_FOR_TEST.set(Some(200));
    let provisional = h.highlight_checked_into(rust, &src, &mut buf);
    rt::FUEL_OVERRIDE_FOR_TEST.set(None);

    assert!(!provisional, "out of fuel is settled plain");
    assert!(buf.is_empty(), "faulted call must clear stale and partial runs");
    assert_eq!(h.heap_bytes(), 0, "faulted instance is dropped");

    assert!(!h.highlight_checked_into(rust, &src, &mut buf));
    assert!(!buf.is_empty(), "highlighter recovers on subsequent call");
}

#[test]
fn alias_table_constants_match_web_js() {
    let web_js = include_str!("web.js");
    let parse_export = |name: &str| -> usize {
        let prefix = format!("export const {name} = ");
        let raw = web_js
            .lines()
            .find_map(|line| line.trim().strip_prefix(&prefix))
            .and_then(|rest| rest.strip_suffix(';'))
            .unwrap_or_else(|| panic!("{name} export missing from src/web.js"));
        raw.trim()
            .parse()
            .unwrap_or_else(|e| panic!("invalid {name} in src/web.js ({raw:?}): {e}"))
    };
    assert_eq!(parse_export("NAME_COUNT"), crate::langs::NAME_COUNT);
    assert_eq!(parse_export("ALIAS_TABLE_OFFSET"), rt::ALIAS_TABLE_OFFSET);
    assert_eq!(parse_export("ALIAS_TABLE_LEN"), rt::ALIAS_TABLE_LEN);
}

#[test]
fn yaml_core_number_matches_spec_patterns() {
    for valid in [
        "0", "3607", "+42", "-17", "0o755", "0x0", "0xdeadBEEF",
        "0.0", ".5", "5.", "-.25", "+12.34", "1e10", "1E-3", "2.5e+4", ".5e2",
        ".inf", ".Inf", ".INF", "+.inf", "-.Inf", ".nan", ".NaN", ".NAN",
        " 3607 ",
    ] {
        assert!(crate::is_yaml_core_number(valid), "expected YAML number: {valid:?}");
    }
    for invalid in [
        "", " ", "+", "-", ".", "6dcc969c48", "10Gi", "100m", "277Mi", "3abc",
        "9ec5f977-3371-49cc", "1.27-alpine", "1.2.3", "0o", "0o8", "0x", "0x1g",
        "+0x10", "1e", "1e+", "1e2e3", "+.nan", "-.NaN", "1_000",
    ] {
        assert!(!crate::is_yaml_core_number(invalid), "expected YAML string: {invalid:?}");
    }
}

#[test]
fn yaml_digit_prefixed_plain_words_highlight_as_strings() {
    let yaml = Lang::from_name("yaml").expect("yaml lang");
    let src = "a: 6dcc969c48\nb: 9ec5f977-3371-49cc\nc: 10Gi\nd: 3607\ne: 100m\nf: 277Mi\ng: 3abc\nh: 0x1f\ni: 0o755\nj: 3.14\nk: 1e-5\n";
    let expected = [
        ("6dcc969c48", "string"),
        ("9ec5f977-3371-49cc", "string"),
        ("10Gi", "string"),
        ("3607", "number"),
        ("100m", "string"),
        ("277Mi", "string"),
        ("3abc", "string"),
        ("0x1f", "number"),
        ("0o755", "number"),
        ("3.14", "number"),
        ("1e-5", "number"),
    ];

    let mut h = Highlighter::new();
    let runs = h.highlight(yaml, src);
    for (text, kind) in expected {
        let got = runs.iter().find(|(r, _)| src[r.clone()].trim_ascii() == text).map(|(_, t)| t.name());
        assert_eq!(got, Some(kind), "one-shot token for {text:?}");
    }

    let mut session = crate::HighlightSession::new(yaml, src);
    session.flush();
    let doc_runs = session.doc_tokens_in_lines(0..session.line_count());
    for (text, kind) in expected {
        let got = doc_runs.iter().find(|(r, _)| src[r.clone()].trim_ascii() == text).map(|(_, t)| t.name());
        assert_eq!(got, Some(kind), "session doc token for {text:?}");
    }
    let mut line_runs = Vec::new();
    for (idx, (text, kind)) in expected.iter().enumerate() {
        session.line_tokens_into(idx, &mut line_runs);
        let line = session.line_text(idx).expect("line text");
        let got = line_runs.iter().find(|(r, _)| line[r.clone()].trim_ascii() == *text).map(|(_, t)| t.name());
        assert_eq!(got, Some(*kind), "session line {idx} token for {text:?}");
    }
    if session.freeze_if_ready() {
        let compact_runs = session.doc_tokens_in_lines(0..session.line_count());
        for (text, kind) in expected {
            let got = compact_runs.iter().find(|(r, _)| src[r.clone()].trim_ascii() == text).map(|(_, t)| t.name());
            assert_eq!(got, Some(kind), "compact session token for {text:?}");
        }
    }
}
