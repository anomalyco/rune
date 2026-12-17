use rune_core::tok::TextStyle;
use rune_text::{TextFlow, TextSystem};

use super::*;

#[test]
fn maps_all_standard_appkit_text_editing_selectors() {
    let expected: &[(&str, EditCmd)] = &[
        ("moveForward:", EditCmd::MoveForward { extend: false }),
        ("moveForwardAndModifySelection:", EditCmd::MoveForward { extend: true }),
        ("moveBackward:", EditCmd::MoveBackward { extend: false }),
        ("moveBackwardAndModifySelection:", EditCmd::MoveBackward { extend: true }),
        ("moveLeft:", EditCmd::MoveLeft { extend: false }),
        ("moveLeftAndModifySelection:", EditCmd::MoveLeft { extend: true }),
        ("moveRight:", EditCmd::MoveRight { extend: false }),
        ("moveRightAndModifySelection:", EditCmd::MoveRight { extend: true }),
        ("moveUp:", EditCmd::MoveUp { extend: false }),
        ("moveUpAndModifySelection:", EditCmd::MoveUp { extend: true }),
        ("moveDown:", EditCmd::MoveDown { extend: false }),
        ("moveDownAndModifySelection:", EditCmd::MoveDown { extend: true }),
        ("moveWordForward:", EditCmd::MoveWordForward { extend: false }),
        ("moveWordForwardAndModifySelection:", EditCmd::MoveWordForward { extend: true }),
        ("moveWordBackward:", EditCmd::MoveWordBackward { extend: false }),
        ("moveWordBackwardAndModifySelection:", EditCmd::MoveWordBackward { extend: true }),
        ("moveWordLeft:", EditCmd::MoveWordLeft { extend: false }),
        ("moveWordLeftAndModifySelection:", EditCmd::MoveWordLeft { extend: true }),
        ("moveWordRight:", EditCmd::MoveWordRight { extend: false }),
        ("moveWordRightAndModifySelection:", EditCmd::MoveWordRight { extend: true }),
        ("moveToBeginningOfLine:", EditCmd::MoveToBeginningOfLine { extend: false }),
        ("moveToBeginningOfLineAndModifySelection:", EditCmd::MoveToBeginningOfLine { extend: true }),
        ("moveToEndOfLine:", EditCmd::MoveToEndOfLine { extend: false }),
        ("moveToEndOfLineAndModifySelection:", EditCmd::MoveToEndOfLine { extend: true }),
        ("moveToLeftEndOfLine:", EditCmd::MoveToLeftEndOfLine { extend: false }),
        ("moveToLeftEndOfLineAndModifySelection:", EditCmd::MoveToLeftEndOfLine { extend: true }),
        ("moveToRightEndOfLine:", EditCmd::MoveToRightEndOfLine { extend: false }),
        ("moveToRightEndOfLineAndModifySelection:", EditCmd::MoveToRightEndOfLine { extend: true }),
        ("moveToBeginningOfParagraph:", EditCmd::MoveToBeginningOfParagraph { extend: false }),
        ("moveToBeginningOfParagraphAndModifySelection:", EditCmd::MoveToBeginningOfParagraph { extend: true }),
        ("moveToEndOfParagraph:", EditCmd::MoveToEndOfParagraph { extend: false }),
        ("moveToEndOfParagraphAndModifySelection:", EditCmd::MoveToEndOfParagraph { extend: true }),
        ("moveParagraphForwardAndModifySelection:", EditCmd::MoveParagraphForward { extend: true }),
        ("moveParagraphBackwardAndModifySelection:", EditCmd::MoveParagraphBackward { extend: true }),
        ("moveToBeginningOfDocument:", EditCmd::MoveToBeginningOfDocument { extend: false }),
        ("moveToBeginningOfDocumentAndModifySelection:", EditCmd::MoveToBeginningOfDocument { extend: true }),
        ("moveToEndOfDocument:", EditCmd::MoveToEndOfDocument { extend: false }),
        ("moveToEndOfDocumentAndModifySelection:", EditCmd::MoveToEndOfDocument { extend: true }),
        ("pageUp:", EditCmd::PageUp { extend: false }),
        ("pageUpAndModifySelection:", EditCmd::PageUp { extend: true }),
        ("pageDown:", EditCmd::PageDown { extend: false }),
        ("pageDownAndModifySelection:", EditCmd::PageDown { extend: true }),
        ("deleteBackward:", EditCmd::DeleteBackward),
        ("deleteBackwardByDecomposingPreviousCharacter:", EditCmd::DeleteBackward),
        ("deleteForward:", EditCmd::DeleteForward),
        ("deleteWordBackward:", EditCmd::DeleteWordBackward),
        ("deleteWordForward:", EditCmd::DeleteWordForward),
        ("deleteToBeginningOfLine:", EditCmd::DeleteToBeginningOfLine),
        ("deleteToEndOfLine:", EditCmd::DeleteToEndOfLine),
        ("deleteToBeginningOfParagraph:", EditCmd::DeleteToBeginningOfParagraph),
        ("deleteToEndOfParagraph:", EditCmd::DeleteToEndOfParagraph),
        ("transpose:", EditCmd::Transpose),
        ("yank:", EditCmd::Yank),
        ("selectAll:", EditCmd::SelectAll),
        ("selectLine:", EditCmd::SelectLine),
        ("selectParagraph:", EditCmd::SelectParagraph),
        ("selectWord:", EditCmd::SelectWord),
        ("insertNewline:", EditCmd::InsertNewline),
        ("insertParagraphSeparator:", EditCmd::InsertNewline),
        ("insertNewlineIgnoringFieldEditor:", EditCmd::InsertNewlineIgnoringFieldEditor),
        ("insertLineBreak:", EditCmd::InsertLineBreak),
        ("insertTab:", EditCmd::InsertTab),
        ("insertTabIgnoringFieldEditor:", EditCmd::InsertTab),
        ("insertBacktab:", EditCmd::InsertBacktab),
    ];

    for &(selector, cmd) in expected {
        assert_eq!(
            EditCmd::from_macos_selector(selector),
            Some(cmd),
            "selector {selector:?} should map to {cmd:?}"
        );
    }

    for ignored in [
        "",
        "noop:",
        "cancelOperation:",
        "scrollPageUp:",
        "scrollPageDown:",
        "scrollToBeginningOfDocument:",
        "scrollToEndOfDocument:",
        "centerSelectionInVisibleArea:",
        "unknownCustomSelector:",
    ] {
        assert_eq!(
            EditCmd::from_macos_selector(ignored),
            None,
            "selector {ignored:?} should not map to an EditCmd"
        );
    }
}

