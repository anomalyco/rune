//! Where an instance's quad reaches: what the uber vertex shader draws (`quad_bounds`), what
//! damage and isolated layers count (`damage_quad_bounds`, `layer_bounds`) and the pixels it
//! covers (`pixel_bounds`).

#![forbid(unsafe_code)]

use crate::instance::{Instance, KIND_GLYPH, KIND_SLOT_LUT, Kind, kind_slot};
use crate::shader_consts;
use crate::spatial::{SPATIAL_PARAMS_MASK, SPATIAL_PARAMS_TAG, unpack_tagged_kind};

/// Sentinel index for `None` (invalid `params[1]` with `<= 11.5` or NaN) in the 15-entry `Kind`
/// tables. Every `None` entry inside `KIND_SLOT_LUT[0..30]` sits at `slot <= 23` (`<= 7.5`),
/// so any `None` with `params[1] > 11.5` always falls outside `0..30`.
const KIND_NONE: usize = Kind::COUNT;
/// Non-zero `spatial_id` payload bits inside a `SPATIAL_PARAMS_TAG`-prefixed `Instance::params[1]`.
const SPATIAL_ID_PAYLOAD_MASK: u32 = !SPATIAL_PARAMS_MASK & !0xF;
/// Lowest valid spatial-tagged `params[1]` bit pattern (`spatial_id = 1`, `kind = 0`).
const SPATIAL_TAGGED_MIN: u32 = SPATIAL_PARAMS_TAG | 0x10;

const _: () = {
    assert!(SPATIAL_ID_PAYLOAD_MASK == 0x000F_FFF0);
    assert!((SPATIAL_PARAMS_TAG & !SPATIAL_PARAMS_MASK) == 0);
    assert!(Kind::Rect.as_u32() < 16 && Kind::Glyph.as_u32() < 16);
};

#[inline(always)]
const fn kind_slot_index(slot: u32) -> usize {
    match KIND_SLOT_LUT[slot as usize] {
        Some(kind) => kind.as_u8() as usize,
        None => KIND_NONE,
    }
}

/// Decodes non-zero `Instance::params[1]` bits to a dense index `0..=Kind::COUNT`
/// (`Kind::COUNT` = `None`). Caller has already handled `±0.0` (`Kind::Rect`).
#[inline(always)]
const fn kind_index_nonzero(bits: u32) -> usize {
    let slot = kind_slot(bits);
    if slot < KIND_SLOT_LUT.len() as u32 {
        kind_slot_index(slot)
    } else {
        match unpack_tagged_kind(bits) {
            Some(kind) => kind.as_u8() as usize,
            None => KIND_NONE,
        }
    }
}

/// Bit-exact integer predicate for `f32::from_bits(bits) > UBER_MAX_KIND_THRESHOLD` (positive
/// finite floats above the threshold and `+inf`; false for negatives, `<=` threshold, and `NaN`).
/// Keeps `bounds_core` purely in integer registers with no XMM-to-GPR transfer.
#[inline(always)]
const fn bits_gt_uber_max(bits: u32) -> bool {
    const LIMIT: u32 = shader_consts::UBER_MAX_KIND_THRESHOLD.to_bits();
    const INF: u32 = f32::INFINITY.to_bits();
    bits > LIMIT && bits <= INF
}

/// Bitmask of `Kind` indices (`0..=Kind::COUNT`) that draw no uber-shader quad (`quad_bounds` is
/// `None`, except `KIND_NONE` which only skips when `params[1] > UBER_MAX_KIND_THRESHOLD`).
const NO_UBER_QUAD_MASK: u32 =
    (1 << Kind::LayerEnd.as_u8()) | (1 << Kind::Effect.as_u8()) | (1 << Kind::BackdropBlur.as_u8());

#[derive(Clone, Copy)]
enum GrowMode {
    Quad,
    Layer,
    Damage,
}

