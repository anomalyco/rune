//! Tests for [`Script::trim_idle`] VM & thread-cache trimming, pointer-deduplicated
//! [`boot_image_retained_bytes_dedup`], and `Compiled::retained_bytes_dedup` bytecode
//! accounting.

use std::collections::HashSet;

use crate::{
    Data, JsVal, Script, ScriptOptions, Session, Sources, Val, boot_image_retained_bytes,
    boot_image_retained_bytes_dedup, precompile_module,
};

#[test]
fn script_trim_idle_reclaims_vm_memory_and_trims_thread_caches() {
    let script = Script::new(
        "trim_idle_vm",
        Sources::single(
            r#"
function rec(n) {
    return n <= 0 ? 0 : rec(n - 1) + 1;
}
module.exports = {
    render() { return null; },
    makeGraph() {
        rec(220);
        const nums = [];
        for (let i = 0; i < 200; i += 1) nums.push(i);
        Math.max(...nums);
        const out = [];
        for (let i = 0; i < 5000; i += 1) {
            out.push({ id: i, text: "payload_" + i + "_" + "x".repeat(32) });
        }
        return out;
    },
    roundtrip(v) {
        return JSON.parse(JSON.stringify({ v, tag: "ok", items: [1, 2, 3] })).v;
    },
};
"#,
        ),
    );
    assert!(
        script.error().is_none(),
        "script error: {:?}",
        script.error()
    );

    // Populate the calling thread's JSON stringify scratch buffer and the live VM with a large
    // rooted object graph plus expanded execution and host-root tables.
    assert_eq!(
        script
            .query("roundtrip", [Data::Integer(7)])
            .expect("roundtrip")
            .as_i64(),
        Some(7)
    );
    let module = script.module().expect("module");
    let pinned = script
        .with_ctx(|ctx| {
            let make_graph = module.get_fn(ctx, "makeGraph").expect("makeGraph");
            let val = ctx
                .call_fn_val(make_graph.val(ctx), Val::UNDEFINED, &[])
                .expect("call makeGraph");
            let mut tmp_roots = Vec::with_capacity(256);
            for _ in 0..256 {
                let obj = ctx.new_object(0);
                tmp_roots.push(ctx.pin_val(obj));
            }
            for h in tmp_roots {
                ctx.unpin_val(h);
            }
            JsVal::pin(ctx, val).expect("pin graph")
        })
        .expect("with_ctx");

    let before_trim = script.allocated_bytes();
    assert!(
        before_trim.heap_chunks > 200_000,
        "expected multi-chunk spike while graph is pinned: {before_trim:?}"
    );

    // Drop the JsVal outside JS (queueing its Root in session.garbage) and call trim_idle():
    // it must drain pins, invoke LiveSession::trim_idle() to reclaim the unrooted graph and
    // shrink VM/root tables, and call psychoscript::trim_thread_caches().
    drop(pinned);
    script.trim_idle();

    let after_trim = script.allocated_bytes();
    assert!(
        after_trim.heap_chunks < before_trim.heap_chunks,
        "Script::trim_idle must shrink VM heap_chunks via LiveSession::trim_idle ({before_trim:?} -> {after_trim:?})"
    );
    assert!(
        after_trim.vm_tables < before_trim.vm_tables || after_trim.host < before_trim.host,
        "Script::trim_idle must shrink VM/root tables via LiveSession::trim_idle ({before_trim:?} -> {after_trim:?})"
    );
    assert!(
        after_trim.total() < before_trim.total(),
        "Script::trim_idle must reduce total VM allocated bytes ({before_trim:?} -> {after_trim:?})"
    );

    // Repeated trim_idle() and collect_garbage() keep thread-local compiler arena and JSON
    // scratch cleanly reusable for fresh compiles and stringify calls.
    script.trim_idle();
    let recompiled = Sources::single("module.exports = { ok() { return 42; } };")
        .compile()
        .expect("compile after trim_thread_caches");
    assert_eq!(recompiled.compiled_module_count(), 1);
    assert_eq!(
        script
            .query("roundtrip", [Data::Integer(99)])
            .expect("roundtrip after trim")
            .as_i64(),
        Some(99)
    );

    script.collect_garbage();
    assert_eq!(
        script
            .query("roundtrip", [Data::Integer(123)])
            .expect("roundtrip after collect_garbage")
            .as_i64(),
        Some(123)
    );

    // Re-entrant calls inside with_ctx never panic thanks to try_borrow_mut().
    script
        .with_ctx(|_| {
            script.trim_idle();
            script.collect_garbage();
        })
        .expect("re-entrant with_ctx");
}

