use super::*;

/// One state for the key routing tests: each state type builds a whole `Runtime<S>`.
#[derive(Default)]
struct Keys {
    pane: usize, seen: Vec<Option<String>>, field: crate::TextEdit, named: crate::TextEdit,
    sheet: bool, page: bool, value: i32, steps: Vec<i32>, log: Vec<&'static str>, app: Vec<Key>,
}

#[derive(Default)]
struct Menu { open: bool, checked: Option<usize>, picks: Vec<usize>, follows: bool, search: bool, field: crate::TextEdit, items: Option<&'static [&'static str]> }
const ITEMS: [&str; 4] = ["Alpha", "Beta", "Bravo", "Charlie"];
fn menu_view(s: &Menu, _: &mut Cx<Menu>) -> El {
    let mut root = col().key("root").size(300.0, 300.0)
        .child(button("popup").role("combobox").on_press(|s: &mut Menu| s.open = true))
        .child(button("plain"));
    if s.open {
        let mut list = col().key("menu").role("menu").focus_group();
        if s.follows { list = list.focus_follows(); }
        root = root.child(col().key("surface").absolute(100.0, 100.0).focus_return("popup")
            .modal(true, |s: &mut Menu| s.open = false)
            .children(s.search.then(|| crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                .key("field").size(80.0, 20.0).on_edit(|s: &mut Menu| &mut s.field)))
            .child(list.children(s.items.unwrap_or(&ITEMS).iter().enumerate().map(|(i, label)| {
                el().key(*label).label(*label).size(80.0, 20.0).focusable(true)
                    .focus_selected(s.checked == Some(i)).focus_highlight(crate::Color::WHITE)
                    .on_press(move |s: &mut Menu| { s.picks.push(i); s.open = s.follows; })
            }))));
    }
    root
}
fn menu_runtime(state: Menu) -> Runtime<Menu> {
    let mut rt = Runtime::new(state, menu_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0); rt
}
fn highlighted(rt: &Runtime<Menu>) -> Option<String> {
    rt.tree.iter_slot_nodes().find(|&(i, n)| n.focus.highlight.is_some() && rt.highlight_visible(i))
        .and_then(|(_, n)| n.key.as_deref().map(str::to_owned))
}

#[test]
fn menu_arrows_wrap_vertically_and_return_focus_on_escape() {
    let mut rt = menu_runtime(Menu::default());
    let (x, y) = rt.find("popup").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert_eq!(focused(&rt), "Alpha");
    assert_eq!(highlighted(&rt), None, "a pointer-opened menu shows no highlight yet");
    press(&mut rt, Key::Enter);
    assert!(rt.state.open && rt.state.picks.is_empty(), "Return chooses no hidden highlight");
    press(&mut rt, Key::Down);
    assert_eq!(highlighted(&rt).as_deref(), Some("Alpha"), "the first arrow reveals the highlight");
    press(&mut rt, Key::Down); assert_eq!(focused(&rt), "Beta");
    press(&mut rt, Key::Right); assert_eq!(focused(&rt), "Beta", "Left and Right do not move in a menu");
    press(&mut rt, Key::End); assert_eq!(focused(&rt), "Charlie");
    press(&mut rt, Key::Down); assert_eq!(focused(&rt), "Alpha");
    press(&mut rt, Key::Up); assert_eq!(focused(&rt), "Charlie");
    press(&mut rt, Key::Home); assert_eq!(focused(&rt), "Alpha");
    assert!(rt.state.picks.is_empty(), "moving does not choose");
    press(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused(&rt), "popup");
}

#[test]
fn a_hidden_highlight_appears_on_the_checked_item_or_from_the_end() {
    let mut rt = menu_runtime(Menu { open: true, checked: Some(2), ..Default::default() });
    assert_eq!(focused(&rt), "Bravo", "a popup opens on its checked item");
    press(&mut rt, Key::Up);
    assert_eq!(focused(&rt), "Bravo");
    let mut rt = menu_runtime(Menu { open: true, ..Default::default() });
    press(&mut rt, Key::Up);
    assert_eq!(focused(&rt), "Charlie", "Up into an unchecked menu starts from the bottom");
}

#[test]
fn type_select_matches_prefixes_and_cycles_a_repeated_letter() {
    let mut rt = menu_runtime(Menu { open: true, ..Default::default() });
    press(&mut rt, Key::Text("b".into())); assert_eq!(focused(&rt), "Beta");
    press(&mut rt, Key::Text("r".into())); assert_eq!(focused(&rt), "Bravo");
    rt.kbd.age_type_select(focus_machine::TYPE_SELECT_PAUSE + 0.1);
    press(&mut rt, Key::Text("c".into())); assert_eq!(focused(&rt), "Charlie", "a pause starts a new prefix");
    rt.kbd.age_type_select(focus_machine::TYPE_SELECT_PAUSE + 0.1);
    press(&mut rt, Key::Text("b".into())); assert_eq!(focused(&rt), "Beta");
    press(&mut rt, Key::Text("b".into())); assert_eq!(focused(&rt), "Bravo");
    press(&mut rt, Key::Text("b".into())); assert_eq!(focused(&rt), "Beta");
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.picks, [1]);
    assert!(!rt.state.open);
}

#[test]
fn type_select_includes_space_while_prefix_is_active() {
    const OPTS: [&str; 3] = ["Pilates Basic", "Pilates Flow", "Pilates Sculpt"];
    let mut rt = menu_runtime(Menu { open: true, items: Some(&OPTS), ..Default::default() });
    for ch in "pilates sculpt".chars() {
        press(&mut rt, Key::Text(ch.to_string()));
    }
    assert_eq!(focused(&rt), "Pilates Sculpt");
    assert!(rt.state.open && rt.state.picks.is_empty(), "space inside active prefix must not choose");
    press(&mut rt, Key::Text(" ".into()));
    assert!(rt.state.open && rt.state.picks.is_empty(), "unmatched space inside active prefix must not choose");
    rt.kbd.age_type_select(focus_machine::TYPE_SELECT_PAUSE + 0.1);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.picks, [2], "space after pause chooses the highlighted option");
    assert!(!rt.state.open);
}

