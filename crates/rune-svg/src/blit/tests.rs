//! Regression tests for dirty-rectangle-bounded SVG mask rasterization, compositing, clipping,
//! and pattern sub-mask budget accounting.

use std::sync::Arc;

use crate::aaa::{Mask, Rule, Scratch};
use crate::blit::gradient::{GradientLut, GradientSampler};
use crate::blit::layer::apply_rect_clip;
use crate::blit::mask::{
    apply_rendered_mask, clear_mask_rect, ensure_zeroed_mask, rasterize_path_mask_bounded,
};
use crate::blit::pattern::{PatternSampler, PreparedPattern};
use crate::blit::pixmap::{Pixmap, scale_premul, src_over_pixel};
use crate::blit::render_compiled;
use crate::compile::defs::{
    DefsTable, GradientDef, GradientStop, LinearGradient, MaskType, RadialGradient, SpreadMethod,
    Units,
};
use crate::compile::image::{ResolvedImage, resolve_image_href};
use crate::compile::marker::{MarkerPlacement, MarkerPos, marker_transform, path_marker_placements};
use crate::compile::resources::{OwnedDoc, ResourceGuard, prepare_mask_level, record_bbox};
use crate::compile::shapes::{
    build_circle, build_ellipse, build_line, build_rect, parse_transform, viewport_diag,
};
use crate::compile::style::InheritedStyle;
use crate::compile::walk::PendingLayer;
use crate::compile::{DrawCmd, PatternPlan};
use crate::css::{PropId, ResolvedProps, Stylesheet};
use crate::geom::{Fill, Format, Origin, Point, Transform};
use crate::path_stroke::{PathBuf, PathBuilder};
use crate::xml::{Length, XmlDoc};
use crate::{
    CanvasPaint, CompileBudget, DecodedRaster, RenderOptions, SvgOptions, compile_icon_plan,
    compile_svg, display_p3_to_srgb, parse_color, preflight_compiled_svg_dimensions,
    preflight_svg_dimensions, render_compiled_svg_cover_pixmap, render_compiled_svg_pixmap,
    render_svg_cover, render_svg_rgba,
};

fn pixel(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * w + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn rect_path(x0: f32, y0: f32, x1: f32, y1: f32) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y1);
    pb.line_to(x0, y1);
    pb.close();
    pb.finish().expect("non-empty rect path")
}

fn full_mask(path: &PathBuf, w: u32, h: u32, crisp_edges: bool) -> Vec<u8> {
    let mut scratch = Scratch::new();
    Mask::from_path(path, &mut scratch)
        .style(Fill::NonZero)
        .format(Format::Alpha)
        .origin(Origin::TopLeft)
        .size(w, h)
        .crisp_edges(crisp_edges)
        .render()
        .0
}

