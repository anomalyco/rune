//! Scheduler clock synchronization, ARIA roles, `onScroll`, reduced motion, theme switch, and
//! arena handle lifetime tests.

use rune::{Cx, Env, Runtime};

use crate::{Data, JsFn, Script, Sources};

fn export(script: &Script, name: &str) -> JsFn {
    let module = script.module().expect("module");
    let name = name.to_owned();
    script
        .with_ctx(move |ctx| module.get_fn(ctx, &name))
        .flatten()
        .expect("export")
}

/// Headless virtual-clock frames with no task due still advance the scheduler clock, so a press
/// handler awaiting `task.wait(0.2)` waits 0.2 s from the press frame instead of resuming at once
/// against a stale clock.
#[test]
fn task_wait_after_idle_virtual_clock_frames_counts_from_press_frame() {
    let src = r#"
const ui = require("@rune/ui");
let started = 0;
let finished = 0;
let waited = -1;
module.exports = {
    render() {
        return ui.col({}, [
            ui.row({
                key: "btn",
                w: 100,
                h: 40,
                async onPress() {
                    started += 1;
                    waited = await task.wait(0.2);
                    finished += 1;
                },
            }, [ui.text("Go")]),
        ]);
    },
    state() {
        return { started, finished, waited };
    },
};
"#;
    let script = Script::new("wait_after_idle", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);

    // Advance 2.0 s of virtual time with no task due; idle polls must not enter the VM.
    let calls_before = rt.state.metrics().vm_calls;
    for _ in 0..20 {
        rt.frame(0.1);
    }
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_before,
        "idle polls must not enter the VM"
    );

    let (x, y) = rt.find("btn").expect("button laid out");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.01);

    let after_press = rt.state.query("state", []).expect("query state");
    assert_eq!(
        after_press.get("started").as_i64(),
        Some(1),
        "press handler started"
    );
    assert_eq!(
        after_press.get("finished").as_i64(),
        Some(0),
        "task.wait(0.2) is still parked right after press"
    );

    // 0.15 s later on the virtual clock: still before the 0.2 s deadline.
    for _ in 0..3 {
        rt.frame(0.05);
    }
    let before_due = rt.state.query("state", []).expect("query state");
    assert_eq!(
        before_due.get("finished").as_i64(),
        Some(0),
        "task must not resume before 0.2 s has passed"
    );

    // 0.21 s after the press: past the 0.2 s deadline, so the task resumes.
    rt.frame(0.06);
    let after_due = rt.state.query("state", []).expect("query state");
    assert_eq!(
        after_due.get("finished").as_i64(),
        Some(1),
        "task resumes once 0.2 s has passed"
    );
    let waited = after_due.get("waited").as_f64().expect("waited seconds");
    assert!(
        (0.19..=0.25).contains(&waited),
        "expected ~0.21 s waited, got {waited}"
    );
}

/// After an earlier task finishes and the script sits idle on a virtual clock, a later
/// `task.wait` and `task.delay` count from the current frame rather than from the earlier task.
#[test]
fn task_wait_and_delay_after_earlier_task_count_from_current_frame() {
    let src = r#"
let first_done = 0;
let second_done = 0;
let delayed_done = 0;
module.exports = {
    async first() {
        await task.wait(0.1);
        first_done += 1;
    },
    async second() {
        task.delay(0.2, () => {
            delayed_done += 1;
        });
        await task.wait(0.2);
        second_done += 1;
    },
    state() {
        return { first: first_done, second: second_done, delayed: delayed_done };
    },
};
"#;
    let script = Script::new("wait_after_task", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);

    rt.state.call("first", []).expect("call first");
    rt.frame(0.2);
    assert_eq!(
        rt.state
            .query("state", [])
            .expect("state")
            .get("first")
            .as_i64(),
        Some(1)
    );

    for _ in 0..20 {
        rt.frame(0.1);
    }

    rt.state.call("second", []).expect("call second");
    rt.frame(0.1);
    let mid = rt.state.query("state", []).expect("state");
    assert_eq!(
        mid.get("second").as_i64(),
        Some(0),
        "second task.wait(0.2) must not resume at +0.1 s"
    );
    assert_eq!(
        mid.get("delayed").as_i64(),
        Some(0),
        "task.delay(0.2) must not resume at +0.1 s"
    );

    rt.frame(0.15);
    let done = rt.state.query("state", []).expect("state");
    assert_eq!(
        done.get("second").as_i64(),
        Some(1),
        "second task.wait(0.2) resumes after +0.25 s"
    );
    assert_eq!(
        done.get("delayed").as_i64(),
        Some(1),
        "task.delay(0.2) resumes after +0.25 s"
    );
}

