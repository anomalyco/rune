use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};
use serde_json::Value;

use super::{
    Combobox, ComboboxChipRemove, ComboboxChipState, ComboboxEvent, ComboboxLabels, ComboboxOption,
    ComboboxState,
};
use crate::{Kit, root};

fn find_el<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn focused_key<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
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

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn click_el<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KitChipMode {
    Default,
    TallRenderChip,
    CustomRenderChipWith,
}

struct KitChipApp {
    combo: ComboboxState,
    options: Vec<ComboboxOption>,
    selected: Vec<String>,
    labels: ComboboxLabels,
    backspace_focuses_chip: bool,
    rtl: bool,
    web_focus: bool,
    custom_trigger: bool,
    mode: KitChipMode,
    removed: Vec<String>,
}

impl Default for KitChipApp {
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
            mode: KitChipMode::Default,
            removed: Vec::new(),
        }
    }
}

fn kit_chip_view(s: &KitChipApp, cx: &mut Cx<KitChipApp>) -> El {
    if s.web_focus {
        cx.web_focus();
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let mut cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut KitChipApp| &mut s.combo)
        .label("Tags")
        .placeholder("Choose tags")
        .width(260.0)
        .multiple(true)
        .selected(&s.selected)
        .labels(s.labels.clone())
        .backspace_focuses_chip(s.backspace_focuses_chip)
        .on_remove(|s: &mut KitChipApp, id, _| {
            s.selected.retain(|x| x != id);
            s.removed.push(id.to_owned());
        });
    if s.custom_trigger {
        cb = cb.trigger(row().key("custom-trigger").size(160.0, 28.0).child(text("Custom")));
    }
    match s.mode {
        KitChipMode::Default => {}
        KitChipMode::TallRenderChip => {
            cb = cb.render_chip(|st: ComboboxChipState<'_>| {
                row()
                    .key(format!("tall-{}", st.id))
                    .h(28.0)
                    .center_y()
                    .gap(4.0)
                    .child(el().size(12.0, 12.0))
                    .child(text(format!("{}#{}", st.label, st.index)))
            });
        }
        KitChipMode::CustomRenderChipWith => {
            cb = cb.render_chip_with(|st: ComboboxChipState<'_>, remove: ComboboxChipRemove| {
                let state_tag = if st.focused { "F" } else { "R" };
                let btn_label = remove.label().to_owned();
                row()
                    .h(24.0)
                    .center_y()
                    .gap(4.0)
                    .child(text(format!("{}:{state_tag}:{btn_label}", st.label)).a11y_hidden())
                    .child(remove.bind(el().size(16.0, 16.0).child(text("×").a11y_hidden())))
            });
        }
    }
    let trigger = cb.build(&k, &mut layer);
    let body = col()
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(8.0)
        .child(el().key("before").size(60.0, 24.0).focusable(true).tab_always(true))
        .child(trigger)
        .child(el().key("after").size(60.0, 24.0).focusable(true).tab_always(true));
    let tree = root(body, layer);
    if s.rtl { tree.dir(Direction::Rtl) } else { tree }
}

#[test]
fn kit_combobox_multi_chips_keep_single_tab_stop_across_focus_policies() {
    for empty in [false, true] {
        for (tab_controls, web_focus) in [(false, false), (true, false), (true, true)] {
            let mut app = KitChipApp { web_focus, ..KitChipApp::default() };
            if empty {
                app.selected.clear();
            }
            let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
            rt.set_tab_visits_controls(tab_controls);
            rt.frame(0.0);

            press(&mut rt, Key::Tab, Mods::default());
            assert_eq!(focused_key(&rt).as_deref(), Some("before"));
            press(&mut rt, Key::Tab, Mods::default());
            assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
            press(&mut rt, Key::Tab, Mods::default());
            assert_eq!(
                focused_key(&rt).as_deref(),
                Some("after"),
                "empty={empty} tab_controls={tab_controls} web_focus={web_focus}: Tab must skip chips and remove buttons"
            );
            press(&mut rt, Key::Tab, Mods { shift: true, ..Mods::default() });
            assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
            press(&mut rt, Key::Tab, Mods { shift: true, ..Mods::default() });
            assert_eq!(focused_key(&rt).as_deref(), Some("before"));
        }
    }
}

