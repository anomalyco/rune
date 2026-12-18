use rune::{Color, Cx, Env, PillStyle, Runtime, TextStyle, col};

use super::*;
use crate::markdown::render::{estimate_top_block_height, style_estimates_digest};

fn by_key<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn by_path_suffix<S>(rt: &Runtime<S>, suffix: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn close_color(got: [f32; 4], want: Color) -> bool {
    let w = want.premul(1.0);
    got.iter().zip(w).all(|(a, b)| (a - b).abs() < 1e-2)
}

fn rect_instances_with_fill<S>(rt: &Runtime<S>, color: Color) -> Vec<rune::render::Instance> {
    rt.instances
        .iter()
        .copied()
        .filter(|i| i.params[1] == rune::render::KIND_RECT && close_color(i.fill, color))
        .collect()
}

fn border_instances_with_color<S>(rt: &Runtime<S>, color: Color) -> Vec<rune::render::Instance> {
    rt.instances
        .iter()
        .copied()
        .filter(|i| i.params[1] == rune::render::KIND_RECT && i.params[0] > 0.0 && close_color(i.border, color))
        .collect()
}

#[test]
fn css_parity_hooks_defaults_hash_and_sanitization() {
    let base = MarkdownStyle::neutral(true);
    assert_eq!(base.heading_level_colors, [None; 6]);
    assert_eq!(base.heading_rule, [None; 6]);
    assert!(!base.lead_heading_margin);
    assert_eq!(base.list_item_line_height, None);
    assert!(base.linked_code_chip.is_none());

    let c1 = Color { r: 0.9, g: 0.2, b: 0.3, a: 1.0 };
    let c2 = Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 };
    let base_h = hash_of(&base);
    assert_ne!(base_h, hash_of(base.clone().heading_level_color(1, c1)));
    assert_ne!(base_h, hash_of(base.clone().heading_rule(1, c2, 6.0)));
    assert_ne!(base_h, hash_of(base.clone().list_item_line_height(20.0)));
    assert_ne!(base_h, hash_of(base.clone().lead_heading_margin(true)));
    assert_ne!(base_h, hash_of(base.clone().linked_code_chip(c2, 1.5, 4.0)));

    // Clamping and sanitization:
    let clamped = base
        .clone()
        .heading_level_color(0, c1)
        .heading_level_color(9, c2)
        .heading_rule(0, c1, -3.0)
        .heading_rule(9, c2, f32::NAN)
        .linked_code_chip(c1, f32::INFINITY, -2.0);
    assert_eq!(clamped.heading_level_colors[0], Some(c1));
    assert_eq!(clamped.heading_level_colors[5], Some(c2));
    assert_eq!(clamped.heading_level_colors[1..5], [None; 4]);
    assert_eq!(clamped.heading_rule[0], Some((c1, 0.0)));
    assert_eq!(clamped.heading_rule[5], Some((c2, 0.0)));
    assert_eq!(clamped.heading_rule[1..5], [None; 4]);
    let chip = clamped.linked_code_chip.expect("chip set");
    assert_eq!((chip.fill, chip.vpad, chip.radius), (c1, 0.0, 0.0));

    for bad in [0.0, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            base.clone().list_item_line_height(20.0).list_item_line_height(bad).list_item_line_height,
            None,
            "non-positive or non-finite list_item_line_height ({bad}) clears override",
        );
    }

    // Windowed estimate digest updates when layout-affecting hooks change.
    let cfg = Markdown::new("");
    let base_est = style_estimates_digest(&cfg, &base);
    assert_ne!(base_est, style_estimates_digest(&cfg, &base.clone().heading_rule(1, c1, 6.0)));
    assert_ne!(base_est, style_estimates_digest(&cfg, &base.clone().list_item_line_height(18.0)));
    assert_ne!(base_est, style_estimates_digest(&cfg, &base.clone().lead_heading_margin(true)));
}

