//! Unit tests for zero-allocation 47-bit inline [`Val::Token`] UI element handles (bit 47 reserved).

#[cfg(feature = "compiler")]
use std::cell::RefCell;
#[cfg(feature = "compiler")]
use std::rc::Rc;

use super::{
    Arena, GEN_BITS, GEN_MASK, MAX_HANDLE, SLOT_BITS, next_generation, unwrap_handle, wrap_handle,
};
use crate::bridge::Val;
#[cfg(feature = "compiler")]
use crate::{Data, HostNode, LogLevel, Script, ScriptOptions, Sources};

fn expect_take_err(res: Result<rune::El, String>, label: &str) -> String {
    match res {
        Ok(_) => panic!("expected Err for {label}, got Ok(El)"),
        Err(err) => err,
    }
}

#[test]
fn token_handle_47bit_packing_namespace_wrap_and_stale_rejection() {
    assert_eq!(GEN_BITS + SLOT_BITS, 47);
    assert_eq!(MAX_HANDLE, Val::MAX_UI_HANDLE);
    assert_eq!(Val::MAX_TOKEN, (1u64 << 47) - 1);
    assert_eq!(Val::UI_TOKEN_BIT | MAX_HANDLE, psychoscript::TOKEN_MASK);

    // Generation counter wraps cleanly within 27 bits and skips 0.
    assert_eq!(next_generation(0), 1);
    assert_eq!(next_generation(1), 2);
    assert_eq!(next_generation(GEN_MASK - 1), GEN_MASK);
    assert_eq!(next_generation(GEN_MASK), 1);

    // Non-token values never unwrap as UI handles.
    assert_eq!(unwrap_handle(Val::UNDEFINED), None);
    assert_eq!(unwrap_handle(Val::NULL), None);
    assert_eq!(unwrap_handle(Val::bool(true)), None);
    assert_eq!(unwrap_handle(Val::num(1.0)), None);

    // Max 27-bit generation packs losslessly into a bit-47 UI handle token and stays disjoint
    // from public host tokens with identical low 47 bits.
    let mut arena = Arena {
        slots: Vec::new(),
        generation: GEN_MASK,
        scroll_targets: Vec::new(),
    };
    let slot = arena.alloc(rune::el()).expect("alloc");
    let handle = arena.handle(slot);
    assert!(handle <= Val::MAX_UI_HANDLE);
    let wrapped = wrap_handle(handle);
    assert!(!wrapped.is_token());
    assert_eq!(wrapped.as_token(), None);
    assert_eq!(unwrap_handle(wrapped), Some(handle));

    let same_bits_host = Val::token(handle);
    assert!(same_bits_host.is_token());
    assert_eq!(same_bits_host.as_token(), Some(handle));
    assert_eq!(unwrap_handle(same_bits_host), None);

    assert!(arena.take(handle).is_ok());
    assert_eq!(
        arena.take(handle).err().as_deref(),
        Some("a node can only be placed once")
    );

    // Wrapped next generation (1) rejects stale handles from generation `GEN_MASK` and zero tokens.
    let mut next_arena = Arena {
        slots: vec![Some(rune::el())],
        generation: next_generation(GEN_MASK),
        scroll_targets: Vec::new(),
    };
    let stale_err = expect_take_err(next_arena.take(handle), "stale-generation token");
    assert!(stale_err.contains("earlier render"), "got {stale_err:?}");

    let zero_gen_err = expect_take_err(next_arena.take(0), "zero-generation token");
    assert!(
        zero_gen_err.contains("earlier render"),
        "got {zero_gen_err:?}"
    );

    let zero_slot = next_arena.generation << SLOT_BITS;
    assert_eq!(
        next_arena.take(zero_slot).err().as_deref(),
        Some("not a ui node")
    );
}

