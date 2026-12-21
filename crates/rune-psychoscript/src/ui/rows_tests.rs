//! `ui.virtualList` tests: single `rowKey` call per row, selective `rowVersions` reuse, and bounds.

use rune::{Cx, Env, Runtime};

use crate::{Data, JsFn, Script, Sources};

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

/// `rowVersions` rebuilds only the row whose version moved while keeping unchanged sibling rows
/// memoized.
#[test]
fn virtual_list_row_versions_rebuilds_only_changed_row() {
    let src = r#"
const ui = require("@rune/ui");
const builds = [0, 0, 0, 0];
const versions = [1, 1, 1, 1];
module.exports = {
    render() {
        return ui.virtualList({
            key: "vlist",
            w: 200,
            h: 200,
            count: 4,
            estimatedRowHeight: 30,
            version: 1,
            rowVersions: versions,
            renderRow(i) {
                builds[i] += 1;
                return ui.box({ w: 200, h: 30 }, [ui.text("row-" + i + "-v" + versions[i])]);
            },
        });
    },
    bumpSecond() {
        versions[1] += 1;
    },
    builds() {
        return builds;
    },
};
"#;
    let script = Script::new("vlist_row_versions", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        eval_state(&rt.state, "builds"),
        Data::List(vec![1.into(), 1.into(), 1.into(), 1.into()])
    );

    // Unchanged frame hits memo without rebuilding any row.
    let calls_before = rt.state.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.metrics().vm_calls,
        calls_before,
        "steady virtualList must hit memo"
    );

    // Bumping row 1's version rebuilds only row 1.
    rt.state.call("bumpSecond", []).expect("bump");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "builds"),
        Data::List(vec![1.into(), 2.into(), 1.into(), 1.into()]),
        "only the row whose rowVersion changed should rebuild"
    );
}

/// `ui.virtualList` calls `rowKey(i)` at most once per row per list build and re-keys cleanly on
/// version bumps.
#[test]
fn virtual_list_calls_row_key_once_per_row_not_twice() {
    let src = r#"
const ui = require("@rune/ui");
let ids = ["a", "b", "c", "d", "e", "f"];
let listVersion = 1;
const keyCalls = [0, 0, 0, 0, 0, 0];
let rowBuilds = 0;
module.exports = {
    render() {
        return ui.virtualList({
            key: "vlist",
            w: 200,
            h: 300,
            count: ids.length,
            estimatedRowHeight: 30,
            version: listVersion,
            rowKey(i) {
                keyCalls[i] += 1;
                return ids[i];
            },
            renderRow(i) {
                rowBuilds += 1;
                return ui.box({ w: 200, h: 30 }, [ui.text(ids[i])]);
            },
        });
    },
    reorder() {
        ids = ["f", "e", "d", "c", "b", "a"];
        listVersion += 1;
        for (let i = 0; i < keyCalls.length; i += 1) keyCalls[i] = 0;
    },
    stats() {
        return { keyCalls, rowBuilds };
    },
};
"#;
    let script = Script::new("vlist_row_key_once", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );

    let s0 = eval_state(&rt.state, "stats");
    assert_eq!(s0.get("rowBuilds").as_i64(), Some(6), "all 6 rows mounted");
    assert_eq!(
        s0.get("keyCalls"),
        &Data::List(vec![
            1.into(),
            1.into(),
            1.into(),
            1.into(),
            1.into(),
            1.into()
        ]),
        "rowKey must be called once per row on initial build, not twice"
    );

    // Reordering with a version bump also calls rowKey once per row.
    rt.state.call("reorder", []).expect("reorder");
    rt.invalidate();
    rt.frame(0.016);
    let s1 = eval_state(&rt.state, "stats");
    assert_eq!(
        s1.get("keyCalls"),
        &Data::List(vec![
            1.into(),
            1.into(),
            1.into(),
            1.into(),
            1.into(),
            1.into()
        ]),
        "rowKey must be called once per row on rekey/reorder too"
    );
}

