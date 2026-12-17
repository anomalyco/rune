use crate::icon::*;

fn cov(body: &'static str, view: f32, px: u32) -> Vec<u8> {
    let icon = Icon { name: "clip-test", view, body };
    icon_coverage(&icon, px)
}

fn px_at(buf: &[u8], side: u32, x: u32, y: u32) -> u8 {
    buf[(y * side + x) as usize]
}

/// Issue #2859 exact reproducer: left half opaque, right half zero coverage.
#[test]
fn issue_2859_repro_clipped_rect_left_half_opaque_right_half_zero() {
    static CLIPPED_RECT: Icon = Icon {
        name: "clipped-rect",
        view: 24.0,
        body: r#"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#left)"/>"#,
    };
    let clipped = icon_coverage(&CLIPPED_RECT, 24);
    let left_lit: usize = (0..12).filter(|&x| clipped[12 * 24 + x] > 128).count();
    let right_lit: usize = (12..24).filter(|&x| clipped[12 * 24 + x] > 128).count();
    assert_eq!(left_lit, 12);
    assert_eq!(right_lit, 0);

    for y in 0..24u32 {
        for x in 0..24u32 {
            let expected = if x < 12 { 255 } else { 0 };
            assert_eq!(px_at(&clipped, 24, x, y), expected, "pixel ({x},{y})");
        }
    }
}

#[test]
fn clip_path_url_quoting_style_and_placement_variants() {
    let expected = cov(
        r#"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#left)"/>"#,
        24.0,
        24,
    );
    let variants = [
        // Single-quoted inside double quotes
        r#"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url('#left')"/>"#,
        // Double-quoted inside single quotes
        r##"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path='url("#left")'/>"##,
        // Whitespace and uppercase URL()
        r#"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="  URL( '#left' ) "/>"#,
        // Inline style attribute
        r#"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" style="clip-path: url(#left)"/>"#,
        // Top-level <clipPath> outside <defs>
        r#"<clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#left)"/>"#,
        // Forward reference (<defs> after clipped shape)
        r#"<rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#left)"/><defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs>"#,
        // SVG 1.1: display="none" on <clipPath> itself does not disable referencing it
        r#"<defs display="none"><clipPath id="left" display="none"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#left)"/>"#,
        // Paint attributes on clip child (fill="none", opacity="0.1") are ignored; only geometry matters
        r#"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24" fill="none" opacity="0.1"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#left)"/>"#,
    ];
    for body in variants {
        assert_eq!(cov(body, 24.0, 24), expected, "mismatch for {body}");
    }
}

#[test]
fn nested_group_clip_paths_intersect_cleanly() {
    let body = r#"
        <defs>
            <clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath>
            <clipPath id="top"><rect x="0" y="0" width="24" height="12"/></clipPath>
        </defs>
        <g clip-path="url(#left)">
            <g clip-path="url(#top)">
                <rect x="0" y="0" width="24" height="24" fill="currentColor"/>
            </g>
        </g>
    "#;
    let out = cov(body, 24.0, 24);
    for y in 0..24u32 {
        for x in 0..24u32 {
            let expected = if x < 12 && y < 12 { 255 } else { 0 };
            assert_eq!(px_at(&out, 24, x, y), expected, "nested g ({x},{y})");
        }
    }

    // Group clip-path combined with group opacity fades overlapping children once and clips them.
    let faded = cov(
        r#"
        <defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs>
        <g clip-path="url(#left)" opacity="0.5">
            <rect x="0" y="0" width="24" height="24" fill="currentColor"/>
            <rect x="0" y="0" width="24" height="24" fill="currentColor"/>
        </g>
        "#,
        24.0,
        24,
    );
    assert!((126..=129).contains(&px_at(&faded, 24, 4, 12)), "left faded once");
    assert_eq!(px_at(&faded, 24, 18, 12), 0, "right clipped out");

    // Shape clip-path inside a clipped group intersects both.
    let combined = cov(
        r#"
        <defs>
            <clipPath id="left"><rect x="0" y="0" width="16" height="24"/></clipPath>
            <clipPath id="right"><rect x="8" y="0" width="16" height="24"/></clipPath>
        </defs>
        <g clip-path="url(#left)">
            <rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#right)"/>
        </g>
        "#,
        24.0,
        24,
    );
    for y in 0..24u32 {
        for x in 0..24u32 {
            let expected = if (8..16).contains(&x) { 255 } else { 0 };
            assert_eq!(px_at(&combined, 24, x, y), expected, "group+shape ({x},{y})");
        }
    }
}

