use rune::a11y::{Action, ActionData};
use rune::{Color, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, SystemAccent, col};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CancelWire {
    None,
    AfterChange,
    BeforeChange,
    CancelOnly,
}

struct MixedHarness {
    /// Committed value: `None` means the edited items still have different values.
    committed: Option<f32>,
    /// Live drag preview value (`Some` during drag; `None` restores `committed`).
    preview: Option<f32>,
    /// Starting value passed to `Slider::new` when `mixed` is true.
    fallback_value: f32,
    range: RangeInclusive<f32>,
    step: f32,
    rtl: bool,
    disabled: bool,
    fill: bool,
    state: State,
    wire: CancelWire,
    events: Vec<(f32, bool)>,
    cancels: u32,
    cancel_tx_calls: u32,
}

impl Default for MixedHarness {
    fn default() -> Self {
        Self {
            committed: None,
            preview: None,
            fallback_value: 50.0,
            range: 0.0..=100.0,
            step: 0.0,
            rtl: false,
            disabled: false,
            fill: false,
            state: State::Rest,
            wire: CancelWire::AfterChange,
            events: Vec::new(),
            cancels: 0,
            cancel_tx_calls: 0,
        }
    }
}

impl MixedHarness {
    fn is_mixed(&self) -> bool {
        self.preview.is_none() && self.committed.is_none()
    }

    fn display_value(&self) -> f32 {
        self.preview.or(self.committed).unwrap_or(self.fallback_value)
    }
}