/// `scrollY: false` inside a scrolling `ui.col` windows against that ancestor viewport without
/// warnings or errors.
#[test]
fn virtual_list_scroll_y_false_inside_scroll_col_mounts_cleanly() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ key: "outer", w: 200, h: 100, scrollY: true }, [
            ui.virtualList({
                key: "inline_list",
                scrollY: false,
                count: 3,
                estimatedRowHeight: 30,
                rowKey(i) { return "r" + (i + 1); },
                renderRow(i) {
                    return ui.box({ w: 200, h: 30 }, [ui.text("row-" + i)]);
                },
            }),
        ]);
    },
};
"#;
    let script = Script::new("vlist_inline_valid", Sources::single(src));
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
    assert!(rt.find("r1").is_some() && rt.find("r3").is_some());
}

/// `ui.virtualList({ scrollY: false })` at the root (outside any scroll viewport) falls back to
/// the window's viewport bound instead of panicking the host runtime.
#[test]
fn virtual_list_scroll_y_false_at_root_renders_without_panicking() {
    let src = r#"
const ui = require("@rune/ui");
let version = 1;
module.exports = {
    render() {
        return ui.virtualList({
            key: "root_inline",
            scrollY: false,
            count: 3,
            estimatedRowHeight: 30,
            version,
            rowKey(i) { return "root_r" + (i + 1); },
            renderRow(i) {
                return ui.box({ w: 200, h: 30 }, [ui.text("row-" + i)]);
            },
        });
    },
    bump() {
        version += 1;
    },
};
"#;
    let script = Script::new("vlist_inline_root", Sources::single(src));
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.find("root_r1").is_some() && rt.find("root_r3").is_some());
    rt.state.call("bump", []).expect("bump");
    rt.invalidate();
    rt.frame(0.016);
    assert!(rt.find("root_r2").is_some());
}

/// Out-of-range or non-finite `count`, `estimatedRowHeight`, and `gap` values return clean errors
/// in milliseconds instead of hanging or exhausting memory.
#[test]
fn virtual_list_rejects_invalid_count_estimated_row_height_and_gap() {
    let cases = [
        ("count: 1e18", "ui.virtualList count must be 0..1000000"),
        ("count: -1", "ui.virtualList count must be 0..1000000"),
        ("count: 1000001", "ui.virtualList count must be 0..1000000"),
        ("count: NaN", "ui.virtualList count must be 0..1000000"),
        ("count: Infinity", "ui.virtualList count must be 0..1000000"),
        (
            "count: 2, estimatedRowHeight: Infinity",
            "estimatedRowHeight",
        ),
        ("count: 2, estimatedRowHeight: NaN", "estimatedRowHeight"),
        ("count: 2, estimatedRowHeight: 0", "estimatedRowHeight"),
        ("count: 2, estimatedRowHeight: 100001", "estimatedRowHeight"),
        ("count: 2, gap: NaN", "gap"),
        ("count: 2, gap: Infinity", "gap"),
        ("count: 2, gap: -1", "gap"),
        ("count: 2, gap: 100001", "gap"),
    ];
    for (props, want) in cases {
        let src = format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render() {{ return ui.virtualList({{ {props}, renderRow() {{ return ui.box({{}}); }} }}); }} }};"
        );
        let script = Script::new("vlist_bounds", Sources::single(src.as_str()));
        let start = rune::time::now();
        let _ = script.render_uncached::<()>("render", true);
        let elapsed = start.elapsed();
        assert!(
            script.log().iter().any(|l| l.message.contains(want)),
            "expected `{want}` for `{props}`, got {:?}",
            script.log()
        );
        assert!(elapsed.as_millis() < 50, "`{props}` took {elapsed:?}");
        let mut rt = Runtime::new(
            script,
            |s: &Script, cx: &mut Cx<Script>| s.view(cx),
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
    }
}

