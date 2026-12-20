//! 3-pass separable `O(W * H)` box-approximation Gaussian blur for `feGaussianBlur` and `feDropShadow`
//! with explicit live-buffer budget accounting.

use crate::blit::pixmap::{BlendMode, Pixmap, mul255, premul_rgba};
use crate::limits::{CompileBudget, SvgError};

/// Validates `w * h * 4` fits within `isize::MAX` and is non-empty.
pub(crate) fn checked_rgba_len(w: u32, h: u32) -> Result<usize, SvgError> {
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(|| SvgError::new("SVG filter buffer size overflow"))?;
    if len == 0 {
        return Err(SvgError::new("SVG filter buffer is empty"));
    }
    Ok(len)
}

/// Fallibly allocates an empty `Vec<u8>` with capacity for `len` bytes, rejecting sizes above
/// `isize::MAX`.
pub(crate) fn try_alloc_capacity(len: usize) -> Result<Vec<u8>, SvgError> {
    if len > isize::MAX as usize {
        return Err(SvgError::new("SVG filter buffer allocation failed"));
    }
    let mut v = Vec::new();
    if len > 0 {
        v.try_reserve_exact(len)
            .map_err(|_| SvgError::new("SVG filter buffer allocation failed"))?;
    }
    Ok(v)
}

/// Fallibly allocates a zero-filled `Vec<u8>` of `len` bytes, rejecting sizes above `isize::MAX`.
pub(crate) fn try_alloc_zeroed(len: usize) -> Result<Vec<u8>, SvgError> {
    let mut v = try_alloc_capacity(len)?;
    v.resize(len, 0);
    Ok(v)
}

/// Fallibly allocates a zero-filled `4 * w` `u32` row-sum accumulator for vertical box blur passes.
fn try_alloc_row_acc(w: usize) -> Result<Vec<u32>, SvgError> {
    let len = w
        .checked_mul(4)
        .ok_or_else(|| SvgError::new("SVG filter buffer size overflow"))?;
    if len
        .checked_mul(core::mem::size_of::<u32>())
        .is_none_or(|bytes| bytes > isize::MAX as usize)
    {
        return Err(SvgError::new("SVG filter buffer allocation failed"));
    }
    let mut v = Vec::new();
    if len > 0 {
        v.try_reserve_exact(len)
            .map_err(|_| SvgError::new("SVG filter buffer allocation failed"))?;
        v.resize(len, 0);
    }
    Ok(v)
}

/// Charges `4 * w * size_of::<u32>()` bytes against `budget` and fallibly allocates the vertical
/// row-sum accumulator. Returns `None` without retaining any budget charge if `budget` denies the
/// extra scratch (live or cumulative cap) or allocation fails, letting callers fall back to the
/// zero-extra-scratch column-major pass.
fn try_acquire_row_acc(w: usize, budget: &mut CompileBudget) -> Option<(Vec<u32>, u64)> {
    let acc_bytes = w
        .checked_mul(4 * core::mem::size_of::<u32>())
        .filter(|&bytes| bytes <= isize::MAX as usize)
        .and_then(|bytes| u64::try_from(bytes).ok())?;
    if budget.charge_bytes(acc_bytes).is_err() {
        return None;
    }
    match try_alloc_row_acc(w) {
        Ok(acc) => Some((acc, acc_bytes)),
        Err(_) => {
            budget.release_bytes(acc_bytes);
            None
        }
    }
}

/// Fallibly allocates a transparent `w x h` premultiplied RGBA8 `Pixmap`.
pub(crate) fn try_new_pixmap(w: u32, h: u32) -> Result<Pixmap, SvgError> {
    let data = try_alloc_zeroed(checked_rgba_len(w, h)?)?;
    Pixmap::from_premul_vec(w, h, data).ok_or_else(|| SvgError::new("SVG filter buffer is empty"))
}

/// Fallibly clones `src` into a freshly allocated `Vec<u8>`, rejecting sizes above `isize::MAX`.
pub(crate) fn try_clone_slice(src: &[u8]) -> Result<Vec<u8>, SvgError> {
    if src.len() > isize::MAX as usize {
        return Err(SvgError::new("SVG filter buffer allocation failed"));
    }
    let mut v = Vec::new();
    if !src.is_empty() {
        v.try_reserve_exact(src.len())
            .map_err(|_| SvgError::new("SVG filter buffer allocation failed"))?;
        v.extend_from_slice(src);
    }
    Ok(v)
}

