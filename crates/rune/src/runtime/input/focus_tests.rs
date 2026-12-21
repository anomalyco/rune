use super::*;
use crate::{col, el, row, Mods};

#[path = "focus_routing_tests.rs"]
mod routing;

#[derive(Default)]
struct State { open: bool, nested: bool, picks: usize, selected: usize, secondary_picks: usize }
fn button(key: &str) -> El { el().key(key).size(30.0, 30.0).focusable(true).role("button") }
fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut root = col().key("root").w_full().h_full()
        .on_secondary_press(|s: &mut State, _, _| s.secondary_picks += 1)
        .child(button("opener").on_press(|s: &mut State| s.open = true))
        .child(button("early").tab_index(1))
        .child(button("skip").tab_index(-1))
        .child(button("disabled").focusable(false))
        .child(col().key("radios").focus_group()
            .children((0..3).map(|i| button(&format!("radio{i}")).role("radio").focus_selected(s.selected == i)
                .focusable(i != 1).on_press(move |s: &mut State| { s.selected = i; s.picks += 1; }))));
    if s.open {
        root = root.child(col().key("modal").absolute(100.0, 0.0).size(100.0, 120.0)
            .modal(true, |s: &mut State| s.open = false)
            .child(button("one").on_press(|s: &mut State| s.nested = true))
            .child(button("two")));
    }
    if s.open && s.nested {
        root = root.child(col().key("nested").absolute(200.0, 0.0).size(90.0, 90.0)
            .modal(false, |s: &mut State| s.nested = false).child(button("inner")));
    }
    root
}
fn runtime() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (300.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0); rt
}
fn key(rt: &mut Runtime<State>, key: Key, shift: bool) {
    rt.key(KeyEvent { key, mods: Mods { shift, ..Default::default() } }); rt.frame(0.0);
}
fn focused<S: 'static>(rt: &Runtime<S>) -> String {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).unwrap()
}
fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() }); rt.frame(0.0);
}
#[test]
fn state_focus_routes_the_first_same_frame_key_to_a_new_field() {
    use crate::{text_input, TextEdit, TextStyle};
    struct Form { first: TextEdit, next: TextEdit, open: bool, hidden: bool }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col().size(200.0, 100.0)
            .child(text_input(&s.first, TextStyle::new(14.0, 400.0)).key("first").size(200.0, 40.0)
                .on_edit(|s: &mut Form| &mut s.first))
            .children(s.open.then(|| text_input(&s.next, TextStyle::new(14.0, 400.0)).key("next").size(200.0, 40.0)
                .opacity(if s.hidden { 0.0 } else { 1.0 })
                .on_edit(|s: &mut Form| &mut s.next)))
    }
    let mut first = TextEdit::new(""); first.focused = true;
    let mut rt = Runtime::new(Form { first, next: TextEdit::new(""), open: false, hidden: false }, view,
        (200.0, 100.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    rt.update(|s, _| { s.open = true; s.next.focused = true; });
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(focused(&rt), "next");
    assert_eq!(rt.state.next.text, "x", "the first key must not use the previous frame's focus");
    assert_eq!(rt.state.first.text, "");
    assert!(!rt.state.first.focused && rt.state.next.focused);
    assert!(rt.ime_area.is_some());
    rt.update(|s, _| s.hidden = true); rt.frame(0.0);
    assert!(rt.ime_area.is_none(), "authored hidden inputs must not enable IME");
}

#[test]
fn window_blur_keeps_the_composition_as_text_and_focus() {
    fn view(s: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(s, crate::TextStyle::new(14.0, 400.0)).key("field").size(200.0, 40.0)
            .on_edit(|s: &mut crate::TextEdit| s)
    }
    let mut edit = crate::TextEdit::new("committed"); edit.focused = true;
    let mut rt = Runtime::new(edit, view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.ime(crate::Ime::Preedit("pending".into(), None, Vec::new())); rt.frame(0.0);
    rt.edit.ime_reset = false;
    rt.finish_composition(); rt.frame(0.0);
    assert!(rt.state.preedit().is_none() && rt.state.focused && rt.edit.ime_reset);
    assert_eq!(rt.state.text, "committedpending");
}

#[test]
fn inactive_window_hides_the_focused_fields_caret_and_keeps_its_focus() {
    fn view(s: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(s, crate::TextStyle::new(14.0, 400.0)).key("field").size(200.0, 40.0)
            .on_edit(|s: &mut crate::TextEdit| s)
    }
    let mut edit = crate::TextEdit::new("draft"); edit.focused = true;
    let mut rt = Runtime::new(edit, view, (200.0, 40.0), Env::new(true, 1.0));
    rt.window_focus(true); rt.frame(0.0);
    let active = rt.instances.len();
    rt.window_focus(false); rt.frame(0.0);
    assert_eq!(rt.instances.len(), active - 1, "the caret's quad goes while another window has the keys");
    assert!(rt.state.focused && rt.ime_area.is_some(), "the field keeps its focus and its IME area");
    rt.window_focus(true); rt.frame(0.0);
    assert_eq!(rt.instances.len(), active, "the caret comes back with the window");
}

#[test]
fn unrealized_virtual_input_keeps_focus_and_does_not_steal_it_back() {
    #[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
    fn view(s: &Vec<crate::TextEdit>, _: &mut Cx<Vec<crate::TextEdit>>) -> El {
        col().key("root").size(200.0, 240.0).child(button("other"))
            .child(col().key("viewport").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).clip_soft(0.0)
                .child(col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(40.0)
                    .children(s.iter().enumerate().map(|(i, edit)| {
                        crate::text_input(edit, crate::TextStyle::new(14.0, 400.0))
                            .key(format!("row-{i}")).size(200.0, 40.0)
                            .on_edit(move |s: &mut Vec<crate::TextEdit>| &mut s[i])
                    }))))
    }
    let mut state: Vec<_> = (0..100).map(|_| crate::TextEdit::new("")).collect();
    state[0].focused = true;
    let mut rt = Runtime::new(state, view, (200.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let path = rt.kbd.focus.owned();
    rt.wheel(100.0, 100.0, -2000.0); rt.frame(0.0);
    assert!(rt.node(path.as_deref().unwrap()).is_none());
    assert_eq!(rt.kbd.focus.owned(), path);
    rt.key(KeyEvent { key: Key::Text("offscreen".into()), mods: Mods::default() }); rt.frame(0.0);
    assert_eq!(rt.state[0].text, "offscreen");
    let (x, y) = rt.find("other").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert!(!rt.state[0].focused);
    rt.wheel(100.0, 100.0, 2000.0); rt.frame(0.0);
    assert_eq!(focused(&rt), "other");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("row-0")));
}

#[test]
fn input_handover_keeps_the_composition_and_keys_bubble_after_the_field() {
    use crate::{text_input, TextEdit, TextStyle};
    struct Form { first: TextEdit, search: TextEdit, open: bool, app_keys: usize }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let mut root = col().size(300.0, 300.0)
            .child(text_input(&s.first, TextStyle::new(14.0, 400.0)).key("first").size(200.0, 40.0)
                .on_edit(|s: &mut Form| &mut s.first))
            .child(button("open").on_press(|s: &mut Form| { s.open = true; s.search.focused = true; }));
        if s.open {
            root = root.child(text_input(&s.search, TextStyle::new(14.0, 400.0)).key("search").size(200.0, 40.0)
                .on_edit(|s: &mut Form| &mut s.search));
        }
        root
    }
    let mut first = TextEdit::new("hello"); first.focused = true;
    let mut rt = Runtime::new(Form { first, search: TextEdit::new(""), open: false, app_keys: 0 }, view,
        (300.0, 300.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, _, _| { s.app_keys += 1; true });
    rt.frame(0.0);
    rt.ime(crate::Ime::Preedit("pending".into(), None, Vec::new())); rt.frame(0.0);
    rt.state.open = true; rt.state.search.focused = true; rt.invalidate(); rt.frame(0.0);
    assert!(rt.state.search.focused);
    assert!(!rt.state.first.focused);
    assert!(rt.state.first.preedit().is_none());
    assert!(rt.edit.ime_reset);
    assert!(!rt.kbd.focus.keyboard());
    rt.key(KeyEvent { key: Key::Text("query".into()), mods: Mods::default() }); rt.frame(0.0);
    assert_eq!(rt.state.search.text, "query");
    assert_eq!(rt.state.first.text, "hellopending");
    assert_eq!(rt.state.app_keys, 0);
    rt.key(KeyEvent { key: Key::Function(5), mods: Mods::default() }); rt.frame(0.0);
    assert_eq!(rt.state.app_keys, 1);
    rt.ime(crate::Ime::Preedit("pending".into(), None, Vec::new())); rt.frame(0.0);
    rt.pointer_down(290.0, 290.0); rt.pointer_up(290.0, 290.0); rt.frame(0.0);
    assert!(rt.kbd.focus.path().is_none());
    assert!(!rt.state.search.focused);
    assert!(rt.state.search.preedit().is_none());
}

#[test]
fn focus_document_order_overrides_roving_and_activation() {
    let mut rt = runtime();
    key(&mut rt, Key::Tab, false); assert_eq!(focused(&rt), "early");
    key(&mut rt, Key::Tab, false); assert_eq!(focused(&rt), "opener");
    key(&mut rt, Key::Tab, false); assert_eq!(focused(&rt), "radio0");
    key(&mut rt, Key::Right, false); assert_eq!(focused(&rt), "radio2");
    assert_eq!((rt.state.selected, rt.state.picks), (2, 1));
    key(&mut rt, Key::Text(" ".into()), false); assert_eq!(rt.state.picks, 2);
    key(&mut rt, Key::Tab, false); assert_eq!(focused(&rt), "early");
    key(&mut rt, Key::Tab, true); assert_eq!(focused(&rt), "radio2");
    let (x, y) = rt.find("early").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert_eq!(focused(&rt), "early");
    assert!(!rt.elements().iter().any(|e| e.focus_visible));
}
#[test]
fn only_navigation_keys_show_focus_after_a_click() {
    let mut rt = runtime();
    let (x, y) = rt.find("radio0").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert_eq!(focused(&rt), "radio0");
    for k in [Key::Text(" ".into()), Key::Escape, Key::Text("x".into())] {
        key(&mut rt, k.clone(), false);
        assert!(!rt.elements().iter().any(|e| e.focus_visible), "{k:?} after a click shows no ring");
    }
    key(&mut rt, Key::Right, false);
    assert!(rt.elements().iter().any(|e| e.focused && e.focus_visible), "an arrow shows it");
}
#[test]
fn modal_traps_restores_nested_and_blocks_background() {
    let mut rt = runtime();
    key(&mut rt, Key::Tab, false); key(&mut rt, Key::Tab, false);
    key(&mut rt, Key::Text(" ".into()), false); assert_eq!(focused(&rt), "one");
    let (x, y) = rt.find("one").unwrap();
    rt.secondary_down(x, y); rt.secondary_up(x, y); rt.frame(0.0);
    assert_eq!(rt.state.secondary_picks, 0, "secondary events must not bubble past a modal");
    key(&mut rt, Key::Tab, true); assert_eq!(focused(&rt), "two");
    key(&mut rt, Key::Tab, false); assert_eq!(focused(&rt), "one");
    key(&mut rt, Key::Text(" ".into()), false); assert_eq!(focused(&rt), "inner");
    let (x, y) = rt.find("opener").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert!(rt.state.nested); assert_eq!(focused(&rt), "inner");
    key(&mut rt, Key::Escape, false); assert_eq!(focused(&rt), "one");
    key(&mut rt, Key::Escape, false); assert_eq!(focused(&rt), "opener");
    assert!(!rt.state.open);
    key(&mut rt, Key::Text(" ".into()), false);
    rt.state.nested = false; rt.invalidate(); rt.frame(0.0);
    rt.pointer_down(5.0, 280.0); rt.pointer_up(5.0, 280.0); rt.frame(0.0);
    assert!(!rt.state.open); assert_eq!(focused(&rt), "opener");
    assert!(!rt.elements().iter().any(|e| e.focus_visible));
}

#[test]
fn a_modal_whose_field_opens_focused_returns_focus_to_the_opener() {
    use crate::{text_input, TextEdit, TextStyle};
    #[derive(Default)]
    struct Form { open: bool, field: TextEdit }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col().key("root").size(300.0, 300.0)
            .child(button("opener").on_press(|s: &mut Form| { s.open = true; s.field.focused = true; }))
            .children(s.open.then(|| col().key("sheet").absolute(100.0, 0.0).size(150.0, 100.0)
                .modal(true, |s: &mut Form| s.open = false)
                .child(text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(120.0, 30.0)
                    .on_edit(|s: &mut Form| &mut s.field))))
    }
    for escape in [false, true] {
        let mut rt = Runtime::new(Form::default(), view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (x, y) = rt.find("opener").unwrap();
        rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
        assert!(rt.state.open);
        let now = |rt: &Runtime<Form>| rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        assert_eq!(now(&rt).as_deref(), Some("field"), "the field's own focus request wins inside the modal");
        if escape { press(&mut rt, Key::Escape) } else { rt.update(|s, _| s.open = false); rt.frame(0.0); }
        assert!(!rt.state.open);
        assert_eq!(now(&rt).as_deref(), Some("opener"), "closing (escape: {escape}) returns focus to the opener");
        if escape { assert!(!rt.state.field.focused, "Escape blurs the field before it goes"); }
    }
}

#[test]
fn closing_a_modal_keeps_a_focus_request_outside_it() {
    use crate::{text_input, TextEdit, TextStyle};
    #[derive(Default)]
    struct Form { open: bool, field: TextEdit, search: TextEdit }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col().key("root").size(300.0, 300.0)
            .child(button("opener").on_press(|s: &mut Form| { s.open = true; s.field.focused = true; }))
            .child(text_input(&s.search, TextStyle::new(14.0, 400.0)).key("search").size(120.0, 30.0)
                .on_edit(|s: &mut Form| &mut s.search))
            .children(s.open.then(|| col().key("sheet").absolute(100.0, 100.0).size(150.0, 100.0)
                .modal(true, |s: &mut Form| s.open = false)
                .child(text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(120.0, 30.0)
                    .on_edit(|s: &mut Form| &mut s.field))))
    }
    let mut rt = Runtime::new(Form::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("opener").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert_eq!(focused(&rt), "field");
    rt.update(|s, _| { s.open = false; s.field.focused = false; s.search.focused = true; });
    rt.frame(0.0);
    assert_eq!(focused(&rt), "search", "the handler's focus request outside the modal wins over the opener");
    assert!(rt.state.search.focused);
    // The same when the sheet goes in the frame, with no exit.
    rt.update(|s, _| { s.search.focused = false; s.open = true; s.field.focused = true; });
    rt.frame(0.0);
    let now = |rt: &Runtime<Form>| rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(now(&rt).as_deref(), Some("field"));
    rt.update(|s, tx| { tx.instant(); s.open = false; s.field.focused = false; s.search.focused = true; });
    rt.frame(0.0);
    assert_eq!(now(&rt).as_deref(), Some("search"), "an instant close keeps the request too");
    assert!(rt.state.search.focused);
}

#[test]
fn a_sized_focus_return_leaf_does_not_claim_its_siblings() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        col().size(300.0, 300.0).child(button("opener")).child(button("sibling"))
            .children(open.then(|| el().key("marker").size(10.0, 10.0).focus_return("opener")))
    }
    let mut rt = Runtime::new(true, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("sibling").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert_eq!(focused(&rt), "sibling");
    rt.update(|open, _| *open = false); rt.frame(0.0);
    assert_eq!(focused(&rt), "sibling", "only zero-size sentinels use their parent's scope");
}

