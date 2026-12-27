//! Tests for stack-key DiffView wiring, `est_rows` pre-sizing, and `DiffState` dual-mode layout caching.

use std::collections::HashSet;

use super::*;
use crate::diff::{DiffOptions, DiffView};

fn numbered(n: u32) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn multi_hunk_diff() -> Vec<FileDiff> {
    let make = |name: &str| {
        let old = numbered(120);
        let new = old
            .replace("line 10\n", "line ten\nline ten_extra\n")
            .replace("line 60\n", "line sixty\n")
            .replace("line 110\n", "line one_ten\n");
        FileDiff::from_texts(name, &old, &new)
    };
    vec![make("a.rs"), make("b.rs")]
}

fn warm_split_cache(s: &mut DiffState) {
    s.set_mode(DiffMode::Unified);
    s.set_mode(DiffMode::Split);
    s.set_mode(DiffMode::Unified);
    assert!(s.has_alt_layout(DiffMode::Split), "Split layout should be cached in alt_layout");
}

fn assert_split_matches_fresh(s: &mut DiffState) {
    assert!(!s.has_alt_layout(DiffMode::Split), "mutation must invalidate cached Split layout");
    s.set_mode(DiffMode::Split);
    let expected = layout::build_layout(
        &s.files,
        &s.ui,
        &s.gaps,
        DiffMode::Split,
        s.only,
        s.edit.as_ref().map(|e| (e.file, e.line, e.line_count())),
        s.show_unknown_tail,
    );
    let mut expected_keys = expected.keys;
    if let Some(e) = &s.edit
        && let Some(r) = s.row_of_line(e.file, Side::New, e.line)
    {
        expected_keys[r] = CompactDiffKey::edit(e.file);
    }
    assert_eq!(s.rows, expected.rows);
    assert_eq!(s.keys, expected_keys);
    assert_eq!(s.file_rows, expected.file_rows);
    assert_eq!(s.hunk_rows, expected.hunk_rows);
}

#[test]
fn diff_view_stack_key_callback_matches_to_key_string_across_all_variants() {
    let dup_patch = concat!(
        "diff --git a/dup.rs b/dup.rs\n",
        "--- a/dup.rs\n",
        "+++ b/dup.rs\n",
        "@@ -1,2 +1,2 @@\n",
        " let a = 1;\n",
        "-old\n",
        "+new\n",
        "@@ -1,2 +1,2 @@\n",
        " let a = 1;\n",
        "-old2\n",
        "+new2\n",
        "diff --git a/bin.dat b/bin.dat\n",
        "Binary files a/bin.dat and b/bin.dat differ\n",
    );
    let mut files = crate::diff::parse(dup_patch);
    let old_c = numbered(12);
    let new_c = old_c.replace("line 6\n", "line six\n");
    files.push(FileDiff::from_texts("c.rs", &old_c, &new_c));
    let old_d = numbered(30);
    let new_d = old_d.replace("line 15\n", "line fifteen\n");
    files.push(FileDiff::from_texts("d.rs", &old_d, &new_d));

    let mut diff = DiffState::new(files);
    assert!(diff.start_edit(2, 6, DiffOptions::new()));

    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> rune::El {
        DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .key("diff")
            .build(s, &crate::Kit::neutral(true))
            .h_full()
    }

    let mut rt = rune::Runtime::new(App { diff }, view, (800.0, 2400.0), rune::Env::new(true, 1.0));
    for mode in [DiffMode::Unified, DiffMode::Split, DiffMode::Unified] {
        rt.update(|s, _| s.diff.set_mode(mode));
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        let expected: HashSet<String> = rt.state.diff.keys.iter().map(|k| k.to_key_string()).collect();
        let mounted: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting && e.path.starts_with("diff/scroll/rows/"))
            .filter_map(|e| {
                let tail = e.path.strip_prefix("diff/scroll/rows/")?;
                (!tail.contains('/')).then(|| tail.to_owned())
            })
            .collect();
        assert!(!mounted.is_empty(), "DiffView must mount rows in {mode:?}");
        for k in &mounted {
            assert!(expected.contains(k), "mounted row key {k:?} missing from CompactDiffKey::to_key_string()");
        }
        // Verify all key variants (File, Note, Gap, Context, Old, New, dup, Edit) appear with exact strings.
        assert!(mounted.iter().any(|k| k == "df0"));
        assert!(mounted.iter().any(|k| k == "df0.c1#1"));
        assert!(mounted.iter().any(|k| k == "df1.note"));
        assert!(mounted.iter().any(|k| k == "df2.edit"));
        assert!(mounted.iter().any(|k| k == "df3.g0"));
        assert!(mounted.iter().any(|k| k == "df3.o15"));
        if mode == DiffMode::Unified {
            assert!(mounted.iter().any(|k| k == "df3.n15"));
        }
    }
}

