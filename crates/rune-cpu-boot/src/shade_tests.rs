use super::*;
use rune_paint::{Instance, KIND_INSET, KIND_SHADOW, NO_CLIP};

fn outer_shadow(rect: [f32; 4], radii: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        radii,
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_SHADOW, sigma, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn inset_shadow(rect: [f32; 4], radii: [f32; 4], spread: f32, sigma: f32, offset: [f32; 2]) -> Instance {
    Instance {
        rect,
        radii,
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [spread, KIND_INSET, sigma, 1.0],
        uv: [offset[0], offset[1], 0.0, 0.0],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

/// Brute-force 2D Gaussian blur of a rounded box centered at the origin, evaluated at `p`.
fn gaussian_blur_box(p: [f32; 2], half: [f32; 2], radii: [f32; 4], sigma: f32) -> f32 {
    let reach = (4.0 * sigma).ceil() as i32;
    let sub = 4;
    let h = 1.0 / sub as f32;
    let inv_two_s2 = 1.0 / (2.0 * sigma * sigma);
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for dy in (-reach * sub)..=(reach * sub) {
        let oy = dy as f32 * h;
        let wy = (-f64::from(oy * oy * inv_two_s2)).exp();
        for dx in (-reach * sub)..=(reach * sub) {
            let ox = dx as f32 * h;
            let w = wy * (-f64::from(ox * ox * inv_two_s2)).exp();
            den += w;
            if sd_rounded([p[0] - ox, p[1] - oy], half, radii) <= 0.0 {
                num += w;
            }
        }
    }
    (num / den) as f32
}

#[test]
fn mixed_corner_shadow_is_mirror_symmetric() {
    let rect = [20.0, 20.0, 80.0, 32.0];
    let cx = rect[0] + rect[2] * 0.5;
    let cy = rect[1] + rect[3] * 0.5;

    // Outer shadow: [4, 12, 12, 12] vs its horizontal mirror [12, 4, 12, 12].
    let left_tail = outer_shadow(rect, [4.0, 12.0, 12.0, 12.0], 2.5);
    let right_tail = outer_shadow(rect, [12.0, 4.0, 12.0, 12.0], 2.5);
    for dy in [-18.0f32, -15.0, -12.0, 0.0, 12.0, 15.0, 18.0] {
        for dx in [-43.0f32, -39.0, -35.0, -20.0, 0.0, 20.0, 35.0, 39.0, 43.0] {
            let a = boxes(&left_tail, Kind::Shadow, [cx + dx, cy + dy])[3];
            let b = boxes(&right_tail, Kind::Shadow, [cx - dx, cy + dy])[3];
            assert!(
                (a - b).abs() <= 1e-5,
                "outer shadow not mirror-symmetric at offset ({dx}, {dy}): left_tail={a}, mirrored right_tail={b}",
            );
        }
    }
    // Just outside the tight 4 px top-left corner must be darker than outside the 12 px top-right corner.
    let near_small = boxes(&left_tail, Kind::Shadow, [cx - 38.0, cy - 14.0])[3];
    let near_large = boxes(&left_tail, Kind::Shadow, [cx + 38.0, cy - 14.0])[3];
    assert!(
        near_small > near_large + 0.2,
        "tight corner must cast a fuller shadow than rounded corner: small={near_small}, large={near_large}",
    );

    // Inset shadow: [4, 12, 12, 12] vs its horizontal mirror [12, 4, 12, 12].
    let inset_left = inset_shadow(rect, [4.0, 12.0, 12.0, 12.0], 2.0, 2.5, [0.0, 2.0]);
    let inset_right = inset_shadow(rect, [12.0, 4.0, 12.0, 12.0], 2.0, 2.5, [0.0, 2.0]);
    for dy in [-14.0f32, -10.0, 0.0, 10.0, 14.0] {
        for dx in [-36.0f32, -32.0, -20.0, 0.0, 20.0, 32.0, 36.0] {
            let a = boxes(&inset_left, Kind::Inset, [cx + dx, cy + dy])[3];
            let b = boxes(&inset_right, Kind::Inset, [cx - dx, cy + dy])[3];
            assert!(
                (a - b).abs() <= 1e-5,
                "inset shadow not mirror-symmetric at offset ({dx}, {dy}): inset_left={a}, mirrored inset_right={b}",
            );
        }
    }
}

#[test]
fn mixed_corner_shadow_matches_gaussian_blur_reference() {
    let rect = [20.0, 20.0, 80.0, 32.0];
    let half = [40.0, 16.0];
    let cx = rect[0] + half[0];
    let cy = rect[1] + half[1];
    let sigma = 2.0;
    let diag = std::f32::consts::FRAC_1_SQRT_2;

    for radii in [[12.0; 4], [4.0, 12.0, 12.0, 12.0], [0.0, 12.0, 4.0, 8.0]] {
        let inst = outer_shadow(rect, radii, sigma);
        let corners = [
            (-1.0f32, -1.0f32, radii[0]),
            (1.0, -1.0, radii[1]),
            (1.0, 1.0, radii[2]),
            (-1.0, 1.0, radii[3]),
        ];
        for (sx, sy, r) in corners {
            for out in [1.0f32, 2.0, 4.0] {
                let d = r * (1.0 - diag) - out * diag;
                let p = [sx * (half[0] - d), sy * (half[1] - d)];
                let got = boxes(&inst, Kind::Shadow, [cx + p[0], cy + p[1]])[3];
                let want = gaussian_blur_box(p, half, radii, sigma);
                assert!(
                    (got - want).abs() <= 0.02,
                    "radii {radii:?}, {out} px outside corner ({sx}, {sy}) at {p:?}: got {got}, reference {want}",
                );
            }
        }
    }
}

#[test]
fn shadow_row_matches_per_pixel_shadow_for_mixed_and_equal_corners() {
    let rect = [24.0, 24.0, 96.0, 48.0];
    let cx = rect[0] + rect[2] * 0.5;
    let cases = [
        outer_shadow(rect, [12.0; 4], 3.0),
        outer_shadow(rect, [4.0, 12.0, 12.0, 12.0], 2.5),
        outer_shadow(rect, [0.0, 14.0, 6.0, 10.0], 1.5),
        outer_shadow(rect, [24.0; 4], 2.0),
        Instance {
            radii: [10.0, 10.0, 10.0, 6.0],
            uv: [8.0, 8.0, 80.0, 32.0],
            ..outer_shadow(rect, [10.0; 4], 3.0)
        },
    ];
    for inst in &cases {
        for y in 12..84 {
            let py = y as f32 + 0.5;
            let row = shadow_row(inst, py);
            for x in 12..132 {
                let px = x as f32 + 0.5;
                let dx = px - cx;
                let cov = if row.inside(dx) { SHADOW_INSIDE } else { row.sum(dx) };
                let from_row = shadow_cov(inst, &row, px, cov);
                let per_px = boxes(inst, Kind::Shadow, [px, py]);
                assert_eq!(
                    from_row.map(f32::to_bits),
                    per_px.map(f32::to_bits),
                    "ShadowRow diverged from boxes at ({px}, {py}) for radii {:?} uv {:?}",
                    inst.radii,
                    inst.uv,
                );
                if inst.uv[2] <= 0.0
                    && let Some((reach, flat_cov)) = row.flat()
                    && dx.abs() <= reach
                {
                    assert_eq!(cov.to_bits(), flat_cov.to_bits(), "flat span mismatch at ({px}, {py})");
                }
            }
        }
    }
}

#[test]
fn shadow_inside_early_return_covers_circle_interior_and_matches_row_sum() {
    let rect = [20.0, 20.0, 80.0, 80.0];
    let inst = outer_shadow(rect, [40.0; 4], 3.0);
    let cx = rect[0] + rect[2] * 0.5;
    let cy = rect[1] + rect[3] * 0.5;
    let mid_row = shadow_row(&inst, cy);
    assert!(mid_row.inside(0.0), "circle center 40 px > 6*3 px inside must hit early return");
    assert!(mid_row.flat().is_some_and(|(r, v)| r >= 21.0 && v == SHADOW_INSIDE));
    assert!(!mid_row.inside(23.0), "point 17 px < 6*3 px from circle edge must stay on erf loop");
    assert!(!mid_row.inside(f32::NAN), "NaN x must never take the interior early return");

    let mut inside_count = 0usize;
    for y in 16..104 {
        let py = y as f32 + 0.5;
        let row = shadow_row(&inst, py);
        for x in 16..104 {
            let px = x as f32 + 0.5;
            let dx = px - cx;
            let is_in = row.inside(dx);
            if is_in {
                inside_count += 1;
                let full = row.sum(dx);
                assert!(
                    (full - SHADOW_INSIDE).abs() < 2e-6,
                    "early return at ({px}, {py}) drifted from full sum: {full} vs {SHADOW_INSIDE}",
                );
            }
            let cov = if is_in { SHADOW_INSIDE } else { row.sum(dx) };
            assert_eq!(
                shadow_cov(&inst, &row, px, cov).map(f32::to_bits),
                boxes(&inst, Kind::Shadow, [px, py]).map(f32::to_bits),
                "circle ShadowRow diverged from boxes at ({px}, {py})",
            );
            if let Some((reach, flat_cov)) = row.flat()
                && dx.abs() <= reach
            {
                assert_eq!(cov.to_bits(), flat_cov.to_bits(), "circle flat span mismatch at ({px}, {py})");
            }
        }
    }
    assert!(inside_count > 1_400, "expected ~pi*22^2 interior pixels, got {inside_count}");
}

#[test]
fn clip_alpha_rejects_empty_and_inverted_fractional_clips() {
    use rune_paint::{KIND_RECT, pack_fade};

    let make = |clip: [f32; 4], soft: bool, rounded: bool| {
        let mut inst = Instance {
            rect: [0.0, 0.0, 64.0, 64.0],
            radii: [0.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip,
            fade: [0; 4],
        };
        if soft {
            inst.fade = pack_fade([4.0; 4], clip, clip);
        }
        if rounded {
            inst.round_clip_corners([6.0; 4]);
        }
        Clip::of(&inst)
    };

    for clip in [
        [10.4, 20.4, 10.4, 20.4],
        [10.4, 20.6, 10.4, 50.0],
        [10.6, 20.4, 10.4, 50.0],
    ] {
        for (soft, rounded) in [(false, false), (true, false), (false, true)] {
            let c = make(clip, soft, rounded);
            for p in [[10.4, 20.4], [10.5, 20.5], [10.5, 30.5]] {
                assert_eq!(
                    c.alpha(p),
                    0.0,
                    "empty/inverted clip {clip:?} (soft={soft}, rounded={rounded}) must have 0 alpha at {p:?}"
                );
            }
        }
    }

    let sub = make([10.4, 20.4, 10.6, 20.6], false, false);
    assert!(sub.alpha([10.5, 20.5]) > 0.0, "non-empty subpixel clip must retain positive coverage");
}

#[test]
fn sd_slanted_guards_non_positive_and_non_finite_dimensions() {
    let p = [1.0, 2.0];
    let radii = [0.0; 4];

    // Degenerate, inverted, non-finite, and overflowing/underflowing aspect ratios fall back to
    // `sd_rounded` without panicking in `f32::clamp`.
    for half in [
        [-0.25, 5.0],
        [0.0, 5.0],
        [5.0, -0.25],
        [5.0, 0.0],
        [-2.0, -3.0],
        [f32::INFINITY, f32::INFINITY],
        [f32::INFINITY, 5.0],
        [5.0, f32::INFINITY],
        [f32::NEG_INFINITY, 5.0],
        [f32::NAN, 5.0],
        [5.0, f32::NAN],
        [f32::NAN, f32::NAN],
        [f32::MAX, f32::MIN_POSITIVE],
        [f32::MIN_POSITIVE, f32::MAX],
    ] {
        let got = sd_slanted(p, half, radii, 0.5);
        let want = sd_rounded(p, half, radii);
        if want.is_nan() {
            assert!(got.is_nan(), "half={half:?}: got {got}, expected NaN");
        } else {
            assert_eq!(got.to_bits(), want.to_bits(), "half={half:?}: got {got}, want {want}");
        }
    }

    // Valid slanted boxes preserve their parallelogram distance and narrow-box lean clamp.
    // Top-left corner `[-18, -8]` is inside the upright box but cut away by a positive slant.
    let slanted = sd_slanted([-18.0, -8.0], [20.0, 10.0], radii, 0.5);
    let upright = sd_rounded([-18.0, -8.0], [20.0, 10.0], radii);
    assert!(upright < 0.0 && slanted > 0.0, "valid slant must cut top-left corner: slanted={slanted}, upright={upright}");

    let clamped = sd_slanted([1.0, 2.0], [5.0, 10.0], radii, 2.0);
    let at_limit = sd_slanted([1.0, 2.0], [5.0, 10.0], radii, 0.5);
    assert_eq!(clamped.to_bits(), at_limit.to_bits(), "narrow box slant must clamp to half[0] / half[1]");
}

#[test]
fn paint_slanted_rect_and_radial_with_negative_or_infinite_dims_does_not_panic() {
    use rune_image::pixels::ImageAtlas;
    use rune_paint::{KIND_RADIAL, KIND_RECT};
    use rune_text::Atlas;

    let (w, h) = (32u32, 32u32);
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let cases = [
        // Slanted KIND_RECT with negative width (survives pixel_bounds via grow padding).
        Instance {
            rect: [10.0, 10.0, -0.5, 10.0],
            radii: [0.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.5, 0.0, 0.0, -1.0],
            clip: NO_CLIP,
            fade: [0; 4],
        },
        // Slanted KIND_RECT with infinite dimensions (clamped to target by pixel_bounds).
        Instance {
            rect: [10.0, 10.0, f32::INFINITY, f32::INFINITY],
            radii: [0.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.5, 0.0, 0.0, -1.0],
            clip: NO_CLIP,
            fade: [0; 4],
        },
        // Slanted KIND_RADIAL (angled linear gradient) with negative width.
        Instance {
            rect: [10.0, 10.0, -0.5, 10.0],
            radii: [0.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0, 0.0, 1.0, 1.0],
            params: [0.0, KIND_RADIAL, 0.0, 1.0],
            uv: [0.05, 0.0, 0.0, 0.5],
            clip: NO_CLIP,
            fade: [0; 4],
        },
        // Slanted KIND_RADIAL (angled linear gradient) with infinite dimensions.
        Instance {
            rect: [10.0, 10.0, f32::INFINITY, f32::INFINITY],
            radii: [0.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0, 0.0, 1.0, 1.0],
            params: [0.0, KIND_RADIAL, 0.0, 1.0],
            uv: [0.05, 0.0, 0.0, 0.5],
            clip: NO_CLIP,
            fade: [0; 4],
        },
    ];

    for inst in cases {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let scene = crate::Scene::new(std::slice::from_ref(&inst), &atlas, &images, (w, h), [0.0; 4]);
        crate::paint(&scene, &mut crate::Target::new(&mut buf, w, h), 1)
            .expect("paint must handle degenerate slanted instances without panicking");
    }
}
