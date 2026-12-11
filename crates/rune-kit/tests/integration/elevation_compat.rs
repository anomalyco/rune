use rune::Shadow;
use rune_kit::Elevation;

// Every public field at 17e36cb, set on a default: an app building its own elevation keeps
// compiling as fields are added. Elevation can't be a struct literal outside rune-kit since the
// fields' own shadow (`Elevation::with_input`) is private.
fn legacy_elevation(ring: Shadow) -> Elevation {
    let mut e = Elevation::default();
    e.raised = vec![ring];
    e.floating = vec![ring];
    e.overlay = vec![ring];
    e.button_neutral = vec![ring];
    e.button_contrast = vec![];
    e.elements = vec![];
    e.switch_off = vec![];
    e.switch_on = vec![];
    e.md = vec![];
    e.knob = vec![];
    e
}

#[test]
fn legacy_elevation_default_field_assignment_compiles() {
    let ring = Shadow { spread: 0.5, ..Shadow::default() };
    let e = legacy_elevation(ring);
    assert_eq!(e.raised.len(), 1);
    assert_eq!(e.input(), &[ring]);
    let cleared = e.clone().with_input(vec![]);
    assert_eq!(cleared.input(), &[] as &[Shadow]);
    let custom = e.with_input(vec![ring, ring]);
    assert_eq!(custom.input(), &[ring, ring]);
}

#[test]
fn text_input_with_empty_input_elevation_emits_no_box_shadow() {
    use rune::render::{KIND_INSET, KIND_SHADOW};
    use rune::{Cx, El, Env, Runtime, TextEdit, col};
    use rune_kit::{Kit, TextInput};

    struct State {
        kit: Kit,
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().padding(16.0).child(TextInput::new(&s.edit).build(&s.kit).key("field"))
    }

    let mut kit = Kit::neutral(true);
    assert!(!kit.elevation.button_neutral.is_empty());
    kit.elevation = kit.elevation.with_input(vec![]);
    assert!(kit.elevation.input().is_empty());

    let mut rt = Runtime::new(
        State { kit, edit: TextEdit::new("") },
        view,
        (320.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.presented_pose("field").unwrap().shadows().is_empty());
    assert!(!rt.instances.iter().any(|i| i.params[1] == KIND_SHADOW || i.params[1] == KIND_INSET));
}
