use rune::{Caret, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit};

use super::brackets::{handle_auto_close_backspace, handle_auto_close_char};
use super::{CodeEditor, IndentStyle, auto_indent_enter, indent_selection, match_bracket, outdent_selection};
use crate::Kit;

fn assert_valid_carets(edit: &TextEdit) {
    let bytes = edit.text.as_bytes();
    for pos in edit.carets().into_iter().flat_map(|c| [c.anchor, c.focus]) {
        assert!(pos <= bytes.len() && edit.text.is_char_boundary(pos), "invalid UTF-8 caret offset {pos}");
        assert!(
            !(pos > 0 && bytes.get(pos - 1) == Some(&b'\r') && bytes.get(pos) == Some(&b'\n')),
            "caret offset {pos} splits CRLF",
        );
    }
}

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn press_shift<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
}

fn focus_input<S: 'static>(rt: &mut Runtime<S>) {
    let r = find(rt, "input").expect("input element").rect;
    rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
    rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
    rt.frame(0.0);
}

#[test]
fn multi_caret_auto_close_wrap_and_insert_preserve_all_carets() {
    // Non-empty selections wrap individually instead of overwriting secondary selections or
    // dropping secondary carets, and round-trip in a single undo/redo step.
    let mut e = TextEdit::new("foo bar baz");
    e.set_selection(0, 3);
    assert!(e.add_selection(4, 7));
    assert!(e.add_selection(8, 11));
    assert!(handle_auto_close_char(&mut e, '('));
    assert_eq!(e.text, "(foo) (bar) (baz)");
    assert_eq!(e.carets(), vec![Caret::selection(1, 4), Caret::selection(7, 10), Caret::selection(13, 16)]);
    assert_valid_carets(&e);
    e.undo();
    assert_eq!(e.text, "foo bar baz");
    assert_eq!(e.carets(), vec![Caret::selection(0, 3), Caret::selection(4, 7), Caret::selection(8, 11)]);
    e.redo();
    assert_eq!(e.text, "(foo) (bar) (baz)");
    assert_eq!(e.carets(), vec![Caret::selection(1, 4), Caret::selection(7, 10), Caret::selection(13, 16)]);

    // Reversed primary selection after a secondary selection stays primary and keeps direction.
    let mut rev = TextEdit::new("foo bar");
    rev.set_selection(7, 4);
    assert!(rev.add_selection(0, 3));
    assert!(handle_auto_close_char(&mut rev, '"'));
    assert_eq!(rev.text, "\"foo\" \"bar\"");
    assert_eq!(rev.carets(), vec![Caret::selection(10, 7), Caret::selection(1, 4)]);
    assert_valid_carets(&rev);

    // Collapsed carets insert independent pairs and land inside each pair.
    let mut collapsed = TextEdit::new("a \nb ");
    collapsed.set_caret(2);
    assert!(collapsed.add_caret(5));
    assert!(handle_auto_close_char(&mut collapsed, '{'));
    assert_eq!(collapsed.text, "a {}\nb {}");
    assert_eq!(collapsed.carets(), vec![Caret::caret(3), Caret::caret(8)]);
    collapsed.undo();
    assert_eq!(collapsed.text, "a \nb ");
    assert_eq!(collapsed.carets(), vec![Caret::caret(2), Caret::caret(5)]);

    // Abutting non-empty selections stay distinct and wrap cleanly.
    let mut abut = TextEdit::new("abcd");
    abut.set_selection(0, 2);
    assert!(abut.add_selection(2, 4));
    assert!(handle_auto_close_char(&mut abut, '['));
    assert_eq!(abut.text, "[ab][cd]");
    assert_eq!(abut.carets(), vec![Caret::selection(1, 3), Caret::selection(5, 7)]);
}

