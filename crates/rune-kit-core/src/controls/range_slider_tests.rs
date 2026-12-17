use rune::a11y::{Action, ActionData};
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col, el, row, text};

use super::*;
use crate::Field;

struct Harness {
    low: f32,
    high: f32,
    range: RangeInclusive<f32>,
    step: f32,
    min_gap: f32,
    disabled: bool,
    rtl: bool,
    reduced_motion: bool,
    hide_label: bool,
    low_label: Option<String>,
    high_label: Option<String>,
    low_value_text: Option<String>,
    high_value_text: Option<String>,
    size: ControlSize,
    width: f32,
    fill: bool,
    events: Vec<(RangeHandle, f32, bool)>,
    tx_calls: u32,
}

impl Default for Harness {
    fn default() -> Self {
        Harness {
            low: 20.0,
            high: 80.0,
            range: 0.0..=100.0,
            step: 0.0,
            min_gap: 0.0,
            disabled: false,
            rtl: false,
            reduced_motion: false,
            hide_label: false,
            low_label: Some("Low clip".into()),
            high_label: Some("High clip".into()),
            low_value_text: None,
            high_value_text: None,
            size: ControlSize::Regular,
            width: 180.0,
            fill: false,
            events: Vec::new(),
            tx_calls: 0,
        }
    }
}

fn view(s: &Harness, cx: &mut Cx<Harness>) -> El {
    cx.reduced_motion(s.reduced_motion);
    let k = Kit::neutral(true);
    let mut slider = RangeSlider::new("clip", s.low, s.high)
        .range(s.range.clone())
        .step(s.step)
        .min_gap(s.min_gap)
        .label("Clip")
        .control_size(s.size)
        .width(s.width)
        .disabled(s.disabled)
        .on_change_tx(|s: &mut Harness, handle, v, done, tx| {
            match handle {
                RangeHandle::Low => s.low = v,
                RangeHandle::High => s.high = v,
            }
            s.events.push((handle, v, done));
            s.tx_calls += 1;
            let _ = tx;
        });
    if s.fill {
        slider = slider.fill();
    }
    if s.hide_label {
        slider = slider.hide_label();
    }
    if let Some(l) = &s.low_label {
        slider = slider.low_label(l.clone());
    }
    if let Some(l) = &s.high_label {
        slider = slider.high_label(l.clone());
    }
    if let Some(vt) = &s.low_value_text {
        slider = slider.low_value_text(vt.clone());
    }
    if let Some(vt) = &s.high_value_text {
        slider = slider.high_value_text(vt.clone());
    }
    let mut root = col().w(360.0).padding(20.0).child(slider.build(&k));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn mount(s: Harness) -> Runtime<Harness> {
    let mut rt = Runtime::new(s, view, (400.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt
}

fn rect_in<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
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

fn assert_near(actual: f32, expected: f32, label: &str) {
    assert!((actual - expected).abs() < 0.1, "{label}: got {actual}, expected {expected}");
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn geometry_spans_fill_between_knob_centers_across_positions_and_sizes() {
    for (low, high) in [
        (0.0, 0.0),
        (0.0, 100.0),
        (20.0, 80.0),
        (50.0, 50.0),
        (100.0, 100.0),
        (5.0, 15.0),
        (85.0, 95.0),
    ] {
        let rt = mount(Harness { low, high, hide_label: true, ..Default::default() });
        let r = rect_in(&rt, "clip");
        let t = rect_in(&rt, "track");
        let f = rect_in(&rt, "fill");
        let lk = rect_in(&rt, "low-knob");
        let hk = rect_in(&rt, "high-knob");
        let ls = rect_in(&rt, "clip-low");
        let hs = rect_in(&rt, "clip-high");
        let travel = 180.0 - 18.0;
        let fl = low / 100.0;
        let fh = high / 100.0;
        let mid = 0.5 * (fl + fh);
        assert_near(r[2], 180.0, "default width");
        assert_near(r[3], 24.0, "default height");
        assert_near(t[0] - r[0], 0.0, "track x");
        assert_near(t[2], 180.0, "track w");
        assert_near(t[3], 4.0, "track h");
        assert_near(lk[0] - r[0], fl * travel, &format!("low knob x ({low}..{high})"));
        assert_near(hk[0] - r[0], fh * travel, &format!("high knob x ({low}..{high})"));
        assert_near(lk[1] - r[1], 3.0, "low knob y");
        assert_near(hk[1] - r[1], 3.0, "high knob y");
        let low_cx = lk[0] + lk[2] * 0.5;
        let high_cx = hk[0] + hk[2] * 0.5;
        assert_near(f[0], low_cx, &format!("fill starts at low center ({low}..{high})"));
        assert_near(f[0] + f[2], high_cx, &format!("fill ends at high center ({low}..{high})"));
        let mid_x = r[0] + 9.0 + mid * travel;
        assert_near(ls[0], r[0], "low side starts at rail start");
        assert_near(ls[0] + ls[2], mid_x, &format!("low side ends at midpoint ({low}..{high})"));
        assert_near(hs[0], mid_x, &format!("high side starts at midpoint ({low}..{high})"));
        assert_near(hs[0] + hs[2], r[0] + r[2], "high side ends at rail end");
    }

    for (size, expected_h, knob_d, bar_h) in [
        (ControlSize::Mini, 16.0, 12.0, 3.0),
        (ControlSize::Small, 20.0, 14.0, 4.0),
        (ControlSize::Regular, 24.0, 18.0, 4.0),
        (ControlSize::Large, 28.0, 20.0, 5.0),
        (ControlSize::ExtraLarge, 36.0, 24.0, 6.0),
    ] {
        let rt = mount(Harness { low: 25.0, high: 75.0, size, width: 240.0, hide_label: true, ..Default::default() });
        let r = rect_in(&rt, "clip");
        let t = rect_in(&rt, "track");
        let lk = rect_in(&rt, "low-knob");
        let hk = rect_in(&rt, "high-knob");
        let travel = 240.0 - knob_d;
        assert_near(r[2], 240.0, "explicit width");
        assert_near(r[3], expected_h, "size hit height");
        assert_near(t[3], bar_h, "size bar height");
        assert_near(lk[2], knob_d, "size knob diameter");
        assert_near(lk[0] - r[0], 0.25 * travel, "size low knob x");
        assert_near(hk[0] - r[0], 0.75 * travel, "size high knob x");
    }
}

#[test]
fn midpoint_split_targets_each_side_and_handles_resizing_sides_on_drag() {
    // Handles at 10 and 90 -> midpoint at 50.
    let mut rt = mount(Harness { low: 10.0, high: 90.0, ..Default::default() });
    let r = rect_in(&rt, "clip");
    let y = r[1] + r[3] * 0.5;
    let travel = r[2] - 18.0;
    let x_at = |pct: f32| r[0] + 9.0 + (pct / 100.0) * travel;

    // Press just right of midpoint (54%): targets High, jumps to ~54% (shifting High's left edge!).
    // Then move to 58%: must land at ~58% without jumping from the resized side width.
    let hk_before = rect_in(&rt, "high-knob")[0];
    let lk_before = rect_in(&rt, "low-knob")[0];
    rt.pointer_down(x_at(54.0), y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.low, 10.0, "high side press leaves low untouched");
    assert!((rt.state.high - 54.0).abs() < 0.6, "high jumped to ~54: {}", rt.state.high);
    assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::High, false)));
    // On intermediate spring frame, low knob stays stationary while high moves.
    assert_near(rect_in(&rt, "low-knob")[0], lk_before, "unmoved low knob does not shift during high jump");
    assert_ne!(rect_in(&rt, "high-knob")[0], hk_before);

    rt.pointer_move(x_at(58.0), y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.high - 58.0).abs() < 0.6, "first move after high-side resize lands at ~58: {}", rt.state.high);
    assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::High, false)));

    rt.pointer_up(x_at(58.0), y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.high - 58.0).abs() < 0.6);
    assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::High, true)));

    // Now handles are 10 and ~58 -> midpoint ~34. Press just left of midpoint (30%) -> moves Low,
    // resizing Low's side; subsequent Move to 26% must land at ~26%.
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x_at(30.0), y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.low - 30.0).abs() < 0.6, "low jumped to ~30: {}", rt.state.low);
    rt.pointer_move(x_at(26.0), y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.low - 26.0).abs() < 0.6, "first move after low-side resize lands at ~26: {}", rt.state.low);
    rt.pointer_up(x_at(26.0), y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::Low, true)));
}