#[test]
fn heading_level_color_overrides_single_level_and_beats_heading_color() {
    const TEXT: Color = Color { r: 0.85, g: 0.86, b: 0.88, a: 1.0 };
    const MUTED: Color = Color { r: 0.45, g: 0.48, b: 0.52, a: 1.0 };
    const ALL: Color = Color { r: 0.20, g: 0.65, b: 0.90, a: 1.0 };
    const H1: Color = Color { r: 0.95, g: 0.35, b: 0.25, a: 1.0 };
    const H3: Color = Color { r: 0.30, g: 0.85, b: 0.40, a: 1.0 };
    const DOC: &str = "# One\n\n## Two\n\n### Three\n\n#### Four\n\n##### Five\n\n###### Six\n";

    // Setting H3 alone does NOT cascade to H4..H6 (they keep muted).
    let single = MarkdownStyle::neutral(true)
        .text(TEXT)
        .muted(MUTED)
        .heading_level_color(3, H3);
    assert_eq!(single.heading_ink(1), TEXT);
    assert_eq!(single.heading_ink(2), TEXT);
    assert_eq!(single.heading_ink(3), H3);
    assert_eq!(single.heading_ink(4), MUTED);
    assert_eq!(single.heading_ink(5), MUTED);
    assert_eq!(single.heading_ink(6), MUTED);

    // Per-level override wins over heading_color regardless of builder call order.
    let order_a = MarkdownStyle::neutral(true)
        .text(TEXT)
        .muted(MUTED)
        .heading_color(ALL)
        .heading_level_color(1, H1)
        .heading_level_color(3, H3);
    let order_b = MarkdownStyle::neutral(true)
        .text(TEXT)
        .muted(MUTED)
        .heading_level_color(1, H1)
        .heading_level_color(3, H3)
        .heading_color(ALL);

    for style in [order_a, order_b] {
        let mut rt = Runtime::new(
            style,
            |st: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
                col().w(480.0).child(Markdown::new(DOC).render(st).key("md"))
            },
            (480.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);

        assert_eq!(by_key(&rt, "b0").text_color, Some(H1));
        assert_eq!(by_key(&rt, "b1").text_color, Some(ALL));
        assert_eq!(by_key(&rt, "b2").text_color, Some(H3));
        assert_eq!(by_key(&rt, "b3").text_color, Some(ALL));
        assert_eq!(by_key(&rt, "b4").text_color, Some(ALL));
        assert_eq!(by_key(&rt, "b5").text_color, Some(ALL));
    }
}

