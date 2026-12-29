//! Scalar CPU colour reference oracles (NV12/P010 -> extended linear sRGB) and synthetic NV12 bar frames.

use super::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Transfer, hdr};

/// Non-constant-luminance `(Kr, Kb)` weights for `matrix`.
#[doc(hidden)]
pub const fn matrix_kr_kb(matrix: Matrix) -> (f32, f32) {
    match matrix {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
    }
}

/// Converts linear-light RGB from `gamut` to extended-range linear sRGB (D65).
#[doc(hidden)]
pub fn gamut_to_linear_srgb(lin: [f32; 3], gamut: ColorGamut) -> [f32; 3] {
    match gamut {
        ColorGamut::DisplayP3 => rune_core::color::linear_p3_to_srgb(lin),
        ColorGamut::Bt2020 => rune_core::color::linear_bt2020_to_srgb(lin),
        _ => lin,
    }
}

fn ycbcr_to_linear_srgb(y: f32, u: f32, v: f32, color: ColorInfo) -> [f32; 3] {
    let (kr, kb) = matrix_kr_kb(color.matrix);
    let r = y + 2.0 * (1.0 - kr) * v;
    let b = y + 2.0 * (1.0 - kb) * u;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    let lin = hdr::decode_rgb_linear([r, g, b], color.transfer, color.gamut);
    gamut_to_linear_srgb(lin, color.gamut)
}

/// Independent scalar colour oracle: encoded 8-bit NV12 YCbCr -> extended-range linear sRGB.
pub fn nv12_reference(y: u8, cb: u8, cr: u8, format: Format, color: ColorInfo) -> [f32; 3] {
    let (y, u, v) = if matches!(format, Format::Nv12Video | Format::AyuvVideo) {
        (
            (y as f32 - 16.0) / 219.0,
            (cb as f32 - 128.0) / 224.0,
            (cr as f32 - 128.0) / 224.0,
        )
    } else {
        (
            y as f32 / 255.0,
            (cb as f32 - 128.0) / 255.0,
            (cr as f32 - 128.0) / 255.0,
        )
    };
    ycbcr_to_linear_srgb(y, u, v, color)
}

/// Independent scalar colour oracle: encoded 10-bit left-aligned P010 YCbCr (`code10 << 6`,
/// matching CoreVideo `'x420'`/`'xf20'` and `R16Unorm`/`Rg16Unorm`) -> extended-range linear sRGB.
///
/// Video-range (`Format::P010Video`) uses 10-bit nominal offsets `64..=940` (`4096..=60160`,
/// span `876 << 6 = 56064`) for luma and `512 ± 448` (`32768`, span `896 << 6 = 57344`) for
/// chroma. Full-range (`Format::P010Full`) scales against `1023 << 6 = 65472` (not `65535`).
pub fn p010_reference(y: u16, cb: u16, cr: u16, format: Format, color: ColorInfo) -> [f32; 3] {
    let (y, u, v) = if format == Format::P010Video {
        (
            (y as f32 - 4096.0) / 56_064.0,
            (cb as f32 - 32_768.0) / 57_344.0,
            (cr as f32 - 32_768.0) / 57_344.0,
        )
    } else {
        (
            y as f32 / 65_472.0,
            (cb as f32 - 32_768.0) / 65_472.0,
            (cr as f32 - 32_768.0) / 65_472.0,
        )
    };
    ycbcr_to_linear_srgb(y, u, v, color)
}

pub fn linear(x: f32, transfer: Transfer) -> f32 {
    match transfer {
        Transfer::Srgb => rune_core::color::srgb_decode(x),
        Transfer::Bt709 => {
            if x < 0.081 {
                x / 4.5
            } else {
                ((x + 0.099) / 1.099).powf(1.0 / 0.45)
            }
        }
        Transfer::Linear => x,
        Transfer::Pq => hdr::pq_to_linear_edr(x),
        Transfer::Hlg => hdr::hlg_to_linear_edr_scalar(x),
    }
}

/// Synthetic bars, gradient and one-pixel text-like strokes. No decoded content is copied by import.
pub fn synthetic(width: u32, height: u32, phase: u64) -> ByteFrame {
    let (w, h) = (
        (width.clamp(2, 16384) & !1) as usize,
        (height.clamp(2, 16384) & !1) as usize,
    );
    let bars = [
        [235, 128, 128],
        [210, 16, 146],
        [170, 166, 16],
        [145, 54, 34],
        [106, 202, 222],
        [81, 90, 240],
        [41, 240, 110],
        [16, 128, 128],
    ];
    let mut y = vec![0; w * h];
    let mut uv = vec![128; w * h / 2];
    for row in 0..h {
        for x in 0..w {
            y[row * w + x] = if row < h / 3 {
                bars[x * 8 / w][0]
            } else if row < 2 * h / 3 {
                (16 + x * 219 / w) as u8
            } else if (x as u64).wrapping_add(phase).is_multiple_of(8) || row.is_multiple_of(9) {
                235
            } else {
                16
            };
        }
    }
    for row in 0..h / 6 {
        for x in 0..w / 2 {
            let bar = bars[x * 16 / w];
            let i = row * w + x * 2;
            uv[i] = bar[1];
            uv[i + 1] = bar[2];
        }
    }
    ByteFrame {
        width: w as u32,
        height: h as u32,
        format: Format::Nv12Video,
        color: ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Bt709,
            gamut: ColorGamut::Srgb,
        },
        planes: [y, uv],
    }
}
