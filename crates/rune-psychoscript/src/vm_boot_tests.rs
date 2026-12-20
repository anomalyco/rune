//! Integration tests for booting `prelude.js` through PsychoScript's shared `Runtime::boot_modules`
//! `BootImage`: cross-VM isolation, lazy `console` retirement, reload disposal, and heap metering.

use std::cell::{Cell, RefCell};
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


#[test]
fn lazy_host_nodes_defer_materialization_and_preserve_js_object_semantics() {
    use crate::HostNode;
    use crate::ui::nodes::{materialized_host_nodes, reset_materialized_host_nodes};

    let mut opts = ScriptOptions::new();
    for i in 0..47 {
        let label = format!("node-{i}");
        opts = opts.node(HostNode::new(format!("customNode{i}"), move |args| {
            let suffix = args.content().unwrap_or("");
            Ok(rune::text(format!("{label}:{suffix}")))
        }));
    }

    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    inspectBefore() {
        const keys = Object.keys(ui);
        const has0 = "customNode0" in ui;
        const has46 = "customNode46" in ui;
        const hasMissing = "doesNotExist" in ui;
        const missingVal = ui.doesNotExist;
        const desc0 = Object.getOwnPropertyDescriptor(ui, "customNode0");
        const desc46 = Object.getOwnPropertyDescriptor(ui, "customNode46");
        return {
            hasKey0: keys.includes("customNode0"),
            hasKey46: keys.includes("customNode46"),
            hasBuiltinBox: keys.includes("box"),
            has0,
            has46,
            hasMissing,
            missingIsUndefined: missingVal === undefined,
            desc0HasGet: typeof desc0.get === "function",
            desc0HasValue: "value" in desc0,
            desc0Enum: desc0.enumerable,
            desc0Config: desc0.configurable,
            desc46HasGet: typeof desc46.get === "function",
        };
    },
    accessTwo() {
        const { customNode0, customNode5 } = require("@rune/ui");
        const same0 = customNode0 === ui.customNode0 && ui.customNode0 === ui.customNode0;
        const same5 = customNode5 === ui.customNode5;
        const desc0 = Object.getOwnPropertyDescriptor(ui, "customNode0");
        const desc46 = Object.getOwnPropertyDescriptor(ui, "customNode46");
        return {
            type0: typeof customNode0,
            type5: typeof customNode5,
            name0: customNode0.name,
            name5: customNode5.name,
            same0,
            same5,
            desc0HasGet: "get" in desc0,
            desc0ValueMatches: desc0.value === customNode0,
            desc0Writable: desc0.writable,
            desc0Enum: desc0.enumerable,
            desc0Config: desc0.configurable,
            desc46StillLazy: typeof desc46.get === "function" && !("value" in desc46),
        };
    },
    render() {
        const { customNode0, customNode5 } = ui;
        return ui.col({}, [
            customNode0("first", { key: "k0" }),
            customNode5("fifth", { key: "k5" }),
            ui.customNode0("again", { key: "k0b" }),
        ]);
    },
};
"#;

    reset_materialized_host_nodes();
    let script = Script::with_options("lazy_host_nodes", Sources::single(src), opts);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        materialized_host_nodes(),
        0,
        "booting with 47 custom host nodes must not materialize any host-node closures"
    );

    let before = script.query("inspectBefore", []).expect("inspectBefore");
    assert_eq!(before.get("hasKey0"), &Data::Bool(true));
    assert_eq!(before.get("hasKey46"), &Data::Bool(true));
    assert_eq!(before.get("hasBuiltinBox"), &Data::Bool(true));
    assert_eq!(before.get("has0"), &Data::Bool(true));
    assert_eq!(before.get("has46"), &Data::Bool(true));
    assert_eq!(before.get("hasMissing"), &Data::Bool(false));
    assert_eq!(before.get("missingIsUndefined"), &Data::Bool(true));
    assert_eq!(before.get("desc0HasGet"), &Data::Bool(true));
    assert_eq!(before.get("desc0HasValue"), &Data::Bool(false));
    assert_eq!(before.get("desc0Enum"), &Data::Bool(true));
    assert_eq!(before.get("desc0Config"), &Data::Bool(true));
    assert_eq!(before.get("desc46HasGet"), &Data::Bool(true));
    assert_eq!(
        materialized_host_nodes(),
        0,
        "Object.keys, in, missing lookup, and getOwnPropertyDescriptor must not materialize nodes"
    );

    let after = script.query("accessTwo", []).expect("accessTwo");
    assert_eq!(after.get("type0").as_str(), Some("function"));
    assert_eq!(after.get("type5").as_str(), Some("function"));
    assert_eq!(after.get("name0").as_str(), Some("customNode0"));
    assert_eq!(after.get("name5").as_str(), Some("customNode5"));
    assert_eq!(after.get("same0"), &Data::Bool(true));
    assert_eq!(after.get("same5"), &Data::Bool(true));
    assert_eq!(after.get("desc0HasGet"), &Data::Bool(false));
    assert_eq!(after.get("desc0ValueMatches"), &Data::Bool(true));
    assert_eq!(after.get("desc0Writable"), &Data::Bool(true));
    assert_eq!(after.get("desc0Enum"), &Data::Bool(true));
    assert_eq!(after.get("desc0Config"), &Data::Bool(true));
    assert_eq!(after.get("desc46StillLazy"), &Data::Bool(true));
    assert_eq!(
        materialized_host_nodes(),
        2,
        "only the 2 accessed host nodes should materialize closures"
    );

    // Repeated renders hit the cached direct functions with zero additional materializations.
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.016);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(
        materialized_host_nodes(),
        2,
        "repeated calls to cached host nodes must not re-materialize closures"
    );
    let text_of = |key: &str| -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of("k0").as_deref(), Some("node-0:first"));
    assert_eq!(text_of("k5").as_deref(), Some("node-5:fifth"));
    assert_eq!(text_of("k0b").as_deref(), Some("node-0:again"));
}

