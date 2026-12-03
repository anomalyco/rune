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
