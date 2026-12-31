//! Tests for [`ScriptOptions::scroll_wrap`] across built-in scroll containers and `ui.virtualList`.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, el};

use crate::{Data, Script, ScriptOptions, Sources};

type WrapLog = Rc<RefCell<Vec<(String, (bool, bool), bool)>>>;

/// Wraps a viewport using `El::wrap_scroll_area` and a chained `bind_path` overlay child, mirroring
/// how `rune-kit`'s `ScrollBar` attaches chrome around a viewport.
fn wrap_like_scroll_bar(log: &WrapLog, viewport: El, axes: (bool, bool), dark: bool) -> El {
    let (_area, key, outer, viewport) =
        viewport.wrap_scroll_area(("scroll_wrap_tests", 1, 1));
    log.borrow_mut().push((key, axes, dark));
    let viewport = viewport.bind_path(|_, _| {});
    outer.child(viewport).child(el().key("scroll-bar").absolute(0.0, 0.0))
}

#[test]
fn scroll_wrap_receives_axes_and_dark_and_keeps_children_and_on_scroll() {
    let src = r#"
const ui = require("@rune/ui");
const FROZEN_SCROLL = Object.freeze({ key: "frozen", w: 120, h: 60, scrollY: true });
const FROZEN_BASE = Object.freeze({ w: 120, h: 60 });
const events = [];
const tall = (prefix) => {
    const out = [];
    for (let i = 0; i < 6; i += 1) {
        out.push(ui.box({ key: `${prefix}-${i}`, w: 120, h: 40 }));
    }
    return out;
};
const wide = () => {
    const out = [];
    for (let i = 0; i < 6; i += 1) {
        out.push(ui.box({ key: `w-${i}`, w: 60, h: 40 }));
    }
    return out;
};
module.exports = {
    render() {
        return ui.col({ w: 200, h: 600 }, [
            ui.col({ key: "plain", w: 120, h: 20 }, []),
            ui.col({ key: "off", w: 120, h: 20, scrollY: false }, []),
            ui.col({
                key: "vy",
                w: 120,
                h: 60,
                scrollY: true,
                onScroll(e) { events.push(`${e.key}:${Math.round(e.y)}:${Math.round(e.maxY)}`); },
            }, tall("vy")),
            ui.row({
                key: "hx",
                w: 120,
                h: 60,
                scrollX: true,
                onScroll(e) { events.push(`${e.key}:${Math.round(e.x)}:${Math.round(e.maxX)}`); },
            }, wide()),
            ui.box({
                key: "xy",
                w: 120,
                h: 60,
                scrollX: true,
                scrollY: true,
                onScroll(e) {
                    events.push(`${e.key}:${Math.round(e.x)},${Math.round(e.y)}`);
                },
            }, [ui.box({ w: 300, h: 240 })]),
            ui.col(FROZEN_SCROLL, tall("fz")),
            ui.col(FROZEN_BASE, {
                key: "layered",
                scrollY: true,
                onScroll(e) { events.push(`${e.key}:${Math.round(e.y)}:${Math.round(e.maxY)}`); },
            }, tall("ly")),
            ui.virtualList({
                key: "vlist",
                w: 120,
                h: 60,
                count: 20,
                estimatedRowHeight: 30,
                onScroll(e) { events.push(`${e.key}:${Math.round(e.y)}`); },
                renderRow(i) { return ui.box({ w: 120, h: 30 }, [ui.text(`r-${i}`)]); },
            }),
            ui.virtualList({
                key: "inline",
                scrollY: false,
                w: 120,
                count: 2,
                estimatedRowHeight: 20,
                renderRow(i) { return ui.box({ w: 120, h: 20 }, [ui.text(`i-${i}`)]); },
            }),
        ]);
    },
    events() { return events; },
};
"#;

    let log: WrapLog = Rc::default();
    let hook_log = Rc::clone(&log);
    let script = Script::with_options(
        "scroll_wrap_axes",
        Sources::single(src),
        ScriptOptions::new().scroll_wrap(move |vp, axes, dark| {
            wrap_like_scroll_bar(&hook_log, vp, axes, dark)
        }),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    assert_eq!(
        *log.borrow(),
        vec![
            ("vy".to_owned(), (false, true), true),
            ("hx".to_owned(), (true, false), true),
            ("xy".to_owned(), (true, true), true),
            ("frozen".to_owned(), (false, true), true),
            ("layered".to_owned(), (false, true), true),
            ("vlist".to_owned(), (false, true), true),
        ]
    );
    rt.frame(0.016);

    // Scroll each wrapped viewport; children (including frozen-style and virtualList rows) must
    // live inside the inner viewport so scrolling advances and `onScroll` fires.
    let frozen_y = Rc::new(RefCell::new(None));
    let frozen_out = Rc::clone(&frozen_y);
    rt.update(|_, tx| {
        tx.scroll_to_y("vy", 50.0);
        tx.scroll_to_x("hx", 80.0);
        tx.scroll_to_x("xy", 40.0);
        tx.scroll_to_y("xy", 30.0);
        tx.scroll_to_y("frozen", 70.0);
        tx.scroll_to_y("layered", 45.0);
        tx.scroll_to_y("vlist", 120.0);
    });
    for _ in 0..4 {
        rt.frame(0.016);
    }
    rt.update(move |_, tx| {
        tx.read_scroll_offset("frozen", move |_: &mut Script, pos, _| {
            *frozen_out.borrow_mut() = pos.map(|p| (p.offset[1], p.max[1]));
        });
    });
    rt.frame(0.016);

    let (fy, fmax) = frozen_y.borrow().expect("frozen viewport should exist");
    assert!((fy - 70.0).abs() < 1e-2 && fmax > 100.0, "frozen: ({fy}, {fmax})");

    let Data::List(raw) = rt.state.query("events", []).expect("events") else {
        panic!("expected events list");
    };
    let got: Vec<&str> = raw.iter().filter_map(Data::as_str).collect();
    for expected in ["vy:50:180", "hx:80:240", "xy:40,30", "layered:45:180", "vlist:120"] {
        assert!(got.contains(&expected), "missing {expected} in {got:?}");
    }

    // Light-mode render passes `dark = false` to the hook.
    log.borrow_mut().clear();
    let _ = rt.state.render_uncached::<Script>("render", false);
    assert_eq!(log.borrow().len(), 6);
    assert!(log.borrow().iter().all(|(_, _, dark)| !dark));
}

#[test]
fn scroll_wrap_gives_unkeyed_siblings_distinct_keys_without_leaking_event_key() {
    let src = r#"
const ui = require("@rune/ui");
const seen = [];
const tall = () => [ui.box({ w: 100, h: 120 }), ui.box({ w: 100, h: 120 })];
module.exports = {
    render() {
        return ui.col({ w: 100, h: 160 }, [
            ui.col({
                w: 100,
                h: 60,
                scrollY: true,
                onScroll(e) { seen.push(["first", e.key === undefined || e.key === null, Math.round(e.y)]); },
            }, tall()),
            ui.col({
                w: 100,
                h: 60,
                scrollY: true,
                onScroll(e) { seen.push(["second", e.key === undefined || e.key === null, Math.round(e.y)]); },
            }, tall()),
        ]);
    },
    seen() { return seen; },
};
"#;

    let log: WrapLog = Rc::default();
    let hook_log = Rc::clone(&log);
    let script = Script::with_options(
        "scroll_wrap_unkeyed",
        Sources::single(src),
        ScriptOptions::new().scroll_wrap(move |vp, axes, dark| {
            wrap_like_scroll_bar(&hook_log, vp, axes, dark)
        }),
    );
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (100.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);

    let keys: Vec<String> = log.borrow().iter().map(|(k, _, _)| k.clone()).collect();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1], "sibling unkeyed viewports must not collide: {keys:?}");

    // Initial `onScroll` triggers a re-render; fallback keys must stay stable across renders.
    log.borrow_mut().clear();
    rt.frame(0.016);
    let rerender_keys: Vec<String> = log.borrow().iter().map(|(k, _, _)| k.clone()).collect();
    if !rerender_keys.is_empty() {
        assert_eq!(rerender_keys, keys, "fallback keys must reset per render");
    }

    let first_key = keys[0].clone();
    rt.update(move |_, tx| tx.scroll_to_y(first_key, 40.0));
    for _ in 0..4 {
        rt.frame(0.016);
    }

    let Data::List(entries) = rt.state.query("seen", []).expect("seen") else {
        panic!("expected seen list");
    };
    let mut first_scrolled = false;
    let mut second_scrolled = false;
    for entry in &entries {
        let Data::List(items) = entry else { continue };
        let which = items[0].as_str().unwrap_or("");
        let key_absent = items[1].as_bool().unwrap_or(false);
        let y = items[2].as_i64().unwrap_or(-1);
        assert!(key_absent, "synthetic fallback key leaked into onScroll: {entry:?}");
        if which == "first" && y == 40 {
            first_scrolled = true;
        }
        if which == "second" && y > 0 {
            second_scrolled = true;
        }
    }
    assert!(first_scrolled, "first viewport did not scroll: {entries:?}");
    assert!(!second_scrolled, "second viewport unexpectedly scrolled: {entries:?}");
}

#[test]
fn scroll_wrap_preserves_virtual_list_scroll_to_index_across_roots() {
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
        "sameKeyWrapper",
    ] {
        let log: WrapLog = Rc::default();
        let hook_log = Rc::clone(&log);
        let script = Script::with_options(
            "scroll_wrap_to_index",
            Sources::new().with("init.tsx", src),
            ScriptOptions::new().scroll_wrap(move |vp, axes, dark| {
                wrap_like_scroll_bar(&hook_log, vp, axes, dark)
            }),
        );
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
        assert!(!log.borrow().is_empty(), "{surface}: scroll_wrap was not called");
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
}
