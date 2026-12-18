//! Tests for `view.Memo` / `ui.each` / `ui.virtualList` array version keys, zero-copy key ID
//! formatting parity, borrowed string paths, and generation-stamped `Env::resolve` colour caching.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Color, Cx, Env as RuneEnv, Runtime};

use super::{
    INLINE_KEY_BYTES, MAX_LIST_VERSION_ITEMS, MAX_VERSION_DEPTH, MAX_VERSION_ITEMS, MemoKeyBuf,
    VersionHasher, canonical_f64_bits, prefixed_id, prefixed_key, prefixed_val_key, version_hash,
    version_hash_budget, write_prefixed_val_id,
};
use crate::bridge::Val;
use crate::ui::{COLOR_CACHE_CAP, ColorCache, MAX_COLOR_KEY_BYTES};
use crate::{Data, HostNode, JsFn, LogLevel, Script, ScriptOptions, Sources};

fn export(script: &Script, name: &str) -> JsFn {
    let module = script.module().expect("module");
    let name = name.to_owned();
    script
        .with_ctx(move |ctx| module.get_fn(ctx, &name))
        .flatten()
        .expect("export")
}

fn eval_state(script: &Script, name: &str) -> Data {
    let f = export(script, name);
    script.eval_fn(&f, &[]).expect("eval")
}

fn eval_js(ctx: &mut crate::bridge::HostCtx<'_>, expr: &str) -> Val {
    let src = format!("({expr})");
    ctx.eval_module(&src, "test_expr.js")
        .unwrap_or_else(|e| panic!("eval `{expr}` failed: {}", ctx.format_val(e)))
}

fn hash_expr(script: &Script, expr: &str) -> Result<u64, String> {
    let expr = expr.to_owned();
    script
        .with_ctx(move |ctx| {
            let val = eval_js(ctx, &expr);
            version_hash(ctx, val)
        })
        .expect("with_ctx")
}