#[test]
fn lazy_host_nodes_support_duplicates_builtin_shadowing_jsx_and_setup_mutations() {
    use crate::HostNode;
    use crate::ui::nodes::{materialized_host_nodes, reset_materialized_host_nodes};

    // 1. Duplicate names (last-write-wins), shadowing built-in `box`, lazy JSX resolution,
    //    and post-boot tamper resistance.
    let opts = ScriptOptions::new()
        .node(HostNode::new("dup", |_| Ok(rune::text("first"))))
        .node(HostNode::new("dup", |_| Ok(rune::text("second"))))
        .node(HostNode::new("box", |_| Ok(rune::text("custom-box"))))
        .node(HostNode::new("unusedA", |_| Ok(rune::text("a"))))
        .node(HostNode::new("unusedB", |_| Ok(rune::text("b"))));

    let tsx = r#"
const ui = require("@rune/ui");
// Attempt to hijack custom host nodes after boot; JSX must stay immune.
delete ui.dup;
Object.defineProperty(ui, "box", {
    value() { return ui.text("hijacked"); },
    writable: true,
    enumerable: true,
    configurable: true,
});
export default {
    render() {
        return (
            <col w={200} h={80}>
                <dup key="d" />
                <box key="b" />
            </col>
        );
    },
};
"#;

    reset_materialized_host_nodes();
    let script = Script::with_options(
        "lazy_jsx_tamper",
        Sources::new().with("init.tsx", tsx),
        opts,
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        materialized_host_nodes(),
        0,
        "JSX boot must not materialize custom host nodes eagerly"
    );

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(
        materialized_host_nodes(),
        2,
        "only the 2 JSX-rendered host nodes should materialize; unusedA/unusedB stay lazy"
    );
    let text_of = |key: &str| -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of("d").as_deref(), Some("second"));
    assert_eq!(text_of("b").as_deref(), Some("custom-box"));

    // 2. Host setup deleting or overriding a lazy host node on `@rune/ui` before `makeJsx`.
    let opts2 = ScriptOptions::new()
        .node(HostNode::new("removed", |_| Ok(rune::text("nope"))))
        .node(HostNode::new("kept", |_| Ok(rune::text("kept-ok"))))
        .setup(|host| {
            let ui = host.get_module("@rune/ui").expect("@rune/ui");
            let delete_removed = host
                .ctx()
                .eval_module("return (u) => { delete u.removed; };", "setup_del")
                .expect("del fn");
            host.ctx()
                .call_fn_val(delete_removed, Val::UNDEFINED, &[ui])
                .expect("delete ui.removed");
            Ok(())
        });

    let tsx2 = r#"