#[test]
fn circle_ellipse_polygon_path_and_multi_shape_union_clips() {
    // Circle clip: center opaque, corners zero.
    let circle_clip = cov(
        r#"<defs><clipPath id="c"><circle cx="12" cy="12" r="8"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#c)"/>"#,
        24.0,
        24,
    );
    assert_eq!(px_at(&circle_clip, 24, 12, 12), 255);
    assert_eq!(px_at(&circle_clip, 24, 0, 0), 0);
    assert_eq!(px_at(&circle_clip, 24, 23, 23), 0);

    // Ellipse clip: horizontal ellipse covers left/right near center, excludes top/bottom edges.
    let ellipse_clip = cov(
        r#"<defs><clipPath id="e"><ellipse cx="12" cy="12" rx="10" ry="4"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#e)"/>"#,
        24.0,
        24,
    );
    assert_eq!(px_at(&ellipse_clip, 24, 5, 12), 255);
    assert_eq!(px_at(&ellipse_clip, 24, 19, 12), 255);
    assert_eq!(px_at(&ellipse_clip, 24, 12, 2), 0);
    assert_eq!(px_at(&ellipse_clip, 24, 12, 22), 0);

    // Polygon clip: triangle pointing down from top edge.
    let poly_clip = cov(
        r#"<defs><clipPath id="p"><polygon points="0,0 24,0 12,24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#p)"/>"#,
        24.0,
        24,
    );
    assert_eq!(px_at(&poly_clip, 24, 12, 4), 255);
    assert_eq!(px_at(&poly_clip, 24, 1, 20), 0);
    assert_eq!(px_at(&poly_clip, 24, 22, 20), 0);

    // Path clip with clip-rule="evenodd" cuts out an inner hole (same winding direction).
    let hole_nonzero = cov(
        r#"<defs><clipPath id="d"><path d="M0 0h24v24h-24Z M6 6h12v12h-12Z"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#d)"/>"#,
        24.0,
        24,
    );
    assert_eq!(px_at(&hole_nonzero, 24, 12, 12), 255, "default clip-rule is nonzero");

    let hole_evenodd = cov(
        r#"<defs><clipPath id="d"><path clip-rule="evenodd" d="M0 0h24v24h-24Z M6 6h12v12h-12Z"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#d)"/>"#,
        24.0,
        24,
    );
    assert_eq!(px_at(&hole_evenodd, 24, 2, 2), 255, "outer frame opaque");
    assert_eq!(px_at(&hole_evenodd, 24, 12, 12), 0, "evenodd center hole clipped out");

    // Inherited clip-rule="evenodd" from <clipPath>.
    let hole_inherited = cov(
        r#"<defs><clipPath id="d" clip-rule="evenodd"><path d="M0 0h24v24h-24Z M6 6h12v12h-12Z"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#d)"/>"#,
        24.0,
        24,
    );
    assert_eq!(hole_inherited, hole_evenodd);

    // Multiple shapes inside one <clipPath> union together.
    let multi = cov(
        r#"<defs><clipPath id="u"><rect x="0" y="0" width="8" height="24"/><rect x="16" y="0" width="8" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#u)"/>"#,
        24.0,
        24,
    );
    for x in 0..24u32 {
        let expected = if !(8..16).contains(&x) { 255 } else { 0 };
        assert_eq!(px_at(&multi, 24, x, 12), expected, "multi union x={x}");
    }
}

