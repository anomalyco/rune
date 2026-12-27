//! Frame-clock synchronization tests for both default `Script::poll` behavior (no pre-poll wall
//! leak across idle/frozen polls while still preserving wall elapsed time between polls for
//! real-clock hosts) and opt-in authoritative host clock mode via `Script::set_frame_clock`.

use std::time::Duration;

use rune::{Cx, Env, Runtime};

use crate::{Script, ScriptOptions, Sources};

fn signal_timer_script(name: &str) -> Script {
    let src = r#"
let existingFired = 0;
let signalTimeoutFired = 0;

trigger.Connect(() => {
    setTimeout(() => { signalTimeoutFired += 1; }, 100);
});

module.exports = {
    armExisting() {
        setTimeout(() => { existingFired += 1; }, 1000);
    },
    state() {
        return { existingFired, signalTimeoutFired };
    },
};
"#;
    let opts = ScriptOptions::new().setup(|host| {
        let sig = host.signal("trigger")?;
        host.global("trigger", sig);
        Ok(())
    });
    let script = Script::with_options(name, Sources::single(src), opts);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    script
}

/// Without `set_frame_clock`, an idle `Script::poll` with a frozen frame clock resets the wall
/// anchor to that poll instead of pulling wall time elapsed *before* the poll (regression from
/// #5844), while still avoiding VM entry on idle polls.
#[test]
fn default_frozen_poll_resets_wall_anchor_and_does_not_leak_pause_into_timers() {
    let script = signal_timer_script("default_frozen_poll");
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(10.0);

    // Arm a pending 1.0 s timer (due at ~11.0 s) so polls at 10.0 s take the idle early return.
    rt.state.call("armExisting", []).expect("armExisting");
    let existing_due = rt.state.next_deadline().expect("existing deadline");
    assert!(
        (11.0..11.05).contains(&existing_due),
        "expected existing deadline near 11.0, got {existing_due}"
    );

    // Pause with the host frame clock frozen at 10.0 s, then poll at 10.0 s (idle).
    std::thread::sleep(Duration::from_millis(80));
    let calls_before_idle = rt.state.metrics().vm_calls;
    rt.frame(0.0);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_before_idle,
        "idle poll must not enter the VM"
    );

    // Firing a signal right after the frozen poll must schedule from ~10.0 s (due ~10.1 s),
    // NOT 10.0 + 0.08 + 0.1 = 10.18 s.
    assert!(rt.state.fire("trigger", []));
    let due = rt.state.next_deadline().expect("signal timer deadline");
    assert!(
        (10.1..10.17).contains(&due),
        "frozen idle poll must not leak pre-poll 80 ms pause into new timer (got {due})"
    );

    rt.frame(0.09);
    let st = rt.state.query("state", []).expect("state 10.09");
    assert_eq!(st.get("signalTimeoutFired").as_i64(), Some(0));
    assert_eq!(st.get("existingFired").as_i64(), Some(0));

    // At 10.17 s (still before 10.18 s where the leaked pause would fire), the 100 ms signal timer
    // must have fired while the 1.0 s existing timer has not.
    rt.frame(0.08);
    let st = rt.state.query("state", []).expect("state 10.17");
    assert_eq!(st.get("signalTimeoutFired").as_i64(), Some(1));
    assert_eq!(st.get("existingFired").as_i64(), Some(0));

    // Repeated frozen idle polls across another 80 ms pause also do not accumulate pause drift.
    let calls_before_loop = rt.state.metrics().vm_calls;
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(20));
        rt.frame(0.0);
    }
    assert_eq!(rt.state.metrics().vm_calls, calls_before_loop);
    assert!(rt.state.fire("trigger", []));
    let due2 = rt.state.next_deadline().expect("second signal deadline");
    assert!(
        (10.27..10.34).contains(&due2),
        "repeated frozen idle polls must not leak wall pause (got {due2})"
    );

    rt.frame(0.90);
    let st = rt.state.query("state", []).expect("state 11.07");
    assert_eq!(st.get("signalTimeoutFired").as_i64(), Some(2));
    assert_eq!(st.get("existingFired").as_i64(), Some(1));
}