#[test]
fn boot_image_retained_bytes_dedup_is_order_independent_with_live_and_spare_vms() {
    let shared_lib = r#"
function mixValues(items) {
    let total = 0;
    for (let i = 0; i < items.length; i += 1) {
        total += items[i] * 3 + 1;
    }
    return total;
}
module.exports = { mixValues };
"#;
    let init_js = r#"
const lib = require("./lib.js");
module.exports = {
    render() { return null; },
    run() { return lib.mixValues([1, 2, 3, 4]); },
};
"#;
    let alt_js = r#"
const lib = require("./lib.js");
module.exports = {
    render() { return null; },
    run() { return lib.mixValues([5, 6, 7]); },
};
"#;
    let sources = Sources::new()
        .with("init.js", init_js)
        .with("alt.js", alt_js)
        .with("lib.js", shared_lib);
    let compiled = sources.compile().expect("compile shared bundle");
    let s1 = Script::with_compiled(
        "boot_dedup_1",
        sources.clone(),
        compiled.clone(),
        ScriptOptions::new(),
    );
    let s2 = Script::with_compiled(
        "boot_dedup_2",
        sources.clone(),
        compiled.with_entry("alt.js").expect("alt entry"),
        ScriptOptions::new(),
    );
    assert!(s1.error().is_none(), "s1: {:?}", s1.error());
    assert!(s2.error().is_none(), "s2: {:?}", s2.error());
    s1.prewarm();

    // Also populate bridge's RUNTIME_CACHE and EMPTY_PROGRAM_COMPILED directly.
    let _bridge_session =
        Session::start(psychoscript::Limits::default()).expect("start bridge session");

    // Process-wide caches may be populated or briefly locked concurrently by sibling test threads;
    // retry with a yield on non-final attempts so transient `try_lock` contention never flakes,
    // while running unconditional assertions on the final attempt so real regressions fail loudly.
    const ATTEMPTS: usize = 8;
    for attempt in 0..ATTEMPTS {
        let solo_before = boot_image_retained_bytes();
        assert!(
            solo_before > 0,
            "boot_image_retained_bytes must be non-zero after VM startup"
        );

        // Order A: boot_image -> live VMs -> host (including prewarmed spare VM + Compiled).
        let mut seen_a = HashSet::new();
        let boot_a = boot_image_retained_bytes_dedup(&mut seen_a);
        let live1_a = s1.allocated_bytes_dedup(&mut seen_a);
        let host1_a = s1.host_retained_bytes_dedup(&mut seen_a);
        let live2_a = s2.allocated_bytes_dedup(&mut seen_a);
        let host2_a = s2.host_retained_bytes_dedup(&mut seen_a);
        let revisit_boot = boot_image_retained_bytes_dedup(&mut seen_a);
        let revisit_host1 = s1.host_retained_bytes_dedup(&mut seen_a);
        let revisit_host2 = s2.host_retained_bytes_dedup(&mut seen_a);

        // Order B: live VMs -> host -> boot_image.
        let mut seen_b = HashSet::new();
        let live1_b = s1.allocated_bytes_dedup(&mut seen_b);
        let host1_b = s1.host_retained_bytes_dedup(&mut seen_b);
        let live2_b = s2.allocated_bytes_dedup(&mut seen_b);
        let host2_b = s2.host_retained_bytes_dedup(&mut seen_b);
        let boot_b = boot_image_retained_bytes_dedup(&mut seen_b);

        // Order C: host (spare VM + Compiled first) -> boot_image -> live VMs.
        let mut seen_c = HashSet::new();
        let host1_c = s1.host_retained_bytes_dedup(&mut seen_c);
        let boot_c = boot_image_retained_bytes_dedup(&mut seen_c);
        let host2_c = s2.host_retained_bytes_dedup(&mut seen_c);
        let live2_c = s2.allocated_bytes_dedup(&mut seen_c);
        let live1_c = s1.allocated_bytes_dedup(&mut seen_c);

        let solo_after = boot_image_retained_bytes();
        let total_a = boot_a + live1_a.total() + host1_a + live2_a.total() + host2_a;
        let total_b = live1_b.total() + host1_b + live2_b.total() + host2_b + boot_b;
        let total_c = host1_c + boot_c + host2_c + live2_c.total() + live1_c.total();

        let contended = solo_before != solo_after
            || boot_a != solo_before
            || revisit_boot != 0
            || total_a != total_b
            || total_b != total_c;
        if contended && attempt + 1 < ATTEMPTS {
            std::thread::yield_now();
            continue;
        }

        assert_eq!(
            solo_before, solo_after,
            "process-wide runtime cache changed mid-pass"
        );
        assert_eq!(boot_a, solo_before);
        assert_eq!(
            revisit_boot, 0,
            "revisiting boot_image_retained_bytes_dedup with same seen_shared must return 0"
        );
        assert_eq!(revisit_host1, 0);
        assert_eq!(revisit_host2, 0);
        assert!(
            boot_a > boot_b,
            "BootImage and boot-program shared protos must deduplicate with live VMs (boot_a={boot_a}, boot_b={boot_b})"
        );
        assert!(
            boot_a > boot_c,
            "BootImage and boot-program shared protos must deduplicate with prewarmed spare VM (boot_a={boot_a}, boot_c={boot_c})"
        );
        assert!(
            live1_a.protos_shared < live1_b.protos_shared,
            "live VM protos_shared must drop when boot_image_retained_bytes_dedup runs first (a={live1_a:?}, b={live1_b:?})"
        );
        assert_eq!(
            total_a, total_b,
            "combined boot + live + host total must be order-independent (A vs B)"
        );
        assert_eq!(
            total_b, total_c,
            "combined boot + live + host total must be order-independent (B vs C)"
        );
        break;
    }
}