/// Unkeyed `ui.virtualList` rows borrow static decimal keys for indices `0..1024` and format
/// larger indices into the caller's stack buffer with zero heap allocations.
#[test]
fn unkeyed_virtual_list_borrows_static_small_index_keys() {
    for i in 0..super::SMALL_INDEX_KEYS_LEN {
        let mut buf = [0u8; super::MAX_USIZE_BYTES];
        let key = super::format_index_key(&mut buf, i);
        let ptr = key.as_ptr();
        assert_eq!(key, i.to_string());
        assert!(
            super::SMALL_INDEX_STR
                .as_bytes()
                .as_ptr_range()
                .contains(&ptr),
            "index {i} must borrow from the static decimal table"
        );
    }
    for i in [
        super::SMALL_INDEX_KEYS_LEN,
        super::SMALL_INDEX_KEYS_LEN + 1,
        9_999,
        50_000,
        usize::MAX,
    ] {
        let mut buf = [0u8; super::MAX_USIZE_BYTES];
        let key = super::format_index_key(&mut buf, i);
        let ptr = key.as_ptr();
        assert_eq!(key, i.to_string());
        assert!(
            buf.as_ptr_range().contains(&ptr),
            "index {i} must format into the stack buffer"
        );
    }

    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.virtualList({
            key: "unkeyed_list",
            w: 200,
            h: 120,
            count: 1030,
            estimatedRowHeight: 30,
            renderRow(i) {
                return ui.box({ w: 200, h: 30 }, [ui.text("row-" + i)]);
            },
        });
    },
};
"#;
    let script = Script::new("unkeyed_vlist", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
    assert!(rt.find("0").is_some(), "row 0 mounted under borrowed key \"0\"");
    assert!(rt.find("3").is_some(), "row 3 mounted under borrowed key \"3\"");
}

