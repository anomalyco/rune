#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::Value;

use super::*;
use crate::{Cx, El, Env, InlineImage, Key, KeyEvent, Link, Mods, Pixels, Runtime, TextCase, TextStyle, col, rich, row, text};

#[test]
fn plain_text_keeps_six_field_font_json_uncopied_stripping_and_inline_merge() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let raw = "run \u{202f}\u{2066}ls\u{2069}\u{202f} now";
        let open = "run ".len();
        let close = raw.len() - " now".len();
        let pad = "\u{202f}\u{2066}".len();
        col().w_full().padding(8.0).gap(8.0)
            .child(
                text(raw)
                    .key("code")
                    .font(TextStyle::new(14.0, 400.0))
                    .uncopied(open..open + pad)
                    .uncopied(close - pad..close)
                    .selectable(true)
                    .caret_browsing(true),
            )
            .child(
                text("so $e^x$ grows")
                    .key("math")
                    .font(TextStyle::new(14.0, 400.0))
                    .inline_image(3..8, InlineImage::new(Pixels::new(), 14.0, 9.0, 0.5).label("e to the x")),
            )
            .child(
                row().key("inline-row")
                    .child(text("alpha").key("tok-a").font(TextStyle::new(14.0, 400.0)))
                    .child(text("beta").key("tok-b").font(TextStyle::new(14.0, 400.0))),
            )
    }

    let mut rt = Runtime::new((), view, (420.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let json: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let code = json.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("code"))).expect("code item");
    assert_eq!(code["t"], "run ls now");
    assert_eq!(code["f"].as_array().expect("font array").len(), 6, "plain text keeps 6-element font array");

    let math = json.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("math"))).expect("math item");
    assert_eq!(math["t"], "so e to the x grows");

    let merged = json.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("tok-a"))).expect("merged inline");
    assert_eq!(merged["t"], "alphabeta");
    assert!(!json.iter().any(|v| v["p"].as_str().is_some_and(|p| p.ends_with("tok-b"))), "same-face plain siblings still merge");

    // Caret browsing UTF-16 offset holds at 4 while stepping across uncopied bytes, then reaches 5 after 'l'.
    let mut mirror = A11yMirror::default();
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    for _ in 0..5 {
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(0.0);
    }
    let inside: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus inside uncopied")).unwrap();
    assert_eq!(inside["sel"]["a"], 4);
    assert_eq!(inside["sel"]["f"], 4);
    for _ in 0..2 {
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(0.0);
    }
    let after_l: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus after l")).unwrap();
    assert_eq!(after_l["sel"]["a"], 5);
    assert_eq!(after_l["sel"]["f"], 5);
}