#[test]
fn key_commands_from_macos_selectors_filters_noop_and_preserves_order() {
    let empty = KeyCommands::from_macos_selectors(&["noop:", ""]);
    assert!(empty.is_empty());
    assert!(!empty.from_selector);
    assert!(empty.cmds.is_empty());

    let unknown = KeyCommands::from_macos_selectors(&["centerSelectionInVisibleArea:"]);
    assert!(!unknown.is_empty());
    assert!(unknown.from_selector);
    assert!(unknown.cmds.is_empty());

    let multi = KeyCommands::from_macos_selectors(&[
        "moveToBeginningOfLine:",
        "noop:",
        "deleteToEndOfLine:",
    ]);
    assert!(multi.from_selector);
    assert_eq!(
        multi.cmds,
        vec![
            EditCmd::MoveToBeginningOfLine { extend: false },
            EditCmd::DeleteToEndOfLine,
        ]
    );
}

#[test]
fn word_movement_and_deletion_commands_with_kill_and_yank() {
    let mut e = TextEdit::new("alpha beta gamma");
    let mut kill = String::new();
    e.set_caret(0);

    // Move word forward, then extend selection forward, then move word backward.
    let first_end = e.next_word(0);
    e.apply_command(EditCmd::MoveWordForward { extend: false }, None, false, Some(&mut kill), 10);
    assert_eq!((e.anchor, e.focus), (first_end, first_end));

    let second_end = e.next_word(first_end);
    e.apply_command(EditCmd::MoveWordForward { extend: true }, None, false, Some(&mut kill), 10);
    assert_eq!((e.anchor, e.focus), (first_end, second_end));

    e.apply_command(EditCmd::MoveWordBackward { extend: false }, None, false, Some(&mut kill), 10);
    assert_eq!((e.anchor, e.focus), (first_end, first_end));

    // Delete word forward (Option+D) saves deleted slice to kill buffer.
    let expected_del = e.text[first_end..e.next_word(first_end)].to_owned();
    e.apply_command(EditCmd::DeleteWordForward, None, false, Some(&mut kill), 10);
    assert_eq!(kill, expected_del);

    // Yank (Ctrl+Y) restores the killed word at the caret.
    e.apply_command(EditCmd::Yank, None, false, Some(&mut kill), 10);
    assert_eq!(e.text, "alpha beta gamma");

    // Delete word backward (Ctrl+W) from end of text removes "gamma" and saves it to kill buffer.
    e.set_caret(e.text.len());
    e.apply_command(EditCmd::DeleteWordBackward, None, false, Some(&mut kill), 10);
    assert_eq!(e.text, "alpha beta ");
    assert_eq!(kill, "gamma");

    // Yank restores "gamma".
    e.apply_command(EditCmd::Yank, None, false, Some(&mut kill), 10);
    assert_eq!(e.text, "alpha beta gamma");
}

