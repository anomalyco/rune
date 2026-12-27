use std::hash::{Hash, Hasher};

use super::*;
use crate::*;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn key_shift(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods { shift: true, ..Mods::default() } }
}

fn key_word(k: Key) -> KeyEvent {
    let mods = if cfg!(target_os = "macos") {
        Mods { alt: true, ..Mods::default() }
    } else {
        Mods { ctrl: true, ..Mods::default() }
    };
    KeyEvent { key: k, mods }
}

fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[test]
fn identity_map_fast_path_has_no_spans() {
    let e = TextEdit::new("plain text");
    let map = e.display_map();
    assert!(map.is_identity());
    assert!(map.spans().is_empty());
    assert_eq!(map.model_len(), 10);
    assert_eq!(map.display_len(), 10);
    for i in 0..=10 {
        assert_eq!(map.model_to_display(i), i);
        assert_eq!(map.display_to_model(i), i);
        assert_eq!(e.display_index(i), i);
        assert_eq!(e.model_index(i), i);
    }
}

#[test]
fn canonicalize_sorts_merges_and_clamps_utf8_boundaries() {
    // "hé🙂**ok**" => h(0..1), é(1..3), 🙂(3..7), **(7..9), ok(9..11), **(11..13)
    let mut e = TextEdit::new("hé🙂**ok**");
    // Out-of-order, mid-UTF-8, touching, overlapping, inverted, past-end.
    let inverted = Range { start: 6, end: 2 };
    e.set_concealed([11..99, 8..9, 7..8, 5..5, inverted, 2..4]);
    // 2..4 clamps via floor_char_boundary to 1..3 ("é"); 7..8 + 8..9 merge to 7..9; 11..99 clamps to 11..13.
    assert_eq!(e.concealed(), &[1..3, 7..9, 11..13]);
    assert_eq!(e.display().0, "h🙂ok");

    let map = e.display_map();
    assert_eq!(map.display_len(), "h🙂ok".len());
    for d in 0..=map.display_len() {
        let m_end = map.display_to_model(d);
        let m_start = map.display_to_model_start(d);
        assert_eq!(map.model_to_display(m_end), d, "trailing round-trip at d={d}");
        assert_eq!(map.model_to_display(m_start), d, "leading round-trip at d={d}");
        assert_eq!(e.model_index(d), e.text.floor_char_boundary(m_end));
        assert_eq!(e.model_index_start(d), e.text.floor_char_boundary(m_start));
    }
    for m in 0..=e.text.len() {
        assert_eq!(e.display_index(m), map.model_to_display(e.text.floor_char_boundary(m)));
    }
}

#[test]
fn display_map_round_trip_start_middle_end_of_line() {
    let text = "**bold** and ~~strike~~";
    // Conceal all four syntax markers: 0..2, 6..8, 13..15, 21..23.
    let e = TextEdit::new(text).with_concealed([0..2, 6..8, 13..15, 21..23]);
    let (shown, pre) = e.display();
    assert_eq!(shown, "bold and strike");
    assert_eq!(pre, None);

    let map = e.display_map();
    assert_eq!(map.spans().len(), 4);
    // Start of line (d = 0): trailing edge is 2 (before b), leading edge is 0.
    assert_eq!(map.display_to_model(0), 2);
    assert_eq!(map.display_to_model_start(0), 0);
    // After "bold" (d = 4): trailing edge is 8 (after closing **), leading edge is 6.
    assert_eq!(map.display_to_model(4), 8);
    assert_eq!(map.display_to_model_start(4), 6);
    // End of line (d = 15): trailing edge is 23 (after closing ~~), leading edge is 21.
    assert_eq!(map.display_to_model(15), 23);
    assert_eq!(map.display_to_model_start(15), 21);

    for d in 0..=shown.len() {
        assert_eq!(map.model_to_display(map.display_to_model(d)), d);
        assert_eq!(map.model_to_display(map.display_to_model_start(d)), d);
    }
}

#[test]
fn display_map_supports_non_empty_replacement_spans() {
    // Anticipates #1080: model "a\\x00b" (6 bytes) -> display "aNULb" (5 bytes).
    let map = DisplayMap::from_replacements(6, &[(1..5, 3)]);
    assert_eq!(map.model_len(), 6);
    assert_eq!(map.display_len(), 5);
    assert_eq!(map.model_to_display(0), 0);
    assert_eq!(map.model_to_display(1), 1);
    assert_eq!(map.model_to_display(3), 1);
    assert_eq!(map.model_to_display_end(3), 4);
    assert_eq!(map.model_to_display(5), 4);
    assert_eq!(map.model_to_display(6), 5);
    assert_eq!(map.display_to_model(0), 0);
    assert_eq!(map.display_to_model(1), 1);
    assert_eq!(map.display_to_model(2), 5);
    assert_eq!(map.display_to_model_start(2), 1);
    assert_eq!(map.display_to_model(4), 5);
    assert_eq!(map.display_to_model(5), 6);
}

#[test]
fn caret_steps_cleanly_over_concealed_ranges_in_one_step() {
    let mut e = TextEdit::new("a**b**c").with_concealed([1..3, 4..6]);
    assert_eq!(e.display().0, "abc");
    e.set_caret(0);

    // Forward: 3 visible chars => 3 Right steps, never trapped inside concealed bytes.
    let mut fwd = vec![e.focus];
    for _ in 0..4 {
        e.key(&key(Key::Right), None);
        fwd.push(e.focus);
    }
    assert_eq!(fwd, vec![0, 3, 6, 7, 7]);

    // Backward: exact mirror path.
    let mut back = vec![e.focus];
    for _ in 0..4 {
        e.key(&key(Key::Left), None);
        back.push(e.focus);
    }
    assert_eq!(back, vec![7, 6, 3, 0, 0]);
}

