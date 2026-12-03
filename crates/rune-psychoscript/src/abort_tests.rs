use std::cell::RefCell;
use std::rc::Rc;

use rune::{Env, Runtime};

use crate::{Data, Script, ScriptOptions, Sources};

#[test]
fn abort_controller_and_signal_lifecycle() {
    let src = r#"
const ctrl = new AbortController();
const sig = ctrl.signal;
const events = [];

const onceFn = (ev) => { events.push("once:" + ev.type + ":" + sig.aborted); };
const removedFn = () => { events.push("removed"); };
sig.addEventListener("abort", onceFn, { once: true });
sig.addEventListener("abort", removedFn);
sig.removeEventListener("abort", removedFn);
sig.onabort = () => { events.push("onabort"); };

const beforeAborted = sig.aborted;
const beforeReason = sig.reason === undefined;
sig.throwIfAborted(); // should not throw

ctrl.abort("stop-now");
ctrl.abort("ignored-second"); // idempotent

let threw = "";
try {
  sig.throwIfAborted();
} catch (e) {
  threw = String(e);
}

const pre = AbortSignal.abort("already");
let illegalCtor = false;
try {
  new AbortSignal();
} catch (e) {
  illegalCtor = e instanceof TypeError;
}

module.exports = {
  probe() {
    return [
      ctrl instanceof AbortController,
      sig instanceof AbortSignal,
      beforeAborted,
      beforeReason,
      sig.aborted,
      sig.reason,
      threw,
      events.join(","),
      pre.aborted,
      pre.reason,
      illegalCtor,
    ].join("|");
  },
};
"#;
    let script = Script::new("abort-basic", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("probe", []).expect("probe"),
        Data::from(
            "true|true|false|true|true|stop-now|stop-now|onabort,once:abort:true|true|already|true"
        )
    );
}

