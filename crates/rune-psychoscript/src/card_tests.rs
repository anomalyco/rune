#[cfg(feature = "compiler")]
use rune::{Env, Runtime};

use super::*;
#[cfg(feature = "compiler")]
use crate::{LogLevel, Script, ScriptOptions, Sources};

#[test]
fn extracts_location_from_stack_and_diagnostic_formats() {
    let files = |f: &str| matches!(f, "init.ts" | "views/row.ts");

    let loc = extract_location(
        "TypeError: bad\n    at internal (=rune-psychoscript:9:1)\n    at render (init.ts:12:5)",
        files,
    )
    .expect("stack frame");
    assert_eq!(
        loc,
        SourceLocation {
            file: "init.ts".into(),
            line: 12,
            col: Some(5),
        }
    );

    let loc2 = extract_location("views/row.ts:7:11: unexpected token", files).expect("prefix");
    assert_eq!(
        loc2,
        SourceLocation {
            file: "views/row.ts".into(),
            line: 7,
            col: Some(11),
        }
    );

    let loc3 =
        extract_location("init.ts: Unexpected identifier (4:9)", files).expect("diagnostic paren");
    assert_eq!(
        loc3,
        SourceLocation {
            file: "init.ts".into(),
            line: 4,
            col: Some(9),
        }
    );

    let loc4 = extract_location("at init.ts:3", files).expect("line only");
    assert_eq!(
        loc4,
        SourceLocation {
            file: "init.ts".into(),
            line: 3,
            col: None,
        }
    );
}

#[test]
fn builds_five_line_snippet_with_aligned_caret() {
    let src = "line 1\nline 2\nline 3\n\tconst x = bad();\nline 5\nline 6\nline 7\n";
    let snip = build_snippet(
        src,
        SourceLocation {
            file: "init.ts".into(),
            line: 4,
            col: Some(12),
        },
    )
    .expect("snippet");

    assert_eq!(snip.lines.len(), 5);
    assert_eq!(snip.lines[0].number, 2);
    assert_eq!(snip.lines[2].number, 4);
    assert!(snip.lines[2].is_error);
    assert_eq!(snip.lines[4].number, 6);
    // Tab at column 1 expands to 2 visual spaces, plus 10 chars (`const x = `) = 12 spaces before `^`.
    assert_eq!(snip.lines[2].caret.as_deref(), Some("            ^"));
}

#[test]
#[cfg(feature = "compiler")]
fn error_card_renders_snippet_and_copy_stack_copies_to_clipboard() {
    let src = "\
import ui from '@rune/ui';
interface State { count: number; }
const state: State = { count: 0 };

function fail(): string {
  const missing: any = null;
  return missing.explode();
}

export default {
  render() {
    return ui.text(fail());
  },
};
";
    let script = Script::new("card-test", Sources::new().with("init.ts", src));
    let mut rt = Runtime::new(
        script,
        |s, cx| s.view(cx),
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    assert!(rt.presented("js-error").is_some(), "error card missing");
    assert!(
        rt.presented("js-error-snippet").is_some(),
        "source snippet missing from error card"
    );
    assert!(rt.find("js-reload").is_some(), "reload button missing");
    let (cx, cy) = rt.find("js-copy-stack").expect("copy stack button missing");

    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);

    let copied = clip.text().map(|z| (*z).clone()).unwrap_or_default();
    assert!(
        copied.contains("init.ts:7:"),
        "copied stack should include file:line, got:\n{copied}"
    );
}