#[test]
fn visual_line_vs_paragraph_movement_and_deletion() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let wrapped = "alpha bravo charlie delta echo foxtrot golf hotel\nsecond paragraph";
    let layout = ts.layout_rich(wrapped, &[], style, 1.0, Some(90.0));
    let lines: Vec<std::ops::Range<usize>> = layout.lines().map(|l| l.text_range()).collect();
    assert!(lines.len() >= 4, "fixture must wrap into multiple visual lines: {lines:?}");

    let mid = (lines[1].start + lines[1].end) / 2;
    let mut e = TextEdit::new(wrapped);
    e.set_caret(mid);
    let raw_flow = TextFlow::Single(&layout);
    let flow = Some(rune_text_types::EditFlowRef(&raw_flow));

    // Visual line edges stay on wrapped line 1 (strictly inside paragraph 0).
    e.apply_command(EditCmd::MoveToBeginningOfLine { extend: false }, flow, false, None, 10);
    let vis_start = e.focus;
    assert!(vis_start > 0 && vis_start <= mid);
    e.apply_command(EditCmd::MoveToEndOfLine { extend: false }, flow, false, None, 10);
    let vis_end = e.focus;
    assert!(vis_end >= mid && vis_end < wrapped.find('\n').unwrap());

    // Paragraph edges jump all the way to paragraph 0 start/end across soft wraps.
    e.set_caret(mid);
    e.apply_command(EditCmd::MoveToBeginningOfParagraph { extend: false }, flow, false, None, 10);
    assert_eq!(e.focus, 0);
    e.apply_command(EditCmd::MoveToEndOfParagraph { extend: false }, flow, false, None, 10);
    assert_eq!(e.focus, wrapped.find('\n').unwrap());

    // Document edges jump to 0 and text.len().
    e.apply_command(EditCmd::MoveToEndOfDocument { extend: false }, flow, false, None, 10);
    assert_eq!(e.focus, wrapped.len());
    e.apply_command(EditCmd::MoveToBeginningOfDocument { extend: true }, flow, false, None, 10);
    assert_eq!((e.anchor, e.focus), (wrapped.len(), 0));
}

#[test]
fn delete_line_and_paragraph_commands_and_multi_selector_array() {
    let mut kill = String::new();
    let mut e = TextEdit::new("first line\nsecond line\nthird");
    e.set_caret(14); // "second" -> "sec|ond line"

    e.apply_command(EditCmd::DeleteToEndOfParagraph, None, false, Some(&mut kill), 10);
    assert_eq!(e.text, "first line\nsec\nthird");
    assert_eq!(kill, "ond line");

    // At end of paragraph, deleteToEndOfParagraph: removes the newline.
    e.apply_command(EditCmd::DeleteToEndOfParagraph, None, false, Some(&mut kill), 10);
    assert_eq!(e.text, "first line\nsecthird");
    assert_eq!(kill, "\n");

    // Delete to beginning of line removes "sec".
    e.apply_command(EditCmd::DeleteToBeginningOfLine, None, false, Some(&mut kill), 10);
    assert_eq!(e.text, "first line\nthird");
    assert_eq!(kill, "sec");

    // Multi-selector array: move to beginning of line, then delete to end of line.
    e.set_caret(e.text.len());
    let batch = KeyCommands::from_macos_selectors(&[
        "moveToBeginningOfLine:",
        "deleteToEndOfLine:",
    ]);
    e.apply_commands(&batch.cmds, None, false, Some(&mut kill), 10);
    assert_eq!(e.text, "first line\n");
    assert_eq!(kill, "third");
}

