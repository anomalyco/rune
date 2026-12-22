use rune::runtime::ElementInfo;
use rune::{Color, Cx, Env, Pixels, Runtime, col};

use super::super::*;

/// A two-column table that fits inside a 600 pt prose measure.
const NARROW_TABLE: &str = concat!(
    "| Who | Role |\n",
    "|---|---|\n",
    "| Ada | Writer |\n",
);

/// A ten-column table whose every column's longest word is ~170 pt, so even at the 120 pt
/// minimum each column needs its padding and the narrowest total (1,400 pt) overflows 1,200.
const MEGA_TABLE: &str = concat!(
    "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
    "|---|---|---|---|---|---|---|---|---|---|\n",
    "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
);

fn run_table(src: &str, style: MarkdownStyle, width: f32, scroll_wide: bool) -> Runtime<(String, MarkdownStyle, f32, bool)> {
    let mut rt = Runtime::new(
        (src.to_owned(), style, width, scroll_wide),
        |(doc, st, w, sw): &(String, MarkdownStyle, f32, bool), _: &mut Cx<(String, MarkdownStyle, f32, bool)>| {
            col().w_full().child(col().w(*w).child(Markdown::new(doc.as_str()).scroll_wide(*sw).render(st).key("md")))
        },
        (width.max(400.0), 800.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt
}

fn find_by_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn rect_of<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
        .rect
}

fn table_cards<S>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.elements()
        .into_iter()
        .filter(|e| e.role == "table")
        .map(|e| e.rect)
        .collect()
}

fn edge_fades<S>(rt: &Runtime<S>, edge: usize) -> Vec<f32> {
    let nodes = rt.spatial_nodes();
    rt.instances
        .iter()
        .map(|i| {
            let mut w = rune::render::unpack_fade(i.fade).0[edge];
            let mut sid = usize::from(i.spatial_id());
            for _ in 0..4 {
                let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() else { break };
                w = w.max(rune::render::unpack_fade(sn.fade).0[edge]);
                sid = ((sn.meta >> 8) & 0xFF) as usize;
            }
            w
        })
        .filter(|w| *w > 0.0)
        .collect()
}

fn right_fades<S>(rt: &Runtime<S>) -> Vec<f32> { edge_fades(rt, 2) }

fn solid_pixels(w: u32, h: u32) -> Pixels {
    let px = Pixels::new();
    px.set(w, h, vec![255; (w * h * 4) as usize]);
    px
}

/// Evaluates circular rounded-rect clip coverage at window device-pixel centre `p` against
/// `clip` (`[x0, y0, x1, y1]`) and per-corner radii `[tl, tr, br, bl]`, matching `CLIP_WGSL`.
fn rounded_clip_alpha(p: [f32; 2], clip: [f32; 4], radii: [f32; 4]) -> f32 {
    if p[0] < clip[0] || p[0] > clip[2] || p[1] < clip[1] || p[1] > clip[3] {
        return 0.0;
    }
    let half = [0.5 * (clip[2] - clip[0]), 0.5 * (clip[3] - clip[1])];
    let center = [0.5 * (clip[0] + clip[2]), 0.5 * (clip[1] + clip[3])];
    let rel = [p[0] - center[0], p[1] - center[1]];
    let r = match (rel[0] >= 0.0, rel[1] >= 0.0) {
        (false, false) => radii[0],
        (true, false) => radii[1],
        (true, true) => radii[2],
        (false, true) => radii[3],
    }
    .abs()
    .min(half[0].min(half[1]));
    let q = [rel[0].abs() - half[0] + r, rel[1].abs() - half[1] + r];
    let outside = (q[0].max(0.0).hypot(q[1].max(0.0))) + q[0].max(q[1]).min(0.0) - r;
    (0.5 - outside).clamp(0.0, 1.0)
}

