//! Premultiplied sRGB RGBA8 pixel buffer, straight-alpha conversion, blend modes, and
//! bilinear image compositing.

use std::fmt;

/// Premultiplied RGBA8 pixel surface (`width * height * 4` bytes, row-major).
#[derive(Clone, PartialEq, Eq)]
pub struct Pixmap {
    width: u32,
    height: u32,
    /// Premultiplied `[r, g, b, a]` bytes in row-major order.
    data: Vec<u8>,
}

impl fmt::Debug for Pixmap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pixmap")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// SVG / CSS `mix-blend-mode` compositing operator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
}

impl BlendMode {
    /// Parses a CSS `mix-blend-mode` keyword (case-insensitive).
    pub fn parse(s: &str) -> Option<Self> {
        let t = s.trim();
        if t.eq_ignore_ascii_case("normal") {
            Some(Self::Normal)
        } else if t.eq_ignore_ascii_case("multiply") {
            Some(Self::Multiply)
        } else if t.eq_ignore_ascii_case("screen") {
            Some(Self::Screen)
        } else if t.eq_ignore_ascii_case("overlay") {
            Some(Self::Overlay)
        } else if t.eq_ignore_ascii_case("darken") {
            Some(Self::Darken)
        } else if t.eq_ignore_ascii_case("lighten") {
            Some(Self::Lighten)
        } else if t.eq_ignore_ascii_case("color-dodge") {
            Some(Self::ColorDodge)
        } else if t.eq_ignore_ascii_case("color-burn") {
            Some(Self::ColorBurn)
        } else if t.eq_ignore_ascii_case("hard-light") {
            Some(Self::HardLight)
        } else if t.eq_ignore_ascii_case("soft-light") {
            Some(Self::SoftLight)
        } else if t.eq_ignore_ascii_case("difference") {
            Some(Self::Difference)
        } else if t.eq_ignore_ascii_case("exclusion") {
            Some(Self::Exclusion)
        } else {
            None
        }
    }
}

