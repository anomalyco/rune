//! Parity and edge-case tests for fast radial-gradient evaluation, `GradientLut::all_opaque`
//! writes, `Pixmap::composite_pixmap` sparse/chunked blits, and `blend_mode_pixel` LUT paths.

#[cfg(feature = "svg")]
use std::sync::Arc;

#[cfg(feature = "svg")]
use crate::blit::gradient::{GradientLut, GradientSampler};
#[cfg(feature = "svg")]
use crate::blit::pixmap::{premul_rgba, scale_premul};
use crate::blit::pixmap::{BlendMode, Pixmap, blend_mode_pixel, mul255, src_over_pixel};
#[cfg(feature = "svg")]
use crate::compile::defs::{GradientDef, GradientStop, RadialGradient, SpreadMethod, Units};
#[cfg(feature = "svg")]
use crate::compile::shapes::{invert_tf, map_pt};
#[cfg(feature = "svg")]
use crate::geom::Transform;
#[cfg(feature = "svg")]
use crate::xml::Length;

const ALL_MODES: [BlendMode; 12] = [
    BlendMode::Normal,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Darken,
    BlendMode::Lighten,
    BlendMode::ColorDodge,
    BlendMode::ColorBurn,
    BlendMode::HardLight,
    BlendMode::SoftLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
];

fn ref_composite_pixmap(
    dst: &mut Pixmap,
    src: &Pixmap,
    offset_x: i32,
    offset_y: i32,
    opacity: f32,
    mode: BlendMode,
) {
    let alpha_scale = (opacity.clamp(0.0, 1.0) * 255.0).round() as u16;
    if alpha_scale == 0 {
        return;
    }
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let (x0, y0) = (offset_x.max(0), offset_y.max(0));
    let (x1, y1) = (offset_x.saturating_add(sw).min(dw), offset_y.saturating_add(sh).min(dh));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (dst_stride, src_stride) = (dst.width() as usize, src.width() as usize);
    let src_data = src.data();
    let dst_data = dst.data_mut();
    for dy in y0..y1 {
        let sy = (dy - offset_y) as usize;
        for dx in x0..x1 {
            let sx = (dx - offset_x) as usize;
            let s_idx = (sy * src_stride + sx) * 4;
            let mut sp = [src_data[s_idx], src_data[s_idx + 1], src_data[s_idx + 2], src_data[s_idx + 3]];
            if sp[3] == 0 {
                continue;
            }
            if alpha_scale < 255 {
                sp = [
                    mul255(sp[0], alpha_scale),
                    mul255(sp[1], alpha_scale),
                    mul255(sp[2], alpha_scale),
                    mul255(sp[3], alpha_scale),
                ];
                if sp[3] == 0 {
                    continue;
                }
            }
            let d_idx = ((dy as usize) * dst_stride + dx as usize) * 4;
            if mode == BlendMode::Normal {
                src_over_pixel(&mut dst_data[d_idx..d_idx + 4], sp);
            } else {
                blend_mode_pixel(&mut dst_data[d_idx..d_idx + 4], sp, mode);
            }
        }
    }
}

fn ref_hard_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb * (2.0 * cs)
    } else {
        let s = 2.0 * cs - 1.0;
        cb + s - cb * s
    }
}

fn ref_blend_channel(cb: f32, cs: f32, mode: BlendMode) -> f32 {
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => cb * cs,
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::Overlay => ref_hard_light(cs, cb),
        BlendMode::Darken => cb.min(cs),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::ColorDodge => {
            if cb <= 0.0 { 0.0 } else if cs >= 1.0 { 1.0 } else { (cb / (1.0 - cs)).min(1.0) }
        }
        BlendMode::ColorBurn => {
            if cb >= 1.0 { 1.0 } else if cs <= 0.0 { 0.0 } else { 1.0 - ((1.0 - cb) / cs).min(1.0) }
        }
        BlendMode::HardLight => ref_hard_light(cb, cs),
        BlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 { ((16.0 * cb - 12.0) * cb + 4.0) * cb } else { cb.sqrt() };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
    }
}

