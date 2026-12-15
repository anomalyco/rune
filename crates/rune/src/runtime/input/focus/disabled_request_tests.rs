//! A hard-disabled field must not take focus, however its model asks for it.

use super::*;
use crate::{GrowthSpec, ScrollSpec, col, el, text_input, TextEdit, TextStyle};

#[derive(Default)]
struct Form { edit: TextEdit, asked: bool }

fn view(s: &Form, _: &mut Cx<Form>) -> El {
    let field = text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("off").size(200.0, 40.0)
        .disabled(true)
        .on_edit(|s: &mut Form| &mut s.edit);
    let root = col().key("root").size(200.0, 100.0)
        .child(field)
        .child(el().key("first").size(40.0, 30.0).focusable(true).role("button"));
    if s.asked { root.child(el().key("spacer").size(10.0, 10.0)) } else { root }
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)
}

#[test]
fn a_model_requested_focus_on_a_disabled_field_does_not_take_it() {
    let mut edit = TextEdit::new("draft");
    edit.focused = true;
    let mut rt = Runtime::new(Form { edit, asked: false }, view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_ne!(focused_key(&rt).as_deref(), Some("off"), "a disabled field took focus from its model");
}

#[test]
fn an_explicit_focus_request_on_a_disabled_control_does_not_take_it() {
    let mut rt = Runtime::new(Form::default(), view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|s, tx| { s.asked = true; tx.focus("off", true); });
    rt.frame(0.0);
    assert_ne!(focused_key(&rt).as_deref(), Some("off"), "a disabled control took a requested focus");
}

/// A feed of virtualized, view-built rows under a disabled scroll viewport.
struct CulledFeed { edits: Vec<TextEdit>, disabled: bool }

fn culled_feed_view(s: &CulledFeed, _: &mut Cx<CulledFeed>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let field = |i: usize| {
        text_input(&s.edits[i], style).key(format!("row-{i}")).label("Row field").size(200.0, 40.0)
            .on_edit(move |s: &mut CulledFeed| &mut s.edits[i])
    };
    col().size(200.0, 200.0).child(
        col().key("viewport").size(200.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .clip_soft(0.0)
            .disabled(s.disabled)
            .child(
                col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(40.0)
                    .children((0..s.edits.len()).map(field)),
            ),
    )
}

/// A feed of index-built rows whose list itself is disabled.
struct IndexedRows { edits: Vec<TextEdit>, disabled: bool }

fn indexed_rows_view(s: &IndexedRows, _: &mut Cx<IndexedRows>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col().size(200.0, 200.0).child(
        col().key("viewport").size(200.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .clip_soft(0.0)
            .child(
                col().key("rows").w_full().growth(GrowthSpec::default()).disabled(s.disabled).virtual_rows(
                    s.edits.len(),
                    40.0,
                    |_: &IndexedRows, i| format!("row-{i}").into(),
                    move |s: &IndexedRows, i| {
                        text_input(&s.edits[i], style).key(format!("row-{i}")).label("Row field").size(200.0, 40.0)
                            .on_edit(move |s: &mut IndexedRows| &mut s.edits[i])
                    },
                ),
            ),
    )
}

fn offscreen_model_request<A: 'static>(app: A, view: fn(&A, &mut Cx<A>) -> El) -> Runtime<A> {
    let mut rt = Runtime::new(app, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.wheel(100.0, 60.0, -1000.0);
    rt.frame(1.0 / 60.0);
    rt
}

/// A culled row can't see a disabled ancestor above its list, so the gate has to travel down
/// with the row: otherwise its model's request slips into `virtual_inputs` as focused and
/// `sync_requested_focus` grants it, unlike a mounted row in the same disabled subtree.
#[test]
fn a_culled_field_under_a_disabled_ancestor_does_not_take_focus() {
    let edits = (0..60).map(|_| TextEdit::new("")).collect();
    let mut rt = offscreen_model_request(CulledFeed { edits, disabled: true }, culled_feed_view);
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("row-0") && !e.exiting), "row 0 should be culled");
    rt.update(|s, _| s.edits[0].focused = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.edits[0].focused, "a culled field under a disabled ancestor kept its focus request");
    assert!(!rt.commit.virtual_inputs.values().any(|i| i.edit.focused), "a disabled ancestor's culled field was collected as a focus request");
    assert!(rt.kbd.focus.path().is_none(), "a culled field under a disabled ancestor took focus");
}

/// The index-built path builds a focused row off screen instead of collecting a view-built one;
/// disabling its list must drop the focus that row held, as a mounted row in that subtree loses it.
#[test]
fn disabling_a_list_drops_its_culled_rows_focus() {
    let mut edits: Vec<TextEdit> = (0..60).map(|_| TextEdit::new("")).collect();
    edits[0].focused = true;
    let mut rt = offscreen_model_request(IndexedRows { edits, disabled: false }, indexed_rows_view);
    let path = rt.kbd.focus.owned().expect("row 0 focuses while enabled");
    assert!(path.ends_with("row-0"), "unexpected focus path {path:?}");
    assert!(rt.node(&path).is_none(), "row 0 should be culled while still focused");
    rt.update(|s, _| s.disabled = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.edits[0].focused, "a disabled list kept its culled row's focus request");
    assert!(!rt.commit.virtual_inputs.values().any(|i| i.edit.focused), "a disabled list's culled field was collected as a focus request");
    assert!(rt.kbd.focus.path().is_none(), "a disabled list kept focus on its culled row");
}
#[test]
fn editable_text_input_keeps_focus_across_commits_via_locally_focusable() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        tick: u32,
    }

    fn edit_view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .key("root")
            .size(240.0, 120.0)
            .child(
                text_input(&s.edit, style)
                    .key("field")
                    .size(200.0, 36.0)
                    .on_edit(|st: &mut State| &mut st.edit),
            )
            .child(
                el().key(format!("other-{}", s.tick))
                    .size(80.0, 28.0)
                    .focusable(true)
                    .role("button"),
            )
    }

    let mut rt = Runtime::new(State::default(), edit_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.edit.focused, "focusing field must sync model edit.focused = true");

    // An unrelated sibling rebuild while `s.edit.focused` remains true must preserve focus on
    // the live editable text field.
    rt.update(|s, _| {
        s.tick = 1;
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("field"),
        "keep_focus must retain focus on a live editable text_input while edit.focused is true"
    );
    assert!(rt.state.edit.focused);

    // Explicitly clearing `s.edit.focused = false` must blur the field cleanly instead of
    // keeping focus pinned across the commit.
    rt.update(|s, _| {
        s.edit.focused = false;
        s.tick = 2;
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(
        focused_key(&rt),
        None,
        "explicit model-driven edit.focused = false must blur the text_input cleanly"
    );
    assert!(!rt.state.edit.focused);
}
#[test]
fn unbound_focusable_text_input_keeps_focus_across_commits() {
    #[derive(Default)]
    struct State {
        readonly: TextEdit,
        aria_ro: TextEdit,
        tick: u32,
    }

    fn ro_view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .key("root")
            .size(240.0, 140.0)
            .child(
                text_input(&s.readonly, style)
                    .key("readonly")
                    .size(200.0, 36.0)
                    .focusable(true),
            )
            .child(
                text_input(&s.aria_ro, style)
                    .key("aria-ro")
                    .size(200.0, 36.0)
                    .focusable(true)
                    .aria_disabled(true),
            )
            .child(
                el().key(format!("other-{}", s.tick))
                    .size(80.0, 28.0)
                    .focusable(true)
                    .role("button"),
            )
    }

    let mut rt = Runtime::new(State::default(), ro_view, (240.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Tab into an unbound `.focusable(true)` input must survive subsequent view commits.
    rt.key(KeyEvent { key: Key::Tab, mods: crate::Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("readonly"));
    assert!(!rt.state.readonly.focused, "unbound input has no on_edit accessor");

    rt.update(|s, _| s.tick = 1);
    rt.frame(2.0 / 60.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("readonly"),
        "unbound .focusable(true) input focused via Tab must retain focus across commits"
    );

    // 2. Explicit `tx.focus` on an unbound `.focusable(true)` input must survive commits.
    rt.update(|_, tx| tx.blur());
    rt.frame(3.0 / 60.0);
    assert_eq!(focused_key(&rt), None);

    rt.update(|_, tx| tx.focus("readonly", true));
    rt.frame(4.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("readonly"));

    rt.update(|s, _| s.tick = 2);
    rt.frame(5.0 / 60.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("readonly"),
        "unbound .focusable(true) input focused via tx.focus must retain focus across commits"
    );

    // 3. Clicking an unbound `.focusable(true).aria_disabled(true)` input must survive commits.
    rt.pointer_down(40.0, 54.0);
    rt.pointer_up(40.0, 54.0);
    rt.frame(6.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("aria-ro"));
    assert!(!rt.state.aria_ro.focused);

    rt.update(|s, _| s.tick = 3);
    rt.frame(7.0 / 60.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("aria-ro"),
        "unbound .focusable(true) input focused via click must retain focus across commits"
    );
}

#[test]
fn dropping_on_edit_without_focusable_evicts_focus_immediately() {
    struct State {
        edit: TextEdit,
        bound: bool,
        tick: u32,
    }

    fn toggle_view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let mut field = text_input(&s.edit, style).key("field").size(200.0, 36.0);
        if s.bound {
            field = field.on_edit(|st: &mut State| &mut st.edit);
        }
        col()
            .key("root")
            .size(240.0, 100.0)
            .child(field)
            .child(el().key(format!("tick-{}", s.tick)).size(10.0, 10.0))
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::new("hello"), bound: true, tick: 0 },
        toggle_view,
        (240.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.edit.focused);

    // Dropping `.on_edit` without `.focusable(true)` leaves `s.edit.focused == true` in model
    // state, yet the unbound non-focusable node must lose focus immediately and not re-pin it.
    rt.update(|s, _| {
        s.bound = false;
        s.tick = 1;
    });
    rt.frame(2.0 / 60.0);
    assert!(rt.state.edit.focused, "model bit stays true once accessor is removed");
    assert_eq!(
        focused_key(&rt),
        None,
        "dropping .on_edit without .focusable(true) must evict focus immediately"
    );

    // A follow-up commit while `s.edit.focused` is still true must not re-pin focus either.
    rt.update(|s, _| s.tick = 2);
    rt.frame(3.0 / 60.0);
    assert_eq!(
        focused_key(&rt),
        None,
        "unbound non-focusable input with stale edit.focused == true must not re-acquire focus"
    );
}