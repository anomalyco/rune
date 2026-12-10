use std::ffi::c_int;

use rav1d::include::dav1d::headers::{DAV1D_MC_IDENTITY, DAV1D_MC_UNKNOWN, Dav1dMatrixCoefficients};
use rav1d::include::dav1d::picture::Dav1dPicture;
use yuv::{YuvPlanarImage, YuvRange};

use super::super::checked_rgba_bytes_with;
use super::super::limits::too_large;
use super::picture::{
    Chroma, Matrix, picture_chroma, picture_matrix, picture_range, plane_u8, plane_u16, seq_hdr,
};
use super::{avif_err, invalid};
use crate::{ImageError, ImageLimits};

pub(super) fn picture_to_rgba(pic: &Dav1dPicture, limits: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (Ok(w), Ok(h)) = (usize::try_from(pic.p.w), usize::try_from(pic.p.h)) else {
        return Err(too_large());
    };
    let (w32, h32, byte_len) = super::checked_rgba_bytes_with(w, h, limits)?;
    let chroma = picture_chroma(pic.p.layout)?;
    let bpc = match pic.p.bpc {
        8 | 10 | 12 | 16 => pic.p.bpc as u32,
        _ => return Err(invalid("unsupported bit depth")),
    };
    let range = picture_range(pic);

    let mut pixels = Vec::new();
    pixels.try_reserve_exact(byte_len).map_err(|_| too_large())?;
    pixels.resize(byte_len, 0);

    match (chroma, bpc) {
        (Chroma::Mono, 8) => {
            let (y, stride) = plane_u8(pic, 0, w, h, chroma)?;
            write_mono8(y, stride, w, h, range, &mut pixels);
        }
        (Chroma::Mono, _) => {
            let (y, stride) = plane_u16(pic, 0, w, h, chroma)?;
            write_mono16(&y, stride, w, h, bpc, range, &mut pixels);
        }
        (_, 8) => {
            let matrix = picture_matrix(pic)?;
            convert_yuv8(pic, w32, h32, chroma, matrix, range, &mut pixels)?;
        }
        (_, _) => {
            let matrix = picture_matrix(pic)?;
            convert_yuv16(pic, w32, h32, bpc, chroma, matrix, range, &mut pixels)?;
        }
    }
    Ok((w32, h32, pixels))
}

fn convert_yuv8(
    pic: &Dav1dPicture,
    w: u32,
    h: u32,
    chroma: Chroma,
    matrix: Matrix,
    range: YuvRange,
    pixels: &mut [u8],
) -> Result<(), ImageError> {
    let (y, ys) = plane_u8(pic, 0, w as usize, h as usize, chroma)?;
    let (u, us) = plane_u8(pic, 1, w as usize, h as usize, chroma)?;
    let (v, vs) = plane_u8(pic, 2, w as usize, h as usize, chroma)?;
    let planar = YuvPlanarImage {
        y_plane: y,
        y_stride: u32::try_from(ys).map_err(|_| too_large())?,
        u_plane: u,
        u_stride: u32::try_from(us).map_err(|_| too_large())?,
        v_plane: v,
        v_stride: u32::try_from(vs).map_err(|_| too_large())?,
        width: w,
        height: h,
    };
    let dst_stride = w.checked_mul(4).ok_or_else(too_large)?;
    let res = match (matrix, chroma) {
        (Matrix::Identity, Chroma::Cs444) => yuv::gbr_to_rgba(&planar, pixels, dst_stride, range),
        (Matrix::Identity, _) => return Err(invalid("identity matrix requires 4:4:4 sampling")),
        (Matrix::YCgCo, Chroma::Cs444) => yuv::ycgco444_to_rgba(&planar, pixels, dst_stride, range),
        (Matrix::YCgCo, Chroma::Cs422) => yuv::ycgco422_to_rgba(&planar, pixels, dst_stride, range),
        (Matrix::YCgCo, Chroma::Cs420) => yuv::ycgco420_to_rgba(&planar, pixels, dst_stride, range),
        (Matrix::Standard(m), Chroma::Cs444) => yuv::yuv444_to_rgba(&planar, pixels, dst_stride, range, m),
        (Matrix::Standard(m), Chroma::Cs422) => yuv::yuv422_to_rgba(&planar, pixels, dst_stride, range, m),
        (Matrix::Standard(m), Chroma::Cs420) => yuv::yuv420_to_rgba(&planar, pixels, dst_stride, range, m),
        (_, Chroma::Mono) => return Err(invalid("monochrome in color conversion")),
    };
    res.map_err(|e| avif_err(&e))
}

