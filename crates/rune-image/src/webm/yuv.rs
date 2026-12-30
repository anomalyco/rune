//! Safe, pure-Rust planar YUV(A) to straight-alpha RGBA8 conversion for decoded VP9 frames.
//!
//! Supports 8-, 10-, and 12-bit planar 4:2:0, 4:2:2, 4:4:0, and 4:4:4 (`I420`/`YV12`, `I422`,
//! `I440`, `I444`), studio and full range, BT.601 / BT.709 / SMPTE 240M / BT.2020 / sRGB (GBR
//! identity), and an optional full-range alpha luma plane from a paired WebM `BlockAdditional` VP9
//! stream.
#![forbid(unsafe_code)]

use super::{WebmError, checked_rgba_bytes_with};
use crate::ImageLimits;

/// YCbCr-to-RGB matrix used when converting a decoded VP9 frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorMatrix {
    Bt601,
    Bt709,
    Smpte240,
    Bt2020,
    /// VP9 `VPX_CS_SRGB` / CICP 0 identity: plane 0 = G, plane 1 = B, plane 2 = R.
    Srgb,
}

impl ColorMatrix {
    /// Resolves the matrix from the VP9 bitstream `vpx_color_space_t`, falling back to the WebM
    /// container's CICP `MatrixCoefficients`, then SD/HD resolution convention.
    pub(crate) fn resolve(vpx_cs: u32, container_mc: Option<u8>, width: u32, height: u32) -> Self {
        match vpx_cs {
            1 | 3 => return Self::Bt601, // VPX_CS_BT_601, VPX_CS_SMPTE_170
            2 => return Self::Bt709,     // VPX_CS_BT_709
            4 => return Self::Smpte240,  // VPX_CS_SMPTE_240
            5 => return Self::Bt2020,    // VPX_CS_BT_2020
            7 => return Self::Srgb,      // VPX_CS_SRGB
            _ => {}
        }
        match container_mc {
            Some(0) => Self::Srgb,
            Some(1) => Self::Bt709,
            Some(5 | 6) => Self::Bt601,
            Some(7) => Self::Smpte240,
            Some(9 | 10) => Self::Bt2020,
            _ if width >= 1280 || height >= 720 => Self::Bt709,
            _ => Self::Bt601,
        }
    }

    /// Returns `(kr, kb)` for standard YCbCr matrices.
    fn kr_kb(self) -> (f32, f32) {
        match self {
            Self::Bt601 => (0.299, 0.114),
            Self::Bt709 => (0.2126, 0.0722),
            Self::Smpte240 => (0.212, 0.087),
            Self::Bt2020 => (0.2627, 0.0593),
            Self::Srgb => (0.0, 0.0),
        }
    }
}

/// Tightly packed or strided 8-bit/10-bit/12-bit planar YUV frame borrowed for conversion.
pub(crate) struct YuvFrame<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bit_depth: u32,
    pub(crate) x_shift: u32,
    pub(crate) y_shift: u32,
    pub(crate) matrix: ColorMatrix,
    pub(crate) full_range: bool,
    pub(crate) y: &'a [u8],
    pub(crate) u: &'a [u8],
    pub(crate) v: &'a [u8],
}

/// Optional tightly packed full-range alpha plane (the Y plane of the paired alpha VP9 stream).
pub(crate) struct AlphaPlane<'a> {
    pub(crate) bit_depth: u32,
    pub(crate) data: &'a [u8],
}

