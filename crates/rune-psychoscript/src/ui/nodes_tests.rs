//! Tests for zero-`String` `ui.text` and container text/number decoding, number formatting parity,
//! `{N}` placeholder interpolation, JSX children, and frozen-template `set_content` reuse.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, TextStr};

use super::num_text;
use super::super::Templates;
use super::super::props::format_num;
use crate::{HostNode, Script, ScriptOptions, Sources};

fn collect_texts(el: &El, out: &mut Vec<String>) {
    if let Some(t) = el.text.as_ref() {
        out.push(t.content.as_str().to_owned());
    }
    for child in &el.children {
        collect_texts(child, out);
    }
}

fn find_by_key<'a>(el: &'a El, key: &str) -> Option<&'a El> {
    if el.key_ref() == Some(key) {
        return Some(el);
    }
    for child in &el.children {
        if let Some(found) = find_by_key(child, key) {
            return Some(found);
        }
    }
    None
}

fn text_of<'a>(root: &'a El, key: &str) -> &'a TextStr {
    let el = find_by_key(root, key).unwrap_or_else(|| panic!("missing key {key}"));
    &el.text
        .as_ref()
        .unwrap_or_else(|| panic!("key {key} is not a text element"))
        .content
}

#[test]
fn num_text_matches_format_num_for_special_and_large_values() {
    let values = [
        0.0_f64,
        -0.0,
        1.0,
        -1.0,
        42.0,
        -99.0,
        3.5,
        -0.125,
        1e15 - 1.0,
        1e15,
        1e20,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
    ];
    for n in values {
        let got = num_text(n);
        assert_eq!(got.as_str(), format_num(n), "mismatch for {n:?}");
        if got.as_str().len() <= 10 {
            assert!(
                matches!(got, TextStr::Inline(_)),
                "expected inline TextStr for {n:?} ({:?})",
                got.as_str()
            );
        }
    }
    assert_eq!(num_text(-0.0).as_str(), "0");
    assert_eq!(num_text(f64::NAN).as_str(), "NaN");
    assert_eq!(num_text(f64::INFINITY).as_str(), "inf");
    assert_eq!(num_text(f64::NEG_INFINITY).as_str(), "-inf");
    assert!(matches!(num_text(f64::MAX), TextStr::Owned(_)));
}

#[test]
fn ui_text_non_interpolated_interpolated_and_utf8_parity() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({}, [
            ui.text("", { key: "empty" }),
            ui.text("short", { key: "short" }),
            ui.text("a".repeat(22), { key: "b22" }),
            ui.text("b".repeat(48), { key: "b48" }),
            ui.text("c".repeat(96), { key: "b96" }),
            ui.text("d".repeat(97), { key: "b97" }),
            ui.text("e".repeat(160), { key: "b160" }),
            ui.text("café héllo 世界 🦀", { key: "utf8" }),
            ui.text("🦀".repeat(24), { key: "emoji96" }),
            ui.text("🦀".repeat(25), { key: "emoji100" }),
            ui.text(0, { key: "n0" }),
            ui.text(-0, { key: "nneg0" }),
            ui.text(42, { key: "n42" }),
            ui.text(-99, { key: "nneg99" }),
            ui.text(3.5, { key: "n35" }),
            ui.text(NaN, { key: "nnan" }),
            ui.text(Infinity, { key: "ninf" }),
            ui.text(-Infinity, { key: "nneginf" }),
            ui.text(Number.MAX_VALUE, { key: "nmax" }),
            ui.text(7, { key: "nextra" }, "unused"),
            ui.text("plain", { key: "pextra" }, "unused"),
            ui.text("Hi {1}, count={2}", { key: "interp" }, "Ada", 42),
            ui.text("{1} {2} {3}", { key: "ispec" }, -0, NaN, Infinity),
            ui.text("{-1} {} {x", { key: "ilit" }, "a"),
        ]);
    },
    badType() {
        return ui.text(true);
    },
    badPlaceholder() {
        return ui.text("{1} {2}", "only-one");
    },
};
"#;
    let script = Script::new("ui_text_parity", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let root = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());

    assert!(matches!(text_of(&root, "empty"), TextStr::Static("")));
    assert!(matches!(text_of(&root, "short"), TextStr::Inline(_)));
    #[cfg(target_pointer_width = "64")]
    assert!(matches!(text_of(&root, "b22"), TextStr::Inline(_)));
    assert!(matches!(text_of(&root, "b48"), TextStr::Owned(_)));
    assert!(matches!(text_of(&root, "b97"), TextStr::Owned(_)));

    let expected = [
        ("empty", String::new()),
        ("short", "short".to_owned()),
        ("b22", "a".repeat(22)),
        ("b48", "b".repeat(48)),
        ("b96", "c".repeat(96)),
        ("b97", "d".repeat(97)),
        ("b160", "e".repeat(160)),
        ("utf8", "café héllo 世界 🦀".to_owned()),
        ("emoji96", "🦀".repeat(24)),
        ("emoji100", "🦀".repeat(25)),
        ("n0", "0".to_owned()),
        ("nneg0", "0".to_owned()),
        ("n42", "42".to_owned()),
        ("nneg99", "-99".to_owned()),
        ("n35", "3.5".to_owned()),
        ("nnan", "NaN".to_owned()),
        ("ninf", "inf".to_owned()),
        ("nneginf", "-inf".to_owned()),
        ("nmax", format_num(f64::MAX)),
        ("nextra", "7".to_owned()),
        ("pextra", "plain".to_owned()),
        ("interp", "Hi Ada, count=42".to_owned()),
        ("ispec", "0 NaN inf".to_owned()),
        ("ilit", "{-1} {} {x".to_owned()),
    ];
    for (key, want) in expected {
        assert_eq!(text_of(&root, key).as_str(), want, "key={key}");
    }

    let _ = script.render_uncached::<()>("badType", false);
    assert!(
        script
            .log()
            .iter()
            .any(|l| l.message.contains("ui.text needs a string, got boolean")),
        "expected badType error in {:?}",
        script.log()
    );
    let _ = script.render_uncached::<()>("badPlaceholder", false);
    assert!(
        script
            .log()
            .iter()
            .any(|l| l.message.contains("ui.text: {2} has no value")),
        "expected badPlaceholder error in {:?}",
        script.log()
    );
}