#[test]
fn multi_caret_auto_close_mixed_contexts_overtype_and_utf8_crlf() {
    // Mixed collapsed auto-close, plain insert before identifier, and selection wrap in one edit.
    let mut mixed = TextEdit::new("  x foo");
    mixed.set_caret(1);
    assert!(mixed.add_caret(2));
    assert!(mixed.add_selection(4, 7));
    assert!(handle_auto_close_char(&mut mixed, '('));
    assert_eq!(mixed.text, " () (x (foo)");
    assert_eq!(mixed.carets(), vec![Caret::caret(2), Caret::caret(5), Caret::selection(8, 11)]);
    assert_valid_carets(&mixed);

    // Mixed quote: apostrophe after identifier inserts literally while trailing caret auto-closes.
    let mut quotes = TextEdit::new("don x ");
    quotes.set_caret(3);
    assert!(quotes.add_caret(6));
    assert!(handle_auto_close_char(&mut quotes, '\''));
    assert_eq!(quotes.text, "don' x ''");
    assert_eq!(quotes.carets(), vec![Caret::caret(4), Caret::caret(8)]);

    // When no caret qualifies for auto-close, wrap, or overtype, decline without mutating text.
    let mut plain = TextEdit::new("ab cd");
    plain.set_caret(0);
    assert!(plain.add_caret(3));
    assert!(!handle_auto_close_char(&mut plain, '('));
    assert_eq!(plain.text, "ab cd");
    assert_eq!(plain.carets(), vec![Caret::caret(0), Caret::caret(3)]);

    // Closer overtype across all carets advances every caret without modifying buffer revision.
    let mut over = TextEdit::new("() ()");
    over.set_caret(1);
    assert!(over.add_caret(4));
    let rev = over.content_revision();
    assert!(handle_auto_close_char(&mut over, ')'));
    assert_eq!(over.text, "() ()");
    assert_eq!(over.content_revision(), rev);
    assert_eq!(over.carets(), vec![Caret::caret(2), Caret::caret(5)]);

    // Mixed overtype, selection replacement, and literal insertion on a closing bracket.
    let mut mix_close = TextEdit::new("x) y ()");
    mix_close.set_caret(1);
    assert!(mix_close.add_selection(3, 4));
    assert!(mix_close.add_caret(7));
    assert!(handle_auto_close_char(&mut mix_close, ')'));
    assert_eq!(mix_close.text, "x) ) ())");
    assert_eq!(mix_close.carets(), vec![Caret::caret(2), Caret::caret(4), Caret::caret(8)]);

    // Overtype after an earlier literal insertion shifts by the earlier insert delta.
    let mut shift_over = TextEdit::new("x)");
    shift_over.set_caret(0);
    assert!(shift_over.add_caret(1));
    assert!(handle_auto_close_char(&mut shift_over, ')'));
    assert_eq!(shift_over.text, ")x)");
    assert_eq!(shift_over.carets(), vec![Caret::caret(1), Caret::caret(3)]);

    // Multi-byte UTF-8 wrap paired with a mid-CRLF caret snapped before `\r\n`.
    let mut utf8 = TextEdit::new("αβ 🦀\r\n");
    utf8.set_selection(0, 4);
    assert!(utf8.add_caret(10)); // between '\r' (9) and '\n' (10)
    assert!(handle_auto_close_char(&mut utf8, '('));
    assert_eq!(utf8.text, "(αβ) 🦀()\r\n");
    assert_eq!(utf8.carets(), vec![Caret::selection(1, 5), Caret::caret(12)]);
    assert_valid_carets(&utf8);
}

#[test]
fn multi_caret_auto_close_backspace_and_overlap_merge() {
    // Deleting empty pairs across multiple carets is atomic for undo.
    let mut pairs = TextEdit::new("() []");
    pairs.set_caret(1);
    assert!(pairs.add_caret(4));
    assert!(handle_auto_close_backspace(&mut pairs));
    assert_eq!(pairs.text, " ");
    assert_eq!(pairs.carets(), vec![Caret::caret(0), Caret::caret(1)]);
    pairs.undo();
    assert_eq!(pairs.text, "() []");
    assert_eq!(pairs.carets(), vec![Caret::caret(1), Caret::caret(4)]);

    // Mixed pair delete, doc-start no-op, normal backspace, and selection delete.
    let mut mixed = TextEdit::new("a () bc (xy)");
    mixed.set_caret(3);
    assert!(mixed.add_caret(0));
    assert!(mixed.add_caret(7));
    assert!(mixed.add_selection(9, 11));
    assert!(handle_auto_close_backspace(&mut mixed));
    assert_eq!(mixed.text, "a  b ()");
    assert_eq!(
        mixed.carets(),
        vec![Caret::caret(2), Caret::caret(0), Caret::caret(4), Caret::caret(6)],
    );
    assert_valid_carets(&mixed);

    // Overlapping pair delete (`0..2`) and adjacent normal backspace (`1..2`) must merge instead
    // of wiping the following character `'x'`.
    let mut overlap = TextEdit::new("()x");
    overlap.set_caret(1);
    assert!(overlap.add_caret(2));
    assert!(handle_auto_close_backspace(&mut overlap));
    assert_eq!(overlap.text, "x");
    assert_eq!(overlap.carets(), vec![Caret::caret(0)]);

    // Touching empty pairs merge cleanly into a single caret.
    let mut touching = TextEdit::new("(){}");
    touching.set_caret(1);
    assert!(touching.add_caret(3));
    assert!(handle_auto_close_backspace(&mut touching));
    assert_eq!(touching.text, "");
    assert_eq!(touching.carets(), vec![Caret::caret(0)]);

    // Normal backspace beside a pair deletes `\r\n` atomically.
    let mut crlf = TextEdit::new("\r\n ()");
    crlf.set_caret(2);
    assert!(crlf.add_caret(4));
    assert!(handle_auto_close_backspace(&mut crlf));
    assert_eq!(crlf.text, " ");
    assert_eq!(crlf.carets(), vec![Caret::caret(0), Caret::caret(1)]);
    assert_valid_carets(&crlf);

    // Decline when no caret sits inside an empty pair.
    let mut none = TextEdit::new("ab cd");
    none.set_caret(1);
    assert!(none.add_caret(4));
    assert!(!handle_auto_close_backspace(&mut none));
    assert_eq!(none.text, "ab cd");
}

