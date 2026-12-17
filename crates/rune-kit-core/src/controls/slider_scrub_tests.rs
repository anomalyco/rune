use rune::a11y::{Action, ActionData};
use rune::{Color, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, SystemAccent, TouchPhase, col, row};

use super::*;

struct ScrubHarness {
    value: f32,
    range: RangeInclusive<f32>,
    step: f32,
    keyboard_step: f32,
    knobless: bool,
    fill: bool,
    mixed: bool,
    rtl: bool,
    disabled: bool,
    width: f32,
    container_w: f32,
    size: ControlSize,
    state: State,
    with_on_cancel: bool,
    events: Vec<(f32, bool)>,
    cancels: u32,
}

impl Default for ScrubHarness {
    fn default() -> Self {
        Self {
            value: 30.0,
            range: 0.0..=120.0,
            step: 0.0,
            keyboard_step: 0.0,
            knobless: true,
            fill: true,
            mixed: false,
            rtl: false,
            disabled: false,
            width: 200.0,
            container_w: 200.0,
            size: ControlSize::Regular,
            state: State::Rest,
            with_on_cancel: false,
            events: Vec::new(),
            cancels: 0,
        }
    }
}

fn scrub_view(s: &ScrubHarness, _: &mut Cx<ScrubHarness>) -> El {
    let k = Kit::neutral(true);
    let mut slider = Slider::new("scrub", s.value)
        .range(s.range.clone())
        .step(s.step)
        .keyboard_step(s.keyboard_step)
        .label("Playback position")
        .hide_label()
        .control_size(s.size)
        .width(s.width)
        .mixed(s.mixed)
        .state(if s.disabled { State::Disabled } else { s.state })
        .on_change(|s: &mut ScrubHarness, v, done| {
            s.value = v;
            s.mixed = false;
            s.events.push((v, done));
        });
    if s.knobless {
        slider = slider.knobless();
    }
    if s.fill {
        slider = slider.fill();
    }
    if s.with_on_cancel {
        slider = slider.on_cancel(|s: &mut ScrubHarness| {
            s.cancels += 1;
        });
    }
    let mut inner = col().w(s.container_w).child(slider.build(&k));
    if s.rtl {
        inner = inner.dir(Direction::Rtl);
    }
    col().padding(20.0).child(inner)
}