#[test]
fn jsx_and_container_text_and_number_children_parity() {
    let src = r#"
export default {
  render() {
    const mid = "m".repeat(64);
    const long = "z".repeat(120);
    return (
      <col w={320} h={200}>
        <row key="jr" w={320} h={40}>
          {""}
          {"a"}
          {mid}
          {long}
          {"café 🦀"}
          {0}
          {-0}
          {42}
          {-99}
          {3.5}
          {NaN}
          {Infinity}
          {-Infinity}
          {Number.MAX_VALUE}
          {null}
          {undefined}
          {false}
          <>{"frag"}{9}</>
        </row>
        <text key="jt-str" size={12}>hello 🦀</text>
        <text key="jt-num" size={12}>{42}</text>
        <text key="jt-mix" size={12}>x={-0} {3.5} {NaN} {Infinity} {-Infinity} 🦀</text>
      </col>
    );
  },
};
"#;
    let script = Script::new("jsx_children_parity", Sources::new().with("init.tsx", src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let root = script.render_uncached::<()>("render", false);
    assert!(script.log().is_empty(), "logs: {:?}", script.log());

    let jr = find_by_key(&root, "jr").expect("jr row");
    let mut row_texts = Vec::new();
    collect_texts(jr, &mut row_texts);
    assert_eq!(
        row_texts,
        vec![
            String::new(),
            "a".to_owned(),
            "m".repeat(64),
            "z".repeat(120),
            "café 🦀".to_owned(),
            "0".to_owned(),
            "0".to_owned(),
            "42".to_owned(),
            "-99".to_owned(),
            "3.5".to_owned(),
            "NaN".to_owned(),
            "inf".to_owned(),
            "-inf".to_owned(),
            format_num(f64::MAX),
            "frag".to_owned(),
            "9".to_owned(),
        ]
    );
    assert_eq!(text_of(&root, "jt-str").as_str(), "hello 🦀");
    assert_eq!(text_of(&root, "jt-num").as_str(), "42");
    assert_eq!(
        text_of(&root, "jt-mix").as_str(),
        "x=0 3.5 NaN Infinity -Infinity 🦀"
    );

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
    let jt_mix = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("jt-mix"))
        .and_then(|e| e.text);
    assert_eq!(
        jt_mix.as_deref(),
        Some("x=0 3.5 NaN Infinity -Infinity 🦀")
    );
}

#[test]
fn frozen_template_reuse_whole_and_under_set_content_parity() {
    let cache: Rc<RefCell<Option<Rc<RefCell<Templates>>>>> = Rc::new(RefCell::new(None));
    let cache_in = Rc::clone(&cache);
    let capture = HostNode::new("capture", move |args| {
        *cache_in.borrow_mut() = Some(Rc::clone(&args.env.templates));
        Ok(rune::el())
    });

    let src = r#"
const ui = require("@rune/ui");
const TEXT_STYLE = Object.freeze({ size: 15, color: "text" });
const mid = "p".repeat(48);
const edge = "q".repeat(96);
const over = "r".repeat(140);
module.exports = {
    phase1() {
        return ui.col({}, [
            ui.capture(),
            ui.text("seed", TEXT_STYLE),
            ui.text("", TEXT_STYLE),
            ui.text("short", TEXT_STYLE),
            ui.text(mid, TEXT_STYLE),
            ui.text(edge, TEXT_STYLE),
            ui.text(over, TEXT_STYLE),
            ui.text("café 🦀", TEXT_STYLE),
            ui.text(42, TEXT_STYLE),
            ui.text(-0, TEXT_STYLE),
            ui.text(3.5, TEXT_STYLE),
            ui.text(NaN, TEXT_STYLE),
            ui.text(Infinity, TEXT_STYLE),
        ]);
    },
    phase2() {
        return ui.col({}, [
            ui.capture(),
            ui.text("u-seed", TEXT_STYLE, { key: "u-seed" }),
            ui.text("", TEXT_STYLE, { key: "u-empty" }),
            ui.text("under-short", TEXT_STYLE, { key: "u-short" }),
            ui.text(edge, TEXT_STYLE, { key: "u-96" }),
            ui.text(over, TEXT_STYLE, { key: "u-140" }),
            ui.text("héllo 世界", TEXT_STYLE, { key: "u-utf8" }),
            ui.text(-99, TEXT_STYLE, { key: "u-num" }),
            ui.text(NaN, TEXT_STYLE, { key: "u-nan" }),
            ui.text("n={1}", TEXT_STYLE, { key: "u-interp" }, 9),
            ui.rich(["rich ", { text: "ok", bold: true }], TEXT_STYLE, { key: "u-rich" }),
        ]);
    },
    phase3() {
        return ui.col({}, [
            ui.text("after-whole", TEXT_STYLE),
            ui.text("after-under", TEXT_STYLE, { key: "u-after" }),
        ]);
    },
};
"#;
    let script = Script::with_options(
        "text_template_reuse",
        Sources::single(src),
        ScriptOptions::new().node(capture),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let el1 = script.render_uncached::<()>("phase1", false);
    assert!(script.log().is_empty(), "phase1 logs: {:?}", script.log());
    assert_eq!(
        cache.borrow().as_ref().expect("templates").borrow().body_counts(),
        (1, 0, 0),
        "phase1 should populate and reuse a single Whole text template"
    );
    let mut got1 = Vec::new();
    collect_texts(&el1, &mut got1);
    assert_eq!(
        got1,
        vec![
            "seed".to_owned(),
            String::new(),
            "short".to_owned(),
            "p".repeat(48),
            "q".repeat(96),
            "r".repeat(140),
            "café 🦀".to_owned(),
            "42".to_owned(),
            "0".to_owned(),
            "3.5".to_owned(),
            "NaN".to_owned(),
            "inf".to_owned(),
        ]
    );

    let el2 = script.render_uncached::<()>("phase2", false);
    assert!(script.log().is_empty(), "phase2 logs: {:?}", script.log());
    assert_eq!(
        cache.borrow().as_ref().expect("templates").borrow().body_counts(),
        (0, 0, 1),
        "phase2 should upgrade the shared template to Both and reuse Under for text and rich"
    );
    let mut got2 = Vec::new();
    collect_texts(&el2, &mut got2);
    assert_eq!(
        got2,
        vec![
            "u-seed".to_owned(),
            String::new(),
            "under-short".to_owned(),
            "q".repeat(96),
            "r".repeat(140),
            "héllo 世界".to_owned(),
            "-99".to_owned(),
            "NaN".to_owned(),
            "n=9".to_owned(),
            "rich ok".to_owned(),
        ]
    );

    let el3 = script.render_uncached::<()>("phase3", false);
    assert!(script.log().is_empty(), "phase3 logs: {:?}", script.log());
    let mut got3 = Vec::new();
    collect_texts(&el3, &mut got3);
    assert_eq!(got3, vec!["after-whole".to_owned(), "after-under".to_owned()]);
}
