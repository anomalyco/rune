//! Color conversion and geometry for a frame's external texture descriptor.

use super::*;

const IDENTITY_YUV: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

const IDENTITY_GAMUT: [f32; 9] = [
    1.0, 0.0, 0.0,
    0.0, 1.0, 0.0,
    0.0, 0.0, 1.0,
];

const IDENTITY_AFFINE: [f32; 6] = [
    1.0, 0.0,
    0.0, 1.0,
    0.0, 0.0,
];

const LINEAR_TF: rune_gpu::ExternalTextureTransferFunction = rune_gpu::ExternalTextureTransferFunction {
    a: 1.0,
    b: 1.0,
    g: 1.0,
    k: 1.0,
};

const SRGB_TF: rune_gpu::ExternalTextureTransferFunction = rune_gpu::ExternalTextureTransferFunction {
    a: 1.055,
    b: 0.003_130_8,
    g: 2.4,
    k: 12.92,
};

// CoreMedia709's 502/256 gamma, matching AVFoundation/QuickTime SDR video display.
const BT709_TF: rune_gpu::ExternalTextureTransferFunction = rune_gpu::ExternalTextureTransferFunction {
    a: 1.0,
    b: 0.0,
    g: 1.9609375,
    k: 1.0,
};

pub(super) fn validate_transfer_for_color_space(
    transfer: Transfer,
    target: ExternalTextureColorSpace,
) -> Result<(), String> {
    if target == ExternalTextureColorSpace::SourceEncoded {
        return Ok(());
    }
    match transfer {
        Transfer::Srgb | Transfer::Bt709 | Transfer::Linear => Ok(()),
        Transfer::Pq | Transfer::Hlg => Err(format!(
            "Transfer::{transfer:?} cannot be represented by rune_gpu::ExternalTextureTransferFunction \
             for {target:?}; use ExternalTextureColorSpace::SourceEncoded to decode HDR in WGSL \
             or import raw planes via ImportedSurface"
        )),
    }
}

fn source_transfer_function(
    transfer: Transfer,
    target: ExternalTextureColorSpace,
) -> Result<rune_gpu::ExternalTextureTransferFunction, String> {
    validate_transfer_for_color_space(transfer, target)?;
    if target == ExternalTextureColorSpace::SourceEncoded {
        return Ok(LINEAR_TF);
    }
    Ok(match transfer {
        Transfer::Srgb => SRGB_TF,
        Transfer::Bt709 => BT709_TF,
        Transfer::Linear => LINEAR_TF,
        Transfer::Pq | Transfer::Hlg => unreachable!("rejected above"),
    })
}

const fn destination_transfer_function(
    target: ExternalTextureColorSpace,
) -> rune_gpu::ExternalTextureTransferFunction {
    match target {
        ExternalTextureColorSpace::LinearSrgb
        | ExternalTextureColorSpace::LinearDisplayP3
        | ExternalTextureColorSpace::SourceEncoded => LINEAR_TF,
        ExternalTextureColorSpace::Srgb | ExternalTextureColorSpace::DisplayP3 => SRGB_TF,
    }
}

fn external_format_for(format: Format) -> Result<rune_gpu::ExternalTextureFormat, String> {
    match format {
        Format::Bgra | Format::Rgbx | Format::Bgrx | Format::Rgba16Float => {
            Ok(rune_gpu::ExternalTextureFormat::Rgba)
        }
        Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => {
            Ok(rune_gpu::ExternalTextureFormat::Nv12)
        }
        Format::AyuvVideo | Format::AyuvFull | Format::Y410Video | Format::Y410Full => Err(format!(
            "Format::{format:?} cannot be represented by rune_gpu::ExternalTextureFormat; \
             import the packed 4:4:4 plane via ImportedSurface"
        )),
    }
}

fn matrix_kr_kb_f64(matrix: Matrix) -> (f64, f64) {
    match matrix {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
    }
}

/// Column-major 4×4 matrix converting normalized `[Y, Cb, Cr, 1]` plane texels to non-linear source
/// RGB, matching `video.wgsl`, [`nv12_reference`], and [`p010_reference`].
fn yuv_conversion_matrix(format: Format, matrix: Matrix) -> [f32; 16] {
    let (y_off, y_scale, c_off, c_scale) = match format {
        Format::Bgra
        | Format::Rgbx
        | Format::Bgrx
        | Format::Rgba16Float
        | Format::AyuvVideo
        | Format::AyuvFull
        | Format::Y410Video
        | Format::Y410Full => return IDENTITY_YUV,
        Format::Nv12Video => (16.0 / 255.0, 255.0 / 219.0, 128.0 / 255.0, 255.0 / 224.0),
        Format::Nv12Full => (0.0, 1.0, 128.0 / 255.0, 1.0),
        Format::P010Video => {
            (4096.0 / 65_535.0, 65_535.0 / 56_064.0, 32_768.0 / 65_535.0, 65_535.0 / 57_344.0)
        }
        Format::P010Full => (0.0, 65_535.0 / 65_472.0, 32_768.0 / 65_535.0, 65_535.0 / 65_472.0),
    };
    let (kr, kb) = matrix_kr_kb_f64(matrix);
    let kg = 1.0 - kr - kb;
    let r_v = 2.0 * (1.0 - kr);
    let b_u = 2.0 * (1.0 - kb);
    let g_u = -2.0 * kb * (1.0 - kb) / kg;
    let g_v = -2.0 * kr * (1.0 - kr) / kg;
    let y_bias = -y_off * y_scale;
    [
        // Column 0 (Y)
        y_scale as f32,
        y_scale as f32,
        y_scale as f32,
        0.0,
        // Column 1 (Cb / U)
        0.0,
        (g_u * c_scale) as f32,
        (b_u * c_scale) as f32,
        0.0,
        // Column 2 (Cr / V)
        (r_v * c_scale) as f32,
        (g_v * c_scale) as f32,
        0.0,
        0.0,
        // Column 3 (bias)
        (y_bias - r_v * c_off * c_scale) as f32,
        (y_bias - (g_u + g_v) * c_off * c_scale) as f32,
        (y_bias - b_u * c_off * c_scale) as f32,
        1.0,
    ]
}

