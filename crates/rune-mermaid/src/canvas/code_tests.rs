use crate::compat::{Color, TextStyle};

use super::*;

fn code_of(s: &str) -> Vec<String> {
    let (text, code) = split(s);
    code.ranges
        .iter()
        .map(|r| text[r.clone()].to_owned())
        .collect()
}

#[test]
fn typescript_steps_read_as_code_as_a_whole() {
    for s in [
        "tokens: readonly Token[]",
        "map((tok, i) => ...)",
        "past = tokens.slice(0, i + 1)",
        "scores = past.map(src => tok.isAmbiguous * src.isWater)",
        "weights = normalize(scores)",
        "delta = sum(weights[j] * past[j].isWater)",
        "{ ...tok, meansRiverEdge: tok.meansRiverEdge + delta }",
        "unavailableLayer",
        "fetch()",
    ] {
        let (text, code) = split(s);
        assert!(code.whole, "{s:?} reads as code");
        assert_eq!(text, s);
    }
}

#[test]
fn prose_stays_prose() {
    for s in [
        "Event arrives",
        "Quiet for 25 s?",
        "Close stream",
        "location + project + worktree",
        "Retry (3x)",
        "Call fetch()",
        "x = 1",
        "e.g. later",
        "Version 2.5.1",
        "read / write",
        "iPhone and macOS",
        "and/or",
    ] {
        assert!(!split(s).1.whole, "{s:?} is prose");
    }
    assert!(split("Event arrives").1.is_empty());
    assert!(split("Version 2.5.1").1.is_empty());
    assert!(split("iPhone and macOS").1.is_empty());
}

#[test]
fn paths_and_identifiers_inside_prose_are_code() {
    assert_eq!(code_of("environment.ts (available)"), ["environment.ts"]);
    assert_eq!(
        code_of("local.ts + files.ts (stream, realpath)"),
        ["local.ts", "files.ts"]
    );
    assert_eq!(code_of("host.ts ★"), ["host.ts"]);
    assert_eq!(code_of("Call fetch()"), ["fetch()"]);
    assert_eq!(code_of("GET /api/users"), ["/api/users"]);
    assert!(split("packages/core/src/environment").1.whole);
    assert!(split("workerd.ts").1.whole);
}

#[test]
fn backticks_mark_code_and_are_taken_out() {
    let (text, code) = split("reads `config.toml` then `init()`");
    assert_eq!(text, "reads config.toml then init()");
    assert_eq!(
        code.ranges
            .iter()
            .map(|r| &text[r.clone()])
            .collect::<Vec<_>>(),
        ["config.toml", "init()"]
    );
    assert!(!code.whole);
    let (text, code) = split("`Plain words`");
    assert_eq!(text, "Plain words");
    assert!(code.whole);
    assert_eq!(split("one ` tick").0, "one ` tick");
}

#[test]
fn spans_are_mono_with_a_pill_only_inside_prose() {
    let font = TextStyle::new(13.0, 400.0);
    let bg = Color::WHITE.alpha(0.1);
    let (_, part) = split("environment.ts (available)");
    let s = part.spans(font, Some(bg));
    assert!(s[0].mono && s[0].bg == Some(bg) && s[0].size == Some(12.0));
    let (_, whole) = split("weights = normalize(scores)");
    assert!(whole.spans(font, Some(bg))[0].bg.is_none());
}

#[test]
fn non_ascii_whitespace_keeps_valid_utf8_span_offsets() {
    let (text, code) = split("Billing\u{202f}API.ts");
    assert_eq!(text, "Billing\u{202f}API.ts");
    assert_eq!(
        code.ranges
            .iter()
            .map(|r| &text[r.clone()])
            .collect::<Vec<_>>(),
        ["API.ts"]
    );
}