#[test]
fn bounded_dirty_rect_solid_gradient_pattern_crisp_and_clip_preserve_exact_pixels() {
    // 1. Solid + currentColor + offscreen shape keep exact pixels and leave scratch clean between draws.
    let solid_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <rect x="6" y="8" width="10" height="12" fill="#e02040"/>
        <rect x="30" y="14" width="8" height="6" fill="currentColor"/>
        <rect x="100" y="100" width="12" height="12" fill="#00ff00"/>
    </svg>"##;
    let opts = SvgOptions {
        current_color: [10, 200, 150, 255],
        ..SvgOptions::default()
    };
    let (_, _, _, solid) = render_svg_rgba(solid_svg, 64, &opts).unwrap();
    for y in 0..64 {
        for x in 0..64 {
            let expected = if (6..16).contains(&x) && (8..20).contains(&y) {
                [0xe0, 0x20, 0x40, 255]
            } else if (30..38).contains(&x) && (14..20).contains(&y) {
                [10, 200, 150, 255]
            } else {
                [0, 0, 0, 0]
            };
            assert_eq!(pixel(&solid, 64, x, y), expected, "solid mismatch at ({x}, {y})");
        }
    }

    // 2. Gradient sampling inside an offset dirty rect stays in full-surface coordinates.
    let grad_full_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="64" y2="0">
                <stop offset="0%" stop-color="#000000"/>
                <stop offset="100%" stop-color="#ff8040"/>
            </linearGradient>
        </defs>
        <rect x="0" y="0" width="64" height="64" fill="url(#g)"/>
    </svg>"##;
    let grad_sub_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="64" y2="0">
                <stop offset="0%" stop-color="#000000"/>
                <stop offset="100%" stop-color="#ff8040"/>
            </linearGradient>
        </defs>
        <rect x="28" y="14" width="18" height="12" fill="url(#g)"/>
    </svg>"##;
    let default_opts = SvgOptions::default();
    let (_, _, _, grad_full) = render_svg_rgba(grad_full_svg, 64, &default_opts).unwrap();
    let (_, _, _, grad_sub) = render_svg_rgba(grad_sub_svg, 64, &default_opts).unwrap();
    assert!(pixel(&grad_sub, 64, 28, 14)[0] > 80);
    for y in 0..64 {
        for x in 0..64 {
            let expected = if (28..46).contains(&x) && (14..26).contains(&y) {
                pixel(&grad_full, 64, x, y)
            } else {
                [0, 0, 0, 0]
            };
            assert_eq!(pixel(&grad_sub, 64, x, y), expected, "gradient mismatch at ({x}, {y})");
        }
    }

    // 3. Pattern compositing reads tight sub-mask bytes while sampling the tile at full-surface (x, y).
    let pat_full_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs>
            <pattern id="p" width="8" height="8" patternUnits="userSpaceOnUse">
                <rect x="0" y="0" width="4" height="4" fill="#ff0000"/>
                <rect x="4" y="0" width="4" height="4" fill="#00ff00"/>
                <rect x="0" y="4" width="4" height="4" fill="#0000ff"/>
                <rect x="4" y="4" width="4" height="4" fill="#ffff00"/>
            </pattern>
        </defs>
        <rect x="0" y="0" width="64" height="64" fill="url(#p)"/>
    </svg>"##;
    let pat_sub_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs>
            <pattern id="p" width="8" height="8" patternUnits="userSpaceOnUse">
                <rect x="0" y="0" width="4" height="4" fill="#ff0000"/>
                <rect x="4" y="0" width="4" height="4" fill="#00ff00"/>
                <rect x="0" y="4" width="4" height="4" fill="#0000ff"/>
                <rect x="4" y="4" width="4" height="4" fill="#ffff00"/>
            </pattern>
        </defs>
        <rect x="19" y="13" width="11" height="9" fill="url(#p)"/>
    </svg>"##;
    let (_, _, _, pat_full) = render_svg_rgba(pat_full_svg, 64, &default_opts).unwrap();
    let (_, _, _, pat_sub) = render_svg_rgba(pat_sub_svg, 64, &default_opts).unwrap();
    assert_eq!(pixel(&pat_sub, 64, 19, 13), [0, 0, 255, 255]);
    assert_eq!(pixel(&pat_sub, 64, 24, 16), [255, 0, 0, 255]);
    for y in 0..64 {
        for x in 0..64 {
            let expected = if (19..30).contains(&x) && (13..22).contains(&y) {
                pixel(&pat_full, 64, x, y)
            } else {
                [0, 0, 0, 0]
            };
            assert_eq!(pixel(&pat_sub, 64, x, y), expected, "pattern mismatch at ({x}, {y})");
        }
    }

    // 4. crispEdges and >8191 fallback match full-surface rasterization and never touch outside the dirty rect.
    let mut scratch = Scratch::new();
    let mut tri_pb = PathBuilder::new();
    tri_pb.move_to(16.0, 12.0);
    tri_pb.line_to(40.0, 24.0);
    tri_pb.line_to(16.0, 36.0);
    tri_pb.close();
    let tri = tri_pb.finish().unwrap();

    let mut mask_buf = Vec::new();
    ensure_zeroed_mask(&mut mask_buf, 64 * 64);
    assert_eq!(
        rasterize_path_mask_bounded(&tri, Rule::NonZero, 64, 64, true, &mut scratch, &mut mask_buf),
        Some([16, 12, 40, 36])
    );
    assert_eq!(mask_buf, full_mask(&tri, 64, 64, true));
    clear_mask_rect(&mut mask_buf, 64, [16, 12, 40, 36]);
    assert!(mask_buf.iter().all(|&b| b == 0));

    let frac = rect_path(18.75, 12.75, 45.25, 44.25);
    assert_eq!(
        rasterize_path_mask_bounded(&frac, Rule::NonZero, 64, 64, true, &mut scratch, &mut mask_buf),
        Some([18, 12, 46, 45])
    );
    assert_eq!(mask_buf, full_mask(&frac, 64, 64, true));
    clear_mask_rect(&mut mask_buf, 64, [18, 12, 46, 45]);
    assert!(mask_buf.iter().all(|&b| b == 0));

    let wide_fallback = rect_path(12.0, 14.0, 9000.0, 26.0);
    assert_eq!(
        rasterize_path_mask_bounded(
            &wide_fallback,
            Rule::NonZero,
            64,
            64,
            false,
            &mut scratch,
            &mut mask_buf,
        ),
        Some([12, 14, 64, 26])
    );
    assert_eq!(mask_buf, full_mask(&wide_fallback, 64, 64, false));
    clear_mask_rect(&mut mask_buf, 64, [12, 14, 64, 26]);
    assert!(mask_buf.iter().all(|&b| b == 0));

    let box_path = rect_path(10.0, 12.0, 18.0, 20.0);
    for crisp in [false, true] {
        let mut sentinel = vec![0xAAu8; 32 * 32];
        assert_eq!(
            rasterize_path_mask_bounded(
                &box_path,
                Rule::NonZero,
                32,
                32,
                crisp,
                &mut scratch,
                &mut sentinel,
            ),
            Some([10, 12, 18, 20])
        );
        for y in 0..32 {
            for x in 0..32 {
                let expected = if (10..18).contains(&x) && (12..20).contains(&y) {
                    255
                } else {
                    0xAA
                };
                assert_eq!(sentinel[y * 32 + x], expected);
            }
        }
        clear_mask_rect(&mut sentinel, 32, [10, 12, 18, 20]);
        for y in 0..32 {
            for x in 0..32 {
                let expected = if (10..18).contains(&x) && (12..20).contains(&y) {
                    0
                } else {
                    0xAA
                };
                assert_eq!(sentinel[y * 32 + x], expected);
            }
        }
    }

    // 5. apply_rect_clip reuses and re-zeroes mask_buf across partial, shrunken, and offscreen clips.
    let mut clip_buf = Vec::new();
    let (mut clip_pb, mut clip_path) = (PathBuilder::new(), PathBuf::new());
    let mut pm = Pixmap::new(32, 32).unwrap();
    pm.data_mut().fill(255);
    apply_rect_clip(&mut pm, [6.0, 8.0, 20.0, 22.0], Transform::IDENTITY, &mut scratch, &mut clip_buf, &mut clip_pb, &mut clip_path);
    assert!(clip_buf.iter().all(|&b| b == 0));
    assert_eq!(pixel(pm.data(), 32, 10, 12), [255, 255, 255, 255]);
    assert_eq!(pixel(pm.data(), 32, 5, 8), [0, 0, 0, 0]);

    pm.data_mut().fill(255);
    apply_rect_clip(&mut pm, [10.0, 10.0, 14.0, 14.0], Transform::IDENTITY, &mut scratch, &mut clip_buf, &mut clip_pb, &mut clip_path);
    assert!(clip_buf.iter().all(|&b| b == 0));
    assert_eq!(pixel(pm.data(), 32, 12, 12), [255, 255, 255, 255]);
    assert_eq!(pixel(pm.data(), 32, 7, 9), [0, 0, 0, 0]);

    pm.data_mut().fill(255);
    apply_rect_clip(
        &mut pm,
        [100.0, 100.0, 120.0, 120.0],
        Transform::IDENTITY,
        &mut scratch,
        &mut clip_buf,
        &mut clip_pb,
        &mut clip_path,
    );
    assert!(pm.data().iter().all(|&b| b == 0));
    assert!(clip_buf.iter().all(|&b| b == 0));

    // 6. <clipPath> with disjoint and offscreen siblings unions cleanly without leaving tmp_mask residue.
    let clip_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs>
            <clipPath id="c">
                <rect x="4" y="4" width="12" height="12"/>
                <rect x="200" y="200" width="10" height="10"/>
                <rect x="40" y="40" width="12" height="12"/>
            </clipPath>
        </defs>
        <g clip-path="url(#c)">
            <rect x="0" y="0" width="64" height="64" fill="#336699"/>
        </g>
    </svg>"##;
    let (_, _, _, clipped) = render_svg_rgba(clip_svg, 64, &default_opts).unwrap();
    assert_eq!(pixel(&clipped, 64, 8, 8), [0x33, 0x66, 0x99, 255]);
    assert_eq!(pixel(&clipped, 64, 46, 46), [0x33, 0x66, 0x99, 255]);
    assert_eq!(pixel(&clipped, 64, 24, 24), [0, 0, 0, 0]);
    assert_eq!(pixel(&clipped, 64, 46, 8), [0, 0, 0, 0]);
}