#[allow(clippy::too_many_arguments)]
fn convert_yuv16(
    pic: &Dav1dPicture,
    w: u32,
    h: u32,
    bpc: u32,
    chroma: Chroma,
    matrix: Matrix,
    range: YuvRange,
    pixels: &mut [u8],
) -> Result<(), ImageError> {
    let (y, ys) = plane_u16(pic, 0, w as usize, h as usize, chroma)?;
    let (u, us) = plane_u16(pic, 1, w as usize, h as usize, chroma)?;
    let (v, vs) = plane_u16(pic, 2, w as usize, h as usize, chroma)?;

    if matches!(matrix, Matrix::Identity) {
        if chroma != Chroma::Cs444 {
            return Err(invalid("identity matrix requires 4:4:4 sampling"));
        }
        write_gbr16(&y, ys, &u, us, &v, vs, w as usize, h as usize, bpc, range, pixels);
        return Ok(());
    }

    if matches!(matrix, Matrix::YCgCo) {
        return convert_ycgco16(&y, ys, &u, us, &v, vs, w, h, bpc, chroma, range, pixels);
    }

    let Matrix::Standard(m) = matrix else { unreachable!() };
    let planar = YuvPlanarImage {
        y_plane: &y,
        y_stride: u32::try_from(ys).map_err(|_| too_large())?,
        u_plane: &u,
        u_stride: u32::try_from(us).map_err(|_| too_large())?,
        v_plane: &v,
        v_stride: u32::try_from(vs).map_err(|_| too_large())?,
        width: w,
        height: h,
    };
    let dst_stride = w.checked_mul(4).ok_or_else(too_large)?;
    let res = match (bpc, chroma) {
        (10, Chroma::Cs444) => yuv::i410_to_rgba(&planar, pixels, dst_stride, range, m),
        (10, Chroma::Cs422) => yuv::i210_to_rgba(&planar, pixels, dst_stride, range, m),
        (10, Chroma::Cs420) => yuv::i010_to_rgba(&planar, pixels, dst_stride, range, m),
        (12, Chroma::Cs444) => yuv::i412_to_rgba(&planar, pixels, dst_stride, range, m),
        (12, Chroma::Cs422) => yuv::i212_to_rgba(&planar, pixels, dst_stride, range, m),
        (12, Chroma::Cs420) => yuv::i012_to_rgba(&planar, pixels, dst_stride, range, m),
        _ => return Err(invalid("unsupported bit depth for YUV conversion")),
    };
    res.map_err(|e| avif_err(&e))
}