#[test]
fn wide_table_card_keeps_body_card_stationary_and_unmasked_across_themes_and_scroll() {
    for dark in [true, false] {
        let k = crate::Kit::neutral(dark);
        let style = MarkdownStyle::from_kit(&k)
            .table_card(&k)
            .text_width(600.0)
            .table_scroll_bar(k.c.border_muted, k.c.border_strong);
        let mut rt = run_table(MEGA_TABLE, style.clone(), 600.0, true);
        let raised: Vec<_> = k.shadow_layers(&k.elevation.raised).collect();

        // Zero added bottom height compared to the same table without `table_scroll_bar`.
        let no_bar = MarkdownStyle::from_kit(&k).table_card(&k).text_width(600.0);
        let rt_no_bar = run_table(MEGA_TABLE, no_bar, 600.0, true);
        let decor0 = table_cards(&rt)[0];
        let decor_bare = table_cards(&rt_no_bar)[0];
        assert!((decor0[3] - decor_bare[3]).abs() < 0.01, "dark={dark}: overlay bar adds 0 pt bottom height: {decor0:?} vs {decor_bare:?}");

        let th0 = rect_of(&rt, "th");
        let tb0 = find_by_suffix(&rt, "/tb");
        assert_eq!((tb0.radius, tb0.fill), (4.0, k.c.bg_base), "dark={dark}: raised inner card uses bg_base and 4pt corners");
        assert_eq!(rt.presented_pose("tb").unwrap().shadows(), &raised[..], "dark={dark}: inner card keeps raised shadow");
        assert!((tb0.rect[0] - (decor0[0] + 2.0)).abs() < 0.02, "dark={dark}: left inset 2pt");
        assert!((tb0.rect[1] - (th0[1] + th0[3])).abs() < 0.02, "dark={dark}: starts right below header");
        assert!((decor0[0] + decor0[2] - (tb0.rect[0] + tb0.rect[2]) - 2.0).abs() < 0.02, "dark={dark}: right inset 2pt");
        assert!((decor0[1] + decor0[3] - (tb0.rect[1] + tb0.rect[3]) - 2.0).abs() < 0.02, "dark={dark}: bottom inset 2pt (0pt strip)");

        // The stationary `tb` rect instance never carries a horizontal edge fade, so `bg_base` never
        // fades out to reveal `decor`'s `layer_01` fill underneath.
        let want_bg = k.c.bg_base.premul(1.0);
        let tb_unmasked = |rt: &Runtime<(String, MarkdownStyle, f32, bool)>| {
            let inst = rt.instances.iter().find(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && i.fill.iter().zip(want_bg).all(|(a, b)| (a - b).abs() < 1e-3)
                    && (i.rect[0] - tb0.rect[0]).abs() < 0.5
                    && (i.rect[1] - tb0.rect[1]).abs() < 0.5
                    && (i.rect[2] - tb0.rect[2]).abs() < 0.5
            }).expect("stationary tb KIND_RECT instance present");
            assert_eq!(rune::render::unpack_fade(inst.fade).0, [0.0; 4], "stationary tb fill must never be edge-faded");
            assert_eq!(inst.radii, [4.0; 4], "stationary tb keeps all four 4pt corners");
        };
        tb_unmasked(&rt);
        assert!(!right_fades(&rt).is_empty(), "dark={dark}: overflowing cell ink/rows fade at right edge");

        // Scroll partway sideways: `tb` stays put while `th` and `r0` move left and both edges fade.
        rt.wheel_xy(300.0, tb0.rect[1] + 10.0, -240.0, 0.0);
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        let tb_mid = rect_of(&rt, "tb");
        let th_mid = rect_of(&rt, "th");
        assert_eq!(tb_mid, tb0.rect, "dark={dark}: stationary inner card rect never scrolls");
        assert!(th_mid[0] < th0[0] - 100.0, "dark={dark}: rows scrolled left inside viewport");
        tb_unmasked(&rt);
        let left_fades = edge_fades(&rt, 0);
        assert!(!left_fades.is_empty() && !right_fades(&rt).is_empty(), "dark={dark}: both edges fade mid-scroll");

        // Scroll all the way to the right end: `tb` still stays put, right edge becomes hard.
        rt.wheel_xy(300.0, tb0.rect[1] + 10.0, -4000.0, 0.0);
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert_eq!(rect_of(&rt, "tb"), tb0.rect, "dark={dark}: inner card still stationary at right end");
        tb_unmasked(&rt);
        assert!(right_fades(&rt).is_empty(), "dark={dark}: right edge is hard at the end");
    }
}