#[test]
fn scrim_return_survives_pointer_down_blur_but_not_explicit_blur() {
    struct Popup { open: bool, field: crate::TextEdit }
    fn view(s: &Popup, _: &mut Cx<Popup>) -> El {
        col().size(300.0, 300.0).child(button("opener"))
            .children(s.open.then(|| col().key("popup").focus_return("opener")
                .child(crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                    .key("field").size(100.0, 30.0).on_edit(|s: &mut Popup| &mut s.field))))
            .child(el().key("scrim").size(100.0, 30.0).on_press(|s: &mut Popup| s.open = false))
    }
    for explicit in [false, true] {
        let mut field = crate::TextEdit::new("text"); field.focused = true;
        let mut rt = Runtime::new(Popup { open: true, field }, view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(focused(&rt), "field");
        let (x, y) = rt.find("scrim").unwrap();
        rt.pointer_down(x, y); rt.frame(0.0);
        assert!(rt.kbd.focus.path().is_none(), "pointer-down blurs before pointer-up closes");
        if explicit { rt.update(|_, tx| tx.blur()); rt.frame(0.0); }
        rt.pointer_up(x, y); rt.frame(0.0);
        assert!(!rt.state.open);
        assert_eq!(rt.kbd.focus.path().is_some(), !explicit);
        if !explicit { assert_eq!(focused(&rt), "opener"); }
    }
}

#[test]
fn sync_requested_focus_skips_ancestor_walks_for_non_focused_nodes() {
    use crate::{text, text_input, TextEdit, TextStyle};
    struct Editor { field: TextEdit, tick: usize, disable_anc: bool, opt_out: bool }
    fn view(s: &Editor, _: &mut Cx<Editor>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let mut field = text_input(&s.field, style).key("field").size(200.0, 30.0)
            .on_edit(|s: &mut Editor| &mut s.field);
        if s.opt_out { field = field.focusable(false); }
        let mut pane = col().key("pane").size(200.0, 40.0).child(field);
        if s.disable_anc { pane = pane.disabled(true); }
        let mut nested = col().key("leaf").child(text(format!("tick {}", s.tick)).font(style));
        for d in 0..20 {
            nested = col().key(format!("depth-{d}")).child(nested);
        }
        col().key("root").size(300.0, 400.0)
            .child(pane)
            .child(nested)
            .children((0..200).map(|i| el().key(format!("item-{i}")).size(10.0, 10.0)))
    }
    let mut rt = Runtime::new(
        Editor { field: TextEdit::new("hello"), tick: 0, disable_anc: false, opt_out: false },
        view, (300.0, 400.0), Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // No focused field and no active focus: unrelated commit should not walk ancestors at all.
    rt.update(|s, _| s.tick += 1);
    let (_, walks_unfocused) = count_ancestor_walks(|| rt.frame(0.0));
    assert_eq!(walks_unfocused, 0, "unrelated commit with nothing focused should not walk ancestors");

    // One focused field among 200+ non-focusable nodes: walks stay O(1), not O(nodes).
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    assert_eq!(focused(&rt), "field");
    rt.update(|s, _| s.tick += 1);
    let (_, walks_focused) = count_ancestor_walks(|| rt.frame(0.0));
    assert!(walks_focused <= 10, "expected O(1) ancestor walks for 1 focused field, got {walks_focused}");
    assert_eq!(focused(&rt), "field");

    // Disabled ancestor still drops focus from the text field.
    rt.update(|s, _| s.disable_anc = true);
    rt.frame(0.0);
    assert!(rt.kbd.focus.path().is_none() && !rt.state.field.focused);

    // Opt-out (`focusable(false)`) still prevents a focused TextEdit from taking focus.
    rt.update(|s, _| { s.disable_anc = false; s.opt_out = true; s.field.focused = true; });
    rt.frame(0.0);
    assert!(rt.kbd.focus.path().is_none() && !rt.state.field.focused);
}

#[test]
fn focus_queries_skip_ancestor_walks_for_non_focusable_nodes() {
    use crate::{text, Link, TextStyle};
    #[derive(Default)]
    struct Page { tick: usize }
    fn view(s: &Page, _: &mut Cx<Page>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let deep_box = col().key("deep-box").size(200.0, 100.0)
            .children((0..200).map(|i| el().key(format!("spacer-{i}")).size(10.0, 10.0)))
            .child(button("deep-btn"));
        col().key("root").size(400.0, 400.0)
            .child(text(format!("tick {}", s.tick)).font(style))
            .children((0..200).map(|i| el().key(format!("plain-{i}")).size(10.0, 10.0)))
            .child(button("first"))
            .child(button("skip").tab_index(-1))
            .child(text("See the docs").font(style).size(120.0, 20.0)
                .link(Link::new(8..12, "target-link"))
                .on_link(|_: &mut Page, _, _| {}))
            .child(deep_box)
    }
    let mut rt = Runtime::new(Page::default(), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // tab_order visits 400+ non-focusable nodes + 1 tab_index(-1) button + 3 focusable Tab stops.
    let (order, tab_walks) = count_ancestor_walks(|| rt.core().tab_order());
    assert_eq!(order.len(), 3, "first, docs text link host, and deep-btn");
    assert!(tab_walks <= 8, "tab_order should only walk ancestors for Tab stops, got {tab_walks}");

    // Tx::focus to a rich-text Link id should not walk ancestors for 400+ non-link nodes.
    rt.update(|_, tx| tx.focus("target-link", false));
    let (_, link_walks) = count_ancestor_walks(|| rt.frame(0.0));
    let link = rt.elements().into_iter().find(|e| e.focused).unwrap();
    assert_eq!(link.key.as_deref(), Some("target-link"));
    assert!(link_walks <= 8, "link_target should only walk ancestors for matching links, got {link_walks}");

    // Tx::focus to a container key should not walk ancestors for 200 non-focusable children.
    rt.update(|_, tx| tx.focus("deep-box", false));
    let (_, box_walks) = count_ancestor_walks(|| rt.frame(0.0));
    assert_eq!(focused(&rt), "deep-btn");
    assert!(box_walks <= 10, "asked focus scan should skip ancestor walks on non-focusable children, got {box_walks}");
}

#[test]
fn cx_press_on_return_activates_focused_controls_without_web_focus() {
    use crate::{text_input, TextEdit, TextStyle};

    #[derive(Default)]
    struct ReturnApp {
        window_return: bool,
        pressed: Vec<&'static str>,
        key_consumed: usize,
        submitted: usize,
        field: TextEdit,
        area: TextEdit,
    }

    fn return_app_view(s: &ReturnApp, cx: &mut Cx<ReturnApp>) -> El {
        if s.window_return {
            cx.press_on_return();
        }
        let style = TextStyle::new(14.0, 400.0);
        col().key("root").size(400.0, 320.0)
            .child(
                el().key("btn").role("button").label("Apply").size(80.0, 28.0)
                    .focusable(true)
                    .on_press(|s: &mut ReturnApp| s.pressed.push("btn")),
            )
            .child(
                el().key("non-focusable").role("button").label("Click Only").size(80.0, 28.0)
                    .on_press(|s: &mut ReturnApp| s.pressed.push("non-focusable")),
            )
            .child(
                el().key("no-handler").role("button").label("Noop").size(80.0, 28.0)
                    .focusable(true),
            )
            .child(
                el().key("key-owner").role("button").label("Custom Key").size(80.0, 28.0)
                    .focusable(true)
                    .on_key(|s: &mut ReturnApp, ev, _| {
                        if ev.key == Key::Enter {
                            s.key_consumed += 1;
                            return true;
                        }
                        false
                    })
                    .on_press(|s: &mut ReturnApp| s.pressed.push("key-owner")),
            )
            .child(
                text_input(&s.field, style).key("field").label("Name").size(160.0, 28.0)
                    .single_line()
                    .on_edit(|s: &mut ReturnApp| &mut s.field)
                    .on_submit(|s: &mut ReturnApp, _| s.submitted += 1),
            )
            .child(
                text_input(&s.area, style).key("area").label("Notes").size(160.0, 44.0)
                    .on_edit(|s: &mut ReturnApp| &mut s.area),
            )
            .child(
                row().key("header-controls").size(120.0, 28.0)
                    .child(el().key("header-minimize").role("button").label("Minimize").size(32.0, 28.0)
                        .focusable(true).on_press(|s: &mut ReturnApp| s.pressed.push("header-minimize")))
                    .child(el().key("header-maximize").role("button").label("Maximize").size(32.0, 28.0)
                        .focusable(true).on_press(|s: &mut ReturnApp| s.pressed.push("header-maximize")))
                    .child(el().key("header-close").role("button").label("Close").size(32.0, 28.0)
                        .focusable(true).on_press(|s: &mut ReturnApp| s.pressed.push("header-close"))),
            )
            .child(
                el().key("default").role("button").label("OK").size(80.0, 28.0)
                    .focusable(true)
                    .default_button()
                    .on_press(|s: &mut ReturnApp| s.pressed.push("default")),
            )
    }

    let mut rt = Runtime::new(
        ReturnApp { field: TextEdit::new("hello"), area: TextEdit::new("line1"), ..ReturnApp::default() },
        return_app_view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_caption(Some(crate::titlebar::Caption::new(36.0)));
    rt.frame(0.0);

    let tab_keys = |rt: &Runtime<ReturnApp>| -> Vec<String> {
        let nodes = &rt.core().tree.nodes;
        rt.core().tab_order().into_iter().filter_map(|i| nodes[i].key.as_deref().map(str::to_owned)).collect()
    };
    let baseline_tabs = tab_keys(&rt);
    assert!(!baseline_tabs.iter().any(|k| k == "non-focusable"));
    assert!(!baseline_tabs.iter().any(|k| k.starts_with("rune-caption-")));

    // Default off (AppKit): focused button passes Return to default_button; Space presses it.
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.pressed, ["default"]);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.pressed, ["default", "btn"]);

    // Enable window-wide Cx::press_on_return() without Cx::web_focus().
    rt.update(|s, _| { s.window_return = true; s.pressed.clear(); });
    rt.frame(0.0);
    assert!(rt.core().commit.defaults.press_on_return);
    assert!(!rt.core().commit.defaults.web_focus);
    assert_eq!(tab_keys(&rt), baseline_tabs, "Cx::press_on_return must not alter Tab stops");

    // Clicking a non-focusable on_press control runs on_press without taking focus (unlike web_focus).
    let nf_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("non-focusable")).unwrap().rect;
    let (nx, ny) = (nf_rect[0] + nf_rect[2] * 0.5, nf_rect[1] + nf_rect[3] * 0.5);
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["non-focusable"]);
    assert!(rt.kbd.focus.path().is_none(), "non-focusable on_press button must not take focus on click");
    rt.secondary_down(nx, ny);
    rt.secondary_up(nx, ny);
    rt.frame(0.0);
    assert!(rt.kbd.focus.path().is_none(), "non-focusable button must not focus on right-click");

    // Focused ordinary button activates on unmodified Return and preempts default_button.
    rt.state.pressed.clear();
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.pressed, ["btn"]);

    // Held Return repeat is consumed without re-firing btn or default_button.
    rt.repeat_key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["btn"]);

    // Modified Return does not activate the button.
    for mods in [
        Mods { shift: true, ..Default::default() },
        Mods { alt: true, ..Default::default() },
        Mods { ctrl: true, ..Default::default() },
        Mods { cmd: true, ..Default::default() },
    ] {
        rt.key(KeyEvent { key: Key::Enter, mods });
        rt.frame(0.0);
    }
    assert_eq!(rt.state.pressed, ["btn"], "modified Return must not activate focused button");

    // Focusable element without on_press does not swallow Return: default_button still fires.
    rt.update(|_, tx| tx.focus("no-handler", true));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.pressed, ["btn", "default"]);

    // Focused control with on_key consuming Return wins ahead of press_on_return.
    rt.update(|_, tx| tx.focus("key-owner", true));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.key_consumed, 1);
    assert_eq!(rt.state.pressed, ["btn", "default"]);

    // Text inputs still own Return (single-line submits, multi-line inserts newline).
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.submitted, 1);
    assert_eq!(rt.state.pressed, ["btn", "default"]);

    rt.update(|_, tx| tx.focus("area", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods { shift: true, ..Default::default() } });
    rt.frame(0.0);
    assert!(rt.state.area.text.contains('\n'), "multi-line text_input must insert newline on Shift+Return");
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.pressed, ["btn", "default", "default"], "field without on_submit still passes Return to default_button");
    rt.state.pressed.pop();

    // App-drawn header/caption buttons activate on Return without per-element .press_on_return().
    for k in ["header-minimize", "header-maximize", "header-close"] {
        rt.update(move |_, tx| tx.focus(k, true));
        rt.frame(0.0);
        press(&mut rt, Key::Enter);
    }
    assert_eq!(rt.state.pressed, ["btn", "default", "header-minimize", "header-maximize", "header-close"]);

    // Rune-drawn frame caption controls remain non-Tab-stop (.focusable(false)) and keep AT Click.
    rt.update(|_, tx| tx.focus("rune-caption-close", true));
    rt.frame(0.0);
    assert_ne!(
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
        Some("rune-caption-close"),
    );

    // Stopping cx.press_on_return() restores AppKit default on the next commit.
    rt.update(|s, tx| { s.window_return = false; s.pressed.clear(); tx.focus("btn", true); });
    rt.frame(0.0);
    assert!(!rt.core().commit.defaults.press_on_return);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.pressed, ["default"]);
}

