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

#[test]
fn nested_mask_clip_pattern_filter_use_on_512kib_stack() {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
                <defs>
                    <clipPath id="c0"><rect x="2" y="2" width="60" height="60"/></clipPath>
                    <clipPath id="c1" clip-path="url(#c0)"><rect x="4" y="4" width="56" height="56"/></clipPath>
                    <pattern id="pat" width="8" height="8" patternUnits="userSpaceOnUse">
                        <rect width="8" height="8" fill="#1d4ed8"/>
                        <rect width="4" height="4" fill="#60a5fa"/>
                    </pattern>
                    <mask id="m0" mask-type="alpha" maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64">
                        <rect x="6" y="6" width="52" height="52" fill="#000"/>
                    </mask>
                    <mask id="m1" mask-type="alpha" mask="url(#m0)" maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64">
                        <rect x="8" y="8" width="48" height="48" fill="#000"/>
                    </mask>
                    <rect id="src_el" x="12" y="12" width="40" height="40" fill="url(#pat)"/>
                    <filter id="flt">
                        <feImage href="#src_el" result="img"/>
                        <feGaussianBlur in="img" stdDeviation="0.5"/>
                    </filter>
                    <g id="u0"><rect x="10" y="10" width="44" height="44" fill="url(#pat)"/></g>
                </defs>
                <g clip-path="url(#c1)" mask="url(#m1)" filter="url(#flt)">
                    <use href="#u0"/>
                </g>
            </svg>"##;
            let (w, h, _, rgba) = render_svg_rgba(svg, 64, &SvgOptions::default())
                .expect("nested mask+clip+pattern+filter+feImage+use must run iteratively on 512 KiB stack");
            assert_eq!((w, h), (64, 64));
            assert!(pixel_at(&rgba, 64, 32, 32)[3] > 200);
            // Outside mask/clip bounds must be transparent.
            assert_eq!(pixel_at(&rgba, 64, 1, 1)[3], 0);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn filter_feimage_cycle_is_broken_by_shared_guard() {
    let cyclic = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
        <defs>
            <filter id="f"><feImage href="#g"/></filter>
        </defs>
        <g id="g" filter="url(#f)">
            <rect width="32" height="32" fill="#22c55e"/>
        </g>
    </svg>"##;
    let (w, h, _, rgba) = render_svg_rgba(cyclic, 32, &SvgOptions::default())
        .expect("cyclic <filter>/<feImage>/<g> must break cleanly without hanging or overflowing");
    assert_eq!((w, h), (32, 32));
    assert_eq!(rgba.len(), 32 * 32 * 4);
}

#[test]
fn filter_runs_before_clip_path_and_mask() {
    // A blurred red rect inside a sharp clipPath: because filter runs BEFORE clip-path per SVG 1.1,
    // pixels outside the clip boundary must remain completely transparent (no blur bleed outside clip).
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
        <defs>
            <filter id="b"><feGaussianBlur stdDeviation="3"/></filter>
            <clipPath id="c"><rect x="10" y="10" width="12" height="12"/></clipPath>
        </defs>
        <g filter="url(#b)" clip-path="url(#c)">
            <rect x="8" y="8" width="16" height="16" fill="#ff0000"/>
        </g>
    </svg>"##;
    let (_, _, _, rgba) = render_svg_rgba(svg, 32, &SvgOptions::default()).unwrap();
    assert!(pixel_at(&rgba, 32, 16, 16)[0] > 200);
    assert_eq!(pixel_at(&rgba, 32, 8, 16)[3], 0, "blur must not bleed past clipPath");
    assert_eq!(pixel_at(&rgba, 32, 24, 16)[3], 0, "blur must not bleed past clipPath");
}

#[test]
fn object_bounding_box_unitless_lengths_and_root_svg_layer() {
    // Unitless x="0.25" width="0.5" under maskUnits="objectBoundingBox" covers [8..24] on a 32x32 rect.
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" opacity="0.5">
        <defs>
            <mask id="m" maskUnits="objectBoundingBox" x="0.25" y="0" width="0.5" height="1">
                <rect x="0" y="0" width="32" height="32" fill="#ffffff"/>
            </mask>
        </defs>
        <rect x="0" y="0" width="32" height="32" fill="#ff0000" mask="url(#m)"/>
    </svg>"##;
    let (_, _, _, rgba) = render_svg_rgba(svg, 32, &SvgOptions::default()).unwrap();
    // Outside [8..24]: transparent.
    assert_eq!(pixel_at(&rgba, 32, 4, 16)[3], 0);
    assert_eq!(pixel_at(&rgba, 32, 28, 16)[3], 0);
    // Inside [8..24]: root <svg opacity="0.5"> makes alpha ~128!
    let center = pixel_at(&rgba, 32, 16, 16);
    assert!((120..=136).contains(&center[3]), "expected root opacity ~0.5, got {center:?}");
}

#[test]
fn fragment_enforces_max_bytes_and_live_filter_budget_enforces_max_alloc() {
    let mut opts = CompileOptions::default();
    opts.budget.max_bytes = 32;
    let big = "<rect width=\"1\" height=\"1\" fill=\"#ff0000\"/>".repeat(4);
    assert!(
        SvgDocument::from_fragment(&big, [0.0, 0.0, 16.0, 16.0], &opts).is_err(),
        "from_fragment must enforce budget.max_bytes"
    );

    // Filter blur allocates working buffers; a tiny max_alloc_bytes (just enough for canvas, not blur)
    // must be refused before allocating filter intermediates.
    let mut tight = SvgOptions::default();
    tight.budget.max_alloc_bytes = 32 * 32 * 4 * 2; // room for 2 planes, not canvas + layer + blur scratch
    let blur_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
        <defs><filter id="b"><feGaussianBlur stdDeviation="2"/></filter></defs>
        <g filter="url(#b)"><rect width="32" height="32" fill="#f00"/></g>
    </svg>"##;
    assert!(render_svg_rgba(blur_svg, 32, &tight).is_err());
}

#[test]
fn standalone_jpeg_and_webp_header_probes_reject_oversized_embedded_images() {
    // Minimal JPEG with SOF0 declaring 20000x20000
    let jpeg: Vec<u8> = vec![
        0xFF, 0xD8, // SOI
        0xFF, 0xC0, // SOF0
        0x00, 0x0B, // length = 11
        0x08, // precision
        0x4E, 0x20, // height = 20000
        0x4E, 0x20, // width = 20000
        0x01, 0x01, 0x11, 0x00,
        0xFF, 0xD9, // EOI
    ];
    // Minimal WebP VP8X declaring 20000x20000
    let mut webp = Vec::new();
    webp.extend_from_slice(b"RIFF");
    webp.extend_from_slice(&22u32.to_le_bytes());
    webp.extend_from_slice(b"WEBP");
    webp.extend_from_slice(b"VP8X");
    webp.extend_from_slice(&10u32.to_le_bytes());
    webp.extend_from_slice(&[0u8; 4]);
    let dim = 19_999u32; // stored as dim - 1
    webp.extend_from_slice(&[dim as u8, (dim >> 8) as u8, (dim >> 16) as u8]);
    webp.extend_from_slice(&[dim as u8, (dim >> 8) as u8, (dim >> 16) as u8]);

    let b64 = |bytes: &[u8]| -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in bytes.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (if c.len() > 1 { u32::from(c[1]) << 8 } else { 0 })
                | (if c.len() > 2 { u32::from(c[2]) } else { 0 });
            s.push(T[((n >> 18) & 63) as usize] as char);
            s.push(T[((n >> 12) & 63) as usize] as char);
            s.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
            s.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
        }
        s
    };

    for (mime, data) in [("image/jpeg", &jpeg), ("image/webp", &webp)] {
        let doc = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
                <image width="16" height="16" href="data:{mime};base64,{}"/>
            </svg>"#,
            b64(data)
        );
        assert!(
            render_svg_rgba(doc.as_bytes(), 16, &SvgOptions::default()).is_err(),
            "oversized embedded {mime} must be rejected without raster decoder"
        );
    }
}

