//! Tests for `view.Memo` / `ui.each` / `ui.virtualList` array version keys, zero-copy key ID
//! formatting parity, borrowed string paths, and generation-stamped `Env::resolve` colour caching.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Color, Cx, Env as RuneEnv, Runtime};

use super::{
    MAX_VERSION_DEPTH, MAX_VERSION_ITEMS, prefixed_id, prefixed_val_id, version_hash,
    write_prefixed_val_id,
};
use crate::bridge::Val;
use crate::ui::{COLOR_CACHE_CAP, ColorCache};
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

    // Cyclic arrays (built via host push, bypassing JS Array.push's cycle guard) stop at max depth.
    let err = script
        .with_ctx(|ctx| {
            let a = ctx.new_array(1);
            ctx.array_push(a, a);
            version_hash(ctx, a)
        })
        .expect("with_ctx");
    if let Err(err) = err {
        assert!(err.contains("depth"), "unexpected error: {err}");
    }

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
        for tag in [None, Some(0), Some(987_654_321)] {
            let expected = prefixed_id("mod:each:7:", expected_key, tag);
            let (direct, buffered) = script
                .with_ctx(|ctx| {
                    let val = eval_js(ctx, expr);
                    let a = prefixed_val_id(ctx, val, "mod:each:7:", tag).expect("direct");
                    write_prefixed_val_id(&mut scratch, ctx, val, "mod:each:7:", tag)
                        .expect("buffered");
                    (a, scratch.clone())
                })
                .expect("with_ctx");
            assert_eq!(direct, expected, "direct mismatch for {expr} tag={tag:?}");
            assert_eq!(buffered, expected, "buffer mismatch for {expr} tag={tag:?}");
        }
    }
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

    // Direct ColorCache cap, cross-render freshness, and trim bounds check.
    let mut bounded = ColorCache::default();
    for i in 0..(COLOR_CACHE_CAP + 32) {
        bounded.insert(&format!("#{i:06x}"), 1, Color::WHITE);
    }
    assert_eq!(bounded.len(), COLOR_CACHE_CAP);
    assert_eq!(bounded.get("#000000", 1), Some(Color::WHITE));
    assert_eq!(bounded.get("#000000", 2), None);
    bounded.insert("keep", 2, Color::BLACK);
    bounded.trim();
    assert_eq!(bounded.len(), 1);
    assert!(bounded.key_addr("keep").is_some());
}
