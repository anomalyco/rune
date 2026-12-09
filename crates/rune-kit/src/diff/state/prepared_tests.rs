use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Env, Runtime, col, el, text};

use super::*;
use crate::Kit;
use crate::diff::{DiffOptions, DiffView, FileDiff, FoldRow, LineRef, Mark, Side, parse};
use crate::syntax::{Highlighter, Paint, Syntax};

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn two_hunk_patch() -> Vec<FileDiff> {
    let old = (1..=80).map(|i| format!("old {i}\n")).collect::<String>();
    let mut new_lines: Vec<String> = (1..=80).map(|i| format!("old {i}\n")).collect();
    new_lines[25] = "changed 26\n".into();
    new_lines[70] = "changed 71\n".into();
    let new = new_lines.concat();
    let full = FileDiff::from_texts("src/lib.rs", &old, &new);
    let patch = full.patch();
    parse(&patch)
}

#[test]
fn shared_files_zero_clone_and_off_ui_drop() {
    let f = FileDiff::from_texts("a.rs", "fn a() {}\n", "fn b() {}\n");
    let shared = Rc::new(vec![f]);
    let ptr = Rc::as_ptr(&shared) as usize;

    let mut s1 = DiffState::default();
    s1.set_shared_files(Rc::clone(&shared));
    assert_eq!(Rc::strong_count(&shared), 2);
    assert_eq!(s1.files_ptr(), ptr);

    let mut s2 = DiffState::default();
    s2.set_shared_files(s1.shared_files());
    assert_eq!(Rc::strong_count(&shared), 3);
    assert_eq!(s2.files_ptr(), ptr);

    // Dropping/consuming a shared viewer returns None without cloning.
    assert!(s2.into_files().is_none());
    assert_eq!(Rc::strong_count(&shared), 2);

    // Dropping the external handle makes s1 the sole owner; into_files unwraps in O(1).
    drop(shared);
    let owned = s1.into_files().expect("sole owner unwraps without cloning");
    assert_eq!(owned.len(), 1);
    assert_eq!(owned[0].path(), "a.rs");

    // take_files unwraps when uniquely owned and clears state.
    let mut s3 = DiffState::new(owned);
    let vec = s3.take_files();
    assert_eq!(vec.len(), 1);
    assert!(s3.files().is_empty());
    assert_eq!(s3.row_count(), 0);
}

#[test]
fn worker_prepared_adoption_reuses_matching_shared_and_returns_discarded() {
    let f0 = FileDiff::between(None, Some("added.rs".into()), "", "fn added() {}\n");
    let f1 = FileDiff::from_texts("mod.rs", "let a = 1;\n", "let a = 2;\n");
    let files_clone = vec![f0.clone(), f1.clone()];

    // Prepare on a background thread (verifies Send + 'static).
    let prepared = std::thread::spawn(move || {
        let mut p = PreparedDiff::with_options(vec![f0, f1], DiffMode::Split, true, Some(0));
        p.strip_sources();
        p
    })
    .join()
    .expect("worker thread panicked");

    assert!(!prepared.files()[0].expandable());

    let mut state = prepared.into_state();
    assert_eq!(state.mode(), DiffMode::Split);
    assert!(state.wrap());
    assert_eq!(state.only(), Some(0));
    // Sole side survived strip_sources().
    assert_eq!(state.sole_side(0), Some(Side::New));
    assert_eq!(state.single_column(0), Some(Side::New));
    // Only file 0's rows were built.
    assert!(state.row_count() >= 2);
    assert!(state.row_of_line(0, Side::New, 1).is_some());
    assert!(state.row_of_line(1, Side::New, 1).is_none());

    // Adopting matching prepared files reuses the existing Rc and returns the duplicate for off-UI drop.
    let before_ptr = state.files_ptr();
    let keep = state.shared_files();
    let mut same_files = files_clone.clone();
    for f in &mut same_files {
        f.strip_sources();
    }
    let prepared_same = PreparedDiff::with_options(same_files, DiffMode::Unified, false, None);
    let discarded = state.adopt_prepared(prepared_same);
    assert_eq!(state.files_ptr(), before_ptr, "matching files reuse existing Rc");
    assert_eq!(Rc::strong_count(&keep), 2);
    assert_eq!(discarded.as_ref().map(Vec::len), Some(2));
    assert_eq!(state.only(), None);
    assert!(state.row_of_line(1, Side::New, 1).is_some());

    // Adopting different files while `keep` still holds the old Rc returns None (no clone).
    let other = vec![FileDiff::from_texts("other.rs", "x\n", "y\n")];
    let discarded_shared = state.adopt_prepared(PreparedDiff::new(other));
    assert!(discarded_shared.is_none());
    assert_eq!(Rc::strong_count(&keep), 1);

    // Adopting another diff while `state` is sole owner returns the previous Vec for off-UI drop.
    let third = vec![FileDiff::from_texts("third.rs", "1\n", "2\n")];
    let discarded_old = state.adopt_prepared(PreparedDiff::new(third));
    assert_eq!(discarded_old.as_ref().map(|v| v[0].path()), Some("other.rs"));

    // into_state_reusing reuses external shared handle and returns duplicate.
    let ext_shared = state.shared_files();
    let ext_ptr = Rc::as_ptr(&ext_shared) as usize;
    let prep_reuse = PreparedDiff::new(vec![FileDiff::from_texts("third.rs", "1\n", "2\n")]);
    let (reused_state, dup) = prep_reuse.into_state_reusing(Some(&ext_shared));
    assert_eq!(reused_state.files_ptr(), ext_ptr);
    assert!(dup.is_some());
}