export default {
    render() {
        return <col w={200} h={40}><kept key="k" /></col>;
    },
    tryRemoved() {
        try {
            return <removed />;
        } catch (e) {
            return String(e);
        }
    },
};
"#;

    reset_materialized_host_nodes();
    let script2 = Script::with_options(
        "setup_delete_host_node",
        Sources::new().with("init.tsx", tsx2),
        opts2,
    );
    assert!(script2.error().is_none(), "start2: {:?}", script2.error());
    assert_eq!(
        materialized_host_nodes(),
        0,
        "host setup deleting a host node must not materialize surviving lazy nodes"
    );
    let err_msg = script2.query("tryRemoved", []).expect("tryRemoved");
    assert!(
        err_msg
            .as_str()
            .is_some_and(|s| s.contains("unknown JSX element <removed>")),
        "deleted host node must not resolve in JSX, got {err_msg:?}"
    );
    let mut rt2 = Runtime::new(
        script2,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    assert!(rt2.state.log().is_empty(), "logs2: {:?}", rt2.state.log());
    let kept_text = rt2
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("k"))
        .and_then(|e| e.text);
    assert_eq!(kept_text.as_deref(), Some("kept-ok"));
    assert_eq!(materialized_host_nodes(), 1);
}

#[test]
fn lazy_host_nodes_handle_assignment_inheritance_freeze_extracted_getters_and_shared_jsx_cache() {
    use crate::HostNode;
    use crate::ui::nodes::{materialized_host_nodes, reset_materialized_host_nodes};

    // 1. Direct assignment before read, Object.create(ui) shadowing, extracted getter safety,
    //    Object.freeze(ui) repeated reads, shared JSX/JS cache, and reserved tag exclusion.
    let opts = ScriptOptions::new()
        .node(HostNode::new("assigned", |_| Ok(rune::text("orig-assigned"))))
        .node(HostNode::new("inherited", |_| Ok(rune::text("orig-inherited"))))
        .node(HostNode::new("extracted", |_| Ok(rune::text("orig-extracted"))))
        .node(HostNode::new("frozenNode", |_| Ok(rune::text("orig-frozen"))))
        .node(HostNode::new("sharedNode", |_| Ok(rune::text("orig-shared"))))
        .node(HostNode::new("hex", |_| Ok(rune::text("custom-hex"))))
        .node(HostNode::new("each", |_| Ok(rune::text("custom-each"))))
        .node(HostNode::new("h", |_| Ok(rune::text("custom-h"))));

    let tsx = r#"
const ui = require("@rune/ui");
export default {
    testMutations() {
        // Assign directly to an unread lazy host node (must NOT materialize it).
        const repl = () => ui.text("replaced");
        ui.assigned = repl;
        const assignedDesc = Object.getOwnPropertyDescriptor(ui, "assigned");

        // Assign through Object.create(ui) (must define own prop on child, leave ui lazy).
        const child = Object.create(ui);
        child.inherited = 42;
        const childOwn = Object.prototype.hasOwnProperty.call(child, "inherited");
        const uiInheritedStillLazy =
            typeof Object.getOwnPropertyDescriptor(ui, "inherited").get === "function";

        // Extract getter, replace ui.extracted, then call saved getter (must NOT overwrite).
        const savedGet = Object.getOwnPropertyDescriptor(ui, "extracted").get;
        const customExtracted = () => ui.text("custom-extracted");
        ui.extracted = customExtracted;
        const savedResult = savedGet();
        const extractedPreserved = ui.extracted === customExtracted;

        // Freeze ui, then read an unread lazy host node twice (no throw, same function identity).
        Object.freeze(ui);
        const f1 = ui.frozenNode;
        const f2 = ui.frozenNode;

        return {
            assignedIsRepl: ui.assigned === repl,
            assignedWritable: assignedDesc.writable,
            assignedHasGet: "get" in assignedDesc,
            childVal: child.inherited,
            childOwn,
            uiInheritedStillLazy,
            savedType: typeof savedResult,
            extractedPreserved,
            frozenType: typeof f1,
            frozenSame: f1 === f2,
            hIsJsx: typeof ui.h === "function" && ui.h === __rune_jsx,
        };
    },
    testReservedJsx() {
        const errs = [];
        for (const tag of ["h", "Fragment", "each", "hex"]) {
            try {
                __rune_jsx(tag, null);
                errs.push("allowed:" + tag);
            } catch (e) {
                errs.push(String(e));
            }
        }
        return errs;
    },
    render() {
        // Render <sharedNode /> via JSX AND read ui.sharedNode: must share one materialization.
        const fnViaUi = ui.sharedNode;
        return (
            <col w={200} h={80}>
                <sharedNode key="jsx-shared" />
                {fnViaUi({ key: "js-shared" })}
                {ui.frozenNode({ key: "js-frozen" })}
            </col>
        );
    },
};
"#;

    reset_materialized_host_nodes();
    let script = Script::with_options(
        "lazy_edge_cases",
        Sources::new().with("init.tsx", tsx),
        opts,
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        materialized_host_nodes(),
        0,
        "boot (including ui.h overwrite of custom 'h' node) must not materialize any host node"
    );

    let res = script.query("testMutations", []).expect("testMutations");
    assert_eq!(res.get("assignedIsRepl"), &Data::Bool(true));
    assert_eq!(res.get("assignedWritable"), &Data::Bool(true));
    assert_eq!(res.get("assignedHasGet"), &Data::Bool(false));
    assert_eq!(res.get("childVal").as_i64(), Some(42));
    assert_eq!(res.get("childOwn"), &Data::Bool(true));
    assert_eq!(res.get("uiInheritedStillLazy"), &Data::Bool(true));
    assert_eq!(res.get("savedType").as_str(), Some("function"));
    assert_eq!(res.get("extractedPreserved"), &Data::Bool(true));
    assert_eq!(res.get("frozenType").as_str(), Some("function"));
    assert_eq!(res.get("frozenSame"), &Data::Bool(true));
    assert_eq!(res.get("hIsJsx"), &Data::Bool(true));
    // Only `extracted` (via savedGet) and `frozenNode` (once across 2 reads) materialized.
    assert_eq!(
        materialized_host_nodes(),
        2,
        "assigning ui.assigned and child.inherited must not materialize; frozenNode materializes once"
    );

    // Reserved names ("h", "Fragment", "each", "hex") are rejected in !touchedUi JSX path too.
    let reserved = script.query("testReservedJsx", []).expect("testReservedJsx");
    let Data::List(list) = reserved else {
        panic!("expected Data::List, got {reserved:?}");
    };
    assert_eq!(list.len(), 4);
    for (tag, item) in ["h", "Fragment", "each", "hex"].into_iter().zip(list) {
        let msg = item.as_str().expect("error string");
        assert!(
            msg.contains(&format!("unknown JSX element <{tag}>")),
            "expected unknown JSX element for reserved tag {tag}, got {msg}"
        );
    }

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    // `sharedNode` materialized only ONCE across both `<sharedNode />` and `ui.sharedNode`.
    assert_eq!(
        materialized_host_nodes(),
        3,
        "JSX <sharedNode /> and ui.sharedNode must share one materialized function"
    );
    let text_of = |key: &str| -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of("jsx-shared").as_deref(), Some("orig-shared"));
    assert_eq!(text_of("js-shared").as_deref(), Some("orig-shared"));
    assert_eq!(text_of("js-frozen").as_deref(), Some("orig-frozen"));
}

