//! Tests for `ui.*` layout, transform, outline, clip, line-clamp, matched-flight, gradient, loop,
//! bounce, pressOffset, and hoverTransition props.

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
    let script = Script::with_options("props_test", Sources::single(src), options);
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

#[test]
fn max_lines_clamps_wrapped_text_and_zero_disables_clamping() {
    let src = r#"
const ui = require("@rune/ui");
const body = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen";
const CLAMPED = Object.freeze({ w: 120, maxLines: 2 });
module.exports = {
    render() {
        return ui.col({ w: 200, gap: 8 }, [
            ui.text(body, { key: "unclamped", w: 120, wrap: true }),
            ui.text(body, { key: "clamped", w: 120, maxLines: 2 }),
            ui.text(body, { key: "zero", w: 120, maxLines: 0 }),
            ui.text(body, CLAMPED, { key: "override_zero", maxLines: 0 }),
            ui.text("مرحبا بكم في عالم التصميم الحديث للنصوص العربية الطويلة جدا هنا", { key: "rtl_full", w: 100, dir: "rtl", wrap: true }),
            ui.text("مرحبا بكم في عالم التصميم الحديث للنصوص العربية الطويلة جدا هنا", { key: "rtl_clamped", w: 100, dir: "rtl", maxLines: 1 }),
        ]);
    },
};
"#;
    let (rt, logged) = render_runtime(src, (240.0, 400.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    let h_unclamped = rect_of(&rt, "unclamped")[3];
    let h_clamped = rect_of(&rt, "clamped")[3];
    let h_zero = rect_of(&rt, "zero")[3];
    let h_override = rect_of(&rt, "override_zero")[3];
    assert!(
        h_clamped > 0.0 && h_clamped < h_unclamped,
        "expected maxLines=2 ({h_clamped}) < unclamped ({h_unclamped})"
    );
    assert!(
        (h_zero - h_unclamped).abs() < 0.5,
        "maxLines=0 ({h_zero}) should match unclamped ({h_unclamped})"
    );
    assert!(
        (h_override - h_unclamped).abs() < 0.5,
        "override maxLines=0 ({h_override}) should unclamp frozen style"
    );

    let h_rtl_full = rect_of(&rt, "rtl_full")[3];
    let h_rtl_clamped = rect_of(&rt, "rtl_clamped")[3];
    assert!(
        h_rtl_clamped > 0.0 && h_rtl_clamped < h_rtl_full,
        "RTL maxLines=1 ({h_rtl_clamped}) < unclamped ({h_rtl_full})"
    );
}

#[test]
fn max_lines_rejects_negative_fractional_non_finite_and_non_numeric_values() {
    for expr in ["-1", "1.5", "NaN", "Infinity", "\"2\"", "true"] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.text(\"hi\", {{ maxLines: {expr} }}); }} }};"
        );
        let errs = render_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains("maxLines")),
            "expected maxLines error for {expr}, got {errs:?}"
        );
    }
}