#[test]
fn caret_at_leading_and_trailing_concealed_syntax_and_typing() {
    let mut e = TextEdit::new("**bold**").with_concealed([0..2, 6..8]);
    e.set_caret(0);
    // Step across the 4 visible letters of "bold": lands at 8 (after closing **).
    for _ in 0..4 {
        e.key(&key(Key::Right), None);
    }
    assert_eq!(e.focus, 8);
    // Typing at line end lands outside the closing **.
    e.key(&key(Key::Text("!".into())), None);
    assert_eq!(e.text, "**bold**!");
    assert_eq!(e.concealed(), &[0..2, 6..8]);
    assert_eq!(e.display().0, "bold!");

    // Programmatic caret inside concealed range snaps out.
    e.set_caret(1);
    assert!(e.focus == 0 || e.focus == 2);
}

#[test]
fn word_motion_and_home_end_skip_concealed_ranges() {
    let mut e = TextEdit::new("hello **world** today").with_concealed([6..8, 13..15]);
    assert_eq!(e.display().0, "hello world today");
    e.set_caret(0);

    // WordRight skips hidden ** punctuation.
    e.key(&key_word(Key::Right), None);
    let after_first = e.focus;
    assert!(after_first == 5 || after_first == 8, "got {after_first}");
    e.key(&key_word(Key::Right), None);
    assert!(e.focus == 15 || e.focus == 16, "got {}", e.focus);
    // End of line.
    let mut e2 = TextEdit::new("### Heading").with_concealed(std::iter::once(0..4));
    e2.set_line_home_end(true);
    e2.set_caret(11);
    e2.key(&key(Key::Home), None);
    assert_eq!(e2.focus, 4);
    e2.key(&key(Key::Text("My ".into())), None);
    assert_eq!(e2.text, "### My Heading");
}

#[test]
fn backspace_and_delete_at_concealed_boundaries_are_atomic_and_undoable() {
    let mut e = TextEdit::new("a**b**c").with_concealed([1..3, 4..6]);
    // Caret right after first concealed ** (byte 3): Backspace deletes 1..3 whole.
    e.set_caret(3);
    e.key(&key(Key::Backspace), None);
    assert_eq!(e.text, "ab**c");
    assert_eq!(e.focus, 1);
    // Undo restores the deleted **.
    e.undo();
    assert_eq!(e.text, "a**b**c");

    // Caret right before concealed ** (byte 1): Delete deletes 1..3 whole.
    e.set_concealed([1..3, 4..6]);
    e.set_caret(1);
    e.key(&key(Key::Delete), None);
    assert_eq!(e.text, "ab**c");
    assert_eq!(e.focus, 1);
}

#[test]
fn copy_and_shift_selection_preserve_full_model_text() {
    let mut e = TextEdit::new("a**bold**c").with_concealed([1..3, 7..9]);
    e.set_caret(0);
    for _ in 0..6 {
        e.key(&key_shift(Key::Right), None);
    }
    assert_eq!(e.range(), (0, 10));
    assert_eq!(e.selected(), "a**bold**c");
    assert_eq!(e.selected_all(), "a**bold**c");
    let out = e.key(&KeyEvent { key: Key::Command('c'), mods: Mods::default() }, None);
    assert_eq!(out.copy.as_deref(), Some("a**bold**c"));
}

#[test]
fn ime_preedit_shifts_concealed_ranges_and_spans() {
    let mut e = TextEdit::new("**bold** end").with_concealed([0..2, 6..8]);
    e.set_caret(8);
    e.ime(&Ime::Preedit("日本".into(), Some((0, 6)), Vec::new()));
    let (shown, pre) = e.display();
    assert_eq!(shown, "bold日本 end");
    assert_eq!(pre, Some((4, 10)));
    assert_eq!(e.display_preedit_start(), 4);
    // Span covering model 0..12 ("**bold** end") splits around preedit 4..10.
    assert_eq!(e.map_range_to_display(0, 12), vec![(0, 4), (10, 14)]);
    // Span covering only concealed 0..2 vanishes.
    assert_eq!(e.map_range_to_display(0, 2), Vec::<(u32, u32)>::new());
}

#[test]
fn folded_lines_omit_hidden_newlines_and_keep_visible_blocks() {
    let src = "fn f() {\n    body\n}\ntail";
    let fold_start = "fn f() {\n".len();
    let fold_end = "fn f() {\n    body\n}\n".len();
    let mut e = TextEdit::from_parts(
        src,
        vec![],
        vec![Block::Heading(1), Block::Code, Block::Code, Block::Paragraph],
    )
    .with_concealed(std::iter::once(fold_start..fold_end));
    assert_eq!(e.display().0, "fn f() {\ntail");

    let (_, _, _, blocks) = e.rich_display_specs(rune_core::tok::TextStyle::new(14.0, 400.0), RichStyle::default());
    assert_eq!(blocks, vec![Block::Heading(1), Block::Paragraph]);

    // Click / jump to start of "tail" (display offset 9) -> model offset 20, edit "tail", undo, reveal.
    let tail_start = e.model_index("fn f() {\n".len());
    assert_eq!(tail_start, fold_end);
    e.set_caret(tail_start);
    e.key(&key(Key::Text("!".into())), None);
    assert_eq!(e.text, "fn f() {\n    body\n}\n!tail");
    assert_eq!(e.display().0, "fn f() {\n!tail");
    e.undo();
    e.clear_concealed();
    assert_eq!(e.text, src);
    assert_eq!(e.display().0, src);
}

