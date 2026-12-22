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
    gaussian_blur_inner(src, std_x, std_y, true, budget)
}

pub(super) fn gaussian_blur_no_acc(
    src: &Pixmap,
    std_x: f32,
    std_y: f32,
    budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    gaussian_blur_inner(src, std_x, std_y, false, budget)
}

fn gaussian_blur_inner(
    src: &Pixmap, std_x: f32, std_y: f32, allow_row_acc: bool, budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    let expected_len = validate_blur(src, std_x, std_y)?;
    let (width, height) = (src.width(), src.height());
    let (w, h) = (width as usize, height as usize);
    let byte_len = expected_len as u64;
    // Charge output `buf` + scratch `tmp` upfront before allocation.
    budget.charge_bytes(byte_len)?;
    if let Err(e) = budget.charge_bytes(byte_len) {
        budget.release_bytes(byte_len);
        return Err(e);
    }
    let (dx, dy) = (blur_diameter(std_x, w), blur_diameter(std_y, h));
    if dx <= 1 && dy <= 1 {
        let buf = match try_clone_slice(src.data()) {
            Ok(v) => v,
            Err(e) => {
                budget.release_bytes(byte_len.saturating_mul(2));
                return Err(e);
            }
        };
        return finish_blur(width, height, buf, Vec::new(), byte_len, budget);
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
    run_box_blur(Some(src.data()), &mut buf, &mut tmp, (w, h), (dx, dy), allow_row_acc, budget);
    finish_blur(width, height, buf, tmp, byte_len, budget)
}

/// Applies the 3-pass separable box blur in place on an owned `Pixmap` whose plane is already
/// charged in `budget`, charging and allocating at most one extra scratch plane (`tmp`).
///
/// Releases `tmp` (if allocated) on `Ok`, leaving the surviving plane's charge with the caller; on
/// `Err`, drops `src` (and `tmp` if allocated) and releases `src`'s charge so nothing leaks.
pub(super) fn gaussian_blur_owned(
    src: Pixmap, std_x: f32, std_y: f32, budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    gaussian_blur_owned_inner(src, std_x, std_y, true, budget)
}

pub(super) fn gaussian_blur_owned_no_acc(
    src: Pixmap, std_x: f32, std_y: f32, budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    gaussian_blur_owned_inner(src, std_x, std_y, false, budget)
}

fn gaussian_blur_owned_inner(
    src: Pixmap, std_x: f32, std_y: f32, allow_row_acc: bool, budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    let owned_len = src.data().len() as u64;
    let expected_len = match validate_blur(&src, std_x, std_y) {
        Ok(len) => len,
        Err(e) => return Err(fail_owned(src, owned_len, budget, e)),
    };
    let (width, height) = (src.width(), src.height());
    let (w, h) = (width as usize, height as usize);
    let (dx, dy) = (blur_diameter(std_x, w), blur_diameter(std_y, h));
    if dx <= 1 && dy <= 1 {
        return Ok(src);
    }
    let byte_len = expected_len as u64;
    if let Err(e) = budget.charge_bytes(byte_len) {
        return Err(fail_owned(src, byte_len, budget, e));
    }
    let mut tmp = match try_alloc_capacity(expected_len) {
        Ok(v) => v,
        Err(e) => return Err(fail_owned(src, byte_len.saturating_mul(2), budget, e)),
    };
    let mut buf = src.into_data();
    run_box_blur(None, &mut buf, &mut tmp, (w, h), (dx, dy), allow_row_acc, budget);
    finish_blur(width, height, buf, tmp, byte_len, budget)
}

fn fail_owned(src: Pixmap, bytes: u64, budget: &mut CompileBudget, err: SvgError) -> SvgError {
    drop(src);
    budget.release_bytes(bytes);
    err
}

fn finish_blur(
    w: u32, h: u32, buf: Vec<u8>, tmp: Vec<u8>, byte_len: u64, budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    drop(tmp);
    budget.release_bytes(byte_len);
    Pixmap::from_premul_vec(w, h, buf).ok_or_else(|| {
        budget.release_bytes(byte_len);
        SvgError::new("SVG filter buffer size mismatch")
    })
}

fn validate_blur(src: &Pixmap, std_x: f32, std_y: f32) -> Result<usize, SvgError> {
    if !std_x.is_finite() || !std_y.is_finite() {
        return Err(SvgError::new("SVG blur stdDeviation is non-finite"));
    }
    let expected_len = checked_rgba_len(src.width(), src.height())?;
    if src.data().len() != expected_len {
        return Err(SvgError::new("SVG filter buffer size mismatch"));
    }
    Ok(expected_len)
}

#[inline]
pub(super) fn blur_diameters(std_x: f32, std_y: f32, w: u32, h: u32) -> (usize, usize) {
    (blur_diameter(std_x, w as usize), blur_diameter(std_y, h as usize))
}

#[inline]
fn blur_diameter(std_dev: f32, extent: usize) -> usize {
    if std_dev <= 0.0 || extent <= 1 {
        return 1;
    }
    box_diameter(std_dev).min(extent.saturating_mul(2))
}

fn run_box_blur(
    src: Option<&[u8]>, buf: &mut Vec<u8>, tmp: &mut Vec<u8>,
    dims: (usize, usize), diameters: (usize, usize), allow_row_acc: bool, budget: &mut CompileBudget,
) {
    let ((w, h), (dx, dy)) = (dims, diameters);
    let band = if dx > 1 {
        box_blur_3pass_h(src, buf, tmp, w, h, dx)
    } else if let Some(s) = src {
        active_y_band(s, w * 4, h)
    } else {
        active_y_band(buf, w * 4, h)
    };
    if dy > 1 {
        // Skip the optional `16 * w`-byte accumulator when `h < 4` (`16 * w > 4 * w * h`), so a
        // saved plane cannot let an oversized accumulator fit and exceed the prior peak or
        // cumulative budget (and `<= 3`-row column-major passes avoid extra scratch).
        let mut row_acc = if allow_row_acc && h >= 4 {
            try_acquire_row_acc(w, budget)
        } else {
            None
        };
        let acc = row_acc.as_mut().map(|(a, _)| a.as_mut_slice());
        let v_src = if dx > 1 { None } else { src };
        box_blur_3pass_v(v_src, buf, tmp, acc, dims, dy, band);
        if let Some((a, acc_bytes)) = row_acc {
            drop(a);
            budget.release_bytes(acc_bytes);
        }
    }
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
    drop_shadow_inner(src, [dx, dy], [std_x, std_y], color, true, budget)
}

pub(super) fn drop_shadow_no_acc(
    src: &Pixmap, offset: [f32; 2], sigma: [f32; 2], color: [u8; 4], budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    drop_shadow_inner(src, offset, sigma, color, false, budget)
}

fn drop_shadow_inner(
    src: &Pixmap, offset: [f32; 2], sigma: [f32; 2], color: [u8; 4], allow_row_acc: bool,
    budget: &mut CompileBudget,
) -> Result<Pixmap, SvgError> {
    let ([dx, dy], [std_x, std_y]) = (offset, sigma);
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
    let (wi, hi) = (i64::from(wi), i64::from(hi));
    let ox = i64::from(dx.round() as i32);
    let oy = i64::from(dy.round() as i32);
    let dst_y0 = oy.clamp(0, hi) as usize;
    let dst_y1 = (oy + hi).clamp(0, hi) as usize;
    let dst_x0 = ox.clamp(0, wi) as usize;
    let dst_x1 = (ox + wi).clamp(0, wi) as usize;
    if dst_x0 < dst_x1 && dst_y0 < dst_y1 {
        let tint = premul_rgba(color[0], color[1], color[2], color[3]);
        let src_x0 = (dst_x0 as i64 - ox) as usize;
        let src_y0 = (dst_y0 as i64 - oy) as usize;
        let row_bytes = (dst_x1 - dst_x0) * 4;
        let stride = (w as usize) * 4;
        let src_data = src.data();
        let dst_data = shadow.data_mut();
        for row in 0..(dst_y1 - dst_y0) {
            let s_off = (src_y0 + row) * stride + src_x0 * 4;
            let d_off = (dst_y0 + row) * stride + dst_x0 * 4;
            for (dst_px, src_px) in dst_data[d_off..d_off + row_bytes]
                .chunks_exact_mut(4)
                .zip(src_data[s_off..s_off + row_bytes].chunks_exact(4))
            {
                let a = src_px[3];
                if a == 0 {
                    continue;
                }
                let k = u16::from(a);
                dst_px[0] = mul255(tint[0], k);
                dst_px[1] = mul255(tint[1], k);
                dst_px[2] = mul255(tint[2], k);
                dst_px[3] = mul255(tint[3], k);
            }
        }
    }

    let mut out = if std_x > 0.0 || std_y > 0.0 {
        gaussian_blur_owned_inner(shadow, std_x, std_y, allow_row_acc, budget)?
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

#[inline]
fn is_row_zero(row: &[u8]) -> bool {
    let mut chunks = row.chunks_exact(8);
    chunks.by_ref().all(|c| c == [0u8; 8]) && chunks.remainder().iter().all(|&b| b == 0)
}

fn active_y_band(src: &[u8], stride: usize, h: usize) -> (usize, usize) {
    let row_nz = |y: usize| !is_row_zero(&src[y * stride..][..stride]);
    let Some(y0) = (0..h).find(|&y| row_nz(y)) else {
        return (0, 0);
    };
    (y0, (y0 + 1..h).rev().find(|&y| row_nz(y)).map_or(y0 + 1, |y| y + 1))
}

/// Resizes `dst` to `w * h * 4` bytes, zeroes stale rows outside `[y0 - dilate.1 .. y1 + dilate.0]`
/// clamped to `0..h` (row `y` reads `[y - top ..= y + bottom]` with zero padding), and returns
/// `(y0, y1, vy0, vy1, half_k, recip, was_empty)` or `None` when the output is empty/all-zero.
fn setup_pass(
    dst: &mut Vec<u8>, w: usize, h: usize, dilate: (usize, usize), radii: (usize, usize),
    band: (usize, usize),
) -> Option<(usize, usize, usize, usize, u32, u64, bool)> {
    if w == 0 || h == 0 {
        dst.clear();
        return None;
    }
    let stride = w * 4;
    let clean = dst.is_empty();
    dst.resize(stride * h, 0);
    let (y0, y1) = (band.0.min(h), band.1.min(h));
    if y0 >= y1 {
        if !clean { dst.fill(0); }
        return None;
    }
    let (vy0, vy1) = (y0.saturating_sub(dilate.1), y1.saturating_add(dilate.0).min(h));
    if !clean {
        dst[..vy0 * stride].fill(0);
        dst[vy1 * stride..].fill(0);
    }
    let k = (radii.0 + radii.1 + 1) as u32;
    Some((y0, y1, vy0, vy1, k / 2, box_recip(k), clean))
}

fn box_blur_3pass_h(
    src: Option<&[u8]>, buf: &mut Vec<u8>, tmp: &mut Vec<u8>, w: usize, h: usize, d: usize,
) -> (usize, usize) {
    let (l1, r1, l2, r2, l3, r3) = box_radii(d);
    let band = match src {
        Some(s) => box_pass_h(s, tmp, w, h, (l1, r1), (0, h)),
        None => box_pass_h(buf, tmp, w, h, (l1, r1), (0, h)),
    };
    if band.0 >= band.1 {
        core::mem::swap(buf, tmp);
        return (0, 0);
    }
    let band = box_pass_h(tmp, buf, w, h, (l2, r2), band);
    if band.0 >= band.1 {
        return (0, 0);
    }
    let band = box_pass_h(buf, tmp, w, h, (l3, r3), band);
    core::mem::swap(buf, tmp);
    band
}

fn box_blur_3pass_v(
    src: Option<&[u8]>, buf: &mut Vec<u8>, tmp: &mut Vec<u8>,
    acc: Option<&mut [u32]>, dims: (usize, usize), d: usize, band: (usize, usize),
) {
    let ((w, h), (y0, y1)) = (dims, (band.0.min(dims.1), band.1.min(dims.1)));
    if y0 >= y1 {
        if src.is_some() {
            let clean = buf.is_empty();
            buf.resize(w * 4 * h, 0);
            if !clean { buf.fill(0); }
        }
        return;
    }
    let (t1, b1, t2, b2, t3, b3) = box_radii(d);
    if let Some(acc) = acc {
        let band = match src {
            Some(s) => box_pass_v(s, tmp, acc, w, h, (t1, b1), (y0, y1)),
            None => box_pass_v(buf, tmp, acc, w, h, (t1, b1), (y0, y1)),
        };
        let band = box_pass_v(tmp, buf, acc, w, h, (t2, b2), band);
        box_pass_v(buf, tmp, acc, w, h, (t3, b3), band);
    } else {
        let band = match src {
            Some(s) => box_pass_v_col(s, tmp, w, h, (t1, b1), (y0, y1)),
            None => box_pass_v_col(buf, tmp, w, h, (t1, b1), (y0, y1)),
        };
        let band = box_pass_v_col(tmp, buf, w, h, (t2, b2), band);
        box_pass_v_col(buf, tmp, w, h, (t3, b3), band);
    }
    core::mem::swap(buf, tmp);
}

fn box_pass_h(
    src: &[u8], dst: &mut Vec<u8>, w: usize, h: usize, radii: (usize, usize), band: (usize, usize),
) -> (usize, usize) {
    let Some((y0, y1, _, _, half_k, recip, clean)) = setup_pass(dst, w, h, (0, 0), radii, band)
    else {
        return (0, 0);
    };
    let ((left, right), stride) = (radii, w * 4);
    let init_end = right.saturating_add(1).min(w);
    let (mut nz_y0, mut nz_y1) = (y1, y0);
    for (offset, dst_row) in dst[y0 * stride..y1 * stride].chunks_exact_mut(stride).enumerate() {
        let y = y0 + offset;
        let row = &src[y * stride..][..stride];
        if is_row_zero(row) {
            if !clean { dst_row.fill(0); }
            continue;
        }
        nz_y0 = nz_y0.min(y);
        nz_y1 = y + 1;
        let mut sum = [0u32; 4];
        for px in row[..init_end * 4].chunks_exact(4) {
            for c in 0..4 {
                sum[c] += u32::from(px[c]);
            }
        }
        for (x, out) in dst_row.chunks_exact_mut(4).enumerate() {
            for c in 0..4 {
                out[c] = div_round_box(sum[c], half_k, recip);
            }
            if let Some(rx) = x.checked_sub(left) {
                let px = &row[rx * 4..][..4];
                for c in 0..4 {
                    sum[c] -= u32::from(px[c]);
                }
            }
            if let Some(ax) = x.checked_add(right).and_then(|v| v.checked_add(1)) {
                if ax < w {
                    let px = &row[ax * 4..][..4];
                    for c in 0..4 {
                        sum[c] += u32::from(px[c]);
                    }
                }
            }
        }
    }
    if nz_y0 >= nz_y1 { (0, 0) } else { (nz_y0, nz_y1) }
}

/// Row-major sliding-window vertical box pass with zero-padded (transparent) edges, reusing `acc`
/// (`4 * w` `u32` channel sums) and skipping rows outside the dilated active `band`.
fn box_pass_v(
    src: &[u8], dst: &mut Vec<u8>, acc: &mut [u32],
    w: usize, h: usize, radii: (usize, usize), band: (usize, usize),
) -> (usize, usize) {
    let Some((y0, y1, vy0, vy1, half_k, recip, _)) = setup_pass(dst, w, h, radii, radii, band)
    else {
        return (0, 0);
    };
    let ((top, bottom), stride) = (radii, w * 4);
    let acc = &mut acc[..stride];
    acc.fill(0);
    let init_start = vy0.saturating_sub(top).max(y0);
    let init_end = vy0.saturating_add(bottom).saturating_add(1).min(y1);
    for dy in init_start..init_end {
        for (sum, &px) in acc.iter_mut().zip(&src[dy * stride..][..stride]) {
            *sum += u32::from(px);
        }
    }

    for (offset, dst_row) in dst[vy0 * stride..vy1 * stride].chunks_exact_mut(stride).enumerate() {
        let y = vy0 + offset;
        let remove = y.checked_sub(top).filter(|&ry| ry >= y0 && ry < y1);
        let add = y.checked_add(bottom).and_then(|v| v.checked_add(1))
            .filter(|&ay| ay >= y0 && ay < y1);
        match (remove, add) {
            (Some(ry), Some(ay)) => {
                let (rr, ar) = (&src[ry * stride..][..stride], &src[ay * stride..][..stride]);
                for (((out, sum), &a), &r) in
                    dst_row.iter_mut().zip(acc.iter_mut()).zip(ar).zip(rr)
                {
                    let s = *sum;
                    *sum = s + u32::from(a) - u32::from(r);
                    *out = div_round_box(s, half_k, recip);
                }
            }
            (Some(ry), None) => {
                for ((out, sum), &r) in
                    dst_row.iter_mut().zip(acc.iter_mut()).zip(&src[ry * stride..][..stride])
                {
                    let s = *sum;
                    *sum = s - u32::from(r);
                    *out = div_round_box(s, half_k, recip);
                }
            }
            (None, Some(ay)) => {
                for ((out, sum), &a) in
                    dst_row.iter_mut().zip(acc.iter_mut()).zip(&src[ay * stride..][..stride])
                {
                    let s = *sum;
                    *sum = s + u32::from(a);
                    *out = div_round_box(s, half_k, recip);
                }
            }
            (None, None) => {
                for (out, &s) in dst_row.iter_mut().zip(acc.iter()) {
                    *out = div_round_box(s, half_k, recip);
                }
            }
        }
    }
    (vy0, vy1)
}

/// Zero-extra-scratch column-major vertical box pass fallback (zero-padded edges, exact Q32
/// reciprocal division), used when `CompileBudget` denies the `4 * w` `u32` row-sum accumulator.
fn box_pass_v_col(
    src: &[u8], dst: &mut Vec<u8>, w: usize, h: usize, radii: (usize, usize), band: (usize, usize),
) -> (usize, usize) {
    let Some((y0, y1, vy0, vy1, half_k, recip, _)) = setup_pass(dst, w, h, radii, radii, band)
    else {
        return (0, 0);
    };
    let ((top, bottom), stride) = (radii, w * 4);
    let init_start = vy0.saturating_sub(top).max(y0);
    let init_end = vy0.saturating_add(bottom).saturating_add(1).min(y1);

    for x in 0..w {
        let col = x * 4;
        let mut sum = [0u32; 4];
        for dy in init_start..init_end {
            let px = &src[dy * stride + col..][..4];
            for c in 0..4 {
                sum[c] += u32::from(px[c]);
            }
        }
        for y in vy0..vy1 {
            let out = &mut dst[y * stride + col..][..4];
            for c in 0..4 {
                out[c] = div_round_box(sum[c], half_k, recip);
            }
            if let Some(ry) = y.checked_sub(top).filter(|&ry| ry >= y0 && ry < y1) {
                let px = &src[ry * stride + col..][..4];
                for c in 0..4 {
                    sum[c] -= u32::from(px[c]);
                }
            }
            if let Some(ay) = y.checked_add(bottom).and_then(|v| v.checked_add(1))
                .filter(|&ay| ay >= y0 && ay < y1)
            {
                let px = &src[ay * stride + col..][..4];
                for c in 0..4 {
                    sum[c] += u32::from(px[c]);
                }
            }
        }
    }
    (vy0, vy1)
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
            assert_eq!(box_pass_h(&[], &mut dst, w, h, (0, 0), (0, h)), (0, 0));
            assert!(dst.is_empty());
            let mut dst_v = vec![0xAA; 12];
            let mut acc = vec![99u32; w * 4];
            assert_eq!(box_pass_v(&[], &mut dst_v, &mut acc, w, h, (0, 0), (0, h)), (0, 0));
            assert!(dst_v.is_empty());
            let mut dst_col = vec![0xAA; 12];
            assert_eq!(box_pass_v_col(&[], &mut dst_col, w, h, (0, 0), (0, h)), (0, 0));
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
                        box_pass_h(&src, &mut dst_h, w, h, (lo, hi), (0, h));
                        ref_box_pass_h(&src, &mut ref_dst, w, h, lo, hi);
                        assert_eq!(dst_h, ref_dst, "box_pass_h mismatch w={w} h={h} d={d} ({lo},{hi})");

                        dst_v.clear();
                        dst_v.extend_from_slice(&[0xDD, 0xEE]);
                        acc.fill(0xDEAD_BEEF);
                        ref_dst.fill(0x55);
                        box_pass_v(&src, &mut dst_v, &mut acc, w, h, (lo, hi), (0, h));
                        ref_box_pass_v(&src, &mut ref_dst, w, h, lo, hi);
                        assert_eq!(dst_v, ref_dst, "box_pass_v mismatch w={w} h={h} d={d} ({lo},{hi})");

                        dst_v.fill(0xCC);
                        dst_v.push(0xEE);
                        box_pass_v_col(&src, &mut dst_v, w, h, (lo, hi), (0, h));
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

                // Generous budget: row-major vertical pass charges and releases `acc_bytes` when `h >= 4`.
                let mut generous = CompileBudget::root();
                let fast = gaussian_blur(&pm, sx, sy, &mut generous).unwrap();
                assert_eq!(fast.data(), expected.as_slice());
                let want_extra = if sy > 0.0 && h >= 4 { acc_bytes } else { 0 };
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

    #[test]
    fn drop_shadow_reuses_shadow_plane_and_balances_budget() {
        let (w, h, plane, acc) = (8usize, 6usize, 8 * 6 * 4u64, 8 * 16u64);
        let (col, tint) = ([40, 80, 160, 200], premul_rgba(40, 80, 160, 200));
        let (mut raw, mut sh) = (vec![0u8; w * h * 4], vec![0u8; w * h * 4]);
        for (i, p) in [(0, [200, 100, 50, 255]), (19, [60, 30, 90, 128]), (47, [10, 20, 30, 255])] {
            raw[i * 4..][..4].copy_from_slice(&p);
        }
        for (i, a) in [(9, 255u16), (28, 128)] {
            sh[i * 4..][..4].copy_from_slice(&tint.map(|t| mul255(t, a)));
        }
        let src = Pixmap::from_premul_vec(8, 6, raw).unwrap();
        let check = |max, used, sx, sy, want: Option<&Pixmap>, exp| {
            let mut b = CompileBudget::root();
            (b.max_alloc_bytes, b.alloc_bytes_used) = (max, used);
            assert_eq!(drop_shadow(&src, 1.0, 1.0, sx, sy, col, &mut b).ok().as_ref(), want);
            assert_eq!((b.live_alloc_bytes, b.peak_alloc_bytes, b.alloc_bytes_used), exp);
        };
        let want_for = |sx, sy| {
            let blurred = ref_gaussian_blur(&sh, w, h, sx, sy);
            let mut p = Pixmap::from_premul_vec(8, 6, blurred).unwrap();
            p.composite_pixmap(&src, 0, 0, 1.0, BlendMode::Normal);
            p
        };
        for (sx, sy) in [(1.5, 2.5), (2.0, 0.0), (0.0, 2.0)] {
            let (want, extra) = (want_for(sx, sy), if sy > 0.0 { acc } else { 0 });
            check(plane * 8, 0, sx, sy, Some(&want), (plane, plane * 2 + extra, plane * 2 + extra));
            check(plane * 2, 0, sx, sy, Some(&want), (plane, plane * 2, plane * 2));
            check(plane * 4, plane * 14, sx, sy, Some(&want), (plane, plane * 2, plane * 16));
            check(plane, 0, sx, sy, None, (0, plane, plane));
            check(plane * 4, plane * 15, sx, sy, None, (0, plane, plane * 16));
        }
        let want_zero = want_for(0.0, 0.0);
        for (sx, sy) in [(0.0, 0.0), (-1.0, 0.0), (0.1, 0.1)] {
            check(plane, 0, sx, sy, Some(&want_zero), (plane, plane, plane));
        }
        check(0, 0, 1.0, 1.0, None, (0, 0, 0));
        let p1 = Pixmap::from_premul_vec(1, 1, vec![10, 20, 30, 40]).unwrap();
        let cases = [(&p1, 2.0, 2.0, true), (&src, 0.0, 0.0, true), (&src, f32::NAN, 1.0, false)];
        for (pm, sx, sy, ok) in cases {
            let (n, mut b) = (pm.data().len() as u64, CompileBudget::root());
            b.max_alloc_bytes = n;
            b.charge_bytes(n).unwrap();
            let got = gaussian_blur_owned(pm.clone(), sx, sy, &mut b).ok();
            assert_eq!(got.as_ref(), if ok { Some(pm) } else { None });
            assert_eq!((b.live_alloc_bytes, b.peak_alloc_bytes), (if ok { n } else { 0 }, n));
        }
    }

    #[test]
    fn sparse_padded_blur_matches_reference_and_clears_dirty_dst() {
        for (w, h) in [(1usize, 9usize), (5, 7), (9, 12)] {
            let plane = (w * h * 4) as u64;
            for seed in [
                None, Some((0, [255, 80, 40, 255])), Some((h / 2, [120, 200, 60, 255])),
                Some((h / 2, [1, 0, 0, 1])), Some((h - 1, [90, 45, 255, 255])),
            ] {
                let mut raw = vec![0u8; w * h * 4];
                if let Some((y, p)) = seed { raw[(y * w + w / 2) * 4..][..4].copy_from_slice(&p); }
                let pm = Pixmap::from_premul_vec(w as u32, h as u32, raw.clone()).unwrap();
                for (sx, sy) in [(0.0, 2.0), (2.0, 0.0), (1.0, 1.0), (1.2, 2.2), (3.0, 4.0)] {
                    let want = ref_gaussian_blur(&raw, w, h, sx, sy);
                    for cap in [plane * 4, plane * 2] {
                        let (mut b, mut ob) = (CompileBudget::root(), CompileBudget::root());
                        (b.max_alloc_bytes, ob.max_alloc_bytes) = (cap, cap);
                        ob.charge_bytes(plane).unwrap();
                        assert_eq!(gaussian_blur(&pm, sx, sy, &mut b).unwrap().data(), &want[..]);
                        let o = gaussian_blur_owned(pm.clone(), sx, sy, &mut ob).unwrap();
                        let got = (o.data(), b.live_alloc_bytes, ob.live_alloc_bytes);
                        assert_eq!(got, (&want[..], plane, plane));
                    }
                }
            }
        }
        let (w, mut acc) = (5usize, vec![0u32; 20]);
        for h in 1..=10usize {
            let mut ref_dst = vec![0u8; w * h * 4];
            for py in [None, Some(0), Some(h / 2), Some(h - 1)] {
                let mut raw = vec![0u8; w * h * 4];
                let band = py.map_or((0, 0), |y| {
                    raw[(y * w + 2) * 4..][..4].copy_from_slice(&[250, 180, 90, 255]);
                    (y, y + 1)
                });
                let r = box_radii(h.max(2));
                for (lo, hi) in [(r.0, r.1), (r.2, r.3), (r.4, r.5), (6, 5), (5, 6)] {
                    let mut dst = vec![0xFFu8; w * h * 4 + 1];
                    assert_eq!(box_pass_h(&raw, &mut dst, w, h, (lo, hi), (0, h)), band);
                    ref_box_pass_h(&raw, &mut ref_dst, w, h, lo, hi);
                    assert_eq!(dst, ref_dst);
                    dst.fill(0xFF);
                    acc.fill(0xDEAD_BEEF);
                    box_pass_v(&raw, &mut dst, &mut acc, w, h, (lo, hi), band);
                    ref_box_pass_v(&raw, &mut ref_dst, w, h, lo, hi);
                    assert_eq!(dst, ref_dst);
                    dst.fill(0xFF);
                    box_pass_v_col(&raw, &mut dst, w, h, (lo, hi), band);
                    assert_eq!(dst, ref_dst);
                }
            }
        }
    }
}