#[test]
fn matched_flies_between_parents_while_unmatched_jumps_and_reduced_motion_lands_at_once() {
    let src = r#"
const ui = require("@rune/ui");
let right = false;
module.exports = {
    render() {
        const matched_card = ui.box({ key: "m", matched: "card-1", w: 60, h: 40, fill: "indicator" });
        const plain_card = ui.box({ key: "u", w: 60, h: 40, fill: "control-off" });
        return ui.col({ w: 300, h: 160, gap: 8 }, [
            ui.row({ key: "toggle", w: 80, h: 24, onPress() { right = !right; } }, ["Move"]),
            ui.row({ w: 300, h: 50, justify: "between" }, [
                ui.box({ key: "m_left", w: 60, h: 40 }, [!right && matched_card]),
                ui.box({ key: "m_right", w: 60, h: 40 }, [right && matched_card]),
            ]),
            ui.row({ w: 300, h: 50, justify: "between" }, [
                ui.box({ key: "u_left", w: 60, h: 40 }, [!right && plain_card]),
                ui.box({ key: "u_right", w: 60, h: 40 }, [right && plain_card]),
            ]),
        ]);
    },
};
"#;
    let (mut rt, logged) = render_runtime(src, (320.0, 200.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let start_x = rect_of(&rt, "m")[0];
    let dest_x = rect_of(&rt, "m_right")[0];
    assert!(
        (dest_x - start_x) > 100.0,
        "expected distinct left/right columns: {start_x} -> {dest_x}"
    );

    let (bx, by) = rt.find("toggle").expect("toggle button");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.016);
    assert!(
        !rt.matched_handovers().is_empty(),
        "expected matched handover on move"
    );
    rt.frame(0.05);

    let mid_m = rect_of(&rt, "m")[0];
    let mid_u = rect_of(&rt, "u")[0];
    assert!(
        mid_m > start_x + 1.0 && mid_m < dest_x - 1.0,
        "matched node should be mid-flight: start={start_x}, mid={mid_m}, dest={dest_x}"
    );
    assert!(
        (mid_u - dest_x).abs() < 0.5,
        "unmatched node should jump straight to dest={dest_x}, got {mid_u}"
    );

    for _ in 0..120 {
        if !rt.frame(0.016) {
            break;
        }
    }
    rt.set_system_reduced_motion(true);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.016);
    let reduced_x = rect_of(&rt, "m")[0];
    assert!(
        (reduced_x - start_x).abs() < 0.5,
        "reduced motion must land at start={start_x} immediately, got {reduced_x}"
    );
}

