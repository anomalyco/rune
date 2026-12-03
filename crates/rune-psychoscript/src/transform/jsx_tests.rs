//! Unit tests for zero-build `.tsx` / `.jsx` lowering, runtime JSX factory (`ui.h` / `ui.Fragment` /
//! `__rune_jsx` / `__rune_frag`), 1:1 line-number preservation, and `.tsx`/`.jsx` resolution.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime};

use crate::{Data, ENTRY_TSX, HostNode, Script, ScriptOptions, Sources};

#[test]
fn tsx_zero_import_components_fragments_spreads_and_ts_annotations() {
    let sources = Sources::new()
        .with(
            "Card.tsx",
            r#"
export interface CardProps {
  title: string;
  count: number;
  children?: unknown;
}

export function Badge({ children }: { children: string }) {
  return (
    <box key="badge" px={6} py={2}>
      <text key="badge-text" size={11}>{children.toUpperCase()}</text>
    </box>
  );
}

export function StatCard({ title, count, children }: CardProps) {
  const base = { gap: 4, pad: 8 } as const;
  return (
    <col {...base} key="stat-card">
      {/* JSX comment ignored cleanly */}
      <text key="card-title" mono weight="bold" size={14}>{title}: {count as number}</text>
      {children}
    </col>
  );
}
"#,
        )
        .with(
            "init.tsx",
            r#"
import { Badge, StatCard } from "./Card";

interface Item {
  id: string;
  label: string;
}

const items: Item[] = [
  { id: "a", label: "Alpha" },
  { id: "b", label: "Beta" },
];

let clicks: number = 0;

const Ns = {
  Tag: ({ text }: { text: string }) => <text key="ns-tag">{text}</text>,
};

function FragmentItems() {
  return (
    <>
      <text key="frag-1">One &amp; Two</text>
      <text key="frag-2">Zero: {0}</text>
      {false && <text key="skipped-false">no</text>}
      {true && <text key="shown-true">yes</text>}
      {null}
      {undefined}
    </>
  );
}

export default {
  render() {
    const extra = { radius: 6 };
    return (
      <col key="root" w={320} h={240} gap={8} pad={12}>
        <StatCard title="Hits" count={clicks}>
          <Badge>live</Badge>
          <Ns.Tag text="member" />
        </StatCard>
        <row
          {...extra}
          key="inc-btn"
          w={120}
          h={32}
          role="button"
          label="Increment"
          onPress={(e: { kind: string }): void => {
            if (e.kind === "press") clicks += 1;
          }}
        >
          <text key="btn-label">Click {clicks}</text>
        </row>
        <col key="frag-host">
          <FragmentItems />
          <></>
        </col>
        <row key="mapped">
          {items.map((item: Item) => (
            <text key={`item-${item.id}`}>{item.label}</text>
          ))}
        </row>
        <rich key="rich-line" size={12}>
          Hello { { text: "TSX", bold: true } }!
        </rich>
      </col>
    );
  },
  clicks(): number {
    return clicks;
  },
};
"#,
        );

    assert_eq!(sources.entry_path(), ENTRY_TSX);
    let script = Script::new("tsx_full", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );

    let text_of = |rt: &Runtime<Script>, key: &str| -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of(&rt, "card-title").as_deref(), Some("Hits: 0"));
    assert_eq!(text_of(&rt, "badge-text").as_deref(), Some("LIVE"));
    assert_eq!(text_of(&rt, "ns-tag").as_deref(), Some("member"));
    assert_eq!(text_of(&rt, "frag-1").as_deref(), Some("One & Two"));
    assert_eq!(text_of(&rt, "frag-2").as_deref(), Some("Zero: 0"));
    assert_eq!(text_of(&rt, "shown-true").as_deref(), Some("yes"));
    assert!(text_of(&rt, "skipped-false").is_none());
    assert_eq!(text_of(&rt, "item-a").as_deref(), Some("Alpha"));
    assert_eq!(text_of(&rt, "item-b").as_deref(), Some("Beta"));
    assert_eq!(text_of(&rt, "rich-line").as_deref(), Some("Hello TSX!"));

    // Click the JSX button and verify state updates cleanly.
    let (x, y) = rt.find("inc-btn").expect("inc-btn laid out");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(rt.state.query("clicks", []).expect("clicks"), Data::from(1));
    assert_eq!(text_of(&rt, "card-title").as_deref(), Some("Hits: 1"));
    assert_eq!(text_of(&rt, "btn-label").as_deref(), Some("Click 1"));
}

