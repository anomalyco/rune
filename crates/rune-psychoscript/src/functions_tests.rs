//! `Script::try_render_fn` and `Script::render_fn`: rendering script functions and theme memo
//! invalidation.

use crate::{Data, JsFn, Script, Sources};

const SRC: &str = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.text("main");
    },
    good(view, label) {
        return ui.text(label);
    },
    bad(view) {
        throw new Error("boom");
    },
};
"#;

fn export(script: &Script, name: &str) -> JsFn {
    let module = script.module().expect("running");
    let name = name.to_owned();
    script
        .with_ctx(move |ctx| module.get_fn(ctx, &name))
        .flatten()
        .expect("exported")
}

/// A render that succeeds returns its element; one that throws returns the error, logged,
/// instead of the error card.
#[test]
fn try_render_fn_returns_element_or_error() {
    let script = Script::new("try_render", Sources::single(SRC));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let good = export(&script, "good");
    assert!(
        script
            .try_render_fn::<()>(false, &good, &[Data::from("hello")])
            .expect("good render")
            .is_some()
    );

    let bad = export(&script, "bad");
    let err = script
        .try_render_fn::<()>(false, &bad, &[])
        .err()
        .expect("render threw");
    assert!(err.message.contains("boom"), "message: {}", err.message);
    assert!(
        script.log().iter().any(|l| l.message.contains("boom")),
        "logged"
    );
}

