use std::cell::RefCell;
use std::rc::Rc;

use rune::render::{Instance, KIND_DASHED, KIND_RECT};
use rune::{Color, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, el, row, text};
use rune::rune_json::Value;

use super::{
    Combobox, ComboboxChipRemove, ComboboxChipState, ComboboxEvent, ComboboxLabels, ComboboxOption,
    ComboboxState,
};
use crate::{FieldMetrics, Kit, TextInput, root};

fn find_el<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn focused_key<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)
}

fn has_el<S>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn outline_instances<S>(rt: &Runtime<S>, key: &str, color: Color) -> Vec<Instance> {
    let r = find_el(rt, key).rect;
    let want = [color.r, color.g, color.b, color.a];
    rt.instances
        .iter()
        .copied()
        .filter(|i| {
            let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
            i.params[1] == KIND_RECT
                && i.fill == [0.0; 4]
                && i.rect[2] >= r[2] - 0.5
                && (cx - (r[0] + r[2] * 0.5)).abs() <= 1.0
                && (cy - (r[1] + r[3] * 0.5)).abs() <= 1.0
                && i.border == want
        })
        .collect()
}

fn outline_count<S>(rt: &Runtime<S>, key: &str) -> usize {
    let r = find_el(rt, key).rect;
    rt.instances
        .iter()
        .filter(|i| {
            let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
            i.params[1] == KIND_RECT
                && i.fill == [0.0; 4]
                && i.params[0] > 0.0
                && i.border[3] > 0.0
                && i.rect[2] >= r[2] - 0.5
                && (cx - (r[0] + r[2] * 0.5)).abs() <= 1.0
                && (cy - (r[1] + r[3] * 0.5)).abs() <= 1.0
        })
        .count()
}

fn has_dashed_border<S>(rt: &Runtime<S>, key: &str, width: f32, dash: f32, gap: f32) -> bool {
    let r = find_el(rt, key).rect;
    rt.instances.iter().any(|i| {
        let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
        i.params[1] == KIND_DASHED
            && i.uv[3] == 0.0
            && (i.params[0] - width).abs() < 0.01
            && (i.uv[0] - dash).abs() < 0.01
            && (i.uv[1] - gap).abs() < 0.01
            && i.rect[2] >= r[2] - 0.5
            && (cx - (r[0] + r[2] * 0.5)).abs() <= 1.0
            && (cy - (r[1] + r[3] * 0.5)).abs() <= 1.0
    })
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
    disabled: bool,
    invalid: bool,
    read_only: bool,
    plain: bool,
    chip_tab_stops: bool,
    current_label: Option<&'static str>,
    invalid_text: bool,
    forced: Option<Color>,
    custom_field_metrics: bool,
    show_ref_input: bool,
    ref_edit: TextEdit,
    split: bool,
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
            disabled: false,
            invalid: false,
            read_only: false,
            plain: false,
            chip_tab_stops: false,
            current_label: None,
            invalid_text: false,
            forced: None,
            custom_field_metrics: false,
            show_ref_input: false,
            ref_edit: TextEdit::default(),
            split: false,
            mode: KitChipMode::Default,
            removed: Vec::new(),
        }
    }
}