#[test]
fn focus_entry_and_sync_scale_with_inputs_not_total_nodes() {
    use crate::{memo, text, TextStyle};

    #[derive(Default)]
    struct BulkApp {
        tick: u32,
    }

    fn view(s: &BulkApp, _: &mut Cx<BulkApp>) -> El {
        let bulk = memo("bulk", 1u32, || {
            col().size(200.0, 200.0)
                .children((0..300).map(|i| el().key(format!("n{i}")).size(4.0, 4.0)))
        });
        col().key("root").size(300.0, 300.0)
            .child(bulk)
            .child(button("b1"))
            .child(button("b2"))
            .child(text(format!("tick-{}", s.tick)).key("tick").font(TextStyle::new(12.0, 400.0)))
    }

    let mut rt = Runtime::new(BulkApp::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().tree.has_hover_group);
    assert!(rt.core().tree.input_indices.inputs.is_empty());

    // FocusPass::Settle on a 300+ node tree with 0 text inputs and 0 hover groups:
    // 0 node visits in set_focus_entry and 0 update_interaction passes.
    let b1 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("b1")).unwrap().path.to_string();
    let b2 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("b2")).unwrap().path.to_string();
    let passes0 = rt.core().pointer.hover_hold().interaction_passes;
    let (_, settle_visits) = count_focus_input_visits(|| {
        rt.set_focus(Some(b1.clone()), true);
        rt.set_focus(Some(b2.clone()), true);
        rt.set_focus(None, false);
    });
    assert_eq!(settle_visits, 0, "FocusPass::Settle with 0 inputs must visit 0 nodes");
    assert_eq!(
        rt.core().pointer.hover_hold().interaction_passes,
        passes0,
        "FocusPass::Settle without hover_group/group_motion/scale must skip update_interaction",
    );

    // FocusPass::SyncAll on a streaming commit reusing the 300-node memoized subtree visits
    // only the tiny unmemoized shell, never the 300 reused non-input nodes.
    rt.set_focus(Some(b1.clone()), true);
    rt.update(|s, _| s.tick = 1);
    let (_, sync_visits) = count_focus_input_visits(|| rt.frame(0.0));
    assert!(sync_visits <= 16, "FocusPass::SyncAll must skip memo-reused non-input nodes, got {sync_visits}");
    assert_eq!(focused(&rt), "b1");

    // Invalidation fallback parity: clearing fresh_input_indices still settles focus cleanly.
    rt.core_mut().tree.nodes_replaced();
    assert!(rt.core().tree.fresh_input_indices().is_none());
    rt.set_focus(Some(b2), true);
    assert_eq!(focused(&rt), "b2");
}