#[test]
fn nested_clip_path_intersects_child_and_parent_clips_instead_of_unioning() {
    // 1. Child shape inside <clipPath id="outer"> carries clip-path="url(#inner)":
    //    outer rect covers y=0..8 (top half), inner rect covers x=0..8 (left half).
    //    SVG spec requires the INTERSECTION (top-left 8x8 quadrant only), never the union.
    let child_nested = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <clipPath id="inner"><rect x="0" y="0" width="8" height="16"/></clipPath>
            <clipPath id="outer"><rect x="0" y="0" width="16" height="8" clip-path="url(#inner)"/></clipPath>
        </defs>
        <rect width="16" height="16" fill="#00ff00" clip-path="url(#outer)"/>
    </svg>"##;
    let (w, h, _, rgba) = render_svg_rgba(child_nested, 16, &SvgOptions::default()).unwrap();
    assert_eq!((w, h), (16, 16));
    let px = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * 16 + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };
    assert_eq!(px(4, 4), [0, 255, 0, 255], "top-left intersection must be opaque green");
    assert_eq!(px(12, 4)[3], 0, "top-right outside inner clip must be transparent");
    assert_eq!(px(4, 12)[3], 0, "bottom-left outside outer clip must be transparent");
    assert_eq!(px(12, 12)[3], 0, "bottom-right outside both clips must be transparent");

    // 2. Sibling shapes inside <clipPath id="outer"> still UNION while each child intersects its own clip-path.
    let sibling_union = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <clipPath id="left"><rect x="0" y="0" width="8" height="16"/></clipPath>
            <clipPath id="combo">
                <rect x="0" y="0" width="16" height="8" clip-path="url(#left)"/>
                <rect x="8" y="8" width="8" height="8"/>
            </clipPath>
        </defs>
        <rect width="16" height="16" fill="#00ff00" clip-path="url(#combo)"/>
    </svg>"##;
    let (_, _, _, rgba2) = render_svg_rgba(sibling_union, 16, &SvgOptions::default()).unwrap();
    let px2 = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * 16 + x) * 4) as usize;
        [rgba2[i], rgba2[i + 1], rgba2[i + 2], rgba2[i + 3]]
    };
    assert_eq!(px2(4, 4), [0, 255, 0, 255], "first child intersection");
    assert_eq!(px2(12, 12), [0, 255, 0, 255], "second sibling unioned");
    assert_eq!(px2(12, 4)[3], 0, "top-right clipped by #left");
    assert_eq!(px2(4, 12)[3], 0, "bottom-left outside both");
}

