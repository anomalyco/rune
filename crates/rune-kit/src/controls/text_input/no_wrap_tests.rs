use rune::{Cx, El, Env, Runtime, TextEdit, col};

use crate::Kit;

use super::{TextArea, TextField, TextInput};

fn find_path<S: 'static>(rt: &Runtime<S>, suffix: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
}

#[test]
fn text_area_and_kit_fields_forward_no_wrap_ranges() {
    const CONTENT: &str = "- https://example.com/a/very/long/path/without/spaces/0123456789";

    struct State {
        plain: TextEdit,
        one: TextEdit,
        many: TextEdit,
        single: TextEdit,
        field: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(
                TextArea::new(&s.plain)
                    .width(Some(180.0))
                    .rows(3)
                    .wrap_anywhere()
                    .on_edit(|s: &mut State| &mut s.plain)
                    .build(&k)
                    .key("plain"),
            )
            .child(
                TextArea::new(&s.one)
                    .width(Some(180.0))
                    .rows(3)
                    .wrap_anywhere()
                    .no_wrap_range(0..3)
                    .on_edit(|s: &mut State| &mut s.one)
                    .build(&k)
                    .key("one"),
            )
            .child(
                TextArea::new(&s.many)
                    .width(Some(180.0))
                    .rows(3)
                    .wrap_anywhere()
                    .no_wrap_ranges([0..3])
                    .on_edit(|s: &mut State| &mut s.many)
                    .build(&k)
                    .key("many"),
            )
            .child(
                TextInput::new(&s.single)
                    .width(Some(180.0))
                    .no_wrap_range(0..3)
                    .no_wrap_ranges([3..6])
                    .on_edit(|s: &mut State| &mut s.single)
                    .build(&k)
                    .key("single"),
            )
            .child(
                TextField::new("Link", &s.field)
                    .multiline()
                    .no_wrap_range(0..3)
                    .no_wrap_ranges([3..6])
                    .on_edit(|s: &mut State| &mut s.field)
                    .build(&k)
                    .key("field"),
            )
    }

    let mut rt = Runtime::new(
        State {
            plain: TextEdit::new(CONTENT),
            one: TextEdit::new(CONTENT),
            many: TextEdit::new(CONTENT),
            single: TextEdit::new(CONTENT),
            field: TextEdit::new(CONTENT),
        },
        view,
        (260.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Baseline TextArea breaks after "- ", so the right edge of row 0 hits at or before byte 2.
    let plain_info = find_path(&rt, "plain/input");
    let plain_r = plain_info.rect;
    let plain_hit = rt.text_offset_at(&plain_info.path, plain_r[0] + plain_r[2] - 4.0, plain_r[1] + 6.0).unwrap();
    assert!(plain_hit <= 2, "baseline TextArea row 0 should break after '- ': {plain_hit}");

    // TextArea with no_wrap_range(0..3) and no_wrap_ranges([0..3]) keeps "- h" on row 0.
    for suffix in ["one/input", "many/input"] {
        let info = find_path(&rt, suffix);
        let r = info.rect;
        let hit = rt.text_offset_at(&info.path, r[0] + r[2] - 4.0, r[1] + 6.0).unwrap();
        assert!(hit > 3, "{suffix}: no_wrap_range(0..3) must keep '- h' together on row 0: {hit}");
    }
}
