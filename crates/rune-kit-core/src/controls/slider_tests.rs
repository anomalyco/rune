use rune::a11y::{Action, ActionData};
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use crate::Field;
use super::*;

struct Harness {
    value: f32,
    range: RangeInclusive<f32>,
    step: f32,
    disabled: bool,
    rtl: bool,
    reduced_motion: bool,
    hide_label: bool,
    value_text: Option<String>,
    size: ControlSize,
    width: f32,
    events: Vec<(f32, bool)>,
    tx_calls: u32,
}

impl Default for Harness {
    fn default() -> Self {
        Harness {
            value: 0.5,
            range: 0.0..=1.0,
            step: 0.0,
            disabled: false,
            rtl: false,
            reduced_motion: false,
            hide_label: false,
            value_text: None,
            size: ControlSize::Regular,
            width: 180.0,
            events: Vec::new(),
            tx_calls: 0,
        }
    }
}

fn view(s: &Harness, cx: &mut Cx<Harness>) -> El {
    cx.reduced_motion(s.reduced_motion);
    let k = Kit::neutral(true);
    let mut slider = Slider::new("slider", s.value)
        .range(s.range.clone())
        .step(s.step)
        .label("Volume")
        .control_size(s.size)
        .width(s.width)
        .disabled(s.disabled)
        .on_change_tx(|s: &mut Harness, v, done, tx| {
            s.value = v;
            s.events.push((v, done));
            s.tx_calls += 1;
            let _ = tx;
        });
    if s.hide_label {
        slider = slider.hide_label();
    }
    if let Some(vt) = &s.value_text {
        slider = slider.value_text(vt.clone());
    }
    let mut root = col().padding(20.0).child(slider.build(&k));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn mount(s: Harness) -> Runtime<Harness> {
    let mut rt = Runtime::new(s, view, (360.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt
}

fn rect_of(rt: &Runtime<Harness>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn press_key(rt: &mut Runtime<Harness>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn track_click_jumps_and_reports_done_on_release() {
    let mut rt = mount(Harness { value: 0.2, range: 0.0..=100.0, ..Default::default() });
    let r = rect_of(&rt, "slider");
    let y = r[1] + r[3] * 0.5;
    // Click near the right side of the track (away from the knob at 0.2).
    let target_x = r[0] + r[2] - 9.0;
    rt.pointer_down(target_x, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 100.0).abs() < 0.5, "down jumped to max: {}", rt.state.value);
    assert_eq!(rt.state.events.len(), 1);
    assert!(!rt.state.events[0].1, "down is not done yet");

    rt.pointer_up(target_x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.len(), 2);
    assert!(rt.state.events[1].1, "release commits with done=true");
    assert!((rt.state.events[1].0 - 100.0).abs() < 0.5);
}

#[test]
fn knob_drag_preserves_grab_offset_and_reports_live_vs_done() {
    let mut rt = mount(Harness { value: 0.5, ..Default::default() });
    let r = rect_of(&rt, "slider");
    let k = rect_of(&rt, "knob");
    let y = r[1] + r[3] * 0.5;
    // Press 5 pt right of knob center: must not jump on Down.
    let grab_x = k[0] + k[2] * 0.5 + 5.0;
    rt.pointer_down(grab_x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty(), "pressing the knob must not jump");
    assert_eq!(rt.state.value, 0.5);

    // Drag right by half the travel (81 pt): value should move to 1.0.
    let travel = r[2] - k[2];
    rt.pointer_move(grab_x + travel * 0.25, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 0.75).abs() < 0.01, "drag with grab offset: {}", rt.state.value);
    assert_eq!(rt.state.events.last().map(|e| e.1), Some(false), "move reports done=false");

    // Drag past the right bound clamps to max.
    rt.pointer_move(r[0] + r[2] + 80.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 1.0);
    assert_eq!(rt.state.events.last(), Some(&(1.0, false)));

    rt.pointer_up(r[0] + r[2] + 80.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 1.0);
    assert_eq!(rt.state.events.last(), Some(&(1.0, true)));
}

#[test]
fn escape_and_cancel_pointer_restore_pre_drag_value() {
    // Escape after track-press jump + move restores pre-drag value.
    let mut rt = mount(Harness { value: 0.5, ..Default::default() });
    let r = rect_of(&rt, "slider");
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + r[2] - 20.0, y);
    rt.pointer_move(r[0] + r[2] - 10.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.value > 0.8);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.value, 0.5, "Escape must restore pre-drag value");
    assert_eq!(rt.state.events.last(), Some(&(0.5, true)));
    rt.pointer_up(r[0] + r[2] - 10.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 0.5, "release after cancel must keep restored value");

    // Host/window pointer cancellation restores pre-drag value too.
    rt.pointer_down(r[0] + 15.0, y);
    rt.pointer_move(r[0] + 10.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.value < 0.2);
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 0.5, "cancel_pointer must restore pre-drag value");
}