#[test]
fn transformed_clip_paths_and_object_bounding_box_units() {
    // Transform on <clipPath> itself shifts left clip to the right half.
    let shifted_clip = cov(
        r#"<defs><clipPath id="r" transform="translate(12, 0)"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#r)"/>"#,
        24.0,
        24,
    );
    for x in 0..24u32 {
        let expected = if x >= 12 { 255 } else { 0 };
        assert_eq!(px_at(&shifted_clip, 24, x, 12), expected, "clipPath transform x={x}");
    }

    // Transform on child shape inside <clipPath>.
    let child_tr = cov(
        r#"<defs><clipPath id="m"><rect x="0" y="0" width="12" height="24" transform="translate(6, 0)"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#m)"/>"#,
        24.0,
        24,
    );
    for x in 0..24u32 {
        let expected = if (6..18).contains(&x) { 255 } else { 0 };
        assert_eq!(px_at(&child_tr, 24, x, 12), expected, "child transform x={x}");
    }

    // Transform on clipped <g> applies to both its clipPath and its children.
    let group_tr = cov(
        r#"<defs><clipPath id="l"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><g transform="translate(6, 0)" clip-path="url(#l)"><rect x="0" y="0" width="24" height="24" fill="currentColor"/></g>"#,
        24.0,
        24,
    );
    for x in 0..24u32 {
        let expected = if (6..18).contains(&x) { 255 } else { 0 };
        assert_eq!(px_at(&group_tr, 24, x, 12), expected, "group transform x={x}");
    }

    // clipPathUnits="objectBoundingBox" on a shifted rect (x=4..20, y=4..20): left half = x=4..12.
    let obb_rect = cov(
        r#"<defs><clipPath id="obb" clipPathUnits="objectBoundingBox"><rect x="0" y="0" width="0.5" height="1"/></clipPath></defs><rect x="4" y="4" width="16" height="16" fill="currentColor" clip-path="url(#obb)"/>"#,
        24.0,
        24,
    );
    for y in 0..24u32 {
        for x in 0..24u32 {
            let expected = if (4..12).contains(&x) && (4..20).contains(&y) { 255 } else { 0 };
            assert_eq!(px_at(&obb_rect, 24, x, y), expected, "obb rect ({x},{y})");
        }
    }

    // clipPathUnits="objectBoundingBox" on a <g> containing two shapes spanning x=4..20, y=4..20.
    let obb_group = cov(
        r#"<defs><clipPath id="obb" clipPathUnits="objectBoundingBox"><rect x="0" y="0" width="0.5" height="1"/></clipPath></defs><g clip-path="url(#obb)"><rect x="4" y="4" width="8" height="16" fill="currentColor"/><rect x="12" y="4" width="8" height="16" fill="currentColor"/></g>"#,
        24.0,
        24,
    );
    assert_eq!(obb_group, obb_rect, "obb on <g> must compute union bbox of descendants");
}

#[test]
fn nested_clip_path_on_clip_path_and_safety_guards() {
    // <clipPath id="b" clip-path="url(#a)"> intersects both clip paths.
    let nested = cov(
        r#"
        <defs>
            <clipPath id="a"><rect x="0" y="0" width="16" height="24"/></clipPath>
            <clipPath id="b" clip-path="url(#a)"><rect x="8" y="0" width="16" height="24"/></clipPath>
        </defs>
        <rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#b)"/>
        "#,
        24.0,
        24,
    );
    for x in 0..24u32 {
        let expected = if (8..16).contains(&x) { 255 } else { 0 };
        assert_eq!(px_at(&nested, 24, x, 12), expected, "nested clipPath x={x}");
    }

    // Unknown clip-path ID is treated as none (unclipped) without panicking.
    let unknown = cov(
        r#"<rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#missing)"/>"#,
        24.0,
        24,
    );
    assert!(unknown.iter().all(|&c| c == 255), "unresolved clip-path renders unclipped");

    // clip-path="none" renders unclipped.
    let none_clip = cov(
        r#"<defs><clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="none"/>"#,
        24.0,
        24,
    );
    assert!(none_clip.iter().all(|&c| c == 255));

    // Empty <clipPath> (both self-closing and open/close) clips everything out.
    for body in [
        r#"<defs><clipPath id="empty"/></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#empty)"/>"#,
        r#"<defs><clipPath id="empty"></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#empty)"/>"#,
        r#"<defs><clipPath id="empty"><rect x="0" y="0" width="24" height="24" display="none"/><rect x="0" y="0" width="24" height="24" visibility="hidden"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#empty)"/>"#,
    ] {
        assert!(cov(body, 24.0, 24).iter().all(|&c| c == 0), "empty clip must yield zero coverage: {body}");
    }

    // Self-cycle and mutual cycle must never stack-overflow or panic.
    let self_cycle = cov(
        r#"<defs><clipPath id="a" clip-path="url(#a)"><rect x="0" y="0" width="12" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#a)"/>"#,
        24.0,
        24,
    );
    assert_eq!(px_at(&self_cycle, 24, 4, 12), 255);
    assert_eq!(px_at(&self_cycle, 24, 18, 12), 0);

    let mutual_cycle = cov(
        r#"
        <defs>
            <clipPath id="a" clip-path="url(#b)"><rect x="0" y="0" width="16" height="24"/></clipPath>
            <clipPath id="b" clip-path="url(#a)"><rect x="8" y="0" width="16" height="24"/></clipPath>
        </defs>
        <rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#a)"/>
        "#,
        24.0,
        24,
    );
    assert_eq!(px_at(&mutual_cycle, 24, 12, 12), 255);
    assert_eq!(px_at(&mutual_cycle, 24, 2, 12), 0);
    assert_eq!(px_at(&mutual_cycle, 24, 20, 12), 0);
}