#[test]
fn offscreen_and_small_pattern_shapes_charge_only_dirty_submask_bytes() {
    const ROOT_CHARGE: u64 = 256 * 256 * 4;
    const TILE_CHARGE: u64 = 4 * 4 * 4;
    let opts = SvgOptions::default();

    let offscreen_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">
        <defs>
            <pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="#ff0000"/>
            </pattern>
        </defs>
        <rect x="500" y="500" width="40" height="40" fill="url(#p)" stroke="none"/>
    </svg>"##;
    let offscreen = compile_svg(offscreen_svg, &opts).unwrap();
    let mut off_budget = CompileBudget::root();
    let off_pm = render_compiled(
        &offscreen,
        256,
        256,
        Transform::IDENTITY,
        [256.0, 256.0],
        [0, 0, 0, 255],
        1.0,
        &mut off_budget,
    )
    .unwrap();
    assert_eq!(off_budget.alloc_bytes_used, ROOT_CHARGE);
    assert_eq!(off_budget.peak_alloc_bytes, ROOT_CHARGE);
    assert_eq!(off_budget.live_alloc_bytes, ROOT_CHARGE);
    assert!(off_pm.data().iter().all(|&b| b == 0));

    let small_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">
        <defs>
            <pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="#ff0000"/>
            </pattern>
        </defs>
        <rect x="100" y="120" width="10" height="12" fill="url(#p)" stroke="none"/>
    </svg>"##;
    let small = compile_svg(small_svg, &opts).unwrap();
    let dirty_bytes: u64 = 10 * 12;
    let expected_total = ROOT_CHARGE + TILE_CHARGE + dirty_bytes;

    let mut small_budget = CompileBudget::root();
    let small_pm = render_compiled(
        &small,
        256,
        256,
        Transform::IDENTITY,
        [256.0, 256.0],
        [0, 0, 0, 255],
        1.0,
        &mut small_budget,
    )
    .unwrap();
    assert_eq!(small_budget.alloc_bytes_used, expected_total);
    assert_eq!(small_budget.peak_alloc_bytes, expected_total);
    assert_eq!(small_budget.live_alloc_bytes, ROOT_CHARGE);
    assert_eq!(pixel(small_pm.data(), 256, 105, 125), [255, 0, 0, 255]);
    assert_eq!(pixel(small_pm.data(), 256, 0, 0), [0, 0, 0, 0]);

    // Fits when max_alloc_bytes equals root + tile + dirty sub-mask (far below a full 256x256 mask).
    let mut tight = CompileBudget::root();
    tight.max_alloc_bytes = expected_total;
    assert!(
        render_compiled(
            &small,
            256,
            256,
            Transform::IDENTITY,
            [256.0, 256.0],
            [0, 0, 0, 255],
            1.0,
            &mut tight,
        )
        .is_ok()
    );

    let mut too_tight = CompileBudget::root();
    too_tight.max_alloc_bytes = expected_total - 1;
    assert!(
        render_compiled(
            &small,
            256,
            256,
            Transform::IDENTITY,
            [256.0, 256.0],
            [0, 0, 0, 255],
            1.0,
            &mut too_tight,
        )
        .is_err()
    );

    // Partially clipped pattern shape charges only its clipped intersection (6 * 8 = 48 bytes).
    let partial_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">
        <defs>
            <pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="#00ff00"/>
            </pattern>
        </defs>
        <rect x="250" y="248" width="20" height="20" fill="url(#p)" stroke="none"/>
    </svg>"##;
    let partial = compile_svg(partial_svg, &opts).unwrap();
    let mut partial_budget = CompileBudget::root();
    let partial_pm = render_compiled(
        &partial,
        256,
        256,
        Transform::IDENTITY,
        [256.0, 256.0],
        [0, 0, 0, 255],
        1.0,
        &mut partial_budget,
    )
    .unwrap();
    assert_eq!(partial_budget.alloc_bytes_used, ROOT_CHARGE + TILE_CHARGE + 6 * 8);
    assert_eq!(partial_budget.live_alloc_bytes, ROOT_CHARGE);
    assert_eq!(pixel(partial_pm.data(), 256, 255, 255), [0, 255, 0, 255]);
    assert_eq!(pixel(partial_pm.data(), 256, 249, 248), [0, 0, 0, 0]);
}

#[test]
fn filter_sub_render_charge_failure_releases_paused_filter_bytes() {
    const PLANE: u64 = 4 * 4 * 4;
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
        <defs>
            <rect id="tile" width="4" height="4" fill="#00ff00"/>
            <filter id="f" x="0" y="0" width="4" height="4" filterUnits="userSpaceOnUse">
                <feFlood flood-color="#ff0000" result="a"/>
                <feImage href="#tile" result="img"/>
                <feComposite in="img" in2="a" operator="over"/>
            </filter>
        </defs>
        <g filter="url(#f)">
            <rect width="4" height="4" fill="#0000ff"/>
        </g>
    </svg>"##;
    let compiled = compile_svg(svg, &SvgOptions::default()).unwrap();

    let mut ok_budget = CompileBudget::root();
    assert!(
        render_compiled(
            &compiled,
            4,
            4,
            Transform::IDENTITY,
            [4.0, 4.0],
            [0, 0, 0, 255],
            1.0,
            &mut ok_budget,
        )
        .is_ok()
    );
    assert_eq!(ok_budget.live_alloc_bytes, PLANE);

    // Allow root + layer + live named `"a"` = 3 planes, then fail allocating the paused
    // `<feImage>` sub-render's 4th plane. Paused filter extra bytes and the popped layer charge
    // must all be released, leaving only the root surface charged.
    let mut tight = CompileBudget::root();
    tight.max_alloc_bytes = PLANE * 3;
    assert!(
        render_compiled(
            &compiled,
            4,
            4,
            Transform::IDENTITY,
            [4.0, 4.0],
            [0, 0, 0, 255],
            1.0,
            &mut tight,
        )
        .is_err()
    );
    assert_eq!(tight.peak_alloc_bytes, PLANE * 3);
    assert_eq!(tight.live_alloc_bytes, PLANE);
}

#[test]
fn sample_bilinear_guards_non_finite_and_extreme_coords() {
    let pm = Pixmap::from_premul_vec(2, 1, vec![10, 20, 30, 255, 100, 120, 140, 255]).unwrap();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(pm.sample_bilinear(bad, 0.5), [0, 0, 0, 0]);
        assert_eq!(pm.sample_bilinear(0.5, bad), [0, 0, 0, 0]);
    }
    assert_eq!(pm.sample_bilinear(f32::MIN, f32::MIN), [10, 20, 30, 255]);
    assert_eq!(pm.sample_bilinear(-1e30, 0.5), [10, 20, 30, 255]);
    assert_eq!(pm.sample_bilinear(f32::MAX, f32::MAX), [100, 120, 140, 255]);
    assert_eq!(pm.sample_bilinear(1e30, 0.5), [100, 120, 140, 255]);
}

#[test]
fn pattern_prepare_and_sample_guard_overflow_and_non_finite_coords() {
    let mut budget = CompileBudget::root();
    let tiny = PatternPlan {
        tile_rect: [0.0, 0.0, 1e-40, 1.0],
        pattern_tf: Transform::IDENTITY,
        cmds: Vec::new(),
    };
    assert!(
        PreparedPattern::prepare(&tiny, Transform::IDENTITY, 1.0, &mut budget)
            .unwrap()
            .is_none()
    );
    assert_eq!(budget.alloc_bytes_used, 0);
    assert_eq!(budget.live_alloc_bytes, 0);

    let overflow = PatternPlan {
        tile_rect: [0.0, 0.0, 1e-36, 1.0],
        pattern_tf: Transform::scale(1e38, 1.0),
        cmds: Vec::new(),
    };
    assert!(PreparedPattern::prepare(&overflow, Transform::IDENTITY, 1.0, &mut budget).is_err());
    assert_eq!(budget.alloc_bytes_used, 0);
    assert_eq!(budget.live_alloc_bytes, 0);

    let make_sampler = |inv_tf: Transform, scale_x: f32| {
        let tile = Pixmap::from_premul_vec(1, 1, vec![200, 100, 50, 255]).unwrap();
        let prep = PreparedPattern {
            pw: 1,
            ph: 1,
            charged_bytes: 0,
            tile_root_tf: Transform::IDENTITY,
            inv_tf,
            tile_x: -2e38,
            tile_y: 2e38,
            tile_w: 4.0,
            tile_h: 4.0,
            scale_x,
            scale_y: 0.25,
            opacity_u8: 255,
        };
        PatternSampler::from_tile(prep, tile)
    };
    // 2e38 - (-2e38) overflows f32 to +inf, so f64 rem_euclid is required to wrap cleanly.
    let wrapped = make_sampler(Transform::translation(2e38, -2e38), 0.25);
    assert_eq!(wrapped.sample(0, 0), [200, 100, 50, 255]);
    let non_finite_map = make_sampler(Transform::new(f32::MAX, 0.0, 0.0, 1.0, f32::MAX, 0.0), 0.25);
    assert_eq!(non_finite_map.sample(0, 0), [0, 0, 0, 0]);
    let nan_map = make_sampler(Transform::translation(f32::NAN, 0.0), 0.25);
    assert_eq!(nan_map.sample(0, 0), [0, 0, 0, 0]);
    let inf_scale = make_sampler(Transform::IDENTITY, f32::INFINITY);
    assert_eq!(inf_scale.sample(0, 0), [0, 0, 0, 0]);
}