#[test]
fn deeply_curved_stroked_svg_path_runs_safely_on_2mib_worker_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            // High-curvature cusping cubics + tight loops + round joins + dashes to stress
            // path_stroke/stroker/curves.rs recursive subdivision depth on a 2 MiB worker stack.
            let mut d = String::from("M 2 2 ");
            for i in 0..64 {
                let y = 2.0 + (i as f32) * 0.9;
                d.push_str(&format!(
                    "C 120 {y:.2} -60 {:.2} 62 {:.2} C -40 {:.2} 100 {y:.2} 2 {:.2} ",
                    y + 0.15,
                    y + 0.3,
                    y + 0.45,
                    y + 0.6
                ));
            }
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
                    <path d="{d}" fill="none" stroke="#ff5500" stroke-width="2.5"
                          stroke-linecap="round" stroke-linejoin="round" stroke-dasharray="3 1.5"/>
                </svg>"##
            );
            let (w, h, _, rgba) = render_svg_rgba(svg.as_bytes(), 64, &SvgOptions::default())
                .expect("deeply curved stroked path must render on 2 MiB stack");
            assert_eq!((w, h), (64, 64));
            assert!(rgba.chunks_exact(4).any(|p| p[3] > 200), "expected stroked ink");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn marker_viewbox_clips_in_viewport_space_for_positive_and_negative_origins() {
    // Positive non-zero viewBox origin (10, 10, 20, 20) mapped to 10x10 viewport centered at (20, 20):
    // red rect fills viewBox [10..30] -> canvas [15..25]; green overflow rect at [30..40] must clip.
    let pos_origin = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
        <defs>
            <marker id="pos" viewBox="10 10 20 20" refX="20" refY="20"
                    markerWidth="10" markerHeight="10" markerUnits="userSpaceOnUse">
                <rect x="10" y="10" width="20" height="20" fill="#ff0000"/>
                <rect x="30" y="10" width="10" height="20" fill="#00ff00"/>
            </marker>
        </defs>
        <path d="M 10 20 L 20 20" fill="none" stroke="none" marker-end="url(#pos)"/>
    </svg>"##;
    let (w, h, _, rgba_pos) = render_svg_rgba(pos_origin, 40, &SvgOptions::default()).unwrap();
    assert_eq!((w, h), (40, 40));
    assert_eq!(pixel_at(&rgba_pos, 40, 20, 20), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&rgba_pos, 40, 16, 16), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&rgba_pos, 40, 23, 23), [255, 0, 0, 255]);
    assert_eq!(
        pixel_at(&rgba_pos, 40, 27, 20)[3],
        0,
        "geometry beyond positive-origin marker viewport must be clipped"
    );

    // Negative viewBox origin (-10, -10, 20, 20) mapped to 10x10 viewport centered at (20, 20):
    // both negative quadrant (17, 17) and positive quadrant (23, 23) must be visible; overflow clipped.
    let neg_origin = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
        <defs>
            <marker id="neg" viewBox="-10 -10 20 20" refX="0" refY="0"
                    markerWidth="10" markerHeight="10" markerUnits="userSpaceOnUse">
                <rect x="-10" y="-10" width="20" height="20" fill="#0000ff"/>
                <rect x="-20" y="-10" width="10" height="20" fill="#00ff00"/>
            </marker>
        </defs>
        <path d="M 10 20 L 20 20" fill="none" stroke="none" marker-end="url(#neg)"/>
    </svg>"##;
    let (_, _, _, rgba_neg) = render_svg_rgba(neg_origin, 40, &SvgOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&rgba_neg, 40, 17, 17),
        [0, 0, 255, 255],
        "negative-quadrant marker viewBox content must not be clipped away"
    );
    assert_eq!(pixel_at(&rgba_neg, 40, 23, 23), [0, 0, 255, 255]);
    assert_eq!(
        pixel_at(&rgba_neg, 40, 12, 20)[3],
        0,
        "geometry before negative-origin marker viewport must be clipped"
    );

    // Percentage lengths on marker children must resolve against the marker's inner viewBox [20, 20],
    // not the outer 40x40 canvas viewport.
    let pct_child = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
        <defs>
            <marker id="pct" viewBox="0 0 20 20" refX="10" refY="10"
                    markerWidth="10" markerHeight="10" markerUnits="userSpaceOnUse">
                <rect x="0" y="0" width="50%" height="100%" fill="#ff00ff"/>
            </marker>
        </defs>
        <path d="M 10 20 L 20 20" fill="none" stroke="none" marker-end="url(#pct)"/>
    </svg>"##;
    let (_, _, _, rgba_pct) = render_svg_rgba(pct_child, 40, &SvgOptions::default()).unwrap();
    assert_eq!(pixel_at(&rgba_pct, 40, 17, 20), [255, 0, 255, 255]);
    assert_eq!(
        pixel_at(&rgba_pct, 40, 23, 20)[3],
        0,
        "50% width inside marker viewBox must cover only the left half"
    );
}