/// Multi-batch `ui.virtualList` (65 and 130 rows, spanning multiple `ROW_KEY_BATCH` chunks below
/// the 256-row frame-zero prefix threshold) calls `rowKey(i)` once per row on initial mount,
/// version bumps, and reorders, keeping probe and memo keys consistent on stateful callbacks.
#[test]
fn virtual_list_calls_row_key_once_per_row_across_batches() {
    for count in [65usize, 130] {
        let src = format!(
            r#"
const ui = require("@rune/ui");
const count = {count};
let ids = [];
const keyCalls = [];
for (let i = 0; i < count; i += 1) {{
    ids.push("item-" + i);
    keyCalls.push(0);
}}
let listVersion = 1;
let rowBuilds = 0;
function resetCalls() {{
    for (let i = 0; i < count; i += 1) keyCalls[i] = 0;
}}
module.exports = {{
    render() {{
        return ui.virtualList({{
            key: "vlist",
            w: 200,
            h: 300,
            count: ids.length,
            estimatedRowHeight: 30,
            version: listVersion,
            rowKey(i) {{
                keyCalls[i] += 1;
                return ids[i] + "-c" + keyCalls[i];
            }},
            renderRow(i) {{
                rowBuilds += 1;
                return ui.box({{ w: 200, h: 30 }}, [ui.text(ids[i])]);
            }},
        }});
    }},
    bumpVersion() {{
        listVersion += 1;
        resetCalls();
    }},
    reorder() {{
        const next = [];
        for (let i = count - 1; i >= 0; i -= 1) next.push(ids[i]);
        ids = next;
        listVersion += 1;
        resetCalls();
    }},
    stats() {{
        let total = 0;
        let max = 0;
        for (let i = 0; i < count; i += 1) {{
            total += keyCalls[i];
            if (keyCalls[i] > max) max = keyCalls[i];
        }}
        return {{ total, max, rowBuilds, keyCalls }};
    }},
}};
"#
        );
        let name = format!("vlist_row_key_once_{count}");
        let script = Script::new(&name, Sources::single(src.as_str()));
        assert!(script.error().is_none(), "start: {:?}", script.error());
        let mut rt = Runtime::new(
            script,
            |s: &Script, cx: &mut Cx<Script>| s.view(cx),
            (200.0, 300.0),
            Env::new(true, 1.0),
        );
        let ones = Data::List((0..count).map(|_| 1.into()).collect());

        rt.frame(0.0);
        assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
        let s0 = eval_state(&rt.state, "stats");
        let b0 = s0.get("rowBuilds").as_i64().unwrap_or(0);
        assert!(b0 > 0, "count={count}: initial mount must build visible rows");
        assert_eq!(s0.get("total").as_i64(), Some(count as i64));
        assert_eq!(s0.get("max").as_i64(), Some(1));
        assert_eq!(s0.get("keyCalls"), &ones);
        assert!(rt.find("item-0-c1").is_some());
        assert!(rt.find("item-0-c2").is_none());

        // Version bump with unchanged keys scans all rows and rebuilds visible rows without
        // re-calling `rowKey` for batch 0.
        assert!(rt.state.call("bumpVersion", []).is_ok(), "bumpVersion");
        rt.invalidate();
        rt.frame(0.016);
        let s1 = eval_state(&rt.state, "stats");
        let b1 = s1.get("rowBuilds").as_i64().unwrap_or(0);
        assert!(b1 > b0, "count={count}: version bump must rebuild visible rows");
        assert_eq!(s1.get("total").as_i64(), Some(count as i64));
        assert_eq!(s1.get("max").as_i64(), Some(1));
        assert_eq!(s1.get("keyCalls"), &ones);
        assert!(rt.find("item-0-c1").is_some());
        assert!(rt.find("item-0-c2").is_none());

        // Reorder + version bump also probes and builds each row with a single `rowKey` call.
        assert!(rt.state.call("reorder", []).is_ok(), "reorder");
        rt.invalidate();
        rt.frame(0.032);
        let s2 = eval_state(&rt.state, "stats");
        assert_eq!(s2.get("total").as_i64(), Some(count as i64));
        assert_eq!(s2.get("max").as_i64(), Some(1));
        assert_eq!(s2.get("keyCalls"), &ones);
        let b2 = s2.get("rowBuilds").as_i64().unwrap_or(0);
        assert!(b2 > b1, "count={count}: reorder version bump must rebuild visible rows");
        let moved_first = format!("item-{}-c1", count - 1);
        let moved_dup = format!("item-{}-c2", count - 1);
        assert!(
            rt.find(&moved_first).is_some() || rt.find("item-0-c1").is_some(),
            "count={count}: reordered mounted row must keep its single-call key"
        );
        assert!(rt.find("item-0-c2").is_none());
        assert!(rt.find(&moved_dup).is_none());
    }
}

