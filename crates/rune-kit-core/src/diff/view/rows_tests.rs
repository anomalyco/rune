use std::cell::RefCell;
use std::rc::Rc;

use rune::rune_json::Value;
use rune::{Cx, El, ElementInfo, Env, Runtime, col};

use super::{MAX_SHAPED_LINE_BYTES, shaped_unwrapped_line, truncate_shaped_line};
use crate::Kit;
use crate::diff::{DiffLabel, DiffLine, DiffMode, DiffNumbers, DiffState, DiffView, FileDiff, LineKind, LineRange, LineRef, Side};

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
fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
}

fn find_el<S: 'static>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    let want = format!("/{suffix}");
    rt.elements()
        .into_iter()
        .find(|e| (e.path == suffix || e.path.ends_with(&want)) && !e.exiting)
        .unwrap_or_else(|| panic!("element ending with `{suffix}` not found"))
}

fn a11y_find<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|c| a11y_find(c, key))
}

#[test]
fn minified_line_default_label_truncates_while_custom_namer_sees_raw_text() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LabelMode {
        Default,
        Blank,
        Custom,
    }
    struct App {
        diff: DiffState,
        mode: LabelMode,
        seen: Rc<RefCell<Option<String>>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        let mut dv = DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff);
        match s.mode {
            LabelMode::Default => {}
            LabelMode::Blank => {
                dv = dv.labels(|label| match label {
                    DiffLabel::Line { .. } => Some("   ".into()),
                    _ => None,
                });
            }
            LabelMode::Custom => {
                let seen = Rc::clone(&s.seen);
                dv = dv.labels(move |label| match label {
                    DiffLabel::Line { kind: LineKind::Added, number: 1, text } => {
                        if !text.is_empty() {
                            *seen.borrow_mut() = Some(text.to_owned());
                        }
                        Some(format!("len:{}", text.len()))
                    }
                    _ => None,
                });
            }
        }
        col().w_full().h_full().child(dv.build(s, &kit))
    }

    let mut long_new = "a".repeat(MAX_SHAPED_LINE_BYTES - 1);
    long_new.push('🚀');
    long_new.push_str(&"c".repeat(12_000));
    long_new.push_str("END_SENTINEL");
    let exact = "z".repeat(MAX_SHAPED_LINE_BYTES);
    let file = FileDiff::from_texts("bundle.min.js", "", &format!("{long_new}\n{exact}\n"));
    let seen = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        App { diff: DiffState::new(vec![file]), mode: LabelMode::Default, seen: Rc::clone(&seen) },
        view,
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    let default_lbl = find_el(&rt, "df0.n1").label.expect("default added line label");
    let body = default_lbl.strip_prefix("added line 1: ").expect("added line prefix");
    assert_eq!(body.len(), (MAX_SHAPED_LINE_BYTES - 1) + '…'.len_utf8());
    assert!(body.ends_with('…'));
    assert!(!body.contains('🚀') && !body.contains("END_SENTINEL"));
    assert_eq!(find_el(&rt, "df0.n2").label, Some(format!("added line 2: {exact}")));

    // Blank namer output still falls back to the truncated English label.
    rt.state.mode = LabelMode::Blank;
    rt.invalidate();
    settle(&mut rt);
    assert_eq!(find_el(&rt, "df0.n1").label.as_deref(), Some(default_lbl.as_str()));

    // Custom namer receives the full untruncated raw line text.
    rt.state.mode = LabelMode::Custom;
    rt.invalidate();
    settle(&mut rt);
    assert_eq!(seen.borrow().as_deref(), Some(long_new.as_str()));
    assert_eq!(find_el(&rt, "df0.n1").label, Some(format!("len:{}", long_new.len())));
}