#[test]
fn set_mode_round_trip_uses_alt_layout_and_preserves_exact_keys_rev_rows_and_keys() {
    let mut s = DiffState::new(multi_hunk_diff());
    assert!(!s.has_alt_layout(DiffMode::Split));
    assert!(!s.has_alt_layout(DiffMode::Unified));

    let u_rev = s.keys_rev();
    let u_rows = s.rows.clone();
    let u_keys = s.keys.clone();
    let u_file_rows = s.file_rows.clone();
    let u_hunk_rows = s.hunk_rows.clone();

    // Anchor visible_rows on file 1's header (`df1`), which exists in both modes.
    let df1_unified = u_file_rows[1] as usize;
    s.set_visible_rows(df1_unified..df1_unified + 10);

    // Unified -> Split (cache miss: builds Split, caches Unified).
    s.set_mode(DiffMode::Split);
    assert!(s.has_alt_layout(DiffMode::Unified));
    let s_rev = s.keys_rev();
    assert_ne!(s_rev, u_rev);
    let s_rows = s.rows.clone();
    let s_keys = s.keys.clone();
    let s_file_rows = s.file_rows.clone();
    let s_hunk_rows = s.hunk_rows.clone();
    assert_ne!(s_rows.len(), u_rows.len());
    assert_eq!(s.visible_rows().start, s_file_rows[1] as usize);

    // Split -> Unified (cache HIT: O(1) swap, restores exact keys_rev, rows, keys, indices,
    // and shrinks Split's slack capacity once when stashed).
    s.set_mode(DiffMode::Unified);
    assert!(s.has_alt_layout(DiffMode::Split));
    assert_eq!(s.keys_rev(), u_rev);
    assert_eq!(s.rows, u_rows);
    assert_eq!(s.keys, u_keys);
    assert_eq!(s.file_rows, u_file_rows);
    assert_eq!(s.hunk_rows, u_hunk_rows);
    assert_eq!(s.visible_rows().start, df1_unified);
    let u_rows_ptr = s.rows.as_ptr();
    let u_keys_ptr = s.keys.as_ptr();
    let split_cached_bytes = s.alt_layout_allocated_bytes().expect("Split alt_layout bytes");
    let expected_split_min = s_rows.len() * std::mem::size_of::<Row>()
        + s_keys.len() * std::mem::size_of::<CompactDiffKey>()
        + s_file_rows.len() * std::mem::size_of::<u32>()
        + s_hunk_rows.len() * std::mem::size_of::<u32>();
    assert_eq!(split_cached_bytes, expected_split_min, "stashed Split layout must shrink spare capacity");

    // Unified -> Split (cache HIT: O(1) swap; Split is now shrunk to exact capacity).
    s.set_mode(DiffMode::Split);
    assert!(s.has_alt_layout(DiffMode::Unified));
    assert_eq!(s.keys_rev(), s_rev);
    assert_eq!(s.rows, s_rows);
    assert_eq!(s.keys, s_keys);
    assert_eq!(s.file_rows, s_file_rows);
    assert_eq!(s.hunk_rows, s_hunk_rows);
    assert_eq!(s.visible_rows().start, s_file_rows[1] as usize);
    let s_rows_ptr = s.rows.as_ptr();
    let s_keys_ptr = s.keys.as_ptr();

    // Subsequent Split <-> Unified toggles reuse the exact same Vec allocations with zero copies.
    s.set_mode(DiffMode::Unified);
    assert_eq!(s.rows.as_ptr(), u_rows_ptr);
    assert_eq!(s.keys.as_ptr(), u_keys_ptr);
    s.set_mode(DiffMode::Split);
    assert_eq!(s.rows.as_ptr(), s_rows_ptr);
    assert_eq!(s.keys.as_ptr(), s_keys_ptr);
    s.set_mode(DiffMode::Unified);
    assert_eq!(s.rows.as_ptr(), u_rows_ptr);
    assert_eq!(s.keys.as_ptr(), u_keys_ptr);

    // Calling set_mode with the current mode is a no-op.
    let rev_before = s.rev();
    s.set_mode(DiffMode::Unified);
    assert_eq!(s.rev(), rev_before);
    assert!(s.has_alt_layout(DiffMode::Split));

    // clear_alt_layout, trim_chunks_to_visible, and rest release the cached layout cleanly.
    s.clear_alt_layout();
    assert!(!s.has_alt_layout(DiffMode::Split));
    s.set_mode(DiffMode::Split);
    assert!(s.has_alt_layout(DiffMode::Unified));
    s.trim_chunks_to_visible();
    assert!(!s.has_alt_layout(DiffMode::Unified));
    s.set_mode(DiffMode::Unified);
    assert!(s.has_alt_layout(DiffMode::Split));
    s.rest();
    assert!(!s.has_alt_layout(DiffMode::Split));
}

