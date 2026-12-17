//! `KIND_IMAGE` texel decoding, wrapping, and nearest/bilinear sampling matching `shader.wgsl`.

#[cfg(any(test, feature = "test-hooks"))]
use super::{clamp01, mix4, scale4, sd_rounded};
#[cfg(any(test, feature = "test-hooks"))]
use rune_paint::Instance;
use rune_paint::shader_consts;

/// Source gamut tag decoded from `KIND_IMAGE` `params.z` (`0` = sRGB, `1` = Display P3, `2` = BT.2020).
#[inline]
pub(super) fn image_gamut_from_flags(flags: u32) -> u8 {
    if (flags & shader_consts::IMAGE_FLAG_BT2020) != 0 {
        2
    } else if (flags & shader_consts::IMAGE_FLAG_DISPLAY_P3) != 0 {
        1
    } else {
        0
    }
}

/// One `Rgba8UnormSrgb` texel premultiplied in sRGB encoding (`shader.wgsl` `g.flags.x > 0.5`).
/// Straight alpha unless `premultiplied`; `gamut` `1`/`2` convert linear Display P3/BT.2020 to sRGB.
#[cfg(any(test, feature = "test-hooks"))]
fn image_texel(
    page: &super::super::Image<'_>,
    t: [i32; 2],
    premultiplied: bool,
    gamut: u8,
) -> [f32; 4] {
    if t[0] < 0 || t[1] < 0 || t[0] as u32 >= page.width {
        return [0.0; 4];
    }
    let Some(at) = (t[1] as usize)
        .checked_mul(page.width as usize)
        .and_then(|row| row.checked_add(t[0] as usize))
        .and_then(|px| px.checked_mul(4))
    else {
        return [0.0; 4];
    };
    let Some(c) = page.data.get(at..at + 4) else {
        return [0.0; 4];
    };
    decode_texel_bytes(
        [c[0], c[1], c[2], c[3]],
        premultiplied,
        gamut,
        srgb_tables(),
    )
}

/// Decodes one `Rgba8UnormSrgb` texel using pre-fetched sRGB tables. Straight-alpha sRGB uses
/// exact `byte / 255.0` (matching `shader.wgsl`'s `images_plain` view); premultiplied and
/// wide-gamut (`gamut == 1` Display P3, `gamut == 2` BT.2020) keep hardware decode + `srgb_encode`.
#[inline]
pub(super) fn decode_texel_bytes(
    c: [u8; 4],
    premultiplied: bool,
    gamut: u8,
    tables: &([f32; 256], [f32; 256]),
) -> [f32; 4] {
    let a = c[3] as f32 / 255.0;
    if a <= 0.0 {
        return [0.0; 4];
    }
    let (decoded, round_trip) = tables;
    if gamut != 0 {
        let lin = if premultiplied && c[3] != 255 {
            [
                decoded[c[0] as usize] / a,
                decoded[c[1] as usize] / a,
                decoded[c[2] as usize] / a,
            ]
        } else {
            [
                decoded[c[0] as usize],
                decoded[c[1] as usize],
                decoded[c[2] as usize],
            ]
        };
        let [r, g, b] = if gamut == 2 {
            rune_core::color::linear_bt2020_to_srgb(lin)
        } else {
            rune_core::color::linear_p3_to_srgb(lin)
        };
        let enc = |v: f32| rune_core::color::srgb_encode(v.clamp(0.0, 1.0)) * a;
        return [enc(r), enc(g), enc(b), a];
    }
    if !premultiplied {
        return [
            (c[0] as f32 / 255.0) * a,
            (c[1] as f32 / 255.0) * a,
            (c[2] as f32 / 255.0) * a,
            a,
        ];
    }
    if c[3] == 255 {
        return [
            round_trip[c[0] as usize],
            round_trip[c[1] as usize],
            round_trip[c[2] as usize],
            1.0,
        ];
    }
    let e = |v: u8| rune_core::color::srgb_encode((decoded[v as usize] / a).clamp(0.0, 1.0)) * a;
    [e(c[0]), e(c[1]), e(c[2]), a]
}