#[test]
fn pointer_and_keys_share_one_highlight_but_fields_keep_focus() {
    let mut rt = menu_runtime(Menu { open: true, ..Default::default() });
    let (x, y) = rt.find("Bravo").unwrap();
    rt.pointer_move(x, y); rt.frame(0.0);
    assert_eq!(highlighted(&rt).as_deref(), Some("Bravo"));
    assert!(!rt.elements().iter().any(|e| e.focus_visible), "a pointer highlight is not a focus ring");
    press(&mut rt, Key::Down); assert_eq!(highlighted(&rt).as_deref(), Some("Charlie"));
    rt.pointer_move(5.0, 290.0); rt.frame(0.0);
    assert_eq!(highlighted(&rt).as_deref(), Some("Charlie"), "leaving rows keeps a keyboard highlight");

    let mut rt = menu_runtime(Menu { open: true, search: true, ..Default::default() });
    assert_eq!(focused(&rt), "field");
    let (x, y) = rt.find("Beta").unwrap();
    rt.pointer_move(x, y); rt.frame(0.0);
    assert_eq!(focused(&rt), "field", "hovering results never takes focus from their search field");
}

#[test]
fn follows_presses_as_it_moves_and_popups_open_on_arrows() {
    let mut rt = menu_runtime(Menu { follows: true, ..Default::default() });
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "popup");
    press(&mut rt, Key::Down);
    assert!(rt.state.open, "Down opens a popup button");
    assert_eq!(focused(&rt), "Alpha");
    press(&mut rt, Key::Down); press(&mut rt, Key::Down);
    assert_eq!(rt.state.picks, [1, 2], "each move presses the item it reaches");
}

#[test]
fn without_full_keyboard_access_tab_visits_only_fields_and_lists() {
    use crate::{text_input, TextEdit, TextStyle};
    fn view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(200.0, 200.0)
            .child(text_input(s, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 30.0).on_edit(|s: &mut TextEdit| s))
            .child(button("button"))
            .child(col().role("list").focus_group().child(button("row0").focus_selected(true)).child(button("row1")))
    }
    let mut rt = Runtime::new(TextEdit::new(""), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "field");
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "row0", "buttons are skipped, lists are not");
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "field");
    rt.set_full_keyboard_access(true);
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "button");
    rt.set_full_keyboard_access(false);
    rt.set_tab_visits_controls(true);
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "row0");
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "field");
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "button", "the app's opt-in wins over the system setting");
}

#[test]
fn option_tab_visits_every_control_on_macos_only() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.option_tab();
        col().size(200.0, 200.0).child(button("first")).child(button("second"))
    }
    let option_tab = |rt: &mut Runtime<()>, shift: bool| { rt.key(KeyEvent { key: Key::Tab, mods: Mods { alt: true, shift, ..Mods::default() } }); rt.frame(0.0); };
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);
    option_tab(&mut rt, false);
    if cfg!(target_os = "macos") {
        assert_eq!(focused(&rt), "first", "Option-Tab reaches a button with Keyboard navigation off");
        option_tab(&mut rt, false); assert_eq!(focused(&rt), "second");
        option_tab(&mut rt, true); assert_eq!(focused(&rt), "first", "Shift-Option-Tab goes back");
    } else {
        assert!(!rt.has_focus(), "Alt+Tab is the system's window switcher off macOS");
    }
}

#[test]
fn by_default_option_tab_leaves_focus_alone() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(button("first")).child(button("second"))
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(0.0);
    assert!(!rt.has_focus(), "without Cx::option_tab a key with Option held moves no focus");
}

#[test]
fn on_key_tells_a_key_nothing_focused_had_from_one_a_control_passed_on() {
    fn view(_: &Keys, _: &mut Cx<Keys>) -> El {
        col().size(200.0, 200.0).child(button("switch")).child(el().size(30.0, 30.0).focusable(true))
    }
    let mut rt = Runtime::new(Keys::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        s.seen.push(tx.focused().map(str::to_owned));
        // System Settings: plain Down changes the pane only while no control has focus.
        if ev.key == Key::Down && tx.focused().is_none() { s.pane += 1; return true; }
        false
    });
    rt.frame(0.0);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.pane, 1);
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "switch");
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.pane, 1, "Down the focused switch passed on doesn't change the pane");
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Down);
    // The first Tab reaches on_key before focus moves; the second never does.
    assert_eq!(rt.state.seen, [None, None, Some("switch".into()), Some("#1".into())]);
}

