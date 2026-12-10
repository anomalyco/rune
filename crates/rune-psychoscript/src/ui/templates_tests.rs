//! Unit tests for lazy [`Template`] storage/upgrades, retained-byte accounting, and O(1)
//! atom-indexed `@rune/ui` prop decoding parity.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use rune::{Cx, Env as RuneEnv, Runtime};

use super::super::atoms::{Atom, NAMES, PropName, atom};
use super::{TemplateBody, Templates, UnderTemplate};
use crate::{HostNode, LogLevel, Script, ScriptOptions, Sources};

type CacheSlot = Rc<RefCell<Option<Rc<RefCell<Templates>>>>>;

#[test]
fn atom_lut_matches_every_prop_name_and_rejects_unknowns() {
    for &(name, expected) in NAMES {
        assert_eq!(atom(name), Some(expected), "atom({name:?}) mismatch");
        assert_eq!(expected.as_str(), name, "as_str mismatch for {expected:?}");
    }

    for unknown in [
        "",
        "W",
        "H",
        "k",
        "ke",
        "keys",
        "pad\0",
        "unknownProp",
        "estimatedRowHeightExtra",
        "custom_host_prop",
    ] {
        assert_eq!(atom(unknown), None, "expected None for {unknown:?}");
    }

    let std_name = PropName::from_entry(atom("fill"), "fill");
    assert_eq!(std_name.as_str(), "fill");
    assert_eq!(std_name.atom(), Some(Atom::Fill));
    assert_eq!(std_name.heap_bytes(), 0);

    let custom_name = PropName::from_entry(atom("badgeCount"), "badgeCount");
    assert_eq!(custom_name.as_str(), "badgeCount");
    assert_eq!(custom_name.atom(), None);
    assert_eq!(custom_name.heap_bytes(), "badgeCount".len());
}

#[test]
fn lazy_template_keeps_whole_and_under_minimal_and_upgrades_both_ways() {
    let cache: CacheSlot = Rc::new(RefCell::new(None));
    let cache_in = Rc::clone(&cache);
    let capture = HostNode::new("capture", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        Ok(rune::el())
    });

    let src = r#"
const ui = require("@rune/ui");
const WHOLE_ONLY = Object.freeze({ w: 80, h: 24, pad: 4, fill: "card" });
const UNDER_ONLY = Object.freeze({ w: 90, h: 30, pad: 6, fill: "card" });
const WHOLE_THEN_LAYERED = Object.freeze({ w: 100, h: 32, pad: 8, fill: "card" });
const LAYERED_THEN_WHOLE = Object.freeze({ w: 110, h: 36, pad: 10, fill: "card" });
const TEXT_STYLE = Object.freeze({ size: 15, color: "text" });

module.exports = {
    phase1() {
        return ui.col({ w: 400, h: 400 }, [
            ui.capture(),
            ui.box(WHOLE_ONLY),
            ui.box(UNDER_ONLY, { key: "under-only" }),
            ui.box(WHOLE_THEN_LAYERED),
            ui.box(LAYERED_THEN_WHOLE, { key: "layered-first" }),
            ui.text("hello", TEXT_STYLE),
        ]);
    },
    phase2() {
        return ui.col({ w: 400, h: 400 }, [
            ui.capture(),
            ui.box(WHOLE_ONLY),
            ui.box(UNDER_ONLY, { key: "under-only" }),
            ui.box(WHOLE_THEN_LAYERED, { key: "now-layered", h: 48 }),
            ui.box(LAYERED_THEN_WHOLE),
            ui.text("world", TEXT_STYLE, { key: "text-layered" }),
        ]);
    },
};
"#;
    let script = Script::with_options(
        "lazy_templates",
        Sources::single(src),
        ScriptOptions::new().node(capture),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Render 1: WHOLE_ONLY, WHOLE_THEN_LAYERED, TEXT_STYLE are Whole-only;
    // UNDER_ONLY and LAYERED_THEN_WHOLE are Under-only. Zero templates carry both Els yet.
    let _el1 = script.render_uncached::<()>("phase1", false);
    assert!(script.log().is_empty(), "phase1 logs: {:?}", script.log());
    let (counts1, retained1) = {
        let slot = cache.borrow();
        let t = slot.as_ref().expect("templates").borrow();
        let whole_body_bytes: usize = t
            .nodes
            .values()
            .filter(|entry| matches!(entry.body, TemplateBody::Whole(_)))
            .map(|entry| entry.body.retained_bytes())
            .sum();
        assert_eq!(
            whole_body_bytes, 0,
            "Whole-only templates own zero UnderTemplate heap bytes"
        );
        let under_body_bytes: usize = t
            .nodes
            .values()
            .filter(|entry| matches!(entry.body, TemplateBody::Under(_)))
            .map(|entry| entry.body.retained_bytes())
            .sum();
        assert!(
            under_body_bytes >= 2 * std::mem::size_of::<UnderTemplate>(),
            "Under-only templates account for boxed UnderTemplate ({under_body_bytes})"
        );
        (t.body_counts(), t.retained_bytes(&mut HashSet::new()))
    };
    assert_eq!(counts1, (3, 2, 0), "expected 3 Whole, 2 Under, 0 Both");

    // Render 2: WHOLE_THEN_LAYERED and TEXT_STYLE upgrade Whole -> Both;
    // LAYERED_THEN_WHOLE upgrades Under -> Both lazily without JS re-decode.
    let _el2 = script.render_uncached::<()>("phase2", false);
    assert!(script.log().is_empty(), "phase2 logs: {:?}", script.log());
    let (counts2, retained2) = {
        let slot = cache.borrow();
        let t = slot.as_ref().expect("templates").borrow();
        (t.body_counts(), t.retained_bytes(&mut HashSet::new()))
    };
    assert_eq!(
        counts2,
        (1, 1, 3),
        "expected 1 Whole, 1 Under, 3 Both after upgrades"
    );
    assert!(
        retained2 >= retained1 + 2 * std::mem::size_of::<UnderTemplate>(),
        "retained_bytes must grow when Whole templates materialize UnderTemplate ({retained1} -> {retained2})"
    );
}

