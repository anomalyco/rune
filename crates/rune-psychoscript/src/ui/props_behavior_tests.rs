//! Tests for `ui.*` enter and exit transitions, shrink and truncate, text placeholders, drag axis,
//! prop key validation, and clip with radius and corners.

use super::*;

#[test]
fn enter_exit_and_layout_decode_and_bad_strings_are_errors() {
    let src = r#"
const ui = require("@rune/ui");
const STYLE = Object.freeze({ enter: "fade slide-up:24 spring:0.25:0.1", exit: "fade scale" });
module.exports = {
    render() {
        return ui.col({ layout: true }, [
            ui.box({ key: "a", enter: "slide-left:12", exit: "none" }),
            ui.box(STYLE, { key: "b" }),
            ui.text("c", { enter: "fade spring:0.2" }),
        ]);
    },
};
"#;
    let (_rt, logged) = render_runtime(src, (300.0, 200.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    for (props, wanted) in [
        ("enter: \"wobble\"", "enter"),
        ("exit: \"spring:0\"", "exit"),
        ("enter: 3", "enter"),
        ("layout: 1", "layout"),
    ] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.box({{ {props} }}); }} }};"
        );
        let errs = render_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains(wanted)),
            "expected {wanted} error for {props}, got {errs:?}"
        );
    }
}

