//! `ui.virtualList` tests: single `rowKey` call per row and selective `rowVersions` reuse.

use mlua::Function;
use rune::{Cx, Env, Runtime};

use crate::{Data, Script, Sources};

fn eval_state(script: &Script, name: &str) -> Data {
    let f = script.module().expect("module").get::<Function>(name).expect("export");
    script.eval_fn::<Data>(&f, ()).expect("eval")
}

/// Existing behaviour that must not change: `rowVersions` rebuilds only the row whose version
/// moved while keeping unchanged sibling rows memoized.
#[test]
fn virtual_list_row_versions_rebuilds_only_changed_row() {
    let src = r#"
local ui = require("@rune/ui")
local builds = { 0, 0, 0, 0 }
local versions = { 1, 1, 1, 1 }
return {
    render = function()
        return ui.virtualList({
            key = "vlist",
            w = 200,
            h = 200,
            count = 4,
            estimatedRowHeight = 30,
            version = 1,
            rowVersions = versions,
            renderRow = function(i)
                builds[i] += 1
                return ui.box({ w = 200, h = 30 }, { ui.text("row-" .. i .. "-v" .. versions[i]) })
            end,
        })
    end,
    bumpSecond = function()
        versions[2] += 1
    end,
    builds = function()
        return builds
    end,
}
"#;
    let script = Script::new("vlist_row_versions", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(script, |s: &Script, cx: &mut Cx<Script>| s.view(cx), (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(eval_state(&rt.state, "builds"), Data::List(vec![1.into(), 1.into(), 1.into(), 1.into()]));

    // Unchanged frame hits memo without rebuilding any row.
    let calls_before = rt.state.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.state.metrics().vm_calls, calls_before, "steady virtualList must hit memo");

    // Bumping row 2's version rebuilds only row 2.
    rt.state.call("bumpSecond", []).expect("bump");
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        eval_state(&rt.state, "builds"),
        Data::List(vec![1.into(), 2.into(), 1.into(), 1.into()]),
        "only the row whose rowVersion changed should rebuild"
    );
}

/// `ui.virtualList` calls `rowKey(i)` at most once per row per list build (not once during key
/// collection and a second time inside the row builder), and re-keys cleanly on version bumps.
#[test]
fn virtual_list_calls_row_key_once_per_row_not_twice() {
    let src = r#"
local ui = require("@rune/ui")
local ids = { "a", "b", "c", "d", "e", "f" }
local listVersion = 1
local keyCalls = { 0, 0, 0, 0, 0, 0 }
local rowBuilds = 0
return {
    render = function()
        return ui.virtualList({
            key = "vlist",
            w = 200,
            h = 300,
            count = #ids,
            estimatedRowHeight = 30,
            version = listVersion,
            rowKey = function(i)
                keyCalls[i] += 1
                return ids[i]
            end,
            renderRow = function(i)
                rowBuilds += 1
                return ui.box({ w = 200, h = 30 }, { ui.text(ids[i]) })
            end,
        })
    end,
    reorder = function()
        ids = { "f", "e", "d", "c", "b", "a" }
        listVersion += 1
        for i = 1, #keyCalls do keyCalls[i] = 0 end
    end,
    stats = function()
        return { keyCalls = keyCalls, rowBuilds = rowBuilds }
    end,
}
"#;
    let script = Script::new("vlist_row_key_once", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(script, |s: &Script, cx: &mut Cx<Script>| s.view(cx), (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "unexpected logs: {:?}", rt.state.log());

    let s0 = eval_state(&rt.state, "stats");
    assert_eq!(s0.get("rowBuilds").as_i64(), Some(6), "all 6 rows mounted");
    assert_eq!(
        s0.get("keyCalls"),
        &Data::List(vec![1.into(), 1.into(), 1.into(), 1.into(), 1.into(), 1.into()]),
        "rowKey must be called once per row on initial build, not twice"
    );

    // Reordering with a version bump also calls rowKey once per row, not 2-3 times.
    rt.state.call("reorder", []).expect("reorder");
    rt.invalidate();
    rt.frame(0.016);
    let s1 = eval_state(&rt.state, "stats");
    assert_eq!(
        s1.get("keyCalls"),
        &Data::List(vec![1.into(), 1.into(), 1.into(), 1.into(), 1.into(), 1.into()]),
        "rowKey must be called once per row on rekey/reorder too"
    );
}