/// A wait too long for a `Duration` (`Infinity`, `1e30`) parks the task without a wake and
/// never panics the host; `NaN` and negative waits resume on the next poll, as `0` does.
#[test]
fn task_delay_and_wait_with_non_finite_huge_or_negative_seconds_never_panic() {
    let src = r#"
const fired = {};
function mark(name) {
    return () => { fired[name] = (fired[name] || 0) + 1; };
}
module.exports = {
    start() {
        task.delay(Infinity, mark("huge"));
        task.delay(1e30, mark("big"));
        task.delay(NaN, mark("nan"));
        task.delay(-1, mark("negative"));
        task.delay(0, mark("zero"));
        task.spawn(async () => {
            await task.wait(Infinity);
            mark("wait_huge")();
        });
        task.spawn(async () => {
            await task.wait(NaN);
            mark("wait_nan")();
        });
    },
    state() {
        return fired;
    },
};
"#;
    let script = Script::new("non_finite_waits", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("start", []).expect("call start");
    for _ in 0..5 {
        rt.frame(0.1);
    }
    let fired = rt.state.query("state", []).expect("state");
    for name in ["nan", "negative", "zero", "wait_nan"] {
        assert_eq!(
            fired.get(name).as_i64(),
            Some(1),
            "{name} resumes once on the next poll"
        );
    }
    for name in ["huge", "big", "wait_huge"] {
        assert_eq!(fired.get(name).as_i64(), None, "{name} must stay parked");
    }
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
}

/// The eight added WAI-ARIA 1.2 roles map onto Rune's AccessKit roles and unknown roles still fail.
#[test]
fn extended_aria_roles_reach_accessibility_tree_and_unknown_role_errors() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 300, h: 400 }, [
            ui.box({ key: "r_slider", role: "slider", label: "Volume", w: 100, h: 20 }),
            ui.box({ key: "r_spin", role: "spinbutton", label: "Count", w: 100, h: 20 }),
            ui.box({ key: "r_textbox", role: "textbox", label: "Notes", w: 100, h: 20 }),
            ui.box({ key: "r_progress", role: "progressbar", label: "Loading", w: 100, h: 20 }),
            ui.box({ key: "r_dialog", role: "dialog", label: "Confirm", w: 100, h: 20 }),
            ui.box({ key: "r_tablist", role: "tablist", label: "Sections", w: 100, h: 20 }),
            ui.box({ key: "r_combobox", role: "combobox", label: "Country", w: 100, h: 20 }),
            ui.box({ key: "r_tooltip", role: "tooltip", label: "Hint", w: 100, h: 20 }),
        ]);
    },
};
"#;
    let script = Script::new("roles", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );

    let elements = rt.elements();
    let tree = rt.accessibility_json();
    let expected = [
        ("r_slider", "slider", "slider"),
        ("r_spin", "spinbutton", "spin-button"),
        ("r_textbox", "textbox", "group"),
        ("r_progress", "progressbar", "progress-indicator"),
        ("r_dialog", "dialog", "dialog"),
        ("r_tablist", "tablist", "tab-list"),
        ("r_combobox", "combobox", "combo-box"),
        ("r_tooltip", "tooltip", "tooltip"),
    ];
    let role_in_a11y = |key: &str| -> Option<&str> {
        let mut stack = vec![&tree];
        while let Some(node) = stack.pop() {
            if node.get("key").and_then(|k| k.as_str()) == Some(key) {
                return node.get("role").and_then(|r| r.as_str());
            }
            if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
                stack.extend(children);
            }
        }
        None
    };
    for (key, rune_role, a11y_role) in expected {
        let el = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"));
        assert_eq!(el.role, rune_role, "element {key} Rune role");
        assert_eq!(
            role_in_a11y(key),
            Some(a11y_role),
            "a11y role for {key} in {tree}"
        );
    }

    let bad = Script::new(
        "bad_role",
        Sources::single(
            r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.box({ role: "widget" }); } };"#,
        ),
    );
    let _ = bad.render_uncached::<()>("render", true);
    assert!(
        bad.log()
            .iter()
            .any(|l| l.message.contains("unknown role widget")),
        "unknown role must log an error, got {:?}",
        bad.log()
    );
}

