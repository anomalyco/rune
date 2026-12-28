//! GPU-free Skia-compatible paint shaders, tile modes, 3×3 local matrices, and colour filters.
//!
//! Shared by `rune-render-fx`'s lazy runtime-WGSL shader/filter passes and `rune-cpu-boot`'s
//! software fallback without modifying the 128-byte `Instance` ABI or precompiled shader archives.
//!
//! Programmable runtime shaders (SkSL / Android AGSL) live in `rune_wgsl::sksl` (behind the
//! `sksl` feature) and render through `rune_render_fx::runtime_shader`, keeping `rune-paint`
//! free of shader-compiler dependencies.

#![forbid(unsafe_code)]

use rune_core::color::{extended_srgb_decode, extended_srgb_encode};
use rune_core::{BlendMode, Color, ColorMatrix};

use crate::homography::{invert_homography_3x3, mul_homography_3x3, unturn_point_3x3};

/// Maximum gradient stops uploaded in a single GPU `PaintShaderPass` uniform block.
/// CPU evaluation ([`sample_gradient_stops`], [`PaintShader::eval_premul`]) accepts any length.
pub const MAX_PAINT_SHADER_STOPS: usize = 16;

/// Maximum `BlendMode` discriminant handled by the inline WGSL blend helper in `rune-render-fx`.
pub const MAX_INLINE_WGSL_BLEND_MODE: u8 = 28;

const _: () = assert!(MAX_INLINE_WGSL_BLEND_MODE as usize + 1 == BlendMode::COUNT);

#[inline]
fn clean_unit(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

#[inline]
fn clean_f32(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

/// Edge-handling policy for image shaders, gradients, and blur image filters (matching Skia's
/// `SkTileMode`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TileMode {
    /// Replicate the nearest edge colour outside the domain.
    #[default]
    Clamp = 0,
    /// Repeat the domain periodically in both directions.
    Repeat = 1,
    /// Repeat the domain with alternating mirrored copies (seamless at boundaries).
    Mirror = 2,
    /// Emit transparent black (`[0, 0, 0, 0]`) outside the domain.
    Decal = 3,
}

impl TileMode {
    /// Numeric discriminant (`0..=3`) matching WGSL uniform constants.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    /// Decodes a numeric discriminant, returning `None` for unknown values.
    #[inline]
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Clamp),
            1 => Some(Self::Repeat),
            2 => Some(Self::Mirror),
            3 => Some(Self::Decal),
            _ => None,
        }
    }

    /// Maps a normalized gradient parameter `t` into `0.0..=1.0`, returning `None` for
    /// non-finite inputs or out-of-range values under [`Self::Decal`].
    #[inline]
    pub fn apply_unit(self, t: f32) -> Option<f32> {
        if !t.is_finite() {
            return None;
        }
        match self {
            Self::Clamp => Some(t.clamp(0.0, 1.0)),
            Self::Repeat => {
                let r = t - t.floor();
                Some(if r >= 1.0 || r < 0.0 { 0.0 } else { r })
            }
            Self::Mirror => {
                let r = t - 2.0 * (t * 0.5).floor();
                let m = if r <= 1.0 { r } else { 2.0 - r };
                Some(m.clamp(0.0, 1.0))
            }
            Self::Decal => (0.0..=1.0).contains(&t).then_some(t),
        }
    }

    /// Maps an integer texel index into `0..len`, returning `None` when `len <= 0` or when
    /// `idx` lies outside `0..len` under [`Self::Decal`].
    #[inline]
    pub fn apply_index(self, idx: i32, len: i32) -> Option<i32> {
        if len <= 0 {
            return None;
        }
        match self {
            Self::Clamp => Some(idx.clamp(0, len - 1)),
            Self::Repeat => Some(idx.rem_euclid(len)),
            Self::Mirror => {
                let period = i64::from(len) * 2;
                let m = i64::from(idx).rem_euclid(period);
                let out = if m < i64::from(len) { m } else { period - 1 - m };
                Some(out as i32)
            }
            Self::Decal => (idx >= 0 && idx < len).then_some(idx),
        }
    }
}

/// Texel filtering mode for [`PaintShader::Image`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShaderSampling {
    /// Nearest-neighbour (point) sampling.
    Nearest = 0,
    /// Bilinear interpolation between the four surrounding texels.
    #[default]
    Linear = 1,
}

