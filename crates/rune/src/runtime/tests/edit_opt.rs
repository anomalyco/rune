//! Tests for fallible edit lenses (`El::on_edit_opt`, `EditLens::new_opt`,
//! `EditLens::from_erased_opt`, `EditLens::try_call`, and `edit_access_opt`).

use std::rc::Rc;

use super::*;
use crate::runtime::input::field_menu::EditAction;
use crate::states::{StateAccess, States};
use crate::{
    Cx, EditLens, El, Env, Ime, Key, KeyEvent, Mods, PointerButton, Runtime, TextEdit, TextStyle,
    col, edit_access_opt, el, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(18.0)
}

fn k(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn cmd(c: char) -> KeyEvent {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: mac, ctrl: !mac, ..Mods::default() } }
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element with key {key:?}"))
        .rect
}

fn path_of<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no node with key {key:?}"))
        .path
        .to_string()
}

struct Dialog {
    rows: Vec<TextEdit>,
}

struct App {
    dialog: Option<Dialog>,
    other: TextEdit,
    spare: TextEdit,
    changes: usize,
    selections: usize,
    submits: usize,
    input_keys: usize,
    input_presses: usize,
    input_pastes: usize,
    input_copies: usize,
    declines: usize,
    close_on_change: bool,
    close_on_paste: bool,
    close_on_copy: bool,
}

impl App {
    fn with_rows(rows: Vec<TextEdit>) -> Self {
        Self {
            dialog: Some(Dialog { rows }),
            other: TextEdit::new("stay"),
            spare: TextEdit::new("untouched"),
            changes: 0,
            selections: 0,
            submits: 0,
            input_keys: 0,
            input_presses: 0,
            input_pastes: 0,
            input_copies: 0,
            declines: 0,
            close_on_change: false,
            close_on_paste: false,
            close_on_copy: false,
        }
    }
}

fn dialog_view(s: &App, _: &mut Cx<App>) -> El {
    let mut root = col().size(320.0, 240.0);
    if let Some(d) = &s.dialog {
        for (i, row_edit) in d.rows.iter().enumerate() {
            root = root.child(
                text_input(row_edit, style())
                    .key(format!("row-{i}"))
                    .size(200.0, 28.0)
                    .max_len(64)
                    .on_edit_opt(edit_access_opt(move |s: &mut App| {
                        if s.dialog.as_ref().is_some_and(|d| i < d.rows.len()) {
                            s.dialog.as_mut().and_then(|d| d.rows.get_mut(i))
                        } else {
                            s.declines += 1;
                            None
                        }
                    }))
                    .on_input_change(|s: &mut App, _| {
                        s.changes += 1;
                        if s.close_on_change {
                            s.dialog = None;
                        }
                    })
                    .on_input_selection(|s: &mut App, _| s.selections += 1)
                    .on_submit(|s: &mut App, _| s.submits += 1)
                    .on_input_key(|s: &mut App, _, _| {
                        s.input_keys += 1;
                        false
                    })
                    .on_input_press(|s: &mut App, _, _| {
                        s.input_presses += 1;
                        false
                    })
                    .on_input_paste(|s: &mut App, _, _| {
                        s.input_pastes += 1;
                        if s.close_on_paste {
                            s.dialog = None;
                        }
                        false
                    })
                    .on_input_copy(|s: &mut App, _, _| {
                        s.input_copies += 1;
                        if s.close_on_copy {
                            s.dialog = None;
                        }
                        None
                    }),
            );
        }
    }
    root.child(
        text_input(&s.other, style())
            .key("other")
            .size(200.0, 28.0)
            .on_edit(|s: &mut App| &mut s.other),
    )
    .child(
        el().key("close")
            .size(40.0, 24.0)
            .on_press(|s: &mut App| s.dialog = None),
    )
    .child(
        el().key("pop")
            .size(40.0, 24.0)
            .on_press(|s: &mut App| {
                if let Some(d) = &mut s.dialog {
                    d.rows.pop();
                }
            }),
    )
}