#[test]
fn svg_dimensions_and_cover_reject_scale_and_translation_overflow() {
    let opts = SvgOptions::default();
    let expected = "SVG has invalid or zero dimensions";
    assert_eq!(
        preflight_svg_dimensions(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="3e38" height="1.5e38"/>"#,
            &opts,
        )
        .unwrap(),
        (4096, 2048)
    );

    let tiny = compile_svg(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="1e-40" height="1e-40"/>"#,
        &opts,
    )
    .unwrap();
    assert_eq!(preflight_compiled_svg_dimensions(&tiny, &opts).unwrap_err().as_str(), expected);
    assert_eq!(render_compiled_svg_pixmap(&tiny, 0, &opts).unwrap_err().as_str(), expected);
    assert_eq!(tiny.render(&RenderOptions::default()).unwrap_err().as_str(), expected);
    assert_eq!(render_compiled_svg_cover_pixmap(&tiny, 8, &opts).unwrap_err().as_str(), expected);

    let tiny_38_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="1e-38" height="1e-38"/>"#;
    assert_eq!(render_svg_rgba(tiny_38_svg, 100, &opts).unwrap_err().as_str(), expected);
    let tiny_38 = compile_svg(tiny_38_svg, &opts).unwrap();
    assert_eq!(
        tiny_38
            .render(&RenderOptions {
                target_px: [100, 100],
                ..RenderOptions::default()
            })
            .unwrap_err()
            .as_str(),
        expected
    );
    assert_eq!(
        render_svg_cover(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1e38"/>"#,
            10,
            &opts,
        )
        .unwrap_err()
        .as_str(),
        expected
    );
}

#[test]
fn marker_orient_overflow_and_large_coordinate_bisect() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(1e20, 0.0);
    pb.line_to(1e20, 1e20);
    let path = pb.finish().unwrap();
    let placements = path_marker_placements(&path);
    assert_eq!(placements.len(), 3);
    assert_eq!(placements[1].pos, MarkerPos::Mid);
    assert!((placements[1].angle_rad - std::f32::consts::FRAC_PI_4).abs() < 1e-5);

    let placement = MarkerPlacement {
        pos: MarkerPos::Mid,
        point: Point::ZERO,
        angle_rad: 0.0,
    };
    for raw in ["1e38turn", "1e38rad", "1e40deg", "1e40grad", "NaN", "inf", "-inf"] {
        let mut budget = CompileBudget::root();
        let xml = format!(r#"<marker orient="{raw}" markerWidth="4" markerHeight="4"/>"#);
        let doc = XmlDoc::parse(&xml, &mut budget).unwrap();
        let (tf, _, _) = marker_transform(&doc, doc.root, placement, 1.0, [10.0, 10.0], 12.0).unwrap();
        assert_eq!(tf, Transform::IDENTITY, "orient={raw}");
    }
    let doc_grad = XmlDoc::parse(
        r#"<marker orient="100grad" markerWidth="4" markerHeight="4"/>"#,
        &mut CompileBudget::root(),
    )
    .unwrap();
    let (tf_grad, _, _) = marker_transform(&doc_grad, doc_grad.root, placement, 1.0, [10.0, 10.0], 12.0).unwrap();
    let (sin90, cos90) = std::f32::consts::FRAC_PI_2.sin_cos();
    assert!((tf_grad.xx - cos90).abs() < 1e-5 && (tf_grad.xy - sin90).abs() < 1e-5);
    assert!((tf_grad.yx + sin90).abs() < 1e-5 && (tf_grad.yy - cos90).abs() < 1e-5);
    assert_eq!((tf_grad.x, tf_grad.y), (0.0, 0.0));
    let mut budget = CompileBudget::root();
    let doc = XmlDoc::parse(r#"<marker orient="auto" markerWidth="4" markerHeight="4"/>"#, &mut budget).unwrap();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad_place = MarkerPlacement {
            pos: MarkerPos::Start,
            point: Point::ZERO,
            angle_rad: bad,
        };
        let (tf, _, _) = marker_transform(&doc, doc.root, bad_place, 1.0, [10.0, 10.0], 12.0).unwrap();
        assert_eq!(tf, Transform::IDENTITY);
    }
}

#[test]
fn display_p3_and_hue_guard_extreme_and_non_finite_inputs() {
    assert_eq!(display_p3_to_srgb(1e200, 1e200, 0.0), (255, 255, 0));
    assert_eq!(display_p3_to_srgb(f64::INFINITY, f64::INFINITY, 0.0), (255, 255, 0));
    assert_eq!(display_p3_to_srgb(f64::NAN, 1.0, 0.0), (0, 255, 0));
    assert_eq!(parse_color("hsl(1e308turn, 100%, 50%)", [0; 4]), None);
    assert_eq!(parse_color("hsl(-1e308turn, 100%, 50%)", [0; 4]), None);
    assert_eq!(parse_color("hsl(1e308rad, 100%, 50%)", [0; 4]), None);
}

fn raster_opts(hw: u32, hh: u32, dw: u32, dh: u32, rgba_len: usize) -> SvgOptions {
    SvgOptions {
        raster_header_check: Some(Arc::new(move |_: &str, _: &[u8]| Ok((hw, hh)))),
        raster_decode: Some(Arc::new(move |_: &str, _: &[u8]| {
            Ok(Some(DecodedRaster { width: dw, height: dh, rgba: vec![255; rgba_len] }))
        })),
        ..SvgOptions::default()
    }
}

