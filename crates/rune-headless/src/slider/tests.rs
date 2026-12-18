use std::cell::Cell;

use rune::a11y::{Action, ActionData};
use rune::{Cx, Direction, DragHandler, El, Env, Key, KeyEvent, Mods, Phase, Runtime, col, el, row};

use super::{
    DragGeometry, RangeHandle, RangeSlider, RangeSliderSpec, Slider, SliderChangePhase,
    SliderSpec, normalize_range,
    pointer_frac, step_slider_drag,
};

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn slider_spec_normalizes_clamps_snaps_and_steps() {
    assert_eq!(normalize_range(f32::NAN..=10.0), (0.0, 1.0));
    assert_eq!(normalize_range(0.0..=f32::INFINITY), (0.0, 1.0));
    assert_eq!(normalize_range(5.0..=2.0), (5.0, 5.0));

    let s = SliderSpec::new(150.0, 0.0..=100.0, 5.0, 0.0, 16.0, false, false);
    assert_eq!(s.value, 100.0);
    assert_eq!(s.kbd_step, 5.0);
    assert_eq!(s.snap(12.4), 10.0);
    assert_eq!(s.snap(12.6), 15.0);
    assert_eq!(s.step_by(20.0, 1), 25.0);
    assert_eq!(s.step_by(20.0, -10), 0.0);
    assert_eq!(s.limit(false), 0.0);
    assert_eq!(s.limit(true), 100.0);
    assert_eq!(s.value_from_a11y(20.0, f64::NAN), 20.0);
    assert_eq!(s.value_from_a11y(20.0, 33.0), 35.0);

    // Explicit keyboard_step steps independently without re-snapping onto drag `step`.
    let indep = SliderSpec::new(10.0, 0.0..=20.0, 1.0, 0.4, 0.0, true, false);
    assert!((indep.step_by(10.0, 1) - 10.4).abs() < 1e-5);
    assert_eq!(indep.knob, 0.0);

    // Mixed omits numeric a11y value via NaN; NaN input value clamps to min.
    let mixed = SliderSpec::new(f32::NAN, 10.0..=50.0, 0.0, 0.0, 12.0, false, true);
    assert_eq!(mixed.value, 10.0);
    assert!(mixed.a11y_value().is_nan());
    assert_eq!(mixed.kbd_step, 2.0);

    // Collapsed range does not divide by zero.
    let flat = SliderSpec::new(5.0, 5.0..=5.0, 0.0, 0.0, -4.0, false, false);
    assert_eq!(flat.frac(5.0), 0.0);
    assert_eq!(flat.step_by(5.0, 1), 5.0);
    assert_eq!(flat.knob, 0.0);
}