/// A script that failed to start returns its stored error, the one `Script::error` gives,
/// without entering any VM.
#[test]
fn try_render_fn_returns_stored_failure() {
    let good = Script::new("try_render_good", Sources::single(SRC));
    let f = export(&good, "good");

    let failed = Script::new(
        "try_render_failed",
        Sources::single(r#"throw new Error("start failed");"#),
    );
    let stored = failed.error().expect("start failed");
    let err = failed
        .try_render_fn::<()>(false, &f, &[Data::from("hello")])
        .err()
        .expect("not running");
    assert_eq!(err, stored);
    assert_eq!(failed.metrics().renders, 0, "no render ran");
}

/// `Script::render_fn` invalidates its surface memo, nested `view.Memo`, `ui.each`, and
/// `ui.virtualList` rows (plus `NodeArgs::dark()` and palette colours) whenever `dark` flips
/// light -> dark -> light, even when `Env::system_dark` stays constant, and hits memo with zero
/// VM calls on steady frames.
#[test]
fn render_fn_dark_switch_invalidates_surface_memos_each_and_virtual_list() {
    use std::cell::Cell;
    use std::rc::Rc;

    use rune::{Color, Cx, Env, Runtime};

    use crate::{HostNode, ScriptOptions};

    struct Host {
        script: Script,
        panel: JsFn,
        dark: bool,
    }

    let memo_seen = Rc::new(Cell::new(None::<(bool, Color)>));
    let memo_seen_in = memo_seen.clone();
    let row_seen = Rc::new(Cell::new(None::<(bool, Color)>));
    let row_seen_in = row_seen.clone();

    let memo_probe = HostNode::new("memoProbe", move |args| {
        memo_seen_in.set(Some((args.dark(), args.palette("bg").expect("bg"))));
        Ok(rune::text(if args.dark() { "m-dark" } else { "m-light" }))
    });
    let row_probe = HostNode::new("rowProbe", move |args| {
        row_seen_in.set(Some((args.dark(), args.palette("bg").expect("bg"))));
        Ok(rune::text(if args.dark() { "r-dark" } else { "r-light" }))
    });

    let src = r#"
const ui = require("@rune/ui");
let renderBuilds = 0;
let memoBuilds = 0;
let eachBuilds = 0;
let rowBuilds = 0;
let lastViewDark = null;
let lastRowViewDark = null;
const items = [{ id: "x", v: 1 }];
module.exports = {
    panel(view) {
        renderBuilds += 1;
        lastViewDark = view.dark;
        return ui.col({ w: 240, h: 240 }, [
            view.Memo("card", 1, () => {
                memoBuilds += 1;
                return ui.memoProbe({ key: "mprobe" });
            }),
            ui.col({}, ui.each(items, "id", "v", () => {
                eachBuilds += 1;
                return ui.text(view.dark ? "e-dark" : "e-light");
            })),
            ui.virtualList({
                key: "vlist",
                w: 240,
                h: 120,
                count: 2,
                estimatedRowHeight: 30,
                version: 1,
                rowVersions: [1, 1],
                renderRow(i) {
                    rowBuilds += 1;
                    lastRowViewDark = view.dark;
                    return ui.row({ w: 240, h: 30 }, [ui.rowProbe({ key: "rprobe-" + i })]);
                },
            }),
        ]);
    },
    stats() {
        return {
            renderBuilds,
            memoBuilds,
            eachBuilds,
            rowBuilds,
            viewDark: lastViewDark,
            rowViewDark: lastRowViewDark,
        };
    },
};
"#;
    let options = ScriptOptions::new().node(memo_probe).node(row_probe);
    let script = Script::with_options("render_fn_theme", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let panel = export(&script, "panel");
    let stats_fn = export(&script, "stats");
    let stats = |s: &Script| s.eval_fn(&stats_fn, &[]).expect("stats");

    let mut rt = Runtime::new(
        Host {
            script,
            panel,
            dark: false,
        },
        |s: &Host, _: &mut Cx<Host>| {
            s.script
                .render_fn::<Host>("panel", 1, s.dark, &s.panel, &[])
                .expect("panel ok")
                .expect("panel present")
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.script.log().is_empty(),
        "logs: {:?}",
        rt.state.script.log()
    );

    let light_bg = rune::tok::theme(false).bg;
    let dark_bg = rune::tok::theme(true).bg;

    let s0 = stats(&rt.state.script);
    assert_eq!(s0.get("viewDark"), &Data::Bool(false));
    assert_eq!(s0.get("rowViewDark"), &Data::Bool(false));
    assert_eq!(s0.get("renderBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("memoBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("eachBuilds").as_i64(), Some(1));
    assert_eq!(s0.get("rowBuilds").as_i64(), Some(2));
    assert_eq!(memo_seen.get(), Some((false, light_bg)));
    assert_eq!(row_seen.get(), Some((false, light_bg)));

    // Steady frame in light mode must hit memo without entering the VM.
    let calls_light = rt.state.script.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().vm_calls,
        calls_light,
        "unchanged light render_fn must hit memo"
    );

    // Flip light -> dark.
    rt.update(|s, _| s.dark = true);
    rt.frame(0.016);
    let s1 = stats(&rt.state.script);
    assert_eq!(
        s1.get("viewDark"),
        &Data::Bool(true),
        "view.dark must update to true"
    );
    assert_eq!(
        s1.get("rowViewDark"),
        &Data::Bool(true),
        "virtualList row view.dark must update to true"
    );
    assert_eq!(
        s1.get("renderBuilds").as_i64(),
        Some(2),
        "render_fn must rebuild on light -> dark"
    );
    assert_eq!(
        s1.get("memoBuilds").as_i64(),
        Some(2),
        "view.Memo must rebuild on light -> dark"
    );
    assert_eq!(
        s1.get("eachBuilds").as_i64(),
        Some(2),
        "ui.each must rebuild on light -> dark"
    );
    assert_eq!(
        s1.get("rowBuilds").as_i64(),
        Some(4),
        "ui.virtualList rows must rebuild on light -> dark"
    );
    assert_eq!(memo_seen.get(), Some((true, dark_bg)));
    assert_eq!(row_seen.get(), Some((true, dark_bg)));

    // Steady frame in dark mode must hit memo.
    let calls_dark = rt.state.script.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().vm_calls,
        calls_dark,
        "unchanged dark render_fn must hit memo"
    );

    // Flip dark -> light.
    rt.update(|s, _| s.dark = false);
    rt.frame(0.016);
    let s2 = stats(&rt.state.script);
    assert_eq!(
        s2.get("viewDark"),
        &Data::Bool(false),
        "view.dark must update back to false"
    );
    assert_eq!(
        s2.get("rowViewDark"),
        &Data::Bool(false),
        "virtualList row view.dark must update back to false"
    );
    assert_eq!(
        s2.get("renderBuilds").as_i64(),
        Some(3),
        "render_fn must rebuild on dark -> light"
    );
    assert_eq!(
        s2.get("memoBuilds").as_i64(),
        Some(3),
        "view.Memo must rebuild on dark -> light"
    );
    assert_eq!(
        s2.get("eachBuilds").as_i64(),
        Some(3),
        "ui.each must rebuild on dark -> light"
    );
    assert_eq!(
        s2.get("rowBuilds").as_i64(),
        Some(6),
        "ui.virtualList rows must rebuild on dark -> light"
    );
    assert_eq!(memo_seen.get(), Some((false, light_bg)));
    assert_eq!(row_seen.get(), Some((false, light_bg)));
}

/// Two `render_fn` surfaces on the same script with opposite `dark` flags keep their own
/// themes (including virtualList rows) and both hit memo on steady frames without thrashing.
#[test]
fn render_fn_two_surfaces_with_opposite_themes_both_stay_cached() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rune::{Cx, Env, Runtime, col};

    use crate::{HostNode, ScriptOptions};

    struct Host {
        script: Script,
        panel: JsFn,
    }

    let seen = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    let seen_in = seen.clone();
    let probe = HostNode::new("themeProbe", move |args| {
        seen_in
            .borrow_mut()
            .push((args.string("tag").unwrap_or("").to_owned(), args.dark()));
        Ok(rune::el())
    });
    let src = r#"
const ui = require("@rune/ui");
let builds = 0;
module.exports = {
    panel(view, tag) {
        builds += 1;
        return ui.col({ w: 200, h: 80 }, [
            view.Memo("m-" + tag, 1, () => {
                return ui.themeProbe({ key: "p-" + tag, tag: tag + "-memo" });
            }),
            ui.virtualList({
                key: "vl-" + tag,
                w: 200,
                h: 40,
                count: 1,
                estimatedRowHeight: 30,
                version: 1,
                renderRow() {
                    return ui.row({ w: 200, h: 30 }, [
                        ui.themeProbe({ key: "r-" + tag, tag: tag + "-row" }),
                    ]);
                },
            }),
        ]);
    },
    builds() { return builds; },
};
"#;
    let script = Script::with_options(
        "two_themes",
        Sources::single(src),
        ScriptOptions::new().node(probe),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let panel = export(&script, "panel");
    let builds_fn = export(&script, "builds");

    let mut rt = Runtime::new(
        Host { script, panel },
        |s: &Host, _: &mut Cx<Host>| {
            col().size(200.0, 200.0).children([
                s.script
                    .render_fn::<Host>("dark_pane", 1, true, &s.panel, &[Data::from("dark")])
                    .expect("dark_pane ok")
                    .expect("dark_pane present"),
                s.script
                    .render_fn::<Host>("light_pane", 1, false, &s.panel, &[Data::from("light")])
                    .expect("light_pane ok")
                    .expect("light_pane present"),
            ])
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.script.log().is_empty(),
        "logs: {:?}",
        rt.state.script.log()
    );
    assert_eq!(
        rt.state
            .script
            .eval_fn(&builds_fn, &[])
            .expect("b")
            .as_i64(),
        Some(2)
    );
    let recorded = seen.take();
    assert!(
        recorded.contains(&("dark-memo".into(), true)),
        "recorded: {recorded:?}"
    );
    assert!(
        recorded.contains(&("dark-row".into(), true)),
        "recorded: {recorded:?}"
    );
    assert!(
        recorded.contains(&("light-memo".into(), false)),
        "recorded: {recorded:?}"
    );
    assert!(
        recorded.contains(&("light-row".into(), false)),
        "recorded: {recorded:?}"
    );

    let calls_before = rt.state.script.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().vm_calls,
        calls_before,
        "both opposite-theme surfaces must hit memo"
    );
}

/// Even when the outer render is uncached (`try_render_fn`), flipping `dark` light -> dark -> light
/// invalidates inner `view.Memo`, `ui.each`, and `ui.virtualList` memos independently of `Env::system_dark`.
#[test]
fn try_render_fn_dark_switch_invalidates_inner_memo_each_and_virtual_list() {
    use rune::{Cx, Env, Runtime};

    struct Host {
        script: Script,
        panel: JsFn,
        dark: bool,
    }

    let src = r#"
const ui = require("@rune/ui");
let memoBuilds = 0;
let eachBuilds = 0;
let rowBuilds = 0;
const items = [{ id: "a", v: 1 }];
module.exports = {
    panel(view) {
        return ui.col({ w: 200, h: 160 }, [
            view.Memo("inner", 1, () => {
                memoBuilds += 1;
                return ui.text(view.dark ? "m-dark" : "m-light");
            }),
            ui.col({}, ui.each(items, "id", "v", () => {
                eachBuilds += 1;
                return ui.text(view.dark ? "e-dark" : "e-light");
            })),
            ui.virtualList({
                key: "vl",
                w: 200,
                h: 80,
                count: 2,
                estimatedRowHeight: 30,
                version: 1,
                renderRow() {
                    rowBuilds += 1;
                    return ui.box({ w: 200, h: 30 }, [ui.text(view.dark ? "r-dark" : "r-light")]);
                },
            }),
        ]);
    },
    counts() {
        return { memo: memoBuilds, each: eachBuilds, row: rowBuilds };
    },
};
"#;
    let script = Script::new("try_render_theme", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let panel = export(&script, "panel");
    let counts_fn = export(&script, "counts");
    let counts = |s: &Script| s.eval_fn(&counts_fn, &[]).expect("counts");

    let mut rt = Runtime::new(
        Host {
            script,
            panel,
            dark: false,
        },
        |s: &Host, _: &mut Cx<Host>| {
            s.script
                .try_render_fn::<Host>(s.dark, &s.panel, &[])
                .expect("ok")
                .expect("present")
        },
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let c0 = counts(&rt.state.script);
    assert_eq!(c0.get("memo").as_i64(), Some(1));
    assert_eq!(c0.get("each").as_i64(), Some(1));
    assert_eq!(c0.get("row").as_i64(), Some(2));

    // Steady frame: inner memos all hit even though outer try_render_fn runs.
    rt.invalidate();
    rt.frame(0.016);
    let c_steady = counts(&rt.state.script);
    assert_eq!(c_steady.get("memo").as_i64(), Some(1));
    assert_eq!(c_steady.get("each").as_i64(), Some(1));
    assert_eq!(c_steady.get("row").as_i64(), Some(2));

    // Flip light -> dark: all three inner memos rebuild.
    rt.update(|s, _| s.dark = true);
    rt.frame(0.016);
    let c1 = counts(&rt.state.script);
    assert_eq!(
        c1.get("memo").as_i64(),
        Some(2),
        "inner view.Memo must rebuild on dark flip"
    );
    assert_eq!(
        c1.get("each").as_i64(),
        Some(2),
        "inner ui.each must rebuild on dark flip"
    );
    assert_eq!(
        c1.get("row").as_i64(),
        Some(4),
        "inner ui.virtualList must rebuild on dark flip"
    );

    // Flip dark -> light: all three rebuild again.
    rt.update(|s, _| s.dark = false);
    rt.frame(0.016);
    let c2 = counts(&rt.state.script);
    assert_eq!(c2.get("memo").as_i64(), Some(3));
    assert_eq!(c2.get("each").as_i64(), Some(3));
    assert_eq!(c2.get("row").as_i64(), Some(6));
}

#[test]
fn render_fn_dirty_checks_view_flags_and_passes_inline_and_overflow_args() {
    let src = r#"
const ui = require("@rune/ui");
let seen = [];
module.exports = {
    viewCheck(view, ...args) {
        seen.push({
            dark: view.dark,
            rm: view.reducedMotion,
            sum: args.reduce((a, b) => a + b, 0),
            len: args.length,
        });
        return ui.text("ok");
    },
    history() { return seen; },
};
"#;
    let script = Script::new("fn_args_flags", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let module = script.module().expect("module");
    let f = script
        .with_ctx(|ctx| module.get_fn(ctx, "viewCheck"))
        .flatten()
        .expect("viewCheck");

    // 0 args (stack path), dark=false, rm=false
    script.try_render_fn::<()>(false, &f, &[]).expect("0 args");
    // 7 args (stack path boundary), dark=false (cached), rm=false (cached)
    let seven: Vec<Data> = (1..=7).map(Data::from).collect();
    script
        .try_render_fn::<()>(false, &f, &seven)
        .expect("7 args");
    // 10 args (Vec overflow path), dark=true (dirty!), rm=true (dirty!)
    script.set_reduced_motion(true);
    let ten: Vec<Data> = (1..=10).map(Data::from).collect();
    script.try_render_fn::<()>(true, &f, &ten).expect("10 args");
    // Flip back to dark=false, rm=false
    script.set_reduced_motion(false);
    script
        .try_render_fn::<()>(false, &f, &[Data::from(99)])
        .expect("1 arg");

    let hist = script.query("history", []).expect("history");
    let Data::List(items) = hist else {
        panic!("expected list, got {hist:?}");
    };
    assert_eq!(items.len(), 4);

    assert_eq!(items[0].get("dark").as_bool(), Some(false));
    assert_eq!(items[0].get("rm").as_bool(), Some(false));
    assert_eq!(items[0].get("len").as_i64(), Some(0));

    assert_eq!(items[1].get("dark").as_bool(), Some(false));
    assert_eq!(items[1].get("rm").as_bool(), Some(false));
    assert_eq!(items[1].get("sum").as_i64(), Some(28));

    assert_eq!(items[2].get("dark").as_bool(), Some(true));
    assert_eq!(items[2].get("rm").as_bool(), Some(true));
    assert_eq!(items[2].get("sum").as_i64(), Some(55));

    assert_eq!(items[3].get("dark").as_bool(), Some(false));
    assert_eq!(items[3].get("rm").as_bool(), Some(false));
    assert_eq!(items[3].get("sum").as_i64(), Some(99));
}

#[test]
fn script_next_deadline_tracks_set_timeout_fire_and_clear() {
    use rune::{Cx, Env, Runtime};

    let broken = Script::new("broken_deadline", Sources::single("syntax error !!!"));
    assert!(broken.error().is_some());
    assert_eq!(broken.next_deadline(), None);

    let src = r#"
const ui = require("@rune/ui");
const fired = [];
const ids = {};
module.exports = {
    render() {
        return ui.text("ok");
    },
    schedule(name, ms) {
        ids[name] = setTimeout(() => {
            fired.push(name);
        }, ms);
    },
    cancel(name) {
        clearTimeout(ids[name]);
    },
    cancelDefer() {
        const h = task.defer(() => {
            fired.push("cancelled-defer");
        });
        h.cancel();
    },
    fired() {
        return fired.join(",");
    },
};
"#;
    let script = Script::new("next_deadline", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.next_deadline(),
        None,
        "idle script has no pending deadline"
    );

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (100.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.frame(1.0);
    assert_eq!(rt.state.next_deadline(), None);

    // Schedule slow (2.0 s) then fast (0.2 s): next_deadline reports the earliest pending timer.
    rt.state
        .call("schedule", [Data::from("slow"), Data::from(2000_i64)])
        .expect("schedule slow");
    let slow_due = rt
        .state
        .next_deadline()
        .expect("slow timer sets finite deadline");
    assert!(
        slow_due >= 2.95,
        "expected slow deadline >= 2.95 s, got {slow_due}"
    );

    rt.state
        .call("schedule", [Data::from("fast"), Data::from(200_i64)])
        .expect("schedule fast");
    let fast_due = rt
        .state
        .next_deadline()
        .expect("fast timer becomes earliest deadline");
    assert!(
        fast_due < slow_due && fast_due >= 1.15,
        "expected earliest deadline < {slow_due}, got {fast_due}"
    );

    // Before fast_due: timer stays pending and deadline is unchanged.
    rt.frame(0.1);
    assert_eq!(rt.state.next_deadline(), Some(fast_due));

    // Past fast_due but well before slow_due: fast fires and next_deadline advances to slow_due.
    let step = (fast_due - rt.clock + 0.05).max(0.05);
    rt.frame(step);
    assert_eq!(
        rt.state.next_deadline(),
        Some(slow_due),
        "after fast fires, next_deadline advances to slow"
    );
    assert_eq!(
        rt.state.query("fired", []).expect("fired").as_str(),
        Some("fast")
    );

    // Cancelling the remaining timer via eval_fn updates deadline via note_schedule -> None.
    let cancel_fn = export(&rt.state, "cancel");
    rt.state
        .eval_fn(&cancel_fn, &[Data::from("slow")])
        .expect("cancel slow");
    assert_eq!(
        rt.state.next_deadline(),
        None,
        "clearing the last pending timer clears next_deadline"
    );

    // Schedule one more timer and let it fire: deadline returns to None.
    rt.state
        .call("schedule", [Data::from("last"), Data::from(100_i64)])
        .expect("schedule last");
    let last_due = rt
        .state
        .next_deadline()
        .expect("last timer sets finite deadline");
    rt.frame((last_due - rt.clock + 0.05).max(0.05));
    assert_eq!(
        rt.state.next_deadline(),
        None,
        "firing the last timer clears next_deadline"
    );
    assert_eq!(
        rt.state.query("fired", []).expect("fired").as_str(),
        Some("fast,last")
    );

    // Cancelled task.defer via eval_fn must not report a live pending deadline.
    let cancel_defer_fn = export(&rt.state, "cancelDefer");
    rt.state.eval_fn(&cancel_defer_fn, &[]).expect("cancelDefer");
    assert_eq!(
        rt.state.next_deadline(),
        None,
        "cancelled defer must not report a pending next_deadline"
    );

    // Scheduling and cancelling a timer through Script::with_ctx syncs next_deadline immediately.
    let sched_fn = export(&rt.state, "schedule");
    rt.state
        .with_ctx(|ctx| {
            let name = ctx.new_str("ctx");
            ctx.call_fn_val(sched_fn.val(ctx), crate::Val::UNDEFINED, &[name, crate::Val::num(500.0)])
                .expect("with_ctx schedule");
        })
        .expect("with_ctx");
    assert!(
        rt.state.next_deadline().is_some(),
        "with_ctx setTimeout must sync next_deadline"
    );
    rt.state
        .with_ctx(|ctx| {
            let name = ctx.new_str("ctx");
            ctx.call_fn_val(cancel_fn.val(ctx), crate::Val::UNDEFINED, &[name])
                .expect("with_ctx cancel");
        })
        .expect("with_ctx");
    assert_eq!(
        rt.state.next_deadline(),
        None,
        "with_ctx clearTimeout must clear next_deadline"
    );
}

#[test]
fn env_cache_reuses_rc_across_renders_and_rows_and_falls_back_when_shared() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use rune::{Color, Cx, Env as RuneEnv, Runtime};

    use crate::{HostNode, ScriptOptions};

    #[derive(Debug, PartialEq)]
    struct Sample {
        ptr: usize,
        dark: bool,
        reduced_motion: bool,
        event_tag: Option<u64>,
        accent: Option<Color>,
        has_shadows: bool,
    }

    let samples: Rc<RefCell<Vec<Sample>>> = Rc::default();
    let hold_next = Rc::new(Cell::new(false));
    let held: Rc<RefCell<Option<Rc<crate::ui::Env>>>> = Rc::default();

    let samples_in = Rc::clone(&samples);
    let hold_in = Rc::clone(&hold_next);
    let held_in = Rc::clone(&held);

    let first_accent = rune::color::hex("#3366cc").expect("hex");
    let second_accent = rune::color::hex("#e64d1a").expect("hex");

    let opts = ScriptOptions::new()
        .palette(Rc::new(move |name, _| {
            (name == "accent").then_some(first_accent)
        }))
        .node(HostNode::new("probe", move |_args| {
            crate::ui::top(|f| {
                samples_in.borrow_mut().push(Sample {
                    ptr: Rc::as_ptr(&f.env) as usize,
                    dark: f.env.dark,
                    reduced_motion: f.env.reduced_motion,
                    event_tag: f.env.event_tag,
                    accent: f.env.color("accent"),
                    has_shadows: f.env.shadows.is_some(),
                });
                if hold_in.replace(false) {
                    *held_in.borrow_mut() = Some(Rc::clone(&f.env));
                }
            });
            Ok(rune::el())
        }));

    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 200, h: 160 }, [
            ui.probe({}),
            ui.virtualList({
                key: "rows",
                w: 200,
                h: 120,
                count: 4,
                estimatedRowHeight: 30,
                renderRow() {
                    return ui.box({ w: 200, h: 30 }, [ui.probe({})]);
                },
            }),
        ]);
    },
    plain() {
        return ui.probe({});
    },
};
"#;
    let script = Script::with_options("env_reuse", Sources::single(src), opts);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 160.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);

    // Main render + all mounted virtualList rows must reuse the exact same Rc<Env> allocation.
    let initial_ptr = {
        let recorded = samples.borrow();
        assert!(
            recorded.len() >= 5,
            "expected root render + 4 row probes, got {}",
            recorded.len()
        );
        let first_ptr = recorded[0].ptr;
        assert!(
            recorded.iter().all(|s| s.ptr == first_ptr),
            "every sequential render and virtualList row should reuse one Rc<Env>: {recorded:?}"
        );
        assert_eq!(recorded[0].accent, Some(first_accent));
        assert!(!recorded[0].has_shadows);
        first_ptr
    };

    // Mutating palette, shadows, dark, reduced_motion, and event_tag updates the reused Env cleanly.
    samples.borrow_mut().clear();
    rt.state.set_palette(Rc::new(move |name, _| {
        (name == "accent").then_some(second_accent)
    }));
    rt.state.set_shadows(Some(Rc::new(|_, _| None)));
    rt.state.set_reduced_motion(true);
    let _ = rt
        .state
        .with_event_tag(77, || rt.state.render_uncached::<()>("plain", false));
    {
        let recorded = samples.borrow();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0],
            Sample {
                ptr: initial_ptr,
                dark: false,
                reduced_motion: true,
                event_tag: Some(77),
                accent: Some(second_accent),
                has_shadows: true,
            }
        );
    }

    // Holding a strong Rc<Env> reference forces fallback to a fresh Rc<Env> without mutating held.
    samples.borrow_mut().clear();
    hold_next.set(true);
    let _ = rt.state.render_uncached::<()>("plain", true);
    let _ = rt.state.render_uncached::<()>("plain", false);
    let _ = rt.state.render_uncached::<()>("plain", false);
    {
        let recorded = samples.borrow();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].ptr, initial_ptr);
        assert_ne!(
            recorded[1].ptr, initial_ptr,
            "shared Rc<Env> must not be mutated in place"
        );
        assert_eq!(
            recorded[2].ptr, recorded[1].ptr,
            "fresh Rc<Env> is cached and reused on the following render"
        );
        let held_env = held.borrow();
        assert!(
            held_env.as_ref().expect("held env").dark,
            "held Env retains its original dark flag"
        );
    }
    *held.borrow_mut() = None;

    // trim_idle() clears the cached Rc<Env>.
    rt.state.trim_idle();
    let vm = rt.state.inner.vm().expect("live vm");
    assert!(
        vm.env_cache.borrow().is_none(),
        "trim_idle must release cached Rc<Env>"
    );
}