#[test]
fn css_comment_stripping_preserves_quoted_utf8_and_escaped_multibyte_chars() {
    let mut rules = Vec::new();
    let mut budget = crate::css::parse::SheetBudget::default();
    let css = r#"/* leading */ text { font-family: "Noto Sans 日本語", 'Кириллица', "Café \é", "/* 中文 */"; /* trailing */ fill: #ff0000; }"#;
    crate::css::parse::parse_stylesheet(css, &mut rules, &mut budget).unwrap();
    assert_eq!(rules.len(), 1);
    let font_decl = rules[0]
        .declarations
        .iter()
        .find(|d| d.property.as_ref() == "font-family")
        .expect("font-family declaration");
    assert_eq!(
        font_decl.value.as_ref(),
        r#""Noto Sans 日本語", 'Кириллица', "Café \é", "/* 中文 */""#
    );
    let fill_decl = rules[0]
        .declarations
        .iter()
        .find(|d| d.property.as_ref() == "fill")
        .expect("fill declaration");
    assert_eq!(fill_decl.value.as_ref(), "#ff0000");

    let inline = r#"/* lead */ font-family: "日本語", 'Привет', "naïve \ü"; /* mid */ fill: #00ff00;"#;
    let inline_decls = crate::css::parse::parse_inline_style(inline).unwrap();
    let inline_font = inline_decls
        .iter()
        .find(|d| d.property.as_ref() == "font-family")
        .expect("inline font-family");
    assert_eq!(
        inline_font.value.as_ref(),
        r#""日本語", 'Привет', "naïve \ü""#
    );

    // End-to-end render with a <style> comment and quoted non-ASCII font names.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <style>/* comment */ .box { font-family: "日本語", 'Кириллица', "Café"; fill: #11aa22; }</style>
        <rect class="box" width="16" height="16"/>
    </svg>"##;
    let (_, _, _, rgba) = render_svg_rgba(svg.as_bytes(), 16, &SvgOptions::default()).unwrap();
    assert_eq!(pixel_at(&rgba, 16, 8, 8), [0x11, 0xaa, 0x22, 0xff]);
}

#[cfg(feature = "text")]
#[test]
fn text_tspan_whitespace_streaming_preserve_and_empty_lead_coord_carry() {
    use crate::compile::defs::DefsTable;
    use crate::compile::style::InheritedStyle;
    use crate::css::Stylesheet;
    use crate::text::layout::{TextSpanRun, collect_text_runs};
    use crate::xml::{NodeId, NsKind, XmlDoc};

    let collect = |svg: &str| -> Vec<TextSpanRun> {
        let mut budget = CompileBudget::default();
        let doc = XmlDoc::parse(svg, &mut budget).unwrap();
        let defs = DefsTable::build(&doc);
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
        let text_node = (0..doc.nodes.len() as NodeId)
            .find(|&id| {
                matches!(doc.element_tag(id), Some((NsKind::Svg, "text")))
                    && doc.node(id).parent == Some(doc.root)
            })
            .expect("top-level <text> element");
        let mut style = InheritedStyle::root([0, 0, 0, 255]);
        if let Some(sp) = doc.xml_attr(text_node, "space") {
            style.xml_space_preserve = sp == "preserve";
        }
        let mut runs = Vec::new();
        collect_text_runs(
            &doc,
            &sheet,
            &defs,
            text_node,
            &[doc.root, text_node],
            &style,
            [200.0, 100.0],
            &mut budget,
            &mut runs,
        )
        .unwrap();
        runs
    };

    let joined = |runs: &[TextSpanRun]| -> String {
        runs.iter().map(|r| r.text.as_str()).collect()
    };

    // 1. Cross-<tspan> boundary spaces are preserved as a single space (never trimmed per-leaf).
    assert_eq!(
        joined(&collect(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><text>Hello <tspan>world</tspan></text></svg>"#
        )),
        "Hello world"
    );
    assert_eq!(
        joined(&collect(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><text><tspan>Hello</tspan> <tspan>world</tspan></text></svg>"#
        )),
        "Hello world"
    );
    assert_eq!(
        joined(&collect(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><text>   Hello   <tspan>   world   </tspan>   </text></svg>"#
        )),
        "Hello world"
    );

    // 2. <tref> participates in the same whitespace stream.
    assert_eq!(
        joined(&collect(
            r##"<svg xmlns="http://www.w3.org/2000/svg">
                <defs><text id="t">  world  </text></defs>
                <text>Hello <tref href="#t"/>!</text>
            </svg>"##
        )),
        "Hello world !"
    );

    // 3. xml:space="preserve" keeps spaces intact and is never trimmed by trailing default trim.
    let preserved = collect(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><text xml:space="preserve">  A   B  </text></svg>"#,
    );
    assert_eq!(joined(&preserved), "  A   B  ");

    let trailing_preserve = collect(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><text>Hi <tspan xml:space="preserve">  </tspan></text></svg>"#,
    );
    assert_eq!(joined(&trailing_preserve), "Hi   ");

    let trailing_default_after_preserve = collect(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><text><tspan xml:space="preserve">Hi</tspan>   </text></svg>"#,
    );
    assert_eq!(joined(&trailing_default_after_preserve), "Hi");

    // 4. Leading default whitespace collapsing to empty must carry pending x/y/dx/dy into
    // descendant text inside the same <tspan> subtree.
    let nested_lead = collect(
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><text><tspan x=\"50\" y=\"30\" dx=\"4\" dy=\"2\">\n <tspan>Hi</tspan></tspan></text></svg>",
    );
    assert_eq!(nested_lead.len(), 1);
    assert_eq!(nested_lead[0].text, "Hi");
    assert_eq!(nested_lead[0].new_x, Some(50.0));
    assert_eq!(nested_lead[0].new_y, Some(30.0));
    assert_eq!(nested_lead[0].dx, 4.0);
    assert_eq!(nested_lead[0].dy, 2.0);

    // 5. Empty <tspan>, whitespace-only <tspan>, and unresolved <tref> must NOT leak pending
    // coordinates into following sibling text outside that element.
    let empty_tspan_sibling = collect(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><text>A<tspan x="80" dx="12"/>B</text></svg>"#,
    );
    assert_eq!(empty_tspan_sibling.len(), 2);
    assert_eq!(empty_tspan_sibling[0].text, "A");
    assert_eq!(empty_tspan_sibling[1].text, "B");
    assert_eq!(empty_tspan_sibling[1].new_x, None);
    assert_eq!(empty_tspan_sibling[1].dx, 0.0);

    let ws_only_sibling = collect(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><text><tspan x="50">   </tspan><tspan>World</tspan></text></svg>"#,
    );
    assert_eq!(ws_only_sibling.len(), 1);
    assert_eq!(ws_only_sibling[0].text, "World");
    assert_eq!(ws_only_sibling[0].new_x, None);

    let unresolved_tref = collect(
        r##"<svg xmlns="http://www.w3.org/2000/svg"><text>A<tref x="80" dx="12" href="#missing"/>B</text></svg>"##,
    );
    assert_eq!(unresolved_tref.len(), 2);
    assert_eq!(unresolved_tref[0].text, "A");
    assert_eq!(unresolved_tref[1].text, "B");
    assert_eq!(unresolved_tref[1].new_x, None);
    assert_eq!(unresolved_tref[1].dx, 0.0);

    // Empty inner <tspan x="80"/> inside outer <tspan x="50"> restores outer pending x=50.
    let nested_empty_restores_outer = collect(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><text><tspan x="50"><tspan x="80"/>Hi</tspan></text></svg>"#,
    );
    assert_eq!(nested_empty_restores_outer.len(), 1);
    assert_eq!(nested_empty_restores_outer[0].text, "Hi");
    assert_eq!(nested_empty_restores_outer[0].new_x, Some(50.0));
}

