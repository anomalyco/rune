use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col};

#[cfg(feature = "code-editor")]
use crate::CodeEditor;
#[cfg(feature = "extra-widgets")]
use crate::FindBar;
use crate::{
    Kit, NumberField, NumberFieldState, TextArea, TextField, TextInput, TimeField, TimeFieldState,
    headless,
};

#[derive(Clone, Copy, Debug)]
enum Builder {
    TextInput,
    TextArea,
    TextField,
    NumberField,
    HeadlessTextField,
    #[cfg(feature = "extra-widgets")]
    FindBar,
    #[cfg(feature = "code-editor")]
    CodeEditor,
}

#[test]
fn kit_field_builders_forward_drag_selection_and_accepts_text_drop() {
    struct State {
        kind: Builder,
        drag_sel: bool,
        accept_drop: bool,
        edit: TextEdit,
        num: NumberFieldState,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let child = match s.kind {
            Builder::TextInput => TextInput::new(&s.edit)
                .drag_selection(s.drag_sel)
                .accepts_text_drop(s.accept_drop)
                .on_edit(|a: &mut State| &mut a.edit)
                .build(&k),
            Builder::TextArea => TextArea::new(&s.edit)
                .drag_selection(s.drag_sel)
                .accepts_text_drop(s.accept_drop)
                .on_edit(|a: &mut State| &mut a.edit)
                .build(&k),
            Builder::TextField => TextField::new("Name", &s.edit)
                .drag_selection(s.drag_sel)
                .accepts_text_drop(s.accept_drop)
                .on_edit(|a: &mut State| &mut a.edit)
                .build(&k),
            Builder::NumberField => NumberField::new(&s.num)
                .drag_selection(s.drag_sel)
                .accepts_text_drop(s.accept_drop)
                .on_edit(|a: &mut State| &mut a.num)
                .build(&k),
            Builder::HeadlessTextField => {
                headless::TextField::input(&s.edit, TextStyle::new(14.0, 400.0))
                    .drag_selection(s.drag_sel)
                    .accepts_text_drop(s.accept_drop)
                    .on_edit(|a: &mut State| &mut a.edit)
                    .build()
            }
            #[cfg(feature = "extra-widgets")]
            Builder::FindBar => FindBar::new(&s.edit)
                .drag_selection(s.drag_sel)
                .accepts_text_drop(s.accept_drop)
                .on_edit(|a: &mut State| &mut a.edit)
                .build(&k),
            #[cfg(feature = "code-editor")]
            Builder::CodeEditor => CodeEditor::new(&s.edit)
                .drag_selection(s.drag_sel)
                .accepts_text_drop(s.accept_drop)
                .on_edit(|a: &mut State| &mut a.edit)
                .build(&k),
        };
        col().size(360.0, 120.0).child(child)
    }

    let builders = [
        Builder::TextInput,
        Builder::TextArea,
        Builder::TextField,
        Builder::NumberField,
        Builder::HeadlessTextField,
        #[cfg(feature = "extra-widgets")]
        Builder::FindBar,
        #[cfg(feature = "code-editor")]
        Builder::CodeEditor,
    ];

    let mut rt = Runtime::new(
        State {
            kind: Builder::TextInput,
            drag_sel: true,
            accept_drop: true,
            edit: TextEdit::new("hello"),
            num: NumberFieldState::new(Some(12.0)),
        },
        view,
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_os_drag(true);

    for kind in builders {
        for (drag_sel, accept_drop) in [(true, true), (true, false), (false, false), (false, true)]
        {
            rt.update(|s, _| {
                s.kind = kind;
                s.drag_sel = drag_sel;
                s.accept_drop = accept_drop;
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rt.core().has_drag_out(),
                drag_sel,
                "{kind:?} drag_selection({drag_sel})"
            );
            assert_eq!(
                rt.core().has_drop_targets(),
                accept_drop,
                "{kind:?} accepts_text_drop({accept_drop})"
            );
        }
    }

    // Window/runtime-level opt-out disables built-in drag-and-drop across all kit fields at once.
    rt.update(|s, _| {
        s.kind = Builder::TextInput;
        s.drag_sel = true;
        s.accept_drop = true;
    });
    rt.frame(1.0 / 60.0);
    rt.set_text_drag_and_drop(false);
    assert!(!rt.core().has_drag_out());
    assert!(!rt.core().has_drop_targets());
}

#[test]
fn segmented_time_field_mounts_no_text_drop_or_drag_targets() {
    struct State {
        time: TimeFieldState,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        col().size(240.0, 80.0).child(
            TimeField::new(&s.time)
                .on_edit(|a: &mut State| &mut a.time)
                .build(&k),
        )
    }

    let mut rt = Runtime::new(
        State { time: TimeFieldState::new(None) },
        view,
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.set_os_drag(true);
    rt.frame(0.0);
    assert!(!rt.core().has_drag_out());
    assert!(!rt.core().has_drop_targets());
}
