//! Tests for `onDrag`, `ui.rich`, and `onLink`.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime, TouchPhase};

use super::{APPLIED, AppliedRich};
use crate::{Data, HostNode, LogLevel, Script, ScriptOptions, Sources, Val};

type Logged = Rc<RefCell<Vec<(LogLevel, String)>>>;

fn render_runtime(src: &str, viewport: (f32, f32)) -> (Runtime<Script>, Logged) {
    let logged = Rc::new(RefCell::new(Vec::new()));
    let sink = logged.clone();
    let options = ScriptOptions::new()
        .on_log(move |level, msg| sink.borrow_mut().push((level, msg.to_owned())));
    let script = Script::with_options("rich_drag_test", Sources::single(src), options);
    assert!(
        script.error().is_none(),
        "start error: {:?}",
        script.error()
    );
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        viewport,
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    (rt, logged)
}

fn render_with_sink(
    src: &str,
    viewport: (f32, f32),
) -> (Runtime<Script>, Logged, Rc<RefCell<Vec<Data>>>) {
    let logged = Rc::new(RefCell::new(Vec::new()));
    let log_sink = logged.clone();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let seen_in = seen.clone();
    let options = ScriptOptions::new()
        .on_log(move |level, msg| log_sink.borrow_mut().push((level, msg.to_owned())))
        .setup(move |host| {
            let sink = seen_in.clone();
            let ctx = host.ctx();
            let f = ctx.new_local_fn("record", move |ctx, args| {
                let d = Data::from_val(ctx, args.get(0));
                sink.borrow_mut().push(d);
                Ok(Val::UNDEFINED)
            });
            let obj = ctx.new_object(1);
            ctx.obj_set_str(obj, "record", f);
            host.register_module("@rune/host", obj);
            Ok(())
        });
    let script = Script::with_options("rich_drag_sink", Sources::single(src), options);
    assert!(
        script.error().is_none(),
        "start error: {:?}",
        script.error()
    );
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        viewport,
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    (rt, logged, seen)
}

fn render_errors(src: &str) -> Vec<String> {
    let (rt, logged) = render_runtime(src, (300.0, 200.0));
    drop(rt);
    logged
        .borrow()
        .iter()
        .filter(|(l, _)| *l == LogLevel::Error)
        .map(|(_, m)| m.clone())
        .collect()
}

