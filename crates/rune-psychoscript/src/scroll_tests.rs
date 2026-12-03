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
