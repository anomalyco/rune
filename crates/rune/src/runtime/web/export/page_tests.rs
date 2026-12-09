use std::collections::HashSet;

use super::{ExportNode, class_name, page};

fn node(path: &str, depth: usize, width: f32, decls: Vec<(&'static str, String)>) -> ExportNode {
    ExportNode {
        path: path.into(),
        depth,
        tag: "div",
        attrs: String::new(),
        inner: String::new(),
        decls,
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
