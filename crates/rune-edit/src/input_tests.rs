use rune_core::tok::TextStyle;
use rune_text::{TextFlow, TextSystem};

use super::*;

fn key(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn plain(k: Key) -> KeyEvent {
    KeyEvent::from(k)
}

#[test]
fn line_home_end_defaults_false_and_survives_replace_text() {
    let mut e = TextEdit::new("first\nsecond");
    assert!(!e.line_home_end());
    e.set_line_home_end(true);
    assert!(e.line_home_end());
    e.replace_text("alpha\nbeta");
    assert!(e.line_home_end(), "replace_text preserves line_home_end");
    e.set_line_home_end(false);
    assert!(!e.line_home_end());

    let built = TextEdit::new("one\ntwo").with_line_home_end(true);
    assert!(built.line_home_end());
}

#[test]
fn home_end_target_respects_platform_flag_and_modifiers() {
    let mut e = TextEdit::new("first\nsecond\nthird");
    // Caret in the middle of the second line ("sec|ond", byte 9).
    e.set_caret(9);
    let none = Mods::default();
    let shift = Mods { shift: true, ..Mods::default() };
    let cmd = Mods { cmd: true, ..Mods::default() };
    let cmd_shift = Mods { cmd: true, shift: true, ..Mods::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let ctrl_cmd = Mods { ctrl: true, cmd: true, ..Mods::default() };

    // Default (line_home_end == false): macOS jumps to document ends; non-macOS jumps to line edges.
    assert_eq!(e.home_end_target(None, false, none, true), 0);
    assert_eq!(e.home_end_target(None, true, none, true), e.text.len());
    assert_eq!(e.home_end_target(None, false, shift, true), 0);
    assert_eq!(e.home_end_target(None, true, shift, true), e.text.len());
    assert_eq!(e.home_end_target(None, false, none, false), 6);
    assert_eq!(e.home_end_target(None, true, none, false), 12);
    assert_eq!(e.home_end_target(None, false, ctrl_cmd, false), 0);
    assert_eq!(e.home_end_target(None, true, ctrl_cmd, false), e.text.len());

    // Opt-in (line_home_end == true): macOS plain/Shift Home/End jump to current line edges,
    // while Cmd+Home/End and Ctrl+Home/End still jump to document ends.
    e.set_line_home_end(true);
    assert_eq!(e.home_end_target(None, false, none, true), 6);
    assert_eq!(e.home_end_target(None, true, none, true), 12);
    assert_eq!(e.home_end_target(None, false, shift, true), 6);
    assert_eq!(e.home_end_target(None, true, shift, true), 12);
    assert_eq!(e.home_end_target(None, false, cmd, true), 0);
    assert_eq!(e.home_end_target(None, true, cmd, true), e.text.len());
    assert_eq!(e.home_end_target(None, false, cmd_shift, true), 0);
    assert_eq!(e.home_end_target(None, true, cmd_shift, true), e.text.len());
    assert_eq!(e.home_end_target(None, false, ctrl, true), 0);
    assert_eq!(e.home_end_target(None, true, ctrl, true), e.text.len());
    // Off macOS, line_home_end(true) keeps the same line-edge behavior and Ctrl document ends.
    assert_eq!(e.home_end_target(None, false, none, false), 6);
    assert_eq!(e.home_end_target(None, true, none, false), 12);
    assert_eq!(e.home_end_target(None, false, ctrl_cmd, false), 0);
    assert_eq!(e.home_end_target(None, true, ctrl_cmd, false), e.text.len());
}

#[test]
fn home_end_target_uses_visual_wrapped_lines_and_rtl_layout() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Wrapped single paragraph: verify visual line edges differ from document ends.
    let wrapped = "alpha bravo charlie delta echo foxtrot golf hotel";
    let layout = ts.layout_rich(wrapped, &[], style, 1.0, Some(90.0));
    let lines: Vec<std::ops::Range<usize>> = layout.lines().map(|l| l.text_range()).collect();
    assert!(lines.len() >= 3, "fixture must wrap into at least 3 visual lines: {lines:?}");

    let mid_line = &lines[1];
    let mid_pos = (mid_line.start + mid_line.end) / 2;
    let mut e = TextEdit::new(wrapped).with_line_home_end(true);
    e.set_caret(mid_pos);
    let raw_flow = TextFlow::Single(&layout);
    let flow = Some(rune_text_types::EditFlowRef(&raw_flow));
    let start = e.home_end_target(flow, false, Mods::default(), true);
    let end = e.home_end_target(flow, true, Mods::default(), true);
    assert!(start > 0 && start < mid_pos, "visual line start {start} should be inside document before {mid_pos}");
    assert!(end > mid_pos && end < wrapped.len(), "visual line end {end} should be inside document after {mid_pos}");
    assert_eq!(e.home_end_target(flow, false, Mods { cmd: true, ..Mods::default() }, true), 0);
    assert_eq!(e.home_end_target(flow, true, Mods { cmd: true, ..Mods::default() }, true), wrapped.len());

    // RTL multiline text: plain Home/End stay on the current RTL line.
    let rtl = "مرحبا\nبالعالم";
    let line2_start = rtl.find('\n').unwrap() + 1;
    let mut rtl_edit = TextEdit::new(rtl).with_line_home_end(true);
    let rtl_mid = rtl[line2_start..].char_indices().nth(2).unwrap().0 + line2_start;
    rtl_edit.set_caret(rtl_mid);
    assert_eq!(rtl_edit.home_end_target(None, false, Mods::default(), true), line2_start);
    assert_eq!(rtl_edit.home_end_target(None, true, Mods::default(), true), rtl.len());
}

#[test]
fn home_end_handles_empty_pills_and_hidden_secure_edges() {
    // Empty text never panics.
    let empty = TextEdit::new("").with_line_home_end(true);
    assert_eq!(empty.home_end_target(None, false, Mods::default(), true), 0);
    assert_eq!(empty.home_end_target(None, true, Mods::default(), true), 0);

    // Hidden multi-line secure field keeps its fixed-mask end-pinned navigation even with line_home_end.
    let mut sec = TextEdit::new("secret1\nsecret2").secure().with_line_home_end(true);
    sec.set_single_line(false);
    sec.key(&plain(Key::Home), None);
    assert_eq!((sec.anchor, sec.focus), (sec.text.len(), sec.text.len()));
    sec.key(&key(Key::Home, Mods { shift: true, ..Mods::default() }), None);
    assert_eq!((sec.anchor, sec.focus), (0, sec.text.len()));

    // Pill at line end stays intact when selecting with Shift+End.
    let mut pill = TextEdit::new("hi @ada\nnext").with_line_home_end(true);
    pill.set_marks(vec![MarkRange::new(3..7, Mark::Pill("u1".into()))]);
    pill.set_caret(0);
    let end = pill.home_end_target(None, true, Mods { shift: true, ..Mods::default() }, true);
    pill.set(end, true);
    assert_eq!(pill.selected(), "hi @ada");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_key_home_end_matches_issue_1682_repro_and_default() {
    // Default (line_home_end == false): preserves native AppKit document-end navigation.
    let mut native = TextEdit::new("first\nsecond");
    native.set_caret(2);
    native.key(&plain(Key::End), None);
    native.key(&plain(Key::Text("!".into())), None);
    assert_eq!(native.text, "first\nsecond!");

    // Opt-in (line_home_end == true): plain End stays on line 1, Shift selects within the line,
    // and Cmd+Home/End plus Cmd+Up/Down still jump to document ends.
    let mut code = TextEdit::new("first\nsecond").with_line_home_end(true);
    code.set_caret(2);
    code.key(&plain(Key::End), None);
    code.key(&plain(Key::Text("!".into())), None);
    assert_eq!(code.text, "first!\nsecond");

    // Shift+Home selects back to the start of line 1 only.
    code.key(&key(Key::Home, Mods { shift: true, ..Mods::default() }), None);
    assert_eq!(code.selected(), "first!");

    // On line 2, plain Home goes to line 2 start (7), Shift+End selects line 2.
    code.set_caret(9);
    code.key(&plain(Key::Home), None);
    assert_eq!(code.focus, 7);
    code.key(&key(Key::End, Mods { shift: true, ..Mods::default() }), None);
    assert_eq!(code.selected(), "second");

    // Cmd+Home / Cmd+End and Cmd+Up / Cmd+Down still jump to document start/end.
    code.key(&key(Key::Home, Mods { cmd: true, ..Mods::default() }), None);
    assert_eq!(code.focus, 0);
    code.key(&key(Key::End, Mods { cmd: true, ..Mods::default() }), None);
    assert_eq!(code.focus, code.text.len());
    code.key(&key(Key::Up, Mods { cmd: true, ..Mods::default() }), None);
    assert_eq!(code.focus, 0);
    code.key(&key(Key::Down, Mods { cmd: true, ..Mods::default() }), None);
    assert_eq!(code.focus, code.text.len());
}

#[test]
fn key_in_read_only_navigates_selects_and_copies_while_blocking_all_mutations() {
    let shift = Mods { shift: true, ..Mods::default() };
    let cmd = Mods { cmd: true, ..Mods::default() };
    let cmd_shift = Mods { cmd: true, shift: true, ..Mods::default() };
    let word_mods = if cfg!(target_os = "macos") {
        Mods { alt: true, ..Mods::default() }
    } else {
        Mods { ctrl: true, cmd: true, ..Mods::default() }
    };
    let word_shift = Mods { shift: true, ..word_mods };

    let mut e = TextEdit::new("alpha beta\ngamma delta").rich();
    // Seed undo history so Undo/Redo attempts would mutate if unblocked.
    e.set_caret(e.text.len());
    e.insert("!");
    assert_eq!(e.text, "alpha beta\ngamma delta!");
    e.set_caret(0);

    // Character, word, line, and Shift+selection navigation all work.
    let _ = e.key_in_read_only(&plain(Key::Right), None);
    assert_eq!((e.anchor, e.focus), (1, 1));
    let _ = e.key_in_read_only(&key(Key::Right, word_shift), None);
    assert_eq!(e.selected(), if cfg!(target_os = "macos") { "lpha" } else { "lpha " });

    let _ = e.key_in_read_only(&plain(Key::Home), None);
    assert_eq!(e.focus, 0);
    let _ = e.key_in_read_only(&key(Key::Right, shift), None);
    assert_eq!(e.selected(), "a");

    // Cmd/Ctrl+A selects all; Cmd/Ctrl+C copies without mutating.
    let _ = e.key_in_read_only(&key(Key::Command('a'), cmd), None);
    assert_eq!(e.selected(), "alpha beta\ngamma delta!");
    let copy = e.key_in_read_only(&key(Key::Command('c'), cmd), None);
    assert_eq!(copy.copy.as_deref(), Some("alpha beta\ngamma delta!"));

    // Mutating keys all leave text, marks, and blocks untouched and do not submit or cut.
    let before = e.text.clone();
    let blocked = [
        plain(Key::Text("x".into())),
        plain(Key::Backspace),
        plain(Key::Delete),
        plain(Key::Enter),
        key(Key::Enter, shift),
        plain(Key::Tab),
        key(Key::Tab, shift),
        key(Key::Command('x'), cmd),
        key(Key::Command('z'), cmd),
        key(Key::Command('z'), cmd_shift),
        key(Key::Command('y'), cmd),
        key(Key::Command('b'), cmd),
        key(Key::Command('i'), cmd),
        key(Key::Command('u'), cmd),
    ];
    for ev in &blocked {
        let out = e.key_in_read_only(ev, None);
        assert_eq!(e.text, before, "read-only key {ev:?} must not mutate text");
        assert!(e.marks().is_empty(), "read-only key {ev:?} must not add marks");
        assert!(!out.submit, "read-only key {ev:?} must not submit");
        assert!(out.copy.is_none(), "read-only key {ev:?} must not cut/copy");
    }

    // Escape still requests blur.
    assert!(e.key_in_read_only(&plain(Key::Escape), None).blur);

    // Right/Down at the end of a trailing Code or Quote block must not insert a paragraph.
    let mut code = TextEdit::new("let x = 1;").rich();
    code.set_block(Block::Code);
    code.set_caret(code.text.len());
    let _ = code.key_in_read_only(&plain(Key::Right), None);
    let _ = code.key_in_read_only(&plain(Key::Down), None);
    assert_eq!(code.text, "let x = 1;");
    assert_eq!(code.blocks(), &[Block::Code]);

    // RTL text navigates and selects without mutating.
    let mut rtl = TextEdit::new("مرحبا بالعالم");
    rtl.set_caret(0);
    let _ = rtl.key_in_read_only(&key(Key::End, shift), None);
    assert_eq!(rtl.selected(), "مرحبا بالعالم");
    let _ = rtl.key_in_read_only(&plain(Key::Backspace), None);
    assert_eq!(rtl.text, "مرحبا بالعالم");

    // Empty read-only field handles navigation, selection, copy, and blocked edits safely.
    let mut empty = TextEdit::new("");
    let _ = empty.key_in_read_only(&plain(Key::Left), None);
    let _ = empty.key_in_read_only(&plain(Key::Right), None);
    let _ = empty.key_in_read_only(&key(Key::Command('a'), cmd), None);
    let _ = empty.key_in_read_only(&plain(Key::Backspace), None);
    let _ = empty.key_in_read_only(&plain(Key::Text("a".into())), None);
    assert_eq!(empty.text, "");
}

#[test]
fn media_keys_are_ignored_by_editable_and_read_only_text_edits() {
    let all = [
        MediaKey::PlayPause,
        MediaKey::Play,
        MediaKey::Pause,
        MediaKey::Next,
        MediaKey::Previous,
        MediaKey::Stop,
        MediaKey::FastForward,
        MediaKey::Rewind,
    ];
    let mut e = TextEdit::new("hello world");
    e.set_selection(2, 5);
    let snap = e.clone();
    for mk in all {
        assert_eq!(e.key(&plain(Key::Media(mk)), None), EditOutcome::default());
        assert_eq!(e.key_in(&plain(Key::Media(mk)), None), EditOutcome::default());
        assert_eq!(e.key_in_read_only(&plain(Key::Media(mk)), None), EditOutcome::default());
        assert_eq!(e, snap, "media key {mk:?} must leave TextEdit untouched");
    }
}

#[test]
fn single_line_and_secure_fields_strip_only_line_breaks_keeping_tabs_and_controls() {
    // Issue #3700 repro: pasting a password with a tab into a single-line secure field keeps `\t`.
    let mut pw = TextEdit::new("").secure();
    pw.paste("a\tb");
    assert_eq!(pw.text, "a\tb");
    assert_eq!(pw.display().0, "•••");
    let bullet = '•'.len_utf8();
    assert_eq!(pw.display_index(1), bullet);
    assert_eq!(pw.model_index(bullet), 1);
    assert_eq!(pw.display_index(2), 2 * bullet);
    assert_eq!(pw.model_index(2 * bullet), 2);

    // Single-line plain fields replace interior line breaks (LF, CR, U+2028, U+2029) with a space
    // while secure fields strip them; both keep `\t` and other control characters intact.
    let payload = "a\tb\x00\x07\x0b\x0c\x1b\x7f\u{0085}c\r\nd\re\nf\u{2028}g\u{2029}h";
    let mut single_plain = TextEdit::new("");
    single_plain.set_single_line(true);
    single_plain.paste(payload);
    assert_eq!(single_plain.text, "a\tb\x00\x07\x0b\x0c\x1b\x7f\u{0085}c d e f g h");
    let mut single_secure = TextEdit::new("").secure();
    single_secure.set_single_line(true);
    single_secure.paste(payload);
    assert_eq!(single_secure.text, "a\tb\x00\x07\x0b\x0c\x1b\x7f\u{0085}cdefgh");

    // Confirm Parley lays out the kept single-line text (with tabs and non-newline controls)
    // on strictly one line.
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich(&single_plain.text, &[], TextStyle::new(14.0, 400.0), 1.0, None);
    assert_eq!(layout.len(), 1, "kept tabs and non-newline controls must stay on one layout line");

    // IME commits into a single-line field follow the same rule.
    let mut ime_single = TextEdit::new("");
    ime_single.set_single_line(true);
    ime_single.ime(&Ime::Commit("a\tb\x07\r\nc\u{2029}d".into()));
    assert_eq!(ime_single.text, "a\tb\x07 c d");

    // `Key::Text` containing a tab (e.g. web_secure / soft-keyboard commits) keeps `\t`, while
    // physical `Key::Tab` and raw control-only `Key::Text` (ESC, LF, CR, SOH) still do not insert.
    let mut key_single = TextEdit::new("");
    key_single.set_single_line(true);
    let mut key_secure = TextEdit::new("").secure();
    for e in [&mut key_single, &mut key_secure] {
        e.key(&plain(Key::Tab), None);
        e.key(&plain(Key::Text("\x1b".into())), None);
        e.key(&plain(Key::Text("\x01".into())), None);
        e.key(&plain(Key::Text("\n".into())), None);
        e.key(&plain(Key::Text("\r".into())), None);
        assert_eq!(e.text, "");
        e.key(&plain(Key::Text("a\tb".into())), None);
        e.key(&plain(Key::Text("\t".into())), None);
        assert_eq!(e.text, "a\tb\t");
    }

    // Single-line rich HTML paste keeps tabs from `<pre>` while flattening line breaks and keeping marks.
    let mut rich_single = TextEdit::new("").rich();
    rich_single.set_single_line(true);
    rich_single.paste_html("<pre>a\tb</pre><p><b>c</b></p>", "a\tb\nc");
    assert_eq!(rich_single.text, "a\tb c");
    assert_eq!(rich_single.marks(), &[MarkRange::new(4..5, Mark::Bold)]);

    // Multi-line secure fields normalize CRLF and lone CR to LF without stripping tabs or controls.
    let mut multi_secure = TextEdit::new("").secure();
    multi_secure.set_single_line(false);
    multi_secure.paste("a\tb\x07c\r\nd\re");
    assert_eq!(multi_secure.text, "a\tb\x07c\nd\ne");
}
#[test]
fn return_inserts_newline_defaults_false_and_survives_replace_text() {
    let mut e = TextEdit::new("hello");
    assert!(!e.return_inserts_newline());
    e.set_return_inserts_newline(true);
    assert!(e.return_inserts_newline());
    e.replace_text("world");
    assert!(e.return_inserts_newline(), "replace_text preserves return_inserts_newline");
    e.replace_text_recorded("again");
    assert!(e.return_inserts_newline(), "replace_text_recorded preserves return_inserts_newline");
    e.set_return_inserts_newline(false);
    assert!(!e.return_inserts_newline());

    let built = TextEdit::new("draft").with_return_inserts_newline(true);
    assert!(built.return_inserts_newline());
}

#[test]
fn classify_return_newline_matches_platform_primary_conventions() {
    use ReturnNewlineAction::{Ignore, InsertNewline, Submit};

    let none = Mods::default();
    let shift = Mods { shift: true, ..none };
    let alt = Mods { alt: true, ..none };
    let shift_alt = Mods { shift: true, alt: true, ..none };
    let bare_cmd = Mods { cmd: true, ..none };
    let ctrl = Mods { ctrl: true, ..none };
    let logo = Mods { logo: true, ..none };
    let cmd_shift = Mods { cmd: true, shift: true, ..none };
    let cmd_alt = Mods { cmd: true, alt: true, ..none };
    let ctrl_logo = Mods { ctrl: true, logo: true, ..none };

    for platform in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
        assert_eq!(classify_return_newline_on(none, platform), InsertNewline);
        assert_eq!(classify_return_newline_on(shift, platform), InsertNewline);
        assert_eq!(classify_return_newline_on(alt, platform), InsertNewline);
        assert_eq!(classify_return_newline_on(shift_alt, platform), InsertNewline);
        assert_eq!(classify_return_newline_on(bare_cmd, platform), Submit);
        assert_eq!(classify_return_newline_on(cmd_shift, platform), Ignore);
        assert_eq!(classify_return_newline_on(cmd_alt, platform), Ignore);
        assert_eq!(classify_return_newline_on(ctrl_logo, platform), Ignore);
    }

    // Mac: logo (⌘) submits, Control is ignored.
    assert_eq!(classify_return_newline_on(logo, KeyPlatform::Mac), Submit);
    assert_eq!(classify_return_newline_on(ctrl, KeyPlatform::Mac), Ignore);

    // Windows / Linux: Control submits, Super/Win (logo) is ignored.
    for platform in [KeyPlatform::Windows, KeyPlatform::Linux] {
        assert_eq!(classify_return_newline_on(ctrl, platform), Submit);
        assert_eq!(classify_return_newline_on(logo, platform), Ignore);
    }
}

#[test]
fn return_inserts_newline_default_mode_remains_unchanged() {
    let mut e = TextEdit::new("hello");
    let out = e.key(&plain(Key::Enter), None);
    assert!(out.submit, "default multi-line TextEdit submits on plain Return");
    assert_eq!(e.text, "hello");

    let out = e.key(&key(Key::Enter, Mods { shift: true, ..Mods::default() }), None);
    assert!(!out.submit);
    assert_eq!(e.text, "hello\n");

    let out = e.key(&key(Key::Enter, Mods { alt: true, ..Mods::default() }), None);
    assert!(!out.submit);
    assert_eq!(e.text, "hello\n\n");

    // Multi-caret plain Return in default mode still submits.
    let mut multi = TextEdit::new("ab cd");
    multi.set_caret(2);
    assert!(multi.add_caret(5));
    let out = multi.key(&plain(Key::Enter), None);
    assert!(out.submit);
    assert_eq!(multi.text, "ab cd");
}

#[test]
fn return_inserts_newline_handles_plain_primary_selection_undo_budget_and_blocks() {
    let primary = if cfg!(any(target_os = "macos", target_os = "ios")) {
        Mods { cmd: true, logo: true, ..Mods::default() }
    } else {
        Mods { cmd: true, ctrl: true, ..Mods::default() }
    };
    let non_primary = if cfg!(any(target_os = "macos", target_os = "ios")) {
        Mods { ctrl: true, ..Mods::default() }
    } else {
        Mods { logo: true, ..Mods::default() }
    };

    // Plain Return inserts newline without submitting; replaces active selection; supports undo.
    let mut e = TextEdit::new("hello world").with_return_inserts_newline(true);
    e.set_selection(5, 6);
    let out = e.key(&plain(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(e.text, "hello\nworld");
    e.undo();
    assert_eq!(e.text, "hello world");
    e.redo();
    assert_eq!(e.text, "hello\nworld");

    // Native primary+Return and synthetic bare cmd+Return both submit without mutating text.
    let out = e.key(&key(Key::Enter, primary), None);
    assert!(out.submit);
    assert_eq!(e.text, "hello\nworld");
    let out = e.key(&key(Key::Enter, Mods { cmd: true, ..Mods::default() }), None);
    assert!(out.submit);
    assert_eq!(e.text, "hello\nworld");

    // Shift+Return and Alt+Return still insert newlines without submitting.
    e.set_caret(e.text.len());
    let out = e.key(&key(Key::Enter, Mods { shift: true, ..Mods::default() }), None);
    assert!(!out.submit);
    assert_eq!(e.text, "hello\nworld\n");
    let out = e.key(&key(Key::Enter, Mods { alt: true, ..Mods::default() }), None);
    assert!(!out.submit);
    assert_eq!(e.text, "hello\nworld\n\n");

    // Non-primary and extra-modifier Return chords neither submit nor insert a stray newline.
    for mods in [
        non_primary,
        Mods { shift: true, ..primary },
        Mods { alt: true, ..primary },
    ] {
        let out = e.key(&key(Key::Enter, mods), None);
        assert!(!out.submit, "unexpected submit for mods {mods:?}");
        assert_eq!(e.text, "hello\nworld\n\n", "unexpected edit for mods {mods:?}");
    }

    // InputBudget cap prevents inserting newline beyond the limit without submitting.
    let mut capped = TextEdit::new("abc").with_return_inserts_newline(true);
    capped.set_input_budget(Some(InputBudget::chars(3)));
    let out = capped.key(&plain(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(capped.text, "abc");

    // Multi-caret: plain Return inserts at every caret; primary+Return submits without editing.
    let mut multi = TextEdit::new("ab cd").with_return_inserts_newline(true);
    multi.set_caret(2);
    assert!(multi.add_caret(5));
    let out = multi.key(&plain(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(multi.text, "ab\n cd\n");
    let out = multi.key(&key(Key::Enter, primary), None);
    assert!(out.submit);
    assert_eq!(multi.text, "ab\n cd\n");

    // Rich mode: Shift+Return inserts soft break, bullet list continues/exits, primary+Return
    // submits even inside a list block.
    let mut rich = TextEdit::new("item").rich().with_return_inserts_newline(true);
    rich.set_block(Block::Bullet(0));
    let out = rich.key(&key(Key::Enter, Mods { shift: true, ..Mods::default() }), None);
    assert!(!out.submit);
    assert_eq!(rich.text, "item\n");
    assert_eq!(rich.soft_breaks(), &[1]);
    let out = rich.key(&key(Key::Enter, primary), None);
    assert!(out.submit, "primary+Return submits even inside a bullet block");
    assert_eq!(rich.text, "item\n");
    let out = rich.key(&plain(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(rich.active_block(), Block::Paragraph, "empty bullet exits to paragraph");
    let out = rich.key(&plain(Key::Enter), None);
    assert!(!out.submit, "paragraph plain Return inserts newline instead of submitting");
    assert_eq!(rich.text, "item\n\n");
}

#[test]
fn return_inserts_newline_guards_ime_read_only_and_single_line() {
    let cmd = Mods { cmd: true, ..Mods::default() };

    // Active IME composition reserves Return (plain and primary) for committing composition.
    let mut ime_edit = TextEdit::new("hi").with_return_inserts_newline(true);
    ime_edit.ime(&Ime::Preedit("nihao".into(), Some((0, 5)), Vec::new()));
    assert!(ime_edit.is_composing());
    let out = ime_edit.key(&plain(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(ime_edit.text, "hi");
    assert!(ime_edit.is_composing());
    let out = ime_edit.key(&key(Key::Enter, cmd), None);
    assert!(!out.submit);
    assert_eq!(ime_edit.text, "hi");
    assert!(ime_edit.is_composing());
    ime_edit.ime(&Ime::Commit("你好".into()));
    assert_eq!(ime_edit.text, "hi你好");
    assert!(!ime_edit.is_composing());
    let out = ime_edit.key(&plain(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(ime_edit.text, "hi你好\n");

    // Read-only refuses both newline insertion and submit.
    let mut ro = TextEdit::new("locked").with_return_inserts_newline(true);
    let out = ro.key_in_read_only(&plain(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(ro.text, "locked");
    let out = ro.key_in_read_only(&key(Key::Enter, cmd), None);
    assert!(!out.submit);
    assert_eq!(ro.text, "locked");

    // Single-line fields always submit on plain Return.
    let mut single = TextEdit::new("subject").with_return_inserts_newline(true);
    single.set_single_line(true);
    let out = single.key(&plain(Key::Enter), None);
    assert!(out.submit);
    assert_eq!(single.text, "subject");
}

/// The dense per-byte table single-line rich paste mapped offsets with before `flat_offset`.
fn dense_flat_map(text: &str) -> (String, Vec<usize>) {
    let (mut clean, mut map) = (String::new(), vec![0; text.len() + 1]);
    for (i, ch) in text.char_indices() {
        map[i] = clean.len();
        if !crate::replace::is_line_break(ch) {
            clean.push(ch);
        } else if ch == '\n' && !clean.ends_with(' ') && !clean.is_empty() {
            clean.push(' ');
        }
    }
    map[text.len()] = clean.len();
    (clean, map)
}

/// Checks `flatten_line`, `flat_runs` and `flat_offset` against `dense_flat_map` at every
/// offset of `text` and past its end, and returns the run count.
fn check_flat(text: &str) -> usize {
    use crate::replace::{flat_offset, flat_runs, flatten_line};
    let (clean, dense) = dense_flat_map(text);
    let (mut out, mut n) = (String::new(), 0);
    assert_eq!(
        flatten_line(text, Some(&mut out), |_, _| n += 1),
        clean.len(),
        "{text:?}"
    );
    assert_eq!(out, clean, "{text:?}");
    let runs = flat_runs(text, n);
    assert_eq!(runs.len(), n, "{text:?}");
    assert!(
        n <= text.len().div_ceil(2),
        "never more runs than a dense table has bytes / 2"
    );
    assert_eq!(
        runs.last().map_or(0, |r| r.1),
        text.len() - clean.len(),
        "{text:?}"
    );
    for at in 0..text.len() + 3 {
        assert_eq!(
            flat_offset(text, &runs, at),
            dense[at.min(text.len())],
            "{text:?} at {at}"
        );
    }
    n
}

#[test]
fn flat_offset_matches_the_dense_byte_map() {
    for text in [
        "",
        "abc",
        "é\n\nX",
        "\nA\r\n\nB",
        "A\n B",
        "\r\n\r\n",
        "a\u{2028}b",
        "\u{2029}\u{2028}x\u{a0}\n\t\n😀\r",
    ] {
        check_flat(text);
    }
    // Deterministic mixes of CR, CRLF, LF, LS, PS, spaces, tabs, NBSP and 1-4 byte UTF-8.
    let pieces = [
        "a", "é", "€", "😀", " ", "\t", "\u{a0}", "\n", "\r", "\r\n", "\u{2028}", "\u{2029}",
    ];
    let mut seed = 0x9e37_79b9_u32;
    for _ in 0..4000 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let len = (seed >> 27) as usize;
        let text: String = (0..len)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                pieces[(seed >> 16) as usize % pieces.len()]
            })
            .collect();
        check_flat(&text);
    }
    // Break-dense and multi-megabyte inputs: all-CR is one run, alternating is the worst case.
    assert_eq!(check_flat(&"\r".repeat(100_000)), 1);
    assert_eq!(check_flat(&"\u{2028}\r\n\u{2029}".repeat(20_000)), 1);
    assert_eq!(check_flat(&"a\r".repeat(50_000)), 50_000);
    assert_eq!(check_flat(&"éa€😀 \tb".repeat(200_000)), 0);
    check_flat(&"éa€\u{2028}😀\r\n b\n\n".repeat(100_000));
}

#[test]
fn flat_offset_maps_interior_removed_and_past_end_endpoints() {
    use crate::replace::{flat_offset, flat_runs};
    let text = "é\n\nX";
    let runs = flat_runs(text, 1);
    assert_eq!(runs, [(4, 1)]);
    let got: Vec<_> = (0..=7).map(|at| flat_offset(text, &runs, at)).collect();
    assert_eq!(
        got,
        [0, 0, 2, 3, 3, 4, 4, 4],
        "interior bytes map to 0 and past the end clamps"
    );
    // Inserted at byte 7: mark 1..2 lands on 7..9, and the reversed 2..1 is dropped.
    let at = |b| 7 + flat_offset(text, &runs, b);
    assert_eq!((at(1), at(2)), (7, 9));
    assert!(at(2) >= at(1));
    // A dropped LS: its start keeps the pre-removal position, its interior bytes map to 0.
    let ls = "a\u{2028}b";
    let runs = flat_runs(ls, 1);
    assert_eq!(
        (0..=5)
            .map(|at| flat_offset(ls, &runs, at))
            .collect::<Vec<_>>(),
        [0, 1, 0, 0, 1, 2]
    );
    // Nothing dropped needs no table.
    assert_eq!(flat_offset("a\nb", &[], 3), 3);
}

#[test]
fn single_line_rich_paste_maps_marks_across_dropped_breaks() {
    let mut e = TextEdit::new("xy").rich();
    e.set_single_line(true);
    e.set_caret(1);
    e.paste_html("<p><b>a</b></p><p><i>b</i></p>", "a\nb");
    assert_eq!(e.text, "xa by");
    assert_eq!(
        e.marks(),
        &[
            MarkRange::new(1..2, Mark::Bold),
            MarkRange::new(3..4, Mark::Italic)
        ]
    );
    e.undo();
    assert_eq!(e.text, "xy");
    assert!(e.marks().is_empty());

    let mut many = TextEdit::new("").rich();
    many.set_single_line(true);
    let html: String = (0..64).map(|_| "<p><b>w</b></p>").collect();
    many.paste_html(&html, &["w"; 64].join("\n"));
    assert_eq!(many.text, ["w"; 64].join(" "));
    let bold: Vec<_> = (0..64)
        .map(|k| MarkRange::new(2 * k..2 * k + 1, Mark::Bold))
        .collect();
    assert_eq!(many.marks(), bold.as_slice());
}

fn wrapped_abcdef_custom_layout() -> rune_text::CustomTextLayout {
    use rune_text::{
        CaretSide, CaretStop, CustomTextLayout, LineEnd, MeasuredLine, MeasuredText, VisualCluster,
    };
    let line = |start: usize, top: f32, end: LineEnd| {
        let mut clusters = Vec::with_capacity(3);
        let mut carets = vec![CaretStop { byte: start, side: CaretSide::Downstream, x: 0.0 }];
        for k in 0..3 {
            let x0 = (k as f32) * 10.0;
            let x1 = x0 + 10.0;
            clusters.push(VisualCluster { bytes: (start + k)..(start + k + 1), x: x0..x1 });
            let side = if end == LineEnd::SoftWrap && k == 2 {
                CaretSide::Upstream
            } else {
                CaretSide::Downstream
            };
            carets.push(CaretStop { byte: start + k + 1, side, x: x1 });
        }
        MeasuredLine {
            bytes: start..(start + 3),
            end,
            top,
            height: 20.0,
            baseline: top + 16.0,
            advance: 30.0,
            full_advance: 30.0,
            clusters,
            carets,
        }
    };
    CustomTextLayout::new(
        MeasuredText {
            lines: vec![line(0, 0.0, LineEnd::SoftWrap), line(3, 20.0, LineEnd::EndOfText)],
        },
        1.0,
    )
}

#[test]
fn home_end_preserves_soft_wrap_affinity_on_custom_layout() {
    use crate::Affinity::{Downstream, Upstream};

    let custom = wrapped_abcdef_custom_layout();
    let flow = TextFlow::Custom(&custom);
    let some_flow = Some(rune_text_types::EditFlowRef(&flow));
    let shift = Mods { shift: true, ..Mods::default() };
    let cmd = Mods { cmd: true, ..Mods::default() };
    let cmd_shift = Mods { cmd: true, shift: true, ..Mods::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };

    let mut e = TextEdit::new("abcdef").with_line_home_end(true);

    // From (3, Upstream) at end of visual line 0, Home lands at (0, Downstream).
    e.set_caret(3);
    e.affinity = Upstream;
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, 2));
    e.key_in_on(&plain(Key::Home), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, 2));

    // End from (0, Downstream) lands at (3, Upstream) and stays on visual line 0.
    e.key_in_on(&plain(Key::End), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (3, 3, Upstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, 2));

    // From (3, Downstream) at start of visual line 1, Home stays on line 1 and End reaches 6.
    e.set_caret(3);
    assert_eq!(flow.visual_line(e.focus, e.affinity), (1, 2));
    e.key_in_on(&plain(Key::Home), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (3, 3, Downstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (1, 2));
    e.key_in_on(&plain(Key::End), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (6, 6, Downstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (1, 2));

    // Shift+End from byte 1 selects 1..3 with Upstream affinity; subsequent Shift+Home stays on line 0.
    e.set_caret(1);
    e.key_in_on(&key(Key::End, shift), some_flow, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 3, Upstream));
    assert_eq!(e.selected(), "bc");
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, 2));
    e.key_in_on(&key(Key::Home, shift), some_flow, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 0, Downstream));
    assert_eq!(e.selected(), "a");
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, 2));

    // macOS Cmd+Right / Cmd+Left and Ctrl+E / Ctrl+A preserve soft-wrap affinity too.
    e.set_caret(0);
    e.key_in_on(&key(Key::Right, cmd), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (3, 3, Upstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, 2));
    e.key_in_on(&key(Key::Left, cmd), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));

    e.set_caret(1);
    e.key_in_on(&key(Key::Right, cmd_shift), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 3, Upstream));
    e.key_in_on(&key(Key::Left, cmd_shift), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 0, Downstream));

    // Unextended Cmd+Left / Cmd+Right with an active selection preserve move_h selection collapse.
    e.set_selection(1, 4);
    e.key_in_on(&key(Key::Left, cmd), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 1, Downstream));
    e.set_selection(1, 4);
    e.key_in_on(&key(Key::Right, cmd), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (4, 4, Downstream));

    e.set_caret(0);
    e.key_in_on(&key(Key::Text("e".into()), ctrl), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (3, 3, Upstream));
    e.key_in_on(&key(Key::Text("a".into()), ctrl), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));

    // Ctrl+K at a soft-wrap end (Upstream) must not delete the next visual line's first char,
    // while Ctrl+K before an explicit newline still deletes the newline.
    e.set_caret(3);
    e.affinity = Upstream;
    e.key_in_on(&key(Key::Text("k".into()), ctrl), some_flow, KeyPlatform::Mac);
    assert_eq!(e.text, "abcdef");
    assert_eq!((e.anchor, e.focus, e.affinity), (3, 3, Upstream));

    let mut nl = TextEdit::new("abc\ndef");
    nl.set_caret(3);
    nl.key_in_on(&key(Key::Text("k".into()), ctrl), None, KeyPlatform::Mac);
    assert_eq!(nl.text, "abcdef");

    // EditCmd::MoveToEndOfLine / MoveToBeginningOfLine preserve soft-wrap affinity.
    e.set_caret(1);
    e.apply_command(EditCmd::MoveToEndOfLine { extend: true }, some_flow, false, None, 10);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 3, Upstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, 2));
    e.apply_command(EditCmd::MoveToBeginningOfLine { extend: true }, some_flow, false, None, 10);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 0, Downstream));
    e.apply_command(EditCmd::MoveToEndOfLine { extend: false }, some_flow, false, None, 10);
    assert_eq!((e.anchor, e.focus, e.affinity), (3, 3, Upstream));
    e.apply_command(EditCmd::MoveToBeginningOfLine { extend: false }, some_flow, false, None, 10);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));
}

