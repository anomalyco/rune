//! Optional-node return contract and bounded absent-render memo cache for `Script::render_fn`,
//! `Script::render_fn_with`, `Script::try_render_fn`, and `Script::try_render_fn_with`.

use crate::{Data, JsFn, Script, Sources};

fn export(script: &Script, name: &str) -> JsFn {
    let module = script.module().expect("running");
    let name = name.to_owned();
    script
        .with_ctx(move |ctx| module.get_fn(ctx, &name))
        .flatten()
        .expect("exported")
}

#[test]
fn try_render_fn_distinguishes_nullish_empty_fragment_node_and_errors() {
    let sources = Sources::new().with(
        "init.jsx",
        r#"
const ui = require("@rune/ui");
module.exports = {
    retNull() { return null; },
    retUndef() { return undefined; },
    retImplicitUndef() {},
    retEmptyFrag() { return <></>; },
    retFilteredFrag() { return <>{false && <text>no</text>}{null}{undefined}</>; },
    retManualEmptyFrag() { return ui.h(ui.Fragment, null); },
    retEmptyArray() { return []; },
    retFilteredArray() { return [null, undefined, false]; },
    retNode(view, label) { return <text key="node">{label}</text>; },
    retSingleFrag() { return <><text key="sf">one</text></>; },
    retMultiFrag() { return <><text key="mf1">a</text><text key="mf2">b</text></>; },
    retFalse() { return false; },
    retTrue() { return true; },
    retNum() { return 42; },
    retStr() { return "oops"; },
    retObj() { return {}; },
    retThrow() { throw new Error("kaboom"); },
};
"#,
    );
    let script = Script::new("opt_uncached", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    for name in ["retNull", "retUndef", "retImplicitUndef"] {
        let f = export(&script, name);
        let got = script
            .try_render_fn::<()>(false, &f, &[])
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(got.is_none(), "{name} must yield Ok(None)");
    }

    for name in [
        "retEmptyFrag",
        "retFilteredFrag",
        "retManualEmptyFrag",
        "retEmptyArray",
        "retFilteredArray",
        "retSingleFrag",
        "retMultiFrag",
    ] {
        let f = export(&script, name);
        let got = script
            .try_render_fn::<()>(false, &f, &[])
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(got.is_some(), "{name} must yield Ok(Some(_))");
    }

    let node_fn = export(&script, "retNode");
    assert!(
        script
            .try_render_fn_with::<()>(false, &node_fn, |ctx| vec![ctx.new_str("hi")])
            .expect("try_render_fn_with ok")
            .is_some()
    );

    for (name, ty) in [
        ("retFalse", "boolean"),
        ("retTrue", "boolean"),
        ("retNum", "number"),
        ("retStr", "string"),
        ("retObj", "object"),
    ] {
        let f = export(&script, name);
        let err = script
            .try_render_fn::<()>(false, &f, &[])
            .err()
            .unwrap_or_else(|| panic!("{name} must fail"));
        assert!(
            err.message
                .contains(&format!("must return a ui node, not a {ty}")),
            "{name}: unexpected message {:?}",
            err.message
        );
    }

    let throw_fn = export(&script, "retThrow");
    let err = script
        .try_render_fn::<()>(false, &throw_fn, &[])
        .err()
        .expect("throw must fail");
    assert!(err.message.contains("kaboom"), "message: {}", err.message);
}

#[test]
fn render_fn_caches_none_and_some_and_transitions_cleanly() {
    use rune::{Cx, Env, Runtime, col, el};
    use std::cell::RefCell;
    use std::rc::Rc;

    let sources = Sources::new().with(
        "init.jsx",
        r#"
let calls = 0;
module.exports = {
    slot(view, mode) {
        calls += 1;
        if (mode === "null") return null;
        if (mode === "undef") return undefined;
        if (mode === "empty-frag") return <></>;
        if (mode === "node") return <text key="slot-txt">{view.dark ? "dark" : "light"}:{view.reducedMotion ? "rm" : "full"}</text>;
        if (mode === "throw") throw new Error("slot-boom");
        return false;
    },
    calls() { return calls; },
};
"#,
    );
    let script = Script::new("opt_cached", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let slot_fn = export(&script, "slot");

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Seen {
        None,
        Some,
        Err,
    }
    struct Host {
        script: Script,
        slot_fn: JsFn,
        version: u64,
        dark: bool,
        mode: &'static str,
        last: Rc<RefCell<Option<Seen>>>,
    }
    let last = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        Host {
            script,
            slot_fn,
            version: 1,
            dark: false,
            mode: "null",
            last: last.clone(),
        },
        |s: &Host, _: &mut Cx<Host>| {
            let res = s.script.render_fn::<Host>(
                "slot:header",
                s.version,
                s.dark,
                &s.slot_fn,
                &[Data::from(s.mode)],
            );
            match res {
                Ok(None) => {
                    *s.last.borrow_mut() = Some(Seen::None);
                    col().size(200.0, 80.0).child(el().key("absent-marker"))
                }
                Ok(Some(node)) => {
                    *s.last.borrow_mut() = Some(Seen::Some);
                    col().size(200.0, 80.0).child(node)
                }
                Err(err) => {
                    *s.last.borrow_mut() = Some(Seen::Err);
                    col()
                        .size(200.0, 80.0)
                        .child(s.script.error_card::<Host>(&err, s.dark))
                }
            }
        },
        (200.0, 80.0),
        Env::new(false, 1.0),
    );
    let calls = |rt: &Runtime<Host>| {
        rt.state
            .script
            .query("calls", [])
            .unwrap()
            .as_i64()
            .unwrap()
    };

    // 1. null -> Ok(None), miss then cache hit.
    rt.frame(0.0);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(calls(&rt), 1);
    rt.update(|_, _| {});
    rt.frame(0.016);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(calls(&rt), 1, "Ok(None) must hit memo without entering VM");

    // 2. None -> Some (empty JSX fragment), miss then hit.
    rt.update(|s, _| {
        s.version = 2;
        s.mode = "empty-frag";
    });
    rt.frame(0.032);
    assert_eq!(*last.borrow(), Some(Seen::Some));
    assert_eq!(calls(&rt), 2);
    rt.update(|_, _| {});
    rt.frame(0.048);
    assert_eq!(*last.borrow(), Some(Seen::Some));
    assert_eq!(calls(&rt), 2, "empty fragment Ok(Some) must hit memo");

    // 3. Some (empty) -> Some (real node), miss then hit.
    rt.update(|s, _| {
        s.version = 3;
        s.mode = "node";
    });
    rt.frame(0.064);
    assert_eq!(*last.borrow(), Some(Seen::Some));
    assert_eq!(calls(&rt), 3);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("light:full"))
    );
    rt.update(|_, _| {});
    rt.frame(0.080);
    assert_eq!(*last.borrow(), Some(Seen::Some));
    assert_eq!(calls(&rt), 3, "real node Ok(Some) must hit memo");

    // 4. Some -> None (undefined), miss then hit; survives collect_garbage().
    rt.update(|s, _| {
        s.version = 4;
        s.mode = "undef";
    });
    rt.frame(0.096);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(calls(&rt), 4);
    rt.state.script.collect_garbage();
    rt.update(|_, _| {});
    rt.frame(0.112);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(
        calls(&rt),
        4,
        "collect_garbage must preserve live Ok(None) cache hits"
    );

    // 5. dark / reduced_motion / palette changes invalidate cached Ok(None).
    rt.update(|s, _| s.dark = true);
    rt.frame(0.128);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(calls(&rt), 5, "dark flip must invalidate cached Ok(None)");

    rt.update(|s, _| s.script.set_reduced_motion(true));
    rt.frame(0.144);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(
        calls(&rt),
        6,
        "reduced_motion must invalidate cached Ok(None)"
    );

    rt.update(|s, _| s.script.set_palette(crate::default_palette()));
    rt.frame(0.160);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(calls(&rt), 7, "set_palette must invalidate cached Ok(None)");

    // 6. Thrown error returns Err, renders via error_card, and is never cached.
    rt.update(|s, _| {
        s.version = 5;
        s.mode = "throw";
    });
    rt.frame(0.176);
    assert_eq!(*last.borrow(), Some(Seen::Err));
    assert_eq!(calls(&rt), 8);
    assert!(
        rt.elements()
            .iter()
            .filter_map(|e| e.text.as_deref())
            .any(|t| t.contains("slot-boom")),
        "error_card should render thrown error message"
    );
    rt.update(|_, _| {});
    rt.frame(0.192);
    assert_eq!(*last.borrow(), Some(Seen::Err));
    assert_eq!(calls(&rt), 9, "Err must not cache a dummy placeholder");

    // 7. Recovery after error back to real node, then back to null.
    rt.update(|s, _| s.mode = "node");
    rt.frame(0.208);
    assert_eq!(*last.borrow(), Some(Seen::Some));
    assert_eq!(calls(&rt), 10);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("dark:rm"))
    );

    rt.update(|s, _| {
        s.version = 6;
        s.mode = "null";
    });
    rt.frame(0.224);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(calls(&rt), 11);
    rt.update(|_, _| {});
    rt.frame(0.240);
    assert_eq!(*last.borrow(), Some(Seen::None));
    assert_eq!(calls(&rt), 11);
}

