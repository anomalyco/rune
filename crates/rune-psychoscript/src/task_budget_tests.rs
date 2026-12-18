//! Shared per-poll work budget tests covering completions, due timers, deferred tasks,
//! cancellation, rooting across polls, and forward progress.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune::{Cx, Env, Runtime};

use crate::task::{PollTracker, Sched};
use crate::{Completer, PollBudget, Script, ScriptOptions, Sources, Val};

#[test]
fn poll_budget_defaults_and_tracker_forward_progress() {
    assert_eq!(PollBudget::DEFAULT, PollBudget::callbacks(256));
    assert_eq!(PollBudget::default(), PollBudget::DEFAULT);
    assert_eq!(PollBudget::unlimited().max_callbacks, None);
    assert_eq!(PollBudget::unlimited().max_duration, None);

    let mut zero = PollTracker::new(PollBudget::callbacks(0));
    assert!(zero.can_run(), "at least one callback must run per poll");
    zero.record();
    assert!(!zero.can_run());

    let mut three = PollTracker::new(PollBudget::callbacks(3));
    for _ in 0..3 {
        assert!(three.can_run());
        three.record();
    }
    assert!(!three.can_run());

    let mut zero_dur = PollTracker::new(PollBudget::unlimited().with_duration(Duration::ZERO));
    assert!(zero_dur.can_run());
    zero_dur.record();
    assert!(!zero_dur.can_run());
}

fn recorder_options(
    budget: PollBudget,
    ran: Rc<RefCell<Vec<String>>>,
    completers: Rc<RefCell<Vec<Completer>>>,
) -> ScriptOptions {
    ScriptOptions::new().poll_budget(budget).setup(move |host| {
        let ran_cb = ran.clone();
        let comp_cb = completers.clone();
        let ctx = host.ctx();
        let rec = ctx.new_local_fn("rec", move |ctx, args| {
            ran_cb.borrow_mut().push(ctx.format_val(args.get(0)));
            Ok(Val::UNDEFINED)
        });
        let pend = ctx.async_fn("pend", move |_ctx, _args, completer| {
            comp_cb.borrow_mut().push(completer);
            Ok(())
        });
        host.global("rec", rec);
        host.global("pend", pend);
        Ok(())
    })
}

fn sched_counts(script: &Script) -> (usize, usize, usize, usize) {
    script
        .with_session(|s| {
            s.with_user_data::<Sched, _>(|sched| {
                (
                    sched.ready_completions_len(),
                    sched.jobs_len(),
                    sched.parked_len(),
                    sched.defers_len(),
                )
            })
            .expect("sched")
        })
        .expect("running vm")
}

#[test]
fn shared_poll_budget_spans_completions_timers_and_defers_in_order() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let completers = Rc::new(RefCell::new(Vec::new()));
    let src = r#"
module.exports = {
    start() {
        for (let i = 0; i < 4; i += 1) {
            pend().then((v) => rec("c" + v));
        }
        task.delay(0.05, () => rec("t0"));
        task.delay(0.05, () => rec("t1"));
        task.delay(0.05, () => {
            rec("t2");
            task.defer(() => rec("d0"));
            task.defer(() => rec("d1"));
            task.defer(() => rec("d2"));
        });
    },
};
"#;
    let script = Script::with_options(
        "poll_budget_order",
        Sources::single(src),
        recorder_options(PollBudget::callbacks(3), ran.clone(), completers.clone()),
    );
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
    for (i, c) in completers.borrow_mut().drain(..).enumerate() {
        c.complete(i as i64);
    }

    // Poll 1 (start=0): c0, c1, c2; budget exhausted -> cursor rotates to timers (1).
    rt.frame(0.2);
    assert_eq!(*ran.borrow(), vec!["c0", "c1", "c2"]);
    assert_eq!(sched_counts(&rt.state), (1, 1, 3, 0));
    assert!(rt.wake_deadline().is_some());
    rt.state.collect_garbage();

    // Poll 2 (start=1): t0, t1, t2 (enqueues d0..d2); budget exhausted -> cursor rotates to defers (2).
    rt.frame(0.016);
    assert_eq!(*ran.borrow(), vec!["c0", "c1", "c2", "t0", "t1", "t2"]);
    assert_eq!(sched_counts(&rt.state), (1, 1, 0, 3));
    assert!(rt.wake_deadline().is_some());
    rt.state.collect_garbage();

    // Poll 3 (start=2): d0, d1, d2 (no overflow error logged); c3 remains -> cursor rotates to 0.
    rt.frame(0.016);
    assert_eq!(
        *ran.borrow(),
        vec!["c0", "c1", "c2", "t0", "t1", "t2", "d0", "d1", "d2"]
    );
    assert_eq!(sched_counts(&rt.state), (1, 1, 0, 0));
    assert!(rt.wake_deadline().is_some());
    assert!(
        rt.state.log().is_empty(),
        "budget pause must not log defer overflow: {:?}",
        rt.state.log()
    );
    rt.state.collect_garbage();

    // Poll 4 (start=0): c3 completes everything cleanly and resets cursor to 0.
    rt.frame(0.016);
    assert_eq!(
        *ran.borrow(),
        vec!["c0", "c1", "c2", "t0", "t1", "t2", "d0", "d1", "d2", "c3"]
    );
    assert_eq!(sched_counts(&rt.state), (0, 0, 0, 0));
    assert!(rt.wake_deadline().is_none());
    assert!(rt.state.log().is_empty());
}
#[test]
fn shared_poll_budget_respects_cancellation_without_charging_and_makes_progress() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let completers = Rc::new(RefCell::new(Vec::new()));
    let src = r#"
