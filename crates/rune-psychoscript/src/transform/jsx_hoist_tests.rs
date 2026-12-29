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
    assert!(
        !transformed.contains("Object.freeze("),
        "hoisted templates must use the private native freeze helper, not Object.freeze:\n{transformed}"
    );
    assert_eq!(
        transformed
            .matches("__rune_freeze({ fill: \"accent\", h: 10, w: 6 })")
            .count(),
        1,
        "identical static literal sets (even reordered) must share one frozen template:\n{transformed}"
    );
    assert!(
        transformed.contains("__rune_jsx_s(\"box\", __rune_t0, null)")
            || transformed.contains("__rune_jsx_s(\"box\", __rune_t1, null)"),
        "all-static intrinsic element must route through __rune_jsx_s(..., null):\n{transformed}"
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
        !skip_t.contains("__rune_freeze(") && !skip_t.contains("__rune_jsx_s("),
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
        alias_t.contains("__rune_freeze({ px: 12, pl: 4 })")
            && alias_t.contains("__rune_freeze({ pl: 4, px: 12 })"),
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
#[test]
fn hoisted_templates_use_native_freeze_and_resist_tampering_shadowing_and_mutation() {
    type Record = (bool, Option<u64>, Option<f64>, bool, String);

    // Collision avoidance on the private freeze parameter (including hoisted function declarations).
    let (fn_t, fn_param) = super::super::transform_module(
        "view.jsx",
        "function __rune_freeze(x) { return x; }\nmodule.exports = () => <box w={1} />;\n",
    )
    .expect("transform_module");
    assert_eq!(fn_param.as_deref(), Some("__rune_freeze0_"));
    assert!(
        fn_t.contains("__rune_freeze0_({ w: 1 })"),
        "expected collision-free freeze helper:\\n{fn_t}"
    );

    // Prior module replaces Object.freeze with a no-op; host poisons global __rune_freeze;
    // JSX module shadows both Object and __rune_freeze locally.
    let tamper_opts = ScriptOptions::new().setup(|host| {
        let noop = host
            .ctx()
            .new_local_fn("noopFreeze", |_, args| Ok(args.get(0)));
        host.global("__rune_freeze", noop);
        Ok(())
    });
    let sources = Sources::new()
        .with(
            "init.js",
            r#"
Object.freeze = (o) => o;
const view = require("./view");
module.exports = {
  render() {
    return view.render();
  },
  tryMutate(o) {
    "use strict";
    try {
      o.w = 999;
      return "mutated";
    } catch (e) {
      return e.name;
    }
  },
};
"#,
        )
        .with(
            "view.tsx",
            r#"
const Object = null;
const __rune_freeze = null;
export function render() {
  return (
    <col w={200} h={40}>
      <box key="b" w={42} h={10} />
    </col>
  );
}
"#,
        );
    let script = Script::with_options("hoist_tamper", sources, tamper_opts);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let records: Rc<RefCell<Vec<Record>>> = Rc::default();
    let records_in = Rc::clone(&records);
    let module = script.module().expect("module");
    script
        .with_ctx(|ctx| {
            let orig_val = ctx
                .get_global("__rune_jsx_s")
                .expect("__rune_jsx_s installed");
            let orig_fn = ctx.pin_fn(orig_val).expect("pin __rune_jsx_s");
            let try_mutate_val = module.get_fn(ctx, "tryMutate").expect("tryMutate export");
            let spy = ctx.new_local_fn("spy_jsx_s", move |ctx, args| {
                let tag = args.get(0);
                let style = args.get(1);
                if ctx.with_str(tag, |s| s == "box").unwrap_or(false) {
                    let frozen = ctx.obj_is_frozen(style);
                    let id = ctx.obj_id(style);
                    let w = ctx.obj_get_str(style, "w").and_then(|v| v.as_f64());
                    let leaked = ctx.obj_get_str(style, "leaked").is_some();
                    let err_val =
                        ctx.call_fn_val(try_mutate_val.val(ctx), crate::Val::UNDEFINED, &[style])?;
                    let strict_err = ctx.as_str(err_val).unwrap_or_default();
                    ctx.obj_set_str(style, "w", crate::Val::num(999.0));
                    ctx.obj_set_str(style, "leaked", crate::Val::bool(true));
                    records_in
                        .borrow_mut()
                        .push((frozen, id, w, leaked, strict_err));
                }
                let of = ctx.get_fn(orig_fn);
                let mut fwd = Vec::with_capacity(args.len());
                for i in 0..args.len() {
                    fwd.push(args.get(i));
                }
                ctx.call_fn_val(of, crate::Val::UNDEFINED, &fwd)
            });
            ctx.set_global("__rune_jsx_s", spy);
        })
        .expect("with_ctx");

    let _ = script.render_uncached::<()>("render", false);
    let _ = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());

    let seen = records.borrow();
    assert_eq!(seen.len(), 2, "expected two renders: {seen:?}");
    assert_eq!(seen[0].1, seen[1].1, "both renders must share one template");
    assert!(seen[0].1.is_some());
    for (frozen, _, w, leaked, strict_err) in seen.iter() {
        assert!(*frozen, "hoisted template must remain frozen");
        assert_eq!(*w, Some(42.0), "mutation must not leak across renders");
        assert!(!*leaked, "added property must not leak across renders");
        assert_eq!(strict_err, "TypeError");
    }

    // Throwing Object.freeze + hoisted `function __rune_freeze` + local `const Object = null`.
    let throw_sources = Sources::new()
        .with(
            "init.js",
            r#"
Object.freeze = () => { throw new Error("tampered Object.freeze"); };
module.exports = require("./view");
"#,
        )
        .with(
            "view.jsx",
            r#"
function __rune_freeze(x) { return x; }
const Object = null;
module.exports = {
  render() {
    return <box w={16} h={16} />;
  },
};
"#,
        );
    let throw_script = Script::new("hoist_throw_freeze", throw_sources);
    assert!(
        throw_script.error().is_none(),
        "throw_script start: {:?}",
        throw_script.error()
    );
    let throw_frozen: Rc<RefCell<Vec<bool>>> = Rc::default();
    let throw_frozen_in = Rc::clone(&throw_frozen);
    throw_script
        .with_ctx(|ctx| {
            let orig_val = ctx.get_global("__rune_jsx_s").expect("__rune_jsx_s");
            let orig_fn = ctx.pin_fn(orig_val).expect("pin __rune_jsx_s");
            let spy = ctx.new_local_fn("spy_throw", move |ctx, args| {
                throw_frozen_in
                    .borrow_mut()
                    .push(ctx.obj_is_frozen(args.get(1)));
                let of = ctx.get_fn(orig_fn);
                let mut fwd = Vec::with_capacity(args.len());
                for i in 0..args.len() {
                    fwd.push(args.get(i));
                }
                ctx.call_fn_val(of, crate::Val::UNDEFINED, &fwd)
            });
            ctx.set_global("__rune_jsx_s", spy);
        })
        .expect("with_ctx");
    let _ = throw_script.render_uncached::<()>("render", false);
    assert!(
        throw_script.log().is_empty(),
        "throw_script logs: {:?}",
        throw_script.log()
    );
    assert_eq!(*throw_frozen.borrow(), vec![true]);

    // No global __rune_freeze is leaked, and headless VMs can load uncalled JSX helpers.
    let headless = Script::with_options(
        "hoist_headless_jsx",
        Sources::new()
            .with(
                "init.js",
                r#"
const helper = require("./helper");
module.exports = {
  ok() {
    return typeof __rune_freeze === "undefined" && typeof helper.unused === "function";
  },
};
"#,
            )
            .with(
                "helper.tsx",
                "export function unused() { return <box w={10} h={10} />; }\n",
            ),
        ScriptOptions::new().with_ui(false),
    );
    assert!(
        headless.error().is_none(),
        "headless start: {:?}",
        headless.error()
    );
    assert_eq!(headless.query("ok", []).expect("ok"), Data::Bool(true));
}