/// Applies a 3-pass separable `O(W * H)` Gaussian blur approximation (W3C SVG 1.1 box-blur kernel)
/// to a premultiplied RGBA8 `Pixmap`, charging working buffers against `budget` before allocation.
///
/// On success returns the blurred `Pixmap`; the caller owns the returned pixmap's live byte charge
/// (`src.data().len() as u64`), while temporary scratch buffers are released before returning.
pub(crate) fn gaussian_blur(
    src: &Pixmap,
    std_x: f32,
    std_y: f32,
    budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    if !std_x.is_finite() || !std_y.is_finite() {
        return Err(SvgError::new("SVG blur stdDeviation is non-finite"));
    }
    let expected_len = checked_rgba_len(src.width(), src.height())?;
    if src.data().len() != expected_len {
        return Err(SvgError::new("SVG filter buffer size mismatch"));
    }
    let w = src.width() as usize;
    let h = src.height() as usize;
    let byte_len = expected_len as u64;
    // Charge output `buf` + scratch `tmp` upfront before allocation.
    budget.charge_bytes(byte_len)?;
    if let Err(e) = budget.charge_bytes(byte_len) {
        budget.release_bytes(byte_len);
        return Err(e);
    }

    let dx = if std_x > 0.0 && w > 1 {
        box_diameter(std_x).min(w.saturating_mul(2))
    } else {
        1
    };
    let dy = if std_y > 0.0 && h > 1 {
        box_diameter(std_y).min(h.saturating_mul(2))
    } else {
        1
    };

    if dx <= 1 && dy <= 1 {
        let buf = match try_clone_slice(src.data()) {
            Ok(v) => v,
            Err(e) => {
                budget.release_bytes(byte_len.saturating_mul(2));
                return Err(e);
            }
        };
        budget.release_bytes(byte_len);
        return Pixmap::from_premul_vec(src.width(), src.height(), buf).ok_or_else(|| {
            budget.release_bytes(byte_len);
            SvgError::new("SVG filter buffer size mismatch")
        });
    }

    let mut buf = match try_alloc_capacity(expected_len) {
        Ok(v) => v,
        Err(e) => {
            budget.release_bytes(byte_len.saturating_mul(2));
            return Err(e);
        }
    };
    let mut tmp = match try_alloc_capacity(expected_len) {
        Ok(v) => v,
        Err(e) => {
            drop(buf);
            budget.release_bytes(byte_len.saturating_mul(2));
            return Err(e);
        }
    };
    if dx > 1 {
        box_blur_3pass_h_from(src.data(), &mut buf, &mut tmp, w, h, dx);
    }
    if dy > 1 {
        let mut row_acc = try_acquire_row_acc(w, budget);
        let acc_slice = row_acc.as_mut().map(|(acc, _)| acc.as_mut_slice());
        if dx > 1 {
            box_blur_3pass_v(&mut buf, &mut tmp, acc_slice, w, h, dy);
        } else {
            box_blur_3pass_v_from(src.data(), &mut buf, &mut tmp, acc_slice, w, h, dy);
        }
        if let Some((acc, acc_bytes)) = row_acc {
            drop(acc);
            budget.release_bytes(acc_bytes);
        }
    }

    drop(tmp);
    budget.release_bytes(byte_len);
    Pixmap::from_premul_vec(src.width(), src.height(), buf).ok_or_else(|| {
        budget.release_bytes(byte_len);
        SvgError::new("SVG filter buffer size mismatch")
    })
}