/// `matched` inside `view.Memo` still records and animates shared-element flights.
#[test]
fn matched_animates_inside_view_memo() {
    let src = r#"
const ui = require("@rune/ui");
let side = 0;
module.exports = {
    render(view) {
        return ui.col({ w: 300, h: 120, gap: 8 }, [
            ui.row({ key: "swap", w: 80, h: 24, onPress() { side = 1 - side; } }, ["Swap"]),
            view.Memo("pair", side, () => {
                const pill = ui.box({ key: "pill", matched: "memo-pill", w: 50, h: 30, fill: "indicator" });
                return ui.row({ w: 300, h: 40, justify: "between" }, [
                    ui.box({ key: "left", w: 60, h: 40 }, [side === 0 && pill]),
                    ui.box({ key: "right", w: 60, h: 40 }, [side === 1 && pill]),
                ]);
            }),
        ]);
    },
};
"#;
    let script = Script::new("memo_matched", Sources::single(src));
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (320.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    let start_x = rt.presented("pill").expect("pill start").0[0];
    let dest_x = rt.presented("right").expect("right slot").0[0];

    let (bx, by) = rt.find("swap").expect("swap");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.016);
    assert!(
        !rt.matched_handovers().is_empty(),
        "matched inside view.Memo should record handover"
    );
    rt.frame(0.05);
    let mid_x = rt.presented("pill").expect("pill mid").0[0];
    assert!(
        mid_x > start_x + 1.0 && mid_x < dest_x - 1.0,
        "matched inside view.Memo should fly: {start_x} -> {mid_x} -> {dest_x}"
    );
}