fn mount(s: ScrubHarness) -> Runtime<ScrubHarness> {
    let mut rt = Runtime::new(s, scrub_view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt
}

fn maybe_rect(rt: &Runtime<ScrubHarness>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

fn rect_of(rt: &Runtime<ScrubHarness>, key: &str) -> [f32; 4] {
    maybe_rect(rt, key).unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn press_key(rt: &mut Runtime<ScrubHarness>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn assert_rect_near(actual: [f32; 4], expected: [f32; 4], label: &str) {
    for i in 0..4 {
        assert!(
            (actual[i] - expected[i]).abs() < 0.75,
            "{label}[{i}]: got {actual:?}, expected {expected:?}",
        );
    }
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn knobless_bar_omits_knob_fills_linearly_and_moves_focus_ring_to_track() {
    let k = Kit::neutral(true);
    let ring_border = k.c.border_focus.premul_srgb(1.0);
    let pink = Color { r: 1.0, g: 0.0, b: 0.5, a: 1.0 };
    let default_ring = pink.alpha(0.5).premul_srgb(1.0);

    // Check fill geometry at 0%, 25%, 50%, 100% in LTR and RTL.
    for rtl in [false, true] {
        for ratio in [0.0_f32, 0.25, 0.5, 1.0] {
            let rt = mount(ScrubHarness {
                value: ratio * 120.0,
                rtl,
                size: ControlSize::ExtraLarge,
                ..Default::default()
            });
            assert!(maybe_rect(&rt, "knob").is_none(), "knobless slider must not render knob");
            let s = rect_of(&rt, "scrub");
            let t = rect_of(&rt, "track");
            let f = rect_of(&rt, "fill");
            assert!((s[2] - 200.0).abs() < 0.5 && (s[3] - 36.0).abs() < 0.5, "slider rect: {s:?}");
            assert!((t[2] - 200.0).abs() < 0.5 && (t[3] - 6.0).abs() < 0.5, "track rect: {t:?}");
            let expected_w = ratio * s[2];
            assert!(
                (f[2] - expected_w).abs() < 0.75,
                "rtl={rtl} ratio={ratio}: fill width expected {expected_w}, got {f:?}",
            );
            if rtl {
                let expected_right = s[0] + s[2];
                assert!(
                    ((f[0] + f[2]) - expected_right).abs() < 0.75,
                    "rtl ratio={ratio}: fill right edge expected {expected_right}, got {f:?}",
                );
            } else {
                assert!(
                    (f[0] - s[0]).abs() < 0.75,
                    "ltr ratio={ratio}: fill left edge expected {}, got {f:?}",
                    s[0],
                );
            }
        }
    }

    // Live Tab focus and forced State::Focus outline the track rail (not a missing knob).
    let mut rt = mount(ScrubHarness::default());
    rt.set_tab_visits_controls(true);
    rt.set_system_accent(SystemAccent::new(pink, pink));
    rt.frame(1.0 / 60.0);
    press_key(&mut rt, Key::Tab);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("scrub") && e.focused));
    assert!(!rt.instances.iter().any(|i| i.border == default_ring), "must not draw default ring");
    let find_ring = |rt: &Runtime<ScrubHarness>| -> [f32; 4] {
        rt.instances
            .iter()
            .find(|i| i.fill == [0.0; 4] && i.border == ring_border)
            .map(|i| i.rect)
            .expect("missing kit focus ring")
    };
    let t = rect_of(&rt, "track");
    assert_rect_near(find_ring(&rt), [t[0] - 4.0, t[1] - 4.0, t[2] + 8.0, t[3] + 8.0], "live focus ring");

    let forced = mount(ScrubHarness { state: State::Focus, ..Default::default() });
    let ft = rect_of(&forced, "track");
    assert_rect_near(find_ring(&forced), [ft[0] - 4.0, ft[1] - 4.0, ft[2] + 8.0, ft[3] + 8.0], "forced focus ring");

    // Knobless `.fill()` shrinks below the 18pt knob diameter in narrow rows.
    fn narrow_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().items_start().child(row().w(12.0).child(Slider::new("tiny", 0.5).knobless().fill().build(&k)))
    }
    let mut narrow = Runtime::new((), narrow_view, (80.0, 40.0), Env::new(true, 1.0));
    narrow.frame(0.0);
    let tiny = narrow.elements().into_iter().find(|e| e.key.as_deref() == Some("tiny")).unwrap();
    assert!((tiny.rect[2] - 12.0).abs() < 0.5, "knobless fill shrinks below knob_d: {:?}", tiny.rect);

    // Forced states schedule zero idle animation frames.
    fn states_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(Slider::new("k-rest", 0.5).knobless().state(State::Rest).build(&k))
            .child(Slider::new("k-hover", 0.5).knobless().state(State::Hover).build(&k))
            .child(Slider::new("k-pressed", 0.5).knobless().state(State::Pressed).build(&k))
            .child(Slider::new("k-focus", 0.5).knobless().state(State::Focus).build(&k))
            .child(Slider::new("k-disabled", 0.5).knobless().state(State::Disabled).build(&k))
    }
    let mut st = Runtime::new((), states_view, (300.0, 220.0), Env::new(true, 1.0));
    assert!(!st.frame(0.0), "static knobless sliders schedule no idle animation");
}

#[test]
fn knobless_pointer_and_touch_map_linearly_with_zero_grab_offset() {
    for rtl in [false, true] {
        let mut rt = mount(ScrubHarness { value: 60.0, range: 0.0..=120.0, rtl, ..Default::default() });
        let r = rect_of(&rt, "scrub");
        let y = r[1] + r[3] * 0.5;

        // Clicking at left + width * ratio produces exact linear ratio (0..width, no knob/2 inset).
        // Hit rects are half-open [x, x + w), so test the right edge via both near-edge click and drag.
        for ratio in [0.0_f32, 0.1, 0.25, 0.75, 0.995] {
            let x = r[0] + r[2] * ratio;
            let expected = if rtl { (1.0 - ratio) * 120.0 } else { ratio * 120.0 };
            rt.pointer_down(x, y);
            rt.frame(1.0 / 60.0);
            assert!(
                (rt.state.value - expected).abs() < 0.05,
                "rtl={rtl} ratio={ratio}: expected {expected}, got {}",
                rt.state.value,
            );
            assert_eq!(rt.state.events.last().map(|e| e.1), Some(false));
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.events.last().map(|e| e.1), Some(true));
        }

        // Dragging to exact left/right edges and beyond clamps cleanly to 0.0 and 120.0.
        rt.pointer_down(r[0] + r[2] * 0.5, y);
        rt.pointer_move(r[0] + r[2], y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.value, if rtl { 0.0 } else { 120.0 });
        rt.pointer_move(r[0] - 20.0, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.value, if rtl { 120.0 } else { 0.0 });
        rt.pointer_up(r[0] - 20.0, y);
        rt.frame(1.0 / 60.0);

        // Pressing 1 pt from the current value (inside KNOB_GRAB_SLOP) still jumps immediately
        // and drags with zero grab offset.
        rt.update(|s, _| {
            s.value = 60.0;
            s.events.clear();
        });
        rt.frame(1.0 / 60.0);
        let near_mid = r[0] + r[2] * 0.5 + 1.0;
        let expected_near = if rtl { (0.5 - 1.0 / r[2]) * 120.0 } else { (0.5 + 1.0 / r[2]) * 120.0 };
        rt.pointer_down(near_mid, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.events.len(), 1, "knobless press near current value must jump on Down");
        assert!(
            (rt.state.value - expected_near).abs() < 0.05,
            "rtl={rtl}: near-current press expected {expected_near}, got {}",
            rt.state.value,
        );

        let target_x = r[0] + r[2] * 0.8;
        let expected_move = if rtl { 0.2 * 120.0 } else { 0.8 * 120.0 };
        rt.pointer_move(target_x, y);
        rt.frame(1.0 / 60.0);
        assert!(
            (rt.state.value - expected_move).abs() < 0.05,
            "rtl={rtl}: drag must have zero grab offset: expected {expected_move}, got {}",
            rt.state.value,
        );
        rt.pointer_up(target_x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.events.last().map(|e| e.1), Some(true));
    }

    // Touch drag follows the exact same linear mapping.
    let mut touch_rt = mount(ScrubHarness { value: 0.0, range: 0.0..=100.0, ..Default::default() });
    let r = rect_of(&touch_rt, "scrub");
    let y = r[1] + r[3] * 0.5;
    touch_rt.touch(1, TouchPhase::Started, r[0] + r[2] * 0.3, y, 0.0);
    touch_rt.frame(1.0 / 60.0);
    assert!((touch_rt.state.value - 30.0).abs() < 0.05, "touch start: {}", touch_rt.state.value);
    touch_rt.touch(1, TouchPhase::Moved, r[0] + r[2] * 0.65, y, 0.02);
    touch_rt.frame(1.0 / 60.0);
    assert!((touch_rt.state.value - 65.0).abs() < 0.05, "touch move: {}", touch_rt.state.value);
    touch_rt.touch(1, TouchPhase::Ended, r[0] + r[2] * 0.65, y, 0.04);
    touch_rt.frame(1.0 / 60.0);
    assert_eq!(touch_rt.state.events.last().map(|e| e.1), Some(true));
}