#[test]
fn a11y_line_labels_toggles_labels_and_prefix_across_row_memos() {
    struct App {
        diff: DiffState,
        a11y_line_labels: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().w_full().h_full().child(
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                .a11y_line_labels(s.a11y_line_labels)
                .build(s, &kit),
        )
    }

    let file = FileDiff::from_texts("a.rs", "ctx\nold_line\n", "ctx\nnew_line\n");
    let mut rt = Runtime::new(
        App { diff: DiffState::new(vec![file]), a11y_line_labels: false },
        view,
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    let rev = rt.state.diff.rev;
    assert_eq!(find_el(&rt, "rows").label.as_deref(), Some("Diff"));
    assert_eq!(find_el(&rt, "df0").label.as_deref(), Some("a.rs, 1 added, 1 removed"));
    assert!(find_el(&rt, "df0.c1").label.is_none());
    assert!(find_el(&rt, "df0.o2").label.is_none());
    assert!(find_el(&rt, "df0.n2").label.is_none());
    let tree = rt.accessibility_json();
    assert_eq!(a11y_find(a11y_find(&tree, "df0.o2").unwrap(), "text").unwrap()["name"], "old_line");
    assert_eq!(a11y_find(a11y_find(&tree, "df0.n2").unwrap(), "text").unwrap()["name"], "new_line");

    // Re-enabling without mutating DiffState invalidates row memos and restores labels + prefixes.
    rt.state.a11y_line_labels = true;
    rt.invalidate();
    settle(&mut rt);
    assert_eq!(rt.state.diff.rev, rev);
    assert_eq!(find_el(&rt, "df0.c1").label.as_deref(), Some("unchanged line 1: ctx"));
    assert_eq!(find_el(&rt, "df0.o2").label.as_deref(), Some("removed line 2: old_line"));
    assert_eq!(find_el(&rt, "df0.n2").label.as_deref(), Some("added line 2: new_line"));
    let tree = rt.accessibility_json();
    assert_eq!(a11y_find(a11y_find(&tree, "df0.o2").unwrap(), "text").unwrap()["name"], "removed line 2: old_line");
    assert_eq!(a11y_find(a11y_find(&tree, "df0.n2").unwrap(), "text").unwrap()["name"], "added line 2: new_line");

    // Split mode honors the same toggle and memo invalidation on both halves.
    rt.state.diff.set_mode(DiffMode::Split);
    rt.state.a11y_line_labels = false;
    rt.invalidate();
    settle(&mut rt);
    let split_rev = rt.state.diff.rev;
    assert!(find_el(&rt, "df0.o2/old").label.is_none());
    assert!(find_el(&rt, "df0.o2/new").label.is_none());
    let tree = rt.accessibility_json();
    let pair = a11y_find(&tree, "df0.o2").unwrap();
    assert_eq!(a11y_find(a11y_find(pair, "new").unwrap(), "text").unwrap()["name"], "new_line");

    rt.state.a11y_line_labels = true;
    rt.invalidate();
    settle(&mut rt);
    assert_eq!(rt.state.diff.rev, split_rev);
    assert_eq!(find_el(&rt, "df0.o2/old").label.as_deref(), Some("removed line 2: old_line"));
    assert_eq!(find_el(&rt, "df0.o2/new").label.as_deref(), Some("added line 2: new_line"));
    let tree = rt.accessibility_json();
    let pair = a11y_find(&tree, "df0.o2").unwrap();
    assert_eq!(a11y_find(a11y_find(pair, "new").unwrap(), "text").unwrap()["name"], "added line 2: new_line");
}

#[test]
fn hidden_plus_omits_label_while_staying_clickable_and_cursor_plus_keeps_label() {
    struct App {
        diff: DiffState,
        comments: Vec<LineRange>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().w_full().h_full().child(
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                .on_comment(|a: &mut App, lines, _| a.comments.push(lines))
                .build(s, &kit),
        )
    }

    let mut diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old\n", "new\n")]);
    diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, 1) }));
    let mut rt = Runtime::new(App { diff, comments: Vec::new() }, view, (800.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);

    let cursor_plus = find_el(&rt, "df0.n1/gutter/plus");
    assert_eq!(cursor_plus.role, "button");
    assert_eq!(cursor_plus.label.as_deref(), Some("Comment on this line"));

    let hidden_plus = find_el(&rt, "df0.o1/gutter/plus");
    // `bind_plus` calls `on_press`, which auto-promotes the default group role to `"button"`.
    assert_eq!(hidden_plus.role, "button");
    assert!(hidden_plus.label.is_none());
    assert_eq!(hidden_plus.opacity, 0.0);
    let hidden_node = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.path == hidden_plus.path)
        .expect("hidden plus node");
    assert!(hidden_node.a11y.hidden);

    let tree = rt.accessibility_json();
    let visible_a11y = a11y_find(a11y_find(&tree, "df0.n1").unwrap(), "plus").expect("cursor plus in a11y tree");
    assert_eq!(visible_a11y["role"], "button");
    assert_eq!(visible_a11y["name"], "Comment on this line");
    assert!(a11y_find(a11y_find(&tree, "df0.o1").unwrap(), "plus").is_none());

    let (x, y) = (hidden_plus.rect[0] + hidden_plus.rect[2] / 2.0, hidden_plus.rect[1] + hidden_plus.rect[3] / 2.0);
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.comments, vec![LineRange::line(0, LineRef::new(Side::Old, 1))]);
}