#[test]
fn multi_caret_tab_and_shift_tab_deduplicate_lines_and_shift_carets() {
    // Collapsed carets on distinct lines each advance to their own next tab stop.
    let mut stops = TextEdit::new("a\nbbb");
    stops.set_caret(1);
    assert!(stops.add_caret(5));
    assert!(indent_selection(&mut stops, IndentStyle::Spaces(4)));
    assert_eq!(stops.text, "a   \nbbb ");
    assert_eq!(stops.carets(), vec![Caret::caret(4), Caret::caret(9)]);
    stops.undo();
    assert_eq!(stops.text, "a\nbbb");
    assert_eq!(stops.carets(), vec![Caret::caret(1), Caret::caret(5)]);

    // Two collapsed carets on the same line indent and outdent the line once.
    let mut same = TextEdit::new("foo bar");
    same.set_caret(1);
    assert!(same.add_caret(5));
    assert!(indent_selection(&mut same, IndentStyle::Spaces(2)));
    assert_eq!(same.text, "  foo bar");
    assert_eq!(same.carets(), vec![Caret::caret(3), Caret::caret(7)]);
    assert!(outdent_selection(&mut same, IndentStyle::Spaces(2)));
    assert_eq!(same.text, "foo bar");
    assert_eq!(same.carets(), vec![Caret::caret(1), Caret::caret(5)]);

    // Two selections on the same line indent and outdent once while preserving direction.
    let mut same_sel = TextEdit::new("foo bar");
    same_sel.set_selection(0, 3);
    assert!(same_sel.add_selection(7, 4));
    assert!(indent_selection(&mut same_sel, IndentStyle::Spaces(2)));
    assert_eq!(same_sel.text, "  foo bar");
    assert_eq!(same_sel.carets(), vec![Caret::selection(0, 5), Caret::selection(9, 6)]);
    assert!(outdent_selection(&mut same_sel, IndentStyle::Spaces(2)));
    assert_eq!(same_sel.text, "foo bar");
    assert_eq!(same_sel.carets(), vec![Caret::selection(0, 3), Caret::selection(7, 4)]);

    // Carets pulled together into column 0 by outdent merge without crossing UTF-8 boundaries.
    let mut collapse = TextEdit::new("  éx");
    collapse.set_caret(1);
    assert!(collapse.add_caret(2));
    assert!(outdent_selection(&mut collapse, IndentStyle::Spaces(4)));
    assert_eq!(collapse.text, "éx");
    assert_eq!(collapse.carets(), vec![Caret::caret(0)]);
    assert_valid_carets(&collapse);

    // Multi-line selections sharing a middle line indent and outdent that line only once.
    let mut shared = TextEdit::new("one\ntwo\nthree");
    shared.set_selection(0, 6);
    assert!(shared.add_selection(7, 12));
    assert!(indent_selection(&mut shared, IndentStyle::Spaces(2)));
    assert_eq!(shared.text, "  one\n  two\n  three");
    assert_eq!(shared.carets(), vec![Caret::selection(0, 10), Caret::selection(11, 18)]);
    assert!(outdent_selection(&mut shared, IndentStyle::Spaces(2)));
    assert_eq!(shared.text, "one\ntwo\nthree");
    assert_eq!(shared.carets(), vec![Caret::selection(0, 6), Caret::selection(7, 12)]);

    // Partial outdent across plain, empty, and tab-indented lines shifts only affected offsets.
    let mut partial = TextEdit::new("plain\n\n\tind");
    partial.set_caret(2);
    assert!(partial.add_caret(6));
    assert!(partial.add_caret(9));
    assert!(outdent_selection(&mut partial, IndentStyle::Tabs));
    assert_eq!(partial.text, "plain\n\nind");
    assert_eq!(partial.carets(), vec![Caret::caret(2), Caret::caret(6), Caret::caret(8)]);

    // Outdent with no leading whitespace on any touched line returns false and leaves rev intact.
    let mut noop = TextEdit::new("a\nb\n");
    noop.set_caret(0);
    assert!(noop.add_caret(2));
    assert!(noop.add_caret(4));
    let rev = noop.content_revision();
    assert!(!outdent_selection(&mut noop, IndentStyle::Spaces(2)));
    assert_eq!(noop.content_revision(), rev);

    // Mid-CRLF carets snap cleanly during outdent and collapsed tab-stop indent.
    let mut crlf_out = TextEdit::new("  α\r\n  β");
    crlf_out.set_caret(5); // between '\r' (4) and '\n' (5)
    assert!(crlf_out.add_caret(10));
    assert!(outdent_selection(&mut crlf_out, IndentStyle::Spaces(2)));
    assert_eq!(crlf_out.text, "α\r\nβ");
    assert_eq!(crlf_out.carets(), vec![Caret::caret(2), Caret::caret(6)]);
    assert_valid_carets(&crlf_out);

    let mut crlf_tab = TextEdit::new("ab\r\ncd");
    crlf_tab.set_caret(3);
    assert!(indent_selection(&mut crlf_tab, IndentStyle::Spaces(4)));
    assert_eq!(crlf_tab.text, "ab  \r\ncd");
    assert_eq!(crlf_tab.carets(), vec![Caret::caret(4)]);
    assert_valid_carets(&crlf_tab);
}

