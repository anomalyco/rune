use rune::edit::Affinity;
use rune::{BudgetScope, Caret, Cx, El, Env, InputBudget, Key, KeyEvent, LengthUnit, Mods, Runtime, TextEdit};

use super::brackets::{handle_auto_close_backspace, handle_auto_close_char};
use super::edit::{EditOptions, handle_code_key};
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

    // Runtime over-budget wrap consumes `(` without overwriting selected text.
    rt.update(|s, _| {
        s.code.set_max_len(Some(9));
        s.code.replace_text("foo bar");
        s.code.set_selection(0, 3);
        assert!(s.code.add_selection(4, 7));
        s.sel_events = 0;
    });
    rt.frame(0.0);
    press(&mut rt, Key::Text("(".into()));
    assert_eq!(rt.state.code.text, "foo bar");
    assert_eq!(rt.state.code.carets(), vec![Caret::selection(0, 3), Caret::selection(4, 7)]);
    assert_eq!(rt.state.sel_events, 0);
}

fn assert_no_lone_cr(text: &str) {
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\r' {
            assert_eq!(bytes.get(i + 1), Some(&b'\n'), "lone CR at byte {i} in {text:?}");
        }
    }
}

#[test]
fn max_len_and_input_budget_prevent_truncation_data_loss() {
    // Two carets on the same line under `max_len = 3` must abort without turning `"abc"` into `"  a"`.
    let mut e = TextEdit::new("abc");
    e.set_max_len(Some(3));
    e.set_caret(0);
    assert!(e.add_caret(2));
    let rev = e.content_revision();
    assert!(!indent_selection(&mut e, IndentStyle::Spaces(2)));
    assert_eq!(e.text, "abc");
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(2)]);
    assert_eq!(e.content_revision(), rev);

    // Single-caret selection indent, single-caret collapsed indent, and multi-caret collapsed indent.
    let mut sel = TextEdit::new("abc");
    sel.set_max_len(Some(3));
    sel.set_selection(0, 3);
    assert!(!indent_selection(&mut sel, IndentStyle::Spaces(2)));
    assert_eq!(sel.text, "abc");
    assert_eq!(sel.carets(), vec![Caret::selection(0, 3)]);

    let mut single = TextEdit::new("abc");
    single.set_max_len(Some(3));
    single.set_caret(1);
    assert!(!indent_selection(&mut single, IndentStyle::Spaces(2)));
    assert_eq!(single.text, "abc");
    assert_eq!(single.carets(), vec![Caret::caret(1)]);

    let mut stops = TextEdit::new("a\nb");
    stops.set_max_len(Some(4));
    stops.set_caret(1);
    assert!(stops.add_caret(3));
    assert!(!indent_selection(&mut stops, IndentStyle::Spaces(4)));
    assert_eq!(stops.text, "a\nb");
    assert_eq!(stops.carets(), vec![Caret::caret(1), Caret::caret(3)]);

    // Auto-close wrap over budget consumes the key (`true`) without mutating text or selections so
    // default typing cannot overwrite the selected text, while collapsed auto-close still declines
    // (`false`) to let a bare delimiter insert, and overtype still runs.
    let mut wrap1 = TextEdit::new("abc");
    wrap1.set_max_len(Some(4));
    wrap1.set_selection(0, 3);
    assert!(handle_auto_close_char(&mut wrap1, '('));
    assert_eq!(wrap1.text, "abc");
    assert_eq!(wrap1.carets(), vec![Caret::selection(0, 3)]);

    let mut wrap_multi = TextEdit::new("foo bar");
    wrap_multi.set_max_len(Some(9));
    wrap_multi.set_selection(0, 3);
    assert!(wrap_multi.add_selection(4, 7));
    assert!(handle_auto_close_char(&mut wrap_multi, '('));
    assert_eq!(wrap_multi.text, "foo bar");
    assert_eq!(wrap_multi.carets(), vec![Caret::selection(0, 3), Caret::selection(4, 7)]);

    let mut collapsed_fit1 = TextEdit::new("ab");
    collapsed_fit1.set_max_len(Some(3));
    collapsed_fit1.set_caret(2);
    assert!(!handle_auto_close_char(&mut collapsed_fit1, '('));
    collapsed_fit1.insert("(");
    assert_eq!(collapsed_fit1.text, "ab(");

    let mut over = TextEdit::new("() ()");
    over.set_max_len(Some(5));
    over.set_caret(1);
    assert!(over.add_caret(4));
    assert!(handle_auto_close_char(&mut over, ')'));
    assert_eq!(over.text, "() ()");
    assert_eq!(over.carets(), vec![Caret::caret(2), Caret::caret(5)]);

    // Multi-caret auto-indent Enter aborts when combined insertion exceeds `max_len`, and avoids
    // intermediate truncation when an earlier shrinking edit makes room for a later growing edit.
    let mut enter = TextEdit::new("fn a() {}\nfn b() {}");
    enter.set_max_len(Some(22));
    enter.set_caret(8);
    assert!(enter.add_caret(18));
    auto_indent_enter(&mut enter, IndentStyle::Spaces(2));
    assert_eq!(enter.text, "fn a() {}\nfn b() {}");
    assert_eq!(enter.carets(), vec![Caret::caret(8), Caret::caret(18)]);

    let mut enter_net_fit = TextEdit::new("xxxxxx\n{}");
    enter_net_fit.set_max_len(Some(8));
    enter_net_fit.set_selection(0, 6);
    assert!(enter_net_fit.add_caret(8));
    auto_indent_enter(&mut enter_net_fit, IndentStyle::Spaces(2));
    assert_eq!(enter_net_fit.text, "\n\n{\n  \n}");
    assert_eq!(enter_net_fit.carets(), vec![Caret::caret(1), Caret::caret(6)]);
    assert_eq!(enter_net_fit.input_budget(), Some(InputBudget::chars(8)));

    // Outdent on buffers already over `max_len` uses prefix-only deletions so neither final nor
    // intermediate reverse-order states truncate line content.
    let mut out = TextEdit::new("      abc");
    out.set_max_len(Some(3));
    out.set_caret(6);
    assert!(outdent_selection(&mut out, IndentStyle::Spaces(4)));
    assert_eq!(out.text, "  abc");
    assert_eq!(out.carets(), vec![Caret::caret(2)]);

    let mut out_multi = TextEdit::new("  a\nx\n  abc");
    out_multi.set_max_len(Some(7));
    out_multi.set_caret(2);
    assert!(out_multi.add_caret(8));
    assert!(outdent_selection(&mut out_multi, IndentStyle::Spaces(2)));
    assert_eq!(out_multi.text, "a\nx\nabc");
    assert_eq!(out_multi.carets(), vec![Caret::caret(0), Caret::caret(4)]);
    out_multi.undo();
    assert_eq!(out_multi.text, "  a\nx\n  abc");
    assert_eq!(out_multi.carets(), vec![Caret::caret(2), Caret::caret(8)]);

    // Matches `InputBudget`'s `LengthUnit` (`Chars` vs `Utf16`) and `BudgetScope`.
    let mut chars_ok = TextEdit::new("🦀");
    chars_ok.set_input_budget(Some(InputBudget::chars(3)));
    chars_ok.set_selection(0, 4);
    assert!(indent_selection(&mut chars_ok, IndentStyle::Spaces(2)));
    assert_eq!(chars_ok.text, "  🦀");

    let mut utf16_full = TextEdit::new("🦀");
    utf16_full.set_input_budget(Some(InputBudget::utf16(3)));
    utf16_full.set_selection(0, 4);
    assert!(!indent_selection(&mut utf16_full, IndentStyle::Spaces(2)));
    assert_eq!(utf16_full.text, "🦀");

    let mut user_only = TextEdit::new("🦀");
    user_only.set_input_budget(Some(InputBudget::new(3, LengthUnit::Utf16, BudgetScope::UserInputOnly)));
    user_only.set_selection(0, 4);
    assert!(indent_selection(&mut user_only, IndentStyle::Spaces(2)));
    assert_eq!(user_only.text, "  🦀");
}