#[test]
fn focus_entry_preserves_input_enter_leave_revealed_password_and_request_focus() {
    use crate::{memo, text, text_input, TextEdit, TextStyle};

    struct Form {
        tick: u32,
        show_secret: bool,
        inp_a: TextEdit,
        inp_b: TextEdit,
        secret: TextEdit,
        log: Vec<(&'static str, bool)>,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let bulk = memo("bulk-form", 1u32, || {
            col().size(200.0, 120.0)
                .children((0..200).map(|i| el().key(format!("p{i}")).size(4.0, 4.0)))
        });
        let mut root = col().key("root").size(300.0, 300.0)
            .child(bulk)
            .child(
                text_input(&s.inp_a, style).key("inp-a").size(160.0, 24.0)
                    .on_edit(|s: &mut Form| &mut s.inp_a)
                    .on_focus_change(|s: &mut Form, f, _| s.log.push(("inp-a", f))),
            )
            .child(
                text_input(&s.inp_b, style).key("inp-b").size(160.0, 24.0)
                    .on_edit(|s: &mut Form| &mut s.inp_b)
                    .on_focus_change(|s: &mut Form, f, _| s.log.push(("inp-b", f))),
            );
        if s.show_secret {
            root = root.child(
                text_input(&s.secret, style).key("secret").size(160.0, 24.0)
                    .secure()
                    .revealed(true)
                    .on_edit(|s: &mut Form| &mut s.secret),
            );
        }
        root.child(text(format!("tick-{}", s.tick)).key("tick").font(style))
    }

    let mut rt = Runtime::new(
        Form {
            tick: 0,
            show_secret: false,
            inp_a: TextEdit::new("alpha"),
            inp_b: TextEdit::new("beta"),
            secret: TextEdit::new("hunter2").secure().revealed(true),
            log: Vec::new(),
        },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().tree.input_indices.inputs.len(), 2);

    // FocusPass::Settle: Tab into inp-a then inp-b visits only the 2 input nodes per transition.
    let (_, tab1_visits) = count_focus_input_visits(|| press(&mut rt, Key::Tab));
    assert_eq!(focused(&rt), "inp-a");
    assert!(rt.state.inp_a.focused && !rt.state.inp_b.focused);
    assert!(tab1_visits <= 24, "Tab settle + follow-up commit must stay O(inputs), got {tab1_visits}");

    let (_, tab2_visits) = count_focus_input_visits(|| press(&mut rt, Key::Tab));
    assert_eq!(focused(&rt), "inp-b");
    assert!(!rt.state.inp_a.focused && rt.state.inp_b.focused);
    assert!(tab2_visits <= 24, "Tab between inputs must stay O(inputs), got {tab2_visits}");
    assert_eq!(rt.state.log, vec![("inp-a", true), ("inp-a", false), ("inp-b", true)]);

    // Programmatic request_focus via edit.focused = true (FocusPass::SyncAll) skips the 200-node memo.
    rt.update(|s, _| { s.inp_a.focused = true; s.tick = 1; });
    let (_, req_visits) = count_focus_input_visits(|| rt.frame(0.0));
    assert_eq!(focused(&rt), "inp-a");
    assert!(rt.state.inp_a.focused && !rt.state.inp_b.focused);
    assert!(req_visits <= 24, "request_focus SyncAll must stay O(inputs + unreused), got {req_visits}");

    // Programmatic Tx::focus (FocusPass::SyncAll) moves focus back to inp-b cleanly.
    rt.update(|s, tx| { s.tick = 2; tx.focus("inp-b", true); });
    let (_, tx_visits) = count_focus_input_visits(|| rt.frame(0.0));
    assert_eq!(focused(&rt), "inp-b");
    assert!(!rt.state.inp_a.focused && rt.state.inp_b.focused);
    assert!(tx_visits <= 24, "Tx::focus SyncAll must stay O(inputs + unreused), got {tx_visits}");

    // Mounting a revealed password input (Masking::Shown) that is NOT a focus endpoint must
    // still invoke `note_revealed()` during FocusPass::Settle without scanning the 200-node memo.
    rt.update(|s, _| { s.show_secret = true; s.tick = 3; });
    rt.frame(0.0);
    assert_eq!(rt.core().tree.input_indices.inputs.len(), 3);
    let inp_a_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("inp-a")).unwrap().path.to_string();
    rt.core_mut().commit.set_has_revealed(false);
    let (_, rev_visits) = count_focus_input_visits(|| {
        rt.set_focus(Some(inp_a_path), true);
    });
    assert_eq!(rev_visits, 3, "Settle must visit only the 3 indexed input nodes");
    assert!(
        rt.core().commit.has_revealed(),
        "non-endpoint Masking::Shown password field must still trigger commit.note_revealed()",
    );
}