#[test]
fn wide_table_card_aligns_wrapped_header_clips_hover_streams_and_overlays_bar_without_blocking_clicks() {
    let k = crate::Kit::neutral(true);
    let hover = Color { r: 0.2, g: 0.5, b: 0.9, a: 0.5 };
    let wrapped_src = concat!(
        "| Multi line wrapped heading [docs](https://example.com/a) | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "|---|---|---|---|---|\n",
        "| first row | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "| last row | Pneumonoultramicroscopic | [bottom-link](https://example.com/bottom) | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
    );

    type WrapApp = (String, MarkdownStyle, bool, Vec<String>);
    fn wrap_view((doc, st, stream, _): &WrapApp, _: &mut Cx<WrapApp>) -> El {
        col().w_full().child(
            col().w(480.0).child(
                Markdown::new(doc.as_str())
                    .streaming(*stream)
                    .scroll_wide(true)
                    .on_link(|app: &mut WrapApp, url| app.3.push(url.to_owned()))
                    .render(st)
                    .key("md"),
            ),
        )
    }

    for (scale, streaming) in [(1.0f32, false), (2.0, false), (2.0, true)] {
        let style = MarkdownStyle::from_kit(&k)
            .table_card(&k)
            .table_cell_padding(12.0, 2.0)
            .text_width(480.0)
            .link_icons(14.0, 4.0)
            .table_row_hover(Some(hover))
            .table_scroll_bar(k.c.border_muted, k.c.border_strong);
        let mut rt = Runtime::new(
            (wrapped_src.to_owned(), style, streaming, Vec::new()),
            wrap_view,
            (520.0, 600.0),
            Env::new(true, scale),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);

        let th = rect_of(&rt, "th");
        let tb = rect_of(&rt, "tb");
        assert!(th[3] > 40.0, "scale={scale}: header wrapped onto multiple lines: {th:?}");
        assert!(
            (tb[1] - (th[1] + th[3])).abs() < 0.01,
            "scale={scale} streaming={streaming}: stationary tb starts cleanly below wrapped header: tb={tb:?} th={th:?}"
        );

        if !streaming {
            let bar_opacity = |rt: &Runtime<WrapApp>| find_by_suffix(rt, "/scroll-bar").opacity;
            assert_eq!(bar_opacity(&rt), 0.0, "scale={scale}: overlay bar hidden at rest");

            let r1 = rect_of(&rt, "r1");
            rt.pointer_move(r1[0] + 24.0, r1[1] + r1[3] * 0.5);
            for _ in 0..20 { rt.frame(1.0 / 60.0); }
            assert!(bar_opacity(&rt) > 0.9, "scale={scale}: overlay bar reveals on table hover");

            let want = hover.premul(1.0);
            let nodes = rt.spatial_nodes();
            let (r1_idx, r1_hover) = rt
                .instances
                .iter()
                .enumerate()
                .find(|(_, i)| {
                    let oy = nodes.get(usize::from(i.spatial_id())).map_or(0.0, |n| n.offset[1]);
                    i.kind() == Some(rune::render::Kind::Rect)
                        && i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)
                        && ((i.rect[1] + oy) - r1[1] * scale).abs() < 2.0
                })
                .expect("hovered last row paints overlay");
            let mut clip_r = rune::render::unpack_clip_radii(r1_hover.fade[3]);
            if clip_r == [0.0; 4] {
                let mut layers = Vec::new();
                for inst in &rt.instances[..r1_idx] {
                    if inst.kind() == Some(rune::render::Kind::Layer) {
                        layers.push(inst);
                    } else if inst.kind() == Some(rune::render::Kind::LayerEnd) {
                        layers.pop();
                    }
                }
                if let Some(radii) = layers
                    .iter()
                    .rev()
                    .map(|l| rune::render::unpack_clip_radii(l.fade[3]))
                    .find(|&r| r != [0.0; 4])
                {
                    clip_r = radii;
                }
            }
            assert!((clip_r[2] - 4.0 * scale).abs() < 0.01 && (clip_r[3] - 4.0 * scale).abs() < 0.01, "bottom hover corners clip to 4pt: {clip_r:?}");

            let (lx, ly) = rt.find("https://example.com/bottom").expect("bottom-row link present");
            rt.pointer_move(lx, ly);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(lx, ly);
            rt.pointer_up(lx, ly);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.3.as_slice(), ["https://example.com/bottom"], "scale={scale}: bottom-row link click not swallowed by overlay bar");

            let slot = find_by_suffix(&rt, "/thumb-slot").rect;
            let (tx, ty) = (slot[0] + slot[2] * 0.5, slot[1] + slot[3] * 0.5);
            rt.pointer_move(tx, ty);
            rt.pointer_down(tx, ty);
            rt.pointer_move(tx + 80.0, ty);
            rt.pointer_up(tx + 80.0, ty);
            rt.frame(1.0 / 60.0);
            assert!(rect_of(&rt, "th")[0] < th[0] - 40.0, "scale={scale}: dragging overlay thumb scrolls rows");
            assert_eq!(rect_of(&rt, "tb"), tb, "scale={scale}: stationary tb never moves during thumb drag");
        }
    }

    let fit_style = MarkdownStyle::from_kit(&k).table_card(&k).text_width(600.0).table_scroll_bar(k.c.border_muted, k.c.border_strong);
    let rt_fit = run_table(NARROW_TABLE, fit_style, 600.0, true);
    assert!(!rt_fit.elements().iter().any(|e| e.key.as_deref() == Some("scroll-bar")), "fitting card table mounts no scroll bar");
    assert!(right_fades(&rt_fit).is_empty(), "fitting card table has hard edges");
    assert_eq!(rect_of(&rt_fit, "tb"), rect_of(&rt_fit, "tbc"));

    let flat_style = MarkdownStyle::neutral(true).table_outline(None).text_width(600.0);
    let rt_flat = run_table(MEGA_TABLE, flat_style, 600.0, true);
    assert!(!rt_flat.elements().iter().any(|e| e.key.as_deref() == Some("tb")), "borderless table emits no tb card");
    assert!(rt_flat.elements().iter().any(|e| e.key.as_deref() == Some("s-end")), "borderless table keeps bottom rule");
}

