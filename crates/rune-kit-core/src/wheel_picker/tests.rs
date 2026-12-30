use rune::a11y::{Action, ActionData};
use rune::{
    Color, Cx, El, Env, GesturePhase, Haptic, Key, KeyEvent, Mods, Runtime, ScrollSpec, TouchPhase,
    WheelEvent, col,
};

use super::date::{build_day_options, build_month_options};
use super::math::compute_row_look;
use super::{
    DEFAULT_ITEM_HEIGHT, DateWheel, DateWheelState, TimeWheel, TimeWheelState, WheelIndicatorStyle,
    WheelOption, WheelPhase, WheelPicker, WheelPickerState, WheelRole, circular_delta,
    clamp_date_to_range, edge_enabled_index, minute_options, normalize_minute_step,
    project_landing_offset, snap_minute_step, snap_nearest_index, step_enabled_index, wrap_offset,
};
use crate::{DateOrder, DateValue, HourCycle, Kit, TimeValue};

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    for child in node.get("children").and_then(|c| c.as_array()).into_iter().flatten() {
        if let Some(found) = find_a11y(child, key) {
            return Some(found);
        }
    }
    None
}

fn el_info<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn send_key_dt<S: 'static>(rt: &mut Runtime<S>, key: Key, dt: f64) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(dt);
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = el_info(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn snap_nearest_index_clamped_ties_and_disabled() {
    assert_eq!(snap_nearest_index(0.0, 0, false, |_| false), None);
    assert_eq!(snap_nearest_index(1.2, 4, false, |_| true), None);

    // Clamped bounds.
    assert_eq!(snap_nearest_index(-3.5, 5, false, |_| false), Some(0));
    assert_eq!(snap_nearest_index(0.49, 5, false, |_| false), Some(0));
    assert_eq!(snap_nearest_index(0.51, 5, false, |_| false), Some(1));
    assert_eq!(snap_nearest_index(99.0, 5, false, |_| false), Some(4));

    // Exact midpoint tie breaks deterministically to lower index.
    assert_eq!(snap_nearest_index(2.5, 5, false, |_| false), Some(2));

    // Skips disabled indices.
    assert_eq!(snap_nearest_index(2.0, 5, false, |i| i == 2), Some(1));
    assert_eq!(snap_nearest_index(2.1, 5, false, |i| i == 2), Some(3));
    assert_eq!(snap_nearest_index(0.0, 4, false, |i| i < 3), Some(3));

    // Non-finite offset falls back safely to index 0.
    assert_eq!(snap_nearest_index(f64::NAN, 4, false, |_| false), Some(0));
}

#[test]
fn snap_and_circular_delta_wrap_around() {
    assert!((wrap_offset(-0.25, 12) - 11.75).abs() < 1e-9);
    assert!((wrap_offset(12.5, 12) - 0.5).abs() < 1e-9);
    assert!((circular_delta(11.0, 0.0, 12) - 1.0).abs() < 1e-9);
    assert!((circular_delta(0.0, 11.0, 12) + 1.0).abs() < 1e-9);
    assert!((circular_delta(5.0, 5.0, 12)).abs() < 1e-9);

    // Looping snap wraps across seam 0 <-> len-1.
    assert_eq!(snap_nearest_index(-0.2, 12, true, |_| false), Some(0));
    assert_eq!(snap_nearest_index(-0.7, 12, true, |_| false), Some(11));
    assert_eq!(snap_nearest_index(11.8, 12, true, |_| false), Some(0));
    assert_eq!(snap_nearest_index(11.8, 12, true, |i| i == 0), Some(11));
}

#[test]
fn step_enabled_index_looping_vs_clamped() {
    let disabled = |i: usize| i == 2 || i == 4;

    // Clamped stepping skips disabled items and stops at furthest enabled.
    assert_eq!(step_enabled_index(Some(0), -1, 5, false, disabled), Some(0));
    assert_eq!(step_enabled_index(Some(1), 1, 5, false, disabled), Some(3));
    assert_eq!(step_enabled_index(Some(3), 1, 5, false, disabled), Some(3));
    assert_eq!(step_enabled_index(Some(3), -1, 5, false, disabled), Some(1));
    assert_eq!(edge_enabled_index(false, 5, |i| i == 0), Some(1));
    assert_eq!(edge_enabled_index(true, 5, disabled), Some(3));

    // Looping stepping wraps around both ends skipping disabled items.
    assert_eq!(step_enabled_index(Some(0), -1, 5, true, disabled), Some(3));
    assert_eq!(step_enabled_index(Some(3), 1, 5, true, disabled), Some(0));
    assert_eq!(step_enabled_index(Some(1), 1, 5, true, disabled), Some(3));
}

#[test]
fn state_drag_rubber_band_cancel_and_momentum_poll() {
    let mut st = WheelPickerState::at(0);
    st.begin_drag(0.0, Some(0));
    assert!(st.is_dragging());

    // Dragging downward past index 0 on a non-looping wheel applies rubber-band resistance.
    let (live, _) = st.update_drag(88.0, 44.0, 5, false, |_| false);
    assert_eq!(live, Some(0));
    assert!(st.offset() < 0.0 && st.offset() > -1.0, "offset={}", st.offset());

    // Dragging upward moves forward to index 2 and reports row crossings.
    let (live, crossed) = st.update_drag(-88.0, 44.0, 5, false, |_| false);
    assert_eq!(live, Some(2));
    assert!(crossed);

    // Cancelling restores initial offset & selection.
    st.cancel_drag();
    assert_eq!(st.phase(), WheelPhase::Idle);
    assert_eq!(st.selected_index(), Some(0));
    assert!((st.offset() - 0.0).abs() < 1e-9);

    // Fling with momentum_poll enters Settling and glides smoothly to rest via step_motion.
    let projected = project_landing_offset(1.0, 11.0);
    assert!((projected - 3.0).abs() < 1e-6);

    st.begin_drag(1.0, Some(1));
    let _ = st.update_drag(-44.0, 44.0, 10, false, |_| false); // now at 2.0
    let (target, _) = st.finish_drag(-660.0, 44.0, 10, false, true, 0.0, |_| false);
    assert!(target.is_some_and(|t| t > 2), "expected forward fling target, got {target:?}");
    assert!(st.is_settling());

    let mut now = 0.0;
    let mut ticks = 0usize;
    let mut settled = None;
    for _ in 0..180 {
        now += 1.0 / 60.0;
        let (moving, crossed, done) = st.step_motion(now);
        if crossed {
            ticks += 1;
        }
        if let Some(idx) = done {
            settled = Some(idx);
            assert!(!moving);
            break;
        }
    }
    assert_eq!(settled, target);
    assert!(ticks >= 1, "expected at least one per-row haptic crossing during glide");
    assert_eq!(st.phase(), WheelPhase::Idle);
    assert_eq!(st.offset(), target.unwrap() as f64);
}

#[test]
fn cancel_drag_after_catching_glide_centers_on_row() {
    // Non-looping glide caught between rows settles back onto the captured row.
    let mut st = WheelPickerState::at(0);
    st.start_glide(5, 10, false, 0.0);
    let _ = st.step_motion(0.04);
    let caught_off = st.offset();
    let caught_sel = st.selected_index().expect("live row during glide");
    assert!((caught_off - caught_off.round()).abs() > 0.05, "expected mid-row offset, got {caught_off}");

    st.begin_drag(caught_off, Some(caught_sel));
    let _ = st.update_drag(40.0, 40.0, 10, false, |_| false);
    st.cancel_drag();
    assert!(st.is_settling(), "cancelling a drag that caught a glide should settle back to the row");

    let mut settled = None;
    for step in 1..=120 {
        let (moving, _, done) = st.step_motion(0.04 + step as f64 / 60.0);
        if let Some(idx) = done {
            assert!(!moving);
            settled = Some(idx);
            break;
        }
    }
    assert_eq!(settled, Some(caught_sel));
    assert_eq!(st.phase(), WheelPhase::Idle);
    assert_eq!(st.selected_index(), Some(caught_sel));
    assert_eq!(st.offset(), caught_sel as f64);

    // Looping glide caught across the 11 -> 0 seam settles via the shortest arc to row 0.
    let mut wrap = WheelPickerState::at(11);
    wrap.start_glide(0, 12, true, 0.0);
    let mut t = 0.0;
    for _ in 0..30 {
        t += 0.01;
        let _ = wrap.step_motion(t);
        if wrap.offset() > 11.6 && wrap.offset() < 11.95 {
            break;
        }
    }
    assert!(wrap.offset() > 11.6 && wrap.offset() < 11.95, "offset={}", wrap.offset());
    assert_eq!(wrap.selected_index(), Some(0));
    wrap.begin_drag(wrap.offset(), wrap.selected_index());
    let _ = wrap.update_drag(-20.0, 40.0, 12, true, |_| false);
    wrap.cancel_drag();
    assert!(wrap.is_settling());
    let mut wrap_settled = None;
    for step in 1..=120 {
        let (moving, _, done) = wrap.step_motion(t + step as f64 / 60.0);
        if moving {
            assert!(wrap.offset() > 11.0, "expected shortest arc past 11, got {}", wrap.offset());
        }
        if let Some(idx) = done {
            wrap_settled = Some(idx);
            break;
        }
    }
    assert_eq!(wrap_settled, Some(0));
    assert_eq!(wrap.phase(), WheelPhase::Idle);
    assert_eq!(wrap.offset(), 0.0);

    // A non-settling fractional offset (zero-poll caller) snaps immediately instead of waiting on poll.
    let mut snap = WheelPickerState::at(2);
    snap.set_offset(2.4);
    snap.begin_drag(2.4, Some(2));
    let _ = snap.update_drag(-40.0, 40.0, 6, false, |_| false);
    snap.cancel_drag();
    assert_eq!(snap.phase(), WheelPhase::Idle);
    assert_eq!(snap.selected_index(), Some(2));
    assert_eq!(snap.offset(), 2.0);

    // Also snaps when len has not yet been synced (no update_drag before cancel).
    let mut unsynced = WheelPickerState::at(1);
    unsynced.begin_drag(1.3, Some(1));
    unsynced.cancel_drag();
    assert_eq!(unsynced.phase(), WheelPhase::Idle);
    assert_eq!(unsynced.offset(), 1.0);
}

#[test]
fn runtime_cancelled_touch_drag_mid_glide_settles_or_snaps_to_enabled_row() {
    struct App {
        wheel: WheelPickerState,
        items: Vec<WheelOption<i32>>,
        value: i32,
        reduced_motion: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().padding(16.0).child(
            WheelPicker::new(&s.wheel, &s.items)
                .key("w")
                .value(Some(s.value))
                .width(120.0)
                .item_height(40.0)
                .visible_count(5)
                .momentum_poll(true)
                .reduced_motion(s.reduced_motion)
                .label("Item")
                .on_edit(|st: &mut App| &mut st.wheel)
                .on_change(|st: &mut App, v| st.value = v)
                .build(&k),
        )
    }

    let items: Vec<_> = (0..10).map(|i| WheelOption::new(i, i.to_string()).disabled(i == 1)).collect();
    let mut rt = Runtime::new(
        App { wheel: WheelPickerState::at(0), items, value: 0, reduced_motion: false },
        view,
        (220.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Glide from 0 -> 5 and catch it while passing over disabled row 1 (offset ~1.13).
    rt.update(|s, _| {
        s.wheel.start_glide(5, 10, false, 0.0);
        let _ = s.wheel.step_motion(0.04);
    });
    assert_eq!(rt.state.wheel.selected_index(), Some(1));
    assert!(rt.state.wheel.offset() > 1.0 && rt.state.wheel.offset() < 1.5);

    let r = el_info(&rt, "w").rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.touch(1, TouchPhase::Started, cx, cy, 0.04);
    rt.touch(1, TouchPhase::Moved, cx, cy - 40.0, 0.08);
    rt.touch(1, TouchPhase::Cancelled, cx, cy - 40.0, 0.12);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.wheel.is_settling());
    let mut settled = None;
    for step in 1..=180 {
        let now = 0.12 + step as f64 / 60.0;
        rt.update(|s, tx| {
            if let Some(idx) = s.wheel.poll(now, tx) {
                settled = Some(idx);
            }
        });
        if settled.is_some() {
            break;
        }
    }
    assert_eq!(settled, Some(2), "should skip disabled row 1 and settle on nearest enabled row 2");
    assert_eq!(rt.state.wheel.phase(), WheelPhase::Idle);
    assert_eq!(rt.state.wheel.offset(), 2.0);

    // Under reduced_motion, cancelling a drag that caught a glide snaps immediately to the row.
    rt.update(|s, _| {
        s.reduced_motion = true;
        s.wheel.start_glide(6, 10, false, 1.0);
        let _ = s.wheel.step_motion(1.08);
    });
    rt.frame(1.0 / 60.0);
    let mid_sel = rt.state.wheel.selected_index().expect("live row");
    assert!(mid_sel >= 2, "expected glide past disabled row 1, got {mid_sel}");
    assert!((rt.state.wheel.offset() - rt.state.wheel.offset().round()).abs() > 0.01);

    rt.touch(2, TouchPhase::Started, cx, cy, 1.08);
    rt.touch(2, TouchPhase::Moved, cx, cy - 40.0, 1.12);
    rt.touch(2, TouchPhase::Cancelled, cx, cy - 40.0, 1.16);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.wheel.phase(), WheelPhase::Idle);
    assert_eq!(rt.state.wheel.selected_index(), Some(mid_sel));
    assert_eq!(rt.state.wheel.offset(), mid_sel as f64);
}

#[test]
fn headless_offset_and_programmatic_scroll_shortest_arc() {
    let items: Vec<_> = (0..12).map(|i| WheelOption::new(i, format!("{i:02}"))).collect();
    let mut st = WheelPickerState::new();
    st.set_offset_px(66.0, DEFAULT_ITEM_HEIGHT);
    assert!((st.offset() - 1.5).abs() < 1e-6);
    assert!((st.offset_px(DEFAULT_ITEM_HEIGHT) - 66.0).abs() < 1e-4);

    // Animated looping scroll from 11 -> 0 takes the +1 shortest arc (not -11).
    st.snap_to_index(11);
    let idx = st.scroll_to_value(&items, &0, true, true);
    assert_eq!(idx, Some(0));
    assert!(st.is_settling());
    let (moving, _, _) = st.step_motion(1.0 / 60.0);
    assert!(moving);
    assert!(st.offset() > 11.0, "expected shortest arc upward past 11, got {}", st.offset());

    // Settle via stepping.
    let mut t = 1.0 / 60.0;
    let mut done = None;
    for _ in 0..180 {
        t += 1.0 / 60.0;
        let (_, _, s) = st.step_motion(t);
        if s.is_some() {
            done = s;
            break;
        }
    }
    assert_eq!(done, Some(0));
    assert_eq!(st.offset(), 0.0);
}

#[test]
fn row_look_respects_tilt_and_increased_contrast() {
    let (center, cy) = compute_row_look(0.0, 2, true, false, 0.5, 0.85, false, false, false);
    assert_eq!(center.opacity, 1.0);
    assert_eq!(center.scale, 1.0);
    assert_eq!(center.vertical_scale, 1.0);
    assert_eq!(cy, 0.0);

    let (edge_std, _) = compute_row_look(2.0, 2, false, false, 0.5, 0.85, false, false, false);
    assert!((edge_std.opacity - 0.5).abs() < 1e-5);
    assert!((edge_std.scale - 0.85).abs() < 1e-5);

    let (edge_hc, _) = compute_row_look(2.0, 2, false, false, 0.5, 0.85, false, true, false);
    assert!(edge_hc.opacity >= 0.85, "expected lifted Increase Contrast opacity, got {}", edge_hc.opacity);

    let (edge_fc, _) = compute_row_look(2.0, 2, false, false, 0.5, 0.85, false, false, true);
    assert_eq!(edge_fc.opacity, 1.0);

    let (edge_tilt, _) = compute_row_look(2.0, 2, false, false, 0.5, 0.85, true, false, false);
    assert!(edge_tilt.vertical_scale < 1.0, "tilt should compress outer row vertically");
}

struct WheelHarness {
    wheel: WheelPickerState,
    items: Vec<WheelOption<i32>>,
    value: i32,
    looping: bool,
    haptics: bool,
    role: WheelRole,
    high_contrast: bool,
    changes: Vec<i32>,
    live_changes: Vec<i32>,
}

fn wheel_view(s: &WheelHarness, _: &mut Cx<WheelHarness>) -> El {
    let mut k = Kit::neutral(true);
    if s.high_contrast {
        k = k.increased_contrast();
    }
    col().padding(16.0).child(
        WheelPicker::new(&s.wheel, &s.items)
            .key("w")
            .value(Some(s.value))
            .width(120.0)
            .item_height(40.0)
            .visible_count(5)
            .looping(s.looping)
            .haptics(s.haptics)
            .role(s.role)
            .label("Duration")
            .indicator(WheelIndicatorStyle::glass(6.0))
            .fade_surface(Color::BLACK)
            .on_edit(|st: &mut WheelHarness| &mut st.wheel)
            .on_change(|st: &mut WheelHarness, v| {
                st.value = v;
                st.changes.push(v);
            })
            .on_live_change(|st: &mut WheelHarness, v| st.live_changes.push(v))
            .build(&k),
    )
}

#[test]
fn runtime_keyboard_typeahead_click_wheel_and_haptics() {
    let items = vec![
        WheelOption::new(10, "10 min"),
        WheelOption::new(15, "15 min"),
        WheelOption::new(20, "20 min").disabled(true),
        WheelOption::new(30, "30 min"),
        WheelOption::new(45, "45 min"),
        WheelOption::new(60, "60 min"),
    ];
    let harness = WheelHarness {
        wheel: WheelPickerState::at(0),
        items,
        value: 10,
        looping: false,
        haptics: true,
        role: WheelRole::SpinButton,
        high_contrast: false,
        changes: Vec::new(),
        live_changes: Vec::new(),
    };
    let mut rt = Runtime::new(harness, wheel_view, (240.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Focus by clicking center row (index 0); value unchanged so no haptic.
    click_key(&mut rt, "w-row-0");
    assert_eq!(focused_key(&rt).as_deref(), Some("w"));
    assert!(rt.take_haptics().is_empty());

    // ArrowDown -> 15; ArrowDown skips disabled 20 -> 30.
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.value, 15);
    assert_eq!(rt.take_haptics(), vec![Haptic::Selection]);
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.value, 30);

    // End -> 60, Home -> 10, PageDown -> 60, PageUp -> 10.
    send_key(&mut rt, Key::End);
    assert_eq!(rt.state.value, 60);
    send_key(&mut rt, Key::Home);
    assert_eq!(rt.state.value, 10);
    send_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.value, 60);
    send_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.value, 10);

    // Typeahead "45" jumps to 45 min; after timeout (> 0.75 s), "15" jumps to 15 min.
    send_key_dt(&mut rt, Key::Text("4".into()), 0.05);
    assert_eq!(rt.state.value, 45);
    rt.frame(1.0);
    send_key_dt(&mut rt, Key::Text("1".into()), 0.05);
    send_key_dt(&mut rt, Key::Text("5".into()), 0.05);
    assert_eq!(rt.state.value, 15);

    // Clicking a visible non-center enabled row selects it.
    click_key(&mut rt, "w-row-3");
    assert_eq!(rt.state.value, 30);

    // Notched mouse wheel (dy < 0 pushes content up -> next row 45).
    let r = el_info(&rt, "w").rect;
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(cx, cy).notch(true).ticks(Some(-1.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 45);

    // Precise trackpad scroll emits live change and commits on Ended.
    rt.state.live_changes.clear();
    rt.wheel_event(WheelEvent::new(0.0, 40.0).at(cx, cy).precise(true).phase(GesturePhase::Began));
    rt.frame(1.0 / 60.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(cx, cy).precise(true).phase(GesturePhase::Ended));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 30);

    // Disabling haptics suppresses Haptic::Selection.
    let _ = rt.take_haptics();
    rt.update(|s, _| s.haptics = false);
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.value, 45);
    assert!(rt.take_haptics().is_empty());
}

