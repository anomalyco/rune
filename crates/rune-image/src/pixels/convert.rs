//! Straight-alpha sRGB RGBA8 to the layouts platform APIs take: premultiplied, channel-swapped,
//! or composited onto paper white. Each conversion is the one a tray icon, a drag icon or a
//! printed page needs, kept here so those paths don't carry their own copies of the same rounding.

/// Scales each straight-alpha sRGB pixel's channels by its alpha, rounded, into `out`.
///
/// Every pixel `out` and `rgba` share is converted; bytes past the shorter one are left alone.
pub fn premultiply(rgba: &[u8], out: &mut [u8]) {
    for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_chunks::<4>().0) {
        let a = u32::from(src[3]);
        dst[0] = ((u32::from(src[0]) * a + 127) / 255) as u8;
        dst[1] = ((u32::from(src[1]) * a + 127) / 255) as u8;
        dst[2] = ((u32::from(src[2]) * a + 127) / 255) as u8;
        dst[3] = src[3];
    }
}

/// `px` composited over opaque white paper, as straight `[r, g, b]`.
pub fn over_white(px: [u8; 4]) -> [u8; 3] {
    match px[3] {
        255 => [px[0], px[1], px[2]],
        0 => [255, 255, 255],
        a => {
            let alpha = u16::from(a);
            let inv = 255 - alpha;
            [
                ((u16::from(px[0]) * alpha + 255 * inv + 127) / 255) as u8,
                ((u16::from(px[1]) * alpha + 255 * inv + 127) / 255) as u8,
                ((u16::from(px[2]) * alpha + 255 * inv + 127) / 255) as u8,
            ]
        }
    }
}

/// Straight RGBA8 to premultiplied BGRA8, X11's 32-bit TrueColor LSB-first order.
pub fn to_bgra_premul(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = u16::from(px[3]);
        let r = ((u16::from(px[0]) * a + 127) / 255) as u8;
        let g = ((u16::from(px[1]) * a + 127) / 255) as u8;
        let b = ((u16::from(px[2]) * a + 127) / 255) as u8;
        out.extend_from_slice(&[b, g, r, px[3]]);
    }
    out
}

/// Straight RGBA8 to native-endian premultiplied Wayland `ARGB8888` words.
pub fn to_argb8888_premul(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = u32::from(px[3]);
        let r = ((u32::from(px[0]) * a + 127) / 255) & 0xff;
        let g = ((u32::from(px[1]) * a + 127) / 255) & 0xff;
        let b = ((u32::from(px[2]) * a + 127) / 255) & 0xff;
        out.extend_from_slice(&((a << 24) | (r << 16) | (g << 8) | b).to_ne_bytes());
    }
    out
}

/// Straight RGBA8 composited onto opaque white paper, as top-down 32-bit BGRX (`[B, G, R, 0xff]`)
/// for Win32 `StretchDIBits`.
pub fn to_bgrx_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let [r, g, b] = over_white(*px);
        out.extend_from_slice(&[b, g, r, 0xff]);
    }
    out
}

#[cfg(test)]
#[path = "convert/tests.rs"]
mod tests;