#[test]
fn header_seam_matches_laid_out_boundary_across_emoji_bidi_link_icons_and_scales() {
    let k = crate::Kit::neutral(true);
    let small_emoji = solid_pixels(24, 24);
    let wide_emoji = solid_pixels(160, 20);
    let favicon = solid_pixels(16, 16);

    // 1. Custom emoji shortcodes: `:very_long_emoji_shortcode_identifier_name:` would wrap to 2-3 lines
    // if measured as raw text, whereas the 1.2em picture stays on 1 line; `:wide_banner:` expands a
    // short shortcode into a wide inline picture that wraps.
    let emoji_overflow = concat!(
        "| Status :very_long_emoji_shortcode_identifier_name: | Banner :wide_banner: ok | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "|---|---|---|---|---|\n",
        "| green | ready | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
    );
    let emoji_fit = concat!(
        "| Status :very_long_emoji_shortcode_identifier_name: | Banner :wide_banner: ok |\n",
        "|---|---|\n",
        "| green | ready |\n",
    );

    // 2. Bidi isolation + external link icons + GitHub mark + custom favicon at wrap thresholds.
    let bidi_links = concat!(
        "| العنوان `pkg/mod.rs` https://example.com/path | Go to [alpha-beta](https://example.com/docs) and [gh](https://github.com/org/repo) | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "|---|---|---|---|\n",
        "| صف أول | تفاصيل | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
    );

    type SeamApp = (String, MarkdownStyle, f32, Pixels, Pixels, Pixels);
    fn seam_view((doc, st, col_w, small, wide, fav): &SeamApp, _: &mut Cx<SeamApp>) -> El {
        let (small, wide, fav) = (small.clone(), wide.clone(), fav.clone());
        col().w_full().child(col().w(*col_w).child(
            Markdown::new(doc.as_str())
                .scroll_wide(true)
                .emoji(move |name| match name {
                    "very_long_emoji_shortcode_identifier_name" => Some(small.clone()),
                    "wide_banner" => Some(wide.clone()),
                    _ => None,
                })
                .link_favicon(move |url| url.contains("example.com/docs").then(|| fav.clone()))
                .render(st)
                .key("md"),
        ))
    }

    for scale in [1.0f32, 1.5, 2.0] {
        // Check both overflowing (`emoji_overflow`, `bidi_links` at narrow widths) and fitting (`emoji_fit` at 640pt),
        // sweeping `text_width` right through link-icon pill wrap thresholds.
        for (doc, widths) in [
            (emoji_overflow, &[420.0f32, 520.0][..]),
            (emoji_fit, &[320.0f32, 640.0][..]),
            (bidi_links, &[360.0f32, 410.0, 440.0, 470.0, 760.0][..]),
        ] {
            for &w in widths {
                let style = MarkdownStyle::from_kit(&k)
                    .table_card(&k)
                    .text_width(w)
                    .link_icons(14.0, 4.0);
                let mut rt = Runtime::new(
                    (doc.to_owned(), style, w, small_emoji.clone(), wide_emoji.clone(), favicon.clone()),
                    seam_view,
                    (w + 40.0, 600.0),
                    Env::new(true, scale),
                );
                rt.frame(0.0);

                let (th, tb, tbc) = (rect_of(&rt, "th"), rect_of(&rt, "tb"), rect_of(&rt, "tbc"));
                assert!(
                    (tb[1] - (th[1] + th[3])).abs() < 1e-3 && (tb[1] - tbc[1]).abs() < 1e-3 && (tb[3] - tbc[3]).abs() < 1e-3,
                    "scale={scale} w={w}: stationary tb must match exact laid-out tbc vertical span: th={th:?} tb={tb:?} tbc={tbc:?}"
                );
            }
        }
    }
}

