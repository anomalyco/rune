use rune::{
    Align, Color, Cx, Direction, El, Env, HasPopup, Key, KeyEvent, Mods, Orientation, Runtime, Side, col, el, row,
    text,
};

use super::*;
use crate::{Acts, ButtonSkin, ButtonVariant, Grip, Kit, Placement, State, over, popover, press_over, root};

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

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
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

    // Default FloatingPlacement matches popover::anchor_rect.
    let trigger = [20.0, 250.0, 60.0, 270.0];
    let res = FloatingPlacement::new(Placement::BottomStart).gap(4.0).compute(trigger, (100.0, 80.0), win);
    assert_eq!(res.rect, popover::anchor_rect(trigger, (100.0, 80.0), Placement::BottomStart, 4.0, win));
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
    assert_eq!(trig["controls"], serde_json::json!(["faq-content"]));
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
    assert_eq!(find_a11y(&tree, "settings-tab-0").unwrap()["controls"], serde_json::json!(["settings-panel-0"]));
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
    assert_eq!(trig_open["controls"], serde_json::json!(["custom-content"]));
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
fn public_reusable_utilities_work_together_for_custom_controls() {
    let k = Kit::neutral(true);
    let skin = ButtonSkin::for_variant(&k, ButtonVariant::Contrast);
    let mut acts = Acts::new();
    assert!(acts.is_empty());
    acts.press(|_: &mut ()| {});
    assert!(!acts.is_empty());

    let custom = skin.paint(&k, el().size(80.0, 28.0), State::Rest, true);
    let custom = k.disabled_dim(k.focus_ring_state(custom, 2.0, 2.0, false), false);
    let _ = acts.apply(custom, true);

    let blended = over(k.c.hover, k.c.bg_base);
    assert!(blended.a >= k.c.bg_base.a);
    let p_over = press_over(k.c.hover, k.c.pressed);
    assert!((0.0..=1.0).contains(&p_over.a));

    let mut grip = Grip::default();
    assert_eq!(grip.press(42usize, Some([0.0, 0.0])), None);
    assert!(grip.is_held());
    assert_eq!(grip.release(), Some(42));
}
