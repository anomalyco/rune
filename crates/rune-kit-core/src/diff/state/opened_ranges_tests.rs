use rune::{Env, Runtime, col};

use super::*;
use crate::Kit;
use crate::diff::{DiffLabel, DiffOptions, DiffView, FileDiff, FoldRow, OpenedRanges, parse};

fn one_hunk_patch_and_text(total_lines: usize) -> (Vec<FileDiff>, String) {
    let old: String = (1..=total_lines).map(|i| format!("line {i}\n")).collect();
    let mut new_lines: Vec<String> = (1..=total_lines).map(|i| format!("line {i}\n")).collect();
    new_lines[9] = "changed 10\n".into();
    let new = new_lines.concat();
    let patch = FileDiff::from_texts("src/a.rs", &old, &new).patch();
    (parse(&patch), new)
}

fn two_hunk_patch_and_text(second_idx: usize, total_lines: usize) -> (Vec<FileDiff>, String) {
    let old: String = (1..=total_lines).map(|i| format!("line {i}\n")).collect();
    let mut new_lines: Vec<String> = (1..=total_lines).map(|i| format!("line {i}\n")).collect();
    new_lines[25] = "changed 26\n".into();
    new_lines[second_idx] = format!("changed {}\n", second_idx + 1);
    let new = new_lines.concat();
    let patch = FileDiff::from_texts("src/lib.rs", &old, &new).patch();
    (parse(&patch), new)
}

#[test]
fn unknown_tail_row_is_opt_in_and_skips_added_deleted_and_empty() {
    let (mut files, full_text) = two_hunk_patch_and_text(70, 90);
    let extra = parse(concat!(
        "diff --git a/added.rs b/added.rs\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/added.rs\n",
        "@@ -0,0 +1,2 @@\n",
        "+one\n",
        "+two\n",
        "diff --git a/deleted.rs b/deleted.rs\n",
        "deleted file mode 100644\n",
        "--- a/deleted.rs\n",
        "+++ /dev/null\n",
        "@@ -1,2 +0,0 @@\n",
        "-one\n",
        "-two\n",
    ));
    files.extend(extra);
    files.push(FileDiff::between(Some("same.rs".into()), Some("same.rs".into()), "same\n", "same\n"));

    let mut st = DiffState::new(files.clone());
    assert!(!st.show_unknown_tail());
    assert_eq!(st.hidden(0, 2), None);
    assert!(!st.rows.contains(&Row::Gap { f: 0, gap: 2 }));

    st.set_show_unknown_tail(true);
    assert!(st.show_unknown_tail());
    assert!(st.rows.contains(&Row::Gap { f: 0, gap: 2 }), "modified file gets trailing unknown gap");
    assert!(!st.rows.contains(&Row::Gap { f: 1, gap: 1 }), "added file skips trailing unknown gap");
    assert!(!st.rows.contains(&Row::Gap { f: 2, gap: 1 }), "deleted file skips trailing unknown gap");
    assert!(!st.rows.contains(&Row::Gap { f: 3, gap: 0 }), "empty-hunk file skips trailing unknown gap");

    // O(log R) key lookup finds the unknown-length trailing gap in both modes.
    let tail_key = CompactDiffKey::new(0, DiffKeyKind::Gap, 2, 0);
    for mode in [DiffMode::Unified, DiffMode::Split] {
        st.set_mode(mode);
        let expected = st.rows.iter().position(|&r| r == Row::Gap { f: 0, gap: 2 });
        assert!(expected.is_some());
        assert_eq!(st.find_key_row(tail_key), expected, "mode={mode:?}");
    }
    st.set_mode(DiffMode::Unified);
    assert!(st.has_alt_layout(DiffMode::Split));

    // Disabling clears the row and invalidates the cached opposite-mode layout.
    st.set_show_unknown_tail(false);
    assert!(!st.has_alt_layout(DiffMode::Split));
    assert!(!st.rows.contains(&Row::Gap { f: 0, gap: 2 }));
    assert_eq!(st.find_key_row(tail_key), None);

    // Preserved across set_files and adopt_prepared.
    st.set_show_unknown_tail(true);
    st.set_files(files.clone());
    assert!(st.show_unknown_tail());
    assert!(st.rows.contains(&Row::Gap { f: 0, gap: 2 }));

    let prepared = PreparedDiff::new(files);
    let _ = st.adopt_prepared(prepared);
    assert!(st.show_unknown_tail());
    assert!(st.rows.contains(&Row::Gap { f: 0, gap: 2 }));

    // Attaching text with trailing lines populates the real length; detaching restores unknown tail.
    assert!(st.attach_file_text(0, full_text));
    assert_eq!(st.hidden(0, 2), Some(16));
    assert!(st.rows.contains(&Row::Gap { f: 0, gap: 2 }));
    let _ = st.detach_file_text(0);
    assert_eq!(st.hidden(0, 2), None);
    assert!(st.rows.contains(&Row::Gap { f: 0, gap: 2 }));

    // Attaching text that ends right at the last hunk removes the trailing row.
    let (eof_files, eof_text) = one_hunk_patch_and_text(13);
    st.set_files(eof_files);
    assert!(st.rows.contains(&Row::Gap { f: 0, gap: 1 }));
    assert!(st.attach_file_text(0, eof_text));
    assert_eq!(st.hidden(0, 1), Some(0));
    assert!(!st.rows.contains(&Row::Gap { f: 0, gap: 1 }));
}