#[test]
fn secure_field_clears_concealed_and_hash_tracks_concealed_changes() {
    let mut e = TextEdit::new("**hi**");
    let h0 = hash_of(&e);
    e.set_concealed([0..2, 4..6]);
    let h1 = hash_of(&e);
    assert_ne!(h0, h1, "changing concealed ranges must invalidate TextEdit hash");
    e.set_secure(true);
    assert!(e.concealed().is_empty());
    e.set_concealed(std::iter::once(0..2));
    assert!(e.concealed().is_empty());
}

#[test]
fn replacement_canonicalize_keeps_touching_and_drops_overlapping() {
    // "\x0d\x0a" => 0..4 ("\x0d") and 4..8 ("\x0a")
    let mut e = TextEdit::new(r"\x0d\x0a");
    let six = 6usize;
    let two = 2usize;
    let five = 5usize;
    e.set_replacements([
        (4..8, "LF"),
        (0..4, "CR"),
        (2..6, "OVERLAP"),
        (five..five, "EMPTY"),
        (six..two, "INVERTED"),
    ]);
    assert_eq!(
        e.replacements(),
        &[(0..4, "CR".to_owned()), (4..8, "LF".to_owned())]
    );
    assert_eq!(e.display().0, "CRLF");
    let map = e.display_map();
    assert_eq!(map.spans().len(), 2);
    assert!(map.spans()[0].is_replacement());
    assert!(map.spans()[1].is_replacement());
    assert_eq!(map.spans()[0], DisplaySpan { model: 0..4, display: 0..2 });
    assert_eq!(map.spans()[1], DisplaySpan { model: 4..8, display: 2..4 });
    assert_eq!(map.display_len(), 4);
    assert_eq!(map.replacement_at_display(0), Some(0..4));
    assert_eq!(map.replacement_at_display(1), Some(0..4));
    assert_eq!(map.replacement_at_display(2), Some(4..8));
    assert_eq!(map.replacement_at_display(3), Some(4..8));
    assert_eq!(map.replacement_at_display(4), None);
}

#[test]
fn replacement_map_range_styles_replacement_text_and_nearest_snaps_to_edges() {
    let e = TextEdit::new(r"a\x00b").with_replacements([(1..5, "NUL")]);
    assert_eq!(e.display().0, "aNULb");
    let map = e.display_map();
    assert_eq!(map.display_len(), 5);

    // Styling the replaced model range 1..5 maps to "NUL" (1..4).
    assert_eq!(map.map_range(1, 5), vec![(1, 4)]);
    // Styling the whole string maps continuously to 0..5.
    assert_eq!(map.map_range(0, 6), vec![(0, 5)]);
    // Partial overlap snaps to cover the full replacement.
    assert_eq!(map.map_range(2, 4), vec![(1, 4)]);
    // Adjacent literal ranges stay exact.
    assert_eq!(map.map_range(0, 1), vec![(0, 1)]);
    assert_eq!(map.map_range(5, 6), vec![(4, 5)]);

    // Nearest edge mapping inside "NUL" (display 1..4):
    // d=1 -> 1 (start), d=2 -> nearer to 1 -> 1, d=3 -> nearer to 4 -> 5, d=4 -> 5.
    assert_eq!(e.model_index_nearest(1), 1);
    assert_eq!(e.model_index_nearest(2), 1);
    assert_eq!(e.model_index_nearest(3), 5);
    assert_eq!(e.model_index_nearest(4), 5);
    assert_eq!(e.model_index_nearest(5), 6);

    // Directional stepping inside "NUL":
    assert_eq!(map.display_to_model_stepping(2, true), 5);
    assert_eq!(map.display_to_model_stepping(3, false), 1);
}

#[test]
fn replacement_caret_stepping_is_atomic_for_single_and_touching_replacements() {
    // Single replacement with multi-byte UTF-8 glyph ("→").
    let mut e = TextEdit::new(r"a\x00b").with_replacements([(1..5, "→")]);
    assert_eq!(e.display().0, "a→b");
    e.set_caret(0);
    let mut forward = vec![e.focus];
    for _ in 0..4 {
        e.key(&key(Key::Right), None);
        forward.push(e.focus);
    }
    assert_eq!(forward, vec![0, 1, 5, 6, 6]);

    let mut backward = vec![e.focus];
    for _ in 0..4 {
        e.key(&key(Key::Left), None);
        backward.push(e.focus);
    }
    assert_eq!(backward, vec![6, 5, 1, 0, 0]);

    // Touching replacements: 0..4 -> "CR", 4..8 -> "LF".
    let mut crlf = TextEdit::new(r"\x0d\x0a").with_replacements([(0..4, "CR"), (4..8, "LF")]);
    crlf.set_caret(0);
    crlf.key(&key(Key::Right), None);
    assert_eq!(crlf.focus, 4, "Right from 0 crosses CR atomically to 4");
    crlf.key(&key(Key::Right), None);
    assert_eq!(crlf.focus, 8, "Right from 4 crosses LF atomically to 8");
    crlf.key(&key(Key::Left), None);
    assert_eq!(crlf.focus, 4, "Left from 8 crosses LF atomically to 4");
    crlf.key(&key(Key::Left), None);
    assert_eq!(crlf.focus, 0, "Left from 4 crosses CR atomically to 0");

    // Programmatic caret inside replacement snaps to nearest outer edge.
    crlf.set_caret(1);
    assert_eq!(crlf.focus, 0);
    crlf.set_caret(3);
    assert_eq!(crlf.focus, 4);
}

