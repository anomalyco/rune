//! Regression tests for CSS/presentation property inheritance into `<mask>`, `<pattern>`,
//! `<marker>`, and `<feImage>` referenced subtrees.

use crate::{RenderOptions, SvgDocument, SvgOptions, render_svg_rgba};

fn center_px(svg: &str, opts: &SvgOptions) -> [u8; 4] {
    let (w, h, _, px) = render_svg_rgba(svg.as_bytes(), 10, opts).expect("render svg");
    let idx = (((h / 2) * w + (w / 2)) * 4) as usize;
    [px[idx], px[idx + 1], px[idx + 2], px[idx + 3]]
}

fn wrap_10x10(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 10 10">{body}</svg>"#
    )
}

#[test]
fn mask_pattern_marker_and_symbol_inherit_fill_from_self_and_ancestors() {
    let opts = SvgOptions::default();
    let cases = [
        (
            "no mask",
            r##"<rect width="10" height="10" fill="#fff"/>"##,
        ),
        (
            "mask child has own fill",
            r##"<mask id="m"><rect width="10" height="10" fill="white"/></mask><rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
        ),
        (
            "mask fill inherited by rect",
            r##"<mask id="m" fill="white"><rect width="10" height="10"/></mask><rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
        ),
        (
            "mask fill inherited by use",
            r##"<defs><rect id="r" width="10" height="10"/></defs><mask id="m" fill="white"><use href="#r"/></mask><rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
        ),
        (
            "mask fill overrides enclosing g fill=none",
            r##"<defs><rect id="r" width="10" height="10"/></defs><g fill="none"><mask id="m" fill="white"><use href="#r"/></mask><rect width="10" height="10" fill="#fff" mask="url(#m)"/></g>"##,
        ),
        (
            "g fill inside mask",
            r##"<mask id="m"><g fill="white"><rect width="10" height="10"/></g></mask><rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
        ),
        (
            "mask inline style fill",
            r##"<mask id="m" style="fill:white"><rect width="10" height="10"/></mask><rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
        ),
        (
            "mask stylesheet rule fill",
            r##"<style>#m { fill: white; }</style><mask id="m"><rect width="10" height="10"/></mask><rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
        ),
        (
            "g fill around mask",
            r##"<g fill="white"><mask id="m"><rect width="10" height="10"/></mask></g><rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
        ),
        (
            "pattern own fill",
            r##"<pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse" fill="white"><rect width="10" height="10"/></pattern><rect width="10" height="10" fill="url(#p)"/>"##,
        ),
        (
            "g fill around pattern",
            r##"<g fill="white"><pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse"><rect width="10" height="10"/></pattern></g><rect width="10" height="10" fill="url(#p)"/>"##,
        ),
        (
            "pattern href template fill",
            r##"<defs><pattern id="base" width="10" height="10" patternUnits="userSpaceOnUse" fill="white"><rect width="10" height="10"/></pattern><pattern id="p" href="#base"/></defs><rect width="10" height="10" fill="url(#p)"/>"##,
        ),
        (
            "symbol own fill",
            r##"<symbol id="s" fill="white"><rect width="10" height="10"/></symbol><use href="#s"/>"##,
        ),
        (
            "marker own fill",
            r##"<marker id="k" markerWidth="10" markerHeight="10" refX="5" refY="5" markerUnits="userSpaceOnUse" fill="white"><rect width="10" height="10"/></marker><path d="M5 5h0.1" stroke="none" fill="none" marker-start="url(#k)"/>"##,
        ),
        (
            "g fill around marker",
            r##"<g fill="white"><marker id="k" markerWidth="10" markerHeight="10" refX="5" refY="5" markerUnits="userSpaceOnUse"><rect width="10" height="10"/></marker></g><path d="M5 5h0.1" stroke="none" fill="none" marker-start="url(#k)"/>"##,
        ),
        (
            "feImage element ref inherits from DOM ancestor",
            r##"<defs><g fill="white"><rect id="src" width="10" height="10"/></g><filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="#src"/></filter></defs><rect width="10" height="10" fill="#000" filter="url(#f)"/>"##,
        ),
    ];

    for (name, body) in cases {
        let svg = wrap_10x10(body);
        assert_eq!(
            center_px(&svg, &opts),
            [255, 255, 255, 255],
            "case `{name}` must paint a white square"
        );
    }
}