#[test]
fn data_args_inline_overflow_and_array_fn_with() {
    use super::args::{DataArgs, INLINE_DATA_ARGS};
    use crate::{HostCtx, Val};

    fn read_data(ctx: &mut HostCtx<'_>, val: Val) -> Data {
        Data::from_val(ctx, val)
    }

    for n in [
        0,
        1,
        INLINE_DATA_ARGS - 1,
        INLINE_DATA_ARGS,
        INLINE_DATA_ARGS + 1,
        16,
    ] {
        let expected: Vec<Data> = (0..n).map(|i| Data::String(format!("v{i}"))).collect();
        let collected: DataArgs = expected.iter().cloned().collect();
        assert_eq!(collected.as_slice(), expected.as_slice(), "n={n}");
        assert_eq!(
            matches!(collected, DataArgs::Inline { .. }),
            n <= INLINE_DATA_ARGS,
            "n={n}"
        );
    }

    let src = r#"
let seen = 0;
module.exports = {
    count(...args) { return args.length; },
    sum(a, b) { return (a || 0) + (b || 0); },
    record(v) { seen += v; },
    seen() { return seen; },
};
"#;
    let script = Script::new("inline_args", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    for n in [0_i64, 8, 9] {
        let args = (0..n).map(Data::from);
        assert_eq!(
            script.query("count", args).expect("count").as_i64(),
            Some(n)
        );
    }
    let sum = export(&script, "sum");
    assert_eq!(
        script
            .eval_fn_with(&sum, |_| Vec::new(), read_data)
            .expect("vec")
            .as_i64(),
        Some(0)
    );
    assert_eq!(
        script
            .eval_fn_with(&sum, |_| [], read_data)
            .expect("empty array")
            .as_i64(),
        Some(0)
    );
    assert_eq!(
        script
            .eval_fn_with(&sum, |_| [Val::num(10.0), Val::num(20.0)], read_data)
            .expect("array")
            .as_i64(),
        Some(30)
    );
    let record = export(&script, "record");
    script
        .call("record", [Data::from(3_i64)])
        .expect("call inline");
    script
        .spawn_fn_with(&record, |_| [Val::num(7.0)], None)
        .expect("spawn array");
    assert_eq!(script.query("seen", []).expect("seen").as_i64(), Some(10));
}