const fn grow_spec(kind: Option<Kind>, mode: GrowMode) -> (f32, f32) {
    match (mode, kind) {
        (GrowMode::Layer | GrowMode::Damage, Some(Kind::Effect)) => (shader_consts::GROW_FLAT, 1.0),
        (GrowMode::Layer, Some(Kind::BackdropBlur) | None) => (shader_consts::BACKDROP_COMPOSITE_GROW, 0.0),
        (GrowMode::Damage, Some(Kind::BackdropBlur)) => (shader_consts::BACKDROP_COMPOSITE_GROW, 0.0),
        (_, Some(Kind::Shadow)) => (shader_consts::GROW_SHADOW_PAD, shader_consts::GROW_SHADOW_SIGMA),
        (_, Some(Kind::Glyph)) => (shader_consts::GROW_GLYPH, 0.0),
        (_, Some(Kind::Inset | Kind::Segment | Kind::Triangle | Kind::Image | Kind::Layer)) => (shader_consts::GROW_FLAT, 0.0),
        (_, Some(Kind::Rect | Kind::Gradient | Kind::Dashed | Kind::Radial) | None) => {
            (shader_consts::GROW_RECT_PAD, shader_consts::GROW_RECT_SOFT)
        }
        (_, Some(Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur)) => (0.0, 0.0),
    }
}

struct GrowTable {
    base: [f32; Kind::COUNT + 1],
    scale: [f32; Kind::COUNT + 1],
    /// Bit `k` is set when `scale[k] != 0.0`, so `params[2]` is masked to `0.0` for other kinds
    /// (preserving exact IEEE-754 results even if `params[2]` were NaN or infinite).
    uses_p2: u32,
}

const fn build_grow_table(mode: GrowMode) -> GrowTable {
    let mut base = [0.0f32; Kind::COUNT + 1];
    let mut scale = [0.0f32; Kind::COUNT + 1];
    let mut uses_p2 = 0u32;
    let mut k = 0usize;
    while k <= Kind::COUNT {
        let (b, s) = grow_spec(Kind::from_u8(k as u8), mode);
        base[k] = b;
        scale[k] = s;
        if s != 0.0 {
            uses_p2 |= 1u32 << k;
        }
        k += 1;
    }
    GrowTable { base, scale, uses_p2 }
}

const QUAD_GROW: GrowTable = build_grow_table(GrowMode::Quad);
const LAYER_GROW: GrowTable = build_grow_table(GrowMode::Layer);
const DAMAGE_GROW: GrowTable = build_grow_table(GrowMode::Damage);

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying a general 2×3
/// affine transform (distinct from `0.0` plain layers, `1.0` `El::cache`, and `2.0` `El::shader`).
/// `border` stores row-major `[a, b, c, d]` and `uv[0..2]` stores `[tx, ty]` in device pixels:
/// `(x, y) -> (a*x + b*y + tx, c*x + d*y + ty)`.
pub const LAYER_AFFINE_PARAM: f32 = 3.0;

/// Relative determinant tolerance below which a 2×2 linear transform is treated as singular.
const SINGULAR_DET_REL: f64 = 1e-12;

/// Composite transform attached to a `Kind::Layer` scope marker or planned layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayerTransform {
    /// Pure clockwise rotation of `angle` radians about `pivot` (device pixels).
    Rotate { angle: f32, pivot: [f32; 2] },
    /// General row-major 2×3 affine `[a, b, c, d, tx, ty]` in device pixels:
    /// `(x, y) -> (a*x + b*y + tx, c*x + d*y + ty)`.
    Affine([f32; 6]),
    /// General row-major 3×3 projective homography `[h00..h22]` in device pixels:
    /// `(x, y, 1) -> ((h00*x + h01*y + h02) / w, (h10*x + h11*y + h12) / w)` for `w > 0`.
    Perspective([f32; 9]),
}

impl LayerTransform {
    #[inline]
    pub fn is_finite(self) -> bool {
        match self {
            Self::Rotate { angle, pivot } => angle.is_finite() && pivot[0].is_finite() && pivot[1].is_finite(),
            Self::Affine(m) => m.iter().all(|v| v.is_finite()),
            Self::Perspective(h) => h.iter().all(|v| v.is_finite()),
        }
    }

    #[inline]
    pub fn is_singular(self) -> bool {
        match self {
            Self::Rotate { .. } => !self.is_finite(),
            Self::Affine(m) => invert_affine_2x3(m).is_none(),
            Self::Perspective(h) => crate::homography::invert_homography_3x3(h).is_none(),
        }
    }

