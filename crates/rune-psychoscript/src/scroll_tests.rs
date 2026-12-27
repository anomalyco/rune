//! `onScroll` delivery, coalescing, deduplication, virtualList integration, and `ScrollState` cap tests.

use rune::{Cx, Env, Runtime};

use crate::{Data, Script, Sources};

/// `onScroll` delivers `kind = "scroll"`, `key`, `x`, `y`, `maxX`, `maxY`, and clamped `fy`,
/// deduplicates unchanged `(offset, max)` across re-renders, and keeps idle scripts out of the VM.
#[test]
fn on_scroll_delivers_offsets_and_deduplicates_rerenders() {
    let src = r#"
const ui = require("@rune/ui");
let calls = 0;
let bumps = 0;
let last = null;
module.exports = {
    render() {
        const children = [];
        for (let i = 1; i <= 10; i += 1) {
            children.push(ui.box({ key: `row-${i}`, w: 200, h: 50 }));
        }
        return ui.col({ w: 200, h: 140 }, [
            ui.row({ key: "bump", w: 200, h: 40, onPress() { bumps += 1; } }, [ui.text(`${bumps}`)]),
            ui.col({
                key: "feed",
                w: 200,
                h: 100,
                scrollY: true,
                onScroll(e) {
                    calls += 1;
                    last = e;
                },
            }, children),
        ]);
    },
    state() {
        return { calls, bumps, last };
    },
};
"#;
    let script = Script::new("on_scroll_basic", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.frame(0.016);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );

    let s0 = rt.state.query("state", []).expect("state");
    assert_eq!(
        s0.get("calls").as_i64(),
        Some(1),
        "initial layout delivers once"
    );
    assert_eq!(s0.get("last").get("kind").as_str(), Some("scroll"));
    assert_eq!(s0.get("last").get("key").as_str(), Some("feed"));
    assert_eq!(s0.get("last").get("x").as_f64(), Some(0.0));
    assert_eq!(s0.get("last").get("y").as_f64(), Some(0.0));
    assert_eq!(s0.get("last").get("maxX").as_f64(), Some(0.0));
    assert_eq!(s0.get("last").get("maxY").as_f64(), Some(400.0));
    assert_eq!(s0.get("last").get("fy").as_f64(), Some(0.0));

    let vm_idle = rt.state.metrics().vm_calls;
    for _ in 0..10 {
        assert!(!rt.frame(0.016), "idle scroll view must not ask for frames");
    }
    assert_eq!(
        rt.state.metrics().vm_calls,
        vm_idle,
        "idle frames must not enter VM"
    );

    let (bx, by) = rt.find("bump").expect("bump button");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.016);
    rt.frame(0.016);
    let s1 = rt.state.query("state", []).expect("state after bump");
    assert_eq!(s1.get("bumps").as_i64(), Some(1));
    assert_eq!(
        s1.get("calls").as_i64(),
        Some(1),
        "unchanged re-render must not re-fire onScroll"
    );

    rt.update(|_, tx| {
        tx.scroll_to_y("feed", 100.0);
    });
    rt.frame(0.016);
    rt.frame(0.016);
    let s2 = rt.state.query("state", []).expect("state after scroll");
    assert_eq!(s2.get("calls").as_i64(), Some(2));
    assert_eq!(s2.get("last").get("y").as_f64(), Some(100.0));
    assert_eq!(s2.get("last").get("maxY").as_f64(), Some(400.0));
    let fy = s2.get("last").get("fy").as_f64().expect("fy");
    assert!((fy - 0.25).abs() < 1e-4, "expected fy=0.25, got {fy}");

    rt.update(|_, tx| {
        tx.scroll_to_y("feed", 400.0);
    });
    rt.frame(0.016);
    rt.frame(0.016);
    let s3 = rt.state.query("state", []).expect("state at bottom");
    assert_eq!(s3.get("calls").as_i64(), Some(3));
    assert_eq!(s3.get("last").get("y").as_f64(), Some(400.0));
    assert_eq!(s3.get("last").get("fy").as_f64(), Some(1.0));

    let vm_settled = rt.state.metrics().vm_calls;
    for _ in 0..30 {
        if !rt.frame(0.016) {
            break;
        }
    }
    for _ in 0..10 {
        assert!(
            !rt.frame(0.016),
            "settled scroll view must not ask for frames"
        );
    }
    assert_eq!(
        rt.state.metrics().vm_calls,
        vm_settled,
        "settled frames must not enter VM"
    );
}