fn ref_blend_mode_pixel(dst: &mut [u8], src: [u8; 4], mode: BlendMode) {
    let (sa, da) = (f32::from(src[3]) / 255.0, f32::from(dst[3]) / 255.0);
    if sa <= 0.0 {
        return;
    }
    if da <= 0.0 {
        dst[0..4].copy_from_slice(&src);
        return;
    }
    let out_a = sa + da - sa * da;
    let (inv_sa, inv_da) = (1.0 / sa, 1.0 / da);
    for c in 0..3 {
        let cs = (f32::from(src[c]) / 255.0 * inv_sa).clamp(0.0, 1.0);
        let cd = (f32::from(dst[c]) / 255.0 * inv_da).clamp(0.0, 1.0);
        let b = ref_blend_channel(cd, cs, mode);
        let (sp, dp) = (f32::from(src[c]) / 255.0, f32::from(dst[c]) / 255.0);
        let out_p = (1.0 - da) * sp + (1.0 - sa) * dp + sa * da * b;
        dst[c] = (out_p.clamp(0.0, out_a) * 255.0).round() as u8;
    }
    dst[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
}

#[test]
fn composite_pixmap_matches_reference_for_widths_0_to_37_and_scales() {
    let make_src = |w: u32, h: u32| -> Pixmap {
        let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..w {
                let px = match (y, x % 11) {
                    (0, _) => [0, 0, 0, 0],
                    (1, 0..=3) => [0, 0, 0, 0],
                    (_, 4) => [((x * 37) & 255) as u8, 200, 90, 255],
                    (_, 5) => [40, 20, 10, 1],
                    (_, 6) => [120, 80, 40, 0],
                    _ => [((x * 19 + y * 53) & 127) as u8, 60, 90, 128 + ((x * 7) & 127) as u8],
                };
                let idx = ((y * w + x) * 4) as usize;
                data[idx..idx + 4].copy_from_slice(&px);
            }
        }
        Pixmap::from_premul_vec(w, h, data).expect("non-empty src pixmap")
    };
    let modes = [BlendMode::Normal, BlendMode::Multiply, BlendMode::Screen, BlendMode::Difference];
    let scales = [0u16, 1, 128, 255];
    for overlap in 0u32..=37 {
        let src_w = overlap.max(1);
        let dst_w = src_w + 4;
        let src = make_src(src_w, 3);
        let base_data: Vec<u8> = (0..(dst_w as usize) * 3 * 4).map(|i| ((i * 29 + 11) & 255) as u8).collect();
        let base = Pixmap::from_premul_vec(dst_w, 3, base_data).expect("non-empty dst pixmap");
        let offsets: &[(i32, i32)] = if overlap == 0 {
            &[(dst_w as i32, 0), (-1, 0)]
        } else {
            &[(0, 0), (2, 0), (-1, -1), (3, 1)]
        };
        for &mode in &modes {
            for &scale in &scales {
                let opacity = f32::from(scale) / 255.0;
                for &(ox, oy) in offsets {
                    let (mut got, mut want) = (base.clone(), base.clone());
                    got.composite_pixmap(&src, ox, oy, opacity, mode);
                    ref_composite_pixmap(&mut want, &src, ox, oy, opacity, mode);
                    assert_eq!(got, want, "overlap={overlap} mode={mode:?} scale={scale} off=({ox},{oy})");
                }
            }
        }
    }
}

#[test]
fn blend_mode_pixel_matches_reference_all_modes_and_alphas() {
    let alphas = [0u8, 1, 37, 128, 254, 255];
    let chans = [0u8, 1, 17, 63, 127, 128, 191, 254, 255];
    for mode in ALL_MODES {
        for sa in alphas {
            for da in alphas {
                for sc in chans {
                    for dc in chans {
                        let src = [sc, 255 - sc, sc.min(sa), sa];
                        let mut got = [dc, 255 - dc, dc.min(da), da];
                        let mut want = got;
                        blend_mode_pixel(&mut got, src, mode);
                        ref_blend_mode_pixel(&mut want, src, mode);
                        assert_eq!(got, want, "mode={mode:?} sa={sa} da={da} sc={sc} dc={dc}");
                    }
                }
            }
        }
        // Exhaustive diagonal sweep of opaque-over-opaque fast path across all 256 byte values.
        for v in 0u8..=255 {
            let src = [v, v.wrapping_mul(3), 255 - v, 255];
            let mut got = [255 - v, v.wrapping_mul(5), v, 255];
            let mut want = got;
            blend_mode_pixel(&mut got, src, mode);
            ref_blend_mode_pixel(&mut want, src, mode);
            assert_eq!(got, want, "opaque mode={mode:?} v={v}");
        }
    }
}

