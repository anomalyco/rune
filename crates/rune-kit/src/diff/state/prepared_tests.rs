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

#[test]
fn whole_mode_registers_rows_scope_and_blocks_keys_in_annotations() {
    struct App {
        diff: DiffState,
        whole: bool,
        last_took: Option<bool>,
    }
    fn view(s: &App, cx: &mut rune::Cx<App>) -> rune::El {
        cx.web_focus();
        let k = Kit::neutral(true);
        let dv = DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
            .whole(s.whole)
            .scroll_bar(true)
            .annotation(|_, a| {
                if a.id == "c1" {
                    el().key("whole-note-btn").size(120.0, 24.0).focusable(true).tab_always(true)
                } else {
                    el()
                }
            })
            .build(s, &k);
        col()
            .key("stop")
            .w_full()
            .h_full()
            .focusable(true)
            .on_key(|a: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
                let took = a.diff.key(ev, tx);
                a.last_took = Some(took);
                took
            })
            .child(dv)
    }

    let mut diff = DiffState::new(vec![
        FileDiff::from_texts("a.rs", "old a\n", "new a\n"),
        FileDiff::from_texts("b.rs", "old b\n", "new b\n"),
    ]);
    let at = LineRef::new(Side::New, 1);
    let sel = LineRange::line(0, at);
    diff.set_annotations(vec![Annotation::new(0, at, "c1")]);
    diff.set_selection(Some(sel));

    let mut rt = Runtime::new(App { diff, whole: true, last_took: None }, view, (640.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diff.view_scope.borrow().root, "diff");
    assert_eq!(rt.state.diff.view_scope.borrow().rows, "diff/rows");

    rt.update(|_, tx| tx.focus("whole-note-btn", true));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    for ev in [
        rune::KeyEvent { key: rune::Key::Text("]".into()), mods: rune::Mods::default() },
        rune::KeyEvent { key: rune::Key::Text("j".into()), mods: rune::Mods::default() },
        rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() },
    ] {
        rt.state.last_took = None;
        rt.key(ev);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.last_took, Some(false), "whole(true) must detect annotation focus and ignore nav/Escape");
    }
    assert_eq!(rt.state.diff.visible_file(), 0);
    assert_eq!(rt.state.diff.nav, None);
    assert_eq!(rt.state.diff.selection(), Some(sel));

    // Switching back to scrolled mode updates view_scope.rows to the scroll container's rows path.
    rt.update(|s, _| s.whole = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diff.view_scope.borrow().rows, "diff/scroll-scroll-area/scroll/rows");
}