#[test]
fn matched_crop_keeps_child_unscaled_during_flight_and_validates_props() {
    let src = r#"
const ui = require("@rune/ui");
let wide = false;
module.exports = {
    render() {
        const badge = ui.box({ key: "pill", matched: "pill", matchedCrop: true, w: wide ? 200 : 60, h: 40, fill: "indicator" }, [
            ui.box({ key: "inner", w: 20, h: 20, fill: "bg" }),
        ]);
        return ui.col({ w: 300, h: 120, gap: 8 }, [
            ui.row({ key: "go", w: 60, h: 24, onPress() { wide = true; } }, ["Go"]),
            ui.row({ w: 300, h: 50 }, [
                ui.box({ key: "slot_a", w: 80, h: 50 }, [!wide && badge]),
                ui.box({ key: "slot_b", w: 220, h: 50 }, [wide && badge]),
            ]),
        ]);
    },
};
"#;
    let (mut rt_crop, logged) = render_runtime(src, (320.0, 140.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let (gx, gy) = rt_crop.find("go").expect("go");
    rt_crop.pointer_down(gx, gy);
    rt_crop.pointer_up(gx, gy);
    rt_crop.frame(0.016);
    rt_crop.frame(0.04);
    let els_crop = rt_crop.elements();
    let pill_crop = els_crop
        .iter()
        .find(|e| e.key.as_deref() == Some("pill"))
        .expect("pill with crop");
    let inner_crop = els_crop
        .iter()
        .find(|e| e.key.as_deref() == Some("inner"))
        .expect("inner with crop");
    assert!(
        (inner_crop.rect[0] - pill_crop.rect[0]).abs() < 0.5
            && (inner_crop.rect[2] - 20.0).abs() < 0.5,
        "matchedCrop=true pins child to moving frame leading edge: pill={:?}, inner={:?}",
        pill_crop.rect,
        inner_crop.rect
    );

    let src_cover = src.replace("matchedCrop: true, ", "");
    let (mut rt_cover, logged_cover) = render_runtime(&src_cover, (320.0, 140.0));
    assert!(
        logged_cover.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged_cover.borrow()
    );
    let (gx, gy) = rt_cover.find("go").expect("go");
    rt_cover.pointer_down(gx, gy);
    rt_cover.pointer_up(gx, gy);
    rt_cover.frame(0.016);
    rt_cover.frame(0.04);
    let els_cover = rt_cover.elements();
    let pill_cover = els_cover
        .iter()
        .find(|e| e.key.as_deref() == Some("pill"))
        .expect("pill without crop");
    let inner_cover = els_cover
        .iter()
        .find(|e| e.key.as_deref() == Some("inner"))
        .expect("inner without crop");
    assert!(
        inner_cover.rect[0] < pill_cover.rect[0] - 10.0,
        "default cover should centre wider content past leading edge: pill={:?}, inner={:?}",
        pill_cover.rect,
        inner_cover.rect
    );

    for bad in [r#"matched: """#, "matched: 42", r#"matchedCrop: "yes""#] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.box({{ {bad} }}); }} }};"
        );
        let errs = render_errors(&src);
        assert!(!errs.is_empty(), "expected prop error for `{bad}`");
    }
}

#[test]
fn percentage_sizes_equal_columns_and_aspect_ratio_layout() {
    let src = r#"
const ui = require("@rune/ui");
const CELL = Object.freeze({ w: "50%", h: 20 });
module.exports = {
    render() {
        return ui.col({ w: 300, h: 300, gap: 0 }, [
            ui.box({ key: "parent", w: 200, h: 100 }, [
                ui.box({ key: "pct", w: "40%", h: "60%" }),
            ]),
            ui.box({ key: "zero_wrap", w: 200, h: 50 }, [
                ui.box({ key: "zero_pct", w: "0%", h: "100%" }),
            ]),
            ui.box({ key: "frozen_wrap", w: 200, h: 20 }, [
                ui.box(CELL, { key: "frozen_pct" }),
            ]),
            ui.box({ key: "grid", w: 300, cols: 3 }, [
                ui.box({ key: "c1", h: 20 }),
                ui.box({ key: "c2", h: 20 }),
                ui.box({ key: "c3", h: 20 }),
            ]),
            ui.box({ key: "ratio", w: 100, aspect: 2 }),
        ]);
    },
};
"#;
    let (rt, logged) = render_runtime(src, (320.0, 320.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    let pct = rect_of(&rt, "pct");
    assert!(
        (pct[2] - 80.0).abs() < 0.5 && (pct[3] - 60.0).abs() < 0.5,
        "40%x60% of 200x100 => 80x60, got {pct:?}"
    );
    let z = rect_of(&rt, "zero_pct");
    assert!(
        z[2].abs() < 0.5 && (z[3] - 50.0).abs() < 0.5,
        "0%x100% of 200x50 => 0x50, got {z:?}"
    );
    let fz = rect_of(&rt, "frozen_pct");
    assert!(
        (fz[2] - 100.0).abs() < 0.5,
        "frozen 50% of 200 => 100, got {fz:?}"
    );

    let (c1, c2, c3) = (rect_of(&rt, "c1"), rect_of(&rt, "c2"), rect_of(&rt, "c3"));
    assert!(
        (c1[2] - 100.0).abs() < 0.5 && (c2[2] - 100.0).abs() < 0.5 && (c3[2] - 100.0).abs() < 0.5,
        "cols=3 widths: {c1:?} {c2:?} {c3:?}"
    );
    assert!(
        (c2[0] - 100.0).abs() < 0.5 && (c3[0] - 200.0).abs() < 0.5,
        "cols=3 positions: {c1:?} {c2:?} {c3:?}"
    );

    let ratio = rect_of(&rt, "ratio");
    assert!(
        (ratio[2] - 100.0).abs() < 0.5 && (ratio[3] - 50.0).abs() < 0.5,
        "w=100 aspect=2 => h=50, got {ratio:?}"
    );
}

#[test]
fn transforms_press_scale_outline_raise_and_clip_props() {
    let src = r##"
const ui = require("@rune/ui");
const STYLE = Object.freeze({
    scale: 0.8,
    rotate: 30,
    origin: { x: 0, y: 0 },
    offset: { x: 10, y: 20 },
    outline: "indicator",
    outlineWidth: 2,
    clip: 12,
    raise: true,
});
module.exports = {
    render() {
        return ui.col({ w: 300, h: 300 }, [
            ui.box({
                key: "xform",
                w: 100,
                h: 40,
                scale: 0.5,
                rotate: 90,
                origin: { x: 0, y: 1 },
                offset: { x: 15, y: -10 },
                outline: ui.hex("#009fff"),
                outlineWidth: 2,
            }),
            ui.box(STYLE, {
                key: "overridden",
                w: 40,
                h: 40,
                scale: 1.25,
                rotate: -45,
                origin: { x: 1 },
                offset: { y: 5 },
                outlineWidth: 3,
                clip: false,
                raise: false,
            }),
            ui.row({ key: "press_btn", w: 80, h: 40, pressScale: 0.9, onPress() {} }, ["Press"]),
            ui.box({ key: "clip_round", w: 40, h: 40, clip: 12 }, [
                ui.box({ key: "clip_round_child", w: 120, h: 120 }),
            ]),
            ui.box({ key: "clip_bool", w: 40, h: 40, clip: true }, [
                ui.box({ key: "clip_bool_child", w: 120, h: 120 }),
            ]),
            ui.box({ key: "clip_zero", w: 40, h: 40, clip: 0, origin: {}, offset: {} }),
            ui.row({ key: "offset_row", w: 120, h: 40 }, [
                ui.box({ key: "base_box", w: 40, h: 40 }),
                ui.box({ key: "shifted_box", w: 40, h: 40, offset: { x: 15, y: -10 }, hoverTransition: "instant" }),
            ]),
            ui.row({ key: "stack", w: 120, h: 40 }, [
                ui.box({ key: "raised_a", w: 40, h: 40, fill: "indicator", raise: true, offset: { x: 40 } }),
                ui.box({ key: "plain_b", w: 40, h: 40, fill: "control-off" }),
            ]),
        ]);
    },
};
"##;
    let (mut rt, logged) = render_runtime(src, (320.0, 320.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    let pose = rt.presented_pose("xform").expect("xform pose");
    assert!(
        (pose.scale() - 0.5).abs() < 0.01,
        "scale=0.5, got {}",
        pose.scale()
    );
    assert!(
        (pose.rotation() - 90.0_f32.to_radians()).abs() < 0.01,
        "rotate=90 deg, got {}",
        pose.rotation()
    );

    let over = rt.presented_pose("overridden").expect("overridden pose");
    assert!(
        (over.scale() - 1.25).abs() < 0.01,
        "override scale=1.25, got {}",
        over.scale()
    );
    assert!(
        (over.rotation() - (-45.0_f32).to_radians()).abs() < 0.01,
        "override rotate=-45 deg, got {}",
        over.rotation()
    );

    let (px, py) = rt.find("press_btn").expect("press_btn");
    rt.pointer_down(px, py);
    for _ in 0..20 {
        rt.frame(0.016);
    }
    let held_scale = rt
        .presented_pose("press_btn")
        .expect("press_btn pose")
        .scale();
    assert!(
        held_scale < 0.95,
        "pressScale=0.9 should shrink button while held, got {held_scale}"
    );
    rt.pointer_up(px, py);
    for _ in 0..60 {
        rt.frame(0.016);
    }
    let rest_scale = rt
        .presented_pose("press_btn")
        .expect("press_btn pose")
        .scale();
    assert!(
        (rest_scale - 1.0).abs() < 0.02,
        "pressScale should recover to 1.0, got {rest_scale}"
    );

    let els = rt.elements();
    let vis = |k: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(k))
            .expect(k)
            .visible
    };
    assert!(
        (vis("clip_round_child")[2] - 40.0).abs() < 0.5
            && (vis("clip_round_child")[3] - 40.0).abs() < 0.5
    );
    assert!(
        (vis("clip_bool_child")[2] - 40.0).abs() < 0.5
            && (vis("clip_bool_child")[3] - 40.0).abs() < 0.5
    );

    let base_r = rect_of(&rt, "base_box");
    let shifted_r = rect_of(&rt, "shifted_box");
    assert!(
        (shifted_r[0] - (base_r[0] + 40.0 + 15.0)).abs() < 0.5,
        "offset.x +15: base={base_r:?}, shifted={shifted_r:?}"
    );
    assert!(
        (shifted_r[1] - (base_r[1] - 10.0)).abs() < 0.5,
        "offset.y -10: base={base_r:?}, shifted={shifted_r:?}"
    );

    let b_rect = rect_of(&rt, "plain_b");
    let hit = rt
        .element_at(b_rect[0] + 20.0, b_rect[1] + 20.0)
        .expect("hit overlapping stack");
    assert_eq!(
        hit.key(),
        Some("raised_a"),
        "raise=true should place earlier sibling on top"
    );
}

#[test]
fn new_props_validate_types_and_ranges() {
    let cases = [
        ("pressScale: 0", "pressScale"),
        ("pressScale: -0.5", "pressScale"),
        ("pressScale: \"0.9\"", "pressScale"),
        ("scale: -1", "scale"),
        ("scale: NaN", "scale"),
        ("rotate: Infinity", "rotate"),
        ("rotate: \"45deg\"", "rotate"),
        ("origin: 0.5", "origin"),
        ("origin: { x: \"left\" }", "origin.x"),
        ("origin: { y: NaN }", "origin.y"),
        ("offset: \"10px\"", "offset"),
        ("offset: { x: Infinity }", "offset.x"),
        ("outline: 123", "outline"),
        ("outlineWidth: -2", "outlineWidth"),
        ("raise: \"yes\"", "raise"),
        ("clip: -4", "clip"),
        ("clip: NaN", "clip"),
        ("clip: \"round\"", "clip"),
        ("cols: 0", "cols"),
        ("cols: -2", "cols"),
        ("cols: 1.5", "cols"),
        ("aspect: 0", "aspect"),
        ("aspect: -1.5", "aspect"),
        ("w: \"-10%\"", "w"),
        ("w: \"abc%\"", "w"),
        ("w: \"%\"", "w"),
        ("h: \"NaN%\"", "h"),
    ];
    for (prop, expected) in cases {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.box({{ {prop} }}); }} }};"
        );
        let errs = render_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains(expected)),
            "prop `{prop}` should error naming `{expected}`, got {errs:?}"
        );
    }
}

