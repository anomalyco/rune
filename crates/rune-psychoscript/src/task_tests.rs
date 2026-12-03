//! Scheduler timer ordering, cancellation, and stale timer heap compaction tests.

use rune::{Cx, Env, Runtime};

use crate::task::Sched;
use crate::{Data, Script, Sources};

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