#[test]
fn multi_caret_auto_indent_enter_and_crlf_block_open() {
    // Bracket-split `{|}` runs at every caret with each line's own leading indentation.
    let mut split = TextEdit::new("fn a() {}\n  fn b() {}");
    split.set_caret(8);
    assert!(split.add_caret(20));
    auto_indent_enter(&mut split, IndentStyle::Spaces(2));
    assert_eq!(split.text, "fn a() {\n  \n}\n  fn b() {\n    \n  }");
    assert_eq!(split.carets(), vec![Caret::caret(11), Caret::caret(29)]);
    split.undo();
    assert_eq!(split.text, "fn a() {}\n  fn b() {}");
    assert_eq!(split.carets(), vec![Caret::caret(8), Caret::caret(20)]);

    // CRLF block-open both immediately before `\r\n` and mid-CRLF (`\r|\n`) preserves `\r\n`.
    for pos in [8, 9] {
        let mut e = TextEdit::new("fn f() {\r\n}");
        e.set_caret(pos);
        auto_indent_enter(&mut e, IndentStyle::Spaces(4));
        assert_eq!(e.text, "fn f() {\r\n    \r\n}", "pos={pos}");
        assert_eq!(e.carets(), vec![Caret::caret(14)], "pos={pos}");
        assert_valid_carets(&e);
    }
    for pos in [1, 2] {
        let mut e = TextEdit::new("{\r\n");
        e.set_caret(pos);
        auto_indent_enter(&mut e, IndentStyle::Spaces(2));
        assert_eq!(e.text, "{\r\n  \r\n", "pos={pos}");
        assert_eq!(e.carets(), vec![Caret::caret(5)], "pos={pos}");
        assert_valid_carets(&e);
    }

    // CRLF bracket-split with multi-byte UTF-8 and indentation.
    let mut crlf_split = TextEdit::new("  fn é() {}\r\n");
    crlf_split.set_caret(11);
    auto_indent_enter(&mut crlf_split, IndentStyle::Spaces(2));
    assert_eq!(crlf_split.text, "  fn é() {\r\n    \r\n  }\r\n");
    assert_eq!(crlf_split.carets(), vec![Caret::caret(17)]);
    assert_valid_carets(&crlf_split);

    // Multi-caret CRLF block-open deduplicates a pair of carets straddling `\r` (8 and 9).
    let mut multi_crlf = TextEdit::new("fn a() {\r\n}\r\nfn b() {\r\n}");
    multi_crlf.set_caret(9);
    assert!(multi_crlf.add_caret(8));
    assert!(multi_crlf.add_caret(22));
    auto_indent_enter(&mut multi_crlf, IndentStyle::Spaces(2));
    assert_eq!(multi_crlf.text, "fn a() {\r\n  \r\n}\r\nfn b() {\r\n  \r\n}");
    assert_eq!(multi_crlf.carets(), vec![Caret::caret(12), Caret::caret(29)]);
    assert_valid_carets(&multi_crlf);

    // Final line without trailing newline inherits CRLF from the preceding line.
    let mut tail_crlf = TextEdit::new("a\r\nif ok {");
    tail_crlf.set_caret(10);
    auto_indent_enter(&mut tail_crlf, IndentStyle::Spaces(2));
    assert_eq!(tail_crlf.text, "a\r\nif ok {\r\n  ");
    assert_eq!(tail_crlf.carets(), vec![Caret::caret(14)]);
    assert_valid_carets(&tail_crlf);

    assert_eq!(match_bracket("{\r\n}", 2), Some((0, 3)));
}