/// Without `set_frame_clock`, wall time elapsed *between* the last `Script::poll` and a later
/// signal/entry is still preserved so real-clock windows that stop polling while idle schedule
/// timers from the current real time rather than firing early.
#[test]
fn default_real_clock_still_advances_between_polls() {
    let script = signal_timer_script("default_real_clock");
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(10.0);

    // Arm a pending timer, run an idle poll at 10.0 s, then let 80 ms of wall time pass with no
    // further poll (as an idle live window does).
    rt.state.call("armExisting", []).expect("armExisting");
    let calls_before_idle = rt.state.metrics().vm_calls;
    rt.frame(0.0);
    assert_eq!(rt.state.metrics().vm_calls, calls_before_idle);
    std::thread::sleep(Duration::from_millis(80));

    assert!(rt.state.fire("trigger", []));
    let due = rt.state.next_deadline().expect("signal timer deadline");
    assert!(
        due >= 10.17,
        "real-clock default must preserve wall time elapsed since the last poll (expected >= 10.17, got {due})"
    );

    // At 10.11 s (only 110 ms past the stale poll, ~30 ms past the signal), it must not fire early.
    rt.frame(0.11);
    let st = rt.state.query("state", []).expect("state 10.11");
    assert_eq!(st.get("signalTimeoutFired").as_i64(), Some(0));

    rt.frame((due - rt.clock + 0.02).max(0.02));
    let st = rt.state.query("state", []).expect("state after due");
    assert_eq!(st.get("signalTimeoutFired").as_i64(), Some(1));
}