#[test]
fn runtime_accesskit_spinbutton_and_listbox_roles() {
    let items = vec![
        WheelOption::new(1, "Alpha"),
        WheelOption::new(2, "Beta"),
        WheelOption::new(3, "Gamma"),
    ];
    let harness = WheelHarness {
        wheel: WheelPickerState::at(0),
        items,
        value: 1,
        looping: true,
        haptics: true,
        role: WheelRole::SpinButton,
        high_contrast: true,
        changes: Vec::new(),
        live_changes: Vec::new(),
    };
    let mut rt = Runtime::new(harness, wheel_view, (240.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "w").expect("spinbutton node");
    assert_eq!(node["role"], "spin-button");
    assert_eq!(node["name"], "Duration");
    assert_eq!(node["value"], "Alpha");
    assert_eq!(node["orientation"], "vertical");

    // AccessKit Increment, Decrement (wrapping), and SetValue actions.
    assert!(rt.accessibility_action("w", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 2);

    assert!(rt.accessibility_action("w", Action::SetValue, Some(ActionData::NumericValue(2.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 3);

    assert!(rt.accessibility_action("w", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 1, "expected looping wrap from Gamma to Alpha");

    assert!(rt.accessibility_action("w", Action::Decrement, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 3, "expected looping wrap from Alpha to Gamma");

    // Switch to ListBox role and verify option nodes and selected state.
    rt.update(|s, _| {
        s.looping = false;
        s.role = WheelRole::ListBox;
        s.value = 2;
        s.wheel.snap_to_index(1);
    });
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let lb = find_a11y(&tree, "w").expect("listbox node");
    assert_eq!(lb["role"], "list-box");
    assert_eq!(lb["name"], "Duration");
    assert_eq!(lb["value"], "Beta");
    let opt = find_a11y(&tree, "w-row-1").expect("selected option node");
    assert_eq!(opt["role"], "list-box-option");
    assert_eq!(opt["name"], "Beta");
}

#[test]
fn runtime_vertical_touch_drag_claims_over_enclosing_scroll_y() {
    struct Page {
        wheel: WheelPickerState,
        items: Vec<WheelOption<i32>>,
        value: i32,
    }
    fn view(s: &Page, _: &mut Cx<Page>) -> El {
        let k = Kit::neutral(true);
        col()
            .key("page-scroll")
            .size(220.0, 260.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .w_full()
                    .h(800.0)
                    .padding(16.0)
                    .child(
                        WheelPicker::new(&s.wheel, &s.items)
                            .key("inner-wheel")
                            .value(Some(s.value))
                            .width(120.0)
                            .item_height(40.0)
                            .visible_count(5)
                            .label("Count")
                            .on_edit(|st: &mut Page| &mut st.wheel)
                            .on_change(|st: &mut Page, v| st.value = v)
                            .build(&k),
                    ),
            )
    }
    let items: Vec<_> = (0..10).map(|i| WheelOption::new(i, i.to_string())).collect();
    let mut rt = Runtime::new(
        Page { wheel: WheelPickerState::at(0), items, value: 0 },
        view,
        (220.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let r = el_info(&rt, "inner-wheel").rect;
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    rt.touch(1, TouchPhase::Started, cx, cy, 0.0);
    rt.touch(1, TouchPhase::Moved, cx, cy - 20.0, 0.05);
    rt.touch(1, TouchPhase::Moved, cx, cy - 80.0, 0.15);
    rt.touch(1, TouchPhase::Ended, cx, cy - 80.0, 0.35);
    rt.frame(0.4);

    assert!(rt.state.value >= 2, "wheel should advance on vertical drag, got {}", rt.state.value);
    let scroll_y = el_info(&rt, "page-scroll").scrolled[1];
    assert!(scroll_y.abs() < 1.0, "enclosing scroll_y should stay put, scrolled {scroll_y}");
}

#[test]
fn date_wheel_leap_year_and_month_clamping_and_range() {
    let min = DateValue::new(2023, 3, 10).unwrap();
    let max = DateValue::new(2026, 11, 20).unwrap();

    // Leap year Feb 29 -> non-leap year Feb 28.
    let mut st = DateWheelState::new(DateValue::new(2024, 2, 29).unwrap());
    assert_eq!(st.set_year(2025, min, max), DateValue::new(2025, 2, 28).unwrap());
    assert_eq!(st.day.selected_index(), Some(27));

    // Jan 31 -> Feb 29 on leap year, Feb 28 on non-leap year.
    let _ = st.set_value(DateValue::new(2024, 1, 31).unwrap(), min, max, false);
    assert_eq!(st.set_month(2, min, max), DateValue::new(2024, 2, 29).unwrap());
    let _ = st.set_value(DateValue::new(2025, 1, 31).unwrap(), min, max, false);
    assert_eq!(st.set_month(2, min, max), DateValue::new(2025, 2, 28).unwrap());

    // Range clamping and disabled out-of-range months/days.
    assert_eq!(clamp_date_to_range(DateValue::new(2023, 1, 1).unwrap(), Some(min), Some(max)), min);
    assert_eq!(clamp_date_to_range(DateValue::new(2026, 12, 31).unwrap(), Some(min), Some(max)), max);

    let months_2023 = build_month_options(2023, min, max, None, true);
    assert!(months_2023[0].disabled); // Jan 2023 < min
    assert!(months_2023[1].disabled); // Feb 2023 < min
    assert!(!months_2023[2].disabled); // Mar 2023 contains min
    assert_eq!(months_2023[2].label, "Mar");

    let days_mar_2023 = build_day_options(2023, 3, min, max);
    assert!(days_mar_2023[8].disabled); // Mar 9 < Mar 10
    assert!(!days_mar_2023[9].disabled); // Mar 10 == min

    // Runtime test: DateWheel DMY order, keyboard focus Left/Right, leap year clamp on year step.
    struct App {
        date: DateWheelState,
        changes: Vec<DateValue>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(340.0, 260.0).child(
            DateWheel::new(&s.date)
                .key("dob")
                .label("Birth date")
                .order(DateOrder::Dmy)
                .range(DateValue::new(2020, 1, 1).unwrap()..=DateValue::new(2026, 12, 31).unwrap())
                .short_months(true)
                .on_edit(|a: &mut App| &mut a.date)
                .on_change(|a: &mut App, d| a.changes.push(d))
                .build(&k),
        )
    }
    let mut rt = Runtime::new(
        App { date: DateWheelState::new(DateValue::new(2024, 2, 29).unwrap()), changes: Vec::new() },
        view,
        (340.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // DMY physical order: day.x < month.x < year.x.
    let dx = el_info(&rt, "dob-day").rect[0];
    let mx = el_info(&rt, "dob-month").rect[0];
    let yx = el_info(&rt, "dob-year").rect[0];
    assert!(dx < mx && mx < yx, "expected DMY order, got day={dx}, month={mx}, year={yx}");

    // Verify AccessKit group and column labels.
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "dob").unwrap()["name"], "Birth date");
    assert_eq!(find_a11y(&tree, "dob-year").unwrap()["name"], "Year");
    assert_eq!(find_a11y(&tree, "dob-year").unwrap()["value"], "2024");
    assert_eq!(find_a11y(&tree, "dob-month").unwrap()["value"], "Feb");
    assert_eq!(find_a11y(&tree, "dob-day").unwrap()["value"], "29");

    // Step focus Day -> Month -> Year with Right arrow, then step Year 2024 -> 2025.
    click_key(&mut rt, "dob-day");
    assert_eq!(focused_key(&rt).as_deref(), Some("dob-day"));
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("dob-month"));
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("dob-year"));
    send_key(&mut rt, Key::Down);

    assert_eq!(rt.state.date.value(), DateValue::new(2025, 2, 28).unwrap());
    assert_eq!(rt.state.changes.last().copied(), DateValue::new(2025, 2, 28));
}

#[test]
fn time_wheel_12h_24h_minute_step_and_rollover() {
    assert_eq!(normalize_minute_step(0), 1);
    assert_eq!(normalize_minute_step(90), 59);
    let q = minute_options(15);
    assert_eq!(q.iter().map(|o| o.value).collect::<Vec<_>>(), vec![0, 15, 30, 45]);
    assert_eq!(snap_minute_step(22, 15), (1, 15));
    assert_eq!(snap_minute_step(23, 15), (2, 30));

    // Minute-step rollover across midnight (24h) and noon (12h AM -> PM).
    let mut st = TimeWheelState::new(TimeValue::hm(23, 55).unwrap());
    assert_eq!(
        st.step_minute_with_rollover(1, 5, true, HourCycle::H24),
        TimeValue::hm(0, 0).unwrap()
    );
    assert_eq!(
        st.step_minute_with_rollover(-1, 15, true, HourCycle::H24),
        TimeValue::hm(23, 45).unwrap()
    );

    let _ = st.set_value(TimeValue::hm(11, 45).unwrap(), HourCycle::H12, 15, false);
    assert_eq!(
        st.step_minute_with_rollover(1, 15, true, HourCycle::H12),
        TimeValue::hm(12, 0).unwrap()
    );
    assert!(st.value().is_pm());
    assert_eq!(st.period.selected_index(), Some(1));

    // Without rollover, hour stays fixed while minute wraps.
    assert_eq!(
        st.step_minute_with_rollover(-1, 15, false, HourCycle::H12),
        TimeValue::hm(12, 45).unwrap()
    );

    // Runtime test: H12 -> H24 switch preserves canonical time, minute rollover works via keys.
    struct App {
        time: TimeWheelState,
        cycle: HourCycle,
        step: u8,
        rollover: bool,
        changes: Vec<TimeValue>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(340.0, 260.0).child(
            TimeWheel::new(&s.time)
                .key("alarm")
                .label("Alarm time")
                .hour_cycle(s.cycle)
                .minute_step(s.step)
                .minute_rollover(s.rollover)
                .on_edit(|a: &mut App| &mut a.time)
                .on_change(|a: &mut App, t| a.changes.push(t))
                .build(&k),
        )
    }
    let mut rt = Runtime::new(
        App {
            time: TimeWheelState::new(TimeValue::hm(14, 45).unwrap()),
            cycle: HourCycle::H12,
            step: 15,
            rollover: true,
            changes: Vec::new(),
        },
        view,
        (340.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "alarm").unwrap()["name"], "Alarm time");
    assert_eq!(find_a11y(&tree, "alarm-hour").unwrap()["value"], "02");
    assert_eq!(find_a11y(&tree, "alarm-minute").unwrap()["value"], "45");
    assert_eq!(find_a11y(&tree, "alarm-period").unwrap()["value"], "PM");

    // Step minute 45 -> 00 rolls hour from 14:45 (02:45 PM) to 15:00 (03:00 PM).
    click_key(&mut rt, "alarm-minute");
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.time.value(), TimeValue::hm(15, 0).unwrap());

    // Toggle period PM -> AM via Right then Up -> 03:00.
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("alarm-period"));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), TimeValue::hm(3, 0).unwrap());

    // Switching to H24 hides period column and preserves 03:00.
    rt.update(|a, _| a.cycle = HourCycle::H24);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "alarm-hour").unwrap()["value"], "03");
    assert!(find_a11y(&tree, "alarm-period").is_none());

    // Step hour 03 -> 04 directly in H24 mode.
    click_key(&mut rt, "alarm-hour");
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.time.value(), TimeValue::hm(4, 0).unwrap());
}

