//! Integration tests for booting `prelude.js` through PsychoScript's shared `Runtime::boot_modules`
//! `BootImage`: cross-VM isolation, lazy `console` retirement, reload disposal, and heap metering.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune::{Cx, Env, Runtime};

use crate::{Data, Script, ScriptOptions, Sources, Val};

/// Multiple VMs booting from the shared prelude `BootImage` stay completely isolated:
/// prototype/global mutations, timers, `console` host hooks, and disposal `AbortSignal`s in one
/// VM never leak into another, `__rune_prelude_init` is cleared before user code runs, and lazy
/// built-in `console` methods (`console.assert`, `console.trace`) are never attached to Rune's
/// `console` global.
#[test]
fn prelude_boot_image_isolates_globals_prototypes_timers_logs_console_and_dispose() {
    let src = r#"
let fired = 0;
let disposed = false;
task.signal.addEventListener("abort", () => {
    disposed = true;
    onDisposed();
});

module.exports = {
    pollute() {
        AbortController.prototype.foo = 1;
        AbortSignal.prototype.bar = 2;
        task.leaked = 3;
        console.leaked = 4;
        const c = new AbortController();
        c.abort("vm1-abort");
        console.log("from-vm1");
        const id = setTimeout(() => {
            fired += 1;
        }, 50);
        return {
            id,
            aborted: c.signal.aborted,
            initType: typeof __rune_prelude_init,
            consoleAssertType: typeof console.assert,
            consoleTraceType: typeof console.trace,
        };
    },
    inspect(foreignTimerId) {
        // Attempt to clear VM 1's timer ID inside VM 2 (must not affect VM 1).
        clearTimeout(foreignTimerId);
        console.log("from-vm2");
        const id = setTimeout(() => {
            fired += 10;
        }, 50);
        const c = new AbortController();
        return {
            ctrlProtoFoo: typeof AbortController.prototype.foo,
            sigProtoBar: typeof AbortSignal.prototype.bar,
            taskLeaked: typeof task.leaked,
            consoleLeaked: typeof console.leaked,
            initType: typeof __rune_prelude_init,
            consoleAssertType: typeof console.assert,
            consoleTraceType: typeof console.trace,
            freshAborted: c.signal.aborted,
            disposeAborted: task.signal.aborted,
            id,
        };
    },
    state() {
        return { fired, disposed, disposeAborted: task.signal.aborted };
    },
};
"#;

    let vm1_disposed = Rc::new(Cell::new(false));
    let vm1_disposed_in = vm1_disposed.clone();
    let vm2_disposed = Rc::new(Cell::new(false));
    let vm2_disposed_in = vm2_disposed.clone();

    // Boot two VMs with distinct Limits so both share the underlying BootImage cache.
    let vm1 = Script::with_options(
        "boot_iso_1",
        Sources::single(src),
        ScriptOptions::new()
            .memory_limit(16 * 1024 * 1024)
            .time_limit(Duration::from_millis(200))
            .setup(move |host| {
                let flag = vm1_disposed_in.clone();
                let f = host.ctx().new_local_fn("onDisposed", move |_, _| {
                    flag.set(true);
                    Ok(Val::UNDEFINED)
                });
                host.global("onDisposed", f);
                Ok(())
            }),
    );
    let vm2 = Script::with_options(
        "boot_iso_2",
        Sources::single(src),
        ScriptOptions::new()
            .memory_limit(32 * 1024 * 1024)
            .time_limit(Duration::from_millis(300))
            .setup(move |host| {
                let flag = vm2_disposed_in.clone();
                let f = host.ctx().new_local_fn("onDisposed", move |_, _| {
                    flag.set(true);
                    Ok(Val::UNDEFINED)
                });
                host.global("onDisposed", f);
                Ok(())
            }),
    );
    assert!(vm1.error().is_none(), "vm1 start: {:?}", vm1.error());
    assert!(vm2.error().is_none(), "vm2 start: {:?}", vm2.error());

    let p1 = vm1.query("pollute", []).expect("vm1 pollute");
    let vm1_timer = p1.get("id").as_i64().expect("vm1 timer id");
    assert_eq!(p1.get("aborted"), &Data::Bool(true));
    assert_eq!(p1.get("initType").as_str(), Some("undefined"));
    assert_eq!(p1.get("consoleAssertType").as_str(), Some("undefined"));
    assert_eq!(p1.get("consoleTraceType").as_str(), Some("undefined"));

    let p2 = vm2
        .query("inspect", [Data::from(vm1_timer)])
        .expect("vm2 inspect");
    assert_eq!(p2.get("ctrlProtoFoo").as_str(), Some("undefined"));
    assert_eq!(p2.get("sigProtoBar").as_str(), Some("undefined"));
    assert_eq!(p2.get("taskLeaked").as_str(), Some("undefined"));
    assert_eq!(p2.get("consoleLeaked").as_str(), Some("undefined"));
    assert_eq!(p2.get("initType").as_str(), Some("undefined"));
    assert_eq!(p2.get("consoleAssertType").as_str(), Some("undefined"));
    assert_eq!(p2.get("consoleTraceType").as_str(), Some("undefined"));
    assert_eq!(p2.get("freshAborted"), &Data::Bool(false));
    assert_eq!(p2.get("disposeAborted"), &Data::Bool(false));
    // Independent `nextTimerId` cell per VM starts at the same TIMER_ID_BASE.
    assert_eq!(p2.get("id").as_i64(), Some(vm1_timer));

    // Per-VM console bridge isolation: each VM receives only its own log lines.
    assert!(
        vm1.log().iter().any(|l| l.message == "from-vm1")
            && !vm1.log().iter().any(|l| l.message == "from-vm2"),
        "vm1 logs leaked: {:?}",
        vm1.log()
    );
    assert!(
        vm2.log().iter().any(|l| l.message == "from-vm2")
            && !vm2.log().iter().any(|l| l.message == "from-vm1"),
        "vm2 logs leaked: {:?}",
        vm2.log()
    );

    // Advance VM 1 past 50 ms: VM 2's clearTimeout(vm1_timer) must not have cancelled VM 1's timer.
    let mut rt1 = Runtime::new(
        vm1,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt1.poll = Some(|s, now, tx| s.poll(now, tx));
    rt1.frame(0.0);
    rt1.frame(0.1);
    let st1 = rt1.state.query("state", []).expect("vm1 state");
    assert_eq!(st1.get("fired").as_i64(), Some(1));
    assert!(!vm1_disposed.get());

    // Reloading VM 1 aborts VM 1's old disposal signal (firing its listener) without touching VM 2.
    rt1.state
        .reload(Sources::single("module.exports = {};"))
        .expect("vm1 reload");
    assert!(
        vm1_disposed.get(),
        "reloading VM 1 must abort its prior task.signal"
    );
    assert!(
        !vm2_disposed.get(),
        "reloading VM 1 must not abort VM 2's task.signal"
    );
    let st2_before = vm2.query("state", []).expect("vm2 state before poll");
    assert_eq!(st2_before.get("fired").as_i64(), Some(0));
    assert_eq!(st2_before.get("disposed"), &Data::Bool(false));
    assert_eq!(st2_before.get("disposeAborted"), &Data::Bool(false));

    // Advance VM 2 past 50 ms: VM 2's own timer fires independently.
    let mut rt2 = Runtime::new(
        vm2,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt2.poll = Some(|s, now, tx| s.poll(now, tx));
    rt2.frame(0.0);
    rt2.frame(0.1);
    let st2 = rt2.state.query("state", []).expect("vm2 state");
    assert_eq!(st2.get("fired").as_i64(), Some(10));
    assert_eq!(st2.get("disposeAborted"), &Data::Bool(false));
    assert!(!vm2_disposed.get());
}

/// Mutable prelude objects (`AbortController.prototype`, `task`) live above `snapshot_base.heap`,
/// so `Script::memory()` meters script data attached to them and reclaims it on GC.
#[test]
fn prelude_objects_meter_and_collect_attached_script_data() {
    let src = r#"
module.exports = {
    attach() {
        const a = [];
        const b = [];
        for (let i = 0; i < 2000; i += 1) {
            a.push({ idx: i, text: "proto-" + i + "-" + "x".repeat(48) });
            b.push({ idx: i, text: "task-" + i + "-" + "y".repeat(48) });
        }
        AbortController.prototype.__stash = a;
        task.__stash = b;
        return a.length + b.length;
    },
    detach() {
        delete AbortController.prototype.__stash;
        delete task.__stash;
    },
};
"#;
    let script = Script::new("boot_metering", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let base = script.memory();
    assert!(base > 0, "live VM must report non-zero heap bytes");

    let count = script.query("attach", []).expect("attach");
    assert_eq!(count.as_i64(), Some(4000));
    let peak = script.memory();
    assert!(
        peak > base + 100_000,
        "script data attached to prelude objects must be metered (base={base}, peak={peak})"
    );

    script.query("detach", []).expect("detach");
    script.collect_garbage();
    let after = script.memory();
    assert!(
        after < peak / 2,
        "detached script data on prelude objects must be reclaimed by GC (peak={peak}, after={after})"
    );
}