#[test]
fn mutations_invalidate_alt_layout_so_stale_rows_never_resurface() {
    // 1. Expand / collapse context gaps.
    let mut s = DiffState::new(multi_hunk_diff());
    warm_split_cache(&mut s);
    s.expand(0, 0, Expand::Down);
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    s.set_gaps_expanded(true);
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    s.set_gaps_expanded(false);
    assert_split_matches_fresh(&mut s);

    // 2. Collapse / uncollapse file.
    warm_split_cache(&mut s);
    s.set_collapsed(0, true);
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    s.set_collapsed(0, false);
    assert_split_matches_fresh(&mut s);

    // 3. Filter via show_only.
    warm_split_cache(&mut s);
    s.show_only(Some(1));
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    s.show_only(None);
    assert_split_matches_fresh(&mut s);

    // 4. Inline editing lifecycle (start, move/place, stop, cancel).
    warm_split_cache(&mut s);
    assert!(s.start_edit(0, 10, DiffOptions::new()));
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    s.edit_place(0, 60, 0.0);
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    s.stop_edit();
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    assert!(s.start_edit(0, 10, DiffOptions::new()));
    warm_split_cache(&mut s);
    assert!(s.cancel_edit());
    assert_split_matches_fresh(&mut s);

    // 5. Replacing files via set_files / adopt_prepared / take_files.
    warm_split_cache(&mut s);
    s.set_files(vec![FileDiff::from_texts("c.rs", "a\nb\n", "a\nB\nc\n")]);
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    let prep = PreparedDiff::new(multi_hunk_diff());
    assert!(s.adopt_prepared(prep).is_some());
    assert_split_matches_fresh(&mut s);

    warm_split_cache(&mut s);
    assert_eq!(s.take_files().len(), 2);
    assert!(!s.has_alt_layout(DiffMode::Split));
    assert_eq!(s.row_count(), 0);

    // 6. Attached text mutations on patch-only diffs.
    let patch = concat!(
        "diff --git a/p.rs b/p.rs\n",
        "--- a/p.rs\n",
        "+++ b/p.rs\n",
        "@@ -20,3 +20,3 @@\n",
        " line 20\n",
        "-line 21\n",
        "+line twenty-one\n",
        " line 22\n",
    );
    let mut p = DiffState::new(crate::diff::parse(patch));
    warm_split_cache(&mut p);
    assert!(p.attach_file_text(0, numbered(40)));
    assert_split_matches_fresh(&mut p);

    warm_split_cache(&mut p);
    assert!(p.detach_file_text(0).is_some());
    assert_split_matches_fresh(&mut p);

    assert!(p.attach_file_text(0, numbered(40)));
    warm_split_cache(&mut p);
    assert!(!p.clear_attached_texts().is_empty());
    assert_split_matches_fresh(&mut p);
}

