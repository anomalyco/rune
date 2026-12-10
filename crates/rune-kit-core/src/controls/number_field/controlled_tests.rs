use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

use super::{NumberField, NumberFieldState};
use crate::Kit;

fn rect_of_suffix<S: 'static>(rt: &Runtime<S>, suffix: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
        .rect
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn type_str<S: 'static>(rt: &mut Runtime<S>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
}

#[test]
fn kit_number_field_alternate_decimal_separator_accepts_comma_formats_dot() {
    struct App {
        nf: NumberFieldState,
        commits: Vec<Option<f64>>,
        commit_texts: Vec<Option<String>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(240.0, 80.0).child(
            NumberField::new(&s.nf)
                .label("Length")
                .decimals(3)
                .step(0.25)
                .alternate_decimal_separator(',')
                .select_all_on_focus(true)
                .on_edit(|a: &mut App| &mut a.nf)
                .on_commit(|a: &mut App, v| a.commits.push(v))
                .on_commit_text(|a: &mut App, t| a.commit_texts.push(t.map(str::to_owned)))
                .build(&k)
                .key("nf"),
        )
    }

    let mut rt = Runtime::new(
        App { nf: NumberFieldState::new(Some(1.0)), commits: vec![], commit_texts: vec![] },
        view,
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Tab focuses and selects "1".
    press_key(&mut rt, Key::Tab);
    assert_eq!(rt.state.nf.edit().selected(), "1");

    // Typing comma decimal replaces selection, keeps live "12,5" while formatting committed text with '.'.
    type_str(&mut rt, "12,5");
    assert_eq!(rt.state.nf.text(), "12,5");
    assert_eq!(rt.state.nf.value(), Some(12.5));
    assert_eq!(rt.state.nf.committed_text(), Some("12.5"));

    // Enter reformats display to canonical '.'.
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.nf.text(), "12.5");
    assert_eq!(rt.state.commits, vec![Some(12.5)]);
    assert_eq!(rt.state.commit_texts, vec![Some("12.5".to_owned())]);

    // Step up formats with '.'.
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.nf.value(), Some(12.75));
    assert_eq!(rt.state.nf.text(), "12.75");
}

#[test]
fn kit_number_field_select_all_vs_pointer_and_modal_autofocus() {
    struct App {
        open: bool,
        plain: NumberFieldState,
        select: NumberFieldState,
        modal_nf: NumberFieldState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut root = col().size(320.0, 200.0).gap(6.0)
            .child(
                NumberField::new(&s.plain)
                    .label("Plain")
                    .on_edit(|a: &mut App| &mut a.plain)
                    .build(&k)
                    .key("plain"),
            )
            .child(
                NumberField::new(&s.select)
                    .label("Select")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.select)
                    .build(&k)
                    .key("select"),
            )
            .child(
                el().key("open_btn")
                    .size(80.0, 28.0)
                    .focusable(true)
                    .hit()
                    .on_press(|a: &mut App| a.open = true),
            );
        if s.open {
            root = root.child(
                col().key("dlg")
                    .size(220.0, 80.0)
                    .modal(true, |a: &mut App| a.open = false)
                    .child(
                        NumberField::new(&s.modal_nf)
                            .label("ModalNum")
                            .autofocus()
                            .select_all_on_focus(true)
                            .on_edit(|a: &mut App| &mut a.modal_nf)
                            .build(&k)
                            .key("modal_nf"),
                    ),
            );
        }
        root
    }

    let mut plain = NumberFieldState::new(Some(1234.5));
    plain.edit_mut().set_caret(2);
    let mut select = NumberFieldState::new(Some(9876.5));
    select.edit_mut().set_caret(1);
    let mut modal_nf = NumberFieldState::new(Some(42.0));
    modal_nf.edit_mut().set_caret(0);

    let mut rt = Runtime::new(
        App { open: false, plain, select, modal_nf },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Default false leaves caret unchanged on Tab.
    press_key(&mut rt, Key::Tab);
    assert_eq!((rt.state.plain.edit().anchor, rt.state.plain.edit().focus), (2, 2));

    // select_all_on_focus(true) selects all on Tab.
    press_key(&mut rt, Key::Tab);
    assert_eq!(rt.state.select.edit().selected(), "9876.5");

    // Shift+Tab away, then pointer click into `select` places caret without selecting all.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let sr = rect_of_suffix(&rt, "select/value/input");
    rt.pointer_move(sr[0] + 2.0, sr[1] + sr[3] * 0.5);
    rt.pointer_down(sr[0] + 2.0, sr[1] + sr[3] * 0.5);
    rt.pointer_up(sr[0] + 2.0, sr[1] + sr[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.select.is_focused());
    assert_eq!(rt.state.select.edit().anchor, rt.state.select.edit().focus);

    // Programmatic Tx::focus after blur selects all.
    rt.update(|_, tx| tx.blur());
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus("select", false));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.select.edit().selected(), "9876.5");

    // Modal autofocus opened via pointer click selects all.
    let btn = rect_of_suffix(&rt, "open_btn");
    rt.pointer_move(btn[0] + 10.0, btn[1] + 10.0);
    rt.pointer_down(btn[0] + 10.0, btn[1] + 10.0);
    rt.pointer_up(btn[0] + 10.0, btn[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.modal_nf.is_focused());
    assert_eq!(rt.state.modal_nf.edit().selected(), "42");
}