impl Pixmap {
    /// Allocates a transparent `width x height` premultiplied RGBA8 pixmap.
    /// Returns `None` if either dimension is zero or byte length overflows `usize`.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        Some(Self {
            width,
            height,
            data: vec![0u8; len],
        })
    }

    /// Creates a premultiplied pixmap from straight-alpha RGBA8 bytes.
    pub fn from_straight_rgba(width: u32, height: u32, straight: &[u8]) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if straight.len() != expected {
            return None;
        }
        let mut data = vec![0u8; expected];
        for (dst, src) in data.chunks_exact_mut(4).zip(straight.chunks_exact(4)) {
            let a = u16::from(src[3]);
            if a == 255 {
                dst.copy_from_slice(src);
            } else if a == 0 {
                dst.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                dst[0] = ((u16::from(src[0]) * a + 127) / 255) as u8;
                dst[1] = ((u16::from(src[1]) * a + 127) / 255) as u8;
                dst[2] = ((u16::from(src[2]) * a + 127) / 255) as u8;
                dst[3] = src[3];
            }
        }
        Some(Self { width, height, data })
    }

    /// Creates a premultiplied pixmap directly from already-premultiplied RGBA8 bytes.
    pub fn from_premul_vec(width: u32, height: u32, data: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if data.len() != expected {
            return None;
        }
        Some(Self { width, height, data })
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Clears all pixels to transparent black.
    pub fn clear(&mut self) {
        self.data.fill(0);
    }

    /// Converts premultiplied RGBA8 pixels into straight-alpha RGBA8 bytes.
    pub fn to_straight_rgba(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.data.len()];
        for (dst, src) in out.chunks_exact_mut(4).zip(self.data.chunks_exact(4)) {
            let a = src[3];
            if a == 0 {
                dst.copy_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                dst.copy_from_slice(src);
            } else {
                let inv = 255.0 / f32::from(a);
                dst[0] = (f32::from(src[0]) * inv).round().min(255.0) as u8;
                dst[1] = (f32::from(src[1]) * inv).round().min(255.0) as u8;
                dst[2] = (f32::from(src[2]) * inv).round().min(255.0) as u8;
                dst[3] = a;
            }
        }
        out
    }

    /// Composites premultiplied pixel `src` over pixel at `(x, y)` using `SrcOver`.
    #[inline]
    pub fn blend_pixel_over(&mut self, x: u32, y: u32, src: [u8; 4]) {
        if x >= self.width || y >= self.height || src[3] == 0 {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let dst = &mut self.data[idx..idx + 4];
        src_over_pixel(dst, src);
    }

    /// Composites `src` pixmap placed at `(offset_x, offset_y)` onto `self` with `opacity` and `mode`.
    pub fn composite_pixmap(
        &mut self,
        src: &Pixmap,
        offset_x: i32,
        offset_y: i32,
        opacity: f32,
        mode: BlendMode,
    ) {
        let alpha_scale = (opacity.clamp(0.0, 1.0) * 255.0).round() as u16;
        if alpha_scale == 0 {
            return;
        }
        let dw = self.width as i32;
        let dh = self.height as i32;
        let sw = src.width as i32;
        let sh = src.height as i32;

        let x0 = offset_x.max(0);
        let y0 = offset_y.max(0);
        let x1 = (offset_x.saturating_add(sw)).min(dw);
        let y1 = (offset_y.saturating_add(sh)).min(dh);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let dst_stride = self.width as usize;
        let src_stride = src.width as usize;
        for dy in y0..y1 {
            let sy = (dy - offset_y) as usize;
            let dst_row = (dy as usize) * dst_stride;
            let src_row = sy * src_stride;
            for dx in x0..x1 {
                let sx = (dx - offset_x) as usize;
                let s_idx = (src_row + sx) * 4;
                let mut sp = [
                    src.data[s_idx],
                    src.data[s_idx + 1],
                    src.data[s_idx + 2],
                    src.data[s_idx + 3],
                ];
                if sp[3] == 0 {
                    continue;
                }
                if alpha_scale < 255 {
                    sp[0] = mul255(sp[0], alpha_scale);
                    sp[1] = mul255(sp[1], alpha_scale);
                    sp[2] = mul255(sp[2], alpha_scale);
                    sp[3] = mul255(sp[3], alpha_scale);
                    if sp[3] == 0 {
                        continue;
                    }
                }
                let d_idx = (dst_row + dx as usize) * 4;
                let dp = &mut self.data[d_idx..d_idx + 4];
                if mode == BlendMode::Normal {
                    src_over_pixel(dp, sp);
                } else {
                    blend_mode_pixel(dp, sp, mode);
                }
            }
        }
    }

    /// Applies an alpha coverage mask (`mask` of size `self.width * self.height`) to every pixel.
    pub fn apply_alpha_mask(&mut self, mask: &[u8]) {
        for (px, &m) in self.data.chunks_exact_mut(4).zip(mask.iter()) {
            if m == 0 {
                px.copy_from_slice(&[0, 0, 0, 0]);
            } else if m < 255 {
                let k = u16::from(m);
                px[0] = mul255(px[0], k);
                px[1] = mul255(px[1], k);
                px[2] = mul255(px[2], k);
                px[3] = mul255(px[3], k);
            }
        }
    }

    /// Samples a premultiplied pixel using bilinear interpolation in pixel-center space.
    pub fn sample_bilinear(&self, x: f32, y: f32) -> [u8; 4] {
        let sx = x - 0.5;
        let sy = y - 0.5;
        let x0 = sx.floor() as i32;
        let y0 = sy.floor() as i32;
        let fx = sx - x0 as f32;
        let fy = sy - y0 as f32;
        let p00 = self.pixel_clamped(x0, y0);
        let p10 = self.pixel_clamped(x0 + 1, y0);
        let p01 = self.pixel_clamped(x0, y0 + 1);
        let p11 = self.pixel_clamped(x0 + 1, y0 + 1);
        let w00 = (1.0 - fx) * (1.0 - fy);
        let w10 = fx * (1.0 - fy);
        let w01 = (1.0 - fx) * fy;
        let w11 = fx * fy;
        let mut out = [0u8; 4];
        for c in 0..4 {
            let v = f32::from(p00[c]) * w00
                + f32::from(p10[c]) * w10
                + f32::from(p01[c]) * w01
                + f32::from(p11[c]) * w11;
            out[c] = v.round().clamp(0.0, 255.0) as u8;
        }
        out
    }

    #[inline]
    fn pixel_clamped(&self, x: i32, y: i32) -> [u8; 4] {
        let cx = x.clamp(0, self.width as i32 - 1) as usize;
        let cy = y.clamp(0, self.height as i32 - 1) as usize;
        let idx = (cy * self.width as usize + cx) * 4;
        [
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ]
    }
}

