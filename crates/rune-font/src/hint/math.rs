use core::num::Wrapping;
use core::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use crate::be::round_f32_to_i32;

/// Re-export of the crate's signed 2.14 fixed-point unit-vector/coordinate type.
pub use crate::be::F2Dot14;

/// `1.0` in signed 2.14 fixed-point representation.
pub const ONE_14: i32 = 0x4000;
/// `sqrt(2) / 2` in 2.14 fixed-point (used as the `S45ROUND` grid period).
const SQRT2_HALF_14: i32 = 0x2D41;
/// `head.flags` bit 3: force `ppem` to integer values before scaling hinted glyphs.
const HEAD_FLAG_FORCE_INTEGER_PPEM: u16 = 1 << 3;

/// Signed 26.6 fixed-point number (1/64 px precision) used by the TrueType hinting VM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct F26Dot6(pub i32);

impl F26Dot6 {
    /// `0.0` in 26.6 fixed-point.
    pub const ZERO: Self = Self(0);
    /// `1.0` in 26.6 fixed-point (`64`).
    pub const ONE: Self = Self(64);

    /// Wraps a raw 26.6 signed integer.
    #[inline]
    pub const fn from_raw(raw: i32) -> Self {
        Self(raw)
    }

    /// Returns the raw 26.6 signed integer.
    #[inline]
    pub const fn to_raw(self) -> i32 {
        self.0
    }

    /// Converts an integer pixel value into 26.6 fixed-point (wrapping on overflow).
    #[inline]
    pub const fn from_i32(value: i32) -> Self {
        Self(value.wrapping_shl(6))
    }

    /// Rounds to the nearest integer pixel (half toward `+inf`, matching FreeType).
    #[inline]
    pub const fn to_i32(self) -> i32 {
        self.0.wrapping_add(32) >> 6
    }

    /// Converts an `f32` pixel value to the nearest representable 26.6 fixed-point value.
    #[inline]
    pub const fn from_f32(value: f32) -> Self {
        Self(round_f32_to_i32(value * 64.0))
    }

    /// Converts to `f32` pixels.
    #[inline]
    pub const fn to_f32(self) -> f32 {
        self.0 as f32 * (1.0 / 64.0)
    }

    /// Wrapping addition in 26.6 fixed-point.
    #[inline]
    pub const fn wrapping_add(self, rhs: Self) -> Self {
        Self(self.0.wrapping_add(rhs.0))
    }

    /// Wrapping subtraction in 26.6 fixed-point.
    #[inline]
    pub const fn wrapping_sub(self, rhs: Self) -> Self {
        Self(self.0.wrapping_sub(rhs.0))
    }

    /// Wrapping negation in 26.6 fixed-point.
    #[inline]
    pub const fn wrapping_neg(self) -> Self {
        Self(self.0.wrapping_neg())
    }

    /// Wrapping absolute value in 26.6 fixed-point.
    #[inline]
    pub const fn wrapping_abs(self) -> Self {
        Self(self.0.wrapping_abs())
    }

    /// Floors toward `-inf` to the nearest integer pixel.
    #[inline]
    pub const fn floor(self) -> Self {
        Self(floor_26(self.0))
    }

    /// Ceilings toward `+inf` to the nearest integer pixel.
    #[inline]
    pub const fn ceil(self) -> Self {
        Self(ceil_26(self.0))
    }

    /// Rounds to the nearest integer pixel (half toward `+inf`).
    #[inline]
    pub const fn round(self) -> Self {
        Self(round_26(self.0))
    }
}

impl Add for F26Dot6 {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
}

impl Sub for F26Dot6 {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl AddAssign for F26Dot6 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.0 = self.0.wrapping_add(rhs.0);
    }
}

impl SubAssign for F26Dot6 {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.0 = self.0.wrapping_sub(rhs.0);
    }
}

impl Neg for F26Dot6 {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self {
        self.wrapping_neg()
    }
}

/// 2D point in 26.6 fixed-point pixel coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point26 {
    pub x: F26Dot6,
    pub y: F26Dot6,
}

impl Point26 {
    /// Origin `(0, 0)`.
    pub const ZERO: Self = Self {
        x: F26Dot6::ZERO,
        y: F26Dot6::ZERO,
    };

    /// Creates a new `Point26`.
    #[inline]
    pub const fn new(x: F26Dot6, y: F26Dot6) -> Self {
        Self { x, y }
    }

    /// Rounds both coordinates to the nearest integer pixel.
    #[inline]
    pub const fn round(self) -> Self {
        Self {
            x: self.x.round(),
            y: self.y.round(),
        }
    }
}

/// 2D integer vector used for unscaled font-unit points and 2.14 unit vectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointI32 {
    pub x: i32,
    pub y: i32,
}