#[test]
fn transpose_swaps_graphemes_mid_line_and_at_line_end() {
    let mut e = TextEdit::new("abc\nde");
    e.set_caret(0);
    e.apply_command(EditCmd::Transpose, None, false, None, 10);
    assert_eq!(e.text, "abc\nde", "start of text is a no-op");

    // Mid-line: "a|bc" -> "ba|c"
    e.set_caret(1);
    e.apply_command(EditCmd::Transpose, None, false, None, 10);
    assert_eq!(e.text, "bac\nde");
    assert_eq!((e.anchor, e.focus), (2, 2));

    // Before newline (end of line): "bac|\nde" -> "bca|\nde"
    e.set_caret(3);
    e.apply_command(EditCmd::Transpose, None, false, None, 10);
    assert_eq!(e.text, "bca\nde");
    assert_eq!((e.anchor, e.focus), (3, 3));

    // At end of text: "bca\nde|" -> "bca\ned|"
    e.set_caret(e.text.len());
    e.apply_command(EditCmd::Transpose, None, false, None, 10);
    assert_eq!(e.text, "bca\ned");
    assert_eq!((e.anchor, e.focus), (e.text.len(), e.text.len()));

    // Undo reverts transpose in one step.
    e.undo();
    assert_eq!(e.text, "bca\nde");

    // Non-empty selection is a no-op.
    e.set_selection(0, 2);
    e.apply_command(EditCmd::Transpose, None, false, None, 10);
    assert_eq!(e.text, "bca\nde");

    // Grapheme cluster (e + combining acute) swaps cleanly as one unit.
    let mut uni = TextEdit::new("e\u{0301}x");
    uni.set_caret("e\u{0301}".len());
    uni.apply_command(EditCmd::Transpose, None, false, None, 10);
    assert_eq!(uni.text, "xe\u{0301}");

    // Emoji ZWJ sequence stays intact as one grapheme cluster.
    let mut zwj = TextEdit::new("👨‍👩‍👧a");
    zwj.set_caret("👨‍👩‍👧".len());
    zwj.apply_command(EditCmd::Transpose, None, false, None, 10);
    assert_eq!(zwj.text, "a👨‍👩‍👧");
}

#[test]
fn page_up_and_page_down_move_caret_and_extend_selection() {
    let mut e = TextEdit::new("l0\nl1\nl2\nl3\nl4\nl5");
    e.set_caret(1); // "l|0"
    e.apply_command(EditCmd::PageDown { extend: false }, None, false, None, 3);
    assert_eq!(e.focus, "l0\nl1\nl2\nl".len());

    e.apply_command(EditCmd::PageUp { extend: true }, None, false, None, 2);
    assert_eq!(e.anchor, "l0\nl1\nl2\nl".len());
    assert_eq!(e.focus, "l0\nl".len());

    // Stepping past top clamps to 0; stepping past bottom clamps to text.len().
    e.apply_command(EditCmd::PageUp { extend: false }, None, false, None, 10);
    assert_eq!((e.anchor, e.focus), (0, 0));
    e.apply_command(EditCmd::PageDown { extend: false }, None, false, None, 10);
    assert_eq!((e.anchor, e.focus), (e.text.len(), e.text.len()));
}

