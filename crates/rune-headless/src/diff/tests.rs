use std::borrow::Cow;

use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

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

fn find_a11y<'a>(v: &'a rune::rune_json::Value, k: &str) -> Option<&'a rune::rune_json::Value> {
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
fn strip_ansi_borrows_clean_input_without_allocating() {
    let clean = "diff --git a/a.rs b/a.rs\n+plain line\n";
    assert!(matches!(
        strip_ansi(clean),
        Cow::Borrowed(s) if std::ptr::eq(s, clean)
    ));
    assert!(matches!(strip_ansi(""), Cow::Borrowed("")));
}

#[test]
fn parse_color_ui_always_matches_plain_under_parse_and_parse_folded() {
    let plain = concat!(
        "diff --git a/foo.txt b/foo.txt\n",
        "index 1111111..2222222 100644\n",
        "--- a/foo.txt\n",
        "+++ b/foo.txt\n",
        "@@ -1,2 +1,3 @@\n",
        " one\n",
        "-gone\n",
        "+two\n",
        "+three   \n",
    );
    let colored = concat!(
        "\x1b[1mdiff --git a/foo.txt b/foo.txt\x1b[m\n",
        "\x1b[1mindex 1111111..2222222 100644\x1b[m\n",
        "\x1b[1m--- a/foo.txt\x1b[m\n",
        "\x1b[1m+++ b/foo.txt\x1b[m\n",
        "\x1b[36m@@ -1,2 +1,3 @@\x1b[m\n",
        " one\x1b[m\n",
        "\x1b[31m-gone\x1b[m\n",
        "\x1b[32m+\x1b[m\x1b[32mtwo\x1b[m\n",
        "\x1b[32m+\x1b[m\x1b[32mthree\x1b[m\x1b[41m   \x1b[m\n",
    );

    let parsed_plain = parse(plain);
    let parsed_colored = parse(colored);
    assert_eq!(parsed_colored.len(), 1);
    assert_eq!(parsed_colored[0].path(), "foo.txt");
    assert_eq!(parsed_colored[0].hunks.len(), 1);
    assert_eq!(parsed_colored[0].hunks[0].lines.len(), 4);
    assert_eq!(parsed_colored[0].hunks[0].lines[2].text, "two");
    assert_eq!(parsed_colored[0].hunks[0].lines[3].text, "three   ");
    assert_eq!(parsed_colored, parsed_plain);

    let folded_plain = parse_folded(plain, 3);
    let folded_colored = parse_folded(colored, 3);
    assert_eq!(folded_colored.len(), 1);
    assert_eq!(folded_colored[0].backing(), DiffBacking::SourceBacked);
    assert_eq!(folded_colored, folded_plain);

    for files in [&parsed_colored, &folded_colored] {
        for line in files.iter().flat_map(|f| &f.hunks).flat_map(|h| &h.lines) {
            assert!(
                !line.text.as_bytes().contains(&0x1b),
                "unexpected ESC in line text: {:?}",
                line.text
            );
        }
    }
}

