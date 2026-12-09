use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::*;

fn key(k: Key) -> KeyEvent {
    KeyEvent {
        key: k,
        mods: Mods::default(),
    }
}

fn shift(k: Key) -> KeyEvent {
    KeyEvent {
        key: k,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    }
}

fn find_a11y<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"]
        .as_array()?
        .iter()
        .find_map(|c| find_a11y(c, k))
}

#[test]
fn parse_unified_diff_handles_multi_file_rename_binary_and_no_newline() {
    let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@ fn main()
 alpha
-beta
+BETA
+gamma
 delta
\\ No newline at end of file
diff --git a/old.txt b/new.txt
rename from old.txt
rename to new.txt
diff --git a/img.png b/img.png
Binary files a/img.png and b/img.png differ
";
    let files = parse(patch);
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].path(), "src/lib.rs");
    assert_eq!(files[0].additions(), 2);
    assert_eq!(files[0].deletions(), 1);
    assert_eq!(files[0].hunks[0].section, "fn main()");
    assert!(files[0].hunks[0].lines.last().expect("last").no_newline);
    assert_eq!(files[1].status, FileStatus::Renamed);
    assert_eq!(files[1].old_path.as_deref(), Some("old.txt"));
    assert_eq!(files[1].new_path.as_deref(), Some("new.txt"));
    assert_eq!(files[2].status, FileStatus::Modified);
    assert!(files[2].binary);
}