#[test]
fn knobless_cancel_restores_value_or_invokes_on_cancel_and_composes_with_mixed() {
    // Without on_cancel: Escape and cancel_pointer restore the pre-drag value via on_change(pre, true).
    let mut rt = mount(ScrubHarness { value: 42.0, with_on_cancel: false, ..Default::default() });
    let r = rect_of(&rt, "scrub");
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + r[2] * 0.9, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 108.0).abs() < 0.1);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.value, 42.0, "Escape restores pre-drag value on knobless slider");
    assert_eq!(rt.state.events.last(), Some(&(42.0, true)));
    rt.pointer_up(r[0] + r[2] * 0.9, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 42.0);

    rt.pointer_down(r[0] + r[2] * 0.1, y);
    rt.frame(1.0 / 60.0);
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 42.0, "cancel_pointer restores pre-drag value on knobless slider");

    // With on_cancel: Escape calls on_cancel instead of on_change(pre, true).
    let mut with_cancel = mount(ScrubHarness { value: 42.0, with_on_cancel: true, ..Default::default() });
    let r = rect_of(&with_cancel, "scrub");
    let y = r[1] + r[3] * 0.5;
    with_cancel.pointer_down(r[0] + r[2] * 0.75, y);
    with_cancel.frame(1.0 / 60.0);
    let before = with_cancel.state.events.len();
    press_key(&mut with_cancel, Key::Escape);
    assert_eq!(with_cancel.state.cancels, 1);
    assert_eq!(with_cancel.state.events.len(), before, "on_cancel suppresses fallback on_change");

    // Knobless + mixed: bare rail until press, linear jump, on_cancel on Escape.
    let mut mixed = mount(ScrubHarness {
        value: 50.0,
        mixed: true,
        with_on_cancel: true,
        ..Default::default()
    });
    assert!(maybe_rect(&mixed, "fill").is_none());
    assert!(maybe_rect(&mixed, "knob").is_none());
    let r = rect_of(&mixed, "scrub");
    let y = r[1] + r[3] * 0.5;
    mixed.pointer_down(r[0] + r[2] * 0.25, y);
    mixed.frame(1.0 / 60.0);
    assert!((mixed.state.value - 30.0).abs() < 0.05);
    assert!(maybe_rect(&mixed, "fill").is_some(), "fill mounts after leaving mixed");
    assert!(maybe_rect(&mixed, "knob").is_none(), "knob stays omitted in knobless mode");
    press_key(&mut mixed, Key::Escape);
    assert_eq!(mixed.state.cancels, 1);
}

