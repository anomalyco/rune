use super::*;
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

    // Malformed, zero, negative, or over-cap viewBoxes disable rendering rather than falling back.
    for bad in [
        r#"<svg viewBox="0 0 0 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16 0"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 -16 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16 16 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 16 16,"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0,,0 16 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 NaN 16"><rect width="16" height="16"/></svg>"#,
        r#"<svg viewBox="0 0 5000 16"><rect width="16" height="16"/></svg>"#,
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