#[test]
fn caret_stamp_and_runtime_on_input_selection_track_secondary_carets() {
    // Unit check: adding, moving, and removing a secondary caret while primary stays fixed
    // changes `caret_stamp()`, while identical carets stay equal.
    let mut e = TextEdit::new("alpha\nbeta\ngamma");
    e.set_caret(0);
    let s0 = e.caret_stamp();
    assert!(e.add_caret(6));
    let s1 = e.caret_stamp();
    assert!(!s0.same_carets(&s1));
    e.set_carets(Caret::caret(0), [Caret::caret(11)]);
    let s2 = e.caret_stamp();
    assert!(!s1.same_carets(&s2));
    assert!(s2.same_carets(&e.caret_stamp()));
    assert!(e.clear_extra_carets());
    let s3 = e.caret_stamp();
    assert!(!s2.same_carets(&s3));
    assert!(s0.same_carets(&s3));

    // Runtime check: CodeEditor fires `on_input_selection` when a handled code key only moves or
    // collapses a secondary caret, and stays quiet on a no-op Shift+Tab.
    struct S {
        code: TextEdit,
        sel_events: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .tab_width(2)
            .auto_close_pairs(true)
            .on_edit(|s: &mut S| &mut s.code)
            .on_input_selection(|s: &mut S, _| s.sel_events += 1)
            .build(&k)
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("a\n  b"), sel_events: 0 },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);

    // Primary stays at 0 while secondary shifts from 4 to 2 on Shift+Tab.
    rt.update(|s, _| {
        s.code.set_caret(0);
        assert!(s.code.add_caret(4));
        s.sel_events = 0;
    });
    rt.frame(0.0);
    press_shift(&mut rt, Key::Tab);
    assert_eq!(rt.state.code.text, "a\nb");
    assert_eq!(rt.state.code.carets(), vec![Caret::caret(0), Caret::caret(2)]);
    assert_eq!(rt.state.sel_events, 1);

    // Repeating Shift+Tab with no leading whitespace is a no-op and must not fire the callback.
    press_shift(&mut rt, Key::Tab);
    assert_eq!(rt.state.code.text, "a\nb");
    assert_eq!(rt.state.sel_events, 1);

    // Primary stays at 0 while secondary deletes an empty pair on Backspace.
    rt.update(|s, _| {
        s.code.replace_text("a\n()");
        s.code.set_caret(0);
        assert!(s.code.add_caret(3));
        s.sel_events = 0;
    });
    rt.frame(0.0);
    press(&mut rt, Key::Backspace);
    assert_eq!(rt.state.code.text, "a\n");
    assert_eq!(rt.state.code.carets(), vec![Caret::caret(0), Caret::caret(2)]);
    assert_eq!(rt.state.sel_events, 1);

    // Primary stays at 0 while secondary collapses into primary on Shift+Tab.
    rt.update(|s, _| {
        s.code.replace_text("  a");
        s.code.set_caret(0);
        assert!(s.code.add_caret(2));
        s.sel_events = 0;
    });
    rt.frame(0.0);
    press_shift(&mut rt, Key::Tab);
    assert_eq!(rt.state.code.text, "a");
    assert_eq!(rt.state.code.carets(), vec![Caret::caret(0)]);
    assert_eq!(rt.state.sel_events, 1);

    // Runtime auto-close wrap preserves both selections and updates caret positions.
    rt.update(|s, _| {
        s.code.replace_text("foo bar");
        s.code.set_selection(0, 3);
        assert!(s.code.add_selection(4, 7));
        s.sel_events = 0;
    });
    rt.frame(0.0);
    press(&mut rt, Key::Text("(".into()));
    assert_eq!(rt.state.code.text, "(foo) (bar)");
    assert_eq!(rt.state.code.carets(), vec![Caret::selection(1, 4), Caret::selection(7, 10)]);
    assert_eq!(rt.state.sel_events, 1);
}
