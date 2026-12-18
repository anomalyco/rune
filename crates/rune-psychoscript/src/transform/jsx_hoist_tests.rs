//! Tests for static JSX prop hoisting, template deduplication, ordering guards, and `__rune_jsx_s`.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime};

use crate::{Data, HostNode, Script, ScriptOptions, Sources};

#[test]
fn hoists_static_jsx_props_deduplicates_and_preserves_lines_and_directives() {
    let src = "\nexport default function Demo({ id }: { id: string }) {\n  return (\n    <col w={200} h={100}>\n      <box key={`s${id}`} w={6} h={10} fill=\"accent\" />\n      <box fill=\"accent\" h={10.0} w={0x6} />\n      <text mono disabled={false} rotate={-45} enter={null} label=\"A &amp; B\" data-id=\"x\" />\n    </col>\n  );\n}\n";
    let transformed = super::super::transform("init.tsx", src).expect("transform");
    assert_eq!(
        transformed.lines().count(),
        src.lines().count(),
        "transformed line count must stay 1:1:\n{transformed}"
    );
    assert_eq!(
        transformed
            .matches("Object.freeze({ fill: \"accent\", h: 10, w: 6 })")
            .count(),
        1,
        "identical static literal sets (even reordered) must share one frozen template:\n{transformed}"
    );
    assert!(
        transformed.contains("__rune_jsx_s(\"box\", __rune_t0, { key: `s${id}` })")
            || transformed.contains("__rune_jsx_s(\"box\", __rune_t1, { key: `s${id}` })"),
        "mixed static/dynamic intrinsic element must use __rune_jsx_s:\n{transformed}"
    );
    assert!(
        transformed.contains("rotate: -45")
            && transformed.contains("mono: true")
            && transformed.contains("disabled: false")
            && transformed.contains("enter: null")
            && transformed.contains("label: \"A & B\"")
            && transformed.contains("\"data-id\": \"x\""),
        "literal variants must hoist with decoded entities and quoted keys:\n{transformed}"
    );

    // Multiline dynamic attribute error still points to its exact original line.
    let err_src = "export default {\n  render() {\n    return (\n      <box\n        w={6}\n        h={10}\n        key={(() => {\n          throw new Error(\"attr-boom\");\n        })()}\n        fill=\"card\"\n      />\n    );\n  },\n};\n";
    let err_transformed = super::super::transform("init.tsx", err_src).expect("transform");
    assert_eq!(err_transformed.lines().count(), err_src.lines().count());
    let err_script = Script::new("hoist_line", Sources::new().with("init.tsx", err_src));
    let _ = err_script.render_uncached::<()>("render", true);
    let msg = err_script
        .log()
        .last()
        .map(|l| l.message.clone())
        .unwrap_or_default();
    assert!(
        msg.contains("init.tsx:8:"),
        "expected error on init.tsx:8, got:\n{msg}"
    );

    // Leading "use strict" in CJS .jsx (with and without `;`) stays an active directive prologue.
    for strict_src in [
        "\"use strict\";\nmodule.exports = { check() { undeclared = 1; }, render() { return <box w={6} />; } };\n",
        "\"use strict\"\nmodule.exports = { check() { undeclared = 1; }, render() { return <box w={6} />; } };\n",
    ] {
        let s = Script::new("hoist_strict", Sources::new().with("init.jsx", strict_src));
        assert!(s.error().is_none(), "start: {:?}", s.error());
        assert!(
            s.query("check", []).is_err(),
            "\"use strict\" directive must remain active after hoisting"
        );
    }

    // Identifier collision avoidance + user components remain unfrozen and mutable + top-level return.
    let collide_src = r#"
const __rune_t = 10;
const __rune_t0 = 20;
function Card(props: { w: number }) {
  props.w = 99;
  return <text key="card-w">{props.w}</text>;
}
export default {
  render() {
    return (
      <col w={200} h={80}>
        <Card w={6} />
        <box w={__rune_t + __rune_t0} h={10} key="sum-box" />
      </col>
    );
  },
  early() {
    return hoisted();
  },
};
function hoisted() {
  return <box w={12} h={12} key="early-box" />;
}
"#;
    let collide_t = super::super::transform("init.tsx", collide_src).expect("transform");
    assert!(
        !collide_t.contains("Card, __rune_t"),
        "user components must not receive hoisted frozen props:\n{collide_t}"
    );
    let collide_script = Script::new(
        "hoist_collide",
        Sources::new().with("init.tsx", collide_src),
    );
    assert!(
        collide_script.error().is_none(),
        "start: {:?}",
        collide_script.error()
    );
    let mut rt = Runtime::new(
        collide_script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    let card_text = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("card-w"))
        .and_then(|e| e.text);
    assert_eq!(card_text.as_deref(), Some("99"));
    let _ = rt.state.render_uncached::<()>("early", true);
    assert!(
        rt.state.log().is_empty(),
        "early logs: {:?}",
        rt.state.log()
    );

    // Spread, __proto__, and virtualList stay single-object (never split into __rune_jsx_s).
    let skip_src = "export default (extra: any, fn: any) => [<box {...extra} w={6} />, <box __proto__={null} w={6} />, <virtualList count={10} estimatedRowHeight={20} renderRow={fn} />];\n";
    let skip_t = super::super::transform("init.tsx", skip_src).expect("transform");
    assert!(
        !skip_t.contains("Object.freeze(") && !skip_t.contains("__rune_jsx_s("),
        "spread, __proto__, and virtualList must not hoist:\n{skip_t}"
    );
}

