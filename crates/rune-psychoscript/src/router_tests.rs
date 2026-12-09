//! Tests for native [`Script::set_event_router`], [`ScriptOptions::event_router`], and
//! [`Script::with_event_tag`]: routing tagged callbacks across `onPress`, `onHover`, `onDrag`,
//! `onLink`, `onScroll`, `HostNode` handlers, and `ui.virtualList` rows, plus nesting/unwind
//! safety and zero-overhead untagged bypass.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime, col};

use crate::{Data, EventRouter, HostNode, JsFn, RoutedEvent, Script, ScriptOptions, Sources};

fn export(script: &Script, name: &str) -> JsFn {
    let module = script.module().expect("module");
    let name = name.to_owned();
    script
        .with_ctx(move |ctx| module.get_fn(ctx, &name))
        .flatten()
        .expect("export")
}

#[test]
fn event_router_routes_all_tagged_callbacks_including_host_nodes_and_virtual_list_rows() {
    let routed: Rc<RefCell<Vec<(u64, &'static str)>>> = Rc::default();
    let routed_router = routed.clone();

    let host_btn = HostNode::new("hostBtn", |a| {
        let mut el = rune::row().size(120.0, 24.0).child(rune::text("Host"));
        el = a.on_press(el, "onPress");
        el = a.on_hover(el, "onHover");
        Ok(el)
    });

    let src = r#"
const ui = require("@rune/ui");
const fired = [];
module.exports = {
  panel() {
    return ui.col({ w: 240, h: 360, gap: 4 }, [
      ui.row({
        key: "btn-press",
        w: 120,
        h: 24,
        onPress() { fired.push("press"); },
        onHover(e) { if (e.entered) fired.push("hover"); },
      }, [ui.text("Press")]),
      ui.box({
        key: "drag-box",
        w: 120,
        h: 24,
        onDrag(e) { if (e.phase === "down") fired.push("drag"); },
      }),
      ui.rich(
        [{ text: "Open link", href: "https://example.com" }],
        { key: "link-el", w: 120, h: 24, onLink(e) { fired.push("link:" + e.href); } },
      ),
      ui.hostBtn({
        key: "host-btn",
        onPress() { fired.push("host-press"); },
        onHover(e) { if (e.entered) fired.push("host-hover"); },
      }),
      ui.col({
        key: "scroller",
        w: 200,
        h: 40,
        scrollY: true,
        onScroll() { fired.push("scroll"); },
      }, [
        ui.box({ w: 200, h: 200 }),
      ]),
      ui.virtualList({
        key: "vlist",
        w: 200,
        h: 80,
        count: 3,
        estimatedRowHeight: 24,
        version: 1,
        onVisibleRows(e) {
          fired.push("vis:" + e.first + "-" + e.last);
        },
        renderRow(i) {
          return ui.box({ w: 200, h: 24 }, [
            ui.row({
              key: "vrow-" + i,
              w: 200,
              h: 24,
              onPress() { fired.push("vrow:" + i); },
            }, [ui.text("Row " + i)]),
          ]);
        },
      }),
    ]);
  },
  fired() { return fired.slice(); },
};
"#;

    let options = ScriptOptions::new()
        .node(host_btn)
        .event_router(move |tag, ev, tx| {
            assert_eq!(ev.tag(), tag);
            routed_router.borrow_mut().push((tag, "before"));
            let ok = ev.run(tx);
            routed_router.borrow_mut().push((tag, "after"));
            ok
        });

    let script = Script::with_options("router_all", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let panel = export(&script, "panel");

    struct Host {
        script: Script,
        panel: JsFn,
    }

    let mut rt = Runtime::new(
        Host { script, panel },
        |s: &Host, _: &mut Cx<Host>| {
            s.script
                .with_event_tag(42, || {
                    s.script.render_fn::<Host>("panel", 1, true, &s.panel, &[])
                })
                .expect("render ok")
                .expect("render present")
        },
        (240.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.script.poll(now, tx));
    rt.frame(0.0);
    assert!(
        rt.state.script.log().is_empty(),
        "logs: {:?}",
        rt.state.script.log()
    );

    // 1. Hover + Press on standard ui.row
    let (x, y) = rt.find("btn-press").expect("btn-press");
    rt.pointer_move(x, y);
    rt.frame(0.016);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);

    // 2. Drag on ui.box
    let (dx, dy) = rt.find("drag-box").expect("drag-box");
    rt.pointer_down(dx, dy);
    rt.pointer_move(dx + 8.0, dy);
    rt.pointer_up(dx + 8.0, dy);
    rt.frame(0.016);

    // 3. Link click on ui.rich (click over the rendered glyphs near the left edge)
    let link_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("link-el"))
        .expect("link-el")
        .rect;
    let (lx, ly) = (link_rect[0] + 12.0, link_rect[1] + link_rect[3] * 0.5);
    rt.pointer_move(lx, ly);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(0.016);

    // 4. HostNode hover + press
    let (hx, hy) = rt.find("host-btn").expect("host-btn");
    rt.pointer_move(hx, hy);
    rt.frame(0.016);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(0.016);

    // 5. Scroll on ui.col
    rt.update(|_, tx| {
        tx.scroll_to_y("scroller", 40.0);
    });
    rt.frame(0.016);
    rt.frame(0.016);

    // 6. Click on virtualList row 1 (rendered lazily AFTER with_event_tag returned!)
    let (vx, vy) = rt.find("vrow-1").expect("vrow-1");
    rt.pointer_down(vx, vy);
    rt.pointer_up(vx, vy);
    rt.frame(0.016);

    let fired: Vec<String> = match rt.state.script.query("fired", []).expect("fired") {
        Data::List(items) => items
            .into_iter()
            .filter_map(|d| d.as_str().map(str::to_owned))
            .collect(),
        other => panic!("expected list, got {other:?}"),
    };
    for expected in [
        "vis:0-3",
        "hover",
        "press",
        "drag",
        "link:https://example.com",
        "host-hover",
        "host-press",
        "scroll",
        "vrow:1",
    ] {
        assert!(
            fired.iter().any(|s| s == expected),
            "expected `{expected}` in fired={fired:?}"
        );
    }

    let log = routed.borrow().clone();
    assert!(!log.is_empty(), "event_router must have been called");
    assert!(
        log.iter().all(|(tag, _)| *tag == 42),
        "every routed event must carry tag 42, got: {log:?}"
    );
    // Every event must have matching before/after pairs >= the 8 events we triggered.
    let before_count = log.iter().filter(|(_, phase)| *phase == "before").count();
    let after_count = log.iter().filter(|(_, phase)| *phase == "after").count();
    assert_eq!(before_count, after_count);
    assert!(
        before_count >= 8,
        "expected >= 8 routed callbacks, got {before_count}: {log:?}"
    );
}

#[test]
fn nested_with_event_tag_restores_enclosing_tag_and_survives_unwind() {
    let tags_seen: Rc<RefCell<Vec<u64>>> = Rc::default();
    let tags_in = tags_seen.clone();

    let src = r#"
const ui = require("@rune/ui");
const hits = [];
module.exports = {
  btn(view, key) {
    return ui.box({ w: 100, h: 24 }, [
      ui.row({
        key,
        w: 100,
        h: 24,
        onPress() { hits.push(key); },
      }, [ui.text(key)]),
    ]);
  },
  hits() { return hits.slice(); },
};
"#;

    let script = Script::new("nested_tags", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Set router dynamically via Script::set_event_router.
    let router: EventRouter = Rc::new(move |tag, ev, tx| {
        tags_in.borrow_mut().push(tag);
        ev.run(tx)
    });
    script.set_event_router(Some(router));

    let btn = export(&script, "btn");

    // Verify nested unwind restores tag 1 cleanly and leaves stack empty outside.
    let unwind_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        script.with_event_tag(1, || {
            let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                script.with_event_tag(2, || -> () {
                    panic!("deliberate inner panic");
                })
            }));
            assert!(inner.is_err());
            // Outer tag 1 must still be active right after inner unwind!
            assert_eq!(script.inner.current_event_tag(), Some(1));
        });
    }));
    assert!(unwind_result.is_ok());
    assert_eq!(script.inner.current_event_tag(), None);

    struct Host {
        script: Script,
        btn: JsFn,
    }

    let mut rt = Runtime::new(
        Host { script, btn },
        |s: &Host, _: &mut Cx<Host>| {
            let untagged = s
                .script
                .render_fn::<Host>("u", 1, true, &s.btn, &[Data::from("untagged")])
                .expect("untagged ok")
                .expect("untagged present");
            let (outer_before, inner, outer_after) = s.script.with_event_tag(1, || {
                let a = s
                    .script
                    .render_fn::<Host>("a", 1, true, &s.btn, &[Data::from("tag1-a")])
                    .expect("a ok")
                    .expect("a present");
                let b = s
                    .script
                    .with_event_tag(2, || {
                        s.script
                            .render_fn::<Host>("b", 1, true, &s.btn, &[Data::from("tag2")])
                    })
                    .expect("b ok")
                    .expect("b present");
                let c = s
                    .script
                    .render_fn::<Host>("c", 1, true, &s.btn, &[Data::from("tag1-c")])
                    .expect("c ok")
                    .expect("c present");
                (a, b, c)
            });
            col()
                .size(120.0, 120.0)
                .children([untagged, outer_before, inner, outer_after])
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for key in ["untagged", "tag1-a", "tag2", "tag1-c"] {
        let (x, y) = rt.find(key).expect(key);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
    }

    // Untagged render bypassed the router completely; tagged renders routed with [1, 2, 1].
    assert_eq!(tags_seen.borrow().as_slice(), &[1, 2, 1]);

    // Clearing the router stops routing while callbacks still execute normally.
    rt.state.script.set_event_router(None);
    let (x, y) = rt.find("tag2").expect("tag2");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(tags_seen.borrow().as_slice(), &[1, 2, 1]);

    let hits = rt.state.script.query("hits", []).expect("hits");
    assert_eq!(
        hits,
        Data::List(vec![
            Data::from("untagged"),
            Data::from("tag1-a"),
            Data::from("tag2"),
            Data::from("tag1-c"),
            Data::from("tag2"),
        ])
    );
}

#[test]
fn event_router_can_drop_events_and_memo_isolates_tags() {
    let allow = Rc::new(std::cell::Cell::new(false));
    let allow_in = allow.clone();
    let seen: Rc<RefCell<Vec<u64>>> = Rc::default();
    let seen_in = seen.clone();

    let src = r#"
const ui = require("@rune/ui");
let count = 0;
module.exports = {
  panel(view) {
    return ui.box({ w: 100, h: 30 }, [
      view.Memo("shared-btn", 1, () =>
        ui.box({ w: 100, h: 30 }, [
          ui.row({
            key: "go",
            w: 100,
            h: 30,
            onPress() { count += 1; },
          }, [ui.text("Go")]),
        ])
      ),
    ]);
  },
  count() { return count; },
};
"#;
    let script = Script::with_options(
        "router_drop_memo",
        Sources::single(src),
        ScriptOptions::new().event_router(move |tag, ev, tx| {
            seen_in.borrow_mut().push(tag);
            if allow_in.get() { ev.run(tx) } else { false }
        }),
    );
    let panel = export(&script, "panel");

    struct Host {
        script: Script,
        panel: JsFn,
        tag: Option<u64>,
    }

    let mut rt = Runtime::new(
        Host {
            script,
            panel,
            tag: Some(7),
        },
        |s: &Host, _: &mut Cx<Host>| match s.tag {
            Some(t) => s
                .script
                .with_event_tag(t, || {
                    s.script.render_fn::<Host>("panel", 1, true, &s.panel, &[])
                })
                .expect("tagged ok")
                .expect("tagged present"),
            None => s
                .script
                .render_fn::<Host>("panel", 1, true, &s.panel, &[])
                .expect("untagged ok")
                .expect("untagged present"),
        },
        (120.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Router rejects (allow = false): tag 7 recorded, callback NOT invoked.
    let (x, y) = rt.find("go").expect("go");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(seen.borrow().as_slice(), &[7]);
    assert_eq!(
        rt.state.script.query("count", []).expect("c"),
        Data::from(0)
    );

    // Switch tag to 9 on the same memo key -> memo must invalidate and re-tag callback with 9.
    allow.set(true);
    rt.update(|s, _| s.tag = Some(9));
    rt.frame(0.016);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(seen.borrow().as_slice(), &[7, 9]);
    assert_eq!(
        rt.state.script.query("count", []).expect("c"),
        Data::from(1)
    );

    // Switch to untagged (None) -> memo must invalidate and bypass router completely.
    rt.update(|s, _| s.tag = None);
    rt.frame(0.016);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(seen.borrow().as_slice(), &[7, 9]);
    assert_eq!(
        rt.state.script.query("count", []).expect("c"),
        Data::from(2)
    );
}

#[test]
fn same_frame_dual_event_tags_do_not_collide_in_memo_and_routed_event_can_be_deferred() {
    let pending: Rc<RefCell<Option<RoutedEvent>>> = Rc::default();
    let pending_router = pending.clone();
    let seen_tags: Rc<RefCell<Vec<u64>>> = Rc::default();
    let seen_in = seen_tags.clone();

    let src = r#"
const ui = require("@rune/ui");
let builds = 0;
const pressed = [];
module.exports = {
  panel(view, label) {
    builds += 1;
    return ui.box({ w: 100, h: 30 }, [
      view.Memo("shared-card", 1, () =>
        ui.box({ w: 100, h: 30 }, [
          ui.row({
            key: "btn-" + label,
            w: 100,
            h: 30,
            onPress() { pressed.push(label); },
          }, [ui.text(label)]),
        ])
      ),
    ]);
  },
  stats() { return { builds, pressed: pressed.slice() }; },
};
"#;
    let script = Script::with_options(
        "dual_tag_defer",
        Sources::single(src),
        ScriptOptions::new().event_router(move |tag, ev, _tx| {
            assert_eq!(ev.tag(), tag);
            seen_in.borrow_mut().push(tag);
            // Defer execution: store the owned RoutedEvent instead of running synchronously.
            *pending_router.borrow_mut() = Some(ev);
            true
        }),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let panel = export(&script, "panel");

    struct Host {
        script: Script,
        panel: JsFn,
    }

    let mut rt = Runtime::new(
        Host { script, panel },
        |s: &Host, _: &mut Cx<Host>| {
            // Render the EXACT same surface ID ("shared") under two different tags in one frame.
            let win1 = s
                .script
                .with_event_tag(101, || {
                    s.script
                        .render_fn::<Host>("shared", 1, true, &s.panel, &[Data::from("w1")])
                })
                .expect("win1 ok")
                .expect("win1 present");
            let win2 = s
                .script
                .with_event_tag(202, || {
                    s.script
                        .render_fn::<Host>("shared", 1, true, &s.panel, &[Data::from("w2")])
                })
                .expect("win2 ok")
                .expect("win2 present");
            col().size(120.0, 80.0).children([win1, win2])
        },
        (120.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.script.log().is_empty(),
        "logs: {:?}",
        rt.state.script.log()
    );

    // Steady frame must hit BOTH distinct per-tag memos with zero VM calls!
    let calls_before = rt.state.script.metrics().vm_calls;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(
        rt.state.script.metrics().vm_calls,
        calls_before,
        "both tagged surfaces must remain cached without memo collision"
    );

    // Click win1: router defers RoutedEvent (does NOT run JS yet).
    let (x1, y1) = rt.find("btn-w1").expect("btn-w1");
    rt.pointer_down(x1, y1);
    rt.pointer_up(x1, y1);
    rt.frame(0.016);
    assert_eq!(seen_tags.borrow().as_slice(), &[101]);
    let s_before = rt.state.script.query("stats", []).expect("stats");
    assert_eq!(s_before.get("pressed"), &Data::List(vec![]));

    // Now drain the deferred RoutedEvent AFTER handle() has returned!
    let ev1 = pending.borrow_mut().take().expect("deferred ev1");
    assert_eq!(ev1.tag(), 101);
    assert!(ev1.run(None));

    // Click win2 and drain its deferred RoutedEvent too.
    let (x2, y2) = rt.find("btn-w2").expect("btn-w2");
    rt.pointer_down(x2, y2);
    rt.pointer_up(x2, y2);
    rt.frame(0.016);
    assert_eq!(seen_tags.borrow().as_slice(), &[101, 202]);
    let ev2 = pending.borrow_mut().take().expect("deferred ev2");
    assert_eq!(ev2.tag(), 202);
    assert!(ev2.run(None));

    let s_after = rt.state.script.query("stats", []).expect("stats");
    assert_eq!(
        s_after.get("pressed"),
        &Data::List(vec![Data::from("w1"), Data::from("w2")])
    );
}