#[test]
fn authoritative_frame_clock_ignores_wall_elapsed_for_idle_polls_and_timers() {
    let src = r#"
const ui = require("@rune/ui");
let existingFired = 0;
let signalTimeoutFired = 0;
let signalWaitElapsed = -1;
let pressTimeoutFired = 0;

trigger.Connect(() => {
    setTimeout(() => { signalTimeoutFired += 1; }, 100);
    task.spawn(async () => {
        signalWaitElapsed = await task.wait(0.12);
    });
});

module.exports = {
    armExisting() {
        setTimeout(() => { existingFired += 1; }, 1000);
    },
    render() {
        return ui.col({}, [
            ui.row({
                key: "btn",
                w: 100,
                h: 40,
                onPress() {
                    setTimeout(() => { pressTimeoutFired += 1; }, 200);
                },
            }, [ui.text("Go")]),
        ]);
    },
    state() {
        return { existingFired, signalTimeoutFired, signalWaitElapsed, pressTimeoutFired };
    },
};
"#;
    let opts = ScriptOptions::new().setup(|host| {
        let sig = host.signal("trigger")?;
        host.global("trigger", sig);
        Ok(())
    });
    let script = Script::with_options("auth_clock", Sources::single(src), opts);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // set_frame_clock enables authoritative mode without entering JS.
    let calls_before_set = script.metrics().vm_calls;
    script.set_frame_clock(10.0);
    assert_eq!(
        script.metrics().vm_calls,
        calls_before_set,
        "set_frame_clock must not run JS callbacks"
    );

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(10.0);

    // Arm an existing 1.0 s timer (due at 11.0 s) so polls at 10.0 s stay idle/no-due.
    rt.state.call("armExisting", []).expect("armExisting");
    assert_eq!(rt.state.next_deadline(), Some(11.0));

    // Pause the virtual clock across real wall time, including an idle poll at frozen 10.0 s
    // followed by another unpolled pause before firing a signal.
    std::thread::sleep(Duration::from_millis(80));
    let calls_before_idle = rt.state.metrics().vm_calls;
    rt.frame(0.0);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_before_idle,
        "idle poll in authoritative mode must still avoid entering the VM"
    );
    std::thread::sleep(Duration::from_millis(80));

    // Non-finite frame clock inputs are ignored and must not poison the authoritative clock.
    rt.state.set_frame_clock(f64::NAN);
    rt.state.set_frame_clock(f64::INFINITY);
    rt.state.set_frame_clock(f64::NEG_INFINITY);

    // A signal firing while paused schedules timers from exact virtual clock 10.0 s, not 10.16 s.
    assert!(rt.state.fire("trigger", []));
    let due = rt.state.next_deadline().expect("signal timer deadline");
    assert!(
        (due - 10.1).abs() < 1e-9,
        "expected exact deadline 10.1 without wall drift, got {due}"
    );

    rt.frame(0.09);
    let st = rt.state.query("state", []).expect("state 10.09");
    assert_eq!(st.get("signalTimeoutFired").as_i64(), Some(0));
    assert_eq!(st.get("existingFired").as_i64(), Some(0));

    rt.frame(0.01);
    let st = rt.state.query("state", []).expect("state 10.10");
    assert_eq!(st.get("signalTimeoutFired").as_i64(), Some(1));
    assert_eq!(st.get("signalWaitElapsed").as_f64(), Some(-1.0));

    rt.frame(0.02);
    let st = rt.state.query("state", []).expect("state 10.12");
    let waited = st.get("signalWaitElapsed").as_f64().expect("waited");
    assert!(
        (waited - 0.12).abs() < 1e-9,
        "expected exact 0.12 s wait, got {waited}"
    );
    assert_eq!(st.get("existingFired").as_i64(), Some(0));

    // Existing timer still fires at 11.0 s.
    rt.frame(0.88);
    let st = rt.state.query("state", []).expect("state 11.0");
    assert_eq!(st.get("existingFired").as_i64(), Some(1));
    assert_eq!(rt.state.next_deadline(), None);

    // Idle polls advance virtual clock to 12.0 s, then real wall time passes before a UI press.
    let calls_before_adv = rt.state.metrics().vm_calls;
    for _ in 0..10 {
        rt.frame(0.1);
    }
    assert_eq!(rt.state.metrics().vm_calls, calls_before_adv);
    std::thread::sleep(Duration::from_millis(80));

    let (x, y) = rt.find("btn").expect("button laid out");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    let press_due = rt.state.next_deadline().expect("press timer deadline");
    assert!(
        (press_due - 12.2).abs() < 1e-9,
        "expected exact press timer deadline 12.2 without wall drift, got {press_due}"
    );
    rt.frame(0.19);
    assert_eq!(
        rt.state
            .query("state", [])
            .expect("state 12.19")
            .get("pressTimeoutFired")
            .as_i64(),
        Some(0)
    );
    rt.frame(0.01);
    assert_eq!(
        rt.state
            .query("state", [])
            .expect("state 12.20")
            .get("pressTimeoutFired")
            .as_i64(),
        Some(1)
    );
}