#[test]
fn use_ancestor_cycles_and_element_coord_extent_guards() {
    let opts = SvgOptions::default();
    let mut shallow = SvgOptions::default();
    shallow.budget.max_xml_depth = 8;

    // 1. Direct `<use>` targeting an active ancestor (or itself / root) stops before duplicating.
    let self_group = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <g id="a"><rect x="0" y="0" width="8" height="8" fill="#ff0000"/><use href="#a" x="8"/></g>
        <use id="u" href="#u"/>
    </svg>"##;
    assert_eq!(compile_svg(self_group, &shallow).unwrap().cmds.len(), 1);
    let (_, _, _, rgba) = render_svg_rgba(self_group, 16, &opts).unwrap();
    assert_eq!(pixel(&rgba, 16, 4, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(&rgba, 16, 12, 4), [0, 0, 0, 0]);

    let nested_anc = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <g id="outer"><g><rect width="4" height="4" fill="#0000ff"/><use href="#outer" x="8"/></g></g>
    </svg>"##;
    let (_, _, _, nested_rgba) = render_svg_rgba(nested_anc, 16, &shallow).unwrap();
    assert_eq!(pixel(&nested_rgba, 16, 2, 2), [0, 0, 255, 255]);
    assert_eq!(pixel(&nested_rgba, 16, 10, 2), [0, 0, 0, 0]);

    let root_use = br##"<svg id="root" xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <rect width="8" height="8" fill="#ff0000"/><use href="#root" x="8"/>
    </svg>"##;
    let (_, _, _, root_rgba) = render_svg_rgba(root_use, 16, &shallow).unwrap();
    assert_eq!(pixel(&root_rgba, 16, 12, 4), [0, 0, 0, 0]);

    // Non-cyclic sibling `<use>` still renders after its target is popped from `ancestors`.
    let sibling_use = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <g id="s"><rect width="4" height="4" fill="#00ff00"/></g><use href="#s" x="8"/>
    </svg>"##;
    let (_, _, _, sib_rgba) = render_svg_rgba(sibling_use, 16, &opts).unwrap();
    assert_eq!(pixel(&sib_rgba, 16, 2, 2), [0, 255, 0, 255]);
    assert_eq!(pixel(&sib_rgba, 16, 10, 2), [0, 255, 0, 255]);

    // 2. Nested `<svg>`, `<use>`, and `<image>` reject non-finite coordinates and overflowing extents.
    let bad_nested = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" font-size="1e30">
        <svg x="1e20em" width="4" height="4"><rect width="4" height="4" fill="#f00"/></svg>
        <svg x="3e38" width="3e38" height="4"><rect width="4" height="4" fill="#f00"/></svg>
        <svg y="3e38" width="4" height="3e38"><rect width="4" height="4" fill="#f00"/></svg>
        <defs>
            <rect id="r" width="4" height="4" fill="#f00"/>
            <symbol id="sym" viewBox="0 0 4 4"><rect width="4" height="4" fill="#f00"/></symbol>
        </defs>
        <use href="#r" x="1e20em"/><use href="#sym" x="3e38" width="3e38" height="4"/>
        <use href="#sym" y="3e38" width="4" height="3e38"/><use href="#sym" width="0" height="4"/>
    </svg>"##;
    assert!(compile_svg(bad_nested, &opts).unwrap().cmds.is_empty());

    let img_opts = raster_opts(1, 1, 1, 1, 4);
    let sub_uri = "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%224%22%20height%3D%224%22%3E%3Crect%20width%3D%224%22%20height%3D%224%22%20fill%3D%22red%22%2F%3E%3C%2Fsvg%3E";
    let bad_img = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" font-size="1e30">
            <image x="1e20em" y="0" width="4" height="4" href="data:image/png;base64,AAAA"/>
            <image x="3e38" y="0" width="3e38" height="4" href="data:image/png;base64,AAAA"/>
            <image x="0" y="3e38" width="4" height="3e38" href="data:image/png;base64,AAAA"/>
            <image x="3e38" y="0" width="3e38" height="4" href="{sub_uri}"/>
        </svg>"#
    );
    assert!(compile_svg(bad_img.as_bytes(), &img_opts).unwrap().cmds.is_empty());
    let ok_img = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><image width="1" height="1" href="data:image/png;base64,AAAA"/></svg>"#;
    let compiled_img = compile_svg(ok_img, &img_opts).unwrap();
    assert_eq!(compiled_img.cmds.len(), 1);
    assert!(matches!(&compiled_img.cmds[0], DrawCmd::DrawImage { .. }));
}

#[test]
fn mask_bounds_pattern_bbox_and_decoded_image_budget_guards() {
    // 1. `apply_rendered_mask` clears on empty/negative/non-finite rects and uses half-open bounds.
    let mut mask = Pixmap::new(4, 4).unwrap();
    mask.data_mut().fill(255);
    for empty in [
        [0.0, 0.0, 0.0, 0.0],
        [0.5, 0.5, 0.0, 0.0],
        [0.0, 0.0, -2.0, 4.0],
        [0.0, 0.0, f32::NAN, 4.0],
        [f32::INFINITY, 0.0, 4.0, 4.0],
        [3e38, 0.0, 3e38, 4.0],
    ] {
        let mut layer = Pixmap::new(4, 4).unwrap();
        layer.data_mut().fill(255);
        apply_rendered_mask(&mut layer, &mask, MaskType::Alpha, Some(empty), Transform::IDENTITY, Transform::IDENTITY);
        assert!(layer.data().iter().all(|&b| b == 0), "expected cleared layer for {empty:?}");
    }
    let mut half = Pixmap::new(4, 4).unwrap();
    half.data_mut().fill(255);
    apply_rendered_mask(&mut half, &mask, MaskType::Alpha, Some([0.5, 0.5, 1.0, 1.0]), Transform::IDENTITY, Transform::IDENTITY);
    assert_eq!(pixel(half.data(), 4, 0, 0), [255, 255, 255, 255]);
    assert_eq!(pixel(half.data(), 4, 1, 0), [0, 0, 0, 0]);
    assert_eq!(pixel(half.data(), 4, 0, 1), [0, 0, 0, 0]);

    // 2. `prepare_mask_level` represents OBB-without-bbox and invalid regions as `Some([0.0; 4])`.
    let mut budget = CompileBudget::root();
    let xml = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs>
        <mask id="obb"><rect width="8" height="8" fill="white"/></mask>
        <mask id="bad" maskUnits="userSpaceOnUse" x="1e20em" y="0" width="4" height="4"/>
        <mask id="ow" width="1e40" height="8"/><mask id="oh" width="8" height="1e40"/>
        <mask id="ox" x="1e40" width="8" height="8"/>
    </defs></svg>"#;
    let doc = XmlDoc::parse(xml, &mut budget).unwrap();
    let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
    let defs = DefsTable::build(&doc);
    let owned = OwnedDoc { doc, sheet, defs, root_vp: [8.0, 8.0] };
    let mut guard = ResourceGuard::new();
    let bbox = Some([0.0, 0.0, 8.0, 8.0]);
    for (id, ob, fs) in [("obb", None, 12.0), ("bad", None, 1e30), ("ow", bbox, 12.0), ("oh", bbox, 12.0), ("ox", bbox, 12.0)] {
        let prep = prepare_mask_level(0, &owned, id, Transform::IDENTITY, ob, [8.0, 8.0], fs, &mut budget, &mut guard).unwrap().unwrap();
        assert_eq!(prep.rect_user, Some([0.0; 4]), "mask={id}");
        guard.exit();
    }
    let p_def = prepare_mask_level(0, &owned, "obb", Transform::IDENTITY, bbox, [8.0, 8.0], 12.0, &mut budget, &mut guard).unwrap().unwrap();
    assert!(p_def.rect_user.is_some_and(|r| r[2] > 9.0 && r[3] > 9.0));
    guard.exit();

    // 3. `record_bbox` skips non-finite inverse-transformed `bbox_local`; `<pattern>` skips non-finite origin.
    let mut pending = PendingLayer {
        push_cmd_idx: 0, doc_idx: 0, owner_ctm: Transform::scale(1e-5, 1e-5), vp: [10.0, 10.0],
        font_size: 12.0, current_color: [0; 4], sub_depth: 0, clip_id: None, mask_id: None,
        filter_raw: None, bbox_root: None, bbox_local: None,
    };
    record_bbox(std::slice::from_mut(&mut pending), Transform::IDENTITY, [1e35, 0.0, 2e35, 10.0]);
    assert_eq!((pending.bbox_root, pending.bbox_local), (Some([1e35, 0.0, 2e35, 10.0]), None));

    let bad_pat = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" font-size="1e30">
        <defs><pattern id="p" patternUnits="userSpaceOnUse" x="1e20em" width="4" height="4"><rect width="4" height="4" fill="#f00"/></pattern></defs>
        <rect width="8" height="8" fill="url(#p)"/>
    </svg>"##;
    assert!(compile_svg(bad_pat, &SvgOptions::default()).unwrap().cmds.is_empty());

    // 4. `resolve_image_href` checks `fits_surface` and charges decoded byte excess over header probe.
    let uri = "data:image/png;base64,AAAA";
    let (mut b_side, mut b_px, mut b_tight, mut b_exact) = (CompileBudget::root(), CompileBudget::root(), CompileBudget::root(), CompileBudget::root());
    b_side.max_side = 2;
    b_px.max_pixels = 8;
    b_tight.max_alloc_bytes = 64;
    b_tight.charge_bytes(4).unwrap();
    b_exact.max_alloc_bytes = 64;
    assert!(resolve_image_href(uri, 0, &raster_opts(1, 1, 4, 4, 64), &mut b_side).is_err());
    assert!(resolve_image_href(uri, 0, &raster_opts(1, 1, 4, 4, 64), &mut b_px).is_err());
    assert!(resolve_image_href(uri, 0, &raster_opts(1, 1, 0, 0, 0), &mut CompileBudget::root()).is_err());
    assert!(resolve_image_href(uri, 0, &raster_opts(1, 1, u32::MAX, u32::MAX, 0), &mut CompileBudget::root()).is_err());
    assert!(resolve_image_href(uri, 0, &raster_opts(1, 1, 4, 4, 64), &mut b_tight).is_err());
    assert!(matches!(resolve_image_href(uri, 0, &raster_opts(1, 1, 4, 4, 64), &mut b_exact), Ok(Some(ResolvedImage::Raster(_)))));
    assert_eq!((b_exact.live_alloc_bytes, b_exact.alloc_bytes_used), (64, 64));
    let mut b_smaller = CompileBudget::root();
    assert!(matches!(resolve_image_href(uri, 0, &raster_opts(4, 4, 2, 2, 16), &mut b_smaller), Ok(Some(ResolvedImage::Raster(_)))));
    assert_eq!((b_smaller.live_alloc_bytes, b_smaller.alloc_bytes_used), (64, 64));
}

