//! Tests for [`crate::Invoker`] (`NodeArgs::event_later`) and `strict_props` reporting on
//! unconsumed standard handler props on [`crate::HostNode`]s.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime};

use crate::{Data, HostNode, LogLevel, Script, ScriptOptions, Sources};

#[test]
fn event_later_invoker_dispatches_custom_kinds_and_routes_through_event_router() {
    let routed: Rc<RefCell<Vec<u64>>> = Rc::default();
    let routed_in = Rc::clone(&routed);
    let canvas = HostNode::new("canvas", |args| {
        assert!(args.event_later("missing").is_none());
        assert!(args.event_later("notFn").is_none());
        let mut el = rune::el().size(120.0, 80.0);
        if let Some(wheel) = args.event_later("onWheel") {
            el = el.on_wheel(move |s: &mut Script, w, tx| {
                wheel.run(
                    s,
                    tx,
                    "wheel",
                    vec![
                        ("dx", Data::from(f64::from(w.dx))),
                        ("dy", Data::from(f64::from(w.dy))),
                    ],
                );
                true
            });
        }
        if let Some(sec) = args.event_later("onSecondary") {
            el = el.on_secondary_press(move |s: &mut Script, pt, tx| {
                sec.run(
                    s,
                    tx,
                    "secondary-press",
                    vec![
                        ("x", Data::from(f64::from(pt.x))),
                        ("y", Data::from(f64::from(pt.y))),
                    ],
                );
            });
        }
        if let Some(hover) = args.event_later("onHover") {
            el = el.on_hover_change(move |s: &mut Script, entered, tx| {
                hover.run(s, tx, "hover-custom", vec![("entered", Data::from(entered))]);
            });
        }
        Ok(el)
    });

    let src = r#"
const ui = require("@rune/ui");
const seen = [];
module.exports = {
    render() {
        return ui.col({ w: 160, h: 120 }, [
            ui.canvas({
                key: "c1",
                notFn: 42,
                onWheel(ev) { seen.push([ev.kind, ev.key, ev.shift, ev.alt, ev.mod, ev.dx, ev.dy]); },
                onSecondary(ev) { seen.push([ev.kind, ev.key, typeof ev.x, typeof ev.y]); },
                onHover(ev) { if (ev.entered) seen.push([ev.kind, ev.key, ev.entered]); },
            }),
        ]);
    },
    seen() { return seen; },
};
"#;
    let script = Script::with_options(
        "host_invoker",
        Sources::single(src),
        ScriptOptions::new()
            .node(canvas)
            .strict_props(true)
            .event_router(move |tag, ev, tx| {
                routed_in.borrow_mut().push(tag);
                ev.run(tx)
            }),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.with_event_tag(77, || s.view(cx)),
        (160.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    let (x, y) = rt.find("c1").expect("c1");
    rt.pointer_move(x, y);
    rt.frame(0.016);
    rt.wheel_xy(x, y, 3.0, -12.0);
    rt.frame(0.016);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.016);

    assert_eq!(*routed.borrow(), vec![77, 77, 77]);
    let Data::List(events) = rt.state.query("seen", []).expect("seen") else {
        panic!("expected event list");
    };
    assert_eq!(events.len(), 3, "events: {events:?}");
    assert_eq!(
        events[0],
        Data::List(vec![Data::from("hover-custom"), Data::from("c1"), Data::from(true)])
    );
    assert_eq!(
        events[1],
        Data::List(vec![
            Data::from("wheel"),
            Data::from("c1"),
            Data::from(false),
            Data::from(false),
            Data::from(false),
            Data::from(3),
            Data::from(-12),
        ])
    );
    assert_eq!(
        events[2],
        Data::List(vec![
            Data::from("secondary-press"),
            Data::from("c1"),
            Data::from("number"),
            Data::from("number"),
        ])
    );
}

#[test]
fn unconsumed_standard_handler_props_error_under_strict_props_and_warn_once_otherwise() {
    let make_opts = |strict: bool, logs: Rc<RefCell<Vec<(LogLevel, String)>>>| {
        let plain = HostNode::new("plain", |_| Ok(rune::el()));
        let press_only = HostNode::new("pressOnly", |a| Ok(a.on_press(rune::el(), "onPress")));
        let listed = HostNode::new("listed", |_| Ok(rune::el())).props(|n| n == "onPress");
        ScriptOptions::new()
            .node(plain)
            .node(press_only)
            .node(listed)
            .strict_props(strict)
            .on_log(move |l, m| logs.borrow_mut().push((l, m.to_owned())))
    };

    let src = r#"
const ui = require("@rune/ui");
const STATIC = Object.freeze({ w: 40 });
const FROZEN_BAD = Object.freeze({ onHover: 1 });
const fn_ = () => {};
let errs = [];
function run(f) { try { f(); errs.push("OK"); } catch (e) { errs.push(e.message || String(e)); } }
module.exports = {
    renderStrict() {
        errs = [];
        for (const p of ["onPress", "onHover", "onMiddlePress", "onDrag", "onLink", "onScroll"]) {
            run(() => ui.plain({ [p]: fn_ }));
        }
        run(() => ui.plain(STATIC, { onHover: fn_ }));
        run(() => ui.plain(FROZEN_BAD));
        run(() => ui.plain(FROZEN_BAD));
        run(() => ui.plain({ onHover: null, onDrag: undefined }));
        run(() => ui.pressOnly({ onPress: fn_ }, { onPress: fn_ }));
        run(() => ui.pressOnly({ onPress: null }));
        run(() => ui.listed({ onPress: fn_ }));
        run(() => ui.listed({ onHover: fn_ }));
        return ui.box({});
    },
    renderWarn() {
        return ui.col({}, [ui.plain({ onHover: fn_, onDrag: fn_ }), ui.plain({ onHover: null })]);
    },
    errs() { return errs; },
};
"#;
    let strict_logs = Rc::new(RefCell::new(Vec::new()));
    let strict = Script::with_options(
        "unconsumed_strict",
        Sources::single(src),
        make_opts(true, Rc::clone(&strict_logs)),
    );
    assert!(strict.error().is_none(), "start: {:?}", strict.error());
    let _ = strict.render_uncached::<()>("renderStrict", false);
    assert!(strict_logs.borrow().is_empty(), "logs: {:?}", strict_logs.borrow());
    let Data::List(errs) = strict.query("errs", []).expect("errs") else {
        panic!("expected err list");
    };
    let expected = [
        "ui.plain: unconsumed handler prop `onPress`",
        "ui.plain: unconsumed handler prop `onHover`",
        "ui.plain: unconsumed handler prop `onMiddlePress`",
        "ui.plain: unconsumed handler prop `onDrag`",
        "ui.plain: unconsumed handler prop `onLink`",
        "ui.plain: unconsumed handler prop `onScroll`",
        "ui.plain: unconsumed handler prop `onHover`",
        "ui.plain: unconsumed handler prop `onHover`",
        "ui.plain: unconsumed handler prop `onHover`",
        "OK",
        "OK",
        "OK",
        "OK",
        "ui.listed: unknown prop `onHover`",
    ];
    assert_eq!(errs.len(), expected.len());
    for (got, want) in errs.iter().zip(expected) {
        let s = got.as_str().expect("str");
        assert!(s.contains(want), "expected `{want}` in `{s}`");
    }

    let warn_logs = Rc::new(RefCell::new(Vec::new()));
    let lenient = Script::with_options(
        "unconsumed_warn",
        Sources::single(src),
        make_opts(false, Rc::clone(&warn_logs)),
    );
    let _ = lenient.render_uncached::<()>("renderWarn", false);
    let _ = lenient.render_uncached::<()>("renderWarn", false);
    let logs = warn_logs.borrow();
    assert_eq!(logs.len(), 2, "must warn once per prop across renders: {logs:?}");
    assert!(logs.iter().all(|(l, m)| *l == LogLevel::Warn && m.contains("(ignored)")));
    assert!(logs.iter().any(|(_, m)| m.contains("ui.plain: unconsumed handler prop `onHover`")));
    assert!(logs.iter().any(|(_, m)| m.contains("ui.plain: unconsumed handler prop `onDrag`")));
}
