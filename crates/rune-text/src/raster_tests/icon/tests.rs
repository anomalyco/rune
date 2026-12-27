use crate::icon::*;
use rune_svg::{Cap, Fill, Join, Point, Transform};
use crate::{IconKind, TextSystem};

fn centre(body: &'static str) -> u8 {
    let icon = Box::leak(Box::new(Icon { name: "t", view: 16.0, body }));
    icon_coverage(icon, 32)[16 * 32 + 16]
}

/// Weighted vertical and horizontal centroid of coverage in a `px × px` mask.
fn centroid(cov: &[u8], px: u32) -> (f32, f32) {
    let (mut sx, mut sy, mut sum) = (0.0f64, 0.0f64, 0.0f64);
    for y in 0..px {
        for x in 0..px {
            let a = cov[(y * px + x) as usize] as f64;
            sx += (x as f64 + 0.5) * a;
            sy += (y as f64 + 0.5) * a;
            sum += a;
        }
    }
    assert!(sum > 0.0, "expected non-empty coverage");
    ((sx / sum) as f32, (sy / sum) as f32)
}

#[test]
fn opacity_scales_an_elements_coverage() {
    assert_eq!(centre(r#"<circle cx="8" cy="8" r="6" fill="currentColor"/>"#), 255);
    let half = centre(r#"<circle cx="8" cy="8" r="6" fill="currentColor" opacity=".5"/>"#);
    assert!((126..=129).contains(&half), "opacity .5 is half coverage, got {half}");
    let fill = centre(r#"<circle cx="8" cy="8" r="6" fill="currentColor" fill-opacity="0.25"/>"#);
    assert!((62..=65).contains(&fill), "fill-opacity, got {fill}");
    let both = centre(r#"<circle cx="8" cy="8" r="6" fill="currentColor" opacity=".5" fill-opacity=".5"/>"#);
    assert!((62..=65).contains(&both), "they multiply, got {both}");
}

#[test]
fn stroke_opacity_leaves_the_fill_alone() {
    let body = r#"<rect x="0" y="0" width="16" height="16" fill="currentColor" stroke="currentColor" stroke-width="2" stroke-opacity=".3"/>"#;
    assert_eq!(centre(body), 255);
}

/// Issue #2551 repro: a wide 737×665 viewBox fits the width and centres vertically, matching
/// Chromium's default `preserveAspectRatio="xMidYMid meet"` (and the manual `translate(0 36)`
/// workaround on a square 737 box).
#[test]
fn wide_737x665_viewbox_centres_vertically_like_svg_xmidymid_meet() {
    static MARK: Icon = Icon::svg(
        "mark",
        r#"<svg viewBox="0 0 737 665"><rect x="0" y="0" width="737" height="665" fill="currentColor"/></svg>"#,
    );
    static LITERAL_MARK: Icon = Icon {
        name: "mark-lit",
        view: 737.0,
        body: r#"<svg viewBox="0 0 737 665"><rect x="0" y="0" width="737" height="665" fill="currentColor"/></svg>"#,
    };
    static MANUAL_WORKAROUND: Icon = Icon {
        name: "mark-manual",
        view: 737.0,
        body: r#"<g transform="translate(0 36)"><rect x="0" y="0" width="737" height="665" fill="currentColor"/></g>"#,
    };
    assert_eq!(MARK.view_box(), Some([0.0, 0.0, 737.0, 665.0]));
    for px in [16u32, 32] {
        let cov = icon_coverage(&MARK, px);
        let lit = icon_coverage(&LITERAL_MARK, px);
        let manual = icon_coverage(&MANUAL_WORKAROUND, px);
        assert_eq!(cov, lit, "Icon::svg and struct literal must match at {px}px");
        assert_eq!(cov, manual, "non-square viewBox must match exact xMidYMid meet offset at {px}px");
        let (cx, cy) = centroid(&cov, px);
        let mid = px as f32 * 0.5;
        assert!((cx - mid).abs() < 0.01, "x centroid {cx} != {mid} at {px}px");
        assert!((cy - mid).abs() < 0.01, "y centroid {cy} != {mid} at {px}px");
    }
}

#[test]
fn wide_and_tall_viewboxes_letterbox_symmetrically() {
    static WIDE: Icon = Icon::svg(
        "wide",
        r#"<svg viewBox="0 0 200 100"><rect x="0" y="0" width="200" height="100" fill="currentColor"/></svg>"#,
    );
    let wcov = icon_coverage(&WIDE, 32);
    for y in 0..32u32 {
        let expected = if (8..24).contains(&y) { 255 } else { 0 };
        for x in 0..32u32 {
            assert_eq!(wcov[(y * 32 + x) as usize], expected, "wide ({x},{y})");
        }
    }

    static TALL: Icon = Icon::svg(
        "tall",
        r#"<svg viewBox="0 0 100 200"><rect x="0" y="0" width="100" height="200" fill="currentColor"/></svg>"#,
    );
    let tcov = icon_coverage(&TALL, 32);
    for y in 0..32u32 {
        for x in 0..32u32 {
            let expected = if (8..24).contains(&x) { 255 } else { 0 };
            assert_eq!(tcov[(y * 32 + x) as usize], expected, "tall ({x},{y})");
        }
    }
}

#[test]
fn non_zero_origin_viewbox_translates_and_centres() {
    static SHIFTED_WIDE: Icon = Icon::svg(
        "shifted-wide",
        r#"<svg viewBox="10 -20 40 20"><rect x="10" y="-20" width="40" height="20" fill="currentColor"/></svg>"#,
    );
    assert_eq!(SHIFTED_WIDE.view_box(), Some([10.0, -20.0, 40.0, 20.0]));
    let cov = icon_coverage(&SHIFTED_WIDE, 32);
    for y in 0..32u32 {
        let expected = if (8..24).contains(&y) { 255 } else { 0 };
        for x in 0..32u32 {
            assert_eq!(cov[(y * 32 + x) as usize], expected, "shifted wide ({x},{y})");
        }
    }

    static SHIFTED_TALL: Icon = Icon::svg(
        "shifted-tall",
        r#"<svg viewBox="-50 100 50 100"><rect x="-50" y="100" width="50" height="100" fill="currentColor"/></svg>"#,
    );
    let tcov = icon_coverage(&SHIFTED_TALL, 32);
    for y in 0..32u32 {
        for x in 0..32u32 {
            let expected = if (8..24).contains(&x) { 255 } else { 0 };
            assert_eq!(tcov[(y * 32 + x) as usize], expected, "shifted tall ({x},{y})");
        }
    }
}

#[test]
fn square_icon_regression_is_bit_identical() {
    static FRAGMENT: Icon = Icon {
        name: "sq-frag",
        view: 24.0,
        body: r#"<path d="M4 6h16M4 12h16M4 18h10" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
    };
    static WRAPPED: Icon = Icon::svg(
        "sq-svg",
        r#"<svg viewBox="0 0 24 24"><path d="M4 6h16M4 12h16M4 18h10" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>"#,
    );
    static NO_VB: Icon = Icon {
        name: "sq-no-vb",
        view: 24.0,
        body: r#"<svg fill="none"><path d="M4 6h16M4 12h16M4 18h10" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>"#,
    };
    assert_eq!(FRAGMENT.view_box(), Some([0.0, 0.0, 24.0, 24.0]));
    assert_eq!(WRAPPED.view_box(), Some([0.0, 0.0, 24.0, 24.0]));
    assert_eq!(NO_VB.view_box(), Some([0.0, 0.0, 24.0, 24.0]));
    for px in [16u32, 20, 32] {
        let a = icon_coverage(&FRAGMENT, px);
        assert_eq!(a, icon_coverage(&WRAPPED, px), "wrapped square differs at {px}px");
        assert_eq!(a, icon_coverage(&NO_VB, px), "svg without viewBox differs at {px}px");
    }
}

#[test]
fn viewbox_syntax_variants_and_rejection() {
    let variants = [
        r#"<svg viewBox="0,0,200,100"><rect width="200" height="100" fill="currentColor"/></svg>"#,
        r#"<svg viewBox="0, 0, 200, 100"><rect width="200" height="100" fill="currentColor"/></svg>"#,
        "<svg viewBox = '  0\t0\n200 , 100  '><rect width='200' height='100' fill='currentColor'/></svg>",
        r#"<?xml version="1.0"?><!-- comment --><svg viewBox="0 0 200 100"><rect width="200" height="100" fill="currentColor"/></svg><!-- tail -->"#,
        r#"<svg viewBox="0 0 200 100"><svg viewBox="0 0 10 10"><rect width="200" height="100" fill="currentColor"/></svg></svg>"#,
    ];
    let expected = icon_coverage(
        &Icon::svg("ref", r#"<svg viewBox="0 0 200 100"><rect width="200" height="100" fill="currentColor"/></svg>"#),
        32,
    );
    for body in variants {
        let icon = Icon::svg("v", body);
        assert_eq!(icon.view_box(), Some([0.0, 0.0, 200.0, 100.0]), "failed for {body}");
        assert_eq!(icon_coverage(&icon, 32), expected, "coverage mismatch for {body}");
    }

    // Sibling element after </svg>: not a single root <svg>, so falls back to `icon.view`.
    let siblings = Icon {
        name: "sib",
        view: 24.0,
        body: r#"<svg viewBox="0 0 200 100"><rect width="10" height="10"/></svg><rect width="24" height="24"/>"#,
    };
    assert_eq!(siblings.view_box(), Some([0.0, 0.0, 24.0, 24.0]));

    // Trusted icons may use coordinate-space viewBoxes wider or taller than 4096 units.
    static BIG: Icon = Icon::svg(
        "big",
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4584.79 757.79"><rect width="4584.79" height="757.79"/></svg>"#,
    );
    assert_eq!(BIG.view_box(), Some([0.0, 0.0, 4584.79, 757.79]));
    assert_eq!(OwnedIcon::svg("big", BIG.body).view_box(), Some([0.0, 0.0, 4584.79, 757.79]));
    assert!(icon_coverage(&BIG, 64).iter().any(|&c| c > 0));
    assert!(Icon::from_restricted_svg("big", BIG.body).is_err());

    // Malformed, zero, negative, or non-finite viewBoxes disable rendering rather than falling back.
    for bad in [
        r#"<svg viewBox="0 0 0 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16 0"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 -16 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16 16 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16 16,"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0,,0 16 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 NaN 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 inf 16"><rect width="16" height="16"/></svg>"#,
    ] {
        let icon = Icon { name: "bad", view: 16.0, body: bad };
        assert_eq!(icon.view_box(), None, "expected None for {bad}");
        assert!(icon_coverage(&icon, 16).iter().all(|&c| c == 0), "expected blank for {bad}");
    }
}

#[test]
fn animated_mono_icon_honours_non_square_and_non_zero_origin_viewbox() {
    static ANIM_WIDE: Icon = Icon::svg(
        "anim-wide",
        r#"<svg viewBox="10 -20 40 20"><rect x="10" y="-20" width="40" height="20" fill="currentColor"><animate attributeName="opacity" values="1;0.5;1" dur="1s" repeatCount="indefinite"/></rect></svg>"#,
    );
    let mut text = TextSystem::default();
    assert_eq!(text.icon_kind(&ANIM_WIDE), IconKind::AnimatedMono);

    // Reduced-motion resting frame (`icon_coverage` -> `render_rest_coverage`) centres cleanly.
    let rest = icon_coverage(&ANIM_WIDE, 32);
    for y in 0..32u32 {
        let expected = if (8..24).contains(&y) { 255 } else { 0 };
        for x in 0..32u32 {
            assert_eq!(rest[(y * 32 + x) as usize], expected, "anim rest ({x},{y})");
        }
    }

    // Live animated atlas tile at t = 0 matches the resting coverage texel-for-texel.
    let anim_q = text
        .animated_icon_quad(&ANIM_WIDE, (32, 32.0), [0.0, 0.0], Facing::Upright, 0.0, 0.0, 1)
        .expect("animated quad");
    let static_q = text.icon_quad(&ANIM_WIDE, 32, [0.0, 0.0]).expect("static quad");
    assert_eq!(anim_q.quad.rect, static_q.rect);

    // Animated icon with invalid viewBox is rejected and draws nothing.
    static ANIM_BAD: Icon = Icon {
        name: "anim-bad",
        view: 16.0,
        body: r#"<svg viewBox="0 0 0 16"><rect width="16" height="16"><animate attributeName="opacity" values="1;0" dur="1s" repeatCount="indefinite"/></rect></svg>"#,
    };
    assert_eq!(text.icon_kind(&ANIM_BAD), IconKind::Mono);
    assert!(icon_coverage(&ANIM_BAD, 16).iter().all(|&c| c == 0));
}

#[test]
fn mirrored_non_square_icon_stays_centred() {
    // Asymmetric tall viewBox: left half filled, right half empty.
    static ASYM_TALL: Icon = Icon::svg(
        "asym-tall",
        r#"<svg viewBox="0 0 100 200"><rect x="0" y="0" width="50" height="200" fill="currentColor"/></svg>"#,
    );
    let mut text = TextSystem::default();
    assert!(text.icon_quad_facing(&ASYM_TALL, 32, [0.0, 0.0], Facing::Upright).is_some());
    assert!(text.icon_quad_facing(&ASYM_TALL, 32, [0.0, 0.0], Facing::Mirrored).is_some());

    // Upright occupies x in 8..16; mirrored reverses each 32px row, so it occupies x in 16..24.
    let mut mirrored = icon_coverage(&ASYM_TALL, 32);
    mirrored.as_chunks_mut::<32>().0.iter_mut().for_each(|row| row.reverse());
    for y in 0..32u32 {
        for x in 0..32u32 {
            let expected = if (16..24).contains(&x) { 255 } else { 0 };
            assert_eq!(mirrored[(y * 32 + x) as usize], expected, "mirrored ({x},{y})");
        }
    }
}

#[cfg(feature = "svg")]
#[test]
fn color_icon_honours_non_square_and_non_zero_origin_viewbox_in_square_canvas() {
    use rune_core::color::Color;

    // Include explicit non-square width/height on the outer <svg> to ensure color_icon still
    // produces a square 32×32 canvas centred with xMidYMid meet (never stretched!).
    static WIDE_COLOR: Icon = Icon::svg(
        "wide-color",
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="737" height="665" viewBox="10 -20 40 20"><rect x="10" y="-20" width="40" height="20" fill="#ff0000"/></svg>"##,
    );
    static TALL_COLOR: Icon = Icon::svg(
        "tall-color",
        r##"<svg width="100" height="200" viewBox="0 0 100 200"><rect x="0" y="0" width="100" height="200" fill="#00ff00"/></svg>"##,
    );
    static BAD_COLOR: Icon = Icon {
        name: "bad-color",
        view: 16.0,
        body: r##"<svg viewBox="0 0 0 16"><rect width="16" height="16" fill="#ff0000"/></svg>"##,
    };

    let mut text = TextSystem::default();
    assert_eq!(text.icon_kind(&WIDE_COLOR), IconKind::Color);

    for one in [false, true] {
        let pixels = text.color_icon(&WIDE_COLOR, 32, Color::WHITE, one).expect("wide color pixels");
        assert_eq!(pixels.size(), (32, 32), "color_icon must stay square (one={one})");
        let alpha: Vec<u8> = pixels
            .with_rgba(|w, h, b| {
                assert_eq!((w, h), (32, 32));
                b.as_chunks::<4>().0.iter().map(|px| px[3]).collect()
            })
            .expect("rgba frame");
        for y in 0..32u32 {
            let expected = if (8..24).contains(&y) { 255 } else { 0 };
            for x in 0..32u32 {
                assert_eq!(alpha[(y * 32 + x) as usize], expected, "wide color (one={one}) at ({x},{y})");
            }
        }
    }

    let tall = text.color_icon(&TALL_COLOR, 32, Color::WHITE, false).expect("tall color pixels");
    assert_eq!(tall.size(), (32, 32), "tall color_icon must stay square");
    let talpha: Vec<u8> = tall
        .with_rgba(|w, h, b| {
            assert_eq!((w, h), (32, 32));
            b.as_chunks::<4>().0.iter().map(|px| px[3]).collect()
        })
        .expect("rgba frame");
    for y in 0..32u32 {
        for x in 0..32u32 {
            let expected = if (8..24).contains(&x) { 255 } else { 0 };
            assert_eq!(talpha[(y * 32 + x) as usize], expected, "tall color at ({x},{y})");
        }
    }

    assert!(text.color_icon(&BAD_COLOR, 32, Color::WHITE, false).is_none());
}

#[test]
fn an_impossible_canvas_asks_for_no_coverage() {
    static ICON: Icon = Icon { name: "box", view: 16.0, body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"# };
    assert!(icon_coverage(&ICON, u32::MAX).is_empty(), "a canvas no page holds draws nothing");
    assert!(icon_coverage(&ICON, 65_536).is_empty(), "a 65_536-pixel canvas is not allocated");
    assert!(icon_coverage_scaled(&ICON, u32::MAX, 1.0).is_empty());
    assert!(icon_coverage(&ICON, 0).is_empty());
}

#[test]
fn an_impossible_canvas_is_unplaced_not_an_overflow() {
    static ICON: Icon = Icon { name: "box", view: 16.0, body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"# };
    let mut text = TextSystem::default();
    assert!(text.icon_quad(&ICON, u32::MAX, [0.0, 0.0]).is_none());
}

#[test]
fn mono_icon_skips_text_nodes_doctype_comments_pis_and_cdata() {
    static PLAIN: Icon = Icon::svg(
        "plain",
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" fill="currentColor"/></svg>"#,
    );
    let expected = icon_coverage(&PLAIN, 16);
    assert_eq!(expected.iter().filter(|&&c| c > 128).count(), 256);

    let full_square_cases = [
        // Exact #4501 reproducer cases:
        (
            "title",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><title>Logo</title><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        (
            "desc",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><desc>Logo</desc><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        (
            "empty-title",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><title></title><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        (
            "title-last",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" fill="currentColor"/><title>Logo</title></svg>"#,
        ),
        (
            "doctype-public",
            r#"<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        // Simple, SYSTEM, quoted delimiters, empty subset, and internal-subset DOCTYPE variants:
        (
            "doctype-simple",
            r#"<!DOCTYPE svg><svg viewBox="0 0 16 16"><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        (
            "doctype-system",
            r#"<!DOCTYPE svg SYSTEM "svg11.dtd"><svg viewBox="0 0 16 16"><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        (
            "doctype-quoted-delims",
            r#"<!DOCTYPE svg PUBLIC "a>b[c" 'd>e]f'><svg viewBox="0 0 16 16"><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        (
            "doctype-empty-subset",
            r#"<!DOCTYPE svg []><svg viewBox="0 0 16 16"><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        (
            "doctype-internal-subset",
            concat!(
                "<?xml version=\"1.0\"?>\n",
                "<!-- lead > comment -->\n",
                "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\" [\n",
                "  <!ENTITY ns_svg \"http://www.w3.org/2000/svg\">\n",
                "  <!ENTITY tricky \"a > b ] <rect/> 日本語\">\n",
                "  <!-- ]> comment inside subset -->\n",
                "  <?pi ]> target?>\n",
                "  <!ATTLIST svg data-k CDATA \"x>y\">\n",
                "] >\n",
                "<svg viewBox=\"0 0 16 16\"><title>Logo</title><rect width=\"16\" height=\"16\" fill=\"currentColor\"/></svg>",
            ),
        ),
        // UTF-8 BOM + prolog + non-ASCII text and attributes:
        (
            "bom-and-utf8",
            "\u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\"?><!DOCTYPE svg><svg viewBox=\"0 0 16 16\"><title>日本語ロゴ 🎨 — café</title><desc>résumé</desc><rect aria-label=\"héllo > 世界\" width=\"16\" height=\"16\" fill=\"currentColor\"/></svg>",
        ),
        // Text nodes before, between, and after shapes:
        (
            "text-between-shapes",
            r#"<svg viewBox="0 0 16 16">lead<rect width="8" height="16" fill="currentColor"/>between<rect x="8" width="8" height="16" fill="currentColor"/>tail</svg>"#,
        ),
        // Raw `>` inside text nodes and `<style>`:
        (
            "raw-gt-in-text",
            r#"<svg viewBox="0 0 16 16"><title>A > B</title><style>g > rect { fill: none; }</style><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        // Self-closing `<title/>`, inherited `<g>` paint, and `<title>` child inside a shape:
        (
            "title-in-group-and-shape",
            r#"<svg viewBox="0 0 16 16"><title/><g fill="currentColor"><title>Group</title><rect width="8" height="16"><title>Left</title></rect><rect x="8" width="8" height="16"/></g></svg>"#,
        ),
        // Comments (empty and containing `>`/`<rect/>`), PIs containing `>`, and CDATA containing `</svg>`:
        (
            "comments-pi-cdata",
            r#"<!----><!-- a > b <rect/> --><?pi x="1>2"?><svg viewBox="0 0 16 16"><style><![CDATA[g > path { fill: currentColor; } /* </svg> */]]></style><title><![CDATA[]]><![CDATA[<b>Logo</b>]]></title><rect width="16" height="16" fill="currentColor"/></svg><!-- tail > -->"#,
        ),
        // `>` and `/>` inside single- and double-quoted attributes:
        (
            "gt-in-quoted-attrs",
            r#"<svg viewBox="0 0 16 16"><g data-a="x > y />" data-b='m > n'><rect aria-label="1>0" width="16" height="16" fill="currentColor"/></g></svg>"#,
        ),
        // Non-rendering `<metadata>`, `<script>`, and `<foreignObject>` before shape:
        (
            "non-rendering-metadata",
            r#"<svg viewBox="0 0 16 16"><metadata><rdf:RDF><dc:title>My Icon</dc:title></rdf:RDF></metadata><script>if (a > b) {}</script><foreignObject><div>txt</div></foreignObject><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        // Non-ASCII element name skipped cleanly without panicking on UTF-8 boundaries:
        (
            "utf8-tag-name",
            r#"<svg viewBox="0 0 16 16"><日本語>テキスト</日本語><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
        // Stray unescaped `< ` in `<title>` text does not swallow `</title>`:
        (
            "stray-lt-in-title",
            r#"<svg viewBox="0 0 16 16"><title>a < b</title><rect width="16" height="16" fill="currentColor"/></svg>"#,
        ),
    ];

    for (name, body) in full_square_cases {
        let icon = Icon::svg(name, body);
        assert_eq!(icon.view_box(), Some([0.0, 0.0, 16.0, 16.0]), "view_box failed for {name}");
        assert_eq!(icon_coverage(&icon, 16), expected, "coverage mismatch for {name}");
    }

    // Shapes nested inside `<metadata>`, `<script>`, `<foreignObject>`, comments, or CDATA must NOT paint.
    let blank_cases = [
        r#"<svg viewBox="0 0 16 16"><metadata><rect width="16" height="16" fill="currentColor"/></metadata></svg>"#,
        r#"<svg viewBox="0 0 16 16"><script><rect width="16" height="16" fill="currentColor"/></script></svg>"#,
        r#"<svg viewBox="0 0 16 16"><foreignObject><rect width="16" height="16" fill="currentColor"/></foreignObject></svg>"#,
        r#"<svg viewBox="0 0 16 16"><!-- <rect width="16" height="16" fill="currentColor"/> --></svg>"#,
        r#"<svg viewBox="0 0 16 16"><title><![CDATA[<rect width="16" height="16" fill="currentColor"/>]]></title></svg>"#,
    ];
    for body in blank_cases {
        let icon = Icon::svg("blank", body);
        assert_eq!(icon.view_box(), Some([0.0, 0.0, 16.0, 16.0]), "view_box failed for {body}");
        assert!(icon_coverage(&icon, 16).iter().all(|&c| c == 0), "unexpected ink for {body}");
    }

    // Duplicate DOCTYPE in prolog and DOCTYPE in epilog are rejected as invalid single-root SVG.
    for bad_doctype in [
        r#"<!DOCTYPE svg><!DOCTYPE svg><svg viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><rect width="16" height="16"/></svg><!DOCTYPE svg>"#,
        r#"<!DOCTYPEsvg><svg viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"#,
        r#"<!DOCTYPE ><svg viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"#,
        r#"<![CDATA[x]]><svg viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"#,
    ] {
        assert_eq!(Icon::svg("bad-dtd", bad_doctype).view_box(), None, "expected None for {bad_doctype}");
    }
}

#[test]
fn clip_path_and_group_bbox_handle_text_comments_and_doctype() {
    static CLIPPED: Icon = Icon::svg(
        "clipped-title",
        r#"<!DOCTYPE svg [<!ENTITY x "a > b">]><svg viewBox="0 0 16 16"><defs><clipPath id="half" clipPathUnits="objectBoundingBox"><title>Left > Right</title><!-- c > d --><rect width="0.5" height="1"/></clipPath></defs><g clip-path="url(#half)"><desc>Group > desc</desc><rect width="16" height="16" fill="currentColor"/></g></svg>"#,
    );
    let cov = icon_coverage(&CLIPPED, 16);
    for y in 0..16u32 {
        for x in 0..16u32 {
            let expected = if x < 8 { 255 } else { 0 };
            assert_eq!(cov[(y * 16 + x) as usize], expected, "clipped ({x},{y})");
        }
    }
}

#[test]
fn malformed_and_unclosed_xml_tokens_terminate_without_panic() {
    let hostile = [
        "",
        "<",
        "</",
        "</>",
        "<<<<<<<",
        "日本語<",
        "<!--",
        "<!-->",
        "<!--->",
        "<!-- unclosed 日本語",
        "<?",
        "<?>",
        "<?xml unclosed",
        "<![CDATA[",
        "<![CDATA[]>",
        "<![CDATA[unclosed 日本語",
        "<!",
        "<!ENTITY unclosed",
        "<!DOCTYPE",
        "<!DOCTYPEsvg>",
        "<!DOCTYPE >",
        "<!DOCTYPE svg",
        "<!DOCTYPE svg \"unclosed",
        "<!DOCTYPE svg 'unclosed",
        "<!DOCTYPE svg [",
        "<!DOCTYPE svg [<!ENTITY a \"unclosed",
        "<!DOCTYPE svg [<!-- unclosed",
        "<!DOCTYPE svg [<? unclosed",
        "<!DOCTYPE svg [<!ELEMENT svg",
        "<!DOCTYPE svg []",
        "<!DOCTYPE svg [] junk>",
        "<!DOCTYPE svg [[[]]]>",
        "<!DOCTYPE svg<svg viewBox=\"0 0 16 16\"/>",
        "<svg viewBox=\"0 0 16 16\"><rect width=\"16\"",
        "<svg viewBox=\"0 0 16 16\"><rect width=\"16",
        "<svg viewBox=\"0 0 16 16\"><title>unclosed</title",
        "<svg viewBox=\"0 0 16 16\"><![CDATA[unclosed</svg>",
        "<svg viewBox=\"0 0 16 16\"><日本語 attr=\"unclosed",
    ];
    for body in hostile {
        let wrapped = Icon::svg("hostile-svg", body);
        assert_eq!(wrapped.view_box(), None, "expected None view_box for {body:?}");
        let cov = icon_coverage(&wrapped, 8);
        assert_eq!(cov.len(), 64, "wrapped len for {body:?}");

        let frag = Icon { name: "hostile-frag", view: 16.0, body };
        let fcov = icon_coverage(&frag, 8);
        assert_eq!(fcov.len(), 64, "frag len for {body:?}");
    }

    // Valid shape before trailing unclosed comment or CDATA still paints cleanly.
    for trailing in [
        r#"<rect width="16" height="16" fill="currentColor"/><!-- unclosed"#,
        r#"<rect width="16" height="16" fill="currentColor"/><![CDATA[unclosed"#,
        r#"<rect width="16" height="16" fill="currentColor"/><?unclosed"#,
        r#"<rect width="16" height="16" fill="currentColor"/><!DOCTYPE svg ["#,
    ] {
        let icon = Icon { name: "trailing", view: 16.0, body: trailing };
        let cov = icon_coverage(&icon, 8);
        assert_eq!(cov.iter().filter(|&&c| c == 255).count(), 64, "expected full fill for {trailing}");
    }
}

#[cfg(feature = "svg")]
#[test]
fn color_icon_and_stroke_scale_preserve_doctype_internal_subset() {
    use rune_core::color::Color;

    static COLOR_DTD: Icon = Icon::svg(
        "color-dtd",
        r##"<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [<!ENTITY unused "<rect stroke-width='2'/>">]><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><title>Badge</title><rect width="16" height="16" fill="#ff0000"/></svg>"##,
    );
    assert_eq!(COLOR_DTD.view_box(), Some([0.0, 0.0, 16.0, 16.0]));
    let mut text = TextSystem::default();
    let px = text.color_icon(&COLOR_DTD, 16, Color::WHITE, false).expect("color icon with DOCTYPE");
    assert_eq!(px.size(), (16, 16));
    let lit = px.with_rgba(|_, _, b| b.as_chunks::<4>().0.iter().filter(|p| p[3] > 128).count()).unwrap();
    assert_eq!(lit, 256);

    let px_scaled = text.color_icon_scaled(&COLOR_DTD, 16, Color::WHITE, false, 2.0).expect("scaled color icon with DOCTYPE");
    assert_eq!(px_scaled.size(), (16, 16));
    let lit_scaled = px_scaled.with_rgba(|_, _, b| b.as_chunks::<4>().0.iter().filter(|p| p[3] > 128).count()).unwrap();
    assert_eq!(lit_scaled, 256);
}
fn ref_ramp(inside: f32) -> f32 {
    (0.5 + inside).clamp(0.0, 1.0)
}

fn ref_inside_rect(r: &[Point; 2], q: Point) -> f32 {
    (q.x - r[0].x).min(r[1].x - q.x).min(q.y - r[0].y).min(r[1].y - q.y)
}

fn ref_inside_quad(quad: &[Point; 4], q: Point) -> f32 {
    let (a, b, c) = (quad[0], quad[1], quad[2]);
    let wind = ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).signum();
    (0..4)
        .map(|i| {
            let (p0, p1) = (quad[i], quad[(i + 1) % 4]);
            let len = (p1.x - p0.x).hypot(p1.y - p0.y).max(1e-6);
            wind * ((p1.x - p0.x) * (q.y - p0.y) - (p1.y - p0.y) * (q.x - p0.x)) / len
        })
        .fold(f32::MAX, f32::min)
}

fn ref_round_inside(round: area::Round, q: Point) -> f32 {
    let (lo, hi, rr) = round.parts();
    let (cx, cy) = ((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5);
    let r = rr.min((hi.x - lo.x) * 0.5).min((hi.y - lo.y) * 0.5);
    let dx = (q.x - cx).abs() - ((hi.x - lo.x) * 0.5 - r);
    let dy = (q.y - cy).abs() - ((hi.y - lo.y) * 0.5 - r);
    r - (dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0))
}

fn ref_op_render(op: &area::Op, px: u32) -> Vec<u8> {
    let n = px as usize;
    let mut out = vec![0u8; n * n];
    for y in 0..n {
        for x in 0..n {
            let q = Point::new(x as f32 + 0.5, y as f32 + 0.5);
            let c = match op {
                area::Op::Rect { outer, inner } => ref_ramp(ref_inside_rect(outer, q)) - inner.as_ref().map_or(0.0, |r| ref_ramp(ref_inside_rect(r, q))),
                area::Op::StrokeRect { outside, inside, hw } => {
                    let inset = hw.min(0.5);
                    let full = if inset < 0.5 { 2.0 * inset / (inset + 0.5) } else { 1.0 };
                    let outset = 1.0 - inset;
                    let a = (ref_inside_rect(outside, q) + outset).clamp(0.0, 1.0);
                    let b = inside.as_ref().map_or(1.0, |r| {
                        let half = [(r[1].x - r[0].x) * 0.5, (r[1].y - r[0].y) * 0.5];
                        let backset = (1.0 - half[0].min(half[1]) / outset).max(0.0);
                        if backset == 0.0 {
                            return (outset - ref_inside_rect(r, q)).clamp(0.0, 1.0);
                        }
                        let ix = ((q.x - r[0].x).min(r[1].x - q.x) + inset) / (inset + half[0].min(outset));
                        let iy = ((q.y - r[0].y).min(r[1].y - q.y) + inset) / (inset + half[1].min(outset));
                        1.0 - (1.0 - backset) * ix.min(iy).clamp(0.0, 1.0)
                    });
                    full * a.min(b)
                }
                area::Op::Quad(quad) => ref_ramp(ref_inside_quad(quad, q)),
                area::Op::Round { outer, inner } => ref_ramp(ref_round_inside(*outer, q)) * inner.map_or(1.0, |r| ref_ramp(-ref_round_inside(r, q))),
                area::Op::Hairline(_) | area::Op::Path | area::Op::ConvexStroke => 0.0,
            };
            out[y * n + x] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

fn ref_gradient(pts: &[[f32; 2]], tri: [usize; 3], a: impl Fn(usize) -> f32, origin: [f32; 2]) -> [f32; 2] {
    let p = tri.map(|i| [((pts[i][0] - origin[0]) * 256.0).round() as f64 / 256.0, ((pts[i][1] - origin[1]) * 256.0).round() as f64 / 256.0]);
    let v = tri.map(|i| a(i) as f64);
    let det = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
    if det == 0.0 {
        return [0.0, 0.0];
    }
    let dx = ((v[1] - v[0]) * (p[2][1] - p[0][1]) - (v[2] - v[0]) * (p[1][1] - p[0][1])) / det;
    let dy = ((v[2] - v[0]) * (p[1][0] - p[0][0]) - (v[1] - v[0]) * (p[2][0] - p[0][0])) / det;
    [dx as f32, dy as f32]
}

fn ref_rasterize(pts: &[[f32; 2]], indices: &[usize], origin: [f32; 2], px: u32, shade: impl Fn([usize; 3], [f64; 3]) -> f32) -> Vec<u8> {
    let n = px as usize;
    let mut acc = vec![0f32; n * n];
    let edge = |a: [i64; 2], b: [i64; 2], p: [i64; 2]| -> i128 {
        (b[0] - a[0]) as i128 * (p[1] - a[1]) as i128 - (b[1] - a[1]) as i128 * (p[0] - a[0]) as i128
    };
    let snap = |i: usize| -> Option<[i64; 2]> {
        let (x, y) = (pts[i][0] - origin[0], pts[i][1] - origin[1]);
        (x.is_finite() && y.is_finite() && x.abs() <= 32_768.0 && y.abs() <= 32_768.0)
            .then(|| [(x * 256.0).round() as i64, (y * 256.0).round() as i64])
    };
    for t in indices.as_chunks::<3>().0 {
        let mut tri = [t[0], t[1], t[2]];
        let (Some(mut a), Some(mut b), Some(c)) = (snap(tri[0]), snap(tri[1]), snap(tri[2])) else { continue };
        let mut area = edge(a, b, c);
        if area == 0 {
            continue;
        }
        if area < 0 {
            std::mem::swap(&mut a, &mut b);
            tri.swap(0, 1);
            area = -area;
        }
        let x0 = (a[0].min(b[0]).min(c[0]) >> 8).max(0);
        let x1 = ((a[0].max(b[0]).max(c[0]) >> 8) + 1).min(n as i64 - 1);
        let y0 = (a[1].min(b[1]).min(c[1]) >> 8).max(0);
        let y1 = ((a[1].max(b[1]).max(c[1]) >> 8) + 1).min(n as i64 - 1);
        let inside = |w: i128, u: [i64; 2], v: [i64; 2]| w > 0 || (w == 0 && ((v[1] - u[1] == 0 && v[0] - u[0] > 0) || v[1] - u[1] < 0));
        for y in y0..=y1 {
            for x in x0..=x1 {
                let p = [x * 256 + 128, y * 256 + 128];
                let (wa, wb, wc) = (edge(b, c, p), edge(c, a, p), edge(a, b, p));
                if !(inside(wa, b, c) && inside(wb, c, a) && inside(wc, a, b)) {
                    continue;
                }
                let cov = shade(tri, [wa as f64 / area as f64, wb as f64 / area as f64, wc as f64 / area as f64]).clamp(0.0, 1.0);
                let d = &mut acc[y as usize * n + x as usize];
                *d = cov + *d * (1.0 - cov);
            }
        }
    }
    acc.into_iter().map(|a| (a.clamp(0.0, 1.0) * 255.0).round() as u8).collect()
}

fn assert_dirty_matches(buf: &[u8], dirty: Option<[u32; 4]>, px: u32, want: &[u8], label: &str) {
    let n = px as usize;
    for y in 0..px {
        for x in 0..px {
            let idx = y as usize * n + x as usize;
            let in_rect = dirty.is_some_and(|[x0, y0, x1, y1]| x >= x0 && x < x1 && y >= y0 && y < y1);
            if in_rect {
                assert_eq!(buf[idx], want[idx], "{label}: pixel diff at ({x},{y})");
            } else {
                assert_eq!(buf[idx], 0xAA, "{label}: wrote outside dirty rect at ({x},{y})");
                assert_eq!(want[idx], 0, "{label}: dirty rect missed nonzero pixel at ({x},{y})");
            }
        }
    }
}

#[test]
fn optimized_ganesh_ops_and_raster_match_reference_bit_for_bit() {
    let scales = [1.0f32, 1.25, 1.5, 1.875, 2.0];
    let pen = |w, cap, join| area::Pen { width: w, cap, join, miter_limit: 4.0, dash: None };
    let hair_els = [
        convex::El::Move(convex::V::new(2.0, 3.0)),
        convex::El::Line(convex::V::new(6.0, 4.0)),
        convex::El::Quad(convex::V::new(9.0, 1.0), convex::V::new(13.0, 5.0)),
        convex::El::Cubic(convex::V::new(15.0, 9.0), convex::V::new(6.0, 10.0), convex::V::new(3.0, 13.0)),
        convex::El::Conic(convex::V::new(12.0, 2.0), convex::V::new(14.0, 14.0), 3.0),
    ];
    let poly_els = convex::parse("M3 5 L13 4 L11 13 L5 12 Z");
    let concave_els = convex::parse("M2 2 L12 2 L12 6 L6 6 L6 12 L2 12 Z M8 8 L14 8 L14 14 L8 14 Z");
    let rect_els = convex::parse("M3 4 L12 4 L12 11 L3 11 L3 4 Z");
    assert!(convex::direction(&[]).is_some());
    assert!(convex::direction(&poly_els).is_some());
    assert!(convex::direction(&concave_els).is_none());
    assert!(convex::closed_convex(&poly_els));

    for &scale in &scales {
        let px = (16.0 * scale).ceil() as u32;
        let len = (px * px) as usize;
        let ctm = Transform::scale(scale, scale);
        let rot = then(transform("rotate(27 8 8)"), ctm);
        let origin = [0.25f32, 0.375];
        let placed = Transform { x: ctm.x + origin[0], y: ctm.y + origin[1], ..ctm };

        // 1. Direct Op::render (Rect, StrokeRect hollow/backset/thin, Quad CW/CCW, Round, off-canvas).
        let line_els = [convex::El::Move(convex::V::new(2.0, 13.0)), convex::El::Line(convex::V::new(14.0, 3.0))];
        let mut ops: Vec<(&str, area::Op)> = vec![
            ("rect_path", area::op(&area::Shape::Path(&rect_els), ctm, None)),
            ("rect_inner", area::Op::Rect {
                outer: [Point::new(2.0 * scale, 2.0 * scale), Point::new(12.0 * scale, 12.0 * scale)],
                inner: Some([Point::new(5.0 * scale, 5.0 * scale), Point::new(9.0 * scale, 9.0 * scale)]),
            }),
            ("stroke_rect_hollow", area::op(&area::Shape::Rounded { lo: Point::new(2.0, 3.0), hi: Point::new(13.0, 12.0), r: 0.0 }, ctm, Some(&pen(1.5, Cap::Butt, Join::Miter)))),
            ("stroke_rect_thin", area::op(&area::Shape::Rounded { lo: Point::new(3.0, 3.0), hi: Point::new(12.0, 12.0), r: 0.0 }, ctm, Some(&pen(0.4, Cap::Butt, Join::Miter)))),
            ("stroke_rect_backset", area::op(&area::Shape::Rounded { lo: Point::new(6.0, 6.0), hi: Point::new(7.8, 7.8), r: 0.0 }, ctm, Some(&pen(1.2, Cap::Butt, Join::Miter)))),
            ("quad_butt", area::op(&area::Shape::Path(&line_els), ctm, Some(&pen(1.5, Cap::Butt, Join::Miter)))),
            ("quad_square", area::op(&area::Shape::Path(&line_els), ctm, Some(&pen(1.5, Cap::Square, Join::Miter)))),
            ("round_fill", area::op(&area::Shape::Rounded { lo: Point::new(2.0, 2.0), hi: Point::new(13.0, 12.0), r: 2.5 }, ctm, None)),
            ("round_stroke", area::op(&area::Shape::Oval { center: Point::new(8.0, 8.0), radii: Point::new(5.0, 5.0) }, ctm, Some(&pen(1.6, Cap::Round, Join::Round)))),
            ("off_canvas", area::Op::Rect { outer: [Point::new(90.0, 90.0), Point::new(100.0, 100.0)], inner: None }),
        ];
        if let area::Op::Quad(q) = &ops[5].1 {
            let q = *q;
            ops.push(("quad_ccw", area::Op::Quad([q[0], q[3], q[2], q[1]])));
        }
        for (name, op) in &ops {
            let mut buf = vec![0xAAu8; len];
            let dirty = op.render(px, &mut buf);
            let want = ref_op_render(op, px);
            assert_dirty_matches(&buf, dirty, px, &want, &format!("{name}@{scale}"));
        }

        // 2. Op::Hairline (lines, quads, cubics, sharp conic) vs reference i128 + per-pixel gradient.
        let (h_pts, h_attr, h_idx, h_cov) = convex::hairline_mesh(&hair_els, placed, 0.7);
        assert!(h_attr.iter().any(|(k, _)| *k == 2), "expected conic hairline triangles at {scale}");
        let want_hair = ref_rasterize(&h_pts, &h_idx, origin, px, |tri, w| {
            let at = |k: usize| (0..3).map(|i| w[i] * h_attr[tri[i]].1[k] as f64).sum::<f64>() as f32;
            let d = |k: usize| ref_gradient(&h_pts, tri, |i| h_attr[i].1[k], origin);
            let (f, g) = match h_attr[tri[0]].0 {
                0 => return at(0),
                1 => { let (u, v, du, dv) = (at(0), at(1), d(0), d(1)); (u * u - v, [2.0 * u * du[0] - dv[0], 2.0 * u * du[1] - dv[1]]) }
                _ => { let (k, l, m, dk, dl, dm) = (at(0), at(1), at(2), d(0), d(1), d(2)); (k * k - l * m, [2.0 * k * dk[0] - l * dm[0] - m * dl[0], 2.0 * k * dk[1] - l * dm[1] - m * dl[1]]) }
            };
            let gm = (g[0] * g[0] + g[1] * g[1]).sqrt();
            if gm == 0.0 { 0.0 } else { (1.0 - f.abs() / gm).max(0.0) * h_cov }
        });
        let mut buf = vec![0xAAu8; len];
        let dirty = area::render_hairline(&area::Shape::Path(&hair_els), placed, 0.7, origin, px, &mut buf);
        assert_dirty_matches(&buf, dirty, px, &want_hair, &format!("hair@{scale}"));

        // 3. Op::ConvexStroke (miter & bevel) vs reference rasterizer.
        for (jname, join) in [("miter", Join::Miter), ("bevel", Join::Bevel)] {
            let mesh = convex::stroke(&poly_els, placed, 2.0, join, 4.0).expect("convex stroke mesh");
            let m_pts: Vec<[f32; 2]> = mesh.pts.iter().map(|p| [p.x, p.y]).collect();
            let want = ref_rasterize(&m_pts, &mesh.indices, origin, px, |tri, w| (0..3).map(|k| w[k] * mesh.coverage[tri[k]] as f64).sum::<f64>() as f32);
            let mut buf = vec![0xAAu8; len];
            let dirty = convex::fill_triangles(&mesh, origin, px, &mut buf);
            assert_dirty_matches(&buf, dirty, px, &want, &format!("stroke_{jname}@{scale}"));
            let mut cs_buf = vec![0xAAu8; len];
            let cs_pen = pen(2.0, Cap::Butt, join);
            let cs_dirty = area::render_convex_stroke(&area::Shape::Path(&poly_els), &cs_pen, Fill::NonZero, ctm, Point::new(origin[0], origin[1]), px, &mut cs_buf);
            assert_dirty_matches(&cs_buf, cs_dirty, px, &want, &format!("render_convex_stroke_{jname}@{scale}"));
        }

        // 4. fill_quad_edges (convex polygon + rotated ellipse conic) vs reference rasterizer.
        let oval_els = convex::oval(convex::V::new(8.0, 8.0), convex::V::new(5.0, 3.0));
        for (ename, els, tr) in [("poly", poly_els.as_slice(), placed), ("oval", oval_els.as_slice(), Transform { x: rot.x + origin[0], y: rot.y + origin[1], ..rot })] {
            let dir = convex::direction(els).expect("convex dir");
            let mesh = convex::fill(els, tr, dir).expect("edge mesh");
            let m_pts: Vec<[f32; 2]> = mesh.verts.iter().map(|v| v.pos).collect();
            let want = ref_rasterize(&m_pts, &mesh.indices, origin, px, |tri, w| {
                let at = |k: usize| (0..3).map(|i| w[i] * mesh.verts[tri[i]].edge[k] as f64).sum::<f64>() as f32;
                let e = [at(0), at(1), at(2), at(3)];
                if e[2] > 0.0 && e[3] > 0.0 {
                    return (e[2].min(e[3]) + 0.5).min(1.0);
                }
                let (du, dv) = (ref_gradient(&m_pts, tri, |i| mesh.verts[i].edge[0], origin), ref_gradient(&m_pts, tri, |i| mesh.verts[i].edge[1], origin));
                (0.5 - (e[0] * e[0] - e[1]) / (2.0 * e[0] * du[0] - dv[0]).hypot(2.0 * e[0] * du[1] - dv[1]).max(1e-6)).clamp(0.0, 1.0)
            });
            let mut buf = vec![0xAAu8; len];
            let dirty = convex::fill_quad_edges(&mesh, origin, px, &mut buf);
            assert_dirty_matches(&buf, dirty, px, &want, &format!("quad_edges_{ename}@{scale}"));
        }

        // 5. Non-convex AAA, render_aaa zeroing contract, and clipped/poisoned paint_shape_clipped.
        let shape = area::Shape::Path(&concave_els);
        let mut full_aaa = vec![0xAAu8; len];
        area::render_aaa(&shape, None, Fill::EvenOdd, ctm, Point::ZERO, px, &mut full_aaa);
        let mut dirty_buf = vec![0xAAu8; len];
        let dirty = area::render_aaa_dirty(&shape, None, Fill::EvenOdd, ctm, Point::ZERO, px, &mut dirty_buf);
        assert_dirty_matches(&dirty_buf, dirty, px, &full_aaa, &format!("aaa@{scale}"));

        let mask: Vec<u8> = (0..len).map(|i| ((i * 53) % 256) as u8).collect();
        let mut want_into: Vec<u8> = (0..len).map(|i| ((i * 29) % 128) as u8).collect();
        let mut got_into = want_into.clone();
        let mut full_masked = full_aaa.clone();
        clip::mul_mask(&mut full_masked, &mask);
        union(&mut want_into, &full_masked, 0.65);
        let mut poisoned = vec![0xFFu8; len];
        paint_shape_clipped(&shape, ctm, Point::ZERO, px, None, Fill::EvenOdd, 0.65, Some(&mask), &mut poisoned, &mut got_into);
        assert_eq!(got_into, want_into, "clipped paint mismatch@{scale}");

        // Off-canvas shape must never blend poisoned scratch bytes.
        let off_into = vec![0x11u8; len];
        let mut got_off = off_into.clone();
        paint_shape_clipped(&shape, Transform::translation(200.0, 200.0), Point::ZERO, px, None, Fill::NonZero, 1.0, Some(&mask), &mut poisoned, &mut got_off);
        assert_eq!(got_off, off_into, "off-canvas leaked poison@{scale}");

        // Group opacity + clipPath end-to-end smoke check.
        let clipped_icon = Icon {
            name: "clip-op",
            view: 16.0,
            body: r#"<defs><clipPath id="c"><circle cx="8" cy="8" r="6"/></clipPath></defs><g opacity="0.5" clip-path="url(#c)"><rect x="1" y="1" width="14" height="14" fill="currentColor"/></g>"#,
        };
        let cov = icon_coverage(&clipped_icon, px);
        assert_eq!(cov[0], 0);
        assert!((126..=129).contains(&cov[(px as usize / 2) * px as usize + (px as usize / 2)]));
    }

    // Degenerate butt-stroke quad whose short edges underflow to zero in `f32` must fall back to
    // the full canvas and exact scalar `inside_quad` (pixel (50, 50) == 128).
    let degen_els = [convex::El::Move(convex::V::new(0.0, 0.0)), convex::El::Line(convex::V::new(-0.000001, 0.000001))];
    let degen_op = area::op(&area::Shape::Path(&degen_els), Transform::IDENTITY, Some(&pen(128.0, Cap::Butt, Join::Miter)));
    assert!(matches!(degen_op, area::Op::Quad(_)));
    let dpx = 64u32;
    let want_degen = ref_op_render(&degen_op, dpx);
    assert_eq!(want_degen[50 * dpx as usize + 50], 128);
    let mut got_degen = vec![0xAAu8; (dpx * dpx) as usize];
    assert_eq!(degen_op.render(dpx, &mut got_degen), Some([0, 0, dpx, dpx]));
    assert_eq!(got_degen, want_degen, "degenerate quad must match scalar reference bit-for-bit");

    // Exact 0-ULP barycentric division: `1644167119 / 3288334336` must quantize to 128 (not 127).
    let ulp_mesh = convex::Mesh {
        pts: vec![
            convex::V::new(-1063.0 / 256.0, -106063.0 / 256.0),
            convex::V::new(11481.0 / 256.0, -106063.0 / 256.0),
            convex::V::new(-1062.0 / 256.0, 156081.0 / 256.0),
        ],
        coverage: vec![1.0, 0.0, 0.0],
        indices: vec![0, 1, 2],
    };
    let mut ulp_out = [0u8; 1];
    assert_eq!(convex::fill_triangles(&ulp_mesh, [0.0, 0.0], 1, &mut ulp_out), Some([0, 0, 1, 1]));
    assert_eq!(ulp_out[0], 128);
}