#[test]
fn host_setup_obj_set_str_and_custom_getters_work_with_lazy_host_nodes_in_jsx() {
    use crate::HostNode;
    use crate::ui::nodes::{materialized_host_nodes, reset_materialized_host_nodes};

    let opts = ScriptOptions::new()
        .node(HostNode::new("overriddenBySet", |_| Ok(rune::text("orig-set"))))
        .node(HostNode::new("overriddenByGetter", |_| Ok(rune::text("orig-getter"))))
        .node(HostNode::new("stillLazy", |_| Ok(rune::text("still-lazy-ok"))))
        .node(HostNode::new("unusedLazy", |_| Ok(rune::text("never"))))
        .setup(|host| {
            let ui = host.get_module("@rune/ui").expect("@rune/ui");
            let text_fn = host.ctx().obj_get_str(ui, "text").expect("ui.text");
            // 1. Replace an unread lazy host node via host.ctx().obj_set_str without materializing it.
            let text_root = host.ctx().pin_fn(text_fn).expect("pin ui.text");
            let override_fn = host.ctx().new_local_fn("overrideFn", move |ctx, args| {
                let tf = ctx.get_fn(text_root);
                let label = ctx.new_str("via-obj-set-str");
                let props = args.get(0);
                ctx.call_fn_val(tf, Val::UNDEFINED, &[label, props])
            });
            host.ctx().obj_set_str(ui, "overriddenBySet", override_fn);

            // 2. Define custom getters on `@rune/ui` (both overriding a host node and adding a new key).
            let install_getters = host
                .ctx()
                .eval_module(
                    r#"
return (u) => {
    Object.defineProperty(u, "overriddenByGetter", {
        enumerable: true,
        configurable: true,
        get() {
            return (props) => u.text("via-custom-getter-override", props);
        },
    });
    Object.defineProperty(u, "brandNewGetter", {
        enumerable: true,
        configurable: true,
        get() {
            return (props) => u.text("via-brand-new-getter", props);
        },
    });
};
"#,
                    "setup_custom_getters",
                )
                .expect("eval setup_custom_getters");
            host.ctx()
                .call_fn_val(install_getters, Val::UNDEFINED, &[ui])
                .expect("install_getters");
            Ok(())
        });

    let tsx = r#"
export default {
    render() {
        return (
            <col w={200} h={100}>
                <overriddenBySet key="k-set" />
                <overriddenByGetter key="k-get-override" />
                <brandNewGetter key="k-get-new" />
                <stillLazy key="k-lazy" />
            </col>
        );
    },
};
"#;

    reset_materialized_host_nodes();
    let script = Script::with_options(
        "setup_set_and_custom_getters",
        Sources::new().with("init.tsx", tsx),
        opts,
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        materialized_host_nodes(),
        0,
        "obj_set_str, custom getters, and touchedUi makeJsx scan must not materialize lazy host nodes"
    );

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(
        materialized_host_nodes(),
        1,
        "only stillLazy should materialize; overriddenBySet, overriddenByGetter, and unusedLazy must not"
    );
    let text_of = |key: &str| -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of("k-set").as_deref(), Some("via-obj-set-str"));
    assert_eq!(
        text_of("k-get-override").as_deref(),
        Some("via-custom-getter-override")
    );
    assert_eq!(text_of("k-get-new").as_deref(), Some("via-brand-new-getter"));
    assert_eq!(text_of("k-lazy").as_deref(), Some("still-lazy-ok"));
}