#[cfg(feature = "svg")]
fn ref_build_lut(stops: &[GradientStop], opacity: f32) -> ([[u8; 4]; 1024], [u8; 4]) {
    let opacity_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let resolve = |s: &GradientStop| -> [u8; 4] {
        let mut c = s.color;
        if opacity_u8 < 255 {
            c[3] = mul255(c[3], u16::from(opacity_u8));
        }
        c
    };
    let last_c = resolve(&stops[stops.len() - 1]);
    let mut table = [[0u8; 4]; 1024];
    for (i, slot) in table.iter_mut().enumerate() {
        let t = i as f32 / 1023.0;
        let c = if t <= stops[0].offset || stops.len() == 1 {
            resolve(&stops[0])
        } else {
            let mut seg = 0usize;
            while seg + 1 < stops.len() && t > stops[seg + 1].offset {
                seg += 1;
            }
            if seg + 1 >= stops.len() {
                last_c
            } else {
                let (c0, c1) = (resolve(&stops[seg]), resolve(&stops[seg + 1]));
                let span = stops[seg + 1].offset - stops[seg].offset;
                if span <= 1e-6 {
                    c1
                } else {
                    let f = ((t - stops[seg].offset) / span).clamp(0.0, 1.0);
                    let lerp = |a: u8, b: u8| {
                        (f32::from(a) + (f32::from(b) - f32::from(a)) * f)
                            .round()
                            .clamp(0.0, 255.0) as u8
                    };
                    [lerp(c0[0], c1[0]), lerp(c0[1], c1[1]), lerp(c0[2], c1[2]), lerp(c0[3], c1[3])]
                }
            }
        };
        *slot = premul_rgba(c[0], c[1], c[2], c[3]);
    }
    (table, premul_rgba(last_c[0], last_c[1], last_c[2], last_c[3]))
}

/// Independent verbatim copy of the original two-division quadratic radial evaluator (`(-b ± sq) / a`).
#[cfg(feature = "svg")]
fn ref_sample_radial_orig(
    g: &RadialGradient,
    lut: &[[u8; 4]; 1024],
    fallback_last: [u8; 4],
    px: u32,
    py: u32,
) -> [u8; 4] {
    let (cx, cy, r) = (g.cx.resolve(24.0, 12.0), g.cy.resolve(24.0, 12.0), g.r.resolve(24.0, 12.0));
    let fx = g.fx.map_or(cx, |l| l.resolve(24.0, 12.0));
    let fy = g.fy.map_or(cy, |l| l.resolve(24.0, 12.0));
    let fr_raw = g.fr.resolve(24.0, 12.0);
    let Some(inv_tf) = invert_tf(g.transform) else {
        return fallback_last;
    };
    if !(cx.is_finite() && cy.is_finite() && fx.is_finite() && fy.is_finite() && r.is_finite() && fr_raw.is_finite())
        || r <= 0.0
    {
        return fallback_last;
    }
    let (cx64, cy64, r64) = (f64::from(cx), f64::from(cy), f64::from(r));
    let (mut fx64, mut fy64) = (f64::from(fx), f64::from(fy));
    let fr64 = f64::from(fr_raw.max(0.0));
    if fr64 <= 0.0 {
        let (fdx, fdy) = (fx64 - cx64, fy64 - cy64);
        let dist = fdx.hypot(fdy);
        if dist > r64 {
            let scale = (r64 * 0.999_99) / dist;
            fx64 = cx64 + fdx * scale;
            fy64 = cy64 + fdy * scale;
        }
    }
    let (dx, dy, dr) = (cx64 - fx64, cy64 - fy64, r64 - fr64);
    let a = dx * dx + dy * dy - dr * dr;
    if !a.is_finite() {
        return fallback_last;
    }
    let (gx, gy) = map_pt(inv_tf, px as f32 + 0.5, py as f32 + 0.5);
    let (px0, py0) = (f64::from(gx) - fx64, f64::from(gy) - fy64);
    let b = -(px0 * dx + py0 * dy + fr64 * dr);
    let c = px0 * px0 + py0 * py0 - fr64 * fr64;
    let t64 = if a.abs() < 1e-12 {
        if b.abs() < 1e-12 {
            return fallback_last;
        }
        -c / (2.0 * b)
    } else {
        let disc = b * b - a * c;
        if disc < 0.0 {
            return [0, 0, 0, 0];
        }
        let sq = disc.sqrt();
        let t1 = (-b - sq) / a;
        let t2 = (-b + sq) / a;
        let r1 = fr64 + t1 * dr;
        let r2 = fr64 + t2 * dr;
        match (r1 >= 0.0, r2 >= 0.0) {
            (true, true) => t1.max(t2),
            (true, false) => t1,
            (false, true) => t2,
            (false, false) => return [0, 0, 0, 0],
        }
    };
    let t = t64 as f32;
    if !t.is_finite() {
        return [0, 0, 0, 0];
    }
    let u = match g.spread {
        SpreadMethod::Pad => t.clamp(0.0, 1.0),
        SpreadMethod::Repeat => t.rem_euclid(1.0),
        SpreadMethod::Reflect => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
    };
    lut[((u * 1023.0).round() as usize).min(1023)]
}