#[test]
fn keyboard_stepping_page_and_home_end_work_for_stepped_and_continuous() {
    // Stepped slider: 160..=420 step 20.
    let mut rt = mount(Harness { value: 240.0, range: 160.0..=420.0, step: 20.0, ..Default::default() });
    rt.update(|_, tx| tx.focus("slider", true));
    rt.frame(0.0);

    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.value, 260.0);
    assert_eq!(rt.state.events.last(), Some(&(260.0, true)));

    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.value, 280.0);

    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.value, 260.0);

    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.value, 240.0);

    // PageUp steps +10 steps (+200 -> clamped at 420).
    press_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.value, 420.0);

    // PageDown steps -10 steps (-200 -> 220).
    press_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.value, 220.0);

    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.value, 160.0);

    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.value, 420.0);

    // Continuous slider (step = 0.0): keyboard steps by 1/20th of range (0.05 on 0..=1).
    let mut cont = mount(Harness { value: 0.5, range: 0.0..=1.0, step: 0.0, ..Default::default() });
    cont.update(|_, tx| tx.focus("slider", true));
    cont.frame(0.0);
    press_key(&mut cont, Key::Right);
    assert!((cont.state.value - 0.55).abs() < 1e-5, "1/20th step: {}", cont.state.value);
    press_key(&mut cont, Key::PageDown);
    assert!((cont.state.value - 0.05).abs() < 1e-5, "PageDown -10/20ths: {}", cont.state.value);
    press_key(&mut cont, Key::Home);
    assert_eq!(cont.state.value, 0.0);
    press_key(&mut cont, Key::End);
    assert_eq!(cont.state.value, 1.0);
}

#[test]
fn accesskit_set_value_increment_and_decrement_update_value() {
    // Continuous slider takes exact SetValue and steps by 1/20th.
    let mut rt = mount(Harness { value: 0.5, range: 0.0..=100.0, step: 0.0, value_text: Some("50%".into()), ..Default::default() });
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "slider").expect("slider a11y node");
    assert_eq!(node["role"], "slider");
    assert_eq!(node["name"], "Volume");
    assert_eq!(node["value"], "50%");
    assert_eq!(node["range"], rune::rune_json::json!([0.5, 0.0, 100.0, 5.0]));
    assert!(node["children"].is_null(), "decorative children must stay hidden: {node}");

    assert!(rt.accessibility_action("slider", Action::SetValue, Some(ActionData::NumericValue(37.25))));
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 37.25).abs() < 1e-4);
    assert_eq!(rt.state.events.last().map(|e| e.1), Some(true));

    assert!(rt.accessibility_action("slider", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 42.25).abs() < 1e-4);

    assert!(rt.accessibility_action("slider", Action::Decrement, None));
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 37.25).abs() < 1e-4);

    // Stepped slider snaps SetValue to its step grid and clamps out-of-range targets.
    let mut stepped = mount(Harness { value: 20.0, range: 0.0..=100.0, step: 10.0, ..Default::default() });
    assert!(stepped.accessibility_action("slider", Action::SetValue, Some(ActionData::NumericValue(46.0))));
    stepped.frame(1.0 / 60.0);
    assert_eq!(stepped.state.value, 50.0);
    assert!(stepped.accessibility_action("slider", Action::SetValue, Some(ActionData::NumericValue(999.0))));
    stepped.frame(1.0 / 60.0);
    assert_eq!(stepped.state.value, 100.0);
    assert!(!stepped.accessibility_action("slider", Action::SetValue, Some(ActionData::NumericValue(f64::NAN))));
    stepped.frame(1.0 / 60.0);
    assert_eq!(stepped.state.value, 100.0);
}

