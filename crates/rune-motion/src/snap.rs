//! Two-edge 1/64 device-pixel snapping.
//!
//! Snap both edges, then derive the size. Snapping origin and size separately makes a stationary
//! edge flicker by one quantum as the other edge moves.

use crate::value::Rect;

/// Precomputed 1/64 device-pixel snapping factor for a single `scale`.
///
/// Hoists finiteness/sign checks and stores the exact IEEE-754 normal reciprocal `1.0 / (64 * scale)`
/// whenever both `scale` and `q = 64 * scale` are exact normal powers of two whose reciprocal is
/// also normal (`0.5`, `1.0`, `2.0`, `4.0`, ... up to `2^120`). For those scales, multiplying by
/// `inv_q_pow2` is IEEE-754 bit-identical to dividing by `q` (zero `fdiv`); all other scales
/// (e.g. `1.0520834`, `1.25`, `1.5`, subnormals, and `2^121` where `1 / q` is subnormal) keep exact
/// `/ q`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct SnapScale {
    scale: f32,
    /// `64.0 * scale`, or `0.0` when `scale` is non-finite, `<= 0.0`, or overflows `64.0 * scale`.
    q: f32,
    /// Exact normal `1.0 / q` for exact power-of-two `scale`/`q`, or `0.0` to use exact `/ q`.
    inv_q_pow2: f32,
}

impl SnapScale {
    /// Precomputes snapping parameters for `scale` without executing any floating-point division.
    #[inline]
    pub const fn new(scale: f32) -> Self {
        if !scale.is_finite() || scale <= 0.0 {
            return Self { scale, q: 0.0, inv_q_pow2: 0.0 };
        }
        let q = 64.0 * scale;
        if !q.is_finite() {
            return Self { scale, q: 0.0, inv_q_pow2: 0.0 };
        }
        let s_bits = scale.to_bits();
        let q_bits = q.to_bits();
        let q_exp = q_bits >> 23;
        // Positive `scale`/`q` with zero mantissa and biased `q_exp in 1..=253` guarantees both
        // `q = 2^(q_exp - 127)` and `1.0 / q = 2^(127 - q_exp)` are strictly normal powers of two.
        let inv_q_pow2 = if (s_bits & 0x007f_ffff) == 0
            && (q_bits & 0x007f_ffff) == 0
            && q_exp >= 1
            && q_exp <= 253
        {
            f32::from_bits(0x7f00_0000 - q_bits)
        } else {
            0.0
        };
        Self { scale, q, inv_q_pow2 }
    }

    /// Returns the original `scale` passed to [`Self::new`].
    #[inline]
    pub const fn scale(self) -> f32 {
        self.scale
    }

    /// Returns the cached `64.0 * scale` factor, or `0.0` when snapping is disabled.
    #[inline]
    pub const fn q(self) -> f32 {
        self.q
    }

    /// Whether this scale uses exact power-of-two reciprocal multiplication instead of `/ q`.
    #[inline]
    pub const fn is_pow2(self) -> bool {
        self.inv_q_pow2 != 0.0
    }

    /// Returns the exact normal reciprocal `1.0 / (64.0 * scale)` for power-of-two scales, or
    /// `0.0` when callers must keep exact `/ q`.
    #[inline]
    pub const fn inv_q_pow2(self) -> f32 {
        self.inv_q_pow2
    }

    /// Returns the exact normal reciprocal `1.0 / scale` for power-of-two scales (IEEE-754
    /// bit-identical to `/ scale`), or `0.0` when callers must keep exact `/ scale`.
    #[inline]
    pub const fn inv_scale_pow2(self) -> f32 {
        self.inv_q_pow2 * 64.0
    }