/// When `maxY == 0`, `fy` is `0`, keyless scroll views omit `key`, and horizontal `scrollX`
/// reports `x` and `maxX`.
#[test]
fn on_scroll_zero_max_fy_keyless_and_horizontal() {
    let src = r#"
const ui = require("@rune/ui");
let flat = null;
let horiz = null;
module.exports = {
    render() {
        return ui.col({ w: 200, h: 200 }, [
            ui.col({
                w: 200,
                h: 100,
                scrollY: true,
                onScroll(e) { flat = e; },
            }, [ui.box({ w: 200, h: 40 })]),
            ui.row({
                key: "strip",
                w: 200,
                h: 100,
                scrollX: true,
                onScroll(e) { horiz = e; },
            }, [ui.box({ w: 500, h: 100 })]),
        ]);
    },
    state() {
        return { flat, horiz };
    },
};
"#;
    let script = Script::new("on_scroll_edges", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.frame(0.016);

    let s0 = rt.state.query("state", []).expect("state");
    assert_eq!(s0.get("flat").get("kind").as_str(), Some("scroll"));
    assert_eq!(
        s0.get("flat").get("key"),
        &Data::Nil,
        "keyless scroll view omits key"
    );
    assert_eq!(s0.get("flat").get("maxY").as_f64(), Some(0.0));
    assert_eq!(
        s0.get("flat").get("fy").as_f64(),
        Some(0.0),
        "fy must be 0 when maxY == 0"
    );

    assert_eq!(s0.get("horiz").get("key").as_str(), Some("strip"));
    assert_eq!(s0.get("horiz").get("maxX").as_f64(), Some(300.0));
    assert_eq!(s0.get("horiz").get("maxY").as_f64(), Some(0.0));
    assert_eq!(s0.get("horiz").get("fy").as_f64(), Some(0.0));

    rt.update(|_, tx| {
        tx.scroll_to_x("strip", 120.0);
    });
    rt.frame(0.016);
    rt.frame(0.016);
    let s1 = rt.state.query("state", []).expect("state after scroll_x");
    assert_eq!(s1.get("horiz").get("x").as_f64(), Some(120.0));
    assert_eq!(s1.get("horiz").get("maxX").as_f64(), Some(300.0));
    assert_eq!(s1.get("horiz").get("fy").as_f64(), Some(0.0));
}

/// Multiple scroll moves before `poll` coalesce per viewport (newest `ScrollPos` wins), returning
/// to the last delivered offset before `poll` drops the pending event, and `Script::reload` resets
/// scroll tracking.
#[test]
fn on_scroll_coalesces_moves_before_poll_and_clears_on_reload() {
    let src = r#"
const ui = require("@rune/ui");
let calls = 0;
let lastY = -1;
module.exports = {
    render() {
        const children = [];
        for (let i = 1; i <= 10; i += 1) {
            children.push(ui.box({ key: `r-${i}`, w: 200, h: 50 }));
        }
        return ui.col({ w: 200, h: 100 }, [
            ui.col({
                key: "scroller",
                w: 200,
                h: 100,
                scrollY: true,
                onScroll(e) {
                    calls += 1;
                    lastY = e.y;
                },
            }, children),
        ]);
    },
    state() {
        return { calls, lastY };
    },
};
"#;
    let script = Script::new("on_scroll_coalesce", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.update_if(|s, tx| s.poll(0.016, tx)),
        "initial layout scroll queued"
    );
    rt.frame(0.016);
    assert_eq!(
        rt.state
            .query("state", [])
            .expect("s0")
            .get("calls")
            .as_i64(),
        Some(1)
    );

    rt.update(|_, tx| {
        tx.scroll_to_y("scroller", 60.0);
    });
    rt.frame(0.016);
    rt.update(|_, tx| {
        tx.scroll_to_y("scroller", 180.0);
    });
    rt.frame(0.016);
    assert!(rt.update_if(|s, tx| s.poll(0.048, tx)));
    let s1 = rt.state.query("state", []).expect("s1");
    assert_eq!(
        s1.get("calls").as_i64(),
        Some(2),
        "two moves before poll must coalesce into one callback"
    );
    assert_eq!(
        s1.get("lastY").as_f64(),
        Some(180.0),
        "newest scroll position wins"
    );

    rt.update(|_, tx| {
        tx.scroll_to_y("scroller", 240.0);
    });
    rt.frame(0.016);
    rt.update(|_, tx| {
        tx.scroll_to_y("scroller", 180.0);
    });
    rt.frame(0.016);
    assert!(
        !rt.update_if(|s, tx| s.poll(0.080, tx)),
        "net-zero scroll before poll must not wake script"
    );
    assert_eq!(
        rt.state
            .query("state", [])
            .expect("s2")
            .get("calls")
            .as_i64(),
        Some(2)
    );

    rt.state.reload(Sources::single(src)).expect("reload");
    rt.invalidate();
    rt.frame(0.016);
    assert!(
        rt.update_if(|s, tx| s.poll(0.096, tx)),
        "reloaded script receives fresh scroll state"
    );
    let s3 = rt.state.query("state", []).expect("s3");
    assert_eq!(s3.get("calls").as_i64(), Some(1));
    assert_eq!(s3.get("lastY").as_f64(), Some(180.0));
}

/// `onScroll` works on `ui.virtualList` and rejects non-function values on both containers and
/// virtual lists.
#[test]
fn on_scroll_works_on_virtual_list_and_validates_type() {
    let src = r#"
const ui = require("@rune/ui");
let last = null;
let calls = 0;
module.exports = {
    render() {
        return ui.col({ w: 200, h: 100 }, [
            ui.virtualList({
                key: "vlist",
                w: 200,
                h: 100,
                count: 30,
                estimatedRowHeight: 30,
                renderRow(i) {
                    return ui.box({ w: 200, h: 30 }, [ui.text(`row ${i}`)]);
                },
                onScroll(e) {
                    calls += 1;
                    last = e;
                },
            }),
        ]);
    },
    state() {
        return { calls, last };
    },
};
"#;
    let script = Script::new("on_scroll_vlist", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    rt.frame(0.016);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );
    let s0 = rt.state.query("state", []).expect("s0");
    assert_eq!(s0.get("calls").as_i64(), Some(1));
    assert_eq!(s0.get("last").get("key").as_str(), Some("vlist"));
    assert!(s0.get("last").get("maxY").as_f64().unwrap_or(0.0) > 0.0);

    rt.update(|_, tx| {
        tx.scroll_to_y("vlist", 150.0);
    });
    rt.frame(0.016);
    rt.frame(0.016);
    let s1 = rt.state.query("state", []).expect("s1");
    assert_eq!(s1.get("calls").as_i64(), Some(2));
    assert_eq!(s1.get("last").get("y").as_f64(), Some(150.0));
    assert!(s1.get("last").get("fy").as_f64().unwrap_or(0.0) > 0.0);

    for (name, bad_src) in [
        (
            "bad_col",
            r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.col({ scrollY: true, onScroll: 42 }); } };"#,
        ),
        (
            "bad_vlist",
            r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.virtualList({ count: 1, renderRow() { return ui.box({}); }, onScroll: "nope" }); } };"#,
        ),
    ] {
        let bad = Script::new(name, Sources::single(bad_src));
        let _ = bad.render_uncached::<()>("render", true);
        assert!(
            bad.log()
                .iter()
                .any(|l| l.message.contains("onScroll must be a function")),
            "{name} must log type error, got {:?}",
            bad.log()
        );
    }
}