#[test]
fn cursor_names_the_pointers_shape_over_a_node_and_rejects_an_unknown_name() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 200, h: 160 }, [
            ui.row({ key: "field", w: 200, h: 40, cursor: "text", onPress() {} }, ["Field"]),
            ui.row({ key: "busy", w: 200, h: 40, cursor: "wait", onPress() {} }, ["Busy"]),
            ui.row({ key: "pan", w: 200, h: 40, cursor: "all-scroll", onPress() {} }, ["Pan"]),
            ui.row({ key: "button", w: 200, h: 40, onPress() {} }, ["Button"]),
        ]);
    },
};
"#;
    let (mut rt, logged) = render_runtime(src, (300.0, 200.0));
    assert!(
        logged.borrow().iter().all(|(l, _)| *l != LogLevel::Error),
        "{:?}",
        logged.borrow()
    );
    let [x, y, w, h] = rect_of(&rt, "field");
    rt.pointer_move(x + w / 2.0, y + h / 2.0);
    assert_eq!(rt.cursor(), rune::Cursor::Text, "the node's own cursor");
    let [x, y, w, h] = rect_of(&rt, "busy");
    rt.pointer_move(x + w / 2.0, y + h / 2.0);
    assert_eq!(rt.cursor(), rune::Cursor::Wait, "wait cursor name");
    let [x, y, w, h] = rect_of(&rt, "pan");
    rt.pointer_move(x + w / 2.0, y + h / 2.0);
    assert_eq!(
        rt.cursor(),
        rune::Cursor::AllScroll,
        "all-scroll cursor name"
    );
    let [x, y, w, h] = rect_of(&rt, "button");
    rt.pointer_move(x + w / 2.0, y + h / 2.0);
    assert_eq!(rt.cursor(), rune::Cursor::Default, "a node that names none");

    let errors = render_errors(
        r#"
const ui = require("@rune/ui");
module.exports = { render() { return ui.row({ cursor: "hand" }, ["x"]); } };
"#,
    );
    assert!(
        errors.iter().any(|e| e.contains("unknown cursor hand")),
        "{errors:?}"
    );
}

#[path = "props_behavior_tests.rs"]
mod behavior;