#[test]
fn a_control_without_a_ring_draws_the_default_one_from_the_keyboard_only() {
    fn view(s: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        let control = |key: &str| el().key(key).size(40.0, 20.0).radius(6.0).fill(crate::Color::WHITE).focusable(true);
        let field = crate::text_input(s, crate::TextStyle::new(14.0, 400.0)).key("field").size(80.0, 20.0)
            .on_edit(|s: &mut crate::TextEdit| s);
        let menu = col().key("menu").role("menu").focus_group().child(control("item"));
        col().padding(20.0).gap(10.0).items_start()
            .child(control("plain"))
            .child(control("off").no_focus_ring())
            .child(control("own").child(el().key("knob").size(10.0, 10.0).focus_ring(2.0, 1.0, crate::Color::BLACK)))
            .child(field)
            .child(menu)
    }
    let mut rt = Runtime::new(crate::TextEdit::new(""), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    let rings = |rt: &Runtime<crate::TextEdit>| -> Vec<([f32; 4], [f32; 4], f32)> {
        rt.instances.iter().filter(|i| i.fill == [0.0; 4] && i.border[3] > 0.0 && i.kind() == Some(crate::render::Kind::Rect))
            .map(|i| (i.rect, i.border, i.radii[0])).collect()
    };
    assert!(rings(&rt).is_empty());
    rt.pointer_down(30.0, 30.0); rt.pointer_up(30.0, 30.0); rt.frame(0.0);
    assert_eq!(focused(&rt), "plain");
    assert!(rings(&rt).is_empty(), "a click focuses without a ring");
    let tab_to = |rt: &mut Runtime<crate::TextEdit>, key: &str| {
        for _ in 0..10 { press(rt, Key::Tab); if focused(rt) == key { return; } }
        panic!("Tab never reached {key}");
    };
    tab_to(&mut rt, "plain");
    let focus = crate::SystemAccent::DEFAULT.focus(true).premul(1.0);
    assert_eq!(rings(&rt), [([17.0, 17.0, 46.0, 26.0], focus, 9.0)], "3 points outside, radii grown by 3");
    tab_to(&mut rt, "off");
    assert!(rings(&rt).is_empty(), "no_focus_ring");
    tab_to(&mut rt, "own");
    assert_eq!(rings(&rt).len(), 1, "a child's ring replaces the default one");
    assert_eq!(rings(&rt)[0].1, crate::Color::BLACK.premul(1.0));
    tab_to(&mut rt, "field");
    assert!(rings(&rt).is_empty(), "the caret shows a field's focus");
    tab_to(&mut rt, "item");
    assert!(rings(&rt).is_empty(), "a menu item's highlight shows its focus");
}

#[test]
fn return_presses_the_default_button_and_space_the_focused_one() {
    fn view(s: &Keys, _: &mut Cx<Keys>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0);
        let mut root = col().size(300.0, 300.0)
            .child(crate::text_input(&s.field, style).key("field").size(100.0, 20.0).on_edit(|s: &mut Keys| &mut s.field))
            .child(crate::text_input(&s.named, style).key("named").size(100.0, 20.0).on_edit(|s: &mut Keys| &mut s.named)
                .on_submit(|s: &mut Keys, _| s.log.push("submit")))
            .child(col().key("list").role("listbox").focus_group()
                .child(button("row").on_press(|s: &mut Keys| s.log.push("row"))))
            .child(button("later").on_press(|s: &mut Keys| s.log.push("later")))
            .child(button("continue").default_button().on_press(|s: &mut Keys| s.log.push("continue")))
            .child(button("hidden").default_button().opacity(0.0).on_press(|s: &mut Keys| s.log.push("hidden")));
        if s.sheet {
            root = root.child(col().key("sheet").absolute(150.0, 0.0).size(100.0, 100.0)
                .modal(true, |s: &mut Keys| s.sheet = false)
                .child(button("cancel").on_press(|s: &mut Keys| s.sheet = false))
                .child(button("done").default_button().on_press(|s: &mut Keys| { s.log.push("done"); s.sheet = false; })));
        }
        root
    }
    let mut rt = Runtime::new(Keys::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| { if ev.key == Key::Enter { s.log.push("on_key"); } false });
    rt.frame(0.0);
    let log = |rt: &mut Runtime<Keys>| std::mem::take(&mut rt.state.log);
    hold(&mut rt, Key::Enter);
    assert_eq!(log(&mut rt), ["continue"], "nothing focused: the default button, once per press");
    let tab_to = |rt: &mut Runtime<Keys>, key: &str| {
        for _ in 0..10 { press(rt, Key::Tab); if focused(rt) == key { return; } }
        panic!("Tab never reached {key}");
    };
    tab_to(&mut rt, "later");
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(log(&mut rt), ["continue", "later"], "Return passes a focused button by; Space presses it");
    rt.key(KeyEvent { key: Key::Enter, mods: Mods { shift: true, ..Mods::default() } }); rt.frame(0.0);
    assert_eq!(log(&mut rt), ["on_key"], "a modified Return isn't the default button's");
    tab_to(&mut rt, "field");
    press(&mut rt, Key::Enter);
    assert_eq!(log(&mut rt), ["continue"], "a field with nothing to submit");
    tab_to(&mut rt, "named");
    press(&mut rt, Key::Enter);
    assert_eq!(log(&mut rt), ["submit"]);
    tab_to(&mut rt, "row");
    press(&mut rt, Key::Enter);
    assert_eq!(log(&mut rt), ["row"], "a list row takes Return");
    rt.state.sheet = true; rt.invalidate(); rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(log(&mut rt), ["done"], "a modal's default button, not the one behind it");
    assert!(!rt.state.sheet);
}

#[test]
fn a_focused_slider_steps_on_arrows_and_pages_and_jumps_on_home_and_end() {
    fn view(s: &Keys, _: &mut Cx<Keys>) -> El {
        let slider = el().key("volume").size(100.0, 20.0)
            .on_step(|s: &mut Keys, delta, _| { s.steps.push(delta); s.value = (s.value + delta).clamp(0, 100); });
        let slider = if s.page { slider } else { slider.on_step_limit(|s: &mut Keys, max, _| s.value = if max { 100 } else { 0 }) };
        col().size(200.0, 200.0).child(row().role("toolbar").focus_group().child(button("before")).child(slider))
    }
    let mut rt = Runtime::new(Keys { value: 50, ..Keys::default() }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| { s.app.push(ev.key.clone()); false });
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    assert_eq!(rt.elements().into_iter().find(|e| e.key.as_deref() == Some("volume")).unwrap().role, "slider");
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "before");
    press(&mut rt, Key::Right);
    assert_eq!(focused(&rt), "volume", "on_step makes it focusable");
    assert!(rt.state.steps.is_empty());
    for key in [Key::Left, Key::Down, Key::Right, Key::Up, Key::PageDown, Key::PageUp] { press(&mut rt, key); }
    assert_eq!(std::mem::take(&mut rt.state.steps), [-1, -1, 1, 1, -10, 10]);
    assert_eq!(focused(&rt), "volume", "the toolbar's arrows don't take focus off it");
    hold(&mut rt, Key::Right);
    assert_eq!((std::mem::take(&mut rt.state.steps), rt.state.value), (vec![1, 1, 1], 53), "held arrows repeat");
    press(&mut rt, Key::End);
    assert_eq!(rt.state.value, 100);
    press(&mut rt, Key::Home);
    assert_eq!(rt.state.value, 0);
    rt.state.page = true; rt.invalidate(); rt.frame(0.0);
    rt.state.app.clear();
    rt.state.value = 50;
    press(&mut rt, Key::Home);
    assert_eq!(rt.state.value, 50, "without on_step_limit Home and End aren't the slider's");
    assert_eq!(focused(&rt), "volume", "nor the toolbar's: they go on to the app");
    rt.key(KeyEvent { key: Key::Right, mods: Mods { shift: true, ..Mods::default() } }); rt.frame(0.0);
    assert!(rt.state.steps.is_empty(), "a modified arrow isn't a step");
    assert_eq!(focused(&rt), "volume", "and doesn't move the toolbar's focus");
    assert_eq!(std::mem::take(&mut rt.state.app), [Key::Home, Key::Right]);
}

