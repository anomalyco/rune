use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};
use rune::rune_json::Value;

use super::*;
use crate::root;

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)
}

fn has_el<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(rune::a11y::Live::Polite))
                .then(|| n.label().map(|s| s.trim_end_matches('\u{200B}').to_owned()))
                .flatten()
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChipMode {
    Default,
    InnerSlot,
    FullWith,
}

struct ChipApp {
    combo: ComboboxState,
    options: Vec<ComboboxOption>,
    selected: Vec<String>,
    labels: ComboboxLabels,
    backspace_focuses_chip: bool,
    rtl: bool,
    web_focus: bool,
    custom_trigger: bool,
    disabled: bool,
    invalid: bool,
    read_only: bool,
    split: bool,
    mode: ChipMode,
    removed: Vec<String>,
}

impl Default for ChipApp {
    fn default() -> Self {
        Self {
            combo: ComboboxState::default(),
            options: vec![
                ComboboxOption::new("alpha", "Alpha"),
                ComboboxOption::new("beta", "Beta"),
                ComboboxOption::new("gamma", "Gamma"),
            ],
            selected: vec!["alpha".into(), "beta".into(), "gamma".into()],
            labels: ComboboxLabels::default(),
            backspace_focuses_chip: false,
            rtl: false,
            web_focus: false,
            custom_trigger: false,
            disabled: false,
            invalid: false,
            read_only: false,
            split: false,
            mode: ChipMode::Default,
            removed: Vec::new(),
        }
    }
}

fn chip_view(s: &ChipApp, cx: &mut Cx<ChipApp>) -> El {
    if s.web_focus {
        cx.web_focus();
    }
    let mut layer = Vec::new();
    let mut cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut ChipApp| &mut s.combo)
        .label("Tags")
        .placeholder("Select tags")
        .multiple(true)
        .disabled(s.disabled)
        .invalid(s.invalid)
        .read_only(s.read_only)
        .selected(&s.selected)
        .labels(s.labels.clone())
        .backspace_focuses_chip(s.backspace_focuses_chip)
        .render_option(|st| row().size(160.0, 24.0).child(text(&st.option.label).a11y_hidden()))
        .on_remove(|s: &mut ChipApp, id, _| {
            s.selected.retain(|x| x != id);
            s.removed.push(id.to_owned());
        });
    if s.custom_trigger {
        cb = cb.trigger(row().key("custom-trigger").size(160.0, 28.0).child(text("Custom")));
    }
    match s.mode {
        ChipMode::Default => {}
        ChipMode::InnerSlot => {
            cb = cb.render_chip(|st| {
                row()
                    .key(format!("inner-{}", st.id))
                    .size(64.0, 28.0)
                    .child(text(format!("{}:{}", st.index, st.label)))
            });
        }
        ChipMode::FullWith => {
            cb = cb.render_chip_with(|st, remove| {
                let badge = if st.focused { "focused" } else { "idle" };
                let lbl = remove.label().to_owned();
                row()
                    .size(96.0, 24.0)
                    .child(text(format!("{}:{badge}:{lbl}", st.label)).a11y_hidden())
                    .child(remove.bind(el().size(18.0, 18.0).child(text("x").a11y_hidden())))
            });
        }
    }
    let trigger = if s.split {
        let t = cb.build_trigger();
        Combobox::new("tags", &s.combo, &s.options, |s: &mut ChipApp| &mut s.combo)
            .label("Tags")
            .multiple(true)
            .disabled(s.disabled)
            .invalid(s.invalid)
            .read_only(s.read_only)
            .selected(&s.selected)
            .build_overlay(&mut layer);
        t
    } else {
        cb.build(&mut layer)
    };
    let body = col()
        .w_full()
        .h_full()
        .child(el().key("before").size(60.0, 24.0).focusable(true).tab_always(true))
        .child(trigger)
        .child(el().key("after").size(60.0, 24.0).focusable(true).tab_always(true));
    let tree = root(body, layer);
    if s.rtl { tree.dir(Direction::Rtl) } else { tree }
}

