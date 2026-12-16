//! PNG scanline filtering and unfiltering (all 5 RFC 2083 / ISO 15948 filter types).

use crate::CodecError;

/// Exact PNG scanline filter type byte (`0..=4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum RowFilter {
    None = 0,
    Sub = 1,
    Up = 2,
    Average = 3,
    Paeth = 4,
}

/// Computes the PNG Paeth predictor without overflow and with spec-exact tie breaking.
#[inline]
pub(crate) fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ai = i16::from(a);
    let bi = i16::from(b);
    let ci = i16::from(c);
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Reverses one PNG scanline filter from `src` into `dst`.
///
/// `prev` must be either empty (for the first scanline, treated as all zeros) or equal in length
/// to `src` and `dst`. `bpp` is `max(1, ceil(channels * bit_depth / 8))`.
pub(crate) fn unfilter_row(
    filter_byte: u8,
    bpp: usize,
    prev: &[u8],
    src: &[u8],
    dst: &mut [u8],
) -> Result<(), CodecError> {
    let len = src.len();
    debug_assert_eq!(len, dst.len());
    debug_assert!(prev.is_empty() || prev.len() == len);
    let lead = bpp.min(len);
    let has_prev = !prev.is_empty();

    match filter_byte {
        0 => dst.copy_from_slice(src),
        1 => {
            dst[..lead].copy_from_slice(&src[..lead]);
            for i in lead..len {
                dst[i] = src[i].wrapping_add(dst[i - bpp]);
            }
        }
        2 => {
            if has_prev {
                for i in 0..len {
                    dst[i] = src[i].wrapping_add(prev[i]);
                }
            } else {
                dst.copy_from_slice(src);
            }
        }
        3 => {
            if has_prev {
                for i in 0..lead {
                    dst[i] = src[i].wrapping_add(prev[i] >> 1);
                }
                for i in lead..len {
                    let avg = ((u16::from(dst[i - bpp]) + u16::from(prev[i])) >> 1) as u8;
                    dst[i] = src[i].wrapping_add(avg);
                }
            } else {
                dst[..lead].copy_from_slice(&src[..lead]);
                for i in lead..len {
                    dst[i] = src[i].wrapping_add(dst[i - bpp] >> 1);
                }
            }
        }
        4 => {
            if has_prev {
                for i in 0..lead {
                    dst[i] = src[i].wrapping_add(prev[i]);
                }
                for i in lead..len {
                    let p = paeth_predictor(dst[i - bpp], prev[i], prev[i - bpp]);
                    dst[i] = src[i].wrapping_add(p);
                }
            } else {
                dst[..lead].copy_from_slice(&src[..lead]);
                for i in lead..len {
                    dst[i] = src[i].wrapping_add(dst[i - bpp]);
                }
            }
        }
        other => return Err(CodecError::InvalidFilter(other)),
    }
    Ok(())
}

/// Applies `filter` to raw scanline `src`, writing filtered bytes into `dst`.
pub(crate) fn filter_row(filter: RowFilter, bpp: usize, prev: &[u8], src: &[u8], dst: &mut [u8]) {
    let len = src.len();
    debug_assert_eq!(len, dst.len());
    debug_assert!(prev.is_empty() || prev.len() == len);
    let lead = bpp.min(len);
    let has_prev = !prev.is_empty();

    match filter {
        RowFilter::None => dst.copy_from_slice(src),
        RowFilter::Sub => {
            dst[..lead].copy_from_slice(&src[..lead]);
            for i in lead..len {
                dst[i] = src[i].wrapping_sub(src[i - bpp]);
            }
        }
        RowFilter::Up => {
            if has_prev {
                for i in 0..len {
                    dst[i] = src[i].wrapping_sub(prev[i]);
                }
            } else {
                dst.copy_from_slice(src);
            }
        }
        RowFilter::Average => {
            if has_prev {
                for i in 0..lead {
                    dst[i] = src[i].wrapping_sub(prev[i] >> 1);
                }
                for i in lead..len {
                    let avg = ((u16::from(src[i - bpp]) + u16::from(prev[i])) >> 1) as u8;
                    dst[i] = src[i].wrapping_sub(avg);
                }
            } else {
                dst[..lead].copy_from_slice(&src[..lead]);
                for i in lead..len {
                    dst[i] = src[i].wrapping_sub(src[i - bpp] >> 1);
                }
            }
        }
        RowFilter::Paeth => {
            if has_prev {
                for i in 0..lead {
                    dst[i] = src[i].wrapping_sub(prev[i]);
                }
                for i in lead..len {
                    let p = paeth_predictor(src[i - bpp], prev[i], prev[i - bpp]);
                    dst[i] = src[i].wrapping_sub(p);
                }
            } else {
                dst[..lead].copy_from_slice(&src[..lead]);
                for i in lead..len {
                    dst[i] = src[i].wrapping_sub(src[i - bpp]);
                }
            }
        }
    }
}

/// Evaluates all 5 PNG filters using minimum sum-of-absolute-differences (signed byte residuals)
/// and writes the winning filtered bytes into `best_out`.
pub(crate) fn filter_row_adaptive(
    bpp: usize,
    prev: &[u8],
    src: &[u8],
    best_out: &mut [u8],
    candidate: &mut [u8],
) -> RowFilter {
    const ALL: [RowFilter; 5] = [
        RowFilter::None,
        RowFilter::Sub,
        RowFilter::Up,
        RowFilter::Average,
        RowFilter::Paeth,
    ];
    let mut best_filter = RowFilter::None;
    let mut best_sad = u64::MAX;

    for f in ALL {
        filter_row(f, bpp, prev, src, candidate);
        let sad = signed_sad(candidate, best_sad);
        if sad < best_sad {
            best_sad = sad;
            best_filter = f;
            best_out.copy_from_slice(candidate);
            if sad == 0 {
                break;
            }
        }
    }
    best_filter
}

#[inline]
fn signed_sad(bytes: &[u8], limit: u64) -> u64 {
    let mut sum = 0u64;
    for &b in bytes {
        sum += u64::from(b.cast_signed().unsigned_abs());
        if sum >= limit {
            return limit;
        }
    }
    sum
}