/// Fixed-point (Q14) coefficients for `R = y_s * y + rv * v`, `G = y_s * y - gu * u - gv * v`,
/// `B = y_s * y + bu * u`.
struct Coeffs {
    y_off: i32,
    y_scale: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Coeffs {
    fn new(matrix: ColorMatrix, full_range: bool) -> Self {
        const Q: f32 = 16384.0;
        let (kr, kb) = matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let (y_off, y_mul, c_mul) = if full_range {
            (0, 1.0, 1.0)
        } else {
            (16, 255.0 / 219.0, 255.0 / 224.0)
        };
        let rv = 2.0 * (1.0 - kr) * c_mul;
        let bu = 2.0 * (1.0 - kb) * c_mul;
        let gu = (2.0 * kb * (1.0 - kb) / kg) * c_mul;
        let gv = (2.0 * kr * (1.0 - kr) / kg) * c_mul;
        Self {
            y_off,
            y_scale: (y_mul * Q).round() as i32,
            rv: (rv * Q).round() as i32,
            gu: (gu * Q).round() as i32,
            gv: (gv * Q).round() as i32,
            bu: (bu * Q).round() as i32,
        }
    }
}

#[inline]
fn sample_u8(plane: &[u8], idx: usize, bit_depth: u32) -> u8 {
    if bit_depth == 8 {
        plane[idx]
    } else {
        let base = idx * 2;
        let raw = u32::from(u16::from_le_bytes([plane[base], plane[base + 1]]));
        let max_val = (1u32 << bit_depth) - 1;
        let clamped = raw.min(max_val);
        ((clamped * 255 + (max_val / 2)) / max_val) as u8
    }
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    ((v + 8192) >> 14).clamp(0, 255) as u8
}

/// Converts a tightly packed planar [`YuvFrame`] and optional full-range [`AlphaPlane`] into a
/// tightly packed straight-alpha RGBA8 buffer under `limits`.
pub(crate) fn yuv_to_rgba8(
    frame: &YuvFrame<'_>,
    alpha: Option<&AlphaPlane<'_>>,
    limits: ImageLimits,
) -> Result<Vec<u8>, WebmError> {
    if !matches!(frame.bit_depth, 8 | 10 | 12) {
        return Err(WebmError::InvalidInput(format!(
            "unsupported VP9 bit depth {}",
            frame.bit_depth
        )));
    }
    if frame.x_shift > 1 || frame.y_shift > 1 {
        return Err(WebmError::InvalidInput(
            "unsupported VP9 chroma subsampling".into(),
        ));
    }
    let (w, h, total_bytes) = checked_rgba_bytes_with(frame.width, frame.height, limits)?;
    let wu = w as usize;
    let hu = h as usize;
    let cw = (wu + ((1usize << frame.x_shift) - 1)) >> frame.x_shift;
    let ch = (hu + ((1usize << frame.y_shift) - 1)) >> frame.y_shift;
    let bps = if frame.bit_depth == 8 { 1 } else { 2 };

    let y_need = wu.checked_mul(hu).and_then(|n| n.checked_mul(bps));
    let c_need = cw.checked_mul(ch).and_then(|n| n.checked_mul(bps));
    if y_need.is_none_or(|n| frame.y.len() < n)
        || c_need.is_none_or(|n| frame.u.len() < n || frame.v.len() < n)
    {
        return Err(WebmError::InvalidInput("truncated VP9 YUV plane".into()));
    }
    if let Some(a) = alpha {
        if !matches!(a.bit_depth, 8 | 10 | 12) {
            return Err(WebmError::InvalidInput(format!(
                "unsupported VP9 alpha bit depth {}",
                a.bit_depth
            )));
        }
        let abps = if a.bit_depth == 8 { 1 } else { 2 };
        if wu
            .checked_mul(hu)
            .and_then(|n| n.checked_mul(abps))
            .is_none_or(|n| a.data.len() < n)
        {
            return Err(WebmError::InvalidInput("truncated VP9 alpha plane".into()));
        }
    }

    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes)
        .map_err(|_| WebmError::OverBudget {
            width: w,
            height: h,
        })?;
    out.resize(total_bytes, 0);

    let is_srgb = frame.matrix == ColorMatrix::Srgb;
    let coeffs = Coeffs::new(frame.matrix, frame.full_range);
    let bd = frame.bit_depth;
    let xs = frame.x_shift as usize;
    let ys = frame.y_shift as usize;

    for row in 0..hu {
        let y_row = row * wu;
        let c_row = (row >> ys) * cw;
        let dst_row = &mut out[row * wu * 4..(row + 1) * wu * 4];
        for col in 0..wu {
            let yi = y_row + col;
            let ci = c_row + (col >> xs);
            let yv = sample_u8(frame.y, yi, bd);
            let uv = sample_u8(frame.u, ci, bd);
            let vv = sample_u8(frame.v, ci, bd);
            let (r, g, b) = if is_srgb {
                (vv, yv, uv)
            } else {
                let y_term = (i32::from(yv) - coeffs.y_off) * coeffs.y_scale;
                let cb = i32::from(uv) - 128;
                let cr = i32::from(vv) - 128;
                (
                    clamp_u8(y_term + coeffs.rv * cr),
                    clamp_u8(y_term - coeffs.gu * cb - coeffs.gv * cr),
                    clamp_u8(y_term + coeffs.bu * cb),
                )
            };
            let av = match alpha {
                Some(a) => sample_u8(a.data, yi, a.bit_depth),
                None => 255,
            };
            let d = col * 4;
            dst_row[d] = r;
            dst_row[d + 1] = g;
            dst_row[d + 2] = b;
            dst_row[d + 3] = av;
        }
    }
    Ok(out)
}
