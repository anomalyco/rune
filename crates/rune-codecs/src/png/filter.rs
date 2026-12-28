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
#[inline(always)]
pub(crate) fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ai = i16::from(a);
    let bi = i16::from(b);
    let ci = i16::from(c);
    let pa = (bi - ci).abs();
    let pb = (ai - ci).abs();
    let pc = (ai + bi - ci - ci).abs();
    let mut best_d = pc;
    let mut best_v = c;
    if pb <= best_d {
        best_d = pb;
        best_v = b;
    }
    if pa <= best_d {
        best_v = a;
    }
    best_v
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
    debug_assert_eq!(src.len(), dst.len());
    debug_assert!(prev.is_empty() || prev.len() == src.len());
    debug_assert!(bpp >= 1);
    let has_prev = !prev.is_empty();
    let effective = match (filter_byte, has_prev) {
        (2, false) => 0,
        (4, false) => 1,
        _ => filter_byte,
    };

    match effective {
        0 => dst.copy_from_slice(src),
        1 => match bpp {
            4 => unfilter_sub_chunked::<4>(src, dst, &mut [0; 4]),
            3 => unfilter_sub_chunked::<3>(src, dst, &mut [0; 3]),
            _ => unfilter_sub_scalar(bpp, src, dst),
        },
        2 => unfilter_up_chunked(prev, src, dst),
        3 => match (bpp, has_prev) {
            (4, true) => unfilter_avg_chunked::<4>(prev, src, dst, &mut [0; 4]),
            (3, true) => unfilter_avg_chunked::<3>(prev, src, dst, &mut [0; 3]),
            (4, false) => unfilter_avg_noprev_chunked::<4>(src, dst, &mut [0; 4]),
            (3, false) => unfilter_avg_noprev_chunked::<3>(src, dst, &mut [0; 3]),
            _ => unfilter_avg_scalar(bpp, prev, src, dst),
        },
        4 => match bpp {
            4 => unfilter_paeth_chunked::<4>(prev, src, dst, &mut [0; 4], &mut [0; 4]),
            3 => unfilter_paeth_chunked::<3>(prev, src, dst, &mut [0; 3], &mut [0; 3]),
            _ => unfilter_paeth_scalar(bpp, prev, src, dst),
        },
        other => return Err(CodecError::InvalidFilter(other)),
    }
    Ok(())
}

/// Reverses one PNG scanline filter in place when the filtered source sits at
/// `buf[shift..shift + len]` and the unfiltered output writes to `buf[..len]` (`shift >= 1`).
///
/// Splits `buf` into non-overlapping `split_at_mut(shift)` windows aligned to the pixel-parallel
/// chunk width whenever `shift` is wide enough, avoiding an intermediate `memmove` while reusing
/// the same disjoint-slice kernels as [`unfilter_row`].
pub(crate) fn unfilter_row_shifted(
    filter_byte: u8,
    bpp: usize,
    prev: &[u8],
    buf: &mut [u8],
    len: usize,
    shift: usize,
) -> Result<(), CodecError> {
    debug_assert!(shift >= 1);
    debug_assert_eq!(buf.len(), shift + len);
    debug_assert!(prev.is_empty() || prev.len() == len);
    debug_assert!(bpp >= 1);
    let has_prev = !prev.is_empty();
    let effective = match (filter_byte, has_prev) {
        (2, false) => 0,
        (4, false) => 1,
        _ => filter_byte,
    };

    match effective {
        0 => buf.copy_within(shift..shift + len, 0),
        1 if bpp == 4 && shift >= 4 => {
            let mut a = [0u8; 4];
            apply_shifted_blocks::<4>(buf, &[], len, shift, |_, s, d| {
                unfilter_sub_chunked::<4>(s, d, &mut a);
            });
        }
        1 if bpp == 3 && shift >= 3 => {
            let mut a = [0u8; 3];
            apply_shifted_blocks::<3>(buf, &[], len, shift, |_, s, d| {
                unfilter_sub_chunked::<3>(s, d, &mut a);
            });
        }
        2 => unfilter_up_shifted(prev, buf, len, shift),
        3 if bpp == 4 && shift >= 4 && has_prev => {
            let mut a = [0u8; 4];
            apply_shifted_blocks::<4>(buf, prev, len, shift, |p, s, d| {
                unfilter_avg_chunked::<4>(p, s, d, &mut a);
            });
        }
        3 if bpp == 3 && shift >= 3 && has_prev => {
            let mut a = [0u8; 3];
            apply_shifted_blocks::<3>(buf, prev, len, shift, |p, s, d| {
                unfilter_avg_chunked::<3>(p, s, d, &mut a);
            });
        }
        3 if bpp == 4 && shift >= 4 => {
            let mut a = [0u8; 4];
            apply_shifted_blocks::<4>(buf, &[], len, shift, |_, s, d| {
                unfilter_avg_noprev_chunked::<4>(s, d, &mut a);
            });
        }
        3 if bpp == 3 && shift >= 3 => {
            let mut a = [0u8; 3];
            apply_shifted_blocks::<3>(buf, &[], len, shift, |_, s, d| {
                unfilter_avg_noprev_chunked::<3>(s, d, &mut a);
            });
        }
        4 if bpp == 4 && shift >= 4 => {
            let mut a = [0u8; 4];
            let mut c = [0u8; 4];
            apply_shifted_blocks::<4>(buf, prev, len, shift, |p, s, d| {
                unfilter_paeth_chunked::<4>(p, s, d, &mut a, &mut c);
            });
        }
        4 if bpp == 3 && shift >= 3 => {
            let mut a = [0u8; 3];
            let mut c = [0u8; 3];
            apply_shifted_blocks::<3>(buf, prev, len, shift, |p, s, d| {
                unfilter_paeth_chunked::<3>(p, s, d, &mut a, &mut c);
            });
        }
        _ => return unfilter_shifted_scalar(effective, bpp, prev, buf, len, shift),
    }
    Ok(())
}

