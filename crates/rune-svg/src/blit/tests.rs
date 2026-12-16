//! Regression tests for dirty-rectangle-bounded SVG mask rasterization, compositing, clipping,
//! and pattern sub-mask budget accounting.

use crate::aaa::{Mask, Rule, Scratch};
use crate::blit::layer::apply_rect_clip;
use crate::blit::mask::{clear_mask_rect, ensure_zeroed_mask, rasterize_path_mask_bounded};
use crate::blit::pixmap::Pixmap;
use crate::blit::render_compiled;
use crate::geom::{Fill, Format, Origin, Transform};
use crate::path_stroke::{PathBuf, PathBuilder};
use crate::{CompileBudget, SvgOptions, compile_svg, render_svg_rgba};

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
    let mut pm = Pixmap::new(32, 32).unwrap();
    pm.data_mut().fill(255);
    apply_rect_clip(&mut pm, [6.0, 8.0, 20.0, 22.0], Transform::IDENTITY, &mut scratch, &mut clip_buf);
    assert!(clip_buf.iter().all(|&b| b == 0));
    assert_eq!(pixel(pm.data(), 32, 10, 12), [255, 255, 255, 255]);
    assert_eq!(pixel(pm.data(), 32, 5, 8), [0, 0, 0, 0]);

    pm.data_mut().fill(255);
    apply_rect_clip(&mut pm, [10.0, 10.0, 14.0, 14.0], Transform::IDENTITY, &mut scratch, &mut clip_buf);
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

    // Allow root + layer + feFlood (`last` and named `"a"`) = 4 planes, then fail allocating the
    // paused `<feImage>` sub-render's 5th plane. Paused filter extra bytes and the popped layer
    // charge must all be released, leaving only the root surface charged.
    let mut tight = CompileBudget::root();
    tight.max_alloc_bytes = PLANE * 4;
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
    assert_eq!(tight.peak_alloc_bytes, PLANE * 4);
    assert_eq!(tight.live_alloc_bytes, PLANE);
}