fn kit_chip_view(s: &KitChipApp, cx: &mut Cx<KitChipApp>) -> El {
    if s.web_focus {
        cx.web_focus();
    }
    let mut k = Kit::neutral(true);
    if s.invalid_text {
        k.invalid_text = true;
    }
    k.forced = s.forced;
    if s.custom_field_metrics {
        k.metrics.field = Some(FieldMetrics {
            height: 38.0,
            padding_x: 14.0,
            radius: 10.0,
            focus_width: 2.0,
            focus_offset: 1.0,
            ..FieldMetrics::kit(&k)
        });
    }
    let mut layer = Vec::new();
    let mut cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut KitChipApp| &mut s.combo)
        .label("Tags")
        .placeholder("Choose tags")
        .width(260.0)
        .multiple(true)
        .disabled(s.disabled)
        .invalid(s.invalid)
        .read_only(s.read_only)
        .plain(s.plain)
        .chip_tab_stops(s.chip_tab_stops)
        .current_label(s.current_label)
        .selected(&s.selected)
        .labels(s.labels.clone())
        .backspace_focuses_chip(s.backspace_focuses_chip)
        .on_remove(|s: &mut KitChipApp, id, _| {
            s.selected.retain(|x| x != id);
            s.removed.push(id.to_owned());
        });
    if s.custom_trigger {
        cb = cb.trigger(
            row()
                .key("custom-trigger")
                .role("button")
                .size(160.0, 28.0)
                .focusable(true)
                .tab_always(true)
                .child(text("Custom")),
        );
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
    let trigger = if s.split {
        let t = cb.build_trigger(&k);
        Combobox::new("tags", &s.combo, &s.options, |s: &mut KitChipApp| &mut s.combo)
            .label("Tags")
            .multiple(true)
            .disabled(s.disabled)
            .invalid(s.invalid)
            .read_only(s.read_only)
            .selected(&s.selected)
            .build_overlay(&k, &mut layer);
        t
    } else {
        cb.build(&k, &mut layer)
    };
    let mut body = col()
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(8.0)
        .child(el().key("before").size(60.0, 24.0).focusable(true).tab_always(true))
        .child(trigger);
    if s.show_ref_input {
        body = body.child(
            TextInput::new(&s.ref_edit)
                .width(Some(260.0))
                .invalid(s.invalid)
                .build(&k)
                .key("ref-input"),
        );
    }
    body = body.child(el().key("after").size(60.0, 24.0).focusable(true).tab_always(true));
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
    let announced = |rt: &Runtime<KitChipApp>, want: &str| {
        polite_announcements(rt).iter().any(|m| m.trim_end_matches('\u{200B}') == want)
    };
    assert!(announced(&rt, "Gamma entfernt"));

    // Close the blocking popover scrim, switch to render_chip_with, and click the custom remove
    // button bound via ComboboxChipRemove::bind.
    rt.update(|s, _| {
        s.combo.close();
        s.mode = KitChipMode::CustomRenderChipWith;
        s.backspace_focuses_chip = false;
    });
    rt.settle_all();
    rt.frame(0.0);
    assert!(!rt.state.combo.is_open());
    let tree = rt.accessibility_json();
    let rm_alpha = find_a11y(&tree, "tags-chip-remove-alpha").expect("custom remove alpha");
    assert_eq!(rm_alpha["role"], "button");
    assert_eq!(rm_alpha["name"], "Alpha entfernen");
    click_el(&mut rt, "tags-chip-remove-alpha");
    assert!(!rt.state.combo.is_open(), "chip remove must not reopen popover");
    assert_eq!(rt.state.selected, ["beta"]);
    assert!(announced(&rt, "Alpha entfernt"));

    // Reopen popover and verify default backspace_focuses_chip(false) removes immediately.
    click_el(&mut rt, "chevron");
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.state.combo.is_open());
    assert!(rt.state.combo.search().focused);
    press(&mut rt, Key::Backspace, Mods::default());
    assert!(rt.state.selected.is_empty());
    assert!(rt.state.combo.search().focused);
    assert!(announced(&rt, "Beta entfernt"));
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

