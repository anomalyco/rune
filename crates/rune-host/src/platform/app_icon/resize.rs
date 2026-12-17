//! Pure-integer premultiplied app-icon resizer: 2×2 integer box halving followed by separable
//! 1D integer box/area downscaling or bilinear upscaling. Keeps startup icon generation fast
//! without floating-point Lanczos3 stalls or dark-halo edge fringing.

/// Resizes straight-alpha RGBA8 `src` (`src_w × src_h`) to straight-alpha RGBA8 (`dst_w × dst_h`)
/// using pure-integer premultiplied 2×2 box halving and separable 1D integer box/bilinear passes.
#[doc(hidden)] pub fn resize_icon_rgba(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> Vec<u8> {
    if dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    let expected = (src_w as usize).saturating_mul(src_h as usize).saturating_mul(4);
    if src_w == 0 || src_h == 0 || src.len() < expected {
        return vec![0u8; dst_w as usize * dst_h as usize * 4];
    }
    if src_w == dst_w && src_h == dst_h {
        return src[..expected].to_vec();
    }
    let (cur_w, cur_h, cur) = halve_towards(src_w, src_h, &src[..expected], dst_w, dst_h);
    finish_premul_resize(cur_w, cur_h, cur, dst_w, dst_h)
}

/// Resizes straight-alpha RGBA8 `src` to both `(small × small)` and `(big × big)` icons, sharing
/// any common even 2×2 halving passes down to `big` so large icons are never downsampled twice.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn resize_icon_pair(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    small: u32,
    big: u32,
) -> (Vec<u8>, Vec<u8>) {
    let expected = (src_w as usize).saturating_mul(src_h as usize).saturating_mul(4);
    if src_w >= 2 * big
        && src_h >= 2 * big
        && src_w.is_multiple_of(2)
        && src_h.is_multiple_of(2)
        && big > small
        && small > 0
        && src.len() >= expected
    {
        let (mid_w, mid_h, mid) = halve_towards(src_w, src_h, &src[..expected], big, big);
        let big_rgba = if mid_w == big && mid_h == big {
            unpremul_to_rgba(&mid)
        } else {
            finish_premul_resize(mid_w, mid_h, mid.clone(), big, big)
        };
        let (small_w, small_h, small_buf) = halve_premul_towards(mid_w, mid_h, mid, small, small);
        let small_rgba = finish_premul_resize(small_w, small_h, small_buf, small, small);
        return (small_rgba, big_rgba);
    }
    let big_rgba = resize_icon_rgba(src_w, src_h, src, big, big);
    let small_rgba = resize_icon_rgba(src_w, src_h, src, small, small);
    (small_rgba, big_rgba)
}