#[test]
fn replacement_backspace_delete_typing_and_copy_preserve_model_bytes() {
    let mut e = TextEdit::new(r"a\x00b").with_replacements([(1..5, "NUL")]);

    // Shift+Right across the replacement selects model 1..5 ("\x00") and copies model bytes.
    e.set_caret(1);
    e.key(&key_shift(Key::Right), None);
    assert_eq!(e.range(), (1, 5));
    assert_eq!(e.display_selection_range(1, 5), (1, 4));
    let out = e.key(&key(Key::Command('c')), None);
    assert_eq!(out.copy.as_deref(), Some(r"\x00"));

    // Typing after replacement preserves it; typing before shifts it right.
    e.set_caret(5);
    e.key(&key(Key::Text("!".into())), None);
    assert_eq!(e.text, r"a\x00!b");
    assert_eq!(e.replacements(), &[(1..5, "NUL".to_owned())]);
    assert_eq!(e.display().0, "aNUL!b");

    e.set_caret(1);
    e.key(&key(Key::Text("z".into())), None);
    assert_eq!(e.text, r"az\x00!b");
    assert_eq!(e.replacements(), &[(2..6, "NUL".to_owned())]);
    assert_eq!(e.display().0, "azNUL!b");

    // Backspace immediately after replacement deletes all 4 model bytes atomically, undoable.
    e.set_caret(6);
    e.key(&key(Key::Backspace), None);
    assert_eq!(e.text, "az!b");
    assert!(e.replacements().is_empty());
    e.undo();
    assert_eq!(e.text, r"az\x00!b");

    // Delete immediately before replacement deletes all 4 model bytes atomically.
    e.set_replacements([(2..6, "NUL")]);
    e.set_caret(2);
    e.key(&key(Key::Delete), None);
    assert_eq!(e.text, "az!b");
}

#[test]
fn concealed_and_replacement_ranges_compose_cleanly() {
    // Concealed markdown markers around a replaced escape token: "**\x00**" -> "NUL".
    let mut e = TextEdit::new(r"**\x00**")
        .with_concealed([0..2, 6..8])
        .with_replacements([(2..6, "NUL")]);
    assert_eq!(e.display().0, "NUL");
    let map = e.display_map();
    assert_eq!(map.display_len(), 3);
    assert_eq!(e.display_index(0), 0);
    assert_eq!(e.display_index(2), 0);
    assert_eq!(e.display_index(6), 3);
    assert_eq!(e.display_index(8), 3);

    // Caret steps over "NUL" in one Right step and back in one Left step.
    e.set_caret(2);
    e.key(&key(Key::Right), None);
    assert_eq!(e.focus, 8);
    e.key(&key(Key::Left), None);
    assert_eq!(e.focus, 2);

    // Copy all copies original model text including concealed markers and raw escape.
    e.set_selection(0, 8);
    let out = e.key(&key(Key::Command('c')), None);
    assert_eq!(out.copy.as_deref(), Some(r"**\x00**"));

    // Overlap precedence: concealing a folded block hides any replacement inside it.
    let folded = TextEdit::new("line0\n\\x00\nline2")
        .with_concealed(std::iter::once(6..11))
        .with_replacements([(6..10, "NUL")]);
    assert_eq!(folded.display().0, "line0\nline2");
    assert_eq!(folded.display_map().display_len(), folded.display().0.len());
}

#[test]
fn replacement_ime_preedit_and_word_motion_and_hash_and_byte_order() {
    let mut e = TextEdit::new(r"hi \x00 ok").with_replacements([(3..7, "[img]")]);
    assert_eq!(e.display().0, "hi [img] ok");
    e.set_caret(0);
    let mut word_stops = vec![e.focus];
    for _ in 0..5 {
        e.key(&key_word(Key::Right), None);
        if *word_stops.last().unwrap() != e.focus {
            word_stops.push(e.focus);
        }
    }
    assert!(word_stops.contains(&7) || word_stops.contains(&3), "word motion stops at replacement boundaries: {word_stops:?}");
    assert_eq!(*word_stops.last().unwrap(), e.text.len());

    // Active IME preedit before replacement keeps display().0.len() == display_map().display_len().
    e.set_caret(0);
    e.ime(&Ime::Preedit("日本語".into(), Some((0, 9)), Vec::new()));
    let (disp, pre) = e.display();
    assert_eq!(disp, "日本語hi [img] ok");
    assert_eq!(pre, Some((0, 9)));
    assert_eq!(e.display_map().display_len(), disp.len());
    // Replacement span shifted by 9 bytes of preedit.
    assert_eq!(e.map_range_to_display(3, 7), vec![(12, 17)]);

    // Hash invalidates on replacements and byte_order, and secure clears replacements.
    let plain = TextEdit::new(r"a\x00b");
    let h_plain = hash_of(&plain);
    let with_rep = plain.clone().with_replacements([(1..5, "NUL")]);
    let h_rep = hash_of(&with_rep);
    assert_ne!(h_plain, h_rep);
    let with_bo = plain.clone().byte_order(true);
    assert!(with_bo.is_byte_order());
    assert_ne!(h_plain, hash_of(&with_bo));
    let mut sec = with_rep;
    sec.set_secure(true);
    assert!(sec.replacements().is_empty());
    sec.set_replacements([(1..5, "NUL")]);
    assert!(sec.replacements().is_empty());
}