#[test]
fn coincident_handles_split_at_middle_and_knob_drag_preserves_grab_offset() {
    // Both handles meet at 50: left half of knob drags Low left, right half drags High right.
    let mut rt = mount(Harness { low: 50.0, high: 50.0, ..Default::default() });
    let r = rect_in(&rt, "clip");
    let lk = rect_in(&rt, "low-knob");
    let y = r[1] + r[3] * 0.5;
    let center_x = lk[0] + lk[2] * 0.5;
    let travel = r[2] - lk[2];

    // Grab 3 pt left of center -> targets Low knob without jumping on Down.
    rt.pointer_down(center_x - 3.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty(), "pressing low knob does not jump");
    rt.pointer_move(center_x - 3.0 - travel * 0.25, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.low - 25.0).abs() < 0.5, "low dragged with grab offset: {}", rt.state.low);
    assert_eq!(rt.state.high, 50.0);
    rt.pointer_up(center_x - 3.0 - travel * 0.25, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::Low, true)));

    // Reset to coincident at 50; grab 3 pt right of center -> targets High knob without jumping.
    let mut rt2 = mount(Harness { low: 50.0, high: 50.0, ..Default::default() });
    rt2.pointer_down(center_x + 3.0, y);
    rt2.frame(1.0 / 60.0);
    assert!(rt2.state.events.is_empty(), "pressing high knob does not jump");
    rt2.pointer_move(center_x + 3.0 + travel * 0.25, y);
    rt2.frame(1.0 / 60.0);
    assert!((rt2.state.high - 75.0).abs() < 0.5, "high dragged with grab offset: {}", rt2.state.high);
    assert_eq!(rt2.state.low, 50.0);
    rt2.pointer_up(center_x + 3.0 + travel * 0.25, y);
    rt2.frame(1.0 / 60.0);
    assert_eq!(rt2.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::High, true)));

    // Both handles at min (0, 0): right half still reaches High so it is never trapped.
    let mut at_min = mount(Harness { low: 0.0, high: 0.0, ..Default::default() });
    let mr = rect_in(&at_min, "clip");
    let my = mr[1] + mr[3] * 0.5;
    at_min.pointer_down(mr[0] + 12.0, my);
    at_min.pointer_move(mr[0] + mr[2] * 0.5, my);
    at_min.pointer_up(mr[0] + mr[2] * 0.5, my);
    at_min.frame(1.0 / 60.0);
    assert!(at_min.state.high > 40.0, "high handle escapes when both meet at min: {}", at_min.state.high);
    assert_eq!(at_min.state.low, 0.0);

    // Both handles at max (100, 100): left half still reaches Low so it is never trapped.
    let mut at_max = mount(Harness { low: 100.0, high: 100.0, ..Default::default() });
    let xr = rect_in(&at_max, "clip");
    let xy = xr[1] + xr[3] * 0.5;
    at_max.pointer_down(xr[0] + xr[2] - 12.0, xy);
    at_max.pointer_move(xr[0] + xr[2] * 0.5, xy);
    at_max.pointer_up(xr[0] + xr[2] * 0.5, xy);
    at_max.frame(1.0 / 60.0);
    assert!(at_max.state.low < 60.0, "low handle escapes when both meet at max: {}", at_max.state.low);
    assert_eq!(at_max.state.high, 100.0);
}