#[test]
fn pixmap_unpremul_lut_and_linear_premul_match_exact_math() {
    // Verify exact rational match across representative alpha values (1..=254) and 0/255 edges.
    let mut pm = crate::Pixmap::new(256, 3).expect("alloc pixmap");
    for x in 0..256u32 {
        let a = x as u8;
        let idx0 = (x as usize) * 4;
        pm.data_mut()[idx0..idx0 + 4].copy_from_slice(&[a / 2, a, (a / 3), a]);
        let idx1 = (256 + x as usize) * 4;
        pm.data_mut()[idx1..idx1 + 4].copy_from_slice(&[x as u8, 255 - x as u8, 128, 255]);
        let idx2 = (512 + x as usize) * 4;
        pm.data_mut()[idx2..idx2 + 4].copy_from_slice(&[99, 88, 77, 0]);
    }
    let straight_copy = pm.to_straight_rgba();
    let mut linear_copy = vec![0u8; pm.data().len()];
    let has_alpha_copy = pm.to_linear_premul_into(&mut linear_copy);
    assert!(has_alpha_copy);

    let (linear_owned, has_alpha_owned) = pm.clone().into_linear_premul();
    assert_eq!(has_alpha_owned, has_alpha_copy);
    assert_eq!(linear_owned, linear_copy);

    let straight_owned = pm.into_straight_rgba();
    assert_eq!(straight_owned, straight_copy);

    for x in 0..256usize {
        let a = x as u32;
        let p = &straight_owned[x * 4..x * 4 + 4];
        if a == 0 {
            assert_eq!(p, &[0, 0, 0, 0]);
        } else if a == 255 {
            assert_eq!(p, &[127, 255, 85, 255]);
        } else {
            for (ch_i, c) in [a / 2, a, a / 3].into_iter().enumerate() {
                let expected = ((2 * c * 255 + a) / (2 * a)).min(255) as u8;
                assert_eq!(p[ch_i], expected, "mismatch at a={a} ch={ch_i}");
            }
            assert_eq!(p[3], a as u8);
        }
        // Opaque row passes through unchanged in both straight and linear-premul.
        let op = &linear_owned[(256 + x) * 4..(256 + x) * 4 + 4];
        assert_eq!(op, &[x as u8, (255 - x) as u8, 128, 255]);
        // Zero-alpha row zeroes RGB.
        let zp = &linear_owned[(512 + x) * 4..(512 + x) * 4 + 4];
        assert_eq!(zp, &[0, 0, 0, 0]);
    }
}