/// `view.reducedMotion` and `NodeArgs::reduced_motion()` follow `rt.set_system_reduced_motion`,
/// rebuild nested `view.Memo` and `ui.each` subtrees when reduced motion flips, and hit memo
/// without entering the VM when unchanged.
#[test]
fn reduced_motion_reaches_view_node_args_and_invalidates_memos() {
    use std::cell::Cell;
    use std::rc::Rc;

    let seen_host = Rc::new(Cell::new(None::<bool>));
    let seen_host_clone = seen_host.clone();
    let probe = crate::HostNode::new("motionProbe", move |args| {
        seen_host_clone.set(Some(args.reduced_motion()));
        Ok(rune::text(if args.reduced_motion() {
            "reduced"
        } else {
            "full"
        }))
    });

    let src = r#"
const ui = require("@rune/ui");
let memoBuilds = 0;
let eachBuilds = 0;
let lastReduced = null;
const items = [{ id: "a", v: 1 }];
module.exports = {
    render(view) {
        lastReduced = view.reducedMotion;
        return ui.col({ w: 200, h: 100 }, [
            view.Memo("card", 1, () => {
                memoBuilds += 1;
                return ui.motionProbe({ key: "probe" });
            }),
            ui.col({}, ui.each(items, "id", "v", () => {
                eachBuilds += 1;
                return ui.text(view.reducedMotion ? "rm-on" : "rm-off");
            })),
        ]);
    },
    state() {
        return { reduced: lastReduced, memoBuilds, eachBuilds };
    },
};
"#;
    let script = Script::with_options(
        "reduced_motion",
        Sources::single(src),
        crate::ScriptOptions::new().node(probe),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );

    let s0 = rt.state.query("state", []).expect("s0");
    assert_eq!(s0.get("reduced"), &Data::Bool(false));
    assert_eq!(s0.get("memoBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("eachBuilds").as_i64(), Some(1));
    assert_eq!(seen_host.get(), Some(false));

    rt.invalidate();
    rt.frame(0.016);
    let calls_before = rt.state.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_before,
        "unchanged reduced motion must hit memo"
    );

    rt.set_system_reduced_motion(true);
    rt.frame(0.016);
    let s1 = rt.state.query("state", []).expect("s1");
    assert_eq!(s1.get("reduced"), &Data::Bool(true));
    assert_eq!(
        s1.get("memoBuilds").as_i64(),
        Some(2),
        "view.Memo must rebuild on reducedMotion flip"
    );
    assert_eq!(
        s1.get("eachBuilds").as_i64(),
        Some(2),
        "ui.each must rebuild on reducedMotion flip"
    );
    assert_eq!(
        seen_host.get(),
        Some(true),
        "NodeArgs::reduced_motion() must reflect true"
    );

    rt.invalidate();
    rt.frame(0.016);
    let calls_rm = rt.state.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_rm,
        "steady reduced motion must hit memo"
    );

    rt.set_system_reduced_motion(false);
    rt.frame(0.016);
    let s2 = rt.state.query("state", []).expect("s2");
    assert_eq!(s2.get("reduced"), &Data::Bool(false));
    assert_eq!(s2.get("memoBuilds").as_i64(), Some(3));
    assert_eq!(s2.get("eachBuilds").as_i64(), Some(3));
    assert_eq!(seen_host.get(), Some(false));
}

/// A view's per-commit `cx.reduced_motion(true)` override reaches `view.reducedMotion`,
/// `NodeArgs::reduced_motion()`, and invalidates nested `view.Memo` subtrees.
#[test]
fn cx_reduced_motion_override_updates_view_and_node_args() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct Host {
        script: Script,
        override_reduced: bool,
    }

    let seen_host = Rc::new(Cell::new(None::<bool>));
    let seen_host_clone = seen_host.clone();
    let probe = crate::HostNode::new("motionProbe", move |args| {
        seen_host_clone.set(Some(args.reduced_motion()));
        Ok(rune::text("ok"))
    });

    let src = r#"
const ui = require("@rune/ui");
let memoBuilds = 0;
let lastReduced = null;
module.exports = {
    render(view) {
        lastReduced = view.reducedMotion;
        return view.Memo("root", 1, () => {
            memoBuilds += 1;
            return ui.motionProbe({ key: "probe" });
        });
    },
    state() {
        return { reduced: lastReduced, memoBuilds };
    },
};
"#;
    let script = Script::with_options(
        "cx_reduced",
        Sources::single(src),
        crate::ScriptOptions::new().node(probe),
    );
    let mut rt = Runtime::new(
        Host {
            script,
            override_reduced: false,
        },
        |s: &Host, cx: &mut Cx<Host>| {
            cx.reduced_motion(s.override_reduced);
            s.script.view(cx)
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        rt.state
            .script
            .query("state", [])
            .expect("s0")
            .get("reduced"),
        &Data::Bool(false)
    );
    assert_eq!(seen_host.get(), Some(false));

    rt.update(|s, _| s.override_reduced = true);
    rt.frame(0.016);
    let s1 = rt.state.script.query("state", []).expect("s1");
    assert_eq!(s1.get("reduced"), &Data::Bool(true));
    assert_eq!(s1.get("memoBuilds").as_i64(), Some(2));
    assert_eq!(seen_host.get(), Some(true));
}