    #[inline]
    pub fn to_matrix(self) -> [f32; 6] {
        match self {
            Self::Rotate { angle, pivot: p } => {
                let (sn, c) = angle.sin_cos();
                [c, -sn, sn, c, p[0] - c * p[0] + sn * p[1], p[1] - sn * p[0] - c * p[1]]
            }
            Self::Affine(m) => m,
            Self::Perspective(h) => crate::homography::perspective_approx_affine(h),
        }
    }

    /// Expands this layer transform into a row-major 3×3 projective homography in device pixels.
    #[inline]
    pub fn to_homography(self) -> [f32; 9] {
        match self {
            Self::Rotate { .. } | Self::Affine(_) => {
                let [a, b, c, d, tx, ty] = self.to_matrix();
                [a, b, tx, c, d, ty, 0.0, 0.0, 1.0]
            }
            Self::Perspective(h) => h,
        }
    }

    #[inline]
    pub fn forward_bounds(self, r: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Rotate { angle, pivot } => turned_bounds(r, angle, pivot),
            Self::Affine(m) => affine_bounds(r, m),
            Self::Perspective(h) => crate::homography::perspective_bounds(r, h),
        }
    }

    #[inline]
    pub fn inverse_bounds(self, r: [f32; 4]) -> Option<[f32; 4]> {
        if !r.iter().all(|v| v.is_finite()) || r[2] < r[0] || r[3] < r[1] {
            return None;
        }
        match self {
            Self::Rotate { angle, pivot } => self
                .is_finite()
                .then(|| turned_bounds(r, -angle, pivot))
                .filter(|b| b.iter().all(|v| v.is_finite())),
            Self::Affine(m) => invert_affine_2x3(m)
                .map(|inv| affine_bounds(r, inv))
                .filter(|b| b.iter().all(|v| v.is_finite())),
            Self::Perspective(h) => crate::homography::invert_homography_3x3(h)
                .and_then(|inv| crate::homography::homography_bounds_f64(r, inv)),
        }
    }

    /// Canonical bitwise representation for layer-hazard equality and enclosing-layer signatures.
    #[inline]
    pub fn hash_bits(self) -> [u32; 10] {
        let bits = |v: f32| if v == 0.0 { 0 } else { v.to_bits() };
        match self {
            Self::Rotate { angle, pivot } => [1, bits(angle), bits(pivot[0]), bits(pivot[1]), 0, 0, 0, 0, 0, 0],
            Self::Affine(m) => [2, bits(m[0]), bits(m[1]), bits(m[2]), bits(m[3]), bits(m[4]), bits(m[5]), 0, 0, 0],
            Self::Perspective(h) => [
                3, bits(h[0]), bits(h[1]), bits(h[2]), bits(h[3]), bits(h[4]), bits(h[5]), bits(h[6]), bits(h[7]), bits(h[8]),
            ],
        }
    }
}