#[test]
fn heading_rule_adds_bottom_padding_and_1pt_border_on_selected_level_only() {
    const RULE: Color = Color { r: 0.72, g: 0.34, b: 0.88, a: 1.0 };
    const DOC: &str = "# Title\n\n## Subtitle\n\nBody paragraph.\n";
    let base = MarkdownStyle::neutral(true).heading_margin(1, 20.0, 12.0);
    let ruled = base.clone().heading_rule(1, RULE, 8.0);

    let run = |style: MarkdownStyle| {
        let mut rt = Runtime::new(
            style,
            |st: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
                col().w(480.0).child(Markdown::new(DOC).render(st).key("md"))
            },
            (480.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        rt
    };

    let rt_base = run(base.clone());
    let rt_ruled = run(ruled.clone());

    let h1_base = by_key(&rt_base, "b0");
    let h1_ruled = by_key(&rt_ruled, "b0");
    let h2_base = by_key(&rt_base, "b1");
    let h2_ruled = by_key(&rt_ruled, "b1");

    // Accessibility role & level stay on the heading element itself.
    assert_eq!(h1_ruled.role, "heading");
    assert_eq!(h1_ruled.level, Some(1));
    // Height grows by pad (8) + 1 pt rule = 9 pt; H2 is unaffected.
    assert!(
        ((h1_ruled.rect[3] - h1_base.rect[3]) - 9.0).abs() < 0.25,
        "H1 height should grow by 8 + 1 = 9 pt: base={} ruled={}",
        h1_base.rect[3],
        h1_ruled.rect[3],
    );
    assert!(
        (h2_ruled.rect[3] - h2_base.rect[3]).abs() < 0.01,
        "H2 height should be unchanged: base={} ruled={}",
        h2_base.rect[3],
        h2_ruled.rect[3],
    );
    // H2 shifts down by the same 9 pt, preserving heading_margin below the rule.
    assert!(
        ((h2_ruled.rect[1] - h2_base.rect[1]) - 9.0).abs() < 0.25,
        "H2 y should shift down by 9 pt: base={} ruled={}",
        h2_base.rect[1],
        h2_ruled.rect[1],
    );

    assert!(border_instances_with_color(&rt_base, RULE).is_empty());
    let borders = border_instances_with_color(&rt_ruled, RULE);
    assert_eq!(borders.len(), 1, "expected 1 border instance for H1 rule, got {}", borders.len());
    assert!((borders[0].params[0] - 1.0).abs() < 0.05, "rule stroke should be 1 pt, got {}", borders[0].params[0]);

    // Windowed block height estimator accounts for pad + 1 pt too.
    let blocks = parse(DOC);
    let cfg = Markdown::new(DOC);
    let est_base = estimate_top_block_height(&blocks[0], &BlockMap::None, 0.0, false, &cfg, &base);
    let est_ruled = estimate_top_block_height(&blocks[0], &BlockMap::None, 0.0, false, &cfg, &ruled);
    assert!(
        ((est_ruled - est_base) - 9.0).abs() < 0.01,
        "estimate_top_block_height should grow by 9 pt: base={est_base} ruled={est_ruled}",
    );
}

#[test]
fn list_item_line_height_applies_to_list_paragraphs_and_markers_only() {
    const DOC: &str = concat!(
        "A top-level paragraph that wraps across more than one line inside a narrow layout column.\n\n",
        "- A list item paragraph that wraps across more than one line inside the narrow layout column.\n",
        "- Short item\n\n",
        "> A block quote paragraph that wraps across more than one line inside the narrow column.\n",
    );
    let body = TextStyle { size: 14.0, line_height: 22.0, ..MarkdownStyle::neutral(true).body };
    let base = MarkdownStyle::neutral(true).body_font(body);
    let taller = base.clone().list_item_line_height(34.0);
    let tighter = base.clone().list_item_line_height(16.0);

    let run = |style: MarkdownStyle| {
        let mut rt = Runtime::new(
            style,
            |st: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
                col().w(220.0).child(Markdown::new(DOC).render(st).key("md"))
            },
            (220.0, 900.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    let rt_base = run(base.clone());
    let rt_taller = run(taller.clone());
    let rt_tighter = run(tighter.clone());

    // Top-level paragraph and block-quote paragraph are completely unchanged.
    assert!(
        (by_key(&rt_taller, "b0").rect[3] - by_key(&rt_base, "b0").rect[3]).abs() < 0.01,
        "top-level paragraph height must stay unchanged",
    );
    assert!(
        (by_key(&rt_taller, "b2").rect[3] - by_key(&rt_base, "b2").rect[3]).abs() < 0.01,
        "block-quote paragraph height must stay unchanged",
    );

    // Multi-line list item grows with taller line height and shrinks with tighter line height.
    let li0_base = by_path_suffix(&rt_base, "/b1/i0").rect[3];
    let li0_taller = by_path_suffix(&rt_taller, "/b1/i0").rect[3];
    let li0_tighter = by_path_suffix(&rt_tighter, "/b1/i0").rect[3];
    assert!(li0_taller > li0_base + 10.0, "wrapped list item should grow: base={li0_base} taller={li0_taller}");
    assert!(li0_tighter < li0_base - 5.0, "wrapped list item should shrink: base={li0_base} tighter={li0_tighter}");

    // Single-line list item shrinks cleanly to 16 pt (marker does not inflate it back to 22 pt).
    let short_tighter = by_path_suffix(&rt_tighter, "/b1/i1").rect[3];
    assert!(
        (short_tighter - 16.0).abs() < 0.25,
        "single-line list item with 16 pt line height should be 16 pt tall, got {short_tighter}",
    );

    // Windowed estimator reflects list_item_line_height on list blocks, not top-level paragraphs.
    let blocks = parse(DOC);
    let cfg = Markdown::new(DOC);
    assert_eq!(
        estimate_top_block_height(&blocks[0], &BlockMap::None, 0.0, false, &cfg, &base),
        estimate_top_block_height(&blocks[0], &BlockMap::None, 0.0, false, &cfg, &taller),
    );
    assert!(
        estimate_top_block_height(&blocks[1], &BlockMap::None, 0.0, false, &cfg, &taller)
            > estimate_top_block_height(&blocks[1], &BlockMap::None, 0.0, false, &cfg, &base),
    );
}

#[test]
fn lead_heading_margin_keeps_top_margin_for_opening_heading_in_flat_and_windowed_docs() {
    let base = MarkdownStyle::neutral(true).heading_margin(1, 30.0, 10.0).paragraph_margin(18.0, 8.0);
    let kept = base.clone().lead_heading_margin(true);

    let run = |doc: &'static str, style: MarkdownStyle, windowed: bool| {
        let mut rt = Runtime::new(
            (doc, style, windowed),
            |(doc, st, windowed): &(&'static str, MarkdownStyle, bool), _: &mut Cx<(&'static str, MarkdownStyle, bool)>| {
                col().w(480.0).child(Markdown::new(*doc).windowed(*windowed).render(st).key("md"))
            },
            (480.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    // Flat document opening with H1: default y=0, lead_heading_margin(true) y=30.
    let rt_def = run("# Opening\n\nFollowing.\n", base.clone(), false);
    let rt_kept = run("# Opening\n\nFollowing.\n", kept.clone(), false);
    assert!(by_key(&rt_def, "b0").rect[1].abs() < 0.01, "default opening heading starts at y=0");
    assert!(
        (by_key(&rt_kept, "b0").rect[1] - 30.0).abs() < 0.25,
        "lead_heading_margin(true) keeps H1 top margin (30), got {}",
        by_key(&rt_kept, "b0").rect[1],
    );

    // Document opening with a paragraph still starts at y=0.
    let rt_para = run("Opening paragraph.\n\n# Later heading\n", kept.clone(), false);
    assert!(
        by_key(&rt_para, "b0").rect[1].abs() < 0.01,
        "opening paragraph keeps y=0 even with lead_heading_margin(true), got {}",
        by_key(&rt_para, "b0").rect[1],
    );

    // Heading opening a block quote stays aligned with the quote top (y=0 inside quote).
    let rt_quote = run("> # Quoted heading\n", kept.clone(), false);
    let q = by_key(&rt_quote, "b0");
    let qh = by_path_suffix(&rt_quote, "/b0/#1/b0");
    assert!(
        (qh.rect[1] - q.rect[1]).abs() < 0.25,
        "heading opening a quote stays aligned with quote top: quote={} heading={}",
        q.rect[1],
        qh.rect[1],
    );

    // Windowed document (> 32 top-level blocks) opening with H1 matches flat behaviour.
    let long_doc: &'static str = Box::leak(
        std::iter::once("# Opening\n\n")
            .chain((0..36).map(|_| "Paragraph line.\n\n"))
            .collect::<String>()
            .into_boxed_str(),
    );
    let rt_win_def = run(long_doc, base, true);
    let rt_win_kept = run(long_doc, kept, true);
    let win_def_h1 = rt_win_def.elements().into_iter().find(|e| e.role == "heading").expect("windowed default H1");
    let win_kept_h1 = rt_win_kept.elements().into_iter().find(|e| e.role == "heading").expect("windowed kept H1");
    assert!(win_def_h1.rect[1].abs() < 0.01, "windowed default opening heading starts at y=0");
    assert!(
        (win_kept_h1.rect[1] - 30.0).abs() < 0.25,
        "windowed lead_heading_margin(true) keeps H1 top margin (30), got {}",
        win_kept_h1.rect[1],
    );
}

#[test]
fn linked_code_chip_paints_behind_code_links_in_prose_and_tables_and_respects_pills_and_highlights() {
    const LINK_INK: Color = Color { r: 0.20, g: 0.72, b: 0.96, a: 1.0 };
    const CHIP_FILL: Color = Color { r: 0.14, g: 0.36, b: 0.58, a: 0.65 };
    const PILL_FILL: Color = Color { r: 0.80, g: 0.30, b: 0.45, a: 0.85 };
    const HL_FILL: Color = Color { r: 0.95, g: 0.82, b: 0.18, a: 0.75 };
    const DOC: &str = concat!(
        "Open `src/lib.rs` and `plain_code` and [`wrapped`](https://example.com) and `pill.rs`.\n\n",
        "| File | Note |\n|---|---|\n| `table.rs` | `plain_cell` |\n",
    );

    let run = |style: MarkdownStyle, with_pill: bool, with_find: bool| {
        let mut rt = Runtime::new(
            (style, with_pill, with_find),
            |(st, with_pill, with_find): &(MarkdownStyle, bool, bool), _: &mut Cx<(MarkdownStyle, bool, bool)>| {
                let mut md = Markdown::new(DOC).code_link(LINK_INK, |code| {
                    code.ends_with(".rs").then(|| format!("file://{code}"))
                });
                if *with_pill {
                    md = md.link_pill(|url| {
                        (url == "file://pill.rs").then(|| (PillStyle::new().bg(PILL_FILL).radius(999.0), None))
                    });
                }
                if *with_find {
                    let ranges = find(DOC, "lib.rs", Case::Sensitive);
                    md = md.highlights(ranges.into_iter().map(|r| (r, Highlight::new().bg(HL_FILL))));
                }
                col().w(560.0).child(md.render(st).key("md"))
            },
            (560.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        rt
    };

    let base = MarkdownStyle::neutral(true).inline_code_pad(4.0);
    let with_chip = base.clone().linked_code_chip(CHIP_FILL, 2.5, 6.0);
    let taller_chip = base.clone().linked_code_chip(CHIP_FILL, 0.5, 6.0);

    // Default: no linked_code_chip drawn.
    let rt_def = run(base, false, false);
    assert!(rect_instances_with_fill(&rt_def, CHIP_FILL).is_empty());

    // Configured: paints chip behind `src/lib.rs`, `pill.rs`, and `table.rs` (3 total), not `plain_code`, `wrapped`, or `plain_cell`.
    let rt_chip = run(with_chip.clone(), false, false);
    let chips = rect_instances_with_fill(&rt_chip, CHIP_FILL);
    assert_eq!(chips.len(), 3, "expected 3 linked code chips (2 in prose + 1 in table), got {}", chips.len());
    for chip in &chips {
        assert!(
            (chip.radii[0] - 6.0).abs() < 0.1,
            "chip radius should be 6 pt, got {:?}",
            chip.radii,
        );
    }

    // vpad controls vertical chip height (2.5 vs 0.5 -> ~4 pt taller).
    let rt_tight = run(taller_chip, false, false);
    let tight_chips = rect_instances_with_fill(&rt_tight, CHIP_FILL);
    assert_eq!(tight_chips.len(), 3);
    assert!(
        chips[0].rect[3] - tight_chips[0].rect[3] >= 3.0,
        "vpad 2.5 should produce taller chip than vpad 0.5: {} vs {}",
        chips[0].rect[3],
        tight_chips[0].rect[3],
    );

    // A code_link rendered via Markdown::link_pill skips linked_code_chip (leaving 2 chips + 1 pill).
    let rt_pill = run(with_chip.clone(), true, false);
    assert_eq!(rect_instances_with_fill(&rt_pill, CHIP_FILL).len(), 2);
    assert_eq!(rect_instances_with_fill(&rt_pill, PILL_FILL).len(), 1);

    // Find highlights paint after (on top of) linked_code_chip.
    let rt_find = run(with_chip, false, true);
    let chip_pos = rt_find
        .instances
        .iter()
        .position(|i| i.params[1] == rune::render::KIND_RECT && close_color(i.fill, CHIP_FILL))
        .expect("linked code chip painted");
    let hl_pos = rt_find
        .instances
        .iter()
        .position(|i| i.params[1] == rune::render::KIND_RECT && close_color(i.fill, HL_FILL))
        .expect("find highlight painted");
    assert!(chip_pos < hl_pos, "find highlight must paint on top of linked_code_chip: chip={chip_pos} hl={hl_pos}");
}