#[test]
fn build_layout_presizes_est_rows_with_expanded_folds_and_gaps() {
    let mut s = DiffState::new(multi_hunk_diff());
    // Folded Unified: exact capacity (file headers + gaps + hunk lines).
    assert_eq!(s.rows.capacity(), s.rows.len());
    assert_eq!(s.keys.capacity(), s.keys.len());

    // Expanded Unified: includes all revealed context fold lines with zero Vec doubling.
    s.set_gaps_expanded(true);
    assert!(s.rows.len() > 200);
    assert_eq!(s.rows.capacity(), s.rows.len());
    assert_eq!(s.keys.capacity(), s.keys.len());

    // Partial fold expansion in Unified: splice matches a fresh exact-capacity `build_layout`.
    s.set_gaps_expanded(false);
    s.expand(0, 1, Expand::Down);
    s.expand(0, 1, Expand::Up);
    assert_matches_full_layout(&s, "partial fold expansion");
    let built = layout::build_layout(&s.files, &s.ui, &s.gaps, DiffMode::Unified, s.only, None, s.show_unknown_tail);
    assert_eq!(built.rows.capacity(), built.rows.len());
    assert_eq!(built.keys.capacity(), built.keys.len());

    // Split mode pre-sizes without reallocation (capacity >= len).
    s.set_mode(DiffMode::Split);
    assert!(s.rows.capacity() >= s.rows.len());
    assert!(s.keys.capacity() >= s.keys.len());
}

#[test]
fn edit_tail_with_collapsed_context_presizes_est_rows_without_reallocation() {
    let mut s = DiffState::new(multi_hunk_diff());
    assert!(s.start_edit(0, 10, DiffOptions::new()));
    // Collapse context folds while still editing so `EditTail` rows are emitted past the last visible hunk.
    s.set_gaps_expanded(false);
    assert!(s.rows.iter().any(|r| matches!(r, Row::EditTail { .. })));
    assert_eq!(s.rows.capacity(), s.rows.len());
    assert_eq!(s.keys.capacity(), s.keys.len());
}

#[test]
fn find_key_row_binary_search_matches_linear_scan_across_all_key_kinds() {
    let dup_patch = concat!(
        "diff --git a/dup.rs b/dup.rs\n",
        "--- a/dup.rs\n",
        "+++ b/dup.rs\n",
        "@@ -1,2 +1,2 @@\n",
        " let a = 1;\n",
        "-old\n",
        "+new\n",
        "@@ -1,2 +1,2 @@\n",
        " let a = 1;\n",
        "-old2\n",
        "+new2\n",
        "diff --git a/bin.dat b/bin.dat\n",
        "Binary files a/bin.dat and b/bin.dat differ\n",
    );
    let mut files = crate::diff::parse(dup_patch);
    files.extend(multi_hunk_diff());
    let mut s = DiffState::new(files);
    // Partially expand both ends of a middle gap in monotonic file 2 so top Ctx, Gap, and bottom Ctx coexist.
    s.expand(2, 1, Expand::Down);
    s.expand(2, 1, Expand::Up);
    assert!(s.is_file_monotonic(2));
    assert!(s.is_file_monotonic(3));
    assert!(!s.is_file_monotonic(0));
    assert!(s.start_edit(3, 60, DiffOptions::new()));

    for mode in [DiffMode::Unified, DiffMode::Split] {
        s.set_mode(mode);
        for (idx, &k) in s.keys.iter().enumerate() {
            assert_eq!(s.find_key_row(k), Some(idx), "mode={mode:?} key={k} idx={idx}");
        }
        // Paired added line `df2.n61` (old 60 -> new 61 after the 2-line change at line 10)
        // exists in Unified and is absent as a standalone key in Split.
        let paired_new = CompactDiffKey::new(2, DiffKeyKind::New, 61, 0);
        let linear = s.keys.iter().position(|&k| k == paired_new);
        assert_eq!(s.find_key_row(paired_new), linear);
        if mode == DiffMode::Unified {
            assert!(linear.is_some());
        } else {
            assert_eq!(linear, None);
        }
        // Out-of-range file and missing gap return None.
        assert_eq!(s.find_key_row(CompactDiffKey::new(99, DiffKeyKind::File, 0, 0)), None);
        assert_eq!(s.find_key_row(CompactDiffKey::new(2, DiffKeyKind::Gap, 99, 0)), None);
    }
}

