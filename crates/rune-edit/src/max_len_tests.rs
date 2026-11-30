//! `TextEdit::set_max_len` (`El::max_len`): the field keeps its limit whatever brings text in.
use crate::{Ime, Key, KeyEvent, Mods, TextEdit};

fn typed(e: &mut TextEdit, s: &str) {
    for c in s.chars() {
        e.key_in(&KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() }, None);
    }
}

fn field(text: &str, max: usize) -> TextEdit {
    let mut e = TextEdit::new(text);
    e.set_single_line(true);
    e.set_max_len(Some(max));
    e
}

#[test]
fn typing_stops_at_the_limit_and_a_paste_is_cut_to_fit() {
    let mut e = field("ab", 4);
    typed(&mut e, "cdef");
    assert_eq!(e.text, "abcd", "typing past four characters does nothing");
    let mut e = field("ab", 4);
    e.paste("cdef");
    assert_eq!((e.text.as_str(), e.focus), ("abcd", 4), "a paste is cut to what fits, the caret after it");
}

#[test]
fn a_selection_replaced_makes_room() {
    let mut e = field("abcd", 4);
    (e.anchor, e.focus) = (1, 3);
    e.paste("WXYZ");
    assert_eq!(e.text, "aWXd", "the two selected characters' room, no more");
}

#[test]
fn a_cut_keeps_graphemes_whole_and_counts_characters_not_bytes() {
    // "é" as e and a combining acute is one grapheme of two characters: it fits whole or not at all.
    let mut e = field("ab", 3);
    e.paste("e\u{301}x");
    assert_eq!(e.text, "ab", "two characters don't fit in one");
    let mut e = field("ä", 3);
    e.paste("öüß");
    assert_eq!(e.text, "äöü", "three characters, six bytes");
}

#[test]
fn a_composition_shows_in_full_and_only_its_commit_is_cut() {
    let mut e = field("ab", 3);
    e.ime(&Ime::Preedit("かな".into(), None, Vec::new()));
    assert_eq!(e.preedit().map(|(p, _)| p), Some("かな"), "the composition isn't cut while it's composed");
    e.ime(&Ime::Commit("かな".into()));
    assert_eq!(e.text, "abか");
}

#[test]
fn rich_paste_takes_the_plain_text_cut_to_fit_and_no_limit_changes_nothing() {
    let mut e = field("", 3).rich();
    e.paste_html("<b>bold</b>", "bold");
    assert_eq!((e.text.as_str(), e.marks().len()), ("bol", 0));
    let mut e = TextEdit::new("ab");
    e.paste("cdef");
    assert_eq!(e.text, "abcdef");
}

#[test]
fn text_that_does_not_fit_at_all_leaves_a_selection_alone() {
    // Text the app set longer than the limit: typing over a selection would still grow it.
    let mut e = field("abcdef", 4);
    (e.anchor, e.focus) = (2, 3);
    typed(&mut e, "x");
    assert_eq!(e.text, "abcdef", "typing that can't go in doesn't delete the selection");
    // A grapheme of two characters over a one-character selection in a full field.
    let mut e = field("abcd", 4);
    (e.anchor, e.focus) = (1, 2);
    e.paste("éx");
    assert_eq!(e.text, "abcd", "a paste cut to nothing doesn't delete the selection");
    // Deleting a selection still deletes it.
    let mut e = field("abcdef", 4);
    (e.anchor, e.focus) = (2, 3);
    e.key_in(&KeyEvent { key: Key::Backspace, mods: Mods::default() }, None);
    assert_eq!(e.text, "abdef");
}