#[test]
fn fill_and_stroke_and_child_shape_clip_path_and_transformed_group_obb() {
    // Shape with both fill and stroke clipped by a circle: pixel coverage never exceeds the circle mask.
    let mask_only = cov(
        r#"<circle cx="12" cy="12" r="8" fill="currentColor"/>"#,
        24.0,
        24,
    );
    let fill_and_stroke = cov(
        r#"<defs><clipPath id="c"><circle cx="12" cy="12" r="8"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" stroke="currentColor" stroke-width="4" clip-path="url(#c)"/>"#,
        24.0,
        24,
    );
    for (i, (&got, &limit)) in fill_and_stroke.iter().zip(&mask_only).enumerate() {
        assert!(got <= limit, "pixel {i}: fill+stroke coverage {got} exceeded clip mask {limit}");
    }
    assert_eq!(px_at(&fill_and_stroke, 24, 12, 12), 255);
    assert_eq!(px_at(&fill_and_stroke, 24, 0, 0), 0);

    // Child shape inside <clipPath> with its own clip-path intersects cleanly.
    let child_clipped = cov(
        r#"
        <defs>
            <clipPath id="inner"><rect x="0" y="0" width="12" height="24"/></clipPath>
            <clipPath id="outer"><rect x="6" y="0" width="12" height="24" clip-path="url(#inner)"/></clipPath>
        </defs>
        <rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="url(#outer)"/>
        "#,
        24.0,
        24,
    );
    for x in 0..24u32 {
        let expected = if (6..12).contains(&x) { 255 } else { 0 };
        assert_eq!(px_at(&child_clipped, 24, x, 12), expected, "child clip-path x={x}");
    }

    // <g clip-path="url(#obb)"> containing a translated child shape computes bbox in group space.
    let obb_shifted_child = cov(
        r#"
        <defs><clipPath id="obb" clipPathUnits="objectBoundingBox"><rect x="0" y="0" width="0.5" height="1"/></clipPath></defs>
        <g clip-path="url(#obb)">
            <rect x="0" y="0" width="16" height="16" transform="translate(4, 4)" fill="currentColor"/>
        </g>
        "#,
        24.0,
        24,
    );
    for y in 0..24u32 {
        for x in 0..24u32 {
            let expected = if (4..12).contains(&x) && (4..20).contains(&y) { 255 } else { 0 };
            assert_eq!(px_at(&obb_shifted_child, 24, x, y), expected, "obb translated child ({x},{y})");
        }
    }
}

#[cfg(feature = "svg")]
#[test]
fn mono_clip_matches_resvg_color_icon_for_object_bounding_box_and_transform() {
    use rune_core::color::Color;

    // Cross-check clipPathUnits="objectBoundingBox" + transform against resvg's colour icon path.
    static MONO_OBB_TR: Icon = Icon {
        name: "mono-obb-tr",
        view: 24.0,
        body: r#"<defs><clipPath id="c" clipPathUnits="objectBoundingBox" transform="translate(4, 0)"><rect x="0" y="0" width="0.5" height="1"/></clipPath></defs><rect x="4" y="4" width="16" height="16" fill="currentColor" clip-path="url(#c)"/>"#,
    };
    static COLOR_OBB_TR: Icon = Icon {
        name: "color-obb-tr",
        view: 24.0,
        body: r##"<defs><clipPath id="c" clipPathUnits="objectBoundingBox" transform="translate(4, 0)"><rect x="0" y="0" width="0.5" height="1"/></clipPath></defs><rect x="4" y="4" width="16" height="16" fill="#ff0000" clip-path="url(#c)"/>"##,
    };

    let mono = icon_coverage(&MONO_OBB_TR, 24);
    let mut text = crate::TextSystem::default();
    let pixels = text.color_icon(&COLOR_OBB_TR, 24, Color::WHITE, false).expect("resvg pixels");
    let resvg_alpha: Vec<u8> = pixels
        .with_rgba(|w, h, b| {
            assert_eq!((w, h), (24, 24));
            b.as_chunks::<4>().0.iter().map(|p| p[3]).collect()
        })
        .expect("rgba");
    assert_eq!(mono, resvg_alpha, "monochrome clipPathUnits=objectBoundingBox + transform must match resvg");
}