#[test]
fn compiled_svg_render_enforces_tighter_caller_budget_and_estimates_heap() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <defs>
            <linearGradient id="g"><stop offset="0%" stop-color="#f00"/><stop offset="100%" stop-color="#00f"/></linearGradient>
            <clipPath id="c"><rect x="4" y="4" width="56" height="56"/></clipPath>
            <filter id="f"><feGaussianBlur in="SourceGraphic" stdDeviation="1" result="b"/></filter>
        </defs>
        <g clip-path="url(#c)" filter="url(#f)">
            <rect width="64" height="64" fill="url(#g)" stroke="#000" stroke-dasharray="2 2"/>
        </g>
    </svg>"##;
    let permissive = SvgOptions::default();
    let compiled = crate::compile_svg(svg, &permissive).expect("compile permissive");
    assert!(
        compiled.estimated_bytes() > std::mem::size_of::<crate::CompiledSvg>(),
        "estimated_bytes must include gradient stops, clip/filter trees, and paths",
    );

    // 1. Tighter max_side / max_alloc_bytes on caller options must reject cached compiled render.
    let mut tight_alloc = SvgOptions::default();
    tight_alloc.budget.max_alloc_bytes = 64;
    assert!(
        crate::render_compiled_svg_pixmap(&compiled, 64, &tight_alloc).is_err(),
        "render_compiled_svg_pixmap must enforce tighter caller max_alloc_bytes",
    );
    assert!(
        crate::render_compiled_svg_cover_pixmap(&compiled, 64, &tight_alloc).is_err(),
        "render_compiled_svg_cover_pixmap must enforce tighter caller max_alloc_bytes",
    );
    assert!(
        crate::preflight_compiled_svg_dimensions(&compiled, &tight_alloc).is_err(),
        "preflight_compiled_svg_dimensions must enforce tighter caller max_alloc_bytes",
    );

    // 2. Tighter compile-time node ceiling on caller options must also reject cached compiled doc.
    let mut tight_nodes = SvgOptions::default();
    tight_nodes.budget.max_nodes = 1;
    assert!(
        crate::render_compiled_svg_pixmap(&compiled, 32, &tight_nodes).is_err(),
        "render_compiled_svg_pixmap must enforce tighter caller compile-time max_nodes",
    );
    assert!(
        crate::render_compiled_svg_cover_pixmap(&compiled, 32, &tight_nodes).is_err(),
        "render_compiled_svg_cover_pixmap must enforce tighter caller compile-time max_nodes",
    );
}

#[test]
fn same_pattern_on_fill_and_stroke_and_sibling_pattern_cycle_guard() {
    use crate::compile::{DrawCmd, Paint, compile_svg};

    let svg_same = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="#ff0000"/>
            </pattern>
        </defs>
        <rect x="2" y="2" width="12" height="12" fill="url(#p)" stroke="url(#p)" stroke-width="2"/>
    </svg>"##;
    let mut opts = SvgOptions::default();
    opts.budget.max_resource_depth = 1;
    let compiled = compile_svg(svg_same, &opts).expect("same pattern on fill and stroke compiles");
    let [DrawCmd::DrawPath { fill: Some(fill), stroke: Some(stroke), .. }] = compiled.cmds.as_slice() else {
        panic!("expected single DrawPath with fill and stroke");
    };
    let (Paint::Pattern(fill_pat), Paint::Pattern(stroke_pat)) = (&fill.paint, &stroke.paint) else {
        panic!("expected pattern paints for both fill and stroke");
    };
    assert_eq!(fill_pat.cmds.len(), 1);
    assert_eq!(stroke_pat.cmds.len(), 1);

    let svg_sibling = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <pattern id="a" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="url(#b)"/>
            </pattern>
            <pattern id="b" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="url(#b)"/>
                <rect width="4" height="4" fill="#00ff00"/>
            </pattern>
        </defs>
        <rect x="2" y="2" width="12" height="12" fill="url(#a)" stroke="url(#b)" stroke-width="2"/>
    </svg>"##;
    opts.budget.max_resource_depth = 2;
    let compiled = compile_svg(svg_sibling, &opts).expect("sibling pattern guards stay strictly LIFO");
    let [DrawCmd::DrawPath { fill: Some(fill), stroke: Some(stroke), .. }] = compiled.cmds.as_slice() else {
        panic!("expected single DrawPath with sibling patterns");
    };
    let (Paint::Pattern(pat_a), Paint::Pattern(pat_b)) = (&fill.paint, &stroke.paint) else {
        panic!("expected pattern paints for #a and #b");
    };
    let [DrawCmd::DrawPath { fill: Some(inner_fill), .. }] = pat_a.cmds.as_slice() else {
        panic!("expected #a to resolve sibling #b instead of treating it as a cycle");
    };
    let Paint::Pattern(inner_b) = &inner_fill.paint else {
        panic!("expected #a's inner paint to be #b");
    };
    assert_eq!(inner_b.cmds.len(), 1, "nested #b must still block its own self-cycle");
    assert_eq!(pat_b.cmds.len(), 1, "stroke #b must still block its own self-cycle");
}