#[test]
fn abort_signal_timeout_fires_on_frame_clock() {
    let src = r#"
const sig = AbortSignal.timeout(50);
let fired = "";
sig.addEventListener("abort", () => {
  fired = sig.reason ? sig.reason.name : "none";
});
module.exports = {
  state() { return `${sig.aborted}|${fired}`; },
};
"#;
    let script = Script::new("abort-timeout", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_s, _cx| rune::el(),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    assert_eq!(
        rt.state.query("state", []).expect("before"),
        Data::from("false|")
    );
    rt.frame(0.02);
    assert_eq!(
        rt.state.query("state", []).expect("mid"),
        Data::from("false|")
    );
    rt.frame(0.05);
    assert_eq!(
        rt.state.query("state", []).expect("after"),
        Data::from("true|TimeoutError")
    );
}

#[test]
fn reload_aborts_previous_vm_disposal_signal() {
    let events: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = events.clone();
    let options = ScriptOptions::new().setup(move |host| {
        let sink = sink.clone();
        let record = host.ctx().new_local_fn("record", move |ctx, args| {
            if let Some(msg) = ctx.as_str(args.get(0)) {
                sink.borrow_mut().push(msg);
            }
            Ok(crate::Val::UNDEFINED)
        });
        host.global("record", record);
        Ok(())
    });

    let src = r#"
task.signal.addEventListener("abort", () => {
  record("disposed:" + (task.signal.reason ? task.signal.reason.message : ""));
});
module.exports = { ok() { return !task.signal.aborted; } };
"#;
    let script = Script::with_options("dispose", Sources::single(src), options);
    assert_eq!(script.query("ok", []).expect("ok"), Data::from(true));
    assert!(events.borrow().is_empty());

    // A failed reload must NOT abort the live VM's disposal signal.
    let bad = Sources::single("const broken = ;");
    assert!(script.reload(bad).is_err());
    assert!(events.borrow().is_empty());

    // A successful reload aborts the old VM's disposal signal cleanly.
    script.reload(Sources::single(src)).expect("reload");
    assert_eq!(events.borrow().as_slice(), &["disposed:reload".to_owned()]);
    assert_eq!(script.query("ok", []).expect("ok after"), Data::from(true));

    // Dropping the script aborts the active VM's disposal signal too (and does not double-fire).
    drop(script);
    assert_eq!(
        events.borrow().as_slice(),
        &["disposed:reload".to_owned(), "disposed:disposed".to_owned()]
    );

    // An error thrown by a disposal listener on reload is drained and logged instead of lost.
    let throwing = r#"
task.signal.addEventListener("abort", () => { throw new Error("cleanup-boom"); });
module.exports = { ok() { return true; } };
"#;
    let s2 = Script::new("dispose-err", Sources::single(throwing));
    s2.reload(Sources::single(
        "module.exports = { ok() { return true; } };",
    ))
    .expect("reload");
    assert!(
        s2.log()
            .iter()
            .any(|l| l.level == crate::LogLevel::Error && l.message.contains("cleanup-boom")),
        "expected disposal listener error in log, got: {:?}",
        s2.log()
    );
}

#[test]
fn abort_signal_any_supports_iterables_validates_and_detaches_listeners() {
    let src = r#"
const c1 = new AbortController();
const c2 = new AbortController();
const set = new Set([c1.signal, c2.signal, c1.signal]);
const combined = AbortSignal.any(set);

let firedCount = 0;
combined.addEventListener("abort", () => { firedCount += 1; });
c2.abort("from-c2");
// Aborting c1 afterwards must not fire combined again (listeners were detached).
c1.abort("from-c1");

const already = AbortSignal.any([c1.signal, AbortSignal.abort("first")]);

let nonIterableErr = false;
try { AbortSignal.any(123); } catch (e) { nonIterableErr = e instanceof TypeError; }

let badElemErr = false;
try { AbortSignal.any([c1.signal, { aborted: false }]); } catch (e) { badElemErr = e instanceof TypeError; }

// Verify AbortSignal.any detaches from task.signal when another input aborts.
let extraAbort = new AbortController();
const race = AbortSignal.any([task.signal, extraAbort.signal]);
let raceFires = 0;
race.addEventListener("abort", () => { raceFires += 1; });
extraAbort.abort("local-stop");

// Verify onabort adding a late listener does not fire that listener in the same abort.
const c3 = new AbortController();
const seq = [];
c3.signal.onabort = () => {
  seq.push("onabort");
  c3.signal.addEventListener("abort", () => { seq.push("late"); });
};
c3.signal.addEventListener("abort", () => { seq.push("registered"); });
c3.abort("done");

module.exports = {
  probe() {
    return [
      combined.aborted,
      combined.reason,
      firedCount,
      already.aborted,
      already.reason,
      nonIterableErr,
      badElemErr,
      race.aborted,
      race.reason,
      raceFires,
      seq.join(","),
    ].join("|");
  },
};
"#;
    let script = Script::new("abort-any", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("probe", []).expect("probe"),
        Data::from("true|from-c2|1|true|from-c1|true|true|true|local-stop|1|onabort,registered")
    );
}

#[test]
fn abort_signal_timeout_above_32bit_ms_does_not_fire_immediately() {
    let src = r#"
const far = AbortSignal.timeout(3_000_000_000);
module.exports = {
  aborted() { return far.aborted; },
};
"#;
    let script = Script::new("abort-far", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_s, _cx| rune::el(),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.frame(1.0);
    assert_eq!(
        rt.state.query("aborted", []).expect("aborted"),
        Data::from(false),
        "3_000_000_000 ms timeout must not clamp to 0 ms"
    );
}

#[test]
fn abort_signal_any_survives_poisoned_array_iterator() {
    let src = r#"
Array.prototype[Symbol.iterator] = () => {
  throw new Error("poisoned");
};
const c1 = new AbortController();
const c2 = new AbortController();
const combined = AbortSignal.any([c1.signal, c2.signal]);
c2.abort("boom");
module.exports = {
  probe() {
    return [combined.aborted, combined.reason].join("|");
  },
};
"#;
    let script = Script::new("abort-any-poisoned-iter", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("probe", []).expect("probe"),
        Data::from("true|boom")
    );
}