#[test]
fn undo_and_redo_rebase_untouched_replacement_after_insertion_before() {
    let mut edit = TextEdit::new("abcdef").with_replacements([(2..4, "XX")]);
    assert_eq!(edit.display().0, "abXXef");
    edit.set_caret(0);
    edit.insert("z");
    assert_eq!(edit.text, "zabcdef");
    assert_eq!(edit.display().0, "zabXXef");
    assert_eq!(edit.replacements(), &[(3..5, "XX".to_owned())]);

    edit.undo();
    assert_eq!(edit.text, "abcdef");
    assert_eq!(edit.display().0, "abXXef");
    assert_eq!(edit.replacements(), &[(2..4, "XX".to_owned())]);

    edit.redo();
    assert_eq!(edit.text, "zabcdef");
    assert_eq!(edit.display().0, "zabXXef");
    assert_eq!(edit.replacements(), &[(3..5, "XX".to_owned())]);

    // Coalesced typing before replacement undoes and redoes as one step.
    edit.undo();
    edit.set_caret(0);
    edit.key(&key(Key::Text("1".into())), None);
    edit.key(&key(Key::Text("2".into())), None);
    assert_eq!(edit.text, "12abcdef");
    assert_eq!(edit.replacements(), &[(4..6, "XX".to_owned())]);
    edit.undo();
    assert_eq!(edit.text, "abcdef");
    assert_eq!(edit.display().0, "abXXef");
    assert_eq!(edit.replacements(), &[(2..4, "XX".to_owned())]);
    edit.redo();
    assert_eq!(edit.text, "12abcdef");
    assert_eq!(edit.display().0, "12abXXef");
    assert_eq!(edit.replacements(), &[(4..6, "XX".to_owned())]);
}

#[test]
fn undo_and_redo_rebase_adjacent_touching_and_overlapping_replacements() {
    // Adjacent before (caret == start), adjacent after (caret == end), and deletion before.
    let mut e = TextEdit::new("abcdef").with_replacements([(2..4, "XX")]);
    e.set_caret(2);
    e.insert("z");
    assert_eq!(e.text, "abzcdef");
    assert_eq!(e.replacements(), &[(3..5, "XX".to_owned())]);
    e.undo();
    assert_eq!(e.text, "abcdef");
    assert_eq!(e.replacements(), &[(2..4, "XX".to_owned())]);
    assert_eq!(e.display().0, "abXXef");
    e.redo();
    assert_eq!(e.text, "abzcdef");
    assert_eq!(e.replacements(), &[(3..5, "XX".to_owned())]);

    // Insertion immediately after replacement leaves it untouched across undo/redo.
    e.undo();
    e.set_caret(4);
    e.insert("!");
    assert_eq!(e.text, "abcd!ef");
    assert_eq!(e.replacements(), &[(2..4, "XX".to_owned())]);
    e.undo();
    assert_eq!(e.text, "abcdef");
    assert_eq!(e.replacements(), &[(2..4, "XX".to_owned())]);
    e.redo();
    assert_eq!(e.text, "abcd!ef");
    assert_eq!(e.replacements(), &[(2..4, "XX".to_owned())]);

    // Deletion before replacement shifts left, then undo restores it right.
    e.undo();
    e.set_selection(0, 2);
    e.key(&key(Key::Backspace), None);
    assert_eq!(e.text, "cdef");
    assert_eq!(e.replacements(), &[(0..2, "XX".to_owned())]);
    e.undo();
    assert_eq!(e.text, "abcdef");
    assert_eq!(e.replacements(), &[(2..4, "XX".to_owned())]);
    assert_eq!(e.display().0, "abXXef");

    // Touching replacements: insertion between them shifts only the second.
    let mut t = TextEdit::new("abCDEFg").with_replacements([(2..4, "CR"), (4..6, "LF")]);
    t.set_caret(4);
    t.insert("_");
    assert_eq!(t.display().0, "abCR_LFg");
    assert_eq!(t.replacements(), &[(2..4, "CR".to_owned()), (5..7, "LF".to_owned())]);
    t.undo();
    assert_eq!(t.display().0, "abCRLFg");
    assert_eq!(t.replacements(), &[(2..4, "CR".to_owned()), (4..6, "LF".to_owned())]);
    t.redo();
    assert_eq!(t.display().0, "abCR_LFg");
    assert_eq!(t.replacements(), &[(2..4, "CR".to_owned()), (5..7, "LF".to_owned())]);

    // A replacement added over newly inserted bytes drops when that insertion is undone.
    let mut ov = TextEdit::new("abef");
    ov.set_caret(2);
    ov.insert("cd");
    ov.set_replacements([(2..4, "XX")]);
    assert_eq!(ov.display().0, "abXXef");
    ov.undo();
    assert_eq!(ov.text, "abef");
    assert!(ov.replacements().is_empty());
    assert_eq!(ov.display().0, "abef");
}

#[test]
fn undo_and_redo_rebase_concealed_utf8_and_secondary_carets() {
    // Concealed ranges shift back on undo and forward on redo, including multi-byte UTF-8.
    let mut e = TextEdit::new("hé**ok**🙂").with_concealed([3..5, 7..9]);
    assert_eq!(e.display().0, "héok🙂");
    e.set_caret(0);
    e.insert("日本");
    assert_eq!(e.concealed(), &[9..11, 13..15]);
    assert_eq!(e.display().0, "日本héok🙂");
    e.undo();
    assert_eq!(e.text, "hé**ok**🙂");
    assert_eq!(e.concealed(), &[3..5, 7..9]);
    assert_eq!(e.display().0, "héok🙂");
    e.redo();
    assert_eq!(e.concealed(), &[9..11, 13..15]);
    assert_eq!(e.display().0, "日本héok🙂");

    // Deleting the visible byte between two concealed ranges merges them; undo splits them back.
    let mut split = TextEdit::new("a**b**c").with_concealed([1..3, 4..6]);
    split.set_selection(3, 4);
    split.key(&key(Key::Backspace), None);
    assert_eq!(split.text, "a****c");
    assert_eq!(split.concealed(), std::slice::from_ref(&(1..5)));
    assert_eq!(split.display().0, "ac");
    split.undo();
    assert_eq!(split.text, "a**b**c");
    assert_eq!(split.concealed(), &[1..3, 4..6]);
    assert_eq!(split.display().0, "abc");

    // Secondary caret at the trailing edge of a replacement is not snapped inside on undo.
    let mut mc = TextEdit::new("abcdef").with_replacements([(2..4, "XX")]);
    mc.set_caret(0);
    mc.add_caret(4);
    mc.insert("z");
    assert_eq!(mc.text, "zabcdzef");
    assert_eq!(mc.replacements(), &[(3..5, "XX".to_owned())]);
    mc.undo();
    assert_eq!(mc.text, "abcdef");
    assert_eq!(mc.replacements(), &[(2..4, "XX".to_owned())]);
    assert_eq!(mc.carets(), vec![Caret::caret(0), Caret::caret(4)]);
    mc.redo();
    assert_eq!(mc.text, "zabcdzef");
    assert_eq!(mc.replacements(), &[(3..5, "XX".to_owned())]);
}

