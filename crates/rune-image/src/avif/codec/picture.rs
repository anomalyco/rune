#![allow(unsafe_code)]

use std::marker::PhantomData;
use std::mem::{align_of, size_of};
use std::ptr::NonNull;

use super::dav1d::{
    DAV1D_MC_BT470BG, DAV1D_MC_BT601, DAV1D_MC_BT709, DAV1D_MC_BT2020_CL, DAV1D_MC_BT2020_NCL,
    DAV1D_MC_FCC, DAV1D_MC_IDENTITY, DAV1D_MC_SMPTE_YCGCO, DAV1D_MC_SMPTE240, DAV1D_MC_UNKNOWN,
    DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422,
    DAV1D_PIXEL_LAYOUT_I444, Dav1dPicture, Dav1dPixelLayout, Dav1dSequenceHeader,
};

use super::super::color::{CICP_UNSPECIFIED, NclxColor};
use super::super::limits::too_large;
use super::convert::{Range, StandardMatrix};
use super::invalid;
use crate::ImageError;

pub(super) fn seq_hdr(pic: &Dav1dPicture) -> Option<&Dav1dSequenceHeader> {
    let ptr = pic.seq_hdr?;
    // SAFETY: `pic.seq_hdr` is kept alive by `pic.seq_hdr_ref` for the lifetime of `pic`.
    Some(unsafe { ptr.as_ref() })
}

pub(super) fn picture_range(pic: &Dav1dPicture) -> Range {
    if seq_hdr(pic).is_some_and(|h| h.color_range != 0) {
        Range::Full
    } else {
        Range::Limited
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
    Standard(StandardMatrix),
}

pub(super) fn picture_color(pic: &Dav1dPicture) -> Option<NclxColor> {
    let h = seq_hdr(pic)?;
    Some(NclxColor {
        color_primaries: u16::try_from(h.pri).unwrap_or(CICP_UNSPECIFIED),
        transfer_characteristics: u16::try_from(h.trc).unwrap_or(CICP_UNSPECIFIED),
        matrix_coefficients: u16::try_from(h.mtrx).unwrap_or(CICP_UNSPECIFIED),
        full_range: h.color_range != 0,
    })
}

pub(super) fn matrix_from_cicp(mc: u16) -> Result<Matrix, ImageError> {
    match u32::from(mc) {
        DAV1D_MC_IDENTITY => Ok(Matrix::Identity),
        DAV1D_MC_SMPTE_YCGCO => Ok(Matrix::YCgCo),
        DAV1D_MC_BT709 => Ok(Matrix::Standard(StandardMatrix::Bt709)),
        DAV1D_MC_FCC => Ok(Matrix::Standard(StandardMatrix::Fcc)),
        DAV1D_MC_BT470BG | DAV1D_MC_BT601 | DAV1D_MC_UNKNOWN => {
            Ok(Matrix::Standard(StandardMatrix::Bt601))
        }
        DAV1D_MC_SMPTE240 => Ok(Matrix::Standard(StandardMatrix::Smpte240)),
        DAV1D_MC_BT2020_NCL => Ok(Matrix::Standard(StandardMatrix::Bt2020)),
        DAV1D_MC_BT2020_CL => Err(invalid("unsupported BT.2020 constant-luminance matrix")),
        _ => Err(invalid("unsupported matrix coefficients")),
    }
}

pub(super) fn picture_matrix(pic: &Dav1dPicture) -> Result<Matrix, ImageError> {
    let mc = seq_hdr(pic).map_or(DAV1D_MC_UNKNOWN, |h| h.mtrx);
    let mc = u16::try_from(mc).map_err(|_| invalid("unsupported matrix coefficients"))?;
    matrix_from_cicp(mc)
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

/// Borrowed view over a `libdav1d` strided plane that forms slices strictly over initialized
/// active row pixels (`0..width`), never over trailing row padding.
pub(super) struct StridedPlane<'a, T> {
    ptr: NonNull<u8>,
    width: usize,
    height: usize,
    stride_bytes: usize,
    _marker: PhantomData<&'a [T]>,
}

impl<T> Clone for StridedPlane<'_, T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for StridedPlane<'_, T> {}

impl<'a, T> StridedPlane<'a, T> {
    #[inline]
    fn row(self, y: usize, w: usize) -> &'a [T] {
        assert!(
            y < self.height && w <= self.width,
            "plane row access out of bounds"
        );
        // SAFETY: Constructed only after `validate_plane_layout` verified `y < height`,
        // `w <= width`, `width * size_of::<T>() <= stride_bytes`,
        // `height * stride_bytes <= isize::MAX`, alignment of `ptr` and `stride_bytes` to
        // `align_of::<T>()`, and non-wrapping address bounds. `libdav1d` keeps the plane alive for
        // `'a` and initializes all active `0..width` samples on every row `0..height`.
        unsafe {
            let row_ptr = self
                .ptr
                .as_ptr()
                .cast_const()
                .add(y * self.stride_bytes)
                .cast::<T>();
            std::slice::from_raw_parts(row_ptr, w)
        }
    }
}