#[test]
fn version_hash_array_domain_separation_and_scalars() {
    let script = Script::new("version_hash", Sources::single("module.exports = {};"));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let h = |expr: &str| hash_expr(&script, expr).unwrap_or_else(|e| panic!("{expr}: {e}"));

    // Adjacent numeric/string splits never collide.
    assert_ne!(h("[1, 23]"), h("[12, 3]"));
    assert_ne!(h(r#"["ab", "c"]"#), h(r#"["a", "bc"]"#));
    assert_ne!(h(r#"["a", ""]"#), h(r#"["", "a"]"#));
    assert_ne!(h(r#"[1, "a"]"#), h(r#""1:a""#));
    assert_ne!(h("1"), h(r#""1""#));
    assert_ne!(h("12"), h(r#""12""#));
    assert_ne!(h("[12]"), h(r#"["12"]"#));
    assert_ne!(h("12"), h("[12]"));
    assert_ne!(h(r#""abc""#), h(r#"["abc"]"#));

    // Structural nesting differences never collide.
    assert_ne!(h("[[1], 2]"), h("[1, [2]]"));
    assert_ne!(h("[]"), h("[[]]"));
    assert_ne!(h("[[]]"), h("[[], []]"));
    assert_ne!(h("[null]"), h("[]"));

    // Distinct scalar domains.
    let distinct = [h("null"), h("false"), h("true"), h("0"), h(r#""""#), h("[]")];
    for i in 0..distinct.len() {
        for j in (i + 1)..distinct.len() {
            assert_ne!(distinct[i], distinct[j], "collision at pair ({i}, {j})");
        }
    }

    // Backwards-compatible nullish equivalence.
    assert_eq!(h("null"), h("undefined"));
    assert_eq!(h("[null, 1]"), h("[undefined, 1]"));

    // Canonical f64 bits: -0.0 == +0.0 and NaN payloads are consistent.
    assert_eq!(h("-0"), h("0"));
    assert_eq!(h(r#"[-0, "x"]"#), h(r#"[0, "x"]"#));
    assert_eq!(h("NaN"), h("0 / 0"));
    assert_eq!(h("[NaN, true]"), h("[Number.NaN, true]"));

    // Equal fresh arrays hash identically.
    assert_eq!(
        h(r#"[1, "tok", true, null, [2.5, "é"]]"#),
        h(r#"[1, "tok", true, undefined, [2.5, "é"]]"#),
    );
}

#[test]
fn version_hash_bounds_and_unsupported_values() {
    let script = Script::new("version_bounds", Sources::single("module.exports = {};"));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Exact MAX_VERSION_DEPTH nesting succeeds; one level deeper fails.
    let ok_nested = format!(
        "{}1{}",
        "[".repeat(MAX_VERSION_DEPTH),
        "]".repeat(MAX_VERSION_DEPTH)
    );
    assert!(hash_expr(&script, &ok_nested).is_ok());

    let too_deep = format!(
        "{}1{}",
        "[".repeat(MAX_VERSION_DEPTH + 1),
        "]".repeat(MAX_VERSION_DEPTH + 1)
    );
    let err = hash_expr(&script, &too_deep).expect_err("depth overflow");
    assert!(err.contains("depth"), "unexpected error: {err}");

    // PsychoScript's runtime enforces acyclic arrays on host push as well as JS Array.push.
    let len_after_self_push = script
        .with_ctx(|ctx| {
            let a = ctx.new_array(1);
            ctx.array_push(a, a);
            ctx.array_len(a)
        })
        .expect("with_ctx");
    assert_eq!(len_after_self_push, Some(0));

    // Shared-reference DAGs (shallow depth, exponential element fan-out) hit the element budget.
    let dag = "(() => { const a = new Array(20).fill(1); const b = new Array(20).fill(a); return new Array(12).fill(b); })()";
    let err = hash_expr(&script, dag).expect_err("DAG fan-out");
    assert!(err.contains("budget"), "unexpected error: {err}");

    // Huge sparse and oversized dense arrays fail in O(1) against MAX_VERSION_ITEMS.
    let sparse = "(() => { const a = []; a[0xFFFFFFFE] = 1; return a; })()";
    let err = hash_expr(&script, sparse).expect_err("sparse array");
    assert!(err.contains("budget"), "unexpected error: {err}");

    let dense = format!("new Array({}).fill(0)", MAX_VERSION_ITEMS + 1);
    let err = hash_expr(&script, &dense).expect_err("oversized array");
    assert!(err.contains("budget"), "unexpected error: {err}");

    // Unsupported scalar/nested types report the same type name contract.
    for (expr, want) in [
        ("({})", "got object"),
        ("(() => {})", "got function"),
        ("new Uint8Array(2)", "got object"),
        ("[1, {}]", "got object"),
        ("[1, () => {}]", "got function"),
    ] {
        let err = hash_expr(&script, expr).expect_err(expr);
        assert!(err.contains(want), "{expr}: expected `{want}` in `{err}`");
    }
}

#[test]
fn memo_each_and_virtual_list_hit_and_miss_with_array_versions() {
    let src = r#"
const ui = require("@rune/ui");
let memoBuilds = 0;
let memoVer = [1, 23, "a", true, null, -0, NaN];
const eachBuilds = [0, 0];
const items = [
    { id: "first", v: 1, selected: false },
    { id: "second", v: 1, selected: false },
];
const rowBuilds = [0, 0];
const rowVers = [[1, "x"], [1, "y"]];
let listVer = [1, "v1"];

module.exports = {
    render(view) {
        return ui.col({ w: 240, h: 240 }, [
            view.Memo("card", memoVer, () => {
                memoBuilds += 1;
                return ui.text("memo {1} #{2}", "ok", memoBuilds);
            }),
            ui.col({}, ui.each(
                items,
                "id",
                (it) => [it.v, it.selected],
                (it, i) => {
                    eachBuilds[i] += 1;
                    return ui.rich(["item-", { text: it.id, bold: true }, "-", it.v]);
                },
            )),
            ui.virtualList({
                key: "vl",
                w: 240,
                h: 120,
                count: 2,
                estimatedRowHeight: 30,
                version: listVer,
                rowVersions: rowVers,
                renderRow(i) {
                    rowBuilds[i] += 1;
                    return ui.box({ w: 240, h: 30 }, ["row-", i]);
                },
            }),
        ]);
    },
    setMemoEquivalent() {
        memoVer = [1, 23, "a", true, undefined, 0, 0 / 0];
    },
    setMemoShiftedSplit() {
        memoVer = [12, 3, "a", true, undefined, 0, NaN];
    },
    setMemoNumToStr() {
        memoVer = ["12", 3, "a", true, undefined, 0, NaN];
    },
    toggleSecondItem() {
        items[1].selected = !items[1].selected;
    },
    bumpSecondRow() {
        rowVers[1] = [1, "z"];
    },
    counts() {
        return [memoBuilds, eachBuilds[0], eachBuilds[1], rowBuilds[0], rowBuilds[1]];
    },
};
"#;
    let script = Script::new("array_memo_e2e", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (240.0, 240.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![1.into(), 1.into(), 1.into(), 1.into(), 1.into()])
    );

    // Fresh array with equivalent elements (-0 -> 0, null -> undefined, NaN -> 0/0) hits memo.
    rt.state.call("setMemoEquivalent", []).expect("equiv");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![1.into(), 1.into(), 1.into(), 1.into(), 1.into()]),
        "equivalent array version must hit memo"
    );

    // [1, 23, ...] -> [12, 3, ...] misses only view.Memo.
    rt.state.call("setMemoShiftedSplit", []).expect("shift");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![2.into(), 1.into(), 1.into(), 1.into(), 1.into()])
    );

    // 12 -> "12" misses only view.Memo.
    rt.state.call("setMemoNumToStr", []).expect("num_to_str");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![3.into(), 1.into(), 1.into(), 1.into(), 1.into()])
    );

    // Toggling second ui.each item rebuilds only item 1.
    rt.state.call("toggleSecondItem", []).expect("toggle");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![3.into(), 1.into(), 2.into(), 1.into(), 1.into()])
    );

    // Bumping second virtualList row's array rowVersion rebuilds only row 1.
    rt.state.call("bumpSecondRow", []).expect("row");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![3.into(), 1.into(), 2.into(), 1.into(), 2.into()])
    );
}

#[test]
fn zero_copy_prefixed_val_id_matches_prefixed_id() {
    let script = Script::new("key_parity", Sources::single("module.exports = {};"));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let cases: &[(&str, &str)] = &[
        (r#""alpha""#, "alpha"),
        (r#""""#, ""),
        (r#""café-🦀""#, "café-🦀"),
        ("0", "0"),
        ("-0", "0"),
        ("42", "42"),
        ("-99", "-99"),
        ("3.5", "3.5"),
    ];
    let mut scratch = String::new();
    for &(expr, expected_key) in cases {
        for tag in [None, Some(0), Some(987_654_321), Some(u64::MAX)] {
            let expected = prefixed_id("mod:each:7:", expected_key, tag);
            assert_eq!(
                prefixed_key("mod:each:7:", expected_key, tag).as_str(),
                expected,
                "prefixed_key mismatch for {expr} tag={tag:?}"
            );
            let (direct, buffered) = script
                .with_ctx(|ctx| {
                    let val = eval_js(ctx, expr);
                    let a = prefixed_val_key(ctx, val, "mod:each:7:", tag)
                        .expect("direct")
                        .as_str()
                        .to_owned();
                    write_prefixed_val_id(&mut scratch, ctx, val, "mod:each:7:", tag)
                        .expect("buffered");
                    (a, scratch.clone())
                })
                .expect("with_ctx");
            assert_eq!(direct, expected, "direct mismatch for {expr} tag={tag:?}");
            assert_eq!(buffered, expected, "buffer mismatch for {expr} tag={tag:?}");
        }
    }

    for total in [INLINE_KEY_BYTES - 1, INLINE_KEY_BYTES, INLINE_KEY_BYTES + 1] {
        let name = "x".repeat(total - 2);
        let key = prefixed_key("p:", &name, None);
        assert_eq!(key.as_str(), prefixed_id("p:", &name, None));
        assert_eq!(
            matches!(key, MemoKeyBuf::Inline { .. }),
            total <= INLINE_KEY_BYTES,
            "total={total}"
        );
    }
    let tagged_base = "x".repeat(INLINE_KEY_BYTES - 4);
    assert!(matches!(
        prefixed_key("p:", &tagged_base, Some(9)),
        MemoKeyBuf::Inline { .. }
    ));
    assert!(matches!(
        prefixed_key("p:", &tagged_base, Some(10)),
        MemoKeyBuf::Heap(_)
    ));

    let max_expected = prefixed_id("p:", &f64::MAX.to_string(), Some(7));
    let (max_key, max_heap) = script
        .with_ctx(|ctx| {
            let k = prefixed_val_key(ctx, Val::num(f64::MAX), "p:", Some(7)).expect("f64::MAX");
            (k.as_str().to_owned(), matches!(k, MemoKeyBuf::Heap(_)))
        })
        .expect("with_ctx");
    assert_eq!(max_key, max_expected);
    assert!(max_heap, "f64::MAX must spill to Heap");
}

#[test]
fn nested_view_memo_and_overflow_key_reuse() {
    let src = r#"
const ui = require("@rune/ui");
let outerBuilds = 0;
let innerBuilds = 0;
module.exports = {
    render(view) {
        return view.Memo("outer", 1, () => {
            outerBuilds += 1;
            return view.Memo("LONG_KEY", 1, () => {
                innerBuilds += 1;
                return ui.text("ok");
            });
        });
    },
    counts() { return [outerBuilds, innerBuilds]; },
};
"#
    .replace("LONG_KEY", &"k".repeat(INLINE_KEY_BYTES + 64));
    let script = Script::new("nested_memo", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (160.0, 80.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![1.into(), 1.into()])
    );
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "counts"),
        Data::List(vec![1.into(), 1.into()])
    );
}

#[test]
fn env_resolve_color_cache_parity_reuse_and_trim() {
    let first_accent = rune::color::hex("#1a334d").expect("hex");
    let accent = Rc::new(Cell::new(first_accent));
    let palette_calls = Rc::new(Cell::new(0usize));
    let warns = Rc::new(RefCell::new(Vec::<String>::new()));

    let accent_p = accent.clone();
    let calls_p = palette_calls.clone();
    let palette = Rc::new(move |name: &str, dark: bool| {
        calls_p.set(calls_p.get() + 1);
        match name {
            "accent" => Some(accent_p.get()),
            "bg" => Some(if dark { Color::BLACK } else { Color::WHITE }),
            _ => None,
        }
    });

    let warns_log = warns.clone();
    let opts = ScriptOptions::new()
        .palette(palette)
        .on_log(move |lvl, msg| {
            if lvl == LogLevel::Warn {
                warns_log.borrow_mut().push(msg.to_owned());
            }
        });

    let captured = Rc::new(RefCell::new(None::<Rc<RefCell<ColorCache>>>));
    let seen = Rc::new(RefCell::new(Vec::<(Option<Color>, Option<Color>)>::new()));
    let cap_in = captured.clone();
    let seen_in = seen.clone();

    let src = r##"
const ui = require("@rune/ui");
let tick = 0;
module.exports = {
    render() {
        return ui.col({ fill: "bg", border: "accent" }, [
            ui.box({ fill: "accent", hover: "accent", border: "#112233" }),
            ui.box({ fill: "missing-token", gradient: ["bg", "#445566ff"] }),
            ui.probe({ tick }),
        ]);
    },
    bump() { tick += 1; },
};
"##;
    let opts = opts.node(HostNode::new("probe", move |_args| {
        let env = crate::ui::top(|f| Rc::clone(&f.env)).expect("render env");
        *cap_in.borrow_mut() = Some(Rc::clone(&env.colors));
        seen_in
            .borrow_mut()
            .push((env.color("accent"), env.color("bg")));
        // Missing token was resolved above in this same render, so color() matches legacy parity.
        assert_eq!(env.color("missing-token"), Some(Color::TRANSPARENT));
        // Invalid hex still produces an error and is not cached.
        assert!(env.resolve("#xyz").is_err());
        Ok(rune::el())
    }));

    let script = Script::with_options("color_cache", Sources::single(src), opts);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);

    // Each unique non-hex token is resolved via palette exactly once per render pass.
    assert_eq!(
        palette_calls.get(),
        3,
        "expected 1 palette call each for bg, accent, missing-token"
    );
    assert_eq!(warns.borrow().len(), 1, "unknown colour should warn once");

    let cache = captured.borrow().clone().expect("cache captured");
    let addr_accent = cache.borrow().key_addr("accent").expect("accent cached");
    let addr_bg = cache.borrow().key_addr("bg").expect("bg cached");

    // Mutate dynamic palette colour without flipping dark or reloading; next render must see
    // the new colour while reusing the exact same Box<str> heap allocations in place.
    let next_accent = rune::color::hex("#e6661a").expect("hex");
    accent.set(next_accent);
    rt.state.call("bump", []).expect("bump");
    rt.invalidate();
    rt.frame(0.016);

    assert_eq!(seen.borrow()[0].0, Some(first_accent));
    assert_eq!(seen.borrow()[1].0, Some(next_accent));
    assert_eq!(cache.borrow().key_addr("accent"), Some(addr_accent));
    assert_eq!(cache.borrow().key_addr("bg"), Some(addr_bg));
    assert_eq!(warns.borrow().len(), 1, "unknown colour still warned only once");

    // Direct ColorCache cap, key-length cap, cross-render freshness, prune, and trim check.
    let mut bounded = ColorCache::default();
    let huge_key = "k".repeat(MAX_COLOR_KEY_BYTES + 1);
    bounded.insert(&huge_key, 1, Color::WHITE);
    assert_eq!(bounded.len(), 0);
    assert_eq!(bounded.get(&huge_key, 1), None);

    for i in 0..(COLOR_CACHE_CAP + 32) {
        bounded.insert(&format!("#{i:06x}"), 1, Color::WHITE);
    }
    assert_eq!(bounded.len(), COLOR_CACHE_CAP);
    assert_eq!(bounded.get("#000000", 1), Some(Color::WHITE));
    assert_eq!(bounded.get("#000000", 2), None);
    // Next render prunes stale render-1 entries once and retains new entries.
    bounded.insert("keep", 2, Color::BLACK);
    assert_eq!(bounded.len(), 1);
    bounded.trim();
    assert_eq!(bounded.len(), 1);
    assert!(bounded.key_addr("keep").is_some());
}

#[test]
fn version_hash_zero_collisions_on_small_int_tuples() {
    let script = Script::new("version_collisions", Sources::single("module.exports = {};"));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let h = |expr: &str| hash_expr(&script, expr).unwrap_or_else(|e| panic!("{expr}: {e}"));

    // Known FxHasher 2.x colliding pairs must all stay distinct.
    assert_ne!(h("[0, 2]"), h("[2, 0]"));
    assert_ne!(h("[1, 0]"), h("[6, 6]"));
    assert_ne!(h("[0, 1]"), h("[12, 3]"));
    assert_ne!(h("[1, 2]"), h("[-1, -2]"));

    let hash_num_tuple = |nums: &[f64]| -> u64 {
        let mut hasher = VersionHasher::new();
        hasher.write_tag(4);
        hasher.write_u64(nums.len() as u64);
        for &n in nums {
            hasher.write_tag(2);
            hasher.write_u64(canonical_f64_bits(n));
        }
        hasher.write_tag(0xFE);
        hasher.finish()
    };

    // Confirm Rust helper matches live JS `version_hash` bit-for-bit across tuple arities.
    for (expr, vals) in [
        ("[0, 2]", &[0.0, 2.0][..]),
        ("[2, 0]", &[2.0, 0.0][..]),
        ("[1, 0]", &[1.0, 0.0][..]),
        ("[6, 6]", &[6.0, 6.0][..]),
        ("[0, 1]", &[0.0, 1.0][..]),
        ("[12, 3]", &[12.0, 3.0][..]),
        ("[1, 2]", &[1.0, 2.0][..]),
        ("[-1, -2]", &[-1.0, -2.0][..]),
        ("[3, 7, 15]", &[3.0, 7.0, 15.0][..]),
        ("[0, 2, 5, 7]", &[0.0, 2.0, 5.0, 7.0][..]),
    ] {
        assert_eq!(h(expr), hash_num_tuple(vals), "hash mismatch for {expr}");
    }

    // All [a, b] for a, b in 0..=127 (16,384 distinct).
    let mut seen = rune_core::fx::FxHashSet::with_capacity_and_hasher(16_384, Default::default());
    for a in 0..=127 {
        for b in 0..=127 {
            let v = hash_num_tuple(&[f64::from(a), f64::from(b)]);
            assert!(seen.insert(v), "2-tuple collision at [{a}, {b}]");
        }
    }
    assert_eq!(seen.len(), 16_384);

    // All [a, b, c] for a, b, c in 0..=15 (4,096 distinct).
    seen.clear();
    for a in 0..=15 {
        for b in 0..=15 {
            for c in 0..=15 {
                let v = hash_num_tuple(&[f64::from(a), f64::from(b), f64::from(c)]);
                assert!(seen.insert(v), "3-tuple collision at [{a}, {b}, {c}]");
            }
        }
    }
    assert_eq!(seen.len(), 4_096);

    // All [a, b, c, d] for a, b, c, d in 0..=7 (4,096 distinct).
    seen.clear();
    for a in 0..=7 {
        for b in 0..=7 {
            for c in 0..=7 {
                for d in 0..=7 {
                    let v = hash_num_tuple(&[
                        f64::from(a),
                        f64::from(b),
                        f64::from(c),
                        f64::from(d),
                    ]);
                    assert!(seen.insert(v), "4-tuple collision at [{a}, {b}, {c}, {d}]");
                }
            }
        }
    }
    assert_eq!(seen.len(), 4_096);
}

#[test]
fn version_hash_shared_list_budget_strings_and_getter_errors() {
    // 1. Direct shared budget: repeated 4,096-element arrays trip MAX_LIST_VERSION_ITEMS.
    let script = Script::new("shared_budget", Sources::single("module.exports = {};"));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let err = script
        .with_ctx(|ctx| {
            let row = eval_js(ctx, "new Array(4096).fill(1)");
            let mark_before = ctx.slot_mark();
            let mut total = MAX_LIST_VERSION_ITEMS;
            let rows_per_cap = MAX_LIST_VERSION_ITEMS / MAX_VERSION_ITEMS;
            for _ in 0..rows_per_cap {
                version_hash_budget(ctx, row, &mut total)?;
            }
            assert_eq!(total, 0);
            // Temporary slots created during nested array reads are reclaimed after each call.
            assert_eq!(ctx.slot_mark(), mark_before);
            version_hash_budget(ctx, row, &mut total)
        })
        .expect("with_ctx")
        .expect_err("expected aggregate budget exhaustion");
    assert!(err.contains("aggregate budget"), "unexpected error: {err}");

    // 2. Long strings charge 1 + len / 256 units against per-key and shared budgets.
    let too_long = format!(r#""x".repeat({})"#, MAX_VERSION_ITEMS * 256);
    let err = hash_expr(&script, &too_long).expect_err("oversized string key");
    assert!(err.contains("budget"), "unexpected error: {err}");

    let err = script
        .with_ctx(|ctx| {
            // 1024-byte string costs 1 + 4 = 5 units.
            let s = eval_js(ctx, r#""a".repeat(1024)"#);
            let mut total = 12usize;
            version_hash_budget(ctx, s, &mut total)?;
            assert_eq!(total, 7);
            version_hash_budget(ctx, s, &mut total)?;
            assert_eq!(total, 2);
            version_hash_budget(ctx, s, &mut total)
        })
        .expect("with_ctx")
        .expect_err("expected string chunk aggregate budget exhaustion");
    assert!(err.contains("aggregate budget"), "unexpected error: {err}");

    // 3. Inherited throwing getter on a sparse array propagates instead of hashing as undefined.
    let getter_script = Script::new("getter_err", Sources::single("module.exports = {};"));
    assert!(getter_script.error().is_none(), "start: {:?}", getter_script.error());
    let throwing = r#"(() => {
        Object.defineProperty(Object.prototype, 0, {
            configurable: true,
            get() { throw new Error("getter-boom"); },
        });
        return new Array(1);
    })()"#;
    let err = hash_expr(&getter_script, throwing).expect_err("throwing inherited getter");
    assert!(err.contains("getter-boom"), "unexpected error: {err}");

    // 4. End-to-end ui.virtualList rowVersions trips shared aggregate budget immediately.
    let logged = Rc::new(RefCell::new(Vec::<String>::new()));
    let sink = logged.clone();
    let opts = ScriptOptions::new().on_log(move |lvl, msg| {
        if lvl == LogLevel::Error {
            sink.borrow_mut().push(msg.to_owned());
        }
    });
    let vl_src = r#"
const ui = require("@rune/ui");
const big = new Array(4096).fill(1);
const versions = new Array(260).fill(big);
module.exports = {
    render() {
        return ui.virtualList({
            key: "vl-budget",
            w: 200,
            h: 200,
            count: 260,
            estimatedRowHeight: 20,
            rowVersions: versions,
            renderRow() { return ui.box({ w: 200, h: 20 }); },
        });
    },
};
"#;
    let vl_script = Script::with_options("vl_budget", Sources::single(vl_src), opts);
    assert!(vl_script.error().is_none(), "start: {:?}", vl_script.error());
    let mut rt = Runtime::new(
        vl_script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        logged.borrow().iter().any(|m| m.contains("aggregate budget")),
        "expected aggregate budget error from ui.virtualList, got {:?}",
        logged.borrow()
    );

    // 5. End-to-end ui.each trips shared aggregate budget across items.
    logged.borrow_mut().clear();
    let sink = logged.clone();
    let opts = ScriptOptions::new().on_log(move |lvl, msg| {
        if lvl == LogLevel::Error {
            sink.borrow_mut().push(msg.to_owned());
        }
    });
    let each_src = r#"
const ui = require("@rune/ui");
const big = new Array(4096).fill(1);
const items = new Array(260).fill(0).map((_, i) => ({ id: i, v: big }));
module.exports = {
    render() {
        return ui.col({}, ui.each(items, "id", "v", () => ui.box({})));
    },
};
"#;
    let each_script = Script::with_options("each_budget", Sources::single(each_src), opts);
    assert!(each_script.error().is_none(), "start: {:?}", each_script.error());
    let mut rt = Runtime::new(
        each_script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        logged.borrow().iter().any(|m| m.contains("aggregate budget")),
        "expected aggregate budget error from ui.each, got {:?}",
        logged.borrow()
    );
}

#[test]
fn ui_each_single_vec_preserves_order_and_memoization() {
    let src = r#"
const ui = require("@rune/ui");
let builds = 0;
let items = [];
for (let i = 0; i < 32; i += 1) {
    items.push({ id: "k" + i, ver: 1, label: "item-" + i });
}
module.exports = {
    render() {
        return ui.col({ key: "list", w: 200, h: 400 }, ui.each(items, "id", "ver", (item) => {
            builds += 1;
            return ui.box({ w: 200, h: 12 }, [
                ui.box({ key: "probe-" + item.id, w: 200, h: 12 }, [ui.text(item.label)]),
            ]);
        }));
    },
    bumpOne(idx) {
        items[idx].ver += 1;
        items[idx].label = "updated-" + idx;
    },
    builds() {
        return builds;
    },
};
"#;
    let script = Script::new("each_single_vec", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 400.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(eval_state(&rt.state, "builds").as_i64(), Some(32));
    let check_order = |rt: &Runtime<Script>| {
        let mut prev_y = f32::NEG_INFINITY;
        for i in 0..32 {
            let (_, y) = rt
                .find(&format!("probe-k{i}"))
                .unwrap_or_else(|| panic!("missing probe-k{i}"));
            assert!(
                y > prev_y,
                "ui.each items must lay out in vertical order: probe-k{i} y={y} <= {prev_y}"
            );
            prev_y = y;
        }
    };
    check_order(&rt);

    // Bumping one item's version rebuilds only that item while reusing the other 31 memos.
    rt.state
        .call("bumpOne", [Data::from(7_i64)])
        .expect("bumpOne");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(eval_state(&rt.state, "builds").as_i64(), Some(33));
    check_order(&rt);
}