#[test]
fn shift_modified_keys_past_tab_go_to_the_app_and_press_nothing() {
    fn view(_: &Keys, _: &mut Cx<Keys>) -> El {
        col().size(200.0, 200.0)
            .child(button("go").on_press(|s: &mut Keys| s.log.push("go")))
            .child(col().key("list").role("listbox").focus_group()
                .child(button("apple").label("apple").on_press(|s: &mut Keys| s.log.push("apple")))
                .child(button("banana").label("banana").on_press(|s: &mut Keys| s.log.push("banana"))))
    }
    let mut rt = Runtime::new(Keys::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| { s.app.push(ev.key.clone()); false });
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    let shifted = |rt: &mut Runtime<Keys>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } }); rt.frame(0.0);
    };
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "go");
    shifted(&mut rt, Key::Text(" ".into()));
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "apple");
    shifted(&mut rt, Key::Enter);
    shifted(&mut rt, Key::Down);
    assert_eq!(focused(&rt), "apple", "Shift-Down is the app's (to extend a selection, say)");
    assert!(rt.state.log.is_empty(), "Shift-Space and Shift-Return press nothing");
    assert_eq!(rt.state.app, [Key::Tab, Key::Text(" ".into()), Key::Enter, Key::Down], "the first Tab found nothing focused");
    shifted(&mut rt, Key::Text("B".into()));
    assert_eq!(focused(&rt), "banana", "a capital still type-selects");
    shifted(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "go", "Shift-Tab still goes back");
}

#[test]
fn return_and_escape_confirm_and_cancel_a_composition_and_nothing_else() {
    fn view(s: &Keys, _: &mut Cx<Keys>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0);
        col().size(300.0, 300.0)
            .child(crate::text_input(&s.field, style).key("field").size(100.0, 20.0).on_edit(|s: &mut Keys| &mut s.field))
            .child(crate::text_input(&s.named, style).key("named").size(100.0, 20.0).on_edit(|s: &mut Keys| &mut s.named)
                .on_submit(|s: &mut Keys, _| s.log.push("submit")))
            .child(button("continue").default_button().on_press(|s: &mut Keys| s.log.push("continue")))
    }
    let mut rt = Runtime::new(Keys::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| { if ev.key == Key::Escape { s.log.push("escape"); } false });
    rt.frame(0.0);
    for (field, after) in [("field", "continue"), ("named", "submit")] {
        for _ in 0..4 { if rt.elements().iter().any(|e| e.focused && e.key.as_deref() == Some(field)) { break; } press(&mut rt, Key::Tab); }
        assert_eq!(focused(&rt), field);
        rt.ime(crate::Ime::Preedit("ka".into(), None, Vec::new())); rt.frame(0.0);
        press(&mut rt, Key::Enter);
        press(&mut rt, Key::Escape);
        assert!(rt.state.log.is_empty(), "{field}: the composition's Return and Escape: {:?}", rt.state.log);
        assert_eq!(focused(&rt), field, "Escape cancels the composition, not the field's focus");
        rt.ime(crate::Ime::Commit("か".into())); rt.frame(0.0);
        press(&mut rt, Key::Enter);
        assert_eq!(std::mem::take(&mut rt.state.log), [after], "{field}: Return once it's committed");
    }
    assert_eq!((rt.state.field.text.as_str(), rt.state.named.text.as_str()), ("か", "か"));
}

#[test]
fn a_focused_link_draws_no_default_ring_and_is_what_tx_focused_names() {
    fn view(_: &Keys, _: &mut Cx<Keys>) -> El {
        let text = "see the docs";
        col().size(300.0, 100.0).child(crate::rich(text, Vec::new()).key("para").w(200.0)
            .link(crate::Link::new(8..12, "docs"))
            .on_link(|_: &mut Keys, _, _| {}))
    }
    let mut rt = Runtime::new(Keys::default(), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, _, tx| { s.seen.push(tx.focused().map(str::to_owned)); false });
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    let link = rt.elements().into_iter().find(|e| e.focused).unwrap();
    assert_eq!(link.key.as_deref(), Some("docs"));
    let rings = rt.instances.iter().filter(|i| i.fill == [0.0; 4] && i.border[3] > 0.0 && i.kind() == Some(crate::render::Kind::Rect)).count();
    assert_eq!(rings, 0, "the link's own look shows its focus, not a ring round the paragraph");
    assert_eq!(rt.state.seen, [None], "Tab with nothing focused");
    press(&mut rt, Key::Text("x".into()));
    assert_eq!(rt.state.seen, [None, Some("docs".to_owned())]);
}

#[test]
fn keyboard_focus_scrolls_into_view() {
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().key("root").size(200.0, 200.0).child(button("before"))
            .child(col().key("viewport").size(200.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).clip_soft(0.0)
                .child(col().role("list").focus_group().children((0..10).map(|i| button(&format!("row{i}"))))))
            .child(button("after"))
    }
    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let visible = |rt: &Runtime<State>, key: &str| {
        let (_, y) = rt.find(key).unwrap();
        let (_, top) = rt.find("viewport").unwrap();
        (top - 50.0..=top + 50.0).contains(&y)
    };
    assert!(!visible(&rt, "row9"));
    key(&mut rt, Key::Tab, false); key(&mut rt, Key::Tab, false);
    key(&mut rt, Key::End, false);
    assert_eq!(focused(&rt), "row9");
    assert!(visible(&rt, "row9"), "arrows reveal the row they reach");
    key(&mut rt, Key::Tab, false); key(&mut rt, Key::Tab, true);
    key(&mut rt, Key::Home, false);
    assert!(visible(&rt, "row0"));
    rt.wheel(100.0, 100.0, -2000.0); rt.frame(0.0);
    key(&mut rt, Key::Tab, true); key(&mut rt, Key::Tab, false);
    assert_eq!(focused(&rt), "row0");
    assert!(visible(&rt, "row0"), "Tab reveals the control it reaches");
}

