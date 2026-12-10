use std::borrow::Cow;
use std::mem::{align_of, size_of};

use rav1d::include::dav1d::headers::{
    DAV1D_MC_BT470BG, DAV1D_MC_BT601, DAV1D_MC_BT709, DAV1D_MC_BT2020_CL, DAV1D_MC_BT2020_NCL,
    DAV1D_MC_FCC, DAV1D_MC_IDENTITY, DAV1D_MC_SMPTE_YCGCO, DAV1D_MC_SMPTE240, DAV1D_MC_UNKNOWN,
    DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422,
    DAV1D_PIXEL_LAYOUT_I444, Dav1dPixelLayout, Dav1dSequenceHeader,
};
use rav1d::include::dav1d::picture::Dav1dPicture;
use yuv::{YuvRange, YuvStandardMatrix};

use super::super::limits::too_large;
use super::invalid;
use crate::ImageError;

pub(super) fn seq_hdr(pic: &Dav1dPicture) -> Option<&Dav1dSequenceHeader> {
    let ptr = pic.seq_hdr?;
    // SAFETY: `pic.seq_hdr` is kept alive by `pic.seq_hdr_ref` for the lifetime of `pic`.
    Some(unsafe { ptr.as_ref() })
}

pub(super) fn picture_range(pic: &Dav1dPicture) -> YuvRange {
    if seq_hdr(pic).is_some_and(|h| h.color_range != 0) {
        YuvRange::Full
    } else {
        YuvRange::Limited
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Chroma {
    Mono,
    Cs420,
    Cs422,
    Cs444,
}

pub(super) fn picture_chroma(layout: Dav1dPixelLayout) -> Result<Chroma, ImageError> {
    match layout {
        DAV1D_PIXEL_LAYOUT_I400 => Ok(Chroma::Mono),
        DAV1D_PIXEL_LAYOUT_I420 => Ok(Chroma::Cs420),
        DAV1D_PIXEL_LAYOUT_I422 => Ok(Chroma::Cs422),
        DAV1D_PIXEL_LAYOUT_I444 => Ok(Chroma::Cs444),
        _ => Err(invalid("unsupported pixel layout")),
    }
}

#[derive(Clone, Copy)]
pub(super) enum Matrix {
    Identity,
    YCgCo,
    Standard(YuvStandardMatrix),
}

pub(super) fn picture_matrix(pic: &Dav1dPicture) -> Result<Matrix, ImageError> {
    let mc = seq_hdr(pic).map_or(DAV1D_MC_UNKNOWN, |h| h.mtrx);
    match mc {
        DAV1D_MC_IDENTITY => Ok(Matrix::Identity),
        DAV1D_MC_SMPTE_YCGCO => Ok(Matrix::YCgCo),
        DAV1D_MC_BT709 => Ok(Matrix::Standard(YuvStandardMatrix::Bt709)),
        DAV1D_MC_FCC => Ok(Matrix::Standard(YuvStandardMatrix::Fcc)),
        DAV1D_MC_BT470BG | DAV1D_MC_BT601 | DAV1D_MC_UNKNOWN => Ok(Matrix::Standard(YuvStandardMatrix::Bt601)),
        DAV1D_MC_SMPTE240 => Ok(Matrix::Standard(YuvStandardMatrix::Smpte240)),
        DAV1D_MC_BT2020_NCL | DAV1D_MC_BT2020_CL => Ok(Matrix::Standard(YuvStandardMatrix::Bt2020)),
        _ => Err(invalid("unsupported matrix coefficients")),
    }
}

pub(super) fn plane_dims(w: usize, h: usize, plane: usize, chroma: Chroma) -> (usize, usize) {
    let (sx, sy) = match (plane != 0, chroma) {
        (false, _) | (true, Chroma::Cs444) => (0usize, 0usize),
        (true, Chroma::Cs420) => (1, 1),
        (true, Chroma::Cs422) => (1, 0),
        (true, Chroma::Mono) => (0, 0),
    };
    ((w + sx) >> sx, (h + sy) >> sy)
}

pub(super) fn plane_u8(pic: &Dav1dPicture, plane: usize, w: usize, h: usize, chroma: Chroma) -> Result<(&[u8], usize), ImageError> {
    let ptr = pic.data[plane].ok_or_else(|| invalid("missing picture plane"))?;
    let (pw, ph) = plane_dims(w, h, plane, chroma);
    let stride_bytes = pic.stride[usize::from(plane != 0)];
    if stride_bytes <= 0 {
        return Err(invalid("invalid plane stride"));
    }
    let stride = stride_bytes as usize;
    if stride < pw || pw == 0 || ph == 0 {
        return Err(invalid("invalid plane dimensions"));
    }
    let len = stride.checked_mul(ph).ok_or_else(too_large)?;
    // SAFETY: `rav1d` guarantees each allocated plane holds at least `stride * ph` readable bytes
    // for the lifetime of `pic`.
    let slice = unsafe { std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), len) };
    Ok((slice, stride))
}

pub(super) fn plane_u16(pic: &Dav1dPicture, plane: usize, w: usize, h: usize, chroma: Chroma) -> Result<(Cow<'_, [u16]>, usize), ImageError> {
    let ptr = pic.data[plane].ok_or_else(|| invalid("missing picture plane"))?;
    let (pw, ph) = plane_dims(w, h, plane, chroma);
    let stride_bytes = pic.stride[usize::from(plane != 0)];
    if stride_bytes <= 0 || !(stride_bytes as usize).is_multiple_of(size_of::<u16>()) {
        return Err(invalid("invalid plane stride"));
    }
    let stride = stride_bytes as usize / size_of::<u16>();
    if stride < pw || pw == 0 || ph == 0 {
        return Err(invalid("invalid plane dimensions"));
    }
    let samples = stride.checked_mul(ph).ok_or_else(too_large)?;
    let byte_len = samples.checked_mul(size_of::<u16>()).ok_or_else(too_large)?;
    let raw_ptr = ptr.as_ptr().cast::<u8>();
    if raw_ptr.addr().is_multiple_of(align_of::<u16>()) {
        // SAFETY: `raw_ptr` is 2-byte aligned and `rav1d` allocates at least `stride_bytes * ph`
        // readable bytes for the lifetime of `pic`.
        let slice = unsafe { std::slice::from_raw_parts(raw_ptr.cast::<u16>(), samples) };
        Ok((Cow::Borrowed(slice), stride))
    } else {
        // SAFETY: `rav1d` allocates at least `byte_len` readable bytes for the lifetime of `pic`.
        let bytes = unsafe { std::slice::from_raw_parts(raw_ptr, byte_len) };
        let mut owned = Vec::new();
        owned.try_reserve_exact(samples).map_err(|_| too_large())?;
        for pair in bytes.as_chunks::<2>().0 {
            owned.push(u16::from_ne_bytes(*pair));
        }
        Ok((Cow::Owned(owned), stride))
    }
}