impl ShaderSampling {
    /// Numeric discriminant (`0` = `Nearest`, `1` = `Linear`).
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Row-major 3×3 local matrix mapping shader-local coordinates to device/canvas coordinates:
/// `(x, y, 1)^T -> (m00*x + m01*y + m02, m10*x + m11*y + m12, m20*x + m21*y + m22)^T`.
///
/// Matches Skia's `localMatrix` convention: evaluating a shader at canvas point `p` transforms
/// `p` by the inverse of `LocalMatrix` before sampling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalMatrix(pub [f32; 9]);

impl Default for LocalMatrix {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl LocalMatrix {
    /// The 3×3 identity matrix.
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    /// Constructs a local matrix from 9 row-major entries.
    #[inline]
    pub const fn from_array(m: [f32; 9]) -> Self {
        Self(m)
    }

    /// Constructs a local matrix from a row-major 2×3 affine `[a, b, c, d, tx, ty]`.
    #[inline]
    pub const fn from_affine([a, b, c, d, tx, ty]: [f32; 6]) -> Self {
        Self([a, b, tx, c, d, ty, 0.0, 0.0, 1.0])
    }

    /// Pure translation by `(tx, ty)`.
    #[inline]
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self([1.0, 0.0, tx, 0.0, 1.0, ty, 0.0, 0.0, 1.0])
    }

    /// Pure scale by `(sx, sy)`.
    #[inline]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self([sx, 0.0, 0.0, 0.0, sy, 0.0, 0.0, 0.0, 1.0])
    }

    /// Clockwise rotation (in Y-down coordinates) by `radians` about the origin.
    #[inline]
    pub fn rotate(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self([c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0])
    }

    /// Returns `true` when every entry equals [`Self::IDENTITY`].
    #[inline]
    pub fn is_identity(self) -> bool {
        self.0 == Self::IDENTITY.0
    }

    /// Composes `self` followed by `outer` (`outer * self`).
    #[inline]
    pub fn then(self, outer: Self) -> Self {
        Self(mul_homography_3x3(outer.0, self.0))
    }

    /// Exact `f64` inverse of this 3×3 matrix, or `None` if singular or non-finite.
    #[inline]
    pub fn invert(self) -> Option<[f64; 9]> {
        invert_homography_3x3(self.0)
    }

    /// Exact inverse packed as three row-major `vec4<f32>` values (`w = 0`) for WGSL uniforms.
    #[inline]
    pub fn invert_rows_f32(self) -> Option<[[f32; 4]; 3]> {
        let inv = self.invert()?;
        let r = [
            [inv[0] as f32, inv[1] as f32, inv[2] as f32, 0.0],
            [inv[3] as f32, inv[4] as f32, inv[5] as f32, 0.0],
            [inv[6] as f32, inv[7] as f32, inv[8] as f32, 0.0],
        ];
        r.iter().flatten().all(|v| v.is_finite()).then_some(r)
    }

    /// Maps canvas point `p` back into shader-local coordinates via the inverse matrix.
    /// Returns `None` when singular, non-finite, or at/behind the projective plane (`w <= 1e-6`).
    #[inline]
    pub fn map_inverse(self, p: [f32; 2]) -> Option<[f32; 2]> {
        if self.is_identity() {
            return (p[0].is_finite() && p[1].is_finite()).then_some(p);
        }
        unturn_point_3x3(self.0, p)
    }
}

/// One colour stop for [`PaintShader::Gradient`], holding straight-alpha RGBA in the target
/// encoding (sRGB when `srgb = true`, linear light when `srgb = false`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    /// Normalized stop position in `0.0..=1.0`.
    pub pos: f32,
    /// Straight-alpha RGBA `[r, g, b, a]` in `0.0..=1.0`.
    pub color: [f32; 4],
}

impl GradientStop {
    /// Creates a stop from a normalized position and straight-alpha RGBA.
    #[inline]
    pub const fn new(pos: f32, color: [f32; 4]) -> Self {
        Self { pos, color }
    }

