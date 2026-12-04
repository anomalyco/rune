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
    ] {
        assert!(names.contains(&expected), "prop_names() missing {expected}");
    }
    let logged = render_probe(
        r#"{ text: "a", key: "probe", w: "50%", h: "40%", matched: "m1", matchedCrop: true, pressScale: 0.96, scale: 1.0, rotate: 15, origin: { x: 0.5, y: 0.5 }, offset: { x: 2, y: -2 }, outline: "indicator", outlineWidth: 2, raise: true, clip: 8, cols: 2, aspect: 1.5, role: "progressbar", dragAxis: "x" }"#,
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