#[test]
fn crlf_never_splits_on_plain_enter_or_declined_auto_close() {
    let plain_enter_opts = EditOptions {
        indent: IndentStyle::Spaces(4),
        indent_with_tab: true,
        handle_enter: true,
        auto_indent: false,
        auto_close_pairs: true,
    };
    let enter_ev = KeyEvent { key: Key::Enter, mods: Mods::default() };

    // Single-caret Enter with `auto_indent(false)` at `a\r|\nb`.
    let mut e = TextEdit::new("a\r\nb");
    e.set_caret(2);
    assert!(handle_code_key(&mut e, &enter_ev, plain_enter_opts));
    assert_eq!(e.text, "a\n\r\nb");
    assert_eq!(e.carets(), vec![Caret::caret(2)]);
    assert_valid_carets(&e);
    assert_no_lone_cr(&e.text);

    // Multi-caret Enter with `auto_indent(false)` at `a\r|\nb\r|\nc`.
    let mut multi = TextEdit::new("a\r\nb\r\nc");
    multi.set_caret(2);
    assert!(multi.add_caret(5));
    assert!(handle_code_key(&mut multi, &enter_ev, plain_enter_opts));
    assert_eq!(multi.text, "a\n\r\nb\n\r\nc");
    assert_eq!(multi.carets(), vec![Caret::caret(2), Caret::caret(6)]);
    assert_valid_carets(&multi);
    assert_no_lone_cr(&multi.text);

    // Declined single-caret literal closer `)` commits the snapped caret before fallback insert.
    let mut close1 = TextEdit::new("a\r\nb");
    close1.set_caret(2);
    assert!(!handle_auto_close_char(&mut close1, ')'));
    assert_eq!(close1.carets(), vec![Caret::caret(1)]);
    close1.insert(")");
    assert_eq!(close1.text, "a)\r\nb");
    assert_eq!(close1.carets(), vec![Caret::caret(2)]);
    assert_valid_carets(&close1);
    assert_no_lone_cr(&close1.text);

    // Declined multi-caret literal closer `]` commits all snapped carets before fallback insert.
    let mut close_m = TextEdit::new("a\r\nb\r\nc");
    close_m.set_caret(2);
    assert!(close_m.add_caret(5));
    assert!(!handle_auto_close_char(&mut close_m, ']'));
    assert_eq!(close_m.carets(), vec![Caret::caret(1), Caret::caret(4)]);
    close_m.insert("]");
    assert_eq!(close_m.text, "a]\r\nb]\r\nc");
    assert_eq!(close_m.carets(), vec![Caret::caret(2), Caret::caret(6)]);
    assert_valid_carets(&close_m);
    assert_no_lone_cr(&close_m.text);

    // Declined multi-caret backspace also commits snapped carets before fallback erase.
    let mut bs_m = TextEdit::new("a\r\nb\r\nc");
    bs_m.set_caret(2);
    assert!(bs_m.add_caret(5));
    assert!(!handle_auto_close_backspace(&mut bs_m));
    assert_eq!(bs_m.carets(), vec![Caret::caret(1), Caret::caret(4)]);
}