impl PointI32 {
    /// Unit vector along `+X` in 2.14 fixed-point.
    pub const UNIT_X: Self = Self { x: ONE_14, y: 0 };

    /// Creates a new `PointI32`.
    #[inline]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Floors a raw 26.6 value toward `-inf`.
#[inline]
pub const fn floor_26(x: i32) -> i32 {
    x & !63
}

/// Rounds a raw 26.6 value to the nearest integer pixel (half toward `+inf`).
#[inline]
pub const fn round_26(x: i32) -> i32 {
    x.wrapping_add(32) & !63
}

/// Ceilings a raw 26.6 value toward `+inf`.
#[inline]
pub const fn ceil_26(x: i32) -> i32 {
    x.wrapping_add(63) & !63
}

#[inline]
const fn round_pad(x: i32, step: i32) -> i32 {
    x.wrapping_add(step / 2) & !(step - 1)
}

/// Computes `(a * b) / c` with rounding to nearest (ties away from zero), matching `FT_MulDiv`.
///
/// Returns signed `0x7FFF_FFFF` when `c == 0`.
#[inline]
pub const fn mul_div(a: i32, b: i32, c: i32) -> i32 {
    let neg = (a < 0) ^ (b < 0) ^ (c < 0);
    let au = a.unsigned_abs() as u64;
    let bu = b.unsigned_abs() as u64;
    let cu = c.unsigned_abs() as u64;
    let q = match au.wrapping_mul(bu).wrapping_add(cu >> 1).checked_div(cu) {
        Some(v) => v,
        None => 0x7FFF_FFFF,
    };
    if neg {
        (q as i32).wrapping_neg()
    } else {
        q as i32
    }
}

/// Computes `(a * b) / c` truncated toward zero, matching `FT_MulDiv_No_Round`.
///
/// Returns signed `0x7FFF_FFFF` when `c == 0`.
#[inline]
pub const fn mul_div_no_round(a: i32, b: i32, c: i32) -> i32 {
    let neg = (a < 0) ^ (b < 0) ^ (c < 0);
    let au = a.unsigned_abs() as u64;
    let bu = b.unsigned_abs() as u64;
    let cu = c.unsigned_abs() as u64;
    let q = match au.wrapping_mul(bu).checked_div(cu) {
        Some(v) => v,
        None => 0x7FFF_FFFF,
    };
    if neg {
        (q as i32).wrapping_neg()
    } else {
        q as i32
    }
}

/// Signed 16.16 fixed-point multiplication with rounding, matching `FT_MulFix`.
#[inline]
pub const fn mul_16dot16(a: i32, b: i32) -> i32 {
    let ab = (a as i64) * (b as i64);
    let bias = 0x8000 + (ab >> 63);
    ((ab + bias) >> 16) as i32
}

/// Signed 16.16 fixed-point division with rounding, matching `FT_DivFix`.
#[inline]
pub const fn div_16dot16(a: i32, b: i32) -> i32 {
    let neg = (a < 0) ^ (b < 0);
    let au = a.unsigned_abs() as u64;
    let bu = b.unsigned_abs() as u64;
    let q = match (au << 16).wrapping_add(bu >> 1).checked_div(bu) {
        Some(v) => v,
        None => 0x7FFF_FFFF,
    };
    if neg {
        (q as i32).wrapping_neg()
    } else {
        q as i32
    }
}

/// Multiplies two `F26Dot6` values with rounding (matching TrueType `MUL`).
#[inline]
pub const fn mul_26dot6(a: F26Dot6, b: F26Dot6) -> F26Dot6 {
    F26Dot6(mul_div(a.0, b.0, 64))
}

/// Divides two `F26Dot6` values with rounding to nearest.
///
/// TrueType's `DIV` opcode truncates toward zero and uses [`mul_div_no_round`] directly.
#[inline]
pub const fn div_26dot6(a: F26Dot6, b: F26Dot6) -> F26Dot6 {
    F26Dot6(mul_div(a.0, 64, b.0))
}

/// Multiplies a scalar by a 2.14 fixed-point value with rounding, matching `TT_MulFix14`.
#[inline]
pub const fn mul14(a: i32, b: i32) -> i32 {
    let mut v = (a as i64) * (b as i64);
    v += 0x2000 + (v >> 63);
    (v >> 14) as i32
}

/// Computes the 2D dot product `(ax * bx + ay * by)` scaled by `2^-14`, matching `TT_DotFix14`.
#[inline]
pub const fn dot14(ax: i32, ay: i32, bx: i32, by: i32) -> i32 {
    let mut v = ((ax as i64) * (bx as i64)).wrapping_add((ay as i64) * (by as i64));
    v = v.wrapping_add(0x2000 + (v >> 63));
    (v >> 14) as i32
}

/// Normalizes `(x, y)` to a unit vector in signed 2.14 fixed-point, matching `FT_Vector_NormLen`.
///
/// Returns `(0, 0)` when both components are zero.
pub fn normalize14(x: i32, y: i32) -> PointI32 {
    const ZERO: Wrapping<u32> = Wrapping(0);
    let (mut sx, mut sy) = (Wrapping(1i32), Wrapping(1i32));
    let mut ux = Wrapping(x as u32);
    let mut uy = Wrapping(y as u32);
    if x < 0 {
        ux = ZERO - ux;
        sx = -sx;
    }
    if y < 0 {
        uy = ZERO - uy;
        sy = -sy;
    }
    if ux == ZERO {
        let ry = if uy.0 > 0 {
            (sy * Wrapping(0x1_0000) / Wrapping(4)).0
        } else {
            0
        };
        return PointI32::new(x / 4, ry);
    }
    if uy == ZERO {
        let rx = if ux.0 > 0 {
            (sx * Wrapping(0x1_0000) / Wrapping(4)).0
        } else {
            0
        };
        return PointI32::new(rx, y / 4);
    }
    let mut len = if ux > uy {
        ux + (uy >> 1)
    } else {
        uy + (ux >> 1)
    };
    let lz = len.0.leading_zeros() as usize;
    let extra = usize::from(len >= (Wrapping(0xAAAA_AAAAu32) >> lz));
    let shift = (lz as i32) - (15 + extra as i32);
    if shift > 0 {
        let s = shift as usize;
        ux <<= s;
        uy <<= s;
        len = if ux > uy {
            ux + (uy >> 1)
        } else {
            uy + (ux >> 1)
        };
    } else if shift < 0 {
        let s = (-shift) as usize;
        ux >>= s;
        uy >>= s;
        len >>= s;
    }
    let mut b = Wrapping(0x1_0000i32) - Wrapping(len.0 as i32);
    let wx = Wrapping(ux.0 as i32);
    let wy = Wrapping(uy.0 as i32);
    let mut u;
    let mut v;
    let mut iter = 0u32;
    loop {
        u = Wrapping((wx + ((wx * b) >> 16)).0 as u32);
        v = Wrapping((wy + ((wy * b) >> 16)).0 as u32);
        let mut z = Wrapping(-((u * u + v * v).0 as i32)) / Wrapping(0x200);
        z = z * ((Wrapping(0x1_0000) + b) >> 8) / Wrapping(0x1_0000);
        b += z;
        iter += 1;
        if z <= Wrapping(0) || iter >= 16 {
            break;
        }
    }
    PointI32::new(
        (Wrapping(u.0 as i32) * sx / Wrapping(4)).0,
        (Wrapping(v.0 as i32) * sy / Wrapping(4)).0,
    )
}

/// Active TrueType rounding mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RoundMode {
    /// Round to nearest integer grid line (`RTG`).
    #[default]
    Grid,
    /// Round to nearest half-grid line (`RTHG`).
    HalfGrid,
    /// Round to nearest half- or full-pixel grid line (`RTDG`).
    DoubleGrid,
    /// Round toward zero to integer grid line (`RDTG`).
    DownToGrid,
    /// Round away from zero to integer grid line (`RUTG`).
    UpToGrid,
    /// Disable rounding (`ROFF`).
    Off,
    /// Parametric super-rounding with period in `{0.5, 1, 2}` px (`SROUND`).
    Super,
    /// Parametric super-rounding scaled by `sqrt(2) / 2` (`S45ROUND`).
    Super45,
}