#[test]
fn hover_group_flag_tracks_focus_entry_interaction_and_clears_on_unmount() {
    use crate::runtime::motion::props::P_HOVER;

    fn view(show_group: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().key("root").size(300.0, 200.0);
        if *show_group {
            root = root.child(
                col().key("grp").size(160.0, 40.0)
                    .hover_group()
                    .hover_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                    .child(button("in-grp")),
            );
        }
        root.child(button("out-a")).child(button("out-b"))
    }

    let mut rt = Runtime::new(true, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().tree.has_hover_group, "mounted hover_group sets TreeState::has_hover_group");

    let grp_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("grp")).unwrap().id;
    let in_grp = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("in-grp")).unwrap().path.to_string();
    let out_a = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("out-a")).unwrap().path.to_string();
    let out_b = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("out-b")).unwrap().path.to_string();

    // Entering and leaving the hover_group via keyboard focus runs update_interaction and flips P_HOVER.
    let passes_before = rt.core().pointer.hover_hold().interaction_passes;
    rt.set_focus(Some(in_grp), true);
    assert_eq!(rt.core().pointer.hover_hold().interaction_passes, passes_before + 1);
    assert_eq!(rt.scene.store().target(grp_id, P_HOVER).unwrap_or(0.0), 1.0, "keyboard focus in hover_group lights P_HOVER");

    rt.set_focus(Some(out_a.clone()), true);
    assert_eq!(rt.core().pointer.hover_hold().interaction_passes, passes_before + 2);
    assert_eq!(rt.scene.store().target(grp_id, P_HOVER).unwrap_or(0.0), 0.0, "keyboard focus leaving hover_group clears P_HOVER");

    // Unmounting the hover_group clears TreeState::has_hover_group so subsequent focus moves skip update_interaction.
    rt.update(|show, tx| { *show = false; tx.instant(); });
    rt.frame(0.0);
    assert!(!rt.core().tree.has_hover_group, "unmounting the last hover_group clears TreeState::has_hover_group");
    let passes_after = rt.core().pointer.hover_hold().interaction_passes;
    rt.set_focus(Some(out_b), true);
    assert_eq!(focused(&rt), "out-b");
    rt.set_focus(Some(out_a), true);
    assert_eq!(focused(&rt), "out-a");
    assert_eq!(
        rt.core().pointer.hover_hold().interaction_passes,
        passes_after,
        "focus transitions without any hover_group must skip update_interaction",
    );
}