#[inline(always)]
fn apply_shifted_blocks<const N: usize>(
    mut buf: &mut [u8],
    mut prev: &[u8],
    mut rem: usize,
    shift: usize,
    mut f: impl FnMut(&[u8], &[u8], &mut [u8]),
) {
    let step = (shift / N) * N;
    debug_assert!(step >= N);
    let has_prev = !prev.is_empty();
    while rem > 0 {
        // Every non-final slice has length `step` (an exact multiple of `N`), so only the tail
        // of the scanline can ever contain a partial `< N` remainder.
        let n = if rem <= shift { rem } else { step };
        let (left, right) = buf.split_at_mut(shift);
        let p = if has_prev { &prev[..n] } else { &[] };
        f(p, &right[..n], &mut left[..n]);
        buf = &mut buf[n..];
        if has_prev {
            prev = &prev[n..];
        }
        rem -= n;
    }
}

#[inline(always)]
fn unfilter_sub_chunked<const N: usize>(src: &[u8], dst: &mut [u8], a: &mut [u8; N]) {
    let (sc, sr) = src.as_chunks::<N>();
    let (dc, dr) = dst.as_chunks_mut::<N>();
    let mut left = *a;
    for (s, d) in sc.iter().zip(dc) {
        let mut out = [0u8; N];
        for k in 0..N {
            out[k] = s[k].wrapping_add(left[k]);
        }
        *d = out;
        left = out;
    }
    *a = left;
    for (k, (&s, d)) in sr.iter().zip(dr).enumerate() {
        *d = s.wrapping_add(left[k]);
    }
}

#[inline(always)]
fn unfilter_up_chunked(prev: &[u8], src: &[u8], dst: &mut [u8]) {
    let (pc, pr) = prev.as_chunks::<32>();
    let (sc, sr) = src.as_chunks::<32>();
    let (dc, dr) = dst.as_chunks_mut::<32>();
    // Load each 32-byte chunk by value and store through a local array so LLVM keeps
    // vectorizing when `src` and `dst` come from `split_at_mut` under multi-CGU / ThinLTO
    // builds (where per-byte writes fall back to unrolled scalar byte ops).
    for ((&p, &s), d) in pc.iter().zip(sc).zip(dc) {
        let mut out = [0u8; 32];
        for k in 0..32 {
            out[k] = s[k].wrapping_add(p[k]);
        }
        *d = out;
    }
    for ((&p, &s), d) in pr.iter().zip(sr).zip(dr) {
        *d = s.wrapping_add(p);
    }
}