#[test]
fn cased_text_emits_authored_text_and_css_text_transform_in_mirror_and_patches() {
    struct App {
        case: Option<TextCase>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut dyn_txt = text("Hello Straße").key("dyn").font(TextStyle::new(14.0, 400.0));
        if let Some(c) = s.case {
            dyn_txt = dyn_txt.text_case(c);
        }
        let lig = "a\u{fb01} b";
        let lig_end = "a\u{fb01}".len();
        col().w_full().padding(8.0).gap(6.0)
            .child(dyn_txt)
            .child(
                rich(lig, vec![])
                    .key("lig-link")
                    .font(TextStyle::new(14.0, 400.0))
                    .text_case(TextCase::Uppercase)
                    .link(Link::new(1..lig_end, "https://example.com/fi")),
            )
            .child(
                text("ΟΔΟΣ Ω")
                    .key("greek")
                    .role("heading")
                    .level(2)
                    .font(TextStyle::new(18.0, 600.0))
                    .text_case(TextCase::Lowercase),
            )
            .child(
                row().key("btn").on_press(|_: &mut App| {})
                    .child(text("Submit").font(TextStyle::new(14.0, 500.0)).text_case(TextCase::Uppercase)),
            )
            // Inline siblings with different TextCase must NOT merge into one DOM node.
            .child(
                row().key("mixed-inline")
                    .child(text("status").key("m-up").font(TextStyle::new(14.0, 400.0)).text_case(TextCase::Uppercase))
                    .child(text("ready").key("m-plain").font(TextStyle::new(14.0, 400.0))),
            )
            // Inline siblings with the SAME TextCase still merge.
            .child(
                row().key("same-inline")
                    .child(text("foo").key("s-a").font(TextStyle::new(14.0, 400.0)).text_case(TextCase::Uppercase))
                    .child(text("bar").key("s-b").font(TextStyle::new(14.0, 400.0)).text_case(TextCase::Uppercase)),
            )
            // Flowed siblings with different TextCase must NOT merge into one DOM node.
            .child(
                row().key("flow-wrap")
                    .child(text("label").key("flow-1").font(TextStyle::new(14.0, 400.0)).text_case(TextCase::Uppercase))
                    .child(text("value").key("flow-2").font(TextStyle::new(14.0, 400.0))),
            )
    }

    let mut rt = Runtime::new(App { case: Some(TextCase::Uppercase) }, view, (420.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    fn find_item<'a>(items: &'a [A11yItem], suffix: &str) -> &'a A11yItem {
        items.iter().find(|it| it.path.ends_with(suffix)).unwrap_or_else(|| panic!("missing {suffix}"))
    }

    // Authored text preserved, font carries text_transform.
    let dyn_item = find_item(&items, "dyn");
    assert_eq!(dyn_item.text, "Hello Straße");
    assert_eq!(dyn_item.font.as_ref().unwrap().text_transform, Some("uppercase"));

    // Shrinking ligature ("ﬁ" -> "FI") keeps exact authored link run boundaries.
    let lig_item = find_item(&items, "lig-link");
    let run_texts: Vec<(&str, Option<&str>)> = lig_item.runs.iter().map(|r| (r.text.as_str(), r.href.as_deref())).collect();
    assert_eq!(run_texts, [("a", None), ("\u{fb01}", Some("https://example.com/fi")), (" b", None)]);
    assert_eq!(lig_item.font.as_ref().unwrap().text_transform, Some("uppercase"));

    // Heading with Lowercase keeps authored Greek text and emits "lowercase".
    let greek = find_item(&items, "greek");
    assert_eq!(greek.kind, "heading");
    assert_eq!(greek.text, "ΟΔΟΣ Ω");
    assert_eq!(greek.font.as_ref().unwrap().text_transform, Some("lowercase"));

    // Button descendant label uses authored text, matching native AccessKit.
    let btn = find_item(&items, "btn");
    assert_eq!(btn.text, "Submit");

    // Different TextCase inline siblings do NOT merge; same TextCase siblings DO merge.
    assert_eq!(find_item(&items, "m-up").text, "status");
    assert_eq!(find_item(&items, "m-up").font.as_ref().unwrap().text_transform, Some("uppercase"));
    assert_eq!(find_item(&items, "m-plain").text, "ready");
    assert_eq!(find_item(&items, "m-plain").font.as_ref().unwrap().text_transform, None);
    assert_eq!(find_item(&items, "s-a").text, "foobar");
    assert!(!items.iter().any(|it| it.path.ends_with("s-b")));

    // Different TextCase flow siblings do NOT merge.
    assert_eq!(find_item(&items, "flow-1").runs[0].text, "label");
    assert_eq!(find_item(&items, "flow-1").font.as_ref().unwrap().text_transform, Some("uppercase"));
    assert_eq!(find_item(&items, "flow-2").runs[0].text, "value");
    assert_eq!(find_item(&items, "flow-2").font.as_ref().unwrap().text_transform, None);

    // PatchState emits 7-element "f" for Uppercase -> Lowercase -> 6-element "f" for None.
    let mut mirror = A11yMirror::default();
    let p1: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("initial patch")).unwrap();
    let f1 = p1["u"].as_array().unwrap().iter().find(|v| v["p"].as_str().unwrap().ends_with("dyn")).unwrap()["f"].as_array().unwrap();
    assert_eq!(f1.len(), 7);
    assert_eq!(f1[6], "uppercase");

    rt.update(|s, _| s.case = Some(TextCase::Lowercase));
    rt.frame(0.0);
    let p2: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("lowercase patch")).unwrap();
    let f2 = p2["u"].as_array().unwrap().iter().find(|v| v["p"].as_str().unwrap().ends_with("dyn")).unwrap()["f"].as_array().unwrap();
    assert_eq!(f2.len(), 7);
    assert_eq!(f2[6], "lowercase");

    rt.update(|s, _| s.case = None);
    rt.frame(0.0);
    let p3: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("clear case patch")).unwrap();
    let f3 = p3["u"].as_array().unwrap().iter().find(|v| v["p"].as_str().unwrap().ends_with("dyn")).unwrap()["f"].as_array().unwrap();
    assert_eq!(f3.len(), 6, "clearing TextCase restores 6-element font array");
}