#[test]
fn min_gap_stops_handles_for_drag_step_and_escape_cancel_restores() {
    // Continuous + min_gap: Low stops at high - min_gap, High stops at low + min_gap.
    let mut rt = mount(Harness { low: 20.0, high: 60.0, min_gap: 10.0, ..Default::default() });
    let r = rect_in(&rt, "clip");
    let lk = rect_in(&rt, "low-knob");
    let y = r[1] + r[3] * 0.5;
    // Drag Low far past High -> clamps at 50.0.
    rt.pointer_down(lk[0] + lk[2] * 0.5, y);
    rt.pointer_move(r[0] + r[2] + 50.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.low, 50.0, "low stops min_gap short of high");
    // Escape cancels and restores pre-drag value (20.0) with done=true.
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.low, 20.0, "Escape restores pre-drag low");
    assert_eq!(rt.state.events.last(), Some(&(RangeHandle::Low, 20.0, true)));
    rt.pointer_up(r[0] + r[2] + 50.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.low, 20.0);

    // Drag High far below Low -> clamps at 30.0; cancel_pointer restores 60.0.
    let hk = rect_in(&rt, "high-knob");
    rt.pointer_down(hk[0] + hk[2] * 0.5, y);
    rt.pointer_move(r[0] - 50.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.high, 30.0, "high stops min_gap above low");
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.high, 60.0, "cancel_pointer restores pre-drag high");
    assert_eq!(rt.state.events.last(), Some(&(RangeHandle::High, 60.0, true)));

    // Stepped where min_gap is not a multiple of step (step=10, min_gap=5, high=50 -> low max step is 40).
    let mut stepped = mount(Harness { low: 20.0, high: 50.0, step: 10.0, min_gap: 5.0, ..Default::default() });
    let sr = rect_in(&stepped, "clip");
    let slk = rect_in(&stepped, "low-knob");
    let sy = sr[1] + sr[3] * 0.5;
    stepped.pointer_down(slk[0] + slk[2] * 0.5, sy);
    stepped.pointer_move(sr[0] + sr[2], sy);
    stepped.pointer_up(sr[0] + sr[2], sy);
    stepped.frame(1.0 / 60.0);
    assert_eq!(stepped.state.low, 40.0, "stepped drag never rounds past min_gap");

    // Step=0.1, min_gap=0.5 (CAD clip-stretch example): low reaches exact 97.5 without f32 drift.
    let mut fine = mount(Harness { low: 2.0, high: 98.0, step: 0.1, min_gap: 0.5, ..Default::default() });
    fine.update(|_, tx| tx.focus("clip-low", true));
    fine.frame(0.0);
    press_key(&mut fine, Key::End);
    assert_eq!(fine.state.low, 97.5, "End on fine-stepped range lands on exact high - min_gap");
}

#[test]
fn touch_drag_and_touch_cancel_work_like_mouse() {
    let mut rt = mount(Harness { low: 20.0, high: 80.0, min_gap: 5.0, ..Default::default() });
    let r = rect_in(&rt, "clip");
    let lk = rect_in(&rt, "low-knob");
    let y = r[1] + r[3] * 0.5;
    let start_x = lk[0] + lk[2] * 0.5;
    let travel = r[2] - lk[2];

    rt.touch(1, TouchPhase::Started, start_x, y, 0.0);
    rt.touch(1, TouchPhase::Moved, start_x + travel * 0.2, y, 0.02);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.low - 40.0).abs() < 0.6, "touch drag moved low: {}", rt.state.low);
    assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::Low, false)));
    rt.touch(1, TouchPhase::Ended, start_x + travel * 0.2, y, 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::Low, true)));

    // Touch cancel restores pre-drag value.
    let pre = rt.state.low;
    let lk2 = rect_in(&rt, "low-knob");
    rt.touch(2, TouchPhase::Started, lk2[0] + lk2[2] * 0.5, y, 0.10);
    rt.touch(2, TouchPhase::Moved, r[0], y, 0.12);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.low < 10.0);
    rt.touch(2, TouchPhase::Cancelled, r[0], y, 0.14);
    rt.frame(1.0 / 60.0);
    assert_near(rt.state.low, pre, "touch cancel restores low");
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|s| s.iter().any(|v| v == state))
}