/// Reverses an `Up`-filtered scanline from `buf[shift..shift + len]` into `buf[..len]` in a single
/// flat 32-byte-chunked loop for any `shift >= 1`.
///
/// Each iteration copies all 32 source bytes `buf[i + shift..i + shift + 32]` into a local array
/// before writing `buf[i..i + 32]`. Because the next iteration starts reading at
/// `i + 32 + shift >= i + 33 > i + 32`, no iteration ever reads a byte overwritten by an earlier
/// one, eliminating both the `apply_shifted_blocks` outer loop and the `shift < 64` `copy_within`
/// pass while keeping LLVM auto-vectorization intact across multi-CGU, ThinLTO, and fat LTO.
#[inline(always)]
fn unfilter_up_shifted(prev: &[u8], buf: &mut [u8], len: usize, shift: usize) {
    debug_assert!(shift >= 1 && buf.len() >= shift + len);
    let (pc, pr) = prev[..len].as_chunks::<32>();
    let mut i = 0usize;
    for &p in pc {
        let mut s = [0u8; 32];
        s.copy_from_slice(&buf[i + shift..i + shift + 32]);
        for k in 0..32 {
            s[k] = s[k].wrapping_add(p[k]);
        }
        buf[i..i + 32].copy_from_slice(&s);
        i += 32;
    }
    for &p in pr {
        buf[i] = buf[i + shift].wrapping_add(p);
        i += 1;
    }
}

#[inline(always)]
fn unfilter_avg_chunked<const N: usize>(
    prev: &[u8],
    src: &[u8],
    dst: &mut [u8],
    a: &mut [u8; N],
) {
    let (pc, pr) = prev.as_chunks::<N>();
    let (sc, sr) = src.as_chunks::<N>();
    let (dc, dr) = dst.as_chunks_mut::<N>();
    let mut left = *a;
    for ((p, s), d) in pc.iter().zip(sc).zip(dc) {
        let mut out = [0u8; N];
        for k in 0..N {
            let avg = ((u16::from(left[k]) + u16::from(p[k])) >> 1) as u8;
            out[k] = s[k].wrapping_add(avg);
        }
        *d = out;
        left = out;
    }
    *a = left;
    for (k, ((&p, &s), d)) in pr.iter().zip(sr).zip(dr).enumerate() {
        let avg = ((u16::from(left[k]) + u16::from(p)) >> 1) as u8;
        *d = s.wrapping_add(avg);
    }
}

#[inline(always)]
fn unfilter_avg_noprev_chunked<const N: usize>(src: &[u8], dst: &mut [u8], a: &mut [u8; N]) {
    let (sc, sr) = src.as_chunks::<N>();
    let (dc, dr) = dst.as_chunks_mut::<N>();
    let mut left = *a;
    for (s, d) in sc.iter().zip(dc) {
        let mut out = [0u8; N];
        for k in 0..N {
            out[k] = s[k].wrapping_add(left[k] >> 1);
        }
        *d = out;
        left = out;
    }
    *a = left;
    for (k, (&s, d)) in sr.iter().zip(dr).enumerate() {
        *d = s.wrapping_add(left[k] >> 1);
    }
}

#[inline(always)]
fn unfilter_paeth_chunked<const N: usize>(
    prev: &[u8],
    src: &[u8],
    dst: &mut [u8],
    a: &mut [u8; N],
    c: &mut [u8; N],
) {
    let (pc, pr) = prev.as_chunks::<N>();
    let (sc, sr) = src.as_chunks::<N>();
    let (dc, dr) = dst.as_chunks_mut::<N>();
    let mut left = *a;
    let mut up_left = *c;
    for ((p, s), d) in pc.iter().zip(sc).zip(dc) {
        let mut out = [0u8; N];
        for k in 0..N {
            out[k] = s[k].wrapping_add(paeth_predictor(left[k], p[k], up_left[k]));
        }
        *d = out;
        left = out;
        up_left = *p;
    }
    *a = left;
    *c = up_left;
    for (k, ((&p, &s), d)) in pr.iter().zip(sr).zip(dr).enumerate() {
        *d = s.wrapping_add(paeth_predictor(left[k], p, up_left[k]));
    }
}

#[inline]
fn unfilter_sub_scalar(bpp: usize, src: &[u8], dst: &mut [u8]) {
    let len = src.len();
    let lead = bpp.min(len);
    dst[..lead].copy_from_slice(&src[..lead]);
    for i in lead..len {
        dst[i] = src[i].wrapping_add(dst[i - bpp]);
    }
}