#[test]
fn wheel_picker_shared_reuses_rc_options_and_steps_selection() {
    struct App {
        wheel: WheelPickerState,
        items: std::rc::Rc<[WheelOption<u32>]>,
        selected: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        WheelPicker::shared(&s.wheel, std::rc::Rc::clone(&s.items))
            .key("shared-wheel")
            .value(Some(s.selected))
            .on_edit(|a: &mut App| &mut a.wheel)
            .on_change(|a: &mut App, v| a.selected = v)
            .build(&k)
    }

    let items: std::rc::Rc<[WheelOption<u32>]> = std::rc::Rc::from([
        WheelOption::new(10, "Ten"),
        WheelOption::new(20, "Twenty"),
        WheelOption::new(30, "Thirty"),
    ]);
    let mut rt = Runtime::new(
        App { wheel: WheelPickerState::at(0), items, selected: 10 },
        view,
        (200.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "shared-wheel");
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.selected, 20);
}

#[test]
fn wheel_picker_math_and_picker_guard_extreme_deltas_and_non_finite_offsets() {
    use super::math::apply_bounds;

    assert_eq!(step_enabled_index(Some(0), i32::MIN, 5, true, |_| false), Some(2));
    assert_eq!(step_enabled_index(Some(0), i32::MAX, 5, true, |_| false), Some(2));
    assert_eq!(step_enabled_index(Some(2), i32::MIN, 5, false, |_| false), Some(0));
    assert_eq!(step_enabled_index(Some(2), i32::MAX, 5, false, |_| false), Some(4));

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for looping in [false, true] {
            for rubber in [false, true] {
                assert_eq!(apply_bounds(bad, 5, looping, rubber), 0.0);
                assert_eq!(apply_bounds(bad, 0, looping, rubber), 0.0);
            }
        }
    }

    let k = Kit::neutral(true);
    let items = [WheelOption::new(0, "Zero"), WheelOption::new(1, "One"), WheelOption::new(2, "Two")];
    let mut st = WheelPickerState::new();
    st.set_offset(1.0e308);
    st.scroll_to_index(0, items.len(), false, true);
    let (moving, _, settled) = st.step_motion(0.0);
    assert!(!moving);
    assert_eq!(settled, Some(0));
    assert_eq!(st.phase(), WheelPhase::Idle);
    assert_eq!(st.offset(), 0.0);
    assert_eq!(st.step_motion(1.0 / 60.0), (false, false, None));

    let mut poll_rt = Runtime::new(
        WheelPickerState::new(),
        |_: &WheelPickerState, _: &mut Cx<WheelPickerState>| col(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    poll_rt.frame(0.0);
    poll_rt.update(|s, tx| {
        s.set_offset(1.0e308);
        s.scroll_to_index(0, items.len(), false, true);
        assert_eq!(s.poll(0.0, tx), Some(0));
    });
    assert_eq!(poll_rt.state.phase(), WheelPhase::Idle);
    assert_eq!(poll_rt.state.offset(), 0.0);

    for extreme in [1.0e30, -1.0e30, f64::MAX, f64::MIN] {
        for looping in [false, true] {
            let mut drag_st = WheelPickerState::new();
            drag_st.begin_drag(extreme, Some(0));
            let (sel, off) = WheelPicker::new(&drag_st, &items).looping(looping).resolve_selection_and_offset();
            assert!(sel.is_some());
            assert!(off.is_finite());
            if looping {
                assert!(0.0 <= off && off < items.len() as f64);
            }
            drop(WheelPicker::new(&drag_st, &items).looping(looping).build(&k));
        }
    }
}

#[test]
fn option_caches_reuse_entries_and_evict_fifo() {
    use std::rc::Rc;

    use super::date::cached_year_options;
    use super::time::cached_minutes;

    for step in 40..=55 {
        drop(cached_minutes(step));
    }
    for step in 20..=35 {
        drop(cached_minutes(step));
    }
    let m20 = cached_minutes(20);
    let m21 = cached_minutes(21);
    assert!(Rc::ptr_eq(&m20, &cached_minutes(20)));
    drop(cached_minutes(36));
    assert!(Rc::ptr_eq(&m21, &cached_minutes(21)));
    assert!(!Rc::ptr_eq(&m20, &cached_minutes(20)));

    for year in 4000..4008 {
        drop(cached_year_options(year, year));
    }
    for year in 5000..5008 {
        drop(cached_year_options(year, year));
    }
    let y0 = cached_year_options(5000, 5000);
    let y1 = cached_year_options(5001, 5001);
    assert!(Rc::ptr_eq(&y0, &cached_year_options(5000, 5000)));
    drop(cached_year_options(5008, 5008));
    assert!(Rc::ptr_eq(&y1, &cached_year_options(5001, 5001)));
    assert!(!Rc::ptr_eq(&y0, &cached_year_options(5000, 5000)));
}
