//! Hardening and integration tests for VM globals, built-in tampering resistance, sparse arrays,
//! re-entrant `with_ctx`/`with_session`, and unpin batching.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime};

use crate::{Data, LogLevel, Script, ScriptOptions, Sources, Val};

/// `Host::global(name, val)` is directly readable in `init.js` and in `require`d modules.
#[test]
fn host_global_is_visible_in_entry_and_required_modules() {
    let options = ScriptOptions::new().setup(|host| {
        let val = host.ctx().new_str("hello-global");
        host.global("APP_GREETING", val);
        let obj = {
            let ctx = host.ctx();
            let obj = ctx.new_object(1);
            let k = ctx.key("answer");
            ctx.obj_set(obj, k, Val::num(42.0));
            obj
        };
        host.global("APP_CFG", obj);
        Ok(())
    });
    let sources = Sources::new()
        .with(
            "init.js",
            r#"
const sub = require("@self/sub");
module.exports = {
    read() {
        return {
            greeting: APP_GREETING,
            answer: APP_CFG.answer,
            fromSub: sub.read(),
        };
    },
};
"#,
        )
        .with(
            "sub.js",
            r#"
module.exports = {
    read() {
        return APP_GREETING + ":" + APP_CFG.answer;
    },
};
"#,
        );
    let script = Script::with_options("host_global_test", sources, options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let res = script.query("read", []).expect("read");
    assert_eq!(res.get("greeting").as_str(), Some("hello-global"));
    assert_eq!(res.get("answer").as_i64(), Some(42));
    assert_eq!(res.get("fromSub").as_str(), Some("hello-global:42"));
}

/// Tampering with `Map.prototype`, `Array.prototype[Symbol.iterator]`, `Object.isFrozen`,
/// and `JSON.parse` inside a script must not break host calls, JSON `require`, frozen styles,
/// `task.wait`, or pin cleanup.
#[test]
fn builtin_prototype_tampering_does_not_break_bridge_or_runtime() {
    let sources = Sources::new()
        .with("data.json", r#"{"ok": true, "n": 7}"#)
        .with(
            "init.js",
            r#"
const ui = require("@rune/ui");
Map.prototype.get = () => { throw new Error("tampered Map.get"); };
Map.prototype.set = () => { throw new Error("tampered Map.set"); };
Map.prototype.delete = () => { throw new Error("tampered Map.delete"); };
Array.prototype[Symbol.iterator] = () => { throw new Error("tampered iterator"); };
Object.isFrozen = () => { throw new Error("tampered isFrozen"); };
JSON.parse = () => { throw new Error("tampered JSON.parse"); };

const STYLE = Object.freeze({ w: 40, h: 20 });
const loaded = require("@self/data.json");
let ticks = 0;

module.exports = {
    render() {
        return ui.col({ w: 100, h: 100 }, [
            ui.box(STYLE, { key: "styled" }),
            ui.text(String(loaded.n), { key: "num" }),
        ]);
    },
    start() {
        task.spawn(async () => {
            await task.wait(0.05);
            ticks += 1;
        });
    },
    state() {
        return { ok: loaded.ok, n: loaded.n, ticks };
    },
};
"#,
        );
    let script = Script::new("tamper_test", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "render logs: {:?}",
        rt.state.log()
    );
    assert!(rt.find("styled").is_some());

    rt.state.call("start", []).expect("start");
    rt.frame(0.1);
    let st = rt.state.query("state", []).expect("state");
    assert_eq!(st.get("ok"), &Data::Bool(true));
    assert_eq!(st.get("n").as_i64(), Some(7));
    assert_eq!(st.get("ticks").as_i64(), Some(1));
    assert!(
        rt.state.log().is_empty(),
        "post-wait logs: {:?}",
        rt.state.log()
    );

    // Dropping pinned handles and collecting garbage must unpin cleanly without hitting Map.prototype.
    let obj = rt.state.module().expect("module");
    drop(obj);
    rt.state.collect_garbage();
    assert!(rt.state.log().is_empty(), "gc logs: {:?}", rt.state.log());
}

/// Huge sparse arrays (`a.length = 0xFFFF_FFFF`) never cause host OOM aborts or hangs across
/// `ui.col`, `ui.rich`, `ui.each`, `ui.virtualList` `rowVersions`, and `Data::from_val`.
#[test]
fn huge_sparse_arrays_fail_fast_without_oom_or_hang() {
    let cases = [
        (
            "children",
            "const a = []; a[0xFFFFFFFE] = 1; return ui.col({}, a);",
            "too many children",
        ),
        (
            "rich",
            "const a = []; a[0xFFFFFFFE] = 1; return ui.rich(a);",
            "too many segments",
        ),
        (
            "each",
            "const a = []; a[0xFFFFFFFE] = 1; return ui.col({}, ui.each(a, () => 'k', () => 1, () => ui.box({})));",
            "too many items",
        ),
        (
            "rowVersions",
            "const a = []; a[0xFFFFFFFE] = 1; return ui.virtualList({ count: 2, estimatedRowHeight: 20, rowVersions: a, renderRow: () => ui.box({}) });",
            "rowVersions length",
        ),
    ];
    for (name, body, want) in cases {
        let src = format!(
            "const ui = require('@rune/ui');\nmodule.exports = {{ render() {{ {body} }} }};"
        );
        let script = Script::new(name, Sources::single(src.as_str()));
        assert!(
            script.error().is_none(),
            "{name} start: {:?}",
            script.error()
        );
        let start = rune::time::now();
        let _ = script.render_uncached::<()>("render", true);
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_millis() < 200,
            "{name} sparse array took {elapsed:?}"
        );
        assert!(
            script
                .log()
                .iter()
                .any(|l| l.level == LogLevel::Error && l.message.contains(want)),
            "{name}: expected `{want}`, got {:?}",
            script.log()
        );
    }

    // Data::from_val stops cleanly at MAX_VALUES without OOM on a 0xFFFF_FFFF sparse array.
    let script = Script::new(
        "sparse_data",
        Sources::single(
            "module.exports = { big() { const a = []; a[0xFFFFFFFE] = 1; return a; } };",
        ),
    );
    let start = rune::time::now();
    let d = script.query("big", []).expect("big query");
    assert!(
        start.elapsed().as_millis() < 500,
        "sparse Data took too long"
    );
    if let Data::List(items) = d {
        assert!(items.len() <= crate::data::MAX_VALUES);
    } else {
        panic!("expected Data::List");
    }
}

/// Re-entrant `Script::with_ctx` / `Script::with_session` returns `None` instead of panicking.
#[test]
fn reentrant_with_ctx_and_with_session_return_none() {
    let reentered = Rc::new(Cell::new(false));
    let reentered_in = reentered.clone();
    let script_holder: Rc<std::cell::RefCell<Option<Rc<Script>>>> = Rc::default();
    let holder_in = script_holder.clone();

    let options = ScriptOptions::new().setup(move |host| {
        let holder = holder_in.clone();
        let flag = reentered_in.clone();
        let ctx = host.ctx();
        let f = ctx.new_local_fn("probe", move |_, _| {
            if let Some(s) = holder.borrow().as_ref() {
                let c_none = s.with_ctx(|_| 1).is_none();
                let s_none = s.with_session(|_| 1).is_none();
                flag.set(c_none && s_none);
            }
            Ok(Val::UNDEFINED)
        });
        let obj = ctx.new_object(1);
        ctx.obj_set_str(obj, "probe", f);
        host.register_module("@app/reenter", obj);
        Ok(())
    });
    let script = Rc::new(Script::with_options(
        "reenter",
        Sources::single(
            "const r = require('@app/reenter'); module.exports = { go() { r.probe(); } };",
        ),
        options,
    ));
    *script_holder.borrow_mut() = Some(script.clone());
    script.query("go", []).expect("go");
    assert!(
        reentered.get(),
        "re-entrant with_ctx and with_session must both return None"
    );
}

/// `Script::memory()` reports live reachable heap bytes (> 0) and shrinks after dropping data
/// and calling `Script::collect_garbage()`.
#[test]
fn memory_reports_live_heap_and_shrinks_after_gc() {
    let src = r#"
let stash = [];
module.exports = {
    allocate() {
        for (let i = 0; i < 4000; i += 1) {
            stash.push({ idx: i, text: "payload-" + i + "-" + "x".repeat(64) });
        }
        return stash.length;
    },
    release() {
        stash = null;
    },
};
"#;
    let script = Script::new("heap_memory_test", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let base = script.memory();
    assert!(base > 0, "live VM must report non-zero heap bytes");

    let count = script.query("allocate", []).expect("allocate");
    assert_eq!(count.as_i64(), Some(4000));
    let peak = script.memory();
    assert!(
        peak > base + 100_000,
        "heap should grow substantially after allocating 4000 objects (base={base}, peak={peak})"
    );

    script.query("release", []).expect("release");
    script.collect_garbage();
    let after = script.memory();
    assert!(
        after < peak / 2,
        "heap should shrink after releasing references and collecting garbage (peak={peak}, after={after})"
    );
}

/// Closures created via `HostCtx::new_local_fn` are automatically dropped once JS drops all
/// references to the function and `Script::collect_garbage()` runs.
#[test]
fn local_fn_closure_is_reclaimed_by_gc() {
    struct DropFlag(Rc<Cell<bool>>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let dropped = Rc::new(Cell::new(false));
    let dropped_in = dropped.clone();
    let options = ScriptOptions::new().setup(move |host| {
        let flag = dropped_in.clone();
        let ctx = host.ctx();
        let make = ctx.new_local_fn("make", move |ctx, _| {
            let guard = DropFlag(flag.clone());
            let f = ctx.new_local_fn("ephemeral", move |_, _| {
                let _keep = &guard;
                Ok(Val::num(7.0))
            });
            Ok(f)
        });
        host.global("makeLocal", make);
        Ok(())
    });

    let src = r#"
let held = makeLocal();
module.exports = {
    callHeld() {
        return held();
    },
    dropHeld() {
        held = null;
    },
};
"#;
    let script = Script::with_options("local_fn_gc", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("callHeld", []).expect("callHeld").as_i64(),
        Some(7)
    );
    script.collect_garbage();
    assert!(
        !dropped.get(),
        "closure must stay alive while JS holds a reference"
    );

    script.query("dropHeld", []).expect("dropHeld");
    script.collect_garbage();
    assert!(
        dropped.get(),
        "closure must be dropped after JS drops references and GC runs"
    );
}

/// `throw undefined` is a normal JavaScript exception, NOT a fatal VM termination, and failed
/// module loads that throw `undefined` are still cached so the module does not re-execute.
#[test]
fn throw_undefined_is_not_fatal_and_caches_failed_module() {
    let sources = Sources::new()
        .with(
            "bad.js",
            r#"
COUNTER.loads += 1;
throw undefined;
"#,
        )
        .with(
            "init.js",
            r#"
let firstCaught = false;
let secondCaught = false;
try {
    require("./bad");
} catch (e) {
    firstCaught = (e === undefined);
}
try {
    require("./bad");
} catch (e) {
    secondCaught = true;
}
module.exports = {
    state() {
        return { firstCaught, secondCaught, loads: COUNTER.loads };
    },
};
"#,
        );
    let options = ScriptOptions::new().setup(|host| {
        let ctx = host.ctx();
        let obj = ctx.new_object(1);
        ctx.obj_set_str(obj, "loads", Val::num(0.0));
        host.global("COUNTER", obj);
        Ok(())
    });
    let script = Script::with_options("throw_undef", sources, options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let fatal = script
        .with_ctx(|ctx| ctx.is_fatal())
        .expect("vm must stay alive after throw undefined");
    assert!(!fatal, "throw undefined must not mark the VM fatal");

    let st = script.query("state", []).expect("state");
    assert_eq!(st.get("firstCaught"), &Data::Bool(true));
    assert_eq!(st.get("secondCaught"), &Data::Bool(true));
    assert_eq!(
        st.get("loads").as_i64(),
        Some(1),
        "failed module throwing undefined must be cached and not re-executed"
    );
}

/// `Host::global("FOO", ...)` writes directly to native VM globals via `set_global` and is
/// readable and updatable via `HostCtx::get_global` / `set_global` without recompiling modules.
#[test]
fn host_global_foo_uses_native_set_global_directly() {
    let options = ScriptOptions::new().setup(|host| {
        let v = host.ctx().new_str("bar");
        host.global("FOO", v);
        Ok(())
    });
    let sources = Sources::new()
        .with("sub.js", "module.exports = { read() { return FOO; } };")
        .with(
            "init.js",
            r#"
const sub = require("./sub");
module.exports = {
    read() {
        return [FOO, sub.read()];
    },
};
"#,
        );
    let script = Script::with_options("native_global_foo", sources, options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("read", []).expect("read"),
        Data::List(vec!["bar".into(), "bar".into()])
    );

    // Updating the native global via HostCtx::set_global is immediately visible to already-loaded modules.
    let prev = script
        .with_ctx(|ctx| {
            let old = ctx.get_global("FOO").and_then(|v| ctx.as_str(v));
            let next = ctx.new_str("baz");
            ctx.set_global("FOO", next);
            old
        })
        .flatten();
    assert_eq!(prev.as_deref(), Some("bar"));
    assert_eq!(
        script.query("read", []).expect("read after update"),
        Data::List(vec!["baz".into(), "baz".into()])
    );
}