fn info(rt: &Runtime<Script>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn rect_of(rt: &Runtime<Script>, key: &str) -> [f32; 4] {
    rt.presented(key)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .0
}

fn fnum(d: &Data, field: &str) -> f64 {
    d.get(field)
        .as_f64()
        .unwrap_or_else(|| panic!("missing number {field} in {d:?}"))
}

fn fbool(d: &Data, field: &str) -> Option<bool> {
    match d.get(field) {
        Data::Bool(b) => Some(*b),
        _ => None,
    }
}

#[test]
fn on_drag_delivers_down_move_up_with_coords_clamped_fractions_and_deltas() {
    let src = r#"
const ui = require("@rune/ui");
const host = require("@rune/host");
module.exports = {
    render() {
        return ui.col({ w: 300, h: 200, pad: 20 }, [
            ui.box({
                key: "pad",
                w: 100,
                h: 50,
                fill: "indicator",
                onDrag(e) {
                    host.record(e);
                },
            }),
        ]);
    },
};
"#;
    let (mut rt, logged, seen) = render_with_sink(src, (300.0, 200.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    let r = rect_of(&rt, "pad");
    // Press at (25, 10) inside the 100x50 pad -> fx=0.25, fy=0.20, dx=0, dy=0.
    rt.pointer_down(r[0] + 25.0, r[1] + 10.0);
    rt.frame(1.0 / 60.0);
    // Drag past the right edge (+125, +25) -> x=150, y=35, fx clamps to 1.0, fy=0.70, dx=125, dy=25.
    rt.pointer_move(r[0] + 150.0, r[1] + 35.0);
    rt.frame(2.0 / 60.0);
    // Release.
    rt.pointer_up(r[0] + 150.0, r[1] + 35.0);
    rt.frame(3.0 / 60.0);

    let events = seen.borrow();
    assert_eq!(events.len(), 3, "expected down/move/up, got {events:?}");

    let down = &events[0];
    assert_eq!(down.get("kind").as_str(), Some("drag"));
    assert_eq!(down.get("key").as_str(), Some("pad"));
    assert_eq!(down.get("phase").as_str(), Some("down"));
    assert_eq!(fbool(down, "cancelled"), Some(false));
    assert!((fnum(down, "x") - 25.0).abs() < 0.5, "down x: {down:?}");
    assert!((fnum(down, "y") - 10.0).abs() < 0.5, "down y: {down:?}");
    assert!((fnum(down, "fx") - 0.25).abs() < 1e-2, "down fx: {down:?}");
    assert!((fnum(down, "fy") - 0.20).abs() < 1e-2, "down fy: {down:?}");
    assert!((fnum(down, "dx")).abs() < 1e-3, "down dx: {down:?}");
    assert!((fnum(down, "dy")).abs() < 1e-3, "down dy: {down:?}");

    let mv = &events[1];
    assert_eq!(mv.get("phase").as_str(), Some("move"));
    assert!((fnum(mv, "x") - 150.0).abs() < 0.5, "move x: {mv:?}");
    assert!((fnum(mv, "y") - 35.0).abs() < 0.5, "move y: {mv:?}");
    assert!(
        (fnum(mv, "fx") - 1.0).abs() < 1e-3,
        "move fx clamps to 1: {mv:?}"
    );
    assert!((fnum(mv, "fy") - 0.70).abs() < 1e-2, "move fy: {mv:?}");
    assert!((fnum(mv, "dx") - 125.0).abs() < 0.5, "move dx: {mv:?}");
    assert!((fnum(mv, "dy") - 25.0).abs() < 0.5, "move dy: {mv:?}");

    let up = &events[2];
    assert_eq!(up.get("phase").as_str(), Some("up"));
    assert_eq!(fbool(up, "cancelled"), Some(false));
}

#[test]
fn on_drag_reports_cancellation_respects_disabled_and_validates_type() {
    let src = r#"
const ui = require("@rune/ui");
const host = require("@rune/host");
module.exports = {
    render() {
        return ui.col({ w: 240, h: 200, gap: 8 }, [
            ui.box({ key: "active", w: 100, h: 40, fill: "indicator", onDrag(e) { host.record(e); } }),
            ui.box({ key: "off", w: 100, h: 40, fill: "indicator", disabled: true, onDrag(e) { host.record(e); } }),
        ]);
    },
};
"#;
    let (mut rt, logged, seen) = render_with_sink(src, (240.0, 200.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    let (ax, ay) = rt.find("active").expect("active");
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.cancel_pointer();
    rt.frame(2.0 / 60.0);
    {
        let events = seen.borrow();
        assert_eq!(
            events.last().and_then(|e| e.get("phase").as_str()),
            Some("up"),
            "cancel ends with up: {events:?}"
        );
        assert_eq!(
            events.last().and_then(|e| fbool(e, "cancelled")),
            Some(true),
            "cancel sets cancelled=true: {events:?}"
        );
    }

    seen.borrow_mut().clear();
    let (ox, oy) = rt.find("off").expect("off");
    rt.pointer_down(ox, oy);
    rt.pointer_move(ox + 20.0, oy);
    rt.pointer_up(ox + 20.0, oy);
    rt.frame(3.0 / 60.0);
    assert!(
        seen.borrow().is_empty(),
        "disabled onDrag must not fire: {:?}",
        seen.borrow()
    );

    let errs = render_errors(
        r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.box({ onDrag: 42 }); } };"#,
    );
    assert!(
        errs.iter().any(|e| e.contains("onDrag")),
        "expected onDrag type error, got {errs:?}"
    );
}

#[test]
fn on_drag_works_with_drag_axis_on_touch_scroll() {
    let src = r#"
const ui = require("@rune/ui");
const host = require("@rune/host");
module.exports = {
    render() {
        const rows = [];
        for (let i = 1; i <= 12; i += 1) {
            rows.push(ui.box({
                key: "r" + i,
                w: 200,
                h: 40,
                dragAxis: "x",
                onDrag(e) { host.record(e); },
            }));
        }
        return ui.col({ key: "list", w: 200, h: 160, scrollY: true }, rows);
    },
};
"#;
    let (mut rt, logged, seen) = render_with_sink(src, (200.0, 160.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 145.0, 21.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 145.0, 21.0, 0.02);
    rt.frame(1.0 / 60.0);
    let events = seen.borrow();
    assert!(
        events
            .iter()
            .any(|e| e.get("phase").as_str() == Some("move")
                && (fnum(e, "dx") - 45.0).abs() < 0.5
                && fbool(e, "cancelled") == Some(false)),
        "expected horizontal touch drag move: {events:?}"
    );
}

#[test]
fn ui_rich_builds_spans_strikes_links_and_shapes_sized_runs() {
    let src = r##"
const ui = require("@rune/ui");
const RED = ui.hex("#ff0000");
const BLUE = ui.hex("#0000ff");
const STYLE = Object.freeze({ color: RED });
module.exports = {
    render() {
        return ui.col({ w: 360, gap: 8 }, [
            ui.rich([
                "héllo ",
                false,
                null,
                { text: "世界", color: BLUE, bold: true, italic: true, underline: true, strike: true },
                " ",
                { text: "w600", bold: true, weight: "semibold", mono: true, strike: RED, underline: RED },
                " ",
                { text: "docs", href: "https://example.com/docs", underline: true },
                " ",
                42,
            ], STYLE, { key: "mixed" }),
            ui.rich(["small"], { key: "small" }),
            ui.rich([{ text: "BIG", size: 36 }], { key: "big" }),
        ]);
    },
};
"##;
    APPLIED.with(|a| a.borrow_mut().clear());
    let (rt, logged) = render_runtime(src, (360.0, 300.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    assert_eq!(
        info(&rt, "mixed").text.as_deref(),
        Some("héllo 世界 w600 docs 42")
    );
    let h_small = rect_of(&rt, "small")[3];
    let h_big = rect_of(&rt, "big")[3];
    assert!(
        h_big > h_small * 1.8,
        "size=36 span should grow line height: small={h_small}, big={h_big}"
    );

    let applied: Vec<AppliedRich> = APPLIED.with(|a| a.borrow().clone());
    let mixed = applied
        .iter()
        .find(|r| r.content == "héllo 世界 w600 docs 42")
        .expect("mixed applied");
    let red = rune::color::hex("#ff0000").unwrap();
    let blue = rune::color::hex("#0000ff").unwrap();

    // Byte offsets: "héllo " = 7 bytes; "世界" = 6 bytes (7..13); " " = 13..14; "w600" = 14..18; " " = 18..19; "docs" = 19..23.
    assert_eq!(mixed.spans.len(), 3, "spans: {:?}", mixed.spans);
    let s0 = &mixed.spans[0];
    assert_eq!((s0.start, s0.end), (7, 13));
    assert_eq!(s0.color, Some(blue));
    assert_eq!(s0.weight, Some(700.0));
    assert!(s0.italic);
    assert_eq!(
        s0.underline,
        Some(blue),
        "underline=true inherits segment color"
    );

    let s1 = &mixed.spans[1];
    assert_eq!((s1.start, s1.end), (14, 18));
    assert_eq!(s1.weight, Some(600.0), "explicit weight wins over bold");
    assert!(s1.mono);
    assert_eq!(s1.underline, Some(red));

    let s2 = &mixed.spans[2];
    assert_eq!((s2.start, s2.end), (19, 23));
    assert_eq!(
        s2.underline,
        Some(red),
        "underline=true without segment color inherits frozen STYLE color"
    );

    assert_eq!(mixed.strikes, vec![(7, 13, None), (14, 18, Some(red))]);
    assert_eq!(
        mixed.links,
        vec![(19, 23, "https://example.com/docs".to_owned())]
    );
}

#[test]
fn ui_rich_href_fires_on_link_and_respects_disabled() {
    let src = r#"
const ui = require("@rune/ui");
const host = require("@rune/host");
module.exports = {
    render() {
        return ui.col({ w: 240, h: 120, gap: 8 }, [
            ui.rich([{ text: "Open Docs", href: "https://example.com/docs", underline: true }], {
                key: "lnk",
                onLink(e) { host.record(e); },
            }),
            ui.rich([{ text: "Disabled Link", href: "https://example.com/off" }], {
                key: "off",
                disabled: true,
                onLink(e) { host.record(e); },
            }),
        ]);
    },
};
"#;
    let (mut rt, logged, seen) = render_with_sink(src, (240.0, 120.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );

    let r = rect_of(&rt, "lnk");
    let (x, y) = (r[0] + 12.0, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    {
        let events = seen.borrow();
        assert_eq!(events.len(), 1, "expected 1 link click: {events:?}");
        assert_eq!(events[0].get("kind").as_str(), Some("link"));
        assert_eq!(events[0].get("key").as_str(), Some("lnk"));
        assert_eq!(
            events[0].get("href").as_str(),
            Some("https://example.com/docs")
        );
    }

    seen.borrow_mut().clear();
    let ro = rect_of(&rt, "off");
    let (ox, oy) = (ro[0] + 12.0, ro[1] + ro[3] * 0.5);
    rt.pointer_move(ox, oy);
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(2.0 / 60.0);
    assert!(
        seen.borrow().is_empty(),
        "disabled onLink must not fire: {:?}",
        seen.borrow()
    );
}

#[test]
fn ui_rich_rejects_bad_arguments_and_unknown_segment_props() {
    for (expr, want) in [
        (r#""plain""#, "ui.rich needs a list"),
        (r#"[true]"#, "segment 0"),
        (r#"[{ color: "indicator" }]"#, "needs a text string"),
        (r#"[{ text: "a", bold: "yes" }]"#, "bold"),
        (r#"[{ text: "a", weight: "heavy" }]"#, "weight"),
        (r#"[{ text: "a", weight: 0 }]"#, "weight"),
        (r#"[{ text: "a", weight: -200 }]"#, "weight"),
        (r#"[{ text: "a", size: 0 }]"#, "size"),
        (r#"[{ text: "a", italic: 1 }]"#, "italic"),
        (r#"[{ text: "a", underline: 3 }]"#, "underline"),
        (r#"[{ text: "a", strike: 3 }]"#, "strike"),
        (r#"[{ text: "a", href: "" }]"#, "href"),
        (r#"[{ text: "a", href: 9 }]"#, "href"),
        (
            r#"[{ text: "a", colour: "indicator" }]"#,
            "unknown prop `colour`",
        ),
    ] {
        let src = format!(
            r#"const ui = require("@rune/ui"); module.exports = {{ render() {{ return ui.rich({expr}); }} }};"#
        );
        let errs = render_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains(want)),
            "expected {want:?} for {expr}, got {errs:?}"
        );
    }
}

fn strict_errors(src: &str) -> Vec<String> {
    let logged = Rc::new(RefCell::new(Vec::new()));
    let sink = logged.clone();
    let options = ScriptOptions::new()
        .strict_props(true)
        .on_log(move |level, msg| sink.borrow_mut().push((level, msg.to_owned())));
    let script = Script::with_options("rich_strict_test", Sources::single(src), options);
    assert!(
        script.error().is_none(),
        "start error: {:?}",
        script.error()
    );
    let _el = script.render_uncached::<()>("render", false);
    logged
        .borrow()
        .iter()
        .filter(|(l, _)| *l == LogLevel::Error)
        .map(|(_, m)| m.clone())
        .collect()
}

#[test]
fn rich_only_atoms_remain_unknown_props_on_regular_elements() {
    for (prop, val) in [
        ("text", r#""x""#),
        ("bold", "true"),
        ("italic", "true"),
        ("underline", "true"),
        ("strike", "true"),
        ("href", r#""https://example.com""#),
    ] {
        let want = format!("unknown prop `{prop}`");
        for call in [
            format!("ui.box({{ {prop}: {val} }})"),
            format!("ui.box({{ {prop}: null }})"),
            format!("ui.box({{ {prop}: undefined }})"),
            format!(r#"ui.text("", {{ {prop}: {val} }})"#),
            format!("ui.rich([], {{ {prop}: {val} }})"),
        ] {
            let src = format!(
                r#"const ui = require("@rune/ui"); module.exports = {{ render() {{ return {call}; }} }};"#
            );
            let errs = strict_errors(&src);
            assert!(
                errs.iter().any(|e| e.contains(&want)),
                "expected {want:?} for {call}, got {errs:?}"
            );
        }
    }
}

#[test]
fn ui_rich_decodes_numbers_duplicates_empty_and_utf8_offsets() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        const overridden = Object.assign({ text: "first", italic: true }, { text: "second" });
        return ui.col({ w: 400, gap: 8 }, [
            ui.rich([], { key: "empty" }),
            ui.rich([{ text: "", bold: true, strike: true, href: "https://example.com" }, "ok"], {
                key: "empty_seg",
            }),
            ui.rich([
                "αβ ",
                { text: 42, bold: true },
                ", ",
                { text: 3.5, italic: true },
                " ",
                { text: "old", bold: true, text: "new" },
                " ",
                overridden,
                " ",
                { bold: true, text: "rev" },
                " ",
                { text: "🚀é", underline: true, strike: true, href: "https://example.com/u" },
                " ",
                { text: "", bold: true },
                0,
            ], { key: "multi" }),
        ]);
    },
};
"#;
    APPLIED.with(|a| a.borrow_mut().clear());
    let (rt, logged) = render_runtime(src, (400.0, 200.0));
    assert!(
        logged.borrow().is_empty(),
        "unexpected logs: {:?}",
        logged.borrow()
    );
    assert_eq!(info(&rt, "empty_seg").text.as_deref(), Some("ok"));
    let expected = "αβ 42, 3.5 new second rev 🚀é 0";
    assert_eq!(info(&rt, "multi").text.as_deref(), Some(expected));

    let applied: Vec<AppliedRich> = APPLIED.with(|a| a.borrow().clone());
    let empty = applied
        .iter()
        .find(|r| r.content.is_empty())
        .expect("empty applied");
    assert!(empty.spans.is_empty());
    assert!(empty.strikes.is_empty());
    assert!(empty.links.is_empty());

    let empty_seg = applied
        .iter()
        .find(|r| r.content == "ok")
        .expect("empty_seg applied");
    assert!(empty_seg.spans.is_empty());
    assert!(empty_seg.strikes.is_empty());
    assert!(empty_seg.links.is_empty());

    let multi = applied
        .iter()
        .find(|r| r.content == expected)
        .expect("multi applied");
    let offsets: Vec<(u32, u32)> = multi.spans.iter().map(|s| (s.start, s.end)).collect();
    assert_eq!(
        offsets,
        vec![(5, 7), (9, 12), (13, 16), (17, 23), (24, 27), (28, 34)]
    );
    assert_eq!(multi.spans[0].weight, Some(700.0));
    assert!(multi.spans[1].italic);
    assert_eq!(multi.spans[2].weight, Some(700.0));
    assert!(multi.spans[3].italic);
    assert_eq!(multi.spans[4].weight, Some(700.0));
    assert!(multi.spans[5].underline.is_some());
    assert_eq!(multi.strikes, vec![(28, 34, None)]);
    assert_eq!(
        multi.links,
        vec![(28, 34, "https://example.com/u".to_owned())]
    );
}

#[test]
fn ui_rich_rejects_invalid_text_and_rolls_back_content_on_error() {
    for (expr, want) in [
        ("[{ text: true }]", "text must be a string"),
        ("[{ text: null }]", "text must be a string"),
        ("[{ text: undefined }]", "text must be a string"),
        ("[{ text: {} }]", "text must be a string"),
        ("[{}]", "needs a text string"),
        (r#"[{ text: "a", w: 10 }]"#, "ui.rich: unknown prop `w`"),
        (
            r#"[{ text: "a", colour: "indicator" }]"#,
            "ui.rich: unknown prop `colour`",
        ),
        (
            r#"[{ text: "a", ["bold\0x"]: true }]"#,
            "ui.rich: unknown prop `bold\\0x`",
        ),
    ] {
        let src = format!(
            r#"const ui = require("@rune/ui"); module.exports = {{ render() {{ return ui.rich({expr}); }} }};"#
        );
        let errs = strict_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains(want)),
            "expected {want:?} for {expr}, got {errs:?}"
        );
    }

    let prefix = "prefix-héllo-";
    let results: Rc<RefCell<Vec<(bool, String, usize, usize, usize)>>> = Rc::default();
    let sink = Rc::clone(&results);
    let options = ScriptOptions::new()
        .strict_props(true)
        .setup(move |host| {
            let sink = Rc::clone(&sink);
            let ctx = host.ctx();
            let f = ctx.new_local_fn("checkRollback", move |ctx, args| {
                let mut content = String::from(prefix);
                let mut spans = Vec::new();
                let mut default_underline_mask = 0u64;
                let mut extra_default_underlines = Vec::new();
                let mut strikes = Vec::new();
                let mut links = Vec::new();
                let res = super::super::top(|frame| {
                    super::read_segment(
                        ctx,
                        args.get(0),
                        0,
                        1,
                        &frame.env,
                        &mut content,
                        &mut spans,
                        &mut default_underline_mask,
                        &mut extra_default_underlines,
                        &mut strikes,
                        &mut links,
                    )
                });
                assert_eq!(default_underline_mask, 0);
                assert!(extra_default_underlines.is_empty());
                sink.borrow_mut().push((
                    matches!(res, Some(Err(_))),
                    content,
                    spans.len(),
                    strikes.len(),
                    links.len(),
                ));
                Ok(Val::UNDEFINED)
            });
            let obj = ctx.new_object(1);
            ctx.obj_set_str(obj, "checkRollback", f);
            host.register_module("@rune/host", obj);
            Ok(())
        });
    let src = r#"
const ui = require("@rune/ui");
const host = require("@rune/host");
module.exports = {
    render() {
        host.checkRollback({ text: "partial-append", bold: "yes" });
        host.checkRollback({ text: "partial-append", unknownKey: 1 });
        host.checkRollback({ text: "partial-append", href: "" });
        host.checkRollback({ text: true });
        host.checkRollback({ text: null });
        host.checkRollback({ color: "indicator" });
        return ui.box({});
    },
};
"#;
    let script = Script::with_options("rich_rollback_test", Sources::single(src), options);
    assert!(
        script.error().is_none(),
        "start error: {:?}",
        script.error()
    );
    let _el = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "unexpected logs: {:?}", script.log());
    let seen = results.borrow();
    assert_eq!(seen.len(), 6, "expected 6 rollback checks, got {seen:?}");
    for (idx, row) in seen.iter().enumerate() {
        assert_eq!(
            row,
            &(true, prefix.to_owned(), 0, 0, 0),
            "case {idx} corrupted content or buffers: {row:?}"
        );
    }
}

#[test]
fn host_node_preserves_check_unknown_for_rich_only_atoms_cached_and_uncached() {
    let allow = HostNode::new("allowRich", |_| Ok(rune::el())).props(|n| {
        matches!(
            n,
            "text" | "bold" | "italic" | "underline" | "strike" | "href"
        )
    });
    let deny = HostNode::new("denyRich", |_| Ok(rune::el())).props(|_| false);
    let open = HostNode::new("openRich", |_| Ok(rune::el()));

    let src = r#"
const ui = require("@rune/ui");
const ALLOW_TEXT = Object.freeze({ text: "declared-unread", bold: true });
const ALLOW_NULL = Object.freeze({ text: null, href: undefined });
const DENY_TEXT = Object.freeze({ text: "x" });
const DENY_NULL = Object.freeze({ text: null });
const DENY_UNDEF = Object.freeze({ href: undefined });
const DENY_BOLD = Object.freeze({ bold: true });
let errs = [];
function catchErr(fn) {
    try { fn(); errs.push("OK"); } catch (e) { errs.push(e.message || String(e)); }
}
module.exports = {
    render() {
        errs = [];
        ui.allowRich({ text: "a", bold: true, italic: true, underline: true, strike: true, href: "https://example.com" });
        ui.allowRich({ text: null, bold: undefined });
        ui.allowRich(ALLOW_TEXT);
        ui.allowRich(ALLOW_TEXT);
        ui.allowRich(ALLOW_NULL);
        ui.allowRich(ALLOW_NULL);
        ui.openRich({ text: "x", bold: null });
        ui.openRich(ALLOW_TEXT);
        ui.openRich(ALLOW_TEXT);
        for (const obj of [
            { text: "x" },
            { text: null },
            { href: undefined },
            DENY_TEXT,
            DENY_TEXT,
            DENY_NULL,
            DENY_NULL,
            DENY_UNDEF,
            DENY_UNDEF,
            DENY_BOLD,
            DENY_BOLD,
        ]) {
            catchErr(() => ui.denyRich(obj));
        }
        return ui.box({});
    },
    errs() { return errs; },
};
"#;
    let script = Script::with_options(
        "rich_host_node_test",
        Sources::single(src),
        ScriptOptions::new()
            .node(allow)
            .node(deny)
            .node(open)
            .strict_props(true),
    );
    assert!(
        script.error().is_none(),
        "start error: {:?}",
        script.error()
    );
    let _el = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "unexpected logs: {:?}", script.log());
    let Data::List(list) = script.query("errs", []).expect("errs") else {
        panic!("expected error list");
    };
    let expected = [
        "ui.denyRich: unknown prop `text`",
        "ui.denyRich: unknown prop `text`",
        "ui.denyRich: unknown prop `href`",
        "ui.denyRich: unknown prop `text`",
        "ui.denyRich: unknown prop `text`",
        "ui.denyRich: unknown prop `text`",
        "ui.denyRich: unknown prop `text`",
        "ui.denyRich: unknown prop `href`",
        "ui.denyRich: unknown prop `href`",
        "ui.denyRich: unknown prop `bold`",
        "ui.denyRich: unknown prop `bold`",
    ];
    assert_eq!(list.len(), expected.len(), "got {list:?}");
    for (idx, want) in expected.iter().enumerate() {
        let got = list[idx].as_str().expect("error string");
        assert!(got.contains(want), "case {idx}: expected {want:?}, got {got:?}");
    }
}

#[test]
fn virtual_list_preserves_prefix_for_rich_only_atoms() {
    for (prop, val) in [
        ("text", r#""x""#),
        ("text", "null"),
        ("bold", "true"),
        ("bold", "undefined"),
        ("italic", "true"),
        ("underline", "true"),
        ("strike", "true"),
        ("href", r#""https://example.com""#),
    ] {
        let src = format!(
            r#"const ui = require("@rune/ui"); module.exports = {{ render() {{ return ui.virtualList({{ count: 0, renderRow() {{ return ui.box({{}}); }}, {prop}: {val} }}); }} }};"#
        );
        let want = format!("ui.virtualList: unknown prop `{prop}`");
        let errs = strict_errors(&src);
        assert!(
            errs.iter().any(|e| e.contains(&want)),
            "expected {want:?} for {prop}: {val}, got {errs:?}"
        );
    }
}