fn mixed_view(s: &MixedHarness, _: &mut Cx<MixedHarness>) -> El {
    let k = Kit::neutral(true);
    let mixed = s.is_mixed();
    let val = s.display_value();
    let value_text = if mixed { "Mixed".to_owned() } else { format!("{val:.0}%") };
    let mut slider = Slider::new("opacity", val)
        .range(s.range.clone())
        .step(s.step)
        .label("Opacity")
        .value_text(value_text)
        .mixed(mixed)
        .state(if s.disabled { State::Disabled } else { s.state });
    if s.fill {
        slider = slider.fill();
    }
    let change = |s: &mut MixedHarness, v: f32, done: bool| {
        assert!(v.is_finite(), "on_change must never receive non-finite value: {v}");
        s.events.push((v, done));
        if done {
            s.committed = Some(v);
            s.preview = None;
        } else {
            s.preview = Some(v);
        }
    };
    let cancel = |s: &mut MixedHarness, tx: &mut Tx| {
        s.preview = None;
        s.cancels += 1;
        s.cancel_tx_calls += 1;
        let _ = tx;
    };
    slider = match s.wire {
        CancelWire::None => slider.on_change(change),
        CancelWire::AfterChange => slider.on_change(change).on_cancel_tx(cancel),
        CancelWire::BeforeChange => slider.on_cancel_tx(cancel).on_change(change),
        CancelWire::CancelOnly => slider.on_cancel(|s: &mut MixedHarness| {
            s.preview = None;
            s.cancels += 1;
        }),
    };
    let mut root = col().w(320.0).padding(20.0).child(slider.build(&k));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn mount(s: MixedHarness) -> Runtime<MixedHarness> {
    let mut rt = Runtime::new(s, mixed_view, (360.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt
}

fn maybe_rect(rt: &Runtime<MixedHarness>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

fn rect_of(rt: &Runtime<MixedHarness>, key: &str) -> [f32; 4] {
    maybe_rect(rt, key).unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn press_key(rt: &mut Runtime<MixedHarness>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn assert_rect_near(actual: [f32; 4], expected: [f32; 4], label: &str) {
    for i in 0..4 {
        assert!(
            (actual[i] - expected[i]).abs() < 0.75,
            "{label}[{i}]: got {:?}, expected {:?}",
            actual,
            expected
        );
    }
}

#[test]
fn mixed_slider_draws_bare_rail_with_focus_ring_on_rail() {
    let k = Kit::neutral(true);
    let ring_border = k.c.border_focus.premul_srgb(1.0);
    let pink = Color { r: 1.0, g: 0.0, b: 0.5, a: 1.0 };
    let default_ring = pink.alpha(0.5).premul_srgb(1.0);

    let mut rt = mount(MixedHarness { fill: true, ..Default::default() });
    rt.set_tab_visits_controls(true);
    rt.set_system_accent(SystemAccent::new(pink, pink));
    rt.frame(1.0 / 60.0);

    // Mixed slider renders only the rail: no fill and no knob, same hit height and filled width.
    let s = rect_of(&rt, "opacity");
    let t = rect_of(&rt, "track");
    assert!(maybe_rect(&rt, "fill").is_none(), "mixed slider must omit fill");
    assert!(maybe_rect(&rt, "knob").is_none(), "mixed slider must omit knob");
    assert!((s[2] - 320.0).abs() < 0.5 && (s[3] - 24.0).abs() < 0.5, "slider rect: {s:?}");
    assert!((t[2] - s[2]).abs() < 0.5 && (t[3] - 4.0).abs() < 0.5, "track rect: {t:?}");

    // Keyboard focus puts the kit focus ring around the rail (2pt width + 2pt offset = 4pt outset)
    // and never triggers the default system ring.
    press_key(&mut rt, Key::Tab);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("opacity") && e.focused), "Tab focused opacity");
    assert!(!rt.instances.iter().any(|i| i.border == default_ring), "must not draw default ring");
    let find_ring = |rt: &Runtime<MixedHarness>| -> [f32; 4] {
        rt.instances
            .iter()
            .find(|i| i.fill == [0.0; 4] && i.border == ring_border)
            .map(|i| i.rect)
            .unwrap_or_else(|| panic!("missing ring {ring_border:?} in {:?}", rt.instances.iter().map(|i| (i.rect, i.fill, i.border, i.params)).collect::<Vec<_>>()))
    };
    assert_rect_near(find_ring(&rt), [t[0] - 4.0, t[1] - 4.0, t[2] + 8.0, t[3] + 8.0], "live focus ring on rail");

    // Forced State::Focus also outlines the rail.
    let forced = mount(MixedHarness { state: State::Focus, ..Default::default() });
    let ft = rect_of(&forced, "track");
    assert_rect_near(find_ring(&forced), [ft[0] - 4.0, ft[1] - 4.0, ft[2] + 8.0, ft[3] + 8.0], "forced focus ring on rail");

    // Leaving mixed mode mounts fill + knob and moves the focus ring onto the knob.
    rt.update(|s, tx| {
        s.committed = Some(50.0);
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0);
    assert!(maybe_rect(&rt, "fill").is_some());
    let kb = rect_of(&rt, "knob");
    assert_rect_near(find_ring(&rt), [kb[0] - 4.0, kb[1] - 4.0, kb[2] + 8.0, kb[3] + 8.0], "focus ring moved to knob");

    // Forced mixed states render and schedule zero idle animation frames.
    fn states_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(Slider::new("m-rest", 0.5).mixed(true).state(State::Rest).build(&k))
            .child(Slider::new("m-hover", 0.5).mixed(true).state(State::Hover).build(&k))
            .child(Slider::new("m-pressed", 0.5).mixed(true).state(State::Pressed).build(&k))
            .child(Slider::new("m-focus", 0.5).mixed(true).state(State::Focus).build(&k))
            .child(Slider::new("m-disabled", 0.5).mixed(true).state(State::Disabled).build(&k))
    }
    let mut st = Runtime::new((), states_view, (300.0, 220.0), Env::new(true, 1.0));
    assert!(!st.frame(0.0), "static mixed sliders schedule no idle animation");
}

#[test]
fn mixed_pointer_press_jumps_anywhere_and_keeps_zero_grab_offset_after_rebuild() {
    // Press right inside where a knob for fallback_value=50.0 would sit (5pt off center):
    // because the slider is mixed, it must jump straight to the pointer's value with no grab offset.
    for rtl in [false, true] {
        let mut rt = mount(MixedHarness { fallback_value: 50.0, rtl, ..Default::default() });
        let r = rect_of(&rt, "opacity");
        let y = r[1] + r[3] * 0.5;
        let travel = r[2] - 18.0;
        let mid_x = r[0] + 9.0 + 0.5 * travel;
        let press_x = mid_x + 5.0; // within the invisible knob's grab radius!
        let expected_press = if rtl {
            ((r[0] + r[2] - press_x - 9.0) / travel * 100.0).clamp(0.0, 100.0)
        } else {
            ((press_x - r[0] - 9.0) / travel * 100.0).clamp(0.0, 100.0)
        };

        rt.pointer_down(press_x, y);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.is_mixed(), "view rebuilt with mixed(false) during drag");
        assert!(maybe_rect(&rt, "knob").is_some(), "knob appears during drag preview");
        assert_eq!(rt.state.events.len(), 1, "press near fallback value still jumps");
        assert!(!rt.state.events[0].1, "down reports done=false");
        assert!(
            (rt.state.events[0].0 - expected_press).abs() < 0.5,
            "rtl={rtl}: jumped to pointer value {}, got {}",
            expected_press,
            rt.state.events[0].0
        );

        // Dragging further after rebuild with mixed(false) must keep zero grab offset.
        let drag_x = r[0] + 9.0 + 0.75 * travel;
        let expected_drag = if rtl { 25.0 } else { 75.0 };
        rt.pointer_move(drag_x, y);
        rt.frame(1.0 / 60.0);
        let last = *rt.state.events.last().unwrap();
        assert!(!last.1);
        assert!(
            (last.0 - expected_drag).abs() < 0.5,
            "rtl={rtl}: move keeps zero grab offset: expected {expected_drag}, got {}",
            last.0
        );

        rt.pointer_up(drag_x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.cancels, 0);
        let commit = *rt.state.events.last().unwrap();
        assert!(commit.1, "release commits done=true");
        assert!((commit.0 - expected_drag).abs() < 0.5);
        assert_eq!(rt.state.committed, Some(commit.0));
    }
}

#[test]
fn on_cancel_replaces_cancel_on_change_for_mixed_and_non_mixed_sliders() {
    // Mixed slider: Escape and cancel_pointer after rebuilding with mixed(false) call on_cancel
    // instead of on_change, restoring the mixed state for both builder call orders.
    for wire in [CancelWire::AfterChange, CancelWire::BeforeChange] {
        let mut rt = mount(MixedHarness { wire, ..Default::default() });
        let r = rect_of(&rt, "opacity");
        let y = r[1] + r[3] * 0.5;

        // Escape cancels drag.
        rt.pointer_down(r[0] + r[2] - 20.0, y);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.is_mixed());
        let events_before_cancel = rt.state.events.len();
        press_key(&mut rt, Key::Escape);
        assert!(rt.state.is_mixed(), "on_cancel restored mixed state on Escape");
        assert_eq!(rt.state.committed, None);
        assert_eq!(rt.state.cancels, 1);
        assert_eq!(rt.state.cancel_tx_calls, 1);
        assert_eq!(rt.state.events.len(), events_before_cancel, "on_cancel replaces on_change");
        assert!(maybe_rect(&rt, "knob").is_none());
        rt.pointer_up(r[0] + r[2] - 20.0, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.is_mixed(), "release after Escape stays cancelled");

        // Lost pointer cancels drag too.
        rt.pointer_down(r[0] + 20.0, y);
        rt.pointer_move(r[0] + 40.0, y);
        rt.frame(1.0 / 60.0);
        let events_before_cancel = rt.state.events.len();
        rt.cancel_pointer();
        rt.frame(1.0 / 60.0);
        assert!(rt.state.is_mixed(), "on_cancel restored mixed state on cancel_pointer");
        assert_eq!(rt.state.cancels, 2);
        assert_eq!(rt.state.events.len(), events_before_cancel, "on_cancel replaces on_change");
    }

    // Non-mixed slider WITH on_cancel: Escape and cancel_pointer call on_cancel instead of
    // on_change(pre, true), letting apps distinguish cancel from releasing on the starting value.
    let mut non_mixed = mount(MixedHarness {
        committed: Some(40.0),
        wire: CancelWire::AfterChange,
        ..Default::default()
    });
    let r = rect_of(&non_mixed, "opacity");
    let y = r[1] + r[3] * 0.5;
    non_mixed.pointer_down(r[0] + r[2] - 15.0, y);
    non_mixed.pointer_move(r[0] + r[2] - 10.0, y);
    non_mixed.frame(1.0 / 60.0);
    assert!(non_mixed.state.preview.is_some());
    let events_before = non_mixed.state.events.len();
    press_key(&mut non_mixed, Key::Escape);
    assert_eq!(non_mixed.state.cancels, 1);
    assert_eq!(non_mixed.state.committed, Some(40.0));
    assert_eq!(non_mixed.state.preview, None);
    assert_eq!(non_mixed.state.events.len(), events_before, "non-mixed on_cancel suppresses on_change(pre, true)");
    non_mixed.pointer_up(r[0] + r[2] - 10.0, y);
    non_mixed.frame(1.0 / 60.0);

    // Mixed slider WITHOUT on_cancel: Escape never emits NaN or a bogus done=true commit.
    let mut no_cancel = mount(MixedHarness { wire: CancelWire::None, ..Default::default() });
    let r = rect_of(&no_cancel, "opacity");
    let y = r[1] + r[3] * 0.5;
    no_cancel.pointer_down(r[0] + r[2] - 15.0, y);
    no_cancel.frame(1.0 / 60.0);
    let events_before = no_cancel.state.events.len();
    press_key(&mut no_cancel, Key::Escape);
    assert_eq!(no_cancel.state.events.len(), events_before, "mixed without on_cancel emits nothing on cancel");
    assert_eq!(no_cancel.state.committed, None, "no bogus value committed");

    // Slider with ONLY on_cancel (no on_change): Escape still invokes on_cancel cleanly.
    let mut cancel_only = mount(MixedHarness { wire: CancelWire::CancelOnly, ..Default::default() });
    let r = rect_of(&cancel_only, "opacity");
    let y = r[1] + r[3] * 0.5;
    cancel_only.pointer_down(r[0] + 40.0, y);
    cancel_only.frame(1.0 / 60.0);
    press_key(&mut cancel_only, Key::Escape);
    assert_eq!(cancel_only.state.cancels, 1);
    assert!(cancel_only.state.events.is_empty());
}

#[test]
fn mixed_slider_keyboard_a11y_web_mirror_and_disabled_semantics() {
    // AccessKit tree + JSON + web mirror omit numeric value while keeping bounds, step, and "Mixed".
    let mut rt = mount(MixedHarness { fallback_value: 50.0, step: 5.0, ..Default::default() });
    let ak_tree = rt.accessibility_tree();
    let (_, ak_node) = ak_tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("opacity"))
        .expect("AccessKit opacity node");
    assert_eq!(ak_node.numeric_value(), None, "mixed slider must not expose numeric_value");
    assert_eq!(ak_node.min_numeric_value(), Some(0.0));
    assert_eq!(ak_node.max_numeric_value(), Some(100.0));
    assert_eq!(ak_node.numeric_value_step(), Some(5.0));
    assert_eq!(ak_node.value(), Some("Mixed"));
    assert!(ak_node.supports_action(Action::Focus));
    assert!(ak_node.supports_action(Action::Increment));
    assert!(ak_node.supports_action(Action::Decrement));
    assert!(ak_node.supports_action(Action::SetValue));

    let json = rt.accessibility_json();
    let dumped = find_a11y(&json, "opacity").expect("dumped opacity node");
    assert_eq!(dumped["value"], "Mixed");
    assert_eq!(dumped["range"], rune::rune_json::json!([null, 0.0, 100.0, 5.0]));

    let web_items: Vec<rune::rune_json::Value> = rune::rune_json::parse_owned(&rt.a11y_json()).expect("web a11y_json").into_array().expect("json array");
    let web_slider = web_items
        .iter()
        .find(|v| v.get("o") == Some(&rune::rune_json::json!("slider")) && v["t"] == "Opacity")
        .expect("web mirror slider");
    assert_eq!(web_slider.get("rg"), None, "web mirror omits aria-valuenow/min/max when mixed");
    assert_eq!(web_slider["vt"], "Mixed", "web mirror preserves aria-valuetext");

    // Keyboard Right steps from Slider::new's starting value (50 -> 55), exiting mixed mode.
    rt.update(|_, tx| tx.focus("opacity", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.committed, Some(55.0));
    assert_eq!(rt.state.events.last(), Some(&(55.0, true)));
    let ak_after = rt.accessibility_tree();
    let (_, ak_node) = ak_after
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("opacity"))
        .expect("AccessKit opacity node");
    assert_eq!(ak_node.numeric_value(), Some(55.0));
    assert_eq!(ak_node.value(), Some("55%"));

    // Home, End, and assistive SetValue/Increment/Decrement all work from mixed state.
    let mut kbd_bounds = mount(MixedHarness { fallback_value: f32::NAN, step: 10.0, ..Default::default() });
    kbd_bounds.update(|_, tx| tx.focus("opacity", true));
    kbd_bounds.frame(0.0);
    press_key(&mut kbd_bounds, Key::Right);
    assert_eq!(kbd_bounds.state.committed, Some(10.0), "NaN starting value steps from min");

    let mut home_rt = mount(MixedHarness { fallback_value: 50.0, step: 10.0, ..Default::default() });
    home_rt.update(|_, tx| tx.focus("opacity", true));
    home_rt.frame(0.0);
    press_key(&mut home_rt, Key::Home);
    assert_eq!(home_rt.state.committed, Some(0.0));

    let mut end_rt = mount(MixedHarness { fallback_value: 50.0, step: 10.0, ..Default::default() });
    end_rt.update(|_, tx| tx.focus("opacity", true));
    end_rt.frame(0.0);
    press_key(&mut end_rt, Key::End);
    assert_eq!(end_rt.state.committed, Some(100.0));

    let mut a11y_set = mount(MixedHarness { fallback_value: 50.0, step: 5.0, ..Default::default() });
    assert!(a11y_set.accessibility_action("opacity", Action::SetValue, Some(ActionData::NumericValue(73.0))));
    a11y_set.frame(1.0 / 60.0);
    assert_eq!(a11y_set.state.committed, Some(75.0));

    let mut a11y_inc = mount(MixedHarness { fallback_value: 50.0, step: 5.0, ..Default::default() });
    assert!(a11y_inc.accessibility_action("opacity", Action::Increment, None));
    a11y_inc.frame(1.0 / 60.0);
    assert_eq!(a11y_inc.state.committed, Some(55.0));

    let mut a11y_dec = mount(MixedHarness { fallback_value: 50.0, step: 5.0, ..Default::default() });
    assert!(a11y_dec.accessibility_action("opacity", Action::Decrement, None));
    a11y_dec.frame(1.0 / 60.0);
    assert_eq!(a11y_dec.state.committed, Some(45.0));

    // Disabled mixed slider ignores pointer, keyboard, cancel, and assistive actions.
    let mut dis = mount(MixedHarness { disabled: true, ..Default::default() });
    let r = rect_of(&dis, "opacity");
    let y = r[1] + r[3] * 0.5;
    dis.pointer_down(r[0] + r[2] * 0.5, y);
    dis.pointer_move(r[0] + r[2] - 10.0, y);
    press_key(&mut dis, Key::Escape);
    dis.pointer_up(r[0] + r[2] - 10.0, y);
    dis.frame(1.0 / 60.0);
    assert!(!dis.accessibility_action("opacity", Action::Increment, None));
    assert!(!dis.accessibility_action("opacity", Action::SetValue, Some(ActionData::NumericValue(25.0))));
    dis.frame(1.0 / 60.0);
    assert!(dis.state.events.is_empty());
    assert_eq!(dis.state.cancels, 0);
    assert!(dis.state.is_mixed());
}