/// `Script::surface` updates `view.dark`, `NodeArgs::dark()`, palette colours, `view.Memo`,
/// `ui.each`, and `ui.virtualList` rows on light -> dark -> light transitions, and hits memo
/// without entering the VM when appearance is unchanged.
#[test]
fn surface_dark_switch_updates_view_node_args_memos_each_and_virtual_list() {
    use std::cell::Cell;
    use std::rc::Rc;

    let seen_memo = Rc::new(Cell::new(None::<bool>));
    let seen_memo_in = seen_memo.clone();
    let seen_row = Rc::new(Cell::new(None::<bool>));
    let seen_row_in = seen_row.clone();

    let memo_probe = crate::HostNode::new("darkMemoProbe", move |args| {
        seen_memo_in.set(Some(args.dark()));
        Ok(rune::text(if args.dark() { "dark" } else { "light" }))
    });
    let row_probe = crate::HostNode::new("darkRowProbe", move |args| {
        seen_row_in.set(Some(args.dark()));
        Ok(rune::text(if args.dark() {
            "row-dark"
        } else {
            "row-light"
        }))
    });

    let src = r#"
const ui = require("@rune/ui");
let memoBuilds = 0;
let eachBuilds = 0;
let rowBuilds = 0;
let lastDark = null;
let lastRowDark = null;
const items = [{ id: "a", v: 1 }];
module.exports = {
    render(view) {
        lastDark = view.dark;
        return ui.col({ w: 220, h: 220 }, [
            view.Memo("card", 1, () => {
                memoBuilds += 1;
                return ui.darkMemoProbe({ key: "mprobe" });
            }),
            ui.col({}, ui.each(items, "id", "v", () => {
                eachBuilds += 1;
                return ui.text(view.dark ? "each-dark" : "each-light");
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
                    lastRowDark = view.dark;
                    return ui.row({ w: 220, h: 30 }, [ui.darkRowProbe({ key: "r-" + i })]);
                },
            }),
        ]);
    },
    state() {
        return {
            dark: lastDark,
            rowDark: lastRowDark,
            memoBuilds,
            eachBuilds,
            rowBuilds,
        };
    },
};
"#;
    let options = crate::ScriptOptions::new().node(memo_probe).node(row_probe);
    let script = Script::with_options("surface_dark", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let state_fn = export(&script, "state");
    let read_state = |s: &Script| s.eval_fn(&state_fn, &[]).expect("eval state");

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (220.0, 220.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    let s0 = read_state(&rt.state);
    assert_eq!(s0.get("dark"), &Data::Bool(false));
    assert_eq!(s0.get("rowDark"), &Data::Bool(false));
    assert_eq!(s0.get("memoBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("eachBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("rowBuilds").as_i64(), Some(2));
    assert_eq!(seen_memo.get(), Some(false));
    assert_eq!(seen_row.get(), Some(false));

    let calls_light = rt.state.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_light,
        "unchanged light surface must hit memo"
    );

    rt.set_system_dark(true);
    rt.frame(0.016);
    let s1 = read_state(&rt.state);
    assert_eq!(s1.get("dark"), &Data::Bool(true));
    assert_eq!(s1.get("rowDark"), &Data::Bool(true));
    assert_eq!(s1.get("memoBuilds").as_i64(), Some(2));
    assert_eq!(s1.get("eachBuilds").as_i64(), Some(2));
    assert_eq!(s1.get("rowBuilds").as_i64(), Some(4));
    assert_eq!(seen_memo.get(), Some(true));
    assert_eq!(seen_row.get(), Some(true));

    let calls_dark = rt.state.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_dark,
        "unchanged dark surface must hit memo"
    );

    rt.set_system_dark(false);
    rt.frame(0.016);
    let s2 = read_state(&rt.state);
    assert_eq!(s2.get("dark"), &Data::Bool(false));
    assert_eq!(s2.get("rowDark"), &Data::Bool(false));
    assert_eq!(s2.get("memoBuilds").as_i64(), Some(3));
    assert_eq!(s2.get("eachBuilds").as_i64(), Some(3));
    assert_eq!(s2.get("rowBuilds").as_i64(), Some(6));
    assert_eq!(seen_memo.get(), Some(false));
    assert_eq!(seen_row.get(), Some(false));
}

/// Node handles carry a 32-bit generation rather than wrapping every 4,096 renders, so a handle
/// cached on render 1 is still rejected on render 4,097.
#[test]
fn stale_node_handle_is_rejected_after_4096_renders() {
    let src = r#"
const ui = require("@rune/ui");
let saved = null;
let n = 0;
module.exports = {
    render() {
        n += 1;
        if (n === 1) {
            saved = ui.box({ key: "stale" });
            return ui.col({}, []);
        } else if (n <= 4096) {
            return ui.col({}, []);
        } else {
            const _fresh = ui.box({ key: "fresh" });
            return ui.col({}, [saved]);
        }
    },
};
"#;
    let script = Script::new("gen_wrap_64", Sources::single(src));
    for _ in 0..4096 {
        let _ = script.render_uncached::<()>("render", true);
    }
    assert!(
        script.log().is_empty(),
        "renders 1..4096 must succeed: {:?}",
        script.log()
    );
    let _ = script.render_uncached::<()>("render", true);
    assert!(
        script.log().iter().any(|l| l
            .message
            .contains("a node from an earlier render can't be reused")),
        "render 4097 must reject cached handle from render 1, got {:?}",
        script.log()
    );
}

/// `Children::size_hint` caps initial `Vec<El>` pre-allocation so a large array of `false` holes
/// does not reserve hundreds of thousands of `El` slots up front.
#[test]
fn sparse_boolean_children_cap_initial_vec_capacity() {
    let seen = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen_in = seen.clone();
    let probe = crate::HostNode::new("capProbe", move |args| {
        seen_in.set(Some((args.children.len(), args.children.capacity())));
        Ok(rune::el())
    });
    let src = r#"
const ui = require("@rune/ui");
const holes = new Array(200000).fill(false);
module.exports = {
    render() {
        holes[0] = ui.box({});
        return ui.capProbe({}, holes);
    },
};
"#;
    let script = Script::with_options(
        "sparse_children_cap",
        Sources::single(src),
        crate::ScriptOptions::new().node(probe),
    );
    let _ = script.render_uncached::<()>("render", true);
    assert!(
        script.log().is_empty(),
        "unexpected logs: {:?}",
        script.log()
    );
    let (len, cap) = seen.get().expect("probe called");
    assert_eq!(len, 1);
    assert!(cap <= 65, "expected capped capacity <= 65, got {cap}");
}

#[test]
fn render_arena_pool_is_bounded_and_cleared_on_collect_garbage() {
    crate::ui::clear_arena_pool();
    let src = r#"
const ui = require("@rune/ui");
const smallStyle = Object.freeze({ pad: 4 });
module.exports = {
    small() {
        return ui.box(smallStyle);
    },
    burst() {
        const items = [];
        for (let i = 0; i < 1200; i++) {
            items.push(ui.box(smallStyle));
        }
        return ui.col({}, items);
    },
};
"#;
    let script = Script::new("arena_pool_bounds", Sources::single(src));
    assert!(script.error().is_none(), "{:?}", script.error());

    // A large burst (> ARENA_POOL_MAX_SLOTS) must be dropped instead of retained in POOL.
    let _ = script.render_uncached::<()>("burst", true);
    let (count, max_cap) = crate::ui::arena_pool_stats();
    assert!(
        max_cap <= crate::ui::ARENA_POOL_MAX_SLOTS,
        "oversized render arena stayed pooled: count={count}, max_cap={max_cap}",
    );

    // Normal renders reuse POOL up to ARENA_POOL_MAX_BUFFERS, then collect_garbage clears it.
    let _ = script.render_uncached::<()>("small", true);
    let (count, max_cap) = crate::ui::arena_pool_stats();
    assert!((1..=crate::ui::ARENA_POOL_MAX_BUFFERS).contains(&count));
    assert!(max_cap <= crate::ui::ARENA_POOL_MAX_SLOTS);

    // Prewarmed spare VM and bloated host buffers are also reclaimed by collect_garbage().
    script.inner.prewarm();
    assert!(script.inner.has_spare_for_test());
    script.collect_garbage();
    assert_eq!(crate::ui::arena_pool_stats(), (0, 0));
    assert!(!script.inner.has_spare_for_test());
}

#[test]
fn collect_garbage_fires_dispose_signal_when_dropping_idle_spare_vm() {
    use std::cell::Cell;
    use std::rc::Rc;

    let aborts = Rc::new(Cell::new(0u32));
    let aborts_setup = Rc::clone(&aborts);
    let opts = crate::ScriptOptions::new().setup(move |host| {
        let sig = host.dispose_signal();
        let count = Rc::clone(&aborts_setup);
        let ctx = host.ctx();
        let cb = ctx.new_local_fn("onAbort", move |_, _| {
            count.set(count.get() + 1);
            Ok(crate::Val::UNDEFINED)
        });
        let add = ctx
            .obj_get_str(sig, "addEventListener")
            .expect("addEventListener");
        let name = ctx.new_str("abort");
        ctx.call_fn_val(add, sig, &[name, cb])
            .map_err(|e| crate::JsError::runtime(ctx.format_val(e)))?;
        Ok(())
    });
    let script = Script::with_options(
        "spare_dispose_signal",
        Sources::single("module.exports = { render() { return null; } };"),
        opts,
    );
    assert!(script.error().is_none(), "{:?}", script.error());
    assert_eq!(aborts.get(), 0);

    script.prewarm();
    assert!(script.inner.has_spare_for_test());
    script.collect_garbage();
    assert!(!script.inner.has_spare_for_test());
    assert_eq!(aborts.get(), 1, "dropping spare VM must fire its dispose signal");

    drop(script);
    assert_eq!(aborts.get(), 2, "dropping live VM still fires its own dispose signal");
}

#[test]
fn host_retained_bytes_accounts_for_wrappers_deduplicates_shared_bundles_and_shrinks_on_trim_idle() {
    use std::collections::HashSet;

    let shared_lib = format!("module.exports = {{ pad: {:?} }};", "a".repeat(8192));
    let init_js = r#"
const ui = require("@rune/ui");
const lib = require("./lib.js");
const DARK_STYLES = [];
const LIGHT_STYLES = [];
for (let i = 0; i < 40; i += 1) {
    DARK_STYLES.push(Object.freeze({ pad: 4, fill: "card", radius: 4, key: "d-" + i }));
    LIGHT_STYLES.push(Object.freeze({ pad: 4, fill: "card", radius: 4, key: "l-" + i }));
}
module.exports = {
    render(view) {
        const styles = view.dark ? DARK_STYLES : LIGHT_STYLES;
        const rows = [];
        for (let i = 0; i < styles.length; i += 1) {
            rows.push(ui.row(styles[i], [ui.text(lib.pad.slice(0, 4))]));
        }
        return ui.col({}, rows);
    },
    logMany() {
        for (let i = 0; i < 32; i += 1) {
            console.log("line-" + i + "-" + "x".repeat(64));
        }
    },
};
"#;
    let alt_js = r#"
const lib = require("./lib.js");
module.exports = { render() { return null; }, len() { return lib.pad.length; } };
"#;
    let sources = Sources::new().with("init.js", init_js).with("alt.js", alt_js).with("lib.js", shared_lib);
    let compiled = sources.compile().expect("compile shared bundle");
    let s1 = Script::with_compiled("host_acc_1", sources.clone(), compiled.clone(), crate::ScriptOptions::new());
    let s2 = Script::with_compiled("host_acc_2", sources.clone(), compiled.with_entry("alt.js").expect("alt entry"), crate::ScriptOptions::new());
    assert!(s1.error().is_none(), "s1: {:?}", s1.error());
    assert!(s2.error().is_none(), "s2: {:?}", s2.error());

    let base = s1.host_retained_bytes();
    assert!(base > 8192, "sources/compiled + host wrappers must be accounted (got {base})");
    let _ = s1.render_uncached::<()>("render", true);
    let after_dark = s1.host_retained_bytes();
    assert!(after_dark > base, "frozen templates must grow host_retained_bytes ({base} -> {after_dark})");
    let _ = s1.render_uncached::<()>("render", false);
    let after_both = s1.host_retained_bytes();
    assert!(after_both > after_dark, "second-theme templates must grow host_retained_bytes ({after_dark} -> {after_both})");
    s1.query("logMany", []).expect("logMany");
    let after_log = s1.host_retained_bytes();
    assert!(after_log > after_both, "log entries must grow host_retained_bytes");
    s1.prewarm();
    let with_spare = s1.host_retained_bytes();
    assert!(with_spare > after_log, "prewarmed spare VM must grow host_retained_bytes ({after_log} -> {with_spare})");

    // Combined VM + host total is order-independent, and revisiting the same Script returns 0.
    let (mut seen_a, mut seen_b) = (HashSet::new(), HashSet::new());
    let alloc_first = s1.allocated_bytes_dedup(&mut seen_a);
    let host_second = s1.host_retained_bytes_dedup(&mut seen_a);
    let host_first = s1.host_retained_bytes_dedup(&mut seen_b);
    let alloc_second = s1.allocated_bytes_dedup(&mut seen_b);
    assert_eq!(alloc_first.total() + host_second, alloc_second.total() + host_first);
    assert_eq!(s1.host_retained_bytes_dedup(&mut seen_a), 0, "revisiting same Script must return 0");

    // trim_idle drops the spare VM and stale-theme templates and trims idle VM/thread state.
    s1.trim_idle();
    assert!(!s1.inner.has_spare_for_test());
    let after_trim = s1.host_retained_bytes();
    assert!(after_trim < with_spare, "trim_idle must reclaim spare VM and inactive templates ({with_spare} -> {after_trim})");

    // Shared Compiled / Sources deduplicate across sibling scripts via seen_shared.
    let s2_solo = s2.host_retained_bytes();
    let mut seen = HashSet::new();
    let s1_dedup = s1.host_retained_bytes_dedup(&mut seen);
    let s2_dedup = s2.host_retained_bytes_dedup(&mut seen);
    assert!(s1_dedup > 0);
    assert!(s2_dedup < s2_solo, "shared Compiled/Sources must deduplicate ({s2_solo} -> {s2_dedup})");

    // Re-entrant query inside with_ctx never panics.
    let reentrant = s1.with_ctx(|_| s1.host_retained_bytes()).expect("with_ctx");
    assert!(reentrant > 0);
}

#[test]
fn idle_poll_preserves_elapsed_wall_clock_for_later_timers() {
    let src = "let f=0;module.exports={schedule(){setTimeout(()=>{f+=1;},200);},fired(){return f;}};";
    let script = Script::new("idle_wall_clock", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(10.0);
    // Anchor Sched at 10.0 s, then run an idle poll before sleeping 60 ms.
    assert_eq!(rt.state.query("fired", []).unwrap().as_i64(), Some(0));
    let calls_before = rt.state.metrics().vm_calls;
    rt.frame(0.0);
    assert_eq!(rt.state.metrics().vm_calls, calls_before);
    std::thread::sleep(std::time::Duration::from_millis(60));
    rt.state.call("schedule", []).expect("schedule");
    let due = rt.state.next_deadline().expect("deadline");
    assert!(due >= 10.25, "expected >= 10.25, got {due}");
    rt.frame(0.07);
    assert_eq!(rt.state.query("fired", []).unwrap().as_i64(), Some(0));
    rt.frame(0.14);
    assert_eq!(rt.state.query("fired", []).unwrap().as_i64(), Some(0));
    rt.frame((due - rt.clock + 0.05).max(0.05));
    assert_eq!(rt.state.query("fired", []).unwrap().as_i64(), Some(1));
}
