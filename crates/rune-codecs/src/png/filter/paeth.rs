//! Fast `bpp == 4` PNG Paeth scanline reconstruction (`#![forbid(unsafe_code)]`).

use super::paeth_predictor;

/// Branchless, `abs`-free PNG Paeth predictor on `0..=255` lanes (exact for all `256^3` triples).
///
/// Matches RFC 2083 §9.2 including tie-breaking: `thresh = 3 * c - a - b` partitions against
/// `lo = min(a, b)` and `hi = max(a, b)`, leaving only one subtraction on the loop-carried `a`
/// dependency and avoiding three `abs()` evaluations per lane.
#[inline(always)]
pub(crate) fn paeth_stbi_i16(a: i16, b: i16, c: i16) -> i16 {
    let thresh = (c * 3 - b) - a;
    let lo = a.min(b);
    let hi = a.max(b);
    let t0 = if hi <= thresh { lo } else { c };
    if thresh <= lo { hi } else { t0 }
}

/// Reverses a single `bpp == 4` `Paeth`-filtered scanline from `buf[shift..shift + len]` into
/// `buf[..len]` for any `shift >= 1`.
///
/// Compacts the row once with `copy_within` so the pixel-parallel loop runs over a single
/// non-aliasing `as_chunks_mut::<4>()` slice with no outer `split_at_mut` blocking loop (even when
/// `shift < 4`).
#[inline]
pub(super) fn unfilter_paeth_shifted_4(prev: &[u8], buf: &mut [u8], len: usize, shift: usize) {
    debug_assert!(shift >= 1 && buf.len() >= shift + len && prev.len() == len);
    buf.copy_within(shift..shift + len, 0);
    let (pc, pr) = prev[..len].as_chunks::<4>();
    let (dc, dr) = buf[..len].as_chunks_mut::<4>();
    let mut left = [0u8; 4];
    let mut up_left = [0u8; 4];
    for (&p, dst) in pc.iter().zip(dc) {
        let s = *dst;
        let mut out = [0u8; 4];
        for k in 0..4 {
            out[k] = s[k].wrapping_add(paeth_predictor(left[k], p[k], up_left[k]));
        }
        *dst = out;
        left = out;
        up_left = p;
    }
    for (k, (&p, dst)) in pr.iter().zip(dr).enumerate() {
        *dst = dst.wrapping_add(paeth_predictor(left[k], p, up_left[k]));
    }
}

/// Reverses two consecutive `bpp == 4` `Paeth`-filtered scanlines (`y` and `y + 1`, `y >= 1`) in
/// place, compacting both from their shifted offsets inside `rest` into `rest[..2 * row_bytes]`.
///
/// Caller guarantees `row_bytes >= 4`, `row_bytes % 4 == 0`, `prev0.len() == row_bytes`,
/// `shift >= 1`, row `y`'s filtered bytes sit at `rest[shift..shift + row_bytes]`, and row `y + 1`'s
/// filtered bytes sit at `rest[row_bytes + shift + 1..2 * row_bytes + shift + 1]`.
///
/// Row `y` runs at pixel `x` while row `y + 1` runs one pixel behind at `x - 1`, pairing both
/// 4-channel pixels into one `[i16; 8]` (128-bit) step so LLVM vectorizes across SSE2/NEON and
/// halves the per-pixel loop-carried Paeth latency without extra stack or heap buffers.
pub(crate) fn unfilter_paeth_pair_shifted(
    prev0: &[u8],
    rest: &mut [u8],
    row_bytes: usize,
    shift: usize,
) {
    debug_assert!(shift >= 1 && row_bytes >= 4 && row_bytes.is_multiple_of(4));
    debug_assert_eq!(prev0.len(), row_bytes);
    debug_assert!(rest.len() > 2 * row_bytes + shift);

    // Compact row `y` first (stays strictly before row `y + 1` at `row_bytes + shift`), then
    // compact row `y + 1` (stays strictly before row `y + 2` at `2 * row_bytes + shift + 1`).
    rest.copy_within(shift..shift + row_bytes, 0);
    let (row0, rest1) = rest.split_at_mut(row_bytes);
    let shift1 = shift + 1;
    rest1.copy_within(shift1..shift1 + row_bytes, 0);
    let row1 = &mut rest1[..row_bytes];

    let (p0c, _) = prev0.as_chunks::<4>();
    let (r0c, _) = row0.as_chunks_mut::<4>();
    let (r1c, _) = row1.as_chunks_mut::<4>();
    let npix = p0c.len();

    let mut a = [0i16; 8];
    let mut c = [0i16; 8];

    // Prime row 0 pixel 0 (left = 0, up_left = 0, so Paeth selects `prev0[0]`).
    let p0 = p0c[0];
    let s0 = r0c[0];
    let mut out0 = [0u8; 4];
    for k in 0..4 {
        let bk = i16::from(p0[k]);
        let v = (bk + i16::from(s0[k])) & 0xff;
        a[k] = v;
        c[k] = bk;
        out0[k] = v as u8;
    }
    r0c[0] = out0;

    // Interleave row 0 pixel `x` (lanes 0..4) with row 1 pixel `x - 1` (lanes 4..8).
    // At `x == 1`, `a[4..8]` and `c[4..8]` are zero, so Paeth selects `b[4..8] = row0[0]`.
    for x in 1..npix {
        let p0 = p0c[x];
        let s0 = r0c[x];
        let s1 = r1c[x - 1];
        let b = [
            i16::from(p0[0]),
            i16::from(p0[1]),
            i16::from(p0[2]),
            i16::from(p0[3]),
            a[0],
            a[1],
            a[2],
            a[3],
        ];
        let s = [
            i16::from(s0[0]),
            i16::from(s0[1]),
            i16::from(s0[2]),
            i16::from(s0[3]),
            i16::from(s1[0]),
            i16::from(s1[1]),
            i16::from(s1[2]),
            i16::from(s1[3]),
        ];
        let mut na = [0i16; 8];
        for k in 0..8 {
            na[k] = (paeth_stbi_i16(a[k], b[k], c[k]) + s[k]) & 0xff;
        }
        r0c[x] = [na[0] as u8, na[1] as u8, na[2] as u8, na[3] as u8];
        r1c[x - 1] = [na[4] as u8, na[5] as u8, na[6] as u8, na[7] as u8];
        c = b;
        a = na;
    }

    // Drain row 1's final pixel using row 0's final reconstructed pixel in `a[0..4]`.
    let s1 = r1c[npix - 1];
    let mut out1 = [0u8; 4];
    for k in 0..4 {
        out1[k] = ((paeth_stbi_i16(a[4 + k], a[k], c[4 + k]) + i16::from(s1[k])) & 0xff) as u8;
    }
    r1c[npix - 1] = out1;
}