#[test]
fn authoritative_frame_clock_survives_reload_and_new_vm() {
    let src = r#"
let topFired = 0;
let hotFired = 0;
let callFired = 0;
setTimeout(() => { topFired += 1; }, 200);
module.exports = {
    saveHotState() { return { ok: true }; },
    loadHotState() { setTimeout(() => { hotFired += 1; }, 250); },
    schedule() { setTimeout(() => { callFired += 1; }, 150); },
    state() { return { topFired, hotFired, callFired }; },
};
"#;
    let script = Script::new("auth_reload", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Prewarm a spare VM before enabling authoritative mode so swap tests spare inheritance too.
    script.prewarm();
    script.set_frame_clock(10.0);

    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(10.0);
    // Idle polls advance virtual clock to 12.5 s, then wall time passes before hot reload.
    rt.frame(2.5);
    std::thread::sleep(Duration::from_millis(80));

    rt.state.reload(Sources::single(src)).expect("reload");
    let due_after_reload = rt.state.next_deadline().expect("top-level timer deadline");
    assert!(
        (due_after_reload - 12.7).abs() < 1e-9,
        "reloaded VM must inherit authoritative clock 12.5 (expected 12.7, got {due_after_reload})"
    );

    // Wall time elapsed after reload must still not leak into newly scheduled timers.
    std::thread::sleep(Duration::from_millis(80));
    rt.state.call("schedule", []).expect("schedule");
    let due_call = rt.state.next_deadline().expect("call timer deadline");
    assert!(
        (due_call - 12.65).abs() < 1e-9,
        "post-reload call must stay on authoritative clock 12.5 (expected 12.65, got {due_call})"
    );

    rt.frame(0.14);
    let st = rt.state.query("state", []).expect("state 12.64");
    assert_eq!(st.get("callFired").as_i64(), Some(0));
    assert_eq!(st.get("topFired").as_i64(), Some(0));
    assert_eq!(st.get("hotFired").as_i64(), Some(0));

    rt.frame(0.01);
    let st = rt.state.query("state", []).expect("state 12.65");
    assert_eq!(st.get("callFired").as_i64(), Some(1));
    assert_eq!(st.get("topFired").as_i64(), Some(0));

    rt.frame(0.05);
    let st = rt.state.query("state", []).expect("state 12.70");
    assert_eq!(st.get("topFired").as_i64(), Some(1));
    assert_eq!(st.get("hotFired").as_i64(), Some(0));

    rt.frame(0.05);
    let st = rt.state.query("state", []).expect("state 12.75");
    assert_eq!(st.get("hotFired").as_i64(), Some(1));

    // A script that failed initial boot still records set_frame_clock for its first live VM.
    let failed = Script::new("auth_recover", Sources::single("syntax error {{{"));
    assert!(failed.error().is_some());
    failed.set_frame_clock(20.0);
    std::thread::sleep(Duration::from_millis(80));
    failed.reload(Sources::single(src)).expect("recover reload");
    let recovered_due = failed.next_deadline().expect("recovered timer deadline");
    assert!(
        (recovered_due - 20.2).abs() < 1e-9,
        "first live VM after failed boot must inherit authoritative clock 20.0 (got {recovered_due})"
    );
}

#[test]
fn authoritative_zero_delay_timers_fire_once_per_poll() {
    let src = r#"
let iv = 0;
let to = 0;
let dl = 0;
let later = 0;

function tickTimeout() {
    to += 1;
    setTimeout(tickTimeout, 0);
}

function tickDelay() {
    dl += 1;
    task.delay(0, tickDelay);
}

module.exports = {
    start() {
        setInterval(() => { iv += 1; }, 0);
        setTimeout(tickTimeout, 0);
        task.delay(0, tickDelay);
        task.delay(0.25, () => { later += 1; });
    },
    state() {
        return { iv, to, dl, later };
    },
};
"#;
    for budget in [crate::PollBudget::DEFAULT, crate::PollBudget::unlimited()] {
        let opts = ScriptOptions::new().poll_budget(budget);
        let script = Script::with_options("auth_zero_delay", Sources::single(src), opts);
        assert!(script.error().is_none(), "start: {:?}", script.error());
        script.set_frame_clock(10.0);

        let mut rt = Runtime::new(
            script,
            |_: &Script, _: &mut Cx<Script>| rune::el(),
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.poll = Some(|s, now, tx| s.poll(now, tx));
        rt.frame(10.0);
        rt.state.call("start", []).expect("start");

        rt.frame(0.0);
        let st = rt.state.query("state", []).expect("state poll 1");
        assert_eq!(st.get("iv").as_i64(), Some(1), "budget {budget:?}");
        assert_eq!(st.get("to").as_i64(), Some(1), "budget {budget:?}");
        assert_eq!(st.get("dl").as_i64(), Some(1), "budget {budget:?}");
        assert_eq!(st.get("later").as_i64(), Some(0), "budget {budget:?}");

        rt.frame(0.0);
        let st = rt.state.query("state", []).expect("state poll 2");
        assert_eq!(st.get("iv").as_i64(), Some(2), "budget {budget:?}");
        assert_eq!(st.get("to").as_i64(), Some(2), "budget {budget:?}");
        assert_eq!(st.get("dl").as_i64(), Some(2), "budget {budget:?}");
        assert_eq!(st.get("later").as_i64(), Some(0), "budget {budget:?}");

        // Poll directly at 10.25 instead of `rt.frame(0.25)`: headless `Runtime::frame` sub-steps
        // a coarse delta every `TIMER_FRAME` (~16.7 ms) when a 0-delay wake is already due.
        rt.update(|s, tx| {
            assert!(s.poll(10.25, tx), "budget {budget:?}");
        });
        let st = rt.state.query("state", []).expect("state poll 3");
        assert_eq!(st.get("iv").as_i64(), Some(3), "budget {budget:?}");
        assert_eq!(st.get("to").as_i64(), Some(3), "budget {budget:?}");
        assert_eq!(st.get("dl").as_i64(), Some(3), "budget {budget:?}");
        assert_eq!(st.get("later").as_i64(), Some(1), "budget {budget:?}");

        let next = rt.state.next_deadline().expect("deferred 0-delay deadline");
        assert!((next - 10.25).abs() < 1e-9, "expected 10.25, got {next}");
    }
}

#[test]
fn reentrant_set_frame_clock_syncs_across_turn_and_reload() {
    use std::cell::RefCell;
    use std::rc::{Rc, Weak};

    let slot: Rc<RefCell<Option<Weak<Script>>>> = Rc::new(RefCell::new(None));
    let slot_setup = slot.clone();
    let opts = ScriptOptions::new().setup(move |host| {
        let slot_cb = slot_setup.clone();
        let set_clock = host.ctx().new_local_fn("setClock", move |ctx, args| {
            if let Ok(t) = ctx.format_val(args.get(0)).parse::<f64>()
                && let Some(script) = slot_cb.borrow().as_ref().and_then(Weak::upgrade)
            {
                script.set_frame_clock(t);
            }
            Ok(crate::Val::UNDEFINED)
        });
        host.global("setClock", set_clock);
        Ok(())
    });

    let initial = r#"
let timer = null;
module.exports = {
    bump() { setClock(30); },
    arm() {
        if (timer !== null) clearTimeout(timer);
        timer = setTimeout(() => {}, 200);
    },
    saveHotState() {
        setClock(50);
        return { ok: true };
    },
};
"#;
    let script = Rc::new(Script::with_options("auth_reentrant", Sources::single(initial), opts));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    *slot.borrow_mut() = Some(Rc::downgrade(&script));

    // Reentrant set_frame_clock during an active JS turn is flushed in Inner::settle.
    script.call("bump", []).expect("bump");
    assert!(matches!(script.inner.clock_sync.get(), crate::lifecycle::ClockSync::HostClean));
    script.call("arm", []).expect("arm 30");
    let due = script.next_deadline().expect("due after bump");
    assert!((due - 30.2).abs() < 1e-9, "expected 30.2, got {due}");

    // Failed reload after saveHotState calls set_frame_clock keeps the old VM synced to 50.0.
    let err = script.reload(Sources::single("throw new Error('boom');"));
    assert!(err.is_err(), "expected reload failure");
    script.call("arm", []).expect("arm 50");
    let due = script.next_deadline().expect("due after failed reload");
    assert!((due - 50.2).abs() < 1e-9, "expected 50.2, got {due}");

    // Successful reload whose entry calls set_frame_clock syncs the newly committed VM to 75.0.
    let reloaded = r#"
setClock(75);
module.exports = {
    arm() { setTimeout(() => {}, 200); },
};
"#;
    script.reload(Sources::single(reloaded)).expect("reload 75");
    script.call("arm", []).expect("arm 75");
    let due = script.next_deadline().expect("due after reload");
    assert!((due - 75.2).abs() < 1e-9, "expected 75.2, got {due}");
}