#[test]
fn list_arrows_stop_at_the_ends() {
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 200.0)
            .child(col().role("list").focus_group().children((0..3).map(|i| button(&format!("row{i}")))))
    }
    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    key(&mut rt, Key::Tab, false);
    assert_eq!(focused(&rt), "row0");
    key(&mut rt, Key::Up, false);
    assert_eq!(focused(&rt), "row0", "Up from the first row stays");
    key(&mut rt, Key::End, false);
    key(&mut rt, Key::Down, false);
    assert_eq!(focused(&rt), "row2", "Down from the last row stays");
    key(&mut rt, Key::Up, false);
    assert_eq!(focused(&rt), "row1");
}

#[test]
fn focus_follows_an_app_selection_in_a_source_list() {
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 200.0).child(col().role("list").focus_group().focus_follows().children((0..3).map(|i| {
            button(&format!("row{i}")).focus_selected(s.selected == i).on_press(move |s: &mut State| s.selected = i)
        })))
    }
    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    key(&mut rt, Key::Tab, false);
    assert_eq!(focused(&rt), "row0");
    rt.update(|s, _| s.selected = 2);
    rt.frame(0.0);
    assert_eq!(focused(&rt), "row2", "a shortcut's selection takes the focus with it");
    assert!(rt.elements().iter().any(|e| e.focused && e.focus_visible), "and keeps the keyboard ring");
    key(&mut rt, Key::Up, false);
    assert_eq!((focused(&rt).as_str(), rt.state.selected), ("row1", 1));
}

#[derive(Default)]
struct Held { presses: usize, opens: usize, menu: bool, picks: Vec<usize>, modals: u8, submits: usize, app: usize, field: crate::TextEdit }
fn held_view(s: &Held, _: &mut Cx<Held>) -> El {
    let mut root = col().key("root").size(300.0, 300.0)
        .child(button("press").on_press(|s: &mut Held| s.presses += 1))
        .child(button("popup").role("combobox").on_press(|s: &mut Held| { s.opens += 1; s.menu = !s.menu; }))
        .child(crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0)).single_line().key("field").size(80.0, 20.0)
            .on_edit(|s: &mut Held| &mut s.field).on_submit(|s: &mut Held, _| s.submits += 1))
        .child(button("plain"));
    if s.menu {
        root = root.child(col().key("surface").absolute(100.0, 100.0).focus_return("popup")
            .modal(true, |s: &mut Held| s.menu = false)
            .child(col().key("menu").role("menu").focus_group().children(ITEMS.iter().enumerate().map(|(i, label)| {
                el().key(*label).label(*label).size(80.0, 20.0).focusable(true).focus_highlight(crate::Color::WHITE)
                    .on_press(move |s: &mut Held| { s.picks.push(i); s.menu = false; })
            }))));
    }
    if s.modals >= 1 {
        root = root.child(col().key("one").absolute(0.0, 150.0).size(100.0, 100.0)
            .modal(true, |s: &mut Held| s.modals -= 1).child(button("in-one")));
    }
    if s.modals >= 2 {
        root = root.child(col().key("two").absolute(150.0, 150.0).size(100.0, 100.0)
            .modal(true, |s: &mut Held| s.modals -= 1).child(button("in-two")));
    }
    root
}
fn held_runtime(state: Held) -> Runtime<Held> {
    let mut rt = Runtime::new(state, held_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, _, _| { s.app += 1; false });
    rt.frame(0.0); rt
}
/// A first press and two auto-repeats.
fn hold<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key: key.clone(), mods: Mods::default() }); rt.frame(0.0);
    for _ in 0..2 { rt.repeat_key(KeyEvent { key: key.clone(), mods: Mods::default() }); rt.frame(0.0); }
}

#[test]
fn held_activation_keys_fire_once_while_navigation_repeats() {
    let mut rt = held_runtime(Held::default());
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "press");
    hold(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.presses, 1, "Space presses a button once per press");
    hold(&mut rt, Key::Enter);
    assert_eq!(rt.state.presses, 1, "Return passes a focused button by");
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "popup");
    hold(&mut rt, Key::Down);
    assert_eq!(rt.state.opens, 1, "arrows open a popup button once");
    assert!(rt.state.menu);
    assert_eq!(focused(&rt), "Bravo", "held arrows keep moving inside the open menu");
    hold(&mut rt, Key::Enter);
    assert_eq!(rt.state.picks, [2], "a menu item chooses once");
    assert_eq!(focused(&rt), "popup");
    assert_eq!(rt.state.opens, 1, "the repeat does not reopen the popup that took focus back");
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "field");
    hold(&mut rt, Key::Enter);
    assert_eq!(rt.state.submits, 1, "a field submits once per press");
    hold(&mut rt, Key::Text("x".into()));
    hold(&mut rt, Key::Backspace);
    assert_eq!(rt.state.field.text, "", "held keys type and delete");
    let app = rt.state.app;
    hold(&mut rt, Key::Escape);
    assert!(!rt.has_focus(), "Escape blurs the field");
    assert_eq!(rt.state.app, app, "and its repeats reach nothing once focus has gone");
    rt.state.app = 0;
    press(&mut rt, Key::Tab); assert_eq!(focused(&rt), "press");
    hold(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "plain", "held Tab keeps moving focus");
}

#[test]
fn held_return_on_a_hidden_highlight_keeps_it_hidden() {
    let mut rt = menu_runtime(Menu::default());
    let (x, y) = rt.find("popup").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert_eq!(focused(&rt), "Alpha");
    for key in [Key::Enter, Key::Text(" ".into())] {
        hold(&mut rt, key);
        assert_eq!(highlighted(&rt), None, "a repeat must not reveal the highlight");
    }
    assert!(rt.state.open && rt.state.picks.is_empty());
}

#[test]
fn held_escape_closes_one_modal_and_its_repeats_reach_nothing_after() {
    let mut rt = held_runtime(Held { modals: 2, ..Held::default() });
    assert_eq!(focused(&rt), "in-two");
    hold(&mut rt, Key::Escape);
    assert_eq!(rt.state.modals, 1);
    assert_eq!(focused(&rt), "in-one");
    hold(&mut rt, Key::Escape);
    assert_eq!(rt.state.modals, 0);
    assert!(!rt.has_focus());
    assert_eq!(rt.state.app, 0, "repeats never fall through to the app after a dismissal");
}