    /// Creates a stop from a linear-light [`Color`], encoding RGB to sRGB when `srgb` is `true`.
    #[inline]
    pub fn from_color(pos: f32, color: Color, srgb: bool) -> Self {
        let rgba = if srgb {
            [
                clean_unit(extended_srgb_encode(color.r)),
                clean_unit(extended_srgb_encode(color.g)),
                clean_unit(extended_srgb_encode(color.b)),
                clean_unit(color.a),
            ]
        } else {
            [
                clean_unit(color.r),
                clean_unit(color.g),
                clean_unit(color.b),
                clean_unit(color.a),
            ]
        };
        Self { pos, color: rgba }
    }
}

/// Whether gradient stops interpolate in straight (unpremultiplied) or premultiplied RGBA.
///
/// Defaults to [`Self::Unpremul`], matching Skia's `SkGradientShader::Interpolation::InPremul::kNo`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GradientInterpolation {
    /// Interpolate straight RGBA, then premultiply RGB by interpolated alpha.
    #[default]
    Unpremul = 0,
    /// Premultiply each stop first, then linearly interpolate premultiplied RGBA.
    Premul = 1,
}

impl GradientInterpolation {
    /// Numeric discriminant (`0` = `Unpremul`, `1` = `Premul`).
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Geometry of a [`PaintShader::Gradient`], matching Skia's four `SkGradientShader` factories.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientKind {
    /// Linear gradient from `start` (`t = 0`) to `end` (`t = 1`).
    Linear { start: [f32; 2], end: [f32; 2] },
    /// Single-point radial gradient from `center` (`t = 0`) to `radius` (`t = 1`).
    Radial { center: [f32; 2], radius: f32 },
    /// Two-point conical gradient between circle `(start, start_radius)` (`t = 0`) and
    /// `(end, end_radius)` (`t = 1`). Pixels outside the cone evaluate to transparent black.
    TwoPointConical {
        start: [f32; 2],
        start_radius: f32,
        end: [f32; 2],
        end_radius: f32,
    },
    /// Sweep (angular) gradient around `center` from `start_angle_deg` (`t = 0`) to
    /// `end_angle_deg` (`t = 1`), where `0°` points along `+X` and increases clockwise (Y-down).
    Sweep {
        center: [f32; 2],
        start_angle_deg: f32,
        end_angle_deg: f32,
    },
}

impl GradientKind {
    /// Computes the raw (un-tiled) gradient parameter `t` at shader-local point `p`, or `None`
    /// when `p` lies outside a two-point conical gradient's valid cone or parameters are invalid.
    pub fn eval_t(self, p: [f32; 2]) -> Option<f32> {
        if !p[0].is_finite() || !p[1].is_finite() {
            return None;
        }
        match self {
            Self::Linear { start, end } => {
                let dx = end[0] - start[0];
                let dy = end[1] - start[1];
                let len_sq = dx * dx + dy * dy;
                if !len_sq.is_finite() || len_sq <= 1e-12 {
                    return Some(0.0);
                }
                let t = ((p[0] - start[0]) * dx + (p[1] - start[1]) * dy) / len_sq;
                t.is_finite().then_some(t)
            }
            Self::Radial { center, radius } => {
                if !radius.is_finite() || radius <= 0.0 {
                    return None;
                }
                let dx = p[0] - center[0];
                let dy = p[1] - center[1];
                let t = (dx * dx + dy * dy).sqrt() / radius;
                t.is_finite().then_some(t)
            }
            Self::TwoPointConical { start, start_radius, end, end_radius } => {
                if !start_radius.is_finite()
                    || !end_radius.is_finite()
                    || start_radius < 0.0
                    || end_radius < 0.0
                {
                    return None;
                }
                let (cdx, cdy) = (end[0] - start[0], end[1] - start[1]);
                let dr = end_radius - start_radius;
                let (px, py) = (p[0] - start[0], p[1] - start[1]);
                let a = cdx * cdx + cdy * cdy - dr * dr;
                let b = px * cdx + py * cdy + start_radius * dr;
                let c = px * px + py * py - start_radius * start_radius;
                if !a.is_finite() || !b.is_finite() || !c.is_finite() {
                    return None;
                }
                if a.abs() < 1e-6 {
                    if b.abs() < 1e-6 {
                        return None;
                    }
                    let v = c / (2.0 * b);
                    return (v.is_finite() && start_radius + v * dr >= 0.0).then_some(v);
                }
                let disc = b * b - a * c;
                if !disc.is_finite() || disc < 0.0 {
                    return None;
                }
                let s = disc.sqrt();
                let t1 = (b + s) / a;
                let t2 = (b - s) / a;
                let (hi, lo) = (t1.max(t2), t1.min(t2));
                if hi.is_finite() && start_radius + hi * dr >= 0.0 {
                    Some(hi)
                } else if lo.is_finite() && start_radius + lo * dr >= 0.0 {
                    Some(lo)
                } else {
                    None
                }
            }
            Self::Sweep { center, start_angle_deg, end_angle_deg } => {
                if !start_angle_deg.is_finite() || !end_angle_deg.is_finite() {
                    return None;
                }
                let dx = p[0] - center[0];
                let dy = p[1] - center[1];
                let mut angle = dy.atan2(dx).to_degrees();
                if angle < 0.0 {
                    angle += 360.0;
                }
                let span = end_angle_deg - start_angle_deg;
                if span.abs() <= 1e-6 {
                    return Some(if angle < start_angle_deg { 0.0 } else { 1.0 });
                }
                let t = (angle - start_angle_deg) / span;
                t.is_finite().then_some(t)
            }
        }
    }
}