#[test]
fn multi_combobox_matches_text_input_field_metrics_and_invalid_outline() {
    let app = KitChipApp {
        selected: Vec::new(),
        custom_field_metrics: true,
        invalid_text: true,
        show_ref_input: true,
        ..KitChipApp::default()
    };
    let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    let ti = find_el(&rt, "ref-input");
    let cb = find_el(&rt, "tags-value-trigger");
    assert!((cb.rect[3] - 38.0).abs() < 0.5, "trigger height must follow field_metrics: {}", cb.rect[3]);
    assert!((cb.rect[3] - ti.rect[3]).abs() < 0.5, "trigger height must match TextInput: {} vs {}", cb.rect[3], ti.rect[3]);
    assert!((cb.radius - 10.0).abs() < 0.01, "trigger radius must follow field_metrics: {}", cb.radius);
    assert!((cb.radius - ti.radius).abs() < 0.01, "trigger radius must match TextInput: {} vs {}", cb.radius, ti.radius);
    assert!((cb.inset[0] - 14.0).abs() < 0.01, "empty left padding must equal field_metrics().padding_x: {}", cb.inset[0]);
    assert!(outline_instances(&rt, "tags-value-trigger", k.c.danger.fg).is_empty());

    // Focus ring matches FieldMetrics::focus_width / focus_offset in normal themes.
    press(&mut rt, Key::Tab, Mods::default());
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    let rings = outline_instances(&rt, "tags-value-trigger", k.c.border_focus);
    assert_eq!(rings.len(), 1, "focused valid trigger must draw one border_focus ring");
    assert!((rings[0].params[0] - 2.0).abs() < 0.01);
    assert!(((rings[0].rect[2] - cb.rect[2]) - 6.0).abs() < 0.01);

    // Invalid state tints empty placeholder when k.invalid_text is set and matches TextInput's
    // danger outline without stacking a second focus ring on top.
    rt.update(|s, tx| {
        s.invalid = true;
        tx.instant();
    });
    rt.frame(0.0);
    let ph = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("placeholder") && e.path.contains("tags-value-trigger") && !e.exiting)
        .expect("missing combobox placeholder");
    assert_eq!(ph.text_color, Some(k.c.danger.fg));
    let ti_ol = outline_instances(&rt, "ref-input", k.c.danger.fg);
    let cb_ol = outline_instances(&rt, "tags-value-trigger", k.c.danger.fg);
    assert_eq!(ti_ol.len(), 1);
    assert_eq!(cb_ol.len(), 1);
    assert_eq!(outline_count(&rt, "tags-value-trigger"), 1, "invalid trigger must not double-outline when focused");
    assert!((cb_ol[0].params[0] - ti_ol[0].params[0]).abs() < 0.01);
    assert!(((cb_ol[0].rect[2] - cb.rect[2]) - (ti_ol[0].rect[2] - ti.rect[2])).abs() < 0.01);
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger a11y");
    assert!(has_state(node, "invalid"));
    assert!(!has_state(node, "read-only"));

    // Populated trigger inset tightens by 4pt (floored at 4pt).
    rt.update(|s, _| s.selected = vec!["alpha".into()]);
    rt.frame(0.0);
    assert!((find_el(&rt, "tags-value-trigger").inset[0] - 10.0).abs() < 0.01);
}