/// Converts straight-alpha RGBA8 `src` to premultiplied `[u16; 4]` (`c * a`, `a * 255` in
/// `0..=65025`), fusing the first 2×2 box halving pass whenever `src` can halve cleanly toward
/// `(dst_w, dst_h)` without dropping odd edges.
fn halve_towards(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> (u32, u32, Vec<[u16; 4]>) {
    if src_w >= 2 * dst_w && src_h >= 2 * dst_h && src_w.is_multiple_of(2) && src_h.is_multiple_of(2) {
        let first = halve_2x2_from_rgba(src_w, src_h, src);
        halve_premul_towards(src_w / 2, src_h / 2, first, dst_w, dst_h)
    } else {
        (src_w, src_h, premul_from_rgba(src_w, src_h, src))
    }
}

fn halve_premul_towards(
    mut w: u32,
    mut h: u32,
    mut buf: Vec<[u16; 4]>,
    dst_w: u32,
    dst_h: u32,
) -> (u32, u32, Vec<[u16; 4]>) {
    while w >= 2 * dst_w && h >= 2 * dst_h && w.is_multiple_of(2) && h.is_multiple_of(2) {
        buf = halve_2x2_premul(w, h, &buf);
        w /= 2;
        h /= 2;
    }
    (w, h, buf)
}

fn finish_premul_resize(
    mut cur_w: u32,
    cur_h: u32,
    mut cur: Vec<[u16; 4]>,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    if cur_w != dst_w {
        cur = if cur_w > dst_w {
            resample_h_box(cur_w, cur_h, &cur, dst_w)
        } else {
            resample_h_bilinear(cur_w, cur_h, &cur, dst_w)
        };
        cur_w = dst_w;
    }
    if cur_h != dst_h {
        cur = if cur_h > dst_h {
            resample_v_box(cur_w, cur_h, &cur, dst_h)
        } else {
            resample_v_bilinear(cur_w, cur_h, &cur, dst_h)
        };
    }
    unpremul_to_rgba(&cur)
}

fn premul_from_rgba(w: u32, h: u32, src: &[u8]) -> Vec<[u16; 4]> {
    let mut out = Vec::with_capacity(w as usize * h as usize);
    for p in src.as_chunks::<4>().0 {
        let a = u16::from(p[3]);
        if a == 0 {
            out.push([0, 0, 0, 0]);
        } else {
            out.push([u16::from(p[0]) * a, u16::from(p[1]) * a, u16::from(p[2]) * a, a * 255]);
        }
    }
    out
}

fn halve_2x2_from_rgba(w: u32, h: u32, src: &[u8]) -> Vec<[u16; 4]> {
    let src = src.as_chunks::<4>().0;
    let w = w as usize;
    let nw = w / 2;
    let nh = (h / 2) as usize;
    let mut out = vec![[0u16; 4]; nw * nh];
    for (y, dst_row) in out.chunks_exact_mut(nw).enumerate() {
        let row0 = &src[2 * y * w..(2 * y + 1) * w];
        let row1 = &src[(2 * y + 1) * w..(2 * y + 2) * w];
        for ((&[p0, p1], &[p2, p3]), dst) in row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0).zip(dst_row) {
            if (p0[3] & p1[3] & p2[3] & p3[3]) == 255 {
                let r = (u32::from(p0[0]) + u32::from(p1[0]) + u32::from(p2[0]) + u32::from(p3[0])) * 255;
                let g = (u32::from(p0[1]) + u32::from(p1[1]) + u32::from(p2[1]) + u32::from(p3[1])) * 255;
                let b = (u32::from(p0[2]) + u32::from(p1[2]) + u32::from(p2[2]) + u32::from(p3[2])) * 255;
                *dst = [((r + 2) >> 2) as u16, ((g + 2) >> 2) as u16, ((b + 2) >> 2) as u16, 65_025];
            } else {
                let a0 = u32::from(p0[3]);
                let a1 = u32::from(p1[3]);
                let a2 = u32::from(p2[3]);
                let a3 = u32::from(p3[3]);
                let sum_a = a0 + a1 + a2 + a3;
                if sum_a == 0 {
                    continue;
                }
                let r = u32::from(p0[0]) * a0 + u32::from(p1[0]) * a1 + u32::from(p2[0]) * a2 + u32::from(p3[0]) * a3;
                let g = u32::from(p0[1]) * a0 + u32::from(p1[1]) * a1 + u32::from(p2[1]) * a2 + u32::from(p3[1]) * a3;
                let b = u32::from(p0[2]) * a0 + u32::from(p1[2]) * a1 + u32::from(p2[2]) * a2 + u32::from(p3[2]) * a3;
                *dst = [
                    ((r + 2) >> 2) as u16,
                    ((g + 2) >> 2) as u16,
                    ((b + 2) >> 2) as u16,
                    ((sum_a * 255 + 2) >> 2) as u16,
                ];
            }
        }
    }
    out
}

fn halve_2x2_premul(w: u32, h: u32, src: &[[u16; 4]]) -> Vec<[u16; 4]> {
    let w = w as usize;
    let nw = w / 2;
    let nh = (h / 2) as usize;
    let mut out = vec![[0u16; 4]; nw * nh];
    for (y, dst_row) in out.chunks_exact_mut(nw).enumerate() {
        let row0 = &src[2 * y * w..(2 * y + 1) * w];
        let row1 = &src[(2 * y + 1) * w..(2 * y + 2) * w];
        for ((&[p0, p1], &[p2, p3]), dst) in row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0).zip(dst_row) {
            *dst = [
                ((u32::from(p0[0]) + u32::from(p1[0]) + u32::from(p2[0]) + u32::from(p3[0]) + 2) >> 2) as u16,
                ((u32::from(p0[1]) + u32::from(p1[1]) + u32::from(p2[1]) + u32::from(p3[1]) + 2) >> 2) as u16,
                ((u32::from(p0[2]) + u32::from(p1[2]) + u32::from(p2[2]) + u32::from(p3[2]) + 2) >> 2) as u16,
                ((u32::from(p0[3]) + u32::from(p1[3]) + u32::from(p2[3]) + u32::from(p3[3]) + 2) >> 2) as u16,
            ];
        }
    }
    out
}