#[test]
fn enter_and_exit_play_and_reduced_motion_keeps_only_none() {
    let src = r#"
const ui = require("@rune/ui");
let shown = false;
module.exports = {
    render() {
        return ui.col({ w: 300, h: 200, gap: 8 }, [
            ui.row({ key: "toggle", w: 80, h: 24, onPress() { shown = !shown; } }, ["Toggle"]),
            ui.box({ key: "s_slot", w: 60, h: 40 }, [
                shown && ui.box({ key: "s", w: 60, h: 40, fill: "indicator", enter: "slide-up:24 spring:0.4", exit: "slide-up:24 spring:0.4" }),
            ]),
            ui.box({ key: "n_slot", w: 60, h: 40 }, [
                shown && ui.box({ key: "n", w: 60, h: 40, fill: "indicator", enter: "none", exit: "none" }),
            ]),
        ]);
    },
};
"#;
    let (mut rt, logged) = render_runtime(src, (320.0, 220.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let rest = rect_of(&rt, "s_slot")[1];
    let (bx, by) = rt.find("toggle").expect("toggle button");
    let toggle = |rt: &mut Runtime<Script>| {
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(0.016);
        rt.frame(0.05);
    };
    let settle = |rt: &mut Runtime<Script>| {
        for _ in 0..200 {
            if !rt.frame(0.016) {
                break;
            }
        }
    };
    let shows = |rt: &Runtime<Script>, key: &str| {
        rt.presented(key).is_some_and(|(_, opacity)| opacity > 0.0)
    };

    toggle(&mut rt);
    let y = rect_of(&rt, "s")[1];
    assert!(
        y > rest + 1.0 && y <= rest + 24.0,
        "slide-up entrance should start below rest={rest}, got {y}"
    );
    assert_eq!(
        rt.presented("n").map(|(_, o)| o),
        Some(1.0),
        "enter = none shows at once"
    );
    settle(&mut rt);
    assert!(
        (rect_of(&rt, "s")[1] - rest).abs() < 0.5,
        "the entrance lands at rest"
    );

    toggle(&mut rt);
    let y = rect_of(&rt, "s")[1];
    assert!(
        y < rest - 1.0,
        "slide-up exit should rise above rest={rest}, got {y}"
    );
    assert!(!shows(&rt, "n"), "exit = none goes at once");
    settle(&mut rt);

    rt.set_system_reduced_motion(true);
    toggle(&mut rt);
    let y = rect_of(&rt, "s")[1];
    assert!(
        (y - rest).abs() < 0.5,
        "reduced motion drops the slide-up entrance: rest={rest}, got {y}"
    );
    let opacity = rt.presented("s").map_or(0.0, |(_, o)| o);
    assert!(
        opacity < 1.0,
        "the dropped entrance falls back to the default fade, got opacity {opacity}"
    );
    assert_eq!(
        rt.presented("n").map(|(_, o)| o),
        Some(1.0),
        "enter = none still shows at once"
    );
    settle(&mut rt);
    toggle(&mut rt);
    if let Some(([_, y, _, _], _)) = rt.presented("s") {
        assert!(
            (y - rest).abs() < 0.5,
            "reduced motion drops the slide-up exit: rest={rest}, got {y}"
        );
    }
    assert!(!shows(&rt, "n"), "exit = none still goes at once");
}

#[test]
fn shrink_and_truncate_preserve_explicit_min_w_regardless_of_prop_order() {
    let src = r#"
const ui = require("@rune/ui");
const LONG = "A very long single-line label that exceeds three hundred points when laid out at default size";
const BASE = Object.freeze({ w: 300, minW: 160, shrink: true });
module.exports = {
    render() {
        return ui.col({ w: 400, h: 400 }, [
            ui.row({ w: 100 }, [ui.box({ key: "shrink_min", w: 300, h: 20, minW: 160, shrink: true })]),
            ui.row({ w: 200 }, [ui.box({ key: "shrink_mid", w: 300, h: 20, minW: 160, shrink: true })]),
            ui.row({ w: 100 }, [ui.box({ key: "shrink_auto", w: 300, h: 20, shrink: true })]),
            ui.row({ w: 100 }, [ui.box(BASE, { key: "shrink_zero", h: 20, minW: 0 })]),
            ui.row({ w: 100 }, [ui.text(LONG, { key: "trunc_min", minW: 160, truncate: true })]),
            ui.row({ w: 100 }, [ui.text(LONG, { key: "fade_min", minW: 160, fadeOut: true })]),
            ui.row({ w: 100 }, [ui.text(LONG, { key: "trunc_auto", truncate: true })]),
        ]);
    },
};
"#;
    let (rt, logged) = render_runtime(src, (400.0, 400.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    assert_eq!(
        rect_of(&rt, "shrink_min")[2],
        160.0,
        "minW=160 + shrink=true stops at 160"
    );
    assert_eq!(
        rect_of(&rt, "shrink_mid")[2],
        200.0,
        "minW=160 + shrink=true shrinks from 300 to 200"
    );
    assert_eq!(
        rect_of(&rt, "shrink_auto")[2],
        100.0,
        "shrink=true without minW shrinks to 100"
    );
    assert_eq!(
        rect_of(&rt, "shrink_zero")[2],
        100.0,
        "later minW=0 overrides BASE minW=160"
    );
    assert_eq!(
        rect_of(&rt, "trunc_min")[2],
        160.0,
        "minW=160 + truncate=true stops at 160"
    );
    assert_eq!(
        rect_of(&rt, "fade_min")[2],
        160.0,
        "minW=160 + fadeOut=true stops at 160"
    );
    assert_eq!(
        rect_of(&rt, "trunc_auto")[2],
        100.0,
        "truncate=true without minW shrinks to 100"
    );
}

#[test]
fn text_placeholders_out_of_range_are_errors_and_never_overflow() {
    for (template, shown) in [
        ("{2147483647}", "{2147483647}"),
        ("{99999999999}", "{99999999999}"),
        ("{0}", "{0}"),
        ("{2}", "{2}"),
    ] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.text(\"{template}\", \"x\"); }} }};"
        );
        let errs = render_errors(&src);
        let want = format!("ui.text: {shown} has no value");
        assert!(
            errs.iter().any(|e| e.contains(&want)),
            "expected {want:?} for {template}, got {errs:?}"
        );
    }
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({}, [
            ui.text("{1} and {2}", { key: "filled" }, "a", 3),
            ui.text("{-1} {} {x", { key: "literal" }, "a"),
            ui.text("{01}!", "b"),
        ]);
    },
};
"#;
    let (rt, logged) = render_runtime(src, (300.0, 200.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let tree = rt.accessibility_json().to_string();
    for words in ["a and 3", "{-1} {} {x", "b!"] {
        assert!(tree.contains(words), "expected {words:?} in {tree}");
    }
}

#[test]
fn drag_axis_prop_constrains_touch_drag_and_rejects_invalid_values() {
    use rune::{Drag, Phase, TouchPhase};

    let drags: Rc<RefCell<Vec<(Phase, f32, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let drags_in = drags.clone();
    let node = crate::HostNode::new("swipeRow", move |_| {
        let log = drags_in.clone();
        Ok(rune::el().on_drag(move |_: &mut Script, d: &mut Drag, _| {
            log.borrow_mut().push((d.phase, d.dx, d.cancelled()));
        }))
    });
    let logged = Rc::new(RefCell::new(Vec::new()));
    let sink = logged.clone();
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        const rows = [];
        for (let i = 1; i <= 15; i += 1) {
            rows.push(ui.swipeRow({ key: "r" + i, w: 200, h: 40, dragAxis: "x" }));
        }
        return ui.col({ key: "list", w: 200, h: 160, scrollY: true }, rows);
    },
};
"#;
    let options = ScriptOptions::new()
        .node(node)
        .on_log(move |level, msg| sink.borrow_mut().push((level, msg.to_owned())));
    let script = Script::with_options("drag_axis_test", Sources::single(src), options);
    assert!(
        script.error().is_none(),
        "start error: {:?}",
        script.error()
    );
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    let y0 = rect_of(&rt, "r1")[1];

    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 140.0, 22.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 140.0, 22.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(
        drags
            .borrow()
            .iter()
            .any(|&(p, dx, c)| p == Phase::Move && dx == 40.0 && !c),
        "got {:?}",
        drags.borrow()
    );
    assert!(
        (rect_of(&rt, "r1")[1] - y0).abs() < 0.5,
        "horizontal drag must not pan list"
    );

    drags.borrow_mut().clear();
    rt.touch(2, TouchPhase::Started, 100.0, 100.0, 0.1);
    rt.touch(2, TouchPhase::Moved, 102.0, 40.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 102.0, 40.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(
        y0 - rect_of(&rt, "r1")[1] >= 50.0,
        "expected list to pan, r1 moved from {y0} to {}",
        rect_of(&rt, "r1")[1]
    );
    assert!(!drags.borrow().iter().any(|&(p, ..)| p == Phase::Move));
    assert_eq!(
        drags.borrow().last().map(|&(p, _, c)| (p, c)),
        Some((Phase::Up, true))
    );

    assert!(render_errors(r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.box({ w: 20, h: 20, dragAxis: "y" }); } };"#).is_empty());
    assert!(render_errors(r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.box({ w: 20, h: 20, dragAxis: null }); } };"#).is_empty());
    for bad in [r#""z""#, r#""horizontal""#, "123", "true"] {
        let bad_src = format!(
            r#"const ui = require("@rune/ui"); module.exports = {{ render() {{ return ui.box({{ w: 20, h: 20, dragAxis: {bad} }}); }} }};"#
        );
        let errs = render_errors(&bad_src);
        assert!(
            errs.iter().any(|e| e.contains("dragAxis")),
            "expected dragAxis error for {bad}, got {errs:?}"
        );
    }
}

#[test]
fn prop_key_with_interior_nul_reports_unknown_prop_instead_of_truncating() {
    let level = if cfg!(debug_assertions) {
        LogLevel::Error
    } else {
        LogLevel::Warn
    };
    for val in [r##""#ff0000""##, "123"] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.col({{ [\"fill\\0x\"]: {val} }}); }} }};"
        );
        let (rt, logged) = render_runtime(&src, (200.0, 100.0));
        drop(rt);
        assert!(
            logged
                .borrow()
                .iter()
                .any(|(l, m)| *l == level && m.contains("unknown prop `fill\\0x`")),
            "expected unknown prop diagnostic for `{val}`, got {:?}",
            logged.borrow()
        );
    }
}

#[test]
fn clip_bool_with_radius_and_corners_clips_children_without_diagnostics() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 200, gap: 4 }, [
            ui.box({ key: "rad", w: 40, h: 40, radius: 8, clip: true }, [
                ui.box({ key: "rad_child", w: 120, h: 120 }),
            ]),
            ui.box({ key: "cor", w: 40, h: 40, corners: [8, 4, 0, 0], radius: 12, clip: true }, [
                ui.box({ key: "cor_child", w: 120, h: 120 }),
            ]),
            ui.box({ key: "zero_cor", w: 40, h: 40, corners: [0, 0, 0, 0], radius: 8, clip: true }, [
                ui.box({ key: "zero_cor_child", w: 120, h: 120 }),
            ]),
            ui.box({ key: "neg_rad", w: 40, h: 40, radius: -4, clip: true }, [
                ui.box({ key: "neg_rad_child", w: 120, h: 120 }),
            ]),
            ui.col({ key: "scroll_rad", w: 40, h: 40, radius: 8, clip: true, scrollY: true }, [
                ui.box({ key: "scroll_rad_child", w: 120, h: 120 }),
            ]),
        ]);
    },
};
"#;
    let (rt, logged) = render_runtime(src, (240.0, 320.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    let els = rt.elements();
    let find = |k: &str| els.iter().find(|e| e.key.as_deref() == Some(k)).expect(k);
    for (parent, child) in [
        ("rad", "rad_child"),
        ("cor", "cor_child"),
        ("zero_cor", "zero_cor_child"),
        ("neg_rad", "neg_rad_child"),
        ("scroll_rad", "scroll_rad_child"),
    ] {
        assert!(find(parent).clips, "{parent} should clip");
        let v = find(child).visible;
        assert!(
            (v[2] - 40.0).abs() < 0.5 && (v[3] - 40.0).abs() < 0.5,
            "{child} visible bounds expected 40x40, got {v:?}"
        );
    }
}

#[cfg(feature = "serde")]
#[test]
fn menu_trigger_sets_has_popup_menu_on_builtin_and_host_nodes() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 200, h: 160 }, [
            ui.row({ key: "row-menu", role: "button", label: "Scope", menuTrigger: true, onPress() {} }),
            ui.row({ key: "row-plain", role: "button", label: "Plain", onPress() {} }),
            ui.row({ key: "row-no-press", role: "button", label: "Static", menuTrigger: true }),
            ui.hostBtn({ key: "host-menu", label: "More", menuTrigger: true, onPress() {} }),
            ui.hostBtn({ key: "host-plain", label: "Action", onPress() {} }),
        ]);
    },
};
"#;
    let host_btn = crate::HostNode::new("hostBtn", |args| {
        Ok(args.on_press(rune::row().role("button"), "onPress"))
    });
    let script = Script::with_options(
        "menu_trigger_test",
        Sources::single(src),
        ScriptOptions::new().node(host_btn),
    );
    assert!(script.error().is_none(), "start error: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let popup = |k: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(k))
            .unwrap_or_else(|| panic!("missing {k}"))
            .1
            .has_popup()
    };
    assert_eq!(popup("row-menu"), Some(rune::a11y::HasPopup::Menu));
    assert_eq!(popup("row-plain"), None);
    assert_eq!(popup("row-no-press"), None);
    assert_eq!(popup("host-menu"), Some(rune::a11y::HasPopup::Menu));
    assert_eq!(popup("host-plain"), None);
}

