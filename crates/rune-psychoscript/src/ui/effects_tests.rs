//! Tests for `pressOffset`, `loop`, `bounce`, `hoverTransition` seconds, and `gradient`.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime};

use crate::{LogLevel, Script, ScriptOptions, Sources};

type Logged = Rc<RefCell<Vec<(LogLevel, String)>>>;

fn render_runtime(src: &str, viewport: (f32, f32)) -> (Runtime<Script>, Logged) {
    let logged = Rc::new(RefCell::new(Vec::new()));
    let sink = logged.clone();
    let options = ScriptOptions::new()
        .on_log(move |level, msg| sink.borrow_mut().push((level, msg.to_owned())));
    let script = Script::with_options("effects_test", Sources::single(src), options);
    assert!(
        script.error().is_none(),
        "start error: {:?}",
        script.error()
    );
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        viewport,
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    (rt, logged)
}

fn render_errors(src: &str) -> Vec<String> {
    let (rt, logged) = render_runtime(src, (300.0, 200.0));
    drop(rt);
    logged
        .borrow()
        .iter()
        .filter(|(l, _)| *l == LogLevel::Error)
        .map(|(_, m)| m.clone())
        .collect()
}

fn rect_of(rt: &Runtime<Script>, key: &str) -> [f32; 4] {
    rt.presented(key)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .0
}