#[test]
fn split_hover_tracking_distinguishes_sides_and_rows_with_compact_keys() {
    let old = "o1\no2\no3\no4\no5\no6\n";
    let new = "n1\nn2\nn3\nn4\nn5\nn6\n";
    let mut st = DiffState::new(vec![FileDiff::from_texts("a.rs", old, new)]);
    st.set_mode(DiffMode::Split);
    assert_eq!(st.keys.len(), 7);
    let [_, k1, k2, k3, k4, k5, k6] = [
        st.keys[0], st.keys[1], st.keys[2], st.keys[3], st.keys[4], st.keys[5], st.keys[6],
    ];

    assert!(st.hover_text(Side::Old, k1, true, false));
    assert!(!st.hover_text(Side::Old, k1, true, false));
    assert_eq!(st.copy_side(), Side::Old);

    // Entering the right half of the same split row keeps Side::Old, and leaving only the right
    // half must leave (Side::Old, k1) tracked.
    assert!(!st.hover_text(Side::New, k1, true, false));
    assert_eq!(st.copy_side(), Side::Old);
    assert!(!st.hover_text(Side::New, k1, false, false));
    assert!(!st.hover_text(Side::New, k2, true, false));
    assert_eq!(st.copy_side(), Side::Old);

    // Once (Side::Old, k1) leaves, entering a Side::New cell switches copy_side to Side::New.
    assert!(!st.hover_text(Side::Old, k1, false, false));
    assert!(st.hover_text(Side::New, k2, true, false));
    assert_eq!(st.copy_side(), Side::New);
    assert!(!st.hover_text(Side::New, k2, false, false));

    // Spill past SmallVec's 4 inline slots and verify every entered key remains tracked.
    assert!(st.hover_text(Side::Old, k1, true, false));
    for k in [k2, k3, k4, k5] {
        assert!(!st.hover_text(Side::Old, k, true, false));
    }
    assert!(!st.hover_text(Side::New, k6, true, false));
    for k in [k1, k2, k3, k4] {
        assert!(!st.hover_text(Side::Old, k, false, false));
    }
    assert!(!st.hover_text(Side::New, k6, true, false));
    assert_eq!(st.copy_side(), Side::Old);
    assert!(!st.hover_text(Side::Old, k5, false, false));
    assert!(st.hover_text(Side::New, k6, true, false));
    assert_eq!(st.copy_side(), Side::New);
}