struct MockProvider {
    version: Cell<u64>,
    pending: Cell<bool>,
    calls: Cell<usize>,
    color: RefCell<Paint>,
}

impl DiffHighlightProvider for MockProvider {
    fn line_version(&self, _file: usize, _at: LineRef) -> u64 {
        self.version.get()
    }
    fn line_highlights(&self, _file: usize, _at: LineRef, text: &str) -> ProvidedHighlights {
        self.calls.set(self.calls.get() + 1);
        let end = text.len().min(3);
        ProvidedHighlights {
            runs: if end > 0 { vec![(0..end, *self.color.borrow())] } else { Vec::new() },
            pending: self.pending.get(),
        }
    }
}

#[test]
fn non_blocking_highlight_provider_preserves_pending_and_skips_sync_lexer() {
    let sync_calls = Rc::new(AtomicUsize::new(0));
    let sync_calls_cb = Rc::clone(&sync_calls);
    let mut diff = DiffState::new(two_hunk_patch());
    diff.set_highlighter(Highlighter::new(move |_, _| {
        sync_calls_cb.fetch_add(1, Ordering::SeqCst);
        panic!("synchronous highlighter must never run while a provider is installed");
    }));

    let provider = Rc::new(MockProvider {
        version: Cell::new(1),
        pending: Cell::new(true),
        calls: Cell::new(0),
        color: RefCell::new(Paint::Kind(Syntax::Keyword)),
    });
    diff.set_highlight_provider(provider.clone());

    // First paint returns colored pending runs without invoking synchronous lexing.
    let pending_hl = diff.line_highlights(0, LineRef::new(Side::New, 26), "changed 26");
    assert!(pending_hl.pending);
    assert_eq!(pending_hl.runs, vec![(0..3, Paint::Kind(Syntax::Keyword))]);
    assert_eq!(sync_calls.load(Ordering::SeqCst), 0);

    // Mount inside a real DiffView: renders without synchronous lexing.
    struct App {
        diff: DiffState,
    }
    let mut rt = Runtime::new(
        App { diff },
        |s: &App, _| {
            let k = Kit::neutral(true);
            col().w_full().h_full().child(DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).build(s, &k))
        },
        (720.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(sync_calls.load(Ordering::SeqCst), 0);
    let calls_after_mount = provider.calls.get();
    assert!(calls_after_mount > 0);

    // Attaching whole-file text preserves pending colored chunks without calling sync lexer.
    let full = (1..=80)
        .map(|i| {
            if i == 26 {
                "changed 26\n".into()
            } else if i == 71 {
                "changed 71\n".into()
            } else {
                format!("old {i}\n")
            }
        })
        .collect::<String>();
    rt.update(|s, _| {
        assert!(s.diff.attach_file_text(0, full));
    });
    assert_eq!(sync_calls.load(Ordering::SeqCst), 0);
    assert!(rt.state.diff.line_highlights(0, LineRef::new(Side::New, 26), "changed 26").pending);

    // Settling advances line_version -> memoized rows refresh to settled colors.
    provider.pending.set(false);
    *provider.color.borrow_mut() = Paint::Kind(Syntax::Function);
    provider.version.set(2);
    rt.update(|s, _| s.diff.invalidate_highlights());
    let settled = rt.state.diff.line_highlights(0, LineRef::new(Side::New, 26), "changed 26");
    assert!(!settled.pending);
    assert_eq!(settled.runs, vec![(0..3, Paint::Kind(Syntax::Function))]);
    assert_eq!(sync_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn nonmonotonic_overlapping_and_malformed_hunks_resolve_exact_rows() {
    // 1. Out-of-order hunks: hunk 0 at 50..52, hunk 1 at 10..12.
    let out_of_order = "\
--- a/weird.rs
+++ b/weird.rs
@@ -50,2 +50,2 @@
-old50
+new50
 keep51
@@ -10,2 +10,2 @@
-old10
+new10
 keep11
";
    let mut state = DiffState::new(parse(out_of_order));
    assert!(!state.is_file_monotonic(0));
    for mode in [DiffMode::Unified, DiffMode::Split] {
        state.set_mode(mode);
        let r50_old = state.row_of_line(0, Side::Old, 50).expect("old 50");
        let r50_new = state.row_of_line(0, Side::New, 50).expect("new 50");
        let r10_old = state.row_of_line(0, Side::Old, 10).expect("old 10");
        let r10_new = state.row_of_line(0, Side::New, 10).expect("new 10");
        assert!(r50_old < r10_old, "hunk 0 appears before hunk 1 in rows");
        assert_eq!(state.row_meta(r50_new).unwrap().new_line, Some(50));
        assert_eq!(state.row_meta(r10_new).unwrap().new_line, Some(10));
        assert_eq!(state.row_meta(r10_old).unwrap().old_line, Some(10));
        state.set_selection(Some(LineRange::line(0, LineRef::new(Side::New, 10))));
        assert_eq!(state.selected_text().as_deref(), Some("new10"));
    }

    // 2. Overlapping hunks: line 12 appears in both hunk 0 and hunk 1; backward scan picks last.
    let overlapping = "\
--- a/overlap.rs
+++ b/overlap.rs
@@ -10,4 +10,4 @@
 l10
 l11
-old12_first
+new12_first
 l13
@@ -12,3 +12,3 @@
-old12_second
+new12_second
 l13b
 l14
";
    let mut ov = DiffState::new(parse(overlapping));
    assert!(!ov.is_file_monotonic(0));
    let expected_last = ov.rows.iter().rposition(|&r| ov.row_line(r, Side::New) == Some(12)).expect("line 12 exists");
    assert_eq!(ov.row_of_line(0, Side::New, 12), Some(expected_last));
    ov.set_mode(DiffMode::Split);
    let expected_last_split =
        ov.rows.iter().rposition(|&r| ov.row_line(r, Side::New) == Some(12)).expect("line 12 exists in split");
    assert_eq!(ov.row_of_line(0, Side::New, 12), Some(expected_last_split));

    // 3. Monotonic file in Split + expanded context: binary search matches exhaustive scan on every row.
    let old = numbered(60);
    let mut new_lines: Vec<String> = (1..=60).map(|i| format!("line {i}\n")).collect();
    new_lines[10] = "LINE 11\n".into();
    new_lines[45] = "LINE 46\n".into();
    let mut mono = DiffState::new(vec![FileDiff::from_texts("mono.rs", &old, &new_lines.concat())]);
    assert!(mono.is_file_monotonic(0));
    mono.set_mode(DiffMode::Split);
    mono.expand(0, 1, Expand::Down);
    mono.expand(0, 1, Expand::Up);
    for (idx, &row) in mono.rows.iter().enumerate() {
        for side in [Side::Old, Side::New] {
            if let Some(n) = mono.row_line(row, side) {
                assert_eq!(mono.row_of_line(0, side, n), Some(idx), "mismatch on ({side:?}, {n})");
            }
        }
    }
    // Hidden context line returns None.
    assert_eq!(mono.row_of_line(0, Side::New, 1), None);
}

#[test]
fn deferred_gap_fetch_state_machine_and_view_hooks() {
    let files = two_hunk_patch();
    let mut full_lines: Vec<String> = (1..=80).map(|i| format!("old {i}\n")).collect();
    full_lines[25] = "changed 26\n".into();
    full_lines[70] = "changed 71\n".into();
    let full_text = full_lines.concat();

    // Unit-level state machine: Folded -> Pending -> TextFailed -> Folded -> Pending -> TextArrived.
    let mut st = DiffState::new(files.clone());
    assert!(!st.can_expand(0));
    assert!(st.hidden(0, 0).unwrap_or(0) > 0);
    // Plain expand() is a no-op without text.
    let rows_before = st.row_count();
    st.expand(0, 0, Expand::Up);
    assert_eq!(st.row_count(), rows_before);
    assert!(!st.gap_pending(0, 0));

    // request_expand asks for fetch once, deduplicates while pending.
    assert!(st.request_expand(0, 0, Expand::Up));
    assert!(st.gap_pending(0, 0));
    assert!(!st.request_expand(0, 0, Expand::Up));

    // Failure returns to folded so retry works.
    st.fail_file_text(0);
    assert!(!st.gap_pending(0, 0));
    assert!(st.request_expand_around(0, 1));
    assert!(st.gap_pending(0, 1));

    // Attaching text opens pending gap 1 from both ends and populates tail gap length.
    let hidden_before = st.hidden(0, 1).unwrap();
    assert!(st.attach_file_text(0, full_text.clone()));
    assert!(st.can_expand(0));
    assert!(!st.gap_pending(0, 1));
    assert_eq!(st.hidden(0, 1), Some(hidden_before.saturating_sub(2 * EXPAND_STEP)));
    assert!(st.hidden(0, 2).is_some_and(|n| n > 0), "tail gap gets real length");
    assert_eq!(st.line_text(0, LineRef::new(Side::New, 30)), Some("old 30"));
    assert_eq!(st.line_text(0, LineRef::new(Side::Old, 30)), Some("old 30"));

    // Expand all / collapse all.
    st.set_gaps_expanded(true);
    assert_eq!(st.hidden(0, 0), Some(0));
    assert_eq!(st.hidden(0, 1), Some(0));
    assert_eq!(st.hidden(0, 2), Some(0));
    st.set_gaps_expanded(false);
    assert!(st.hidden(0, 1).unwrap() > 0);

    // Detach returns owned text and refolds patch-only gaps.
    let detached = st.detach_file_text(0);
    assert_eq!(detached.as_deref(), Some(full_text.as_str()));
    assert!(!st.can_expand(0));
    assert_eq!(st.hidden(0, 2), None);

    // DiffView integration: on_fetch_text, sticky_headers, whole, file_note, decorate_row, marks, annotations.
    struct ViewApp {
        diff: DiffState,
        fetches: Vec<usize>,
        decorated: Cell<usize>,
        whole: bool,
        sticky: bool,
    }
    let mut mixed = files;
    mixed.push(FileDiff::between(Some("empty.txt".into()), Some("empty.txt".into()), "same\n", "same\n"));
    let mut d = DiffState::new(mixed);
    d.set_annotations(vec![Annotation::new(0, LineRef::new(Side::New, 26), "note-1")]);

    let mut rt = Runtime::new(
        ViewApp { diff: d, fetches: Vec::new(), decorated: Cell::new(0), whole: false, sticky: false },
        |s: &ViewApp, _| {
            let k = Kit::neutral(true);
            col().w_full().h_full().child(
                DiffView::new(|a: &ViewApp| &a.diff, |a: &mut ViewApp| &mut a.diff)
                    .fold_row(FoldRow::LineInfo)
                    .sticky_headers(s.sticky)
                    .whole(s.whole)
                    .annotation(|_, a| text(format!("comment: {}", a.id)))
                    .marks(|_, f, at| {
                        if f == 0 && at == LineRef::new(Side::New, 26) {
                            vec![(0..7, Mark::Active)]
                        } else {
                            Vec::new()
                        }
                    })
                    .file_note(|_, f| el().key(format!("custom-note-{f}")).child(text("custom empty note")))
                    .decorate_row(|a, meta, row_el| {
                        a.decorated.set(a.decorated.get() + 1);
                        let _ = (meta.index, meta.file, meta.kind);
                        row_el
                    })
                    .on_fetch_text(|a, f, _| a.fetches.push(f))
                    .build(s, &k),
            )
        },
        (720.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.decorated.get() > 0);
    // Sticky header is suppressed when sticky_headers(false).
    assert!(rt.find("diff/sticky").is_none());

    // Pressing the LineInfo expand words on gap 0 triggers on_fetch_text(0) and marks gap pending.
    assert!(rt.find("diff/scroll/rows/df0.g0/inner/content/words").is_some(), "gap words button mounted");
    rt.click("diff/scroll/rows/df0.g0/inner/content/words");
    assert_eq!(rt.state.fetches, vec![0]);
    assert!(rt.state.diff.gap_pending(0, 0));

    // Switch to whole(true) mode: renders all rows including custom file_note without inner scroll.
    rt.update(|s, _| {
        s.whole = true;
        s.diff.attach_file_text(0, full_text.clone());
    });
    rt.frame(0.0);
    assert!(rt.find("diff/scroll").is_none(), "whole mode omits inner scroll container");
    assert!(rt.find("diff/rows/df1.note").is_some(), "custom file_note row rendered in whole mode");
    assert!(!rt.state.diff.gap_pending(0, 0));
}

#[test]
fn inline_source_backed_editing_remains_intact_with_shared_rc_storage() {
    let file = FileDiff::from_texts("edit.rs", "one\ntwo\nthree\n", "one\nTWO\nthree\n");
    let mut st = DiffState::new(vec![file]);
    assert!(st.can_edit(0));
    assert!(st.start_edit(0, 2, DiffOptions::new()));
    assert_eq!(st.editing(), Some(0));
    assert_eq!(st.edit_line(), Some(LineRef::new(Side::New, 2)));
    assert!(st.row_of_line(0, Side::New, 2).is_some());
    assert!(st.cancel_edit());
    assert_eq!(st.editing(), None);
    assert_eq!(st.files()[0].text(Side::New), Some("one\nTWO\nthree\n"));
}
