//! Unit tests for zero-allocation 48-bit inline [`Val::Token`] UI element handles.

use std::cell::RefCell;
use std::rc::Rc;

use super::{
    Arena, GEN_BITS, GEN_MASK, SLOT_BITS, SLOT_MASK, next_generation, unwrap_handle, wrap_handle,
};
use crate::bridge::Val;
use crate::{Data, HostNode, LogLevel, Script, ScriptOptions, Sources};

#[test]
fn token_handle_48bit_packing_wrap_and_stale_rejection() {
    assert_eq!(GEN_BITS + SLOT_BITS, 48);
    assert_eq!(
        (GEN_MASK << SLOT_BITS) | SLOT_MASK,
        psychoscript::TOKEN_MASK
    );
    assert_eq!(Val::MAX_TOKEN, psychoscript::TOKEN_MASK);

    // Generation counter wraps cleanly within 28 bits and skips 0.
    assert_eq!(next_generation(0), 1);
    assert_eq!(next_generation(1), 2);
    assert_eq!(next_generation(GEN_MASK - 1), GEN_MASK);
    assert_eq!(next_generation(GEN_MASK), 1);

    // Non-token values never unwrap as UI handles.
    assert_eq!(unwrap_handle(Val::UNDEFINED), None);
    assert_eq!(unwrap_handle(Val::NULL), None);
    assert_eq!(unwrap_handle(Val::bool(true)), None);
    assert_eq!(unwrap_handle(Val::num(1.0)), None);

    // Max 28-bit generation packs losslessly inside 48-bit `Val::Token` and round-trips.
    let mut arena = Arena {
        slots: Vec::new(),
        generation: GEN_MASK,
    };
    let slot = arena.alloc(rune::el()).expect("alloc");
    let handle = arena.handle(slot);
    assert!(handle <= psychoscript::TOKEN_MASK);
    let wrapped = wrap_handle(handle);
    assert!(wrapped.is_token());
    assert_eq!(unwrap_handle(wrapped), Some(handle));

    assert!(arena.take(handle).is_ok());
    assert_eq!(
        arena.take(handle).err().as_deref(),
        Some("a node can only be placed once")
    );

    // Wrapped next generation (1) rejects stale handles from generation `GEN_MASK` and zero tokens.
    let mut next_arena = Arena {
        slots: vec![Some(rune::el())],
        generation: next_generation(GEN_MASK),
    };
    let stale_err = next_arena
        .take(handle)
        .expect_err("stale-generation token must be rejected");
    assert!(stale_err.contains("earlier render"), "got {stale_err:?}");

    let zero_gen_err = next_arena
        .take(0)
        .expect_err("zero-generation token must be rejected");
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
    let before_live = script.memory_bytes();

    script
        .query("setCount", [Data::Integer(500)])
        .expect("setCount(500)");
    // Builds 500 `ui.text` + 500 `ui.row` + 1 `ui.col` (1,001 UI nodes) with 500 handles retained
    // in `slots`: inline `Val::Token` handles must allocate zero JS `Obj`s or `Props` buffers.
    let _ = script.render_uncached::<()>("render", true);

    let after = script.allocated_bytes();
    let after_live = script.memory_bytes();

    assert!(
        !script.log().iter().any(|l| l.level == LogLevel::Error),
        "unexpected render errors: {:?}",
        script.log()
    );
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