#[test]
fn sticky_headers_disabled_suppresses_sticky_redraws_and_header_clearance() {
    struct App {
        diff: DiffState,
        sticky: bool,
        whole: bool,
    }
    let mut rt = Runtime::new(
        App { diff: DiffState::new(two_hunk_patch()), sticky: false, whole: false },
        |s: &App, _| {
            let k = Kit::neutral(true);
            col().w_full().h_full().child(
                DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                    .sticky_headers(s.sticky)
                    .whole(s.whole)
                    .build(s, &k),
            )
        },
        (500.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Attach full text so line 26 has plenty of lines above it when revealed.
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
    rt.update(|s, tx| {
        assert!(s.diff.attach_file_text(0, full));
        s.diff.set_gaps_expanded(true);
        s.diff.scroll_to_line(0, LineRef::new(Side::New, 26), tx);
    });
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }

    assert_eq!(rt.state.diff.sticky(), None);
    assert_eq!(rt.state.diff.sticky_file(), None);
    assert!(rt.find("diff/sticky").is_none());
    let find_el = |rt: &Runtime<App>, path: &str| {
        rt.elements().into_iter().find(|e| (e.path == path || e.path.ends_with(&format!("/{path}"))) && !e.exiting)
    };
    let line_26 = find_el(&rt, "diff/scroll/rows/df0.n26").expect("line 26 mounted");
    assert!(line_26.rect[1].abs() < 1.0, "sticky_headers(false) reveals target at top, got y={}", line_26.rect[1]);
    let vis_start = rt.state.diff.visible_rows().start as u32;
    assert!(vis_start > 0);
    assert_eq!(rt.state.diff.row_below_header(), Some(vis_start));
    // Visible-row updates never report sticky changes when sticky headers are off.
    assert!(!rt.state.diff.set_visible_rows(0..10).1);
    assert!(!rt.state.diff.set_visible_rows(10..20).1);

    // Re-enabling sticky headers restores sticky(), header clearance, and sticky header element.
    rt.update(|s, _| s.sticky = true);
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| s.diff.scroll_to_line(0, LineRef::new(Side::New, 26), tx));
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.diff.sticky(), Some(0));
    assert_eq!(rt.state.diff.sticky_file(), Some(0));
    assert!(rt.find("diff/sticky").is_some());
    let line_26_sticky = find_el(&rt, "diff/scroll/rows/df0.n26").expect("line 26 mounted with sticky");
    assert!(
        line_26_sticky.rect[1] >= 44.0,
        "sticky_headers(true) clears default 44 pt header, got y={}",
        line_26_sticky.rect[1]
    );
    assert!(rt.state.diff.row_below_header().unwrap() > rt.state.diff.visible_rows().start as u32);

    // whole(true) also disables sticky_enabled even when sticky_headers(true).
    rt.update(|s, _| s.whole = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.diff.sticky(), None);
    assert_eq!(rt.state.diff.sticky_file(), None);
}