#[inline]
fn premul_straight(c: [f32; 4]) -> [f32; 4] {
    let a = clean_unit(c[3]);
    [clean_unit(c[0]) * a, clean_unit(c[1]) * a, clean_unit(c[2]) * a, a]
}

/// Normalizes raw gradient stops following Skia's monotonic-clamping rule: non-finite stops are
/// dropped, positions are clamped to `0.0..=1.0`, and each position is forced `>=` the previous
/// stop's position (preserving hard-stop order).
pub fn normalize_gradient_stops(raw: &[GradientStop]) -> Vec<GradientStop> {
    let mut out = Vec::with_capacity(raw.len());
    let mut prev = 0.0f32;
    for &s in raw {
        if !s.pos.is_finite() {
            continue;
        }
        let pos = s.pos.clamp(prev, 1.0);
        prev = pos;
        out.push(GradientStop { pos, color: s.color.map(clean_unit) });
    }
    out
}

/// Evaluates normalized (non-decreasing) `stops` at raw parameter `t` using `tile` and `interp`,
/// returning premultiplied RGBA in `0.0..=1.0`.
pub fn sample_gradient_stops(
    stops: &[GradientStop],
    t: f32,
    tile: TileMode,
    interp: GradientInterpolation,
) -> [f32; 4] {
    let Some(&first) = stops.first() else {
        return [0.0; 4];
    };
    let Some(u) = tile.apply_unit(t) else {
        return [0.0; 4];
    };
    if stops.len() == 1 || u < first.pos {
        return premul_straight(first.color);
    }
    let last = stops[stops.len() - 1];
    if u >= last.pos {
        return premul_straight(last.color);
    }
    let mut prev = first;
    for &next in &stops[1..] {
        if u < next.pos {
            let span = next.pos - prev.pos;
            let f = if span > 1e-6 { ((u - prev.pos) / span).clamp(0.0, 1.0) } else { 0.0 };
            return match interp {
                GradientInterpolation::Unpremul => {
                    let c: [f32; 4] =
                        std::array::from_fn(|k| prev.color[k] + (next.color[k] - prev.color[k]) * f);
                    premul_straight(c)
                }
                GradientInterpolation::Premul => {
                    let a = premul_straight(prev.color);
                    let b = premul_straight(next.color);
                    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * f)
                }
            };
        }
        prev = next;
    }
    premul_straight(last.color)
}

/// Borrowed premultiplied `RGBA8` pixel buffer referenced by [`PaintShader::Image`] on the CPU.
#[derive(Clone, Copy, Debug)]
pub struct ShaderImage<'a> {
    pub width: u32,
    pub height: u32,
    /// Tightly packed premultiplied RGBA8 bytes (`width * height * 4`).
    pub rgba_premul: &'a [u8],
}