#[test]
fn undo_and_redo_rebase_across_undo_group_newline_and_multi_caret() {
    // undo_group inserting the same leading char as the replacement (`c` before `cd`) must not
    // let whole-text diff shift the edit range into the replacement.
    let mut g1 = TextEdit::new("abcdef").with_replacements([(2..4, "XX")]);
    g1.undo_group(|e| {
        e.set_caret(2);
        e.insert("c");
    });
    assert_eq!(g1.text, "abccdef");
    assert_eq!(g1.replacements(), &[(3..5, "XX".to_owned())]);
    g1.undo();
    assert_eq!(g1.text, "abcdef");
    assert_eq!(g1.replacements(), &[(2..4, "XX".to_owned())]);
    assert_eq!(g1.display().0, "abXXef");
    g1.redo();
    assert_eq!(g1.text, "abccdef");
    assert_eq!(g1.replacements(), &[(3..5, "XX".to_owned())]);
    assert_eq!(g1.display().0, "abcXXef");

    // undo_group editing both before and after a replacement preserves it across undo/redo.
    let mut g2 = TextEdit::new("abcdef").with_replacements([(2..4, "XX")]);
    g2.undo_group(|e| {
        e.set_caret(0);
        e.insert("1");
        e.set_caret(7);
        e.insert("2");
    });
    assert_eq!(g2.text, "1abcdef2");
    assert_eq!(g2.replacements(), &[(3..5, "XX".to_owned())]);
    g2.undo();
    assert_eq!(g2.text, "abcdef");
    assert_eq!(g2.replacements(), &[(2..4, "XX".to_owned())]);
    g2.redo();
    assert_eq!(g2.text, "1abcdef2");
    assert_eq!(g2.replacements(), &[(3..5, "XX".to_owned())]);

    // Return before a concealed range starting with `\n` preserves the leading `\n` on undo.
    let mut nl = TextEdit::new("a\nb\nc").with_concealed(std::iter::once(1..4));
    nl.set_caret(1);
    nl.key(&key_shift(Key::Enter), None);
    assert_eq!(nl.text, "a\n\nb\nc");
    assert_eq!(nl.concealed(), std::slice::from_ref(&(2..5)));
    nl.undo();
    assert_eq!(nl.text, "a\nb\nc");
    assert_eq!(nl.concealed(), std::slice::from_ref(&(1..4)));
    nl.redo();
    assert_eq!(nl.text, "a\n\nb\nc");
    assert_eq!(nl.concealed(), std::slice::from_ref(&(2..5)));

    // Coalesced multi-caret typing straddling a replacement preserves it across undo/redo.
    let mut m = TextEdit::new("a_cd_b").with_replacements([(2..4, "XX")]);
    m.set_caret(0);
    m.add_caret(6);
    m.key(&key(Key::Text("1".into())), None);
    m.key(&key(Key::Text("2".into())), None);
    assert_eq!(m.text, "12a_cd_b12");
    assert_eq!(m.replacements(), &[(4..6, "XX".to_owned())]);
    m.undo();
    assert_eq!(m.text, "a_cd_b");
    assert_eq!(m.replacements(), &[(2..4, "XX".to_owned())]);
    m.redo();
    assert_eq!(m.text, "12a_cd_b12");
    assert_eq!(m.replacements(), &[(4..6, "XX".to_owned())]);
}

#[test]
fn active_transforms_two_pointer_merge_matches_reference_exhaustively() {
    fn reference<'a>(
        concealed: &[Range<usize>],
        replacements: &'a [(Range<usize>, String)],
    ) -> Vec<(Range<usize>, &'a str)> {
        let mut raw: Vec<(Range<usize>, &str)> =
            Vec::with_capacity(concealed.len() + replacements.len());
        for r in concealed {
            raw.push((r.clone(), ""));
        }
        for (r, rep) in replacements {
            let overlaps = concealed.iter().any(|c| c.start < r.end && r.start < c.end);
            if !overlaps {
                raw.push((r.clone(), rep.as_str()));
            }
        }
        raw.sort_unstable_by_key(|(r, _)| (r.start, r.end));
        let mut merged: Vec<(Range<usize>, &str)> = Vec::with_capacity(raw.len());
        for (r, s) in raw {
            if s.is_empty()
                && let Some((prev, prev_s)) = merged.last_mut()
                && prev_s.is_empty()
                && r.start <= prev.end
            {
                prev.end = prev.end.max(r.end);
            } else {
                merged.push((r, s));
            }
        }
        merged
    }

    let text = "0123456789abcdef";
    let concealed_cases: &[&[Range<usize>]] = &[
        &[],
        &[2..5],
        &[0..2, 6..9, 12..15],
        &[1..3, 5..7, 9..11, 13..15],
    ];
    let replacement_cases: &[&[(Range<usize>, &str)]] = &[
        &[],
        &[(0..2, "A"), (2..4, "B"), (4..6, "")],
        &[(1..8, "SPAN"), (8..10, "OK"), (10..12, "NEXT")],
        &[(2..4, ""), (5..7, "X"), (7..9, ""), (11..13, "Y"), (15..16, "Z")],
        &[(0..1, "L"), (3..6, "MID"), (6..12, "WIDE"), (12..16, "TAIL")],
    ];

    for c_case in concealed_cases {
        for r_case in replacement_cases {
            for extra_r in [None, Some((4..11, "CROSS")), Some((2..5, ""))] {
                let mut reps: Vec<(Range<usize>, &str)> = r_case.to_vec();
                if let Some(er) = extra_r {
                    reps.push(er);
                }
                let e = TextEdit::new(text)
                    .with_concealed(c_case.iter().cloned())
                    .with_replacements(reps);
                let expected = reference(e.concealed(), e.replacements());
                assert_eq!(e.active_transforms(), expected);
            }
        }
    }
}