    /// Rounds `v` points to the 1/64 device-pixel grid using a prechecked power-of-two `q` and
    /// nonzero reciprocal `inv_q` from [`Self::q`] and [`Self::inv_q_pow2`].
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn grid_pow2(v: f32, q: f32, inv_q: f32) -> f32 {
        if !v.is_finite() {
            return 0.0;
        }
        let scaled = v * q;
        if !scaled.is_finite() {
            return v;
        }
        let snapped = scaled.round() * inv_q;
        if snapped.is_finite() { snapped } else { v }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    fn grid_div(v: f32, q: f32) -> f32 {
        if !v.is_finite() {
            return 0.0;
        }
        let scaled = v * q;
        if !scaled.is_finite() {
            return v;
        }
        let snapped = scaled.round() / q;
        if snapped.is_finite() { snapped } else { v }
    }

    /// Rounds `v` points to the 1/64 device-pixel grid (bit-identical to [`grid`]).
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn grid(self, v: f32) -> f32 {
        if self.inv_q_pow2 != 0.0 {
            Self::grid_pow2(v, self.q, self.inv_q_pow2)
        } else if self.q != 0.0 {
            Self::grid_div(v, self.q)
        } else if v.is_finite() {
            v
        } else {
            0.0
        }
    }

    /// Snaps raw edges `[left, top, right, bottom]` to the 1/64 px grid without deriving width/height.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn snap_edges_raw(self, e: [f32; 4]) -> [f32; 4] {
        if self.inv_q_pow2 != 0.0 {
            let (q, inv) = (self.q, self.inv_q_pow2);
            [
                Self::grid_pow2(e[0], q, inv),
                Self::grid_pow2(e[1], q, inv),
                Self::grid_pow2(e[2], q, inv),
                Self::grid_pow2(e[3], q, inv),
            ]
        } else if self.q != 0.0 {
            let q = self.q;
            [
                Self::grid_div(e[0], q),
                Self::grid_div(e[1], q),
                Self::grid_div(e[2], q),
                Self::grid_div(e[3], q),
            ]
        } else {
            [
                if e[0].is_finite() { e[0] } else { 0.0 },
                if e[1].is_finite() { e[1] } else { 0.0 },
                if e[2].is_finite() { e[2] } else { 0.0 },
                if e[3].is_finite() { e[3] } else { 0.0 },
            ]
        }
    }

    /// Snaps edges `[left, top, right, bottom]` and derives the rectangle (bit-identical to
    /// [`snap_edges`]).
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn snap_edges(self, e: [f32; 4]) -> Rect {
        let s = self.snap_edges_raw(e);
        Rect::from_edges(s[0], s[1], s[2], s[3])
    }

    /// Snaps a rectangle's four edges to the 1/64 px grid and derives its size from them.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn snap_rect(self, r: Rect) -> Rect {
        self.snap_edges(r.edges())
    }
}

/// Rounds `v` points to the 1/64 device-pixel grid at `scale` device pixels per point.
/// Non-finite `v` returns `0.0`; invalid `scale` or overflow returns `v` unchanged.
#[inline]
pub fn grid(v: f32, scale: f32) -> f32 {
    SnapScale::new(scale).grid(v)
}

/// Snaps a rectangle's four edges to the 1/64 px grid and derives its size from them.
#[inline]
pub fn snap_rect(r: Rect, scale: f32) -> Rect {
    SnapScale::new(scale).snap_rect(r)
}