#[test]
fn on_edit_opt_edits_normally_when_some() {
    let mut e = TextEdit::new("hi");
    e.set_caret(2);
    let mut rt = Runtime::new(App::with_rows(vec![e]), dialog_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let r = rect_of(&rt, "row-0");
    rt.pointer_down(r[0] + r[2] - 4.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] - 4.0, r[1] + r[3] * 0.5);
    rt.key(k(Key::Text("!".into())));
    rt.paste(" ok");
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.ime(Ime::Commit("か".into()));
    rt.key(k(Key::Backspace));
    rt.key(k(Key::Enter));
    rt.frame(0.0);

    let row = &rt.state.dialog.as_ref().unwrap().rows[0];
    assert_eq!(row.text, "hi! ok");
    assert!(row.focused);
    assert!(rt.state.changes >= 3);
    assert_eq!(rt.state.submits, 1);
    assert_eq!(rt.state.input_presses, 1);
    assert_eq!(rt.state.input_pastes, 1);
    assert_eq!(rt.state.spare.text, "untouched");
    assert!(!rt.state.spare.focused);
}

#[test]
fn on_edit_opt_drops_same_turn_events_when_dialog_closes() {
    let mut e = TextEdit::new("hello");
    e.focused = true;
    e.set_selection(0, 5);
    let mut rt = Runtime::new(App::with_rows(vec![e]), dialog_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let r = rect_of(&rt, "row-0");
    let other_r = rect_of(&rt, "other");

    // Drop the dialog without rebuilding yet so every edit event actually hits the stale lens.
    rt.state.dialog = None;
    rt.key(k(Key::Text("x".into())));
    rt.key(k(Key::Backspace));
    rt.key(k(Key::Left));
    rt.key(cmd('a'));
    rt.key(cmd('c'));
    rt.key(cmd('x'));
    rt.key(k(Key::Enter));
    rt.paste("dropped");
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.ime(Ime::Commit("か".into()));
    rt.pointer_down(r[0] + 8.0, r[1] + r[3] * 0.5);
    rt.pointer_move(r[0] + 40.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 40.0, r[1] + r[3] * 0.5);
    rt.secondary_down(r[0] + 8.0, r[1] + r[3] * 0.5);
    rt.secondary_up(r[0] + 8.0, r[1] + r[3] * 0.5);
    // Focus transfer to another live field blurs the gone field safely.
    rt.pointer_down(other_r[0] + 8.0, other_r[1] + other_r[3] * 0.5);
    rt.pointer_up(other_r[0] + 8.0, other_r[1] + other_r[3] * 0.5);
    rt.frame(0.0);

    assert!(rt.state.dialog.is_none());
    assert!(rt.state.declines > 0, "stale edit events must have consulted the fallible lens");
    assert_eq!(rt.state.changes, 0);
    assert_eq!(rt.state.selections, 0);
    assert_eq!(rt.state.submits, 0);
    assert_eq!(rt.state.input_keys, 0);
    assert_eq!(rt.state.input_presses, 0);
    assert_eq!(rt.state.input_pastes, 0);
    assert_eq!(rt.state.input_copies, 0);
    assert_eq!(rt.state.spare.text, "untouched");
    assert!(!rt.state.spare.focused);
    assert!(rt.state.other.focused);
}

#[test]
fn on_edit_opt_drops_events_after_row_removal_without_mutating_sibling() {
    let row0 = TextEdit::new("keep");
    let mut row1 = TextEdit::new("gone");
    row1.focused = true;
    let mut rt = Runtime::new(
        App::with_rows(vec![row0, row1]),
        dialog_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let r1 = rect_of(&rt, "row-1");
    let pop_path = path_of(&rt, "pop");
    // Same-turn handler pops row 1 before non-routed pointer click and subsequent edit actions.
    rt.frame.queue.push(Action::Press(pop_path, PointerButton::Primary, false, None, 0));
    rt.pointer_down(r1[0] + 8.0, r1[1] + r1[3] * 0.5);
    rt.pointer_up(r1[0] + 8.0, r1[1] + r1[3] * 0.5);
    rt.key(k(Key::Text("z".into())));
    rt.paste("nope");
    rt.ime(Ime::Commit("あ".into()));
    rt.frame(0.0);
    assert!(rt.state.declines > 0, "same-turn pointer click must have seen None from row-1 lens");

    let rows = &rt.state.dialog.as_ref().unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "keep");
    assert!(!rows[0].focused);
    assert_eq!(rt.state.changes, 0);
    assert_eq!(rt.state.spare.text, "untouched");
}

#[test]
fn on_edit_opt_handles_removal_inside_change_paste_and_copy_hooks() {
    // 1. Dialog closed inside `on_input_change` (with `max_len` active).
    let mut e = TextEdit::new("a");
    e.focused = true;
    let mut app = App::with_rows(vec![e]);
    app.close_on_change = true;
    let mut rt = Runtime::new(app, dialog_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(k(Key::Text("b".into())));
    rt.frame(0.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.changes, 1);

    // 2. Dialog closed inside `on_input_paste` returning `false`.
    let mut e = TextEdit::new("a");
    e.focused = true;
    let mut app = App::with_rows(vec![e]);
    app.close_on_paste = true;
    let mut rt = Runtime::new(app, dialog_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.paste("xyz");
    rt.frame(0.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.input_pastes, 1);

    // 3. Dialog closed inside `on_input_copy` on cut (`Cmd+X`) returning `None`.
    let mut e = TextEdit::new("abc");
    e.focused = true;
    e.set_selection(0, 3);
    let mut app = App::with_rows(vec![e]);
    app.close_on_copy = true;
    let mut rt = Runtime::new(app, dialog_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(cmd('x'));
    rt.frame(0.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.input_copies, 1);
}

#[test]
fn on_edit_opt_clicks_and_a11y_do_not_steal_focus_when_none() {
    let mut app = App::with_rows(vec![TextEdit::new("ephemeral")]);
    app.other.focused = true;
    let mut rt = Runtime::new(app, dialog_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let other_path = path_of(&rt, "other");
    let row_rect = rect_of(&rt, "row-0");
    assert_eq!(rt.kbd.focus.path(), Some(other_path.as_str()));

    // Drop the dialog before rebuilding so `row-0` is still in the committed tree, then poke it.
    rt.state.dialog = None;
    rt.pointer_down(row_rect[0] + 10.0, row_rect[1] + row_rect[3] * 0.5);
    rt.pointer_up(row_rect[0] + 10.0, row_rect[1] + row_rect[3] * 0.5);
    rt.secondary_down(row_rect[0] + 10.0, row_rect[1] + row_rect[3] * 0.5);
    rt.secondary_up(row_rect[0] + 10.0, row_rect[1] + row_rect[3] * 0.5);
    assert!(rt.accessibility_action(
        "row-0",
        rune_a11y::Action::SetValue,
        Some(rune_a11y::ActionData::Value("should-drop".into())),
    ));
    rt.frame(0.0);

    assert_eq!(rt.kbd.focus.path(), Some(other_path.as_str()));
    assert!(rt.state.other.focused);
    assert_eq!(rt.state.other.text, "stay");
    assert_eq!(rt.state.changes, 0);
}

#[test]
fn on_edit_opt_edit_actions_report_false_when_focused_target_is_gone() {
    let mut e = TextEdit::new("abc");
    e.focused = true;
    e.set_selection(0, 3);
    let mut rt = Runtime::new(App::with_rows(vec![e]), dialog_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.can_perform_edit_action(EditAction::Copy));
    assert!(rt.can_perform_edit_action(EditAction::Cut));
    assert!(rt.can_perform_edit_action(EditAction::SelectAll));

    rt.state.dialog = None;
    assert!(!rt.can_perform_edit_action(EditAction::Copy));
    assert!(!rt.can_perform_edit_action(EditAction::Cut));
    assert!(!rt.can_perform_edit_action(EditAction::SelectAll));
    assert!(!rt.can_perform_edit_action(EditAction::Undo));
    assert!(!rt.can_perform_edit_action(EditAction::Redo));
}

#[test]
fn edit_lens_new_opt_and_from_erased_opt_size_and_calls() {
    assert_eq!(size_of::<EditLens>(), size_of::<Rc<dyn Fn()>>());

    struct S {
        slot: Option<TextEdit>,
        snapshot: TextEdit,
    }
    let lens = EditLens::new_opt(|s: &mut S| s.slot.as_mut());
    let erased = EditLens::from_erased_opt(|sa| sa.downcast::<S>().slot.as_mut());

    let mut s = S { slot: Some(TextEdit::new("a")), snapshot: TextEdit::new("a") };
    lens.try_call(StateAccess::new(States::one(&mut s))).unwrap().insert("b");
    erased.try_call(StateAccess::new(States::one(&mut s))).unwrap().insert("c");
    assert_eq!(s.slot.as_ref().unwrap().text, "abc");

    s.slot = None;
    assert!(lens.try_call(StateAccess::new(States::one(&mut s))).is_none());
    assert!(erased.try_call(StateAccess::new(States::one(&mut s))).is_none());

    // End-to-end via `El::on_edit_handler` with a fallible `EditLens`.
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let shown = s.slot.as_ref().unwrap_or(&s.snapshot);
        text_input(shown, style())
            .key("f")
            .size(160.0, 28.0)
            .on_edit_handler(EditLens::new_opt(|s: &mut S| s.slot.as_mut()))
    }
    let mut live = TextEdit::new("hi");
    live.focused = true;
    live.set_caret(2);
    let mut rt = Runtime::new(
        S { slot: Some(live), snapshot: TextEdit::new("hi") },
        view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(k(Key::Text("!".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.slot.as_ref().unwrap().text, "hi!");

    rt.state.slot = None;
    rt.key(k(Key::Text("?".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.snapshot.text, "hi");
    assert!(!rt.state.snapshot.focused);

    // Reappearing target re-syncs focus cleanly when re-focused because the declined sync was not cached.
    rt.update(|s, tx| {
        s.slot = Some(TextEdit::new("back"));
        tx.focus("f", false);
    });
    rt.frame(0.0);
    assert!(rt.state.slot.as_ref().unwrap().focused);

    // Focus acquired while initially `None` also syncs once `Some` appears and is re-focused.
    let mut rt2 = Runtime::new(
        S { slot: None, snapshot: TextEdit::new("idle") },
        view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    let f_path = path_of(&rt2, "f");
    rt2.update(move |_, tx| tx.focus(&f_path, false));
    rt2.frame(0.0);
    assert!(!rt2.state.snapshot.focused);
    rt2.update(|s, tx| {
        s.slot = Some(TextEdit::new("appeared"));
        tx.focus("f", false);
    });
    rt2.frame(0.0);
    assert!(rt2.state.slot.as_ref().unwrap().focused);
}

#[test]
#[should_panic(expected = "try_call")]
fn edit_lens_call_panics_when_fallible_returns_none() {
    struct S {
        slot: Option<TextEdit>,
    }
    let lens = EditLens::new_opt(|s: &mut S| s.slot.as_mut());
    let mut s = S { slot: None };
    let _edit = lens.call(StateAccess::new(States::one(&mut s)));
}

#[test]
fn stale_view_skips_removed_field_on_edit_for_history_and_edit_actions() {
    #[derive(Default)]
    struct State {
        rename: Option<TextEdit>,
        other: TextEdit,
        show_other: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(300.0, 300.0);
        if let Some(edit) = &s.rename {
            root = root.child(
                text_input(edit, style())
                    .key("field")
                    .size(120.0, 30.0)
                    .on_edit(|s: &mut State| {
                        s.rename.as_mut().expect("the field shows only while renaming")
                    }),
            );
        }
        if s.show_other {
            root = root.child(
                text_input(&s.other, style())
                    .key("other")
                    .size(120.0, 30.0)
                    .on_edit(|s: &mut State| &mut s.other),
            );
        }
        root
    }

    fn history(rt: &mut Runtime<State>) -> Option<(bool, bool)> {
        let (core, mut app) = rt.split_mut();
        core.focused_edit_history(&mut app)
    }

    let mut other = TextEdit::default();
    other.insert("kept");
    let mut rt = Runtime::new(
        State { rename: Some(TextEdit::default()), other, show_other: false, tick: 0 },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    assert_eq!(history(&mut rt), Some((false, false)));

    // Typing updates undo history once the frame commits.
    rt.key(k(Key::Text("hello".into())));
    rt.frame(0.0);
    assert_eq!(history(&mut rt), Some((true, false)));
    assert!(rt.can_perform_edit_action(EditAction::Undo));
    assert!(!rt.can_perform_edit_action(EditAction::Redo));
    assert!(rt.can_perform_edit_action(EditAction::SelectAll));

    // A pure out-of-frame SelectAll still updates availability immediately before the next frame.
    assert!(rt.perform_edit_action(EditAction::SelectAll));
    assert!(rt.can_perform_edit_action(EditAction::Copy));
    assert!(rt.can_perform_edit_action(EditAction::Cut));
    rt.frame(0.0);

    // An unrelated update while the field stays present restores its undo state after rebuild.
    rt.update(|s, _| s.tick += 1);
    assert!(rt.core().committed_view_stale());
    assert!(rt.core().focused_edit_state_stale());
    assert_eq!(history(&mut rt), None);
    rt.frame(0.0);
    assert!(!rt.core().committed_view_stale());
    assert_eq!(history(&mut rt), Some((true, false)));

    // Removing the focused field outside a frame must never invoke its stale `on_edit` accessor.
    rt.update(|s, _| s.rename = None);
    assert!(rt.core().committed_view_stale());
    assert!(rt.core().focused_edit_state_stale());
    assert_eq!(history(&mut rt), None);
    for action in [
        EditAction::Copy,
        EditAction::Cut,
        EditAction::SelectAll,
        EditAction::Undo,
        EditAction::Redo,
    ] {
        assert!(!rt.can_perform_edit_action(action), "{action:?} should be skipped while stale");
        assert!(!rt.perform_edit_action(action), "{action:?} should not run while stale");
    }
    rt.frame(0.0);
    assert!(!rt.core().committed_view_stale());
    assert_eq!(history(&mut rt), None);

    // Removing the focused field when a sibling field exists and receives focus reports the new
    // field's undo history after rebuild.
    rt.update(|s, tx| {
        s.rename = Some(TextEdit::default());
        s.show_other = true;
        tx.focus("field", false);
    });
    rt.frame(0.0);
    assert_eq!(history(&mut rt), Some((false, false)));

    rt.update(|s, tx| {
        s.rename = None;
        tx.focus("other", false);
    });
    assert_eq!(history(&mut rt), None);
    rt.frame(0.0);
    let other_path = path_of(&rt, "other");
    assert_eq!(rt.kbd.focus.path(), Some(other_path.as_str()));
    assert_eq!(history(&mut rt), Some((true, false)));
}

#[test]
fn stale_retained_region_skips_removed_field_on_edit() {
    struct State {
        region: crate::RetainedRegion,
        rename: Option<TextEdit>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 120.0).child(
            s.region
                .view("r", |s: &State, _: &mut Cx<State>| {
                    let mut box_el = col().size(200.0, 40.0);
                    if let Some(edit) = &s.rename {
                        box_el = box_el.child(
                            text_input(edit, style())
                                .key("field")
                                .size(120.0, 30.0)
                                .on_edit(|s: &mut State| {
                                    s.rename.as_mut().expect("retained field removed")
                                }),
                        );
                    }
                    box_el
                })
                .size(200.0, 40.0),
        )
    }

    let mut rt = Runtime::new(
        State { region: crate::RetainedRegion::new(), rename: Some(TextEdit::new("abc")) },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);

    rt.update_retained(|s, _| {
        s.rename = None;
        s.region.invalidate();
    });
    assert!(rt.core().focused_edit_state_stale());
    let hist = {
        let (core, mut app) = rt.split_mut();
        core.focused_edit_history(&mut app)
    };
    assert_eq!(hist, None);
    assert!(!rt.can_perform_edit_action(EditAction::SelectAll));
    assert!(!rt.can_perform_edit_action(EditAction::Undo));

    rt.frame(0.0);
    assert!(!rt.core().focused_edit_state_stale());
    let hist = {
        let (core, mut app) = rt.split_mut();
        core.focused_edit_history(&mut app)
    };
    assert_eq!(hist, None);
}

#[test]
fn perform_edit_action_with_selection_callback_guards_subsequent_queries() {
    struct State {
        rename: Option<TextEdit>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(240.0, 80.0);
        if let Some(edit) = &s.rename {
            root = root.child(
                text_input(edit, style())
                    .key("field")
                    .size(160.0, 30.0)
                    .on_edit(|s: &mut State| {
                        s.rename.as_mut().expect("field removed by on_input_selection")
                    })
                    .on_input_selection(|s: &mut State, _| {
                        s.rename = None;
                    }),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { rename: Some(TextEdit::new("hello")) },
        view,
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);

    assert!(rt.perform_edit_action(EditAction::SelectAll));
    assert!(rt.state.rename.is_none());
    assert!(rt.core().focused_edit_state_stale());
    assert!(!rt.can_perform_edit_action(EditAction::Copy));
    let hist = {
        let (core, mut app) = rt.split_mut();
        core.focused_edit_history(&mut app)
    };
    assert_eq!(hist, None);
    rt.frame(0.0);
    assert!(!rt.core().committed_view_stale());
}