/// Inverts a row-major 2×3 affine `[a, b, c, d, tx, ty]` in `f64`, returning `None` when any
/// component is non-finite, the matrix is singular / near-singular, or the inverse overflows `f32`.
pub fn invert_affine_2x3(m: [f32; 6]) -> Option<[f32; 6]> {
    if !m.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [a, b, c, d, tx, ty] = m.map(f64::from);
    let det = a * d - b * c;
    let norm_sq = a * a + b * b + c * c + d * d;
    if !det.is_finite() || det.abs() <= SINGULAR_DET_REL * norm_sq.max(1.0) {
        return None;
    }
    let inv_det = 1.0 / det;
    let (ia, ib, ic, id) = (d * inv_det, -b * inv_det, -c * inv_det, a * inv_det);
    let (itx, ity) = (-(ia * tx + ib * ty), -(ic * tx + id * ty));
    let out = [ia as f32, ib as f32, ic as f32, id as f32, itx as f32, ity as f32];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// Applies the exact inverse of row-major 2×3 affine `m` to point `q` in `f64`, avoiding
/// translation cancellation at large coordinates. Returns `None` for singular or non-finite input.
pub fn unturn_point_2x3(m: [f32; 6], [qx, qy]: [f32; 2]) -> Option<[f32; 2]> {
    if !qx.is_finite() || !qy.is_finite() || !m.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [a, b, c, d, tx, ty] = m.map(f64::from);
    let det = a * d - b * c;
    let norm_sq = a * a + b * b + c * c + d * d;
    if !det.is_finite() || det.abs() <= SINGULAR_DET_REL * norm_sq.max(1.0) {
        return None;
    }
    let (dx, dy) = (f64::from(qx) - tx, f64::from(qy) - ty);
    let ux = ((d * dx - b * dy) / det) as f32;
    let uy = ((-c * dx + a * dy) / det) as f32;
    (ux.is_finite() && uy.is_finite()).then_some([ux, uy])
}

/// The upright bounds of edges `r` (`[x0, y0, x1, y1]`) transformed by row-major 2×3 affine `m`.
/// Returns `[f32::NAN; 4]` if any input component or transformed corner is `NaN`, and `[0.0; 4]`
/// if `r` is strictly inverted.
#[cold]
#[inline(never)]
pub fn affine_bounds(r: [f32; 4], m: [f32; 6]) -> [f32; 4] {
    if r.iter().any(|v| v.is_nan()) || m.iter().any(|v| v.is_nan()) {
        return [f32::NAN; 4];
    }
    if r[2] < r[0] || r[3] < r[1] {
        return [0.0; 4];
    }
    let [a, b, c, d, tx, ty] = m;
    let mut out = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let (qx, qy) = (a * x + b * y + tx, c * x + d * y + ty);
        if qx.is_nan() || qy.is_nan() {
            return [f32::NAN; 4];
        }
        out = [out[0].min(qx), out[1].min(qy), out[2].max(qx), out[3].max(qy)];
    }
    out
}

/// The upright bounds of edges `r` (`[x0, y0, x1, y1]`) turned `angle` radians clockwise about `p`.
/// Returns `[f32::NAN; 4]` if `angle` is non-finite or any input/transformed corner is `NaN`, and
/// `[0.0; 4]` if `r` is strictly inverted.
#[cold]
#[inline(never)]
pub fn turned_bounds(r: [f32; 4], angle: f32, p: [f32; 2]) -> [f32; 4] {
    if r.iter().any(|v| v.is_nan()) || !angle.is_finite() || p[0].is_nan() || p[1].is_nan() {
        return [f32::NAN; 4];
    }
    if r[2] < r[0] || r[3] < r[1] {
        return [0.0; 4];
    }
    let (sn, c) = angle.sin_cos();
    let mut out = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let (dx, dy) = (x - p[0], y - p[1]);
        let (qx, qy) = (p[0] + c * dx - sn * dy, p[1] + sn * dx + c * dy);
        if qx.is_nan() || qy.is_nan() {
            return [f32::NAN; 4];
        }
        out = [out[0].min(qx), out[1].min(qy), out[2].max(qx), out[3].max(qy)];
    }
    out
}

/// The upright bounds of a glyph rect `[x, y, w, h]` turned `angle` radians about its centre.
/// Returns `[f32::NAN; 4]` if any `rect` entry is `NaN` or `angle` is non-finite, and `[0.0; 4]`
/// if `rect` has non-positive width or height.
#[cold]
#[inline(never)]
fn turned_glyph_bounds(rect: [f32; 4], angle: f32) -> [f32; 4] {
    if rect.iter().any(|v| v.is_nan()) || !angle.is_finite() {
        return [f32::NAN; 4];
    }
    if rect[2] <= 0.0 || rect[3] <= 0.0 {
        return [0.0; 4];
    }
    let (sin, cos) = angle.sin_cos();
    let (w, h) = (cos.abs() * rect[2] + sin.abs() * rect[3], sin.abs() * rect[2] + cos.abs() * rect[3]);
    let lo = [rect[0] + (rect[2] - w) * 0.5, rect[1] + (rect[3] - h) * 0.5];
    [lo[0], lo[1], lo[0] + w, lo[1] + h]
}