impl<'a> ShaderImage<'a> {
    /// Creates a borrowed `ShaderImage`, returning `None` if dimensions are zero or `rgba_premul`
    /// is shorter than `width * height * 4`.
    pub fn new(width: u32, height: u32, rgba_premul: &'a [u8]) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let need = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        (rgba_premul.len() >= need).then_some(Self { width, height, rgba_premul })
    }

    #[inline]
    fn texel(self, x: i32, y: i32, tile_x: TileMode, tile_y: TileMode) -> [f32; 4] {
        let (Some(tx), Some(ty)) = (
            tile_x.apply_index(x, self.width as i32),
            tile_y.apply_index(y, self.height as i32),
        ) else {
            return [0.0; 4];
        };
        let at = (ty as usize * self.width as usize + tx as usize) * 4;
        let Some(p) = self.rgba_premul.get(at..at + 4) else {
            return [0.0; 4];
        };
        let inv = 1.0 / 255.0;
        [p[0] as f32 * inv, p[1] as f32 * inv, p[2] as f32 * inv, p[3] as f32 * inv]
    }

    /// Samples this image at local pixel coordinate `p` (where texel `(x, y)` is centered at
    /// `(x + 0.5, y + 0.5)`), returning premultiplied RGBA.
    pub fn sample(
        self,
        p: [f32; 2],
        tile_x: TileMode,
        tile_y: TileMode,
        sampling: ShaderSampling,
    ) -> [f32; 4] {
        if self.width == 0 || self.height == 0 || !p[0].is_finite() || !p[1].is_finite() {
            return [0.0; 4];
        }
        match sampling {
            ShaderSampling::Nearest => {
                let x = p[0].floor() as i32;
                let y = p[1].floor() as i32;
                self.texel(x, y, tile_x, tile_y)
            }
            ShaderSampling::Linear => {
                let lx = p[0] - 0.5;
                let ly = p[1] - 0.5;
                let bx = lx.floor();
                let by = ly.floor();
                let fx = lx - bx;
                let fy = ly - by;
                let (x0, y0) = (bx as i32, by as i32);
                let (x1, y1) = (x0.saturating_add(1), y0.saturating_add(1));
                let c00 = self.texel(x0, y0, tile_x, tile_y);
                let c10 = self.texel(x1, y0, tile_x, tile_y);
                let c01 = self.texel(x0, y1, tile_x, tile_y);
                let c11 = self.texel(x1, y1, tile_x, tile_y);
                std::array::from_fn(|k| {
                    let top = c00[k] + (c10[k] - c00[k]) * fx;
                    let bot = c01[k] + (c11[k] - c01[k]) * fx;
                    top + (bot - top) * fy
                })
            }
        }
    }
}

/// Composable colour filter matching Skia's `SkColorFilters::{Matrix, Blend, Lighting, Compose}`.
#[derive(Clone, Debug, PartialEq)]
pub enum ColorFilter {
    /// 4×5 row-major affine RGBA colour matrix evaluated in straight sRGB.
    Matrix(ColorMatrix),
    /// Blends constant premultiplied `color` (as source) over the incoming pixel (as destination).
    Blend { color: [f32; 4], mode: BlendMode },
    /// Skia lighting filter: `out.rgb = clamp(in.rgb * mul + add, 0, 1)` on straight sRGB,
    /// preserving alpha.
    Lighting { mul: [f32; 3], add: [f32; 3] },
    /// Applies `inner` first, then `outer` (`outer(inner(c))`).
    Compose { outer: Box<ColorFilter>, inner: Box<ColorFilter> },
}

/// One atomic (non-composed) step of a flattened [`ColorFilter`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColorFilterStep {
    /// 4×5 straight-sRGB matrix (covers both [`ColorFilter::Matrix`] and [`ColorFilter::Lighting`]).
    Matrix(ColorMatrix),
    /// Premultiplied constant-colour blend (`color` as source over pixel as destination).
    Blend { color: [f32; 4], mode: BlendMode },
}

impl ColorFilter {
    /// Converts a lighting filter `(mul, add)` into its exact 4×5 [`ColorMatrix`].
    #[inline]
    pub fn lighting_matrix(mul: [f32; 3], add: [f32; 3]) -> ColorMatrix {
        let m = mul.map(clean_f32);
        let a = add.map(clean_f32);
        ColorMatrix::from_rows([
            [m[0], 0.0, 0.0, 0.0, a[0]],
            [0.0, m[1], 0.0, 0.0, a[1]],
            [0.0, 0.0, m[2], 0.0, a[2]],
            [0.0, 0.0, 0.0, 1.0, 0.0],
        ])
    }