/// Read-only 2D sample plane backed either by a contiguous Rust slice or a validated row-strided
/// `libdav1d` plane.
pub(super) enum Plane<'a, T> {
    Slice { data: &'a [T], stride: usize },
    Strided(StridedPlane<'a, T>),
}

impl<T> Clone for Plane<'_, T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Plane<'_, T> {}

impl<'a, T> Plane<'a, T> {
    #[inline]
    pub(super) fn new(data: &'a [T], stride: usize) -> Self {
        Self::Slice { data, stride }
    }

    pub(super) fn validate(self, w: usize, h: usize) -> Result<(), ImageError> {
        if w == 0 || h == 0 {
            return Err(invalid("invalid plane dimensions"));
        }
        match self {
            Self::Slice { data, stride } => {
                if stride < w {
                    return Err(invalid("invalid plane dimensions"));
                }
                let needed = (h - 1)
                    .checked_mul(stride)
                    .and_then(|n| n.checked_add(w))
                    .ok_or_else(too_large)?;
                if data.len() < needed {
                    return Err(invalid("plane buffer is smaller than image dimensions"));
                }
                Ok(())
            }
            Self::Strided(s) => {
                if s.width < w || s.height < h {
                    return Err(invalid("invalid plane dimensions"));
                }
                Ok(())
            }
        }
    }

    #[inline]
    pub(super) fn row(self, y: usize, w: usize) -> &'a [T] {
        match self {
            Self::Slice { data, stride } => {
                let start = y * stride;
                &data[start..start + w]
            }
            Self::Strided(s) => s.row(y, w),
        }
    }
}

/// Borrowed aligned 16-bit plane or tightly packed owned copy when `libdav1d`'s pointer is odd.
pub(super) enum PlaneBuf<'a, T> {
    Strided(StridedPlane<'a, T>),
    Packed { data: Vec<T>, stride: usize },
}

impl<T> PlaneBuf<'_, T> {
    #[inline]
    pub(super) fn as_plane(&self) -> Plane<'_, T> {
        match self {
            Self::Strided(s) => Plane::Strided(*s),
            Self::Packed { data, stride } => Plane::new(data, *stride),
        }
    }
}

fn validate_plane_layout(
    pic: &Dav1dPicture,
    plane: usize,
    w: usize,
    h: usize,
    chroma: Chroma,
    elem_size: usize,
) -> Result<(NonNull<u8>, usize, usize, usize, usize), ImageError> {
    let ptr = pic.data[plane]
        .ok_or_else(|| invalid("missing picture plane"))?
        .cast::<u8>();
    let (pw, ph) = plane_dims(w, h, plane, chroma);
    let stride_bytes = pic.stride[usize::from(plane != 0)];
    if stride_bytes <= 0 || !(stride_bytes as usize).is_multiple_of(elem_size) {
        return Err(invalid("invalid plane stride"));
    }
    let stride_bytes = stride_bytes as usize;
    let row_bytes = pw.checked_mul(elem_size).ok_or_else(too_large)?;
    if stride_bytes < row_bytes || pw == 0 || ph == 0 {
        return Err(invalid("invalid plane dimensions"));
    }
    let total_bytes = stride_bytes
        .checked_mul(ph)
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(too_large)?;
    let active_span = (ph - 1) * stride_bytes + row_bytes;
    if active_span > total_bytes
        || ptr
            .as_ptr()
            .cast_const()
            .addr()
            .checked_add(active_span)
            .is_none()
    {
        return Err(too_large());
    }
    Ok((ptr, pw, ph, stride_bytes, row_bytes))
}

pub(super) fn plane_u8(
    pic: &Dav1dPicture,
    plane: usize,
    w: usize,
    h: usize,
    chroma: Chroma,
) -> Result<Plane<'_, u8>, ImageError> {
    let (ptr, pw, ph, stride_bytes, _) =
        validate_plane_layout(pic, plane, w, h, chroma, size_of::<u8>())?;
    Ok(Plane::Strided(StridedPlane {
        ptr,
        width: pw,
        height: ph,
        stride_bytes,
        _marker: PhantomData,
    }))
}

pub(super) fn plane_u16(
    pic: &Dav1dPicture,
    plane: usize,
    w: usize,
    h: usize,
    chroma: Chroma,
) -> Result<PlaneBuf<'_, u16>, ImageError> {
    let (ptr, pw, ph, stride_bytes, row_bytes) =
        validate_plane_layout(pic, plane, w, h, chroma, size_of::<u16>())?;
    let raw_ptr = ptr.as_ptr().cast_const();
    if raw_ptr.addr().is_multiple_of(align_of::<u16>()) {
        // `stride_bytes` is also a multiple of `size_of::<u16>()`, so every row start is aligned.
        Ok(PlaneBuf::Strided(StridedPlane {
            ptr,
            width: pw,
            height: ph,
            stride_bytes,
            _marker: PhantomData,
        }))
    } else {
        let samples = pw.checked_mul(ph).ok_or_else(too_large)?;
        let mut owned = Vec::new();
        owned.try_reserve_exact(samples).map_err(|_| too_large())?;
        for y in 0..ph {
            // SAFETY: `validate_plane_layout` checked `y * stride_bytes + row_bytes <= isize::MAX`
            // and non-wrapping address bounds; `libdav1d` initializes the active `0..row_bytes`
            // bytes of every row `0..ph` for the lifetime of `pic` (padding is never sliced).
            let row =
                unsafe { std::slice::from_raw_parts(raw_ptr.add(y * stride_bytes), row_bytes) };
            for pair in row.as_chunks::<2>().0 {
                owned.push(u16::from_ne_bytes(*pair));
            }
        }
        Ok(PlaneBuf::Packed {
            data: owned,
            stride: pw,
        })
    }
}
