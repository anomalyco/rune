use std::collections::HashSet;

use super::{ExportNode, class_name, page};

fn node(path: &str, depth: usize, width: f32, decls: Vec<(&'static str, String)>) -> ExportNode {
    ExportNode {
        path: path.into(),
        depth,
        tag: "div",
        attrs: "".into(),
        inner: String::new(),
        decls: decls.into_iter().map(|(k, v)| (k, v.into())).collect(),
        width,
        text: false,
    }
}

#[test]
fn page_emits_ten_breakpoints_in_order_without_truncating_past_six() {
    let ws = [320.0_f32, 400.0, 480.0, 600.0, 768.0, 960.0, 1280.0, 1440.0, 1600.0, 1920.0];
    let scenes: Vec<(f32, Vec<ExportNode>)> = ws
        .iter()
        .enumerate()
        .map(|(k, &w)| {
            let box_px = (k + 1) * 100;
            (w, vec![node("0", 0, w, vec![]), node("0.0", 1, box_px as f32, vec![("width", format!("{box_px}px"))])])
        })
        .collect();

    let (body, css) = page(&scenes);
    assert_eq!(
        body,
        "<div data-rune-static><div class=\"a0 b0 c0 d0 e0 f0 r6_0 r7_0 r8_0 r9_0\"></div></div>",
    );
    assert!(css.contains(".a0{width:100px}"), "base rule missing: {css}");
    assert!(!css.contains("@media (min-width:320px)"), "narrowest width is base, not media: {css}");

    let expected_classes = ["b0", "c0", "d0", "e0", "f0", "r6_0", "r7_0", "r8_0", "r9_0"];
    let mut prev = 0usize;
    for (idx, (&w, cls)) in ws[1..].iter().zip(expected_classes).enumerate() {
        let box_px = (idx + 2) * 100;
        let rule = format!("@media (min-width:{w}px){{.{cls}{{width:{box_px}px}}}}");
        let pos = css.find(&rule).unwrap_or_else(|| panic!("missing {rule} in {css}"));
        assert!(pos > prev, "{rule} out of ascending order in {css}");
        prev = pos;
    }
}

#[test]
fn page_deduplicates_identical_rules_and_unchanged_widths_past_sixth_breakpoint() {
    let ws = [320.0_f32, 400.0, 480.0, 600.0, 768.0, 960.0, 1280.0, 1440.0];
    let scenes: Vec<(f32, Vec<ExportNode>)> = ws
        .iter()
        .enumerate()
        .map(|(k, &w)| {
            // Indices 6 (1280) and 7 (1440) share the exact same declarations, so 1440 emits no @media.
            let step = k.min(6);
            let shared = format!("{}px", 10 + step);
            let unique = format!("{}px", 100 + step);
            (
                w,
                vec![
                    node("0", 0, w, vec![]),
                    node("0.0", 1, w, vec![("padding", shared.clone())]),
                    node("0.1", 1, w, vec![("padding", shared)]),
                    node("0.2", 1, w, vec![("padding", unique)]),
                ],
            )
        })
        .collect();

    let (body, css) = page(&scenes);
    assert_eq!(body.matches("r6_0").count(), 2, "identical siblings should share r6_0: {body}");
    assert_eq!(body.matches("r6_1").count(), 1, "distinct sibling should get r6_1: {body}");
    assert!(!body.contains("r7_"), "unchanged 8th width should not add classes: {body}");
    assert!(
        css.contains("@media (min-width:1280px){.r6_0{padding:16px}.r6_1{padding:106px}}"),
        "7th breakpoint rules should be deduplicated and ordered: {css}",
    );
    assert_eq!(css.matches(".r6_0{").count(), 1, "r6_0 emitted once: {css}");
    assert!(!css.contains("@media (min-width:1440px)"), "unchanged 8th breakpoint omitted: {css}");
}

#[test]
fn page_includes_seventh_breakpoint_in_hidden_nodes_and_img_sizes() {
    let ws = [320.0_f32, 400.0, 480.0, 600.0, 768.0, 960.0, 1280.0];
    let scenes: Vec<(f32, Vec<ExportNode>)> = ws
        .iter()
        .enumerate()
        .map(|(k, &w)| {
            let mut nodes = vec![
                node("0", 0, w, vec![]),
                ExportNode {
                    path: "0.0".into(),
                    depth: 1,
                    tag: "img",
                    attrs: " src=\"a-640.avif\" srcset=\"a-640.avif 640w, a-1280.avif 1280w\"".into(),
                    inner: String::new(),
                    decls: vec![],
                    width: if k == 6 { 640.0 } else { w },
                    text: false,
                },
            ];
            if k < 6 {
                nodes.push(node("0.1", 1, w, vec![("color", "#fff".into())]));
            }
            (w, nodes)
        })
        .collect();

    let (body, css) = page(&scenes);
    assert!(
        body.contains(" sizes=\"(min-width:1280px) 50vw,(min-width:960px) 100vw,"),
        "7th breakpoint missing from img sizes: {body}",
    );
    assert!(body.contains("<div class=\"a0 r6_0\"></div>"), "hidden node class missing: {body}");
    assert!(
        css.ends_with("@media (min-width:1280px){.r6_0{display:none}}"),
        "7th breakpoint hide rule missing: {css}",
    );
}

#[test]
fn class_names_are_unique_valid_css_idents_and_preserve_rule_order() {
    assert_eq!(class_name(0, 0), "a0");
    assert_eq!(class_name(5, 0), "f0");
    assert_eq!(class_name(6, 0), "r6_0");
    assert_eq!(class_name(10, 36), "ra_10");
    assert_eq!(class_name(36, 0), "r10_0");

    let mut seen = HashSet::new();
    for range in 0..45 {
        let mut generated = Vec::with_capacity(45);
        for rule in 0..45 {
            let name = class_name(range, rule);
            assert_ne!(name, "t", "must never collide with reserved text class");
            let bytes = name.as_bytes();
            assert!(bytes.first().is_some_and(u8::is_ascii_lowercase), "invalid CSS ident start: {name}");
            assert!(
                bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_'),
                "invalid CSS ident char: {name}",
            );
            assert!(seen.insert(name.clone()), "duplicate class name {name} at ({range}, {rule})");
            generated.push(name);
        }
        let mut sorted = generated.clone();
        sorted.sort_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b)));
        assert_eq!(sorted, generated, "rule sort order drifted for range {range}");
    }
}