    /// Composes `self` followed by `outer` (`outer(self(c))`).
    #[inline]
    pub fn then(self, outer: Self) -> Self {
        Self::Compose { outer: Box::new(outer), inner: Box::new(self) }
    }

    /// Returns `true` when this filter provably leaves every pixel unchanged.
    pub fn is_identity(&self) -> bool {
        match self {
            Self::Matrix(m) => m.is_identity(),
            Self::Blend { color, mode } => {
                *mode == BlendMode::Dst
                    || (*color == [0.0; 4] && mode.preserves_transparent_source())
            }
            Self::Lighting { mul, add } => *mul == [1.0, 1.0, 1.0] && *add == [0.0, 0.0, 0.0],
            Self::Compose { outer, inner } => inner.is_identity() && outer.is_identity(),
        }
    }

    /// Appends atomic steps in evaluation order (`inner` before `outer`), skipping identities.
    pub fn flatten_into(&self, out: &mut Vec<ColorFilterStep>) {
        match self {
            Self::Matrix(m) => {
                if !m.is_identity() && m.is_finite() {
                    out.push(ColorFilterStep::Matrix(*m));
                }
            }
            Self::Lighting { mul, add } => {
                let m = Self::lighting_matrix(*mul, *add);
                if !m.is_identity() {
                    out.push(ColorFilterStep::Matrix(m));
                }
            }
            Self::Blend { color, mode } => {
                if !self.is_identity() {
                    out.push(ColorFilterStep::Blend {
                        color: color.map(clean_unit),
                        mode: *mode,
                    });
                }
            }
            Self::Compose { outer, inner } => {
                inner.flatten_into(out);
                outer.flatten_into(out);
            }
        }
    }

    /// Evaluates this filter on a premultiplied RGBA pixel (`srgb = true` for sRGB-encoded
    /// targets, `false` for linear-light targets).
    pub fn apply_premul(&self, rgba: [f32; 4], srgb: bool) -> [f32; 4] {
        match self {
            Self::Matrix(m) => {
                if m.is_finite() {
                    m.apply_premul(rgba, srgb)
                } else {
                    rgba
                }
            }
            Self::Lighting { mul, add } => {
                Self::lighting_matrix(*mul, *add).apply_premul(rgba, srgb)
            }
            Self::Blend { color, mode } => {
                let src = if srgb {
                    *color
                } else {
                    let a = clean_unit(color[3]);
                    if a <= 1e-6 {
                        [0.0; 4]
                    } else {
                        let inv = 1.0 / a;
                        [
                            extended_srgb_decode(color[0] * inv) * a,
                            extended_srgb_decode(color[1] * inv) * a,
                            extended_srgb_decode(color[2] * inv) * a,
                            a,
                        ]
                    }
                };
                mode.blend_premul_unorm(src, rgba)
            }
            Self::Compose { outer, inner } => outer.apply_premul(inner.apply_premul(rgba, srgb), srgb),
        }
    }

    /// Applies this filter in place to premultiplied sRGB `BGRA8` pixels.
    pub fn apply_bgra_premul_u8(&self, pixels: &mut [u8]) {
        if self.is_identity() {
            return;
        }
        let inv = 1.0 / 255.0;
        for px in pixels.as_chunks_mut::<4>().0 {
            let out = self.apply_premul(
                [px[2] as f32 * inv, px[1] as f32 * inv, px[0] as f32 * inv, px[3] as f32 * inv],
                true,
            );
            px[0] = (clean_unit(out[2]) * 255.0).round() as u8;
            px[1] = (clean_unit(out[1]) * 255.0).round() as u8;
            px[2] = (clean_unit(out[0]) * 255.0).round() as u8;
            px[3] = (clean_unit(out[3]) * 255.0).round() as u8;
        }
    }
}

