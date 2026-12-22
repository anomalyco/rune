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
        let mut data = Vec::new();
        data.try_reserve_exact(expected).ok()?;
        let mut tile = [0u8; 1024];
        for chunk in straight.chunks(tile.len()) {
            let out = &mut tile[..chunk.len()];
            for (dst, src) in out.chunks_exact_mut(4).zip(chunk.chunks_exact(4)) {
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
            data.extend_from_slice(out);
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

    /// Consumes the pixmap and returns its underlying premultiplied RGBA8 buffer with zero copy.
    #[inline]
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// Converts premultiplied RGBA8 pixels into straight-alpha RGBA8 bytes using an exact integer
    /// reciprocal LUT (no per-pixel float division).
    pub fn to_straight_rgba(&self) -> Vec<u8> {
        let mut out = self.data.clone();
        unpremul_srgb_in_place(&mut out);
        out
    }

    /// Consumes the pixmap and converts its pixels to straight-alpha RGBA8 in place (zero copy).
    pub fn into_straight_rgba(mut self) -> Vec<u8> {
        unpremul_srgb_in_place(&mut self.data);
        self.data
    }

    /// Converts sRGB-premultiplied pixels directly into linear-light premultiplied sRGB-encoded
    /// RGBA8 in `dst` across the overlapping whole-pixel prefix, avoiding a straight-alpha
    /// intermediate buffer. Returns `true` if any converted pixel has `alpha < 255`.
    pub fn to_linear_premul_into(&self, dst: &mut [u8]) -> bool {
        let lut = &*LINEAR_SRGB;
        let mut has_alpha = false;
        for (d, s) in dst.chunks_exact_mut(4).zip(self.data.chunks_exact(4)) {
            let a = s[3];
            if a == 255 {
                d.copy_from_slice(s);
            } else if a == 0 {
                has_alpha = true;
                d.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                has_alpha = true;
                let recip = UNPREMUL_RECIP_Q16[a as usize];
                let a32 = u32::from(a);
                for c in 0..3 {
                    let straight = unpremul_u8(s[c], recip);
                    let lin = ((u32::from(lut.decode_u16[straight as usize]) * a32 + 127) / 255) as u16;
                    d[c] = lut.encode_u16(lin, a);
                }
                d[3] = a;
            }
        }
        has_alpha
    }

    /// Consumes the pixmap and converts its sRGB-premultiplied pixels to linear-light
    /// premultiplied sRGB-encoded RGBA8 in place (zero extra allocation), returning `(bytes, has_alpha)`.
    pub fn into_linear_premul(mut self) -> (Vec<u8>, bool) {
        let lut = &*LINEAR_SRGB;
        let mut has_alpha = false;
        for p in self.data.chunks_exact_mut(4) {
            let a = p[3];
            if a == 255 {
                continue;
            }
            has_alpha = true;
            if a == 0 {
                p.copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let recip = UNPREMUL_RECIP_Q16[a as usize];
            let a32 = u32::from(a);
            for c in 0..3 {
                let straight = unpremul_u8(p[c], recip);
                let lin = ((u32::from(lut.decode_u16[straight as usize]) * a32 + 127) / 255) as u16;
                p[c] = lut.encode_u16(lin, a);
            }
        }
        (self.data, has_alpha)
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

        let dst_stride = self.width as usize * 4;
        let src_stride = src.width as usize * 4;
        let dx0_bytes = x0 as usize * 4;
        let sx0_bytes = (x0 - offset_x) as usize * 4;
        let dy0 = y0 as usize;
        let sy0 = (y0 - offset_y) as usize;
        let rows = (y1 - y0) as usize;
        let span_bytes = (x1 - x0) as usize * 4;

        if mode == BlendMode::Normal {
            if alpha_scale == 255 {
                for row in 0..rows {
                    let d_off = (dy0 + row) * dst_stride + dx0_bytes;
                    let s_off = (sy0 + row) * src_stride + sx0_bytes;
                    for_each_nonzero_pair(
                        &mut self.data[d_off..d_off + span_bytes],
                        &src.data[s_off..s_off + span_bytes],
                        composite_normal_pixel,
                    );
                }
            } else {
                for row in 0..rows {
                    let d_off = (dy0 + row) * dst_stride + dx0_bytes;
                    let s_off = (sy0 + row) * src_stride + sx0_bytes;
                    for_each_nonzero_pair(
                        &mut self.data[d_off..d_off + span_bytes],
                        &src.data[s_off..s_off + span_bytes],
                        |dp, sp| {
                            if let Some(scaled) = scale_nonzero_alpha(sp, alpha_scale) {
                                src_over_pixel(dp, scaled);
                            }
                        },
                    );
                }
            }
            return;
        }

        for row in 0..rows {
            let d_off = (dy0 + row) * dst_stride + dx0_bytes;
            let s_off = (sy0 + row) * src_stride + sx0_bytes;
            composite_blend_row(
                &mut self.data[d_off..d_off + span_bytes],
                &src.data[s_off..s_off + span_bytes],
                alpha_scale,
                mode,
            );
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
        if self.width == 0 || self.height == 0 || !x.is_finite() || !y.is_finite() {
            return [0, 0, 0, 0];
        }
        let max_x = self.width.min(i32::MAX as u32 - 1) as f32;
        let max_y = self.height.min(i32::MAX as u32 - 1) as f32;
        let sx = (x - 0.5).clamp(-1.0, max_x);
        let sy = (y - 0.5).clamp(-1.0, max_y);
        let x0 = sx.floor() as i32;
        let y0 = sy.floor() as i32;
        let x1 = x0.saturating_add(1);
        let y1 = y0.saturating_add(1);
        let fx = (sx - x0 as f32).clamp(0.0, 1.0);
        let fy = (sy - y0 as f32).clamp(0.0, 1.0);
        let p00 = self.pixel_clamped(x0, y0);
        let p10 = self.pixel_clamped(x1, y0);
        let p01 = self.pixel_clamped(x0, y1);
        let p11 = self.pixel_clamped(x1, y1);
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
        let max_x = self.width.min(i32::MAX as u32) as i32 - 1;
        let max_y = self.height.min(i32::MAX as u32) as i32 - 1;
        let cx = x.clamp(0, max_x) as usize;
        let cy = y.clamp(0, max_y) as usize;
        let idx = (cy * self.width as usize + cx) * 4;
        [
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ]
    }
}

/// Visits each RGBA pixel pair in `dst_span`/`src_span`, skipping 4-pixel (16-byte) blocks whose
/// source bytes are all zero (leaving `dst_span` unchanged for every `SrcOver`/blend mode).
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn for_each_nonzero_pair(
    dst_span: &mut [u8],
    src_span: &[u8],
    mut visit: impl FnMut(&mut [u8], [u8; 4]),
) {
    let (src_chunks, src_rem) = src_span.as_chunks::<16>();
    let (dst_chunks, dst_rem) = dst_span.as_chunks_mut::<16>();
    for (sc, dc) in src_chunks.iter().zip(dst_chunks) {
        if *sc == [0u8; 16] {
            continue;
        }
        for (sp, dp) in sc.chunks_exact(4).zip(dc.chunks_exact_mut(4)) {
            visit(dp, [sp[0], sp[1], sp[2], sp[3]]);
        }
    }
    for (sp, dp) in src_rem.chunks_exact(4).zip(dst_rem.chunks_exact_mut(4)) {
        visit(dp, [sp[0], sp[1], sp[2], sp[3]]);
    }
}

#[inline(always)]
fn composite_normal_pixel(dp: &mut [u8], sp: [u8; 4]) {
    let sa = sp[3];
    if sa == 255 {
        dp.copy_from_slice(&sp);
    } else if sa != 0 {
        src_over_pixel(dp, sp);
    }
}

#[inline(always)]
fn scale_nonzero_alpha(sp: [u8; 4], alpha_scale: u16) -> Option<[u8; 4]> {
    if sp[3] == 0 {
        return None;
    }
    let sa = mul255(sp[3], alpha_scale);
    if sa == 0 {
        return None;
    }
    Some([
        mul255(sp[0], alpha_scale),
        mul255(sp[1], alpha_scale),
        mul255(sp[2], alpha_scale),
        sa,
    ])
}

#[inline]
fn composite_blend_row(dst_span: &mut [u8], src_span: &[u8], alpha_scale: u16, mode: BlendMode) {
    if alpha_scale == 255 {
        for_each_nonzero_pair(dst_span, src_span, |dp, sp| {
            if sp[3] != 0 {
                blend_mode_pixel(dp, sp, mode);
            }
        });
        return;
    }
    for_each_nonzero_pair(dst_span, src_span, |dp, sp| {
        if let Some(scaled) = scale_nonzero_alpha(sp, alpha_scale) {
            blend_mode_pixel(dp, scaled, mode);
        }
    });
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

const fn make_norm_255() -> [f32; 256] {
    let mut table = [0.0; 256];
    let mut i = 1usize;
    while i < 256 {
        table[i] = i as f32 / 255.0;
        i += 1;
    }
    table
}

const fn make_inv_alpha() -> [f32; 256] {
    let mut table = [0.0; 256];
    let mut i = 1usize;
    while i < 256 {
        // Compute `1.0 / (i / 255.0)` rather than `255.0 / i` to stay bit-exact with `1.0 / sa`.
        table[i] = 1.0 / (i as f32 / 255.0);
        i += 1;
    }
    table
}

static NORM_255: [f32; 256] = make_norm_255();
static INV_ALPHA: [f32; 256] = make_inv_alpha();

/// Porter-Duff + W3C Compositing and Blending Level 1 separable blend modes on premultiplied RGBA8.
pub fn blend_mode_pixel(dst: &mut [u8], src: [u8; 4], mode: BlendMode) {
    let s_a = src[3];
    if s_a == 0 {
        return;
    }
    let d_a = dst[3];
    if d_a == 0 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = s_a;
        return;
    }
    if s_a == 255 && d_a == 255 {
        for c in 0..3 {
            let b = blend_channel(NORM_255[dst[c] as usize], NORM_255[src[c] as usize], mode);
            dst[c] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        dst[3] = 255;
        return;
    }
    let sa = NORM_255[s_a as usize];
    let da = NORM_255[d_a as usize];
    let out_a = sa + da - sa * da;
    let inv_sa = INV_ALPHA[s_a as usize];
    let inv_da = INV_ALPHA[d_a as usize];
    let one_minus_da = 1.0 - da;
    let one_minus_sa = 1.0 - sa;
    let sa_da = sa * da;
    for c in 0..3 {
        let sp = NORM_255[src[c] as usize];
        let dp = NORM_255[dst[c] as usize];
        let cs = (sp * inv_sa).clamp(0.0, 1.0);
        let cd = (dp * inv_da).clamp(0.0, 1.0);
        let b = blend_channel(cd, cs, mode);
        // Premultiplied result: (1 - da)*Cs_premul + (1 - sa)*Cd_premul + sa*da*B(cd, cs)
        let out_p = one_minus_da * sp + one_minus_sa * dp + sa_da * b;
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

/// Q16 ceiling reciprocals `ceil(255 * 2^16 / a)` matching exact rational `round(c * 255 / a)`
/// across all `65,024` `(c, a)` pairs (`c in 0..=255`, `a in 1..=254`).
static UNPREMUL_RECIP_Q16: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut a = 1usize;
    while a < 256 {
        t[a] = (255u32 << 16).div_ceil(a as u32);
        a += 1;
    }
    t
};

#[inline(always)]
const fn unpremul_u8(c: u8, recip: u32) -> u8 {
    let v = ((c as u32) * recip + 32_768) >> 16;
    if v > 255 { 255 } else { v as u8 }
}

fn unpremul_srgb_in_place(bytes: &mut [u8]) {
    for p in bytes.chunks_exact_mut(4) {
        let a = p[3];
        if a == 255 {
            continue;
        }
        if a == 0 {
            p.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let recip = UNPREMUL_RECIP_Q16[a as usize];
        p[0] = unpremul_u8(p[0], recip);
        p[1] = unpremul_u8(p[1], recip);
        p[2] = unpremul_u8(p[2], recip);
    }
}

const SRGB_STEPS: usize = 4096;

struct LinearSrgbLut {
    decode_u16: [u16; 256],
    up_u16: [u16; 256],
    coarse_u16: [u8; SRGB_STEPS],
}

impl LinearSrgbLut {
    #[inline(always)]
    fn encode_u16(&self, v: u16, a: u8) -> u8 {
        let v = v.min(u16::from(a) * 257);
        let b = self.coarse_u16[(v >> 4) as usize];
        b + u8::from(v >= self.up_u16[b as usize])
    }
}

static LINEAR_SRGB: std::sync::LazyLock<LinearSrgbLut> = std::sync::LazyLock::new(|| {
    let decode_u16: [u16; 256] = std::array::from_fn(|i| {
        (rune_core::color::srgb_decode(i as f32 / 255.0) * 65535.0).round() as u16
    });
    let mut up_u16 = [u16::MAX; 256];
    for k in 0..255usize {
        let up = rune_core::color::srgb_decode((k as f32 + 0.5) / 255.0);
        let mut t = (up * 65535.0).floor().clamp(0.0, 65535.0) as u32;
        while t < 65535
            && (rune_core::color::srgb_encode(t as f32 / 65535.0).clamp(0.0, 1.0) * 255.0).round() as u8
                <= k as u8
        {
            t += 1;
        }
        up_u16[k] = t as u16;
    }
    let coarse_u16: [u8; SRGB_STEPS] = std::array::from_fn(|bin| {
        let low = (bin as u16) << 4;
        (up_u16.partition_point(|&t| t <= low) as u8).min(254)
    });
    LinearSrgbLut { decode_u16, up_u16, coarse_u16 }
});
