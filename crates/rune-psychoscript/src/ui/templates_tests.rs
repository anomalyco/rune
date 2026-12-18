//! Unit tests for lazy [`Template`] storage/upgrades, retained-byte accounting, and O(1)
//! atom-indexed `@rune/ui` prop decoding parity.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use rune::{Color, Cx, Env as RuneEnv, Runtime};

use super::super::atoms::{Atom, NAMES, PropName, atom};
use super::{TemplateBody, Templates, UnderTemplate};
use crate::{Data, HostNode, LogLevel, Script, ScriptOptions, Sources};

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

#[test]
fn optional_palette_tokens_preserve_fill_and_invalidate_after_upgrade() {
    let card = rune::color::hex("#224466").expect("card hex");
    let sel_color = rune::color::hex("#3388ff").expect("sel hex");
    let sep1 = rune::color::hex("#aa5522").expect("sep1 hex");
    let sep2 = rune::color::hex("#22aa88").expect("sep2 hex");

    let selected = Rc::new(Cell::new(None::<Color>));
    let separator = Rc::new(Cell::new(sep1));
    let logged: Rc<RefCell<Vec<(LogLevel, String)>>> = Rc::default();

    let sel_p = Rc::clone(&selected);
    let sep_p = Rc::clone(&separator);
    let palette = Rc::new(move |name: &str, _dark: bool| match name {
        "card" => Some(card),
        "selected" => sel_p.get(),
        "separator" => Some(sep_p.get()),
        "text" => Some(Color::WHITE),
        _ => None,
    });
    let log_sink = Rc::clone(&logged);

    let src = r#"
const ui = require("@rune/ui");
const CARD_SELECTED = Object.freeze({ w: 80, h: 24, fill: "card", selected: true });
const BORDER_ONLY = Object.freeze({ w: 80, h: 24, borderWidth: 1 });
let mode = 0;
module.exports = {
    setMode(m) { mode = m; },
    render() {
        if (mode === 0) {
            return ui.col({ w: 200, h: 200 }, [
                ui.box(CARD_SELECTED),
                ui.box(BORDER_ONLY, { key: "border-layered" }),
            ]);
        }
        return ui.col({ w: 200, h: 200 }, [
            ui.box(CARD_SELECTED),
            ui.box(BORDER_ONLY),
        ]);
    },
};
"#;

    let script = Script::with_options(
        "optional_palette_tokens",
        Sources::single(src),
        ScriptOptions::new()
            .palette(palette)
            .on_log(move |level, msg| log_sink.borrow_mut().push((level, msg.to_owned()))),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    struct State {
        script: Script,
        tick: u32,
    }
    let mut rt = Runtime::new(
        State { script, tick: 0 },
        |s: &State, _cx: &mut Cx<State>| {
            let _ = s.tick;
            s.script.render_uncached::<State>("render", false)
        },
        (200.0, 200.0),
        RuneEnv::new(true, 1.0),
    );
    let find_at_y = |rt: &Runtime<State>, y: f32| {
        rt.elements()
            .into_iter()
            .find(|e| (e.rect[2] - 80.0).abs() < 0.5 && (e.rect[1] - y).abs() < 0.5)
            .unwrap_or_else(|| panic!("missing 80pt box at y={y}"))
    };

    // Frame 1: `"selected"` absent -> explicit `fill: "card"` preserved, zero warnings.
    rt.frame(0.0);
    assert_eq!(find_at_y(&rt, 0.0).fill, card);
    assert_eq!(find_at_y(&rt, 24.0).border_color, Some(sep1));
    assert!(logged.borrow().is_empty(), "logs: {:?}", logged.borrow());

    // Frame 2: cache hit with `"selected"` still absent -> never warns or caches TRANSPARENT.
    rt.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt.frame(0.016);
    assert_eq!(find_at_y(&rt, 0.0).fill, card);
    assert!(logged.borrow().is_empty(), "logs: {:?}", logged.borrow());

    // Frame 3: `"selected"` appears in palette (same `dark`) AND BORDER_ONLY upgrades Under -> Both.
    selected.set(Some(sel_color));
    rt.state
        .script
        .query("setMode", [Data::Integer(1)])
        .expect("setMode(1)");
    rt.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt.frame(0.032);
    assert_eq!(find_at_y(&rt, 0.0).fill, sel_color);
    assert_eq!(find_at_y(&rt, 24.0).border_color, Some(sep1));
    assert!(logged.borrow().is_empty(), "logs: {:?}", logged.borrow());

    // Frame 4: `"selected"` removed again AND `"separator"` mutated after Under -> Both upgrade.
    // Explicit `fill: "card"` must be restored without warning or TRANSPARENT poisoning, and
    // BORDER_ONLY must invalidate via its merged `"separator"` colour dependency.
    selected.set(None);
    separator.set(sep2);
    rt.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt.frame(0.048);
    assert_eq!(find_at_y(&rt, 0.0).fill, card);
    assert_eq!(find_at_y(&rt, 24.0).border_color, Some(sep2));
    assert!(logged.borrow().is_empty(), "logs: {:?}", logged.borrow());
}

#[test]
fn shallow_frozen_mutation_keeps_whole_and_layered_coherent_after_upgrade() {
    let src = r#"
const ui = require("@rune/ui");
const corners = [4, 4, 4, 4];
const STYLE = Object.freeze({ w: 80, h: 30, fill: "card", corners });
let mode = 0;
module.exports = {
    mutate() { corners[0] = 20; },
    setMode(m) { mode = m; },
    render() {
        if (mode === 0) {
            return ui.col({ w: 200, h: 200 }, [ui.box(STYLE)]);
        }
        if (mode === 1) {
            return ui.col({ w: 200, h: 200 }, [ui.box(STYLE, { key: "layered" })]);
        }
        return ui.col({ w: 200, h: 200 }, [
            ui.box(STYLE),
            ui.box(STYLE, { key: "layered" }),
        ]);
    },
};
"#;
    let script = Script::with_options(
        "shallow_freeze_coherence",
        Sources::single(src),
        ScriptOptions::new(),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    struct State {
        script: Script,
        tick: u32,
    }
    let mut rt = Runtime::new(
        State { script, tick: 0 },
        |s: &State, _cx: &mut Cx<State>| {
            let _ = s.tick;
            s.script.render_uncached::<State>("render", false)
        },
        (200.0, 200.0),
        RuneEnv::new(true, 1.0),
    );
    let find_at_y = |rt: &Runtime<State>, y: f32| {
        rt.elements()
            .into_iter()
            .find(|e| (e.rect[2] - 80.0).abs() < 0.5 && (e.rect[1] - y).abs() < 0.5)
            .unwrap_or_else(|| panic!("missing 80pt box at y={y}"))
    };

    // Frame 1: `ui.box(STYLE)` caches `Whole` with corners[0] == 4.
    rt.frame(0.0);
    assert!((find_at_y(&rt, 0.0).radius - 4.0).abs() < 0.01);

    // Mutate nested array inside the shallow-frozen style, then render layered (`Whole -> Both`).
    rt.state.script.query("mutate", []).expect("mutate");
    rt.state
        .script
        .query("setMode", [Data::Integer(1)])
        .expect("setMode(1)");
    rt.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt.frame(0.016);
    assert!((find_at_y(&rt, 0.0).radius - 20.0).abs() < 0.01);

    // Render both `ui.box(STYLE)` and `ui.box(STYLE, { key: "layered" })`: `Whole` must match
    // `Under` (20pt), never returning the stale pre-mutation 4pt `Whole` snapshot.
    rt.state
        .script
        .query("setMode", [Data::Integer(2)])
        .expect("setMode(2)");
    rt.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt.frame(0.032);
    let whole_r = find_at_y(&rt, 0.0).radius;
    let layered_r = find_at_y(&rt, 30.0).radius;
    assert!(
        (whole_r - 20.0).abs() < 0.01 && (layered_r - 20.0).abs() < 0.01,
        "ui.box(STYLE) ({whole_r}) and ui.box(STYLE, {{}}) ({layered_r}) must stay coherent"
    );
}
#[test]
fn jsx_hoisted_static_props_populate_and_share_template_cache() {
    let cache: CacheSlot = Rc::new(RefCell::new(None));
    let cache_in = Rc::clone(&cache);
    let capture = HostNode::new("capture", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        Ok(rune::el())
    });
    let seen_chip: Rc<RefCell<Vec<(Option<String>, Option<String>)>>> = Rc::default();
    let seen_chip_in = Rc::clone(&seen_chip);
    let chip = HostNode::new("chip", move |args| {
        seen_chip_in.borrow_mut().push((
            args.string("variant").map(str::to_owned),
            args.string("tag").map(str::to_owned),
        ));
        Ok(rune::el())
    })
    .props(|n| matches!(n, "variant" | "tag"));

    let src = r#"
export default {
    render() {
        const boxes = [];
        for (let i = 0; i < 8; i++) {
            boxes.push(<box key={`b${i}`} w={6} h={10} fill="card" />);
        }
        const tKey = "t-dyn";
        const c0 = "zero";
        const c1 = "one";
        return (
            <col w={400} h={400}>
                <capture />
                {boxes}
                <box fill="card" h={10} w={6} />
                <text size={14} key={tKey}>hi</text>
                <chip variant="solid" tag={c0} />
                <chip tag={c1} variant="solid" />
            </col>
        );
    },
};
"#;
    let script = Script::with_options(
        "jsx_hoist_cache",
        Sources::new().with("init.tsx", src),
        ScriptOptions::new().node(capture).node(chip),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _el = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());

    let slot = cache.borrow();
    let templates = slot.as_ref().expect("templates").borrow();
    // 1 Whole (<col>), 1 Under (<text>), 1 Both (<box> shared across 8 mixed + 1 reordered static).
    assert_eq!(templates.body_counts(), (1, 1, 1));
    assert_eq!(templates.host.entries.len(), 1);
    assert_eq!(
        *seen_chip.borrow(),
        vec![
            (Some("solid".to_owned()), Some("zero".to_owned())),
            (Some("solid".to_owned()), Some("one".to_owned())),
        ]
    );
}