#[test]
fn strip_ansi_and_parse_handle_bare_hunks_utf8_and_truncated_escapes() {
    let plain_bare = concat!(
        "--- a/note.txt\n",
        "+++ b/note.txt\n",
        "@@ -1 +1 @@\n",
        "-café\n",
        "+café 🎉\n",
    );
    let colored_bare = concat!(
        "\x1b[1m--- a/note.txt\x1b[m\n",
        "\x1b[1m+++ b/note.txt\x1b[m\n",
        "\x1b[36m@@ -1 +1 @@\x1b[m\n",
        "\x1b[31m-\x1b[mcaf\x1b[31mé\x1b[m\n",
        "\x1b[32m+\x1b[mcafé \x1b[38;2;0;255;128m🎉\x1b[m\n",
    );
    let parsed_bare = parse(colored_bare);
    assert_eq!(parsed_bare.len(), 1);
    assert_eq!(parsed_bare, parse(plain_bare));
    assert_eq!(parsed_bare[0].hunks[0].lines[0].text, "café");
    assert_eq!(parsed_bare[0].hunks[0].lines[1].text, "café 🎉");
    assert_eq!(parse_folded(colored_bare, 3), parse_folded(plain_bare, 3));

    let plain_git_bare = "diff --git a/x b/x\n@@ -1 +1 @@\n-old\n+new\n";
    let colored_git_bare = "\x1b[1mdiff --git a/x b/x\x1b[m\n\x1b[36m@@ -1 +1 @@\x1b[m\n\x1b[31m-old\x1b[m\n\x1b[32m+new\x1b[m\n";
    let parsed_git_bare = parse(colored_git_bare);
    assert_eq!(parsed_git_bare.len(), 1);
    assert_eq!(parsed_git_bare, parse(plain_git_bare));

    // CSI intermediate bytes and 2-byte Fe escapes.
    assert_eq!(strip_ansi("a\x1b[0 qb\x1bMc"), "abc");

    // Bare ESC followed by a non-Fe byte is preserved verbatim.
    assert_eq!(strip_ansi("a\x1bzb"), "a\x1bzb");
    assert_eq!(strip_ansi("a\x1bzb\x1b[31mc\x1b[m"), "a\x1bzbc");
    assert_eq!(strip_ansi("a\x1b\x1b[31mb"), "a\x1bb");

    // Truncated and UTF-8-adjacent escapes never panic or slice mid-codepoint.
    assert_eq!(strip_ansi("\x1b"), "");
    assert_eq!(strip_ansi("ok\x1b"), "ok");
    assert_eq!(strip_ansi("ok\x1b["), "ok");
    assert_eq!(strip_ansi("ok\x1b[32"), "ok");
    assert_eq!(strip_ansi("ok\x1b[32é"), "oké");
    assert_eq!(strip_ansi("ok\x1bé"), "ok\x1bé");
    assert_eq!(strip_ansi("日本語\x1b[31m中\x1b[m文"), "日本語中文");
}