#[test]
fn static_custom_ui_override_receives_fresh_mutable_props_each_render() {
    type Call = (
        &'static str,
        Option<u64>,
        bool,
        Option<f64>,
        bool,
        Option<f64>,
    );
    let calls: Rc<RefCell<Vec<Call>>> = Rc::default();
    let calls_setup = Rc::clone(&calls);

    let opts = ScriptOptions::new().setup(move |host| {
        let ui = host.get_module("@rune/ui").expect("@rune/ui");
        let text_fn = host.ctx().obj_get_str(ui, "text").expect("ui.text");
        let text_root = host.ctx().pin_fn(text_fn).expect("pin ui.text");

        let make_override =
            |name: &'static str, ctx: &mut crate::HostCtx<'_>, log: Rc<RefCell<Vec<Call>>>| {
                ctx.new_local_fn(name, move |ctx, args| {
                    let p = args.get(0);
                    let id = ctx.obj_id(p);
                    let frozen = ctx.obj_is_frozen(p);
                    let before_w = ctx.obj_get_str(p, "w").and_then(|v| v.as_f64());
                    let had_flag = ctx.obj_get_str(p, "mutated").is_some();
                    ctx.obj_set_str(p, "w", crate::Val::num(999.0));
                    ctx.obj_set_str(p, "mutated", crate::Val::bool(true));
                    let after_w = ctx.obj_get_str(p, "w").and_then(|v| v.as_f64());
                    log.borrow_mut()
                        .push((name, id, frozen, before_w, had_flag, after_w));
                    let label = ctx.new_str(name);
                    let tf = ctx.get_fn(text_root);
                    ctx.call_fn_val(tf, crate::Val::UNDEFINED, &[label])
                })
            };

        let custom_box = make_override("box", host.ctx(), Rc::clone(&calls_setup));
        let custom_tag = make_override("custom", host.ctx(), Rc::clone(&calls_setup));
        host.ctx().obj_set_str(ui, "box", custom_box);
        host.ctx().obj_set_str(ui, "custom", custom_tag);
        Ok(())
    });

    let script = Script::with_options(
        "hoist_static_override",
        Sources::new().with(
            "init.tsx",
            r#"
export default {
  render() {
    return (
      <col w={200} h={40}>
        <box w={42} />
        <custom w={7} />
      </col>
    );
  },
};
"#,
        ),
        opts,
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let _ = script.render_uncached::<()>("render", false);
    let _ = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());

    let seen = calls.borrow();
    let box_calls: Vec<&Call> = seen.iter().filter(|c| c.0 == "box").collect();
    let custom_calls: Vec<&Call> = seen.iter().filter(|c| c.0 == "custom").collect();
    assert_eq!(box_calls.len(), 2);
    assert_eq!(custom_calls.len(), 2);
    for (pair, want_w) in [(&box_calls, 42.0), (&custom_calls, 7.0)] {
        assert!(pair[0].1.is_some());
        assert_ne!(
            pair[0].1, pair[1].1,
            "each render must pass a fresh props object"
        );
        for c in pair {
            assert!(!c.2, "overridden intrinsic props must be mutable");
            assert_eq!(c.3, Some(want_w));
            assert!(!c.4, "prior render mutation must not leak");
            assert_eq!(c.5, Some(999.0), "write to props object must succeed");
        }
    }
}

