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

/// Fallibly allocates a zero-filled `Vec<u8>` of `len` bytes, rejecting sizes above `isize::MAX`.
pub(crate) fn try_alloc_zeroed(len: usize) -> Result<Vec<u8>, SvgError> {
    if len > isize::MAX as usize {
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
/// (`src.data().len() as u64`), while the temporary scratch buffer is released before returning.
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

    let mut buf = match try_clone_slice(src.data()) {
        Ok(v) => v,
        Err(e) => {
            budget.release_bytes(byte_len.saturating_mul(2));
            return Err(e);
        }
    };
    let mut tmp = match try_alloc_zeroed(buf.len()) {
        Ok(v) => v,
        Err(e) => {
            drop(buf);
            budget.release_bytes(byte_len.saturating_mul(2));
            return Err(e);
        }
    };

    if std_x > 0.0 && w > 1 {
        let d = box_diameter(std_x).min(w.saturating_mul(2));
        if d > 1 {
            box_blur_3pass_h(&mut buf, &mut tmp, w, h, d);
        }
    }
    if std_y > 0.0 && h > 1 {
        let d = box_diameter(std_y).min(h.saturating_mul(2));
        if d > 1 {
            box_blur_3pass_v(&mut buf, &mut tmp, w, h, d);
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

fn box_blur_3pass_h(buf: &mut [u8], tmp: &mut [u8], w: usize, h: usize, d: usize) {
    let half = d / 2;
    let (l1, r1, l2, r2, l3, r3) = if d % 2 == 1 {
        (half, half, half, half, half, half)
    } else {
        (half, half - 1, half - 1, half, half, half)
    };
    box_pass_h(buf, tmp, w, h, l1, r1);
    box_pass_h(tmp, buf, w, h, l2, r2);
    box_pass_h(buf, tmp, w, h, l3, r3);
    buf.copy_from_slice(tmp);
}

fn box_blur_3pass_v(buf: &mut [u8], tmp: &mut [u8], w: usize, h: usize, d: usize) {
    let half = d / 2;
    let (l1, r1, l2, r2, l3, r3) = if d % 2 == 1 {
        (half, half, half, half, half, half)
    } else {
        (half, half - 1, half - 1, half, half, half)
    };
    box_pass_v(buf, tmp, w, h, l1, r1);
    box_pass_v(tmp, buf, w, h, l2, r2);
    box_pass_v(buf, tmp, w, h, l3, r3);
    buf.copy_from_slice(tmp);
}

fn box_pass_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, left: usize, right: usize) {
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

fn box_pass_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, top: usize, bottom: usize) {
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