#[inline]
fn unfilter_avg_scalar(bpp: usize, prev: &[u8], src: &[u8], dst: &mut [u8]) {
    let len = src.len();
    let lead = bpp.min(len);
    if !prev.is_empty() {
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

#[inline]
fn unfilter_paeth_scalar(bpp: usize, prev: &[u8], src: &[u8], dst: &mut [u8]) {
    let len = src.len();
    let lead = bpp.min(len);
    for i in 0..lead {
        dst[i] = src[i].wrapping_add(prev[i]);
    }
    for i in lead..len {
        let p = paeth_predictor(dst[i - bpp], prev[i], prev[i - bpp]);
        dst[i] = src[i].wrapping_add(p);
    }
}

fn unfilter_shifted_scalar(
    effective_filter: u8,
    bpp: usize,
    prev: &[u8],
    buf: &mut [u8],
    len: usize,
    shift: usize,
) -> Result<(), CodecError> {
    let lead = bpp.min(len);
    match effective_filter {
        1 => {
            buf.copy_within(shift..shift + lead, 0);
            for i in lead..len {
                buf[i] = buf[i + shift].wrapping_add(buf[i - bpp]);
            }
        }
        2 => {
            for i in 0..len {
                buf[i] = buf[i + shift].wrapping_add(prev[i]);
            }
        }
        3 => {
            if !prev.is_empty() {
                for i in 0..lead {
                    buf[i] = buf[i + shift].wrapping_add(prev[i] >> 1);
                }
                for i in lead..len {
                    let avg = ((u16::from(buf[i - bpp]) + u16::from(prev[i])) >> 1) as u8;
                    buf[i] = buf[i + shift].wrapping_add(avg);
                }
            } else {
                buf.copy_within(shift..shift + lead, 0);
                for i in lead..len {
                    buf[i] = buf[i + shift].wrapping_add(buf[i - bpp] >> 1);
                }
            }
        }
        4 => {
            for i in 0..lead {
                buf[i] = buf[i + shift].wrapping_add(prev[i]);
            }
            for i in lead..len {
                let p = paeth_predictor(buf[i - bpp], prev[i], prev[i - bpp]);
                buf[i] = buf[i + shift].wrapping_add(p);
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

/// Bytes processed between SAD early-exit checks so each chunk stays branch-free for LLVM
/// auto-vectorization (`128 * 128 = 16_384`, well within `u32`).
const SAD_CHUNK: usize = 128;

/// Evaluates all 5 PNG filters in `[None, Sub, Up, Average, Paeth]` order using minimum
/// sum-of-absolute-differences (signed byte residuals) with strict `<` tie breaking, and returns
/// the winning filter alongside its filtered bytes (borrowing `src` directly when `None` wins).
pub(crate) fn filter_row_adaptive<'a>(
    bpp: usize,
    prev: &[u8],
    src: &'a [u8],
    mut best: &'a mut [u8],
    mut candidate: &'a mut [u8],
) -> (RowFilter, &'a [u8]) {
    let len = src.len();
    debug_assert_eq!(len, best.len());
    debug_assert_eq!(len, candidate.len());
    debug_assert!(prev.is_empty() || prev.len() == len);

    let mut best_filter = RowFilter::None;
    let mut best_sad = signed_sad(src);
    if best_sad == 0 {
        return (RowFilter::None, src);
    }

    if let Some(sad) = filter_sub_sad(bpp, src, candidate, best_sad) {
        if sad == 0 {
            return (RowFilter::Sub, candidate);
        }
        best_sad = sad;
        best_filter = RowFilter::Sub;
        core::mem::swap(&mut best, &mut candidate);
    }

    let has_prev = !prev.is_empty();
    // On the first scanline (`prev` empty), `Up` equals `None` and `Paeth` equals `Sub`, so strict
    // `<` tie breaking guarantees neither can beat the earlier filter.
    if has_prev {
        if let Some(sad) = chunked_map2_sad(src, prev, candidate, 0, best_sad, u8::wrapping_sub) {
            if sad == 0 {
                return (RowFilter::Up, candidate);
            }
            best_sad = sad;
            best_filter = RowFilter::Up;
            core::mem::swap(&mut best, &mut candidate);
        }
    }

    if let Some(sad) = filter_average_sad(bpp, prev, src, candidate, best_sad) {
        if sad == 0 {
            return (RowFilter::Average, candidate);
        }
        best_sad = sad;
        best_filter = RowFilter::Average;
        core::mem::swap(&mut best, &mut candidate);
    }

    if has_prev && filter_paeth_sad(bpp, prev, src, candidate, best_sad).is_some() {
        return (RowFilter::Paeth, candidate);
    }

    if best_filter == RowFilter::None { (RowFilter::None, src) } else { (best_filter, best) }
}

#[inline(always)]
fn abs_residual(b: u8) -> u32 {
    u32::from(b.cast_signed().unsigned_abs())
}

#[inline]
fn signed_sad(bytes: &[u8]) -> u64 {
    let (chunks, tail) = bytes.as_chunks::<SAD_CHUNK>();
    let mut sum = 0u64;
    for chunk in chunks {
        let mut acc = 0u32;
        for &b in chunk {
            acc += abs_residual(b);
        }
        sum += u64::from(acc);
    }
    let mut acc = 0u32;
    for &b in tail {
        acc += abs_residual(b);
    }
    sum + u64::from(acc)
}

#[inline]
fn filter_sub_sad(bpp: usize, src: &[u8], dst: &mut [u8], limit: u64) -> Option<u64> {
    let lead = bpp.min(src.len());
    let mut sum = 0u64;
    for (&s, d) in src[..lead].iter().zip(&mut dst[..lead]) {
        *d = s;
        sum += u64::from(abs_residual(s));
    }
    if sum >= limit {
        return None;
    }
    chunked_map2_sad(
        &src[lead..],
        &src[..src.len() - lead],
        &mut dst[lead..],
        sum,
        limit,
        u8::wrapping_sub,
    )
}

#[inline]
fn filter_average_sad(
    bpp: usize,
    prev: &[u8],
    src: &[u8],
    dst: &mut [u8],
    limit: u64,
) -> Option<u64> {
    let len = src.len();
    let lead = bpp.min(len);
    let mut sum = 0u64;
    if prev.is_empty() {
        for (&s, d) in src[..lead].iter().zip(&mut dst[..lead]) {
            *d = s;
            sum += u64::from(abs_residual(s));
        }
        if sum >= limit {
            return None;
        }
        return chunked_map2_sad(
            &src[lead..],
            &src[..len - lead],
            &mut dst[lead..],
            sum,
            limit,
            |s, l| s.wrapping_sub(l >> 1),
        );
    }
    for ((&s, &p), d) in src[..lead].iter().zip(&prev[..lead]).zip(&mut dst[..lead]) {
        let r = s.wrapping_sub(p >> 1);
        *d = r;
        sum += u64::from(abs_residual(r));
    }
    if sum >= limit {
        return None;
    }
    chunked_map3_sad(
        &src[lead..],
        &src[..len - lead],
        &prev[lead..],
        &mut dst[lead..],
        sum,
        limit,
        |s, l, u| s.wrapping_sub(((u16::from(l) + u16::from(u)) >> 1) as u8),
    )
}

#[inline]
fn filter_paeth_sad(
    bpp: usize,
    prev: &[u8],
    src: &[u8],
    dst: &mut [u8],
    limit: u64,
) -> Option<u64> {
    let len = src.len();
    let lead = bpp.min(len);
    let mut sum = 0u64;
    for ((&s, &p), d) in src[..lead].iter().zip(&prev[..lead]).zip(&mut dst[..lead]) {
        let r = s.wrapping_sub(p);
        *d = r;
        sum += u64::from(abs_residual(r));
    }
    if sum >= limit {
        return None;
    }
    chunked_map4_sad(
        &src[lead..],
        &src[..len - lead],
        &prev[lead..],
        &prev[..len - lead],
        &mut dst[lead..],
        sum,
        limit,
        |s, l, u, ul| s.wrapping_sub(paeth_predictor(l, u, ul)),
    )
}

#[inline(always)]
fn chunked_map2_sad(
    a: &[u8],
    b: &[u8],
    dst: &mut [u8],
    mut sum: u64,
    limit: u64,
    f: impl Fn(u8, u8) -> u8,
) -> Option<u64> {
    let (ac, ar) = a.as_chunks::<SAD_CHUNK>();
    let (bc, br) = b.as_chunks::<SAD_CHUNK>();
    let (dc, dr) = dst.as_chunks_mut::<SAD_CHUNK>();
    for ((xa, xb), xd) in ac.iter().zip(bc).zip(dc) {
        let mut acc = 0u32;
        for i in 0..SAD_CHUNK {
            let r = f(xa[i], xb[i]);
            xd[i] = r;
            acc += abs_residual(r);
        }
        sum += u64::from(acc);
        if sum >= limit {
            return None;
        }
    }
    let mut acc = 0u32;
    for ((&xa, &xb), xd) in ar.iter().zip(br).zip(dr) {
        let r = f(xa, xb);
        *xd = r;
        acc += abs_residual(r);
    }
    sum += u64::from(acc);
    (sum < limit).then_some(sum)
}

#[inline(always)]
fn chunked_map3_sad(
    a: &[u8],
    b: &[u8],
    c: &[u8],
    dst: &mut [u8],
    mut sum: u64,
    limit: u64,
    f: impl Fn(u8, u8, u8) -> u8,
) -> Option<u64> {
    let (ac, ar) = a.as_chunks::<SAD_CHUNK>();
    let (bc, br) = b.as_chunks::<SAD_CHUNK>();
    let (cc, cr) = c.as_chunks::<SAD_CHUNK>();
    let (dc, dr) = dst.as_chunks_mut::<SAD_CHUNK>();
    for (((xa, xb), xc), xd) in ac.iter().zip(bc).zip(cc).zip(dc) {
        let mut acc = 0u32;
        for i in 0..SAD_CHUNK {
            let r = f(xa[i], xb[i], xc[i]);
            xd[i] = r;
            acc += abs_residual(r);
        }
        sum += u64::from(acc);
        if sum >= limit {
            return None;
        }
    }
    let mut acc = 0u32;
    for (((&xa, &xb), &xc), xd) in ar.iter().zip(br).zip(cr).zip(dr) {
        let r = f(xa, xb, xc);
        *xd = r;
        acc += abs_residual(r);
    }
    sum += u64::from(acc);
    (sum < limit).then_some(sum)
}

#[inline(always)]
fn chunked_map4_sad(
    a: &[u8],
    b: &[u8],
    c: &[u8],
    d: &[u8],
    dst: &mut [u8],
    mut sum: u64,
    limit: u64,
    f: impl Fn(u8, u8, u8, u8) -> u8,
) -> Option<u64> {
    let (ac, ar) = a.as_chunks::<SAD_CHUNK>();
    let (bc, br) = b.as_chunks::<SAD_CHUNK>();
    let (cc, cr) = c.as_chunks::<SAD_CHUNK>();
    let (dc, dr) = d.as_chunks::<SAD_CHUNK>();
    let (out_c, out_r) = dst.as_chunks_mut::<SAD_CHUNK>();
    for ((((xa, xb), xc), xd), xo) in ac.iter().zip(bc).zip(cc).zip(dc).zip(out_c) {
        let mut acc = 0u32;
        for i in 0..SAD_CHUNK {
            let r = f(xa[i], xb[i], xc[i], xd[i]);
            xo[i] = r;
            acc += abs_residual(r);
        }
        sum += u64::from(acc);
        if sum >= limit {
            return None;
        }
    }
    let mut acc = 0u32;
    for ((((&xa, &xb), &xc), &xd), xo) in ar.iter().zip(br).zip(cr).zip(dr).zip(out_r) {
        let r = f(xa, xb, xc, xd);
        *xo = r;
        acc += abs_residual(r);
    }
    sum += u64::from(acc);
    (sum < limit).then_some(sum)
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::{RowFilter, filter_row, filter_row_adaptive};

    fn reference_adaptive(bpp: usize, prev: &[u8], src: &[u8]) -> (RowFilter, Vec<u8>) {
        const ALL: [RowFilter; 5] = [
            RowFilter::None,
            RowFilter::Sub,
            RowFilter::Up,
            RowFilter::Average,
            RowFilter::Paeth,
        ];
        let mut best_filter = RowFilter::None;
        let mut best_sad = u64::MAX;
        let mut best_out = vec![0u8; src.len()];
        let mut cand = vec![0u8; src.len()];
        for f in ALL {
            filter_row(f, bpp, prev, src, &mut cand);
            let mut sad = 0u64;
            for &b in &cand {
                sad += u64::from(b.cast_signed().unsigned_abs());
                if sad >= best_sad {
                    sad = best_sad;
                    break;
                }
            }
            if sad < best_sad {
                best_sad = sad;
                best_filter = f;
                best_out.copy_from_slice(&cand);
                if sad == 0 {
                    break;
                }
            }
        }
        (best_filter, best_out)
    }

    fn next_u8(state: &mut u64) -> u8 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        (x >> 56) as u8
    }

    fn assert_matches_ref(bpp: usize, prev: &[u8], src: &[u8]) {
        let (expected_filter, expected_row) = reference_adaptive(bpp, prev, src);
        let mut best = vec![0xa5u8; src.len()];
        let mut cand = vec![0x5au8; src.len()];
        let (actual_filter, actual_row) = filter_row_adaptive(bpp, prev, src, &mut best, &mut cand);
        assert_eq!(
            actual_filter,
            expected_filter,
            "bpp={bpp} len={} first={}",
            src.len(),
            prev.is_empty()
        );
        assert_eq!(
            actual_row,
            expected_row.as_slice(),
            "bpp={bpp} len={} first={}",
            src.len(),
            prev.is_empty()
        );
    }

    #[test]
    fn adaptive_filter_matches_scalar_reference() {
        let mut rng = 0x1234_5678_9abc_def0u64;
        for bpp in [1usize, 2, 3, 4, 6, 8] {
            for len in [0usize, 1, 2, 3, 7, 8, 127, 128, 129, 255, 256, 257, 300] {
                let zeros = vec![0u8; len];
                let const_mid = vec![0x80u8; len];
                let grad: Vec<u8> = (0..len).map(|i| i.wrapping_mul(17) as u8).collect();
                let grad_prev: Vec<u8> =
                    (0..len).map(|i| i.wrapping_mul(17).wrapping_add(3) as u8).collect();
                let alt: Vec<u8> = (0..len).map(|i| if i & 1 == 0 { 0x00 } else { 0x80 }).collect();
                let rand_a: Vec<u8> = (0..len).map(|_| next_u8(&mut rng)).collect();
                let rand_b: Vec<u8> = (0..len).map(|_| next_u8(&mut rng)).collect();

                for src in [&zeros, &const_mid, &grad, &alt, &rand_a] {
                    assert_matches_ref(bpp, &[], src);
                    assert_matches_ref(bpp, &zeros, src);
                    assert_matches_ref(bpp, src, src);
                    assert_matches_ref(bpp, &grad_prev, src);
                    assert_matches_ref(bpp, &const_mid, src);
                    assert_matches_ref(bpp, &rand_b, src);
                }
            }
        }
    }

    #[test]
    fn adaptive_filter_tie_breaking_and_zero_copy_none() {
        // All-zero row: `None` wins with SAD 0 without touching either scratch buffer.
        let src = vec![0u8; 300];
        let prev = vec![0u8; 300];
        let mut best = vec![0xa5u8; 300];
        let mut cand = vec![0x5au8; 300];
        let (chosen, row) = filter_row_adaptive(4, &prev, &src, &mut best, &mut cand);
        assert_eq!(chosen, RowFilter::None);
        assert_eq!(row, src.as_slice());
        assert!(best.iter().all(|&b| b == 0xa5));
        assert!(cand.iter().all(|&b| b == 0x5a));

        // Exact 4-way tie at SAD 2 (`Sub`, `Up`, `Average`, `Paeth`): `Sub` must win strictly.
        let tie_prev = [3u8, 1];
        let tie_src = [2u8, 2];
        let mut b = vec![0u8; 2];
        let mut c = vec![0u8; 2];
        let (chosen, row) = filter_row_adaptive(1, &tie_prev, &tie_src, &mut b, &mut c);
        assert_eq!(chosen, RowFilter::Sub);
        assert_eq!(row, [2, 0].as_slice());

        // Dense grid of boundary byte values (`0`, `1`, `127`, `128`, `129`, `254`, `255`).
        let vals = [0u8, 1, 2, 127, 128, 129, 254, 255];
        for &s0 in &vals {
            for &s1 in &vals {
                assert_matches_ref(1, &[], &[s0, s1]);
                for &p0 in &vals {
                    for &p1 in &vals {
                        assert_matches_ref(1, &[p0, p1], &[s0, s1]);
                    }
                }
            }
        }
    }
}