#[allow(clippy::too_many_arguments)]
fn convert_ycgco16(
    y: &[u16],
    ys: usize,
    u: &[u16],
    us: usize,
    v: &[u16],
    vs: usize,
    w: u32,
    h: u32,
    bpc: u32,
    chroma: Chroma,
    range: YuvRange,
    pixels: &mut [u8],
) -> Result<(), ImageError> {
    if bpc != 10 && bpc != 12 {
        return Err(invalid("unsupported YCgCo bit depth"));
    }
    let w_usize = w as usize;
    let h_usize = h as usize;
    let strip_rows = if chroma == Chroma::Cs420 { 2usize } else { 1usize };
    let strip_elems = strip_rows.checked_mul(w_usize).and_then(|n| n.checked_mul(4)).ok_or_else(too_large)?;
    let mut strip = Vec::new();
    strip.try_reserve_exact(strip_elems).map_err(|_| too_large())?;
    strip.resize(strip_elems, 0u16);
    let dst_stride = w.checked_mul(4).ok_or_else(too_large)?;
    let ys32 = u32::try_from(ys).map_err(|_| too_large())?;
    let us32 = u32::try_from(us).map_err(|_| too_large())?;
    let vs32 = u32::try_from(vs).map_err(|_| too_large())?;
    let max_val = (1u32 << bpc) - 1;

    let mut row = 0usize;
    while row < h_usize {
        let rows_here = (h_usize - row).min(strip_rows);
        let c_row = if chroma == Chroma::Cs420 { row / 2 } else { row };
        let c_rows = if chroma == Chroma::Cs420 { 1usize } else { rows_here };
        let planar = YuvPlanarImage {
            y_plane: &y[row * ys..(row + rows_here) * ys],
            y_stride: ys32,
            u_plane: &u[c_row * us..(c_row + c_rows) * us],
            u_stride: us32,
            v_plane: &v[c_row * vs..(c_row + c_rows) * vs],
            v_stride: vs32,
            width: w,
            height: rows_here as u32,
        };
        let out_u16 = &mut strip[..rows_here * w_usize * 4];
        let res = match (bpc, chroma) {
            (10, Chroma::Cs444) => yuv::icgc410_to_rgba10(&planar, out_u16, dst_stride, range),
            (10, Chroma::Cs422) => yuv::icgc210_to_rgba10(&planar, out_u16, dst_stride, range),
            (10, Chroma::Cs420) => yuv::icgc010_to_rgba10(&planar, out_u16, dst_stride, range),
            (12, Chroma::Cs444) => yuv::icgc412_to_rgba12(&planar, out_u16, dst_stride, range),
            (12, Chroma::Cs422) => yuv::icgc212_to_rgba12(&planar, out_u16, dst_stride, range),
            (12, Chroma::Cs420) => yuv::icgc012_to_rgba12(&planar, out_u16, dst_stride, range),
            _ => unreachable!(),
        };
        res.map_err(|e| avif_err(&e))?;

        let dst_row = &mut pixels[row * w_usize * 4..(row + rows_here) * w_usize * 4];
        for (src, dst) in out_u16.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0) {
            dst[0] = ((u32::from(src[0]).min(max_val) * 255 + max_val / 2) / max_val) as u8;
            dst[1] = ((u32::from(src[1]).min(max_val) * 255 + max_val / 2) / max_val) as u8;
            dst[2] = ((u32::from(src[2]).min(max_val) * 255 + max_val / 2) / max_val) as u8;
            dst[3] = 255;
        }
        row += rows_here;
    }
    Ok(())
}

fn write_mono8(y: &[u8], stride: usize, w: usize, h: usize, range: YuvRange, pixels: &mut [u8]) {
    for row in 0..h {
        let src = &y[row * stride..row * stride + w];
        let dst = &mut pixels[row * w * 4..(row + 1) * w * 4];
        for (&v, px) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
            let g = sample_to_u8(u16::from(v), 8, range);
            *px = [g, g, g, 255];
        }
    }
}