/// Premultiplies straight RGBA8 `[r, g, b, a]` into premultiplied RGBA8.
#[inline]
pub fn premul_rgba(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    if a == 255 {
        [r, g, b, 255]
    } else if a == 0 {
        [0, 0, 0, 0]
    } else {
        let k = u16::from(a);
        [mul255(r, k), mul255(g, k), mul255(b, k), a]
    }
}

/// Scales a premultiplied pixel by an 8-bit coverage/alpha factor.
#[inline]
pub fn scale_premul(p: [u8; 4], cov: u8) -> [u8; 4] {
    if cov == 255 {
        p
    } else if cov == 0 {
        [0, 0, 0, 0]
    } else {
        let k = u16::from(cov);
        [
            mul255(p[0], k),
            mul255(p[1], k),
            mul255(p[2], k),
            mul255(p[3], k),
        ]
    }
}

#[inline]
pub fn mul255(a: u8, b: u16) -> u8 {
    ((u16::from(a) * b + 127) / 255) as u8
}

/// `SrcOver` compositing of premultiplied `src` onto premultiplied `dst`.
#[inline]
pub fn src_over_pixel(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3];
    if sa == 0 {
        return;
    }
    if sa == 255 || dst[3] == 0 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = src[3];
        return;
    }
    let inv = 255u16 - u16::from(sa);
    dst[0] = src[0].saturating_add(mul255(dst[0], inv));
    dst[1] = src[1].saturating_add(mul255(dst[1], inv));
    dst[2] = src[2].saturating_add(mul255(dst[2], inv));
    dst[3] = sa.saturating_add(mul255(dst[3], inv));
}

/// Porter-Duff + W3C Compositing and Blending Level 1 separable blend modes on premultiplied RGBA8.
pub fn blend_mode_pixel(dst: &mut [u8], src: [u8; 4], mode: BlendMode) {
    let sa = f32::from(src[3]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    if sa <= 0.0 {
        return;
    }
    if da <= 0.0 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = src[3];
        return;
    }
    let out_a = sa + da - sa * da;
    let inv_sa = 1.0 / sa;
    let inv_da = 1.0 / da;
    for c in 0..3 {
        let cs = (f32::from(src[c]) / 255.0 * inv_sa).clamp(0.0, 1.0);
        let cd = (f32::from(dst[c]) / 255.0 * inv_da).clamp(0.0, 1.0);
        let b = blend_channel(cd, cs, mode);
        // Premultiplied result: (1 - da)*Cs_premul + (1 - sa)*Cd_premul + sa*da*B(cd, cs)
        let sp = f32::from(src[c]) / 255.0;
        let dp = f32::from(dst[c]) / 255.0;
        let out_p = (1.0 - da) * sp + (1.0 - sa) * dp + sa * da * b;
        dst[c] = (out_p.clamp(0.0, out_a) * 255.0).round() as u8;
    }
    dst[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
}

#[inline]
fn blend_channel(cb: f32, cs: f32, mode: BlendMode) -> f32 {
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => cb * cs,
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::Overlay => hard_light(cs, cb),
        BlendMode::Darken => cb.min(cs),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        BlendMode::HardLight => hard_light(cb, cs),
        BlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
    }
}

#[inline]
fn hard_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb * (2.0 * cs)
    } else {
        let s = 2.0 * cs - 1.0;
        cb + s - cb * s
    }
}