#[test]
fn kit_number_field_controlled_value_and_text_end_to_end() {
    struct App {
        val_state: NumberFieldState,
        val_model: Option<f64>,
        txt_state: NumberFieldState,
        txt_model: Option<String>,
        accept: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(280.0, 140.0).gap(8.0)
            .child(
                NumberField::new(&s.val_state)
                    .label("Opacity")
                    .range(0.0..=100.0)
                    .step(5.0)
                    .stepper(true)
                    .controlled_value(s.val_model)
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.val_state)
                    .on_commit(|a: &mut App, v| {
                        if a.accept {
                            a.val_model = v;
                        }
                    })
                    .build(&k)
                    .key("val"),
            )
            .child(
                NumberField::new(&s.txt_state)
                    .label("Precise")
                    .decimals(2)
                    .controlled_text(s.txt_model.as_deref())
                    .on_edit(|a: &mut App| &mut a.txt_state)
                    .on_commit_text(|a: &mut App, t| a.txt_model = t.map(str::to_owned))
                    .build(&k)
                    .key("txt"),
            )
    }

    let mut rt = Runtime::new(
        App {
            val_state: NumberFieldState::empty(),
            val_model: Some(50.0),
            txt_state: NumberFieldState::empty(),
            txt_model: Some("3.140".to_owned()),
            accept: true,
        },
        view,
        (280.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Stepper increment while unfocused syncs from controlled 50 -> 55.
    let inc = rect_of_suffix(&rt, "val/stepper/increment");
    rt.pointer_move(inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.pointer_down(inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.pointer_up(inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.val_model, Some(55.0));

    // External model change while unfocused; Tab syncs and selects "80".
    rt.update(|s, _| s.val_model = Some(80.0));
    rt.frame(1.0 / 60.0);
    press_key(&mut rt, Key::Tab);
    assert_eq!(rt.state.val_state.text(), "80");
    assert_eq!(rt.state.val_state.edit().selected(), "80");

    // Edit draft preserved across external model update while focused.
    type_str(&mut rt, "12");
    rt.update(|s, _| {
        s.accept = false;
        s.val_model = Some(75.0);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.val_state.text(), "12");

    // Pointer click into unfocused controlled_text field syncs verbatim "3.140" and places caret.
    let tr = rect_of_suffix(&rt, "txt/value/input");
    rt.pointer_move(tr[0] + 2.0, tr[1] + tr[3] * 0.5);
    rt.pointer_down(tr[0] + 2.0, tr[1] + tr[3] * 0.5);
    rt.pointer_up(tr[0] + 2.0, tr[1] + tr[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.val_state.is_focused());
    assert!(rt.state.txt_state.is_focused());
    assert_eq!(rt.state.txt_state.text(), "3.140");
    assert_eq!(rt.state.txt_state.edit().anchor, rt.state.txt_state.edit().focus);

    // Focusing `val` again after rejected commit lazily syncs back to canonical 75.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.val_state.text(), "75");
    assert_eq!(rt.state.val_state.edit().selected(), "75");
}