/// Renders `feDropShadow`: offsets & blurs `src`'s alpha channel, tints with `color`, and composites
/// `src` on top. Charges working buffers upfront; caller owns the single returned pixmap's charge.
pub(crate) fn drop_shadow(
    src: &Pixmap,
    dx: f32,
    dy: f32,
    std_x: f32,
    std_y: f32,
    color: [u8; 4],
    budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    if !dx.is_finite() || !dy.is_finite() || !std_x.is_finite() || !std_y.is_finite() {
        return Err(SvgError::new("SVG drop-shadow parameter is non-finite"));
    }
    let w = src.width();
    let h = src.height();
    let expected_len = checked_rgba_len(w, h)?;
    if src.data().len() != expected_len {
        return Err(SvgError::new("SVG filter buffer size mismatch"));
    }
    let (Ok(wi), Ok(hi)) = (i32::try_from(w), i32::try_from(h)) else {
        return Err(SvgError::new("SVG filter buffer dimensions out of range"));
    };
    let byte_len = budget.charge_pixmap(w, h)?;
    let shadow_data = match try_alloc_zeroed(expected_len) {
        Ok(v) => v,
        Err(e) => {
            budget.release_bytes(byte_len);
            return Err(e);
        }
    };
    let Some(mut shadow) = Pixmap::from_premul_vec(w, h, shadow_data) else {
        budget.release_bytes(byte_len);
        return Err(SvgError::new("SVG filter buffer is empty"));
    };
    let ox = dx.round() as i32;
    let oy = dy.round() as i32;
    let tint = premul_rgba(color[0], color[1], color[2], color[3]);
    let y0 = oy.clamp(0, hi);
    let y1 = oy.saturating_add(hi).clamp(0, hi);
    let x0 = ox.clamp(0, wi);
    let x1 = ox.saturating_add(wi).clamp(0, wi);
    let wu = w as usize;
    let src_data = src.data();
    let dst_data = shadow.data_mut();

    for y in y0..y1 {
        let Some(sy) = y.checked_sub(oy) else {
            continue;
        };
        if sy < 0 || sy >= hi {
            continue;
        }
        for x in x0..x1 {
            let Some(sx) = x.checked_sub(ox) else {
                continue;
            };
            if sx < 0 || sx >= wi {
                continue;
            }
            let s_idx = ((sy as usize) * wu + (sx as usize)) * 4;
            let a = src_data[s_idx + 3];
            if a == 0 {
                continue;
            }
            let d_idx = ((y as usize) * wu + (x as usize)) * 4;
            let k = u16::from(a);
            dst_data[d_idx] = mul255(tint[0], k);
            dst_data[d_idx + 1] = mul255(tint[1], k);
            dst_data[d_idx + 2] = mul255(tint[2], k);
            dst_data[d_idx + 3] = mul255(tint[3], k);
        }
    }

    let mut out = if std_x > 0.0 || std_y > 0.0 {
        let res = gaussian_blur(&shadow, std_x, std_y, budget);
        drop(shadow);
        budget.release_bytes(byte_len);
        res?
    } else {
        shadow
    };
    out.composite_pixmap(src, 0, 0, 1.0, BlendMode::Normal);
    Ok(out)
}

fn box_diameter(std_dev: f32) -> usize {
    const FACTOR: f32 = 1.879_971_2; // 3 * sqrt(2*pi) / 4
    if !std_dev.is_finite() || std_dev <= 0.0 {
        return 1;
    }
    let d = (std_dev * FACTOR + 0.5).floor();
    if d.is_infinite() && d.is_sign_positive() {
        512
    } else if !d.is_finite() || d <= 1.0 {
        1
    } else {
        (d as usize).min(512)
    }
}

#[inline]
fn box_radii(d: usize) -> (usize, usize, usize, usize, usize, usize) {
    if d <= 1 {
        return (0, 0, 0, 0, 0, 0);
    }
    let half = d / 2;
    if d % 2 == 1 {
        (half, half, half, half, half, half)
    } else {
        (half, half - 1, half - 1, half, half, half)
    }
}

/// Q32 ceiling reciprocal `ceil(2^32 / k)`, exact for `v / k` over all `k in 1..=513` and
/// `v in 0..=k * 255 + k / 2` (since `v * (k - 1) < 2^27 < 2^32`).
#[inline(always)]
fn box_recip(k: u32) -> u64 {
    debug_assert!(k > 0);
    (1u64 << 32).div_ceil(u64::from(k))
}

#[inline(always)]
fn div_round_box(sum: u32, half_k: u32, recip: u64) -> u8 {
    ((u64::from(sum + half_k) * recip) >> 32).min(255) as u8
}

fn box_blur_3pass_h_from(
    src: &[u8],
    buf: &mut Vec<u8>,
    tmp: &mut Vec<u8>,
    w: usize,
    h: usize,
    d: usize,
) {
    let (l1, r1, l2, r2, l3, r3) = box_radii(d);
    box_pass_h(src, tmp, w, h, l1, r1);
    box_pass_h(tmp, buf, w, h, l2, r2);
    box_pass_h(buf, tmp, w, h, l3, r3);
    core::mem::swap(buf, tmp);
}