/// `KeyCache` retains multiple aligned `ROW_KEY_BATCH` windows in one flat arena up to
/// `KEY_CACHE_CAP`, preserves probe-vs-memo parity on stateful fetches, distinguishes `""` from
/// missing/short/empty batch fallback, and saturates near `usize::MAX`.
#[test]
fn key_cache_multi_batch_edges_and_cap() {
    use std::cell::RefCell;

    for count in [65usize, 130] {
        let cache = RefCell::new(super::KeyCache::new());
        let calls = RefCell::new(vec![0usize; count]);
        let fetches = RefCell::new(Vec::new());
        let probe = |i: usize| {
            super::with_row_key(
                &cache,
                count,
                i,
                |start, end| {
                    assert!(
                        cache.try_borrow_mut().is_ok(),
                        "cache must not stay borrowed during batch fetch"
                    );
                    fetches.borrow_mut().push((start, end));
                    let mut c = calls.borrow_mut();
                    Some(
                        (start..end)
                            .map(|idx| {
                                c[idx] += 1;
                                format!("k{idx:04}-c{}", c[idx])
                            })
                            .collect(),
                    )
                },
                str::to_owned,
            )
        };
        let probed: Vec<String> = (0..count).map(&probe).collect();
        let memo_pass: Vec<String> = (0..count).map(&probe).collect();
        assert_eq!(probed, memo_pass, "probe and memo keys must match");
        assert!(calls.borrow().iter().all(|&n| n == 1));
        assert_eq!(cache.borrow().spans.len(), count);
        assert_eq!(
            cache.borrow().batches.len(),
            count.div_ceil(super::ROW_KEY_BATCH)
        );
        assert_eq!(fetches.borrow().len(), count.div_ceil(super::ROW_KEY_BATCH));
    }

    // Out-of-order batch fetches keep `batches` strictly sorted and hit without refetching.
    let ooo = RefCell::new(super::KeyCache::new());
    let mut ooo_fetches = 0usize;
    for i in [199usize, 5, 100, 130, 5, 199, 100, 130] {
        let got = super::with_row_key(
            &ooo,
            200,
            i,
            |start, end| {
                ooo_fetches += 1;
                Some((start..end).map(|idx| format!("r{idx}")).collect())
            },
            str::to_owned,
        );
        assert_eq!(got, format!("r{i}"));
    }
    assert_eq!(ooo_fetches, 4);
    let bases: Vec<usize> = ooo.borrow().batches.iter().map(|b| b.base).collect();
    assert_eq!(bases, [0, 64, 128, 192]);

    // Empty keys and multi-byte UTF-8 stay distinct from index fallback without extra fetches.
    let utf8_cache = RefCell::new(super::KeyCache::new());
    let mut calls = 0usize;
    let expected = ["", "\u{03b1}\u{03b2}", "", "\u{1f680}"];
    for pass in 0..2 {
        for (idx, want) in expected.iter().enumerate() {
            let got = super::with_row_key(
                &utf8_cache,
                expected.len(),
                idx,
                |start, end| {
                    assert_eq!((start, end), (0, 4));
                    calls += 1;
                    Some(expected.iter().map(|s| (*s).to_owned()).collect())
                },
                str::to_owned,
            );
            assert_eq!(got, *want, "pass={pass} idx={idx}");
        }
    }
    assert_eq!(calls, 1);

    // Short batch, empty batch, `None` (detached), and over-long batch handling.
    let short_cache = RefCell::new(super::KeyCache::new());
    let mut short_fetches = 0usize;
    let got = super::with_row_key(
        &short_cache,
        70,
        10,
        |_, _| {
            short_fetches += 1;
            Some(vec!["only0".to_owned(), String::new()])
        },
        str::to_owned,
    );
    assert_eq!(got, "10");
    for (idx, want) in [(0usize, "only0"), (1, ""), (10, "10")] {
        let hit = super::with_row_key(
            &short_cache,
            70,
            idx,
            |_, _| {
                short_fetches += 1;
                None
            },
            str::to_owned,
        );
        assert_eq!(hit, want, "idx={idx}");
    }
    assert_eq!(short_fetches, 1);
    // `None` (detached) falls back without caching or clobbering existing batches.
    assert_eq!(super::with_row_key(&short_cache, 70, 66, |_, _| None, str::to_owned), "66");
    assert_eq!(short_cache.borrow().batches.len(), 1);
    assert_eq!(super::with_row_key(&short_cache, 70, 0, |_, _| None, str::to_owned), "only0");
    // Empty `Some(vec![])` caches fallback spans for the batch.
    let mut empty_fetches = 0usize;
    let got_empty = super::with_row_key(
        &short_cache,
        70,
        65,
        |_, _| {
            empty_fetches += 1;
            Some(Vec::new())
        },
        str::to_owned,
    );
    assert_eq!(got_empty, "65");
    assert_eq!(
        super::with_row_key(
            &short_cache,
            70,
            66,
            |_, _| {
                empty_fetches += 1;
                Some(Vec::new())
            },
            str::to_owned,
        ),
        "66"
    );
    assert_eq!(empty_fetches, 1);

    // Out-of-range and `usize::MAX` saturation.
    let edge_cache = RefCell::new(super::KeyCache::new());
    let mut edge_calls = 0usize;
    for (count, i) in [(0usize, 0usize), (10, 10), (10, 1024), (10, usize::MAX)] {
        let got = super::with_row_key(
            &edge_cache,
            count,
            i,
            |_, _| {
                edge_calls += 1;
                None
            },
            str::to_owned,
        );
        assert_eq!(got, i.to_string());
    }
    assert_eq!(edge_calls, 0);
    let edge_i = usize::MAX - 1;
    let edge_start = (edge_i / super::ROW_KEY_BATCH) * super::ROW_KEY_BATCH;
    let mut edge_range = None;
    let edge = super::with_row_key(
        &edge_cache,
        usize::MAX,
        edge_i,
        |start, end| {
            edge_range = Some((start, end));
            None
        },
        str::to_owned,
    );
    assert_eq!(edge_range, Some((edge_start, usize::MAX)));
    assert_eq!(edge, edge_i.to_string());

    // Excess entries beyond `ROW_KEY_BATCH` are ignored cleanly.
    let overlong: Vec<String> = (0..super::ROW_KEY_BATCH + 6).map(|n| n.to_string()).collect();
    edge_cache.borrow_mut().insert(0, super::ROW_KEY_BATCH, &overlong);
    assert_eq!(edge_cache.borrow().spans.len(), super::ROW_KEY_BATCH);
    assert!(matches!(
        edge_cache.borrow().get(super::ROW_KEY_BATCH - 1),
        Some(super::CachedKey::Str("63"))
    ));
    assert!(edge_cache.borrow().get(super::ROW_KEY_BATCH).is_none());

    // Cap at `KEY_CACHE_CAP`: earlier batches stay retained; batches past the cap are served
    // directly without growing `spans` or evicting existing entries.
    let cap_cache = RefCell::new(super::KeyCache::new());
    let total = super::KEY_CACHE_CAP + super::ROW_KEY_BATCH;
    let batch_count = super::KEY_CACHE_CAP / super::ROW_KEY_BATCH;
    for b in 0..batch_count {
        let base = b * super::ROW_KEY_BATCH;
        let got = super::with_row_key(
            &cap_cache,
            total,
            base,
            |_, _| Some(vec![String::new(); super::ROW_KEY_BATCH]),
            str::to_owned,
        );
        assert_eq!(got, "");
    }
    assert_eq!(cap_cache.borrow().spans.len(), super::KEY_CACHE_CAP);
    assert_eq!(cap_cache.borrow().batches.len(), batch_count);
    let over0 = super::with_row_key(
        &cap_cache,
        total,
        super::KEY_CACHE_CAP,
        |_, _| Some(vec!["overflow-0".to_owned()]),
        str::to_owned,
    );
    assert_eq!(over0, "overflow-0");
    assert_eq!(cap_cache.borrow().spans.len(), super::KEY_CACHE_CAP);
    let over1 = super::with_row_key(
        &cap_cache,
        total,
        super::KEY_CACHE_CAP,
        |_, _| Some(vec!["overflow-1".to_owned()]),
        str::to_owned,
    );
    assert_eq!(over1, "overflow-1");
    let over_short = super::with_row_key(
        &cap_cache,
        total,
        super::KEY_CACHE_CAP + 5,
        |_, _| Some(vec!["only".to_owned()]),
        str::to_owned,
    );
    assert_eq!(over_short, (super::KEY_CACHE_CAP + 5).to_string());
    // Earlier cached entries remain intact without refetching.
    assert!(matches!(
        cap_cache.borrow().get(0),
        Some(super::CachedKey::Str(""))
    ));
    assert!(matches!(
        cap_cache.borrow().get(super::KEY_CACHE_CAP - 1),
        Some(super::CachedKey::Str(""))
    ));
}