#[test]
fn tab_order_roving_focus_group_walks_ancestors_once_per_member() {
    struct RovingState {
        selected: Option<usize>,
    }
    const N: usize = 500;
    fn roving_view(s: &RovingState, _: &mut Cx<RovingState>) -> El {
        col()
            .key("root")
            .size(400.0, 600.0)
            .child(button("before"))
            .child(
                col()
                    .key("grp")
                    .focus_group()
                    .children((0..N).map(|i| {
                        button(&format!("item-{i}"))
                            .role("radio")
                            .focus_selected(s.selected == Some(i))
                    }))
                    .child(button("neg-item").role("radio").tab_index(-1)),
            )
            .child(button("after"))
    }

    let mut rt = Runtime::new(RovingState { selected: None }, roving_view, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    fn keys<'a>(rt: &'a Runtime<RovingState>, ids: &[usize]) -> Vec<&'a str> {
        ids.iter().filter_map(|&i| rt.tree.nodes[i].key.as_deref()).collect()
    }

    // Default (no focused/selected): picks first group member with linear ancestor walks.
    let (order_first, walks_first) = query::count_focus_group_walks(|| rt.core().tab_order());
    assert_eq!(keys(&rt, &order_first), vec!["before", "item-0", "after"]);
    assert!(walks_first <= N + 16, "expected linear ancestor walks for N={N}, got {walks_first}");

    // Selected member wins over first.
    rt.update(|s, tx| { tx.instant(); s.selected = Some(321); });
    rt.frame(0.0);
    let (order_sel, walks_sel) = query::count_focus_group_walks(|| rt.core().tab_order());
    assert_eq!(keys(&rt, &order_sel), vec!["before", "item-321", "after"]);
    assert!(walks_sel <= N + 16, "expected linear ancestor walks with selected, got {walks_sel}");

    // Focused member wins over selected.
    let item42_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("item-42")).unwrap().path.to_string();
    rt.set_focus(Some(item42_path), true);
    let (order_foc, walks_foc) = query::count_focus_group_walks(|| rt.core().tab_order());
    assert_eq!(keys(&rt, &order_foc), vec!["before", "item-42", "after"]);
    assert!(walks_foc <= N + 16, "expected linear ancestor walks with focused, got {walks_foc}");

    // Focused `tab_index(-1)` member substitutes as the group's single Tab stop.
    let neg_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("neg-item")).unwrap().path.to_string();
    rt.set_focus(Some(neg_path), true);
    let (order_neg, walks_neg) = query::count_focus_group_walks(|| rt.core().tab_order());
    assert_eq!(keys(&rt, &order_neg), vec!["before", "neg-item", "after"]);
    assert!(walks_neg <= N + 16, "expected linear ancestor walks with focused tab_index(-1), got {walks_neg}");
}
#[test]
fn non_tab_nav_key_focus_ring_requires_movement_or_control_action() {
    #[derive(Default)]
    struct App { consumed: usize, open: bool, value: i32 }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col().key("root").size(300.0, 300.0)
            .child(button("consume").on_key(|s: &mut App, ev, _| {
                if ev.key == Key::Down { s.consumed += 1; true } else { false }
            }))
            .child(button("move-true").on_key(|_: &mut App, ev, tx| {
                if ev.key == Key::Down { tx.focus("other", true); true } else { false }
            }))
            .child(button("move-keys").on_key(|_: &mut App, ev, tx| {
                if ev.key == Key::Down { tx.focus("other", tx.by_keys()); true } else { false }
            }))
            .child(button("other"))
            .child(col().role("radiogroup").focus_group()
                .child(button("r0").role("radio")).child(button("r1").role("radio")))
            .child(button("combo").role("combobox").on_press(|s: &mut App| s.open = true))
            .child(button("slider").role("slider")
                .on_step(|s: &mut App, d, _| s.value += d)
                .on_step_limit(|s: &mut App, end, _| s.value = if end { 10 } else { 0 }));
        if s.open {
            root = root.child(col().key("popup").absolute(120.0, 0.0).focus_return("combo")
                .modal(true, |s: &mut App| s.open = false)
                .child(col().role("listbox").focus_group()
                    .child(button("opt0").role("option").focus_highlight(crate::Color::WHITE))
                    .child(button("opt1").role("option").focus_highlight(crate::Color::WHITE))));
        }
        root
    }
    let click = |rt: &mut Runtime<App>, k: &str| {
        let (x, y) = rt.find(k).unwrap();
        rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    };
    let ring = |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.focus_visible);
    let mut rt = Runtime::new(App::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click(&mut rt, "consume");
    press(&mut rt, Key::Down);
    assert_eq!((rt.state.consumed, focused(&rt).as_str(), ring(&rt)), (1, "consume", false));

    click(&mut rt, "move-true");
    press(&mut rt, Key::Down);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("other", true));

    click(&mut rt, "move-keys");
    press(&mut rt, Key::Down);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("other", true));

    click(&mut rt, "r0");
    press(&mut rt, Key::Right);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("r1", true));

    click(&mut rt, "consume");
    press(&mut rt, Key::Tab);
    assert!(ring(&rt));

    click(&mut rt, "combo");
    assert!((rt.state.open, focused(&rt).as_str(), ring(&rt)) == (true, "opt0", false));
    press(&mut rt, Key::Down);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("opt0", true));
    rt.pointer_down(290.0, 290.0); rt.pointer_up(290.0, 290.0); rt.frame(0.0);
    assert_eq!((rt.state.open, focused(&rt).as_str(), ring(&rt)), (false, "combo", false));

    press(&mut rt, Key::Down);
    assert_eq!((rt.state.open, focused(&rt).as_str(), ring(&rt)), (true, "opt0", true));
    rt.pointer_down(290.0, 290.0); rt.pointer_up(290.0, 290.0); rt.frame(0.0);

    click(&mut rt, "slider");
    press(&mut rt, Key::Right);
    assert_eq!((rt.state.value, ring(&rt)), (1, true));
    click(&mut rt, "slider");
    press(&mut rt, Key::End);
    assert_eq!((rt.state.value, ring(&rt)), (10, true));
}