#[test]
fn file_diff_between_computes_hunks_and_unfolds_context_gaps() {
    let old: String = (1..=12).map(|i| format!("line {i}\n")).collect();
    let new: String = (1..=12)
        .map(|i| match i {
            2 => "LINE 2\n".to_owned(),
            11 => "LINE 11\n".to_owned(),
            _ => format!("line {i}\n"),
        })
        .collect();

    let fd =
        FileDiff::between_with_context(Some("a.txt".into()), Some("a.txt".into()), &old, &new, 1);
    assert_eq!(fd.hunks.len(), 2);
    assert_eq!(fd.additions(), 2);
    assert_eq!(fd.deletions(), 2);

    let mut st = DiffState::new(vec![fd]);
    // Gap 1 sits between hunk 0 (lines 1..=3) and hunk 1 (lines 10..=12): 6 hidden lines (4..=9).
    let gap = st.visible_rows().iter().find(|r| {
        matches!(
            r,
            DiffVisibleRow::FoldGap {
                gap_index: 1,
                hidden_lines: 6,
                ..
            }
        )
    });
    assert!(
        gap.is_some(),
        "expected 6-line middle gap: {:?}",
        st.visible_rows()
    );

    // Expand 2 lines -> 2 ExpandedContext rows + 4 remaining hidden lines.
    assert!(st.expand_gap(0, 1, 2));
    let ctx: Vec<&str> = st
        .visible_rows()
        .iter()
        .filter_map(|r| match r {
            DiffVisibleRow::ExpandedContext { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ctx, vec!["line 4", "line 5"]);
    assert!(st.visible_rows().iter().any(|r| matches!(
        r,
        DiffVisibleRow::FoldGap {
            gap_index: 1,
            hidden_lines: 4,
            ..
        }
    )));

    // Expand remainder -> gap disappears.
    assert!(st.expand_gap(0, 1, 10));
    assert!(
        !st.visible_rows()
            .iter()
            .any(|r| matches!(r, DiffVisibleRow::FoldGap { gap_index: 1, .. }))
    );

    st.reset_folds();
    assert!(st.visible_rows().iter().any(|r| matches!(
        r,
        DiffVisibleRow::FoldGap {
            gap_index: 1,
            hidden_lines: 6,
            ..
        }
    )));
}

#[test]
fn patch_only_diff_keeps_gaps_collapsed() {
    let patch = concat!(
        "--- a/a.txt\n",
        "+++ b/a.txt\n",
        "@@ -1,2 +1,2 @@\n",
        "-a\n",
        "+A\n",
        " b\n",
        "@@ -10,2 +10,2 @@\n",
        "-j\n",
        "+J\n",
        " k\n",
    );
    let mut st = DiffState::new(parse(patch));
    assert_eq!(st.files()[0].backing(), DiffBacking::PatchOnly);
    assert!(!st.expand_gap(0, 1, 5));
    st.expand_all_context(0);
    assert!(
        !st.visible_rows()
            .iter()
            .any(|r| matches!(r, DiffVisibleRow::ExpandedContext { .. }))
    );
}

#[test]
fn diff_state_keyboard_nav_hunk_jump_selection_copy_split_and_collapse() {
    let old: String = (1..=10).map(|i| format!("l{i}\n")).collect();
    let new: String = (1..=10)
        .map(|i| match i {
            2 => "L2\n".to_owned(),
            9 => "L9\n".to_owned(),
            _ => format!("l{i}\n"),
        })
        .collect();
    let fd = FileDiff::from_texts_with_context("f.rs", &old, &new, 1);
    let mut st = DiffState::new(vec![fd]);

    // Down moves to first line; Shift+Down extends selection; Cmd+C copies selected lines.
    assert_eq!(st.handle_key(&key(Key::Down), 10), DiffKeyAction::Handled);
    assert_eq!(
        st.cursor(),
        Some(DiffLineRef {
            file: 0,
            hunk: 0,
            line: 0,
            side: Side::New
        })
    );
    assert!(matches!(
        st.handle_key(&shift(Key::Down), 10),
        DiffKeyAction::SelectionChanged(Some(_))
    ));
    assert_eq!(
        st.handle_key(&key(Key::Command('c')), 10),
        DiffKeyAction::CopyText("l1\nl2".into())
    );

    // Enter requests commenting; Escape clears selection.
    assert!(matches!(
        st.handle_key(&key(Key::Enter), 10),
        DiffKeyAction::Comment(_)
    ));
    assert_eq!(
        st.handle_key(&key(Key::Escape), 10),
        DiffKeyAction::SelectionChanged(None)
    );

    // ']' jumps to hunk 1, '[' jumps back to hunk 0.
    assert_eq!(
        st.handle_key(&key(Key::Text("]".into())), 10),
        DiffKeyAction::JumpHunk { file: 0, hunk: 1 }
    );
    assert_eq!(
        st.handle_key(&key(Key::Text("[".into())), 10),
        DiffKeyAction::JumpHunk { file: 0, hunk: 0 }
    );

    // Split mode pairs removed + added side-by-side and Left/Right switches side.
    st.set_mode(DiffMode::Split);
    st.set_cursor(Some(DiffLineRef {
        file: 0,
        hunk: 0,
        line: 2,
        side: Side::New,
    }));
    st.handle_key(&key(Key::Left), 10);
    assert_eq!(st.cursor().map(|c| c.side), Some(Side::Old));
    assert_eq!(st.selected_text().as_deref(), Some("l2"));

    // Highlights lookup by (file, side, line_number).
    st.set_highlights(vec![DiffHighlight {
        file: 0,
        side: Side::New,
        line_number: 2,
        range: 0..2,
        key: "hl-0".into(),
        active: true,
    }]);
    assert_eq!(st.highlights_for(0, Side::New, 2).count(), 1);
    assert_eq!(st.highlights_for(0, Side::Old, 2).count(), 0);

    // Collapsing file hides all non-header rows and clears cursor inside that file.
    assert!(st.toggle_file_collapsed(0));
    assert_eq!(st.visible_rows().len(), 1);
    assert_eq!(st.cursor(), None);
}

#[test]
fn headless_diff_builder_virtualizes_and_wires_aria() {
    struct App {
        diff: DiffState,
        copied: Option<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        HeadlessDiff::new("review")
            .label("Pull request diff")
            .container(col().size(320.0, 140.0))
            .estimated_row_height(20.0)
            .state(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
            .render_row(|a: &App, idx, r| {
                let total = a.diff.visible_rows().len();
                match *r {
                    DiffVisibleRow::FileHeader { file, collapsed } => aria_diff_file(
                        row()
                            .size(300.0, 20.0)
                            .child(text(a.diff.files()[file].path())),
                        a.diff.files()[file].path(),
                        collapsed,
                    ),
                    DiffVisibleRow::UnifiedLine { file, hunk, line } => {
                        let l = &a.diff.files()[file].hunks[hunk].lines[line];
                        aria_diff_line(
                            row().size(300.0, 20.0).child(text(l.text.clone())),
                            l.kind,
                            l.old,
                            l.new,
                            false,
                            idx + 1,
                            total,
                        )
                    }
                    _ => row().size(300.0, 20.0),
                }
            })
            .on_action(|a: &mut App, act, _| {
                if let DiffKeyAction::CopyText(t) = act {
                    a.copied = Some(t);
                }
            })
            .build(&s.diff)
    }

    let fd = FileDiff::from_texts_with_context("x.rs", "old\n", "new\n", 1);
    let mut rt = Runtime::new(
        App {
            diff: DiffState::new(vec![fd]),
            copied: None,
        },
        view,
        (340.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a11y = rt.accessibility_json();
    let region = find_a11y(&a11y, "review").expect("diff region");
    assert_eq!(region["role"], "region");
    let hdr = find_a11y(&a11y, "review-f0-hdr").expect("file header");
    assert_eq!(hdr["role"], "button");

    // Focus region via Tab, Down to first line ("old"), Cmd+C copies it.
    rt.key(key(Key::Tab));
    rt.frame(0.016);
    rt.key(key(Key::Down));
    rt.frame(0.032);
    rt.key(key(Key::Command('c')));
    rt.frame(0.048);
    assert_eq!(rt.state.copied.as_deref(), Some("old"));
}