#[test]
fn line_numbers_yield_vertical_touch_and_respect_select_by_numbers() {
    struct App {
        diff: DiffState,
        selectable: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .select_by_numbers(s.selectable)
            .build(s, &k)
    }

    let diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old\n", "new\n")]);
    let mut rt = Runtime::new(App { diff, selectable: true }, view, (800.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);

    let drag_axes: Vec<Option<bool>> = rt
        .core()
        .tree
        .iter_nodes()
        .filter(|n| n.path.contains("/gutter/") && n.handlers.on_drag.is_some())
        .map(|n| n.handlers.touch_drag_axis)
        .collect();
    assert!(!drag_axes.is_empty(), "expected line-number drag handlers by default");
    assert!(drag_axes.iter().all(|&a| a == Some(true)), "line numbers must yield vertical touch swipes");

    rt.update(|s, _| s.selectable = false);
    rt.frame(0.0);
    settle(&mut rt);
    let any_drag = rt
        .core()
        .tree
        .iter_nodes()
        .any(|n| n.path.contains("/gutter/") && n.handlers.on_drag.is_some());
    assert!(!any_drag, "select_by_numbers(false) must omit line-number drag handlers");
}

#[test]
fn diff_view_inside_stale_memo_does_not_panic_after_collapse_and_scroll() {
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().w_full().h_full().child(rune::memo("panel", 1u32, || {
            DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).build(s, &kit)
        }))
    }

    let body: String = (1..=80).map(|i| format!("line {i}\n")).collect();
    let files = vec![
        FileDiff::from_texts("first.txt", "", &body),
        FileDiff::from_texts("second.txt", "", &body),
    ];
    let mut rt = Runtime::new(
        App { diff: DiffState::new(files) },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let before = rt.state.diff.rows.len();
    rt.update(|s, _| s.diff.set_collapsed(0, true));
    let after = rt.state.diff.rows.len();
    assert!(after < before);

    let key_fn = super::super::keys(Rc::new(|a: &App| &a.diff));
    let mut emitted = Vec::new();
    key_fn(&rt.state, after, &mut |k| emitted.push(k.to_owned()));
    key_fn(&rt.state, before, &mut |k| emitted.push(k.to_owned()));
    assert!(emitted.is_empty(), "out-of-bounds row keys must not emit or panic");
    key_fn(&rt.state, 0, &mut |k| emitted.push(k.to_owned()));
    assert_eq!(emitted.len(), 1);

    for _ in 0..40 {
        rt.wheel(300.0, 120.0, -200.0);
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn diff_numbers_new_narrows_unified_gutter_and_keeps_removed_lines_selectable() {
    struct App {
        diff: DiffState,
        numbers: DiffNumbers,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .line_numbers(s.numbers)
            .build(s, &k)
    }

    let mut diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old\n", "new\n")]);
    let dv_both = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff);
    let dv_new = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff).line_numbers(DiffNumbers::New);
    let unified_both = dv_both.annotation_gutter_w(&diff, 0);
    let unified_new = dv_new.annotation_gutter_w(&diff, 0);
    diff.set_mode(DiffMode::Split);
    let split_w = dv_both.annotation_gutter_w(&diff, 0);
    assert_eq!(unified_new, split_w, "DiffNumbers::New matches single-column split gutter width");
    assert!(unified_both > unified_new, "DiffNumbers::Both is wider than DiffNumbers::New");
    diff.set_mode(DiffMode::Unified);

    let mut rt = Runtime::new(App { diff, numbers: DiffNumbers::New }, view, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);

    let has_old_col = rt.core().tree.iter_nodes().any(|n| n.path.ends_with("/gutter/no"));
    assert!(!has_old_col, "DiffNumbers::New must omit the old line-number column");
    let new_col_drags: Vec<bool> = rt
        .core()
        .tree
        .iter_nodes()
        .filter(|n| n.path.ends_with("/gutter/nn"))
        .map(|n| n.handlers.on_drag.is_some())
        .collect();
    assert_eq!(new_col_drags.len(), 2, "expected removed and added row number cells");
    assert!(new_col_drags.iter().all(|&d| d), "empty removed-line cell must remain selectable");

    // Toggling back to Both invalidates memoized rows and restores the old column.
    rt.update(|s, _| s.numbers = DiffNumbers::Both);
    rt.frame(0.0);
    settle(&mut rt);
    assert!(rt.core().tree.iter_nodes().any(|n| n.path.ends_with("/gutter/no")));
}