#[test]
fn headless_slider_aria_keyboard_and_a11y_actions() {
    struct App {
        value: f32,
        events: Vec<(f32, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Slider::new("vol", s.value)
            .range(0.0..=100.0)
            .step(5.0)
            .label("Volume")
            .value_text(format!("{:.0}%", s.value))
            .content(el().size(200.0, 24.0))
            .on_change(|s: &mut App, v, done| {
                s.value = v;
                s.events.push((v, done));
            })
            .build()
    }

    let mut rt = Runtime::new(App { value: 25.0, events: vec![] }, view, (240.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "vol").expect("slider a11y node");
    assert_eq!(node["role"], "slider");
    assert_eq!(node["name"], "Volume");
    assert_eq!(node["value"], "25%");
    assert_eq!(node["range"], rune::rune_json::json!([25.0, 0.0, 100.0, 5.0]));

    rt.update(|_, tx| tx.focus("vol", true));
    rt.frame(0.0);

    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.value, 30.0);
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.value, 35.0);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.value, 30.0);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.value, 25.0);
    press_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.value, 75.0);
    press_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.value, 25.0);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.value, 100.0);
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.value, 0.0);

    assert!(rt.accessibility_action("vol", Action::SetValue, Some(ActionData::NumericValue(42.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 40.0);
    assert!(rt.accessibility_action("vol", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 45.0);
    assert!(rt.accessibility_action("vol", Action::Decrement, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 40.0);
    assert!(rt.state.events.iter().all(|(_, done)| *done));
}

#[test]
fn headless_slider_drag_cancel_rtl_and_disabled() {
    struct App {
        value: f32,
        rtl: bool,
        disabled: bool,
        custom_cancel: bool,
        mixed: bool,
        events: Vec<(f32, bool)>,
        cancels: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut sl = Slider::new("s", s.value)
            .range(0.0..=100.0)
            .knob_size(20.0)
            .mixed(s.mixed)
            .disabled(s.disabled)
            .label("Level")
            .content(el().size(220.0, 24.0))
            .on_change(|s: &mut App, v, done| {
                s.value = v;
                s.events.push((v, done));
            });
        if s.mixed {
            sl = sl.value_text("Mixed");
        }
        if s.custom_cancel {
            sl = sl.on_cancel(|s: &mut App| s.cancels += 1);
        }
        let dir = if s.rtl { Direction::Rtl } else { Direction::Ltr };
        col().dir(dir).child(sl.build())
    }

    let mut rt = Runtime::new(
        App { value: 20.0, rtl: false, disabled: false, custom_cancel: false, mixed: false, events: vec![], cancels: 0 },
        view,
        (260.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Drag and cancel with Escape restores pre-drag value (20.0) with done=true.
    let r = rect_of(&rt, "s");
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + 10.0 + 160.0, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 80.0).abs() < 0.5);
    assert_eq!(rt.state.events.last().map(|e| e.1), Some(false));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.value, 20.0);
    assert_eq!(rt.state.events.last(), Some(&(20.0, true)));
    rt.pointer_up(r[0] + 10.0 + 160.0, y);
    rt.frame(1.0 / 60.0);

    // Custom on_cancel replaces fallback on_change restore.
    rt.update(|s, _| {
        s.custom_cancel = true;
        s.events.clear();
    });
    rt.frame(0.0);
    rt.pointer_down(r[0] + 10.0 + 140.0, y);
    rt.frame(1.0 / 60.0);
    let len_before = rt.state.events.len();
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.cancels, 1);
    assert_eq!(rt.state.events.len(), len_before);
    rt.pointer_up(r[0] + 10.0 + 140.0, y);
    rt.frame(1.0 / 60.0);

    // RTL reverses drag coordinates and Left/Right arrow keys.
    rt.update(|s, _| {
        s.value = 20.0;
        s.rtl = true;
        s.custom_cancel = false;
    });
    rt.frame(0.0);
    let r = rect_of(&rt, "s");
    rt.pointer_down(r[0] + 10.0, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.value - 100.0).abs() < 0.5, "RTL left edge is max: {}", rt.state.value);
    rt.pointer_up(r[0] + 10.0, y);
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| tx.focus("s", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    assert!((rt.state.value - 95.0).abs() < 0.5, "RTL Right decrements");
    press_key(&mut rt, Key::Left);
    assert!((rt.state.value - 100.0).abs() < 0.5, "RTL Left increments");

    // Mixed omits value_now in accessibility_json.
    rt.update(|s, _| s.mixed = true);
    rt.frame(0.0);
    let node = find_a11y(&rt.accessibility_json(), "s").unwrap().clone();
    assert_eq!(node["value"], "Mixed");
    assert_eq!(node["range"], rune::rune_json::json!([null, 0.0, 100.0, 5.0]));

    // Disabled strips handlers and marks disabled.
    rt.update(|s, _| {
        s.mixed = false;
        s.disabled = true;
        s.value = 50.0;
        s.events.clear();
    });
    rt.frame(0.0);
    let node = find_a11y(&rt.accessibility_json(), "s").unwrap().clone();
    assert!(has_state(&node, "disabled"));
    rt.pointer_down(r[0] + 10.0, y);
    rt.pointer_up(r[0] + 10.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty());
    assert_eq!(rt.state.value, 50.0);
}

#[test]
fn range_slider_spec_and_headless_runtime_behaviour() {
    let spec = RangeSliderSpec::new(48.0, 52.0, 0.0..=100.0, 5.0, 10.0, 16.0, 200.0);
    assert!((spec.high - spec.low) >= 10.0, "min_gap enforced on init");
    assert_eq!(spec.bounds(RangeHandle::Low, 20.0, 80.0), (0.0, 70.0));
    assert_eq!(spec.bounds(RangeHandle::High, 20.0, 80.0), (30.0, 100.0));
    assert_eq!(spec.step_by(RangeHandle::Low, 65.0, 80.0, 1), 70.0);
    assert_eq!(spec.step_by(RangeHandle::Low, 70.0, 80.0, 1), 70.0);
    assert_eq!(spec.limit_for(RangeHandle::Low, 20.0, 80.0, true), 70.0);
    assert_eq!(spec.limit_for(RangeHandle::High, 20.0, 80.0, false), 30.0);

    struct App {
        low: f32,
        high: f32,
        cancels: u32,
        use_cancel: bool,
        disabled: bool,
        events: Vec<(RangeHandle, f32, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut rs = RangeSlider::new("clip", s.low, s.high)
            .range(0.0..=100.0)
            .step(10.0)
            .min_gap(10.0)
            .fallback_width(200.0)
            .label("Clip")
            .low_value_text(format!("{:.0}%", s.low))
            .high_value_text(format!("{:.0}%", s.high))
            .disabled(s.disabled)
            .container(row().size(200.0, 24.0))
            .low_handle(el().size(100.0, 24.0))
            .high_handle(el().size(100.0, 24.0))
            .on_change(|s: &mut App, h, v, done| {
                match h {
                    RangeHandle::Low => s.low = v,
                    RangeHandle::High => s.high = v,
                }
                s.events.push((h, v, done));
            });
        if s.use_cancel {
            rs = rs.on_cancel(|s: &mut App| s.cancels += 1);
        }
        rs.build()
    }

    let mut rt = Runtime::new(
        App { low: 20.0, high: 80.0, cancels: 0, use_cancel: false, disabled: false, events: vec![] },
        view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let tree = rt.accessibility_json();
    let group = find_a11y(&tree, "clip").expect("group node");
    assert_eq!(group["role"], "group");
    assert_eq!(group["name"], "Clip");
    let lo = find_a11y(&tree, "clip-low").expect("low slider");
    assert_eq!(lo["role"], "slider");
    assert_eq!(lo["name"], "Minimum");
    assert_eq!(lo["range"], rune::rune_json::json!([20.0, 0.0, 70.0, 10.0]));
    let hi = find_a11y(&tree, "clip-high").expect("high slider");
    assert_eq!(hi["role"], "slider");
    assert_eq!(hi["name"], "Maximum");
    assert_eq!(hi["range"], rune::rune_json::json!([80.0, 30.0, 100.0, 10.0]));

    // Keyboard stepping honors min_gap.
    rt.update(|_, tx| tx.focus("clip-low", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.low, 70.0);
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.low, 0.0);

    // Drag low handle and cancel restores pre-drag value; custom on_cancel overrides restore.
    let lr = rect_of(&rt, "clip-low");
    let y = lr[1] + lr[3] * 0.5;
    rt.pointer_down(lr[0] + 60.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.low, 30.0);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.low, 0.0);
    rt.pointer_up(lr[0] + 60.0, y);
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| s.use_cancel = true);
    rt.frame(0.0);
    rt.pointer_down(lr[0] + 60.0, y);
    rt.frame(1.0 / 60.0);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.cancels, 1);
    rt.pointer_up(lr[0] + 60.0, y);
    rt.frame(1.0 / 60.0);

    // Disabled strips interaction on both handles.
    rt.update(|s, _| {
        s.disabled = true;
        s.events.clear();
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "clip-low").unwrap(), "disabled"));
    assert!(has_state(find_a11y(&tree, "clip-high").unwrap(), "disabled"));
    rt.pointer_down(lr[0] + 20.0, y);
    rt.pointer_up(lr[0] + 20.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty());
}

