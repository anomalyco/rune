use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};
use serde_json::Value;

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

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(rune::a11y::Live::Polite))
                .then(|| n.label().map(str::to_owned))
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
    let trigger = cb.build(&mut layer);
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
    rt.update(|s, _| {
        s.selected = vec!["alpha".into(), "beta".into()];
        s.backspace_focuses_chip = false;
        s.mode = ChipMode::InnerSlot;
        s.labels = ComboboxLabels::new().no_announcements();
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