#[test]
fn page_merges_narrow_only_wide_only_and_shared_elements_with_order_and_aria() {
    let narrow = vec![
        ExportNode {
            path: "root".into(),
            depth: 0,
            tag: "main",
            attrs: " id=\"root\"".into(),
            inner: String::new(),
            decls: vec![],
            width: 360.0,
            text: false,
        },
        ExportNode {
            path: "root/menu".into(),
            depth: 1,
            tag: "div",
            attrs: " role=\"button\" aria-label=\"Menu\"".into(),
            inner: "Menu".into(),
            decls: vec![("width", "40px".into())],
            width: 40.0,
            text: false,
        },
        ExportNode {
            path: "root/content".into(),
            depth: 1,
            tag: "section",
            attrs: " id=\"content\"".into(),
            inner: String::new(),
            decls: vec![("flex-grow", "1".into())],
            width: 320.0,
            text: false,
        },
    ];
    let wide = vec![
        ExportNode {
            path: "root".into(),
            depth: 0,
            tag: "main",
            attrs: " id=\"root\"".into(),
            inner: String::new(),
            decls: vec![],
            width: 1000.0,
            text: false,
        },
        ExportNode {
            path: "root/sidebar".into(),
            depth: 1,
            tag: "aside",
            attrs: " id=\"sidebar\" aria-label=\"Sidebar\"".into(),
            inner: String::new(),
            decls: vec![("width", "240px".into())],
            width: 240.0,
            text: false,
        },
        ExportNode {
            path: "root/sidebar/link".into(),
            depth: 2,
            tag: "a",
            attrs: " id=\"docs\" href=\"/docs\"".into(),
            inner: "Docs".into(),
            decls: vec![("color", "#fff".into())],
            width: 200.0,
            text: false,
        },
        ExportNode {
            path: "root/content".into(),
            depth: 1,
            tag: "section",
            attrs: " id=\"content\"".into(),
            inner: String::new(),
            decls: vec![("flex-grow", "2".into())],
            width: 760.0,
            text: false,
        },
    ];

    let (body, css, count) = super::page_with_count(&[(360.0, narrow), (1000.0, wide)]);
    assert_eq!(count, 5);
    assert_eq!(
        body,
        "<main data-rune-static id=\"root\"><div class=\"a0 b0\" role=\"button\" aria-label=\"Menu\">Menu</div><aside class=\"a1 b1\" id=\"sidebar\" aria-label=\"Sidebar\"><a class=\"a1 b2\" id=\"docs\" href=\"/docs\">Docs</a></aside><section class=\"a2 b3\" id=\"content\"></section></main>",
    );
    let tail = css.strip_prefix(super::BASE_CSS).expect("starts with BASE_CSS");
    assert_eq!(
        tail,
        ".a0{width:40px;display:flex}.a1{display:none}.a2{flex-grow:1}@media (min-width:1000px){.b0{display:none}.b1{width:240px;display:flex}.b2{color:#fff;display:flex}.b3{flex-grow:2}}",
    );
}