fn box_blur_3pass_v(
    buf: &mut Vec<u8>,
    tmp: &mut Vec<u8>,
    acc: Option<&mut [u32]>,
    w: usize,
    h: usize,
    d: usize,
) {
    let (t1, b1, t2, b2, t3, b3) = box_radii(d);
    if let Some(acc) = acc {
        box_pass_v(buf, tmp, acc, w, h, t1, b1);
        box_pass_v(tmp, buf, acc, w, h, t2, b2);
        box_pass_v(buf, tmp, acc, w, h, t3, b3);
    } else {
        box_pass_v_col(buf, tmp, w, h, t1, b1);
        box_pass_v_col(tmp, buf, w, h, t2, b2);
        box_pass_v_col(buf, tmp, w, h, t3, b3);
    }
    core::mem::swap(buf, tmp);
}

fn box_blur_3pass_v_from(
    src: &[u8],
    buf: &mut Vec<u8>,
    tmp: &mut Vec<u8>,
    acc: Option<&mut [u32]>,
    w: usize,
    h: usize,
    d: usize,
) {
    let (t1, b1, t2, b2, t3, b3) = box_radii(d);
    if let Some(acc) = acc {
        box_pass_v(src, tmp, acc, w, h, t1, b1);
        box_pass_v(tmp, buf, acc, w, h, t2, b2);
        box_pass_v(buf, tmp, acc, w, h, t3, b3);
    } else {
        box_pass_v_col(src, tmp, w, h, t1, b1);
        box_pass_v_col(tmp, buf, w, h, t2, b2);
        box_pass_v_col(buf, tmp, w, h, t3, b3);
    }
    core::mem::swap(buf, tmp);
}

fn box_pass_h(src: &[u8], dst: &mut Vec<u8>, w: usize, h: usize, left: usize, right: usize) {
    dst.clear();
    if w == 0 || h == 0 {
        return;
    }
    let k = (left + right + 1) as u32;
    let half_k = k / 2;
    let recip = box_recip(k);
    let stride = w * 4;
    let init_end = right.saturating_add(1).min(w);

    for y in 0..h {
        let row = &src[y * stride..][..stride];
        let mut sum = [0u32; 4];
        for px in row[..init_end * 4].chunks_exact(4) {
            sum[0] += u32::from(px[0]);
            sum[1] += u32::from(px[1]);
            sum[2] += u32::from(px[2]);
            sum[3] += u32::from(px[3]);
        }
        for x in 0..w {
            dst.extend_from_slice(&[
                div_round_box(sum[0], half_k, recip),
                div_round_box(sum[1], half_k, recip),
                div_round_box(sum[2], half_k, recip),
                div_round_box(sum[3], half_k, recip),
            ]);
            if let Some(rx) = x.checked_sub(left) {
                let px = &row[rx * 4..][..4];
                sum[0] -= u32::from(px[0]);
                sum[1] -= u32::from(px[1]);
                sum[2] -= u32::from(px[2]);
                sum[3] -= u32::from(px[3]);
            }
            if let Some(ax) = x.checked_add(right).and_then(|v| v.checked_add(1)) {
                if ax < w {
                    let px = &row[ax * 4..][..4];
                    sum[0] += u32::from(px[0]);
                    sum[1] += u32::from(px[1]);
                    sum[2] += u32::from(px[2]);
                    sum[3] += u32::from(px[3]);
                }
            }
        }
    }
}