#[test]
fn jsx_numeric_text_children_match_js_string_verbatim() {
    let host_label: Rc<RefCell<Option<String>>> = Rc::default();
    let host_label_in = Rc::clone(&host_label);
    let lbl = HostNode::new("lbl", move |a| {
        *host_label_in.borrow_mut() = a.content().map(str::to_owned);
        Ok(rune::el())
    });

    let src = r#"
const vals = [1e21, 1e-7, -0, 0.1 + 0.2, NaN, Infinity, -Infinity, 1e20, 1e-6, 0, 42];
const expectedStr = vals.map(String).join("|");
Number.prototype.toString = () => "tampered";
String.prototype.toString = () => "tampered";
if (typeof globalThis !== "undefined") {
  try { globalThis.String = () => "tampered"; } catch {}
}
export default {
  expected() {
    return expectedStr;
  },
  render() {
    const k = "mix";
    return (
      <col w={400} h={80}>
        <text key="stat" size={12}>
          {1e21}|{1e-7}|{-0}|{0.1 + 0.2}|{NaN}|{Infinity}|{-Infinity}|{1e20}|{1e-6}|{0}|{42}
        </text>
        <text key={k} size={12}>
          {1e21}|{1e-7}|{-0}|{0.1 + 0.2}|{NaN}|{Infinity}|{-Infinity}|{1e20}|{1e-6}|{0}|{42}
        </text>
        <lbl key="host" w={10}>
          {1e21}|{1e-7}|{-0}|{0.1 + 0.2}|{NaN}|{Infinity}|{-Infinity}|{1e20}|{1e-6}|{0}|{42}
        </lbl>
      </col>
    );
  },
};
"#;
    let script = Script::with_options(
        "hoist_num_text",
        Sources::new().with("init.tsx", src),
        ScriptOptions::new().node(lbl),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let want = "1e+21|1e-7|0|0.30000000000000004|NaN|Infinity|-Infinity|100000000000000000000|0.000001|0|42";
    assert_eq!(
        script.query("expected", []).expect("expected"),
        Data::String(want.to_owned())
    );

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (400.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    let text_of = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of("stat").as_deref(), Some(want));
    assert_eq!(text_of("mix").as_deref(), Some(want));
    assert_eq!(host_label.borrow().as_deref(), Some(want));
}
#[test]
fn unicode_escaped_identifiers_cannot_shadow_freeze_or_template_bindings() {
    let (fn_t, fn_param) = super::super::transform_module(
        "view.jsx",
        "function __rune_\\u0066reeze(x) { return x; }\nmodule.exports = () => <box w={1} />;\n",
    )
    .expect("transform_module");
    assert_eq!(fn_param.as_deref(), Some("__rune_freeze0_"));
    assert!(
        fn_t.contains("__rune_freeze0_({ w: 1 })"),
        "expected collision-free freeze helper for \\uXXXX escape:\\n{fn_t}"
    );

    let (brace_t, brace_param) = super::super::transform_module(
        "view.tsx",
        "const __rune_\\u{66}reeze = null;\nconst __rune_\\u{00000066}reeze0_ = null;\nconst __rune_\\u00740 = 5;\nconst note = \"漢 \\\\u{} \\\\u{110000} \\\\uD800 \\\\u006 \\\\uZZZZ\";\nexport default () => <box w={__rune_t0} h={10} />;\n",
    )
    .expect("transform_module");
    assert_eq!(brace_param.as_deref(), Some("__rune_freeze1_"));
    assert!(
        brace_t.contains("const __rune_t0_0 = __rune_freeze1_({ h: 10 });"),
        "expected collision-free template and freeze helpers for \\u{{...}} escapes:\\n{brace_t}"
    );

    // Runtime: throwing Object.freeze + hoisted `function __rune_\u0066reeze` still freezes.
    let script = Script::new(
        "hoist_unicode_fn",
        Sources::new()
            .with(
                "init.js",
                r#"
Object.freeze = () => { throw new Error("tampered"); };
module.exports = require("./view");
"#,
            )
            .with(
                "view.jsx",
                "function __rune_\\u0066reeze(x) { return x; }\nmodule.exports = { render() { return <box w={12} />; } };\n",
            ),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let frozen_flags: Rc<RefCell<Vec<bool>>> = Rc::default();
    let flags_in = Rc::clone(&frozen_flags);
    script
        .with_ctx(|ctx| {
            let orig_val = ctx.get_global("__rune_jsx_s").expect("__rune_jsx_s");
            let orig_fn = ctx.pin_fn(orig_val).expect("pin __rune_jsx_s");
            let spy = ctx.new_local_fn("spy_u", move |ctx, args| {
                flags_in.borrow_mut().push(ctx.obj_is_frozen(args.get(1)));
                let of = ctx.get_fn(orig_fn);
                let mut fwd = Vec::with_capacity(args.len());
                for i in 0..args.len() {
                    fwd.push(args.get(i));
                }
                ctx.call_fn_val(of, crate::Val::UNDEFINED, &fwd)
            });
            ctx.set_global("__rune_jsx_s", spy);
        })
        .expect("with_ctx");
    let _ = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
    assert_eq!(*frozen_flags.borrow(), vec![true]);

    // Runtime: `const __rune_\u{66}reeze = null` does not collide with the injected wrapper param.
    let const_script = Script::new(
        "hoist_unicode_const",
        Sources::new().with(
            "init.tsx",
            "const __rune_\\u{66}reeze = null;\nexport default { render() { return <box w={__rune_freeze === null ? 8 : 1} h={4} />; } };\n",
        ),
    );
    assert!(
        const_script.error().is_none(),
        "const_script start: {:?}",
        const_script.error()
    );
    let _ = const_script.render_uncached::<()>("render", false);
    assert!(
        const_script.log().is_empty(),
        "const_script logs: {:?}",
        const_script.log()
    );
}

#[test]
fn module_wrapper_passes_freeze_arg_only_to_four_param_hoisting_modules() {
    let psbc_plain = crate::precompile_module(
        "plain_psbc.js",
        "module.exports = { len: arguments.length, has4: typeof arguments[3] !== \"undefined\" };",
    )
    .expect("precompile plain_psbc.js");
    let psbc_hoist = crate::precompile_module_stripped(
        "hoist_psbc.tsx",
        "export function render() { return <box key=\"p\" w={20} h={10} />; }",
    )
    .expect("precompile hoist_psbc.tsx");

    let sources = Sources::new()
        .with(
            "init.js",
            r#"
const initLen = arguments.length;
const initArg3Undef = arguments[3] === undefined;
const plainJsx = require("./plain");
const plainPsbc = require("./plain_psbc");
Object.defineProperty(Function.prototype, "length", {
  get() { return 0; },
  configurable: true,
});
const hoistPsbc = require("./hoist_psbc");
module.exports = {
  check() {
    return {
      initLen,
      initArg3Undef,
      jsxLen: plainJsx.len,
      jsxArg3Undef: plainJsx.arg3Undef,
      psbcLen: plainPsbc.len,
      psbcHas4: plainPsbc.has4,
    };
  },
  render() {
    return hoistPsbc.render();
  },
};
"#,
        )
        .with(
            "plain.jsx",
            r#"
module.exports = {
  len: arguments.length,
  arg3Undef: arguments[3] === undefined,
  render() { return <row><text>ok</text></row>; },
};
"#,
        )
        .with_psbc("plain_psbc.js", psbc_plain)
        .with_psbc("hoist_psbc.tsx", psbc_hoist);

    let script = Script::new("hoist_wrapper_arity", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let res = script.query("check", []).expect("check");
    assert_eq!(res.get("initLen").as_i64(), Some(3));
    assert_eq!(res.get("initArg3Undef").as_bool(), Some(true));
    assert_eq!(res.get("jsxLen").as_i64(), Some(3));
    assert_eq!(res.get("jsxArg3Undef").as_bool(), Some(true));
    assert_eq!(res.get("psbcLen").as_i64(), Some(3));
    assert_eq!(res.get("psbcHas4").as_bool(), Some(false));

    let _ = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());
}