#[test]
fn icon_parsers_guard_utf8_clip_path_quoted_attrs_non_finite_numbers_and_stray_lt() {
    // Multi-byte UTF-8 values spanning byte 4 must not panic when checking `url(`.
    assert_eq!(clip::clip_path_ref(r#"<rect clip-path="日本語)"/>"#), None);
    assert_eq!(clip::clip_path_ref(r#"<rect clip-path="aa日本語)"/>"#), None);
    assert_eq!(clip::clip_path_ref(r#"<rect clip-path="URL( '#id' )"/>"#), Some("id"));
    let utf8_clip = cov(
        r#"<defs><clipPath id="c"><rect x="0" y="0" width="24" height="24"/></clipPath></defs><rect x="0" y="0" width="24" height="24" fill="currentColor" clip-path="日本語)"/>"#,
        24.0,
        8,
    );
    assert!(utf8_clip.iter().all(|&c| c == 255));

    // Quote-aware `attr` ignores attribute-like text inside quoted values and stops at tag close.
    let quoted = r#"<rect data-a=' fill="none" stroke="red"' xml:id="r1" data_x="2" fill = "currentColor"/> <circle stroke="blue"/>"#;
    assert_eq!(attr(quoted, "fill"), Some("currentColor"));
    assert_eq!(attr(quoted, "stroke"), None);
    assert_eq!(attr(quoted, "xml:id"), Some("r1"));
    assert_eq!(attr(quoted, "data_x"), Some("2"));
    assert_eq!(attr(quoted, "FILL"), None);
    assert_eq!(attr(r#"rect data-a=" x='9'" x="4""#, "x"), Some("4"));
    assert_eq!(attr(r#"<rect x="4"#, "x"), None);
    assert_eq!(
        cov(r#"<rect x="0" y="0" width="24" height="24" data-x=' fill="none"' fill="currentColor"/>"#, 24.0, 8),
        cov(r#"<rect x="0" y="0" width="24" height="24" fill="currentColor"/>"#, 24.0, 8),
    );

    // Non-finite numeric attributes fall back to defaults and are omitted from number lists.
    for (k, v) in [("x", "NaN"), ("y", "inf"), ("width", "-inf"), ("height", "1e40")] {
        assert_eq!(num(&format!(r#"<rect {k}="{v}"/>"#), k), 0.0);
    }
    for bad in ["NaN", "inf", "-inf", "NaN%", "inf%"] {
        assert_eq!(opacity(Some(bad)), 1.0);
    }
    assert_eq!(opacity(Some("50%")), 0.5);
    assert_eq!(numbers("1 NaN 2,inf -inf 1e40 3"), vec![1.0, 2.0, 3.0]);

    let default_stroke = cov(r#"<path d="M4 12h16" fill="none" stroke="currentColor" stroke-width="1" stroke-miterlimit="4"/>"#, 24.0, 24);
    let nan_stroke = cov(r#"<path d="M4 12h16" fill="none" stroke="currentColor" stroke-width="NaN" stroke-miterlimit="NaN"/>"#, 24.0, 24);
    let bad_miter = cov(r#"<path d="M4 12h16" fill="none" stroke="currentColor" stroke-width="inf" stroke-miterlimit="0"/>"#, 24.0, 24);
    let neg_miter = cov(r#"<path d="M4 12h16" fill="none" stroke="currentColor" stroke-width="-inf" stroke-miterlimit="-2"/>"#, 24.0, 24);
    assert_eq!(nan_stroke, default_stroke);
    assert_eq!(bad_miter, default_stroke);
    assert_eq!(neg_miter, default_stroke);

    // Stray `<` in text content does not swallow `</svg>` (including nested `<svg>`).
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16">1 < 2</svg>"#, 0.0), Some([0.0, 0.0, 16.0, 16.0]));
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16">1<2</svg>"#, 0.0), Some([0.0, 0.0, 16.0, 16.0]));
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16">1<·2</svg>"#, 0.0), Some([0.0, 0.0, 16.0, 16.0]));
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16"><title>a << 'b</title></svg>"#, 0.0), Some([0.0, 0.0, 16.0, 16.0]));
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16">a<"b</svg>"#, 0.0), Some([0.0, 0.0, 16.0, 16.0]));
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16"><svg viewBox="0 0 4 4">a < b</svg>c < d</svg>"#, 0.0), Some([0.0, 0.0, 16.0, 16.0]));
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16"><</svg>"#, 0.0), Some([0.0, 0.0, 16.0, 16.0]));
    assert_eq!(view_box::resolve(r#"<svg viewBox="0 0 16 16"><"#, 0.0), None);
}