#[test]
fn allocated_bytes_reports_breakdown_shrinks_on_gc_and_deduplicates_boot_image() {
    use std::collections::HashSet;

    use crate::AllocatedBytes;

    // Failed script (no live VM) returns AllocatedBytes::default() without panicking.
    let broken = Script::new("broken_alloc", Sources::single("const = ???;"));
    assert!(broken.error().is_some());
    assert_eq!(broken.allocated_bytes(), AllocatedBytes::default());
    assert_eq!(broken.allocated_bytes().total(), 0);
    let mut seen_broken = HashSet::new();
    assert_eq!(
        broken.allocated_bytes_dedup(&mut seen_broken),
        AllocatedBytes::default()
    );
    assert!(seen_broken.is_empty());

    let src = r#"
let stash = null;
module.exports = {
    grow() {
        const list = [];
        for (let i = 0; i < 4000; i += 1) {
            list.push({ idx: i, tag: "item-" + i, pad: "x".repeat(48) });
        }
        stash = list;
        return list.length;
    },
    clear() {
        stash = null;
    },
};
"#;
    let s1 = Script::new("alloc_1", Sources::single(src));
    let s2 = Script::new("alloc_2", Sources::single(src));
    assert!(s1.error().is_none(), "s1 start: {:?}", s1.error());
    assert!(s2.error().is_none(), "s2 start: {:?}", s2.error());

    // Re-entrant query while the session is mutably borrowed returns default without panicking.
    let reentrant = s1
        .with_ctx(|_| s1.allocated_bytes())
        .expect("with_ctx enters live VM");
    assert_eq!(reentrant, AllocatedBytes::default());

    let base = s1.allocated_bytes();
    assert!(
        base.total() > 0,
        "live VM must report non-zero allocated_bytes (got {base:?})"
    );
    assert!(base.heap_chunks > 0, "expected heap_chunks > 0: {base:?}");
    assert!(
        base.protos_shared > 0,
        "expected shared BootImage protos_shared > 0: {base:?}"
    );

    // Growing the heap expands heap_chunks, and detaching + collect_garbage() shrinks it back.
    assert_eq!(s1.query("grow", []).expect("grow").as_i64(), Some(4000));
    let peak = s1.allocated_bytes();
    assert!(
        peak.heap_chunks > base.heap_chunks,
        "heap_chunks must grow after allocating 4000 objects (base={base:?}, peak={peak:?})"
    );

    s1.query("clear", []).expect("clear");
    s1.collect_garbage();
    let after = s1.allocated_bytes();
    assert!(
        after.heap_chunks < peak.heap_chunks,
        "collect_garbage must shrink heap_chunks (peak={peak:?}, after={after:?})"
    );
    assert!(
        after.total() < peak.total(),
        "collect_garbage must shrink total allocated bytes (peak={peak:?}, after={after:?})"
    );

    // Two scripts sharing the prelude BootImage deduplicate protos_shared via seen_shared.
    let s2_solo = s2.allocated_bytes();
    let mut seen = HashSet::new();
    let d1 = s1.allocated_bytes_dedup(&mut seen);
    let d2 = s2.allocated_bytes_dedup(&mut seen);
    assert!(
        d1.protos_shared > 0,
        "first script must account for shared BootImage protos (d1={d1:?})"
    );
    assert!(
        d2.protos_shared < s2_solo.protos_shared,
        "second script sharing BootImage must deduplicate protos_shared (solo={s2_solo:?}, dedup={d2:?})"
    );
    assert!(
        d2.protos_shared < d1.protos_shared,
        "second script must report strictly less protos_shared than first (d1={d1:?}, d2={d2:?})"
    );
}