#[test]
fn page_keys_move_a_scrolling_listbox_highlight_by_what_it_shows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 300.0).child(col().key("scroll").w_full().h(100.0).scroll(crate::ScrollSpec { stick_bottom: false })
            .child(col().key("list").role("listbox").focus_group()
                .children((0..20).map(|i| el().key(format!("item{i}")).w_full().h(20.0).focusable(true).role("option")))))
    }
    let mut rt = Runtime::new((), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_focus(Some(rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("item0")).unwrap().path.to_string()), true);
    rt.frame(0.0);
    let shown = |rt: &Runtime<()>, key: &str| {
        let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        e.rect[1] >= -0.5 && e.rect[1] + e.rect[3] <= 100.5
    };
    for (key, want) in [(Key::PageDown, "item4"), (Key::PageDown, "item8"), (Key::PageUp, "item4"), (Key::End, "item19"),
        (Key::PageDown, "item19"), (Key::PageUp, "item15"), (Key::Home, "item0"), (Key::PageUp, "item0")] {
        press(&mut rt, key.clone());
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert_eq!(focused(&rt), want, "after {key:?}");
        assert!(shown(&rt, want), "{want} scrolled into view");
    }
}

#[test]
fn a_blurred_field_that_leaves_hands_focus_to_the_button_after_it() {
    struct Form { open: bool, field: crate::TextEdit }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col().size(200.0, 100.0)
            .children(s.open.then(|| crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                .key("field").size(200.0, 40.0).on_edit(|s: &mut Form| &mut s.field)))
            .child(button("next"))
    }
    let mut rt = Runtime::new(Form { open: true, field: crate::TextEdit::new("") }, view,
        (200.0, 100.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "field");
    press(&mut rt, Key::Escape);
    assert!(!rt.has_focus(), "Escape blurs the field");
    rt.update(|s, _| s.open = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt), "next", "the button after the field takes the keyboard");
}

/// Three stacked fields, the first of them removable, for the fallback's guard tests.
struct Fields { open: bool, zero: bool, a: crate::TextEdit, b: crate::TextEdit, c: crate::TextEdit }
fn fields_view(s: &Fields, _: &mut Cx<Fields>) -> El {
    let style = || crate::TextStyle::new(14.0, 400.0);
    col().size(200.0, 150.0)
        .children(s.open.then(|| crate::text_input(&s.a, style()).key("a").size(200.0, 35.0)
            .on_edit(|s: &mut Fields| &mut s.a)))
        .child(crate::text_input(&s.b, style()).key("b").size(200.0, if s.zero { 0.0 } else { 35.0 })
            .on_edit(|s: &mut Fields| &mut s.b))
        .child(crate::text_input(&s.c, style()).key("c").size(200.0, 35.0).on_edit(|s: &mut Fields| &mut s.c))
}
fn fields(open: bool) -> Runtime<Fields> {
    let mut rt = Runtime::new(Fields { open, zero: false, a: crate::TextEdit::new(""), b: crate::TextEdit::new(""),
        c: crate::TextEdit::new("") }, fields_view, (200.0, 150.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt), "a");
    rt
}

#[test]
fn a_field_the_model_blurs_while_it_stays_hands_no_focus_on() {
    let mut rt = fields(true);
    rt.update(|s, _| s.a.focused = false);
    rt.frame(0.0);
    assert!(!rt.has_focus(), "the field is still here: clearing its flag focuses nothing else");
    assert!(!rt.state.b.focused && !rt.state.c.focused);
}

#[test]
fn a_fallback_skips_a_candidate_the_commit_collapsed() {
    let mut rt = fields(true);
    rt.update(|s, tx| { tx.instant(); s.open = false; s.zero = true; });
    rt.frame(0.0);
    assert_eq!(focused(&rt), "c", "a control the commit collapsed to no height takes no focus");
    assert!(!rt.state.b.focused, "the collapsed field has none");
    assert!(rt.state.c.focused);
}

#[test]
fn an_explicit_blur_hands_no_focus_on_when_its_field_goes() {
    let mut rt = fields(true);
    let was = rt.kbd.focus.owned();
    rt.update(|s, tx| { tx.blur(); s.open = false; });
    rt.frame(0.0);
    assert!(!rt.has_focus(), "Tx::blur says nothing has focus, even as the field leaves");
    assert!(!rt.state.b.focused && !rt.state.c.focused);
    assert_eq!(rt.kbd.focus.tab_start(), was.as_deref(), "Tab still starts from where the keyboard was");
}

#[test]
fn fallback_in_new_skips_collapsed_zero_size_controls() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("line").size(200.0, 40.0)
            .child(el().key("collapsed").size(0.0, 0.0).focusable(true))
            .child(el().key("visible").size(40.0, 20.0).focusable(true))
    }
    let mut rt = Runtime::new((), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let line = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("line")).unwrap().path.clone();
    let visible = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("visible")).unwrap().path.clone();
    let gone = format!("{line}/comment");
    let picked = rt.core().fallback_in_new_tree(&gone, &rt.tree, rt.geom());
    assert_eq!(picked.as_deref(), Some(visible.as_str()), "fallback_in_new must skip collapsed zero-size controls");
}

#[test]
fn on_step_on_a_text_field_leaves_left_and_right_to_the_caret() {
    fn view(s: &Keys, _: &mut Cx<Keys>) -> El {
        col().size(200.0, 100.0).child(crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0)).key("size").size(120.0, 24.0)
            .single_line().role("spinbutton").label("Size").on_edit(|s: &mut Keys| &mut s.field)
            .on_step(|s: &mut Keys, d, _| s.steps.push(d)))
    }
    let mut field = crate::TextEdit::new("42");
    field.focused = true;
    let mut rt = Runtime::new(Keys { field, ..Keys::default() }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.field.focus, 2);
    press(&mut rt, Key::Left);
    assert_eq!((rt.state.field.focus, rt.state.steps.as_slice()), (1, &[][..]), "Left moves the caret");
    press(&mut rt, Key::Right);
    assert_eq!((rt.state.field.focus, rt.state.steps.as_slice()), (2, &[][..]), "Right moves the caret");
    for key in [Key::Up, Key::Down, Key::PageUp, Key::PageDown] { press(&mut rt, key); }
    assert_eq!(rt.state.steps, [1, -1, 10, -10], "Up, Down and Page keys still step");
}