#[test]
fn disabled_slider_ignores_pointer_keyboard_and_assistive_actions() {
    let mut rt = mount(Harness { value: 0.4, disabled: true, ..Default::default() });
    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "slider").expect("disabled slider node");
    let states: Vec<_> = node["states"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(states.contains(&"disabled"), "expected disabled state: {node}");
    assert!(node["actions"].as_array().is_none_or(|a| a.is_empty()), "disabled slider exposes no actions: {node}");

    let r = rect_of(&rt, "slider");
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + r[2] - 10.0, y);
    rt.pointer_move(r[0] + 10.0, y);
    rt.pointer_up(r[0] + 10.0, y);
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus("slider", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::End);
    assert!(!rt.accessibility_action("slider", Action::Increment, None));
    assert!(!rt.accessibility_action("slider", Action::SetValue, Some(ActionData::NumericValue(0.9))));
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.value, 0.4);
    assert!(rt.state.events.is_empty());
}

#[test]
fn rtl_slider_mirrors_visuals_pointer_drag_and_keyboard_arrows() {
    let mut rt = mount(Harness { value: 0.0, range: 0.0..=100.0, step: 10.0, rtl: true, ..Default::default() });
    let r = rect_of(&rt, "slider");
    let k0 = rect_of(&rt, "knob");
    // At value == min in RTL, the knob sits at the right edge.
    assert!(((k0[0] + k0[2]) - (r[0] + r[2])).abs() < 1.0, "RTL min knob sits at right: knob={k0:?} slider={r:?}");

    // Focus and press Left: in RTL, Left raises the value.
    rt.update(|_, tx| tx.focus("slider", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.value, 10.0, "RTL Left raises value");
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.value, 0.0, "RTL Right lowers value");

    // Click near the left edge of the track: in RTL, left is max (100).
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + 9.0, y);
    rt.pointer_up(r[0] + 9.0, y);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 100.0, "RTL left edge maps to max");
    let k_max = rect_of(&rt, "knob");
    assert!((k_max[0] - r[0]).abs() < 1.0, "RTL max knob sits at left: knob={k_max:?} slider={r:?}");

    // Drag rightward from max lowers value; Escape cancels back to 100.
    rt.pointer_down(r[0] + 9.0, y);
    rt.pointer_move(r[0] + r[2] - 9.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 0.0, "dragging right in RTL lowers to min");
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.value, 100.0, "Escape in RTL restores pre-drag value");
}