#[derive(Clone, Copy)]
struct BoxSpan {
    first: usize,
    last: usize,
    w_first: u64,
    w_last: u64,
}

fn box_spans(src_len: u32, dst_len: u32) -> Vec<BoxSpan> {
    let s = u64::from(src_len);
    let d = u64::from(dst_len);
    (0..dst_len)
        .map(|i| {
            let start = u64::from(i) * s;
            let end = start + s;
            let first = (start / d) as usize;
            let last = ((end - 1) / d) as usize;
            if first == last {
                BoxSpan { first, last, w_first: s, w_last: 0 }
            } else {
                BoxSpan {
                    first,
                    last,
                    w_first: (first as u64 + 1) * d - start,
                    w_last: end - last as u64 * d,
                }
            }
        })
        .collect()
}

/// Exact-weight 1D integer area/box downscale along X (`src_w > dst_w`).
fn resample_h_box(src_w: u32, h: u32, src: &[[u16; 4]], dst_w: u32) -> Vec<[u16; 4]> {
    let spans = box_spans(src_w, dst_w);
    let sw = src_w as usize;
    let dw = dst_w as usize;
    let total_w = u64::from(src_w);
    let mid_w = u64::from(dst_w);
    let half = total_w >> 1;
    let mut out = vec![[0u16; 4]; dw * h as usize];
    for (src_row, dst_row) in src.chunks_exact(sw).zip(out.chunks_exact_mut(dw)) {
        for (span, dst) in spans.iter().zip(dst_row.iter_mut()) {
            if span.first == span.last {
                *dst = src_row[span.first];
                continue;
            }
            let p_first = src_row[span.first];
            let p_last = src_row[span.last];
            let mut mid = [0u64; 4];
            for p in &src_row[span.first + 1..span.last] {
                for c in 0..4 {
                    mid[c] += u64::from(p[c]);
                }
            }
            for c in 0..4 {
                let acc = u64::from(p_first[c]) * span.w_first + mid[c] * mid_w + u64::from(p_last[c]) * span.w_last;
                dst[c] = ((acc + half) / total_w) as u16;
            }
        }
    }
    out
}