#[test]
fn caret_browse_utf16_offsets_align_with_cased_and_uncopied_authored_dom_text() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let raw = "run \u{202f}\u{2066}straße\u{2069}\u{202f} ok";
        let open = "run ".len();
        let pad = "\u{202f}\u{2066}".len();
        let word_end = open + pad + "straße".len();
        col().w_full().padding(8.0).child(
            text(raw)
                .key("cb")
                .font(TextStyle::new(14.0, 400.0))
                .text_case(TextCase::Uppercase)
                .uncopied(open..open + pad)
                .uncopied(word_end..word_end + pad)
                .selectable(true)
                .caret_browsing(true),
        )
    }

    let mut rt = Runtime::new((), view, (420.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let cb = items.iter().find(|it| it.path.ends_with("cb")).expect("cb item");
    assert_eq!(cb.text, "run straße ok");
    assert_eq!(cb.font.as_ref().unwrap().text_transform, Some("uppercase"));
    let dom_u16_len = cb.text.encode_utf16().count();

    // Empty slice inside expanded "SS" must still return "" (never widen to "ß").
    let node_idx = rt.core().tree.nodes.iter().position(|n| n.path.ends_with("cb")).unwrap();
    let spec = rt.core().tree.nodes[node_idx].text_spec().unwrap();
    assert!(spec.content.contains("STRASSE"), "shown content is uppercased: {:?}", spec.content);
    let ss_mid = spec.content.find("SS").expect("expanded SS") + 1;
    assert_eq!(clean_slice(spec, ss_mid, ss_mid), "");

    // Step through the entire cased+uncopied text with Right arrow: every emitted UTF-16 offset
    // must be monotonically non-decreasing, stay in 0..=dom_u16_len, and reach dom_u16_len at end.
    let mut mirror = A11yMirror::default();
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let mut prev = 0usize;
    let mut seen = Vec::new();
    for _ in 0..30 {
        if let Some(json) = rt.core().web_a11y_focus(&mut mirror) {
            let v: Value = rune_json::parse_owned(json).unwrap();
            let a = v["sel"]["a"].as_u64().expect("sel.a") as usize;
            let f = v["sel"]["f"].as_u64().expect("sel.f") as usize;
            assert_eq!(a, f);
            assert!(a >= prev && a <= dom_u16_len, "offset {a} out of range (prev={prev}, max={dom_u16_len})");
            prev = a;
            seen.push(a);
        }
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!(prev, dom_u16_len, "caret must reach end of authored DOM text ({dom_u16_len}): {seen:?}");
    // Every character boundary of "run straße ok" (0..=13) was visited cleanly.
    for expected in [0, 4, 8, 9, 10, 11, 13] {
        assert!(seen.contains(&expected), "missing UTF-16 boundary {expected} in {seen:?}");
    }
}