#[cfg(all(feature = "math", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn header_seam_matches_laid_out_boundary_before_and_after_resolved_math() {
    let _font_guard = crate::math::font_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let k = crate::Kit::neutral(true);
    let raw_tall = "$$\\frac{\\sum_{i=1}^{n} x_i}{1 + \\frac{a}{b}}$$";
    let raw_wide = "$x_1 + x_2 + x_3 + x_4 + x_5 + x_6$";
    let math_overflow = format!(
        "| Metric {raw_tall} | Formula {raw_wide} | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n|---|---|---|---|---|\n| 1 | 2 | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n"
    );
    let math_fit = format!(
        "| Metric {raw_tall} | Formula {raw_wide} |\n|---|---|\n| 1 | 2 |\n"
    );

    let base_style = MarkdownStyle::from_kit(&k).table_card(&k);
    let font_size = base_style.table_font.unwrap_or(base_style.body).size * (1.1 / 1.21);

    // First verify pending raw-TeX seam before the formula is rasterized, then resolve it live.
    let raw_live = "$$\\frac{\\frac{a}{b}}{\\frac{c}{d}}$$";
    let live_doc = format!("| Live {raw_live} | Pneumonoultramicroscopic |\n|---|---|\n| 1 | Pneumonoultramicroscopic |\n");
    let mut rt_live = Runtime::new(
        (live_doc, base_style.clone().text_width(480.0)),
        |(d, st): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>| {
            col().w_full().child(col().w(480.0).child(Markdown::new(d.as_str()).scroll_wide(true).render(st).key("md")))
        },
        (520.0, 600.0),
        Env::new(true, 1.5),
    );
    rt_live.frame(0.0);
    let (th_p, tb_p) = (rect_of(&rt_live, "th"), rect_of(&rt_live, "tb"));
    assert!((tb_p[1] - (th_p[1] + th_p[3])).abs() < 1e-3, "pending math seam matches: {th_p:?} vs {tb_p:?}");
    crate::math::warm_inline_for_test(raw_live, font_size, base_style.table_head_text, base_style.math_scale);
    rt_live.invalidate();
    rt_live.frame(1.0 / 60.0);
    let (th_r, tb_r) = (rect_of(&rt_live, "th"), rect_of(&rt_live, "tb"));
    assert!(
        th_r[3] > th_p[3] + 0.5 && (tb_r[1] - (th_r[1] + th_r[3])).abs() < 1e-3,
        "resolved math grew header and kept seam exact: pending={th_p:?}/{tb_p:?} resolved={th_r:?}/{tb_r:?}"
    );

    // Warm KaTeX bitmaps for the exact header font size & ink so `with_math` resolves them to `InlineImage`s.
    crate::math::warm_inline_for_test(raw_tall, font_size, base_style.table_head_text, base_style.math_scale);
    crate::math::warm_inline_for_test(raw_wide, font_size, base_style.table_head_text, base_style.math_scale);

    for scale in [1.0f32, 1.5, 2.0] {
        for (doc, w) in [(&math_overflow, 480.0f32), (&math_fit, 640.0f32)] {
            let style = base_style.clone().text_width(w);
            let mut rt = Runtime::new(
                (doc.clone(), style, w),
                |(d, st, col_w): &(String, MarkdownStyle, f32), _: &mut Cx<(String, MarkdownStyle, f32)>| {
                    col().w_full().child(col().w(*col_w).child(Markdown::new(d.as_str()).scroll_wide(true).render(st).key("md")))
                },
                (w + 40.0, 600.0),
                Env::new(true, scale),
            );
            rt.frame(0.0);

            let (th, tb, tbc) = (rect_of(&rt, "th"), rect_of(&rt, "tb"), rect_of(&rt, "tbc"));
            // Display fraction grows header row past a plain 32pt single-line header.
            assert!(th[3] > 32.5, "scale={scale} w={w}: resolved display fraction grew header height: {th:?}");
            assert!(
                (tb[1] - (th[1] + th[3])).abs() < 1e-3 && (tb[1] - tbc[1]).abs() < 1e-3 && (tb[3] - tbc[3]).abs() < 1e-3,
                "scale={scale} w={w}: stationary tb matches resolved math header seam: th={th:?} tb={tb:?} tbc={tbc:?}"
            );
        }
    }
    crate::math::hibernate_worker_for_test();
}

