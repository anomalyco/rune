use std::hash::{BuildHasher, RandomState};

use rune::{Color, Cx, Env, Runtime, TextHighlight, col, oklch, oklcha, text};

use crate::{FindHighlightColors, Kit, PaletteSeed};

fn sample_kits() -> Vec<(&'static str, Kit)> {
    let mut custom_dark = Kit::neutral(true);
    custom_dark.c.warning.icon = oklch(0.78, 0.14, 62.0);
    let mut blend_dark = Kit::neutral(true);
    blend_dark.blend_over = Some(blend_dark.c.bg_base);
    let mut blend_light = Kit::neutral(false);
    blend_light.blend_over = Some(blend_light.c.bg_base);
    let seed_dark = Kit::from_palette(PaletteSeed {
        bg: Color { r: 0.04, g: 0.04, b: 0.05, a: 1.0 },
        fg: Color { r: 0.93, g: 0.93, b: 0.94, a: 1.0 },
        accent: Color { r: 0.25, g: 0.55, b: 0.95, a: 1.0 },
    });
    let seed_light = Kit::from_palette(PaletteSeed {
        bg: Color { r: 0.98, g: 0.98, b: 0.99, a: 1.0 },
        fg: Color { r: 0.10, g: 0.10, b: 0.12, a: 1.0 },
        accent: Color { r: 0.15, g: 0.40, b: 0.85, a: 1.0 },
    });
    vec![
        ("neutral-light", Kit::neutral(false)),
        ("neutral-dark", Kit::neutral(true)),
        ("neutral-light-hc", Kit::neutral(false).increased_contrast()),
        ("neutral-dark-hc", Kit::neutral(true).increased_contrast()),
        ("blend-light", blend_light),
        ("blend-dark", blend_dark),
        ("custom-warn-dark", custom_dark),
        ("seed-light", seed_light),
        ("seed-dark", seed_dark),
    ]
}

#[test]
fn kit_find_highlight_colors_match_theme_formulas() {
    for (name, k) in sample_kits() {
        let colors = k.find_highlight_colors();
        assert_eq!(colors, FindHighlightColors::from_kit(&k), "{name}");
        assert_eq!(colors.fg, None, "{name}: standard fg");
        assert_eq!(colors.ring, None, "{name}: standard ring");
        assert_eq!(colors.current_fg, None, "{name}: current fg");
        if k.dark {
            assert_eq!(colors.bg, k.alpha(k.c.warning.icon, 0.24), "{name}: dark bg");
            assert_eq!(colors.current_bg, k.alpha(k.c.warning.icon, 0.40), "{name}: dark current_bg");
            assert_eq!(colors.current_ring, Some((k.c.warning.icon, 1.0)), "{name}: dark current_ring");
        } else {
            assert_eq!(colors.bg, oklcha(0.86, 0.15, 85.0, 0.42), "{name}: light bg");
            assert_eq!(colors.current_bg, oklcha(0.82, 0.17, 75.0, 0.58), "{name}: light current_bg");
            assert_eq!(colors.current_ring, Some((oklch(0.66, 0.16, 70.0), 1.0)), "{name}: light current_ring");
        }
        assert!(colors.current_bg.a > colors.bg.a, "{name}: active match bg must be stronger than inactive");
    }
}