#[test]
fn keyboard_navigation_stepping_and_multiple_steps_per_frame() {
    let mut rt = mount(Harness { low: 20.0, high: 80.0, step: 10.0, min_gap: 10.0, ..Default::default() });
    // Tab visits low handle first, then high handle.
    press_key(&mut rt, Key::Tab);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "clip-low").unwrap(), "focused"));

    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.low, 30.0);
    assert_eq!(rt.state.events.last(), Some(&(RangeHandle::Low, 30.0, true)));
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.low, 40.0);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.low, 30.0);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.low, 20.0);
    // PageUp (+100) clamps to high - min_gap = 70.
    press_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.low, 70.0);
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.low, 0.0);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.low, 70.0);

    // Tab moves to high handle.
    press_key(&mut rt, Key::Tab);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "clip-high").unwrap(), "focused"));
    // High cannot step below low + min_gap = 80.
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.high, 80.0);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.high, 90.0);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.high, 100.0);
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.high, 80.0);

    // Two steps in one frame accumulate cleanly.
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.high, 100.0);

    // Continuous (step=0.0): keyboard steps by 1/20th (5.0 on 0..=100).
    let mut cont = mount(Harness { low: 20.0, high: 80.0, step: 0.0, min_gap: 0.0, ..Default::default() });
    cont.update(|_, tx| tx.focus("clip-low", true));
    cont.frame(0.0);
    press_key(&mut cont, Key::Right);
    assert_near(cont.state.low, 25.0, "continuous 1/20th step");
    press_key(&mut cont, Key::PageUp);
    assert_near(cont.state.low, 75.0, "continuous PageUp +10/20ths");
}