#[test]
#[cfg(feature = "compiler")]
fn token_ui_handles_allocate_zero_js_objects_across_1000_nodes() {
    let src = r#"
const ui = require("@rune/ui");
const pair = [null];
const slots = new Array(500).fill(null);
let count = 1;
module.exports = {
    render() {
        for (let i = 0; i < count; i += 1) {
            pair[0] = ui.text("item");
            slots[i] = ui.row(pair);
        }
        return ui.col(slots);
    },
    setCount(n) {
        count = n;
    },
};
"#;
    let script = Script::new("token_zero_alloc", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Warm up render path, inline caches, and query entry before measuring.
    let _ = script.render_uncached::<()>("render", true);
    script.collect_garbage();
    script
        .query("setCount", [Data::Integer(1)])
        .expect("warmup setCount");
    let _ = script.render_uncached::<()>("render", true);

    let before = script.allocated_bytes();
    let before_live = script.memory();

    script
        .query("setCount", [Data::Integer(500)])
        .expect("setCount(500)");
    // Builds 500 `ui.text` + 500 `ui.row` + 1 `ui.col` (1,001 UI nodes) with 500 handles retained
    // in `slots`: inline `Val::Token` handles must allocate zero JS `Obj`s or `Props` buffers.
    let _ = script.render_uncached::<()>("render", true);

    let after = script.allocated_bytes();
    let after_live = script.memory();

    assert!(
        !script.log().iter().any(|l| l.level == LogLevel::Error),
        "unexpected render errors: {:?}",
        script.log()
    );
    // Check only JS heap object slabs (`heap_chunks`), per-object payload (`heap_payload`), and
    // live reachable heap bytes (`memory()`) so unrelated IC/interning changes never flake.
    assert_eq!(
        after.heap_chunks, before.heap_chunks,
        "1,001 UI nodes grew heap_chunks: before={before:?}, after={after:?}"
    );
    assert_eq!(
        after.heap_payload, before.heap_payload,
        "1,001 UI nodes grew heap_payload: before={before:?}, after={after:?}"
    );
    assert_eq!(
        after_live, before_live,
        "1,001 UI nodes grew live heap bytes: before={before_live}, after={after_live}"
    );
}

#[test]
#[cfg(feature = "compiler")]
fn token_ui_handles_js_semantics_each_memo_and_host_node_parity() {
    let seen_host = Rc::new(RefCell::new(Vec::<(String, usize)>::new()));
    let seen_in = seen_host.clone();
    let wrapper = HostNode::new("wrapper", move |args| {
        let tag = args.string("tag").unwrap_or("").to_owned();
        let children = std::mem::take(&mut args.children);
        seen_in.borrow_mut().push((tag, children.len()));
        Ok(rune::col().children(children))
    })
    .props(|name| name == "tag");

    let logged = Rc::new(RefCell::new(Vec::<(LogLevel, String)>::new()));
    let sink = logged.clone();

    let src = r#"
const ui = require("@rune/ui");
const items = [];
for (let i = 0; i < 24; i += 1) {
    items.push({ id: "row-" + i, v: i, label: "Item " + i });
}
let saved = null;
module.exports = {
    render(view) {
        const probe = ui.text("hi");
        if (typeof probe !== "object") throw new Error("typeof failed: " + typeof probe);
        if (!(probe instanceof Object)) throw new Error("instanceof Object failed");
        if (!Boolean(probe)) throw new Error("Boolean(probe) failed");
        if (Object.keys(probe).length !== 0) throw new Error("Object.keys non-empty");
        if (probe !== probe) throw new Error("identity failed");
        saved = probe;

        const memo = view.Memo("m1", 1, () => ui.row([ui.text("memoized"), ui.spacer()]));
        const eachNodes = ui.each(items, "id", "v", (it) => ui.row([ui.text(it.label)]));
        if (!Array.isArray(eachNodes) || eachNodes.length !== 24) {
            throw new Error("ui.each length mismatch");
        }
        if (typeof eachNodes[0] !== "object") {
            throw new Error("ui.each element typeof mismatch");
        }
        const singleChild = ui.wrapper({ tag: "single" }, ui.text("one"));
        const multiChild = ui.wrapper({ tag: "many" }, [ui.text("a"), ui.text("b")]);
        return ui.col([
            probe,
            memo,
            ui.box([ui.row(eachNodes)]),
            singleChild,
            multiChild,
        ]);
    },
    renderStale() {
        return saved;
    },
    renderForged() {
        return ui.row([{ __rune_el: 1 }]);
    },
};
"#;
    let options = ScriptOptions::new()
        .node(wrapper)
        .on_log(move |level, msg| sink.borrow_mut().push((level, msg.to_owned())));
    let script = Script::with_options("token_parity", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _ = script.render_uncached::<()>("render", false);
    assert!(
        !logged.borrow().iter().any(|(l, _)| *l == LogLevel::Error),
        "render errors: {:?}",
        logged.borrow()
    );
    assert_eq!(
        seen_host.take(),
        vec![("single".to_owned(), 1), ("many".to_owned(), 2)]
    );

    // Reusing a token handle saved from the previous render is rejected cleanly.
    logged.borrow_mut().clear();
    let _ = script.render_uncached::<()>("renderStale", false);
    assert!(
        logged.borrow().iter().any(|(l, m)| *l == LogLevel::Error
            && m.contains("a node from an earlier render can't be reused")),
        "expected stale-handle error, got {:?}",
        logged.borrow()
    );

    // Forged plain objects with `__rune_el` are never accepted as UI handles.
    logged.borrow_mut().clear();
    let _ = script.render_uncached::<()>("renderForged", false);
    assert!(
        logged
            .borrow()
            .iter()
            .any(|(l, m)| *l == LogLevel::Error && m.contains("not a ui node")),
        "expected forged-object rejection, got {:?}",
        logged.borrow()
    );
}

#[test]
#[cfg(feature = "compiler")]
fn host_token_cannot_collide_with_or_steal_live_ui_node() {
    let seen_children = Rc::new(RefCell::new(Vec::<usize>::new()));
    let seen_in = seen_children.clone();
    let probe_node = HostNode::new("probe", move |args| {
        let children = std::mem::take(&mut args.children);
        seen_in.borrow_mut().push(children.len());
        Ok(rune::col().children(children))
    });

    let logged = Rc::new(RefCell::new(Vec::<(LogLevel, String)>::new()));
    let sink = logged.clone();

    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    renderLiveSafe() {
        const live = ui.text("genuine");
        // Host token carrying the exact active (gen, slot) bits (without bit 47).
        const spoof = cloneAsHostToken(live);
        // Custom HostNode must ignore `spoof` as a non-UI token, leaving `live` intact.
        const ignored = ui.probe(spoof);
        return ui.row([ignored, live]);
    },
    renderHostTokenChild() {
        const live = ui.text("keep");
        const spoof = cloneAsHostToken(live);
        return ui.row([spoof]);
    },
    renderFixedHostTokenChild() {
        return ui.row([makeFixedHostToken()]);
    },
};
"#;
    let options = ScriptOptions::new()
        .node(probe_node)
        .setup(|host| {
            let ctx = host.ctx();
            let clone_as_host = ctx.new_local_fn("cloneAsHostToken", |_ctx, args| {
                let v = args.get(0);
                // UI handles must never leak through the public `Val::as_token` API.
                assert_eq!(v.as_token(), None);
                assert!(!v.is_token());
                let raw_ui = unwrap_handle(v).expect("expected internal UI handle");
                Ok(Val::token(raw_ui))
            });
            let fixed_host = ctx.new_local_fn("makeFixedHostToken", |_ctx, _args| {
                Ok(Val::token((1u64 << 20) | 1))
            });
            ctx.set_global("cloneAsHostToken", clone_as_host);
            ctx.set_global("makeFixedHostToken", fixed_host);
            Ok(())
        })
        .on_log(move |level, msg| sink.borrow_mut().push((level, msg.to_owned())));
    let script = Script::with_options("token_isolation", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Live UI node remains intact and renderable even after passing an identical-low-47-bit host
    // token to a custom `HostNode`.
    let _ = script.render_uncached::<()>("renderLiveSafe", false);
    assert!(
        !logged.borrow().iter().any(|(l, _)| *l == LogLevel::Error),
        "live node should remain intact: {:?}",
        logged.borrow()
    );
    assert_eq!(seen_children.take(), vec![0]);

    // Passing a host token with identical active (gen, slot) bits as a child fails cleanly.
    logged.borrow_mut().clear();
    let _ = script.render_uncached::<()>("renderHostTokenChild", false);
    assert!(
        logged
            .borrow()
            .iter()
            .any(|(l, m)| *l == LogLevel::Error && m.contains("not a ui node")),
        "expected host token rejection, got {:?}",
        logged.borrow()
    );

    // Passing `Val::token((1 << 20) | 1)` directly as a child is rejected as `"not a ui node"`.
    logged.borrow_mut().clear();
    let _ = script.render_uncached::<()>("renderFixedHostTokenChild", false);
    assert!(
        logged
            .borrow()
            .iter()
            .any(|(l, m)| *l == LogLevel::Error && m.contains("not a ui node")),
        "expected fixed host token rejection, got {:?}",
        logged.borrow()
    );
}