#[test]
fn viewport_diag_gradient_f64_transform_and_shape_guards() {
    // 1. Normalized viewport diagonal stays finite for large `f32` viewports.
    let d = viewport_diag([1e30, 1e30]);
    assert!(d.is_finite() && (d - 1e30).abs() / 1e30 < 1e-5);
    assert!(viewport_diag([f32::MAX, f32::MAX]).is_finite());
    assert!(!viewport_diag([f32::INFINITY, 1.0]).is_finite() && !viewport_diag([f32::NAN, 1.0]).is_finite());
    assert!(build_circle(Some("0"), Some("0"), Some("10%"), [1e30, 1e30], 12.0).is_some());
    let mut props = ResolvedProps::new();
    props.set_borrowed(PropId::StrokeWidth, "10%");
    let mut style = InheritedStyle::root([0, 0, 0, 255]);
    assert!(!style.apply_props(&props, None, [1e30, 1e30]).display_none);
    assert!(style.stroke_width.is_finite() && (style.stroke_width - 1e29).abs() / 1e29 < 1e-5);

    // 2. Linear and radial gradients evaluate large coordinates and focal clamping in `f64`.
    let stops: Arc<[GradientStop]> = Arc::from([
        GradientStop { offset: 0.0, color: [0, 0, 200, 255], is_current_color: false, stop_opacity: 1.0 },
        GradientStop { offset: 1.0, color: [200, 0, 0, 255], is_current_color: false, stop_opacity: 1.0 },
    ]);
    let sample = |def: &GradientDef, vp: [f32; 2], x: u32, y: u32| {
        let mut lut = None;
        GradientSampler::new(def, [0.0, 0.0, 16.0, 16.0], Transform::IDENTITY, 1.0, [0; 4], vp, &mut lut).unwrap().sample(x, y)
    };
    let mk_lin = |x1, x2| GradientDef::Linear(LinearGradient {
        x1, y1: Length::Number(0.0), x2, y2: Length::Number(0.0),
        units: Units::UserSpaceOnUse, transform: Transform::IDENTITY, spread: SpreadMethod::Pad, stops: Arc::clone(&stops),
    });
    let mk_rad = |cx, r, fx| GradientDef::Radial(RadialGradient {
        cx, cy: Length::Number(0.0), r, fx, fy: fx.map(|_| Length::Number(0.0)), fr: Length::Number(0.0),
        units: Units::UserSpaceOnUse, transform: Transform::IDENTITY, spread: SpreadMethod::Pad, stops: Arc::clone(&stops),
    });
    let lin_mid = sample(&mk_lin(Length::Number(-1e20), Length::Number(1e20)), [16.0, 16.0], 0, 0);
    assert!((i32::from(lin_mid[0]) - 100).abs() <= 2 && lin_mid[3] == 255);
    assert_eq!(sample(&mk_lin(Length::Em(1e38), Length::Number(10.0)), [16.0, 16.0], 0, 0), [200, 0, 0, 255]);
    let near_edge = sample(&mk_rad(Length::Number(0.0), Length::Number(10.0), Some(Length::Number(1e20))), [16.0, 16.0], 9, 0);
    assert!(near_edge[2] > 150 && near_edge[0] < 50, "clamped focal near (10,0): {near_edge:?}");
    assert_eq!(sample(&mk_rad(Length::Number(0.0), Length::Percent(0.1), None), [1e30, 1e30], 0, 0), [0, 0, 200, 255]);
    assert_eq!(sample(&mk_rad(Length::Em(1e38), Length::Number(10.0), None), [16.0, 16.0], 0, 0), [200, 0, 0, 255]);

    // 3. `parse_transform` and basic shape builders reject non-finite values and overflowing extents.
    for raw in ["scale(1e25) scale(1e25)", "translate(3e38) translate(3e38)", "rotate(180, 3e38, 3e38)", "translate(10, NaN)", "translate(10, 1e40)"] {
        assert_eq!(parse_transform(raw), Transform::IDENTITY, "raw={raw}");
    }
    assert_eq!(parse_transform("translate(2, 3)"), Transform::translation(2.0, 3.0));
    let nested_tf = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><g transform="scale(1e25)"><g transform="scale(1e25)"><rect width="1" height="1" fill="#f00"/></g></g></svg>"##;
    assert!(compile_svg(nested_tf, &SvgOptions::default()).unwrap().cmds.is_empty());
    assert!(build_rect(Some("3e38"), Some("0"), Some("3e38"), Some("4"), None, None, [10.0, 10.0], 12.0).is_none());
    assert!(build_rect(Some("1e20em"), Some("0"), Some("4"), Some("4"), None, None, [10.0, 10.0], 1e30).is_none());
    assert!(build_rect(Some("0"), Some("0"), Some("10"), Some("10"), Some("1e20em"), None, [10.0, 10.0], 1e30).is_none());
    assert!(build_circle(Some("3e38"), Some("0"), Some("1e38"), [10.0, 10.0], 12.0).is_none());
    assert!(build_circle(Some("0"), Some("0"), Some("2e38"), [10.0, 10.0], 12.0).is_none());
    assert!(build_ellipse(Some("3e38"), Some("0"), Some("1e38"), Some("4"), [10.0, 10.0], 12.0).is_none());
    assert!(build_ellipse(Some("0"), Some("0"), Some("2e38"), Some("4"), [10.0, 10.0], 12.0).is_none());
    assert!(build_line(Some("1e20em"), Some("0"), Some("4"), Some("4"), [10.0, 10.0], 1e30).is_none());
    assert!(build_line(Some("-3e38"), Some("0"), Some("3e38"), Some("0"), [10.0, 10.0], 12.0).is_none());
}