#[test]
fn keyboard_step_decouples_discrete_keyboard_and_a11y_stepping_from_continuous_pointer() {
    // Continuous pointer scrub (step = 0.0) + 5-second keyboard step on 0..=120s.
    let mut rt = mount(ScrubHarness {
        value: 0.0,
        range: 0.0..=120.0,
        step: 0.0,
        keyboard_step: 5.0,
        ..Default::default()
    });
    let r = rect_of(&rt, "scrub");
    let y = r[1] + r[3] * 0.5;

    // Pointer click at 12.345 / 120.0 produces continuous value (not quantized to 5s).
    let ratio = 12.345_f32 / 120.0;
    rt.pointer_down(r[0] + r[2] * ratio, y);
    rt.pointer_up(r[0] + r[2] * ratio, y);
    rt.frame(1.0 / 60.0);
    assert!(
        (rt.state.value - 12.345).abs() < 0.05,
        "pointer drag must stay continuous: got {}",
        rt.state.value,
    );
    let scrubbed = rt.state.value;

    // Keyboard Right/Left step by exact +5.0 / -5.0 from the unquantized value.
    rt.update(|_, tx| tx.focus("scrub", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    assert!((rt.state.value - (scrubbed + 5.0)).abs() < 1e-3, "Right +5: {}", rt.state.value);
    assert_eq!(rt.state.events.last().map(|e| e.1), Some(true));

    press_key(&mut rt, Key::Left);
    assert!((rt.state.value - scrubbed).abs() < 1e-3, "Left -5: {}", rt.state.value);

    // PageUp steps +10 * 5 = +50; End/Home jump to bounds.
    press_key(&mut rt, Key::PageUp);
    assert!((rt.state.value - (scrubbed + 50.0)).abs() < 1e-3, "PageUp +50: {}", rt.state.value);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.value, 120.0);
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.value, 0.0);

    // AccessKit reports range_step = 5.0, Increment/Decrement step by 5.0, SetValue stays continuous.
    let json = rt.accessibility_json();
    let node = find_a11y(&json, "scrub").expect("scrub a11y node");
    assert_eq!(node["range"], rune::rune_json::json!([0.0, 0.0, 120.0, 5.0]));

    assert!(rt.accessibility_action("scrub", Action::SetValue, Some(ActionData::NumericValue(37.25))));
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 37.25).abs() < 1e-4, "SetValue stays continuous: {}", rt.state.value);

    assert!(rt.accessibility_action("scrub", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 42.25).abs() < 1e-4, "Increment +5: {}", rt.state.value);

    assert!(rt.accessibility_action("scrub", Action::Decrement, None));
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 37.25).abs() < 1e-4, "Decrement -5: {}", rt.state.value);

    // Combined step(1.0) + keyboard_step(5.0): pointer and SetValue snap to 1.0, arrows step by 5.0.
    let mut both = mount(ScrubHarness {
        value: 10.0,
        range: 0.0..=100.0,
        step: 1.0,
        keyboard_step: 5.0,
        ..Default::default()
    });
    let br = rect_of(&both, "scrub");
    both.pointer_down(br[0] + br[2] * 0.124, br[1] + br[3] * 0.5);
    both.pointer_up(br[0] + br[2] * 0.124, br[1] + br[3] * 0.5);
    both.frame(1.0 / 60.0);
    assert_eq!(both.state.value, 12.0, "pointer snaps to step(1.0)");
    both.update(|_, tx| tx.focus("scrub", true));
    both.frame(0.0);
    press_key(&mut both, Key::Right);
    assert_eq!(both.state.value, 17.0, "keyboard steps by keyboard_step(5.0)");

    // Invalid keyboard_step values fall back to step (or span / 20.0) without moving defaults.
    for invalid in [0.0_f32, -5.0, f32::NAN, f32::INFINITY] {
        let mut fallback = mount(ScrubHarness {
            value: 20.0,
            range: 0.0..=100.0,
            step: 0.0,
            keyboard_step: invalid,
            ..Default::default()
        });
        fallback.update(|_, tx| tx.focus("scrub", true));
        fallback.frame(0.0);
        press_key(&mut fallback, Key::Right);
        assert!((fallback.state.value - 25.0).abs() < 1e-4, "invalid {invalid} falls back to span/20");
    }

    // Disabled knobless slider ignores all interactions.
    let mut dis = mount(ScrubHarness {
        value: 40.0,
        keyboard_step: 5.0,
        disabled: true,
        ..Default::default()
    });
    let dr = rect_of(&dis, "scrub");
    dis.pointer_down(dr[0] + dr[2] * 0.8, dr[1] + dr[3] * 0.5);
    dis.pointer_up(dr[0] + dr[2] * 0.8, dr[1] + dr[3] * 0.5);
    dis.frame(1.0 / 60.0);
    dis.update(|_, tx| tx.focus("scrub", true));
    dis.frame(0.0);
    press_key(&mut dis, Key::Right);
    assert!(!dis.accessibility_action("scrub", Action::Increment, None));
    assert_eq!(dis.state.value, 40.0);
    assert!(dis.state.events.is_empty());
}

