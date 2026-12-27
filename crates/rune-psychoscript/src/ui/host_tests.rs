//! An app-defined node that lists its props (`HostNode::props`): a prop outside the list is an
//! unknown prop (the render fails in debug builds, a warning in release); a listed one is not.

use std::cell::RefCell;
use std::rc::Rc;

use crate::{HostNode, LogLevel, Script, ScriptOptions, Sources};

/// Renders `ui.probe(<props>)` from a script whose `probe` node lists only `text`, and returns
/// what the script logged.
fn render_probe(props: &str) -> Vec<(LogLevel, String)> {
    let logged = Rc::new(RefCell::new(Vec::new()));
    let sink = logged.clone();
    let node = HostNode::new("probe", |args| {
        Ok(rune::text(args.string("text").unwrap_or("")))
    })
    .props(|name| name == "text");
    let options = ScriptOptions::new()
        .node(node)
        .on_log(move |level, message| sink.borrow_mut().push((level, message.to_owned())));
    let mut sources = Sources::new();
    sources.insert(
        "init.js",
        format!(
            "const ui = require(\"@rune/ui\");\nmodule.exports = {{ render(view) {{ return ui.probe({props}); }} }};\n"
        ),
    );
    let script = Script::with_options("probe", sources, options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let _ = script.render_uncached::<()>("render", false);
    logged.take()
}

#[test]
fn an_unlisted_prop_on_an_app_defined_node_is_an_error_in_debug_and_a_warning_in_release() {
    let logged = render_probe(r#"{ text: "a", autofocus: true }"#);
    let level = if cfg!(debug_assertions) {
        LogLevel::Error
    } else {
        LogLevel::Warn
    };
    assert!(
        logged
            .iter()
            .any(|(l, m)| *l == level && m.contains("ui.probe: unknown prop `autofocus`")),
        "expected a {level:?} naming the prop, got {logged:?}"
    );
}

#[test]
fn a_listed_prop_on_an_app_defined_node_is_not_unknown() {
    let logged = render_probe(r#"{ text: "a", key: "probe" }"#);
    assert!(
        !logged
            .iter()
            .any(|(l, m)| *l == LogLevel::Error || m.contains("unknown prop")),
        "got {logged:?}"
    );
}

#[test]
fn new_standard_props_are_listed_and_accepted_on_host_nodes() {
    let names: Vec<&str> = crate::prop_names().collect();
    for expected in [
        "maxLines",
        "matched",
        "matchedCrop",
        "pressScale",
        "scale",
        "rotate",
        "origin",
        "offset",
        "outline",
        "outlineWidth",
        "raise",
        "cols",
        "aspect",
        "onScroll",
        "dragAxis",
        "pressOffset",
        "bounce",
        "loop",
        "gradient",
        "angle",
        "radial",
        "cx",
        "cy",
        "onDrag",
        "onLink",
        "hit",
    ] {
        assert!(names.contains(&expected), "prop_names() missing {expected}");
    }
    let logged = render_probe(
        r#"{ text: "a", key: "probe", w: "50%", h: "40%", matched: "m1", matchedCrop: true, pressScale: 0.96, scale: 1.0, rotate: 15, origin: { x: 0.5, y: 0.5 }, offset: { x: 2, y: -2 }, outline: "indicator", outlineWidth: 2, raise: true, hit: true, clip: 8, cols: 2, aspect: 1.5, role: "progressbar", dragAxis: "x" }"#,
    );
    assert!(
        !logged
            .iter()
            .any(|(l, m)| *l == LogLevel::Error || m.contains("unknown prop")),
        "got {logged:?}"
    );
}

/// Renders `ui.probe({ tree: <expr> })` after `<setup>` and returns the `tree` prop as the node
/// read it, and what the script logged.
fn probe_tree(setup: &str, expr: &str) -> (Option<crate::Data>, Vec<(LogLevel, String)>) {
    let logged = Rc::new(RefCell::new(Vec::new()));
    let sink = logged.clone();
    let seen = Rc::new(RefCell::new(None));
    let seen_in = seen.clone();
    let node = HostNode::new("probe", move |args| {
        *seen_in.borrow_mut() = args.data("tree");
        Ok(rune::el())
    });
    let options = ScriptOptions::new()
        .node(node)
        .on_log(move |level, message| sink.borrow_mut().push((level, message.to_owned())));
    let mut sources = Sources::new();
    sources.insert(
        "init.js",
        format!(
            "const ui = require(\"@rune/ui\");\n{setup}\nmodule.exports = {{ render(view) {{ return ui.probe({{ tree: {expr} }}); }} }};\n"
        ),
    );
    let script = Script::with_options("probe_tree", sources, options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let _ = script.render_uncached::<()>("render", false);
    (seen.take(), logged.take())
}

/// How many nested containers deep `data` goes through field `a` (maps) or entry 0 (lists).
fn chain(data: &crate::Data) -> usize {
    match data {
        crate::Data::Map(m) => 1 + m.get("a").map_or(0, chain),
        crate::Data::List(items) => 1 + items.first().map_or(0, chain),
        _ => 0,
    }
}

#[test]
fn nested_object_props_read_up_to_the_depth_limit_without_overflowing_the_stack() {
    let nest = |depth: usize, open: &str, close: &str| {
        format!("{}1{}", open.repeat(depth), close.repeat(depth))
    };
    for (setup, expr, depth) in [
        (String::new(), nest(30, "{ a: ", " }"), 30),
        (String::new(), nest(63, "{ a: ", " }"), 63),
        (String::new(), nest(70, "{ a: ", " }"), 64),
        (String::new(), nest(70, "[", "]"), 64),
    ] {
        let (tree, logged) = probe_tree(&setup, &expr);
        assert!(
            !logged.iter().any(|(l, _)| *l == LogLevel::Error),
            "{setup} {expr}: {logged:?}"
        );
        let tree = tree.unwrap_or_else(|| panic!("no tree prop for {setup} {expr}"));
        assert_eq!(chain(&tree), depth, "depth read for {setup} {expr}");
    }
    let (tree, _) = probe_tree("", r#"{ a: { b: { c: "leaf" } }, n: 2 }"#);
    let tree = tree.expect("tree");
    assert_eq!(tree.get("a").get("b").get("c").as_str(), Some("leaf"));
    assert_eq!(tree.get("n").as_i64(), Some(2));
}

#[test]
fn cyclic_object_and_array_assignments_fail_cleanly_without_panicking() {
    for setup in ["const t = {}; t.a = t;", "const t = []; t[0] = t;"] {
        let src = format!(
            "const ui = require(\"@rune/ui\");\n{setup}\nmodule.exports = {{ render() {{ return ui.box({{}}); }} }};"
        );
        let script = Script::new("cyclic_reject", Sources::single(src.as_str()));
        let err = script.error().expect("cyclic assignment must error");
        assert!(
            err.message.contains("circular"),
            "expected circular TypeError for `{setup}`, got {err:?}"
        );
    }
}

#[test]
fn host_node_skips_null_or_undefined_optional_props_before_children() {
    let seen = Rc::new(RefCell::new(Vec::<usize>::new()));
    let seen_in = seen.clone();
    let node = HostNode::new("wrap", move |args| {
        seen_in.borrow_mut().push(args.children.len());
        Ok(rune::col().children(std::mem::take(&mut args.children)))
    });
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({}, [
            ui.wrap(null, [ui.text("a")]),
            ui.wrap(undefined, undefined, [ui.text("b"), ui.text("c")]),
            ui.wrap({ key: "k" }, null, [ui.text("d")]),
        ]);
    },
};
"#;
    let script = Script::with_options(
        "host_null_props",
        Sources::single(src),
        ScriptOptions::new().node(node),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let _ = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
    assert_eq!(*seen.borrow(), vec![1, 2, 1]);
}

#[test]
fn host_node_single_pass_handles_overrides_single_el_child_and_unknown_undefined() {
    let seen = Rc::new(RefCell::new(Vec::<(String, usize)>::new()));
    let seen_in = seen.clone();
    let node = HostNode::new("card", move |args| {
        let label = args.string("label").unwrap_or("none").to_owned();
        seen_in.borrow_mut().push((label, args.children.len()));
        Ok(rune::col().children(std::mem::take(&mut args.children)))
    })
    .props(|name| name == "label");

    let src = r#"
const ui = require("@rune/ui");
const baseStyle = { label: "base", w: "full", gap: 4 };
module.exports = {
    render() {
        return ui.col({}, [
            ui.card(baseStyle, { label: "override", pad: 8 }, ui.text("single")),
            ui.card({ label: "null-over" }, { label: null, w: 120 }, [ui.text("a"), ui.text("b")]),
        ]);
    },
    renderBad() {
        return ui.card({ label: "x", bogus: undefined });
    },
};
"#;
    let script = Script::with_options(
        "host_single_pass",
        Sources::single(src),
        ScriptOptions::new().node(node).strict_props(true),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _ = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
    assert_eq!(
        *seen.borrow(),
        vec![("override".to_owned(), 1), ("null-over".to_owned(), 2)]
    );

    let module = script.module().expect("module");
    let bad_fn = script
        .with_ctx(|ctx| module.get_fn(ctx, "renderBad"))
        .flatten()
        .expect("renderBad");
    let err = script
        .try_render_fn::<()>(false, &bad_fn, &[])
        .err()
        .expect("unknown undefined prop must still fail in strict_props");
    assert!(
        err.message.contains("unknown prop `bogus`"),
        "unexpected error: {}",
        err.message
    );
}

type CacheSlot = Rc<RefCell<Option<Rc<RefCell<super::super::Templates>>>>>;
type CachedRc = Option<Rc<[super::CachedEntry]>>;

fn host_counts(cache: &CacheSlot) -> (usize, u64, u64) {
    let slot = cache.borrow();
    let templates = slot.as_ref().expect("templates captured").borrow();
    (
        templates.host.entries.len(),
        templates.host.stats.0,
        templates.host.stats.1,
    )
}

#[test]
fn frozen_host_style_hits_cache_and_shares_entries_across_renders_and_nodes() {
    let cache: CacheSlot = Rc::new(RefCell::new(None));
    type SeenRow = (CachedRc, Option<String>, Option<f64>, bool);
    let seen: Rc<RefCell<Vec<SeenRow>>> = Rc::new(RefCell::new(Vec::new()));
    let make_node = |name: &str| {
        let (cache, seen) = (Rc::clone(&cache), Rc::clone(&seen));
        HostNode::new(name, move |args| {
            *cache.borrow_mut() = Some(Rc::clone(&args.env.templates));
            seen.borrow_mut().push((
                args.base.cached_rc(),
                args.string("label").map(str::to_owned),
                args.number("count"),
                args.flag("active"),
            ));
            Ok(rune::el())
        })
    };
    let src = r#"
const ui = require("@rune/ui");
const STYLE = Object.freeze({ label: "save", w: 120, h: 32, active: true, count: 7, empty: null });
const EMPTY = Object.freeze({});
module.exports = {
    render() { return ui.col({}, [ui.button(STYLE), ui.badge(STYLE), ui.button(EMPTY)]); },
};
"#;
    let script = Script::with_options(
        "host_frozen_hit",
        Sources::single(src),
        ScriptOptions::new().node(make_node("button")).node(make_node("badge")),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _el1 = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
    assert_eq!(host_counts(&cache), (2, 1, 2), "STYLE shared across button+badge, EMPTY cached");

    let _el2 = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
    assert_eq!(host_counts(&cache), (2, 4, 2), "all three calls hit on second render");

    let records = seen.borrow();
    assert_eq!(records.len(), 6);
    let r0 = records[0].0.as_ref().expect("r1 button STYLE");
    let r1 = records[1].0.as_ref().expect("r1 badge STYLE");
    let r2 = records[2].0.as_ref().expect("r1 button EMPTY");
    let r3 = records[3].0.as_ref().expect("r2 button STYLE");
    let r4 = records[4].0.as_ref().expect("r2 badge STYLE");
    let r5 = records[5].0.as_ref().expect("r2 button EMPTY");
    assert!(Rc::ptr_eq(r0, r1) && Rc::ptr_eq(r0, r3) && Rc::ptr_eq(r0, r4));
    assert!(Rc::ptr_eq(r2, r5));
    for idx in [0, 1, 3, 4] {
        assert_eq!((records[idx].1.as_deref(), records[idx].2, records[idx].3), (Some("save"), Some(7.0), true));
    }
    assert_eq!((records[2].1.as_deref(), records[2].2, records[2].3), (None, None, false));
}

#[test]
fn frozen_host_style_allows_dynamic_and_frozen_overrides_in_exact_order() {
    use rune::{Cx, Env, Runtime};

    type Rec = (CachedRc, CachedRc, Option<String>, Option<String>);
    let seen: Rc<RefCell<Vec<Rec>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_in = Rc::clone(&seen);
    let node = HostNode::new("card", move |args| {
        let label = args.string("label").map(str::to_owned);
        let key = args.key().map(|k| k.to_string());
        seen_in.borrow_mut().push((args.base.cached_rc(), args.over.cached_rc(), label, key));
        Ok(rune::el())
    })
    .props(|n| n == "label");

    let src = r#"
const ui = require("@rune/ui");
const BASE = Object.freeze({ label: "base", w: 40, h: 20, key: "base-key" });
const VARIANT = Object.freeze({ label: "variant", w: 100, key: "var-key" });
module.exports = {
    render() {
        return ui.col({ w: 200, h: 200 }, [
            ui.card(BASE, { label: "dyn", w: 120, key: "dyn-key" }),
            ui.card(BASE, { label: null, key: "null-key" }),
            ui.card(BASE, VARIANT),
            ui.card(BASE, BASE),
        ]);
    },
};
"#;
    let script = Script::with_options(
        "host_frozen_overrides",
        Sources::single(src),
        ScriptOptions::new().node(node).strict_props(true),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert!((rt.find("dyn-key").expect("dyn").0 - 60.0).abs() < 0.5);
    assert!((rt.find("null-key").expect("null").0 - 20.0).abs() < 0.5);
    assert!((rt.find("var-key").expect("var").0 - 50.0).abs() < 0.5);

    let _el2 = rt.state.render_uncached::<()>("render", false);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    let rec = seen.borrow();
    assert_eq!(rec.len(), 8);
    assert!(rec[0].0.is_some() && rec[0].1.is_none());
    assert_eq!((rec[0].2.as_deref(), rec[0].3.as_deref()), (Some("dyn"), Some("dyn-key")));
    assert_eq!((rec[1].2.as_deref(), rec[1].3.as_deref()), (Some("base"), Some("null-key")));
    assert_eq!(rec[2].2.as_deref(), Some("variant"));
    assert!(Rc::ptr_eq(rec[2].0.as_ref().expect("b1"), rec[6].0.as_ref().expect("b2")));
    assert!(Rc::ptr_eq(rec[2].1.as_ref().expect("v1"), rec[6].1.as_ref().expect("v2")));
    assert!(Rc::ptr_eq(rec[3].0.as_ref().expect("sb"), rec[3].1.as_ref().expect("so")));
    assert_eq!(rec[3].2.as_deref(), Some("base"));
}

#[test]
fn non_frozen_host_style_is_not_cached_and_late_freeze_enables_caching() {
    let cache: CacheSlot = Rc::new(RefCell::new(None));
    let seen: Rc<RefCell<Vec<(CachedRc, String, f64)>>> = Rc::new(RefCell::new(Vec::new()));
    let (cache_in, seen_in) = (Rc::clone(&cache), Rc::clone(&seen));
    let node = HostNode::new("probe", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        seen_in.borrow_mut().push((
            args.base.cached_rc(),
            args.string("label").unwrap_or("").to_owned(),
            args.number("w").unwrap_or(0.0),
        ));
        Ok(rune::el())
    });
    let src = r#"
const ui = require("@rune/ui");
const style = { label: "v1", w: 40 };
module.exports = {
    render() { return ui.probe(style); },
    mutate() { style.label = "v2"; style.w = 120; },
    freeze() { Object.freeze(style); },
};
"#;
    let script = Script::with_options(
        "host_non_frozen",
        Sources::single(src),
        ScriptOptions::new().node(node),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _el1 = script.render_uncached::<()>("render", false);
    script.query("mutate", []).expect("mutate");
    let _el2 = script.render_uncached::<()>("render", false);
    assert_eq!(host_counts(&cache), (0, 0, 0), "mutable never cached");

    script.query("freeze", []).expect("freeze");
    let _el3 = script.render_uncached::<()>("render", false);
    let _el4 = script.render_uncached::<()>("render", false);
    assert_eq!(host_counts(&cache), (1, 1, 1));

    let rec = seen.borrow();
    assert!(rec[0].0.is_none() && rec[1].0.is_none());
    assert_eq!((rec[0].1.as_str(), rec[0].2), ("v1", 40.0));
    assert_eq!((rec[1].1.as_str(), rec[1].2), ("v2", 120.0));
    assert!(Rc::ptr_eq(rec[2].0.as_ref().expect("r3"), rec[3].0.as_ref().expect("r4")));
    assert_eq!((rec[3].1.as_str(), rec[3].2), ("v2", 120.0));
}

#[test]
fn nested_non_frozen_bytes_symbols_and_complex_atoms_skip_cache_while_deep_frozen_hits() {
    use crate::Data;

    let cache: CacheSlot = Rc::new(RefCell::new(None));
    type SnapRow = (CachedRc, Option<Data>);
    let snaps: Rc<RefCell<Vec<SnapRow>>> = Rc::new(RefCell::new(Vec::new()));
    let (cache_in, snap_in) = (Rc::clone(&cache), Rc::clone(&snaps));
    let node = HostNode::new("probe", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        snap_in.borrow_mut().push((args.base.cached_rc(), args.data("payload")));
        Ok(rune::el())
    });
    let src = r#"
const ui = require("@rune/ui");
const mutObj = Object.freeze({ payload: { count: 1 } });
const mutArr = Object.freeze({ payload: ["a"] });
const mutDeep = Object.freeze({ payload: Object.freeze({ leaf: { x: 10 } }) });
const mutInArr = Object.freeze({ payload: Object.freeze([{ k: 1 }]) });
const withBytes = Object.freeze({ payload: new Uint8Array([1, 2]) });
const mutCorners = Object.freeze({ corners: [4, 4, 4, 4] });
const frozenCorners = Object.freeze({ corners: Object.freeze([8, 8, 0, 0]) });
const withSymbol = Object.freeze({ w: Symbol.iterator });
const deepFrozen = Object.freeze({
    payload: Object.freeze({
        role: "primary", count: 3, tags: Object.freeze(["a", "b"]), skip: undefined,
    }),
});
let symErr = "";
module.exports = {
    renderUncacheable() {
        try { ui.probe(withSymbol); } catch (e) { symErr = e.message || String(e); }
        return ui.col({}, [
            ui.probe(mutObj), ui.probe(mutArr), ui.probe(mutDeep), ui.probe(mutInArr),
            ui.probe(withBytes), ui.probe(mutCorners), ui.probe(frozenCorners),
        ]);
    },
    mutateAll() {
        mutObj.payload.count = 2;
        mutArr.payload.push("b");
        mutDeep.payload.leaf.x = 20;
        mutInArr.payload[0].k = 9;
        withBytes.payload[0] = 7;
        mutCorners.corners[0] = 12;
    },
    freezeInner() { Object.freeze(mutObj.payload); },
    renderMutObj() { return ui.probe(mutObj); },
    renderDeepFrozen() { return ui.probe(deepFrozen); },
    symErr() { return symErr; },
};
"#;
    let script = Script::with_options(
        "host_nested_freeze",
        Sources::single(src),
        ScriptOptions::new().node(node),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _el1 = script.render_uncached::<()>("renderUncacheable", false);
    assert_eq!(host_counts(&cache).0, 0, "uncacheable objects must not cache");
    let sym_err = script.query("symErr", []).expect("symErr");
    assert!(sym_err.as_str().is_some_and(|s| s.contains("got symbol")), "got {sym_err:?}");

    snaps.borrow_mut().clear();
    script.query("mutateAll", []).expect("mutateAll");
    let _el2 = script.render_uncached::<()>("renderUncacheable", false);
    assert_eq!(host_counts(&cache).0, 0);
    {
        let s = snaps.borrow();
        // s[0] is withSymbol (pushed before build_from errors), s[1..=5] are the payload probes.
        assert_eq!(s[1].1.as_ref().expect("mutObj").get("count").as_i64(), Some(2));
        assert_eq!(s[2].1.as_ref().expect("mutArr"), &Data::List(vec![Data::from("a"), Data::from("b")]));
        assert_eq!(s[3].1.as_ref().expect("mutDeep").get("leaf").get("x").as_i64(), Some(20));
        let Some(Data::List(items)) = &s[4].1 else { panic!("expected list, got {:?}", s[4].1) };
        assert_eq!(items[0].get("k").as_i64(), Some(9));
        assert_eq!(s[5].1.as_ref().expect("bytes").as_bytes(), Some(&[7u8, 2][..]));
    }

    // Late-freezing the nested object makes mutObj cacheable.
    snaps.borrow_mut().clear();
    script.query("freezeInner", []).expect("freezeInner");
    let _el3 = script.render_uncached::<()>("renderMutObj", false);
    let _el4 = script.render_uncached::<()>("renderMutObj", false);
    assert!(Rc::ptr_eq(
        snaps.borrow()[0].0.as_ref().expect("inner frozen cached"),
        snaps.borrow()[1].0.as_ref().expect("inner frozen hit"),
    ));

    // Deeply frozen nested object + array caches and preserves exact Data (omitting undefined).
    snaps.borrow_mut().clear();
    let _el5 = script.render_uncached::<()>("renderDeepFrozen", false);
    let _el6 = script.render_uncached::<()>("renderDeepFrozen", false);
    let s = snaps.borrow();
    assert!(Rc::ptr_eq(s[0].0.as_ref().expect("df1"), s[1].0.as_ref().expect("df2")));
    let meta = s[1].1.as_ref().expect("meta");
    assert_eq!((meta.get("role").as_str(), meta.get("count").as_i64()), (Some("primary"), Some(3)));
    assert_eq!(meta.get("tags"), &Data::List(vec![Data::from("a"), Data::from("b")]));
    let Data::Map(map) = meta else { panic!("expected map, got {meta:?}") };
    assert!(!map.contains_key("skip"));
}

#[test]
fn frozen_host_style_with_callbacks_is_excluded_from_cache_and_still_fires() {
    use rune::{Cx, Env, Runtime};

    let cache: CacheSlot = Rc::new(RefCell::new(None));
    let flags: Rc<RefCell<Vec<(bool, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let (cache_in, flags_in) = (Rc::clone(&cache), Rc::clone(&flags));
    let node = HostNode::new("btn", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        flags_in.borrow_mut().push((args.base.cached_rc().is_some(), args.over.cached_rc().is_some()));
        Ok(args.on_press(rune::el(), "onPress"))
    });
    let src = r#"
const ui = require("@rune/ui");
let events = [];
const FROZEN_CB = Object.freeze({ key: "cb-btn", w: 60, h: 30, onPress(ev) { events.push("cb:" + ev.key); } });
const FROZEN_CUSTOM_FN = Object.freeze({ onCustom() {} });
const FROZEN_NESTED_FN = Object.freeze({ meta: Object.freeze({ cb() {} }) });
const FROZEN_ARR_FN = Object.freeze({ list: Object.freeze([() => {}]) });
const STATIC = Object.freeze({ key: "hit-btn", w: 60, h: 30, label: "go" });
module.exports = {
    render() {
        return ui.col({ w: 200, h: 200 }, [
            ui.btn(FROZEN_CB),
            ui.btn(STATIC, { onPress(ev) { events.push("static:" + ev.key); } }),
            ui.btn(FROZEN_CUSTOM_FN),
            ui.btn(FROZEN_NESTED_FN),
            ui.btn(FROZEN_ARR_FN),
        ]);
    },
    events() { return events; },
};
"#;
    let script = Script::with_options(
        "host_frozen_callbacks",
        Sources::single(src),
        ScriptOptions::new().node(node),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(host_counts(&cache).0, 1, "only STATIC is cached");
    assert_eq!(*flags.borrow(), vec![(false, false), (true, false), (false, false), (false, false), (false, false)]);

    for key in ["cb-btn", "hit-btn"] {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
    }
    assert_eq!(
        rt.state.query("events", []).expect("events"),
        crate::Data::List(vec![crate::Data::from("cb:cb-btn"), crate::Data::from("static:hit-btn")])
    );
}

#[test]
fn palette_change_dark_toggle_clear_reload_and_cap_eviction() {
    use super::super::TEMPLATES_CAP;

    let c_light = rune::color::hex("#112233").expect("hex");
    let c_dark = rune::color::hex("#223344").expect("hex");
    let c_next = rune::color::hex("#aa00bb").expect("hex");
    let cache: CacheSlot = Rc::new(RefCell::new(None));
    type ColorSeenRow = (CachedRc, Option<rune::Color>, Option<f64>);
    let seen: Rc<RefCell<Vec<ColorSeenRow>>> = Rc::new(RefCell::new(Vec::new()));
    let (cache_in, seen_in) = (Rc::clone(&cache), Rc::clone(&seen));
    let node = HostNode::new("probe", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        seen_in.borrow_mut().push((args.base.cached_rc(), args.color("bg"), args.number("idx")));
        Ok(rune::el())
    });

    let batch = (TEMPLATES_CAP + 40) / 4;
    let total_overflow = batch * 4;
    assert!(total_overflow > TEMPLATES_CAP);
    let src = format!(
        r#"
const ui = require("@rune/ui");
const STY = Object.freeze({{ bg: "accent", idx: 1 }});
let seq = 0;
module.exports = {{
    render() {{ return ui.probe(STY); }},
    renderOverflowBatch() {{
        for (let i = 0; i < {batch}; i += 1) {{
            const id = seq; seq += 1;
            ui.probe(Object.freeze({{ label: "s" + id, idx: id }}));
        }}
        return ui.box({{}});
    }},
    renderAfterGc() {{
        for (let i = 0; i < 20; i += 1) {{
            ui.probe(Object.freeze({{ label: "after" + i, idx: 10000 + i }}));
        }}
        return ui.box({{}});
    }},
}};
"#
    );
    let script = Script::with_options(
        "host_cache_eviction",
        Sources::single(src.as_str()),
        ScriptOptions::new().node(node).palette(Rc::new(move |name, dark| {
            (name == "accent").then_some(if dark { c_dark } else { c_light })
        })),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    // Dark toggle resolves current color while keeping cached parsed entries.
    let _el1 = script.render_uncached::<()>("render", false);
    let _el2 = script.render_uncached::<()>("render", true);
    let templates = cache.borrow().clone().expect("templates");
    assert_eq!(host_counts(&cache), (1, 1, 1));
    let (rc1, rc2) = {
        let s = seen.borrow();
        assert_eq!((s[0].1, s[1].1), (Some(c_light), Some(c_dark)));
        (Rc::clone(s[0].0.as_ref().expect("rc1")), Rc::clone(s[1].0.as_ref().expect("rc2")))
    };
    assert!(Rc::ptr_eq(&rc1, &rc2));

    // set_palette bumps salt -> flushes cached HostTemplates on next render.
    script.set_palette(Rc::new(move |name, _| (name == "accent").then_some(c_next)));
    let _el3 = script.render_uncached::<()>("render", false);
    assert_eq!(host_counts(&cache), (1, 1, 2));
    let rc3 = Rc::clone(seen.borrow()[2].0.as_ref().expect("rc3"));
    assert_eq!(seen.borrow()[2].1, Some(c_next));
    assert!(!Rc::ptr_eq(&rc1, &rc3));

    // Explicit Templates::clear() flushes both built-in and host caches.
    templates.borrow_mut().clear();
    assert_eq!(host_counts(&cache).0, 0);
    let _el4 = script.render_uncached::<()>("render", false);
    assert_eq!(host_counts(&cache), (1, 1, 3));
    let rc4 = Rc::clone(seen.borrow()[3].0.as_ref().expect("rc4"));
    assert!(!Rc::ptr_eq(&rc3, &rc4));

    // Cap eviction + GC sweep: size stays <= TEMPLATES_CAP, zero stale cross-object aliasing.
    seen.borrow_mut().clear();
    for _ in 0..4 {
        let _b = script.render_uncached::<()>("renderOverflowBatch", false);
        assert!(host_counts(&cache).0 <= TEMPLATES_CAP);
    }
    assert_eq!(seen.borrow().len(), total_overflow);
    for (i, rec) in seen.borrow().iter().enumerate() {
        assert_eq!(rec.2, Some(i as f64));
    }
    seen.borrow_mut().clear();
    script.collect_garbage();
    let _el5 = script.render_uncached::<()>("renderAfterGc", false);
    assert!(host_counts(&cache).0 <= TEMPLATES_CAP);
    for (i, rec) in seen.borrow().iter().enumerate() {
        assert_eq!(rec.2, Some((10_000 + i) as f64));
    }

    // Hot reload creates a fresh VM with its own empty Templates.
    script.reload(Sources::single(src.as_str())).expect("reload");
    let _el6 = script.render_uncached::<()>("render", false);
    let reloaded = cache.borrow().clone().expect("reloaded");
    assert!(!Rc::ptr_eq(&templates, &reloaded));
    assert_eq!(host_counts(&cache), (1, 0, 1));
}

#[test]
fn frozen_host_style_preserves_errors_over_64_props_and_size_caps() {
    use super::{CachedEntry, HostTemplates, MAX_CACHED_DATA_VALUES, MAX_CACHED_ENTRIES};

    let cache: CacheSlot = Rc::new(RefCell::new(None));
    type WideSeenRow = (CachedRc, Option<f64>, Option<f64>);
    let wide_seen: Rc<RefCell<Vec<WideSeenRow>>> = Rc::new(RefCell::new(Vec::new()));
    let cache_a = Rc::clone(&cache);
    let allow_extra = HostNode::new("allowExtra", move |args| {
        *cache_a.borrow_mut() = Some(Rc::clone(&args.env.templates));
        let _label = args.string("label");
        Ok(rune::el())
    })
    .props(|n| n == "label" || n == "extra");
    let deny_extra = HostNode::new("denyExtra", |args| {
        let _label = args.string("label");
        Ok(rune::el())
    })
    .props(|n| n == "label");
    let wide_in = Rc::clone(&wide_seen);
    let wide_node = HostNode::new("wide", move |args| {
        wide_in.borrow_mut().push((args.base.cached_rc(), args.number("p0"), args.number("p68")));
        Ok(rune::el())
    })
    .props(|n| n != "p0" && n != "p68");
    let huge_node = HostNode::new("huge", |args| {
        let _data = args.data("payload");
        Ok(rune::el())
    });

    let src = format!(
        r#"
const ui = require("@rune/ui");
const SHARED = Object.freeze({{ label: "ok", extra: "yes" }});
const BAD_UNDEF = Object.freeze({{ label: "x", bogus: undefined }});
const BAD_STR_W = Object.freeze({{ label: "x", w: "bad" }});
const BAD_OBJ_W = Object.freeze({{ label: "x", w: Object.freeze({{ n: 1 }}) }});
const BAD_CORNERS = Object.freeze({{ label: "x", corners: 8 }});
const BAD_NAN_W = Object.freeze({{ label: "x", w: NaN }});
const WIDE = {{}};
for (let i = 0; i < 70; i += 1) {{ WIDE["p" + i] = i; }}
Object.freeze(WIDE);
const TOO_MANY_KEYS = {{}};
for (let i = 0; i < {too_many_keys}; i += 1) {{ TOO_MANY_KEYS["k" + i] = i; }}
Object.freeze(TOO_MANY_KEYS);
const BIG_ARR = [];
for (let i = 0; i < {too_many_vals}; i += 1) {{ BIG_ARR.push(i); }}
const TOO_MUCH_DATA = Object.freeze({{ payload: Object.freeze(BIG_ARR) }});
let deep = 1;
for (let i = 0; i < 70; i += 1) {{ deep = Object.freeze({{ a: deep }}); }}
const TOO_DEEP = Object.freeze({{ payload: deep }});
let errs = [];
function catchErr(fn) {{
    try {{ fn(); errs.push("OK"); }} catch (e) {{ errs.push(e.message || String(e)); }}
}}
module.exports = {{
    renderErrors() {{
        errs = [];
        ui.allowExtra(SHARED);
        for (const obj of [SHARED, BAD_UNDEF, BAD_STR_W, BAD_OBJ_W, BAD_CORNERS, BAD_NAN_W]) {{
            catchErr(() => ui.denyExtra(obj));
            catchErr(() => ui.denyExtra(obj));
        }}
        return ui.box({{}});
    }},
    errs() {{ return errs; }},
    renderWide() {{ return ui.wide(WIDE); }},
    renderCaps() {{
        ui.huge(TOO_MANY_KEYS); ui.huge(TOO_MUCH_DATA); ui.huge(TOO_DEEP);
        return ui.box({{}});
    }},
}};
"#,
        too_many_keys = MAX_CACHED_ENTRIES + 5,
        too_many_vals = MAX_CACHED_DATA_VALUES + 10,
    );
    let script = Script::with_options(
        "host_frozen_errors",
        Sources::single(src.as_str()),
        ScriptOptions::new()
            .node(allow_extra)
            .node(deny_extra)
            .node(wide_node)
            .node(huge_node)
            .strict_props(true),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _el1 = script.render_uncached::<()>("renderErrors", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
    let crate::Data::List(list) = script.query("errs", []).expect("errs") else {
        panic!("expected error list");
    };
    let expected = [
        "ui.denyExtra: unknown prop `extra`",
        "ui.denyExtra: unknown prop `bogus`",
        "percentage",
        "got object",
        "got number",
        "finite number",
    ];
    assert_eq!(list.len(), expected.len() * 2);
    for (idx, needle) in expected.iter().enumerate() {
        let first = list[idx * 2].as_str().expect("err1");
        let second = list[idx * 2 + 1].as_str().expect("err2");
        assert_eq!(first, second, "miss and hit must match for {needle}");
        assert!(first.contains(needle), "expected `{needle}` in `{first}`");
    }

    // > 64 entries in a frozen object: consumed p0 and p68 (idx >= 64) stay own across hits.
    let _el2 = script.render_uncached::<()>("renderWide", false);
    let _el3 = script.render_uncached::<()>("renderWide", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
    let w = wide_seen.borrow();
    assert!(Rc::ptr_eq(w[0].0.as_ref().expect("w1"), w[1].0.as_ref().expect("w2")));
    assert_eq!((w[0].1, w[0].2, w[1].1, w[1].2), (Some(0.0), Some(68.0), Some(0.0), Some(68.0)));

    assert_eq!(host_counts(&cache), (7, 8, 7), "6 error objs + WIDE cached; 7 + 1 hits");
    cache.borrow().as_ref().expect("t").borrow_mut().clear();
    let _el4 = script.render_uncached::<()>("renderCaps", false);
    assert_eq!(host_counts(&cache).0, 0, "oversized/deep entries skip cache");

    // Budget fallback: HostTemplates::get misses when remaining_budget < budget_used.
    let mut host = HostTemplates::default();
    let guard = crate::handle::PinGuard::new(None, 1, std::rc::Weak::new());
    let empty: Rc<[CachedEntry]> = Rc::new([]);
    host.put(7, 1, Rc::clone(&empty), 10, guard);
    assert!(host.get(7, 1, 9).is_none());
    assert!(host.get(7, 1, 10).is_some());
}

#[test]
fn host_node_pointer_link_and_scroll_handlers_attach_and_respect_scroll_axes() {
    use rune::{Cx, Env, Link, PointerButton, Runtime, ScrollSpec};

    let surface = HostNode::new("surface", |args| {
        let mut el = if args.flag("row") { rune::row() } else { rune::col() };
        if args.flag("nativeScroll") {
            el.set_scroll(ScrollSpec { stick_bottom: false });
        }
        el = el.children(std::mem::take(&mut args.children));
        el = args.on_middle_press(el, "onMiddlePress");
        el = args.on_drag(el, "onDrag");
        el = args.on_scroll(el, "onScroll");
        let used = args.used.get();
        let base_len = args.base.len();
        for axis in ["scrollY", "scrollX"] {
            assert!(
                !args.base.any_used(0, axis, used) && !args.over.any_used(base_len, axis, used),
                "on_scroll must not consume {axis}"
            );
        }
        Ok(el)
    })
    .props(|_| false);

    let link_node = HostNode::new("linkText", |args| {
        let label = args.string("text").unwrap_or("");
        let mut el = rune::text(label).font(args.env.text);
        if let Some(href) = args.string("href") {
            el = el.link(Link::new(0..label.len(), href).href(href));
        }
        Ok(args.on_link(el, "onLink"))
    })
    .props(|_| false);

    let src = r#"
const ui = require("@rune/ui");
const events = [];
const logScrollY = (e) => events.push(`scroll:${e.key}:${Math.round(e.y)}`);
const tall = () => [ui.box({ w: 80, h: 200 })];
const FROZEN_NUM = Object.freeze({ key: 7, w: 60, h: 20 });
module.exports = {
    render() {
        return ui.col({ w: 200, h: 400 }, [
            ui.surface({
                key: "ptr", w: 120, h: 30,
                onMiddlePress: (e) => events.push(`mid:${e.kind}:${e.key}`),
                onDrag: (e) => events.push(`drag:${e.phase}:${e.key}`),
            }),
            ui.linkText({
                key: "lnk", w: 120, h: 24, text: "Open", href: "https://example.com",
                onLink: (e) => events.push(`link:${e.kind}:${e.key}:${e.href}`),
            }),
            ui.surface({ key: "sy", w: 80, h: 40, scrollY: true, onScroll: logScrollY }, tall()),
            ui.surface({
                key: "sx", w: 80, h: 40, row: true, scrollX: true,
                onScroll: (e) => events.push(`scroll:${e.key}:${Math.round(e.x)}`),
            }, [ui.box({ w: 200, h: 40 })]),
            ui.surface({ key: "oy", w: 80, h: 40 }, { scrollY: true, onScroll: logScrollY }, tall()),
            ui.surface({ key: "by-off", w: 80, h: 40, scrollY: true }, { scrollY: false, onScroll: logScrollY }, tall()),
            ui.surface({ key: "no-scroll", w: 80, h: 40, nativeScroll: true, onScroll: logScrollY }, tall()),
            ui.surface({ key: "scroll-off", w: 80, h: 40, nativeScroll: true, scrollY: false, onScroll: logScrollY }, tall()),
            ui.surface(FROZEN_NUM, { onMiddlePress: (e) => events.push(`mid:${e.key}`) }),
            ui.surface({ key: "old", w: 60, h: 20 }, { key: 42, onDrag: (e) => e.phase === "down" && events.push(`drag:${e.key}`) }),
            ui.surface({ key: "bare", w: 60, h: 20 }),
            ui.linkText({ key: "bare-lnk", w: 60, h: 20, text: "Plain" }),
        ]);
    },
    events: () => events,
};
"#;
    let script = Script::with_options(
        "host_handlers",
        Sources::single(src),
        ScriptOptions::new().node(surface).node(link_node).strict_props(true),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert!(rt.find("bare").is_some() && rt.find("bare-lnk").is_some());

    for key in ["ptr", "bare", "7", "42"] {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.button_down(x, y, PointerButton::Middle);
        rt.button_up(x, y, PointerButton::Middle);
        rt.frame(0.016);
        rt.pointer_down(x, y);
        rt.pointer_move(x + 10.0, y);
        rt.pointer_up(x + 10.0, y);
        rt.frame(0.016);
    }

    let rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("lnk")).expect("lnk").rect;
    let (lx, ly) = (rect[0] + 8.0, rect[1] + rect[3] * 0.5);
    rt.pointer_move(lx, ly);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(0.016);

    rt.update(|_, tx| {
        tx.scroll_to_y("sy", 40.0);
        tx.scroll_to_x("sx", 30.0);
        tx.scroll_to_y("oy", 25.0);
        tx.scroll_to_y("by-off", 15.0);
        tx.scroll_to_y("no-scroll", 40.0);
        tx.scroll_to_y("scroll-off", 40.0);
    });
    rt.frame(0.016);
    rt.frame(0.016);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    let crate::Data::List(items) = rt.state.query("events", []).expect("events") else {
        panic!("expected event list");
    };
    let events: Vec<&str> = items.iter().filter_map(crate::Data::as_str).collect();
    for want in [
        "mid:middle-press:ptr", "mid:7", "drag:down:ptr", "drag:move:ptr", "drag:up:ptr",
        "drag:42", "link:link:lnk:https://example.com",
        "scroll:sy:40", "scroll:sx:30", "scroll:oy:25", "scroll:by-off:15",
    ] {
        assert!(events.contains(&want), "missing `{want}` in {events:?}");
    }
    assert!(
        !events.iter().any(|e| e.starts_with("scroll:no-scroll:") || e.starts_with("scroll:scroll-off:")),
        "onScroll fired without enabled scroll axis: {events:?}"
    );
}