#[test]
fn duplicate_feimage_targets_and_filter_plus_mask_preserve_lifo_guards() {
    use crate::compile::{DrawCmd, FilterPrimKind, compile_svg};

    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <rect id="tile" width="8" height="8" fill="#112233"/>
            <filter id="f">
                <feImage href="#tile" result="first"/>
                <feImage href="#tile" result="second"/>
            </filter>
            <mask id="m">
                <rect width="16" height="16" fill="#ffffff" filter="url(#f)"/>
            </mask>
        </defs>
        <g filter="url(#f)" mask="url(#m)">
            <rect width="16" height="16" fill="#ff0000"/>
        </g>
    </svg>"##;
    let mut opts = SvgOptions::default();
    opts.budget.max_resource_depth = 3;
    let compiled = compile_svg(svg, &opts).expect("duplicate feImage targets and filter+mask compile");
    let assert_two_fe_images = |flt: &crate::compile::FilterPlan| {
        assert_eq!(flt.prims.len(), 2);
        for prim in &flt.prims {
            let FilterPrimKind::Image { cmds, .. } = &prim.kind else {
                panic!("expected feImage primitive");
            };
            assert_eq!(cmds.len(), 1, "each sibling feImage must compile #tile");
        }
    };
    let Some(DrawCmd::PushLayer { filter: Some(outer_flt), mask: Some(outer_mask), .. }) = compiled.cmds.first() else {
        panic!("expected outer layer with filter and mask");
    };
    assert_two_fe_images(outer_flt);
    let inner_flt = outer_mask.cmds.iter().find_map(|cmd| match cmd {
        DrawCmd::PushLayer { filter: Some(f), .. } => Some(f.as_ref()),
        _ => None,
    }).expect("mask child must still compile filter #f");
    assert_two_fe_images(inner_flt);

    let cyclic = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <g id="loop_g" mask="url(#cm)"><rect width="8" height="8" fill="#00ff00"/></g>
            <filter id="cf"><feImage href="#loop_g"/></filter>
            <mask id="cm"><rect width="16" height="16" fill="#ffffff" filter="url(#cf)"/></mask>
        </defs>
        <g filter="url(#cf)" mask="url(#cm)"><rect width="16" height="16" fill="#ff0000"/></g>
    </svg>"##;
    assert!(compile_svg(cyclic, &SvgOptions::default()).is_ok(), "filter<->mask cycle must break cleanly");
}