#[cfg(feature = "svg")]
#[test]
fn radial_fast_paths_match_quadratic_reference_and_regression_cases() {
    let st = |offset, color: [u8; 4]| GradientStop {
        offset,
        color,
        is_current_color: false,
        stop_opacity: 1.0,
    };
    let opaque: Arc<[GradientStop]> = Arc::from([st(0.0, [20, 40, 220, 255]), st(1.0, [240, 80, 10, 255])]);
    let translucent: Arc<[GradientStop]> = Arc::from([st(0.0, [20, 40, 220, 140]), st(1.0, [240, 80, 10, 255])]);
    let mk_rad = |stops: &Arc<[GradientStop]>, cx, cy, r, fx: Option<f32>, fy: Option<f32>, fr, tf, spread| {
        RadialGradient {
            cx: Length::Number(cx),
            cy: Length::Number(cy),
            r: Length::Number(r),
            fx: fx.map(Length::Number),
            fy: fy.map(Length::Number),
            fr: Length::Number(fr),
            units: Units::UserSpaceOnUse,
            transform: tf,
            spread,
            stops: Arc::clone(stops),
        }
    };
    let (id, sk) = (Transform::IDENTITY, Transform::new(0.8, 0.35, -0.45, 1.15, -3.25, 2.75));
    let bbox = [0.0, 0.0, 24.0, 24.0];
    let mask = [0u8, 255, 1, 127, 255, 128, 254, 255, 0, 63, 255, 255];
    let seed = [50u8, 100, 150, 200, 0, 0, 0, 0, 180, 20, 90, 255, 12, 34, 56, 78];
    let mut slot: Option<Box<GradientLut>> = None;

    for spread in [SpreadMethod::Pad, SpreadMethod::Repeat, SpreadMethod::Reflect] {
        for tf in [id, sk] {
            for (stops, opacity) in [(&opaque, 1.0f32), (&opaque, 0.5), (&translucent, 1.0)] {
                let (ref_lut, ref_last) = ref_build_lut(stops, opacity);
                let cases = [
                    mk_rad(stops, 8.5, 6.5, 10.0, None, None, 0.0, tf, spread),
                    mk_rad(stops, 8.5, 6.5, 10.0, Some(8.5), Some(6.5), 0.0, tf, spread),
                    mk_rad(stops, 8.0, 6.0, 10.0, Some(5.0), Some(4.0), 1.5, tf, spread),
                    mk_rad(stops, 8.0, 6.0, 10.0, Some(22.0), Some(6.0), 2.0, tf, spread),
                    mk_rad(stops, 8.0, 6.0, 10.0, Some(8.0), Some(4.0), 8.0, tf, spread),
                    mk_rad(stops, 8.0, 6.0, 0.0, None, None, 0.0, tf, spread),
                    mk_rad(stops, 0.0, 0.0, -2.0, None, None, 0.0, tf, spread),
                    mk_rad(stops, 0.0, 0.0, 1e-7, None, None, 0.0, tf, spread),
                ];
                for (ci, rg) in cases.iter().enumerate() {
                    let def = GradientDef::Radial(rg.clone());
                    let s = GradientSampler::new(&def, bbox, id, opacity, [0; 4], [24.0, 24.0], &mut slot)
                        .expect("valid radial sampler");
                    for y in [0u32, 6, 15] {
                        let mut got: Vec<u8> = seed.iter().copied().cycle().take(mask.len() * 4).collect();
                        let mut want = got.clone();
                        s.composite_row(y, 2, &mask, &mut got);
                        for (i, &cov) in mask.iter().enumerate() {
                            let ref_col = ref_sample_radial_orig(rg, &ref_lut, ref_last, 2 + i as u32, y);
                            assert_eq!(s.sample(2 + i as u32, y), ref_col, "sample spread={spread:?} ci={ci} op={opacity} y={y} i={i}");
                            if cov != 0 {
                                src_over_pixel(&mut want[i * 4..i * 4 + 4], scale_premul(ref_col, cov));
                            }
                        }
                        assert_eq!(got, want, "row spread={spread:?} ci={ci} op={opacity} y={y}");
                    }
                }
            }
        }
    }

    // Regression #1: exact cone apex (a = 99, b = 297, c = 891 -> t = -3.0, radius = 0.0) must be
    // accepted rather than rejected as -4.44e-16 from reciprocal multiplication `(-b ± sq) * inv_a`.
    let (opaque_lut, opaque_last) = ref_build_lut(&opaque, 1.0);
    let apex = mk_rad(&opaque, 40.5, 0.5, 4.0, Some(30.5), Some(0.5), 3.0, id, SpreadMethod::Pad);
    let apex_def = GradientDef::Radial(apex.clone());
    let sapex = GradientSampler::new(&apex_def, bbox, id, 1.0, [0; 4], [64.0, 64.0], &mut slot).unwrap();
    let apex_want = ref_sample_radial_orig(&apex, &opaque_lut, opaque_last, 0, 0);
    assert_eq!(apex_want, [20, 40, 220, 255]);
    assert_eq!(sapex.sample(0, 0), apex_want);
    let mut dst_apex = [99u8, 88, 77, 255];
    sapex.composite_row(0, 0, &[255], &mut dst_apex);
    assert_eq!(dst_apex, apex_want);

    // Regression #2: centered radial LUT boundary (index 804 vs 803 across all spread modes).
    // Hard stop at 0.7854 splits bucket 803 (803/1023 = 0.78495) from bucket 804 (804/1023 = 0.78592).
    const HARD_STOP: f32 = 7854.0_f32 / 10000.0;
    let hard: Arc<[GradientStop]> = Arc::from([
        st(0.0, [10, 20, 30, 255]),
        st(HARD_STOP, [10, 20, 30, 255]),
        st(HARD_STOP, [240, 200, 10, 255]),
        st(1.0, [240, 200, 10, 255]),
    ]);
    let (hard_lut, hard_last) = ref_build_lut(&hard, 1.0);
    assert_eq!(hard_lut[803], [10, 20, 30, 255]);
    assert_eq!(hard_lut[804], [240, 200, 10, 255]);
    for spread in [SpreadMethod::Pad, SpreadMethod::Repeat, SpreadMethod::Reflect] {
        let edge = mk_rad(&hard, -0.1397849, 0.5, 11.0, None, None, 0.0, id, spread);
        let edge_def = GradientDef::Radial(edge.clone());
        let sedge = GradientSampler::new(&edge_def, bbox, id, 1.0, [0; 4], [24.0, 24.0], &mut slot).unwrap();
        let edge_want = ref_sample_radial_orig(&edge, &hard_lut, hard_last, 8, 0);
        assert_eq!(edge_want, [240, 200, 10, 255], "ref spread={spread:?}");
        assert_eq!(sedge.sample(8, 0), edge_want, "sample spread={spread:?}");
        let mut dst_edge = [0u8, 0, 0, 255];
        sedge.composite_row(0, 8, &[255], &mut dst_edge);
        assert_eq!(dst_edge, edge_want, "row spread={spread:?}");
    }

    // Two-circle cone with opaque stops must leave destination pixels intact outside the cone.
    let cone = mk_rad(&opaque, 8.0, 6.0, 10.0, Some(30.0), Some(6.0), 2.0, id, SpreadMethod::Pad);
    let cone_def = GradientDef::Radial(cone);
    let scone = GradientSampler::new(&cone_def, bbox, id, 1.0, [0; 4], [64.0, 64.0], &mut slot).unwrap();
    assert_eq!(scone.sample(50, 6), [0, 0, 0, 0]);
    assert_eq!(scone.sample(30, 50), [0, 0, 0, 0]);
    let mut dst_cone = [11u8, 22, 33, 255, 44, 55, 66, 128];
    scone.composite_row(6, 50, &[255, 255], &mut dst_cone);
    assert_eq!(dst_cone, [11, 22, 33, 255, 44, 55, 66, 128]);
}