#[test]
fn canvas_export_guards_and_pixmap_linear_slice_safety() {
    // 1. Large integral floats avoid `i64` saturation; large-viewport radial gradients stay finite.
    let black = [0, 0, 0, 255];
    let huge = compile_icon_plan(r##"<path d="M1e20 0L-1e20 10L0 10Z" fill="#f00"/>"##, [0.0, 0.0, 16.0, 16.0], 16, black, 1.0).unwrap().to_canvas_ops().unwrap();
    let d = &huge.ops[0].path;
    assert!(!d.contains("9223372036854775807") && !d.contains("9223372036854775808"), "d={d}");
    assert!(d.starts_with("M10000000") && d.contains("L-10000000"), "d={d}");

    let huge_rad = compile_icon_plan(
        r##"<defs><radialGradient id="rg" gradientUnits="userSpaceOnUse" cx="0" cy="0" r="50%"><stop offset="0" stop-color="#000"/><stop offset="1" stop-color="#fff"/></radialGradient></defs><rect width="1e30" height="1e30" fill="url(#rg)"/>"##,
        [0.0, 0.0, 1e30, 1e30], 16, black, 1.0,
    ).unwrap().to_canvas_ops().unwrap();
    assert!(matches!(huge_rad.ops[0].fill.as_ref().map(|f| &f.paint), Some(CanvasPaint::RadialGradient(_))));

    // 2. Multi-shape `<clipPath>` falls back to `None` on even-odd, mixed rules, or child clips.
    let export = |body: &str, cc: [u8; 4]| compile_icon_plan(body, [0.0, 0.0, 16.0, 16.0], 16, cc, 1.0).unwrap().to_canvas_ops();
    let single_eo = export(r##"<defs><clipPath id="c"><rect width="8" height="8" clip-rule="evenodd"/></clipPath></defs><rect width="16" height="16" fill="#f00" clip-path="url(#c)"/>"##, black).unwrap();
    assert_eq!(single_eo.ops[0].clips[0].rule, Rule::EvenOdd);
    assert!(export(r##"<defs><clipPath id="c"><rect width="8" height="8"/><rect x="8" width="8" height="8"/></clipPath></defs><rect width="16" height="16" fill="#f00" clip-path="url(#c)"/>"##, black).is_some());
    assert!(export(r##"<defs><clipPath id="c"><rect width="8" height="8" clip-rule="evenodd"/><rect x="4" width="8" height="8" clip-rule="evenodd"/></clipPath></defs><rect width="16" height="16" fill="#f00" clip-path="url(#c)"/>"##, black).is_none());
    assert!(export(r##"<defs><clipPath id="c"><rect width="8" height="8"/><rect x="4" width="8" height="8" clip-rule="evenodd"/></clipPath></defs><rect width="16" height="16" fill="#f00" clip-path="url(#c)"/>"##, black).is_none());
    assert!(export(r##"<defs><clipPath id="i"><rect width="4" height="4"/></clipPath><clipPath id="c"><rect width="8" height="8" clip-path="url(#i)"/><rect x="8" width="8" height="8"/></clipPath></defs><rect width="16" height="16" fill="#f00" clip-path="url(#c)"/>"##, black).is_none());
    assert_eq!(export(r##"<defs><clipPath id="e"/></defs><rect width="8" height="8" fill="#f00" clip-path="url(#e)"/><rect x="8" width="8" height="8" fill="#0f0"/>"##, black).unwrap().ops.len(), 1);

    // 3. Silhouette masks resolve `currentColor`, suppress invalid bounds, and clip overflowing masks.
    let lum_mask = r##"<defs><mask id="m"><rect width="16" height="16" fill="currentColor"/></mask></defs><rect width="16" height="16" fill="#f00" mask="url(#m)"/>"##;
    assert!(export(lum_mask, black).is_none() && export(lum_mask, [255, 255, 255, 0]).is_none());
    assert_eq!(export(lum_mask, [255, 255, 255, 255]).unwrap().ops[0].clips.len(), 1);
    let alpha_mask = r##"<defs><mask id="m" mask-type="alpha"><rect width="16" height="16" fill="currentColor"/></mask></defs><rect width="16" height="16" fill="#f00" mask="url(#m)"/>"##;
    assert!(export(alpha_mask, black).is_some() && export(alpha_mask, [0, 0, 0, 0]).is_none());
    let neg_mask = r##"<defs><mask id="m" maskUnits="userSpaceOnUse" width="-4" height="8"><rect width="16" height="16" fill="white"/></mask></defs><rect width="16" height="16" fill="#f00" mask="url(#m)"/><rect x="8" width="8" height="8" fill="#0f0"/>"##;
    assert_eq!(export(neg_mask, black).unwrap().ops.len(), 1);
    let tight_mask = export(r##"<defs><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="8" height="8"><rect width="16" height="16" fill="white"/></mask></defs><rect width="16" height="16" fill="#f00" mask="url(#m)"/>"##, black).unwrap();
    assert_eq!(tight_mask.ops[0].clips.len(), 2);
    assert_eq!(tight_mask.ops[0].clips[0].path, "M0 0L8 0L8 8L0 8Z");
    assert!(export(r##"<g transform="scale(1e25)"><g transform="scale(1e25)"><rect width="1" height="1" fill="#f00"/></g></g>"##, black).is_none());
    assert!(compile_icon_plan(r##"<g transform="scale(1e38)"><rect width="1" height="1" fill="#f00"/></g>"##, [0.0, 0.0, 16.0, 16.0], 160, black, 1.0).unwrap().to_canvas_ops().is_none());

    // 4. `Pixmap::to_linear_premul_into` safely converts only the overlapping whole-pixel prefix.
    let pm = Pixmap::from_premul_vec(2, 1, vec![10, 20, 30, 255, 40, 80, 120, 128]).unwrap();
    assert!(!pm.to_linear_premul_into(&mut []));
    let mut short = [0xEEu8; 6];
    assert!(!pm.to_linear_premul_into(&mut short));
    assert_eq!((&short[..4], &short[4..]), (&[10, 20, 30, 255][..], &[0xEE, 0xEE][..]));
    let mut long = [0xEEu8; 12];
    assert!(pm.to_linear_premul_into(&mut long));
    assert_eq!((&long[..4], long[7], &long[8..]), (&[10, 20, 30, 255][..], 128, &[0xEE; 4][..]));
}

#[test]
fn gradient_lut_cache_and_composite_row_parity() {
    let st = |offset, color, is_current_color, stop_opacity| GradientStop { offset, color, is_current_color, stop_opacity };
    let s_a: Arc<[GradientStop]> = Arc::from([
        st(0.0, [240, 20, 40, 255], false, 1.0), st(0.5, [20, 220, 80, 200], false, 1.0), st(1.0, [10, 40, 250, 255], false, 1.0),
    ]);
    let s_b: Arc<[GradientStop]> = Arc::from([
        st(0.0, [10, 20, 30, 255], false, 1.0), st(0.0, [0, 0, 0, 255], true, 0.75), st(1.0, [250, 240, 10, 180], false, 1.0),
    ]);
    let s_short: Arc<[GradientStop]> = Arc::from([s_b[0], s_b[1]]);
    let s_pad_zero: Arc<[GradientStop]> = Arc::from([s_b[0], s_b[1], st(0.0, [0; 4], false, 1.0)]);
    let s_eight: Arc<[GradientStop]> = Arc::from((0..8u8).map(|i| st(f32::from(i) / 7.0, [i * 30, 255 - i * 30, 90, 240], false, 1.0)).collect::<Vec<_>>());
    let s_long: Arc<[GradientStop]> = Arc::from((0..10u8).map(|i| st(f32::from(i) / 9.0, [i * 25, 255 - i * 25, 128, 220], false, 1.0)).collect::<Vec<_>>());
    let lin = |stops: &Arc<[GradientStop]>, x2, tf, spread| GradientDef::Linear(LinearGradient {
        x1: Length::Number(0.0), y1: Length::Number(0.0), x2: Length::Number(x2), y2: Length::Number(0.0),
        units: Units::UserSpaceOnUse, transform: tf, spread, stops: Arc::clone(stops),
    });
    let rad = |stops: &Arc<[GradientStop]>, fx, fr, tf, spread| GradientDef::Radial(RadialGradient {
        cx: Length::Number(8.0), cy: Length::Number(6.0), r: Length::Number(10.0),
        fx: Some(Length::Number(fx)), fy: Some(Length::Number(4.0)), fr: Length::Number(fr),
        units: Units::UserSpaceOnUse, transform: tf, spread, stops: Arc::clone(stops),
    });
    let (sk, id) = (Transform::new(0.8, 0.35, -0.45, 1.15, -3.25, 2.75), Transform::IDENTITY);
    let (mut slot, mut slot_ptr): (Option<Box<GradientLut>>, Option<*const GradientLut>) = (None, None);
    let cases = [
        (lin(&s_a, 16.0, id, SpreadMethod::Pad), 1.0, [0, 0, 0, 255]),
        (lin(&s_a, 16.0, sk, SpreadMethod::Reflect), 1.0, [255, 0, 0, 255]),
        (lin(&s_a, 0.0, id, SpreadMethod::Pad), 1.0, [0, 0, 0, 255]),
        (lin(&s_a, 16.0, sk, SpreadMethod::Repeat), 0.4, [0, 0, 0, 255]),
        (lin(&s_b, 16.0, sk, SpreadMethod::Pad), 1.0, [10, 200, 240, 255]),
        (lin(&s_b, 16.0, sk, SpreadMethod::Pad), 1.0, [200, 10, 90, 160]),
        (lin(&s_short, 16.0, id, SpreadMethod::Pad), 0.7, [200, 10, 90, 160]),
        (lin(&s_pad_zero, 16.0, id, SpreadMethod::Pad), 0.7, [200, 10, 90, 160]),
        (lin(&s_eight, 16.0, id, SpreadMethod::Pad), 1.0, [0, 0, 0, 255]),
        (rad(&s_long, 5.0, 1.5, sk, SpreadMethod::Repeat), 0.85, [0, 0, 0, 255]),
        (lin(&s_eight, 16.0, id, SpreadMethod::Pad), 1.0, [0, 0, 0, 255]),
        (rad(&s_b, 6.0, 0.0, id, SpreadMethod::Reflect), 0.6, [80, 160, 240, 200]),
        (rad(&s_a, 8.0, 8.0, sk, SpreadMethod::Pad), 1.0, [0, 0, 0, 255]),
        (rad(&s_a, 8.0, 10.0, sk, SpreadMethod::Pad), 1.0, [0, 0, 0, 255]),
    ];
    let mask = [0u8, 255, 1, 127, 128, 254, 0, 63, 255, 19, 255, 0];
    let seed = [0u8, 0, 0, 0, 40, 20, 10, 120, 200, 200, 200, 255, 15, 30, 45, 90];
    let bbox = [0.0, 0.0, 16.0, 16.0];
    for (ci, (def, op, cc)) in cases.iter().enumerate() {
        let mut fresh = None;
        let exp = GradientSampler::new(def, bbox, id, *op, *cc, [16.0, 16.0], &mut fresh).unwrap();
        let act = GradientSampler::new(def, bbox, id, *op, *cc, [16.0, 16.0], &mut slot).unwrap();
        for (y, x0) in [(0u32, 0u32), (5, 3), (11, 7)] {
            let mut got: Vec<u8> = seed.iter().copied().cycle().take(mask.len() * 4).collect();
            let mut want = got.clone();
            act.composite_row(y, x0, &mask, &mut got);
            for (i, &cov) in mask.iter().enumerate() {
                if cov != 0 {
                    src_over_pixel(&mut want[i * 4..i * 4 + 4], scale_premul(exp.sample(x0 + i as u32, y), cov));
                }
            }
            assert_eq!(got, want, "case={ci} y={y} x0={x0}");
        }
        drop(act);
        let cur = slot.as_deref().map(std::ptr::from_ref).unwrap();
        assert_eq!(*slot_ptr.get_or_insert(cur), cur);
    }
    for r in [20u8, 200, 110, 250] {
        let tmp: Arc<[GradientStop]> = Arc::from([st(0.0, [r, 0, 0, 255], false, 1.0), st(1.0, [0, 0, r, 255], false, 1.0)]);
        let def = lin(&tmp, 16.0, id, SpreadMethod::Pad);
        let mut fresh = None;
        let exp = GradientSampler::new(&def, bbox, id, 1.0, [0; 4], [16.0, 16.0], &mut fresh).unwrap();
        let act = GradientSampler::new(&def, bbox, id, 1.0, [0; 4], [16.0, 16.0], &mut slot).unwrap();
        assert_eq!(act.sample(0, 0), exp.sample(0, 0), "r={r}");
    }
    let s = GradientSampler::new(&cases[0].0, bbox, id, 1.0, [0; 4], [16.0, 16.0], &mut slot).unwrap();
    let (mut short, mut want_short) = ([0xAAu8; 10], [0xAAu8; 10]);
    s.composite_row(0, u32::MAX, &[255, 128, 255, 255], &mut short);
    src_over_pixel(&mut want_short[0..4], scale_premul(s.sample(u32::MAX, 0), 255));
    src_over_pixel(&mut want_short[4..8], scale_premul(s.sample(u32::MAX, 0), 128));
    assert_eq!(short, want_short);
}