/// Fresh boots (`old.is_none()`) skip the post-swap full GC when live reachable heap stays below
/// `memory_limit / 2`, while hot reloads (`old.is_some()`) and fresh boots at or above
/// `memory_limit / 2` still run full GC immediately. `memory_limit(0)` clamps to 1 byte (not
/// unlimited) and is rejected during boot.
#[test]
fn fresh_boot_skips_full_gc_below_half_limit_and_collects_on_reload_or_pressure() {
    struct DropFlag(Rc<Cell<bool>>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let probes: Rc<RefCell<Vec<Rc<Cell<bool>>>>> = Rc::new(RefCell::new(Vec::new()));
    let make_opts = |limit: Option<usize>| {
        let probes = Rc::clone(&probes);
        let opts = ScriptOptions::new().setup(move |host| {
            let probes = Rc::clone(&probes);
            let make = host.ctx().new_local_fn("makeProbe", move |ctx, _| {
                let dropped = Rc::new(Cell::new(false));
                probes.borrow_mut().push(Rc::clone(&dropped));
                let guard = DropFlag(dropped);
                Ok(ctx.new_local_fn("ephemeral", move |_, _| {
                    let _keep = &guard;
                    Ok(Val::UNDEFINED)
                }))
            });
            host.global("makeProbe", make);
            Ok(())
        });
        match limit {
            Some(bytes) => opts.memory_limit(bytes),
            None => opts,
        }
    };

    let heavy_src = r#"
const keep = "x".repeat(131072);
makeProbe();
module.exports = { render() { return null; }, len() { return keep.length; } };
"#;
    let small_src = r#"
makeProbe();
module.exports = { render() { return null; } };
"#;

    // 1. Fresh boot well below the default 64 MiB limit skips the unconditional full GC.
    let low = Script::with_options("boot_gc_low", Sources::single(heavy_src), make_opts(None));
    assert!(low.error().is_none(), "low start: {:?}", low.error());
    assert_eq!(probes.borrow().len(), 1);
    let live = low.memory();
    assert!(live >= 262_144, "expected retained string in live heap (live={live})");
    assert!(
        live < (64 << 20) / 2,
        "expected default boot well below half limit (live={live})"
    );
    assert!(
        !probes.borrow()[0].get(),
        "fresh boot below memory_limit / 2 must skip full GC"
    );
    low.collect_garbage();
    assert!(
        probes.borrow()[0].get(),
        "explicit collect_garbage must reclaim the unreferenced boot probe"
    );

    // 2. Hot reload (old.is_some()) still runs full GC even when live heap is tiny.
    low.reload(Sources::single(small_src)).expect("reload");
    assert_eq!(probes.borrow().len(), 2);
    assert!(
        probes.borrow()[1].get(),
        "reload must run full GC even below memory_limit / 2"
    );

    // 3. Fresh boot at or above memory_limit / 2 runs full GC immediately.
    let tight_limit = live + live / 2;
    let tight = Script::with_options(
        "boot_gc_tight",
        Sources::single(heavy_src),
        make_opts(Some(tight_limit)),
    );
    assert!(tight.error().is_none(), "tight start: {:?}", tight.error());
    assert_eq!(probes.borrow().len(), 3);
    assert!(
        tight.memory() >= tight_limit / 2,
        "expected tight boot at or above half limit (live={}, limit={tight_limit})",
        tight.memory()
    );
    assert!(
        probes.borrow()[2].get(),
        "fresh boot at or above memory_limit / 2 must run full GC"
    );

    // 4. memory_limit(0) clamps to 1 byte (never unlimited).
    let zero = Script::with_options(
        "boot_gc_zero",
        Sources::single("module.exports = { render() { return null; } };"),
        ScriptOptions::new().memory_limit(0),
    );
    assert!(zero.error().is_some(), "memory_limit(0) must not be treated as unlimited");
}