/// A context menu over the text selection, as a browser's: Shift+F10 or a right-click opens it,
/// its first item takes the keyboard, and the selection stays for the item to act on (it read
/// nothing, the selection cleared as the menu took focus). A text field in the menu taking
/// focus still takes the selection, as one anywhere else does, and so does a dialog's modal.
#[test]
fn a_menu_opened_over_the_text_selection_leaves_it_for_its_items() {
    #[derive(Default)]
    struct Picked { open: bool, search: bool, dialog: bool, field: crate::TextEdit, copied: Vec<String> }
    fn view(s: &Picked, _: &mut Cx<Picked>) -> El {
        let mut root = col().key("root").size(300.0, 300.0)
            .child(crate::text("hello world").key("t").font(crate::TextStyle::new(14.0, 400.0)).w(200.0).selectable(true));
        if s.dialog {
            root = root.child(col().key("sheet").role("dialog").absolute(100.0, 100.0)
                .modal(true, |s: &mut Picked| s.dialog = false)
                .child(el().key("Close").label("Close").size(80.0, 20.0).focusable(true)));
        }
        if s.open {
            root = root.child(col().key("surface").absolute(100.0, 100.0)
                .modal(true, |s: &mut Picked| s.open = false)
                .children(s.search.then(|| crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                    .key("field").size(80.0, 20.0).on_edit(|s: &mut Picked| &mut s.field)))
                .child(col().key("menu").role("menu").focus_group().child(
                    el().key("Copy").label("Copy").size(80.0, 20.0).focusable(true).on_press(|s: &mut Picked, tx: &mut Tx| {
                        s.copied.push(tx.text_selection().map_or(String::new(), |sel| sel.text().to_owned()));
                        s.open = false;
                    }),
                )));
        }
        root
    }
    let mut rt = Runtime::new(Picked::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_text("t", 6..11));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("world"));
    // Opened from the keyboard (the menu key): its item takes focus by keyboard.
    rt.update(|s, tx| { s.open = true; tx.focus("Copy", true); });
    rt.frame(0.0);
    assert_eq!(focused(&rt), "Copy");
    assert_eq!(rt.selected_text().as_deref(), Some("world"), "the menu leaves the selection");
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.copied, ["world"], "its item acts on the selection");
    assert!(!rt.state.open);
    assert_eq!(rt.selected_text().as_deref(), Some("world"), "and it's still there after the menu closes");
    // A menu with a text field: the field taking focus takes the selection, as before.
    rt.update(|s, tx| { s.open = true; s.search = true; tx.focus("field", true); });
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None, "a field in a menu takes the selection");
    // A dialog over the selection takes it, as before.
    rt.update(|s, tx| { s.open = false; s.search = false; tx.select_text("t", 0..5); });
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("hello"));
    rt.update(|s, tx| { s.dialog = true; tx.focus("Close", true); });
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None, "a dialog takes the selection");
}

/// The same over a selection across a group's texts (a reading column's paragraphs): while the
/// menu is open the selection is drawn (both texts' ranges), heard by its `on_selection_change`
/// element without clearing, and read whole by the menu's item.
#[test]
fn a_menu_over_a_selection_across_a_group_keeps_it_drawn_and_whole() {
    #[derive(Default)]
    struct Group { open: bool, cleared: usize, copied: Vec<String> }
    fn view(s: &Group, _: &mut Cx<Group>) -> El {
        let font = crate::TextStyle::new(14.0, 400.0);
        let mut root = col().key("root").size(300.0, 300.0).child(
            col().key("rows").selection_group(true)
                .on_selection_change(|s: &mut Group, change: &crate::SelectionChange, _: &mut Tx| if change.cleared() { s.cleared += 1; })
                .child(crate::text("first para").key("a").font(font).w(200.0).selectable(true))
                .child(crate::text("second para").key("b").font(font).w(200.0).selectable(true)),
        );
        if s.open {
            root = root.child(col().key("surface").absolute(100.0, 150.0)
                .modal(true, |s: &mut Group| s.open = false)
                .child(col().key("menu").role("menu").focus_group().child(
                    el().key("Copy").label("Copy").size(80.0, 20.0).focusable(true).on_press(|s: &mut Group, tx: &mut Tx| {
                        s.copied.push(tx.text_selection().map_or(String::new(), |sel| sel.text().to_owned()));
                        s.open = false;
                    }),
                )));
        }
        root
    }
    let mut rt = Runtime::new(Group::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("rows"));
    rt.frame(0.0);
    let whole = rt.selected_text().expect("selected");
    assert!(whole.contains("first para") && whole.contains("second para"), "{whole:?}");
    let boxes = rt.core().selection_by_path().len();
    assert_eq!(boxes, 2, "both texts drawn");
    rt.update(|s, tx| { s.open = true; tx.focus("Copy", true); });
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some(whole.as_str()), "the menu leaves the selection whole");
    assert_eq!(rt.core().selection_by_path().len(), boxes, "and drawn");
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.copied, std::slice::from_ref(&whole), "its item reads it whole");
    assert_eq!(rt.state.cleared, 0, "the group never heard it clear");
    assert_eq!(rt.selected_text().as_deref(), Some(whole.as_str()));
}

