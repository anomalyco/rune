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