#[test]
fn highlight_constructors_apply_inactive_active_and_custom_paint() {
    for (name, k) in sample_kits() {
        let colors = k.find_highlight_colors();
        let inactive = k.find_highlight(3..9, false);
        assert_eq!(inactive, colors.highlight(3..9, false), "{name}");
        assert_eq!(inactive, colors.match_highlight(3..9), "{name}");
        assert_eq!(inactive, TextHighlight::new(3..9, colors.bg).mark(true), "{name}");

        let active = k.find_highlight(12..18, true);
        assert_eq!(active, colors.highlight(12..18, true), "{name}");
        assert_eq!(active, colors.current_highlight(12..18), "{name}");
        let (ring_c, ring_w) = colors.current_ring.unwrap_or((Color::TRANSPARENT, 0.0));
        assert_eq!(active, TextHighlight::new(12..18, colors.current_bg).mark(true).ring(ring_c, ring_w), "{name}");
        assert_ne!(inactive.bg, active.bg, "{name}: inactive and active bg differ");
        assert_ne!(inactive.ring, active.ring, "{name}: inactive has no ring, active has ring");
    }

    let ink = oklch(0.2, 0.02, 240.0);
    let edge = oklch(0.7, 0.15, 45.0);
    let custom = FindHighlightColors {
        bg: oklcha(0.9, 0.1, 90.0, 0.3),
        fg: Some(ink),
        ring: Some((edge, 1.5)),
        current_bg: oklcha(0.8, 0.15, 60.0, 0.6),
        current_fg: Some(Color::WHITE),
        current_ring: Some((edge, 2.0)),
    };
    let m = custom.match_highlight(1..4);
    assert_eq!(m.fg, Some(ink));
    assert_eq!(m.ring, Some((edge, 1.5)));
    let c = custom.current_highlight(5..8);
    assert_eq!(c.fg, Some(Color::WHITE));
    assert_eq!(c.ring, Some((edge, 2.0)));

    for bad_w in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut bad = custom;
        bad.ring = Some((edge, bad_w));
        assert_eq!(bad.match_highlight(0..2).ring, None, "width {bad_w:?} must be dropped");
    }
}

#[test]
fn find_highlight_colors_hash_normalizes_negative_zero_and_detects_changes() {
    let s = RandomState::new();
    let dark = Kit::neutral(true).find_highlight_colors();
    let light = Kit::neutral(false).find_highlight_colors();
    assert_eq!(s.hash_one(dark), s.hash_one(Kit::neutral(true).find_highlight_colors()));
    assert_ne!(s.hash_one(dark), s.hash_one(light));

    let pos_zero = FindHighlightColors { ring: Some((Color::WHITE, 0.0)), ..dark };
    let neg_zero = FindHighlightColors { ring: Some((Color::WHITE, -0.0)), ..dark };
    assert_eq!(pos_zero, neg_zero);
    assert_eq!(s.hash_one(pos_zero), s.hash_one(neg_zero));

    let wider = FindHighlightColors { current_ring: dark.current_ring.map(|(c, w)| (c, w + 0.5)), ..dark };
    assert_ne!(s.hash_one(dark), s.hash_one(wider));
}

#[test]
fn plain_text_renders_inactive_and_active_find_highlight_quads() {
    for dark in [false, true] {
        let kit = Kit::neutral(dark);
        let colors = kit.find_highlight_colors();
        let mut rt = Runtime::new(
            kit,
            |k: &Kit, _: &mut Cx<Kit>| {
                col().w(400.0).child(
                    text("alpha beta alpha")
                        .font(k.ty.body)
                        .color(k.c.text_base)
                        .text_highlights([
                            k.find_highlight(0..5, false),
                            k.find_highlight(11..16, true),
                        ]),
                )
            },
            (400.0, 120.0),
            Env::new(dark, 1.0),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        let rects: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_RECT).collect();
        assert_eq!(rects.len(), 2, "dark={dark}: expected two highlight quads");
        assert_eq!(rects[0].fill, colors.bg.premul(1.0), "dark={dark}: inactive fill");
        assert_eq!(rects[0].params[0], 0.0, "dark={dark}: inactive has no ring");
        let (ring_c, ring_w) = colors.current_ring.unwrap_or((Color::TRANSPARENT, 0.0));
        assert_eq!(rects[1].fill, colors.current_bg.premul(1.0), "dark={dark}: active fill");
        assert_eq!(rects[1].border, ring_c.premul(1.0), "dark={dark}: active ring color");
        assert_eq!(rects[1].params[0], ring_w, "dark={dark}: active ring width");
    }
}

