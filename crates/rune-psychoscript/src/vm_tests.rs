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

/// Calling `&HostCtx` methods (`get_val`, `obj_get`, `as_str`) inside `ctx.with_user_data` must
/// not panic with `BorrowMutError` (user-data borrows drop `self.raw` and `LiveStore` first).
#[test]
fn with_user_data_allows_nested_host_ctx_reads_and_vm_id() {
    struct StoredObj(crate::ValHandle);

    let script = Script::new(
        "user_data_reenter",
        Sources::single("module.exports = { ok() { return true; } };"),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let (session_vm_id, ctx_vm_id, read_back) = script
        .with_session(|s| {
            let sid = s.vm_id();
            let (cid, val) = s
                .with_ctx(|ctx| {
                    let obj = ctx.new_object(1);
                    let greeting = ctx.new_str("hi-from-userdata");
                    ctx.obj_set_str(obj, "msg", greeting);
                    let handle = ctx.pin_val(obj);
                    ctx.set_user_data(StoredObj(handle));

                    let read = ctx
                        .with_user_data::<StoredObj, _>(|stored| {
                            let live = ctx.get_val(stored.0);
                            let field = ctx.obj_get_str(live, "msg")?;
                            ctx.as_str(field)
                        })
                        .flatten();
                    (ctx.vm_id(), read)
                })
                .expect("with_ctx");
            (sid, cid, val)
        })
        .expect("with_session");

    assert_eq!(ctx_vm_id, session_vm_id);
    assert_eq!(read_back.as_deref(), Some("hi-from-userdata"));
}

/// A `new_once_local_fn` callback that calls itself re-entrantly must return `undefined` on the
/// inner call instead of panicking with `BorrowMutError`.
#[test]
fn new_once_local_fn_self_reentrancy_returns_undefined() {
    let options = ScriptOptions::new().setup(|host| {
        let ctx = host.ctx();
        let make = ctx.new_local_fn("makeOnce", |ctx, _| {
            let calls = Rc::new(Cell::new(0u32));
            let calls_in = calls.clone();
            let once = ctx.new_once_local_fn("once", move |ctx, args| {
                calls_in.set(calls_in.get() + 1);
                let self_fn = args.get(0);
                // Re-enter the same once-function from inside its own body.
                let inner = ctx.call_fn_val(self_fn, Val::UNDEFINED, &[self_fn])?;
                assert!(
                    inner.is_undefined(),
                    "re-entrant call must return undefined"
                );
                Ok(Val::num(calls_in.get() as f64))
            });
            Ok(once)
        });
        host.global("makeOnce", make);
        Ok(())
    });

    let src = r#"
module.exports = {
    run() {
        const f = makeOnce();
        const first = f(f);
        const second = f(f);
        return { first, second };
    },
};
"#;
    let script = Script::with_options("once_reenter", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let res = script.query("run", []).expect("run");
    assert_eq!(res.get("first").as_i64(), Some(1));
    assert_eq!(res.get("second"), &Data::Nil);
}

/// Synchronous render, `require`, and `query` errors preserve `init.js:<line>` stack traces,
/// and hostile `.stack` getters fall back cleanly without panicking.
#[test]
fn sync_errors_preserve_stack_traces_and_survive_hostile_stack_getter() {
    let src = r#"
const ui = require("@rune/ui");
function failRender() {
    throw new Error("sync-boom");
}
module.exports = {
    render() {
        failRender();
        return ui.box({});
    },
    hostile() {
        throw {
            get stack() {
                throw new Error("hostile-stack-getter");
            },
            toString() {
                return "hostile-obj";
            },
        };
    },
};
"#;
    let script = Script::new("sync_stack", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let _ = script.render_uncached::<()>("render", true);
    assert!(
        script
            .log()
            .iter()
            .any(|l| l.message.contains("sync-boom") && l.message.contains("init.js:")),
        "expected synchronous render error stack naming init.js:<line>, got {:?}",
        script.log()
    );

    let err = script.query("hostile", []).expect_err("hostile must throw");
    assert!(
        !err.message.is_empty(),
        "hostile stack getter should fall back cleanly to non-empty formatted message"
    );
}
/// Bootstrap-captured `JSON.parse` still loads `.json` modules even after global `JSON` is
/// overwritten with `null`, and `Templates` never caches mutable (non-frozen) style objects.
#[test]
fn json_global_null_still_loads_json_and_mutable_style_is_not_cached() {
    let sources = Sources::new().with("cfg.json", r#"{"val": 99}"#).with(
        "init.js",
        r#"
const ui = require("@rune/ui");
const cfg = require("@self/cfg.json");
const style = { w: 40, h: 20 };
module.exports = {
    render() {
        return ui.col({ w: 200, h: 200 }, [
            ui.box(style, { key: "target" }),
            ui.box({ key: "btn", w: 40, h: 20, onPress() { style.w = 120; } }),
        ]);
    },
    val() {
        return { val: cfg.val, jsonIsNull: JSON === null };
    },
};
"#,
    );
    let options = ScriptOptions::new().setup(|host| {
        // Overwrite global `JSON` with `null` before entry loads `@self/cfg.json`.
        host.global("JSON", Val::NULL);
        Ok(())
    });
    let script = Script::with_options("json_null_and_mutable_style", sources, options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let val = script.query("val", []).expect("val");
    assert_eq!(val.get("val").as_i64(), Some(99));
    assert_eq!(val.get("jsonIsNull"), &Data::Bool(true));

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (x1, _) = rt.find("target").expect("target 1");
    assert!(
        (x1 - 20.0).abs() < 0.5,
        "initial center x expected 20, got {x1}"
    );

    let (bx, by) = rt.find("btn").expect("btn");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    for _ in 0..60 {
        rt.frame(0.016);
    }
    let (x2, _) = rt.find("target").expect("target 2");
    assert!(
        (x2 - 60.0).abs() < 0.5,
        "mutable style object must not be cached in Templates (expected center x 60, got {x2})"
    );
}

/// `HostCtx::async_fn` creates native Promise-returning JS functions directly from any `&mut HostCtx`
/// (preserving `this`, variadic args, async resolve/reject, and immediate sync `Err(val)` rejection).
#[test]
fn host_ctx_async_fn_resolves_rejects_and_preserves_this() {
    let options = ScriptOptions::new().setup(|host| {
        let ctx = host.ctx();
        let api = ctx.new_object(3);
        let tag = ctx.new_str("api-obj");
        ctx.obj_set_str(api, "tag", tag);
        let add = ctx.async_fn("add", |ctx, args, done| {
            let this_tag = ctx
                .obj_get_str(args.this(), "tag")
                .and_then(|v| ctx.as_str(v))
                .unwrap_or_default();
            let a = args
                .get(0)
                .as_i64()
                .ok_or_else(|| ctx.type_error("a must be int"))?;
            let b = args.get(1).as_i64().unwrap_or(0);
            if a < 0 {
                done.reject("negative");
            } else {
                done.complete(format!("{this_tag}:{}", a + b));
            }
            Ok(())
        });
        ctx.obj_set_str(api, "add", add);
        host.global("API", api);
        Ok(())
    });

    let src = r#"
let okVal = null;
let failMsg = null;
let syncErr = null;
let lateVal = null;
module.exports = {
    run() {
        task.spawn(async () => {
            okVal = await API.add(20, 22);
            try {
                await API.add(-1, 5);
            } catch (e) {
                failMsg = e.message;
            }
            try {
                await API.add("bad", 1);
            } catch (e) {
                syncErr = e.message;
            }
            lateVal = await LATE_ASYNC(7);
        });
    },
    state() {
        return { okVal, failMsg, syncErr, lateVal };
    },
};
"#;
    let script = Script::with_options("async_fn_test", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Also prove `HostCtx::async_fn` works outside `setup` via `Script::with_ctx`.
    script
        .with_ctx(|ctx| {
            let late = ctx.async_fn("late", |_ctx, args, done| {
                let n = args.get(0).as_i64().unwrap_or(0);
                done.complete(n * 3);
                Ok(())
            });
            ctx.set_global("LATE_ASYNC", late);
        })
        .expect("with_ctx");

    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("run", []).expect("run");
    for step in 1..=6 {
        rt.frame(step as f64 * 0.016);
    }

    let st = rt.state.query("state", []).expect("state");
    assert_eq!(st.get("okVal").as_str(), Some("api-obj:42"));
    assert_eq!(st.get("failMsg").as_str(), Some("negative"));
    assert_eq!(st.get("syncErr").as_str(), Some("a must be int"));
    assert_eq!(st.get("lateVal").as_i64(), Some(21));
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
}

/// `HostCtx::new_array_from` builds inline and overflow arrays cleanly (also exercising `ValBuf`
/// overflow past 16 slots), and `with_user_data_or_default` lazily initializes per-VM state.
#[test]
fn host_ctx_new_array_from_and_with_user_data_or_default() {
    #[derive(Default)]
    struct Counter {
        hits: u32,
        labels: Vec<String>,
    }

    let script = Script::new(
        "array_and_userdata",
        Sources::single("module.exports = {};"),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let (empty_len, small_sum, big_len, big_last, hits_after_ctx) = script
        .with_ctx(|ctx| {
            let empty = ctx.new_array_from(&[]);
            let empty_len = ctx.array_len(empty);

            let small_items: Vec<Val> = (1..=4).map(Val::from).collect();
            let small = ctx.new_array_from(&small_items);
            let small_sum: i64 = (0..4)
                .filter_map(|i| ctx.array_get(small, i).and_then(Val::as_i64))
                .sum();

            // 24 heap-backed string Vals exceed the 16-slot inline ValBuf and exercise overflow.
            let big_items: Vec<Val> = (0..24).map(|i| ctx.new_str(&format!("item-{i}"))).collect();
            let big = ctx.new_array_from(&big_items);
            let big_len = ctx.array_len(big);
            let big_last = ctx.array_get(big, 23).and_then(|v| ctx.as_str(v));

            let first = ctx
                .with_user_data_or_default::<Counter, _>(|c| {
                    c.hits += 1;
                    c.labels.push("first".to_owned());
                    c.hits
                })
                .expect("first user_data_or_default");
            assert_eq!(first, 1);

            let second = ctx
                .with_user_data_or_default::<Counter, _>(|c| {
                    c.hits += 2;
                    c.labels.push("second".to_owned());
                    c.hits
                })
                .expect("second user_data_or_default");

            (empty_len, small_sum, big_len, big_last, second)
        })
        .expect("with_ctx");

    assert_eq!(empty_len, Some(0));
    assert_eq!(small_sum, 10);
    assert_eq!(big_len, Some(24));
    assert_eq!(big_last.as_deref(), Some("item-23"));
    assert_eq!(hits_after_ctx, 3);

    let labels = script
        .with_session(|s| {
            s.with_user_data_or_default::<Counter, _>(|c| {
                c.hits += 1;
                (c.hits, c.labels.clone())
            })
        })
        .flatten()
        .expect("session user_data_or_default");
    assert_eq!(labels.0, 4);
    assert_eq!(labels.1, vec!["first".to_owned(), "second".to_owned()]);
}

/// `HostCtx::async_fn` survives `delete Array.prototype[Symbol.iterator]` across 0, 1, 2, and 3+
/// arguments, settles dropped `Completer`s to `null` while unpinning the job, and propagates
/// `activeSpawn` cancellation across `await`.
#[test]
fn host_ctx_async_fn_tampered_iterator_dropped_completer_and_cancel_propagation() {
    let pending: std::rc::Rc<std::cell::RefCell<Option<crate::Completer>>> = std::rc::Rc::default();
    let pending_in = pending.clone();

    let options = ScriptOptions::new().setup(move |host| {
        let ctx = host.ctx();
        let sum = ctx.async_fn("sum", |_ctx, args, done| {
            let mut total = 0i64;
            for i in 0..args.len() {
                total += args.get(i).as_i64().unwrap_or(0);
            }
            done.complete(total);
            Ok(())
        });
        let drop_me = ctx.async_fn("dropMe", |_ctx, _args, done| {
            drop(done);
            Ok(())
        });
        let gate_ref = pending_in.clone();
        let gate = ctx.async_fn("gate", move |_ctx, _args, done| {
            *gate_ref.borrow_mut() = Some(done);
            Ok(())
        });
        host.global("SUM_ASYNC", sum);
        host.global("DROP_ASYNC", drop_me);
        host.global("GATE_ASYNC", gate);
        Ok(())
    });

    let src = r#"
delete Array.prototype[Symbol.iterator];
let results = null;
let dropped = "unset";
let afterWait = false;
let handle = null;

module.exports = {
    run() {
        task.spawn(async () => {
            const r0 = await SUM_ASYNC();
            const r1 = await SUM_ASYNC(5);
            const r2 = await SUM_ASYNC(5, 7);
            const r4 = await SUM_ASYNC(1, 2, 3, 4);
            results = [r0, r1, r2, r4];
            dropped = await DROP_ASYNC();
        });
        handle = task.spawn(async () => {
            await GATE_ASYNC();
            await task.wait(0.1);
            afterWait = true;
        });
    },
    cancelGateTask() {
        if (handle) task.cancel(handle);
    },
    state() {
        return { results, dropped, afterWait };
    },
};
"#;
    let script = Script::with_options("async_fn_regressions", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.state.call("run", []).expect("run");
    // Deliver SUM_ASYNC + DROP_ASYNC completions across frames.
    for step in 1..=6 {
        rt.frame(step as f64 * 0.016);
    }

    // Complete GATE_ASYNC so the spawned task resumes and enters `await task.wait(0.1)`.
    let gate_done = pending
        .borrow_mut()
        .take()
        .expect("GATE_ASYNC completer captured");
    gate_done.complete(true);
    rt.frame(0.11);

    // Cancel the spawned task while it is parked on the post-await `task.wait(0.1)`.
    rt.state.call("cancelGateTask", []).expect("cancelGateTask");
    rt.frame(0.5);
    rt.frame(0.6);

    let st = rt.state.query("state", []).expect("state");
    assert_eq!(
        st.get("results"),
        &Data::List(vec![0i64.into(), 5i64.into(), 12i64.into(), 10i64.into()]),
        "0/1/2/4-arg async_fn calls must all succeed without Array.prototype[Symbol.iterator]"
    );
    assert_eq!(
        st.get("dropped"),
        &Data::Nil,
        "dropped Completer must resolve Promise with null"
    );
    assert_eq!(
        st.get("afterWait"),
        &Data::Bool(false),
        "task.cancel must propagate through await of HostCtx::async_fn and cancel child task.wait"
    );

    // Verify no leaked jobs or parked timers remain in Sched.
    let (parked, jobs) = rt
        .state
        .with_ctx(|ctx| {
            ctx.with_user_data::<crate::task::Sched, _>(|s| (s.parked_len(), s.jobs_len()))
        })
        .flatten()
        .expect("sched");
    assert_eq!(
        parked, 0,
        "cancelled child wait should be removed from Sched"
    );
    assert_eq!(
        jobs, 0,
        "all settled/dropped async jobs should be unpinned from Sched"
    );
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
}

#[test]
fn compile_parallel_matches_sequential_and_reports_deterministic_errors() {
    let mut sources = Sources::new()
        .with(
            "init.js",
            r#"
const a = require("./m01");
const b = require("./m06");
const data = require("./data.json");
module.exports = { sum() { return a.val + b.val + data.base; } };
"#,
        )
        .with("data.json", r#"{"base": 100}"#);
    for i in 1..=12 {
        sources.insert(
            format!("m{i:02}.js"),
            format!("module.exports = {{ val: {} }};", i * 10),
        );
    }

    let compiled = sources.compile_parallel().expect("parallel compile");
    assert_eq!(compiled.compiled_module_count(), 13);
    assert_eq!(compiled.entry(), "init.js");

    let script = Script::with_compiled(
        "par_ok",
        sources.clone(),
        compiled.clone(),
        ScriptOptions::new(),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(script.query("sum", []).expect("sum"), Data::from(170));

    // Reuse unchanged modules via compile_parallel_from.
    let updated = sources.with("m06.js", "module.exports = { val: 600 };");
    let recompiled = updated
        .compile_parallel_from(&compiled)
        .expect("parallel incremental compile");
    let script2 = Script::with_compiled("par_inc", updated, recompiled, ScriptOptions::new());
    assert_eq!(script2.query("sum", []).expect("sum2"), Data::from(710));

    // Multiple syntax errors must deterministically report the first sorted path.
    let broken = Sources::new()
        .with("init.js", "module.exports = {};")
        .with("b_bad.js", "const x = ;")
        .with("a_bad.js", "const y = ;")
        .with("c_ok.js", "module.exports = 1;");
    let err = broken
        .compile_parallel()
        .expect_err("broken bundle must fail");
    assert_eq!(err.kind, crate::ErrorKind::Syntax);
    assert!(
        err.message.starts_with("a_bad.js:"),
        "expected deterministic first sorted error `a_bad.js:`, got: {}",
        err.message
    );
}

#[test]
fn compile_lazy_defers_unused_modules_and_shares_compiled_slots_across_halves() {
    let mut sources = Sources::new()
        .with(
            "app.js",
            r#"
const shared = require("./shared");
module.exports = { value() { return shared.tag + ":app"; } };
"#,
        )
        .with(
            "init.js",
            r#"
const shared = require("./shared");
const uiOnly = require("./ui_only");
module.exports = { value() { return shared.tag + ":" + uiOnly.label; } };
"#,
        )
        .with("shared.js", r#"module.exports = { tag: "ok" };"#)
        .with("ui_only.js", r#"module.exports = { label: "win" };"#)
        .with("broken_unused.js", "const neverCompiled = ;");
    for i in 0..8 {
        sources.insert(
            format!("unused_{i}.js"),
            format!("module.exports = {{ n: {i} }};"),
        );
    }

    // Starting with app.js compiles ONLY app.js up front.
    let shared_bundle = sources
        .clone()
        .entry("app.js")
        .compile_lazy()
        .expect("lazy compile");
    assert_eq!(shared_bundle.compiled_module_count(), 1);

    // Pass sources with default entry ("init.js") while compiled targets "app.js":
    // Script::with_compiled must align stored sources.entry_path() to compiled.entry().
    let app_script = Script::with_compiled(
        "two_half@app",
        sources.clone(),
        shared_bundle.clone(),
        ScriptOptions::new().with_ui(false),
    );
    assert!(
        app_script.error().is_none(),
        "app: {:?}",
        app_script.error()
    );
    assert_eq!(app_script.sources().entry_path(), "app.js");
    assert_eq!(
        app_script.query("value", []).expect("app value"),
        Data::from("ok:app")
    );
    // Only app.js + shared.js compiled; init.js, ui_only.js, broken_unused.js, and unused_* stayed uncompiled!
    assert_eq!(shared_bundle.compiled_module_count(), 2);

    // Window half shares the exact same Arc bundle via with_entry("init.js")!
    let win_compiled = shared_bundle
        .with_entry("init.js")
        .expect("with_entry init.js");
    assert_eq!(shared_bundle.compiled_module_count(), 3);

    let win_script = Script::with_compiled(
        "two_half",
        sources.clone(),
        win_compiled,
        ScriptOptions::new(),
    );
    assert!(
        win_script.error().is_none(),
        "win: {:?}",
        win_script.error()
    );
    assert_eq!(
        win_script.query("value", []).expect("win value"),
        Data::from("ok:win")
    );
    // Now app.js, shared.js, init.js, ui_only.js are compiled (4 total); unused files still untouched!
    assert_eq!(shared_bundle.compiled_module_count(), 4);

    // Requiring a broken lazy module reports a clean runtime error without panicking.
    let require_broken = Sources::new()
        .with(
            "init.js",
            r#"module.exports = { load() { return require("./bad"); } };"#,
        )
        .with("bad.js", "const broken = ;");
    let lazy_broken = require_broken.compile_lazy().expect("entry compiles");
    assert_eq!(lazy_broken.compiled_module_count(), 1);
    let broken_script = Script::with_compiled(
        "lazy_broken",
        require_broken,
        lazy_broken,
        ScriptOptions::new().with_ui(false),
    );
    let err = broken_script
        .query("load", [])
        .expect_err("broken lazy require must fail");
    assert!(
        err.message.contains("bad.js"),
        "expected bad.js in error: {}",
        err.message
    );
}

#[test]
fn with_ui_false_skips_ui_registration_while_supporting_host_modules_and_queries() {
    let options = ScriptOptions::new().with_ui(false).setup(|host| {
        let ctx = host.ctx();
        let obj = ctx.new_object(1);
        let answer = Val::from(42);
        ctx.obj_set_str(obj, "answer", answer);
        host.register_module("@app/headless", obj);
        Ok(())
    });

    let src = r#"
const h = require("@app/headless");
const sig = require("@rune/signal").new();
let uiMissing = false;
try {
    require("@rune/ui");
} catch (_) {
    uiMissing = true;
}
module.exports = {
    check() {
        return {
            answer: h.answer,
            uiMissing,
            noJsx: typeof __rune_jsx === "undefined",
            noFrag: typeof __rune_frag === "undefined",
            hasSig: typeof sig.Fire === "function",
        };
    },
    render() {
        return null;
    },
};
"#;
    let script = Script::with_options("headless_vm", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let res = script.query("check", []).expect("check");
    assert_eq!(res.get("answer").as_i64(), Some(42));
    assert_eq!(res.get("uiMissing").as_bool(), Some(true));
    assert_eq!(res.get("noJsx").as_bool(), Some(true));
    assert_eq!(res.get("noFrag").as_bool(), Some(true));
    assert_eq!(res.get("hasSig").as_bool(), Some(true));

    // Attempting to render a UI-disabled script returns an error cleanly instead of panicking.
    let module = script.module().expect("module");
    let render_fn = script
        .with_ctx(|ctx| module.get_fn(ctx, "render"))
        .flatten()
        .expect("render fn");
    let err = script
        .try_render_fn::<()>(false, &render_fn, &[])
        .err()
        .expect("render on with_ui(false) must error");
    assert_eq!(err.kind, crate::ErrorKind::Missing);
}

#[test]
fn memory_stays_accurate_across_renders_gc_step_and_measure_memory() {
    let src = r#"
const ui = require("@rune/ui");
let stash = [];
module.exports = {
    render() {
        return ui.box({ w: "full" }, [ui.text("ok")]);
    },
    grow() {
        for (let i = 0; i < 2000; i += 1) {
            stash.push({ i, s: "data-" + i + "-" + "z".repeat(48) });
        }
    },
    clear() {
        stash = [];
    },
};
"#;
    let script = Script::new("mem_accuracy", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _ = script.render_uncached::<()>("render", false);
    let m1 = script.memory();
    let m2 = script.memory();
    assert!(m1 > 0);
    assert_eq!(
        m1, m2,
        "idle repeated memory() reads should return cached value"
    );

    script.query("grow", []).expect("grow");
    let _ = script.render_uncached::<()>("render", false);
    let peak = script.memory();
    let measured = script
        .with_session(|s| {
            s.gc_step();
            s.measure_memory()
        })
        .expect("session");
    assert!(
        peak > m1 + 50_000,
        "memory() must reflect growth without gc_step walking heap (m1={m1}, peak={peak})"
    );
    assert!(
        measured > m1 + 50_000,
        "measure_memory() must match grown heap (measured={measured})"
    );

    script.query("clear", []).expect("clear");
    script.collect_garbage();
    let after = script.memory();
    assert!(
        after < peak / 2,
        "collect_garbage must refresh cached memory (peak={peak}, after={after})"
    );
}

/// `HostCtx::with_str` borrows ASCII and UTF-8 strings directly, converts unpaired surrogates to
/// U+FFFD, and returns `None` without invoking the closure for non-strings.
#[test]
fn host_ctx_with_str_ascii_utf8_surrogate_and_non_strings() {
    let src = r#"
module.exports = {
    surrogate() {
        return "a\uD800b";
    },
};
"#;
    let script = Script::new("with_str_test", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let module = script.module().expect("module");
    script
        .with_ctx(|ctx| {
            let ascii = ctx.new_str("hello-ascii");
            assert_eq!(ctx.with_str(ascii, |s| s.len()), Some(11));
            assert_eq!(
                ctx.with_str(ascii, str::to_owned).as_deref(),
                Some("hello-ascii")
            );

            let utf8 = ctx.new_str("héllo 🚀");
            assert_eq!(
                ctx.with_str(utf8, str::to_owned).as_deref(),
                Some("héllo 🚀")
            );

            let surr_fn = module.get_fn(ctx, "surrogate").expect("surrogate fn");
            let surr_val = ctx
                .call_fn_val(surr_fn.val(ctx), Val::UNDEFINED, &[])
                .expect("surrogate call");
            assert_eq!(
                ctx.with_str(surr_val, str::to_owned).as_deref(),
                Some("a\u{FFFD}b")
            );

            let obj = ctx.new_object(0);
            let arr = ctx.new_array(0);
            let mut called = false;
            for non_str in [
                Val::UNDEFINED,
                Val::NULL,
                Val::bool(true),
                Val::num(7.0),
                obj,
                arr,
            ] {
                let res = ctx.with_str(non_str, |_| {
                    called = true;
                });
                assert!(res.is_none(), "expected None for non-string {non_str:?}");
            }
            assert!(!called, "closure must not run for non-string values");
        })
        .expect("with_ctx");
}

/// `HostCtx::array_push` appends natively in O(1) onto dense arrays, ignores non-arrays, and
/// leaves frozen arrays unmodified without faulting the VM.
#[test]
fn host_ctx_array_push_dense_frozen_and_non_array() {
    let src = r#"
module.exports = {
    inspect(arr) {
        return { len: arr.length, first: arr[0], second: arr[1], third: arr[2].tag };
    },
};
"#;
    let script = Script::new("array_push_test", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let module = script.module().expect("module");
    script
        .with_ctx(|ctx| {
            let arr = ctx.new_array(0);
            let s = ctx.new_str("two");
            let obj = ctx.new_object(1);
            let tag = ctx.new_str("three");
            ctx.obj_set_str(obj, "tag", tag);

            ctx.array_push(arr, Val::num(1.0));
            ctx.array_push(arr, s);
            ctx.array_push(arr, obj);

            assert_eq!(ctx.array_len(arr), Some(3));
            assert_eq!(ctx.array_get(arr, 0).and_then(Val::as_i64), Some(1));
            assert_eq!(
                ctx.array_get(arr, 1)
                    .and_then(|v| ctx.with_str(v, str::to_owned))
                    .as_deref(),
                Some("two")
            );

            let inspect = module.get_fn(ctx, "inspect").expect("inspect fn");
            let res = ctx
                .call_fn_val(inspect.val(ctx), Val::UNDEFINED, &[arr])
                .expect("inspect call");
            assert_eq!(ctx.obj_get_str(res, "len").and_then(Val::as_i64), Some(3));
            assert_eq!(ctx.obj_get_str(res, "first").and_then(Val::as_i64), Some(1));
            assert_eq!(
                ctx.obj_get_str(res, "second")
                    .and_then(|v| ctx.with_str(v, str::to_owned))
                    .as_deref(),
                Some("two")
            );
            assert_eq!(
                ctx.obj_get_str(res, "third")
                    .and_then(|v| ctx.with_str(v, str::to_owned))
                    .as_deref(),
                Some("three")
            );

            // Freezing the array prevents further pushes without making the VM fatal.
            assert!(ctx.obj_freeze(arr));
            ctx.array_push(arr, Val::num(4.0));
            assert_eq!(ctx.array_len(arr), Some(3));
            assert!(!ctx.is_fatal());

            // Non-arrays are safely ignored.
            ctx.array_push(obj, Val::num(9.0));
            ctx.array_push(Val::num(5.0), Val::num(9.0));
            assert!(ctx.obj_get_str(obj, "0").is_none());
        })
        .expect("with_ctx");
}

/// `HostCtx::obj_freeze` returns `false` for primitives and non-empty typed arrays, freezes plain
/// objects and arrays natively even when `Object.freeze` is tampered, and causes strict JS writes
/// to throw `TypeError`.
#[test]
fn host_ctx_obj_freeze_primitives_typed_arrays_and_strict_write_rejection() {
    let src = r#"
Object.freeze = () => { throw new Error("tampered Object.freeze"); };
module.exports = {
    tryMutateObj(o) {
        "use strict";
        try {
            o.x = 99;
            return "mutated";
        } catch (e) {
            return e.name;
        }
    },
    tryPushArr(a) {
        "use strict";
        try {
            a.push(4);
            return "mutated";
        } catch (e) {
            return e.name;
        }
    },
};
"#;
    let script = Script::new("obj_freeze_test", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let module = script.module().expect("module");
    script
        .with_ctx(|ctx| {
            // Primitives return false and are not reported as frozen.
            let s = ctx.new_str("hello");
            for prim in [
                Val::UNDEFINED,
                Val::NULL,
                Val::bool(false),
                Val::num(3.0),
                s,
            ] {
                assert!(!ctx.obj_freeze(prim), "primitive {prim:?} must not freeze");
                assert!(!ctx.obj_is_frozen(prim));
            }

            // Non-empty typed arrays cannot be frozen per ECMAScript spec.
            let bytes = ctx.new_bytes(&[1, 2, 3]);
            assert!(
                !ctx.obj_freeze(bytes),
                "non-empty typed array must return false from obj_freeze"
            );
            assert!(!ctx.obj_is_frozen(bytes));

            // Plain object freezes in place; strict write throws TypeError.
            let obj = ctx.new_object(1);
            ctx.obj_set_str(obj, "x", Val::num(1.0));
            assert!(!ctx.obj_is_frozen(obj));
            assert!(ctx.obj_freeze(obj));
            assert!(ctx.obj_is_frozen(obj));

            let try_obj = module.get_fn(ctx, "tryMutateObj").expect("tryMutateObj");
            let obj_err = ctx
                .call_fn_val(try_obj.val(ctx), Val::UNDEFINED, &[obj])
                .expect("tryMutateObj call");
            assert_eq!(
                ctx.with_str(obj_err, str::to_owned).as_deref(),
                Some("TypeError")
            );
            assert_eq!(ctx.obj_get_str(obj, "x").and_then(Val::as_i64), Some(1));

            // Array freezes in place; strict push throws TypeError.
            let arr = ctx.new_array_from(&[Val::num(1.0), Val::num(2.0)]);
            assert!(!ctx.obj_is_frozen(arr));
            assert!(ctx.obj_freeze(arr));
            assert!(ctx.obj_is_frozen(arr));

            let try_arr = module.get_fn(ctx, "tryPushArr").expect("tryPushArr");
            let arr_err = ctx
                .call_fn_val(try_arr.val(ctx), Val::UNDEFINED, &[arr])
                .expect("tryPushArr call");
            assert_eq!(
                ctx.with_str(arr_err, str::to_owned).as_deref(),
                Some("TypeError")
            );
            assert_eq!(ctx.array_len(arr), Some(2));
        })
        .expect("with_ctx");
}

/// Multiple VMs booting from the shared prelude `BootImage` stay completely isolated:
/// prototype/global mutations, timers, `console` host hooks, and disposal `AbortSignal`s in one
/// VM never leak into another, and the one-shot `__rune_prelude_bind` hook is cleared before user
/// code runs.
#[test]
fn prelude_boot_image_isolates_globals_prototypes_timers_logs_and_dispose() {
    let src = r#"
let fired = 0;
let disposed = false;
task.signal.addEventListener("abort", () => {
    disposed = true;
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
        return { id, aborted: c.signal.aborted, bindType: typeof __rune_prelude_bind };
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
            bindType: typeof __rune_prelude_bind,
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

    // Boot two VMs with distinct Limits so both share the underlying BootImage cache.
    let vm1 = Script::with_options(
        "boot_iso_1",
        Sources::single(src),
        ScriptOptions::new()
            .memory_limit(16 * 1024 * 1024)
            .time_limit(std::time::Duration::from_millis(200)),
    );
    let vm2 = Script::with_options(
        "boot_iso_2",
        Sources::single(src),
        ScriptOptions::new()
            .memory_limit(32 * 1024 * 1024)
            .time_limit(std::time::Duration::from_millis(300)),
    );
    assert!(vm1.error().is_none(), "vm1 start: {:?}", vm1.error());
    assert!(vm2.error().is_none(), "vm2 start: {:?}", vm2.error());

    let p1 = vm1.query("pollute", []).expect("vm1 pollute");
    let vm1_timer = p1.get("id").as_i64().expect("vm1 timer id");
    assert_eq!(p1.get("aborted"), &Data::Bool(true));
    assert_eq!(p1.get("bindType").as_str(), Some("undefined"));

    let p2 = vm2
        .query("inspect", [Data::from(vm1_timer)])
        .expect("vm2 inspect");
    assert_eq!(p2.get("ctrlProtoFoo").as_str(), Some("undefined"));
    assert_eq!(p2.get("sigProtoBar").as_str(), Some("undefined"));
    assert_eq!(p2.get("taskLeaked").as_str(), Some("undefined"));
    assert_eq!(p2.get("consoleLeaked").as_str(), Some("undefined"));
    assert_eq!(p2.get("bindType").as_str(), Some("undefined"));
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

    // Reloading VM 1 aborts VM 1's disposal signal without touching VM 2.
    rt1.state
        .reload(Sources::single("module.exports = {};"))
        .expect("vm1 reload");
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
}
