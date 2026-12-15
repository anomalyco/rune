use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use crate::{DecimalSymbols, Kit, NumberField, NumberFieldState};

#[test]
fn kit_number_field_locale_and_decimal_symbols_group_on_commit() {
    struct App {
        de: NumberFieldState,
        custom: NumberFieldState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(12.0)
            .gap(12.0)
            .child(
                NumberField::new(&s.de)
                    .label("Amount")
                    .locale("de-DE")
                    .decimals(2)
                    .controlled_value(Some(12_345.5))
                    .on_edit(|s: &mut App| &mut s.de)
                    .build(&k),
            )
            .child(
                NumberField::new(&s.custom)
                    .label("Custom")
                    .decimal_symbols(DecimalSymbols::new('.', Some('\'')))
                    .on_edit(|s: &mut App| &mut s.custom)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        App {
            de: NumberFieldState::empty(),
            custom: NumberFieldState::new(Some(9999.0)),
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Idle controlled sync formats with de-DE grouping and decimal symbols.
    let tree = rt.accessibility_json();
    let tree_json = tree.to_string();
    assert!(tree_json.contains("12.345,5"), "expected grouped de-DE value in a11y tree: {tree_json}");

    // Stepping custom field formats with configured grouping symbol.
    let inputs: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref() == Some("input"))
        .collect();
    assert_eq!(inputs.len(), 2);
    let r = inputs[1].rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.custom.value(), Some(10_000.0));
    assert_eq!(rt.state.custom.text(), "10'000");
}

#[test]
fn kit_number_field_pristine_value_under_de_de_never_corrupts_on_step_or_commit() {
    struct App {
        step_field: NumberFieldState,
        commit_field: NumberFieldState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(12.0)
            .gap(12.0)
            .child(
                NumberField::new(&s.step_field)
                    .label("Step DE")
                    .locale("de-DE")
                    .decimals(2)
                    .on_edit(|s: &mut App| &mut s.step_field)
                    .build(&k),
            )
            .child(
                NumberField::new(&s.commit_field)
                    .label("Commit DE")
                    .locale("de-DE")
                    .decimals(2)
                    .on_edit(|s: &mut App| &mut s.commit_field)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        App {
            step_field: NumberFieldState::new(Some(1.5)),
            commit_field: NumberFieldState::new(Some(1.5)),
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Unfocused display already shows localized "1,5", never raw ASCII "1.5".
    let tree_json = rt.accessibility_json().to_string();
    assert!(tree_json.contains("1,5"), "expected localized 1,5: {tree_json}");

    let inputs: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref() == Some("input"))
        .collect();
    assert_eq!(inputs.len(), 2);

    // Pressing ArrowUp on pristine 1.5 in de-DE produces 2.5 ("2,5"), NEVER 16!
    let r0 = inputs[0].rect;
    rt.pointer_down(r0[0] + r0[2] * 0.5, r0[1] + r0[3] * 0.5);
    rt.pointer_up(r0[0] + r0[2] * 0.5, r0[1] + r0[3] * 0.5);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.step_field.value(), Some(2.5));
    assert_eq!(rt.state.step_field.text(), "2,5");

    // Committing untouched pristine 1.5 in de-DE produces 1.5 ("1,5"), NEVER 15!
    let r1 = inputs[1].rect;
    rt.pointer_down(r1[0] + r1[2] * 0.5, r1[1] + r1[3] * 0.5);
    rt.pointer_up(r1[0] + r1[2] * 0.5, r1[1] + r1[3] * 0.5);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.commit_field.value(), Some(1.5));
    assert_eq!(rt.state.commit_field.text(), "1,5");
}