#[test]
fn read_only_and_secure_guards_are_enforced() {
    let mut kill = "old".to_owned();
    let mut e = TextEdit::new("hello world");
    e.set_caret(0);

    // Read-only allows movement and selection, blocks mutations.
    e.apply_command(EditCmd::MoveWordForward { extend: true }, None, true, Some(&mut kill), 10);
    assert!(e.focus > 0 && e.anchor == 0);
    e.apply_command(EditCmd::DeleteWordBackward, None, true, Some(&mut kill), 10);
    e.apply_command(EditCmd::DeleteWordForward, None, true, Some(&mut kill), 10);
    e.apply_command(EditCmd::Transpose, None, true, Some(&mut kill), 10);
    e.apply_command(EditCmd::Yank, None, true, Some(&mut kill), 10);
    assert_eq!(e.text, "hello world");
    assert_eq!(kill, "old");

    // Secure field never leaks killed text into kill_buffer, while Yank still inserts
    // existing kill buffer content (matching standard paste into password fields).
    let mut sec = TextEdit::new("secret password").secure();
    sec.set_caret(sec.text.len());
    sec.apply_command(EditCmd::DeleteWordBackward, None, false, Some(&mut kill), 10);
    assert_eq!(kill, "old", "secure delete must not write secret text to kill buffer");
    sec.apply_command(EditCmd::Yank, None, false, Some(&mut kill), 10);
    assert!(sec.text.ends_with("old"), "yank inserts existing kill buffer into secure field");
}

#[test]
fn select_word_handles_normal_text_pills_and_masked_secure_fields() {
    // Normal text: start, middle, trailing edge of word, and end of text.
    let mut e = TextEdit::new("hello world");
    e.set_caret(0);
    e.apply_command(EditCmd::SelectWord, None, false, None, 10);
    assert_eq!(e.selected(), "hello");

    e.set_caret(2);
    e.apply_command(EditCmd::SelectWord, None, false, None, 10);
    assert_eq!(e.selected(), "hello");

    e.set_caret(5); // trailing boundary of "hello" before space
    e.apply_command(EditCmd::SelectWord, None, false, None, 10);
    assert_eq!(e.selected(), "hello");

    e.set_caret(e.text.len());
    e.apply_command(EditCmd::SelectWord, None, false, None, 10);
    assert_eq!(e.selected(), "world");

    // Pill: selecting inside or at the pill selects the entire pill atomically.
    let mut pill = TextEdit::new("hi @ada next");
    pill.set_marks(vec![MarkRange::new(3..7, Mark::Pill("u1".into()))]);
    pill.set_caret(3);
    pill.apply_command(EditCmd::SelectWord, None, false, None, 10);
    assert_eq!(pill.range(), (3, 7));
    assert_eq!(pill.selected(), "@ada");

    // Masked secure field: selects entire text so word boundaries are never leaked.
    let mut sec = TextEdit::new("alpha beta gamma").secure();
    sec.set_caret(2);
    sec.apply_command(EditCmd::SelectWord, None, false, None, 10);
    assert_eq!(sec.range(), (0, sec.text.len()));
}

#[test]
fn multi_caret_delete_to_end_of_line_and_paragraph_keep_carets_valid() {
    let mut e = TextEdit::new("alpha one\nbeta two\ngamma three");
    e.set_caret(5); // "alpha| one"
    assert!(e.add_caret(14)); // "beta| two"
    assert!(e.add_caret(24)); // "gamma| three"
    e.apply_command(EditCmd::DeleteToEndOfLine, None, false, None, 10);
    assert_eq!(e.text, "alpha\nbeta\ngamma");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(10), Caret::caret(16)]);

    // Multi-caret deleteToEndOfParagraph: removes each trailing slice cleanly.
    let mut p = TextEdit::new("aa1\nbb2\ncc3");
    p.set_caret(2); // "aa|1"
    assert!(p.add_caret(6)); // "bb|2"
    p.apply_command(EditCmd::DeleteToEndOfParagraph, None, false, None, 10);
    assert_eq!(p.text, "aa\nbb\ncc3");
    assert_eq!(p.carets(), vec![Caret::caret(2), Caret::caret(5)]);
}

