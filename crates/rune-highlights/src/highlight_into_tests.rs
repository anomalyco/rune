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

    // `Lang::AUTO` writes directly into the caller's buffer.
    let auto_src = "fn foo(x: Int) -> Int { x + 1 }";
    let want_auto = h.highlight(Lang::AUTO, auto_src);
    assert!(!h.highlight_checked_into(Lang::AUTO, auto_src, &mut buf));
    assert_eq!(buf, want_auto);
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
    assert_eq!(parse_export("ALIAS_TABLE_OFFSET"), rt::ALIAS_TABLE_OFFSET);
    assert_eq!(parse_export("ALIAS_TABLE_LEN"), rt::ALIAS_TABLE_LEN);
}
