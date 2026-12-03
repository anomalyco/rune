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

    // Dropping the script aborts the active VM's disposal signal too.
    drop(script);
    assert_eq!(
        events.borrow().as_slice(),
        &["disposed:reload".to_owned(), "disposed:disposed".to_owned()]
    );
}