#[test]
fn jsx_file_entry_fallback_and_ui_h_fragment_manual_usage() {
    let sources = Sources::new().with(
        "init.jsx",
        r#"
const ui = require("@rune/ui");
const { Fragment } = ui;

function Manual() {
  return ui.h(
    Fragment,
    null,
    ui.h("text", { key: "m1" }, "Manual ", 1),
    ui.h("text", { key: "m2" }, "Manual 2"),
  );
}

module.exports = {
  render() {
    return (
      <col key="jsx-root" w={200} h={100}>
        <text key="jsx-text">From init.jsx</text>
        <Manual />
      </col>
    );
  },
};
"#,
    );

    assert_eq!(sources.entry_path(), "init.jsx");
    let script = Script::new("jsx_entry", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    let texts: Vec<(Option<String>, Option<String>)> = rt
        .elements()
        .into_iter()
        .filter(|e| e.text.is_some())
        .map(|e| (e.key, e.text))
        .collect();
    assert!(texts.contains(&(Some("jsx-text".into()), Some("From init.jsx".into()))));
    assert!(texts.contains(&(Some("m1".into()), Some("Manual 1".into()))));
    assert!(texts.contains(&(Some("m2".into()), Some("Manual 2".into()))));
}

#[test]
fn jsx_host_nodes_button_and_unknown_tag_errors() {
    let seen_btn = Rc::new(RefCell::new(Vec::<(Option<String>, Option<String>)>::new()));
    let seen_btn_in = seen_btn.clone();

    let button_node = HostNode::new("button", move |a| {
        seen_btn_in.borrow_mut().push((
            a.content().map(str::to_owned),
            a.string("text").map(str::to_owned),
        ));
        let label = a
            .string("text")
            .or_else(|| a.content())
            .unwrap_or_default()
            .to_owned();
        let el = if a.children.is_empty() {
            rune::row().child(rune::text(label))
        } else {
            rune::row().children(std::mem::take(&mut a.children))
        };
        Ok(a.on_press(el, "onPress"))
    });

    let src = r#"
let pressed = 0;
export default {
  render() {
    return (
      <col w={240} h={160} gap={6}>
        <button key="b-text" w={100} h={30} onPress={() => { pressed += 1; }}>
          Save {3}
        </button>
        <button key="b-prop" text="Explicit" w={100} h={30} />
        <button key="b-child" w={100} h={30}>
          <text key="inner">Child</text>
        </button>
      </col>
    );
  },
  pressed() { return pressed; },
};
"#;

    let script = Script::with_options(
        "jsx_button",
        Sources::new().with("init.tsx", src),
        ScriptOptions::new().node(button_node),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());

    let calls = seen_btn.borrow().clone();
    assert_eq!(
        calls,
        vec![
            (Some("Save 3".into()), None),
            (None, Some("Explicit".into())),
            (None, None),
        ]
    );

    let (x, y) = rt.find("b-text").expect("b-text");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(rt.state.query("pressed", []).expect("p"), Data::from(1));

    // Unknown tag & prototype keys throw clear TypeError.
    let bad = Script::new(
        "jsx_unknown",
        Sources::new().with(
            "init.tsx",
            r#"
export default {
  render() {
    return <notARealTag />;
  },
};
"#,
        ),
    );
    let _ = bad.render_uncached::<()>("render", true);
    let msg = bad
        .log()
        .last()
        .map(|l| l.message.clone())
        .unwrap_or_default();
    assert!(
        msg.contains("unknown JSX element <notARealTag>"),
        "expected unknown JSX element error, got: {msg}"
    );

    // Tampering with require("@rune/ui").box cannot hijack JSX <box />.
    let tamper = Script::new(
        "jsx_tamper",
        Sources::new().with(
            "init.tsx",
            r#"
const ui = require("@rune/ui");
ui.box = () => { throw new Error("hijacked"); };
export default {
  render() {
    return <box key="safe"><text key="ok">Safe</text></box>;
  },
};
"#,
        ),
    );
    let _ = tamper.render_uncached::<()>("render", true);
    assert!(
        tamper.log().is_empty(),
        "JSX must use captured @rune/ui constructors, logs: {:?}",
        tamper.log()
    );
}

#[test]
fn tsx_preserves_exact_1_to_1_line_numbers_in_multiline_jsx_errors() {
    // Line 1: empty
    // Line 2: function boom(): string {
    // Line 3:   throw new Error("boom-on-line-3");
    // Line 4: }
    // Line 5: export default {
    // Line 6:   render() {
    // Line 7:     return (
    // Line 8:       <col pad={16} gap={8}>
    // Line 9:         <text mono weight="bold">Header</text>
    // Line 10:        <row gap={4}>
    // Line 11:          <text>{boom()}</text>
    // Line 12:        </row>
    // Line 13:      </col>
    // Line 14:    );
    // Line 15:  },
    // Line 16: };
    let src = "\nfunction boom(): string {\n  throw new Error(\"boom-on-line-3\");\n}\nexport default {\n  render() {\n    return (\n      <col pad={16} gap={8}>\n        <text mono weight=\"bold\">Header</text>\n        <row gap={4}>\n          <text>{boom()}</text>\n        </row>\n      </col>\n    );\n  },\n};\n";

    let transformed = super::super::transform("init.tsx", src).expect("transform");
    assert_eq!(
        transformed.lines().count(),
        src.lines().count(),
        "transformed line count must match original 1:1\n--- transformed ---\n{transformed}"
    );

    let script = Script::new("tsx_lines", Sources::new().with("init.tsx", src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let _ = script.render_uncached::<()>("render", true);
    let msg = script
        .log()
        .last()
        .map(|l| l.message.clone())
        .unwrap_or_default();
    assert!(
        msg.contains("init.tsx:3:"),
        "stack trace must point to init.tsx:3, got:\n{msg}"
    );
    assert!(
        msg.contains("init.tsx:11:"),
        "caller frame in JSX child must point to init.tsx:11, got:\n{msg}"
    );

    // Direct throw inside a JSX expression on line 8 (not in a helper function).
    let direct_src = "export default {\n  render() {\n    const x: { name?: string } | null = null;\n    return (\n      <col\n        gap={8}\n      >\n        <text>{(x as any).name}</text>\n      </col>\n    );\n  },\n};\n";
    let direct = Script::new(
        "tsx_direct_line",
        Sources::new().with("init.tsx", direct_src),
    );
    assert!(direct.error().is_none(), "start: {:?}", direct.error());
    let _ = direct.render_uncached::<()>("render", true);
    let direct_msg = direct
        .log()
        .last()
        .map(|l| l.message.clone())
        .unwrap_or_default();
    assert!(
        direct_msg.contains("init.tsx:8:"),
        "direct throw inside JSX must point to init.tsx:8, got:\n{direct_msg}"
    );
    let loc = crate::card::extract_location(&direct_msg, |f| f == "init.tsx").expect("loc");
    assert_eq!(loc.line, 8);
    let snippet = crate::card::build_snippet(direct_src, loc).expect("snippet");
    let err_line = snippet
        .lines
        .iter()
        .find(|l| l.is_error)
        .expect("error line");
    assert_eq!(err_line.number, 8);
    assert!(
        err_line.code.contains("<text>{(x as any).name}</text>"),
        "snippet must display exact original TSX line, got: {}",
        err_line.code
    );
}

#[test]
fn tsx_whitespace_entities_and_hyphenated_attrs() {
    let seen = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    let seen_in = seen.clone();
    let probe = HostNode::new("attrProbe", move |a| {
        seen_in.borrow_mut().push((
            a.string("data-id").unwrap_or_default().to_owned(),
            a.string("aria-label").unwrap_or_default().to_owned(),
        ));
        Ok(rune::el())
    });

    let src = r#"
export default {
  render() {
    return (
      <col w={200} h={100}>
        <text key="ws">
          Hello
          world
        </text>
        <attrProbe data-id="row-1" aria-label="A &amp; B &lt;3&gt;" />
      </col>
    );
  },
};
"#;
    let script = Script::with_options(
        "tsx_ws",
        Sources::new().with("init.tsx", src),
        ScriptOptions::new().node(probe),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    let ws_text = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("ws"))
        .and_then(|e| e.text);
    assert_eq!(ws_text.as_deref(), Some("Hello world"));
    assert_eq!(
        seen.borrow().as_slice(),
        &[("row-1".to_owned(), "A & B <3>".to_owned())]
    );
}

#[test]
fn require_resolves_tsx_jsx_and_js_to_tsx_extensions() {
    let sources = Sources::new()
        .with(
            "init.tsx",
            r#"
import a from "./a";
import b from "./b.js";
import c from "./c";
import d from "./sub";
export default {
  probe() { return [a, b, c, d].join("|"); },
};
"#,
        )
        .with("a.tsx", "export default 'A';")
        .with("b.tsx", "export default 'B';")
        .with("c.jsx", "export default 'C';")
        .with("sub/index.tsx", "export default 'D';");

    let script = Script::new("tsx_resolve", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("probe", []).expect("probe"),
        Data::from("A|B|C|D")
    );
}

#[test]
fn jsx_prevents_keyword_fusion_and_parenthesizes_sequence_spreads() {
    let sources = Sources::new().with(
        "init.tsx",
        r#"
let sideEffect = 0;
function makeEl() {
  return<box key="fused-el" w={100} h={20}><text key="t1">ok</text></box>;
}
function makeFrag() {
  return<><text key="t2">hi</text></>;
}
export default {
  render() {
    const props = { key: "seq-box", w: 100, h: 20 };
    return (
      <col w={200} h={100}>
        {makeEl()}
        {makeFrag()}
        <box {...(sideEffect += 1, props)}>
          <text key="t3">spread-seq</text>
        </box>
      </col>
    );
  },
  sideEffect() { return sideEffect; },
};
"#,
    );
    let script = Script::new("jsx_kw_fusion", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(rt.state.query("sideEffect", []).expect("se"), Data::from(1));
    let text_of = |key: &str| -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    };
    assert_eq!(text_of("t1").as_deref(), Some("ok"));
    assert_eq!(text_of("t2").as_deref(), Some("hi"));
    assert_eq!(text_of("t3").as_deref(), Some("spread-seq"));
}

#[test]
fn jsx_uses_replaced_ui_module_after_host_setup_without_use_after_unpin() {
    let options = ScriptOptions::new().setup(|host| {
        let orig_ui = host.get_module("@rune/ui").expect("@rune/ui");
        let orig_text = host.ctx().obj_get_str(orig_ui, "text").expect("ui.text");
        let orig_col = host.ctx().obj_get_str(orig_ui, "col").expect("ui.col");
        let custom_ui = host.ctx().new_object(4);
        host.ctx().obj_set_str(custom_ui, "text", orig_text);
        host.ctx().obj_set_str(custom_ui, "col", orig_col);
        // Replaces and unpins the original @rune/ui handle before makeJsx runs.
        host.register_module("@rune/ui", custom_ui);
        Ok(())
    });

    let script = Script::with_options(
        "replaced_ui",
        Sources::new().with(
            "init.tsx",
            r#"
export default {
  render() {
    return <col w={200} h={40}><text key="custom-ui-ok">Replaced OK</text></col>;
  },
};
"#,
        ),
        options,
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    let got = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("custom-ui-ok"))
        .and_then(|e| e.text);
    assert_eq!(got.as_deref(), Some("Replaced OK"));
}

#[test]
fn jsx_host_node_content_works_under_strict_props_and_text_element_child_suggests_rich() {
    let seen = Rc::new(RefCell::new(Vec::<(Option<String>, Option<f64>)>::new()));
    let seen_in = seen.clone();
    let icon_node = HostNode::new("icon", move |a| {
        seen_in
            .borrow_mut()
            .push((a.content().map(str::to_owned), a.number("size")));
        Ok(rune::text(a.content().unwrap_or_default().to_owned()))
    })
    .props(|k| k == "size");

    let script = Script::with_options(
        "strict_icon",
        Sources::new().with(
            "init.tsx",
            r#"
export default {
  render() {
    return (
      <col w={200} h={60}>
        <icon size={16}>check</icon>
      </col>
    );
  },
};
"#,
        ),
        ScriptOptions::new().strict_props(true).node(icon_node),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    assert_eq!(
        seen.borrow().as_slice(),
        &[(Some("check".into()), Some(16.0))]
    );

    // Putting an element inside <text> yields a helpful error mentioning <rich>.
    let bad = Script::new(
        "text_el_child",
        Sources::new().with(
            "init.tsx",
            "export default { render() { return <text><box /></text>; } };",
        ),
    );
    let _ = bad.render_uncached::<()>("render", true);
    let msg = bad
        .log()
        .last()
        .map(|l| l.message.clone())
        .unwrap_or_default();
    assert!(
        msg.contains("use <rich> for inline styled elements"),
        "expected <rich> hint, got: {msg}"
    );
}

#[test]
fn top_level_fragments_and_imperative_nested_fragment_children_render_cleanly() {
    let sources = Sources::new().with(
        "init.tsx",
        r#"
const ui = require("@rune/ui");
export default {
  single() {
    return <><text key="single-frag">Hi</text></>;
  },
  multi() {
    return (
      <>
        <text key="multi-a">A</text>
        <text key="multi-b">B</text>
      </>
    );
  },
  imperative() {
    const frag = <><text key="imp-1">X</text><text key="imp-2">Y</text></>;
    return ui.col({ w: 200, h: 80 }, [frag]);
  },
};
"#,
    );
    let script = Script::new("top_fragments", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| {
            rune::col().size(200.0, 200.0).children([
                s.surface(cx, "single"),
                s.surface(cx, "multi"),
                s.surface(cx, "imperative"),
            ])
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    for expected in ["Hi", "A", "B", "X", "Y"] {
        assert!(
            texts.iter().any(|t| t == expected),
            "expected `{expected}` in {texts:?}"
        );
    }
}