#[cfg(feature = "markdown")]
#[test]
fn exact_token_parity_with_markdown_style_across_themes_and_overrides() {
    use crate::MarkdownStyle;

    for (name, k) in sample_kits() {
        let style = MarkdownStyle::from_kit(&k);
        assert_eq!(k.find_highlight_colors(), style.find_highlight_colors(), "{name}");
    }

    let custom_bg = oklcha(0.75, 0.12, 140.0, 0.35);
    let custom_fg = oklch(0.18, 0.03, 140.0);
    let custom_ring = Some((oklch(0.55, 0.14, 140.0), 1.25));
    let custom_cur_bg = oklcha(0.68, 0.18, 30.0, 0.55);
    let custom_cur_fg = Color::WHITE;
    let custom_cur_ring = Some((oklch(0.62, 0.19, 30.0), 2.0));

    let overridden = MarkdownStyle::neutral(true)
        .highlight_bg(custom_bg)
        .highlight_fg(Some(custom_fg))
        .highlight_ring(custom_ring)
        .highlight_current_bg(custom_cur_bg)
        .highlight_current_fg(Some(custom_cur_fg))
        .highlight_current_ring(custom_cur_ring);

    assert_eq!(
        overridden.find_highlight_colors(),
        FindHighlightColors {
            bg: custom_bg,
            fg: Some(custom_fg),
            ring: custom_ring,
            current_bg: custom_cur_bg,
            current_fg: Some(custom_cur_fg),
            current_ring: custom_cur_ring,
        }
    );
}

#[cfg(feature = "markdown")]
#[test]
fn plain_text_and_markdown_emit_identical_highlight_quads_in_light_and_dark() {
    use crate::markdown::Highlight;
    use crate::{Markdown, MarkdownStyle};

    #[derive(Clone, Debug, PartialEq)]
    struct QuadPaint {
        fill: [u32; 4],
        border: [u32; 4],
        border_w: u32,
        radii: [u32; 4],
    }

    let collect_rect_paints = |rt: &Runtime<Kit>| -> Vec<QuadPaint> {
        rt.instances
            .iter()
            .filter(|i| i.params[1] == rune::render::KIND_RECT)
            .map(|i| QuadPaint {
                fill: i.fill.map(f32::to_bits),
                border: i.border.map(f32::to_bits),
                border_w: i.params[0].to_bits(),
                radii: i.radii.map(f32::to_bits),
            })
            .collect()
    };

    const SAMPLE: &str = "alpha beta alpha";

    for dark in [false, true] {
        for srgb_blend in [true, false] {
            let mut kit = Kit::neutral(dark);
            if !srgb_blend {
                kit.blend_over = Some(kit.c.bg_base);
            }

            let mut plain_rt = Runtime::new(
                kit.clone(),
                |k: &Kit, _: &mut Cx<Kit>| {
                    let hl = [
                        k.find_highlight(0..5, false).key("m0"),
                        k.find_highlight(11..16, true).key("m1"),
                    ];
                    col().w(400.0).child(
                        text(SAMPLE)
                            .font(k.ty.body)
                            .color(k.c.text_base)
                            .text_highlights(hl),
                    )
                },
                (400.0, 120.0),
                Env::new(dark, 1.0),
            );
            plain_rt.set_srgb_blend(srgb_blend);
            plain_rt.frame(0.0);

            let mut md_rt = Runtime::new(
                kit.clone(),
                |k: &Kit, _: &mut Cx<Kit>| {
                    let style = MarkdownStyle::from_kit(k);
                    col().w(400.0).child(
                        Markdown::new(SAMPLE)
                            .highlights([
                                (0..5, Highlight::new().key("m0")),
                                (11..16, Highlight::current().key("m1")),
                            ])
                            .render(&style),
                    )
                },
                (400.0, 120.0),
                Env::new(dark, 1.0),
            );
            md_rt.set_srgb_blend(srgb_blend);
            md_rt.frame(0.0);

            let plain_quads = collect_rect_paints(&plain_rt);
            let md_quads = collect_rect_paints(&md_rt);
            assert_eq!(plain_quads.len(), 2, "dark={dark} srgb={srgb_blend}: expected inactive + active rect");
            assert_eq!(
                plain_quads, md_quads,
                "dark={dark} srgb={srgb_blend}: plain TextHighlight quads must match Markdown quads bit-for-bit"
            );
            assert_ne!(
                plain_quads[0], plain_quads[1],
                "dark={dark} srgb={srgb_blend}: inactive and active match quads must differ"
            );
        }
    }
}