#[test]
fn page_prepends_inserts_and_appends_wide_only_siblings_in_document_order() {
    let narrow = vec![
        node("root", 0, 360.0, vec![]),
        node("root/header", 1, 360.0, vec![]),
        node("root/footer", 1, 360.0, vec![]),
    ];
    let wide = vec![
        node("root", 0, 1000.0, vec![]),
        ExportNode { inner: "Rail".into(), ..node("root/rail", 1, 80.0, vec![]) },
        node("root/header", 1, 1000.0, vec![]),
        ExportNode { inner: "Aside".into(), ..node("root/aside", 1, 240.0, vec![]) },
        node("root/footer", 1, 1000.0, vec![]),
        ExportNode { inner: "Meta".into(), ..node("root/meta", 1, 120.0, vec![]) },
    ];

    let (body, css) = page(&[(360.0, narrow), (1000.0, wide)]);
    assert_eq!(
        body,
        "<div data-rune-static><div class=\"a0 b0\">Rail</div><div></div><div class=\"a0 b0\">Aside</div><div></div><div class=\"a0 b0\">Meta</div></div>",
    );
    let tail = css.strip_prefix(super::BASE_CSS).expect("starts with BASE_CSS");
    assert_eq!(tail, ".a0{display:none}@media (min-width:1000px){.b0{display:flex}}");
}

#[test]
fn page_preserves_order_and_unique_ids_when_siblings_reorder_or_change_content() {
    let narrow = vec![
        node("root", 0, 360.0, vec![]),
        ExportNode {
            path: "root/a".into(),
            depth: 1,
            tag: "section",
            attrs: " id=\"a\"".into(),
            inner: "A".into(),
            decls: vec![],
            width: 360.0,
            text: false,
        },
        ExportNode {
            path: "root/b".into(),
            depth: 1,
            tag: "section",
            attrs: " id=\"b\"".into(),
            inner: "B".into(),
            decls: vec![],
            width: 360.0,
            text: false,
        },
    ];
    let wide = vec![
        node("root", 0, 1000.0, vec![]),
        ExportNode {
            path: "root/b".into(),
            depth: 1,
            tag: "section",
            attrs: " id=\"b\"".into(),
            inner: "B".into(),
            decls: vec![],
            width: 500.0,
            text: false,
        },
        ExportNode {
            path: "root/a".into(),
            depth: 1,
            tag: "section",
            attrs: " id=\"a\"".into(),
            inner: "A".into(),
            decls: vec![],
            width: 500.0,
            text: false,
        },
    ];

    let (body, css) = page(&[(360.0, narrow), (1000.0, wide)]);
    assert_eq!(body.matches("id=\"a\"").count(), 1, "id=\"a\" must stay unique: {body}");
    assert_eq!(body.matches("id=\"b\"").count(), 1, "id=\"b\" must stay unique: {body}");
    assert_eq!(
        body,
        "<div data-rune-static><section class=\"a0 b0\" id=\"b\">B</section><section id=\"a\">A</section><section class=\"a1 b1\">B</section></div>",
    );
    let tail = css.strip_prefix(super::BASE_CSS).expect("starts with BASE_CSS");
    assert_eq!(
        tail,
        ".a0{display:none}.a1{display:flex}@media (min-width:1000px){.b0{display:flex}.b1{display:none}}",
    );

    // Incompatible text content at the same keyed path splits cleanly without duplicating id.
    let narrow_title = vec![
        node("root", 0, 360.0, vec![]),
        ExportNode {
            path: "root/title".into(),
            depth: 1,
            tag: "h1",
            attrs: " id=\"title\"".into(),
            inner: "Short".into(),
            decls: vec![("display", "block".into())],
            width: 360.0,
            text: true,
        },
    ];
    let wide_title = vec![
        node("root", 0, 1000.0, vec![]),
        ExportNode {
            path: "root/title".into(),
            depth: 1,
            tag: "h1",
            attrs: " id=\"title\"".into(),
            inner: "Expanded Desktop Title".into(),
            decls: vec![("display", "block".into())],
            width: 1000.0,
            text: true,
        },
    ];
    let (title_body, title_css) = page(&[(360.0, narrow_title), (1000.0, wide_title)]);
    assert_eq!(title_body.matches("id=\"title\"").count(), 1, "unique id: {title_body}");
    assert!(title_body.contains("Short") && title_body.contains("Expanded Desktop Title"), "{title_body}");
    assert!(title_css.contains("display:none"), "{title_css}");
}