#[test]
fn accessibility_tree_web_mirror_and_disabled_state() {
    let mut rt = mount(Harness {
        low: 2.0,
        high: 98.0,
        range: 0.0..=100.0,
        step: 0.5,
        min_gap: 1.0,
        low_value_text: Some("2.0%".into()),
        high_value_text: Some("98.0%".into()),
        ..Default::default()
    });
    let tree = rt.accessibility_json();
    let group = find_a11y(&tree, "clip").expect("outer group node");
    assert_eq!(group["role"], "group");
    assert_eq!(group["name"], "Clip");

    let lo = find_a11y(group, "clip-low").expect("low slider node");
    assert_eq!(lo["role"], "slider");
    assert_eq!(lo["name"], "Low clip");
    assert_eq!(lo["value"], "2.0%");
    assert_eq!(lo["range"], rune::rune_json::json!([2.0, 0.0, 97.0, 0.5]));
    assert!(lo["children"].is_null(), "decorative low children stay hidden: {lo}");

    let hi = find_a11y(group, "clip-high").expect("high slider node");
    assert_eq!(hi["role"], "slider");
    assert_eq!(hi["name"], "High clip");
    assert_eq!(hi["value"], "98.0%");
    assert_eq!(hi["range"], rune::rune_json::json!([98.0, 3.0, 100.0, 0.5]));
    assert!(hi["children"].is_null(), "decorative high children stay hidden: {hi}");

    // Web accessibility mirror exposes both sliders with dynamic bounds and value text.
    let mirror: Vec<rune::rune_json::Value> = rune::rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().expect("json array");
    let m_lo = mirror.iter().find(|v| v["o"] == "slider" && v["t"] == "Low clip").expect("mirrored low");
    assert_eq!(m_lo["rg"], rune::rune_json::json!([0.0, 97.0, 2.0]));
    assert_eq!(m_lo["vt"], "2.0%");
    let m_hi = mirror.iter().find(|v| v["o"] == "slider" && v["t"] == "High clip").expect("mirrored high");
    assert_eq!(m_hi["rg"], rune::rune_json::json!([3.0, 100.0, 98.0]));
    assert_eq!(m_hi["vt"], "98.0%");

    // AccessKit Increment, Decrement, SetValue respect min_gap and step snapping, and reject NaN.
    assert!(rt.accessibility_action("clip-low", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.low, 2.5);
    assert!(rt.accessibility_action("clip-high", Action::Decrement, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.high, 97.5);
    assert!(rt.accessibility_action("clip-low", Action::SetValue, Some(ActionData::NumericValue(99.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.low, 96.5, "SetValue clamps to high - min_gap");
    assert!(!rt.accessibility_action("clip-low", Action::SetValue, Some(ActionData::NumericValue(f64::NAN))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.low, 96.5);

    // Default handle names when low_label/high_label are omitted.
    let defaults = mount(Harness { low_label: None, high_label: None, ..Default::default() });
    let dtree = defaults.accessibility_json();
    assert_eq!(find_a11y(&dtree, "clip-low").unwrap()["name"], "Minimum");
    assert_eq!(find_a11y(&dtree, "clip-high").unwrap()["name"], "Maximum");

    // Disabled state strips all pointer, keyboard, and assistive actions on both handles.
    let mut dis = mount(Harness { low: 20.0, high: 80.0, disabled: true, ..Default::default() });
    let dis_tree = dis.accessibility_json();
    for key in ["clip-low", "clip-high"] {
        let n = find_a11y(&dis_tree, key).unwrap();
        let states: Vec<_> = n["states"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        assert!(states.contains(&"disabled"), "{key} disabled: {n}");
        assert!(n["actions"].as_array().is_none_or(|a| a.is_empty()), "{key} no actions: {n}");
    }
    let dr = rect_in(&dis, "clip");
    let dy = dr[1] + dr[3] * 0.5;
    dis.pointer_down(dr[0] + 10.0, dy);
    dis.pointer_move(dr[0] + dr[2] - 10.0, dy);
    dis.pointer_up(dr[0] + dr[2] - 10.0, dy);
    dis.frame(1.0 / 60.0);
    assert!(!dis.accessibility_action("clip-low", Action::Increment, None));
    assert!(!dis.accessibility_action("clip-high", Action::SetValue, Some(ActionData::NumericValue(50.0))));
    assert_eq!((dis.state.low, dis.state.high), (20.0, 80.0));
    assert!(dis.state.events.is_empty());
}

#[test]
fn rtl_mirrors_visuals_pointer_drag_escape_and_arrows() {
    let mut rt = mount(Harness { low: 20.0, high: 80.0, step: 10.0, rtl: true, ..Default::default() });
    let r = rect_in(&rt, "clip");
    let lk = rect_in(&rt, "low-knob");
    let hk = rect_in(&rt, "high-knob");
    let f = rect_in(&rt, "fill");
    let travel = r[2] - 18.0;

    // In RTL, Low sits toward the right and High sits toward the left.
    let low_cx = lk[0] + lk[2] * 0.5;
    let high_cx = hk[0] + hk[2] * 0.5;
    assert_near(low_cx, (r[0] + r[2]) - (9.0 + 0.2 * travel), "RTL low knob center");
    assert_near(high_cx, (r[0] + r[2]) - (9.0 + 0.8 * travel), "RTL high knob center");
    assert_near(f[0], high_cx, "RTL fill left edge at high center");
    assert_near(f[0] + f[2], low_cx, "RTL fill right edge at low center");

    // Keyboard: in RTL, Left raises value and Right lowers value.
    rt.update(|_, tx| tx.focus("clip-low", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.low, 30.0, "RTL Left raises low");
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.low, 20.0, "RTL Right lowers low");

    // Pointer: click near left edge -> hits High side and jumps High to 100.
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + 9.0, y);
    rt.pointer_up(r[0] + 9.0, y);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.high, 100.0, "RTL left edge maps to high=max");

    // Drag High rightward lowers it; Escape restores 100.
    rt.pointer_down(r[0] + 9.0, y);
    rt.pointer_move(r[0] + r[2] * 0.5, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.high - 50.0).abs() <= 10.0, "dragging right in RTL lowers high: {}", rt.state.high);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.high, 100.0, "Escape in RTL restores high");
}

#[test]
fn fill_external_widths_and_resize_keep_visuals_and_drag_aligned() {
    struct Spec {
        low: f32,
        high: f32,
        host_w: f32,
        in_row: bool,
        in_field: bool,
        visible_label: bool,
        rtl: bool,
    }
    fn fill_view(s: &Spec, _: &mut Cx<Spec>) -> El {
        let k = Kit::neutral(true);
        let mut rs = RangeSlider::new("span", s.low, s.high)
            .range(0.0..=100.0)
            .label("Span")
            .width(120.0)
            .fill()
            .on_change(|st: &mut Spec, h, v, _| match h {
                RangeHandle::Low => st.low = v,
                RangeHandle::High => st.high = v,
            });
        if !s.visible_label {
            rs = rs.hide_label();
        }
        let built = rs.build(&k);
        let mut host = if s.in_row {
            row().key("host").w(s.host_w).gap(12.0).center_y().child(text("Span").w(80.0)).child(built)
        } else if s.in_field {
            col().key("host").w(s.host_w).child(Field::new().label("Span").control(built).build(&k))
        } else {
            col().key("host").w(s.host_w).child(built)
        };
        if s.rtl {
            host = host.dir(Direction::Rtl);
        }
        el().w_full().h_full().child(host)
    }

    let mut rt = Runtime::new(
        Spec { low: 25.0, high: 75.0, host_w: 320.0, in_row: false, in_field: false, visible_label: true, rtl: false },
        fill_view,
        (700.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_near(rect_in(&rt, "span-field")[2], 320.0, "fill overrides width on labeled field");
    assert_near(rect_in(&rt, "track")[2], 320.0, "filled track width");

    // Parent resize updates track, fill, and both knobs on the first frame.
    rt.update(|s, tx| {
        s.host_w = 600.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let r = rect_in(&rt, "span");
    let lk = rect_in(&rt, "low-knob");
    let hk = rect_in(&rt, "high-knob");
    let travel = 600.0 - 18.0;
    assert_near(r[2], 600.0, "resized rail width");
    assert_near(lk[0] - r[0], 0.25 * travel, "resized low knob");
    assert_near(hk[0] - r[0], 0.75 * travel, "resized high knob");

    // Drag high knob on resized 600 pt filled slider -> maps across full 600 pt travel.
    let y = r[1] + r[3] * 0.5;
    let grab_x = hk[0] + hk[2] * 0.5;
    rt.pointer_down(grab_x, y);
    rt.pointer_move(grab_x + travel * 0.15, y);
    rt.pointer_up(grab_x + travel * 0.15, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.high - 90.0).abs() < 0.5, "drag on 600 pt filled slider: {}", rt.state.high);

    // Row beside a label shrinks to remaining width without overflowing.
    let mut row_rt = Runtime::new(
        Spec { low: 25.0, high: 75.0, host_w: 360.0, in_row: true, in_field: false, visible_label: false, rtl: false },
        fill_view,
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    row_rt.frame(0.0);
    assert_near(rect_in(&row_rt, "span")[2], 268.0, "row remaining width");

    // Field + RTL fill.
    let mut rtl_field = Runtime::new(
        Spec { low: 25.0, high: 75.0, host_w: 400.0, in_row: false, in_field: true, visible_label: false, rtl: true },
        fill_view,
        (450.0, 120.0),
        Env::new(true, 1.0),
    );
    rtl_field.frame(0.0);
    assert_near(rect_in(&rtl_field, "track")[2], 400.0, "RTL field track width");
    let rr = rect_in(&rtl_field, "span");
    let rf = rect_in(&rtl_field, "fill");
    assert_near(rf[2], 0.5 * (400.0 - 18.0), "RTL field fill width");
    assert_near(rf[0] - rr[0], 9.0 + 0.25 * (400.0 - 18.0), "RTL field fill x");

    // External `.w_full()` and `.grow(1.0)` (without `.fill()`) and zoomed `.scale(2.0)` drag stay aligned.
    fn ext_view(v: &(f32, f32), _: &mut Cx<(f32, f32)>) -> El {
        let k = Kit::neutral(true);
        el().w_full().h_full().child(
            col()
                .w(500.0)
                .gap(12.0)
                .child(
                    RangeSlider::new("full", v.0, v.1)
                        .range(0.0..=100.0)
                        .hide_label()
                        .on_change(|s: &mut (f32, f32), h, x, _| match h {
                            RangeHandle::Low => s.0 = x,
                            RangeHandle::High => s.1 = x,
                        })
                        .build(&k)
                        .w_full(),
                )
                .child(
                    row()
                        .w(500.0)
                        .gap(20.0)
                        .child(text("Clip").w(80.0))
                        .child(RangeSlider::new("grown", v.0, v.1).range(0.0..=100.0).hide_label().build(&k).grow(1.0)),
                ),
        )
    }
    let mut ext = Runtime::new((20.0, 80.0), ext_view, (520.0, 140.0), Env::new(true, 1.0));
    ext.frame(0.0);
    ext.settle_all();
    ext.frame(1.0 / 60.0);
    assert_near(ext.elements().into_iter().find(|e| e.path.ends_with("/full/track")).unwrap().rect[2], 500.0, "external w_full track");
    assert_near(ext.elements().into_iter().find(|e| e.path.ends_with("/grown/track")).unwrap().rect[2], 400.0, "external grow track");

    // Zoomed canvas (`.scale(2.0)`): dragging a handle maps pointer travel in scaled coordinates.
    fn scaled_view(v: &(f32, f32), _: &mut Cx<(f32, f32)>) -> El {
        let k = Kit::neutral(true);
        el().w(600.0).h(200.0).padding(40.0).child(
            RangeSlider::new("zoomed", v.0, v.1)
                .range(0.0..=100.0)
                .width(180.0)
                .hide_label()
                .on_change(|s: &mut (f32, f32), h, x, _| match h {
                    RangeHandle::Low => s.0 = x,
                    RangeHandle::High => s.1 = x,
                })
                .build(&k)
                .scale(2.0),
        )
    }
    let mut sc = Runtime::new((20.0, 80.0), scaled_view, (600.0, 200.0), Env::new(true, 1.0));
    sc.frame(0.0);
    sc.settle_all();
    sc.frame(1.0 / 60.0);
    let sr = rect_in(&sc, "zoomed");
    let slk = rect_in(&sc, "low-knob");
    let sy = sr[1] + sr[3] * 0.5;
    let sc_travel = sr[2] - slk[2];
    let grab = slk[0] + slk[2] * 0.5;
    sc.pointer_down(grab, sy);
    sc.pointer_move(grab + sc_travel * 0.25, sy);
    sc.pointer_up(grab + sc_travel * 0.25, sy);
    sc.frame(1.0 / 60.0);
    assert!((sc.state.0 - 45.0).abs() < 0.8, "scaled drag moved low by +25: {}", sc.state.0);
}

#[test]
fn keyboard_focus_draws_ring_only_on_focused_knob() {
    use rune::{Color, SystemAccent};

    let mut rt = mount(Harness { low: 20.0, high: 80.0, ..Default::default() });
    let pink = Color { r: 1.0, g: 0.0, b: 0.5, a: 1.0 };
    rt.set_system_accent(SystemAccent::new(pink, pink));
    let default_ring = pink.alpha(0.5).premul(1.0);
    press_key(&mut rt, Key::Tab);
    assert!(!rt.instances.iter().any(|i| i.border == default_ring), "low handle draws own knob ring, not default ring");
    let lk = rect_in(&rt, "low-knob");
    let rings: Vec<_> = rt
        .instances
        .iter()
        .filter(|i| i.fill == [0.0; 4] && (i.params[0] - 2.0).abs() < 0.05 && i.border[3] > 0.0)
        .collect();
    assert_eq!(rings.len(), 1, "exactly one focus ring when low handle is focused");
    let ring_cx = rings[0].rect[0] + rings[0].rect[2] * 0.5;
    assert!((ring_cx - (lk[0] + lk[2] * 0.5)).abs() <= 1.0, "focus ring centers on low knob: ring_cx={ring_cx}, lk={lk:?}");

    press_key(&mut rt, Key::Tab);
    assert!(!rt.instances.iter().any(|i| i.border == default_ring), "high handle draws own knob ring, not default ring");
    let hk = rect_in(&rt, "high-knob");
    let rings: Vec<_> = rt
        .instances
        .iter()
        .filter(|i| i.fill == [0.0; 4] && (i.params[0] - 2.0).abs() < 0.05 && i.border[3] > 0.0)
        .collect();
    assert_eq!(rings.len(), 1, "exactly one focus ring when high handle is focused");
    let ring_cx = rings[0].rect[0] + rings[0].rect[2] * 0.5;
    assert!((ring_cx - (hk[0] + hk[2] * 0.5)).abs() <= 1.0, "focus ring centers on high knob: ring_cx={ring_cx}, hk={hk:?}");
}

#[test]
fn edge_ranges_non_finite_values_reduced_motion_and_static_states_stay_safe() {
    // Zero-span and inverted ranges stay safe.
    let mut flat = mount(Harness { low: 5.0, high: 5.0, range: 5.0..=5.0, ..Default::default() });
    flat.update(|_, tx| tx.focus("clip-low", true));
    flat.frame(0.0);
    press_key(&mut flat, Key::Right);
    assert_eq!((flat.state.low, flat.state.high), (5.0, 5.0));

    // Non-finite values, inverted initial (low > high), negative/huge min_gap stay finite and ordered.
    let nan_rt = mount(Harness {
        low: f32::NAN,
        high: f32::NAN,
        range: 10.0..=20.0,
        min_gap: f32::NAN,
        ..Default::default()
    });
    assert!(rect_in(&nan_rt, "low-knob")[0].is_finite());
    assert!(rect_in(&nan_rt, "high-knob")[0].is_finite());

    let inv = mount(Harness { low: 80.0, high: 20.0, range: 0.0..=100.0, min_gap: 15.0, ..Default::default() });
    assert!(rect_in(&inv, "low-knob")[0] < rect_in(&inv, "high-knob")[0]);

    let mut huge = mount(Harness { low: -5e29, high: 5e29, range: -1e30..=1e30, ..Default::default() });
    huge.update(|_, tx| tx.focus("clip-high", true));
    huge.frame(0.0);
    press_key(&mut huge, Key::Right);
    assert!(huge.state.high.is_finite() && huge.state.high > 5e29);

    // Reduced motion lands in one frame and idles once settled.
    let mut rm = mount(Harness { low: 0.0, high: 100.0, reduced_motion: true, ..Default::default() });
    let r = rect_in(&rm, "clip");
    let y = r[1] + r[3] * 0.5;
    rm.pointer_down(r[0] + r[2] * 0.25, y);
    rm.pointer_up(r[0] + r[2] * 0.25, y);
    rm.frame(1.0 / 60.0);
    let lk = rm.elements().into_iter().find(|e| e.key.as_deref() == Some("low-knob")).unwrap();
    assert!(!lk.moving, "knob must not animate under reduced motion");
    rm.pointer_leave();
    for _ in 0..30 {
        rm.frame(1.0 / 60.0);
    }
    assert!(!rm.frame(1.0 / 60.0), "settled range slider schedules no idle frames");

    // Static forced visual states schedule zero idle frames on first frame.
    fn states_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(RangeSlider::new("r-rest", 0.2, 0.8).label("Rest").state(State::Rest).build(&k))
            .child(RangeSlider::new("r-hover", 0.2, 0.8).label("Hover").state(State::Hover).build(&k))
            .child(RangeSlider::new("r-pressed", 0.2, 0.8).label("Pressed").state(State::Pressed).build(&k))
            .child(RangeSlider::new("r-focus", 0.2, 0.8).label("Focus").state(State::Focus).build(&k))
            .child(RangeSlider::new("r-disabled", 0.2, 0.8).label("Disabled").state(State::Disabled).build(&k))
    }
    let mut st = Runtime::new((), states_view, (300.0, 260.0), Env::new(true, 1.0));
    assert!(!st.frame(0.0), "static range sliders schedule no idle animation");
}

#[test]
fn on_cancel_replaces_cancel_on_change_across_handles_orders_touch_rtl_and_disabled() {
    #[derive(Clone, Copy)]
    enum Wire { AfterChange, BeforeChange, CancelOnly }
    struct CancelHarness {
        committed: (f32, f32),
        preview: Option<(f32, f32)>,
        rtl: bool,
        disabled: bool,
        wire: Wire,
        events: Vec<(RangeHandle, f32, bool)>,
        cancels: u32,
        cancel_tx_calls: u32,
    }
    impl CancelHarness {
        fn new(wire: Wire) -> Self {
            Self {
                committed: (20.0, 80.0), preview: None, rtl: false, disabled: false,
                wire, events: Vec::new(), cancels: 0, cancel_tx_calls: 0,
            }
        }
        fn shown(&self) -> (f32, f32) { self.preview.unwrap_or(self.committed) }
    }
    fn cancel_view(s: &CancelHarness, _: &mut Cx<CancelHarness>) -> El {
        let k = Kit::neutral(true);
        let (low, high) = s.shown();
        let slider = RangeSlider::new("clip", low, high)
            .range(0.0..=100.0)
            .min_gap(5.0)
            .hide_label()
            .disabled(s.disabled);
        let change = |s: &mut CancelHarness, h: RangeHandle, v: f32, done: bool| {
            s.events.push((h, v, done));
            let mut next = s.shown();
            match h { RangeHandle::Low => next.0 = v, RangeHandle::High => next.1 = v }
            if done { s.committed = next; s.preview = None; } else { s.preview = Some(next); }
        };
        let cancel_tx = |s: &mut CancelHarness, tx: &mut Tx| {
            s.preview = None;
            s.cancels += 1;
            s.cancel_tx_calls += 1;
            let _ = tx;
        };
        let slider = match s.wire {
            Wire::AfterChange => slider.on_change(change).on_cancel_tx(cancel_tx),
            Wire::BeforeChange => slider.on_cancel_tx(cancel_tx).on_change(change),
            Wire::CancelOnly => slider.on_cancel(|s: &mut CancelHarness| {
                s.preview = None;
                s.cancels += 1;
            }),
        };
        let mut root = col().w(360.0).padding(20.0).child(slider.build(&k));
        if s.rtl { root = root.dir(Direction::Rtl); }
        root
    }
    let mount_cancel = |s: CancelHarness| {
        let mut rt = Runtime::new(s, cancel_view, (400.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        rt
    };

    // Both builder orders: Escape on Low, cancel_pointer on High, touch cancel on Low, and normal release.
    for wire in [Wire::AfterChange, Wire::BeforeChange] {
        let mut rt = mount_cancel(CancelHarness::new(wire));
        let r = rect_in(&rt, "clip");
        let y = r[1] + r[3] * 0.5;

        // Drag Low then Escape -> on_cancel_tx runs, no done=true on_change, committed stays (20, 80).
        let lk = rect_in(&rt, "low-knob");
        rt.pointer_down(lk[0] + lk[2] * 0.5, y);
        rt.pointer_move(r[0] + r[2] * 0.6, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.preview.is_some());
        let before = rt.state.events.len();
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!((rt.state.cancels, rt.state.cancel_tx_calls, rt.state.preview, rt.state.committed), (1, 1, None, (20.0, 80.0)));
        assert_eq!(rt.state.events.len(), before, "on_cancel suppresses fallback on_change(Low, pre, true)");
        rt.pointer_up(r[0] + r[2] * 0.6, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.committed, (20.0, 80.0), "release after Escape stays cancelled");

        // Drag High then cancel_pointer -> on_cancel_tx runs, suppresses on_change(High, pre, true).
        let hk = rect_in(&rt, "high-knob");
        rt.pointer_down(hk[0] + hk[2] * 0.5, y);
        rt.pointer_move(r[0] + r[2] * 0.4, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.preview.is_some());
        let before = rt.state.events.len();
        rt.cancel_pointer();
        rt.frame(1.0 / 60.0);
        assert_eq!((rt.state.cancels, rt.state.preview, rt.state.committed), (2, None, (20.0, 80.0)));
        assert_eq!(rt.state.events.len(), before, "cancel_pointer suppresses fallback on_change");

        // Touch drag on Low then TouchPhase::Cancelled -> invokes on_cancel instead of on_change.
        let lk2 = rect_in(&rt, "low-knob");
        rt.touch(1, TouchPhase::Started, lk2[0] + lk2[2] * 0.5, y, 0.0);
        rt.touch(1, TouchPhase::Moved, r[0], y, 0.02);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.preview.is_some());
        let before = rt.state.events.len();
        rt.touch(1, TouchPhase::Cancelled, r[0], y, 0.04);
        rt.frame(1.0 / 60.0);
        assert_eq!((rt.state.cancels, rt.state.preview), (3, None));
        assert_eq!(rt.state.events.len(), before, "touch cancel suppresses fallback on_change");

        // Normal drag release still commits via on_change(..., true) and does not call on_cancel.
        let hk2 = rect_in(&rt, "high-knob");
        rt.pointer_down(hk2[0] + hk2[2] * 0.5, y);
        rt.pointer_move(r[0] + r[2], y);
        rt.pointer_up(r[0] + r[2], y);
        rt.frame(1.0 / 60.0);
        assert_eq!((rt.state.cancels, rt.state.committed.1), (3, 100.0));
        assert_eq!(rt.state.events.last(), Some(&(RangeHandle::High, 100.0, true)));
    }

    // RTL drag + Escape invokes on_cancel without emitting done=true on_change.
    let mut rtl = mount_cancel(CancelHarness { rtl: true, ..CancelHarness::new(Wire::AfterChange) });
    let (r, hk) = (rect_in(&rtl, "clip"), rect_in(&rtl, "high-knob"));
    let y = r[1] + r[3] * 0.5;
    rtl.pointer_down(hk[0] + hk[2] * 0.5, y);
    rtl.pointer_move(r[0] + r[2] * 0.5, y);
    rtl.frame(1.0 / 60.0);
    let before = rtl.state.events.len();
    rtl.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rtl.frame(1.0 / 60.0);
    assert_eq!((rtl.state.cancels, rtl.state.preview, rtl.state.events.len()), (1, None, before));

    // Standalone on_cancel (without on_change) fires on Escape (Low) and cancel_pointer (High).
    let mut only = mount_cancel(CancelHarness::new(Wire::CancelOnly));
    let (r, lk, hk) = (rect_in(&only, "clip"), rect_in(&only, "low-knob"), rect_in(&only, "high-knob"));
    let y = r[1] + r[3] * 0.5;
    only.pointer_down(lk[0] + lk[2] * 0.5, y);
    only.frame(1.0 / 60.0);
    only.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    only.frame(1.0 / 60.0);
    only.pointer_up(lk[0] + lk[2] * 0.5, y);
    only.frame(1.0 / 60.0);
    only.pointer_down(hk[0] + hk[2] * 0.5, y);
    only.frame(1.0 / 60.0);
    only.cancel_pointer();
    only.frame(1.0 / 60.0);
    assert_eq!(only.state.cancels, 2);
    assert!(only.state.events.is_empty());

    // Disabled range slider never invokes on_cancel.
    let mut dis = mount_cancel(CancelHarness { disabled: true, ..CancelHarness::new(Wire::AfterChange) });
    let r = rect_in(&dis, "clip");
    let y = r[1] + r[3] * 0.5;
    dis.pointer_down(r[0] + 10.0, y);
    dis.pointer_move(r[0] + 80.0, y);
    dis.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    dis.cancel_pointer();
    dis.frame(1.0 / 60.0);
    assert_eq!(dis.state.cancels, 0);
    assert!(dis.state.events.is_empty());
}
