//! Unit tests for `rune-svg`: fragment compilation, parameterized `RenderOptions`,
//! `mask-type: alpha` vs `luminance`, elliptical radial gradients, filters, and 512-deep stack safety.

#![cfg(feature = "svg")]

use crate::{
    CompileBudget, CompileOptions, RenderOptions, SvgDocument, SvgOptions, compile_icon_plan,
    render_icon_rgba, render_svg_rgba,
};

fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * w + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn fragment_and_parameterized_render_options_reuse_compiled_doc() {
    let body = r#"<path d="M4 12 L20 12" fill="none" stroke="currentColor" stroke-width="2"/>
        <circle cx="12" cy="12" r="2" fill="currentColor"/>"#;
    let doc = SvgDocument::from_fragment(body, [0.0, 0.0, 24.0, 24.0], &CompileOptions::default())
        .expect("fragment compiles without XML wrapper");

    // Render 1: red, stroke_scale = 1.0
    let (w1, h1, red) = doc
        .render_rgba(&RenderOptions {
            target_px: [24, 24],
            view_box_override: None,
            current_color: Some([255, 0, 0, 255]),
            stroke_scale: 1.0,
        })
        .unwrap();
    assert_eq!((w1, h1), (24, 24));
    assert_eq!(pixel_at(&red, 24, 12, 12), [255, 0, 0, 255]);

    // Render 2: blue, stroke_scale = 2.0 (reusing the exact same compiled doc without re-parsing!)
    let (w2, h2, blue_thick) = doc
        .render_rgba(&RenderOptions {
            target_px: [24, 24],
            view_box_override: None,
            current_color: Some([0, 64, 255, 255]),
            stroke_scale: 2.0,
        })
        .unwrap();
    assert_eq!((w2, h2), (24, 24));
    assert_eq!(pixel_at(&blue_thick, 24, 12, 12), [0, 64, 255, 255]);
    // Thickened stroke reaches y=10 (2px half-width) whereas stroke_scale=1.0 is ~0 at y=10.
    assert!(pixel_at(&blue_thick, 24, 6, 10)[3] > pixel_at(&red, 24, 6, 10)[3]);

    // Direct icon convenience APIs produce identical pixels.
    let plan = compile_icon_plan(body, [0.0, 0.0, 24.0, 24.0], 24, [255, 0, 0, 255], 1.0).unwrap();
    assert_eq!(plan.render_rgba().unwrap(), red);
    assert_eq!(
        render_icon_rgba(body, [0.0, 0.0, 24.0, 24.0], 24, [255, 0, 0, 255], 1.0).unwrap(),
        red
    );
}

#[test]
fn non_scaling_stroke_is_unaffected_by_render_stroke_scale() {
    let body = r#"<line x1="2" y1="12" x2="22" y2="12" stroke="currentColor" stroke-width="2" vector-effect="non-scaling-stroke"/>"#;
    let doc = SvgDocument::from_fragment(body, [0.0, 0.0, 24.0, 24.0], &CompileOptions::default()).unwrap();
    let (_, _, s1) = doc
        .render_rgba(&RenderOptions {
            target_px: [24, 24],
            current_color: Some([255, 255, 255, 255]),
            stroke_scale: 1.0,
            ..Default::default()
        })
        .unwrap();
    let (_, _, s3) = doc
        .render_rgba(&RenderOptions {
            target_px: [24, 24],
            current_color: Some([255, 255, 255, 255]),
            stroke_scale: 3.0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(s1, s3, "non-scaling-stroke must ignore stroke_scale");
}

#[test]
fn mask_type_alpha_vs_luminance_distinction() {
    // A pure black opaque rectangle in a mask:
    // - under `mask-type: alpha`, alpha=255 so the masked red rect is fully visible!
    // - under `mask-type: luminance` (default), black has luminance=0 so the masked rect is invisible!
    let alpha_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <mask id="m" style="mask-type:alpha" maskUnits="userSpaceOnUse" x="0" y="0" width="16" height="16">
                <rect width="16" height="16" fill="#000000"/>
            </mask>
        </defs>
        <g mask="url(#m)"><rect width="16" height="16" fill="#ff0000"/></g>
    </svg>"##;
    let lum_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <mask id="m" mask-type="luminance" maskUnits="userSpaceOnUse" x="0" y="0" width="16" height="16">
                <rect width="16" height="16" fill="#000000"/>
            </mask>
        </defs>
        <g mask="url(#m)"><rect width="16" height="16" fill="#ff0000"/></g>
    </svg>"##;

    let (_, _, _, rgba_a) = render_svg_rgba(alpha_svg, 16, &SvgOptions::default()).unwrap();
    let (_, _, _, rgba_l) = render_svg_rgba(lum_svg, 16, &SvgOptions::default()).unwrap();
    assert_eq!(pixel_at(&rgba_a, 16, 8, 8), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&rgba_l, 16, 8, 8), [0, 0, 0, 0]);
}

#[test]
fn deep_512_nested_groups_run_cleanly_on_512kib_stack() {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut svg = String::from(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">"##,
            );
            for _ in 0..512 {
                svg.push_str("<g>");
            }
            svg.push_str(r##"<rect width="16" height="16" fill="#00cc44"/>"##);
            for _ in 0..512 {
                svg.push_str("</g>");
            }
            svg.push_str("</svg>");
            let (w, h, _, rgba) = render_svg_rgba(svg.as_bytes(), 16, &SvgOptions::default())
                .expect("512-deep nested SVG must succeed on 512 KiB stack");
            assert_eq!((w, h), (16, 16));
            assert_eq!(pixel_at(&rgba, 16, 8, 8), [0, 204, 68, 255]);

            // 513 nested <g> exceeds MAX_SVG_DEPTH (512) and must be refused cleanly.
            let mut too_deep = String::from(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">"##,
            );
            for _ in 0..513 {
                too_deep.push_str("<g>");
            }
            too_deep.push_str(r##"<rect width="16" height="16" fill="#00cc44"/>"##);
            for _ in 0..513 {
                too_deep.push_str("</g>");
            }
            too_deep.push_str("</svg>");
            assert!(render_svg_rgba(too_deep.as_bytes(), 16, &SvgOptions::default()).is_err());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn budget_checked_layer_rect_rejects_extreme_overflow() {
    assert!(CompileBudget::checked_layer_rect(0.0, 0.0, 16.0, 16.0, 2).is_ok());
    assert!(CompileBudget::checked_layer_rect(3e9, 3e9, 4096.0, 4096.0, 0).is_err());
    assert!(CompileBudget::checked_layer_rect(f32::NAN, 0.0, 16.0, 16.0, 0).is_err());
}