/// Composable paint shader tree covering solid colours, tiled/transformed images, Skia's four
/// gradient kinds, blend-mode composition, colour filters, and local-matrix wrappers.
#[derive(Clone, Debug, PartialEq)]
pub enum PaintShader {
    /// Constant premultiplied RGBA colour.
    Color([f32; 4]),
    /// Image shader referencing `images[image]` with per-axis tile modes and a 3×3 local matrix.
    Image {
        image: u32,
        tile_x: TileMode,
        tile_y: TileMode,
        sampling: ShaderSampling,
        local_matrix: LocalMatrix,
    },
    /// Gradient shader with Skia stop interpolation, tile mode, and a 3×3 local matrix.
    Gradient {
        kind: GradientKind,
        stops: Vec<GradientStop>,
        tile: TileMode,
        interpolation: GradientInterpolation,
        local_matrix: LocalMatrix,
    },
    /// Blends `src` over `dst` using `mode` (matching `SkShaders::Blend(mode, dst, src)`).
    Compose {
        dst: Box<PaintShader>,
        src: Box<PaintShader>,
        mode: BlendMode,
    },
    /// Applies `filter` to the output of `shader`.
    WithColorFilter {
        shader: Box<PaintShader>,
        filter: ColorFilter,
    },
    /// Wraps `shader` in an outer 3×3 local matrix.
    WithLocalMatrix {
        shader: Box<PaintShader>,
        matrix: LocalMatrix,
    },
}

impl PaintShader {
    /// Evaluates this shader at canvas pixel coordinate `pos`, returning premultiplied RGBA.
    pub fn eval_premul(&self, pos: [f32; 2], images: &[ShaderImage<'_>], srgb: bool) -> [f32; 4] {
        match self {
            Self::Color(c) => c.map(clean_unit),
            Self::Image { image, tile_x, tile_y, sampling, local_matrix } => {
                let Some(&img) = images.get(*image as usize) else {
                    return [0.0; 4];
                };
                let Some(local) = local_matrix.map_inverse(pos) else {
                    return [0.0; 4];
                };
                img.sample(local, *tile_x, *tile_y, *sampling)
            }
            Self::Gradient { kind, stops, tile, interpolation, local_matrix } => {
                let Some(local) = local_matrix.map_inverse(pos) else {
                    return [0.0; 4];
                };
                let Some(t) = kind.eval_t(local) else {
                    return [0.0; 4];
                };
                let norm = normalize_gradient_stops(stops);
                sample_gradient_stops(&norm, t, *tile, *interpolation)
            }
            Self::Compose { dst, src, mode } => {
                let d = dst.eval_premul(pos, images, srgb);
                let s = src.eval_premul(pos, images, srgb);
                mode.blend_premul_unorm(s, d)
            }
            Self::WithColorFilter { shader, filter } => {
                filter.apply_premul(shader.eval_premul(pos, images, srgb), srgb)
            }
            Self::WithLocalMatrix { shader, matrix } => {
                let Some(local) = matrix.map_inverse(pos) else {
                    return [0.0; 4];
                };
                shader.eval_premul(local, images, srgb)
            }
        }
    }

    /// Rasterizes this shader into a tightly packed premultiplied `RGBA8` buffer of `width × height`
    /// starting at canvas `origin` (sampling each pixel center `origin + (x + 0.5, y + 0.5)`).
    pub fn rasterize_rgba_premul(
        &self,
        width: u32,
        height: u32,
        origin: [f32; 2],
        images: &[ShaderImage<'_>],
        srgb: bool,
        out: &mut [u8],
    ) {
        let Some(need) = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4))
        else {
            return;
        };
        if out.len() < need {
            return;
        }
        for y in 0..height {
            let py = origin[1] + y as f32 + 0.5;
            let row = y as usize * width as usize * 4;
            for x in 0..width {
                let px = origin[0] + x as f32 + 0.5;
                let c = self.eval_premul([px, py], images, srgb);
                let at = row + x as usize * 4;
                out[at] = (clean_unit(c[0]) * 255.0).round() as u8;
                out[at + 1] = (clean_unit(c[1]) * 255.0).round() as u8;
                out[at + 2] = (clean_unit(c[2]) * 255.0).round() as u8;
                out[at + 3] = (clean_unit(c[3]) * 255.0).round() as u8;
            }
        }
    }
}

#[cfg(test)]
#[path = "paint_shader_tests.rs"]
mod tests;