fn assert_matches_full_layout(s: &DiffState, label: &str) {
    let expected = layout::build_layout(
        &s.files,
        &s.ui,
        &s.gaps,
        s.mode,
        s.only,
        s.edit.as_ref().map(|e| (e.file, e.line, e.line_count())),
        s.show_unknown_tail,
    );
    let mut expected_keys = expected.keys;
    if let Some(e) = &s.edit
        && let Some(r) = s.row_of_line(e.file, Side::New, e.line)
    {
        expected_keys[r] = CompactDiffKey::edit(e.file);
    }
    assert_eq!(s.rows, expected.rows, "{label}: rows");
    assert_eq!(s.keys, expected_keys, "{label}: keys");
    assert_eq!(s.file_rows, expected.file_rows, "{label}: file_rows");
    assert_eq!(s.hunk_rows, expected.hunk_rows, "{label}: hunk_rows");
}

#[test]
fn rebuild_file_and_move_edit_key_match_full_layout() {
    use crate::diff::edit::Keyed;
    use rune::{Key, KeyEvent, Mods, Tx};

    let key = |k: Key| KeyEvent { key: k, mods: Mods::default() };
    let mut tx = Tx::default();

    for mode in [DiffMode::Unified, DiffMode::Split] {
        let mut base = multi_hunk_diff();
        let files = vec![
            base.remove(0),
            FileDiff::from_texts("noeof.rs", "alpha\nbeta\n", "alpha\nBETA"),
            base.remove(0),
            FileDiff::from_texts("same.rs", "one\ntwo\n", "one\ntwo\n"),
        ];
        let mut s = DiffState::new(files);
        s.set_mode(mode);

        // Collapse / unfold file 0 shifts trailing files and remaps anchored visible_rows.
        let f2 = s.file_rows[2] as usize;
        s.set_visible_rows(f2..f2 + 5);
        s.set_collapsed(0, true);
        assert_matches_full_layout(&s, "collapse file 0");
        assert_eq!(s.visible_rows().start, s.file_rows[2] as usize);
        s.set_collapsed(0, false);
        assert_matches_full_layout(&s, "unfold file 0");
        assert_eq!(s.visible_rows().start, s.file_rows[2] as usize);

        // Gap expansion splices file 0 cleanly.
        s.expand(0, 1, Expand::Down);
        assert_matches_full_layout(&s, "expand file 0 down");
        s.expand(0, 1, Expand::Up);
        assert_matches_full_layout(&s, "expand file 0 up");

        // EditTail creation and in-place caret moves (Up/Down, Left/Right across and within lines).
        assert!(s.start_edit(1, 2, DiffOptions::new()));
        assert_matches_full_layout(&s, "start_edit file 1");
        s.edit_field_opt().unwrap().set_caret(4);
        assert_eq!(s.edit_typed(&key(Key::Enter), &mut tx), Keyed::Changed);
        assert!(s.rows.iter().any(|r| matches!(r, Row::EditTail { f: 1, new: 3 })));
        assert_matches_full_layout(&s, "enter creates EditTail");

        let rows_ptr = s.rows.as_ptr();
        let krev = s.keys_rev();
        assert_eq!(s.edit_typed(&key(Key::Up), &mut tx), Keyed::Moved);
        assert_eq!(s.rows.as_ptr(), rows_ptr, "Up must move edit key without reallocating rows");
        assert_ne!(s.keys_rev(), krev);
        assert_matches_full_layout(&s, "Up from EditTail");

        assert_eq!(s.edit_typed(&key(Key::Down), &mut tx), Keyed::Moved);
        assert_matches_full_layout(&s, "Down back to EditTail");
        assert_eq!(s.edit_typed(&key(Key::Up), &mut tx), Keyed::Moved);

        // Same-line place_byte bumps rev while preserving keys_rev and rows buffer.
        s.edit_place_byte(1, 2, 0);
        let (rev_same, krev_same) = (s.rev(), s.keys_rev());
        s.edit_place_byte(1, 2, 0);
        assert_eq!(s.rev(), rev_same + 1);
        assert_eq!(s.keys_rev(), krev_same);
        assert_eq!(s.rows.as_ptr(), rows_ptr);

        // Left crosses from start of line 2 to end of line 1; same-line Left/Right pass through.
        assert_eq!(s.edit_typed(&key(Key::Left), &mut tx), Keyed::Moved);
        assert_matches_full_layout(&s, "Left across line boundary");
        s.edit_place_byte(1, 1, 2);
        let (rev_mid, krev_mid) = (s.rev(), s.keys_rev());
        assert_eq!(s.edit_typed(&key(Key::Left), &mut tx), Keyed::Pass);
        assert_eq!(s.edit_typed(&key(Key::Right), &mut tx), Keyed::Pass);
        assert_eq!(s.rev(), rev_mid);
        assert_eq!(s.keys_rev(), krev_mid);
        s.edit_place_byte(1, 1, "alpha".len());
        assert_eq!(s.edit_typed(&key(Key::Right), &mut tx), Keyed::Moved);
        assert_matches_full_layout(&s, "Right across line boundary");

        // Cross-line edit_place_byte jumps directly to EditTail without reallocating rows.
        let krev_jump = s.keys_rev();
        s.edit_place_byte(1, 3, 0);
        assert_ne!(s.keys_rev(), krev_jump);
        assert_eq!(s.rows.as_ptr(), rows_ptr);
        assert_matches_full_layout(&s, "place_byte to EditTail");

        // Switching edit to another file clears the previous file's edit key and EditTail.
        assert!(s.start_edit(0, 10, DiffOptions::new()));
        assert_matches_full_layout(&s, "switch edit from file 1 to file 0");

        // Moving into and out of a collapsed gap while editing matches full layout.
        s.set_gaps_expanded(false);
        assert_matches_full_layout(&s, "collapse gaps while editing");
        s.edit_place_byte(0, 30, 0);
        assert_matches_full_layout(&s, "caret into hidden gap");
        let krev_hidden = s.keys_rev();
        s.edit_place_byte(0, 31, 0);
        assert_eq!(s.keys_rev(), krev_hidden);
        assert_matches_full_layout(&s, "caret stays in hidden gap");
        s.edit_place_byte(0, 60, 0);
        assert_ne!(s.keys_rev(), krev_hidden);
        assert_matches_full_layout(&s, "caret back to visible hunk");

        // Collapsing a sibling file while editing shifts the edited file's edit key intact.
        assert!(s.start_edit(2, 10, DiffOptions::new()));
        s.set_collapsed(0, true);
        assert_matches_full_layout(&s, "collapse sibling while editing file 2");
        s.set_collapsed(0, false);

        // Zero-hunk edited file and `show_only` filter both fall back cleanly.
        assert!(s.start_edit(3, 1, DiffOptions::new()));
        assert_eq!(s.edit_typed(&key(Key::Down), &mut tx), Keyed::Moved);
        assert_matches_full_layout(&s, "zero-hunk file caret move");
        s.show_only(Some(3));
        assert_eq!(s.edit_typed(&key(Key::Up), &mut tx), Keyed::Moved);
        assert_matches_full_layout(&s, "show_only caret move");
        s.set_collapsed(3, true);
        assert_matches_full_layout(&s, "show_only collapse");
        s.set_collapsed(3, false);
        s.show_only(None);
        s.stop_edit();
        assert_matches_full_layout(&s, "stop_edit");
    }

    // Deferred attached text lifecycle splices only the target file.
    let patch = concat!(
        "diff --git a/p0.rs b/p0.rs\n--- a/p0.rs\n+++ b/p0.rs\n@@ -20,3 +20,3 @@\n line 20\n-line 21\n+line A\n line 22\n",
        "diff --git a/p1.rs b/p1.rs\n--- a/p1.rs\n+++ b/p1.rs\n@@ -20,3 +20,3 @@\n line 20\n-line 21\n+line B\n line 22\n",
        "diff --git a/p2.rs b/p2.rs\n--- a/p2.rs\n+++ b/p2.rs\n@@ -20,3 +20,3 @@\n line 20\n-line 21\n+line C\n line 22\n",
    );
    let mut p = DiffState::new(crate::diff::parse(patch));
    assert!(p.request_expand(1, 0, Expand::Down));
    assert_matches_full_layout(&p, "request_expand pending");
    let krev_pending = p.keys_rev();
    p.fail_file_text(1);
    assert_eq!(p.keys_rev(), krev_pending);
    assert_matches_full_layout(&p, "fail_file_text");
    assert!(p.request_expand(1, 0, Expand::Down));
    assert!(p.attach_file_text(1, numbered(40)));
    assert_matches_full_layout(&p, "attach_file_text");
    assert!(p.detach_file_text(1).is_some());
    assert_matches_full_layout(&p, "detach_file_text");
}