fn write_mono16(y: &[u16], stride: usize, w: usize, h: usize, bpc: u32, range: YuvRange, pixels: &mut [u8]) {
    for row in 0..h {
        let src = &y[row * stride..row * stride + w];
        let dst = &mut pixels[row * w * 4..(row + 1) * w * 4];
        for (&v, px) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
            let g = sample_to_u8(v, bpc, range);
            *px = [g, g, g, 255];
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_gbr16(
    g_plane: &[u16],
    gs: usize,
    b_plane: &[u16],
    bs: usize,
    r_plane: &[u16],
    rs: usize,
    w: usize,
    h: usize,
    bpc: u32,
    range: YuvRange,
    pixels: &mut [u8],
) {
    for row in 0..h {
        let g_row = &g_plane[row * gs..row * gs + w];
        let b_row = &b_plane[row * bs..row * bs + w];
        let r_row = &r_plane[row * rs..row * rs + w];
        let dst = &mut pixels[row * w * 4..(row + 1) * w * 4];
        for x in 0..w {
            let off = x * 4;
            dst[off] = sample_to_u8(r_row[x], bpc, range);
            dst[off + 1] = sample_to_u8(g_row[x], bpc, range);
            dst[off + 2] = sample_to_u8(b_row[x], bpc, range);
            dst[off + 3] = 255;
        }
    }
}

pub(super) fn apply_alpha(
    alpha: &Dav1dPicture,
    w: u32,
    h: u32,
    pixels: &mut [u8],
    color_mc: Option<Dav1dMatrixCoefficients>,
    premultiplied: bool,
) -> Result<(), ImageError> {
    if alpha.p.w != w as c_int || alpha.p.h != h as c_int {
        return Err(invalid("alpha dimensions do not match primary image"));
    }
    if let Some(alpha_mc) = seq_hdr(alpha).map(|s| s.mtrx)
        && alpha_mc != DAV1D_MC_IDENTITY
        && alpha_mc != DAV1D_MC_UNKNOWN
        && color_mc.unwrap_or(DAV1D_MC_IDENTITY) != alpha_mc
    {
        return Err(invalid("alpha image has conflicting color matrix"));
    }
    let chroma = picture_chroma(alpha.p.layout)?;
    let bpc = match alpha.p.bpc {
        8 | 10 | 12 | 16 => alpha.p.bpc as u32,
        _ => return Err(invalid("unsupported alpha bit depth")),
    };
    let range = picture_range(alpha);
    let (w_usize, h_usize) = (w as usize, h as usize);
    if bpc == 8 {
        let (y, stride) = plane_u8(alpha, 0, w_usize, h_usize, chroma)?;
        for row in 0..h_usize {
            let src = &y[row * stride..row * stride + w_usize];
            let dst = &mut pixels[row * w_usize * 4..(row + 1) * w_usize * 4];
            for (&a, px) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
                px[3] = sample_to_u8(u16::from(a), 8, range);
            }
            if premultiplied {
                unpremultiply_row(dst);
            }
        }
    } else {
        let (y, stride) = plane_u16(alpha, 0, w_usize, h_usize, chroma)?;
        for row in 0..h_usize {
            let src = &y[row * stride..row * stride + w_usize];
            let dst = &mut pixels[row * w_usize * 4..(row + 1) * w_usize * 4];
            for (&a, px) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
                px[3] = sample_to_u8(a, bpc, range);
            }
            if premultiplied {
                unpremultiply_row(dst);
            }
        }
    }
    Ok(())
}

#[inline]
fn sample_to_u8(v: u16, bpc: u32, range: YuvRange) -> u8 {
    let (min, span) = match range {
        YuvRange::Full => (0u32, (1u32 << bpc) - 1),
        YuvRange::Limited => (16u32 << (bpc - 8), 219u32 << (bpc - 8)),
    };
    let clamped = u32::from(v).saturating_sub(min).min(span);
    ((clamped * 255 + span / 2) / span) as u8
}

#[cold]
fn unpremultiply_row(row: &mut [u8]) {
    for px in row.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a != 0 && a != 255 {
            let a16 = u16::from(a);
            px[0] = (u16::from(px[0]) * 255 / a16).min(255) as u8;
            px[1] = (u16::from(px[1]) * 255 / a16).min(255) as u8;
            px[2] = (u16::from(px[2]) * 255 / a16).min(255) as u8;
        }
    }
}