#[test]
fn edge_ranges_non_finite_values_reduced_motion_and_sizes_stay_safe() {
    // Zero-span range never panics or emits NaN.
    let mut flat = mount(Harness { value: 5.0, range: 5.0..=5.0, ..Default::default() });
    let r = rect_of(&flat, "slider");
    flat.pointer_down(r[0] + r[2] - 5.0, r[1] + r[3] * 0.5);
    flat.pointer_move(r[0] + 5.0, r[1] + r[3] * 0.5);
    flat.pointer_up(r[0] + 5.0, r[1] + r[3] * 0.5);
    flat.frame(1.0 / 60.0);
    assert_eq!(flat.state.value, 5.0);
    flat.update(|_, tx| tx.focus("slider", true));
    flat.frame(0.0);
    press_key(&mut flat, Key::Right);
    assert_eq!(flat.state.value, 5.0);

    // Non-finite value and huge finite range stay finite.
    let mut nan_rt = mount(Harness { value: f32::NAN, range: 10.0..=20.0, ..Default::default() });
    assert!(rect_of(&nan_rt, "knob")[0].is_finite());
    nan_rt.update(|_, tx| tx.focus("slider", true));
    nan_rt.frame(0.0);
    press_key(&mut nan_rt, Key::Right);
    assert!(nan_rt.state.value.is_finite() && nan_rt.state.value > 10.0);

    let mut huge = mount(Harness { value: 0.0, range: -1e30..=1e30, ..Default::default() });
    huge.update(|_, tx| tx.focus("slider", true));
    huge.frame(0.0);
    press_key(&mut huge, Key::Right);
    assert!(huge.state.value.is_finite() && huge.state.value > 0.0);

    // Reduced motion lands track clicks and keyboard steps in one frame and idles when settled.
    let mut rm = mount(Harness { value: 0.0, reduced_motion: true, ..Default::default() });
    let r = rect_of(&rm, "slider");
    rm.pointer_down(r[0] + r[2] - 9.0, r[1] + r[3] * 0.5);
    rm.pointer_up(r[0] + r[2] - 9.0, r[1] + r[3] * 0.5);
    rm.frame(1.0 / 60.0);
    let k_after = rm.elements().into_iter().find(|e| e.key.as_deref() == Some("knob")).unwrap();
    assert!(((k_after.rect[0] + k_after.rect[2]) - (r[0] + r[2])).abs() < 1.0, "reduced motion lands at end in one frame");
    assert!(!k_after.moving, "knob position must not animate under reduced motion");
    rm.pointer_leave();
    for _ in 0..30 { rm.frame(1.0 / 60.0); }
    assert!(!rm.frame(1.0 / 60.0), "settled slider schedules no idle frames");

    // ControlSize scales hit height cleanly.
    for (size, expected_h) in [
        (ControlSize::Mini, 16.0),
        (ControlSize::Small, 20.0),
        (ControlSize::Regular, 24.0),
        (ControlSize::Large, 28.0),
        (ControlSize::ExtraLarge, 36.0),
    ] {
        let rt = mount(Harness { size, hide_label: true, ..Default::default() });
        assert_eq!(rect_of(&rt, "slider")[3], expected_h, "size {size:?}");
    }
}