#[test]
fn referenced_resources_do_not_inherit_from_referencing_element_and_preserve_root_current_color() {
    let opts = SvgOptions::default();

    // Properties on the referencing element (fill="white", color="white") must NOT leak into
    // `<mask>`, `<pattern>`, or `<marker>` — their default fill remains black.
    let mask_ref_fill = wrap_10x10(
        r##"<defs><mask id="m"><rect width="10" height="10"/></mask></defs>
        <g fill="white" color="white"><rect width="10" height="10" mask="url(#m)"/></g>"##,
    );
    assert_eq!(center_px(&mask_ref_fill, &opts), [0, 0, 0, 0]);

    let mask_ref_color = wrap_10x10(
        r##"<defs><mask id="m" fill="currentColor"><rect width="10" height="10"/></mask></defs>
        <g color="white"><rect width="10" height="10" fill="#fff" mask="url(#m)"/></g>"##,
    );
    assert_eq!(center_px(&mask_ref_color, &opts), [0, 0, 0, 0]);

    let pat_ref_color = wrap_10x10(
        r##"<defs><pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse" fill="currentColor"><rect width="10" height="10"/></pattern></defs>
        <g color="white"><rect width="10" height="10" fill="url(#p)"/></g>"##,
    );
    assert_eq!(center_px(&pat_ref_color, &opts), [0, 0, 0, 255]);

    let marker_ref_color = wrap_10x10(
        r##"<defs><marker id="k" markerWidth="10" markerHeight="10" refX="5" refY="5" markerUnits="userSpaceOnUse" fill="currentColor"><rect width="10" height="10"/></marker></defs>
        <g color="white"><path d="M5 5h0.1" stroke="none" fill="none" marker-start="url(#k)"/></g>"##,
    );
    assert_eq!(center_px(&marker_ref_color, &opts), [0, 0, 0, 255]);

    // By contrast, `color="white"` on the resource itself or its DOM ancestor DOES drive
    // `currentColor` inside the resource.
    let mask_own_color = wrap_10x10(
        r##"<g color="white"><mask id="m" fill="currentColor"><rect width="10" height="10"/></mask></g>
        <rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
    );
    assert_eq!(center_px(&mask_own_color, &opts), [255, 255, 255, 255]);

    // When no DOM ancestor sets `color`, `fill="currentColor"` inside `<pattern>` stays symbolic
    // and responds to `RenderOptions::current_color`.
    let pat_root_current = wrap_10x10(
        r##"<defs><pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse" fill="currentColor"><rect width="10" height="10"/></pattern></defs>
        <rect width="10" height="10" fill="url(#p)"/>"##,
    );
    let doc = SvgDocument::parse(pat_root_current.as_bytes(), &opts).expect("compile");
    let (_, _, rgba) = doc
        .render_rgba(&RenderOptions {
            target_px: [10, 10],
            current_color: Some([0, 255, 0, 255]),
            ..Default::default()
        })
        .expect("render");
    let idx = ((5 * 10 + 5) * 4) as usize;
    assert_eq!(&rgba[idx..idx + 4], &[0, 255, 0, 255]);
}

#[test]
fn display_none_on_defs_or_group_does_not_suppress_referenced_mask_and_opacity_inherit_works() {
    let opts = SvgOptions::default();

    // CSS Masking 1 / SVG 2: `display: none` on a `<mask>` or its ancestors does not stop
    // referencing the mask, and inherited `fill` still flows through.
    let hidden_defs_mask = wrap_10x10(
        r##"<g display="none" fill="white"><mask id="m" display="none"><rect width="10" height="10"/></mask></g>
        <rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
    );
    assert_eq!(center_px(&hidden_defs_mask, &opts), [255, 255, 255, 255]);

    // Explicit `opacity="inherit"` on a child inside `<mask opacity="0.5">` inherits `0.5`.
    let inherited_opacity = wrap_10x10(
        r##"<mask id="m" fill="white" opacity="0.5"><rect width="10" height="10" opacity="inherit"/></mask>
        <rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
    );
    let px = center_px(&inherited_opacity, &opts);
    assert!(
        (120..=136).contains(&px[3]),
        "expected ~50% alpha via inherited mask opacity, got {px:?}"
    );
}

#[cfg(feature = "animated")]
#[test]
fn animated_fill_on_mask_propagates_to_mask_children() {
    use std::time::Duration;

    let svg = wrap_10x10(
        r##"<defs>
            <mask id="m" fill="#000000">
                <animate attributeName="fill" from="#000000" to="#ffffff" dur="1s" fill="freeze"/>
                <rect width="10" height="10"/>
            </mask>
        </defs>
        <rect width="10" height="10" fill="#fff" mask="url(#m)"/>"##,
    );
    let doc = SvgDocument::parse(svg.as_bytes(), &SvgOptions::default()).expect("compile");
    let ro = RenderOptions {
        target_px: [10, 10],
        ..Default::default()
    };
    let (_, _, px0) = doc.render_rgba_at(Duration::ZERO, &ro).expect("render t=0");
    let (_, _, px1) = doc
        .render_rgba_at(Duration::from_secs(1), &ro)
        .expect("render t=1");
    let idx = ((5 * 10 + 5) * 4) as usize;
    assert_eq!(&px0[idx..idx + 4], &[0, 0, 0, 0]);
    assert_eq!(&px1[idx..idx + 4], &[255, 255, 255, 255]);
}
