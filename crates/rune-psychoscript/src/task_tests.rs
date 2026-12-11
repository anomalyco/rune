//! Scheduler timer ordering, cancellation, stale timer heap compaction, and deferred-task batch
//! limit tests.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune::{Cx, Env, Runtime};

use crate::task::Sched;
use crate::{Data, LogLevel, Script, ScriptOptions, Sources, Val};

fn heap_stats(script: &Script) -> (usize, usize) {
    script
        .with_ctx(|ctx| {
            ctx.with_user_data::<Sched, _>(|s| (s.timer_heap_len(), s.parked_len()))
                .expect("sched")
        })
        .expect("running vm")
}

/// Live timers with distinct and tied deadlines fire in exact `(at, seq)` order, and cancelling
/// a delayed handle stops it before it fires.
#[test]
fn timer_order_tie_breaking_and_cancel_stops_delay() {
    let src = r#"
const order = [];
let cancelledRuns = 0;
module.exports = {
    start() {
        task.delay(0.2, () => { order.push("b1"); });
        task.delay(0.1, () => { order.push("a1"); });
        task.delay(0.1, () => { order.push("a2"); });
        task.delay(0.2, () => { order.push("b2"); });
        const handle = task.delay(0.15, () => { cancelledRuns += 1; });
        task.cancel(handle);
    },
    state() {
        return { order, cancelledRuns };
    },
};
"#;
    let script = Script::new("task_order", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("start", []).expect("start");
    rt.frame(0.12);
    rt.frame(0.12);
    let st = rt.state.query("state", []).expect("state");
    assert_eq!(
        st.get("cancelledRuns").as_i64(),
        Some(0),
        "cancelled delay must never run"
    );
    assert_eq!(
        st.get("order"),
        &Data::List(vec!["a1".into(), "a2".into(), "b1".into(), "b2".into()]),
        "same-deadline timers must preserve FIFO insertion order"
    );
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
}

/// Repeatedly scheduling and cancelling far-future timers behind an earlier live timer
/// compacts stale entries out of the heap even though they never reach the top.
#[test]
fn cancelling_5000_far_future_timers_keeps_timer_heap_bounded() {
    let src = r#"
let cancelledFires = 0;
let liveFires = 0;
module.exports = {
    churn() {
        // An earlier live timer sits at the top of the heap so next_deadline() cannot drain
        // the cancelled far-future entries underneath it.
        task.delay(0.2, () => {
            liveFires += 1;
        });
        for (let i = 1; i <= 5000; i += 1) {
            const h = task.delay(1000 + i, () => {
                cancelledFires += 1;
            });
            task.cancel(h);
        }
    },
    state() {
        return { cancelled: cancelledFires, live: liveFires };
    },
};
"#;
    let script = Script::new("task_cancel_compact", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("churn", []).expect("churn");

    let (heap_len, live) = heap_stats(&rt.state);
    assert_eq!(live, 1);
    assert!(
        heap_len <= live * 2 + 64,
        "cancelled timer heap must stay bounded at <= live * 2 + 64 (got heap_len={heap_len}, live={live})"
    );

    rt.frame(0.25);
    let st = rt.state.query("state", []).expect("state");
    assert_eq!(
        st.get("live").as_i64(),
        Some(1),
        "blocking live timer must still fire once"
    );
    assert_eq!(
        st.get("cancelled").as_i64(),
        Some(0),
        "cancelled timers must never fire"
    );
    let (heap_after, live_after) = heap_stats(&rt.state);
    assert_eq!(live_after, 0);
    assert_eq!(heap_after, 0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
}

/// Cancelling a multi-`await` async loop (`while (true) { await task.wait(0.01); ticks += 1; }`)
/// stops it after the active `await` and leaves zero parked timers behind.
#[test]
fn task_cancel_stops_multi_await_async_loop() {
    let src = r#"
let ticks = 0;
let handle = null;
module.exports = {
    start() {
        handle = task.spawn(async () => {
            while (true) {
                await task.wait(0.1);
                ticks += 1;
            }
        });
    },
    stop() {
        task.cancel(handle);
    },
    ticks() {
        return ticks;
    },
};
"#;
    let script = Script::new("cancel_multi_await", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("start", []).expect("start");
    rt.frame(0.15);
    rt.frame(0.15);
    let before = rt
        .state
        .query("ticks", [])
        .expect("ticks")
        .as_i64()
        .expect("i64");
    assert_eq!(before, 2, "expected 2 ticks before cancel");

    rt.state.call("stop", []).expect("stop");
    assert_eq!(
        heap_stats(&rt.state).1,
        0,
        "cancel must remove the active timer"
    );
    for _ in 0..10 {
        rt.frame(0.02);
    }
    let after = rt
        .state
        .query("ticks", [])
        .expect("ticks")
        .as_i64()
        .expect("i64");
    assert_eq!(
        after, before,
        "cancelled multi-await task must never tick again"
    );
}

/// Cancelling a task awaiting `Signal.Wait()` unsubscribes it so firing the signal never resumes it.
#[test]
fn task_cancel_unsubscribes_signal_waiter() {
    let src = r#"
const sig = require("@rune/signal").new();
let resumed = 0;
let handle = null;
module.exports = {
    start() {
        handle = task.spawn(async () => {
            await sig.Wait();
            resumed += 1;
        });
    },
    stop() {
        task.cancel(handle);
    },
    fire() {
        sig.Fire("ping");
    },
    resumed() {
        return resumed;
    },
};
"#;
    let script = Script::new("cancel_signal_wait", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    script.call("start", []).expect("start");
    script.call("stop", []).expect("stop");
    script.call("fire", []).expect("fire");
    assert_eq!(
        script.query("resumed", []).expect("resumed").as_i64(),
        Some(0),
        "cancelled Signal.Wait() task must not resume when signal fires"
    );
}

/// Async task errors preserve their `file:line:col` stack trace in the script log.
#[test]
fn async_task_error_preserves_stack_trace() {
    let src = r#"
function boom() {
    throw new Error("kaboom");
}
module.exports = {
    go() {
        task.spawn(async () => {
            await task.wait(0.1);
            boom();
        });
    },
};
"#;
    let script = Script::new("task_stack", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("go", []).expect("go");
    rt.frame(0.2);
    let logs = rt.state.log();
    assert!(
        logs.iter()
            .any(|l| l.message.contains("kaboom") && l.message.contains("init.js:")),
        "expected stack trace naming init.js:<line> in logs, got {logs:?}"
    );
}

/// Top-level and `loadHotState` `task.defer` callbacks drain during startup and hot reload.
#[test]
fn top_level_and_hot_reload_task_defer_drains() {
    let src = r#"
let topRan = 0;
let hotRan = 0;
task.defer(() => { topRan += 1; });
module.exports = {
    state() {
        return { topRan, hotRan };
    },
    saveHotState() {
        return { ok: true };
    },
    loadHotState() {
        task.defer(() => { hotRan += 1; });
    },
};
"#;
    let script = Script::new("top_defer", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let s0 = script.query("state", []).expect("s0");
    assert_eq!(
        s0.get("topRan").as_i64(),
        Some(1),
        "top-level task.defer must drain"
    );
    assert_eq!(s0.get("hotRan").as_i64(), Some(0));

    script.reload(Sources::single(src)).expect("reload");
    let s1 = script.query("state", []).expect("s1");
    assert_eq!(
        s1.get("topRan").as_i64(),
        Some(1),
        "reloaded top-level task.defer must drain"
    );
    assert_eq!(
        s1.get("hotRan").as_i64(),
        Some(1),
        "loadHotState task.defer must drain"
    );
}

/// Standard JS `setTimeout`, `clearTimeout`, `setInterval`, and `clearInterval` operate in
/// milliseconds on Rune's frame clock, forward extra arguments, and leave zero parked timers
/// after cancellation or completion.
#[test]
fn standard_js_timers_set_timeout_and_set_interval() {
    let src = r#"
const events = [];
let cancelledRuns = 0;
let intervalTicks = 0;
let intervalId = 0;
let selfCancelTicks = 0;
let selfCancelId = 0;

module.exports = {
    start() {
        setTimeout((a, b) => { events.push(`t1:${a}:${b}`); }, 200, "x", 2);
        const cancelMe = setTimeout(() => { cancelledRuns += 1; }, 150);
        clearTimeout(cancelMe);
        // Clearing twice or with non-numeric/invalid IDs must be a safe no-op.
        clearTimeout(cancelMe);
        clearTimeout(null);
        clearInterval(undefined);

        intervalId = setInterval((tag) => {
            intervalTicks += 1;
            events.push(`iv:${tag}:${intervalTicks}`);
        }, 250, "p");

        selfCancelId = setInterval(() => {
            selfCancelTicks += 1;
            if (selfCancelTicks >= 2) {
                clearInterval(selfCancelId);
            }
        }, 100);
    },
    stopInterval() {
        clearInterval(intervalId);
    },
    state() {
        return { events, cancelledRuns, intervalTicks, selfCancelTicks };
    },
};
"#;
    let script = Script::new("js_timers", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("start", []).expect("start");

    // 160 ms: selfCancelId fires once (at 100 ms); cancelled 150 ms timeout must NOT fire;
    // 200 ms timeout and 250 ms interval have not fired yet.
    rt.frame(0.16);
    let st = rt.state.query("state", []).expect("state 160ms");
    assert_eq!(st.get("cancelledRuns").as_i64(), Some(0));
    assert_eq!(st.get("selfCancelTicks").as_i64(), Some(1));
    assert_eq!(st.get("intervalTicks").as_i64(), Some(0));
    assert_eq!(st.get("events"), &Data::List(vec![]));

    // 320 ms: 200 ms timeout fires, 250 ms interval fires tick 1, selfCancelId fires tick 2 and self-clears.
    rt.frame(0.16);
    let st = rt.state.query("state", []).expect("state 320ms");
    assert_eq!(st.get("selfCancelTicks").as_i64(), Some(2));
    assert_eq!(st.get("intervalTicks").as_i64(), Some(1));
    assert_eq!(
        st.get("events"),
        &Data::List(vec!["t1:x:2".into(), "iv:p:1".into()])
    );

    // 620 ms: intervalId fires tick 2; selfCancelId must NOT fire a 3rd time.
    rt.frame(0.30);
    let st = rt.state.query("state", []).expect("state 620ms");
    assert_eq!(st.get("selfCancelTicks").as_i64(), Some(2));
    assert_eq!(st.get("intervalTicks").as_i64(), Some(2));

    // Stop intervalId and advance further: neither interval must ever fire again, and zero timers remain parked.
    rt.state.call("stopInterval", []).expect("stopInterval");
    assert_eq!(
        heap_stats(&rt.state).1,
        0,
        "all timers must be unpinned after clearInterval and completion"
    );
    for _ in 0..5 {
        rt.frame(0.50);
    }
    let final_st = rt.state.query("state", []).expect("final state");
    assert_eq!(final_st.get("cancelledRuns").as_i64(), Some(0));
    assert_eq!(final_st.get("selfCancelTicks").as_i64(), Some(2));
    assert_eq!(final_st.get("intervalTicks").as_i64(), Some(2));
    assert_eq!(
        final_st.get("events"),
        &Data::List(vec!["t1:x:2".into(), "iv:p:1".into(), "iv:p:2".into()])
    );
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
}

/// Standard JS timer hardening: `setInterval(fn, 0)` runs at most once per `poll()` frame,
/// negative/`NaN`/`Infinity`/`> 2147483647`/omitted delays coerce cleanly, non-functions throw
/// `TypeError`, hostile thrown error getters do not break `setInterval`, `task.cancel(timerId)`
/// never cancels unrelated `task.delay` handles, and cross-cancellation + string IDs work.
#[test]
fn standard_js_timers_hardening_and_namespace_isolation() {
    let src = r#"
let zeroTicks = 0;
let zeroId = 0;
let coercedRuns = 0;
let hostileTicks = 0;
let hostileId = 0;
let taskDelayRan = 0;
let crossCancelledRan = 0;
let strCancelledRan = 0;
let nonFnErrors = 0;

module.exports = {
    start() {
        try { setTimeout("not a fn", 10); } catch (e) { if (e instanceof TypeError) nonFnErrors += 1; }
        try { setInterval(123, 10); } catch (e) { if (e instanceof TypeError) nonFnErrors += 1; }

        // Disjoint namespace: task.cancel(setTimeout(...)) must NOT cancel an unrelated task.delay.
        task.delay(0.05, () => { taskDelayRan += 1; });
        const jsTimerId = setTimeout(() => {}, 5000);
        task.cancel(jsTimerId);
        clearTimeout(jsTimerId);

        // Cross-cancellation (clearInterval on timeout, clearTimeout on stringified interval ID).
        const tCross = setTimeout(() => { crossCancelledRan += 1; }, 100);
        clearInterval(tCross);
        const iStr = setInterval(() => { strCancelledRan += 1; }, 100);
        clearTimeout(String(iStr));

        // Coerced edge delays (missing, negative, NaN, Infinity, > 2147483647 ms -> 0).
        setTimeout(() => { coercedRuns += 1; });
        setTimeout(() => { coercedRuns += 1; }, -50);
        setTimeout(() => { coercedRuns += 1; }, NaN);
        setTimeout(() => { coercedRuns += 1; }, Infinity);
        setTimeout(() => { coercedRuns += 1; }, 2147483648);

        // setInterval(fn, 0) must fire at most once per poll() frame without hanging.
        zeroId = setInterval(() => { zeroTicks += 1; }, 0);

        // Hostile error object with throwing .stack getter must not kill setInterval.
        hostileId = setInterval(() => {
            hostileTicks += 1;
            if (hostileTicks === 1) {
                throw {
                    get stack() { throw new Error("boom-in-stack"); },
                    get message() { throw new Error("boom-in-message"); },
                };
            }
        }, 0);
    },
    stop() {
        clearInterval(zeroId);
        clearInterval(hostileId);
    },
    state() {
        return {
            zeroTicks,
            coercedRuns,
            hostileTicks,
            taskDelayRan,
            crossCancelledRan,
            strCancelledRan,
            nonFnErrors,
        };
    },
};
"#;
    struct State {
        script: Script,
        polls: i64,
    }
    let script = Script::new("js_timers_hardening", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        State { script, polls: 0 },
        |_: &State, _: &mut Cx<State>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| {
        s.polls += 1;
        s.script.poll(now, tx)
    });
    rt.frame(0.0);
    rt.state.polls = 0;
    rt.state.script.call("start", []).expect("start");

    // Frame 1: coerced 0ms timeouts fire once, zeroId and hostileId each fire ONCE per poll().
    rt.frame(0.016);
    let polls_1 = rt.state.polls;
    assert_eq!(polls_1, 1, "expected single poll step");
    let st1 = rt.state.script.query("state", []).expect("state 1");
    assert_eq!(st1.get("nonFnErrors").as_i64(), Some(2));
    assert_eq!(st1.get("coercedRuns").as_i64(), Some(5));
    assert_eq!(
        st1.get("zeroTicks").as_i64(),
        Some(polls_1),
        "setInterval(fn, 0) must fire at most once per poll() frame"
    );
    assert_eq!(st1.get("hostileTicks").as_i64(), Some(polls_1));

    // Advance past 50ms: zeroId and hostileId fire at most once per poll() (hostile throw didn't kill it),
    // and the unrelated task.delay still runs!
    rt.frame(0.15);
    let polls_2 = rt.state.polls;
    assert!(polls_2 > polls_1);
    let st2 = rt.state.script.query("state", []).expect("state 2");
    assert_eq!(
        st2.get("zeroTicks").as_i64(),
        Some(polls_2),
        "setInterval(fn, 0) must fire at most once per poll() call"
    );
    assert_eq!(
        st2.get("hostileTicks").as_i64(),
        Some(polls_2),
        "hostile error getter in interval must not stop subsequent ticks"
    );
    assert_eq!(
        st2.get("taskDelayRan").as_i64(),
        Some(1),
        "task.cancel(setTimeout(...)) must not cancel unrelated task.delay"
    );
    assert_eq!(st2.get("crossCancelledRan").as_i64(), Some(0));
    assert_eq!(st2.get("strCancelledRan").as_i64(), Some(0));

    rt.state.script.call("stop", []).expect("stop");
    assert_eq!(
        heap_stats(&rt.state.script).1,
        0,
        "all timers must be unpinned"
    );
}

struct DropCounter(Rc<Cell<usize>>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn defer_stats(script: &Script) -> (usize, usize) {
    script
        .with_session(|s| {
            s.with_user_data::<Sched, _>(|sched| (sched.defers_len(), sched.pending_defers_len()))
                .expect("sched")
        })
        .expect("running vm")
}

fn set_defer_batch_limit(script: &Script, limit: usize) {
    script
        .with_session(|s| {
            s.with_user_data_mut::<Sched, _>(|sched| sched.set_defer_batch_limit(limit))
                .expect("sched");
        })
        .expect("running vm");
}

fn tracked_defer_options(ran: Rc<RefCell<Vec<i64>>>, dropped: Rc<Cell<usize>>) -> ScriptOptions {
    ScriptOptions::new().setup(move |host| {
        let ran_outer = ran.clone();
        let dropped_outer = dropped.clone();
        let ctx = host.ctx();
        let make = ctx.new_local_fn("makeTracked", move |ctx, args| {
            let tag = args.get(0).as_i64().unwrap_or(-1);
            let guard = DropCounter(dropped_outer.clone());
            let ran_inner = ran_outer.clone();
            let cb = ctx.new_local_fn("deferredCb", move |_, _| {
                let _keep = &guard;
                ran_inner.borrow_mut().push(tag);
                Ok(Val::UNDEFINED)
            });
            Ok(cb)
        });
        host.global("makeTracked", make);
        Ok(())
    })
}

fn overflow_log_count(script: &Script) -> usize {
    script
        .log()
        .iter()
        .filter(|l| l.level == LogLevel::Error && l.message.contains("deferred tasks in one batch"))
        .count()
}

/// Queuing more active `task.defer` callbacks than the per-batch limit preserves the remaining
/// rooted callbacks in FIFO order across subsequent ticks, immediately unpins cancelled entries,
/// and leaves zero leaked roots once drained.
#[test]
fn deferred_batch_limit_preserves_roots_and_drains_across_ticks() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let dropped = Rc::new(Cell::new(0));
    let src = r#"
module.exports = {
    start() {
        const c1 = task.defer(makeTracked(-1));
        task.cancel(c1);
        for (let i = 0; i < 6; i += 1) {
            task.defer(makeTracked(i));
        }
        const c2 = task.defer(makeTracked(-2));
        task.cancel(c2);
        for (let i = 6; i < 10; i += 1) {
            task.defer(makeTracked(i));
        }
        const c3 = task.defer(makeTracked(-3));
        task.cancel(c3);
    },
};
"#;
    let script = Script::with_options(
        "defer_batch_ticks",
        Sources::single(src),
        tracked_defer_options(ran.clone(), dropped.clone()),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    set_defer_batch_limit(&script, 4);

    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);

    // Batch 1 (inside `call`): runs 0..4, unpins all 3 cancelled entries, keeps 4..10 rooted.
    rt.state.call("start", []).expect("start");
    assert_eq!(ran.borrow().as_slice(), &[0, 1, 2, 3]);
    assert_eq!(
        defer_stats(&rt.state),
        (6, 6),
        "only the 6 remaining active callbacks should stay queued after sweeping cancelled entries"
    );
    rt.state.collect_garbage();
    assert_eq!(
        dropped.get(),
        7,
        "4 executed + 3 cancelled callbacks must be unpinned immediately; 6 active must stay alive"
    );
    assert_eq!(overflow_log_count(&rt.state), 1);

    // Batch 2 (next frame poll): runs 4..8, keeps 8..10 rooted and arms an immediate wake.
    rt.frame(0.016);
    assert_eq!(ran.borrow().as_slice(), &[0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(defer_stats(&rt.state), (2, 2));
    assert!(
        rt.wake_deadline().is_some(),
        "remaining deferred callbacks must arm a follow-up wake"
    );
    rt.state.collect_garbage();
    assert_eq!(
        dropped.get(),
        11,
        "8 executed + 3 cancelled callbacks must be unpinned; 2 active must stay alive"
    );
    assert_eq!(overflow_log_count(&rt.state), 2);

    // Batch 3 (final frame poll): runs 8..10, drains empty with no additional overflow diagnostic.
    rt.frame(0.016);
    assert_eq!(ran.borrow().as_slice(), &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(defer_stats(&rt.state), (0, 0));
    rt.state.collect_garbage();
    assert_eq!(
        dropped.get(),
        13,
        "all 10 executed + 3 cancelled callbacks must be reclaimed with zero leaked roots"
    );
    assert_eq!(overflow_log_count(&rt.state), 2);
}

/// Draining exactly `batch_limit` active callbacks (even alongside leading, interleaved, and
/// trailing cancelled entries) reports no overflow and unpins every root.
#[test]
fn deferred_batch_exact_boundary_reports_no_overflow_and_unpins_cancelled() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let dropped = Rc::new(Cell::new(0));
    let src = r#"
module.exports = {
    start() {
        const c0 = task.defer(makeTracked(-1));
        task.cancel(c0);
        task.defer(makeTracked(0));
        const c1 = task.defer(makeTracked(-2));
        task.cancel(c1);
        task.defer(makeTracked(1));
        task.defer(makeTracked(2));
        task.defer(makeTracked(3));
        const c2 = task.defer(makeTracked(-3));
        const c3 = task.defer(makeTracked(-4));
        task.cancel(c2);
        task.cancel(c3);
    },
};
"#;
    let script = Script::with_options(
        "defer_batch_exact",
        Sources::single(src),
        tracked_defer_options(ran.clone(), dropped.clone()),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    set_defer_batch_limit(&script, 4);

    script.call("start", []).expect("start");
    assert_eq!(ran.borrow().as_slice(), &[0, 1, 2, 3]);
    assert_eq!(defer_stats(&script), (0, 0));
    assert!(
        script.log().is_empty(),
        "exact boundary drain must not log an overflow error, got: {:?}",
        script.log()
    );
    script.collect_garbage();
    assert_eq!(
        dropped.get(),
        8,
        "all 4 active + 4 cancelled callbacks must be unpinned and reclaimed"
    );
}

/// Re-entrant `task.defer`, mid-batch `task.cancel`, and non-fatal JS throws preserve FIFO order
/// across batch boundaries without leaking any callback roots.
#[test]
fn deferred_batch_limit_requeues_reentrant_defers_and_survives_throwing_callback() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let dropped = Rc::new(Cell::new(0));
    let src = r#"
let h3 = null;
module.exports = {
    start() {
        const cb0 = makeTracked(0);
        task.defer(() => {
            cb0();
            task.defer(makeTracked(10));
        });
        const cb1 = makeTracked(1);
        task.defer(() => {
            cb1();
            throw new Error("non-fatal-defer");
        });
        const cb2 = makeTracked(2);
        task.defer(() => {
            cb2();
            task.cancel(h3);
        });
        h3 = task.defer(makeTracked(3));
        task.defer(makeTracked(4));
    },
};
"#;
    let script = Script::with_options(
        "defer_batch_reentrant",
        Sources::single(src),
        tracked_defer_options(ran.clone(), dropped.clone()),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    set_defer_batch_limit(&script, 3);

    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);

    rt.state.call("start", []).expect("start");
    assert_eq!(ran.borrow().as_slice(), &[0, 1, 2]);
    assert_eq!(defer_stats(&rt.state), (2, 2));
    rt.state.collect_garbage();
    assert_eq!(
        dropped.get(),
        4,
        "executed 0, 1, 2 and cancelled 3 must be reclaimed before the next tick"
    );
    assert!(
        rt.state
            .log()
            .iter()
            .any(|l| l.message.contains("non-fatal-defer")),
        "expected non-fatal throw in log: {:?}",
        rt.state.log()
    );
    assert_eq!(overflow_log_count(&rt.state), 1);

    rt.frame(0.016);
    assert_eq!(ran.borrow().as_slice(), &[0, 1, 2, 4, 10]);
    assert_eq!(defer_stats(&rt.state), (0, 0));
    rt.state.collect_garbage();
    assert_eq!(dropped.get(), 6, "all tracked callbacks must be reclaimed");
    assert_eq!(overflow_log_count(&rt.state), 1);
}

/// Queued deferred callbacks retained past the batch limit are unpinned on VM disposal/shutdown
/// (even before the underlying `Session` drops) and when a callback triggers a fatal VM error.
#[test]
fn deferred_callbacks_unpin_on_shutdown_and_fatal_error() {
    // Shutdown / disposal clears pending deferred callbacks and any defer queued by abort listeners.
    let ran_shutdown = Rc::new(RefCell::new(Vec::new()));
    let dropped_shutdown = Rc::new(Cell::new(0));
    let shutdown_src = r#"
task.signal.addEventListener("abort", () => {
    task.defer(makeTracked(99));
});
module.exports = {
    start() {
        for (let i = 0; i < 6; i += 1) {
            task.defer(makeTracked(i));
        }
    },
};
"#;
    let script = Script::with_options(
        "defer_batch_shutdown",
        Sources::single(shutdown_src),
        tracked_defer_options(ran_shutdown.clone(), dropped_shutdown.clone()),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    set_defer_batch_limit(&script, 2);
    script.call("start", []).expect("start");
    assert_eq!(ran_shutdown.borrow().as_slice(), &[0, 1]);
    assert_eq!(defer_stats(&script), (4, 4));

    let vm = script.inner.vm().expect("vm");
    let dispose_errs = vm.abort_dispose("shutdown");
    assert!(dispose_errs.is_empty(), "dispose errs: {dispose_errs:?}");
    assert_eq!(
        defer_stats(&script),
        (0, 0),
        "disposal must clear pending and abort-queued deferred callbacks"
    );
    vm.session.borrow_mut().collect_garbage();
    assert_eq!(
        dropped_shutdown.get(),
        7,
        "2 executed + 4 pending + 1 abort-queued callbacks must unpin before Session drop"
    );
    drop(vm);
    drop(script);

    // Fatal VM error on the batch-limit boundary drains and unpins all remaining entries without
    // emitting a spurious batch-overflow diagnostic.
    let ran_fatal = Rc::new(RefCell::new(Vec::new()));
    let dropped_fatal = Rc::new(Cell::new(0));
    let fatal_src = r#"
module.exports = {
    start() {
        task.defer(makeTracked(0));
        task.defer(makeTracked(1));
        task.defer(() => {
            const block = "x".repeat(32768);
            const big = new Array(4096).fill(0);
            const keep = [];
            for (let i = 0; i < 2048; i += 1) {
                keep.push(block + i, [...big]);
            }
        });
        task.defer(makeTracked(2));
        task.defer(makeTracked(3));
        const cancelled = task.defer(makeTracked(4));
        task.cancel(cancelled);
    },
};
"#;
    let fatal_opts = tracked_defer_options(ran_fatal.clone(), dropped_fatal.clone())
        .memory_limit(8 << 20)
        .time_limit(Duration::from_secs(5));
    let fatal_script =
        Script::with_options("defer_batch_fatal", Sources::single(fatal_src), fatal_opts);
    assert!(
        fatal_script.error().is_none(),
        "start: {:?}",
        fatal_script.error()
    );
    set_defer_batch_limit(&fatal_script, 3);
    fatal_script.call("start", []).expect("start");
    assert_eq!(
        fatal_script.with_session(|s| s.is_fatal()),
        Some(true),
        "OOM callback must mark the session fatal"
    );
    assert_eq!(ran_fatal.borrow().as_slice(), &[0, 1]);
    assert_eq!(
        defer_stats(&fatal_script),
        (0, 0),
        "fatal error must clear and unpin all remaining deferred entries"
    );
    assert_eq!(
        overflow_log_count(&fatal_script),
        0,
        "fatal error on the batch boundary must not log a spurious overflow"
    );
    fatal_script.collect_garbage();
    assert_eq!(
        dropped_fatal.get(),
        5,
        "2 executed + 2 remaining active + 1 cancelled callbacks must be reclaimed after fatal error"
    );
}

#[test]
fn lazy_clock_syncs_set_timeout_task_delay_and_next_deadline_after_idle_polls() {
    let src = r#"
let timeouts = 0, delays = 0;
module.exports = {
    scheduleTimeout() { setTimeout(() => { timeouts += 1; }, 250); },
    scheduleDelay() { task.delay(0.3, () => { delays += 1; }); },
    state() { return { timeouts, delays }; },
};
"#;
    let script = Script::new("lazy_clock", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let module = script.module().expect("module");
    let sched_timeout = script
        .with_ctx(|ctx| module.get_fn(ctx, "scheduleTimeout"))
        .flatten()
        .expect("scheduleTimeout");
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    let get = |s: &Script, k: &str| s.query("state", []).expect("state").get(k).as_i64();

    // 30 idle polls advance virtual clock to 3.0 s without entering the VM.
    let calls_before = rt.state.metrics().vm_calls;
    for _ in 0..30 {
        rt.frame(0.1);
    }
    assert_eq!(rt.state.metrics().vm_calls, calls_before);
    assert_eq!(rt.state.next_deadline(), None);

    // Scheduling setTimeout via with_ctx after idle polls syncs Sched to 3.0 s.
    rt.state
        .with_ctx(|ctx| {
            ctx.call_fn_val(sched_timeout.val(ctx), Val::UNDEFINED, &[])
                .expect("scheduleTimeout");
        })
        .expect("with_ctx");
    let due = rt.state.next_deadline().expect("timeout deadline");
    assert!((3.24..=3.28).contains(&due), "got {due}");
    rt.frame(0.15);
    assert_eq!(get(&rt.state, "timeouts"), Some(0));
    assert_eq!(rt.state.next_deadline(), Some(due));
    rt.frame(0.15);
    assert_eq!(get(&rt.state, "timeouts"), Some(1));
    assert_eq!(rt.state.next_deadline(), None);

    // Another 20 idle polls advance virtual clock to 5.3 s before scheduling task.delay via call().
    for _ in 0..20 {
        rt.frame(0.1);
    }
    rt.state.call("scheduleDelay", []).expect("scheduleDelay");
    let delay_due = rt.state.next_deadline().expect("delay deadline");
    assert!((5.59..=5.63).contains(&delay_due), "got {delay_due}");
    rt.frame(0.2);
    assert_eq!(get(&rt.state, "delays"), Some(0));
    rt.frame(0.15);
    assert_eq!(get(&rt.state, "delays"), Some(1));
    assert_eq!(rt.state.next_deadline(), None);
}