#[test]
fn hoisting_preserves_alias_and_duplicate_ordering_and_ui_overrides() {
    // Shorthand alias order: overlapping static props keep source order; static after dynamic
    // in the same alias group stays dynamic; duplicate keys stay dynamic.
    let alias_src = r#"
export const a = (d: any) => [
  <box px={12} pl={4} />,
  <box pl={4} px={12} />,
  <box px={d} pl={4} />,
  <box px={4} pl={d} />,
  <box m={d} mx={4} />,
  <text wrap={d} noWrap />,
  <box w={10} w={d} />,
  <box w={d} w={10} />,
];
"#;
    let alias_t = super::super::transform("init.tsx", alias_src).expect("transform");
    assert!(
        alias_t.contains("Object.freeze({ px: 12, pl: 4 })")
            && alias_t.contains("Object.freeze({ pl: 4, px: 12 })"),
        "overlapping static aliases must preserve source order:\n{alias_t}"
    );
    assert!(
        alias_t.contains("__rune_jsx(\"box\", { px: d, pl: 4 })")
            && alias_t.contains("__rune_jsx(\"box\", { m: d, mx: 4 })")
            && alias_t.contains("__rune_jsx(\"text\", { wrap: d, noWrap: true })")
            && alias_t.contains("__rune_jsx(\"box\", { w: 10, w: d })")
            && alias_t.contains("__rune_jsx(\"box\", { w: d, w: 10 })"),
        "static props conflicting with earlier dynamic aliases or duplicate keys must stay dynamic:\n{alias_t}"
    );
    assert!(
        alias_t.contains("__rune_jsx_s(\"box\",") && alias_t.contains("{ pl: d }"),
        "static alias before dynamic alias may still hoist:\n{alias_t}"
    );

    // Runtime: mixed props on built-ins + host node + tamper resistance + invalid text child.
    let seen = Rc::new(RefCell::new(Vec::<(
        Option<String>,
        Option<f64>,
        Option<f64>,
    )>::new()));
    let seen_in = Rc::clone(&seen);
    let probe = HostNode::new("probe", move |a| {
        seen_in
            .borrow_mut()
            .push((a.content().map(str::to_owned), a.number("w"), a.number("h")));
        Ok(rune::el())
    });
    let shadow_box = HostNode::new("box", |a| {
        Ok(rune::text(format!(
            "shadow:{}",
            a.number("w").unwrap_or(0.0)
        )))
    });
    let mixed_src = r#"
const ui = require("@rune/ui");
ui.row = () => { throw new Error("hijacked"); };
export default {
  render() {
    const k = "k-row";
    return (
      <col w={240} h={120}>
        <row key={k} w={100} h={20}>
          {true}
          {false}
          {null}
          <text key={`t-${k}`} size={12}>Hi {7}</text>
          <spacer grow={1} key={`sp-${k}`} />
          <rich key={`r-${k}`} size={11}>A { { text: "B", bold: true } }</rich>
        </row>
        <probe key={`p-${k}`} w={15} h={25}>lbl {2}</probe>
        <box key={`b-${k}`} w={33} />
      </col>
    );
  },
  badText() {
    const k = "bad";
    return <text key={k} size={12}><row /></text>;
  },
};
"#;
    let mixed = Script::with_options(
        "hoist_mixed",
        Sources::new().with("init.tsx", mixed_src),
        ScriptOptions::new().node(probe).node(shadow_box),
    );
    assert!(mixed.error().is_none(), "start: {:?}", mixed.error());
    let mut rt = Runtime::new(
        mixed,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(
        seen.borrow().as_slice(),
        &[(Some("lbl 2".to_owned()), Some(15.0), Some(25.0))]
    );
    let text_of = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of("t-k-row").as_deref(), Some("Hi 7"));
    assert_eq!(text_of("r-k-row").as_deref(), Some("A B"));
    assert_eq!(text_of("b-k-row").as_deref(), Some("shadow:33"));

    let _ = rt.state.render_uncached::<()>("badText", true);
    let bad_msg = rt
        .state
        .log()
        .last()
        .map(|l| l.message.clone())
        .unwrap_or_default();
    assert!(
        bad_msg.contains("use <rich> for inline styled elements"),
        "expected <rich> hint for mixed-prop <text>, got: {bad_msg}"
    );

    // Host setup single-props-arg override receives merged props when __rune_jsx_s falls back.
    let override_opts = ScriptOptions::new().setup(|host| {
        let ui = host.get_module("@rune/ui").expect("@rune/ui");
        let text_fn = host.ctx().obj_get_str(ui, "text").expect("ui.text");
        let text_root = host.ctx().pin_fn(text_fn).expect("pin ui.text");
        let custom = host.ctx().new_local_fn("custom", move |ctx, args| {
            let p = args.get(0);
            let k = ctx
                .obj_get_str(p, "key")
                .and_then(|v| ctx.as_str(v))
                .unwrap_or_default();
            let w = ctx
                .obj_get_str(p, "w")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let label = ctx.new_str(&format!("{k}:{w}"));
            let tf = ctx.get_fn(text_root);
            ctx.call_fn_val(tf, crate::Val::UNDEFINED, &[label, p])
        });
        host.ctx().obj_set_str(ui, "custom", custom);
        Ok(())
    });
    let ov = Script::with_options(
        "hoist_override",
        Sources::new().with(
            "init.tsx",
            "export default { render() { const k = \"ov\"; return <col w={200} h={40}><custom key={k} w={42} /></col>; } };",
        ),
        override_opts,
    );
    assert!(ov.error().is_none(), "ov start: {:?}", ov.error());
    let mut ov_rt = Runtime::new(
        ov,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    ov_rt.frame(0.0);
    assert!(
        ov_rt.state.log().is_empty(),
        "ov logs: {:?}",
        ov_rt.state.log()
    );
    let ov_text = ov_rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("ov"))
        .and_then(|e| e.text);
    assert_eq!(ov_text.as_deref(), Some("ov:42"));

    // Headless VM omits __rune_jsx_s.
    let headless = Script::with_options(
        "hoist_headless",
        Sources::single(
            "module.exports = { ok() { return typeof __rune_jsx_s === \"undefined\"; } };",
        ),
        ScriptOptions::new().with_ui(false),
    );
    assert_eq!(headless.query("ok", []).expect("ok"), Data::Bool(true));
}
