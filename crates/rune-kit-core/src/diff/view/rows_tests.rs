use rune::{Cx, El, Env, Runtime, col};

use super::{MAX_SHAPED_LINE_BYTES, shaped_unwrapped_line, truncate_shaped_line};
use crate::Kit;
use crate::diff::{DiffState, DiffView, FileDiff, LineRange, LineRef, Side};

#[test]
fn truncate_shaped_line_respects_limit_and_multibyte_utf8_boundaries() {
    let exact = "a".repeat(MAX_SHAPED_LINE_BYTES);
    assert_eq!(truncate_shaped_line(&exact), (exact.as_str(), false));

    let ascii_over = "x".repeat(MAX_SHAPED_LINE_BYTES + 250);
    let (prefix, truncated) = truncate_shaped_line(&ascii_over);
    assert!(truncated);
    assert_eq!(prefix.len(), MAX_SHAPED_LINE_BYTES);

    // 2-byte ('é'), 3-byte ('日'), and 4-byte ('🚀') chars straddling MAX_SHAPED_LINE_BYTES.
    for ch in ['é', '日', '🚀'] {
        let lead = MAX_SHAPED_LINE_BYTES - 1;
        let mut s = "a".repeat(lead);
        s.push(ch);
        s.push_str("tail");
        let (p, trunc) = truncate_shaped_line(&s);
        assert!(trunc, "char {ch:?} straddling limit must truncate");
        assert_eq!(p.len(), lead, "must floor to char boundary before {ch:?}");
        assert!(s.is_char_boundary(p.len()));
    }
}

#[test]
fn diff_view_caps_visual_shaping_at_4kib_while_preserving_raw_copy_and_search() {
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().w_full().h_full().child(
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                .build(s, &kit),
        )
    }

    // Build a 16 KiB minified line containing multi-byte UTF-8 right across byte 4096 and a
    // distinct sentinel at the very end to verify raw copy/search preserve 100% of the line.
    let mut long_old = "a".repeat(MAX_SHAPED_LINE_BYTES - 1);
    long_old.push('🚀');
    long_old.push_str(&"b".repeat(12_000));
    long_old.push_str("END_OLD_SENTINEL");

    let mut long_new = "a".repeat(MAX_SHAPED_LINE_BYTES - 1);
    long_new.push('🚀');
    long_new.push_str(&"c".repeat(12_000));
    long_new.push_str("END_NEW_SENTINEL");

    let file = FileDiff::from_texts("bundle.min.js", &format!("{long_old}\n"), &format!("{long_new}\n"));
    let mut state = DiffState::new(vec![file]);
    state.set_selection(Some(LineRange::line(0, LineRef::new(Side::New, 1))));

    let mut rt = Runtime::new(App { diff: state }, view, (800.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Raw DiffState preserves 100% of the 16 KiB line for search and line-selection copy.
    assert_eq!(
        rt.state.diff.line_text(0, LineRef::new(Side::New, 1)),
        Some(long_new.as_str()),
        "raw line text in DiffState must remain untruncated",
    );
    assert_eq!(
        rt.state.diff.selected_text().as_deref(),
        Some(long_new.as_str()),
        "selected_text copy must return 100% of the raw line",
    );

    // Visual shaped text element is capped at <= MAX_SHAPED_LINE_BYTES + '…' (3 bytes).
    let code_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.path.ends_with("/code/text"))
        .filter_map(|e| e.text)
        .collect();
    assert!(!code_texts.is_empty(), "expected rendered diff code text element");
    for shown in &code_texts {
        assert!(
            shown.ends_with('…'),
            "oversized diff line must render trailing ellipsis",
        );
        assert!(
            shown.len() <= MAX_SHAPED_LINE_BYTES + '…'.len_utf8(),
            "shaped visual line must stay <= MAX_SHAPED_LINE_BYTES + ellipsis, got {}",
            shown.len(),
        );
        assert!(!shown.contains("END_NEW_SENTINEL") && !shown.contains("END_OLD_SENTINEL"));
    }
}

#[test]
fn post_expansion_4kib_cap_bounds_tabbed_and_wrapped_lines_and_unwrapped_width_measurement() {
    // 2,000 tabs = 2,000 raw bytes (< 4096), expanding to 8,000 bytes after 4-col tab padding:
    // post-expansion cap must still enforce <= MAX_SHAPED_LINE_BYTES + ellipsis.
    let tabbed_line = "	".repeat(2_000);
    let shown = shaped_unwrapped_line(&tabbed_line);
    assert!(shown.ends_with('…'), "tab-expanded overflow must append ellipsis");
    assert!(
        shown.len() <= MAX_SHAPED_LINE_BYTES + '…'.len_utf8(),
        "post-expansion shaped line must stay <= MAX_SHAPED_LINE_BYTES + ellipsis, got {}",
        shown.len(),
    );

    // Unwrapped width measurement via DiffState::file_code_width shares the exact cap so a 64 KiB
    // minified line produces the same horizontal scroll width as a 4 KiB + ellipsis line.
    let huge = "x".repeat(64 * 1024);
    let capped_plus_one = "x".repeat(MAX_SHAPED_LINE_BYTES + 1);
    let st_huge = DiffState::new(vec![FileDiff::from_texts("min.js", "", &format!("{huge}
"))]);
    let st_cap = DiffState::new(vec![FileDiff::from_texts("cap.js", "", &format!("{capped_plus_one}
"))]);
    let kit = Kit::neutral(true);
    let font = rune::TextStyle { size: 13.0, line_height: 20.0, ..kit.ty.mono };
    let w_huge = st_huge.file_code_width(0, font);
    let w_cap = st_cap.file_code_width(0, font);
    assert!(
        (w_huge - w_cap).abs() < 0.01,
        "64 KiB minified line width ({w_huge}) must match capped 4 KiB + ellipsis width ({w_cap})",
    );

    // Wrapped DiffView::code with 2,000 dots (which insert 3-byte ZWSPs after each '.') also caps
    // post-expansion visual text at <= MAX_SHAPED_LINE_BYTES + ellipsis.
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().w_full().h_full().child(
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).build(s, &kit),
        )
    }
    let dotted = "a.".repeat(1_500);
    let mut diff = DiffState::new(vec![FileDiff::from_texts("chain.js", "", &format!("{dotted}
"))]);
    diff.set_wrap(true);
    let mut rt = Runtime::new(App { diff }, view, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.path.ends_with("/code/text"))
        .filter_map(|e| e.text)
        .collect();
    assert!(!texts.is_empty());
    for s in &texts {
        assert!(s.ends_with('…'));
        assert!(s.len() <= MAX_SHAPED_LINE_BYTES + '…'.len_utf8());
    }
}