#[test]
fn sync_invariants_skips_realloc_when_transforms_are_already_canonical() {
    let mut e = TextEdit::new("héllo world!").rich();
    e.set_concealed([0..3, 7..12]);
    e.set_replacements([(3..6, "LL")]);
    let c_ptr = e.concealed().as_ptr();
    let r_ptr = e.replacements().as_ptr();

    // Repeated sync_invariants and canonical edits preserve existing allocations.
    e.sync_invariants();
    assert_eq!(e.concealed().as_ptr(), c_ptr);
    assert_eq!(e.replacements().as_ptr(), r_ptr);

    // Deleting the gap `3..7` makes concealed `0..3` and `7..12` touch (`0..3` and `3..8`),
    // so canonicalization must merge them into `0..8` and drop the overlapped replacement.
    e.set_selection(3, 7);
    e.insert("");
    assert_eq!(e.concealed(), &[0..8]);
    assert!(e.replacements().is_empty());

    // Direct text replacement that leaves a transform out-of-bounds or mid-codepoint is clamped.
    let mut dirty = TextEdit::new("abcdef").with_concealed([1..5]).with_replacements([(5..6, "X")]);
    dirty.text = "é!".into(); // 'é' is 0..2, '!' is 2..3
    dirty.sync_invariants();
    assert_eq!(dirty.concealed(), &[0..3]);
    assert!(dirty.replacements().is_empty());
}

#[test]
fn rich_specs_pills_and_soft_breaks_map_multiline_transforms_linearly() {
    let mut e = TextEdit::new("h1\nhidden1\nhidden2\ncode line\npill @maya end\ntail").rich();
    // Set heading on line 0, code on line 3, and soft break before line 5 ("tail").
    e.set_caret(0);
    e.set_block(crate::Block::Heading(1));
    let code_byte = e.text.find("code line").unwrap();
    e.set_caret(code_byte);
    e.set_block(crate::Block::Code);
    let maya_byte = e.text.find("@maya").unwrap();
    e.set_selection(maya_byte, maya_byte + 5);
    e.replace_with_pill(maya_byte..maya_byte + 5, "u:maya", "@maya");
    let tail_byte = e.text.find("tail").unwrap();
    e.set_caret(tail_byte - 1);
    // Conceal lines 1..=2 ("hidden1\nhidden2\n") and replace "end" with a two-line badge "E1\nE2".
    let hide_start = e.text.find("hidden1").unwrap();
    let hide_end = e.text.find("code line").unwrap();
    let end_start = e.text.find("end").unwrap();
    e.set_concealed([hide_start..hide_end]);
    e.set_replacements([(end_start..end_start + 3, "E1\nE2")]);
    e.set_soft_breaks(vec![2, 5]);

    let base = rune_core::tok::TextStyle::new(14.0, 400.0);
    let (spans, _, _, blocks) = e.rich_display_specs(base, crate::RichStyle::default());
    // Display lines:
    // 0: "h1" (model line 0 -> Heading(1))
    // 1: "code line" (model line 3 -> Code)
    // 2: "pill @maya E1" (model line 4 -> Paragraph)
    // 3: "E2" (inside replacement at end of model line 4 -> Paragraph)
    // 4: "tail" (model line 5 -> Paragraph)
    assert_eq!(
        blocks,
        vec![
            crate::Block::Heading(1),
            crate::Block::Code,
            crate::Block::Paragraph,
            crate::Block::Paragraph,
            crate::Block::Paragraph,
        ]
    );
    assert!(spans.iter().any(|s| s.mono && s.start == 3 && s.end == 12));

    let pills = e.display_pills();
    let (disp, _) = e.display();
    assert_eq!(pills.len(), 1);
    assert_eq!(&disp[pills[0].0 as usize..pills[0].1 as usize], "@maya");
    assert_eq!(pills[0].2, "u:maya");

    // Model line 2 was concealed; model line 5 ("tail") lands on display line 4.
    assert_eq!(e.display_soft_breaks(), vec![4]);
}

#[test]
fn plain_display_map_is_cached_and_rebuilt_after_a_transform_or_text_change() {
    let mut e = TextEdit::new("one two");
    // No transform: the map is the identity over the text there is now, and a longer text is
    // still the identity over its new length.
    assert!(e.display_map_plain().is_identity());
    e.insert("!");
    assert_eq!(e.display_map_plain().model_len(), 8);

    // A pill allocates its map once; the next query in the same frame reads the same one.
    e.set_replacements([(0..3, "1")]);
    assert_eq!(e.display_map_plain().display_len(), 6);
    assert!(matches!(e.display_map_plain(), std::borrow::Cow::Borrowed(_)));
    assert!(std::ptr::eq(&*e.display_map_plain(), &*e.display_map_plain()));

    // Concealing more drops the cached map, so the next query sees both transforms.
    e.set_concealed([(4..7)]);
    assert_eq!(e.display_map_plain().display_len(), 3);

    // Typing shifts both transforms, and the map follows the text it now describes: the pill,
    // the space at model 3, the concealed bytes (which draw nothing) and the typed "XY".
    e.insert("XY");
    assert_eq!(e.display_map_plain().display_len(), 5);
    assert_eq!(e.transform_model_to_display(3), 1);
    assert_eq!(e.transform_model_to_display(4), 2, "the concealed span starts after the space");
    assert_eq!(e.transform_model_to_display(7), 2);
}