/// A menu opened over a dialog leaves what's behind the dialog to the dialog: an
/// `on_selection_change` behind it doesn't start hearing the dialog's selection.
#[test]
fn a_menu_over_a_dialog_leaves_what_is_behind_the_dialog_out_of_the_selection() {
    #[derive(Default)]
    struct Dlg { menu: bool, heard: usize }
    fn view(s: &Dlg, _: &mut Cx<Dlg>) -> El {
        let font = crate::TextStyle::new(14.0, 400.0);
        let mut dialog = col().key("dialog").role("dialog").absolute(20.0, 20.0).size(260.0, 200.0)
            .modal(true, |_: &mut Dlg| {})
            .child(crate::text("inside the dialog").key("inside").font(font).w(200.0).selectable(true));
        if s.menu {
            dialog = dialog.child(col().key("surface").absolute(40.0, 80.0).modal(true, |s: &mut Dlg| s.menu = false)
                .child(col().key("menu").role("menu").focus_group()
                    .child(el().key("item").label("Item").size(80.0, 20.0).focusable(true))));
        }
        col().key("root").size(300.0, 300.0)
            .on_selection_change(|s: &mut Dlg, _: &crate::SelectionChange, _: &mut Tx| s.heard += 1)
            .child(crate::text("behind").key("behind").font(font).w(200.0).selectable(true))
            .child(dialog)
    }
    let mut rt = Runtime::new(Dlg::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("inside"));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("inside the dialog"));
    let heard = rt.state.heard;
    rt.update(|s, tx| { s.menu = true; tx.focus("item", true); });
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.heard, heard, "the root behind the dialog hears nothing when a menu opens over it");
}

/// Cmd+A while a menu is open and nothing is selected selects nothing behind the menu, as
/// before: only a selection the menu was opened over stays live behind it.
#[test]
fn cmd_a_in_an_open_menu_with_nothing_selected_selects_nothing_behind_it() {
    #[derive(Default)]
    struct Doc { open: bool }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let font = crate::TextStyle::new(14.0, 400.0);
        let mut root = col().key("root").size(300.0, 300.0).child(
            col().key("rows").selection_group(true)
                .child(crate::text("first para").key("a").font(font).w(200.0).selectable(true))
                .child(crate::text("second para").key("b").font(font).w(200.0).selectable(true)),
        );
        if s.open {
            root = root.child(col().key("surface").absolute(100.0, 150.0).modal(true, |s: &mut Doc| s.open = false)
                .child(col().key("menu").role("menu").focus_group()
                    .child(el().key("item").label("Item").size(80.0, 20.0).focusable(true))));
        }
        root
    }
    let mut rt = Runtime::new(Doc::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // The group was the last one selected in (Cmd+A's pick), and nothing is selected now.
    rt.update(|_, tx| tx.select_all_text("rows"));
    rt.frame(0.0);
    rt.update(|_, tx| tx.clear_text_selection());
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    rt.key(crate::KeyEvent { key: Key::Command('a'), mods: crate::edit::Mods { cmd: true, ..Default::default() } });
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("first para\nsecond para"), "without a menu, Cmd+A selects the group");
    rt.update(|_, tx| tx.clear_text_selection());
    rt.frame(0.0);
    rt.update(|s, tx| { s.open = true; tx.focus("item", true); });
    rt.frame(0.0);
    rt.key(crate::KeyEvent { key: Key::Command('a'), mods: crate::edit::Mods { cmd: true, ..Default::default() } });
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None, "Cmd+A in the menu selects nothing behind it");
}

#[test]
fn modal_returning_focus_to_nothing_stays_unfocused_across_later_commits() {
    #[derive(Default)]
    struct Sheet { open: bool, clicks: usize, field: crate::TextEdit }
    fn view(s: &Sheet, _: &mut Cx<Sheet>) -> El {
        col().size(300.0, 200.0)
            .child(button("behind").on_press(|s: &mut Sheet| s.clicks += 1))
            .children(s.open.then(|| {
                col().key("sheet").absolute(80.0, 0.0).size(180.0, 100.0)
                    .modal(true, |s: &mut Sheet| s.open = false)
                    .child(crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                        .key("entry").size(160.0, 28.0).on_edit(|s: &mut Sheet| &mut s.field))
            }))
    }
    for via_escape in [true, false] {
        let mut rt = Runtime::new(Sheet::default(), view, (300.0, 200.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        rt.frame(0.0);
        rt.update(|s, tx| { s.open = true; tx.focus_when_shown("entry", true); });
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert_eq!(focused(&rt), "entry");
        if via_escape {
            rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        } else {
            rt.update(|s, _| s.open = false);
        }
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.open);
        for _ in 0..60 {
            rt.update(|_, _| {});
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.has_focus(), "closing modal (via_escape: {via_escape}) must not hand focus to a behind control");
        press(&mut rt, Key::Text(" ".into()));
        assert_eq!(rt.state.clicks, 0, "Space after modal returns focus to nothing must not press behind control");
        press(&mut rt, Key::Tab);
        assert_eq!(focused(&rt), "behind", "Tab still reaches controls after modal closes");
    }
}

#[test]
fn modal_returning_focus_to_gone_opener_stays_unfocused_across_later_commits() {
    #[derive(Clone, Copy, Debug)]
    enum Gone { Disabled, Removed }
    struct Sheet { open: bool, gone: bool, mode: Gone, field: crate::TextEdit }
    fn view(s: &Sheet, _: &mut Cx<Sheet>) -> El {
        let mut root = col().size(300.0, 200.0).child(button("behind"));
        if !(s.gone && matches!(s.mode, Gone::Removed)) {
            root = root.child(button("opener").disabled(s.gone && matches!(s.mode, Gone::Disabled))
                .on_press(|s: &mut Sheet, tx: &mut Tx| { s.open = true; tx.focus_when_shown("entry", true); }));
        }
        root.children(s.open.then(|| {
            col().key("sheet").absolute(80.0, 0.0).size(180.0, 100.0)
                .modal(true, |s: &mut Sheet| { s.gone = true; s.open = false; })
                .child(crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                    .key("entry").size(160.0, 28.0).on_edit(|s: &mut Sheet| &mut s.field))
        }))
    }
    for mode in [Gone::Disabled, Gone::Removed] {
        let mut rt = Runtime::new(Sheet { open: false, gone: false, mode, field: crate::TextEdit::new("") },
            view, (300.0, 200.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        rt.frame(0.0);
        press(&mut rt, Key::Tab);
        press(&mut rt, Key::Tab);
        assert_eq!(focused(&rt), "opener");
        press(&mut rt, Key::Text(" ".into()));
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert_eq!(focused(&rt), "entry");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.open);
        for _ in 0..60 {
            rt.update(|_, _| {});
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.has_focus(), "closing modal with {mode:?} opener must not rescue focus onto behind control");
    }
}