/// Exact-weight 1D integer area/box downscale along Y (`src_h > dst_h`).
fn resample_v_box(w: u32, src_h: u32, src: &[[u16; 4]], dst_h: u32) -> Vec<[u16; 4]> {
    let spans = box_spans(src_h, dst_h);
    let w = w as usize;
    let total_w = u64::from(src_h);
    let mid_w = u64::from(dst_h);
    let half = total_w >> 1;
    let mut out = vec![[0u16; 4]; w * dst_h as usize];
    let mut acc = vec![[0u64; 4]; w];
    for (span, dst_row) in spans.iter().zip(out.chunks_exact_mut(w)) {
        if span.first == span.last {
            dst_row.copy_from_slice(&src[span.first * w..(span.first + 1) * w]);
            continue;
        }
        let first_row = &src[span.first * w..(span.first + 1) * w];
        for (a, p) in acc.iter_mut().zip(first_row) {
            for c in 0..4 {
                a[c] = u64::from(p[c]) * span.w_first;
            }
        }
        for sy in span.first + 1..span.last {
            let row = &src[sy * w..(sy + 1) * w];
            for (a, p) in acc.iter_mut().zip(row) {
                for c in 0..4 {
                    a[c] += u64::from(p[c]) * mid_w;
                }
            }
        }
        let last_row = &src[span.last * w..(span.last + 1) * w];
        for ((a, p), dst) in acc.iter().zip(last_row).zip(dst_row.iter_mut()) {
            for c in 0..4 {
                let sum = a[c] + u64::from(p[c]) * span.w_last;
                dst[c] = ((sum + half) / total_w) as u16;
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
struct BilinearTap {
    s0: usize,
    s1: usize,
    w0: u64,
    w1: u64,
}

fn bilinear_taps(src_len: u32, dst_len: u32) -> (Vec<BilinearTap>, u64) {
    let s = u64::from(src_len);
    let d = u64::from(dst_len);
    let denom = 2 * d;
    let taps = (0..dst_len)
        .map(|i| {
            if src_len <= 1 {
                return BilinearTap { s0: 0, s1: 0, w0: denom, w1: 0 };
            }
            let num = (2 * u64::from(i) + 1) * s;
            if num <= d {
                BilinearTap { s0: 0, s1: 0, w0: denom, w1: 0 }
            } else {
                let shifted = num - d;
                let s0 = (shifted / denom) as usize;
                if s0 >= src_len as usize - 1 {
                    let last = src_len as usize - 1;
                    BilinearTap { s0: last, s1: last, w0: denom, w1: 0 }
                } else {
                    let w1 = shifted % denom;
                    BilinearTap { s0, s1: s0 + 1, w0: denom - w1, w1 }
                }
            }
        })
        .collect();
    (taps, denom)
}

/// Exact-weight 1D integer bilinear upscale along X (`src_w < dst_w`).
fn resample_h_bilinear(src_w: u32, h: u32, src: &[[u16; 4]], dst_w: u32) -> Vec<[u16; 4]> {
    let (taps, denom) = bilinear_taps(src_w, dst_w);
    let half = denom >> 1;
    let sw = src_w as usize;
    let dw = dst_w as usize;
    let mut out = vec![[0u16; 4]; dw * h as usize];
    for (src_row, dst_row) in src.chunks_exact(sw).zip(out.chunks_exact_mut(dw)) {
        for (tap, dst) in taps.iter().zip(dst_row.iter_mut()) {
            let p0 = src_row[tap.s0];
            let p1 = src_row[tap.s1];
            for c in 0..4 {
                dst[c] = ((u64::from(p0[c]) * tap.w0 + u64::from(p1[c]) * tap.w1 + half) / denom) as u16;
            }
        }
    }
    out
}

/// Exact-weight 1D integer bilinear upscale along Y (`src_h < dst_h`).
fn resample_v_bilinear(w: u32, src_h: u32, src: &[[u16; 4]], dst_h: u32) -> Vec<[u16; 4]> {
    let (taps, denom) = bilinear_taps(src_h, dst_h);
    let half = denom >> 1;
    let w = w as usize;
    let mut out = vec![[0u16; 4]; w * dst_h as usize];
    for (tap, dst_row) in taps.iter().zip(out.chunks_exact_mut(w)) {
        let row0 = &src[tap.s0 * w..(tap.s0 + 1) * w];
        let row1 = &src[tap.s1 * w..(tap.s1 + 1) * w];
        for ((p0, p1), dst) in row0.iter().zip(row1).zip(dst_row.iter_mut()) {
            for c in 0..4 {
                dst[c] = ((u64::from(p0[c]) * tap.w0 + u64::from(p1[c]) * tap.w1 + half) / denom) as u16;
            }
        }
    }
    out
}

fn unpremul_to_rgba(src: &[[u16; 4]]) -> Vec<u8> {
    let mut out = vec![0u8; src.len() * 4];
    for (&[pr, pg, pb, pa], dst) in src.iter().zip(out.as_chunks_mut::<4>().0) {
        let pa32 = u32::from(pa);
        let a = ((pa32 + 127) / 255) as u8;
        if a == 0 {
            continue;
        }
        if pa == 65_025 {
            *dst = [
                ((u32::from(pr) + 127) / 255) as u8,
                ((u32::from(pg) + 127) / 255) as u8,
                ((u32::from(pb) + 127) / 255) as u8,
                255,
            ];
        } else {
            let half = pa32 >> 1;
            *dst = [
                ((u32::from(pr) * 255 + half) / pa32).min(255) as u8,
                ((u32::from(pg) * 255 + half) / pa32).min(255) as u8,
                ((u32::from(pb) * 255 + half) / pa32).min(255) as u8,
                a,
            ];
        }
    }
    out
}