#[test]
fn kit_combobox_ltr_and_rtl_chip_keyboard_walk_and_delete_handoff() {
    for rtl in [false, true] {
        let (back, fwd) = if rtl { (Key::Right, Key::Left) } else { (Key::Left, Key::Right) };
        let app = KitChipApp { rtl, ..KitChipApp::default() };
        let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
        rt.frame(0.0);
        click_el(&mut rt, "chevron");
        rt.settle_all();
        rt.frame(0.0);
        assert!(rt.state.combo.is_open());
        assert!(rt.state.combo.search().focused);

        // Search-start back-arrow enters trailing chip "gamma" and clears search focus.
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(rt.state.combo.focused_chip(), Some("gamma"));
        assert!(!rt.state.combo.search().focused);
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));

        // Walk backward to "alpha", Home/End, then forward back to search input.
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-beta"));
        press(&mut rt, Key::Home, Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
        press(&mut rt, Key::End, Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
        press(&mut rt, fwd.clone(), Mods::default());
        assert_eq!(rt.state.combo.focused_chip(), None);
        assert!(rt.state.combo.search().focused);
        assert_eq!(focused_key(&rt).as_deref(), Some("input"));

        // Closed trigger back-arrow enters chips; deleting the sole remaining chip returns to trigger.
        press(&mut rt, Key::Escape, Mods::default());
        rt.settle_all();
        rt.frame(0.0);
        assert!(!rt.state.combo.is_open());
        rt.update(|s, _| s.selected = vec!["alpha".into()]);
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
        press(&mut rt, back.clone(), Mods::default());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
        press(&mut rt, Key::Delete, Mods::default());
        assert!(rt.state.selected.is_empty());
        assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    }
}

#[test]
fn kit_combobox_tall_render_chip_custom_render_chip_with_german_labels_and_backspace_modes() {
    let de = ComboboxLabels::new()
        .remove_pattern("{label} entfernen")
        .removed_pattern("{label} entfernt");
    let app = KitChipApp {
        labels: de,
        mode: KitChipMode::TallRenderChip,
        backspace_focuses_chip: true,
        ..KitChipApp::default()
    };
    let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Tall 28pt custom inner chip content expands the kit pill naturally beyond default 20pt.
    let chip_h = find_el(&rt, "tags-chip-alpha").rect[3];
    assert!(chip_h >= 28.0, "tall render_chip must expand pill via min_h: got {chip_h}");

    // German remove button label stays present in a11y tree with role="button".
    let tree = rt.accessibility_json();
    let rm_beta = find_a11y(&tree, "tags-chip-remove-beta").expect("remove beta");
    assert_eq!(rm_beta["role"], "button");
    assert_eq!(rm_beta["name"], "Beta entfernen");

    // Clicking chip body toggles popover open and closed without focusing the chip.
    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + 6.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 6.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.combo.is_open());
    assert!(rt.state.combo.search().focused);
    assert_eq!(rt.state.combo.focused_chip(), None);
    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + 6.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 6.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.combo.is_open(), "clicking chip body while open must toggle popover closed");
    let r = find_el(&rt, "tags-chip-alpha").rect;
    rt.pointer_down(r[0] + 6.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 6.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.combo.is_open());

    // backspace_focuses_chip(true): first Backspace focuses trailing chip, second deletes it.
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    assert_eq!(rt.state.combo.focused_chip(), Some("gamma"));
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.selected, ["alpha", "beta"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-beta"));
    assert!(polite_announcements(&rt).iter().any(|m| m == "Gamma entfernt"));

    // Switch to render_chip_with and click the custom remove button bound via ComboboxChipRemove::bind.
    rt.update(|s, _| {
        s.mode = KitChipMode::CustomRenderChipWith;
        s.backspace_focuses_chip = false;
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let rm_alpha = find_a11y(&tree, "tags-chip-remove-alpha").expect("custom remove alpha");
    assert_eq!(rm_alpha["role"], "button");
    assert_eq!(rm_alpha["name"], "Alpha entfernen");
    click_el(&mut rt, "tags-chip-remove-alpha");
    assert_eq!(rt.state.selected, ["beta"]);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Alpha entfernt"));

    // Return to search and verify default backspace_focuses_chip(false) removes immediately.
    rt.update(|s, _| {
        s.combo.set_focused_chip(None);
        s.combo.search_mut().focused = true;
    });
    rt.frame(0.0);
    press(&mut rt, Key::Backspace, Mods::default());
    assert!(rt.state.selected.is_empty());
    assert!(rt.state.combo.search().focused);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Beta entfernt"));
}

#[test]
fn kit_combobox_custom_trigger_without_chips_keeps_search_focus_on_left_and_backspace() {
    let mut app = KitChipApp {
        custom_trigger: true,
        backspace_focuses_chip: true,
        ..KitChipApp::default()
    };
    app.combo.step(ComboboxEvent::Toggle { current: None });
    let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.combo.search().focused);

    press(&mut rt, Key::Left, Mods::default());
    assert!(rt.state.combo.search().focused);
    assert_eq!(rt.state.combo.focused_chip(), None);
    assert_eq!(focused_key(&rt).as_deref(), Some("input"));

    press(&mut rt, Key::Backspace, Mods::default());
    assert!(rt.state.combo.search().focused);
    assert_eq!(rt.state.combo.focused_chip(), None);
    assert_eq!(rt.state.selected, ["alpha", "beta"]);
}