#[test]
fn a_direct_text_assignment_invalidates_a_warm_plain_map() {
    let mut e = TextEdit::new("one two");
    e.set_replacements([(0..3, "1")]);
    assert_eq!(e.display_map_plain().model_len(), 7);
    assert_eq!(e.display_map_plain().display_len(), 5);

    // Growing `text` behind the cache's back: the next query answers for the new text instead
    // of clamping to the length it last saw.
    e.text.push_str(" more");
    assert_eq!(e.display_map_plain().model_len(), 12);
    assert_eq!(e.display_map_plain().display_len(), 10);
    assert_eq!(e.transform_model_to_display(12), 10);

    // Shrinking it while the transform still fits must not hand back a model offset past the
    // end of the text.
    e.text.truncate(5);
    assert_eq!(e.display_map_plain().model_len(), 5);
    assert!(e.model_index_start(4) <= e.text.len());

    // `sync_invariants` drops the stale cache, so the map it keeps describes the text there is.
    e.sync_invariants();
    assert_eq!(e.display_map_plain().model_len(), 5);
    assert_eq!(e.display_map_plain().display_len(), 3);
    assert!(matches!(e.display_map_plain(), std::borrow::Cow::Borrowed(_)));

    // A warm cache clones as a refcount bump, so a per-frame `text_input` clone shares its map.
    let mut frame = e.clone();
    frame.sync_invariants();
    assert!(std::ptr::eq(&*frame.display_map_plain(), &*e.display_map_plain()));
}

#[test]
fn display_map_cow_borrows_plain_and_preedit_caches() {
    let mut e = TextEdit::new("one two");
    e.set_replacements([(0..3, "1")]);
    assert_eq!(e.display_map_plain().display_len(), 5);

    // No composition: the shared map is the cached one, not a fresh build.
    let borrowed = e.display_map_cow();
    assert!(matches!(&borrowed, std::borrow::Cow::Borrowed(_)));
    assert!(std::ptr::eq(&*borrowed, &*e.display_map_plain()));

    // A composition caches its own preedit-adjusted map and borrows it on repeated reads.
    e.ime(&Ime::Preedit("か".into(), None, Vec::new()));
    let spliced = e.display_map_cow();
    assert!(matches!(&spliced, std::borrow::Cow::Borrowed(_)) && std::ptr::eq(&*spliced, &*e.display_map_cow()));
    assert!(!std::ptr::eq(&*spliced, &*e.display_map_plain()) && spliced.display_len() > e.display_map_plain().display_len());

    // Which goes back to the cached map once the composition ends.
    e.ime(&Ime::Commit("か".into()));
    assert!(matches!(e.display_map_cow(), std::borrow::Cow::Borrowed(_)));

    // A plain field never warms the cache with an identity map.
    let plain = TextEdit::new("plain");
    assert!(plain.display_map_plain().is_identity());
    assert!(matches!(plain.display_map_plain(), std::borrow::Cow::Owned(_)));
}

#[test]
fn concealed_offsets_map_through_the_display_map_like_pills_do() {
    let mut e = TextEdit::new("one two three");
    e.set_concealed([(0..4)]);
    assert_eq!(e.transform_model_to_display(0), 0);
    assert_eq!(e.transform_model_to_display(4), 0);
    assert_eq!(e.transform_model_to_display(5), 1);
    assert_eq!(e.transform_model_to_display(13), 9);
    assert_eq!(e.transform_display_to_model(0), 4);
    assert_eq!(e.model_index_start(0), 0);
    assert_eq!(e.model_index_start(1), 5);
}

#[test]
fn a_warm_display_map_does_not_change_equality() {
    let cold = TextEdit::new("one two").with_replacements([(0..3, "1")]);
    let warm = cold.clone();
    let _ = warm.display_map_plain();
    assert!(!warm.display_map_plain().is_identity(), "the pill's map is warm");
    assert_eq!(cold, warm, "the cached map is derived state, not part of the field's value");
}

#[test]
fn sorted_concealed_and_preedit_fast_paths_match_unsorted() {
    let text = "a**b**".repeat(32);
    let sorted: Vec<Range<usize>> = (0..32)
        .flat_map(|i| [i * 6 + 1..i * 6 + 3, i * 6 + 4..i * 6 + 6])
        .collect();
    let mut reversed = sorted.clone();
    reversed.reverse();
    assert_eq!(canonicalize_concealed(&text, sorted.iter().cloned()), sorted);
    assert_eq!(canonicalize_concealed(&text, reversed.iter().cloned()), sorted);

    // Already sorted by `(start, end)` but touching/overlapping still merges.
    assert_eq!(canonicalize_concealed("abcdef", [0..2, 2..3, 2..5]), vec![0..5]);

    // Preedit inserted in the middle of >20 already-sorted replacements matches unsorted build.
    let pairs_sorted: Vec<(Range<usize>, usize)> = sorted.iter().cloned().map(|r| (r, 0)).collect();
    let pairs_rev: Vec<(Range<usize>, usize)> = reversed.iter().cloned().map(|r| (r, 0)).collect();
    let preedit = Some((60..60, 4));
    assert_eq!(
        DisplayMap::from_replacements_with_preedit(text.len(), &pairs_sorted, preedit.clone()),
        DisplayMap::from_replacements_with_preedit(text.len(), &pairs_rev, preedit),
    );
}