/// `MemoKeyBuf::from_row_key` keeps `<= INLINE_KEY_BYTES` keys on the stack and spills losslessly
/// to the heap past that threshold, matching `<id>/<key>` and `<id>/<i>` verbatim.
#[test]
fn row_memo_key_buf_inline_and_overflow_parity() {
    use super::super::view::{INLINE_KEY_BYTES, MemoKeyBuf};

    for total in [
        INLINE_KEY_BYTES - 1,
        INLINE_KEY_BYTES,
        INLINE_KEY_BYTES + 1,
        INLINE_KEY_BYTES * 2,
    ] {
        let suffix = "x".repeat(total - 5);
        let key = MemoKeyBuf::from_row_key("list", &suffix);
        assert_eq!(key.as_str(), format!("list/{suffix}"));
        assert_eq!(
            matches!(key, MemoKeyBuf::Inline { .. }),
            total <= INLINE_KEY_BYTES,
            "total={total}"
        );
    }

    let empty = MemoKeyBuf::from_row_key("", "");
    assert!(matches!(empty, MemoKeyBuf::Inline { .. }));
    assert_eq!(empty.as_str(), "/");

    let full_prefix = "p".repeat(INLINE_KEY_BYTES);
    let prefix_spill = MemoKeyBuf::from_row_key(&full_prefix, "");
    assert!(matches!(prefix_spill, MemoKeyBuf::Heap(_)));
    assert_eq!(prefix_spill.as_str(), format!("{full_prefix}/"));

    let fit_suffix = "s".repeat(INLINE_KEY_BYTES - 1);
    assert!(matches!(
        MemoKeyBuf::from_row_key("", &fit_suffix),
        MemoKeyBuf::Inline { .. }
    ));
    let spill_suffix = "s".repeat(INLINE_KEY_BYTES);
    let s_key = MemoKeyBuf::from_row_key("", &spill_suffix);
    assert!(matches!(s_key, MemoKeyBuf::Heap(_)));
    assert_eq!(s_key.as_str(), format!("/{spill_suffix}"));

    // Multi-byte UTF-8 boundary (125 + '/' + 2 = 128 inline; + 'a' = 129 heap, no truncation).
    let utf8_prefix = "a".repeat(INLINE_KEY_BYTES - 3);
    let utf8_fit = MemoKeyBuf::from_row_key(&utf8_prefix, "\u{00e9}");
    assert!(matches!(utf8_fit, MemoKeyBuf::Inline { .. }));
    assert_eq!(utf8_fit.as_str(), format!("{utf8_prefix}/\u{00e9}"));
    let utf8_spill = MemoKeyBuf::from_row_key(&utf8_prefix, "\u{00e9}a");
    assert!(matches!(utf8_spill, MemoKeyBuf::Heap(_)));
    assert_eq!(utf8_spill.as_str(), format!("{utf8_prefix}/\u{00e9}a"));

    // Index formatting parity across inline and heap boundaries.
    let near_limit = "p".repeat(INLINE_KEY_BYTES - 2);
    for (prefix, i) in [
        ("list@1", 0usize),
        ("list@1", 7),
        ("list@1", 1023),
        ("list@1", 1024),
        ("list@1", 50_000),
        ("list@1", usize::MAX),
        (near_limit.as_str(), 0),
        (near_limit.as_str(), 10),
        (near_limit.as_str(), usize::MAX),
    ] {
        let mut digits = [0u8; super::MAX_USIZE_BYTES];
        let key = MemoKeyBuf::from_row_key(prefix, super::format_index_key(&mut digits, i));
        let want = format!("{prefix}/{i}");
        assert_eq!(key.as_str(), want);
        assert_eq!(
            matches!(key, MemoKeyBuf::Inline { .. }),
            want.len() <= INLINE_KEY_BYTES,
            "prefix_len={} i={i}",
            prefix.len()
        );
    }
}