#[test]
fn clip_path_breaks_use_cycles_and_charges_expanded_node_budget() {
    use crate::compile::{DrawCmd, compile_svg};

    let cyclic_clip = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <rect id="unit" width="4" height="4"/>
            <use id="self_u" href="#self_u"/>
            <use id="u1" href="#u2"/>
            <use id="u2" href="#u1"/>
            <rect id="hidden_unit" width="4" height="4" display="none"/>
            <clipPath id="cp">
                <use href="#self_u"/>
                <use href="#u1"/>
                <rect width="4" height="4" display="none"/>
                <use href="#hidden_unit"/>
                <use href="#unit"/>
                <use href="#unit" x="4"/>
            </clipPath>
        </defs>
        <g clip-path="url(#cp)"><rect width="16" height="16" fill="#ff0000"/></g>
    </svg>"##;
    let mut opts = SvgOptions::default();
    opts.budget.max_xml_depth = 8;
    let compiled = compile_svg(cyclic_clip, &opts).expect("cyclic <use> in <clipPath> must break without depth error");
    let Some(DrawCmd::PushLayer { clip: Some(clip), .. }) = compiled.cmds.first() else {
        panic!("expected clipped outer layer");
    };
    assert_eq!(clip.shapes.len(), 2, "cycles and display=none must be skipped while sibling <use> stays active");

    let mut defs = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><rect id="r" width="2" height="2"/><clipPath id="c">"##,
    );
    for _ in 0..40 {
        defs.push_str(r##"<use href="#r"/>"##);
    }
    let unref_svg = format!(r##"{defs}</clipPath></defs><g><rect width="16" height="16" fill="#000"/></g></svg>"##);
    let ref_svg = format!(r##"{defs}</clipPath></defs><g clip-path="url(#c)"><rect width="16" height="16" fill="#000"/></g></svg>"##);
    let unref = compile_svg(unref_svg.as_bytes(), &SvgOptions::default()).expect("unreferenced clipPath compiles");
    let referenced = compile_svg(ref_svg.as_bytes(), &SvgOptions::default()).expect("referenced clipPath compiles");
    assert!(
        referenced.budget_snapshot.nodes_used >= unref.budget_snapshot.nodes_used + 80,
        "expected >= 80 expanded clip nodes charged (unref={}, ref={})",
        unref.budget_snapshot.nodes_used,
        referenced.budget_snapshot.nodes_used,
    );
    let mut tight = SvgOptions::default();
    tight.budget.max_nodes = referenced.budget_snapshot.nodes_used - 1;
    assert!(compile_svg(ref_svg.as_bytes(), &tight).is_err(), "tight max_nodes must reject expanded clipPath");
}

#[test]
fn gradient_stops_share_arc_across_shapes_and_deduplicate_estimated_bytes() {
    use std::sync::Arc;
    use crate::compile::defs::{GradientDef, GradientStop};
    use crate::compile::{DrawCmd, Paint, compile_svg};

    const STOP_COUNT: usize = 512;
    let mut header = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><defs><linearGradient id="g0">"##,
    );
    for i in 0..STOP_COUNT {
        let pct = (i * 100) / STOP_COUNT;
        header.push_str(&format!(r##"<stop offset="{pct}%" stop-color="#112233"/>"##));
    }
    header.push_str(
        r##"</linearGradient><linearGradient id="g1" href="#g0"/><radialGradient id="g2" href="#g0"/><linearGradient id="gc"><stop offset="0%" stop-color="currentColor"/></linearGradient></defs>"##,
    );
    let unref_svg = format!("{header}</svg>");
    let one_svg = format!(r##"{header}<rect width="4" height="4" fill="url(#g0)"/></svg>"##);
    let mut many_svg = header;
    for i in 0..16 {
        let id = match i % 3 {
            0 => "g0",
            1 => "g1",
            _ => "g2",
        };
        many_svg.push_str(&format!(r##"<rect x="{i}" width="4" height="4" fill="url(#{id})"/>"##));
    }
    many_svg.push_str(
        r##"<rect color="#ff0000" width="4" height="4" fill="url(#gc)"/><rect color="#0000ff" width="4" height="4" fill="url(#gc)"/></svg>"##,
    );

    let unref = compile_svg(unref_svg.as_bytes(), &SvgOptions::default()).expect("unref gradient compiles");
    let one = compile_svg(one_svg.as_bytes(), &SvgOptions::default()).expect("single gradient rect compiles");
    let many = compile_svg(many_svg.as_bytes(), &SvgOptions::default()).expect("shared gradient rects compile");

    fn stops_of(cmd: &DrawCmd) -> &Arc<[GradientStop]> {
        let DrawCmd::DrawPath { fill: Some(f), .. } = cmd else { panic!("expected filled DrawPath") };
        match &f.paint {
            Paint::Gradient(GradientDef::Linear(g)) => &g.stops,
            Paint::Gradient(GradientDef::Radial(g)) => &g.stops,
            _ => panic!("expected gradient paint"),
        }
    }
    let first_stops = stops_of(&many.cmds[0]);
    assert_eq!(first_stops.len(), STOP_COUNT);
    for cmd in &many.cmds[1..16] {
        assert!(Arc::ptr_eq(first_stops, stops_of(cmd)), "template chain gradients must share Arc<[GradientStop]>");
    }
    let red_stops = stops_of(&many.cmds[16]);
    let blue_stops = stops_of(&many.cmds[17]);
    assert!(!Arc::ptr_eq(red_stops, blue_stops), "distinct currentColor keys must not share stop slices");
    assert_eq!(red_stops[0].color, [255, 0, 0, 255]);
    assert_eq!(blue_stops[0].color, [0, 0, 255, 255]);

    assert!(one.budget_snapshot.nodes_used >= unref.budget_snapshot.nodes_used + STOP_COUNT);
    assert!(many.budget_snapshot.nodes_used < one.budget_snapshot.nodes_used + STOP_COUNT);

    let stops_bytes = STOP_COUNT * std::mem::size_of::<GradientStop>();
    let extra_bytes = many.estimated_bytes().saturating_sub(one.estimated_bytes());
    assert!(
        extra_bytes < stops_bytes * 4,
        "shared stops must be deduplicated in estimated_bytes (extra={extra_bytes}, stops_bytes={stops_bytes})",
    );
}

#[test]
fn to_canvas_ops_caps_cumulative_expanded_gradient_stops() {
    fn plan(body: &str) -> crate::IconPlan {
        compile_icon_plan(body, [0.0, 0.0, 16.0, 16.0], 16, [0, 0, 0, 255], 1.0).expect("compile icon")
    }
    const STOPS: usize = 256;
    const PAIRS: usize = crate::compile::canvas::MAX_EXPORT_GRADIENT_STOPS / (STOPS * 2);
    assert_eq!(PAIRS * STOPS * 2, crate::compile::canvas::MAX_EXPORT_GRADIENT_STOPS);
    let stops = r##"<stop offset="0" stop-color="#112233"/>"##.repeat(STOPS);
    let header = format!(r##"<defs><linearGradient id="l">{stops}</linearGradient><radialGradient id="r" href="#l"/></defs>"##);
    let pair = r##"<rect width="4" height="4" fill="url(#l)" stroke="url(#r)" stroke-width="1"/>"##;
    let at_cap = format!("{header}{}", pair.repeat(PAIRS));
    assert_eq!(plan(&at_cap).to_canvas_ops().expect("exact cap exports").ops.len(), PAIRS);
    let over_fill = format!(r##"{at_cap}<rect width="4" height="4" fill="url(#l)"/>"##);
    let over_stroke = format!(r##"{at_cap}<rect width="4" height="4" fill="none" stroke="url(#r)" stroke-width="1"/>"##);
    assert!(plan(&over_fill).to_canvas_ops().is_none(), "fill overflow must return None");
    assert!(plan(&over_stroke).to_canvas_ops().is_none(), "stroke overflow must return None");
}