#[test]
fn multi_combobox_forced_colors_draws_solid_or_dashed_border_and_highlight_focus_ring() {
    let highlight = Color { r: 0.2, g: 0.8, b: 1.0, a: 1.0 };
    let app = KitChipApp { forced: Some(highlight), ..KitChipApp::default() };
    let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    // Valid unfocused forced-colours trigger draws a solid text_base border and no focus ring.
    assert_eq!(find_el(&rt, "tags-value-trigger").border_color, Some(k.c.text_base));
    assert!(!has_dashed_border(&rt, "tags-value-trigger", 2.0, 4.0, 3.0));
    assert!(outline_instances(&rt, "tags-value-trigger", highlight).is_empty());

    // Focusing adds the 2pt/2pt highlight focus ring alongside the solid border.
    press(&mut rt, Key::Tab, Mods::default());
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    let trig = find_el(&rt, "tags-value-trigger");
    assert_eq!(trig.border_color, Some(k.c.text_base));
    let rings = outline_instances(&rt, "tags-value-trigger", highlight);
    assert_eq!(rings.len(), 1);
    assert!((rings[0].params[0] - 2.0).abs() < 0.01);
    assert!(((rings[0].rect[2] - trig.rect[2]) - 8.0).abs() < 0.01);

    // Invalid forced-colours trigger switches to a 2pt (4, 3) dashed border and keeps the highlight ring.
    rt.update(|s, tx| {
        s.invalid = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(has_dashed_border(&rt, "tags-value-trigger", 2.0, 4.0, 3.0));
    assert_eq!(outline_instances(&rt, "tags-value-trigger", highlight).len(), 1);
    assert!(outline_instances(&rt, "tags-value-trigger", k.c.danger.fg).is_empty());
}

#[test]
fn multi_combobox_read_only_hides_remove_buttons_stays_undimmed_and_allows_roving_reading_without_edits() {
    let app = KitChipApp { read_only: true, ..KitChipApp::default() };
    let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);

    for id in ["alpha", "beta", "gamma"] {
        assert!(!has_el(&rt, &format!("tags-chip-remove-{id}")), "read-only hides remove button for {id}");
    }
    let chip = find_el(&rt, "tags-chip-alpha");
    assert!((chip.inset[0] - chip.inset[2]).abs() < 0.01, "read-only chip uses symmetric padding: {:?}", chip.inset);
    let trig = find_el(&rt, "tags-value-trigger");
    assert!((trig.layer_opacity - 1.0).abs() < 0.01);
    assert!((trig.opacity - 1.0).abs() < 0.01);
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger a11y");
    assert!(has_state(node, "read-only"));
    assert!(has_state(node, "collapsed"));
    assert!(!has_state(node, "disabled"));
    assert!(!has_state(node, "expanded"));

    // Remains a single Tab stop; Space/Enter do not open the popover.
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    press(&mut rt, Key::Tab, Mods { shift: true, ..Mods::default() });
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    press(&mut rt, Key::Text(" ".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.combo.is_open());
    assert!(!has_el(&rt, "tags-content"));

    // Roving chip reading stays active, while Backspace/Delete do not remove or announce.
    press(&mut rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    press(&mut rt, Key::Home, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-alpha"));
    press(&mut rt, Key::Right, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-beta"));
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

    // Clicking chevron or chip body does not open the popover.
    click_el(&mut rt, "chevron");
    click_el(&mut rt, "tags-chip-alpha");
    assert!(!rt.state.combo.is_open());
    assert!(!has_el(&rt, "tags-content"));

    // Custom render_chip_with receives a disabled remove handle.
    rt.update(|s, _| s.mode = KitChipMode::CustomRenderChipWith);
    rt.frame(0.0);
    assert!(find_el(&rt, "tags-chip-remove-alpha").disabled);
    click_el(&mut rt, "tags-chip-remove-alpha");
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);
    assert_eq!(polite_announcements(&rt), before_ann);

    // Programmatic open stays unmounted and collapsed for both build() and split build_trigger/overlay.
    rt.update(|s, _| {
        s.mode = KitChipMode::Default;
        s.combo.step(ComboboxEvent::Toggle { current: None });
    });
    for split in [false, true] {
        rt.update(|s, _| s.split = split);
        rt.frame(0.0);
        assert!(!has_el(&rt, "tags-content"), "split={split}: read-only must not mount popover");
        let tree = rt.accessibility_json();
        let node = find_a11y(&tree, "tags-value-trigger").expect("trigger a11y");
        assert!(has_state(node, "collapsed") && !has_state(node, "expanded"));
    }

    // Programmatically opened read-only combobox still allows arrow-key entry into chips and
    // returns focus to the trigger (not the unmounted search input) when exiting the trailing chip.
    let mut open_ro_app = KitChipApp { read_only: true, ..KitChipApp::default() };
    open_ro_app.combo.step(ComboboxEvent::Toggle { current: None });
    assert!(open_ro_app.combo.is_open());
    let mut open_ro_rt = Runtime::new(open_ro_app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    open_ro_rt.frame(0.0);
    assert!(!has_el(&open_ro_rt, "tags-content"));
    press(&mut open_ro_rt, Key::Tab, Mods::default());
    press(&mut open_ro_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&open_ro_rt).as_deref(), Some("tags-value-trigger"));
    press(&mut open_ro_rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&open_ro_rt).as_deref(), Some("tags-chip-gamma"));
    let open_ro_ann = polite_announcements(&open_ro_rt);
    press(&mut open_ro_rt, Key::Backspace, Mods::default());
    assert_eq!(open_ro_rt.state.selected, ["alpha", "beta", "gamma"]);
    assert_eq!(polite_announcements(&open_ro_rt), open_ro_ann);
    press(&mut open_ro_rt, Key::Right, Mods::default());
    assert_eq!(focused_key(&open_ro_rt).as_deref(), Some("tags-value-trigger"));
    assert_eq!(open_ro_rt.state.combo.focused_chip(), None);
    assert!(!open_ro_rt.state.combo.search().focused);

    // disabled(true) overrides both invalid(true) and read_only(true), and preserves disabled
    // chip remove-button layout identically to disabled(true) alone.
    let dis_only_app = KitChipApp { disabled: true, ..KitChipApp::default() };
    let mut dis_only_rt = Runtime::new(dis_only_app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    dis_only_rt.frame(0.0);
    let dis_app = KitChipApp { disabled: true, invalid: true, read_only: true, ..KitChipApp::default() };
    let mut dis_rt = Runtime::new(dis_app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    dis_rt.set_srgb_blend(false);
    dis_rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));
    let dis_trig = find_el(&dis_rt, "tags-value-trigger");
    assert!((dis_trig.layer_opacity - 0.5).abs() < 0.01);
    assert!(!dis_trig.focusable);
    assert!(outline_instances(&dis_rt, "tags-value-trigger", k.c.danger.fg).is_empty());
    for id in ["alpha", "beta", "gamma"] {
        assert!(find_el(&dis_rt, &format!("tags-chip-remove-{id}")).disabled);
    }
    let dis_chip = find_el(&dis_rt, "tags-chip-alpha");
    let dis_only_chip = find_el(&dis_only_rt, "tags-chip-alpha");
    assert!((dis_chip.rect[2] - dis_only_chip.rect[2]).abs() < 0.01);
    assert_eq!(dis_chip.inset, dis_only_chip.inset);
    let tree = dis_rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger a11y");
    assert!(has_state(node, "disabled"));
    assert!(!has_state(node, "invalid"));
    assert!(!has_state(node, "read-only"));
    press(&mut dis_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&dis_rt).as_deref(), Some("before"));
    press(&mut dis_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&dis_rt).as_deref(), Some("after"));

    // Disabled custom trigger receives disabled semantics and drops out of Tab order.
    let dis_custom_app = KitChipApp {
        custom_trigger: true,
        disabled: true,
        invalid: true,
        read_only: true,
        ..KitChipApp::default()
    };
    let mut dis_custom_rt = Runtime::new(dis_custom_app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    dis_custom_rt.frame(0.0);
    let custom = find_el(&dis_custom_rt, "custom-trigger");
    assert!(custom.disabled);
    assert!(!custom.focusable);
    let tree = dis_custom_rt.accessibility_json();
    let node = find_a11y(&tree, "custom-trigger").expect("custom trigger a11y");
    assert!(has_state(node, "disabled"));
    assert!(!has_state(node, "invalid"));
    assert!(!has_state(node, "read-only"));
    press(&mut dis_custom_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&dis_custom_rt).as_deref(), Some("before"));
    press(&mut dis_custom_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&dis_custom_rt).as_deref(), Some("after"));
}

