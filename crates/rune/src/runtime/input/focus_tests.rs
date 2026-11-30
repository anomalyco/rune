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