/// TrueType graphics-state rounding configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundState {
    pub mode: RoundMode,
    pub threshold: i32,
    pub phase: i32,
    pub period: i32,
}

impl Default for RoundState {
    #[inline]
    fn default() -> Self {
        Self {
            mode: RoundMode::Grid,
            threshold: 0,
            phase: 0,
            period: 64,
        }
    }
}

impl RoundState {
    /// Configures super-rounding (`SROUND` when `is_45 == false`, `S45ROUND` when `true`).
    pub fn set_super(&mut self, selector: i32, is_45: bool) {
        let grid_period = if is_45 { SQRT2_HALF_14 } else { ONE_14 };
        let period = match selector & 0xC0 {
            0x00 => grid_period / 2,
            0x80 => grid_period * 2,
            _ => grid_period,
        };
        let phase = match selector & 0x30 {
            0x00 => 0,
            0x10 => period / 4,
            0x20 => period / 2,
            _ => period * 3 / 4,
        };
        let threshold = if (selector & 0x0F) == 0 {
            period - 1
        } else {
            ((selector & 0x0F) - 4) * period / 8
        };
        self.period = period >> 8;
        self.phase = phase >> 8;
        self.threshold = threshold >> 8;
        self.mode = if is_45 {
            RoundMode::Super45
        } else {
            RoundMode::Super
        };
    }

