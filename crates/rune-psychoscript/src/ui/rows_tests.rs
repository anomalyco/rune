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

/// `KeyBatch` caches one aligned `ROW_KEY_BATCH` window, reuses its arena buffer across refills,
/// preserves empty and multi-byte UTF-8 keys, and falls back to decimal indices on short, empty,
/// missing, or out-of-range fetches.
#[test]
fn key_batch_window_refill_edges_and_fallbacks() {
    use std::cell::RefCell;

    let cache = RefCell::new(super::KeyBatch::new());
    let mut fetches = Vec::new();
    let probe = |count: usize, i: usize, fetches: &mut Vec<(usize, usize)>| {
        super::with_row_key(
            &cache,
            count,
            i,
            |start, end| {
                assert!(
                    cache.try_borrow_mut().is_ok(),
                    "cache must not stay borrowed during batch fetch"
                );
                fetches.push((start, end));
                Some((start..end).map(|idx| format!("k{idx:04}")).collect())
            },
            str::to_owned,
        )
    };

    assert_eq!(probe(130, 0, &mut fetches), "k0000");
    assert_eq!(probe(130, 63, &mut fetches), "k0063");
    assert_eq!(fetches, [(0, 64)]);

    let (cap_before, ptr_before) = {
        let batch = cache.borrow();
        (batch.arena.capacity(), batch.arena.as_ptr())
    };
    assert_eq!(probe(130, 64, &mut fetches), "k0064");
    assert_eq!(probe(130, 127, &mut fetches), "k0127");
    assert_eq!(fetches, [(0, 64), (64, 128)]);
    {
        let batch = cache.borrow();
        assert_eq!(batch.arena.capacity(), cap_before);
        assert_eq!(batch.arena.as_ptr(), ptr_before);
    }

    assert_eq!(probe(130, 129, &mut fetches), "k0129");
    assert_eq!(probe(130, 128, &mut fetches), "k0128");
    assert_eq!(probe(130, 5, &mut fetches), "k0005");
    assert_eq!(probe(130, 0, &mut fetches), "k0000");
    assert_eq!(fetches, [(0, 64), (64, 128), (128, 130), (0, 64)]);

    // Out-of-range indices never fetch and reuse decimal fallback (including >= 1024).
    fetches.clear();
    assert_eq!(probe(0, 0, &mut fetches), "0");
    assert_eq!(probe(10, 10, &mut fetches), "10");
    assert_eq!(probe(10, 1024, &mut fetches), "1024");
    assert_eq!(probe(10, usize::MAX, &mut fetches), usize::MAX.to_string());
    assert!(fetches.is_empty());

    // Empty keys and multi-byte UTF-8 round-trip verbatim without extra fetches.
    let utf8_cache = RefCell::new(super::KeyBatch::new());
    let mut calls = 0usize;
    let expected = ["", "\u{03b1}\u{03b2}", "", "\u{1f680}"];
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
        assert_eq!(got, *want);
    }
    assert_eq!(calls, 1);

    // Short batch, empty batch, `None` (detached), and over-long batch handling.
    let short_cache = RefCell::new(super::KeyBatch::new());
    let got = super::with_row_key(
        &short_cache,
        70,
        10,
        |_, _| Some(vec!["only0".to_owned(), "only1".to_owned()]),
        str::to_owned,
    );
    assert_eq!(got, "10");
    let hit = super::with_row_key(&short_cache, 70, 1, |_, _| None, str::to_owned);
    assert_eq!(hit, "only1");
    let detached = super::with_row_key(&short_cache, 70, 66, |_, _| None, str::to_owned);
    assert_eq!(detached, "66");
    let still_cached = super::with_row_key(&short_cache, 70, 0, |_, _| None, str::to_owned);
    assert_eq!(still_cached, "only0");
    let empty = super::with_row_key(&short_cache, 70, 65, |_, _| Some(Vec::new()), str::to_owned);
    assert_eq!(empty, "65");

    // Near `usize::MAX`, `end` saturates instead of overflowing.
    let edge_i = usize::MAX - 1;
    let edge_start = (edge_i / super::ROW_KEY_BATCH) * super::ROW_KEY_BATCH;
    let mut edge_range = None;
    let edge = super::with_row_key(
        &short_cache,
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

    // Excess entries beyond `ROW_KEY_BATCH` are ignored cleanly without out-of-bounds writes.
    let overlong: Vec<String> = (0..super::ROW_KEY_BATCH + 6).map(|n| n.to_string()).collect();
    short_cache.borrow_mut().populate(0, &overlong);
    assert_eq!(short_cache.borrow().get(super::ROW_KEY_BATCH - 1), Some("63"));
    assert_eq!(short_cache.borrow().get(super::ROW_KEY_BATCH), None);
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