#[test]
fn unknown_tail_row_renders_and_fetches_in_summary_and_line_info() {
    struct App {
        diff: DiffState,
        fold_row: FoldRow,
        with_fetch: bool,
        custom_label: bool,
        fetches: Vec<usize>,
    }

    let (files, full_text) = one_hunk_patch_and_text(43);
    for fold_row in [FoldRow::Summary, FoldRow::LineInfo] {
        let mut diff = DiffState::new(files.clone());
        diff.set_show_unknown_tail(true);
        let mut rt = Runtime::new(
            App { diff, fold_row, with_fetch: false, custom_label: false, fetches: Vec::new() },
            |s: &App, _| {
                let k = Kit::neutral(true);
                let mut dv = DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                    .fold_row(s.fold_row)
                    .whole(true);
                if s.with_fetch {
                    dv = dv.on_fetch_text(|a, f, _| a.fetches.push(f));
                }
                if s.custom_label {
                    dv = dv.labels(|lbl| match lbl {
                        DiffLabel::MoreContextMayBeAvailable => Some("Load rest of file".into()),
                        _ => None,
                    });
                }
                col().w_full().h_full().child(dv.build(s, &k))
            },
            (720.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        // Without on_fetch_text, the label is drawn without an expand button.
        assert!(rt.find("diff/rows/df0.g1").is_some(), "fold_row={fold_row:?}");
        assert!(rt.find("diff/rows/df0.g1/inner/expand/Down").is_none(), "fold_row={fold_row:?}");
        let count_text = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.path.contains("/df0.g1/") && e.path.ends_with("/count"))
            .and_then(|e| e.text);
        assert_eq!(count_text.as_deref(), Some("More unchanged context may be available"), "fold_row={fold_row:?}");

        // Custom label overrides default and invalidates the memoised row.
        rt.update(|s, _| {
            s.custom_label = true;
            s.with_fetch = true;
        });
        rt.frame(0.0);
        let count_text = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.path.contains("/df0.g1/") && e.path.ends_with("/count"))
            .and_then(|e| e.text);
        assert_eq!(count_text.as_deref(), Some("Load rest of file"), "fold_row={fold_row:?}");

        // Pressing the row's label triggers on_fetch_text once and deduplicates while pending.
        let label_path = match fold_row {
            FoldRow::Summary => "diff/rows/df0.g1/inner/all",
            FoldRow::LineInfo => "diff/rows/df0.g1/inner/content/words",
        };
        assert!(rt.find(label_path).is_some(), "fold_row={fold_row:?}");
        rt.click(label_path);
        assert_eq!(rt.state.fetches, vec![0], "fold_row={fold_row:?}");
        assert!(rt.state.diff.gap_pending(0, 1), "fold_row={fold_row:?}");
        rt.click(label_path);
        assert_eq!(rt.state.fetches, vec![0], "fold_row={fold_row:?}");

        // Failure resets pending so the gutter button can retry.
        rt.update(|s, _| s.diff.fail_file_text(0));
        rt.frame(0.0);
        assert!(!rt.state.diff.gap_pending(0, 1));
        assert!(rt.find("diff/rows/df0.g1/inner/expand/Down").is_some(), "fold_row={fold_row:?}");
        rt.click("diff/rows/df0.g1/inner/expand/Down");
        assert_eq!(rt.state.fetches, vec![0, 0], "fold_row={fold_row:?}");
        assert!(rt.state.diff.gap_pending(0, 1));

        // Attaching 43 lines (hunk ends at line 13 -> 30 trailing) reveals EXPAND_STEP (20) and leaves 10.
        rt.update(|s, _| {
            s.diff.attach_file_text(0, full_text.clone());
        });
        rt.frame(0.0);
        assert!(!rt.state.diff.gap_pending(0, 1));
        assert_eq!(rt.state.diff.hidden(0, 1), Some(30 - EXPAND_STEP), "fold_row={fold_row:?}");
    }
}