    /// Rounds `distance` according to the active [`RoundMode`], preserving sign symmetry as in
    /// FreeType/skrifa.
    pub const fn round(self, distance: F26Dot6) -> F26Dot6 {
        let d = distance.0;
        let out = match self.mode {
            RoundMode::Grid => {
                if d >= 0 {
                    clamp_non_neg(round_26(d))
                } else {
                    clamp_non_pos(round_26(d.wrapping_neg()).wrapping_neg())
                }
            }
            RoundMode::HalfGrid => {
                if d >= 0 {
                    clamp_non_neg(floor_26(d).wrapping_add(32))
                } else {
                    clamp_non_pos(floor_26(d.wrapping_neg()).wrapping_add(32).wrapping_neg())
                }
            }
            RoundMode::DoubleGrid => {
                if d >= 0 {
                    clamp_non_neg(round_pad(d, 32))
                } else {
                    clamp_non_pos(round_pad(d.wrapping_neg(), 32).wrapping_neg())
                }
            }
            RoundMode::DownToGrid => {
                if d >= 0 {
                    clamp_non_neg(floor_26(d))
                } else {
                    clamp_non_pos(floor_26(d.wrapping_neg()).wrapping_neg())
                }
            }
            RoundMode::UpToGrid => {
                if d >= 0 {
                    clamp_non_neg(ceil_26(d))
                } else {
                    clamp_non_pos(ceil_26(d.wrapping_neg()).wrapping_neg())
                }
            }
            RoundMode::Off => d,
            RoundMode::Super => {
                let adj = self.threshold.wrapping_sub(self.phase);
                let mask = self.period.wrapping_neg();
                if d >= 0 {
                    let v = (d.wrapping_add(adj) & mask).wrapping_add(self.phase);
                    if v < 0 { self.phase } else { v }
                } else {
                    let v = (adj.wrapping_sub(d) & mask)
                        .wrapping_neg()
                        .wrapping_sub(self.phase);
                    if v > 0 { self.phase.wrapping_neg() } else { v }
                }
            }
            RoundMode::Super45 => {
                if self.period <= 0 {
                    d
                } else {
                    let adj = self.threshold.wrapping_sub(self.phase);
                    if d >= 0 {
                        let v = (d.wrapping_add(adj) / self.period)
                            .wrapping_mul(self.period)
                            .wrapping_add(self.phase);
                        if v < 0 { self.phase } else { v }
                    } else {
                        let v = (adj.wrapping_sub(d) / self.period)
                            .wrapping_mul(self.period)
                            .wrapping_neg()
                            .wrapping_sub(self.phase);
                        if v > 0 { self.phase.wrapping_neg() } else { v }
                    }
                }
            }
        };
        F26Dot6(out)
    }
}

#[inline]
const fn clamp_non_neg(v: i32) -> i32 {
    if v < 0 { 0 } else { v }
}

#[inline]
const fn clamp_non_pos(v: i32) -> i32 {
    if v > 0 { 0 } else { v }
}

/// Computes the FreeType/skrifa 16.16 scale converting unscaled font units to `F26Dot6` pixels.
///
/// Returns `None` if `ppem` is non-positive/non-finite, `units_per_em == 0`, or the resulting
/// signed 16.16 scale overflows `i32`.
#[inline]
pub fn compute_hinted_scale(ppem: f32, units_per_em: u16, head_flags: u16) -> Option<i32> {
    if !ppem.is_finite() || ppem <= 0.0 || ppem >= 33_554_432.0 || units_per_em == 0 {
        return None;
    }
    let eff_ppem = if (head_flags & HEAD_FLAG_FORCE_INTEGER_PPEM) != 0 {
        F26Dot6::from_f32(ppem).round().to_f32()
    } else {
        ppem
    };
    let num = (eff_ppem * 64.0) as i64;
    let den = units_per_em as i64;
    i32::try_from(((num << 16) + (den >> 1)) / den).ok()
}

/// Computes the rounded integer PPEM reported by `MPPEM` and used by `DELTAP`/`DELTAC`.
#[inline]
pub const fn compute_rounded_ppem(scale: i32, units_per_em: u16) -> i32 {
    mul_16dot16(scale, units_per_em as i32).wrapping_add(32) >> 6
}

/// Scales an unscaled font-unit integer to `F26Dot6` pixels using a scale from
/// [`compute_hinted_scale`].
#[inline]
pub const fn scale_funit(value: i32, scale: i32) -> F26Dot6 {
    F26Dot6(mul_16dot16(value, scale))
}