#[test]
fn render_fn_tagged_windows_and_ready_checks_and_absent_cache_bounds() {
    use rune::{Cx, Env, Runtime, col, el};
    use std::cell::Cell;
    use std::rc::Rc;

    let src = r#"
const ui = require("@rune/ui");
let flip = false;
let siblingCalls = 0;
let slotCalls = 0;
module.exports = {
    shared(view, show) {
        slotCalls += 1;
        return show ? ui.text("visible") : null;
    },
    sibling() {
        siblingCalls += 1;
        return ui.text("sib");
    },
    flips() {
        slotCalls += 1;
        return flip ? ui.text("now-present") : null;
    },
    setFlip(v) { flip = v; },
    counts() { return { slot: slotCalls, sib: siblingCalls }; },
};
"#;
    let script = Script::new("opt_bounds", Sources::single(src));
    let shared_fn = export(&script, "shared");
    let sibling_fn = export(&script, "sibling");
    let flips_fn = export(&script, "flips");

    // Pre-flight errors (failed script, stale pre-reload JsFn, with_ui(false)) never cache.
    let no_ui = Script::with_options(
        "no_ui_memo",
        Sources::single("module.exports = { f() { return null; } };"),
        crate::ScriptOptions::new().with_ui(false),
    );
    let no_ui_fn = export(&no_ui, "f");
    for _ in 0..2 {
        let err = no_ui
            .render_fn::<()>("s", 1, false, &no_ui_fn, &[])
            .err()
            .expect("with_ui(false) must error");
        assert_eq!(err.kind, crate::ErrorKind::Missing);
    }
    assert_eq!(no_ui.metrics().renders, 0);

    let reloaded = Script::new(
        "reloaded_memo",
        Sources::single("module.exports = { f() { return null; } };"),
    );
    let stale_fn = export(&reloaded, "f");
    reloaded
        .reload(Sources::single(
            "module.exports = { f() { return null; } };",
        ))
        .expect("reload");
    let err = reloaded
        .render_fn::<()>("s", 1, false, &stale_fn, &[])
        .err()
        .expect("stale JsFn must error");
    assert_eq!(err.kind, crate::ErrorKind::Missing);
    assert_eq!(reloaded.metrics().renders, 0);

    // Same surface id under two event tags: one None, one Some, both cached independently.
    struct Host {
        script: Script,
        shared_fn: JsFn,
        sibling_fn: JsFn,
        flips_fn: JsFn,
        slot_ver: u64,
        dyn_count: usize,
        w1_some: Rc<Cell<bool>>,
        w2_some: Rc<Cell<bool>>,
        flip_some: Rc<Cell<bool>>,
    }
    let w1_some = Rc::new(Cell::new(true));
    let w2_some = Rc::new(Cell::new(false));
    let flip_some = Rc::new(Cell::new(true));
    let mut rt = Runtime::new(
        Host {
            script,
            shared_fn,
            sibling_fn,
            flips_fn,
            slot_ver: 1,
            dyn_count: 0,
            w1_some: w1_some.clone(),
            w2_some: w2_some.clone(),
            flip_some: flip_some.clone(),
        },
        |s: &Host, _: &mut Cx<Host>| {
            let r1 = s
                .script
                .with_event_tag(1, || {
                    s.script.render_fn_with::<Host>(
                        "shared",
                        s.slot_ver,
                        false,
                        &s.shared_fn,
                        |_| vec![crate::Val::bool(false)],
                    )
                })
                .expect("tag 1 ok");
            let r2 = s
                .script
                .with_event_tag(2, || {
                    s.script
                        .render_fn_with::<Host>("shared", 1, false, &s.shared_fn, |_| {
                            vec![crate::Val::bool(true)]
                        })
                })
                .expect("tag 2 ok");
            let sib = s
                .script
                .render_fn::<Host>("sibling", 1, false, &s.sibling_fn, &[])
                .expect("sib ok")
                .expect("sib present");
            let fl = s
                .script
                .render_fn::<Host>("flips", 1, false, &s.flips_fn, &[])
                .expect("flips ok");
            for i in 0..s.dyn_count {
                let id = format!("dyn:{i}");
                let d = s
                    .script
                    .render_fn::<Host>(&id, 1, false, &s.shared_fn, &[Data::Bool(false)])
                    .expect("dyn ok");
                assert!(d.is_none(), "dyn surface {id} must stay None");
            }
            s.w1_some.set(r1.is_some());
            s.w2_some.set(r2.is_some());
            s.flip_some.set(fl.is_some());
            col()
                .size(200.0, 100.0)
                .child(r1.unwrap_or_else(el))
                .child(r2.unwrap_or_else(el))
                .child(sib)
                .child(fl.unwrap_or_else(el))
        },
        (200.0, 100.0),
        Env::new(false, 1.0),
    );
    let counts = |rt: &Runtime<Host>| {
        let m = rt.state.script.query("counts", []).unwrap();
        (
            m.get("slot").as_i64().unwrap(),
            m.get("sib").as_i64().unwrap(),
        )
    };

    rt.frame(0.0);
    assert!(!w1_some.get());
    assert!(w2_some.get());
    assert!(!flip_some.get());
    assert_eq!(counts(&rt), (3, 1));

    rt.update(|_, _| {});
    rt.frame(0.016);
    assert!(!w1_some.get());
    assert!(w2_some.get());
    assert!(!flip_some.get());
    assert_eq!(
        counts(&rt),
        (3, 1),
        "tagged None and Some must both stay cached"
    );

    // Flipping an unversioned surface from None -> Some across an Env scale change succeeds cleanly.
    rt.state
        .script
        .query("setFlip", [Data::Bool(true)])
        .unwrap();
    rt.set_viewport((200.0, 100.0), 2.0);
    rt.frame(0.032);
    assert!(
        flip_some.get(),
        "env-triggered miss returning Some must not read stale None"
    );
    let (_, sib_after_scale) = counts(&rt);

    // Exceeding the per-surface cap (64 absent versions) must NOT invalidate the sibling memo.
    for v in 2..=70u64 {
        rt.update(|s, _| s.slot_ver = v);
        rt.frame(0.032 + v as f64 * 0.001);
        assert!(!w1_some.get());
    }
    assert_eq!(
        counts(&rt).1,
        sib_after_scale,
        "per-surface absent cap must not invalidate sibling surface memos"
    );

    // Exceeding the script-wide cap (256 distinct absent surfaces) clears and bumps salt cleanly
    // so no cached placeholder is ever misclassified as Some.
    rt.update(|s, _| s.dyn_count = 260);
    rt.frame(1.0);
    assert!(!w1_some.get());
    assert!(w2_some.get());
    rt.update(|_, _| {});
    rt.frame(1.016);
    assert!(!w1_some.get());
    assert!(w2_some.get());
}