#[test]
fn opened_ranges_round_trips_across_set_files_and_guards_mismatches() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<OpenedRanges>();

    let (files, full_text) = two_hunk_patch_and_text(90, 120);
    let mut st = DiffState::new(files.clone());
    assert!(st.opened_ranges(0).is_empty());
    let oob = st.opened_ranges(99);
    assert!(oob.is_empty());

    // Pending deferred fetches are not captured as opened or pending.
    assert!(st.request_expand(0, 0, Expand::Up));
    assert!(st.gap_pending(0, 0));
    let pending_snap = st.opened_ranges(0);
    assert!(pending_snap.is_empty());
    st.fail_file_text(0);

    // Attach text and open asymmetrically: gap 0 from bottom, gap 1 from top only, gap 2 fully.
    assert!(st.attach_file_text(0, full_text.clone()));
    st.expand(0, 0, Expand::Up);
    st.expand(0, 1, Expand::Down);
    st.expand(0, 2, Expand::All);
    let saved = st.opened_ranges(0);
    assert!(!saved.is_empty());
    let rows_before = st.rows.clone();

    // Reload via set_files collapses everything; restoring before attach_file_text is refused.
    st.set_files(files.clone());
    let collapsed_rows = st.rows.clone();
    assert!(!st.set_opened_ranges(0, &saved));
    assert_eq!(st.rows, collapsed_rows);

    // Once text is attached, restoring reproduces the exact rows (including top vs bottom side).
    assert!(st.attach_file_text(0, full_text.clone()));
    assert!(st.set_opened_ranges(0, &saved));
    assert_eq!(st.rows, rows_before);

    // Re-applying an identical snapshot returns true without bumping rev.
    let rev = st.rev();
    assert!(st.set_opened_ranges(0, &saved));
    assert_eq!(st.rev(), rev);

    // Out-of-bounds snapshots/indices are rejected without changing state.
    assert!(!st.set_opened_ranges(0, &oob));
    assert!(!st.set_opened_ranges(99, &saved));
    assert_eq!(st.rev(), rev);

    // Applying a snapshot taken while pending clears opened ranges without marking anything pending.
    assert!(st.set_opened_ranges(0, &pending_snap));
    assert!(!st.gap_pending(0, 0));
    assert!(st.opened_ranges(0).is_empty());

    // Different number of ranges (1 hunk = 2 gaps vs 2 hunks = 3 gaps) is rejected.
    let (one_hunk, one_text) = one_hunk_patch_and_text(40);
    st.set_files(one_hunk);
    assert!(st.attach_file_text(0, one_text));
    let before_mismatch = st.rows.clone();
    assert!(!st.set_opened_ranges(0, &saved));
    assert_eq!(st.rows, before_mismatch);

    // Shrunk middle gap (10 lines < saved top 20) clamps cleanly to fully expanded.
    let (shrunk, shrunk_text) = two_hunk_patch_and_text(42, 60);
    st.set_files(shrunk);
    assert!(st.attach_file_text(0, shrunk_text));
    assert_eq!(st.hidden(0, 1), Some(10));
    assert!(st.set_opened_ranges(0, &saved));
    assert_eq!(st.hidden(0, 1), Some(0));
    assert!(!st.rows.contains(&Row::Gap { f: 0, gap: 1 }));

    // Active inline edit cannot be collapsed by set_opened_ranges.
    let old: String = (1..=60).map(|i| format!("line {i}\n")).collect();
    let new = old.replace("line 30\n", "changed 30\n");
    let mut editable = DiffState::new(vec![FileDiff::from_texts("edit.rs", &old, &new)]);
    let folded = editable.opened_ranges(0);
    assert!(editable.start_edit(0, 30, DiffOptions::new()));
    assert!(!editable.set_opened_ranges(0, &folded));
    assert!(!editable.rows.iter().any(|r| matches!(r, Row::Gap { .. })));
}