#[test]
fn crlf_line_end_kill_select_page_and_transpose_never_split_crlf() {
    let ev = |key: Key, mods: Mods| KeyEvent { key, mods };
    let none = Mods::default();
    let cmd = Mods { cmd: true, ..none };
    let ctrl = Mods { ctrl: true, ..none };

    // "ab\r\ncd": 'a'=0, 'b'=1, '\r'=2, '\n'=3, 'c'=4, 'd'=5.
    // All line-end motions land at 2 (before `\r\n`), including when starting mid-CRLF at 3.
    for start in [0, 1, 2, 3] {
        for platform in [KeyPlatform::Windows, KeyPlatform::Linux] {
            let mut e = TextEdit::new("ab\r\ncd");
            e.set_caret(start);
            e.key_in_on(&ev(Key::End, none), None, platform);
            assert_eq!((e.anchor, e.focus), (2, 2), "End from {start} on {platform:?}");
        }

        let mut mac_end = TextEdit::new("ab\r\ncd").with_line_home_end(true);
        mac_end.set_caret(start);
        mac_end.key_in_on(&ev(Key::End, none), None, KeyPlatform::Mac);
        assert_eq!((mac_end.anchor, mac_end.focus), (2, 2), "Mac line End from {start}");

        let mut cmd_right = TextEdit::new("ab\r\ncd");
        cmd_right.set_caret(start);
        cmd_right.key_in_on(&ev(Key::Right, cmd), None, KeyPlatform::Mac);
        assert_eq!((cmd_right.anchor, cmd_right.focus), (2, 2), "Cmd+Right from {start}");

        let mut ctrl_e = TextEdit::new("ab\r\ncd");
        ctrl_e.set_caret(start);
        ctrl_e.key_in_on(&ev(Key::Text("e".into()), ctrl), None, KeyPlatform::Mac);
        assert_eq!((ctrl_e.anchor, ctrl_e.focus), (2, 2), "Ctrl+E from {start}");

        for edit_cmd in [EditCmd::MoveToEndOfLine { extend: false }, EditCmd::MoveToEndOfParagraph { extend: false }] {
            let mut e = TextEdit::new("ab\r\ncd");
            e.set_caret(start);
            e.apply_command(edit_cmd, None, false, None, 10);
            assert_eq!((e.anchor, e.focus), (2, 2), "{edit_cmd:?} from {start}");
        }

        for select_cmd in [EditCmd::SelectLine, EditCmd::SelectParagraph] {
            let mut e = TextEdit::new("ab\r\ncd");
            e.set_caret(start);
            e.apply_command(select_cmd, None, false, None, 10);
            assert_eq!(e.range(), (0, 2), "{select_cmd:?} from {start}");
            assert_eq!(e.selected(), "ab");
        }
    }

    // MoveToBeginningOfParagraph from mid-CRLF returns to the enclosing line start, and
    // MoveParagraphForward advances cleanly past `\r\n` (including empty CRLF lines).
    let mut para = TextEdit::new("ab\r\n\r\ncd");
    para.set_caret(3);
    para.apply_command(EditCmd::MoveToBeginningOfParagraph { extend: false }, None, false, None, 10);
    assert_eq!(para.focus, 0);
    for exp in [2, 4, 8] {
        para.apply_command(EditCmd::MoveParagraphForward { extend: false }, None, false, None, 10);
        assert_eq!(para.focus, exp);
    }

    // A lone trailing `\r` not followed by `\n` stays at the end of the line.
    let mut lone_cr = TextEdit::new("ab\r");
    lone_cr.set_caret(0);
    lone_cr.apply_command(EditCmd::MoveToEndOfLine { extend: false }, None, false, None, 10);
    assert_eq!(lone_cr.focus, 3);

    // PageDown / PageUp onto shorter CRLF lines clamp before `\r\n`, never between `\r` and `\n`.
    // "abcde"=0..5, "\r\n"=5..7, "xy"=7..9, "\r\n"=9..11, ""=11..11, "\r\n"=11..13, "12345"=13..18.
    let mut paged = TextEdit::new("abcde\r\nxy\r\n\r\n12345");
    paged.set_caret(5);
    paged.apply_command(EditCmd::PageDown { extend: false }, None, false, None, 1);
    assert_eq!(paged.focus, 9);
    paged.apply_command(EditCmd::PageDown { extend: false }, None, false, None, 1);
    assert_eq!(paged.focus, 11);
    paged.set_caret(17);
    paged.apply_command(EditCmd::PageUp { extend: false }, None, false, None, 1);
    assert_eq!(paged.focus, 11);
    paged.set_caret(17);
    paged.apply_command(EditCmd::PageUp { extend: false }, None, false, None, 2);
    assert_eq!(paged.focus, 9);

    // Two Ctrl+K presses kill "ab", then "\r\n" atomically.
    let mut k = TextEdit::new("ab\r\ncd");
    k.set_caret(0);
    k.key_in_on(&ev(Key::Text("k".into()), ctrl), None, KeyPlatform::Mac);
    assert_eq!(k.text, "\r\ncd");
    assert_eq!((k.anchor, k.focus), (0, 0));
    k.key_in_on(&ev(Key::Text("k".into()), ctrl), None, KeyPlatform::Mac);
    assert_eq!(k.text, "cd");
    assert_eq!((k.anchor, k.focus), (0, 0));

    // DeleteToEndOfLine and DeleteToEndOfParagraph match the same two-step CRLF kill semantics.
    for del_cmd in [EditCmd::DeleteToEndOfLine, EditCmd::DeleteToEndOfParagraph] {
        let mut kill = String::new();
        let mut e = TextEdit::new("ab\r\ncd");
        e.set_caret(0);
        e.apply_command(del_cmd, None, false, Some(&mut kill), 10);
        assert_eq!(e.text, "\r\ncd");
        assert_eq!(kill, "ab");
        e.apply_command(del_cmd, None, false, Some(&mut kill), 10);
        assert_eq!(e.text, "cd");
        assert_eq!(kill, "\r\n");
    }

    // Collapsed mid-CRLF Ctrl+K / DeleteToEndOfLine / DeleteToEndOfParagraph snap back before `\r`
    // and delete `\r\n` atomically without leaving a dangling `\r`.
    let mut k_mid = TextEdit::new("ab\r\ncd");
    k_mid.set_caret(3);
    k_mid.key_in_on(&ev(Key::Text("k".into()), ctrl), None, KeyPlatform::Mac);
    assert_eq!(k_mid.text, "abcd");
    assert_eq!((k_mid.anchor, k_mid.focus), (2, 2));

    for del_cmd in [EditCmd::DeleteToEndOfLine, EditCmd::DeleteToEndOfParagraph] {
        let mut kill = String::new();
        let mut e = TextEdit::new("ab\r\ncd");
        e.set_caret(3);
        e.apply_command(del_cmd, None, false, Some(&mut kill), 10);
        assert_eq!(e.text, "abcd", "{del_cmd:?} from mid-CRLF");
        assert_eq!((e.anchor, e.focus), (2, 2), "{del_cmd:?} caret from mid-CRLF");
        assert_eq!(kill, "\r\n", "{del_cmd:?} kill buffer from mid-CRLF");
    }

    // Non-collapsed selections ending mid-CRLF are deleted verbatim without widening.
    let mut k_sel = TextEdit::new("ab\r\ncd");
    k_sel.set_selection(0, 3);
    k_sel.key_in_on(&ev(Key::Text("k".into()), ctrl), None, KeyPlatform::Mac);
    assert_eq!(k_sel.text, "\ncd");

    // Transpose before `\r\n` or mid-CRLF swaps "ab" -> "ba" and lands before `\r\n`,
    // snaps mid-CRLF no-op carets back before `\r`, and never swaps across `\r` or `\n`.
    for start in [2, 3] {
        let mut t = TextEdit::new("ab\r\ncd");
        t.set_caret(start);
        t.apply_command(EditCmd::Transpose, None, false, None, 10);
        assert_eq!(t.text, "ba\r\ncd", "Transpose from {start}");
        assert_eq!((t.anchor, t.focus), (2, 2), "Transpose caret from {start}");
    }
    for (sample, pos, expected_pos) in [
        ("ab\r\ncd", 4, 4),
        ("a\r\ncd", 1, 1),
        ("a\r\ncd", 2, 1),
        ("\r\ncd", 1, 0),
        ("ab\r\nc\r\nd", 6, 5),
        ("ab\rcd", 3, 3),
    ] {
        let mut t = TextEdit::new(sample);
        t.set_caret(pos);
        t.apply_command(EditCmd::Transpose, None, false, None, 10);
        assert_eq!(t.text, sample, "Transpose must not cross line break in {sample:?} at {pos}");
        assert_eq!((t.anchor, t.focus), (expected_pos, expected_pos), "Transpose caret in {sample:?} at {pos}");
    }
}