#[test]
fn strip_ansi_and_parse_strip_osc_sequences_and_hyperlinks() {
    // Inputs without ESC keep the zero-allocation Cow::Borrowed fast path even with `]`, BEL, or `\`.
    let clean = "diff --git a/src/lib.rs b/src/lib.rs\n+8;;https://example.com/café]\x07\\\n";
    assert!(matches!(
        strip_ansi(clean),
        Cow::Borrowed(s) if std::ptr::eq(s, clean)
    ));

    // OSC 8 hyperlinks terminated by BEL (0x07) and ST (ESC \), plus empty OSC payloads,
    // interleaved with SGR and two-byte Fe escapes.
    assert_eq!(
        strip_ansi("\x1b]8;;https://example.com\x07src/lib.rs\x1b]8;;\x07"),
        "src/lib.rs"
    );
    assert_eq!(
        strip_ansi("\x1b]8;id=1;https://example.com/a\x1b\\src/lib.rs\x1b]8;;\x1b\\"),
        "src/lib.rs"
    );
    assert_eq!(strip_ansi("a\x1b]\x07b\x1b]\x1b\\c"), "abc");
    assert_eq!(
        strip_ansi(
            "\x1b[1m\x1b]8;;https://example.com\x07hi\x1bM\x1b[32m!\x1b[m\x1b]8;;\x1b\\\x1b[m"
        ),
        "hi!"
    );

    // Multi-byte UTF-8 inside OSC URLs and adjacent visible text stays on valid char boundaries.
    assert_eq!(
        strip_ansi("前\x1b]8;;https://example.com/café/日本語\x07中🎉\x1b]8;;\x1b\\後"),
        "前中🎉後"
    );

    // Truncated OSC sequences at EOF are dropped without panicking.
    assert_eq!(strip_ansi("\x1b]"), "");
    assert_eq!(strip_ansi("ok\x1b]"), "ok");
    assert_eq!(strip_ansi("\x1b]8;;https://example.com/café"), "");
    assert_eq!(strip_ansi("ok\x1b]8;;https://example.com/café"), "ok");
    assert_eq!(strip_ansi("\x1b]8;;x\x1b"), "");
    assert_eq!(strip_ansi("ok\x1b]8;;x\x1b"), "ok");

    // Aborted OSC sequences yield to the following ESC rather than swallowing subsequent escapes.
    assert_eq!(strip_ansi("a\x1b]8;;x\x1b[32mb\x1b[mc"), "abc");
    assert_eq!(strip_ansi("a\x1b]8;;x\x1b]0;title\x07b"), "ab");
    assert_eq!(strip_ansi("a\x1b]8;;x\x1bzb"), "a\x1bzb");

    // `parse` and `parse_folded` match plain patches when OSC 8 hyperlinks wrap headers/hunks/lines.
    let plain = concat!(
        "diff --git a/src/lib.rs b/src/lib.rs\n",
        "index 1111111..2222222 100644\n",
        "--- a/src/lib.rs\n",
        "+++ b/src/lib.rs\n",
        "@@ -1,3 +1,3 @@ fn main()\n",
        " fn main() {\n",
        "-    let x = 1;\n",
        "+    let x = 2;\n",
        " }\n",
    );
    let linked = concat!(
        "\x1b[1mdiff --git \x1b]8;;file:///repo/src/lib.rs\x07a/src/lib.rs\x1b]8;;\x07 ",
        "\x1b]8;;file:///repo/src/lib.rs\x1b\\b/src/lib.rs\x1b]8;;\x1b\\\x1b[m\n",
        "index 1111111..2222222 100644\n",
        "--- \x1b]8;;file:///repo/src/lib.rs\x07a/src/lib.rs\x1b]8;;\x07\n",
        "+++ \x1b]8;;file:///repo/src/lib.rs\x1b\\b/src/lib.rs\x1b]8;;\x1b\\\n",
        "\x1b[36m@@ -1,3 +1,3 @@\x1b[m \x1b]8;;file:///repo/src/lib.rs#L1\x07fn main()\x1b]8;;\x07\n",
        " fn main() {\n",
        "\x1b[31m-    let \x1b]8;;https://example.com/café\x07x\x1b]8;;\x07 = 1;\x1b[m\n",
        "\x1b[32m+    let \x1b]8;;https://example.com/café\x1b\\x\x1b]8;;\x1b\\ = 2;\x1b[m\n",
        " }\n",
    );

    assert_eq!(strip_ansi(linked), plain);
    let parsed_plain = parse(plain);
    let parsed_linked = parse(linked);
    assert_eq!(parsed_linked.len(), 1);
    assert_eq!(parsed_linked[0].path(), "src/lib.rs");
    assert_eq!(parsed_linked[0].hunks[0].section, "fn main()");
    assert_eq!(parsed_linked, parsed_plain);

    let folded_plain = parse_folded(plain, 3);
    let folded_linked = parse_folded(linked, 3);
    assert_eq!(folded_linked.len(), 1);
    assert_eq!(folded_linked[0].backing(), DiffBacking::SourceBacked);
    assert_eq!(folded_linked, folded_plain);

    for files in [&parsed_linked, &folded_linked] {
        for line in files.iter().flat_map(|f| &f.hunks).flat_map(|h| &h.lines) {
            assert!(!line.text.as_bytes().contains(&0x1b));
            assert!(!line.text.as_bytes().contains(&0x07));
            assert!(!line.text.contains("8;;"));
        }
    }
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

#[test]
fn diff_state_guards_collapse_gap_bounds_step_overflow_and_empty_selection() {
    let f0 = FileDiff::from_texts_with_context("a.rs", "a0\n", "a1\n", 0);
    let f1 = FileDiff::from_texts_with_context("b.rs", "b0\n", "b1\n", 0);
    let f2 = FileDiff::from_texts_with_context("c.rs", "c0\n", "c1\n", 0);
    let mut st = DiffState::new(vec![f0, f1, f2]);

    let p0 = DiffLineRef {
        file: 0,
        hunk: 0,
        line: 0,
        side: Side::Old,
    };
    let p1 = DiffLineRef {
        file: 1,
        hunk: 0,
        line: 0,
        side: Side::Old,
    };
    let p2 = DiffLineRef {
        file: 2,
        hunk: 0,
        line: 1,
        side: Side::New,
    };

    // Collapsing an interior file preserves the selection and skips it in `selected_text`.
    st.set_selection(Some(DiffLineRange {
        anchor: p0,
        focus: p2,
    }));
    st.set_file_collapsed(1, true);
    assert_eq!(
        st.selection(),
        Some(DiffLineRange {
            anchor: p0,
            focus: p2,
        })
    );
    assert_eq!(st.selected_text().as_deref(), Some("a0\na1\nc0\nc1"));

    // Collapsing a file containing `anchor` or `focus` clears selection, as does `collapse_all`.
    st.set_file_collapsed(0, true);
    assert_eq!(st.selection(), None);
    assert_eq!(st.selected_text(), None);

    st.expand_all();
    st.set_selection(Some(DiffLineRange {
        anchor: p1,
        focus: p2,
    }));
    st.set_file_collapsed(2, true);
    assert_eq!(st.selection(), None);

    st.expand_all();
    st.set_selection(Some(DiffLineRange::single(p1)));
    st.collapse_all();
    assert_eq!(st.selection(), None);
    assert_eq!(st.selected_text(), None);

    // Empty files and out-of-range selections return `None` instead of indexing out of bounds.
    let mut empty = DiffState::new(Vec::new());
    empty.set_selection(Some(DiffLineRange::single(p0)));
    assert_eq!(empty.selected_text(), None);

    st.expand_all();
    st.set_selection(Some(DiffLineRange::single(DiffLineRef {
        file: 99,
        hunk: 0,
        line: 0,
        side: Side::New,
    })));
    assert_eq!(st.selected_text(), None);

    // Source-backed gap bounds clamp `old_end` / `new_end` to `len + 1`.
    let mut oversized = FileDiff::from_texts_with_context("short.rs", "x\ny\n", "x\nY\n", 0);
    oversized.hunks[0].old_start = 10_000_000;
    oversized.hunks[0].new_start = 10_000_000;
    let mut gst = DiffState::new(vec![oversized]);
    let gap = gst.visible_rows().iter().find_map(|r| match r {
        DiffVisibleRow::FoldGap {
            gap_index: 0,
            old_range,
            new_range,
            hidden_lines,
            ..
        } => Some((old_range.clone(), new_range.clone(), *hidden_lines)),
        _ => None,
    });
    assert_eq!(gap, Some((1..3, 1..3, 2)));
    assert!(gst.expand_gap(0, 0, usize::MAX));
    let expanded = gst
        .visible_rows()
        .iter()
        .filter(|r| matches!(r, DiffVisibleRow::ExpandedContext { .. }))
        .count();
    assert_eq!(expanded, 2);

    // Extreme `step_line` deltas and `page_step` values clamp cleanly without overflow.
    let mut nst = DiffState::new(vec![FileDiff::from_texts_with_context(
        "nav.rs",
        "a\nb\nc\n",
        "A\nb\nC\n",
        0,
    )]);
    assert!(nst.step_line(1, false));
    let first_cur = nst.cursor().expect("first cursor");
    assert!(nst.step_line(isize::MAX, false));
    let last_cur = nst.cursor().expect("last cursor");
    assert_ne!(first_cur, last_cur);
    assert!(nst.step_line(isize::MIN, false));
    assert_eq!(nst.cursor(), Some(first_cur));

    assert_eq!(
        nst.handle_key(&key(Key::PageDown), usize::MAX),
        DiffKeyAction::Handled
    );
    assert_eq!(nst.cursor(), Some(last_cur));
    assert_eq!(
        nst.handle_key(&key(Key::PageUp), (isize::MAX as usize) + 1),
        DiffKeyAction::Handled
    );
    assert_eq!(nst.cursor(), Some(first_cur));
    assert_eq!(
        nst.handle_key(&key(Key::PageUp), usize::MAX),
        DiffKeyAction::Handled
    );
    assert_eq!(nst.cursor(), Some(first_cur));
}

#[test]
fn set_files_clears_highlights_and_set_selection_validates_bounds() {
    let f0 = FileDiff::from_texts_with_context("a.rs", "a0\na1\n", "a0\nA1\n", 1);
    let mut st = DiffState::new(vec![f0]);
    st.set_highlights(vec![DiffHighlight {
        file: 0,
        side: Side::New,
        line_number: 2,
        range: 0..2,
        key: "hl-old".into(),
        active: true,
    }]);
    assert_eq!(st.highlights_for(0, Side::New, 2).count(), 1);

    // Replacing files clears stale highlights alongside collapse, fold, cursor, and selection.
    let f1 = FileDiff::from_texts_with_context("b.rs", "b0\nb1\n", "b0\nB1\n", 1);
    st.set_files(vec![f1]);
    assert_eq!(st.highlights_for(0, Side::New, 2).count(), 0);

    // Valid selection endpoints are accepted.
    let valid_start = DiffLineRef {
        file: 0,
        hunk: 0,
        line: 0,
        side: Side::New,
    };
    let valid_end = DiffLineRef {
        file: 0,
        hunk: 0,
        line: 1,
        side: Side::Old,
    };
    let valid_range = DiffLineRange {
        anchor: valid_start,
        focus: valid_end,
    };
    st.set_selection(Some(valid_range));
    assert_eq!(st.selection(), Some(valid_range));

    // Out-of-bounds file, hunk, or line on either endpoint clears selection.
    for bad in [
        DiffLineRef { file: 1, hunk: 0, line: 0, side: Side::New },
        DiffLineRef { file: 0, hunk: 1, line: 0, side: Side::New },
        DiffLineRef { file: 0, hunk: 0, line: 99, side: Side::New },
    ] {
        st.set_selection(Some(valid_range));
        st.set_selection(Some(DiffLineRange { anchor: bad, focus: valid_end }));
        assert_eq!(st.selection(), None);

        st.set_selection(Some(valid_range));
        st.set_selection(Some(DiffLineRange { anchor: valid_start, focus: bad }));
        assert_eq!(st.selection(), None);
    }

    // Endpoints in a collapsed file are rejected, matching `set_cursor`.
    st.set_file_collapsed(0, true);
    st.set_selection(Some(valid_range));
    assert_eq!(st.selection(), None);
}

#[test]
fn plain_navigation_clears_selection_and_logo_mod_is_rejected() {
    let fd = FileDiff::from_texts_with_context("f.rs", "l1\nl2\nl3\n", "l1\nL2\nl3\n", 1);
    let mut st = DiffState::new(vec![fd]);

    // Move to first line and extend selection with Shift+Down.
    assert_eq!(st.handle_key(&key(Key::Down), 10), DiffKeyAction::Handled);
    assert!(matches!(
        st.handle_key(&shift(Key::Down), 10),
        DiffKeyAction::SelectionChanged(Some(_))
    ));
    assert!(st.selection().is_some());

    // Shift+Logo+Down and plain Logo+Down are ignored without changing cursor or selection.
    let cur_before = st.cursor();
    let sel_before = st.selection();
    let shift_logo = KeyEvent {
        key: Key::Down,
        mods: Mods {
            shift: true,
            logo: true,
            ..Mods::default()
        },
    };
    let plain_logo = KeyEvent {
        key: Key::Down,
        mods: Mods {
            logo: true,
            ..Mods::default()
        },
    };
    assert_eq!(st.handle_key(&shift_logo, 10), DiffKeyAction::Ignored);
    assert_eq!(st.handle_key(&plain_logo, 10), DiffKeyAction::Ignored);
    assert_eq!(st.cursor(), cur_before);
    assert_eq!(st.selection(), sel_before);

    // macOS Cmd+C carries `{ cmd: true, logo: true }` and still copies the active selection.
    let mac_copy = KeyEvent {
        key: Key::Command('c'),
        mods: Mods {
            cmd: true,
            logo: true,
            ..Mods::default()
        },
    };
    assert_eq!(
        st.handle_key(&mac_copy, 10),
        DiffKeyAction::CopyText("l1\nl2".into())
    );

    // Plain Down (extend == false) moves cursor, clears selection, and emits SelectionChanged(None).
    assert_eq!(
        st.handle_key(&key(Key::Down), 10),
        DiffKeyAction::SelectionChanged(None)
    );
    assert_eq!(st.selection(), None);
    assert_ne!(st.cursor(), cur_before);

    // Subsequent plain Down with no active selection emits Handled.
    assert_eq!(st.handle_key(&key(Key::Down), 10), DiffKeyAction::Handled);

    // Even when clamped at the last line, `step_line(..., false)` clears selection and returns true.
    assert!(st.step_line(100, true));
    assert!(st.selection().is_some());
    assert!(st.step_line(1, false));
    assert_eq!(st.selection(), None);
    assert!(!st.step_line(1, false));
}

#[test]
fn split_left_right_respects_rtl_direction_in_state_and_builder() {
    let fd = FileDiff::from_texts_with_context("x.rs", "old\n", "new\n", 1);
    let mut st = DiffState::new(vec![fd.clone()]);
    st.set_mode(DiffMode::Split);
    st.set_cursor(Some(DiffLineRef {
        file: 0,
        hunk: 0,
        line: 1,
        side: Side::New,
    }));

    // LTR / Auto: Left -> Old, Right -> New.
    assert_eq!(
        st.handle_key_with_direction(&key(Key::Left), 10, Direction::Ltr),
        DiffKeyAction::Handled
    );
    assert_eq!(st.cursor().map(|c| c.side), Some(Side::Old));
    assert_eq!(
        st.handle_key_with_direction(&key(Key::Right), 10, Direction::Auto),
        DiffKeyAction::Handled
    );
    assert_eq!(st.cursor().map(|c| c.side), Some(Side::New));

    // RTL: Right -> Old, Left -> New.
    assert_eq!(
        st.handle_key_with_direction(&key(Key::Right), 10, Direction::Rtl),
        DiffKeyAction::Handled
    );
    assert_eq!(st.cursor().map(|c| c.side), Some(Side::Old));
    assert_eq!(
        st.handle_key_with_direction(&key(Key::Left), 10, Direction::Rtl),
        DiffKeyAction::Handled
    );
    assert_eq!(st.cursor().map(|c| c.side), Some(Side::New));

    // HeadlessDiff forwards `tx.key_direction()` from an ancestor `.dir(Direction::Rtl)`.
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().dir(Direction::Rtl).size(320.0, 140.0).child(
            HeadlessDiff::new("rtl-diff")
                .container(col().size(320.0, 140.0))
                .state(|a: &App| &a.diff, |a: &mut App| &mut a.diff)
                .render_row(|_: &App, _, _| row().size(300.0, 20.0))
                .build(&s.diff),
        )
    }

    let mut diff = DiffState::new(vec![fd]);
    diff.set_mode(DiffMode::Split);
    diff.set_cursor(Some(DiffLineRef {
        file: 0,
        hunk: 0,
        line: 1,
        side: Side::New,
    }));
    let mut rt = Runtime::new(App { diff }, view, (340.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(key(Key::Tab));
    rt.frame(0.016);
    rt.key(key(Key::Right));
    rt.frame(0.032);
    assert_eq!(rt.state.diff.cursor().map(|c| c.side), Some(Side::Old));
    rt.key(key(Key::Left));
    rt.frame(0.048);
    assert_eq!(rt.state.diff.cursor().map(|c| c.side), Some(Side::New));
}
