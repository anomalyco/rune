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
    let tree = rt.accessibility_tree();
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