#[test]
fn combobox_labels_format_defaults_prefixes_patterns_and_suppression() {
    let default = ComboboxLabels::default();
    assert_eq!(default.remove_label("Alpha"), "Remove Alpha");
    assert_eq!(default.removed_announcement("Alpha").as_deref(), Some("Removed Alpha"));

    let fr = ComboboxLabels::new().remove("Supprimer").removed("Supprimé");
    assert_eq!(fr.remove_label("Alpha"), "Supprimer Alpha");
    assert_eq!(fr.removed_announcement("Alpha").as_deref(), Some("Supprimé Alpha"));

    let de = ComboboxLabels::new()
        .remove_pattern("{label} entfernen")
        .removed_pattern("{label} entfernt");
    assert_eq!(de.remove_label("Alpha"), "Alpha entfernen");
    assert_eq!(de.removed_announcement("Alpha").as_deref(), Some("Alpha entfernt"));

    let quiet = de.clone().no_announcements();
    assert_eq!(quiet.remove_label("Alpha"), "Alpha entfernen");
    assert_eq!(quiet.removed_announcement("Alpha"), None);
    assert_eq!(quiet.removed("Deleted").removed_announcement("Alpha").as_deref(), Some("Deleted Alpha"));
}

#[test]
fn multi_select_chips_are_single_tab_stop_across_default_tab_controls_and_web_focus() {
    for empty in [false, true] {
        for (tab_controls, web_focus) in [(false, false), (true, false), (true, true)] {
            let mut app = ChipApp { web_focus, ..ChipApp::default() };
            if empty {
                app.selected.clear();
            }
            let mut rt = Runtime::new(app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
            rt.set_tab_visits_controls(tab_controls);
            rt.frame(0.0);

            // Starting from "before": Tab -> trigger -> after; Shift+Tab -> trigger -> before.
            press(&mut rt, Key::Tab, Mods::default());
            assert_eq!(focused_key(&rt).as_deref(), Some("before"));
            press(&mut rt, Key::Tab, Mods::default());
            assert_eq!(
                focused_key(&rt).as_deref(),
                Some("tags-value-trigger"),
                "empty={empty} tab_controls={tab_controls} web_focus={web_focus}: first Tab enters combobox trigger"
            );
            press(&mut rt, Key::Tab, Mods::default());
            assert_eq!(
                focused_key(&rt).as_deref(),
                Some("after"),
                "empty={empty} tab_controls={tab_controls} web_focus={web_focus}: second Tab must skip all N chips and remove buttons"
            );
            press(&mut rt, Key::Tab, Mods { shift: true, ..Mods::default() });
            assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
            press(&mut rt, Key::Tab, Mods { shift: true, ..Mods::default() });
            assert_eq!(focused_key(&rt).as_deref(), Some("before"));
        }
    }
}

#[test]
fn roving_chip_walk_works_in_ltr_and_rtl_open_and_closed_and_pointer_click_bubbles() {
    for rtl in [false, true] {
        let (back, fwd) = if rtl { (Key::Right, Key::Left) } else { (Key::Left, Key::Right) };
        let app = ChipApp { rtl, ..ChipApp::default() };
        let mut rt = Runtime::new(app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let chip_r = find_el(&rt, "tags-chip-alpha").rect;
        let click_x = if rtl { chip_r[0] + chip_r[2] - 4.0 } else { chip_r[0] + 4.0 };
        rt.pointer_down(click_x, chip_r[1] + chip_r[3] * 0.5);
        rt.pointer_up(click_x, chip_r[1] + chip_r[3] * 0.5);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(0.0);
        assert!(rt.state.combo.is_open());
        assert!(rt.state.combo.search().focused);

        if !rtl {
            // Typing keeps back-arrow inside search until caret reaches 0.
            press(&mut rt, Key::Text("a".into()), Mods::default());
            press(&mut rt, back.clone(), Mods::default());
            assert_eq!(rt.state.combo.focused_chip(), None, "caret moves 1 -> 0 first");
            assert!(rt.state.combo.search().focused);
        }

        // At caret 0, back-arrow enters trailing chip "gamma" and blurs search in the same turn.
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(rt.state.combo.focused_chip(), Some("gamma"));
        assert!(!rt.state.combo.search().focused);
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));

        // Walk backward to start, clamp, jump End/Home, and walk forward back into search.
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-beta"));
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
        press(&mut rt, Key::End, Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
        press(&mut rt, Key::Home, Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
        press(&mut rt, fwd.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-beta"));
        press(&mut rt, fwd.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
        press(&mut rt, fwd.clone(), Mods::default());
        assert_eq!(rt.state.combo.focused_chip(), None);
        assert!(rt.state.combo.search().focused);
        assert_eq!(focused_key(&rt).as_deref(), Some("search"));

        // Close popover, focus trigger, enter chips via back-arrow, and return to trigger via fwd.
        press(&mut rt, Key::Escape, Mods::default());
        rt.settle_all();
        rt.frame(0.0);
        assert!(!rt.state.combo.is_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
        assert_eq!(rt.state.combo.focused_chip(), Some("gamma"));
        press(&mut rt, fwd.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
        assert_eq!(rt.state.combo.focused_chip(), None);
    }

    // Pointer click on chip body toggles popover open and closed without focusing the chip,
    // while clicking the chip remove button removes without toggling.
    let mut rt = Runtime::new(ChipApp::default(), chip_view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + 4.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 4.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.combo.is_open(), "clicking chip body must toggle popover open");
    assert_eq!(rt.state.combo.focused_chip(), None);
    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + 4.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 4.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.combo.is_open(), "clicking chip body while open must toggle popover closed");
    let rm = find_el(&rt, "tags-chip-remove-beta").rect;
    rt.pointer_down(rm[0] + rm[2] * 0.5, rm[1] + rm[3] * 0.5);
    rt.pointer_up(rm[0] + rm[2] * 0.5, rm[1] + rm[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.combo.is_open(), "clicking remove button must not toggle popover open");
    assert_eq!(rt.state.selected, ["alpha", "gamma"]);
}

#[test]
fn custom_trigger_without_chips_does_not_blur_search_on_left_or_backspace() {
    let mut app = ChipApp {
        custom_trigger: true,
        backspace_focuses_chip: true,
        ..ChipApp::default()
    };
    app.combo.step(ComboboxEvent::Toggle { current: None });
    let mut rt = Runtime::new(app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.combo.search().focused);

    press(&mut rt, Key::Left, Mods::default());
    assert!(rt.state.combo.search().focused, "Left must keep focus in search when custom trigger renders no chips");
    assert_eq!(rt.state.combo.focused_chip(), None);
    assert_eq!(focused_key(&rt).as_deref(), Some("search"));

    // Without chips, Backspace falls back to removing the last item rather than blurring into a nonexistent chip.
    press(&mut rt, Key::Backspace, Mods::default());
    assert!(rt.state.combo.search().focused);
    assert_eq!(rt.state.combo.focused_chip(), None);
    assert_eq!(rt.state.selected, ["alpha", "beta"]);
}

#[test]
fn chip_delete_backspace_repeat_guard_neighbor_focus_labels_and_two_step_backspace() {
    let de = ComboboxLabels::new()
        .remove_pattern("{label} entfernen")
        .removed_pattern("{label} entfernt");
    let mut app = ChipApp {
        labels: de,
        backspace_focuses_chip: true,
        mode: ChipMode::FullWith,
        ..ChipApp::default()
    };
    app.combo.step(ComboboxEvent::Toggle { current: None });
    let mut rt = Runtime::new(app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Localized remove button stays in a11y tree with role="button".
    let tree = rt.accessibility_json();
    let rm_alpha = find_a11y(&tree, "tags-chip-remove-alpha").expect("remove alpha");
    assert_eq!(rm_alpha["role"], "button");
    assert_eq!(rm_alpha["name"], "Alpha entfernen");

    // Key-repeat Backspace under backspace_focuses_chip(true) does not jump or remove.
    rt.repeat_key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    assert_eq!(rt.state.combo.focused_chip(), None);

    // First discrete Backspace focuses trailing chip "gamma" without removing it.
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    assert_eq!(rt.state.combo.focused_chip(), Some("gamma"));
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));

    // Move to middle chip "beta" (idx=1); key-repeat Delete is ignored; discrete Delete focuses idx-1 ("alpha").
    press(&mut rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-beta"));
    rt.repeat_key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    press(&mut rt, Key::Delete, Mods::default());
    assert_eq!(rt.state.selected, ["alpha", "gamma"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
    assert!(polite_announcements(&rt).iter().any(|m| m == "Beta entfernt"));

    // Delete idx=0 ("alpha") with remaining sibling -> moves focus to idx+1 ("gamma").
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.selected, ["gamma"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    assert!(polite_announcements(&rt).iter().any(|m| m == "Alpha entfernt"));

    // Delete last remaining chip while open -> returns focus to search input.
    press(&mut rt, Key::Delete, Mods::default());
    assert!(rt.state.selected.is_empty());
    assert_eq!(rt.state.combo.focused_chip(), None);
    assert!(rt.state.combo.search().focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("search"));
    assert!(polite_announcements(&rt).iter().any(|m| m == "Gamma entfernt"));

    // Default backspace_focuses_chip(false) removes immediately on empty search Backspace.
    rt.update(|s, tx| {
        s.selected = vec!["alpha".into(), "beta".into()];
        s.backspace_focuses_chip = false;
        s.mode = ChipMode::InnerSlot;
        s.labels = ComboboxLabels::new().no_announcements();
        tx.instant();
    });
    rt.frame(0.0);
    assert!(find_el(&rt, "tags-chip-alpha").rect[3] >= 28.0);
    let before_ann = polite_announcements(&rt);
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.selected, ["alpha"]);
    assert!(rt.state.combo.search().focused);
    assert_eq!(polite_announcements(&rt), before_ann, "no_announcements suppresses polite live text");

    // External removal of focused chip clears focused_chip cleanly.
    press(&mut rt, Key::Left, Mods::default());
    assert_eq!(rt.state.combo.focused_chip(), Some("alpha"));
    rt.update(|s, _| s.selected.clear());
    rt.frame(0.0);
    assert_eq!(rt.state.combo.focused_chip(), None);
}

#[test]
fn multi_select_invalid_read_only_and_disabled_precedence_parity() {
    let app = ChipApp { invalid: true, ..ChipApp::default() };
    let mut rt = Runtime::new(app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger");
    assert!(has_state(node, "invalid"));
    assert!(!has_state(node, "read-only"));
    assert!(!has_state(node, "disabled"));

    // Read-only: ARIA state, omitted remove buttons, roving reading without deletion, no open.
    rt.update(|s, _| {
        s.invalid = false;
        s.read_only = true;
    });
    rt.frame(0.0);
    for id in ["alpha", "beta", "gamma"] {
        assert!(!has_el(&rt, &format!("tags-chip-remove-{id}")));
    }
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger");
    assert!(has_state(node, "read-only"));
    assert!(has_state(node, "collapsed"));
    assert!(!has_state(node, "invalid"));
    assert!(!has_state(node, "expanded"));

    press(&mut rt, Key::Tab, Mods::default());
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    press(&mut rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    press(&mut rt, Key::Home, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
    press(&mut rt, Key::End, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    let before_ann = polite_announcements(&rt);
    press(&mut rt, Key::Backspace, Mods::default());
    press(&mut rt, Key::Delete, Mods::default());
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    assert!(rt.state.removed.is_empty());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    assert_eq!(polite_announcements(&rt), before_ann);
    press(&mut rt, Key::Right, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));

    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + 4.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 4.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.combo.is_open());
    assert!(!has_el(&rt, "tags-content"));

    // Custom render_chip_with receives a disabled remove handle.
    rt.update(|s, _| s.mode = ChipMode::FullWith);
    rt.frame(0.0);
    let rm = find_el(&rt, "tags-chip-remove-alpha");
    assert!(rm.disabled);
    rt.pointer_down(rm.rect[0] + rm.rect[2] * 0.5, rm.rect[1] + rm.rect[3] * 0.5);
    rt.pointer_up(rm.rect[0] + rm.rect[2] * 0.5, rm.rect[1] + rm.rect[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    assert_eq!(polite_announcements(&rt), before_ann);

    // Programmatic open stays collapsed and unmounted for build() and split build_trigger/overlay.
    rt.update(|s, _| {
        s.mode = ChipMode::Default;
        s.combo.step(ComboboxEvent::Toggle { current: None });
    });
    for split in [false, true] {
        rt.update(|s, _| s.split = split);
        rt.frame(0.0);
        assert!(!has_el(&rt, "tags-content"));
        let tree = rt.accessibility_json();
        let node = find_a11y(&tree, "tags-value-trigger").expect("trigger");
        assert!(has_state(node, "collapsed") && !has_state(node, "expanded"));
    }

    // Programmatically opened read-only combobox still allows arrow-key entry into chips and
    // returns focus to the trigger (not the unmounted search input) on exit.
    let mut open_ro_app = ChipApp { read_only: true, ..ChipApp::default() };
    open_ro_app.combo.step(ComboboxEvent::Toggle { current: None });
    assert!(open_ro_app.combo.is_open());
    let mut open_ro_rt = Runtime::new(open_ro_app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
    open_ro_rt.frame(0.0);
    assert!(!has_el(&open_ro_rt, "tags-content"));
    press(&mut open_ro_rt, Key::Tab, Mods::default());
    press(&mut open_ro_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&open_ro_rt).as_deref(), Some("tags-value-trigger"));
    press(&mut open_ro_rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&open_ro_rt).as_deref(), Some("tags-chip-gamma"));
    press(&mut open_ro_rt, Key::Right, Mods::default());
    assert_eq!(focused_key(&open_ro_rt).as_deref(), Some("tags-value-trigger"));
    assert_eq!(open_ro_rt.state.combo.focused_chip(), None);
    assert!(!open_ro_rt.state.combo.search().focused);

    // Disabled overrides invalid and read-only, removes the Tab stop, and keeps disabled
    // remove-button layout matching disabled(true) alone.
    let dis_only_app = ChipApp { disabled: true, ..ChipApp::default() };
    let mut dis_only_rt = Runtime::new(dis_only_app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
    dis_only_rt.frame(0.0);
    let dis_app = ChipApp { disabled: true, invalid: true, read_only: true, ..ChipApp::default() };
    let mut dis_rt = Runtime::new(dis_app, chip_view, (420.0, 320.0), Env::new(true, 1.0));
    dis_rt.frame(0.0);
    assert!(!find_el(&dis_rt, "tags-value-trigger").focusable);
    for id in ["alpha", "beta", "gamma"] {
        assert!(find_el(&dis_rt, &format!("tags-chip-remove-{id}")).disabled);
    }
    assert!(
        (find_el(&dis_rt, "tags-chip-alpha").rect[2]
            - find_el(&dis_only_rt, "tags-chip-alpha").rect[2])
            .abs()
            < 0.01
    );
    let tree = dis_rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger");
    assert!(has_state(node, "disabled"));
    assert!(!has_state(node, "invalid"));
    assert!(!has_state(node, "read-only"));
    press(&mut dis_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&dis_rt).as_deref(), Some("before"));
    press(&mut dis_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&dis_rt).as_deref(), Some("after"));
}

#[test]
fn custom_chip_renderers_receive_effective_read_only_and_remove_is_disabled() {
    struct ProbeApp {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        selected: Vec<String>,
        disabled: bool,
        read_only: bool,
        use_inner: bool,
        inner_seen: Rc<RefCell<Vec<(bool, bool)>>>,
        with_seen: Rc<RefCell<Vec<(bool, bool, bool)>>>,
    }

    fn view(s: &ProbeApp, _cx: &mut Cx<ProbeApp>) -> El {
        s.inner_seen.borrow_mut().clear();
        s.with_seen.borrow_mut().clear();
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut ProbeApp| &mut s.combo)
            .label("Tags")
            .multiple(true)
            .disabled(s.disabled)
            .read_only(s.read_only)
            .selected(&s.selected);
        if s.use_inner {
            let seen = Rc::clone(&s.inner_seen);
            cb = cb.render_chip(move |st| {
                seen.borrow_mut().push((st.disabled, st.read_only));
                text(st.label)
            });
        } else {
            let seen = Rc::clone(&s.with_seen);
            cb = cb.render_chip_with(move |st, remove| {
                seen.borrow_mut().push((st.disabled, st.read_only, remove.is_disabled()));
                let mut chip = row().size(96.0, 24.0).child(text(st.label).a11y_hidden());
                if !st.read_only {
                    chip = chip
                        .child(remove.bind(el().size(18.0, 18.0).child(text("x").a11y_hidden())));
                }
                chip
            });
        }
        root(cb.build(&mut layer), layer)
    }

    let cases = [
        ((false, false), (false, false, false)),
        ((false, true), (false, true, true)),
        ((true, false), (true, false, true)),
        ((true, true), (true, false, true)),
    ];

    for ((disabled, read_only), expected) in cases {
        let (want_disabled, want_read_only, want_remove_disabled) = expected;
        let inner_seen = Rc::new(RefCell::new(Vec::new()));
        let with_seen = Rc::new(RefCell::new(Vec::new()));
        let app = ProbeApp {
            combo: ComboboxState::default(),
            options: vec![ComboboxOption::new("alpha", "Alpha")],
            selected: vec!["alpha".into()],
            disabled,
            read_only,
            use_inner: false,
            inner_seen: Rc::clone(&inner_seen),
            with_seen: Rc::clone(&with_seen),
        };
        let mut rt = Runtime::new(app, view, (420.0, 320.0), Env::new(true, 1.0));
        rt.frame(0.0);

        assert_eq!(
            *with_seen.borrow(),
            [expected],
            "render_chip_with mismatch for disabled={disabled}, read_only={read_only}"
        );
        assert!(has_el(&rt, "tags-chip-alpha"));
        if want_read_only {
            assert!(!has_el(&rt, "tags-chip-remove-alpha"));
        } else {
            assert_eq!(find_el(&rt, "tags-chip-remove-alpha").disabled, want_remove_disabled);
        }

        rt.update(|s, _| s.use_inner = true);
        rt.frame(0.0);
        assert_eq!(
            *inner_seen.borrow(),
            [(want_disabled, want_read_only)],
            "render_chip mismatch for disabled={disabled}, read_only={read_only}"
        );
    }
}

#[test]
fn chip_backspace_delete_without_remove_handler_keeps_focus_and_is_silent() {
    struct NoRemoveApp {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        selected: Vec<String>,
    }
    fn view(s: &NoRemoveApp, _cx: &mut Cx<NoRemoveApp>) -> El {
        let mut layer = Vec::new();
        let cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut NoRemoveApp| &mut s.combo)
            .label("Tags")
            .multiple(true)
            .selected(&s.selected);
        root(cb.build(&mut layer), layer)
    }

    let app = NoRemoveApp {
        combo: ComboboxState::default(),
        options: vec![
            ComboboxOption::new("alpha", "Alpha"),
            ComboboxOption::new("beta", "Beta"),
            ComboboxOption::new("gamma", "Gamma"),
        ],
        selected: vec!["alpha".into(), "beta".into(), "gamma".into()],
    };
    let mut rt = Runtime::new(app, view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    press(&mut rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));

    let before_ann = polite_announcements(&rt);
    press(&mut rt, Key::Backspace, Mods::default());
    press(&mut rt, Key::Delete, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    assert_eq!(polite_announcements(&rt), before_ann);

    // Arrow/Home/End roving still works; leading chip also stays put on Backspace/Delete.
    press(&mut rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-beta"));
    press(&mut rt, Key::Home, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
    press(&mut rt, Key::Backspace, Mods::default());
    press(&mut rt, Key::Delete, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
    assert_eq!(polite_announcements(&rt), before_ann);
    press(&mut rt, Key::End, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    press(&mut rt, Key::Right, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
}

#[test]
fn chip_remove_bind_chains_caller_on_press_with_and_without_remove_handler() {
    struct App {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        selected: Vec<String>,
        with_remove: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &s.options, |a: &mut App| &mut a.combo)
            .label("Tags")
            .multiple(true)
            .selected(&s.selected)
            .render_chip_with(|_, remove| {
                row().size(96.0, 24.0).child(
                    remove.bind(
                        el().size(20.0, 20.0)
                            .on_press(|a: &mut App| a.log.push("caller-remove"))
                            .child(text("x").a11y_hidden()),
                    ),
                )
            });
        if s.with_remove {
            cb = cb.on_remove(|a: &mut App, _, _| a.log.push("builder-remove"));
        }
        root(cb.build(&mut layer), layer)
    }

    let app = App {
        combo: ComboboxState::default(),
        options: vec![ComboboxOption::new("alpha", "Alpha")],
        selected: vec!["alpha".into()],
        with_remove: true,
        log: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let r = find_el(&rt, "tags-chip-remove-alpha").rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.log, ["caller-remove", "builder-remove"]);

    rt.update(|a, _| {
        a.with_remove = false;
        a.log.clear();
    });
    rt.frame(0.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.log, ["caller-remove"]);
}

#[test]
fn multi_select_chips_expose_button_or_listitem_roles_and_copy_on_activate() {
    use rune::a11y::Role;
    use rune::{A11yAuditOptions, A11yAuditRule};

    struct App {
        combo: ComboboxState,
        selected: Vec<String>,
        read_only: bool,
        disabled: bool,
        custom_with: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let opts = [ComboboxOption::new("alpha", "Alpha"), ComboboxOption::new("beta", "Beta")];
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &opts, |s: &mut App| &mut s.combo)
            .label("Tags")
            // Give the unstyled headless trigger non-zero size when empty so it stays focusable.
            .placeholder("Select tags")
            .multiple(true)
            .read_only(s.read_only)
            .disabled(s.disabled)
            .selected(&s.selected);
        if s.custom_with {
            cb = cb.render_chip_with(|st, remove| {
                row()
                    .size(96.0, 24.0)
                    .child(text(st.label).a11y_hidden())
                    .child(remove.bind(el().size(18.0, 18.0).child(text("x").a11y_hidden())))
            });
        }
        root(col().w_full().h_full().child(cb.build(&mut layer)), layer)
    }

    fn has_nested_button(node: &Value, in_button: bool) -> bool {
        let is_button = matches!(node["role"].as_str(), Some("button" | "default-button"));
        if in_button && is_button {
            return true;
        }
        node["children"]
            .as_array()
            .is_some_and(|kids| kids.iter().any(|c| has_nested_button(c, in_button || is_button)))
    }

    fn assert_no_focus_role_mismatch(rt: &Runtime<App>, label: &str) {
        let issues: Vec<_> = rt
            .a11y_audit_with(&A11yAuditOptions::all())
            .into_iter()
            .filter(|i| i.rule == A11yAuditRule::FocusRoleMismatch)
            .collect();
        assert!(issues.is_empty(), "{label}: unexpected FocusRoleMismatch: {issues:?}");
    }

    let role_of = |t: &rune::a11y::TreeUpdate, key: &str| {
        t.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(_, n)| n.role())
    };

    let app = App {
        combo: ComboboxState::default(),
        selected: vec!["alpha".into(), "beta".into()],
        read_only: true,
        disabled: false,
        custom_with: false,
    };
    let mut rt = Runtime::new(app, view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    assert_eq!(role_of(&tree, "tags-chip-alpha"), Some(Role::Button));
    assert_eq!(role_of(&tree, "tags-chip-beta"), Some(Role::Button));
    assert_ne!(role_of(&tree, "chips"), Some(Role::List));
    assert!(!has_nested_button(&rt.accessibility_json(), false));
    assert_no_focus_role_mismatch(&rt, "read-only");

    rt.update(|_, tx| tx.focus("tags-chip-alpha", true));
    rt.frame(0.0);
    press(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.take_copy_request().expect("enter copies label").content().text(), "Alpha");
    assert!(!rt.state.combo.is_open());

    rt.update(|_, tx| tx.focus("tags-chip-beta", true));
    rt.frame(0.0);
    press(&mut rt, Key::Text(" ".into()), Mods::default());
    assert_eq!(rt.take_copy_request().expect("space copies label").content().text(), "Beta");
    assert!(!rt.state.combo.is_open());

    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_copy_request().expect("click copies label").content().text(), "Alpha");
    assert!(!rt.state.combo.is_open());
    assert_ne!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));

    for (label, read_only, disabled, custom_with) in [
        ("editable", false, false, false),
        ("read-only custom", true, false, true),
        ("editable custom", false, false, true),
        ("disabled read-only", true, true, false),
    ] {
        rt.update(|s, _| {
            s.read_only = read_only;
            s.disabled = disabled;
            s.custom_with = custom_with;
            s.combo.close();
        });
        rt.frame(0.0);
        let tree = rt.accessibility_tree();
        assert_eq!(role_of(&tree, "chips"), Some(Role::List), "{label}");
        assert_eq!(role_of(&tree, "tags-chip-alpha"), Some(Role::ListItem), "{label}");
        assert_eq!(role_of(&tree, "tags-chip-beta"), Some(Role::ListItem), "{label}");
        let json = rt.accessibility_json();
        let kids = find_a11y(&json, "chips").expect("chips")["children"].as_array().expect("children");
        assert_eq!(kids.len(), 2, "{label}");
        assert!(kids.iter().all(|c| c["role"] == "list-item"), "{label}: {kids:?}");
        assert!(!has_nested_button(&json, false), "{label}: nested button in {json}");
        assert_no_focus_role_mismatch(&rt, label);
    }

    rt.update(|s, _| {
        s.read_only = false;
        s.disabled = false;
        s.custom_with = false;
        s.selected.clear();
    });
    rt.frame(0.0);
    assert_eq!(role_of(&rt.accessibility_tree(), "chips"), None);
    assert_no_focus_role_mismatch(&rt, "empty");
}