#[test]
fn multiple_steps_in_one_frame_accumulate_and_forced_states_render() {
    let mut rt = mount(Harness { value: 20.0, range: 0.0..=100.0, step: 10.0, ..Default::default() });
    rt.update(|_, tx| tx.focus("slider", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 40.0, "two steps in one frame both apply");
    assert_eq!(rt.state.tx_calls, 2);

    fn states_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(Slider::new("s-rest", 0.5).label("Rest").state(State::Rest).build(&k))
            .child(Slider::new("s-hover", 0.5).label("Hover").state(State::Hover).build(&k))
            .child(Slider::new("s-pressed", 0.5).label("Pressed").state(State::Pressed).build(&k))
            .child(Slider::new("s-focus", 0.5).label("Focus").state(State::Focus).build(&k))
            .child(Slider::new("s-disabled", 0.5).label("Disabled").state(State::Disabled).build(&k))
    }
    let mut st = Runtime::new((), states_view, (300.0, 260.0), Env::new(true, 1.0));
    assert!(!st.frame(0.0), "static sliders schedule no idle animation");
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn rect_in<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn assert_near(actual: f32, expected: f32, label: &str) {
    assert!((actual - expected).abs() < 0.05, "{label}: got {actual}, expected {expected}");
}

#[test]
fn default_and_explicit_widths_preserve_exact_track_fill_and_knob_geometry() {
    // Default width stays 180 pt inside a wider column, with exact vertical centering and child rects.
    for (value, expected_fill_w, expected_knob_x) in [
        (0.0, 9.0, 0.0),
        (0.5, 90.0, 81.0),
        (1.0, 171.0, 162.0),
    ] {
        let rt = mount(Harness { value, hide_label: true, ..Default::default() });
        let s = rect_of(&rt, "slider");
        let t = rect_of(&rt, "track");
        let f = rect_of(&rt, "fill");
        let k = rect_of(&rt, "knob");
        assert_near(s[2], 180.0, "default slider width");
        assert_near(s[3], 24.0, "default slider height");
        assert_near(t[0] - s[0], 0.0, "track x");
        assert_near(t[1] - s[1], 10.0, "track y");
        assert_near(t[2], 180.0, "track w");
        assert_near(t[3], 4.0, "track h");
        assert_near(f[0] - s[0], 0.0, "fill x");
        assert_near(f[1] - s[1], 10.0, "fill y");
        assert_near(f[2], expected_fill_w, "fill w");
        assert_near(f[3], 4.0, "fill h");
        assert_near(k[0] - s[0], expected_knob_x, "knob x");
        assert_near(k[1] - s[1], 3.0, "knob y");
        assert_near(k[2], 18.0, "knob w");
        assert_near(k[3], 18.0, "knob h");
    }

    // Explicit width, narrow clamp to knob diameter, and NaN fallback to 180 pt.
    let explicit = mount(Harness { value: 0.5, width: 240.0, hide_label: true, ..Default::default() });
    assert_near(rect_of(&explicit, "slider")[2], 240.0, "explicit slider width");
    assert_near(rect_of(&explicit, "track")[2], 240.0, "explicit track width");
    assert_near(rect_of(&explicit, "fill")[2], 120.0, "explicit fill width");

    let narrow = mount(Harness { value: 0.5, width: 8.0, hide_label: true, ..Default::default() });
    assert_near(rect_of(&narrow, "slider")[2], 18.0, "clamped slider width");
    assert_near(rect_of(&narrow, "track")[2], 18.0, "clamped track width");
    assert_near(rect_of(&narrow, "fill")[2], 9.0, "clamped fill width");

    let nan_w = mount(Harness { value: 0.5, width: f32::NAN, hide_label: true, ..Default::default() });
    assert_near(rect_of(&nan_w, "slider")[2], 180.0, "NaN width falls back to 180");
}

#[test]
fn external_width_modifiers_keep_visuals_and_pointer_mapping_aligned() {
    // Repro from #3494: `.w_full()` on the built slider widens track, fill, knob, and pointer mapping together.
    fn full_view(v: &f32, _: &mut Cx<f32>) -> El {
        let k = Kit::neutral(true);
        col().key("root").w_full().px(16.0).child(
            Slider::new("range", *v)
                .range(0.0..=100.0)
                .label("Range")
                .hide_label()
                .on_change(|s: &mut f32, x, _| *s = x)
                .build(&k)
                .w_full(),
        )
    }
    let mut rt = Runtime::new(0.0f32, full_view, (568.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.016);
    let range = rect_in(&rt, "range");
    let track = rect_in(&rt, "track");
    let fill = rect_in(&rt, "fill");
    let knob = rect_in(&rt, "knob");
    assert_near(range[2], 536.0, "range w");
    assert_near(track[2], 536.0, "track w matches control");
    assert_near(fill[2], 9.0, "fill w at 0");
    assert_near(knob[0], range[0], "knob at start");

    let (mid_x, mid_y) = (track[0] + track[2] * 0.5, track[1] + track[3] * 0.5);
    rt.pointer_down(mid_x, mid_y);
    rt.pointer_up(mid_x, mid_y);
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
    assert!((rt.state - 50.0).abs() < 0.2, "click at track midpoint sets 50: got {}", rt.state);
    let fill_mid = rect_in(&rt, "fill");
    let knob_mid = rect_in(&rt, "knob");
    assert_near(fill_mid[2], 268.0, "fill w at midpoint");
    assert_near(knob_mid[0] + knob_mid[2] * 0.5, mid_x, "knob centered on midpoint");

    // `.w_frac(0.5)` and `.grow(1.0)` inside a row also keep visuals aligned.
    fn frac_and_grow_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(400.0)
            .gap(8.0)
            .child(Slider::new("half", 0.5).label("Half").hide_label().build(&k).w_frac(0.5))
            .child(
                row()
                    .w(400.0)
                    .gap(20.0)
                    .child(text("Label").w(80.0))
                    .child(Slider::new("grown", 0.25).label("Grown").hide_label().build(&k).grow(1.0)),
            )
    }
    let mut fg = Runtime::new((), frac_and_grow_view, (400.0, 120.0), Env::new(true, 1.0));
    fg.frame(0.016);
    let half_track = fg.elements().into_iter().find(|e| e.path.ends_with("/half/track")).unwrap().rect;
    assert_near(half_track[2], 200.0, "w_frac(0.5) track width");
    let grown_track = fg.elements().into_iter().find(|e| e.path.ends_with("/grown/track")).unwrap().rect;
    let grown_knob = fg.elements().into_iter().find(|e| e.path.ends_with("/grown/knob")).unwrap().rect;
    assert_near(grown_track[2], 300.0, "grow(1.0) track width");
    assert_near(grown_knob[0] - grown_track[0], 0.25 * (300.0 - 18.0), "grow(1.0) knob offset");
}

#[test]
fn fill_spans_columns_rows_fields_visible_labels_and_resizes_in_one_frame() {
    #[derive(Clone, Copy)]
    enum Host {
        Column(f32),
        UnstretchedColumn(f32),
        PaddedColumn { w: f32, pad: f32 },
        RowWithLabel { w: f32, label_w: f32, gap: f32 },
        FormField(f32),
    }

    struct Spec {
        value: f32,
        host: Host,
        visible_label: bool,
        width_after_fill: bool,
        width: Option<f32>,
        size: ControlSize,
        rtl: bool,
    }

    fn fill_view(s: &Spec, _: &mut Cx<Spec>) -> El {
        let k = Kit::neutral(true);
        let mut slider = Slider::new("range", s.value)
            .range(0.0..=100.0)
            .label("Volume")
            .control_size(s.size)
            .on_change(|st: &mut Spec, v, _| st.value = v);
        if !s.visible_label {
            slider = slider.hide_label();
        }
        if s.width_after_fill {
            slider = slider.fill();
            if let Some(w) = s.width {
                slider = slider.width(w);
            }
        } else {
            if let Some(w) = s.width {
                slider = slider.width(w);
            }
            slider = slider.fill();
        }
        let built = slider.build(&k);
        let mut root = match s.host {
            Host::Column(w) => col().key("host").w(w).child(built),
            Host::UnstretchedColumn(w) => col().key("host").w(w).items_start().child(built),
            Host::PaddedColumn { w, pad } => col().key("host").w(w).padding(pad).child(built),
            Host::RowWithLabel { w, label_w, gap } => row()
                .key("host")
                .w(w)
                .gap(gap)
                .center_y()
                .child(text("Volume").w(label_w))
                .child(built),
            Host::FormField(w) => col()
                .key("host")
                .w(w)
                .child(Field::new().label("Volume").control(built).build(&k)),
        };
        if s.rtl {
            root = root.dir(Direction::Rtl);
        }
        el().w_full().h_full().child(root)
    }

    let run = |spec: Spec| {
        let mut rt = Runtime::new(spec, fill_view, (800.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        rt
    };

    // `fill()` overrides `width()` regardless of call order.
    for width_after_fill in [false, true] {
        let rt = run(Spec {
            value: 50.0,
            host: Host::Column(420.0),
            visible_label: false,
            width_after_fill,
            width: Some(120.0),
            size: ControlSize::Regular,
            rtl: false,
        });
        assert_near(rect_in(&rt, "range")[2], 420.0, "fill overrides width");
        assert_near(rect_in(&rt, "track")[2], 420.0, "track matches filled width");
        assert_near(rect_in(&rt, "fill")[2], 210.0, "fill half of 420");
    }

    // Unstretched column, padded column, Field, horizontal row beside a label, and narrow clamp.
    let unstretched = run(Spec {
        value: 50.0,
        host: Host::UnstretchedColumn(420.0),
        visible_label: false,
        width_after_fill: false,
        width: None,
        size: ControlSize::Regular,
        rtl: false,
    });
    assert_near(rect_in(&unstretched, "track")[2], 420.0, "unstretched column");

    let padded = run(Spec {
        value: 50.0,
        host: Host::PaddedColumn { w: 420.0, pad: 16.0 },
        visible_label: false,
        width_after_fill: false,
        width: None,
        size: ControlSize::Regular,
        rtl: false,
    });
    assert_near(rect_in(&padded, "track")[2], 388.0, "padded column");

    let field = run(Spec {
        value: 50.0,
        host: Host::FormField(320.0),
        visible_label: false,
        width_after_fill: false,
        width: None,
        size: ControlSize::Regular,
        rtl: false,
    });
    assert_near(rect_in(&field, "track")[2], 320.0, "Field control");

    for visible_label in [false, true] {
        let in_row = run(Spec {
            value: 50.0,
            host: Host::RowWithLabel { w: 360.0, label_w: 80.0, gap: 12.0 },
            visible_label,
            width_after_fill: false,
            width: None,
            size: ControlSize::Regular,
            rtl: false,
        });
        let host = rect_in(&in_row, "host");
        let range = rect_in(&in_row, "range");
        let track = rect_in(&in_row, "track");
        assert_near(range[2], 268.0, "row remaining width");
        assert_near(track[2], 268.0, "row track width");
        assert!(range[0] + range[2] <= host[0] + host[2] + 0.5, "slider must not overflow row");
        if visible_label {
            assert_near(rect_in(&in_row, "range-field")[2], 268.0, "visible label field shrinks in row");
        }
    }

    let labeled_col = run(Spec {
        value: 25.0,
        host: Host::Column(460.0),
        visible_label: true,
        width_after_fill: false,
        width: None,
        size: ControlSize::Large,
        rtl: false,
    });
    assert_near(rect_in(&labeled_col, "range-field")[2], 460.0, "labeled field fills column");
    assert_near(rect_in(&labeled_col, "track")[2], 460.0, "labeled track fills column");
    // Large has knob_d = 20.0 -> travel = 440.0, fill_w = 10 + 0.25 * 440 = 120.
    assert_near(rect_in(&labeled_col, "fill")[2], 120.0, "Large fill width at 25%");
    assert_near(rect_in(&labeled_col, "knob")[0] - rect_in(&labeled_col, "range")[0], 110.0, "Large knob x at 25%");

    // All ControlSize variants align track, fill, and knob across a filled width.
    for (size, knob_d, bar_h) in [
        (ControlSize::Mini, 12.0, 3.0),
        (ControlSize::Small, 14.0, 4.0),
        (ControlSize::Regular, 18.0, 4.0),
        (ControlSize::Large, 20.0, 5.0),
        (ControlSize::ExtraLarge, 24.0, 6.0),
    ] {
        let sz = run(Spec {
            value: 25.0,
            host: Host::Column(400.0),
            visible_label: false,
            width_after_fill: false,
            width: None,
            size,
            rtl: false,
        });
        let r = rect_in(&sz, "range");
        let t = rect_in(&sz, "track");
        let f = rect_in(&sz, "fill");
        let k = rect_in(&sz, "knob");
        let travel = 400.0 - knob_d;
        assert_near(t[2], 400.0, "size track w");
        assert_near(t[3], bar_h, "size track h");
        assert_near(f[2], knob_d * 0.5 + 0.25 * travel, "size fill w");
        assert_near(k[0] - r[0], 0.25 * travel, "size knob x");
    }

    // Track click on a filled slider springs the knob smoothly and stops scheduling frames once settled.
    let mut anim = run(Spec {
        value: 0.0,
        host: Host::Column(400.0),
        visible_label: false,
        width_after_fill: false,
        width: None,
        size: ControlSize::Regular,
        rtl: false,
    });
    let ar = rect_in(&anim, "range");
    anim.pointer_down(ar[0] + ar[2] - 9.0, ar[1] + ar[3] * 0.5);
    anim.pointer_up(ar[0] + ar[2] - 9.0, ar[1] + ar[3] * 0.5);
    anim.frame(1.0 / 60.0);
    let mid_knob = anim.elements().into_iter().find(|e| e.key.as_deref() == Some("knob")).unwrap();
    assert!(mid_knob.moving, "track click springs knob across filled track");
    anim.pointer_leave();
    anim.settle_all();
    anim.frame(1.0 / 60.0);
    assert!(!anim.frame(1.0 / 60.0), "settled filled slider schedules no idle frames");

    let narrow = run(Spec {
        value: 50.0,
        host: Host::Column(10.0),
        visible_label: false,
        width_after_fill: false,
        width: None,
        size: ControlSize::Regular,
        rtl: false,
    });
    assert_near(rect_in(&narrow, "range")[2], 18.0, "narrow fill clamps to knob diameter");
    assert_near(rect_in(&narrow, "track")[2], 18.0, "narrow track clamps to knob diameter");

    // Parent resize updates track, fill, and knob on the same frame with zero lag.
    let mut dyn_rt = run(Spec {
        value: 50.0,
        host: Host::Column(300.0),
        visible_label: false,
        width_after_fill: false,
        width: None,
        size: ControlSize::Regular,
        rtl: false,
    });
    assert_near(rect_in(&dyn_rt, "track")[2], 300.0, "before resize");
    dyn_rt.update(|s, tx| {
        s.host = Host::Column(600.0);
        tx.instant();
    });
    dyn_rt.frame(1.0 / 60.0);
    let r = rect_in(&dyn_rt, "range");
    let t = rect_in(&dyn_rt, "track");
    let f = rect_in(&dyn_rt, "fill");
    let k = rect_in(&dyn_rt, "knob");
    assert_near(t[2], 600.0, "resized track width on first frame");
    assert_near(f[2], 300.0, "resized fill width on first frame");
    assert_near(k[0] + k[2] * 0.5, r[0] + 300.0, "resized knob center on first frame");

    // Dragging on the resized filled slider moves value proportionally across the full 600 pt travel.
    let y = r[1] + r[3] * 0.5;
    let grab_x = k[0] + k[2] * 0.5;
    let travel = r[2] - k[2];
    dyn_rt.pointer_down(grab_x, y);
    dyn_rt.pointer_move(grab_x + travel * 0.25, y);
    dyn_rt.pointer_up(grab_x + travel * 0.25, y);
    dyn_rt.frame(1.0 / 60.0);
    assert!((dyn_rt.state.value - 75.0).abs() < 0.2, "drag on 600 pt filled slider: {}", dyn_rt.state.value);

    // RTL with fill(): track spans full width, fill anchors at the right edge, and pointer clicks mirror cleanly.
    for (value, expected_fill_w) in [(0.0, 9.0), (50.0, 250.0), (100.0, 491.0)] {
        let rtl_rt = run(Spec {
            value,
            host: Host::Column(500.0),
            visible_label: false,
            width_after_fill: false,
            width: None,
            size: ControlSize::Regular,
            rtl: true,
        });
        let r = rect_in(&rtl_rt, "range");
        let t = rect_in(&rtl_rt, "track");
        let f = rect_in(&rtl_rt, "fill");
        assert_near(t[2], 500.0, "RTL filled track w");
        assert_near(f[2], expected_fill_w, "RTL filled fill w");
        assert_near(f[0] + f[2], r[0] + r[2], "RTL fill anchors to right edge");
    }

    let mut rtl_click = run(Spec {
        value: 0.0,
        host: Host::Column(500.0),
        visible_label: false,
        width_after_fill: false,
        width: None,
        size: ControlSize::Regular,
        rtl: true,
    });
    let r = rect_in(&rtl_click, "range");
    let travel = r[2] - 18.0;
    // Click 25% of travel inward from the right knob center -> value 25.0 in RTL.
    let click_x = (r[0] + r[2]) - (9.0 + 0.25 * travel);
    let click_y = r[1] + r[3] * 0.5;
    rtl_click.pointer_down(click_x, click_y);
    rtl_click.pointer_up(click_x, click_y);
    rtl_click.frame(1.0 / 60.0);
    rtl_click.settle_all();
    rtl_click.frame(1.0 / 60.0);
    assert!((rtl_click.state.value - 25.0).abs() < 0.2, "RTL filled click at 25%: {}", rtl_click.state.value);
    let k_rtl = rect_in(&rtl_click, "knob");
    assert_near(k_rtl[0] + k_rtl[2] * 0.5, click_x, "RTL filled knob centers on clicked point");
}