#[test]
fn show_only_isolates_next_file_scroll_to_line_and_content_width() {
    let narrow = FileDiff::from_texts("narrow.rs", "let x = 1;\n", "let x = 2;\n");
    let wide_old = format!("let wide = \"{}\";\n{}", "a".repeat(240), numbered(40));
    let wide_new = format!("let wide = \"{}\";\n{}", "b".repeat(240), numbered(40));
    let wide = FileDiff::from_texts("wide.rs", &wide_old, &wide_new);

    struct App {
        diff: DiffState,
        next_fwd: Option<bool>,
        next_bwd: Option<bool>,
    }
    for mode in [DiffMode::Unified, DiffMode::Split] {
        let mut diff = DiffState::new(vec![narrow.clone(), wide.clone()]);
        diff.set_mode(mode);
        diff.set_collapsed(1, true);
        diff.show_only(Some(0));

        let mut rt = Runtime::new(
            App { diff, next_fwd: None, next_bwd: None },
            |s: &App, _| {
                let k = Kit::neutral(true);
                col().w_full().h_full().child(DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).build(s, &k))
            },
            (480.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let find_el = |rt: &Runtime<App>, path: &str| {
            rt.elements().into_iter().find(|e| (e.path == path || e.path.ends_with(&format!("/{path}"))) && !e.exiting)
        };
        // content_width ignores the hidden wide file when show_only(Some(0)) is active.
        let rows_narrow = find_el(&rt, "diff/scroll/rows").expect("rows mounted");
        assert!(
            rows_narrow.rect[2] <= 481.0,
            "mode={mode:?}: show_only(Some(0)) width should not include hidden wide file, got {}",
            rows_narrow.rect[2]
        );

        // next_file returns false in both directions while show_only is active.
        rt.update(|s, tx| {
            s.next_fwd = Some(s.diff.next_file(true, tx));
            s.next_bwd = Some(s.diff.next_file(false, tx));
        });
        assert_eq!(rt.state.next_fwd, Some(false));
        assert_eq!(rt.state.next_bwd, Some(false));
        assert_eq!(rt.state.diff.visible_file(), 0);

        // scroll_to_line on a hidden file is a strict no-op (does not uncollapse, expand, or rebuild).
        let rev_before = rt.state.diff.rev();
        let rows_before = rt.state.diff.row_count();
        rt.update(|s, tx| s.diff.scroll_to_line(1, LineRef::new(Side::New, 35), tx));
        assert!(rt.state.diff.collapsed(1), "hidden file stays collapsed");
        assert_eq!(rt.state.diff.rev(), rev_before);
        assert_eq!(rt.state.diff.row_count(), rows_before);
        assert_eq!(rt.state.diff.visible_file(), 0);
        assert_eq!(rt.state.diff.nav, None);

        // scroll_to_line on the active file still works.
        rt.update(|s, tx| s.diff.scroll_to_line(0, LineRef::new(Side::New, 1), tx));
        assert!(rt.state.diff.nav.is_some());

        // Switching to show_only(Some(1)) measures the wide file and widens the rows container.
        rt.update(|s, _| {
            s.diff.set_collapsed(1, false);
            s.diff.show_only(Some(1));
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let rows_wide = find_el(&rt, "diff/scroll/rows").expect("wide rows mounted");
        assert!(
            rows_wide.rect[2] > rows_narrow.rect[2] + 150.0,
            "mode={mode:?}: show_only(Some(1)) should measure active wide file, narrow={}, wide={}",
            rows_narrow.rect[2],
            rows_wide.rect[2]
        );
    }
}

#[test]
fn adopt_prepared_reusing_merges_both_discarded_vectors_and_short_circuits_ptr_eq() {
    // 1. State solely owns old files while prepared matches an external shared Rc:
    //    BOTH discarded_prepared and discarded_old are merged and returned for off-UI drop.
    let mut state = DiffState::new(vec![FileDiff::from_texts("old_only.rs", "a\n", "b\n")]);
    let shared: SharedFileDiffs = Rc::new(vec![
        FileDiff::from_texts("shared_a.rs", "1\n", "2\n"),
        FileDiff::from_texts("shared_b.rs", "3\n", "4\n"),
    ]);
    let shared_ptr = Rc::as_ptr(&shared) as usize;
    let prepared = PreparedDiff::new(vec![
        FileDiff::from_texts("shared_a.rs", "1\n", "2\n"),
        FileDiff::from_texts("shared_b.rs", "3\n", "4\n"),
    ]);

    let discarded =
        state.adopt_prepared_reusing(prepared, Some(&shared)).expect("both discarded vectors returned together");
    assert_eq!(state.files_ptr(), shared_ptr);
    assert_eq!(Rc::strong_count(&shared), 2);
    let paths: Vec<&str> = discarded.iter().map(FileDiff::path).collect();
    assert_eq!(paths, vec!["shared_a.rs", "shared_b.rs", "old_only.rs"]);

    // 2. When shared is Rc::ptr_eq to self.files and differs from prepared, the fallback skips
    //    re-comparing self.files and installs prepared without dropping the shared Rc.
    let same_rc = state.shared_files();
    assert!(Rc::ptr_eq(&same_rc, &shared));
    let fresh = PreparedDiff::new(vec![FileDiff::from_texts("fresh.rs", "x\n", "y\n")]);
    assert!(state.adopt_prepared_reusing(fresh, Some(&same_rc)).is_none());
    assert_eq!(state.files()[0].path(), "fresh.rs");
    assert_ne!(state.files_ptr(), shared_ptr);

    // 3. When shared differs from prepared and is NOT ptr_eq to self.files, self.files is still reused.
    let fresh_ptr = state.files_ptr();
    let dup_fresh = PreparedDiff::new(vec![FileDiff::from_texts("fresh.rs", "x\n", "y\n")]);
    let dup = state.adopt_prepared_reusing(dup_fresh, Some(&shared)).expect("duplicate prepared returned");
    assert_eq!(state.files_ptr(), fresh_ptr);
    assert_eq!(dup.len(), 1);
    assert_eq!(dup[0].path(), "fresh.rs");

    // 4. Adopting an empty PreparedDiff returns sole-owned old files and installs empty shared storage.
    let old_fresh =
        state.adopt_prepared_reusing(PreparedDiff::new(Vec::new()), Some(&shared)).expect("sole old files returned");
    assert_eq!(old_fresh.len(), 1);
    assert_eq!(old_fresh[0].path(), "fresh.rs");
    assert!(state.files().is_empty());
}
