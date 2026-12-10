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

/// Unkeyed `ui.virtualList` rows borrow static decimal keys for indices `0..1024` (zero per-key
/// heap allocations) and fall back to owned decimal strings for `>= 1024`.
#[test]
fn unkeyed_virtual_list_borrows_static_small_index_keys() {
    use std::borrow::Cow;

    for i in 0..super::SMALL_INDEX_KEYS_LEN {
        let key = super::unkeyed_row_key(i);
        assert!(
            matches!(key, Cow::Borrowed(_)),
            "index {i} must return Cow::Borrowed, got {key:?}"
        );
        assert_eq!(key.as_ref(), i.to_string());
    }
    for i in [
        super::SMALL_INDEX_KEYS_LEN,
        super::SMALL_INDEX_KEYS_LEN + 1,
        50_000,
    ] {
        let key = super::unkeyed_row_key(i);
        assert!(
            matches!(key, Cow::Owned(_)),
            "index {i} must return Cow::Owned, got {key:?}"
        );
        assert_eq!(key.as_ref(), i.to_string());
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
