//! Headless web DOM mirror tests for `rune::positioned_text`: per-line and inline-link
//! positioned runs, exact reading-order text, UTF-16 caret-browsing selection offsets,
//! `live_scale`/`view_box` incremental patches, non-merging with sibling text, and secure/empty safety.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::{Value, json};

use crate::runtime::web_a11y::A11yMirror;
use crate::{Cx, Env, Key, KeyEvent, Link, Live, Mods, PositionedText, Runtime, col, el, positioned_text, row, text};

fn make_page(lines: &[(&str, f32, f32, f32, f32)], trailing_nl_last: bool) -> PositionedText {
    let mut s = String::new();
    let mut rects = Vec::new();
    for (idx, &(line, x0, y, cw, ch)) in lines.iter().enumerate() {
        let mut cx = x0;
        for c in line.chars() {
            s.push(c);
            rects.push([cx, y, cw, ch]);
            cx += cw;
        }
        if idx + 1 < lines.len() || trailing_nl_last {
            s.push('\n');
            rects.push([0.0; 4]);
        }
    }
    PositionedText::new(s, rects).view_box(600.0, 400.0)
}

#[test]
fn positioned_text_mirrors_per_line_and_inline_link_runs_in_reading_order() {
    let page = make_page(
        &[
            ("Header line", 10.0, 20.0, 8.0, 14.0),
            ("Visit docs now", 10.0, 50.0, 8.0, 14.0),
        ],
        false,
    );
    let link_start = page.text().find("docs").unwrap();
    let link_end = link_start + 4;

    let mut rt = Runtime::new(
        (page.clone(), link_start..link_end, 0usize),
        |s: &(PositionedText, std::ops::Range<usize>, usize), _: &mut Cx<(PositionedText, std::ops::Range<usize>, usize)>| {
            col().size(600.0, 400.0).child(
                positioned_text(&s.0)
                    .key("pdf")
                    .size(600.0, 400.0)
                    .link(Link::new(s.1.clone(), "https://example.com/docs").help("Open docs"))
                    .on_link(|s: &mut (PositionedText, std::ops::Range<usize>, usize), _, _| s.2 += 1),
            )
        },
        (600.0, 400.0),
        Env::default(),
    );
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let pdf = items.iter().find(|it| it.path.ends_with("/pdf")).expect("mirrored positioned_text item");
    assert_eq!(pdf.kind, "text");
    assert!(pdf.text.is_empty(), "positioned runs populate item.runs");
    assert_eq!(pdf.runs.len(), 4, "line 0 + prefix + link + suffix");
    assert_eq!(pdf.runs[0].text, "Header line\n");
    assert_eq!(pdf.runs[0].rect, Some([10.0, 20.0, 88.0, 14.0]));
    assert_eq!(pdf.runs[1].text, "Visit ");
    assert_eq!(pdf.runs[1].rect, Some([10.0, 50.0, 48.0, 14.0]));
    assert_eq!(pdf.runs[2].text, "docs");
    assert_eq!(pdf.runs[2].href.as_deref(), Some("https://example.com/docs"));
    assert_eq!(pdf.runs[2].description.as_deref(), Some("Open docs"));
    assert_eq!(pdf.runs[2].rect, Some([58.0, 50.0, 32.0, 14.0]));
    assert_eq!(pdf.runs[3].text, " now");
    assert_eq!(pdf.runs[3].rect, Some([90.0, 50.0, 32.0, 14.0]));

    let joined: String = pdf.runs.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(joined, page.text(), "concatenated runs preserve exact reading-order text");

    // JSON serialization carries per-run "r" rects.
    let json_items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let jpdf = json_items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/pdf"))).unwrap();
    let jruns = jpdf["u"].as_array().unwrap();
    assert_eq!(jruns[0]["r"], json!([10.0, 20.0, 88.0, 14.0]));
    assert_eq!(jruns[2]["h"], json!("https://example.com/docs"));
    assert_eq!(jruns[2]["r"], json!([58.0, 50.0, 32.0, 14.0]));

    // Assistive link activation dispatches on_link.
    let pdf_path = pdf.path.clone();
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_link", "path": pdf_path, "link": 0})));
    rt.frame(0.0);
    assert_eq!(rt.state.2, 1);
}

