use rune_core::tok::{Family, TextStyle};
use rune_text::TextSystem;

use super::*;

fn key_text(s: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }
}

#[test]
fn single_line_paste_preserves_tabs_and_controls_and_strips_line_breaks() {
    let mut secure = TextEdit::new("").secure();
    let mut explicit_secure = TextEdit::new("").secure();
    explicit_secure.set_single_line(true);
    let mut plain_single = TextEdit::new("");
    plain_single.set_single_line(true);

    // Exact repro from #3579 / #3700: tab inside a password stays intact.
    for e in [&mut secure, &mut explicit_secure, &mut plain_single] {
        e.paste("a\tb");
        assert_eq!(e.text, "a\tb");
    }
    assert_eq!(plain_single.blocks().len(), 1);

    // Standalone, leading, repeated, and trailing tabs stay intact (fast path without breaks).
    let mut tabs = TextEdit::new("").secure();
    tabs.paste("\t");
    assert_eq!(tabs.text, "\t");
    tabs.paste("a\t\tb\t");
    assert_eq!(tabs.text, "\ta\t\tb\t");

    // Non-newline C0, DEL, and C1 control characters are kept; only CR, LF, U+2028, U+2029 drop.
    let mixed = "a\0b\x01c\x07d\x08e\tf\rg\nh\r\ni\x1bj\x1fk\x7fl\u{0080}m\u{2028}n\u{2029}o";
    let expected = "a\0b\x01c\x07d\x08e\tfghi\x1bj\x1fk\x7fl\u{0080}mno";
    let mut sec = TextEdit::new("").secure();
    let mut sin = TextEdit::new("");
    sin.set_single_line(true);
    sec.paste(mixed);
    sin.paste(mixed);
    assert_eq!(sec.text, expected);
    assert_eq!(sin.text, expected);

    // Pure line breaks strip to empty without altering existing text when nothing is selected.
    let mut only_breaks = TextEdit::new("keep").secure();
    only_breaks.set_caret(2);
    only_breaks.paste("\r\n\r\n\u{2028}\u{2029}");
    assert_eq!(only_breaks.text, "keep");
    assert_eq!(only_breaks.range(), (2, 2));
}

#[test]
fn single_line_ime_and_key_text_preserve_tabs_while_tab_key_does_not_insert() {
    let mut single = TextEdit::new("");
    single.set_single_line(true);

    // IME commits preserve tabs and controls while stripping line breaks.
    single.ime(&Ime::Commit("a\tb\x07c\r\nd\u{2028}e\u{2029}f".into()));
    assert_eq!(single.text, "a\tb\x07cdef");

    // Direct Key::Text preserves tabs (including standalone "\t") and embedded controls.
    single.key(&key_text("\t"), None);
    single.key(&key_text("g\th\x07i\r\nj"), None);
    assert_eq!(single.text, "a\tb\x07cdef\tg\th\x07ij");

    // Physical Tab key still never inserts into a single-line field (focus traversal owns it).
    let tab_ev = KeyEvent { key: Key::Tab, mods: Mods::default() };
    let before = single.text.clone();
    single.key(&tab_ev, None);
    assert_eq!(single.text, before);

    // Lone stray non-tab C0 control Key::Text stays rejected as a key event.
    single.key(&key_text("\x01"), None);
    assert_eq!(single.text, before);

    // Secure single-line keeps Key::Text tabs/controls and still rejects IME commits.
    let mut secure = TextEdit::new("").secure();
    secure.key(&key_text("p\tw"), None);
    secure.key(&key_text("\t"), None);
    secure.key(&tab_ev, None);
    secure.ime(&Ime::Commit("ignored\t".into()));
    assert_eq!(secure.text, "p\tw\t");
}

#[test]
fn single_line_rich_paste_html_preserves_tabs_and_maps_marks() {
    let mut single = TextEdit::new("").rich();
    single.set_single_line(true);
    single.paste_html("<p><b>x</b></p><pre>a\tb\nc</pre>", "x\na\tb\nc");
    assert_eq!(single.text, "x a\tb c");
    assert_eq!(single.marks().len(), 1);
    assert_eq!(single.marks()[0].mark, Mark::Bold);
    assert_eq!(single.marks()[0].range(), 0..1);
}

#[test]
fn single_line_secure_mask_and_text_layout_handle_tabs_and_controls() {
    let mut secure = TextEdit::new("").secure();
    secure.paste("a\tb\u{0080}c");
    assert_eq!(secure.text, "a\tb\u{0080}c");
    assert_eq!(secure.display().0, "•••••");
    let b = '•'.len_utf8();
    for (model, display) in [(0, 0), (1, b), (2, 2 * b), (3, 3 * b), (5, 4 * b), (6, 5 * b)] {
        assert_eq!(secure.display_index(model), display);
        assert_eq!(secure.model_index(display), model);
    }

    secure.set_revealed(true);
    assert_eq!(secure.display().0, "a\tb\u{0080}c");

    // Shaping tabs and non-newline controls with `max_width: None` (single-line) stays on one
    // line and never panics in either proportional or monospace styles.
    let mut ts = TextSystem::default();
    for family in [Family::Sans, Family::Mono] {
        let style = TextStyle::new(14.0, 400.0).family(family);
        for sample in ["a\tb", "\ta\t\tb\t", "a\0b\x07c\x1bd\x7fe\u{0080}f"] {
            let layout = ts.layout_rich(sample, &[], style, 1.0, None);
            assert_eq!(layout.len(), 1, "sample {sample:?} ({family:?}) must stay on one line");
            assert!(layout.full_width().is_finite() && layout.full_width() > 0.0);
        }
    }
}

#[test]
fn multiline_sanitize_keeps_existing_behavior() {
    let mut multi_plain = TextEdit::new("");
    multi_plain.paste("a\tb\r\nc\x07d\u{2028}e");
    assert_eq!(multi_plain.text, "a\tb\nc\x07d\u{2028}e");

    let mut multi_secure = TextEdit::new("").secure();
    multi_secure.set_single_line(false);
    multi_secure.paste("a\tb\r\nc\rd\x07e\u{2028}f\u{2029}g");
    assert_eq!(multi_secure.text, "a\tb\nc\ndefg");
}