#[test]
fn keyboard_step_non_multiple_of_step_always_moves_by_keyboard_step() {
    for (kbd_step, expected_r1, expected_r2) in [(0.4_f32, 10.4_f32, 10.8_f32), (1.5_f32, 11.5_f32, 13.0_f32)] {
        let mut rt = mount(ScrubHarness {
            value: 10.0,
            range: 0.0..=100.0,
            step: 1.0,
            keyboard_step: kbd_step,
            ..Default::default()
        });
        rt.update(|_, tx| tx.focus("scrub", true));
        rt.frame(0.0);

        // Keyboard Right moves strictly forward by exact keyboard_step (never stalls or snaps to step).
        press_key(&mut rt, Key::Right);
        assert!(
            (rt.state.value - expected_r1).abs() < 1e-4,
            "step=1.0 keyboard_step={kbd_step} Right #1: expected {expected_r1}, got {}",
            rt.state.value,
        );
        press_key(&mut rt, Key::Right);
        assert!(
            (rt.state.value - expected_r2).abs() < 1e-4,
            "step=1.0 keyboard_step={kbd_step} Right #2: expected {expected_r2}, got {}",
            rt.state.value,
        );

        // Keyboard Left reverses by exact keyboard_step.
        press_key(&mut rt, Key::Left);
        assert!(
            (rt.state.value - expected_r1).abs() < 1e-4,
            "step=1.0 keyboard_step={kbd_step} Left #1: expected {expected_r1}, got {}",
            rt.state.value,
        );
        press_key(&mut rt, Key::Left);
        assert!(
            (rt.state.value - 10.0).abs() < 1e-4,
            "step=1.0 keyboard_step={kbd_step} Left #2: expected 10.0, got {}",
            rt.state.value,
        );

        // AccessKit Increment/Decrement step by exact keyboard_step.
        assert!(rt.accessibility_action("scrub", Action::Increment, None));
        rt.frame(1.0 / 60.0);
        assert!(
            (rt.state.value - expected_r1).abs() < 1e-4,
            "step=1.0 keyboard_step={kbd_step} Increment: expected {expected_r1}, got {}",
            rt.state.value,
        );
        assert!(rt.accessibility_action("scrub", Action::Decrement, None));
        rt.frame(1.0 / 60.0);
        assert!(
            (rt.state.value - 10.0).abs() < 1e-4,
            "step=1.0 keyboard_step={kbd_step} Decrement: expected 10.0, got {}",
            rt.state.value,
        );

        // Pointer clicks and AccessKit SetValue still snap to step(1.0).
        let r = rect_of(&rt, "scrub");
        rt.pointer_down(r[0] + r[2] * 0.124, r[1] + r[3] * 0.5);
        rt.pointer_up(r[0] + r[2] * 0.124, r[1] + r[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.value, 12.0, "pointer still snaps to step(1.0)");

        assert!(rt.accessibility_action("scrub", Action::SetValue, Some(ActionData::NumericValue(14.4))));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.value, 14.0, "SetValue still snaps to step(1.0)");
    }
}
