//! Runtime integration for `TextEdit::amend_text` inside `El::on_input_change`: typing, paste,
//! IME composition/commit, undo/redo, and `on_input_selection` coordination.

use crate::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, text_input};

fn cmd(c: char, shift: bool) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, shift, ..Mods::default() } }
}

fn turkish_upper(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == 'i' {
            out.push('İ');
        } else {
            out.extend(c.to_uppercase());
        }
    }
    out
}

struct UpperForm {
    code: TextEdit,
    selection_events: Vec<(usize, usize)>,
}

fn upper_view(s: &UpperForm, _: &mut Cx<UpperForm>) -> El {
    text_input(&s.code, TextStyle::new(14.0, 400.0))
        .single_line()
        .key("code")
        .size(200.0, 40.0)
        .on_edit(|s: &mut UpperForm| &mut s.code)
        .on_input_change(|s: &mut UpperForm, _| {
            let shaped = turkish_upper(&s.code.text);
            s.code.amend_text(shaped);
        })
        .on_input_selection(|s: &mut UpperForm, _| {
            s.selection_events.push((s.code.anchor, s.code.focus));
        })
}

fn upper_runtime(initial: &str) -> Runtime<UpperForm> {
    let mut code = TextEdit::new(initial);
    code.focused = true;
    let mut rt = Runtime::new(
        UpperForm { code, selection_events: Vec::new() },
        upper_view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

#[test]
fn typing_paste_ime_and_undo_redo_work_through_on_input_change_amend() {
    let mut rt = upper_runtime("");
    for ch in ["a", "i", "c"] {
        rt.key(KeyEvent { key: Key::Text(ch.into()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİC", 4));
    assert_eq!(rt.state.code.history_len(), (1, 0), "typing run stays one undo step");
    // on_input_selection sees the post-amend byte offset after 'İ' (3, then 4).
    assert_eq!(rt.state.selection_events, vec![(1, 1), (3, 3), (4, 4)]);

    // Undo via Ctrl/Cmd+Z reverts straight to "" with no lowercase intermediates, and does not
    // drop the redo stack when on_input_change runs on the undone text.
    rt.key(cmd('z', false));
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("", 0));
    assert_eq!(rt.state.code.history_len(), (0, 1));

    // Redo via Ctrl/Cmd+Shift+Z restores "AİC" and caret at 4.
    rt.key(cmd('z', true));
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİC", 4));
    assert_eq!(rt.state.code.history_len(), (1, 0));

    // Paste shapes in place as one undo step.
    rt.paste("de");
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİCDE", 6));
    assert_eq!(rt.state.code.history_len(), (2, 0));

    // IME preedit stays active without triggering shaping until commit; commit shapes cleanly.
    rt.ime(Ime::Preedit("fg".into(), Some((2, 2)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.state.code.preedit().map(|(p, _)| p), Some("fg"));
    rt.ime(Ime::Commit("fg".into()));
    rt.frame(0.0);
    assert_eq!((rt.state.code.text.as_str(), rt.state.code.focus), ("AİCDEFG", 8));
    assert_eq!(rt.state.code.history_len(), (3, 0));

    rt.key(cmd('z', false));
    rt.frame(0.0);
    assert_eq!(rt.state.code.text, "AİCDE");
}

struct NumericForm {
    num: TextEdit,
    selection_events: Vec<(usize, usize)>,
}

fn numeric_view(s: &NumericForm, _: &mut Cx<NumericForm>) -> El {
    text_input(&s.num, TextStyle::new(14.0, 400.0))
        .single_line()
        .key("num")
        .size(200.0, 40.0)
        .on_edit(|s: &mut NumericForm| &mut s.num)
        .on_input_change(|s: &mut NumericForm, _| {
            let digits: String = s.num.text.chars().filter(|c| c.is_ascii_digit()).collect();
            s.num.amend_text(digits);
        })
        .on_input_selection(|s: &mut NumericForm, _| {
            s.selection_events.push((s.num.anchor, s.num.focus));
        })
}

#[test]
fn digits_filter_in_on_input_change_rejects_letters_without_phantom_undo_or_selection_churn() {
    let mut num = TextEdit::new("12");
    num.focused = true;
    num.set_caret(1);
    let mut rt = Runtime::new(
        NumericForm { num, selection_events: Vec::new() },
        numeric_view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Typing a letter in the middle is rejected cleanly: text, caret, undo history, and
    // on_input_selection all behave as if the invalid key never moved anything.
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.num.text.as_str(), rt.state.num.focus), ("12", 1));
    assert_eq!(rt.state.num.history_len(), (0, 0));
    assert!(
        rt.state.selection_events.is_empty(),
        "reverted caret must not emit a spurious selection-change event"
    );

    // Valid digits inserted in the middle stay at the right caret and coalesce into one step.
    for d in ["9", "z", "8"] {
        rt.key(KeyEvent { key: Key::Text(d.into()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!((rt.state.num.text.as_str(), rt.state.num.focus), ("1982", 3));
    assert_eq!(rt.state.num.history_len(), (1, 0));
    rt.key(cmd('z', false));
    rt.frame(0.0);
    assert_eq!((rt.state.num.text.as_str(), rt.state.num.focus), ("12", 1));
}