fn info(rt: &Runtime<Script>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

#[test]
fn press_offset_moves_the_node_while_held() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 200, h: 100 }, [
            ui.box({ key: "cap", w: 80, h: 32, fill: "indicator", pressOffset: { y: 3 }, onPress() {} }),
        ]);
    },
};
"#;
    let (mut rt, logged) = render_runtime(src, (200.0, 100.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let rest = rect_of(&rt, "cap");
    let (x, y) = rt.find("cap").expect("cap");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    for i in 1..=30 {
        rt.frame(f64::from(i) / 120.0);
    }
    let held = rect_of(&rt, "cap");
    assert!(
        (held[1] - rest[1] - 3.0).abs() < 0.5,
        "pressOffset should sink the node 3pt: {rest:?} -> {held:?}"
    );
    assert!(
        (held[0] - rest[0]).abs() < 0.5,
        "pressOffset x defaults to 0: {rest:?} -> {held:?}"
    );
}

#[test]
fn loop_spins_slides_and_blinks_on_the_frame_clock() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 300, gap: 4 }, [
            ui.box({ key: "spin", w: 40, h: 40, fill: "indicator", loop: "spin:2" }),
            ui.box({ key: "slide", w: 40, h: 40, fill: "indicator", loop: "slide:2:0.5:0" }),
            ui.box({ key: "blink", w: 40, h: 40, fill: "indicator", loop: "blink:2:0.2" }),
            ui.box({ key: "still", w: 40, h: 40, fill: "indicator" }),
        ]);
    },
};
"#;
    let (mut rt, logged) = render_runtime(src, (300.0, 300.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    assert!(
        info(&rt, "still").loop_phase.is_none(),
        "a node without loop has no loop track"
    );
    let spin0 = info(&rt, "spin").loop_phase.expect("spin loop track");
    let slide0 = rect_of(&rt, "slide")[0];
    let mut min_opacity = f32::MAX;
    for i in 1..=60 {
        rt.frame(f64::from(i) / 60.0);
        min_opacity = min_opacity.min(info(&rt, "blink").opacity);
    }
    let spin1 = info(&rt, "spin").loop_phase.expect("spin loop track");
    assert!(
        (spin1 - spin0).abs() > 0.05,
        "spin's phase should advance: {spin0} -> {spin1}"
    );
    assert!(
        rt.presented_pose("spin").expect("spin pose").moving(),
        "a spinning node keeps moving"
    );
    assert!(
        !rt.presented_pose("still").expect("still pose").moving(),
        "an unlooped node rests"
    );
    assert!(info(&rt, "blink").loop_phase.is_some(), "blink loop track");
    assert!(
        min_opacity < 0.9,
        "blink:2:0.2 should dip opacity, lowest {min_opacity}"
    );
    assert!(
        (info(&rt, "still").opacity - 1.0).abs() < 1e-3,
        "an unlooped node stays opaque"
    );
    assert!(
        (rect_of(&rt, "slide")[0] - slide0).abs() > 1.0,
        "slide should move the node along x"
    );
}

#[test]
fn hover_transition_seconds_tween_and_zero_lands_at_once() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.row({ w: 300, h: 60 }, [
            ui.box({ key: "slow", w: 100, h: 60, hover: "control-off", hoverTransition: 0.5 }),
            ui.box({ key: "instant", w: 100, h: 60, hover: "control-off", hoverTransition: 0 }),
        ]);
    },
};
"#;
    let (mut rt, logged) = render_runtime(src, (300.0, 60.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let hover_after = |rt: &mut Runtime<Script>, key: &str| {
        let (x, y) = rt.find(key).expect(key);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.frame(2.0 / 60.0);
        info(rt, key).hover
    };
    let slow = hover_after(&mut rt, "slow");
    assert!(
        slow > 0.0 && slow < 0.5,
        "hoverTransition = 0.5 should still be tweening after 2 frames, got {slow}"
    );
    let instant = hover_after(&mut rt, "instant");
    assert!(
        (instant - 1.0).abs() < 1e-3,
        "hoverTransition = 0 should land at once, got {instant}"
    );
}

#[test]
fn gradient_shape_props_combine_in_any_order_and_over_a_frozen_style() {
    use super::{APPLIED, Geometry};
    let src = r##"
const ui = require("@rune/ui");
const RED = ui.hex("#ff0000");
const BLUE = ui.hex("#0000ff");
const STYLE = Object.freeze({ w: 40, h: 40, gradient: [RED, BLUE] });
const ANGLED = Object.freeze({ w: 40, h: 40, angle: 45 });
module.exports = {
    render() {
        return ui.col({ w: 300, gap: 4 }, [
            ui.box({ w: 40, h: 40, gradient: [RED, BLUE] }),
            ui.box({ w: 40, h: 40, gradient: [RED, BLUE], angle: 90 }),
            ui.box({ w: 40, h: 40, angle: 270, gradient: [RED, BLUE] }),
            ui.box({ w: 40, h: 40, cy: 0.75, radial: 30, gradient: [RED, ui.hex("#00ff00"), BLUE], cx: 0.25, angle: 10 }),
            ui.box(STYLE, { key: "over_style", angle: 30 }),
            ui.box(ANGLED, { key: "over_angle", gradient: [BLUE, RED] }),
            ui.box({ w: 40, h: 40, angle: 60, radial: 10, cx: 0.1 }),
        ]);
    },
};
"##;
    APPLIED.with(|a| a.borrow_mut().clear());
    let (_rt, logged) = render_runtime(src, (300.0, 600.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let applied = APPLIED.with(|a| a.borrow().clone());
    let red = rune::color::hex("#ff0000").unwrap();
    let blue = rune::color::hex("#0000ff").unwrap();
    let has = |g: Geometry, colors: &[rune::Color]| {
        applied.iter().any(|(ag, ac)| {
            *ag == g
                && ac.len() == colors.len()
                && ac
                    .iter()
                    .zip(colors)
                    .all(|(a, b)| (a.r - b.r).abs() < 1e-3 && (a.b - b.b).abs() < 1e-3)
        })
    };
    assert!(
        has(Geometry::Linear { angle: 180.0 }, &[red, blue]),
        "default angle is 180: {applied:?}"
    );
    assert!(
        has(Geometry::Linear { angle: 90.0 }, &[red, blue]),
        "angle after gradient: {applied:?}"
    );
    assert!(
        has(Geometry::Linear { angle: 270.0 }, &[red, blue]),
        "angle before gradient: {applied:?}"
    );
    assert!(
        applied.iter().any(|(g, c)| *g
            == Geometry::Radial {
                center: [0.25, 0.75],
                radius: 30.0
            }
            && c.len() == 3),
        "radial with cx/cy in any order wins over angle: {applied:?}"
    );
    assert!(
        has(Geometry::Linear { angle: 30.0 }, &[red, blue]),
        "angle over a frozen gradient: {applied:?}"
    );
    assert!(
        has(Geometry::Linear { angle: 45.0 }, &[blue, red]),
        "gradient over a frozen angle: {applied:?}"
    );
    assert!(
        !applied
            .iter()
            .any(|(g, _)| matches!(g, Geometry::Radial { radius, .. } if *radius == 10.0)),
        "shape props alone paint nothing: {applied:?}"
    );
}

#[test]
fn gradient_loop_bounce_and_hover_seconds_reject_bad_values() {
    for (prop, expr) in [
        ("gradient", "[ui.hex(\"#ff0000\")]"),
        ("gradient", "[ui.hex(\"#ff0000\"), 3]"),
        ("gradient", "\"#ff0000\""),
        ("radial", "0"),
        ("angle", "Infinity"),
        ("loop", "\"spin\""),
        ("loop", "\"spin:0\""),
        ("loop", "\"wobble:1\""),
        ("loop", "\"slide:1:x:0\""),
        ("loop", "\"blink:1:2\""),
        ("loop", "3"),
        ("bounce", "1"),
        ("bounce", "-0.5"),
        ("bounce", "\"yes\""),
        ("hoverTransition", "-1"),
        ("hoverTransition", "61"),
        ("weight", "0"),
        ("weight", "-100"),
        ("weight", "NaN"),
        ("origin", "[0.5, 0.5]"),
        ("offset", "[1, 2]"),
        ("pin", "[0, 0, 0, 0]"),
        ("pressOffset", "[0, 2]"),
        ("w", "NaN"),
        ("h", "Infinity"),
        ("pad", "NaN"),
    ] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.box({{ {prop}: {expr} }}); }} }};"
        );
        let errs = render_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains(prop)),
            "expected {prop} error for {expr}, got {errs:?}"
        );
    }
}

#[test]
fn loop_takes_a_trailing_essential_modifier() {
    use super::parse_loop;
    use rune::LoopSpec;
    for (src, base) in [
        ("spin:2", LoopSpec::rotation(2.0)),
        ("slide:2:0.5:0", LoopSpec::slide(2.0, [0.0, 0.0], [0.5, 0.0])),
        ("blink:2:0.2", LoopSpec::opacity(2.0, 0.0, 0.2, 1.0)),
    ] {
        assert_eq!(parse_loop(src), Ok(base), "{src}: held under reduced motion by default");
        assert_eq!(parse_loop(&format!("{src}:essential")), Ok(base.essential(true)));
        assert_eq!(parse_loop(&format!("{src}: essential ")), Ok(base.essential(true)));
    }
    for bad in ["essential", "spin:essential", "spin:2:essential:essential", "spin:2:vital"] {
        let err = parse_loop(bad).expect_err(bad);
        assert!(err.contains(bad), "the error quotes the whole prop: {err}");
    }
}