let h1 = 0;
let h4 = 0;
module.exports = {
    start() {
        task.delay(0.05, () => {
            rec("t0");
            task.cancel(h1);
        });
        h1 = task.delay(0.05, () => rec("t1"));
        task.delay(0.05, () => rec("t2"));
        task.delay(0.05, () => rec("t3"));
        h4 = task.delay(0.05, () => rec("t4"));
        task.delay(0.05, () => rec("t5"));
    },
    cancelH4() {
        task.cancel(h4);
    },
};
"#;
    let script = Script::with_options(
        "poll_budget_cancel",
        Sources::single(src),
        recorder_options(PollBudget::callbacks(2), ran.clone(), completers.clone()),
    );
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("start", []).expect("start");

    // Poll 1: t0 cancels t1; cancelled t1 is skipped without charging, so t2 also runs.
    rt.frame(0.2);
    assert_eq!(*ran.borrow(), vec!["t0", "t2"]);

    // Cancel t4 between polls; poll 2 runs t3, skips t4, and runs t5.
    rt.state.call("cancelH4", []).expect("cancelH4");
    rt.frame(0.016);
    assert_eq!(*ran.borrow(), vec!["t0", "t2", "t3", "t5"]);
    assert_eq!(sched_counts(&rt.state), (0, 0, 0, 0));

    // Zero-duration budget still executes one callback per poll (no livelock).
    let ran_z = Rc::new(RefCell::new(Vec::new()));
    let src_z = r#"
module.exports = {
    start() {
        task.delay(0.05, () => rec("a"));
        task.delay(0.05, () => rec("b"));
    },
};
"#;
    let script_z = Script::with_options(
        "poll_budget_zero_dur",
        Sources::single(src_z),
        recorder_options(
            PollBudget::unlimited().with_duration(Duration::ZERO),
            ran_z.clone(),
            Rc::new(RefCell::new(Vec::new())),
        ),
    );
    let mut rt_z = Runtime::new(
        script_z,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_z.poll = Some(|s, now, tx| s.poll(now, tx));
    rt_z.frame(0.0);
    rt_z.state.call("start", []).expect("start");
    rt_z.frame(0.2);
    assert_eq!(*ran_z.borrow(), vec!["a"]);
    rt_z.frame(0.016);
    assert_eq!(*ran_z.borrow(), vec!["a", "b"]);
}

#[test]
fn sustained_completions_cannot_starve_due_timers_or_defers() {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let completers = Rc::new(RefCell::new(Vec::new()));
    let src = r#"
module.exports = {
    arm() {
        for (let i = 0; i < 24; i += 1) {
            pend().then((v) => rec("c" + v));
        }
        task.delay(0.05, () => {
            rec("t0");
            task.defer(() => rec("d0"));
        });
        task.delay(0.05, () => rec("t1"));
    },
};
"#;
    let script = Script::with_options(
        "poll_budget_fair",
        Sources::single(src),
        recorder_options(PollBudget::callbacks(2), ran.clone(), completers.clone()),
    );
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("arm", []).expect("arm");
    let mut seq = 0i64;
    let mut flush = |n: usize| {
        let mut q = completers.borrow_mut();
        let take = n.min(q.len());
        for c in q.drain(..take) {
            c.complete(seq);
            seq += 1;
        }
    };

    // Poll 1: 2 completions; keep completing 4 more before every poll (without calling `Script::call`,
    // which would trigger an entry-boundary `drain_defers`).
    flush(6);
    rt.frame(0.2);
    assert_eq!(*ran.borrow(), vec!["c0", "c1"]);

    // Poll 2: cursor rotated to timers -> both due timers run despite the backlog of completions.
    flush(4);
    rt.frame(0.016);
    assert_eq!(*ran.borrow(), vec!["c0", "c1", "t0", "t1"]);
    assert_eq!(sched_counts(&rt.state).3, 1);

    // Poll 3: cursor rotated to defers -> d0 runs immediately, plus c2 with the remaining slot.
    flush(4);
    rt.frame(0.016);
    assert_eq!(*ran.borrow(), vec!["c0", "c1", "t0", "t1", "d0", "c2"]);
}