/// `ScrollState` bounds both its last-delivered and pending maps at `TRACK_CAP`.
#[test]
fn scroll_state_respects_track_cap() {
    let mut state = crate::scroll::ScrollState::default();
    for i in 0..(crate::scroll::TRACK_CAP + 32) {
        let path: Box<str> = format!("root/scroll-{i}").into();
        let snap = crate::scroll::ScrollSnapshot {
            offset: [0.0, i as f32],
            max: [0.0, 1000.0],
        };
        state.record_last(path, snap);
    }
    assert_eq!(state.last_len(), crate::scroll::TRACK_CAP);
    assert_eq!(state.pending_len(), 0);
}

/// `ScrollState` backs its script-keyed maps with SipHash (`std::collections::HashMap`), keeps
/// `last_scroll_to` bounded at `SCROLL_TO_CAP`, preserves FIFO ordering and single-viewport
/// fast-path delivery, and reuses `pending`/`order` capacities until `trim_idle()` releases them.
#[test]
fn scroll_state_uses_siphash_reuses_pending_buffers_and_caps_scroll_to() {
    fn assert_siphash_map<K, V>(_: &std::collections::HashMap<K, V>) {}

    let mut state = super::ScrollState::default();
    assert_siphash_map(&state.last);
    assert_siphash_map(&state.pending);
    assert_siphash_map(&state.last_scroll_to);

    for i in 0..(super::SCROLL_TO_CAP + 16) {
        let key = format!("list-{i}");
        assert!(state.should_scroll_to(&key, i));
        let id = state.alloc_scroll_to_id();
        state.queue_scroll_to(id, std::rc::Rc::from("render"), key.clone(), key, format!("row-{i}"), i, false);
    }
    assert_eq!(state.last_scroll_to.len(), super::SCROLL_TO_CAP);
    assert_eq!(state.take_scroll_to().len(), super::SCROLL_TO_CAP + 16);
    state.clear();
    assert_eq!(state.last_scroll_to.len(), 0);
    state.trim();
    assert_eq!(state.last_scroll_to.capacity(), 0);

    let src = r#"
const ui = require("@rune/ui");
const seen = [];
module.exports = {
    render() {
        const make = (key) => {
            const rows = [];
            for (let i = 0; i < 6; i += 1) rows.push(ui.box({ key: `${key}-${i}`, w: 100, h: 40 }));
            return ui.col({ key, w: 100, h: 60, scrollY: true, onScroll(e) { seen.push(`${e.key}:${e.y}`); } }, rows);
        };
        return ui.col({ w: 100, h: 120 }, [make("a"), make("b")]);
    },
    seen() { return seen.join(","); },
};
"#;
    let script = Script::new("scroll_reuse", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (100.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.update_if(|s, tx| s.poll(0.016, tx)));
    rt.frame(0.016);
    let (pending_cap, order_cap) = {
        let scroll = rt.state.inner.scroll.borrow();
        (scroll.pending.capacity(), scroll.order.capacity())
    };
    assert!(pending_cap > 0, "take_pending must keep pending capacity warm");
    assert!(order_cap > 0, "take_pending must keep order capacity warm");

    rt.update(|_, tx| {
        tx.scroll_to_y("b", 50.0);
    });
    rt.frame(0.016);
    rt.update(|_, tx| {
        tx.scroll_to_y("a", 30.0);
    });
    rt.frame(0.016);
    assert!(rt.update_if(|s, tx| s.poll(0.048, tx)));
    let after_multi = {
        let scroll = rt.state.inner.scroll.borrow();
        (scroll.pending.capacity(), scroll.order.capacity())
    };
    assert_eq!(after_multi, (pending_cap, order_cap));

    rt.update(|_, tx| {
        tx.scroll_to_y("a", 70.0);
    });
    rt.frame(0.016);
    assert!(rt.update_if(|s, tx| s.poll(0.064, tx)));
    let after_single = {
        let scroll = rt.state.inner.scroll.borrow();
        assert_eq!(scroll.pending.len(), 0);
        assert_eq!(scroll.order.len(), 0);
        (scroll.pending.capacity(), scroll.order.capacity())
    };
    assert_eq!(after_single, (pending_cap, order_cap));
    rt.state.trim_idle();
    let after_trim = {
        let scroll = rt.state.inner.scroll.borrow();
        (scroll.pending.capacity(), scroll.order.capacity())
    };
    assert_eq!(after_trim, (0, 0));

    let seen = rt.state.query("seen", []).expect("seen");
    let got = seen.as_str().expect("seen string");
    assert!(got.ends_with("b:50,a:30,a:70"), "unexpected scroll order: {got}");
}

/// `ui.virtualList` with `scrollToIndex` scrolls even when the list is the root returned by
/// `Script::surface`, `view.Memo`, `ui.each`, nested memos, single-element fragments,
/// `Script::render_fn`, an outer `virtualList`'s `renderRow`, or an inline (`scrollY: false`)
/// list inside `view.Memo`, without mis-rekeying an inner list wrapped in a same-keyed container.
#[test]
fn scroll_to_index_survives_memo_wrapper_key_replacement() {
    let src = r#"
import * as ui from "@rune/ui";
let y = 0;
const mkList = (extra) => ui.virtualList({
    key: "list",
    w: 100,
    h: 100,
    count: 100,
    estimatedRowHeight: 20,
    scrollToIndex: 50,
    onScroll(e) { y = e.y; },
    renderRow() { return ui.box({ w: 100, h: 20 }); },
    ...(extra || {}),
});
export const nested = () => <col key="root">{mkList()}</col>;
export const surfaceRoot = () => mkList();
export const memoRoot = view => <col key="root">{view.Memo("memo", 1, () => mkList())}</col>;
export const eachRoot = () => <col key="root">{ui.each(["a"], x => x, () => 1, () => mkList())}</col>;
export const nestedMemoRoot = view => view.Memo("inner", 1, () => mkList());
export const fragSurfaceRoot = () => <>{mkList()}</>;
export const fragMemoRoot = view => <col key="root">{view.Memo("frag-memo", 1, () => <>{mkList()}</>)}</col>;
export const rowListRoot = () => ui.virtualList({
    key: "outer",
    w: 100,
    h: 100,
    count: 1,
    estimatedRowHeight: 100,
    renderRow() { return mkList(); },
});
export const inlineMemoRoot = view => (
    <col key="vp" w={100} h={100} scrollY={true} onScroll={e => { y = e.y; }}>
        {view.Memo("inline-memo", 1, () => ui.virtualList({
            key: "list",
            scrollY: false,
            w: 100,
            count: 100,
            estimatedRowHeight: 20,
            scrollToIndex: 50,
            renderRow() { return ui.box({ w: 100, h: 20 }); },
        }))}
    </col>
);
export const inlineEachRoot = () => (
    <col key="vp" w={100} h={100} scrollY={true} onScroll={e => { y = e.y; }}>
        {ui.each(["a"], x => x, () => 1, () => ui.virtualList({
            key: "list",
            scrollY: false,
            w: 100,
            count: 100,
            estimatedRowHeight: 20,
            scrollToIndex: 50,
            renderRow() { return ui.box({ w: 100, h: 20 }); },
        }))}
    </col>
);
export const sameKeyWrapper = view => (
    <col key="root">
        {view.Memo("same-key-memo", 1, () => (
            <col key="list" w={100} h={100}>
                {mkList()}
            </col>
        ))}
    </col>
);
export const offset = () => y;
"#;

    for surface in [
        "nested",
        "surfaceRoot",
        "memoRoot",
        "eachRoot",
        "nestedMemoRoot",
        "fragSurfaceRoot",
        "fragMemoRoot",
        "rowListRoot",
        "inlineMemoRoot",
        "inlineEachRoot",
        "sameKeyWrapper",
    ] {
        let script = Script::new("scroll_to_root", Sources::new().with("init.tsx", src));
        assert!(script.error().is_none(), "{surface}: {:?}", script.error());
        let mut rt = Runtime::new(
            (script, surface),
            |s: &(Script, &'static str), cx: &mut Cx<_>| s.0.surface(cx, s.1),
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.poll = Some(|s, now, tx| s.0.poll(now, tx));
        for _ in 0..10 {
            rt.frame(0.016);
        }
        assert!(
            rt.state.0.log().is_empty(),
            "{surface}: unexpected logs: {:?}",
            rt.state.0.log()
        );
        let y = rt
            .state
            .0
            .query("offset", [])
            .expect("offset")
            .as_f64()
            .expect("f64");
        assert!(
            (y - 920.0).abs() < 1e-2,
            "{surface}: expected y ~= 920, got {y}"
        );
    }

    // Also cover `Script::render_fn` returning a root `ui.virtualList`.
    let script = Script::new("scroll_to_render_fn", Sources::new().with("init.tsx", src));
    assert!(script.error().is_none(), "{:?}", script.error());
    let panel = {
        let module = script.module().expect("module");
        script
            .with_ctx(move |ctx| module.get_fn(ctx, "surfaceRoot"))
            .flatten()
            .expect("surfaceRoot fn")
    };
    let mut rt = Runtime::new(
        (script, panel),
        |s: &(Script, crate::JsFn), cx: &mut Cx<_>| {
            s.0.render_fn::<(Script, crate::JsFn)>("panel", 1, cx.system_dark(), &s.1, &[])
                .expect("render_fn")
                .expect("element")
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.0.poll(now, tx));
    for _ in 0..10 {
        rt.frame(0.016);
    }
    assert!(rt.state.0.log().is_empty(), "{:?}", rt.state.0.log());
    let y = rt
        .state
        .0
        .query("offset", [])
        .expect("offset")
        .as_f64()
        .expect("f64");
    assert!((y - 920.0).abs() < 1e-2, "render_fn: expected y ~= 920, got {y}");
}

/// Sibling `ui.each` root lists sharing a user `key` scroll independently, and changing/clearing
/// `scrollToIndex` updates without re-scrolling on unchanged rebuilds.
#[test]
fn scroll_to_index_scopes_sibling_each_lists_and_deduplicates_updates() {
    let src = r#"
import * as ui from "@rune/ui";
const offsets = { a: 0, b: 0 };
let targetA = 50;
let ver = 1;
export const render = () => (
    <col key="root" w={100} h={200}>
        {ui.each(["a", "b"], x => x, () => ver, (id) => ui.virtualList({
            key: "list",
            w: 100,
            h: 100,
            count: 100,
            estimatedRowHeight: 20,
            scrollToIndex: id === "a" ? targetA : 50,
            onScroll(e) { offsets[id] = e.y; },
            renderRow() { return ui.box({ w: 100, h: 20 }); },
        }))}
    </col>
);
export const setTargetA = (v) => { targetA = v; ver += 1; };
export const bump = () => { ver += 1; };
export const state = () => offsets;
"#;
    let script = Script::new("scroll_to_siblings", Sources::new().with("init.tsx", src));
    assert!(script.error().is_none(), "{:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (100.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    for _ in 0..10 {
        rt.frame(0.016);
    }
    let s0 = rt.state.query("state", []).expect("state");
    assert!((s0.get("a").as_f64().unwrap() - 920.0).abs() < 1e-2, "s0={s0:?}");
    assert!((s0.get("b").as_f64().unwrap() - 920.0).abs() < 1e-2, "s0={s0:?}");

    // Move targetA to 80 -> list A scrolls down, list B stays put.
    rt.update(|s, _| {
        s.call("setTargetA", [Data::from(80)]).expect("setTargetA");
    });
    for _ in 0..10 {
        rt.frame(0.016);
    }
    let s1 = rt.state.query("state", []).expect("state");
    assert!((s1.get("a").as_f64().unwrap() - 1520.0).abs() < 1e-2, "s1={s1:?}");
    assert!((s1.get("b").as_f64().unwrap() - 920.0).abs() < 1e-2, "s1={s1:?}");

    // User scrolls list A back to top; an unrelated rebuild with the same targetA=80 must not
    // force it back down.
    let list_a_key = format!("{}render:each:0:a", rt.state.memo_prefix());
    rt.update(|_, tx| {
        tx.scroll_to_y(list_a_key, 0.0);
    });
    for _ in 0..6 {
        rt.frame(0.016);
    }
    rt.update(|s, _| {
        s.call("bump", []).expect("bump");
    });
    for _ in 0..6 {
        rt.frame(0.016);
    }
    let s2 = rt.state.query("state", []).expect("state");
    assert!((s2.get("a").as_f64().unwrap() - 0.0).abs() < 1e-2, "s2={s2:?}");

    // Clearing targetA to null then setting back to the SAME index (80 -> null -> 80) scrolls again.
    rt.update(|s, _| {
        s.call("setTargetA", [Data::Nil]).expect("clear");
    });
    for _ in 0..6 {
        rt.frame(0.016);
    }
    rt.update(|s, _| {
        s.call("setTargetA", [Data::from(80)]).expect("re-set 80");
    });
    for _ in 0..10 {
        rt.frame(0.016);
    }
    let s3 = rt.state.query("state", []).expect("state");
    assert!((s3.get("a").as_f64().unwrap() - 1520.0).abs() < 1e-2, "s3={s3:?}");

    // Clearing a newly queued scrollToIndex before Script::poll runs cancels the pending scroll.
    let list_a_key = format!("{}render:each:0:a", rt.state.memo_prefix());
    rt.update(|_, tx| {
        tx.scroll_to_y(list_a_key, 0.0);
    });
    for _ in 0..6 {
        rt.frame(0.016);
    }
    rt.poll = None;
    rt.update(|s, _| {
        s.call("setTargetA", [Data::from(50)]).expect("queue 50");
    });
    rt.frame(0.016);
    rt.update(|s, _| {
        s.call("setTargetA", [Data::Nil]).expect("clear before poll");
    });
    rt.frame(0.016);
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    for _ in 0..10 {
        rt.frame(0.016);
    }
    let s4 = rt.state.query("state", []).expect("state");
    assert!((s4.get("a").as_f64().unwrap() - 0.0).abs() < 1e-2, "s4={s4:?}");
}

/// Failed or discarded renders must not commit `scrollToIndex` queues or clears.
#[test]
fn scroll_to_index_ignores_failed_and_discarded_renders() {
    let src = r#"
import * as ui from "@rune/ui";
let y = 0;
let mode = "throw";
let ver = 1;
const mkList = (idx) => ui.virtualList({
    key: "list",
    w: 100,
    h: 100,
    count: 100,
    estimatedRowHeight: 20,
    scrollToIndex: idx,
    onScroll(e) { y = e.y; },
    renderRow() { return ui.box({ w: 100, h: 20 }); },
});
export const render = view => {
    if (mode === "throw") {
        mkList(50);
        throw new Error("boom");
    }
    if (mode === "discard") {
        mkList(50);
        return null;
    }
    if (mode === "discard-wrapped") {
        const _unused = <col>{mkList(50)}</col>;
        return <box w={100} h={100} />;
    }
    if (mode === "memo-throw") {
        try {
            view.Memo("m", ver, () => {
                mkList(50);
                throw new Error("memo boom");
            });
        } catch (_e) {}
        return <box w={100} h={100} />;
    }
    if (mode === "memo-ok") {
        return view.Memo("m", ver, () => mkList(50));
    }
    if (mode === "discard-clear") {
        mkList(null);
        return mkList(50);
    }
    return mkList(50);
};
export const setMode = m => { mode = m; ver += 1; };
export const offset = () => y;
"#;
    for (bad, good) in [
        ("throw", "ok"),
        ("discard", "ok"),
        ("discard-wrapped", "ok"),
        ("memo-throw", "memo-ok"),
    ] {
        let script = Script::new("scroll_to_stage", Sources::new().with("init.tsx", src));
        assert!(script.error().is_none(), "{bad}: {:?}", script.error());
        script.call("setMode", [Data::from(bad)]).expect("set bad");
        let mut rt = Runtime::new(
            script,
            |s: &Script, cx: &mut Cx<Script>| s.view(cx),
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.poll = Some(|s, now, tx| s.poll(now, tx));
        for _ in 0..6 {
            rt.frame(0.016);
        }
        rt.update(|s, _| {
            s.call("setMode", [Data::from(good)]).expect("set good");
        });
        for _ in 0..10 {
            rt.frame(0.016);
        }
        let y = rt.state.query("offset", []).expect("offset").as_f64().expect("f64");
        assert!((y - 920.0).abs() < 1e-2, "{bad} -> {good}: expected y ~= 920, got {y}");
    }

    // A discarded clear (`mkList(null)`) must not forget the previously committed index 50.
    let script = Script::new("scroll_to_discard_clear", Sources::new().with("init.tsx", src));
    script.call("setMode", [Data::from("ok")]).expect("set ok");
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    for _ in 0..10 {
        rt.frame(0.016);
    }
    let root_key = format!("{}render", rt.state.memo_prefix());
    rt.update(|_, tx| tx.scroll_to_y(root_key, 0.0));
    for _ in 0..6 {
        rt.frame(0.016);
    }
    rt.update(|s, _| {
        s.call("setMode", [Data::from("discard-clear")]).expect("discard-clear");
    });
    for _ in 0..10 {
        rt.frame(0.016);
    }
    let y = rt.state.query("offset", []).expect("offset").as_f64().expect("f64");
    assert!((y - 0.0).abs() < 1e-2, "discarded clear must not re-scroll, got {y}");
}

/// Nested lists sharing `key: "list"` across outer `renderRow` calls or `ui.each` items wrapping a
/// same-named `view.Memo` keep independent `scrollToIndex` tracking scopes.
#[test]
fn scroll_to_index_isolates_nested_rows_and_nested_memos() {
    let src = r#"
import * as ui from "@rune/ui";
const rowY = { r0: 0, r1: 0 };
const memoY = { a: 0, b: 0 };
export const rows = () => ui.virtualList({
    key: "outer",
    w: 100,
    h: 200,
    count: 2,
    estimatedRowHeight: 100,
    renderRow(i) {
        return ui.virtualList({
            key: "list",
            w: 100,
            h: 100,
            count: 100,
            estimatedRowHeight: 20,
            scrollToIndex: i === 0 ? 50 : 80,
            onScroll(e) { rowY["r" + i] = e.y; },
            renderRow() { return ui.box({ w: 100, h: 20 }); },
        });
    },
});
export const memos = view => (
    <col key="root" w={100} h={200}>
        {ui.each(["a", "b"], x => x, () => 1, (id) =>
            view.Memo("inner", id, () => ui.virtualList({
                key: "list",
                w: 100,
                h: 100,
                count: 100,
                estimatedRowHeight: 20,
                scrollToIndex: id === "a" ? 50 : 80,
                onScroll(e) { memoY[id] = e.y; },
                renderRow() { return ui.box({ w: 100, h: 20 }); },
            }))
        )}
    </col>
);
export const state = () => ({ rowY, memoY });
"#;
    for (surface, field, k0, k1) in [("rows", "rowY", "r0", "r1"), ("memos", "memoY", "a", "b")] {
        let script = Script::new("scroll_to_nested_scope", Sources::new().with("init.tsx", src));
        assert!(script.error().is_none(), "{surface}: {:?}", script.error());
        let mut rt = Runtime::new(
            (script, surface),
            |s: &(Script, &'static str), cx: &mut Cx<_>| s.0.surface(cx, s.1),
            (100.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.poll = Some(|s, now, tx| s.0.poll(now, tx));
        for _ in 0..10 {
            rt.frame(0.016);
        }
        let st = rt.state.0.query("state", []).expect("state");
        let grp = st.get(field);
        assert!((grp.get(k0).as_f64().unwrap() - 920.0).abs() < 1e-2, "{surface}: {st:?}");
        assert!((grp.get(k1).as_f64().unwrap() - 1520.0).abs() < 1e-2, "{surface}: {st:?}");
    }
}
