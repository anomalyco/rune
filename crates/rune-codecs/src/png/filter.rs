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