#[test]
fn row_zero_hover_clips_to_stationary_rounded_top_corners_after_sideways_scroll() {
    let k = crate::Kit::neutral(true);
    let hover = Color { r: 0.25, g: 0.55, b: 0.95, a: 0.6 };
    let want = hover.premul(1.0);
    let rtl_wide = concat!(
        "| الاستسقاءالمجهريالطويلجداجدا | الاستسقاءالمجهريالطويلجداجدا | الاستسقاءالمجهريالطويلجداجدا | الاستسقاءالمجهريالطويلجداجدا | الاستسقاءالمجهريالطويلجداجدا | الاستسقاءالمجهريالطويلجداجدا | الاستسقاءالمجهريالطويلجداجدا | الاستسقاءالمجهريالطويلجداجدا |\n",
        "|---|---|---|---|---|---|---|---|\n",
        "| البياناتالأولىالطويلةجداجدا | البياناتالأولىالطويلةجداجدا | البياناتالأولىالطويلةجداجدا | البياناتالأولىالطويلةجداجدا | البياناتالأولىالطويلةجداجدا | البياناتالأولىالطويلةجداجدا | البياناتالأولىالطويلةجداجدا | البياناتالأولىالطويلةجداجدا |\n",
        "| البياناتالثانيةالطويلةجداجدا | البياناتالثانيةالطويلةجداجدا | البياناتالثانيةالطويلةجداجدا | البياناتالثانيةالطويلةجداجدا | البياناتالثانيةالطويلةجداجدا | البياناتالثانيةالطويلةجداجدا | البياناتالثانيةالطويلةجداجدا | البياناتالثانيةالطويلةجداجدا |\n",
    );

    for (label, doc, scroll_dx) in [("ltr", MEGA_TABLE, -137.5f32), ("rtl", rtl_wide, 137.5f32)] {
        for scale in [1.0f32, 1.5, 2.0] {
            let style = MarkdownStyle::from_kit(&k)
                .table_card(&k)
                .text_width(500.0)
                .table_fade(0.0)
                .table_row_hover(Some(hover));
            let mut rt = Runtime::new(
                (doc.to_owned(), style),
                |(d, st): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>| {
                    col().w_full().child(col().w(500.0).child(Markdown::new(d.as_str()).scroll_wide(true).render(st).key("md")))
                },
                (540.0, 600.0),
                Env::new(true, scale),
            );
            rt.set_srgb_blend(false);
            rt.frame(0.0);

            let tb0 = rect_of(&rt, "tb");
            let r0_start = rect_of(&rt, "r0");

            for step in ["start", "mid-scroll", "end-scroll"] {
                match step {
                    "start" => {}
                    "mid-scroll" => {
                        rt.wheel_xy(250.0, tb0[1] + 12.0, scroll_dx, 0.0);
                        for _ in 0..30 { rt.frame(1.0 / 60.0); }
                    }
                    "end-scroll" => {
                        rt.wheel_xy(250.0, tb0[1] + 12.0, scroll_dx * 20.0, 0.0);
                        for _ in 0..30 { rt.frame(1.0 / 60.0); }
                    }
                    _ => unreachable!(),
                }

                let tb = rect_of(&rt, "tb");
                let r0 = rect_of(&rt, "r0");
                assert_eq!(tb, tb0, "{label} scale={scale} {step}: tb stays stationary");
                if step == "mid-scroll" {
                    assert!(
                        (r0[0] - r0_start[0]).abs() > 80.0,
                        "{label} scale={scale}: r0 scrolled sideways ({r0:?} vs {r0_start:?})"
                    );
                }

                // Hover `row 0` near the middle of the visible card.
                rt.pointer_move(tb[0] + tb[2] * 0.5, r0[1] + r0[3] * 0.5);
                for _ in 0..20 { rt.frame(1.0 / 60.0); }
                assert_eq!(rt.paint_keep_mismatches(), 0, "{label} scale={scale} {step}: PaintKeep self-check clean");

                let nodes = rt.spatial_nodes();
                let r0_hover = rt.instances.iter().find(|i| {
                    let oy = nodes.get(usize::from(i.spatial_id())).map_or(0.0, |n| n.offset[1]);
                    i.kind() == Some(rune::render::Kind::Rect)
                        && i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)
                        && ((i.rect[1] + oy) - r0[1] * scale).abs() < 2.0
                }).unwrap_or_else(|| panic!("{label} scale={scale} {step}: missing r0 hover KIND_RECT"));
                let off = nodes.get(usize::from(r0_hover.spatial_id())).map_or([0.0; 2], |n| n.offset);
                let hover_clip = [
                    r0_hover.clip[0] + off[0],
                    r0_hover.clip[1] + off[1],
                    r0_hover.clip[2] + off[0],
                    r0_hover.clip[3] + off[1],
                ];

                let want_clip = [
                    tb[0] * scale,
                    tb[1] * scale,
                    (tb[0] + tb[2]) * scale,
                    (tb[1] + tb[3]) * scale,
                ];
                for (got, exp) in hover_clip.iter().zip(want_clip) {
                    assert!(
                        (got - exp).abs() < 0.5,
                        "{label} scale={scale} {step}: r0 hover clip {hover_clip:?} must stay on stationary tb {want_clip:?} (r0={r0:?})"
                    );
                }
                let radii = rune::render::unpack_clip_radii(r0_hover.fade[3]);
                for &cr in &radii {
                    assert!(
                        (cr - 4.0 * scale).abs() < 0.01,
                        "{label} scale={scale} {step}: r0 hover clip radii {radii:?} must round all four corners to 4pt"
                    );
                }

                // Exterior pixels just inside the bounding box's top-left and top-right corners lie
                // strictly outside the 4 pt corner arc (`hypot(3.5, 3.5) > 4.0`) and must be 0.0 alpha.
                let tl_out = [want_clip[0] + 0.5, want_clip[1] + 0.5];
                let tr_out = [want_clip[2] - 0.5, want_clip[1] + 0.5];
                let mid_in = [(want_clip[0] + want_clip[2]) * 0.5, want_clip[1] + 4.0 * scale];
                assert_eq!(
                    rounded_clip_alpha(tl_out, hover_clip, radii),
                    0.0,
                    "{label} scale={scale} {step}: top-left exterior corner pixel leaked hover fill"
                );
                assert_eq!(
                    rounded_clip_alpha(tr_out, hover_clip, radii),
                    0.0,
                    "{label} scale={scale} {step}: top-right exterior corner pixel leaked hover fill"
                );
                assert_eq!(
                    rounded_clip_alpha(mid_in, hover_clip, radii),
                    1.0,
                    "{label} scale={scale} {step}: interior row-0 pixel remains unclipped"
                );
            }
        }
    }
}