#[test]
fn home_end_preserves_soft_wrap_affinity_on_engine_layout() {
    use crate::Affinity::{Downstream, Upstream};

    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let text = "alpha bravo charlie delta echo foxtrot";
    let layout = ts.layout_rich(text, &[], style, 1.0, Some(90.0));
    let lines: Vec<std::ops::Range<usize>> = layout.lines().map(|l| l.text_range()).collect();
    assert!(lines.len() >= 2, "fixture must wrap into at least 2 visual lines: {lines:?}");

    let total = lines.len();
    let wrap = lines[0].end;
    assert_eq!(lines[0].start, 0);
    assert_eq!(lines[1].start, wrap);
    assert!(wrap > 1, "first visual line must contain at least 2 bytes: {lines:?}");

    let flow = TextFlow::Single(&layout);
    let some_flow = Some(rune_text_types::EditFlowRef(&flow));
    let shift = Mods { shift: true, ..Mods::default() };
    let cmd = Mods { cmd: true, ..Mods::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let mut e = TextEdit::new(text).with_line_home_end(true);

    // End on line 0 lands at (wrap, Upstream) on visual line 0; Home returns to (0, Downstream).
    e.set_caret(0);
    e.key_in_on(&plain(Key::End), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (wrap, wrap, Upstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, total));
    e.key_in_on(&plain(Key::Home), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, total));

    // From (wrap, Downstream) on line 1, Home stays at wrap and End reaches line 1's end.
    let line1_end_aff = if total > 2 { Upstream } else { Downstream };
    e.set_caret(wrap);
    assert_eq!(flow.visual_line(e.focus, e.affinity), (1, total));
    e.key_in_on(&plain(Key::Home), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (wrap, wrap, Downstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (1, total));
    e.key_in_on(&plain(Key::End), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (lines[1].end, lines[1].end, line1_end_aff));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (1, total));

    // Shift+End from byte 1 selects 1..wrap with Upstream affinity; Shift+Home returns to 1..0.
    e.set_caret(1);
    e.key_in_on(&key(Key::End, shift), some_flow, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, wrap, Upstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, total));
    e.key_in_on(&key(Key::Home, shift), some_flow, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus, e.affinity), (1, 0, Downstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, total));

    // Cmd+Right/Cmd+Left, Ctrl+E/Ctrl+A, and EditCmd line-edge commands also preserve affinity on Parley layouts.
    e.set_caret(0);
    e.key_in_on(&key(Key::Right, cmd), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (wrap, wrap, Upstream));
    e.key_in_on(&key(Key::Left, cmd), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));

    e.key_in_on(&key(Key::Text("e".into()), ctrl), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (wrap, wrap, Upstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, total));
    e.key_in_on(&key(Key::Text("a".into()), ctrl), some_flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));
    assert_eq!(flow.visual_line(e.focus, e.affinity), (0, total));

    e.apply_command(EditCmd::MoveToEndOfLine { extend: false }, some_flow, false, None, 10);
    assert_eq!((e.anchor, e.focus, e.affinity), (wrap, wrap, Upstream));
    e.apply_command(EditCmd::MoveToBeginningOfLine { extend: false }, some_flow, false, None, 10);
    assert_eq!((e.anchor, e.focus, e.affinity), (0, 0, Downstream));
}