/// Each byte's sRGB decode (what an `Rgba8UnormSrgb` texel reads as) and its encode back.
pub(super) fn srgb_tables() -> &'static ([f32; 256], [f32; 256]) {
    static TABLES: std::sync::OnceLock<([f32; 256], [f32; 256])> = std::sync::OnceLock::new();
    TABLES.get_or_init(|| {
        let decoded: [f32; 256] =
            std::array::from_fn(|v| rune_core::color::srgb_decode(v as f32 / 255.0));
        (decoded, decoded.map(rune_core::color::srgb_encode))
    })
}

/// Wraps integer texel index `k` into `[0, n)` (`n >= 1`), mirroring `shader.wgsl` `wrap_texel`.
pub(super) fn wrap_texel(k: i32, n: i32, mode: u32) -> i32 {
    if mode == shader_consts::IMAGE_WRAP_REPEAT {
        let mut m = k % n;
        if m < 0 {
            m += n;
        }
        return m;
    }
    if mode == shader_consts::IMAGE_WRAP_MIRROR {
        let p = 2 * n;
        let mut m = k % p;
        if m < 0 {
            m += p;
        }
        if m >= n {
            return p - 1 - m;
        }
        return m;
    }
    k.clamp(0, n - 1)
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
fn sample_bilinear(
    page: &super::super::Image<'_>,
    tx: [i32; 2],
    ty: [i32; 2],
    f: [f32; 2],
    pm: bool,
    gamut: u8,
) -> [f32; 4] {
    let top = mix4(
        image_texel(page, [tx[0], ty[0]], pm, gamut),
        image_texel(page, [tx[1], ty[0]], pm, gamut),
        f[0],
    );
    let bottom = mix4(
        image_texel(page, [tx[0], ty[1]], pm, gamut),
        image_texel(page, [tx[1], ty[1]], pm, gamut),
        f[0],
    );
    mix4(top, bottom, f[1])
}

/// `KIND_IMAGE` at `p`: bilinear/nearest, optional alpha tint, clamped or wrapped against `i.border`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn image(
    i: &Instance,
    page: &super::super::Image<'_>,
    p: [f32; 2],
) -> [f32; 4] {
    if !(i.rect[2] > 0.0 && i.rect[3] > 0.0 && i.uv[2] > 0.0 && i.uv[3] > 0.0)
        || !i.rect[2].is_finite()
        || !i.rect[3].is_finite()
        || !i.uv[0].is_finite()
        || !i.uv[1].is_finite()
        || !i.uv[2].is_finite()
        || !i.uv[3].is_finite()
    {
        return [0.0; 4];
    }
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let d = sd_rounded(
        [p[0] - i.rect[0] - half[0], p[1] - i.rect[1] - half[1]],
        half,
        i.radii,
    );
    let lo = [i.uv[0] as i32, i.uv[1] as i32];
    // Sub-texel crops (0 < uv < 1) span <1 texel and sample `lo` without bleeding neighbouring slots.
    let hi = [
        lo[0].saturating_add((i.uv[2] as i32).saturating_sub(1).max(0)),
        lo[1].saturating_add((i.uv[3] as i32).saturating_sub(1).max(0)),
    ];
    let flags = if i.params[2].is_finite() {
        (i.params[2].max(0.0) + 0.5) as u32
    } else {
        0
    };
    let pm = (flags & shader_consts::IMAGE_FLAG_PREMULTIPLIED) != 0;
    let tinted = (flags & shader_consts::IMAGE_FLAG_TINT) != 0;
    let invert = (flags & shader_consts::IMAGE_FLAG_INVERT) != 0;
    let pixel_centred = p[0].is_finite()
        && p[1].is_finite()
        && (p[0] - 0.5) == (p[0] - 0.5).floor()
        && (p[1] - 0.5) == (p[1] - 0.5).floor();
    let nearest = (flags & shader_consts::IMAGE_FLAG_NEAREST) != 0
        || (pixel_centred && rune_paint::is_unit_aligned_image(i));
    let gamut = image_gamut_from_flags(flags);
    let wrap = if i.params[3].is_finite() {
        (i.params[3].max(0.0) + 0.5) as u32
    } else {
        0
    };
    let c = if wrap <= 1 {
        let uv_pos = [
            (p[0] - i.rect[0]) * i.uv[2] / i.rect[2],
            (p[1] - i.rect[1]) * i.uv[3] / i.rect[3],
        ];
        if !uv_pos[0].is_finite() || !uv_pos[1].is_finite() {
            return [0.0; 4];
        }
        if nearest {
            let t = [
                lo[0]
                    .saturating_add(uv_pos[0].floor() as i32)
                    .clamp(lo[0], hi[0]),
                lo[1]
                    .saturating_add(uv_pos[1].floor() as i32)
                    .clamp(lo[1], hi[1]),
            ];
            image_texel(page, t, pm, gamut)
        } else {
            let local = [uv_pos[0] - 0.5, uv_pos[1] - 0.5];
            let base = [local[0].floor(), local[1].floor()];
            let f = [local[0] - base[0], local[1] - base[1]];
            let bx = lo[0].saturating_add(base[0] as i32);
            let by = lo[1].saturating_add(base[1] as i32);
            let tx = [
                bx.clamp(lo[0], hi[0]),
                bx.saturating_add(1).clamp(lo[0], hi[0]),
            ];
            let ty = [
                by.clamp(lo[1], hi[1]),
                by.saturating_add(1).clamp(lo[1], hi[1]),
            ];
            sample_bilinear(page, tx, ty, f, pm, gamut)
        }
    } else if i.border[2] > 0.0 && i.border[3] > 0.0 && i.border.iter().all(|v| v.is_finite()) {
        let dim = [hi[0] - lo[0] + 1, hi[1] - lo[1] + 1];
        let mut uv_pos = [
            (p[0] - i.border[0]) * i.uv[2] / i.border[2],
            (p[1] - i.border[1]) * i.uv[3] / i.border[3],
        ];
        if !uv_pos[0].is_finite() || !uv_pos[1].is_finite() {
            return [0.0; 4];
        }
        if wrap == shader_consts::IMAGE_WRAP_EXTEND {
            uv_pos[0] = uv_pos[0].clamp(-1.0, dim[0] as f32 + 1.0);
            uv_pos[1] = uv_pos[1].clamp(-1.0, dim[1] as f32 + 1.0);
        } else {
            let scale = if wrap == shader_consts::IMAGE_WRAP_MIRROR {
                2.0
            } else {
                1.0
            };
            let period = [dim[0] as f32 * scale, dim[1] as f32 * scale];
            if uv_pos[0].abs() > 1_048_576.0 {
                uv_pos[0] -= period[0] * (uv_pos[0] / period[0]).floor();
            }
            if uv_pos[1].abs() > 1_048_576.0 {
                uv_pos[1] -= period[1] * (uv_pos[1] / period[1]).floor();
            }
        }
        if nearest {
            let bx = uv_pos[0].floor() as i32;
            let by = uv_pos[1].floor() as i32;
            let t = [
                lo[0] + wrap_texel(bx, dim[0], wrap),
                lo[1] + wrap_texel(by, dim[1], wrap),
            ];
            image_texel(page, t, pm, gamut)
        } else {
            let local = [uv_pos[0] - 0.5, uv_pos[1] - 0.5];
            let base = [local[0].floor(), local[1].floor()];
            let f = [local[0] - base[0], local[1] - base[1]];
            let bx = base[0] as i32;
            let by = base[1] as i32;
            let tx = [
                lo[0] + wrap_texel(bx, dim[0], wrap),
                lo[0] + wrap_texel(bx.saturating_add(1), dim[0], wrap),
            ];
            let ty = [
                lo[1] + wrap_texel(by, dim[1], wrap),
                lo[1] + wrap_texel(by.saturating_add(1), dim[1], wrap),
            ];
            sample_bilinear(page, tx, ty, f, pm, gamut)
        }
    } else {
        [0.0; 4]
    };
    let c = if invert && !tinted {
        [(c[3] - c[0]).max(0.0), (c[3] - c[1]).max(0.0), (c[3] - c[2]).max(0.0), c[3]]
    } else {
        c
    };
    let cov = clamp01(0.5 - d);
    if tinted {
        scale4(i.fill, c[3] * cov)
    } else {
        scale4(c, i.fill[3] * cov)
    }
}