#[test]
fn caret_stamp_detects_primary_and_secondary_affinity_changes() {
    // Single-caret primary affinity flip with identical `(anchor, focus)`.
    let mut single = TextEdit::new("alpha");
    single.set_caret(2);
    single.affinity = Affinity::Downstream;
    let down = single.caret_stamp();
    single.affinity = Affinity::Upstream;
    let up = single.caret_stamp();
    assert_ne!(down, up);
    assert!(!down.same_carets(&up));
    single.affinity = Affinity::Downstream;
    assert!(down.same_carets(&single.caret_stamp()));

    // Multi-caret primary affinity flip with identical offsets.
    let mut multi = TextEdit::new("alpha\nbeta");
    multi.set_caret(0);
    assert!(multi.add_caret(6));
    let base = multi.caret_stamp();
    multi.affinity = Affinity::Upstream;
    let prim_up = multi.caret_stamp();
    assert_ne!(base, prim_up);
    assert!(!base.same_carets(&prim_up));

    // Multi-caret secondary affinity flip with primary affinity and all offsets fixed.
    let mut sec = TextEdit::new("alpha\nbeta");
    sec.set_caret(6);
    sec.affinity = Affinity::Upstream;
    let saved = sec.snapshot_carets();
    multi.set_primary_with_saved_carets(0, 0, Affinity::Downstream, &saved);
    assert_eq!(multi.carets(), vec![Caret::caret(0), Caret::caret(6)]);
    assert_eq!(multi.affinity, Affinity::Downstream);
    let sec_up = multi.caret_stamp();
    assert_ne!(base, sec_up);
    assert!(!base.same_carets(&sec_up));

    // Restoring secondary affinity to Downstream matches the baseline stamp again.
    multi.set_carets(Caret::caret(0), [Caret::caret(6)]);
    assert!(base.same_carets(&multi.caret_stamp()));
}