#[test]
fn paragraph_navigation_platform_semantics_selection_multi_caret_and_secure() {
    let mut ts = TextSystem::default();
    let text = "alpha bravo charlie delta echo foxtrot\nsecond para\nthird";
    let (p1, p2) = (text.find('\n').unwrap(), text.rfind('\n').unwrap());
    let layout = ts.layout_rich(text, &[], TextStyle::new(14.0, 400.0), 1.0, Some(90.0));
    assert!(layout.lines().count() >= 4, "paragraph 0 must soft-wrap");
    let raw_flow = TextFlow::Single(&layout);
    let flow = Some(rune_text_types::EditFlowRef(&raw_flow));
    let (opt, opt_s) = (Mods { alt: true, ..Mods::default() }, Mods { alt: true, shift: true, ..Mods::default() });
    let (ctrl_cmd, ctrl_only) = (Mods { ctrl: true, cmd: true, ..Mods::default() }, Mods { ctrl: true, ..Mods::default() });
    let ctrl_s = Mods { ctrl: true, cmd: true, shift: true, ..Mods::default() };

    let mut e = TextEdit::new(text);
    e.set_caret(3);
    e.key_in_on(&plain(Key::Down), flow, KeyPlatform::Mac);
    assert!(e.focus < p1 && matches!(e.column, Column::Kept(_)));
    for exp in [p1, p2, text.len()] {
        e.key_in_on(&key(Key::Down, opt), flow, KeyPlatform::Mac);
        assert_eq!((e.anchor, e.focus, matches!(e.column, Column::Free)), (exp, exp, true));
    }
    e.set_caret(p2 + 2);
    for exp in [p2 + 1, p1 + 1, 0] { e.key_in_on(&key(Key::Up, opt), flow, KeyPlatform::Mac); assert_eq!(e.focus, exp); }
    e.key_in_on(&key(Key::Down, opt_s), flow, KeyPlatform::Mac);
    assert_eq!((e.anchor, e.focus), (0, p1));

    e.set_caret(3);
    e.key_in_on(&key(Key::Down, opt), flow, KeyPlatform::Linux);
    assert!(e.focus < p1);
    e.set_caret(3);
    for (m, plat, exp) in [(ctrl_cmd, KeyPlatform::Windows, p1 + 1), (ctrl_only, KeyPlatform::Linux, p2 + 1), (ctrl_cmd, KeyPlatform::Linux, text.len())] {
        e.key_in_on(&key(Key::Down, m), flow, plat);
        assert_eq!((e.anchor, e.focus, matches!(e.column, Column::Free)), (exp, exp, true));
    }
    e.key_in_on(&key(Key::Up, ctrl_s), flow, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus), (text.len(), p2 + 1));

    e.set_caret(2); assert!(e.add_caret(p1 + 3));
    e.key_in_on(&key(Key::Up, ctrl_cmd), flow, KeyPlatform::Linux);
    assert_eq!((e.focus, e.secondary_carets().map(|(_, f, _)| f).collect::<Vec<_>>()), (0, vec![p1 + 1]));
    e.key_in_on(&key(Key::Up, ctrl_cmd), flow, KeyPlatform::Linux);
    assert_eq!((e.focus, e.has_extra_carets()), (0, false));
    e.set_caret(2);
    e.key_in_read_only_on(&key(Key::Down, ctrl_cmd), flow, KeyPlatform::Linux);
    assert_eq!((e.focus, e.text.as_str()), (p1 + 1, text));
    let mut sec = TextEdit::new("secret1\nsecret2").secure(); sec.set_single_line(false);
    assert_eq!((sec.paragraph_jump(3, false, true), sec.paragraph_jump(3, true, false)), (0, sec.text.len()));
    sec.key_in_on(&key(Key::Up, opt_s), None, KeyPlatform::Mac); assert_eq!((sec.anchor, sec.focus), (0, sec.text.len()));
    sec.key_in_on(&key(Key::Down, ctrl_cmd), None, KeyPlatform::Linux); assert_eq!((sec.anchor, sec.focus), (sec.text.len(), sec.text.len()));
}