/// Band window clamp for a big shadow or border ring (`runtime/bands.rs`, `uv[2] < 0`).
/// Kept inline: it makes no calls (no extra XMM spills) and fires on banded rects/shadows.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn clamp_band(rect: [f32; 4], uv: [f32; 4], lo0: f32, lo1: f32, hi0: f32, hi1: f32) -> (f32, f32, f32, f32) {
    let bx0 = rect[0] + uv[0];
    let by0 = rect[1] + uv[1];
    let bx1 = rect[0] - uv[2];
    let by1 = rect[1] + uv[3];
    if lo0.is_nan()
        || lo1.is_nan()
        || hi0.is_nan()
        || hi1.is_nan()
        || bx0.is_nan()
        || by0.is_nan()
        || bx1.is_nan()
        || by1.is_nan()
    {
        return (f32::NAN, f32::NAN, f32::NAN, f32::NAN);
    }
    let lo0 = lo0.max(bx0);
    let lo1 = lo1.max(by0);
    let hi0 = hi0.min(bx1).max(lo0);
    let hi1 = hi1.min(by1).max(lo1);
    (lo0, lo1, hi0, hi1)
}

impl Instance {
    #[inline(always)]
    fn grow_from(table: &GrowTable, k: usize, p2: f32) -> f32 {
        let p2 = if ((table.uses_p2 >> k) & 1) != 0 { p2 } else { 0.0 };
        table.base[k] + p2 * table.scale[k]
    }

    #[inline(always)]
    fn expanded_rect<const DIRECT_HI: bool>(rect: [f32; 4], grow: f32) -> (f32, f32, f32, f32) {
        let lo0 = rect[0] - grow;
        let lo1 = rect[1] - grow;
        let (hi0, hi1) = if DIRECT_HI {
            (rect[0] + rect[2] + grow, rect[1] + rect[3] + grow)
        } else {
            (lo0 + rect[2] + 2.0 * grow, lo1 + rect[3] + 2.0 * grow)
        };
        (lo0, lo1, hi0, hi1)
    }

    #[inline(always)]
    fn rect_bounds<const DIRECT_HI: bool>(&self) -> (f32, f32, f32, f32) {
        let grow = shader_consts::GROW_RECT_PAD + self.params[2] * shader_consts::GROW_RECT_SOFT;
        let (lo0, lo1, hi0, hi1) = Self::expanded_rect::<DIRECT_HI>(self.rect, grow);
        if self.uv[2] < 0.0 {
            clamp_band(self.rect, self.uv, lo0, lo1, hi0, hi1)
        } else {
            (lo0, lo1, hi0, hi1)
        }
    }

    #[inline(always)]
    fn glyph_bounds(&self, rot_pad: f32) -> (f32, f32, f32, f32) {
        if self.params[0] != 0.0 {
            let [x0, y0, x1, y1] = turned_glyph_bounds(self.rect, self.params[0]);
            if rot_pad != 0.0 && x1 > x0 && y1 > y0 {
                (x0 - rot_pad, y0 - rot_pad, x1 + rot_pad, y1 + rot_pad)
            } else {
                (x0, y0, x1, y1)
            }
        } else {
            (self.rect[0], self.rect[1], self.rect[0] + self.rect[2], self.rect[1] + self.rect[3])
        }
    }