#[test]
fn slider_and_range_sanitize_non_finite_bounds_and_drag_inputs() {
    assert_eq!(pointer_frac(f32::NAN, 16.0, 100.0), 0.0);
    assert_eq!(pointer_frac(f32::INFINITY, 16.0, 100.0), 0.0);
    assert_eq!(pointer_frac(50.0, f32::NAN, 100.0), 0.0);
    assert_eq!(pointer_frac(50.0, 16.0, f32::INFINITY), 0.0);
    assert_eq!(pointer_frac(50.0, 16.0, f32::NAN), 0.0);
    assert_eq!(pointer_frac(50.0, 16.0, 0.0), 0.0);
    assert_eq!(pointer_frac(58.0, 16.0, 100.0), 0.5);

    let mut s = SliderSpec::new(50.0, 0.0..=100.0, 5.0, 0.0, 16.0, false, false);
    s.min = 80.0;
    s.max = 20.0;
    assert_eq!(s.snap(50.0), 80.0);
    assert_eq!(s.step_by(50.0, 1), 80.0);
    assert_eq!(s.limit(false), 80.0);
    assert_eq!(s.limit(true), 80.0);
    s.min = f32::NAN;
    s.max = 100.0;
    assert_eq!(s.snap(f64::NAN), 0.0);
    assert_eq!(s.value_from_frac(f32::NAN), 0.0);
    assert_eq!(s.limit(true), 1.0);

    let mut rs = RangeSliderSpec::new(20.0, 80.0, 0.0..=100.0, 5.0, 10.0, 16.0, 200.0);
    rs.min = 90.0;
    rs.max = 10.0;
    assert_eq!(rs.bounds(RangeHandle::Low, 20.0, 80.0), (90.0, 90.0));
    assert_eq!(rs.snap_in(50.0, 10.0, 90.0), 90.0);
    assert_eq!(rs.step_by(RangeHandle::Low, 20.0, 80.0, 1), 90.0);
    assert_eq!(rs.limit_for(RangeHandle::Low, 20.0, 80.0, false), 90.0);
    rs.min = f32::NAN;
    rs.max = f32::INFINITY;
    rs.gap = f64::NAN;
    assert_eq!(rs.bounds(RangeHandle::Low, f32::NAN, f32::NAN), (0.0, 1.0));
    assert_eq!(rs.snap_in(f64::NAN, f64::NAN, f64::NAN), 0.0);
    assert_eq!(rs.value_from_frac(f32::NAN, 0.0, 1.0), 0.0);
    assert_eq!(rs.step_by(RangeHandle::Low, f32::NAN, f32::NAN, 1), 0.0);
    rs.explicit_step = None;
    rs.kbd_step = 0.5;
    assert_eq!(rs.step_by(RangeHandle::Low, f32::NAN, f32::NAN, 1), 0.5);

    struct Probe {
        live: f32,
        events: Vec<(f32, bool)>,
        sentinel_seen: bool,
        ran: bool,
    }

    fn view(_: &Probe, _: &mut Cx<Probe>) -> El {
        el().size(200.0, 20.0).on_drag_handler(DragHandler::from_erased(|mut s, d, tx| {
            if d.phase != Phase::Down {
                return;
            }
            let spec = SliderSpec::new(25.0, 0.0..=100.0, 0.0, 0.0, 16.0, false, false);
            let live = Cell::new(25.0_f32);
            let make_geom = |cur_lx: f32, mixed: bool| DragGeometry {
                knob: 16.0,
                travel: 100.0,
                start_lx: 0.0,
                cur_lx,
                knobless: true,
                mixed,
                fallback_value: 25.0,
            };
            let to_val = |lx: f32| spec.value_from_frac(pointer_frac(lx, 16.0, 100.0));
            let mut d_probe = *d;
            d_probe.phase = Phase::Down;
            step_slider_drag(
                make_geom(f32::NAN, true),
                &live,
                s.reborrow(),
                &mut d_probe,
                tx,
                |v| spec.frac(v),
                to_val,
                |st, v, done, _| st.downcast::<Probe>().events.push((v, done)),
                None,
            );
            let sentinel = d_probe.data.is_nan();
            d_probe.phase = Phase::Move;
            step_slider_drag(
                make_geom(f32::INFINITY, false),
                &live,
                s.reborrow(),
                &mut d_probe,
                tx,
                |v| spec.frac(v),
                to_val,
                |st, v, done, _| st.downcast::<Probe>().events.push((v, done)),
                None,
            );
            d_probe.phase = Phase::Up;
            step_slider_drag(
                make_geom(f32::NEG_INFINITY, false),
                &live,
                s.reborrow(),
                &mut d_probe,
                tx,
                |v| spec.frac(v),
                to_val,
                |st, v, done, _| st.downcast::<Probe>().events.push((v, done)),
                None,
            );
            let p = s.downcast::<Probe>();
            p.live = live.get();
            p.sentinel_seen = sentinel;
            p.ran = true;
        }))
    }

    let mut rt = Runtime::new(
        Probe { live: 0.0, events: vec![], sentinel_seen: false, ran: false },
        view,
        (200.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_down(10.0, 10.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.ran);
    assert!(rt.state.sentinel_seen);
    assert_eq!(rt.state.live, 25.0);
    assert!(rt.state.events.is_empty());
}

#[test]
fn range_slider_drag_uses_rail_transform_scale_not_handle_height() {
    struct State {
        low: f32,
        high: f32,
        rail_h: f32,
        thumb_h: f32,
        rtl: bool,
        ancestor_scale: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Width 118 with knob 18 gives exact travel = 100, so each point is 1 value unit.
        let mut container = row().size(118.0, s.rail_h);
        if s.rtl {
            container = container.dir(Direction::Rtl);
        }
        let slider = RangeSlider::new("rs", s.low, s.high)
            .range(0.0..=100.0)
            .knob_size(18.0)
            .fallback_width(118.0)
            .container(container)
            .low_handle(el().size(59.0, s.thumb_h))
            .high_handle(el().size(59.0, s.thumb_h))
            .on_change(|st: &mut State, h, v, _| match h {
                RangeHandle::Low => st.low = v,
                RangeHandle::High => st.high = v,
            })
            .build();
        let inner = if (s.ancestor_scale - 1.0).abs() > f32::EPSILON {
            slider.scale(s.ancestor_scale)
        } else {
            slider
        };
        el().size(600.0, 300.0).padding(100.0).child(inner)
    }

    let cases = [
        ("shorter-thumb-touch-ltr", 44.0, 18.0, false, 1.0, 1.0),
        ("shorter-thumb-touch-rtl", 44.0, 18.0, true, 1.0, 1.0),
        ("shorter-thumb-hidpi", 44.0, 18.0, false, 1.0, 2.0),
        ("taller-thumb", 16.0, 28.0, false, 1.0, 1.0),
        ("zoomed-ancestor-shorter-thumb", 44.0, 18.0, false, 2.0, 1.0),
    ];
    for (name, rail_h, thumb_h, rtl, ancestor_scale, dpi) in cases {
        let mut rt = Runtime::new(
            State { low: 0.0, high: 100.0, rail_h, thumb_h, rtl, ancestor_scale },
            view,
            (600.0, 300.0),
            Env::new(true, dpi),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let rr = rect_of(&rt, "rs");
        let lr = rect_of(&rt, "rs-low");
        let y = lr[1] + lr[3].min(rr[3]) * 0.5;
        let x_at = |val: f32| {
            let lx = 9.0 + val;
            let frac = if rtl { (118.0 - lx) / 118.0 } else { lx / 118.0 };
            rr[0] + frac * rr[2]
        };
        rt.pointer_down(x_at(30.0), y);
        rt.frame(1.0 / 60.0);
        assert!((rt.state.low - 30.0).abs() < 1.0, "{name}: down expected ~30, got {}", rt.state.low);
        // Second move after a re-render verifies `rail_layout_w` stays populated when layout is unchanged.
        rt.pointer_move(x_at(70.0), y);
        rt.pointer_up(x_at(70.0), y);
        rt.frame(1.0 / 60.0);
        assert!((rt.state.low - 70.0).abs() < 1.0, "{name}: move expected ~70, got {}", rt.state.low);
        // Fresh drag after release + re-render exercises the newly allocated `rail_layout_w` Live.
        rt.pointer_down(x_at(15.0), y);
        rt.pointer_up(x_at(15.0), y);
        rt.frame(1.0 / 60.0);
        assert!((rt.state.low - 15.0).abs() < 1.0, "{name}: re-render drag expected ~15, got {}", rt.state.low);
    }
}

#[test]
fn slider_f64_precision_phase_cancel_and_noop_suppression() {
    struct App {
        value: f64,
        events: Vec<(f64, SliderChangePhase)>,
        flat_events: usize,
        low: f32,
        high: f32,
        range_events: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let tl = Slider::new_f64("tl", s.value)
            .range_f64(16_777_216.0..=16_777_218.0)
            .step_f64(0.5)
            .knobless(true)
            .label("Timeline")
            .content(el().size(200.0, 24.0))
            .on_change_phase_f64(|a: &mut App, v, phase| {
                a.value = v;
                a.events.push((v, phase));
            })
            .build();
        let flat = Slider::new("flat", 5.0)
            .range(5.0..=5.0)
            .label("Flat")
            .content(el().size(100.0, 24.0))
            .on_change(|a: &mut App, _, _| a.flat_events += 1)
            .build();
        let rs = RangeSlider::new("rs", s.low, s.high)
            .range(0.0..=100.0)
            .container(row().size(100.0, 24.0))
            .low_handle(el().size(20.0, 24.0))
            .high_handle(el().size(20.0, 24.0))
            .on_change(|a: &mut App, h, v, _| {
                match h {
                    RangeHandle::Low => a.low = v,
                    RangeHandle::High => a.high = v,
                }
                a.range_events += 1;
            })
            .build();
        col().child(tl).child(flat).child(rs)
    }

    let mut rt = Runtime::new(
        App {
            value: 16_777_216.5,
            events: Vec::new(),
            flat_events: 0,
            low: 0.0,
            high: 100.0,
            range_events: 0,
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let node = find_a11y(&rt.accessibility_json(), "tl").unwrap().clone();
    assert_eq!(
        node["range"],
        rune::rune_json::json!([16_777_216.5, 16_777_216.0, 16_777_218.0, 0.5])
    );

    rt.update(|_, tx| tx.focus("tl", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.value, 16_777_217.0);
    assert_eq!(rt.state.events.last(), Some(&(16_777_217.0, SliderChangePhase::Commit)));

    // Same-value SetValue and stepping past max emit no duplicate events.
    let count = rt.state.events.len();
    assert!(rt.accessibility_action(
        "tl",
        Action::SetValue,
        Some(ActionData::NumericValue(16_777_217.0)),
    ));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.len(), count);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.value, 16_777_218.0);
    let at_max = rt.state.events.len();
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.events.len(), at_max);

    // Drag cancel restores exact f64 `.5` across rebuilds with SliderChangePhase::Cancel.
    rt.update(|a, _| {
        a.value = 16_777_216.5;
        a.events.clear();
    });
    rt.frame(0.0);
    let r = rect_of(&rt, "tl");
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + 150.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last(), Some(&(16_777_217.5, SliderChangePhase::Live)));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.value, 16_777_216.5);
    assert_eq!(rt.state.events.last(), Some(&(16_777_216.5, SliderChangePhase::Cancel)));
    rt.pointer_up(r[0] + 150.0, y);
    rt.frame(1.0 / 60.0);

    // Collapsed range suppresses drag, keyboard, and a11y SetValue emissions.
    let fr = rect_of(&rt, "flat");
    rt.pointer_down(fr[0] + 10.0, fr[1] + 12.0);
    rt.pointer_move(fr[0] + 90.0, fr[1] + 12.0);
    rt.pointer_up(fr[0] + 90.0, fr[1] + 12.0);
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus("flat", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Home);
    let _ = rt.accessibility_action("flat", Action::SetValue, Some(ActionData::NumericValue(5.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.flat_events, 0);

    // Clamped RangeSlider keyboard actions emit no no-op events.
    rt.update(|_, tx| tx.focus("rs-low", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Left);
    press_key(&mut rt, Key::Home);
    rt.update(|_, tx| tx.focus("rs-high", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.range_events, 0);
}

#[test]
fn slider_stationary_click_preserves_f64_and_clamped_step_never_reverses() {
    struct App {
        value: f64,
        events: Vec<(f64, SliderChangePhase)>,
        step_val: f32,
        step_events: usize,
        low: f32,
        high: f32,
        range_events: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .child(
                Slider::new_f64("prec", s.value)
                    .range_f64(0.0..=33_554_432.0)
                    .knob_size(16.0)
                    .label("Precise")
                    .content(el().size(216.0, 24.0))
                    .on_change_phase_f64(|a: &mut App, v, phase| {
                        a.value = v;
                        a.events.push((v, phase));
                    })
                    .build(),
            )
            .child(
                Slider::new("clamped", s.step_val)
                    .range(0.0..=10.0)
                    .step(3.0)
                    .label("Clamped")
                    .content(el().size(100.0, 24.0))
                    .on_change(|a: &mut App, v, _| {
                        a.step_val = v;
                        a.step_events += 1;
                    })
                    .build(),
            )
            .child(
                RangeSlider::new("rclamped", s.low, s.high)
                    .range(0.0..=10.0)
                    .step(3.0)
                    .container(row().size(100.0, 24.0))
                    .low_handle(el().size(16.0, 24.0))
                    .high_handle(el().size(16.0, 24.0))
                    .on_change(|a: &mut App, h, v, _| {
                        match h {
                            RangeHandle::Low => a.low = v,
                            RangeHandle::High => a.high = v,
                        }
                        a.range_events += 1;
                    })
                    .build(),
            )
    }

    let mut rt = Runtime::new(
        App {
            value: 16_777_216.5,
            events: Vec::new(),
            step_val: 10.0,
            step_events: 0,
            low: 2.0,
            high: 10.0,
            range_events: 0,
        },
        view,
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Stationary click on knob (including off-center grab and zero-delta move) preserves exact f64.
    let r = rect_of(&rt, "prec");
    let y = r[1] + r[3] * 0.5;
    for dx in [108.0_f32, 112.0_f32] {
        rt.pointer_down(r[0] + dx, y);
        rt.pointer_move(r[0] + dx, y);
        rt.pointer_up(r[0] + dx, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.value, 16_777_216.5);
        assert!(rt.state.events.is_empty(), "stationary click at dx={dx} must not emit");
    }

    // Dragging away from the knob preserves f64 sub-ULP offset in relative delta.
    rt.pointer_down(r[0] + 108.0, y);
    rt.pointer_move(r[0] + 158.0, y);
    rt.pointer_up(r[0] + 158.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 25_165_824.5);

    // Clamped step on non-multiple max (0..=10, step 3, value 10) must not snap backwards to 9.
    rt.update(|_, tx| tx.focus("clamped", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.step_val, 10.0);
    assert_eq!(rt.state.step_events, 0);
    assert_eq!(SliderSpec::new(10.0, 0.0..=10.0, 3.0, 0.0, 0.0, false, false).step_by(10.0, 1), 10.0);

    // RangeSlider: high=10 + Right must not snap back to 9; high=2 + Left must not snap up to 3.
    rt.update(|_, tx| tx.focus("rclamped-high", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.high, 10.0);
    assert_eq!(rt.state.range_events, 0);
    let rspec = RangeSliderSpec::new(2.0, 10.0, 0.0..=10.0, 3.0, 0.0, 16.0, 100.0);
    assert_eq!(rspec.step_by(RangeHandle::High, 2.0, 10.0, 1), 10.0);
    assert_eq!(rspec.step_by(RangeHandle::High, 2.0, 2.0, -1), 2.0);
    assert_eq!(rspec.step_by(RangeHandle::Low, 2.0, 2.0, 1), 2.0);
}