#[test]
fn hit_prop_marks_overlay_hit_regions_across_jsx_templates_and_nodes() {
    // 1. TSX shorthand `hit`, dynamic `hit`, `hit={false}`, `hit={null}`, and default `onPress` without `hit`.
    let tsx = r#"
export function pressOnly() {
    return <col key="root" w={200} h={200}>
        <row key="bar" w={80} h={20} onPress={() => {}} />
        <row key="off" w={80} h={20} hit={false} />
        <row key="nil" w={80} h={20} hit={null} />
    </col>;
}
export function hitShorthand() {
    const on = true;
    const off = false;
    return <col key="root" w={200} h={200}>
        <row key="static_hit" w={80} h={20} hit />
        <row key="dyn_on" w={60} h={16} hit={on} />
        <row key="dyn_off" w={50} h={12} hit={off} />
    </col>;
}
"#;
    let script = Script::new("hit_tsx", Sources::new().with("init.tsx", tsx));
    assert!(script.error().is_none(), "tsx start error: {:?}", script.error());

    let mut rt_press = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.surface(cx, "pressOnly"),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_press.frame(0.0);
    assert!(
        rt_press.state.log().is_empty(),
        "unexpected logs on pressOnly: {:?}",
        rt_press.state.log()
    );
    assert!(
        rt_press.hit_regions().is_empty(),
        "default onPress / hit=false / hit=null must not emit hit regions: {:?}",
        rt_press.hit_regions()
    );

    let script = Script::new("hit_tsx_on", Sources::new().with("init.tsx", tsx));
    assert!(script.error().is_none(), "tsx start error: {:?}", script.error());
    let mut rt_hit = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.surface(cx, "hitShorthand"),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_hit.frame(0.0);
    assert!(
        rt_hit.state.log().is_empty(),
        "unexpected logs on hitShorthand: {:?}",
        rt_hit.state.log()
    );
    assert_eq!(
        rt_hit.hit_regions(),
        &[[0.0, 0.0, 80.0, 20.0], [0.0, 20.0, 60.0, 36.0]],
        "JSX `hit` shorthand and dynamic `hit={{true}}` must emit exact hit regions"
    );

    // 2. Frozen template Whole/Under reuse, `{ hit: false }` override, text, rich, virtualList, and HostNode.
    let js = r#"
const ui = require("@rune/ui");
const HIT = Object.freeze({ w: 60, h: 10, hit: true });
let tick = 0;
module.exports = {
    bump() { tick += 1; },
    render() {
        return ui.col({ w: 200, h: 200 }, [
            ui.row(HIT),
            ui.row(HIT, { key: "kept" }),
            ui.row(HIT, { key: "cleared", hit: false }),
            ui.text("t", { key: "txt", w: 40, h: 12, hit: true }),
            ui.rich(["r"], { key: "rich", w: 44, h: 14, hit: true }),
            ui.virtualList({
                key: "vlist",
                w: 50,
                h: 20,
                count: 0,
                estimatedRowHeight: 16,
                renderRow() { return ui.box({}); },
                hit: true,
            }),
            ui.hostChip({ key: "chip_hit", w: 30, h: 8, hit: true }),
            ui.hostChip({ key: "chip_plain", w: 30, h: 8 }),
        ]);
    },
};
"#;
    let chip = crate::HostNode::new("hostChip", |_| Ok(rune::el())).props(|_| false);
    let logged: Logged = Rc::default();
    let sink = logged.clone();
    let script = Script::with_options(
        "hit_siblings",
        Sources::single(js),
        ScriptOptions::new()
            .node(chip)
            .on_log(move |level, msg| sink.borrow_mut().push((level, msg.to_owned()))),
    );
    assert!(script.error().is_none(), "js start error: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs on sibling paths: {:?}",
        logged.borrow()
    );
    // Logical view `[x0, y0, x1, y1]` bounds:
    // 0..10:  ui.row(HIT) (Whole) -> hit [0, 0, 60, 10]
    // 10..20: ui.row(HIT, { key: "kept" }) (Under) -> hit [0, 10, 60, 20]
    // 20..30: ui.row(HIT, { key: "cleared", hit: false }) -> NOT hit
    // 30..42: ui.text -> hit [0, 30, 40, 42]
    // 42..56: ui.rich -> hit [0, 42, 44, 56]
    // 56..76: ui.virtualList -> hit [0, 56, 50, 76]
    // 76..84: ui.hostChip(hit: true) -> hit [0, 76, 30, 84]
    // 84..92: ui.hostChip (plain) -> NOT hit
    let expected_regions = [
        [0.0, 0.0, 60.0, 10.0],
        [0.0, 10.0, 60.0, 20.0],
        [0.0, 30.0, 40.0, 42.0],
        [0.0, 42.0, 44.0, 56.0],
        [0.0, 56.0, 50.0, 76.0],
        [0.0, 76.0, 30.0, 84.0],
    ];
    assert_eq!(
        rt.hit_regions(),
        &expected_regions,
        "frozen templates, hit:false override, text, rich, virtualList, and HostNode hit regions"
    );
    // Bump script version without changing theme so the rebuild hits warm Whole/Under templates.
    rt.state.call("bump", []).expect("bump");
    rt.frame(0.016);
    assert_eq!(
        rt.hit_regions(),
        &expected_regions,
        "rebuilt frame preserves hit regions across warm frozen templates and sibling paths"
    );

    // 3. Non-boolean values are rejected.
    for expr in ["1", "\"yes\""] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.box({{ hit: {expr} }}); }} }};"
        );
        let errs = render_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains("hit must be a boolean")),
            "expected boolean error for hit={expr}, got {errs:?}"
        );
    }
}
