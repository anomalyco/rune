//! Tests for per-script reduced motion via `Script::set_reduced_motion`.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime, col};

use crate::{Data, HostNode, JsFn, Script, ScriptOptions, Sources};

fn export(script: &Script, name: &str) -> JsFn {
    let module = script.module().expect("module");
    let name = name.to_owned();
    script
        .with_ctx(move |ctx| module.get_fn(ctx, &name))
        .flatten()
        .expect("export")
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.presented(key)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .0
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..200 {
        if !rt.frame(0.016) {
            break;
        }
    }
}

/// `Script::set_reduced_motion(true)` forces reduced motion even when the window's `Env` has
/// reduced motion off, updating `view.reducedMotion`, `NodeArgs::reduced_motion()`, `view.Memo`,
/// `ui.each`, and `ui.virtualList`, and `set_reduced_motion(false)` restores normal motion.
#[test]
fn set_reduced_motion_updates_view_node_args_memos_each_and_virtual_list() {
    let seen_memo = Rc::new(Cell::new(None::<bool>));
    let seen_memo_in = seen_memo.clone();
    let seen_row = Rc::new(Cell::new(None::<bool>));
    let seen_row_in = seen_row.clone();

    let memo_probe = HostNode::new("rmMemoProbe", move |args| {
        seen_memo_in.set(Some(args.reduced_motion()));
        Ok(rune::text(if args.reduced_motion() {
            "rm"
        } else {
            "full"
        }))
    });
    let row_probe = HostNode::new("rmRowProbe", move |args| {
        seen_row_in.set(Some(args.reduced_motion()));
        Ok(rune::text(if args.reduced_motion() {
            "row-rm"
        } else {
            "row-full"
        }))
    });

    let src = r#"
const ui = require("@rune/ui");
let memoBuilds = 0;
let eachBuilds = 0;
let rowBuilds = 0;
let lastReduced = null;
let lastRowReduced = null;
const items = [{ id: "a", v: 1 }];
module.exports = {
    render(view) {
        lastReduced = view.reducedMotion;
        return ui.col({ w: 220, h: 220 }, [
            view.Memo("card", 1, () => {
                memoBuilds += 1;
                return ui.rmMemoProbe({ key: "mprobe" });
            }),
            ui.col({}, ui.each(items, "id", "v", () => {
                eachBuilds += 1;
                return ui.text(view.reducedMotion ? "each-rm" : "each-full");
            })),
            ui.virtualList({
                key: "vlist",
                w: 220,
                h: 100,
                count: 2,
                estimatedRowHeight: 30,
                version: 1,
                rowVersions: [1, 1],
                renderRow(i) {
                    rowBuilds += 1;
                    lastRowReduced = view.reducedMotion;
                    return ui.row({ w: 220, h: 30 }, [ui.rmRowProbe({ key: "r-" + i })]);
                },
            }),
        ]);
    },
    state() {
        return {
            reduced: lastReduced,
            rowReduced: lastRowReduced,
            memoBuilds,
            eachBuilds,
            rowBuilds,
        };
    },
};
"#;
    let options = ScriptOptions::new().node(memo_probe).node(row_probe);
    let script = Script::with_options("force_rm", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert!(!script.reduced_motion(), "default must be false");

    let state_fn = export(&script, "state");
    let read_state = |s: &Script| s.eval_fn(&state_fn, &[]).expect("eval state");

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (220.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    let s0 = read_state(&rt.state);
    assert_eq!(s0.get("reduced"), &Data::Bool(false));
    assert_eq!(s0.get("rowReduced"), &Data::Bool(false));
    assert_eq!(s0.get("memoBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("eachBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("rowBuilds").as_i64(), Some(2));
    assert_eq!(seen_memo.get(), Some(false));
    assert_eq!(seen_row.get(), Some(false));

    // Steady frame hits memo without entering the VM.
    let calls_off = rt.state.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_off,
        "unchanged off state must hit memo"
    );

    // Forcing reduced motion on the script rebuilds surface, view.Memo, ui.each, and virtualList.
    rt.update(|s, _| s.set_reduced_motion(true));
    assert!(rt.state.reduced_motion());
    rt.frame(0.016);
    let s1 = read_state(&rt.state);
    assert_eq!(s1.get("reduced"), &Data::Bool(true));
    assert_eq!(s1.get("rowReduced"), &Data::Bool(true));
    assert_eq!(
        s1.get("memoBuilds").as_i64(),
        Some(2),
        "view.Memo must rebuild on set_reduced_motion(true)"
    );
    assert_eq!(
        s1.get("eachBuilds").as_i64(),
        Some(2),
        "ui.each must rebuild on set_reduced_motion(true)"
    );
    assert_eq!(
        s1.get("rowBuilds").as_i64(),
        Some(4),
        "ui.virtualList must rebuild on set_reduced_motion(true)"
    );
    assert_eq!(seen_memo.get(), Some(true));
    assert_eq!(seen_row.get(), Some(true));

    // Redundant set_reduced_motion(true) must not invalidate memos.
    let calls_on = rt.state.metrics().vm_calls;
    rt.update(|s, _| s.set_reduced_motion(true));
    rt.frame(0.016);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_on,
        "redundant set_reduced_motion(true) must hit memo"
    );

    // Turning script reduced motion back off restores normal motion and rebuilds every memo.
    rt.update(|s, _| s.set_reduced_motion(false));
    assert!(!rt.state.reduced_motion());
    rt.frame(0.016);
    let s2 = read_state(&rt.state);
    assert_eq!(s2.get("reduced"), &Data::Bool(false));
    assert_eq!(s2.get("rowReduced"), &Data::Bool(false));
    assert_eq!(s2.get("memoBuilds").as_i64(), Some(3));
    assert_eq!(s2.get("eachBuilds").as_i64(), Some(3));
    assert_eq!(s2.get("rowBuilds").as_i64(), Some(6));
    assert_eq!(seen_memo.get(), Some(false));
    assert_eq!(seen_row.get(), Some(false));
}

/// `Script::set_reduced_motion(true)` drops `enter`, `exit` (other than `none`), and `layout`
/// animations even when the window's reduced motion is off—including on frozen prop objects inside
/// `view.Memo`—and `set_reduced_motion(false)` restores them.
#[test]
fn set_reduced_motion_drops_enter_exit_and_layout_and_restores_them() {
    let src = r#"
const ui = require("@rune/ui");
let shown = false;
let shifted = false;
const SLIDE = Object.freeze({
    w: 60,
    h: 40,
    fill: "indicator",
    enter: "slide-up:24 spring:0.4",
    exit: "slide-up:24 spring:0.4",
});
const LAYOUT_ROW = Object.freeze({
    w: 280,
    h: 40,
    layout: true,
});
module.exports = {
    render(view) {
        return ui.col({ w: 300, h: 300, gap: 8 }, [
            ui.row({ key: "toggle_show", w: 80, h: 24, onPress() { shown = !shown; } }, ["Show"]),
            ui.row({ key: "toggle_shift", w: 80, h: 24, onPress() { shifted = !shifted; } }, ["Shift"]),
            view.Memo("presence", shown, () => {
                return ui.col({ gap: 8 }, [
                    ui.box({ key: "s_slot", w: 60, h: 40 }, [
                        shown && ui.box(SLIDE, { key: "s" }),
                    ]),
                    ui.box({ key: "n_slot", w: 60, h: 40 }, [
                        shown && ui.box({ key: "n", w: 60, h: 40, fill: "indicator", enter: "none", exit: "none" }),
                    ]),
                ]);
            }),
            ui.virtualList({
                key: "layout_list",
                w: 280,
                h: 60,
                count: 1,
                estimatedRowHeight: 40,
                version: shifted,
                renderRow() {
                    return ui.row(LAYOUT_ROW, { key: "lrow" }, [
                        ui.box({ key: "spacer", w: shifted ? 120 : 20, h: 30 }),
                        ui.box({ key: "mover", w: 40, h: 30, fill: "indicator" }),
                    ]);
                },
            }),
        ]);
    },
};
"#;
    let script = Script::new("force_rm_anim", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    let rest_s = rect_of(&rt, "s_slot")[1];
    let rest_mover_left = rect_of(&rt, "mover")[0];
    let rest_mover_right = rest_mover_left + 100.0;
    let (sx, sy) = rt.find("toggle_show").expect("toggle_show");
    let (mx, my) = rt.find("toggle_shift").expect("toggle_shift");

    let press = |rt: &mut Runtime<Script>, x: f32, y: f32| {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        rt.frame(0.05);
    };
    let shows = |rt: &Runtime<Script>, key: &str| {
        rt.presented(key).is_some_and(|(_, opacity)| opacity > 0.0)
    };

    // 1. Default (normal motion): enter/exit slide plays, `none` is instant, `layout` springs in row.
    press(&mut rt, sx, sy);
    let y_enter = rect_of(&rt, "s")[1];
    assert!(
        y_enter > rest_s + 1.0 && y_enter <= rest_s + 24.0,
        "normal enter must slide up from below {rest_s}, got {y_enter}"
    );
    assert_eq!(
        rt.presented("n").map(|(_, o)| o),
        Some(1.0),
        "enter = none shows at once"
    );
    settle(&mut rt);

    press(&mut rt, sx, sy);
    let y_exit = rect_of(&rt, "s")[1];
    assert!(
        y_exit < rest_s - 1.0,
        "normal exit must slide up above {rest_s}, got {y_exit}"
    );
    assert!(!shows(&rt, "n"), "exit = none removes at once");
    settle(&mut rt);

    press(&mut rt, mx, my);
    let mid_mover = rect_of(&rt, "mover")[0];
    assert!(
        mid_mover > rest_mover_left + 1.0 && mid_mover < rest_mover_right - 1.0,
        "normal layout=true inside a growth-stack row must animate between {rest_mover_left} and {rest_mover_right}, got {mid_mover}"
    );
    settle(&mut rt);
    assert!((rect_of(&rt, "mover")[0] - rest_mover_right).abs() < 0.5);

    // 2. Force reduced motion on this script while window reduced motion stays OFF.
    rt.update(|s, _| s.set_reduced_motion(true));
    rt.frame(0.016);

    press(&mut rt, sx, sy);
    let y_enter_rm = rect_of(&rt, "s")[1];
    assert!(
        (y_enter_rm - rest_s).abs() < 0.5,
        "forced reduced motion must drop slide-up enter: rest={rest_s}, got {y_enter_rm}"
    );
    assert_eq!(
        rt.presented("n").map(|(_, o)| o),
        Some(1.0),
        "enter = none still shows at once"
    );
    settle(&mut rt);

    press(&mut rt, sx, sy);
    if let Some(([_, y_exit_rm, _, _], _)) = rt.presented("s") {
        assert!(
            (y_exit_rm - rest_s).abs() < 0.5,
            "forced reduced motion must drop slide-up exit: rest={rest_s}, got {y_exit_rm}"
        );
    }
    assert!(!shows(&rt, "n"), "exit = none still removes at once");
    settle(&mut rt);

    rt.pointer_down(mx, my);
    rt.pointer_up(mx, my);
    rt.frame(0.016);
    let snapped_mover = rect_of(&rt, "mover")[0];
    assert!(
        (snapped_mover - rest_mover_left).abs() < 0.5,
        "forced reduced motion must drop layout animation and snap to {rest_mover_left}, got {snapped_mover}"
    );
    settle(&mut rt);

    // 3. Turn script reduced motion back off (window still off): animations are restored.
    rt.update(|s, _| s.set_reduced_motion(false));
    rt.frame(0.016);

    press(&mut rt, sx, sy);
    let y_enter_restored = rect_of(&rt, "s")[1];
    assert!(
        y_enter_restored > rest_s + 1.0 && y_enter_restored <= rest_s + 24.0,
        "turning set_reduced_motion(false) must restore slide-up enter: rest={rest_s}, got {y_enter_restored}"
    );
    settle(&mut rt);

    press(&mut rt, mx, my);
    let mid_mover_restored = rect_of(&rt, "mover")[0];
    assert!(
        mid_mover_restored > rest_mover_left + 1.0 && mid_mover_restored < rest_mover_right - 1.0,
        "turning set_reduced_motion(false) must restore layout animation between {rest_mover_left} and {rest_mover_right}, got {mid_mover_restored}"
    );
}

/// Window reduced motion still wins when `set_reduced_motion(false)`, and forcing reduced motion
/// on one script does not affect another script in the same window.
#[test]
fn window_reduced_motion_wins_and_scripts_are_independent() {
    struct TwoScripts {
        a: Script,
        b: Script,
    }

    let src = r#"
const ui = require("@rune/ui");
let builds = 0;
let lastReduced = null;
module.exports = {
    render(view) {
        lastReduced = view.reducedMotion;
        return view.Memo("root", 1, () => {
            builds += 1;
            return ui.text(view.reducedMotion ? "rm" : "full");
        });
    },
    state() {
        return { reduced: lastReduced, builds };
    },
};
"#;
    let a = Script::new("script_a", Sources::single(src));
    let b = Script::new("script_b", Sources::single(src));
    let a_state_fn = export(&a, "state");
    let b_state_fn = export(&b, "state");
    let read = |s: &Script, f: &JsFn| s.eval_fn(f, &[]).expect("eval state");

    let mut rt = Runtime::new(
        TwoScripts { a, b },
        |s: &TwoScripts, cx: &mut Cx<TwoScripts>| col().child(s.a.view(cx)).child(s.b.view(cx)),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        read(&rt.state.a, &a_state_fn).get("reduced"),
        &Data::Bool(false)
    );
    assert_eq!(
        read(&rt.state.b, &b_state_fn).get("reduced"),
        &Data::Bool(false)
    );

    // Forcing reduced motion on script A leaves script B untouched (B hits memo).
    let b_calls = rt.state.b.metrics().vm_calls;
    rt.update(|s, _| s.a.set_reduced_motion(true));
    rt.frame(0.016);
    assert_eq!(
        rt.state.b.metrics().vm_calls,
        b_calls,
        "script B must not rebuild when script A forces reduced motion"
    );
    assert_eq!(
        read(&rt.state.a, &a_state_fn).get("reduced"),
        &Data::Bool(true)
    );
    assert_eq!(
        read(&rt.state.a, &a_state_fn).get("builds").as_i64(),
        Some(2)
    );
    assert_eq!(
        read(&rt.state.b, &b_state_fn).get("reduced"),
        &Data::Bool(false)
    );

    // Window reduced motion on: turning script A's force off still keeps A in reduced motion.
    rt.set_system_reduced_motion(true);
    rt.frame(0.016);
    assert_eq!(
        read(&rt.state.a, &a_state_fn).get("reduced"),
        &Data::Bool(true)
    );
    assert_eq!(
        read(&rt.state.b, &b_state_fn).get("reduced"),
        &Data::Bool(true)
    );

    let a_builds_before = read(&rt.state.a, &a_state_fn).get("builds").as_i64();
    rt.update(|s, _| s.a.set_reduced_motion(false));
    rt.frame(0.016);
    assert_eq!(
        read(&rt.state.a, &a_state_fn).get("reduced"),
        &Data::Bool(true),
        "window reduced motion must win when force is false"
    );
    assert_eq!(
        read(&rt.state.a, &a_state_fn).get("builds").as_i64(),
        a_builds_before,
        "no rebuild needed while effective state stays true"
    );

    // Re-enabling force on A and turning window reduced motion off keeps A reduced while B restores.
    rt.update(|s, _| s.a.set_reduced_motion(true));
    rt.set_system_reduced_motion(false);
    rt.frame(0.016);
    assert_eq!(
        read(&rt.state.a, &a_state_fn).get("reduced"),
        &Data::Bool(true)
    );
    assert_eq!(
        read(&rt.state.b, &b_state_fn).get("reduced"),
        &Data::Bool(false)
    );
}

/// `Script::render_fn`, `Script::try_render_fn`, and `Script::render_uncached` honor
/// `set_reduced_motion(on)` even without calling `Script::surface`.
#[test]
fn set_reduced_motion_applies_to_render_fn_try_render_fn_and_render_uncached() {
    struct Host {
        script: Script,
        render_fn: JsFn,
    }

    let src = r#"
const ui = require("@rune/ui");
let builds = 0;
let lastReduced = null;
module.exports = {
    render(view) {
        lastReduced = view.reducedMotion;
        return ui.text(view.reducedMotion ? "rm" : "full");
    },
    panel(view) {
        builds += 1;
        lastReduced = view.reducedMotion;
        return ui.text(view.reducedMotion ? "rm" : "full");
    },
    state() {
        return { reduced: lastReduced, builds };
    },
};
"#;
    let script = Script::new("render_fn_rm", Sources::single(src));
    let panel = export(&script, "panel");
    let state_fn = export(&script, "state");
    let read = |s: &Script| s.eval_fn(&state_fn, &[]).expect("eval state");

    let mut rt = Runtime::new(
        Host {
            script,
            render_fn: panel.clone(),
        },
        |s: &Host, cx: &mut Cx<Host>| {
            s.script
                .render_fn::<Host>("panel", 1, cx.system_dark(), &s.render_fn, &[])
                .expect("render_fn ok")
                .expect("render_fn present")
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(read(&rt.state.script).get("reduced"), &Data::Bool(false));
    assert_eq!(read(&rt.state.script).get("builds").as_i64(), Some(1));

    // Toggle force on: render_fn memo rebuilds with reducedMotion = true.
    rt.update(|s, _| s.script.set_reduced_motion(true));
    rt.frame(0.016);
    assert_eq!(read(&rt.state.script).get("reduced"), &Data::Bool(true));
    assert_eq!(read(&rt.state.script).get("builds").as_i64(), Some(2));

    // try_render_fn and render_uncached also observe forced reduced motion.
    rt.state
        .script
        .try_render_fn::<Host>(true, &panel, &[])
        .expect("try_render_fn on");
    assert_eq!(read(&rt.state.script).get("reduced"), &Data::Bool(true));
    let _ = rt.state.script.render_uncached::<Host>("render", true);
    assert_eq!(read(&rt.state.script).get("reduced"), &Data::Bool(true));

    // Toggle force off: render_fn memo rebuilds with reducedMotion = false.
    rt.update(|s, _| s.script.set_reduced_motion(false));
    rt.frame(0.016);
    assert_eq!(read(&rt.state.script).get("reduced"), &Data::Bool(false));
    rt.state
        .script
        .try_render_fn::<Host>(true, &panel, &[])
        .expect("try_render_fn off");
    assert_eq!(read(&rt.state.script).get("reduced"), &Data::Bool(false));
    let _ = rt.state.script.render_uncached::<Host>("render", true);
    assert_eq!(read(&rt.state.script).get("reduced"), &Data::Bool(false));
}