/// Row-major sliding-window vertical box pass with zero-padded (transparent) edges, reusing `acc`
/// (`4 * w` `u32` channel sums) to stream sequentially through `src` and `dst`.
fn box_pass_v(
    src: &[u8],
    dst: &mut Vec<u8>,
    acc: &mut [u32],
    w: usize,
    h: usize,
    top: usize,
    bottom: usize,
) {
    dst.clear();
    if w == 0 || h == 0 {
        return;
    }
    let k = (top + bottom + 1) as u32;
    let half_k = k / 2;
    let recip = box_recip(k);
    let stride = w * 4;
    let acc = &mut acc[..stride];
    acc.fill(0);

    let init_end = bottom.saturating_add(1).min(h);
    for dy in 0..init_end {
        let row = &src[dy * stride..][..stride];
        for (sum, &px) in acc.iter_mut().zip(row) {
            *sum += u32::from(px);
        }
    }

    for y in 0..h {
        let remove = y.checked_sub(top);
        let add = y
            .checked_add(bottom)
            .and_then(|v| v.checked_add(1))
            .filter(|&ay| ay < h);
        match (remove, add) {
            (Some(ry), Some(ay)) => {
                let rem_row = &src[ry * stride..][..stride];
                let add_row = &src[ay * stride..][..stride];
                dst.extend(
                    acc.iter_mut()
                        .zip(add_row)
                        .zip(rem_row)
                        .map(|((sum, &a), &r)| {
                            let s = *sum;
                            *sum = s + u32::from(a) - u32::from(r);
                            div_round_box(s, half_k, recip)
                        }),
                );
            }
            (Some(ry), None) => {
                let rem_row = &src[ry * stride..][..stride];
                dst.extend(acc.iter_mut().zip(rem_row).map(|(sum, &r)| {
                    let s = *sum;
                    *sum = s - u32::from(r);
                    div_round_box(s, half_k, recip)
                }));
            }
            (None, Some(ay)) => {
                let add_row = &src[ay * stride..][..stride];
                dst.extend(acc.iter_mut().zip(add_row).map(|(sum, &a)| {
                    let s = *sum;
                    *sum = s + u32::from(a);
                    div_round_box(s, half_k, recip)
                }));
            }
            (None, None) => {
                dst.extend(acc.iter().map(|&s| div_round_box(s, half_k, recip)));
            }
        }
    }
}

