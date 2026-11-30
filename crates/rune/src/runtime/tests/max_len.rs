//! `El::max_len`: the field keeps its limit on the app's own `TextEdit`, which never sets one.

use crate::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, text_input};

struct Form {
    code: TextEdit,
}

fn view(s: &Form, _: &mut Cx<Form>) -> El {
    text_input(&s.code, TextStyle::new(14.0, 400.0)).single_line().max_len(4).key("code").size(200.0, 40.0).on_edit(|s: &mut Form| &mut s.code)
}

fn form() -> Runtime<Form> {
    let mut code = TextEdit::new("");
    code.focused = true;
    let mut rt = Runtime::new(Form { code }, view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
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
