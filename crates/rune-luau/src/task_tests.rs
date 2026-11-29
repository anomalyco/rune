//! Scheduler timer ordering, cancellation, and stale timer heap compaction tests.

use rune::{Cx, Env, Runtime};

use crate::task::Sched;
use crate::{Data, Script, Sources};

fn heap_stats(script: &Script) -> (usize, usize) {
    script
        .with_lua(|lua| {
            let s = lua.app_data_ref::<Sched>().expect("sched");
            (s.timer_heap_len(), s.parked_len())
        })
        .expect("running vm")
}

/// Existing behaviour that must not change: live timers with distinct and tied deadlines fire
/// in exact `(at, seq)` order, and `task.spawn` on a delayed thread cancels its old timer.
#[test]
fn timer_order_tie_breaking_and_spawn_cancels_delay() {
    let src = r#"
local order = {}
local spawnedRuns = 0
return {
    start = function()
        task.delay(0.2, function() table.insert(order, "b1") end)
        task.delay(0.1, function() table.insert(order, "a1") end)
        task.delay(0.1, function() table.insert(order, "a2") end)
        task.delay(0.2, function() table.insert(order, "b2") end)
        local early = coroutine.create(function()
            spawnedRuns += 1
        end)
        task.delay(0.15, early)
        task.spawn(early)
    end,
    state = function()
        return { order = order, spawnedRuns = spawnedRuns }
    end,
}
"#;
    let script = Script::new("task_order", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(script, |_: &Script, _: &mut Cx<Script>| rune::el(), (100.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("start", []).expect("start");
    rt.frame(0.12);
    rt.frame(0.12);
    let st = rt.state.query("state", []).expect("state");
    assert_eq!(st.get("spawnedRuns").as_i64(), Some(1), "spawned delayed thread must run once");
    assert_eq!(
        st.get("order"),
        &Data::List(vec!["a1".into(), "a2".into(), "b1".into(), "b2".into()]),
        "same-deadline timers must preserve FIFO insertion order"
    );
    assert!(rt.state.log().is_empty(), "unexpected logs: {:?}", rt.state.log());
}

/// Repeatedly re-parking one thread with `task.delay` compacts stale entries so the timer heap
/// stays O(live), while the final deadline and unrelated live timers still fire in order.
#[test]
fn reparking_one_thread_5000_times_keeps_timer_heap_bounded() {
    let src = r#"
local fires = 0
local others = {}
return {
    churn = function()
        for k = 1, 10 do
            task.delay(0.15 + k * 0.01, function()
                table.insert(others, k)
            end)
        end
        local th = coroutine.create(function()
            fires += 1
        end)
        for i = 1, 5000 do
            task.delay(100 + i, th)
        end
        -- Replace with a short final deadline so we prove it fires once at the right time.
        task.delay(0.3, th)
    end,
    state = function()
        return { fires = fires, others = others }
    end,
}
"#;
    let script = Script::new("task_repark_compact", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(script, |_: &Script, _: &mut Cx<Script>| rune::el(), (100.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("churn", []).expect("churn");

    let (heap_len, live) = heap_stats(&rt.state);
    assert_eq!(live, 11, "10 live siblings + 1 re-parked thread");
    assert!(
        heap_len <= live * 2 + 64,
        "stale timer heap must stay bounded at <= live * 2 + 64 (got heap_len={heap_len}, live={live})"
    );

    // None of the replaced deadlines fire before 0.3 s; the 10 siblings fire between 0.16..0.25 s.
    rt.frame(0.28);
    let mid = rt.state.query("state", []).expect("mid");
    assert_eq!(mid.get("fires").as_i64(), Some(0), "re-parked thread must not fire before 0.3 s");
    assert_eq!(
        mid.get("others"),
        &Data::List((1..=10).map(|k| Data::Integer(k)).collect()),
        "unrelated live timers must survive compaction in order"
    );

    rt.frame(0.05);
    let done = rt.state.query("state", []).expect("done");
    assert_eq!(done.get("fires").as_i64(), Some(1), "final deadline must fire exactly once");
    let (heap_after, live_after) = heap_stats(&rt.state);
    assert_eq!(live_after, 0);
    assert_eq!(heap_after, 0);
    assert!(rt.state.log().is_empty(), "unexpected logs: {:?}", rt.state.log());
}

/// Repeatedly scheduling and cancelling far-future timers behind an earlier live timer
/// compacts stale entries out of the heap even though they never reach the top.
#[test]
fn cancelling_5000_far_future_timers_keeps_timer_heap_bounded() {
    let src = r#"
local cancelledFires = 0
local liveFires = 0
return {
    churn = function()
        -- An earlier live timer sits at the top of the heap so next_deadline() cannot drain
        -- the cancelled far-future entries underneath it.
        task.delay(0.2, function()
            liveFires += 1
        end)
        for i = 1, 5000 do
            local th = task.delay(1000 + i, function()
                cancelledFires += 1
            end)
            task.cancel(th)
        end
    end,
    state = function()
        return { cancelled = cancelledFires, live = liveFires }
    end,
}
"#;
    let script = Script::new("task_cancel_compact", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(script, |_: &Script, _: &mut Cx<Script>| rune::el(), (100.0, 100.0), Env::new(true, 1.0));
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
    assert_eq!(st.get("live").as_i64(), Some(1), "blocking live timer must still fire once");
    assert_eq!(st.get("cancelled").as_i64(), Some(0), "cancelled timers must never fire");
    let (heap_after, live_after) = heap_stats(&rt.state);
    assert_eq!(live_after, 0);
    assert_eq!(heap_after, 0);
    assert!(rt.state.log().is_empty(), "unexpected logs: {:?}", rt.state.log());
}
