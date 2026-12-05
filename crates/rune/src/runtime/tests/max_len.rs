//! `El::max_len` and `El::input_budget`: the field keeps its limit on user input without clobbering
//! model-configured budgets or leaking view overrides onto app state.

use crate::{
    Caret, Cx, El, Env, Ime, InputBudget, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle,
    text_input,
};

struct Form {
    code: TextEdit,
}

fn view(s: &Form, _: &mut Cx<Form>) -> El {
    text_input(&s.code, TextStyle::new(14.0, 400.0))
        .single_line()
        .max_len(4)
        .key("code")
        .size(200.0, 40.0)
        .on_edit(|s: &mut Form| &mut s.code)
}

fn form() -> Runtime<Form> {
    let mut code = TextEdit::new("");
    code.focused = true;
    let mut rt = Runtime::new(Form { code }, view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn cmd(c: char, shift: bool) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, shift, ..Mods::default() } }
}

#[test]
fn typing_a_paste_and_an_input_methods_commit_stop_at_the_fields_limit() {
    let mut rt = form();
    for c in "abcdef".chars() {
        rt.key(KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!(rt.state.code.text, "abcd", "typed past four characters: nothing");
    let mut rt = form();
    rt.paste("123456");
    rt.frame(0.0);
    assert_eq!(rt.state.code.text, "1234", "a paste cut to fit");
    let mut rt = form();
    rt.key(KeyEvent { key: Key::Text("ab".into()), mods: Mods::default() });
    rt.frame(0.0);
    rt.ime(Ime::Preedit("かなかな".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.ime(Ime::Commit("かなかな".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.code.text, "abかな", "only what the input method commits is cut");
}

#[test]
fn utf16_user_budget_and_recall_undo_through_runtime() {
    struct Prompt {
        edit: TextEdit,
        budget: Option<InputBudget>,
        changes: usize,
    }

    fn prompt_view(s: &Prompt, _: &mut Cx<Prompt>) -> El {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("prompt")
            .size(260.0, 60.0)
            .on_edit(|s: &mut Prompt| &mut s.edit)
            .on_input_change(|s: &mut Prompt, _| s.changes += 1)
            .on_input_key(|s: &mut Prompt, ev, _| match ev.key {
                Key::Up => {
                    s.edit.replace_text_recorded("recalled prompt 🦀");
                    true
                }
                Key::Function(2) => {
                    s.edit.insert("PROGRAMMATIC");
                    true
                }
                _ => false,
            });
        if let Some(b) = s.budget {
            field = field.input_budget(b);
        }
        field
    }

    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(
        Prompt { edit, budget: Some(InputBudget::utf16_user(5)), changes: 0 },
        prompt_view,
        (260.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Paste with surrogate pairs: "a🦀🦀" (5 UTF-16 units) fits; extra ASCII rejected with no change event.
    rt.paste("a🦀🦀z");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "a🦀🦀");
    assert_eq!(rt.state.edit.text.encode_utf16().count(), 5);
    assert_eq!(rt.state.changes, 1);

    // Select 1 ASCII byte and attempt to paste emoji (2 UTF-16 > 1 room): selection stays, 0 change events, 0 undo steps.
    rt.state.edit.set_selection(1, 0);
    let hist = rt.state.edit.history_len();
    rt.paste("🦀");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "a🦀🦀");
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (1, 0));
    assert_eq!(rt.state.changes, 1);
    assert_eq!(rt.state.edit.history_len(), hist);

    // Programmatic insert inside on_input_key is unrestricted under UserInputOnly.
    rt.state.edit.set_caret(rt.state.edit.text.len());
    rt.key(KeyEvent::from(Key::Function(2)));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "a🦀🦀PROGRAMMATIC");

    // Up recalls previous prompt via replace_text_recorded; Cmd+Z / Cmd+Shift+Z undo & redo it.
    rt.key(KeyEvent::from(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "recalled prompt 🦀");
    rt.key(cmd('z', false));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "a🦀🦀PROGRAMMATIC");
    rt.key(cmd('z', true));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "recalled prompt 🦀");

    // Removing El::input_budget dynamically clears the cap immediately without leaking onto state.
    rt.update(|s, _| {
        s.edit.replace_text("ab");
        s.budget = None;
    });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.input_budget(), None);
    rt.paste("cdefgh");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "abcdefgh");

    // Model-level TextEdit::set_input_budget is preserved when El omits input_budget.
    rt.update(|s, _| {
        s.edit.replace_text("ab");
        s.edit.set_input_budget(Some(InputBudget::utf16_user(5)));
        s.edit.set_caret(0);
        assert!(s.edit.add_caret(2));
    });
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Text("🦀".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "🦀ab");
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(4), Caret::caret(6)]);
    assert_eq!(rt.state.edit.input_budget(), Some(InputBudget::utf16_user(5)));

    // Under AllEdits (El::max_len), programmatic insert inside on_input_key is still capped.
    rt.update(|s, _| {
        s.edit.set_input_budget(None);
        s.edit.replace_text("hi");
        s.budget = Some(InputBudget::chars(4));
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Function(2)));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hiPR");
}