#[test]
fn indent_style_spaces_clamps_to_bounds_without_overflow() {
    const MIN_W: usize = IndentStyle::Spaces(0).width();
    const MAX_W: usize = IndentStyle::Spaces(usize::MAX).width();
    assert_eq!(MIN_W, 1);
    assert_eq!(MAX_W, 256);
    assert_eq!(IndentStyle::Spaces(1).width(), 1);
    assert_eq!(IndentStyle::Spaces(4).width(), 4);
    assert_eq!(IndentStyle::Spaces(256).width(), 256);
    assert_eq!(IndentStyle::Spaces(257).width(), 256);
    assert_eq!(IndentStyle::Tabs.width(), 4);

    let pad = " ".repeat(256);
    assert_eq!(IndentStyle::Spaces(0).unit().into_owned(), " ");
    assert_eq!(IndentStyle::Spaces(256).unit().into_owned(), pad);
    assert_eq!(IndentStyle::Spaces(usize::MAX).unit().into_owned(), pad);

    let mut zero = TextEdit::new("a");
    zero.set_caret(1);
    assert!(indent_selection(&mut zero, IndentStyle::Spaces(0)));
    assert_eq!(zero.text, "a ");
    assert_eq!(zero.focus, 2);

    let mut single = TextEdit::new("ab");
    single.set_caret(2);
    assert!(indent_selection(&mut single, IndentStyle::Spaces(usize::MAX)));
    assert_eq!(single.text, format!("ab{}", " ".repeat(254)));
    assert_eq!(single.focus, 256);

    let mut tabbed = TextEdit::new("\tx");
    tabbed.set_caret(2);
    assert!(indent_selection(&mut tabbed, IndentStyle::Spaces(usize::MAX)));
    assert_eq!(tabbed.text, format!("\tx{}", " ".repeat(255)));
    assert_eq!(tabbed.focus, 257);

    let mut block = TextEdit::new("a\nb");
    block.set_selection(1, 3);
    assert!(indent_selection(&mut block, IndentStyle::Spaces(usize::MAX)));
    assert_eq!(block.text, format!("{pad}a\n{pad}b"));
    assert_eq!(block.range(), (257, 515));
    assert_valid_carets(&block);

    let mut shared = TextEdit::new("ab");
    shared.set_caret(0);
    assert!(shared.add_caret(2));
    assert!(indent_selection(&mut shared, IndentStyle::Spaces(usize::MAX)));
    assert_eq!(shared.text, format!("{pad}ab"));
    assert_eq!(shared.carets(), vec![Caret::caret(256), Caret::caret(258)]);

    let wide_src = format!("{}x", " ".repeat(260));
    let mut wide = TextEdit::new(wide_src.as_str());
    wide.set_caret(0);
    assert!(outdent_selection(&mut wide, IndentStyle::Spaces(usize::MAX)));
    assert_eq!(wide.text, "    x");
}
