//! Render tests for presentation-attribute and CSS inheritance into `<mask>`, `<pattern>`, and
//! `<marker>` contents from their definition ancestors (not from the referencing element).

use crate::{SvgOptions, render_svg_rgba};

fn render_center(body: &str) -> [u8; 4] {
    render_center_with(body, &SvgOptions::default())
}

fn render_center_with(body: &str, opts: &SvgOptions) -> [u8; 4] {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12">{body}</svg>"#
    );
    let (w, h, _, rgba) = render_svg_rgba(svg.as_bytes(), 12, opts).expect("svg renders");
    let idx = (((h / 2) * w + (w / 2)) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn mask_inherits_fill_from_self_and_definition_ancestors() {
    let visible_cases = [
        (
            "mask fill attr",
            r##"<mask id="m" fill="#fff"><rect width="12" height="12"/></mask>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
        (
            "mask inline style",
            r##"<mask id="m" style="fill: #ffffff"><rect width="12" height="12"/></mask>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
        (
            "mask stylesheet rule",
            r##"<style>.reveal { fill: white; }</style>
                <mask id="m" class="reveal"><rect width="12" height="12"/></mask>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
        (
            "mask fill into use child",
            r##"<defs><rect id="r" width="12" height="12"/></defs>
                <mask id="m" fill="white"><use href="#r"/></mask>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
        (
            "mask fill overrides enclosing fill=none",
            r##"<defs><rect id="r" width="12" height="12"/></defs>
                <g fill="none">
                    <mask id="m" fill="white"><use href="#r"/></mask>
                    <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>
                </g>"##,
        ),
        (
            "ancestor group fill",
            r##"<g fill="white"><mask id="m"><rect width="12" height="12"/></mask></g>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
        (
            "display:none ancestor does not suppress mask",
            r##"<g display="none" fill="white"><mask id="m" display="none"><rect width="12" height="12"/></mask></g>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
        (
            "non-inherited opacity on mask is ignored by children",
            r##"<mask id="m" fill="white" opacity="0.2"><rect width="12" height="12"/></mask>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
        (
            "mask color and currentColor",
            r##"<g color="white"><mask id="m" fill="currentColor"><rect width="12" height="12"/></mask></g>
                <g color="black"><rect width="12" height="12" fill="#0f0" mask="url(#m)"/></g>"##,
        ),
        (
            "mask stroke inheritance",
            r##"<mask id="m" fill="none" stroke="white" stroke-width="12">
                    <line x1="0" y1="6" x2="12" y2="6"/>
                </mask>
                <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##,
        ),
    ];
    for (name, body) in visible_cases {
        assert_eq!(render_center(body), [0, 255, 0, 255], "{name}");
    }

    // Child fill overrides the inherited mask fill.
    let child_override = r##"<mask id="m" fill="white"><rect width="12" height="12" fill="black"/></mask>
        <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##;
    assert_eq!(render_center(child_override)[3], 0);

    // Properties do not inherit from the element referencing the mask.
    let no_ref_inherit = r##"<mask id="m"><rect width="12" height="12"/></mask>
        <g fill="white"><rect width="12" height="12" mask="url(#m)"/></g>"##;
    assert_eq!(render_center(no_ref_inherit)[3], 0);

    // Inherited fill-opacity attenuates the mask, while fill-rule="evenodd" punches out the center.
    let half_alpha = r##"<mask id="m" fill="white" fill-opacity="0.5"><rect width="12" height="12"/></mask>
        <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##;
    let px = render_center(half_alpha);
    assert!((115..=140).contains(&px[3]), "expected ~50% alpha, got {px:?}");

    let evenodd = r##"<mask id="m" fill="white" fill-rule="evenodd">
            <path d="M0 0H12V12H0Z M2 2H10V10H2Z"/>
        </mask>
        <rect width="12" height="12" fill="#0f0" mask="url(#m)"/>"##;
    assert_eq!(render_center(evenodd)[3], 0);
}

#[test]
fn mask_does_not_leak_referencing_current_color() {
    let body = r##"<mask id="m"><rect width="12" height="12" fill="currentColor"/></mask>
        <g color="white"><rect width="12" height="12" fill="#0f0" mask="url(#m)"/></g>"##;
    let black_root = SvgOptions {
        current_color: [0, 0, 0, 255],
        ..SvgOptions::default()
    };
    assert_eq!(render_center_with(body, &black_root)[3], 0);

    let white_root = SvgOptions {
        current_color: [255, 255, 255, 255],
        ..SvgOptions::default()
    };
    assert_eq!(render_center_with(body, &white_root), [0, 255, 0, 255]);
}

#[test]
fn pattern_inherits_style_from_definition_and_allows_child_override() {
    let own_fill = r##"<pattern id="p" width="12" height="12" patternUnits="userSpaceOnUse" fill="#ff0000" opacity="0.25">
            <rect width="12" height="12"/>
        </pattern>
        <rect width="12" height="12" fill="url(#p)"/>"##;
    assert_eq!(render_center(own_fill), [255, 0, 0, 255]);

    let ancestor_and_style = r##"<g fill="#0000ff">
            <pattern id="p" width="12" height="12" patternUnits="userSpaceOnUse">
                <rect width="12" height="12"/>
            </pattern>
        </g>
        <rect width="12" height="12" fill="url(#p)"/>"##;
    assert_eq!(render_center(ancestor_and_style), [0, 0, 255, 255]);

    let child_override = r##"<pattern id="p" width="12" height="12" patternUnits="userSpaceOnUse" style="fill:#ff0000">
            <rect width="12" height="12" fill="#00ff00"/>
        </pattern>
        <rect width="12" height="12" fill="url(#p)"/>"##;
    assert_eq!(render_center(child_override), [0, 255, 0, 255]);

    let href_template = r##"<defs>
            <pattern id="base" width="12" height="12" patternUnits="userSpaceOnUse" fill="#00ffff">
                <rect width="12" height="12"/>
            </pattern>
            <pattern id="derived" href="#base"/>
        </defs>
        <rect width="12" height="12" fill="url(#derived)"/>"##;
    assert_eq!(render_center(href_template), [0, 255, 255, 255]);

    let no_ref_inherit = r##"<pattern id="p" width="12" height="12" patternUnits="userSpaceOnUse">
            <rect width="12" height="12"/>
        </pattern>
        <g fill="#ff0000"><rect width="12" height="12" fill="url(#p)"/></g>"##;
    assert_eq!(render_center(no_ref_inherit), [0, 0, 0, 255]);
}

#[test]
fn marker_inherits_style_from_definition_and_allows_child_override() {
    let own_fill = r##"<marker id="k" markerWidth="12" markerHeight="12" refX="6" refY="6" markerUnits="userSpaceOnUse" fill="#ff00ff" opacity="0.2">
            <rect width="12" height="12"/>
        </marker>
        <path d="M6 6h0.1" fill="none" stroke="none" marker-start="url(#k)"/>"##;
    assert_eq!(render_center(own_fill), [255, 0, 255, 255]);

    let ancestor_fill = r##"<g style="color:#ffff00">
            <marker id="k" markerWidth="12" markerHeight="12" refX="6" refY="6" markerUnits="userSpaceOnUse" fill="currentColor">
                <rect width="12" height="12"/>
            </marker>
        </g>
        <path d="M6 6h0.1" fill="none" stroke="none" marker-start="url(#k)"/>"##;
    assert_eq!(render_center(ancestor_fill), [255, 255, 0, 255]);

    let child_override = r##"<marker id="k" markerWidth="12" markerHeight="12" refX="6" refY="6" markerUnits="userSpaceOnUse" fill="#ff0000">
            <rect width="12" height="12" fill="#0000ff"/>
        </marker>
        <path d="M6 6h0.1" fill="none" stroke="none" marker-start="url(#k)"/>"##;
    assert_eq!(render_center(child_override), [0, 0, 255, 255]);

    let no_ref_inherit = r##"<marker id="k" markerWidth="12" markerHeight="12" refX="6" refY="6" markerUnits="userSpaceOnUse">
            <rect width="12" height="12"/>
        </marker>
        <g fill="#ff0000"><path d="M6 6h0.1" stroke="none" marker-start="url(#k)"/></g>"##;
    assert_eq!(render_center(no_ref_inherit), [0, 0, 0, 255]);
}

#[cfg(feature = "animated")]
#[test]
fn animated_mask_fill_inherits_into_children() {
    use std::time::Duration;

    use crate::{CompiledSvg, RenderOptions};

    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12">
        <mask id="m" fill="#000000">
            <set attributeName="fill" to="#ffffff" begin="1s" fill="freeze"/>
            <rect width="12" height="12"/>
        </mask>
        <rect width="12" height="12" fill="#00ff00" mask="url(#m)"/>
    </svg>"##;
    let doc = CompiledSvg::parse(svg.as_bytes(), &SvgOptions::default()).expect("compile");
    let opts = RenderOptions {
        target_px: [12, 12],
        ..RenderOptions::default()
    };
    let center = |ms: u64| {
        let (w, h, rgba) = doc
            .render_rgba_at(Duration::from_millis(ms), &opts)
            .expect("render");
        let idx = (((h / 2) * w + (w / 2)) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    };
    assert_eq!(center(0)[3], 0);
    assert_eq!(center(1500), [0, 255, 0, 255]);
}