#[test]
fn page_toggles_middle_breakpoint_only_element_and_empty_narrow_viewport() {
    let scenes = vec![
        (360.0, vec![node("0", 0, 360.0, vec![])]),
        (
            768.0,
            vec![
                node("0", 0, 768.0, vec![]),
                ExportNode {
                    inner: "Tablet".into(),
                    ..node("0.mid", 1, 768.0, vec![("padding", "8px".into())])
                },
            ],
        ),
        (1200.0, vec![node("0", 0, 1200.0, vec![])]),
    ];
    let (body, css) = page(&scenes);
    assert_eq!(body, "<div data-rune-static><div class=\"a0 b0 c0\">Tablet</div></div>");
    let tail = css.strip_prefix(super::BASE_CSS).expect("starts with BASE_CSS");
    assert_eq!(
        tail,
        ".a0{display:none}@media (min-width:768px){.b0{padding:8px;display:flex}}@media (min-width:1200px){.c0{display:none}}",
    );

    let wide_only_root = vec![
        (360.0, vec![]),
        (
            1000.0,
            vec![
                ExportNode {
                    tag: "main",
                    ..node("0", 0, 1000.0, vec![("width", "100%".into())])
                },
                ExportNode {
                    path: "0.c".into(),
                    depth: 1,
                    tag: "p",
                    attrs: "".into(),
                    inner: "Wide".into(),
                    decls: vec![("display", "block".into())],
                    width: 100.0,
                    text: true,
                },
            ],
        ),
    ];
    let (body, css) = page(&wide_only_root);
    assert_eq!(body, "<main data-rune-static class=\"a0 b0\"><p class=\"t a0 b1\">Wide</p></main>");
    let tail = css.strip_prefix(super::BASE_CSS).expect("starts with BASE_CSS");
    assert_eq!(
        tail,
        ".a0{display:none}@media (min-width:1000px){.b0{width:100%;display:flex}.b1{display:block}}",
    );
}

#[test]
fn page_merges_responsive_img_and_hides_wide_only_img_with_block_restore() {
    let narrow = vec![
        node("0", 0, 360.0, vec![]),
        ExportNode {
            path: "0.hero".into(),
            depth: 1,
            tag: "img",
            attrs: " src=\"h.avif\" alt=\"Hero\" width=\"328\" height=\"200\" decoding=\"async\" srcset=\"h-640.avif 640w\" loading=\"lazy\"".into(),
            inner: String::new(),
            decls: vec![],
            width: 328.0,
            text: false,
        },
    ];
    let wide = vec![
        node("0", 0, 1000.0, vec![]),
        ExportNode {
            path: "0.hero".into(),
            depth: 1,
            tag: "img",
            attrs: " src=\"h.avif\" alt=\"Hero\" width=\"500\" height=\"300\" decoding=\"async\" srcset=\"h-640.avif 640w\"".into(),
            inner: String::new(),
            decls: vec![],
            width: 500.0,
            text: false,
        },
        ExportNode {
            path: "0.banner".into(),
            depth: 1,
            tag: "img",
            attrs: " src=\"b.avif\" alt=\"Banner\" width=\"250\" height=\"100\" decoding=\"async\" srcset=\"b-500.avif 500w\"".into(),
            inner: String::new(),
            decls: vec![],
            width: 250.0,
            text: false,
        },
    ];

    let (body, css) = page(&[(360.0, narrow), (1000.0, wide)]);
    assert_eq!(
        body,
        "<div data-rune-static><img src=\"h.avif\" alt=\"Hero\" width=\"328\" height=\"200\" decoding=\"async\" srcset=\"h-640.avif 640w\" sizes=\"(min-width:1000px) 50vw,92vw\"><img class=\"a0 b0\" src=\"b.avif\" alt=\"Banner\" width=\"250\" height=\"100\" decoding=\"async\" srcset=\"b-500.avif 500w\" sizes=\"(min-width:1000px) 25vw,100vw\"></div>",
    );
    assert!(css.contains("[data-rune-static] :where(img){display:block}"), "low-specificity img rule: {css}");
    let tail = css.strip_prefix(super::BASE_CSS).expect("starts with BASE_CSS");
    assert_eq!(tail, ".a0{display:none}@media (min-width:1000px){.b0{display:block}}");
}