    /// Fast path for the two dominant kinds (`Rect` and `Glyph`), both untagged (`±0.0`, `2.0`) and
    /// spatial-tagged (`SPATIAL_PARAMS_TAG | (sid << 4) | kind` with `sid != 0`): pure integer
    /// tests, no LUT load, no `uv` load for glyphs, and zero extra kind checks.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn fast_rect_or_glyph_bounds<const DIRECT_HI: bool, const GLYPH_FIRST: bool>(
        &self,
        bits: u32,
        glyph_rot_pad: f32,
    ) -> Option<(f32, f32, f32, f32)> {
        let is_tagged = bits.wrapping_sub(SPATIAL_TAGGED_MIN) < SPATIAL_ID_PAYLOAD_MASK;
        if GLYPH_FIRST {
            if bits == KIND_GLYPH.to_bits() || (is_tagged && (bits & 0xF) == Kind::Glyph.as_u32()) {
                return Some(self.glyph_bounds(glyph_rot_pad));
            }
            if (bits & 0x7FFF_FFFF) == 0 || (is_tagged && (bits & 0xF) == Kind::Rect.as_u32()) {
                return Some(self.rect_bounds::<DIRECT_HI>());
            }
        } else {
            if (bits & 0x7FFF_FFFF) == 0 || (is_tagged && (bits & 0xF) == Kind::Rect.as_u32()) {
                return Some(self.rect_bounds::<DIRECT_HI>());
            }
            if bits == KIND_GLYPH.to_bits() || (is_tagged && (bits & 0xF) == Kind::Glyph.as_u32()) {
                return Some(self.glyph_bounds(glyph_rot_pad));
            }
        }
        None
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn bounds_core<const DAMAGE: bool>(&self, glyph_rot_pad: f32) -> Option<(f32, f32, f32, f32)> {
        let bits = self.params[1].to_bits();
        if let Some(fast) = self.fast_rect_or_glyph_bounds::<DAMAGE, false>(bits, glyph_rot_pad) {
            return Some(fast);
        }

        // Remaining kinds (excluding `Rect` and `Glyph`): branchless 30-entry LUT + affine grow table.
        let slot = kind_slot(bits);
        let k = if slot < KIND_SLOT_LUT.len() as u32 {
            kind_slot_index(slot)
        } else if let Some(kind) = unpack_tagged_kind(bits) {
            debug_assert!(!matches!(kind, Kind::Rect | Kind::Glyph));
            kind.as_u8() as usize
        } else if bits_gt_uber_max(bits) {
            return None;
        } else {
            KIND_NONE
        };

        if !DAMAGE && ((NO_UBER_QUAD_MASK >> k) & 1) != 0 {
            return None;
        }
        if DAMAGE && k == Kind::LayerEnd.as_u8() as usize {
            return None;
        }

        let p2 = if DAMAGE && k == Kind::Effect.as_u8() as usize {
            self.params[2].max(0.0)
        } else {
            self.params[2]
        };
        let table = if DAMAGE { &DAMAGE_GROW } else { &QUAD_GROW };
        let grow = Self::grow_from(table, k, p2);
        let (lo0, lo1, hi0, hi1) = Self::expanded_rect::<DAMAGE>(self.rect, grow);
        // A band of a big shadow draws only its window (`runtime/bands.rs`; Rect handled above).
        if k == Kind::Shadow.as_u8() as usize && self.uv[2] < 0.0 {
            return Some(clamp_band(self.rect, self.uv, lo0, lo1, hi0, hi1));
        }
        // A turned or affine layer composite (`Instance::turned` / `Instance::affine`).
        if k == Kind::Layer.as_u8() as usize
            && let Some(lt) = self.layer_transform()
        {
            let [x0, y0, x1, y1] = lt.forward_bounds([lo0, lo1, hi0, hi1]);
            return Some((x0, y0, x1, y1));
        }
        Some((lo0, lo1, hi0, hi1))
    }

    /// Transform this `Kind::Layer` scope's composite by the row-major 2×3 affine matrix
    /// `[a, b, c, d, tx, ty]` in device pixels: `(x, y) -> (a*x + b*y + tx, c*x + d*y + ty)`.
    /// Stored inside the existing 128-byte `Instance` ABI using `params[3] = 3.0`,
    /// `border = [a, b, c, d]`, and `uv[0..2] = [tx, ty]` (preserving `uv[2..4]` for cached
    /// content-size scaling).
    #[inline]
    pub fn affine(mut self, mat: [f32; 6]) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            if self.is_perspective_layer() || self.layer_fade_stops().is_some() {
                self.fill[..3].fill(0.0);
            }
            self.params[3] = LAYER_AFFINE_PARAM;
            self.border = [mat[0], mat[1], mat[2], mat[3]];
            self.uv[0] = mat[4];
            self.uv[1] = mat[5];
        }
        self
    }

    /// Transform this `Kind::Layer` scope's composite by the row-major 3×3 projective homography
    /// `[h00, h01, h02, h10, h11, h12, h20, h21, h22]` in device pixels. Stored inside the
    /// existing 128-byte `Instance` ABI using `params[3] = 5.0`, `border = [h00, h01, h10, h11]`,
    /// `uv[0..2] = [h02, h12]` (preserving `uv[2..4]` for cached content-size scaling), and
    /// `fill[0..3] = [h20, h21, h22]` (preserving `fill[3]` for layer opacity).
    #[inline]
    pub fn perspective(mut self, h: [f32; 9]) -> Self {
        if matches!(self.kind(), Some(Kind::Layer)) {
            self.params[3] = crate::homography::LAYER_PERSPECTIVE_PARAM;
            self.border = [h[0], h[1], h[3], h[4]];
            self.uv[0] = h[2];
            self.uv[1] = h[5];
            self.fill[0] = h[6];
            self.fill[1] = h[7];
            self.fill[2] = h[8];
        }
        self
    }

    #[inline]
    #[doc(hidden)]
    pub fn with_layer_transform(self, transform: LayerTransform) -> Self {
        match transform {
            LayerTransform::Rotate { angle, pivot } => self.turned(angle, pivot),
            LayerTransform::Affine(mat) => self.affine(mat),
            LayerTransform::Perspective(h) => self.perspective(h),
        }
    }

    /// True when this `Kind::Layer` record carries a general 2×3 affine transform
    /// (`Instance::affine`, `params[3] == 3.0`).
    #[inline]
    pub const fn is_affine_layer(&self) -> bool {
        matches!(self.kind(), Some(Kind::Layer))
            && self.params[3].to_bits() == LAYER_AFFINE_PARAM.to_bits()
    }

    /// True when this `Kind::Layer` record carries a 3×3 projective homography
    /// (`Instance::perspective`, `params[3] == 5.0`).
    #[inline]
    pub const fn is_perspective_layer(&self) -> bool {
        matches!(self.kind(), Some(Kind::Layer))
            && self.params[3].to_bits() == crate::homography::LAYER_PERSPECTIVE_PARAM.to_bits()
    }

    /// Decodes the composite transform attached to a `Kind::Layer` record, if any.
    #[inline]
    #[doc(hidden)]
    pub fn layer_transform(&self) -> Option<LayerTransform> {
        if !matches!(self.kind(), Some(Kind::Layer)) {
            return None;
        }
        if self.is_affine_layer() {
            Some(LayerTransform::Affine([
                self.border[0], self.border[1], self.border[2], self.border[3],
                self.uv[0], self.uv[1],
            ]))
        } else if self.is_perspective_layer() {
            Some(LayerTransform::Perspective([
                self.border[0], self.border[1], self.uv[0],
                self.border[2], self.border[3], self.uv[1],
                self.fill[0], self.fill[1], self.fill[2],
            ]))
        } else if self.border[1] != 0.0 {
            Some(LayerTransform::Rotate { angle: self.border[1], pivot: [self.border[2], self.border[3]] })
        } else {
            None
        }
    }

    /// Axis-aligned device-pixel bounds `[x0, y0, x1, y1]` of the quad the uber vertex shader
    /// (`shader.wgsl` `base_vs`) emits for this instance, before clipping.
    ///
    /// Returns `None` for records that rasterize no uber-shader quad (`Kind::LayerEnd`,
    /// `Kind::Effect`, `Kind::BackdropBlur`, and out-of-range values with `params[1] > 11.5`).
    #[inline]
    pub fn quad_bounds(&self) -> Option<[f32; 4]> {
        let (x0, y0, x1, y1) = self.bounds_core::<false>(0.0)?;
        Some([x0, y0, x1, y1])
    }

    /// Pre-clip bounds for retained damage planning (`window/surface/damage.rs`): `quad_bounds`
    /// plus `Kind::Effect` (`params[2].max(0) + 1`) and `Kind::BackdropBlur` (`1`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn damage_quad_bounds(&self) -> Option<(f32, f32, f32, f32)> {
        self.bounds_core::<true>(0.0)
    }

    /// [`Self::layer_bounds`] when the caller has already ruled out `Kind::Layer` and
    /// `Kind::LayerEnd` (`render/layers.rs`, `render/cpu_boot/bin.rs`). Fast-paths the two
    /// dominant kinds (`Glyph` and `Rect`) without LUT loads or `uv` reads on glyphs.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)]
    pub fn layer_bounds_non_scope(&self) -> (f32, f32, f32, f32) {
        let bits = self.params[1].to_bits();
        let (x0, y0, x1, y1) = if let Some(fast) = self.fast_rect_or_glyph_bounds::<true, true>(bits, 0.0) {
            fast
        } else {
            let k = kind_index_nonzero(bits);
            debug_assert!(k != Kind::Glyph.as_u8() as usize && k != Kind::Rect.as_u8() as usize);
            let p2 = if k == Kind::Effect.as_u8() as usize {
                self.params[2].max(0.0)
            } else {
                self.params[2]
            };
            let grow = Self::grow_from(&LAYER_GROW, k, p2);
            let (lo0, lo1, hi0, hi1) = Self::expanded_rect::<true>(self.rect, grow);
            if k == Kind::Shadow.as_u8() as usize && self.uv[2] < 0.0 {
                clamp_band(self.rect, self.uv, lo0, lo1, hi0, hi1)
            } else {
                (lo0, lo1, hi0, hi1)
            }
        };
        let c = self.clip;
        if !(x1 > x0 && y1 > y0 && c[2] > c[0] && c[3] > c[1]) {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let (ox0, oy0, ox1, oy1) = (x0.max(c[0]), y0.max(c[1]), x1.min(c[2]), y1.min(c[3]));
        if !(ox1 > ox0 && oy1 > oy0) {
            return (0.0, 0.0, 0.0, 0.0);
        }
        (ox0, oy0, ox1, oy1)
    }

    /// Device-pixel bounds `[x0, y0, x1, y1]` this instance contributes to an enclosing isolated
    /// layer (`render/layers.rs`), intersected with `self.clip`. Includes non-uber records painted
    /// in the layer pass (`Kind::Effect` with bleed `params[2].max(0) + 1`, `Kind::BackdropBlur` with `1`).
    #[inline]
    pub fn layer_bounds(&self) -> [f32; 4] {
        if matches!(self.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
            return [0.0; 4];
        }
        let (x0, y0, x1, y1) = self.layer_bounds_non_scope();
        [x0, y0, x1, y1]
    }

    /// The pixels `[x0, y0, x1, y1)` whose centres lie in the quad `shader.wgsl` (`base_vs`) draws
    /// for this instance, within the reach of its clip and a `w × h` target. Empty (`[0; 4]`) for
    /// records that rasterize nothing in the uber shader, non-positive targets, or `NaN` bounds.
    #[inline]
    #[doc(hidden)]
    pub fn pixel_bounds(&self, w: i32, h: i32) -> [i32; 4] {
        if w <= 0 || h <= 0 {
            return [0; 4];
        }
        // A rotated glyph gets a 1 px margin for trig rounding between CPU and GPU.
        let Some((x0, y0, x1, y1)) = self.bounds_core::<false>(1.0) else { return [0; 4] };
        // Centres in [lo, hi): the rasterizer's top-left rule.
        // Reject empty, inverted, or `NaN` quad/clip bounds so `.max`/`.min` cannot mask `NaN`
        // into viewport edges; infinite spans such as `[-inf, +inf]` still clamp cleanly below.
        // `ceil(a).min(ceil(b)) == ceil(a.min(b))`, and when `x0 >= c[0]` or `c[0] <= 0.5` the
        // clip floor cannot exceed `ceil(x0 - 0.5).max(0.0)`.
        let c = self.clip;
        if !(x1 > x0 && y1 > y0 && c[2] > c[0] && c[3] > c[1]) {
            return [0; 4];
        }
        let x0_ceil = (x0 - 0.5).ceil();
        let y0_ceil = (y0 - 0.5).ceil();
        let px0 = if x0 >= c[0] || c[0] <= 0.5 { x0_ceil } else { x0_ceil.max((c[0] - 0.5).floor()) }.max(0.0);
        let py0 = if y0 >= c[1] || c[1] <= 0.5 { y0_ceil } else { y0_ceil.max((c[1] - 0.5).floor()) }.max(0.0);
        let px1 = (x1 - 0.5).min(c[2] + 0.5).ceil();
        let py1 = (y1 - 0.5).min(c[3] + 0.5).ceil();
        // Cast with saturating `f32 as i32` before clamping to `0..=w` / `0..=h` so rounding
        // `w`/`h` through `f32` past `2^24` cannot drop the last column/row or exceed the target.
        let ix0 = (px0 as i32).clamp(0, w);
        let iy0 = (py0 as i32).clamp(0, h);
        let ix1 = (px1 as i32).clamp(0, w);
        let iy1 = (py1 as i32).clamp(0, h);
        if !(ix1 > ix0 && iy1 > iy0) {
            return [0; 4];
        }
        [ix0, iy0, ix1, iy1]
    }
}

#[cfg(test)]
#[path = "bounds_tests.rs"]
mod bounds_tests;