#[test]
fn start_edit_switch_preserves_visible_rows_and_bumps_rev_once() {
    let ten = numbered(10);
    let mut s = DiffState::new(vec![
        FileDiff::from_texts("a.rs", &ten, &ten),
        FileDiff::from_texts("b.rs", &ten, &ten),
    ]);
    assert!(s.start_edit(0, 1, DiffOptions::new()));
    assert_eq!(s.row_count(), 13);
    s.set_visible_rows(0..10);
    let (rev_before, krev_before) = (s.rev(), s.keys_rev());

    // Switching from file 0 to file 1 must splice both files before remapping `visible_rows`,
    // rather than clamping `0..10` to `0..4` on the intermediate 4-row layout.
    assert!(s.start_edit(1, 1, DiffOptions::new()));
    assert_eq!(s.row_count(), 13);
    assert_eq!(s.visible_rows(), 0..10);
    assert_eq!(s.rev(), rev_before + 1);
    assert_ne!(s.keys_rev(), krev_before);
    assert_matches_full_layout(&s, "switch edit from unchanged file 0 to file 1");

    // Reverse switch (1 -> 0) preserves `0..10` as well, and `a == b` deduplicates cleanly.
    let rev_rev = s.rev();
    assert!(s.start_edit(0, 2, DiffOptions::new()));
    assert_eq!(s.row_count(), 13);
    assert_eq!(s.visible_rows(), 0..10);
    assert_eq!(s.rev(), rev_rev + 1);
    assert_matches_full_layout(&s, "switch edit from unchanged file 1 back to file 0");

    let rev_dup = s.rev();
    s.rebuild_two_files(0, 0);
    assert_eq!(s.visible_rows(), 0..10);
    assert_eq!(s.rev(), rev_dup + 1);
    assert_matches_full_layout(&s, "rebuild_two_files deduplicates identical indices");
}