#[test]
fn compiled_retained_bytes_dedup_accounts_for_cached_compiled_modules() {
    let init_src = r#"
const heavy = require("./heavy.js");
module.exports = {
    render() { return null; },
    sum() { return heavy.compute(10, 20); },
};
"#;
    let heavy_src = r#"
function compute(a, b) {
    let acc = 0;
    for (let i = 0; i < 64; i += 1) {
        const entry = { x: a + i, y: b * i, label: "item_" + i };
        acc += entry.x + entry.y + entry.label.length;
    }
    return acc;
}
function transform(list) {
    return list.map((v, idx) => ({ idx, doubled: v * 2, squared: v * v }));
}
module.exports = { compute, transform };
"#;

    // 1. Lazy compilation: compiling a deferred slot transitions it from Uncompiled to
    //    Cached(Ok(CompiledModule)) and strictly increases Compiled::retained_bytes_dedup.
    let sources = Sources::new()
        .with("init.js", init_src)
        .with("heavy.js", heavy_src);
    let lazy = sources.compile_lazy().expect("compile_lazy");
    assert_eq!(lazy.compiled_module_count(), 1);
    let before_heavy = lazy.retained_bytes_dedup(&mut HashSet::new());

    let _heavy_view = lazy.with_entry("heavy.js").expect("compile heavy.js");
    assert_eq!(lazy.compiled_module_count(), 2);
    let after_heavy = lazy.retained_bytes_dedup(&mut HashSet::new());
    assert!(
        after_heavy > before_heavy,
        "SlotState::Cached(Ok(CompiledModule)) must add bytecode bytes to Compiled::retained_bytes_dedup ({before_heavy} -> {after_heavy})"
    );

    // 2. .psbc-backed bundle: releasing cached CompiledModules drops Compiled::retained_bytes_dedup.
    let psbc_init = precompile_module("init.js", init_src).expect("precompile init.js");
    let psbc_heavy = precompile_module("heavy.js", heavy_src).expect("precompile heavy.js");
    let psbc_compiled = Sources::new()
        .with_psbc("init.js", psbc_init)
        .with_psbc("heavy.js", psbc_heavy)
        .compile()
        .expect("compile psbc bundle");
    assert_eq!(psbc_compiled.cached_module_count(), 2);
    let psbc_before_release = psbc_compiled.retained_bytes_dedup(&mut HashSet::new());
    psbc_compiled.release_compiled();
    assert_eq!(psbc_compiled.cached_module_count(), 0);
    let psbc_after_release = psbc_compiled.retained_bytes_dedup(&mut HashSet::new());
    assert!(
        psbc_before_release > psbc_after_release,
        "releasing cached CompiledModules must reduce Compiled::retained_bytes_dedup ({psbc_before_release} -> {psbc_after_release})"
    );

    // 3. Deduplication with a live Script VM: shared ProtoMeta and ModuleSource deduplicate
    //    order-independently between Compiled::retained_bytes_dedup and Script::allocated_bytes_dedup.
    let script = Script::with_compiled(
        "compiled_dedup",
        sources,
        lazy.clone(),
        ScriptOptions::new(),
    );
    assert!(script.error().is_none(), "script: {:?}", script.error());

    let mut seen_a = HashSet::new();
    let comp_a = lazy.retained_bytes_dedup(&mut seen_a);
    let vm_a = script.allocated_bytes_dedup(&mut seen_a);
    let revisit_comp = lazy.retained_bytes_dedup(&mut seen_a);

    let mut seen_b = HashSet::new();
    let vm_b = script.allocated_bytes_dedup(&mut seen_b);
    let comp_b = lazy.retained_bytes_dedup(&mut seen_b);

    assert!(
        comp_a > comp_b,
        "shared CompiledModule ProtoMeta/ModuleSource must deduplicate with live VM ({comp_a} vs {comp_b})"
    );
    assert!(
        revisit_comp < comp_a,
        "revisiting Compiled with same seen_shared must skip shared bundle/modules ({comp_a} -> {revisit_comp})"
    );
    assert_eq!(
        comp_a + vm_a.total(),
        vm_b.total() + comp_b,
        "Compiled + live VM combined total must be order-independent"
    );
}
