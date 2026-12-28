use rune::{
    Align, Color, Cx, Direction, El, Env, HasPopup, Key, KeyEvent, Mods, Orientation, Runtime, Side, col, el, row,
    text,
};

use super::*;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn text_key(s: &str) -> KeyEvent {
    KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, k: Key) {
    rt.key(key(k));
    rt.frame(1.0 / 60.0);
}

fn press_text<S: 'static>(rt: &mut Runtime<S>, s: &str) {
    rt.key(text_key(s));
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn roving_focus_arrows_home_end_page_wrap_clamp_and_disabled_skip() {
    let labels = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"];
    let disabled = [false, true, false, true, false];
    let mut nav = ListNav::vertical().wrap(true).page_size(2);

    // From None, Down lands on first enabled (0), then skips disabled (1) -> 2, skips 3 -> 4, wraps -> 0.
    assert_eq!(nav.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(0));
    assert_eq!(nav.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(2));
    assert_eq!(nav.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(4));
    assert_eq!(nav.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(0));
    assert_eq!(nav.handle_key(&key(Key::Up), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(4));

    // Home / End skip disabled endpoints too.
    let end_disabled = [true, false, true, false, true];
    let mut clamped = RovingFocus::vertical().wrap(false).active(Some(1));
    assert_eq!(clamped.handle_key(&key(Key::Home), Direction::Ltr, 0.0, 5, |i| labels[i], |i| end_disabled[i]), RovingOutcome::Moved(1));
    assert_eq!(clamped.handle_key(&key(Key::End), Direction::Ltr, 0.0, 5, |i| labels[i], |i| end_disabled[i]), RovingOutcome::Moved(3));
    // Clamped at last enabled item (3) does not wrap.
    assert_eq!(clamped.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 5, |i| labels[i], |i| end_disabled[i]), RovingOutcome::Moved(3));

    // PageDown / PageUp jump and skip disabled targets.
    let mut paged = RovingFocus::vertical().page_size(3).active(Some(0));
    assert_eq!(paged.handle_key(&key(Key::PageDown), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(4));
    assert_eq!(paged.handle_key(&key(Key::PageUp), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(0));

    // All disabled returns Ignored safely.
    let mut empty_enabled = RovingFocus::vertical();
    assert_eq!(empty_enabled.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 5, |i| labels[i], |_| true), RovingOutcome::Ignored);
}

#[test]
fn roving_focus_horizontal_rtl_typeahead_and_activation() {
    let labels = ["Apple", "Apricot", "Banana", "Blueberry", "Cherry"];
    let disabled = [false, true, false, false, false];

    // Horizontal axis respects RTL.
    let mut horiz = RovingFocus::horizontal().active(Some(0));
    assert_eq!(horiz.handle_key(&key(Key::Right), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(2));
    assert_eq!(horiz.handle_key(&key(Key::Left), Direction::Rtl, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(3));
    assert_eq!(horiz.handle_key(&key(Key::Right), Direction::Rtl, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(2));
    // Vertical arrows ignored on horizontal axis.
    assert_eq!(horiz.handle_key(&key(Key::Down), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Ignored);

    // Type-ahead skips disabled "Apricot" and cycles enabled "B" items; resets after pause.
    let mut ta = RovingFocus::vertical().space_activates(true);
    assert_eq!(ta.handle_key(&text_key("a"), Direction::Ltr, 0.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(0));
    assert_eq!(ta.handle_key(&text_key("a"), Direction::Ltr, 0.2, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(0));
    assert_eq!(ta.handle_key(&text_key("b"), Direction::Ltr, 2.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(2));
    assert_eq!(ta.handle_key(&text_key("b"), Direction::Ltr, 2.2, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(3));
    assert_eq!(ta.handle_key(&text_key("bl"), Direction::Ltr, 4.0, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Moved(3));
    assert_eq!(ta.handle_key(&key(Key::Enter), Direction::Ltr, 4.1, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Activate(3));
    assert_eq!(ta.handle_key(&text_key(" "), Direction::Ltr, 4.2, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Activate(3));
    assert_eq!(ta.handle_key(&key(Key::Escape), Direction::Ltr, 4.3, 5, |i| labels[i], |i| disabled[i]), RovingOutcome::Escape);
}

#[test]
fn floating_placement_matches_anchor_rect_flips_shifts_and_respects_flags() {
    let win = (400.0, 300.0);

    // Default FloatingPlacement flips above when below overflows the window.
    let trigger = [20.0, 250.0, 60.0, 270.0];
    let res = FloatingPlacement::new(Placement::BottomStart).gap(4.0).compute(trigger, (100.0, 80.0), win);
    assert_eq!(res.rect, [20.0, 166.0, 120.0, 246.0]);
    assert!(res.flipped_side);
    assert_eq!(res.side, Side::Top);
    assert_eq!(res.placement, Placement::TopStart);

    // Disabling flip keeps Bottom side even when near bottom edge.
    let no_flip = FloatingPlacement::new(Placement::BottomStart).gap(4.0).flip(false).compute(trigger, (100.0, 80.0), win);
    assert!(!no_flip.flipped_side);
    assert_eq!(no_flip.side, Side::Bottom);
    assert_eq!(no_flip.rect[1], 274.0);

    // Align-flip near left edge: BottomEnd flips to BottomStart.
    let align_flip = FloatingPlacement::new(Placement::BottomEnd).gap(4.0).compute([10.0, 20.0, 30.0, 40.0], (100.0, 40.0), win);
    assert!(align_flip.flipped_align);
    assert_eq!(align_flip.align, Align::Start);
    assert_eq!(align_flip.placement, Placement::BottomStart);

    // Shift clamps centered surface inside custom margin.
    let shifted = FloatingPlacement::new(Placement::Bottom)
        .gap(4.0)
        .margin(12.0)
        .compute([370.0, 40.0, 395.0, 60.0], (100.0, 40.0), win);
    assert!(shifted.shifted);
    assert_eq!(shifted.rect[2], 388.0);

    // Custom boundary clamping + rounding.
    let bounded = FloatingPlacement::new(Placement::RightStart)
        .gap(4.0)
        .round(true)
        .compute_in([380.4, 100.4, 480.4, 130.4], (200.0, 60.0), [100.0, 0.0, 500.0, 400.0]);
    assert!(bounded.flipped_side);
    assert_eq!(bounded.side, Side::Left);
    assert_eq!(bounded.rect[0].fract(), 0.0);
    assert_eq!(bounded.rect[1].fract(), 0.0);
}

#[test]
fn disclosure_state_machine_and_headless_disclosure_aria_and_keyboard() {
    let mut st = DisclosureState::default();
    assert!(!st.is_open());
    assert_eq!(st.phase(), DisclosurePhase::Closed);
    assert_eq!(st.open().into_iter().collect::<Vec<_>>(), vec![DisclosureEffect::FocusContent]);
    assert!(st.is_open());
    assert_eq!(st.open().into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(st.step(DisclosureEvent::OutsidePress).into_iter().collect::<Vec<_>>(), vec![]);
    assert!(!st.is_open());
    assert_eq!(st.toggle().into_iter().collect::<Vec<_>>(), vec![DisclosureEffect::FocusContent]);
    assert_eq!(st.step(DisclosureEvent::Escape).into_iter().collect::<Vec<_>>(), vec![DisclosureEffect::FocusTrigger]);
    assert!(!st.is_open());

    #[derive(Default)]
    struct App {
        open: bool,
        disabled: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(12.0).child(
            Disclosure::new("faq", s.open)
                .label("Details")
                .disabled(s.disabled)
                .trigger_with(|open| row().size(120.0, 28.0).child(text(if open { "Hide" } else { "Show" })))
                .content_with(|| col().size(120.0, 40.0).child(text("Body copy")))
                .on_toggle(|s: &mut App| s.open = !s.open)
                .build(),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let trig = find_a11y(&tree, "faq-trigger").expect("trigger node");
    assert_eq!(trig["role"], "button");
    assert!(has_state(trig, "collapsed"));
    assert!(find_a11y(&tree, "faq-content").is_none());

    // Focus trigger and toggle with Enter, then Space.
    rt.update(|_, tx| tx.focus("faq-trigger", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.open);

    let tree = rt.accessibility_json();
    let trig = find_a11y(&tree, "faq-trigger").expect("open trigger");
    let content = find_a11y(&tree, "faq-content").expect("open content");
    assert!(has_state(trig, "expanded"));
    assert_eq!(trig["controls"], rune::rune_json::json!(["faq-content"]));
    assert_eq!(content["role"], "region");

    press_text(&mut rt, " ");
    assert!(!rt.state.open);

    // Disabled suppresses toggle.
    rt.update(|s, _| s.disabled = true);
    settle(&mut rt);
    let r = find_el(&rt, "faq-trigger").rect;
    rt.pointer_down(r[0] + 5.0, r[1] + 5.0);
    rt.pointer_up(r[0] + 5.0, r[1] + 5.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);
}

#[test]
fn headless_button_toggle_switch_and_checkbox_aria_and_keyboard() {
    #[derive(Default)]
    struct App {
        clicks: usize,
        pressed: bool,
        switched: bool,
        checked: bool,
        indeterminate: bool,
        disabled_clicks: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .padding(10.0)
            .gap(6.0)
            .child(
                Button::new(el().key("h-btn").size(80.0, 24.0).child(text("Run")))
                    .label("Run action")
                    .has_popup(HasPopup::Menu)
                    .expanded(false)
                    .on_press(|s: &mut App| s.clicks += 1)
                    .build(),
            )
            .child(
                Button::new(el().key("h-aria-dis").size(80.0, 24.0).child(text("Pending")))
                    .label("Pending")
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.disabled_clicks += 1)
                    .build(),
            )
            .child(
                Toggle::new(s.pressed, el().key("h-toggle").size(80.0, 24.0).child(text("Bold")))
                    .label("Bold")
                    .on_toggle(|s: &mut App| s.pressed = !s.pressed)
                    .build(),
            )
            .child(
                Switch::new(s.switched, el().key("h-switch").size(80.0, 24.0).child(text("Auto")))
                    .label("Auto save")
                    .on_toggle(|s: &mut App| s.switched = !s.switched)
                    .build(),
            )
            .child(
                Checkbox::new(s.checked, el().key("h-check").size(80.0, 24.0).child(text("All")))
                    .label("Select all")
                    .indeterminate(s.indeterminate)
                    .on_toggle(|s: &mut App| {
                        s.indeterminate = false;
                        s.checked = !s.checked;
                    })
                    .build(),
            )
    }

    let mut rt = Runtime::new(App { indeterminate: true, ..Default::default() }, view, (240.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let btn = find_a11y(&tree, "h-btn").unwrap();
    assert_eq!(btn["role"], "button");
    assert_eq!(btn["hasPopup"], "menu");
    assert!(has_state(btn, "collapsed"));

    let tog = find_a11y(&tree, "h-toggle").unwrap();
    assert_eq!(tog["role"], "button");
    assert!(has_state(tog, "unchecked"));

    let sw = find_a11y(&tree, "h-switch").unwrap();
    assert_eq!(sw["role"], "switch");
    assert!(has_state(sw, "unchecked"));

    let cb = find_a11y(&tree, "h-check").unwrap();
    assert_eq!(cb["role"], "check-box");
    assert!(has_state(cb, "mixed"));

    let aria_dis = find_a11y(&tree, "h-aria-dis").unwrap();
    assert!(has_state(aria_dis, "disabled"));

    // Keyboard activation on Button (Enter), Toggle (Space), Switch (Enter), Checkbox (Space).
    rt.update(|_, tx| tx.focus("h-btn", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.clicks, 1);

    rt.update(|_, tx| tx.focus("h-toggle", true));
    rt.frame(0.0);
    press_text(&mut rt, " ");
    assert!(rt.state.pressed);

    rt.update(|_, tx| tx.focus("h-switch", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.switched);

    rt.update(|_, tx| tx.focus("h-check", true));
    rt.frame(0.0);
    press_text(&mut rt, " ");
    assert!(rt.state.checked && !rt.state.indeterminate);

    // aria_disabled stays focusable but ignores Space/Enter.
    rt.update(|_, tx| tx.focus("h-aria-dis", true));
    rt.frame(0.0);
    press_text(&mut rt, " ");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.disabled_clicks, 0);

    let tree2 = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree2, "h-toggle").unwrap(), "checked"));
    assert!(has_state(find_a11y(&tree2, "h-switch").unwrap(), "checked"));
    assert!(has_state(find_a11y(&tree2, "h-check").unwrap(), "checked"));
}

#[test]
fn headless_listbox_keyboard_roving_disabled_skip_typeahead_and_aria() {
    #[derive(Default)]
    struct App {
        active: Option<usize>,
        chosen: Option<String>,
        escaped: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(12.0).child(
            Listbox::new("fruits")
                .label("Fruits")
                .active(s.active)
                .multiselectable(true)
                .item(ListboxItem::new("apple", "Apple").selected(s.chosen.as_deref() == Some("apple")))
                .item(ListboxItem::new("apricot", "Apricot").disabled(true))
                .item(ListboxItem::new("banana", "Banana").selected(s.chosen.as_deref() == Some("banana")))
                .item(ListboxItem::new("cherry", "Cherry").selected(s.chosen.as_deref() == Some("cherry")))
                .render_item(|st| {
                    row()
                        .size(140.0, 24.0)
                        .fill(if st.active { Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 } } else { Color::TRANSPARENT })
                        .child(text(st.label))
                })
                .on_active(|s: &mut App, idx| s.active = Some(idx))
                .on_choose(|s: &mut App, idx, id| {
                    s.active = Some(idx);
                    s.chosen = Some(id.to_owned());
                })
                .on_escape(|s: &mut App, _| s.escaped = true)
                .build(),
        )
    }

    let mut rt = Runtime::new(App { active: Some(0), ..Default::default() }, view, (240.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let list = find_a11y(&tree, "fruits").unwrap();
    assert_eq!(list["role"], "list-box");
    assert_eq!(list["orientation"], "vertical");
    assert!(has_state(list, "multiselectable"));
    assert_eq!(list["activeDescendant"], "fruits-item-apple");
    assert_eq!(find_a11y(&tree, "fruits-item-apple").unwrap()["role"], "list-box-option");
    assert!(has_state(find_a11y(&tree, "fruits-item-apricot").unwrap(), "disabled"));

    rt.update(|_, tx| tx.focus("fruits-item-apple", true));
    rt.frame(0.0);

    // ArrowDown from 0 skips disabled 1 -> 2 ("Banana").
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.active, Some(2));

    // Type "c" jumps to 3 ("Cherry"), Enter chooses it.
    press_text(&mut rt, "c");
    assert_eq!(rt.state.active, Some(3));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.chosen.as_deref(), Some("cherry"));

    // Home jumps to 0, Escape fires callback.
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.active, Some(0));
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.escaped);
}

#[test]
fn headless_tabs_automatic_and_manual_activation_with_disabled_skip() {
    struct App {
        selected: usize,
        activation: TabActivation,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(12.0).child(
            Tabs::new("settings")
                .label("Settings sections")
                .activation(s.activation)
                .selected(s.selected)
                .tab(TabItem::new("general", "General").panel(col().size(200.0, 40.0).child(text("General panel"))))
                .tab(TabItem::new("billing", "Billing").disabled(true).panel(col().child(text("Billing panel"))))
                .tab(TabItem::new("security", "Security").panel(col().size(200.0, 40.0).child(text("Security panel"))))
                .render_tab(|st| row().size(70.0, 24.0).child(text(st.label)))
                .on_select(|s: &mut App, idx, _| s.selected = idx)
                .build(),
        )
    }

    // Automatic mode: Right skips disabled tab 1 and selects tab 2 immediately.
    let mut auto_rt = Runtime::new(
        App { selected: 0, activation: TabActivation::Automatic },
        view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut auto_rt);
    let tree = auto_rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "settings-tablist").unwrap()["role"], "tab-list");
    assert_eq!(find_a11y(&tree, "settings-tab-0").unwrap()["role"], "tab");
    assert!(has_state(find_a11y(&tree, "settings-tab-0").unwrap(), "selected"));
    assert_eq!(find_a11y(&tree, "settings-tab-0").unwrap()["controls"], rune::rune_json::json!(["settings-panel-0"]));
    assert_eq!(find_a11y(&tree, "settings-panel-0").unwrap()["role"], "tab-panel");

    auto_rt.update(|_, tx| tx.focus("settings-tab-0", true));
    auto_rt.frame(0.0);
    press_key(&mut auto_rt, Key::Right);
    assert_eq!(auto_rt.state.selected, 2);
    let tree2 = auto_rt.accessibility_json();
    assert!(find_a11y(&tree2, "settings-panel-2").is_some());

    // Manual mode: Right moves focus to tab 2 without changing selection until Enter.
    let mut manual_rt = Runtime::new(
        App { selected: 0, activation: TabActivation::Manual },
        view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut manual_rt);
    manual_rt.update(|_, tx| tx.focus("settings-tab-0", true));
    manual_rt.frame(0.0);
    press_key(&mut manual_rt, Key::Right);
    assert_eq!(manual_rt.state.selected, 0, "manual mode moves focus without selecting");
    press_key(&mut manual_rt, Key::Enter);
    assert_eq!(manual_rt.state.selected, 2, "Enter selects focused tab in manual mode");
}

#[test]
fn headless_popover_mounts_anchored_surface_and_dismisses_on_escape_and_outside_press() {
    struct App {
        open: bool,
        modal: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let trigger_btn = Button::new(el().key("pop-btn").size(80.0, 28.0).child(text("Open")))
            .label("Open popover")
            .on_press(|s: &mut App| s.open = !s.open)
            .build();
        let trigger = Popover::new("custom")
            .trigger(trigger_btn)
            .open(s.open)
            .modal(s.modal)
            .placement(Placement::BottomStart)
            .gap(6.0)
            .label("Custom panel")
            .content_with(|| col().size(120.0, 60.0).child(text("Custom surface")))
            .on_close(|s: &mut App| s.open = false)
            .build(&mut layer);
        root(col().padding(24.0).child(trigger), layer)
    }

    let mut rt = Runtime::new(App { open: false, modal: true }, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(has_state(find_a11y(&rt.accessibility_json(), "pop-btn").unwrap(), "collapsed"));

    // Open modal popover via trigger click.
    let r = find_el(&rt, "pop-btn").rect;
    rt.pointer_down(r[0] + 10.0, r[1] + 10.0);
    rt.pointer_up(r[0] + 10.0, r[1] + 10.0);
    settle(&mut rt);
    assert!(rt.state.open);

    let tree = rt.accessibility_json();
    let content_node = find_a11y(&tree, "custom-content").expect("popover content mounted");
    assert_eq!(content_node["role"], "dialog");
    assert!(has_state(content_node, "modal"));

    let trigger_rect = find_el(&rt, "custom-trigger").target;
    let panel_rect = find_el(&rt, "custom-content").target;
    assert!(panel_rect[1] >= trigger_rect[1] + trigger_rect[3] + 5.5, "anchored below trigger: {panel_rect:?} vs {trigger_rect:?}");

    // Escape dismisses modal popover.
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);

    // Non-modal popover keeps trigger visible in a11y with expanded + controls, and still dismisses
    // on Escape and outside press.
    rt.update(|s, _| {
        s.modal = false;
        s.open = true;
    });
    settle(&mut rt);
    let non_modal_tree = rt.accessibility_json();
    let trig_open = find_a11y(&non_modal_tree, "pop-btn").expect("non-modal trigger visible");
    assert!(has_state(trig_open, "expanded"));
    assert_eq!(trig_open["controls"], rune::rune_json::json!(["custom-content"]));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);

    // Reopen and dismiss via outside press on the scrim.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    rt.pointer_down(360.0, 260.0);
    rt.pointer_up(360.0, 260.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);
}

#[test]
fn headless_menu_anchored_and_vertical_tabs_parts() {
    #[derive(Default)]
    struct App {
        open: bool,
        chosen: Option<String>,
        tab: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let trigger = Button::new(el().key("menu-btn").size(80.0, 24.0).child(text("Actions")))
            .label("Actions")
            .on_press(|s: &mut App| s.open = !s.open)
            .build();
        let anchored_menu = Menu::new("act")
            .label("Row actions")
            .trigger(trigger)
            .open(s.open)
            .item(MenuItem::new("edit", "Edit"))
            .item(MenuItem::new("delete", "Delete").disabled(true))
            .item(MenuItem::new("share", "Share"))
            .render_item(|st| row().size(120.0, 24.0).child(text(st.label)))
            .on_choose(|s: &mut App, _, id| {
                s.chosen = Some(id.to_owned());
                s.open = false;
            })
            .on_close(|s: &mut App| s.open = false)
            .build_anchored(&mut layer);

        let (tablist, panel) = Tabs::new("vtabs")
            .orientation(Orientation::Vertical)
            .selected(s.tab)
            .tab(TabItem::new("a", "One").panel(el().size(100.0, 30.0).child(text("P1"))))
            .tab(TabItem::new("b", "Two").panel(el().size(100.0, 30.0).child(text("P2"))))
            .render_tab(|st| row().size(60.0, 24.0).child(text(st.label)))
            .on_select(|s: &mut App, idx, _| s.tab = idx)
            .build_parts();

        let mut body = col().padding(16.0).gap(8.0).child(anchored_menu).child(tablist);
        if let Some(p) = panel {
            body = body.child(p);
        }
        root(body, layer)
    }

    let mut rt = Runtime::new(App { open: true, ..Default::default() }, view, (320.0, 260.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "act-content").unwrap()["role"], "menu");
    assert_eq!(find_a11y(&tree, "act-content-item-edit").unwrap()["role"], "menu-item");

    // Focus first item, Down skips disabled "delete" -> "share", Enter chooses & closes.
    rt.update(|_, tx| tx.focus("act-content-item-edit", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.chosen.as_deref(), Some("share"));
    assert!(!rt.state.open);

    // Once modal menu closes, vertical tabs are active in the a11y tree and respond to Down arrow.
    settle(&mut rt);
    assert_eq!(find_a11y(&rt.accessibility_json(), "vtabs-tablist").unwrap()["orientation"], "vertical");
    rt.update(|_, tx| tx.focus("vtabs-tab-0", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.tab, 1);
}

#[test]
fn headless_non_visual_helpers_work_without_kit() {
    let mut acts = Acts::new();
    assert!(acts.is_empty());
    acts.press(|_: &mut ()| {});
    assert!(!acts.is_empty());
    let _ = acts.apply(el().size(80.0, 28.0), true);

    let mut grip = Grip::default();
    assert_eq!(grip.press(42usize, Some([0.0, 0.0])), None);
    assert!(grip.is_held());
    assert_eq!(grip.release(), Some(42));

    assert_eq!(nonblank("  "), None);
    assert_eq!(nonblank("Save"), Some("Save".to_owned()));
    assert_eq!(trigger_key("menu"), "menu-trigger");
    assert_eq!(scrim_key("menu"), "menu-scrim");
    assert_eq!(content_key("menu"), "menu-content");
    assert!(!format_shortcut("CmdOrCtrl+S").is_empty());
}

#[test]
fn headless_listbox_id_keys_active_id_and_callbacks_survive_filter_and_reorder() {
    struct App {
        items: Vec<(&'static str, &'static str, bool)>,
        active_id: Option<String>,
        active_indices: Vec<usize>,
        active_ids: Vec<String>,
        hover_events: Vec<(String, bool)>,
        use_active_id: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut lb = Listbox::new("files")
            .label("Files")
            .items(s.items.iter().map(|&(id, label, disabled)| ListboxItem::new(id, label).disabled(disabled)))
            .render_item(|st| {
                let id = st.id.to_owned();
                row()
                    .size(160.0, 24.0)
                    .motion(rune::Spring::new(0.4, 0.0))
                    .fill(if st.active { Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 } } else { Color::TRANSPARENT })
                    .on_hover_change(move |s: &mut App, entered, _| s.hover_events.push((id.clone(), entered)))
                    .child(text(st.label))
            })
            .on_active(|s: &mut App, idx| s.active_indices.push(idx))
            .on_active_id(|s: &mut App, id| {
                s.active_ids.push(id.to_owned());
                if s.use_active_id {
                    s.active_id = Some(id.to_owned());
                }
            });
        if s.use_active_id {
            lb = lb.active_id(s.active_id.as_deref());
        }
        col().padding(12.0).child(lb.build())
    }

    let mut rt = Runtime::new(
        App {
            items: vec![
                ("alpha", "Alpha", false),
                ("locked", "Locked", true),
                ("beta", "Beta", false),
                ("gamma", "Gamma", false),
            ],
            active_id: Some("beta".into()),
            active_indices: Vec::new(),
            active_ids: Vec::new(),
            hover_events: Vec::new(),
            use_active_id: true,
        },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Keys and activeDescendant use item ids, not indices.
    let tree = rt.accessibility_json();
    let list = find_a11y(&tree, "files").unwrap();
    assert_eq!(list["activeDescendant"], "files-item-beta");
    assert!(find_a11y(&tree, "files-item-alpha").is_some());
    assert!(find_a11y(&tree, "files-item-0").is_none());

    // Hover "alpha" at row 0 and focus "beta" at row 2.
    let alpha_rect = find_el(&rt, "files-item-alpha").rect;
    rt.pointer_move(alpha_rect[0] + 10.0, alpha_rect[1] + 10.0);
    rt.update(|_, tx| tx.focus("files-item-beta", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("files-item-beta"));
    assert_eq!(rt.state.hover_events, vec![("alpha".into(), true)]);

    // Filter out "alpha" and "locked" so "beta" moves from index 2 into index 0 under the
    // stationary pointer: focus stays on "beta", and "alpha" leaves hover cleanly instead of
    // hover state sticking to row index 0 onto "beta".
    rt.state.hover_events.clear();
    rt.update(|s, _| {
        s.items = vec![("beta", "Beta", false), ("gamma", "Gamma", false)];
    });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("files-item-beta"));
    assert_eq!(
        rt.state.hover_events,
        vec![("alpha".into(), false)],
        "filtering out hovered alpha must clear its hover rather than leaving hover stuck on row 0"
    );
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "files").unwrap()["activeDescendant"], "files-item-beta");
    assert!(find_a11y(&tree, "files-item-alpha").is_none());

    // Down from "beta" (now index 0) moves to "gamma" (index 1) and fires both callbacks.
    // Because rows use a 0.4s fill spring, "gamma" is genuinely mid-transition after one frame.
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.active_id.as_deref(), Some("gamma"));
    assert_eq!(rt.state.active_indices, vec![1]);
    assert_eq!(rt.state.active_ids, vec!["gamma"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("files-item-gamma"));
    let mid_gamma_a = find_el(&rt, "files-item-gamma").fill.a;
    assert!(
        mid_gamma_a > 0.01 && mid_gamma_a < 0.99,
        "sanity check: active fill must animate over the spring, got alpha={mid_gamma_a}"
    );
    settle(&mut rt);
    assert!(find_el(&rt, "files-item-gamma").fill.a > 0.99);
    assert!(find_el(&rt, "files-item-beta").fill.a < 0.01);

    // Reorder so "gamma" moves from index 1 to index 0; advance one animation frame (without
    // settling). With id keys, "gamma" stays at full active alpha (no fade-in) and "beta" stays
    // transparent (no fade-out from gamma's fill).
    rt.update(|s, _| {
        s.items = vec![("gamma", "Gamma", false), ("beta", "Beta", false)];
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("files-item-gamma"));
    assert_eq!(find_a11y(&rt.accessibility_json(), "files").unwrap()["activeDescendant"], "files-item-gamma");
    assert!(
        find_el(&rt, "files-item-beta").fill.a < 0.01,
        "inactive item should keep its transparent fill across reorder, got alpha={}",
        find_el(&rt, "files-item-beta").fill.a
    );
    assert!(
        find_el(&rt, "files-item-gamma").fill.a > 0.99,
        "active item should keep its active fill across reorder, got alpha={}",
        find_el(&rt, "files-item-gamma").fill.a
    );
    settle(&mut rt);

    // Missing or disabled active_id falls back to the first enabled item.
    rt.update(|s, _| {
        s.items = vec![("locked", "Locked", true), ("beta", "Beta", false), ("gamma", "Gamma", false)];
        s.active_id = Some("missing".into());
    });
    settle(&mut rt);
    assert_eq!(find_a11y(&rt.accessibility_json(), "files").unwrap()["activeDescendant"], "files-item-beta");

    rt.update(|s, _| s.active_id = Some("locked".into()));
    settle(&mut rt);
    assert_eq!(find_a11y(&rt.accessibility_json(), "files").unwrap()["activeDescendant"], "files-item-beta");

    // Uncontrolled mode resolves the currently focused item by id after reordering.
    rt.update(|s, tx| {
        s.use_active_id = false;
        s.active_ids.clear();
        s.items = vec![("beta", "Beta", false), ("gamma", "Gamma", false)];
        tx.focus("files-item-beta", true);
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.active_ids, vec!["gamma"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("files-item-gamma"));
}

#[test]
fn headless_menu_id_keys_and_active_id_inline_and_anchored() {
    #[derive(Default)]
    struct App {
        inline_active: Option<String>,
        anchored_active: Option<String>,
        inline_tx_indices: Vec<usize>,
        anchored_tx_ids: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let inline = Menu::new("inline")
            .label("Inline menu")
            .active_id(s.inline_active.as_deref())
            .item(MenuItem::new("cut", "Cut"))
            .item(MenuItem::new("copy", "Copy"))
            .item(MenuItem::new("paste", "Paste"))
            .render_item(|st| row().size(120.0, 24.0).child(text(st.label)))
            .on_active_tx(|s: &mut App, idx, _| s.inline_tx_indices.push(idx))
            .on_active_id(|s: &mut App, id| s.inline_active = Some(id.to_owned()))
            .build();

        let trigger = Button::new(el().key("m-trig").size(80.0, 24.0).child(text("More"))).build();
        let anchored = Menu::new("drop")
            .label("Dropdown")
            .trigger(trigger)
            .open(true)
            .active_id(s.anchored_active.as_deref())
            .item(MenuItem::new("rename", "Rename"))
            .item(MenuItem::new("archive", "Archive").disabled(true))
            .item(MenuItem::new("remove", "Remove"))
            .render_item(|st| row().size(120.0, 24.0).child(text(st.label)))
            .on_active_id_tx(|s: &mut App, id, _| {
                s.anchored_active = Some(id.to_owned());
                s.anchored_tx_ids.push(id.to_owned());
            })
            .build_anchored(&mut layer);

        root(col().padding(12.0).gap(8.0).child(inline).child(anchored), layer)
    }

    let mut rt = Runtime::new(
        App {
            inline_active: Some("copy".into()),
            anchored_active: Some("rename".into()),
            ..Default::default()
        },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Anchored modal menu keys options as "{key}-content-item-{id}".
    let tree = rt.accessibility_json();
    let anchored_menu = find_a11y(&tree, "drop-content").unwrap();
    assert_eq!(anchored_menu["activeDescendant"], "drop-content-item-rename");
    assert!(find_a11y(&tree, "drop-content-item-rename").is_some());
    assert!(find_a11y(&tree, "drop-content-item-0").is_none());

    rt.update(|_, tx| tx.focus("drop-content-item-rename", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.anchored_active.as_deref(), Some("remove"));
    assert_eq!(rt.state.anchored_tx_ids, vec!["remove"]);

    // Inline menu keys options as "{key}-menu-item-{id}" and supports active_id + on_active_id.
    fn inline_only(s: &App, _: &mut Cx<App>) -> El {
        col().padding(12.0).child(
            Menu::new("inline")
                .label("Inline menu")
                .active_id(s.inline_active.as_deref())
                .item(MenuItem::new("cut", "Cut"))
                .item(MenuItem::new("copy", "Copy"))
                .item(MenuItem::new("paste", "Paste"))
                .render_item(|st| row().size(120.0, 24.0).child(text(st.label)))
                .on_active_tx(|s: &mut App, idx, _| s.inline_tx_indices.push(idx))
                .on_active_id(|s: &mut App, id| s.inline_active = Some(id.to_owned()))
                .build(),
        )
    }

    let mut rt_inline = Runtime::new(
        App { inline_active: Some("copy".into()), ..Default::default() },
        inline_only,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_inline);
    let tree = rt_inline.accessibility_json();
    assert_eq!(find_a11y(&tree, "inline-menu").unwrap()["activeDescendant"], "inline-menu-item-copy");
    assert!(find_a11y(&tree, "inline-menu-item-0").is_none());

    rt_inline.update(|_, tx| tx.focus("inline-menu-item-copy", true));
    rt_inline.frame(0.0);
    press_key(&mut rt_inline, Key::Down);
    assert_eq!(rt_inline.state.inline_active.as_deref(), Some("paste"));
    assert_eq!(rt_inline.state.inline_tx_indices, vec![2]);
}

#[test]
fn toggle_switch_checkbox_aria_disabled_keeps_focus_and_drops_handlers() {
    #[derive(Default)]
    struct App { hits: usize }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        col().gap(4.0)
            .child(Toggle::new(true, el().key("tog").size(40.0, 20.0)).label("Bold").aria_disabled(true).on_toggle(|s: &mut App| s.hits += 1).build())
            .child(Switch::new(false, el().key("sw").size(40.0, 20.0)).label("Sync").aria_disabled(true).on_toggle(|s: &mut App| s.hits += 1).build())
            .child(Checkbox::new(false, el().key("cb").size(40.0, 20.0)).label("Accept").aria_disabled(true).on_toggle(|s: &mut App| s.hits += 1).build())
            .child(Checkbox::new(false, el().key("cb-hard").size(40.0, 20.0)).label("Hard").disabled(true).aria_disabled(true).on_toggle(|s: &mut App| s.hits += 1).build())
    }
    let mut rt = Runtime::new(App::default(), view, (200.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    for k in ["tog", "sw", "cb", "cb-hard"] {
        assert!(has_state(find_a11y(&tree, k).unwrap(), "disabled"), "{k} exposes disabled");
    }
    for k in ["tog", "sw", "cb"] {
        rt.update(|_, tx| tx.focus(k, true));
        settle(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some(k), "{k} stays focusable");
        press_text(&mut rt, " ");
        press_key(&mut rt, Key::Enter);
    }
    rt.update(|_, tx| tx.focus("cb-hard", true));
    settle(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("cb-hard"), "hard disabled wins over aria_disabled");
    assert_eq!(rt.state.hits, 0, "aria_disabled drops toggle handlers");
}

#[test]
fn roving_type_ahead_usize_max_and_menu_wire_trigger_controls() {
    let labels = ["alpha", "apricot", "beta"];
    let mut rf = RovingFocus::vertical();
    rf.set_active(Some(usize::MAX));
    // `2^(2k) - 1` is divisible by 3, so `usize::MAX % 3 == 0` -> `(0 + 1) % 3 == 1` ("apricot").
    assert_eq!(
        rf.handle_key(&text_key("a"), Direction::Ltr, 0.0, labels.len(), |i| labels[i], |_| false),
        RovingOutcome::Moved(1),
    );
    rf.set_active(Some(usize::MAX));
    assert_eq!(
        rf.handle_key(&text_key("al"), Direction::Ltr, 2.0, labels.len(), |i| labels[i], |_| false),
        RovingOutcome::Moved(0),
    );

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let closed = Menu::new("act").open(false).wire_trigger(el().key("btn-closed").role("button"));
        let open = Menu::new("act").open(true).wire_trigger(el().key("btn-open").role("button"));
        col().child(closed).child(open).child(el().key("act-menu").role("menu"))
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "btn-closed").unwrap().get("controls").is_none());
    assert_eq!(find_a11y(&tree, "btn-open").unwrap()["controls"], rune::rune_json::json!(["act-menu"]));
}

#[test]
fn checkbox_press_on_return_default_opt_in_and_disabled_states() {
    #[derive(Default)]
    struct App { def_cb: bool, ret_cb: bool, off_cb: bool, mixed: bool, blocked: usize, submits: usize }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().gap(4.0)
            .child(Checkbox::new(s.def_cb, el().key("cb-def").size(40.0, 20.0)).label("Default").on_toggle(|s: &mut App| s.def_cb = !s.def_cb).build())
            .child(Checkbox::new(s.ret_cb, el().key("cb-ret").size(40.0, 20.0)).label("Return").indeterminate(s.mixed).press_on_return(true).on_toggle(|s: &mut App| { s.mixed = false; s.ret_cb = !s.ret_cb; }).build())
            .child(Checkbox::new(s.off_cb, el().key("cb-off").size(40.0, 20.0)).label("Off").press_on_return(true).press_on_return(false).on_toggle(|s: &mut App| s.off_cb = !s.off_cb).build())
            .child(Checkbox::new(false, el().key("cb-dis").size(40.0, 20.0)).label("Dis").disabled(true).press_on_return(true).on_toggle(|s: &mut App| s.blocked += 1).build())
            .child(Checkbox::new(false, el().key("cb-aria").size(40.0, 20.0)).label("AriaDis").aria_disabled(true).press_on_return(true).on_toggle(|s: &mut App| s.blocked += 1).build())
            .child(el().key("submit").size(40.0, 20.0).default_button().on_press(|s: &mut App| s.submits += 1))
    }

    let mut rt = Runtime::new(App { mixed: true, ..Default::default() }, view, (200.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Default Checkbox ignores Enter (routes to default_button) and toggles on Space.
    rt.update(|_, tx| tx.focus("cb-def", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.def_cb && rt.state.submits == 1, "default checkbox must keep Space-only Enter fallthrough");
    press_text(&mut rt, " ");
    assert!(rt.state.def_cb);

    // press_on_return(true) activates on Enter (preempting default_button) and Space.
    rt.update(|_, tx| tx.focus("cb-ret", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.ret_cb && !rt.state.mixed && rt.state.submits == 1, "press_on_return(true) toggles on Enter");
    press_text(&mut rt, " ");
    assert!(!rt.state.ret_cb);

    // press_on_return(false) overrides an earlier true back to Space-only.
    rt.update(|_, tx| tx.focus("cb-off", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.off_cb && rt.state.submits == 2, "press_on_return(false) restores Enter fallthrough");
    press_text(&mut rt, " ");
    assert!(rt.state.off_cb);

    // Hard disabled ignores focus and activation even with press_on_return(true).
    rt.update(|_, tx| tx.focus("cb-dis", true));
    settle(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("cb-dis"));

    // aria_disabled with press_on_return(true) stays focusable, drops handlers, and swallows Enter/Space.
    rt.update(|_, tx| tx.focus("cb-aria", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("cb-aria"));
    press_key(&mut rt, Key::Enter);
    press_text(&mut rt, " ");
    assert_eq!(rt.state.blocked, 0);
    assert_eq!(rt.state.submits, 2, "aria_disabled with press_on_return(true) swallows Enter");
}