#[test]
fn ui_prop_decode_parity_for_known_unknown_dynamic_and_host_props() {
    let cache: CacheSlot = Rc::new(RefCell::new(None));
    let seen_host: Rc<RefCell<Vec<(Option<String>, Option<f64>, bool)>>> = Rc::default();
    let cache_in = Rc::clone(&cache);
    let seen_in = Rc::clone(&seen_host);
    let chip = HostNode::new("chip", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        seen_in.borrow_mut().push((
            args.string("variant").map(str::to_owned),
            args.number("badgeCount"),
            args.flag("selected"),
        ));
        Ok(rune::el())
    })
    .props(|n| matches!(n, "variant" | "badgeCount" | "selected"));

    let logged: Rc<RefCell<Vec<(LogLevel, String)>>> = Rc::default();
    let log_sink = Rc::clone(&logged);
    let src = r#"
const ui = require("@rune/ui");
const dynW = "w";
const dynUnknown = "custom_" + 1;
const FROZEN_CHIP = Object.freeze({ w: 64, h: 20, key: "frozen-chip", variant: "solid", badgeCount: 3 });

module.exports = {
    render() {
        return ui.col({ w: 300, h: 300 }, [
            ui.box({ [dynW]: 77, h: 19, key: "dyn-box", [dynUnknown]: 5 }),
            ui.chip(FROZEN_CHIP),
            ui.chip({ w: 50, h: 18, key: "live-chip", variant: "ghost", badgeCount: 9, selected: true }),
        ]);
    },
};
"#;
    let script = Script::with_options(
        "prop_decode_parity",
        Sources::single(src),
        ScriptOptions::new()
            .strict_props(false)
            .node(chip)
            .on_log(move |level, msg| log_sink.borrow_mut().push((level, msg.to_owned()))),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (300.0, 300.0),
        RuneEnv::new(true, 1.0),
    );
    rt.frame(0.0);

    let els = rt.elements();
    let find_rect = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
            .rect
    };
    assert_eq!(find_rect("dyn-box")[2], 77.0);
    assert_eq!(find_rect("dyn-box")[3], 19.0);
    assert_eq!(find_rect("frozen-chip")[2], 64.0);
    assert_eq!(find_rect("frozen-chip")[3], 20.0);
    assert_eq!(find_rect("live-chip")[2], 50.0);
    assert_eq!(find_rect("live-chip")[3], 18.0);

    assert_eq!(
        *seen_host.borrow(),
        vec![
            (Some("solid".to_owned()), Some(3.0), false),
            (Some("ghost".to_owned()), Some(9.0), true),
        ]
    );
    assert!(
        logged
            .borrow()
            .iter()
            .any(|(lvl, msg)| *lvl == LogLevel::Warn && msg.contains("unknown prop `custom_1`")),
        "expected unknown prop warning for dynamic key, got {:?}",
        logged.borrow()
    );

    // Cached host template stores standard Atom names with 0 heap bytes and custom names exact-fit.
    let slot = cache.borrow();
    let templates = slot.as_ref().expect("templates").borrow();
    let host_tpl = templates.host.entries.values().next().expect("cached chip");
    for entry in host_tpl.entries.iter() {
        match entry.name.as_str() {
            "w" | "h" | "key" => assert_eq!(entry.name.heap_bytes(), 0),
            "variant" | "badgeCount" => {
                assert_eq!(entry.name.heap_bytes(), entry.name.as_str().len());
            }
            other => panic!("unexpected cached entry {other}"),
        }
    }

    // Strict mode turns unknown prop into an error.
    let strict_logs: Rc<RefCell<Vec<(LogLevel, String)>>> = Rc::default();
    let strict_sink = Rc::clone(&strict_logs);
    let strict_script = Script::with_options(
        "strict_unknown",
        Sources::single(
            r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.box({ w: 10, bogusProp: 1 }); } };"#,
        ),
        ScriptOptions::new()
            .strict_props(true)
            .on_log(move |level, msg| strict_sink.borrow_mut().push((level, msg.to_owned()))),
    );
    let _ = strict_script.render_uncached::<()>("render", false);
    assert!(
        strict_logs
            .borrow()
            .iter()
            .any(|(lvl, msg)| *lvl == LogLevel::Error && msg.contains("unknown prop `bogusProp`")),
        "expected strict error for bogusProp, got {:?}",
        strict_logs.borrow()
    );
}