fn basis_mat3(f: fn([f32; 3]) -> [f32; 3]) -> [f32; 9] {
    let c0 = f([1.0, 0.0, 0.0]);
    let c1 = f([0.0, 1.0, 0.0]);
    let c2 = f([0.0, 0.0, 1.0]);
    [c0[0], c0[1], c0[2], c1[0], c1[1], c1[2], c2[0], c2[1], c2[2]]
}

fn mul_mat3(lhs: [f32; 9], rhs: [f32; 9]) -> [f32; 9] {
    let mut out = [0.0f32; 9];
    for col in 0..3 {
        for row in 0..3 {
            let mut sum = 0.0f64;
            for k in 0..3 {
                sum += f64::from(lhs[k * 3 + row]) * f64::from(rhs[col * 3 + k]);
            }
            out[col * 3 + row] = sum as f32;
        }
    }
    out
}

fn gamut_conversion_matrix(src: ColorGamut, dst: ExternalTextureColorSpace) -> [f32; 9] {
    match dst {
        ExternalTextureColorSpace::SourceEncoded => IDENTITY_GAMUT,
        ExternalTextureColorSpace::LinearSrgb | ExternalTextureColorSpace::Srgb => match src {
            ColorGamut::DisplayP3 => basis_mat3(rune_core::color::linear_p3_to_srgb),
            ColorGamut::Bt2020 => basis_mat3(rune_core::color::linear_bt2020_to_srgb),
            _ => IDENTITY_GAMUT,
        },
        ExternalTextureColorSpace::LinearDisplayP3 | ExternalTextureColorSpace::DisplayP3 => {
            match src {
                ColorGamut::DisplayP3 => IDENTITY_GAMUT,
                ColorGamut::Bt2020 => mul_mat3(
                    basis_mat3(rune_core::color::linear_srgb_to_p3),
                    basis_mat3(rune_core::color::linear_bt2020_to_srgb),
                ),
                _ => basis_mat3(rune_core::color::linear_srgb_to_p3),
            }
        }
    }
}

/// Builds `([width, height], sample_transform, load_transform)` for `orient` + upright horizontal
/// `mirrored` flip, matching `video.wgsl`'s centred quarter-turn / mirror math.
fn coordinate_transforms(
    size: [u32; 2],
    orient: Orient,
    mirrored: bool,
    apply_orient: bool,
) -> ([u32; 2], [f32; 6], [f32; 6]) {
    if !apply_orient {
        return (size, IDENTITY_AFFINE, IDENTITY_AFFINE);
    }
    let dims = orient.upright(size);
    let flip = if mirrored { -1i8 } else { 1i8 };
    // Mirror flips upright X about centre before applying `orient`: `buffer = M * diag(flip, 1) * upright`.
    let [a, b, c, d] = [flip * orient.0[0], orient.0[1], flip * orient.0[2], orient.0[3]];
    let sample_tx = if a + b < 0 { 1.0 } else { 0.0 };
    let sample_ty = if c + d < 0 { 1.0 } else { 0.0 };
    let load_tx = if a + b < 0 { size[0].saturating_sub(1) as f32 } else { 0.0 };
    let load_ty = if c + d < 0 { size[1].saturating_sub(1) as f32 } else { 0.0 };
    let (af, bf, cf, df) = (f32::from(a), f32::from(b), f32::from(c), f32::from(d));
    // Column-major 3×2: [col0.x, col0.y, col1.x, col1.y, col2.x, col2.y].
    (
        dims,
        [af, cf, bf, df, sample_tx, sample_ty],
        [af, cf, bf, df, load_tx, load_ty],
    )
}

/// Builds a `rune_gpu::ExternalTextureDescriptor` matching Rune's [`SurfaceRenderer`] color and
/// coordinate math for a frame with the given `size` (raw buffer dimensions before `orient`),
/// `format`, `color`, `orient`, `mirrored` flag, and `options`.
///
/// This is a pure CPU helper that requires no GPU device.
pub fn external_texture_descriptor<'a>(
    size: [u32; 2],
    format: Format,
    color: ColorInfo,
    orient: Orient,
    mirrored: bool,
    options: ExternalTextureOptions,
    label: rune_gpu::Label<'a>,
) -> Result<rune_gpu::ExternalTextureDescriptor<'a>, String> {
    if size[0] == 0 || size[1] == 0 {
        return Err("external texture dimensions must be non-zero".into());
    }
    if !orient.is_valid() {
        return Err("video orientation must be a quarter-turn rotation or flip".into());
    }
    if format.biplanar_bpc().is_some()
        && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2))
    {
        return Err("NV12/P010 external textures require even dimensions".into());
    }
    let src_transfer_function = source_transfer_function(color.transfer, options.color_space)?;
    let dst_transfer_function = destination_transfer_function(options.color_space);
    let ([width, height], sample_transform, load_transform) =
        coordinate_transforms(size, orient, mirrored, options.apply_orient);
    Ok(rune_gpu::ExternalTextureDescriptor {
        label,
        width,
        height,
        format: external_format_for(format)?,
        yuv_conversion_matrix: yuv_conversion_matrix(format, color.matrix),
        gamut_conversion_matrix: gamut_conversion_matrix(color.gamut, options.color_space),
        src_transfer_function,
        dst_transfer_function,
        sample_transform,
        load_transform,
    })
}