#[test]
#[cfg(feature = "compiler")]
fn strict_props_controls_unknown_prop_error_vs_warning() {
    let src = "const ui = require('@rune/ui');\nmodule.exports = { render() { return ui.col({ bogusProp: 1 }, [ui.text('hi', { key: 'ok' })]); } };";

    // strict_props(true) fails render with an error card and error log.
    let strict = Script::with_options(
        "strict",
        Sources::single(src),
        ScriptOptions::new().strict_props(true),
    );
    let mut rt_strict = Runtime::new(
        strict,
        |s, cx| s.view(cx),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_strict.frame(0.0);
    assert!(
        rt_strict.presented("js-error").is_some(),
        "strict_props(true) must render error card"
    );
    assert!(
        rt_strict
            .state
            .log()
            .iter()
            .any(|l| l.level == LogLevel::Error && l.message.contains("bogusProp")),
        "expected strict unknown-prop error, got: {:?}",
        rt_strict.state.log()
    );

    // strict_props(false) warns once and still renders the node.
    let lenient = Script::with_options(
        "lenient",
        Sources::single(src),
        ScriptOptions::new().strict_props(false),
    );
    let mut rt_lenient = Runtime::new(
        lenient,
        |s, cx| s.view(cx),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_lenient.frame(0.0);
    assert!(
        rt_lenient.presented("ok").is_some(),
        "strict_props(false) should still render"
    );
    assert!(
        rt_lenient
            .state
            .log()
            .iter()
            .any(|l| l.level == LogLevel::Warn && l.message.contains("bogusProp")),
        "expected warning for unknown prop, got: {:?}",
        rt_lenient.state.log()
    );
}

#[test]
fn snippet_clamps_eof_line_and_windows_long_minified_lines() {
    let eof_src = "const a = 1;
const b = 2;";
    let eof = build_snippet(
        eof_src,
        SourceLocation {
            file: "init.ts".into(),
            line: 3,
            col: Some(1),
        },
    )
    .expect("eof snippet");
    assert_eq!(eof.lines.last().expect("last").number, 2);
    assert!(eof.lines.last().expect("last").is_error);

    let long_line = format!("{}BOOM{}", "x".repeat(180), "y".repeat(60));
    let snip = build_snippet(
        &long_line,
        SourceLocation {
            file: "min.js".into(),
            line: 1,
            col: Some(181),
        },
    )
    .expect("windowed snippet");
    let line = &snip.lines[0];
    assert!(line.code.starts_with('…') && line.code.ends_with('…'));
    assert!(line.code.chars().count() <= MAX_CODE_CHARS);
    assert!(line.code.contains("BOOM"));
    let caret_pos = line.caret.as_ref().expect("caret").find('^').expect("^");
    let boom_pos = line
        .code
        .chars()
        .collect::<Vec<_>>()
        .windows(4)
        .position(|w| w == ['B', 'O', 'O', 'M'])
        .expect("BOOM in windowed code");
    assert_eq!(caret_pos, boom_pos);
}

#[test]
#[cfg(feature = "compiler")]
fn caret_aligns_with_utf16_columns_and_wide_emoji() {
    // 4 spaces + `const s = "` (11) + `🚀` (2 UTF-16, 2 cells) + `✨` (1 UTF-16, 2 cells) + `" + (` (5)
    // => 'n' of `null` is at 1-based UTF-16 column 24, and monospace visual offset 24 cells.
    let src = "    const s = \"🚀✨\" + (null as any).x;\n";
    let snip = build_snippet(
        src,
        SourceLocation {
            file: "init.ts".into(),
            line: 1,
            col: Some(24),
        },
    )
    .expect("emoji snippet");
    let line = &snip.lines[0];
    let caret = line.caret.as_ref().expect("caret");
    let caret_cells = caret.find('^').expect("^");
    let n_char_idx = line.code.chars().position(|c| c == 'n').expect("n in null");
    // Wait: 'n' also appears in `const` (idx 6); locate `(null` specifically.
    let null_byte = line.code.find("(null").expect("(null") + 1;
    let prefix = &line.code[..null_byte];
    let expected_cells: usize = prefix.chars().map(char_display_width).sum();
    assert!(n_char_idx < prefix.chars().count());
    assert_eq!(
        caret_cells, expected_cells,
        "caret must align under 'n' of null:\n{}\n{caret}",
        line.code
    );

    // Confirm transform compile errors also emit 1-based UTF-16 columns after emoji.
    let bad_ts = "    const s = \"🚀✨\" + <any>null;\n";
    let err = Sources::new()
        .with("init.ts", bad_ts)
        .compile()
        .expect_err("angle-bracket assertion rejected");
    assert!(
        err.message.contains("init.ts:1:23:"),
        "expected UTF-16 col 23 for `<any>null` after 🚀✨, got: {}",
        err.message
    );
}

#[test]
#[cfg(feature = "compiler")]
fn oversized_module_fails_before_transform() {
    let huge = "a".repeat(2 * 1024 * 1024 + 16);
    let err = Sources::new()
        .with("init.ts", huge)
        .compile()
        .expect_err("oversized module must fail");
    assert_eq!(err.kind, crate::ErrorKind::Syntax);
    assert!(err.message.contains("maximum size"), "msg: {}", err.message);
}