#[test]
fn wrap_indent_indents_wrapped_continuation_lines_across_row_memos() {
    struct App {
        diff: DiffState,
        indent: Option<usize>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut dv = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .line_numbers(DiffNumbers::New);
        if let Some(chars) = s.indent {
            dv = dv.wrap_indent(chars);
        }
        col().w_full().h_full().child(dv.build(s, &k))
    }

    let line = format!("                {}\n", "word ".repeat(30));
    let mut diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "", &line)]);
    diff.set_wrap(true);

    let mut rt = Runtime::new(App { diff, indent: None }, view, (260.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    let plain_h = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("/code/text"))
        .expect("rendered code text")
        .rect[3];

    rt.update(|s, _| s.indent = Some(2));
    rt.frame(0.0);
    settle(&mut rt);
    let indented_h = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("/code/text"))
        .expect("rendered code text")
        .rect[3];

    assert!(
        indented_h > plain_h,
        "hanging indent should wrap deeply indented text onto more lines: plain={plain_h}, indented={indented_h}"
    );
}

#[test]
fn word_break_reflows_wrapped_hangul_lines_across_row_memos() {
    struct App {
        diff: DiffState,
        mode: rune::WordBreak,
        font: rune::TextStyle,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let dv = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .line_numbers(DiffNumbers::New)
            .code_font(s.font)
            .word_break(s.mode);
        col().w_full().h_full().child(dv.build(s, &k))
    }

    let word = "가나다라마바사아자차";
    let font = rune::TextStyle::new(13.0, 400.0).lh(20.0);
    let (_, word_w) = rune::text::content_widths(word, &[], font);
    let line = format!("{}\n", [word; 6].join(" "));
    let mut diff = DiffState::new(vec![FileDiff::from_texts("a.md", "", &line)]);
    diff.set_wrap(true);
    let gutter_w = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
        .line_numbers(DiffNumbers::New)
        .code_font(font)
        .annotation_gutter_w(&diff, 0);
    // Room for ~1.75 words: Normal splits mid-word across fewer rows; KeepHangul breaks at spaces (one word per row).
    let width = (gutter_w + super::CODE_PAD.0 + super::CODE_PAD.1 + word_w * 1.75).ceil();

    let mut rt = Runtime::new(App { diff, mode: rune::WordBreak::Normal, font }, view, (width, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    let text_h = |rt: &Runtime<App>| {
        rt.elements().into_iter().find(|e| e.path.ends_with("/code/text")).expect("rendered code text").rect[3]
    };
    let normal_h = text_h(&rt);

    rt.update(|s, _| s.mode = rune::WordBreak::KeepHangul);
    rt.frame(0.0);
    settle(&mut rt);
    let keep_h = text_h(&rt);
    assert!(keep_h > normal_h, "KeepHangul must keep Hangul words intact across spaces: normal={normal_h}, keep={keep_h}");

    rt.update(|s, _| s.mode = rune::WordBreak::Normal);
    rt.frame(0.0);
    settle(&mut rt);
    let back_h = text_h(&rt);
    assert!((back_h - normal_h).abs() < 0.5, "toggling back to Normal must restore height: {normal_h} vs {back_h}");
}

#[test]
fn wrapped_long_unbroken_string_continues_on_next_row() {
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().child(
            DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff).build(s, &k),
        )
    }

    let token = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".repeat(2);
    let old = format!("checksum = \"{token}\"\n");
    let new = format!("digest = \"{token}\"\n");
    for (mode, suffix) in [(DiffMode::Unified, "df0.n1/code/text"), (DiffMode::Split, "df0.o1/new/code/text")] {
        let mut diff = DiffState::new(vec![FileDiff::from_texts("demo.toml", &old, &new)]);
        diff.set_mode(mode);
        diff.set_wrap(false);
        let mut rt = Runtime::new(App { diff }, view, (440.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        settle(&mut rt);
        let text_h = |rt: &Runtime<App>| {
            rt.elements().into_iter().find(|e| e.path.ends_with(suffix)).expect("rendered code text").rect[3]
        };
        let unwrapped_h = text_h(&rt);

        rt.update(|s, _| s.diff.set_wrap(true));
        rt.frame(0.0);
        settle(&mut rt);
        let wrapped_h = text_h(&rt);
        assert!(
            wrapped_h >= unwrapped_h * 2.5,
            "{mode:?}: long unbroken string must wrap onto multiple rows: unwrapped={unwrapped_h}, wrapped={wrapped_h}"
        );
    }
}

#[test]
fn handlers_version_rebuilds_memoised_rows_keeping_focus_and_scroll() {
    struct App {
        panes: [DiffState; 2],
        pane: usize,
        use_version: bool,
        fetches: Vec<(usize, usize)>,
        comments: Vec<usize>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let pane = s.pane;
        let mut dv = DiffView::new(move |a: &App| &a.panes[pane], move |a: &mut App| &mut a.panes[pane])
            .focusable(true)
            .on_fetch_text(move |a: &mut App, f, _| a.fetches.push((pane, f)))
            .on_comment(move |a: &mut App, _, _| a.comments.push(pane));
        if s.use_version {
            dv = dv.handlers_version(pane);
        }
        col().w_full().h_full().child(dv.build(s, &k))
    }

    let old: String = (1..=60).map(|i| format!("line {i}\n")).collect();
    let mut new_lines: Vec<String> = (1..=60).map(|i| format!("line {i}\n")).collect();
    new_lines[9] = "changed 10\n".into();
    for (i, line) in new_lines.iter_mut().enumerate().take(50).skip(20) {
        *line = format!("changed {}\n", i + 1);
    }
    let patch = FileDiff::from_texts("src/a.rs", &old, &new_lines.concat()).patch();
    let files = crate::diff::parse(&patch);

    // Without handlers_version, moving DiffState to pane 1 leaves the memoised gap row bound to pane 0.
    let mut stale = Runtime::new(
        App {
            panes: [DiffState::new(files.clone()), DiffState::default()],
            pane: 0,
            use_version: false,
            fetches: Vec::new(),
            comments: Vec::new(),
        },
        view,
        (720.0, 300.0),
        Env::new(true, 1.0),
    );
    stale.frame(0.0);
    settle(&mut stale);
    stale.update(|s, _| {
        s.panes[1] = std::mem::take(&mut s.panes[0]);
        s.pane = 1;
    });
    stale.frame(0.0);
    settle(&mut stale);
    assert!(stale.find("diff/scroll/rows/df0.g0/inner/expand/All").is_some());
    stale.click("diff/scroll/rows/df0.g0/inner/expand/All");
    assert!(stale.state.fetches.is_empty(), "without handlers_version, stale pane-0 closure sees no diff");

    // With handlers_version, gap and line rows pick up pane 1's closures while focus and scroll stay.
    let mut rt = Runtime::new(
        App {
            panes: [DiffState::new(files), DiffState::default()],
            pane: 0,
            use_version: true,
            fetches: Vec::new(),
            comments: Vec::new(),
        },
        view,
        (720.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    settle(&mut rt);
    rt.key(rune::KeyEvent::from(rune::Key::Tab));
    settle(&mut rt);
    let diff_focused = |rt: &Runtime<App>| rt.elements().into_iter().any(|e| e.key.as_deref() == Some("diff") && e.focused);
    assert!(diff_focused(&rt), "diff root should take focus");

    rt.update(|s, _| {
        s.panes[1] = std::mem::take(&mut s.panes[0]);
        s.pane = 1;
    });
    rt.frame(0.0);
    settle(&mut rt);
    assert!(diff_focused(&rt), "changing handlers_version must keep focus");

    rt.click("diff/scroll/rows/df0.g0/inner/expand/All");
    assert_eq!(rt.state.fetches, vec![(1, 0)], "gap row must invoke pane 1's on_fetch_text");

    let plus = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with("/plus") && e.rect[1] > 40.0 && e.rect[1] + e.rect[3] < 280.0)
        .expect("visible line comment button");
    let (px, py) = (plus.rect[0] + plus.rect[2] * 0.5, plus.rect[1] + plus.rect[3] * 0.5);
    rt.pointer_move(px, py);
    settle(&mut rt);
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    settle(&mut rt);
    assert_eq!(rt.state.comments, vec![1], "line row must invoke pane 1's on_comment");

    rt.wheel(300.0, 150.0, -160.0);
    settle(&mut rt);
    let rows_top = |rt: &Runtime<App>| rt.elements().into_iter().find(|e| !e.exiting && e.path.ends_with("diff/scroll/rows")).expect("rows element").rect[1];
    let rows_y = rows_top(&rt);
    assert!(rows_y < -20.0, "expected diff to scroll down, got rows_y={rows_y}");
    rt.update(|s, _| {
        s.panes[0] = std::mem::take(&mut s.panes[1]);
        s.pane = 0;
    });
    rt.frame(0.0);
    settle(&mut rt);
    let rows_y_after = rows_top(&rt);
    assert!(
        (rows_y_after - rows_y).abs() < 0.5,
        "changing handlers_version must keep scroll position: before={rows_y}, after={rows_y_after}"
    );
}

#[test]
fn diff_view_in_region_memo_repaints_line_mark_immediately_after_scroll() {
    use std::cell::Cell;
    use std::hash::{DefaultHasher, Hash, Hasher};
    use rune::Tracked;
    use crate::diff::{FoldRow, parse};

    struct App {
        diff: Tracked<DiffState>,
        memo_builds: Rc<Cell<usize>>,
    }

    fn dep_ver(st: &DiffState) -> u64 {
        let mut h = DefaultHasher::new();
        (st.keys_rev(), st.rev(), st.mode() == DiffMode::Split, st.only(), st.sticky_file()).hash(&mut h);
        h.finish()
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        // Mirror a plugin surface whose enclosing `region_with` does not directly read the
        // `Tracked<DiffState>` cell while `memo_with_hash` hashes only layout/sticky state.
        let v = dep_ver(Tracked::untracked(&s.diff));
        let body = rune::region_with("side-body", v, || {
            let inner = rune::memo::memo_with_hash("panel-surf", v, || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                col().w_full().grow(1.0).min_h(0.0).child(
                    DiffView::new(|a: &App| &*a.diff, |a: &mut App| &mut *a.diff)
                        .key("custom-diff-1")
                        .fold_row(FoldRow::LineInfo)
                        .sticky_headers(true)
                        .header_height(33.0)
                        .scroll_bar(true)
                        .build(s, &k),
                )
            });
            col().w_full().grow(1.0).min_h(0.0).clip_soft(0.0).child(inner)
        });
        col().w_full().h_full().child(body)
    }

    fn find_line_rect(rt: &Runtime<App>, line: u32, suffix: &str) -> Option<[f32; 4]> {
        let (s1, s2) = (format!("/df0.c{line}{suffix}"), format!("/df0.n{line}{suffix}"));
        rt.elements().into_iter().find(|e| !e.exiting && (e.path.ends_with(&s1) || e.path.ends_with(&s2))).map(|e| e.rect)
    }

    fn row_selected(rt: &Runtime<App>, line: u32) -> bool {
        let (k1, k2) = (format!("df0.c{line}"), format!("df0.n{line}"));
        rt.core()
            .tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some(k1.as_str()) || n.key.as_deref() == Some(k2.as_str()))
            .is_some_and(|n| n.cold.focus.selected)
    }

    fn row_paint(rt: &Runtime<App>, r: [f32; 4]) -> Vec<([u32; 4], [u32; 4])> {
        let (px, py) = (450.0f32, r[1] + r[3] * 0.5);
        let sn = rt.spatial_nodes();
        rt.instances
            .iter()
            .filter(|inst| {
                let off = sn.get(usize::from(inst.spatial_id())).map_or([0.0; 2], |n| n.offset);
                let (x0, y0) = (inst.rect[0] + off[0], inst.rect[1] + off[1]);
                let (x1, y1) = (x0 + inst.rect[2], y0 + inst.rect[3]);
                inst.rect[3] <= r[3] + 2.0 && px >= x0 && px < x1 && py >= y0 && py < y1
            })
            .map(|inst| (inst.fill.map(f32::to_bits), inst.border.map(f32::to_bits)))
            .collect()
    }

    let mut patch = String::from("diff --git a/foo.rs b/foo.rs\n--- a/foo.rs\n+++ b/foo.rs\n@@ -1,120 +1,120 @@\n");
    for i in 1..=120 {
        if i % 10 == 0 {
            patch.push_str(&format!("-let old_{i} = {i};\n+let new_{i} = {};\n", i + 1));
        } else {
            patch.push_str(&format!(" let ctx_{i} = {i};\n"));
        }
    }

    let (w, h) = (600u32, 400u32);
    for spatial in [true, false] {
        for (ticks, dy) in [(2usize, -40.0f32), (12usize, -100.0f32)] {
            let mut st = DiffState::new(parse(&patch));
            st.set_mode(DiffMode::Unified);
            st.set_wrap(true);
            let mut rt = Runtime::new(
                App { diff: Tracked::new(st), memo_builds: Rc::new(Cell::new(0)) },
                view,
                (w as f32, h as f32),
                Env::new(true, 1.0),
            );
            rt.set_spatial_nodes_enabled(spatial);
            rt.set_paint_keep_strict(true);
            let settle_all = |rt: &mut Runtime<App>| {
                for _ in 0..120 {
                    if !rt.frame(1.0 / 60.0) {
                        break;
                    }
                }
            };
            rt.frame(0.0);
            settle_all(&mut rt);

            for _ in 0..ticks {
                rt.wheel(300.0, 200.0, dy);
                rt.frame(1.0 / 60.0);
            }
            settle_all(&mut rt);

            let vis: Vec<u32> = (1..=120)
                .filter(|&l| find_line_rect(&rt, l, "/gutter/nn").is_some_and(|r| r[1] >= 80.0 && r[1] + r[3] <= 320.0))
                .collect();
            let (la, lb) = (vis[vis.len() - 2], vis[1]);
            let (ra, rb) = (find_line_rect(&rt, la, "/gutter/nn").unwrap(), find_line_rect(&rt, lb, "/gutter/nn").unwrap());
            let (ax, ay) = (ra[0] + ra[2] * 0.5, ra[1] + ra[3] * 0.5);
            let (bx, by) = (rb[0] + rb[2] * 0.5, rb[1] + rb[3] * 0.5);

            rt.pointer_move(ax, ay);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(ax, ay);
            rt.frame(0.0);
            rt.pointer_up(ax, ay);
            rt.frame(0.0);
            settle_all(&mut rt);
            assert!(row_selected(&rt, la), "spatial={spatial} ticks={ticks}: line {la} must be marked");

            // Settle hover on `lb` before pressing so pixel diffs reflect only the mark move.
            rt.pointer_move(bx, by);
            settle_all(&mut rt);
            let (row_a, row_b) = (find_line_rect(&rt, la, "").unwrap(), find_line_rect(&rt, lb, "").unwrap());
            let (pre_a, pre_b) = (row_paint(&rt, row_a), row_paint(&rt, row_b));
            assert!(!pre_a.is_empty() && !pre_b.is_empty(), "expected painted row instances");
            rt.state.memo_builds.set(0);

            rt.pointer_down(bx, by);
            rt.frame(0.0);
            rt.pointer_up(bx, by);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let (post_a, post_b) = (row_paint(&rt, row_a), row_paint(&rt, row_b));

            assert_eq!(rt.state.diff.selection().map(|s| s.start.line), Some(lb));
            assert_eq!(rt.state.memo_builds.get(), 0, "outer memo_with_hash must stay cached on line click");
            assert!(!row_selected(&rt, la), "spatial={spatial} ticks={ticks}: old line {la} mark must clear");
            assert!(row_selected(&rt, lb), "spatial={spatial} ticks={ticks}: new line {lb} mark must set");
            assert_ne!(pre_a, post_a, "spatial={spatial} ticks={ticks}: old line {la} must repaint immediately");
            assert_ne!(pre_b, post_b, "spatial={spatial} ticks={ticks}: new line {lb} must repaint immediately");
        }
    }
}