#[test]
fn kit_custom_chip_renderers_receive_effective_read_only_and_remove_is_disabled() {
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
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut ProbeApp| &mut s.combo)
            .label("Tags")
            .width(260.0)
            .multiple(true)
            .disabled(s.disabled)
            .read_only(s.read_only)
            .selected(&s.selected);
        if s.use_inner {
            let seen = Rc::clone(&s.inner_seen);
            cb = cb.render_chip(move |st: ComboboxChipState<'_>| {
                seen.borrow_mut().push((st.disabled, st.read_only));
                text(st.label)
            });
        } else {
            let seen = Rc::clone(&s.with_seen);
            cb = cb.render_chip_with(
                move |st: ComboboxChipState<'_>, remove: ComboboxChipRemove| {
                    seen.borrow_mut().push((st.disabled, st.read_only, remove.is_disabled()));
                    let mut chip =
                        row().h(24.0).center_y().gap(4.0).child(text(st.label).a11y_hidden());
                    if !st.read_only {
                        chip = chip.child(
                            remove.bind(el().size(16.0, 16.0).child(text("×").a11y_hidden())),
                        );
                    }
                    chip
                },
            );
        }
        root(cb.build(&k, &mut layer), layer)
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
        let mut rt = Runtime::new(app, view, (480.0, 360.0), Env::new(true, 1.0));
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
fn kit_chip_backspace_delete_without_remove_handler_keeps_focus_and_is_silent() {
    struct NoRemoveApp {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        selected: Vec<String>,
    }
    fn view(s: &NoRemoveApp, _cx: &mut Cx<NoRemoveApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut NoRemoveApp| &mut s.combo)
            .label("Tags")
            .width(260.0)
            .multiple(true)
            .selected(&s.selected);
        root(cb.build(&k, &mut layer), layer)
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
    let mut rt = Runtime::new(app, view, (480.0, 360.0), Env::new(true, 1.0));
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
fn multi_combobox_plain_trigger_copy_and_chip_tab_stops() {
    let highlight = Color { r: 0.2, g: 0.8, b: 1.0, a: 1.0 };
    let app = KitChipApp {
        plain: true,
        invalid: true,
        read_only: true,
        ..KitChipApp::default()
    };
    let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    // Plain invalid read-only trigger drops shell fill/border/outline while keeping a11y states.
    let trig = find_el(&rt, "tags-value-trigger");
    assert_eq!(trig.fill.a, 0.0, "plain trigger must skip shell fill");
    assert_eq!(trig.border_color, None);
    assert!(outline_instances(&rt, "tags-value-trigger", k.c.danger.fg).is_empty());
    assert_eq!(outline_count(&rt, "tags-value-trigger"), 0);
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger a11y");
    assert!(has_state(node, "invalid") && has_state(node, "read-only"));

    // Focusing a plain trigger in a normal theme draws no focus outline; Cmd/Ctrl+C copies all labels.
    press(&mut rt, Key::Tab, Mods::default());
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-value-trigger"));
    assert_eq!(outline_count(&rt, "tags-value-trigger"), 0);
    press(&mut rt, Key::Command('c'), Mods::default());
    assert_eq!(rt.take_copy_request().expect("trigger copy").content().text(), "Alpha, Beta, Gamma");

    // Cmd/Ctrl+C on a focused chip copies only its label (read-only and editable); Cmd+Shift+C ignored.
    press(&mut rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tags-chip-gamma"));
    press(&mut rt, Key::Command('c'), Mods::default());
    assert_eq!(rt.take_copy_request().expect("chip copy").content().text(), "Gamma");
    press(&mut rt, Key::Home, Mods::default());
    press(&mut rt, Key::Command('c'), Mods { cmd: true, shift: true, ..Mods::default() });
    assert!(rt.take_copy_request().is_none());
    rt.update(|s, _| s.read_only = false);
    rt.frame(0.0);
    press(&mut rt, Key::Command('c'), Mods::CMD);
    assert_eq!(rt.take_copy_request().expect("editable chip copy").content().text(), "Alpha");
    assert_eq!(rt.state.selected, ["alpha", "beta", "gamma"]);

    // Plain trigger in forced-colours keeps the highlight focus ring without a shell border.
    rt.update(|s, tx| {
        s.forced = Some(highlight);
        tx.focus("tags-value-trigger", true);
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(find_el(&rt, "tags-value-trigger").border_color, None);
    assert!(!has_dashed_border(&rt, "tags-value-trigger", 2.0, 4.0, 3.0));
    assert_eq!(outline_instances(&rt, "tags-value-trigger", highlight).len(), 1);

    // Plain disabled trigger stays dimmed.
    rt.update(|s, tx| {
        s.forced = None;
        s.disabled = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert!((find_el(&rt, "tags-value-trigger").layer_opacity - 0.5).abs() < 0.01);

    // chip_tab_stops(true) visits every chip via Tab, and disabled skips all.
    let mut tab_rt = Runtime::new(
        KitChipApp { read_only: true, chip_tab_stops: true, ..KitChipApp::default() },
        kit_chip_view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    tab_rt.frame(0.0);
    for want in [
        "before",
        "tags-value-trigger",
        "tags-chip-alpha",
        "tags-chip-beta",
        "tags-chip-gamma",
        "after",
    ] {
        press(&mut tab_rt, Key::Tab, Mods::default());
        assert_eq!(focused_key(&tab_rt).as_deref(), Some(want));
    }
    tab_rt.update(|s, tx| {
        s.disabled = true;
        tx.blur();
    });
    tab_rt.frame(0.0);
    press(&mut tab_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&tab_rt).as_deref(), Some("before"));
    press(&mut tab_rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&tab_rt).as_deref(), Some("after"));
}

#[test]
fn multi_combobox_trigger_copy_ignores_current_label() {
    let app = KitChipApp { current_label: Some("3 selected"), ..KitChipApp::default() };
    let mut rt = Runtime::new(app, kit_chip_view, (480.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "tags-value-trigger").expect("trigger a11y");
    assert_eq!(node.get("value").and_then(|v| v.as_str()), Some("3 selected"));
    rt.update(|_, tx| { tx.focus("tags-value-trigger", true); tx.instant(); });
    rt.frame(0.0);
    press(&mut rt, Key::Command('c'), Mods::default());
    assert_eq!(rt.take_copy_request().expect("trigger copy").content().text(), "Alpha, Beta, Gamma");
}