#[test]
fn positioned_text_web_mirror_scales_with_live_scale_and_never_merges_or_leaks_secure() {
    struct State {
        page: PositionedText,
        secret: PositionedText,
        empty: PositionedText,
        zoom: Live<f32>,
    }
    let page = make_page(&[("Scaled", 10.0, 20.0, 10.0, 12.0)], false);
    let secret = make_page(&[("SECRET-PDF", 10.0, 20.0, 10.0, 12.0)], false);
    let empty = PositionedText::new("", Vec::new());
    let zoom = Live::new(1.0);

    let mut rt = Runtime::new(
        State { page, secret, empty, zoom: zoom.clone() },
        |s: &State, _: &mut Cx<State>| {
            col().size(600.0, 400.0)
                .child(
                    row().child(text("Prefix").key("pre"))
                        .child(el().size(300.0, 200.0).origin(0.0, 0.0).live_scale(&s.zoom).child(
                            positioned_text(&s.page).key("pdf").w_full().h_full(),
                        )),
                )
                .child(positioned_text(&s.secret).key("sec").size(200.0, 40.0).secure())
                .child(positioned_text(&s.empty).key("emp").size(200.0, 40.0))
        },
        (600.0, 400.0),
        Env::default(),
    );
    rt.frame(0.0);

    let mut mirror = A11yMirror::default();
    let patch0 = rt.web_a11y_patch(&mut mirror).expect("initial patch").to_owned();
    assert!(!patch0.contains("SECRET-PDF"), "secure positioned_text never enters web mirror");
    assert!(rt.web_a11y_patch(&mut mirror).is_none(), "idle frame emits no patch");

    let items = rt.web_a11y_items();
    assert!(items.iter().any(|it| it.path.ends_with("/pre") && it.text == "Prefix"), "sibling text stays separate");
    assert!(!items.iter().any(|it| it.path.ends_with("/emp")), "empty positioned_text omitted");
    let pdf0 = items.iter().find(|it| it.path.ends_with("/pdf")).unwrap();
    // 300x200 element with 600x400 view_box => scale = 0.5x.
    assert_eq!(pdf0.runs[0].rect, Some([5.0, 10.0, 30.0, 6.0]));

    // Zero-commit live_scale 2.0x => effective scale = 1.0x -> web_a11y_patch fires!
    let commits_before = rt.core().commit.commits;
    zoom.set(2.0);
    rt.frame(0.0);
    assert_eq!(rt.core().commit.commits, commits_before);
    let patch1 = rt.web_a11y_patch(&mut mirror).expect("live_scale emits web mirror patch").to_owned();
    let v1: Value = rune_json::parse_owned(&patch1).unwrap();
    let up = v1["u"].as_array().unwrap().iter()
        .find(|it| it["p"].as_str().is_some_and(|p| p.ends_with("/pdf")))
        .expect("pdf item updated in patch");
    assert_eq!(up["u"][0]["r"], json!([10.0, 20.0, 60.0, 12.0]));
}

#[test]
fn positioned_text_caret_browsing_publishes_exact_utf16_focus_proxy_selection() {
    let page = make_page(&[("caf\u{00e9} \u{1f980}", 10.0, 10.0, 10.0, 14.0), ("Next", 10.0, 30.0, 10.0, 14.0)], false);
    let mut rt = Runtime::new(
        page,
        |p: &PositionedText, _: &mut Cx<PositionedText>| {
            col().key("doc").label("Doc").size(400.0, 200.0).selection_group(true).caret_browsing(true)
                .child(positioned_text(p).key("pdf").size(400.0, 120.0))
        },
        (400.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let _ = rt.web_a11y_patch(&mut mirror);

    // Tab into doc, then Shift+Right 6 chars ("café 🦀" = 4 + 1 + 1 chars = 7 UTF-16 code units: c a f é ' ' + surrogate pair).
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    for _ in 0..6 {
        rt.key(KeyEvent { key: Key::Right, mods: Mods { shift: true, ..Mods::default() } });
        rt.frame(0.0);
    }
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus proxy")).unwrap();
    assert_eq!(focus["ro"], Value::Bool(true));
    assert_eq!(focus["sel"]["a"], json!(0));
    assert_eq!(focus["sel"]["f"], json!(7), "'café 🦀' is 7 UTF-16 code units");
    assert!(focus["sel"]["ap"].as_str().unwrap().ends_with("/pdf"));
    assert!(focus["sel"]["fp"].as_str().unwrap().ends_with("/pdf"));
}