/// Snaps edges given directly (left, top, right, bottom).
#[inline]
pub fn snap_edges(e: [f32; 4], scale: f32) -> Rect {
    SnapScale::new(scale).snap_edges(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stationary_bottom_edge_never_moves() {
        // Top edge animates continuously; bottom stays at 200.3. Two-edge snapping keeps the bottom
        // exactly fixed, where snapping (y, h) separately would wobble it.
        let bottom = 200.3f32;
        let fixed = grid(bottom, 2.0);
        let mut separate = std::collections::HashSet::new();
        for i in 0..1000 {
            let top = 10.0 + i as f32 * 0.0137;
            let r = snap_rect(Rect::from_edges(0.0, top, 10.0, bottom), 2.0);
            assert_eq!(r.y + r.h, fixed);
            let (y, h) = (grid(top, 2.0), grid(bottom - top, 2.0));
            separate.insert((y + h).to_bits());
        }
        assert!(separate.len() > 1, "the naive way should wobble, proving the test bites");
    }

    #[test]
    fn snap_scale_matches_reference_bit_for_bit() {
        fn ref_grid(v: f32, scale: f32) -> f32 {
            if !v.is_finite() {
                return 0.0;
            }
            if !scale.is_finite() || scale <= 0.0 {
                return v;
            }
            let q = 64.0 * scale;
            let scaled = v * q;
            if !q.is_finite() || !scaled.is_finite() {
                return v;
            }
            let snapped = scaled.round() / q;
            if snapped.is_finite() { snapped } else { v }
        }

        for s in [0.5_f32, 1.0, 2.0, 4.0, f32::from_bits(1 << 23), f32::from_bits(247 << 23)] {
            assert!(SnapScale::new(s).is_pow2(), "expected pow2 fast path for scale={s}");
        }
        for s in [
            1.052_083_4_f32,
            1.25,
            1.5,
            0.0,
            -0.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::from_bits(0x0008_0000),
            f32::from_bits(248 << 23),
            f32::from_bits(249 << 23),
        ] {
            assert!(!SnapScale::new(s).is_pow2(), "expected exact division path for scale={s:?}");
        }

        let vals = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -0.0,
            -1e-20,
            1e-20,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            0.5 / 64.0,
            -0.5 / 64.0,
            0.3,
            -0.3,
            12.34,
            200.3,
            1024.0 + 1.0 / 128.0,
            1e7,
            1e38,
            f32::MAX,
            f32::MIN,
        ];
        let mut scales = vec![
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -0.0,
            -1.0,
            f32::from_bits(1),
            f32::from_bits(0x0008_0000),
            2.3e-41,
            1.052_083_4,
            1.25,
            1.5,
            f32::MAX,
        ];
        scales.extend((1u32..=254).map(|e| f32::from_bits(e << 23)));
        for s in scales {
            let snap = SnapScale::new(s);
            let (inv_q, inv_s) = (snap.inv_q_pow2(), snap.inv_scale_pow2());
            if snap.is_pow2() {
                assert!(inv_q != 0.0 && inv_s != 0.0, "scale={s:?}");
            } else {
                assert_eq!(inv_q.to_bits(), 0.0_f32.to_bits(), "scale={s:?}");
                assert_eq!(inv_s.to_bits(), 0.0_f32.to_bits(), "scale={s:?}");
            }
            for v in vals {
                assert_eq!(snap.grid(v).to_bits(), ref_grid(v, s).to_bits(), "scale={s:?} v={v:?}");
                if inv_q != 0.0 {
                    assert_eq!(
                        SnapScale::grid_pow2(v, snap.q(), inv_q).to_bits(),
                        ref_grid(v, s).to_bits(),
                        "grid_pow2 scale={s:?} v={v:?}"
                    );
                    if v.is_nan() {
                        assert!((v * inv_s).is_nan());
                    } else {
                        assert_eq!(
                            (v * inv_s).to_bits(),
                            (v / s).to_bits(),
                            "inv_s scale={s:?} v={v:?}"
                        );
                    }
                }
            }
            let r = snap.snap_edges([0.3, -0.0, 200.3, f32::NAN]);
            let e = Rect::from_edges(
                ref_grid(0.3, s),
                ref_grid(-0.0, s),
                ref_grid(200.3, s),
                ref_grid(f32::NAN, s),
            );
            assert_eq!(
                r.edges().map(f32::to_bits),
                e.edges().map(f32::to_bits),
                "edges scale={s:?}"
            );
            let raw = snap.snap_edges_raw([0.3, -0.0, 200.3, f32::NAN]);
            assert_eq!(
                Rect::from_edges(raw[0], raw[1], raw[2], raw[3]).edges().map(f32::to_bits),
                r.edges().map(f32::to_bits),
                "raw edges scale={s:?}"
            );
        }
    }

    #[test]
    fn grid_idempotent_below_2_pow_22_and_drifts_above() {
        for s in [1.0_f32, 1.052_083_4, 1.25, 1.5, 1.75, 2.0] {
            let snap = SnapScale::new(s);
            let q = snap.q();
            assert!(q > 0.0 && q <= 1.0e30);
            for (lo, hi) in [(0_i32, 4_096), (4_190_000, 4_194_304)] {
                for k in lo..hi {
                    for sign in [1_i32, -1] {
                        let e = (k * sign) as f32 / q;
                        if (e * q).abs() < 4_194_304.0 {
                            assert_eq!(snap.grid(e).to_bits(), e.to_bits(), "s={s} k={}", k * sign);
                        }
                    }
                }
            }
        }
        // In [2^22, 2^23), ulp(k) == 0.5 so round-half-away-from-zero can drift by 1 quantum.
        let snap = SnapScale::new(1.052_083_4);
        let e = 8_380_080.0_f32 / snap.q();
        assert_ne!(snap.grid(e).to_bits(), e.to_bits());
    }
}