#[test]
fn can_outdent_list_and_shift_tab_at_depth_zero() {
    let shift_tab = key(Key::Tab, Mods { shift: true, ..Mods::default() });
    let mut e = TextEdit::new("plain");
    assert!(!e.can_outdent_list());
    e.key(&plain(Key::Tab), None);
    e.key(&shift_tab, None);
    assert_eq!(e.text.as_str(), "plain");
    let mut code = TextEdit::from_parts("let x = 1;", vec![], vec![Block::Code]).rich();
    assert!(!code.can_outdent_list());
    code.key(&shift_tab, None);
    assert_eq!(code.text.as_str(), "let x = 1;");
    let mut list = TextEdit::from_parts("a\nb", vec![], vec![Block::Bullet(0), Block::Bullet(1)]).rich();
    list.set_caret(1);
    assert!(!list.can_outdent_list());
    list.set_selection(0, 2); // trailing '\n' stays on line 0
    assert!(!list.can_outdent_list());
    let rev = list.content_revision();
    list.key(&shift_tab, None);
    assert_eq!(list.blocks(), &[Block::Bullet(0), Block::Bullet(1)]);
    assert_eq!(list.content_revision(), rev);
    list.set_selection(0, list.text.len());
    assert!(list.can_outdent_list());
    list.key(&shift_tab, None);
    assert_eq!(list.blocks(), &[Block::Bullet(0), Block::Bullet(0)]);
    assert!(!list.can_outdent_list());
    list.undo();
    assert_eq!(list.blocks(), &[Block::Bullet(0), Block::Bullet(1)]);
}