/// Zero-extra-scratch column-major vertical box pass fallback (zero-padded edges, exact Q32
/// reciprocal division), used when `CompileBudget` denies the `4 * w` `u32` row-sum accumulator.
fn box_pass_v_col(
    src: &[u8],
    dst: &mut Vec<u8>,
    w: usize,
    h: usize,
    top: usize,
    bottom: usize,
) {
    if w == 0 || h == 0 {
        dst.clear();
        return;
    }
    let stride = w * 4;
    dst.resize(stride * h, 0);
    let k = (top + bottom + 1) as u32;
    let half_k = k / 2;
    let recip = box_recip(k);
    let init_end = bottom.saturating_add(1).min(h);

    for x in 0..w {
        let col = x * 4;
        let mut sum = [0u32; 4];
        for dy in 0..init_end {
            let px = &src[dy * stride + col..][..4];
            sum[0] += u32::from(px[0]);
            sum[1] += u32::from(px[1]);
            sum[2] += u32::from(px[2]);
            sum[3] += u32::from(px[3]);
        }
        for y in 0..h {
            let out = &mut dst[y * stride + col..][..4];
            out[0] = div_round_box(sum[0], half_k, recip);
            out[1] = div_round_box(sum[1], half_k, recip);
            out[2] = div_round_box(sum[2], half_k, recip);
            out[3] = div_round_box(sum[3], half_k, recip);
            if let Some(ry) = y.checked_sub(top) {
                let px = &src[ry * stride + col..][..4];
                sum[0] -= u32::from(px[0]);
                sum[1] -= u32::from(px[1]);
                sum[2] -= u32::from(px[2]);
                sum[3] -= u32::from(px[3]);
            }
            if let Some(ay) = y.checked_add(bottom).and_then(|v| v.checked_add(1)) {
                if ay < h {
                    let px = &src[ay * stride + col..][..4];
                    sum[0] += u32::from(px[0]);
                    sum[1] += u32::from(px[1]);
                    sum[2] += u32::from(px[2]);
                    sum[3] += u32::from(px[3]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next_u8(state: &mut u64) -> u8 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        (x >> 24) as u8
    }

    fn make_pattern(w: usize, h: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        (0..w * h * 4).map(|_| next_u8(&mut state)).collect()
    }

    fn ref_box_pass_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, left: usize, right: usize) {
        let k = (left + right + 1) as u32;
        let half_k = k / 2;
        let wi = w as isize;
        let li = left as isize;
        let ri = right as isize;
        for y in 0..h {
            let row = y * w * 4;
            let mut sum = [0u32; 4];
            for dx in -li..=ri {
                if dx >= 0 && dx < wi {
                    let idx = row + (dx as usize) * 4;
                    for c in 0..4 {
                        sum[c] += u32::from(src[idx + c]);
                    }
                }
            }
            for x in 0..w {
                let out_idx = row + x * 4;
                for c in 0..4 {
                    dst[out_idx + c] = ((sum[c] + half_k) / k).min(255) as u8;
                }
                let remove_x = x as isize - li;
                if remove_x >= 0 && remove_x < wi {
                    let idx = row + (remove_x as usize) * 4;
                    for c in 0..4 {
                        sum[c] -= u32::from(src[idx + c]);
                    }
                }
                let add_x = x as isize + ri + 1;
                if add_x >= 0 && add_x < wi {
                    let idx = row + (add_x as usize) * 4;
                    for c in 0..4 {
                        sum[c] += u32::from(src[idx + c]);
                    }
                }
            }
        }
    }

    fn ref_box_pass_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, top: usize, bottom: usize) {
        let k = (top + bottom + 1) as u32;
        let half_k = k / 2;
        let hi = h as isize;
        let ti = top as isize;
        let bi = bottom as isize;
        let stride = w * 4;
        for x in 0..w {
            let col = x * 4;
            let mut sum = [0u32; 4];
            for dy in -ti..=bi {
                if dy >= 0 && dy < hi {
                    let idx = (dy as usize) * stride + col;
                    for c in 0..4 {
                        sum[c] += u32::from(src[idx + c]);
                    }
                }
            }
            for y in 0..h {
                let out_idx = y * stride + col;
                for c in 0..4 {
                    dst[out_idx + c] = ((sum[c] + half_k) / k).min(255) as u8;
                }
                let remove_y = y as isize - ti;
                if remove_y >= 0 && remove_y < hi {
                    let idx = (remove_y as usize) * stride + col;
                    for c in 0..4 {
                        sum[c] -= u32::from(src[idx + c]);
                    }
                }
                let add_y = y as isize + bi + 1;
                if add_y >= 0 && add_y < hi {
                    let idx = (add_y as usize) * stride + col;
                    for c in 0..4 {
                        sum[c] += u32::from(src[idx + c]);
                    }
                }
            }
        }
    }

    fn ref_gaussian_blur(src: &[u8], w: usize, h: usize, std_x: f32, std_y: f32) -> Vec<u8> {
        let mut buf = src.to_vec();
        let mut tmp = vec![0u8; src.len()];
        if std_x > 0.0 && w > 1 {
            let d = box_diameter(std_x).min(w.saturating_mul(2));
            if d > 1 {
                let (l1, r1, l2, r2, l3, r3) = box_radii(d);
                ref_box_pass_h(&buf, &mut tmp, w, h, l1, r1);
                ref_box_pass_h(&tmp, &mut buf, w, h, l2, r2);
                ref_box_pass_h(&buf, &mut tmp, w, h, l3, r3);
                buf.copy_from_slice(&tmp);
            }
        }
        if std_y > 0.0 && h > 1 {
            let d = box_diameter(std_y).min(h.saturating_mul(2));
            if d > 1 {
                let (t1, b1, t2, b2, t3, b3) = box_radii(d);
                ref_box_pass_v(&buf, &mut tmp, w, h, t1, b1);
                ref_box_pass_v(&tmp, &mut buf, w, h, t2, b2);
                ref_box_pass_v(&buf, &mut tmp, w, h, t3, b3);
                buf.copy_from_slice(&tmp);
            }
        }
        buf
    }

    #[test]
    fn box_recip_is_exact_across_all_kernels_and_sums() {
        assert_eq!(box_diameter(f32::MAX), 512);
        assert_eq!(box_radii(0), (0, 0, 0, 0, 0, 0));
        assert_eq!(box_radii(1), (0, 0, 0, 0, 0, 0));
        assert_eq!(box_radii(2), (1, 0, 0, 1, 1, 1));
        assert_eq!(box_radii(3), (1, 1, 1, 1, 1, 1));
        assert_eq!(box_radii(4), (2, 1, 1, 2, 2, 2));
        assert_eq!(box_radii(5), (2, 2, 2, 2, 2, 2));
        assert_eq!(box_radii(512), (256, 255, 255, 256, 256, 256));
        let (_, _, _, _, l3, r3) = box_radii(512);
        assert_eq!(l3 + r3 + 1, 513);

        for k in 1..=513u32 {
            let recip = box_recip(k);
            let half_k = k / 2;
            let max_v = k * 255 + half_k;
            let mut q = 0u64;
            let mut rem = 0u32;
            for v in 0..=max_v {
                assert_eq!((u64::from(v) * recip) >> 32, q, "mismatch for k={k}, v={v}");
                rem += 1;
                if rem == k {
                    rem = 0;
                    q += 1;
                }
            }
            for sum in [0, k - half_k - 1, k - half_k, k * 255 - 1, k * 255] {
                assert_eq!(
                    div_round_box(sum, half_k, recip),
                    ((sum + half_k) / k).min(255) as u8,
                    "div_round_box mismatch for k={k}, sum={sum}"
                );
            }
        }
    }

    #[test]
    fn box_passes_and_allocators_match_reference_and_guard_bounds() {
        assert!(try_alloc_capacity(0).unwrap().is_empty());
        let cap = try_alloc_capacity(16).unwrap();
        assert!(cap.is_empty() && cap.capacity() >= 16);
        assert!(try_alloc_capacity(isize::MAX as usize + 1).is_err());
        assert!(try_alloc_capacity(usize::MAX).is_err());
        assert!(try_alloc_row_acc(0).unwrap().is_empty());
        assert_eq!(try_alloc_row_acc(4).unwrap().len(), 16);
        assert!(try_alloc_row_acc(isize::MAX as usize / 4).is_err());
        assert!(try_alloc_row_acc(isize::MAX as usize / 16 + 1).is_err());
        assert!(try_alloc_row_acc(usize::MAX).is_err());

        for (w, h) in [(0, 0), (0, 4), (4, 0)] {
            let mut dst = vec![0xAA; 12];
            box_pass_h(&[], &mut dst, w, h, 0, 0);
            assert!(dst.is_empty());
            let mut dst_v = vec![0xAA; 12];
            let mut acc = vec![99u32; w * 4];
            box_pass_v(&[], &mut dst_v, &mut acc, w, h, 0, 0);
            assert!(dst_v.is_empty());
            let mut dst_col = vec![0xAA; 12];
            box_pass_v_col(&[], &mut dst_col, w, h, 0, 0);
            assert!(dst_col.is_empty());
        }

        let mut dst_h = Vec::new();
        let mut dst_v = Vec::new();
        let mut ref_dst = Vec::new();
        let mut acc = Vec::new();
        for w in 1..=12 {
            acc.resize(w * 4, 0);
            for h in 1..=12 {
                let src = make_pattern(w, h, (w as u64) * 131 + (h as u64) * 17);
                ref_dst.resize(src.len(), 0);
                for d in [0, 1, 2, 3, 4, 5, 12, 13, 20] {
                    let (a1, b1, a2, b2, a3, b3) = box_radii(d);
                    for (lo, hi) in [(a1, b1), (a2, b2), (a3, b3)] {
                        dst_h.clear();
                        dst_h.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
                        ref_dst.fill(0x55);
                        box_pass_h(&src, &mut dst_h, w, h, lo, hi);
                        ref_box_pass_h(&src, &mut ref_dst, w, h, lo, hi);
                        assert_eq!(dst_h, ref_dst, "box_pass_h mismatch w={w} h={h} d={d} ({lo},{hi})");

                        dst_v.clear();
                        dst_v.extend_from_slice(&[0xDD, 0xEE]);
                        acc.fill(0xDEAD_BEEF);
                        ref_dst.fill(0x55);
                        box_pass_v(&src, &mut dst_v, &mut acc, w, h, lo, hi);
                        ref_box_pass_v(&src, &mut ref_dst, w, h, lo, hi);
                        assert_eq!(dst_v, ref_dst, "box_pass_v mismatch w={w} h={h} d={d} ({lo},{hi})");

                        dst_v.fill(0xCC);
                        dst_v.push(0xEE);
                        box_pass_v_col(&src, &mut dst_v, w, h, lo, hi);
                        assert_eq!(dst_v, ref_dst, "box_pass_v_col mismatch w={w} h={h} d={d} ({lo},{hi})");
                    }
                }
            }
        }
    }

    #[test]
    fn gaussian_blur_matches_reference_for_asymmetric_sigmas() {
        let mut budget = CompileBudget::root();
        let sigmas = [
            (0.0, 0.0),
            (0.0, 1.5),
            (1.5, 0.0),
            (0.5, 2.0),
            (1.0, 1.0),
            (1.2, 3.7),
            (4.0, 0.8),
            (10.0, 2.5),
        ];
        for w in 1..=12usize {
            for h in 1..=12usize {
                let raw = make_pattern(w, h, (w as u64) * 997 + (h as u64) * 31);
                let pm = Pixmap::from_premul_vec(w as u32, h as u32, raw.clone()).unwrap();
                let plane = raw.len() as u64;
                for (sx, sy) in sigmas {
                    let expected = ref_gaussian_blur(&raw, w, h, sx, sy);
                    let actual = gaussian_blur(&pm, sx, sy, &mut budget).unwrap();
                    assert_eq!(
                        actual.data(),
                        expected.as_slice(),
                        "gaussian_blur mismatch w={w} h={h} sigma=({sx},{sy})"
                    );
                    assert_eq!(budget.live_alloc_bytes, plane);
                    budget.release_bytes(plane);
                    assert_eq!(budget.live_alloc_bytes, 0);
                    budget.alloc_bytes_used = 0;
                    budget.peak_alloc_bytes = 0;
                }
            }
        }
    }

    #[test]
    fn gaussian_blur_charges_row_acc_and_falls_back_under_tight_budget() {
        let mut overflow_budget = CompileBudget::root();
        assert!(try_acquire_row_acc(usize::MAX, &mut overflow_budget).is_none());
        assert!(try_acquire_row_acc(isize::MAX as usize / 16 + 1, &mut overflow_budget).is_none());
        assert_eq!(
            (overflow_budget.live_alloc_bytes, overflow_budget.peak_alloc_bytes, overflow_budget.alloc_bytes_used),
            (0, 0, 0)
        );

        for (w, h) in [(1, 8), (4, 4), (7, 5), (12, 2)] {
            let raw = make_pattern(w, h, (w as u64) * 53 + (h as u64) * 29);
            let pm = Pixmap::from_premul_vec(w as u32, h as u32, raw.clone()).unwrap();
            let plane = raw.len() as u64;
            let acc_bytes = (w * 16) as u64;

            for (sx, sy) in [(0.0, 2.5), (1.8, 2.5), (2.2, 0.0)] {
                let expected = ref_gaussian_blur(&raw, w, h, sx, sy);

                // Generous budget: row-major vertical pass charges and releases `acc_bytes`.
                let mut generous = CompileBudget::root();
                let fast = gaussian_blur(&pm, sx, sy, &mut generous).unwrap();
                assert_eq!(fast.data(), expected.as_slice());
                let want_extra = if sy > 0.0 && h > 1 { acc_bytes } else { 0 };
                assert_eq!(generous.live_alloc_bytes, plane);
                assert_eq!(generous.peak_alloc_bytes, plane * 2 + want_extra);
                assert_eq!(generous.alloc_bytes_used, plane * 2 + want_extra);
                generous.release_bytes(plane);
                assert_eq!(generous.live_alloc_bytes, 0);

                // Tight live cap (`2 * plane`): falls back to zero-extra-scratch column-major pass.
                let mut tight_live = CompileBudget::root();
                tight_live.max_alloc_bytes = plane * 2;
                let fallback_live = gaussian_blur(&pm, sx, sy, &mut tight_live).unwrap();
                assert_eq!(fallback_live.data(), expected.as_slice());
                assert_eq!(tight_live.live_alloc_bytes, plane);
                assert_eq!(tight_live.peak_alloc_bytes, plane * 2);
                assert_eq!(tight_live.alloc_bytes_used, plane * 2);
                tight_live.release_bytes(plane);
                assert_eq!(tight_live.live_alloc_bytes, 0);

                // Tight cumulative churn cap (room for `2 * plane` only): also falls back cleanly.
                let mut tight_churn = CompileBudget::root();
                tight_churn.max_alloc_bytes = plane * 4 + acc_bytes;
                let churn_cap = tight_churn.max_alloc_bytes * 4;
                tight_churn.alloc_bytes_used = churn_cap - plane * 2;
                let fallback_churn = gaussian_blur(&pm, sx, sy, &mut tight_churn).unwrap();
                assert_eq!(fallback_churn.data(), expected.as_slice());
                assert_eq!(tight_churn.live_alloc_bytes, plane);
                assert_eq!(tight_churn.peak_alloc_bytes, plane * 2);
                assert_eq!(tight_churn.alloc_bytes_used, churn_cap);
                tight_churn.release_bytes(plane);
                assert_eq!(tight_churn.live_alloc_bytes, 0);
            }
        }
    }
}
