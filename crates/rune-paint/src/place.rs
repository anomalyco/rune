//! Where an instance keeps device-pixel positions, kind by kind. Moving an instance
//! ([`Instance::translate`]) and hashing it against an origin ([`Instance::hash_relative`]) both
//! read this one table, so a kind that keeps a point somewhere new is named once.

#![forbid(unsafe_code)]

use std::hash::Hasher;

use crate::instance::{Instance, Kind, word};

/// A clip edge at or past this magnitude is open (`NO_CLIP`): it never moves, and hashes as is.
const OPEN_EDGE: f32 = 1e6;

/// The `[x, y]` pairs of an instance's vec4 fields that hold device-pixel points, besides
/// `rect.xy` (always) and the clip's closed edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Points {
    pub radii_xy: bool,
    pub radii_zw: bool,
    pub border_xy: bool,
    pub border_zw: bool,
    pub uv_xy: bool,
}

impl Points {
    /// Bitmask of 32-bit word indices in [`Instance`] that hold device-pixel x-coordinates
    /// besides `rect.x` and `clip`'s x edges.
    #[inline]
    pub const fn x_words_mask(self) -> u32 {
        let Self { radii_xy, radii_zw, border_xy, border_zw, uv_xy } = self;
        let mut mask = 0u32;
        if radii_xy { mask |= 1 << word::RADII; }
        if radii_zw { mask |= 1 << (word::RADII + 2); }
        if border_xy { mask |= 1 << word::BORDER.start; }
        if border_zw { mask |= 1 << (word::BORDER.start + 2); }
        if uv_xy { mask |= 1 << word::UV; }
        mask
    }

    /// Bitmask of 32-bit word indices in [`Instance`] that hold device-pixel y-coordinates
    /// besides `rect.y` and `clip`'s y edges.
    #[inline]
    pub const fn y_words_mask(self) -> u32 {
        let Self { radii_xy, radii_zw, border_xy, border_zw, uv_xy } = self;
        let mut mask = 0u32;
        if radii_xy { mask |= 1 << (word::RADII + 1); }
        if radii_zw { mask |= 1 << (word::RADII + 3); }
        if border_xy { mask |= 1 << (word::BORDER.start + 1); }
        if border_zw { mask |= 1 << (word::BORDER.start + 3); }
        if uv_xy { mask |= 1 << (word::UV + 1); }
        mask
    }

    /// Bitmask of 32-bit word indices in [`Instance`] that hold device-pixel x- or y-coordinates
    /// besides `rect.xy` and `clip`.
    #[inline]
    pub const fn xy_words_mask(self) -> u32 {
        self.x_words_mask() | self.y_words_mask()
    }
}

impl Instance {
    /// Which of this instance's fields hold device-pixel points. Every kind is matched with no
    /// wildcard arm, so a new kind has to say where it keeps its points before it compiles.
    #[inline]
    #[doc(hidden)]
    pub fn points(&self) -> Points {
        let none = Points::default();
        let Some(kind) = self.kind() else { return none };
        match kind {
            // Endpoints `a` and `b`.
            Kind::Segment => Points { radii_xy: true, radii_zw: true, ..none },
            // Corners `a` and `b`, and `c` in `uv.xy`.
            Kind::Triangle => Points { radii_xy: true, radii_zw: true, uv_xy: true, ..none },
            // A glyph drawn from its outline (`radii.w > 0`) keeps its pen in `radii.xy`; an atlas
            // glyph keeps flags there.
            Kind::Glyph => Points { radii_xy: self.radii[3] > 0.0, ..none },
            // A wrapped image (`params.w > 1.5`) keeps its placed rect's origin in `border.xy`.
            Kind::Image => Points { border_xy: self.params[3] > 1.5, ..none },
            // A hole (`El::cutout_circle`, `radii.w > 0`) keeps its centre in `radii.xy`, unless
            // the scope is cached (`params.w == 1`), whose `radii` name its node; a turned scope
            // keeps its pivot in `border.zw`.
            Kind::Layer => Points {
                radii_xy: self.params[3] != 1.0 && self.radii[3] > 0.0,
                border_zw: !self.is_affine_layer() && !self.is_perspective_layer() && self.border[1] != 0.0,
                ..none
            },
            // Everything else they place is relative to `rect`.
            Kind::Rect
            | Kind::Shadow
            | Kind::Inset
            | Kind::Gradient
            | Kind::Dashed
            | Kind::Radial
            | Kind::LayerEnd
            | Kind::Effect
            | Kind::BackdropBlur => none,
        }
    }

    /// Moves every point this instance places by `(dx, dy)` device pixels, but not its clip. An
    /// axis that doesn't move keeps its bits.
    #[inline]
    #[doc(hidden)]
    pub fn translate_geometry(&mut self, dx: f32, dy: f32) {
        let p = self.points();
        let pair = |v: &mut [f32; 4], at: usize| {
            nudge(&mut v[at], dx);
            nudge(&mut v[at + 1], dy);
        };
        pair(&mut self.rect, 0);
        if p.radii_xy { pair(&mut self.radii, 0); }
        if p.radii_zw { pair(&mut self.radii, 2); }
        if p.border_xy { pair(&mut self.border, 0); }
        if p.border_zw { pair(&mut self.border, 2); }
        if p.uv_xy { pair(&mut self.uv, 0); }
        if self.kind() == Some(Kind::Layer) && (dx != 0.0 || dy != 0.0) {
            if self.is_affine_layer() {
                let [delta_x, delta_y] = affine_translation_delta(self.border, [dx, dy]);
                nudge_affine(&mut self.uv[0], delta_x);
                nudge_affine(&mut self.uv[1], delta_y);
            } else if self.is_perspective_layer() {
                let h = [
                    self.border[0], self.border[1], self.uv[0],
                    self.border[2], self.border[3], self.uv[1],
                    self.fill[0], self.fill[1], self.fill[2],
                ];
                let t = crate::homography::translate_homography_3x3(h, dx, dy);
                self.border = [t[0], t[1], t[3], t[4]];
                self.uv[0] = t[2];
                self.uv[1] = t[5];
                self.fill[0] = t[6];
                self.fill[1] = t[7];
                self.fill[2] = t[8];
            }
        }
    }

    /// Moves every point this instance places by `(dx, dy)` device pixels, its clip's closed
    /// edges included (an open `NO_CLIP` edge stays put).
    #[inline]
    #[doc(hidden)]
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.translate_geometry(dx, dy);
        for (k, edge) in self.clip.iter_mut().enumerate() {
            if edge.abs() < OPEN_EDGE {
                nudge(edge, if k & 1 == 0 { dx } else { dy });
            }
        }
    }

    /// Hashes this instance as it sits relative to `origin`: two that differ only by a move hash
    /// alike. Points (and `rect`'s size) are quantized to 1/64 px; everything else hashes by its
    /// bits.
    #[doc(hidden)]
    pub fn hash_relative<H: Hasher>(&self, origin: [f32; 2], h: &mut H) {
        let q = |v: f32| (v * 64.0).round() as i64;
        let p = self.points();
        h.write_i64(q(self.rect[0] - origin[0]));
        h.write_i64(q(self.rect[1] - origin[1]));
        h.write_i64(q(self.rect[2]));
        h.write_i64(q(self.rect[3]));
        let field = |h: &mut H, v: [f32; 4], xy: bool, zw: bool| {
            for (k, c) in v.into_iter().enumerate() {
                if (k < 2 && xy) || (k >= 2 && zw) {
                    h.write_i64(q(c - origin[k & 1]));
                } else {
                    h.write_u32(c.to_bits());
                }
            }
        };
        field(h, self.radii, p.radii_xy, p.radii_zw);
        if self.is_perspective_layer() {
            let raw = [
                self.border[0], self.border[1], self.uv[0],
                self.border[2], self.border[3], self.uv[1],
                self.fill[0], self.fill[1], self.fill[2],
            ];
            let rel = crate::homography::translate_homography_3x3(raw, -origin[0], -origin[1]);
            let ql = |v: f32| (f64::from(v) * 1024.0).round() as i64;
            let bits = |v: f32| if v == 0.0 { 0u32 } else { v.to_bits() };
            h.write_u32(bits(rel[6]));
            h.write_u32(bits(rel[7]));
            h.write_i64(ql(rel[8]));
            h.write_u32(self.fill[3].to_bits());
            h.write_i64(ql(rel[0]));
            h.write_i64(ql(rel[1]));
            h.write_i64(ql(rel[3]));
            h.write_i64(ql(rel[4]));
            field(h, self.params, false, false);
            h.write_i64(q(rel[2]));
            h.write_i64(q(rel[5]));
            h.write_u32(self.uv[2].to_bits());
            h.write_u32(self.uv[3].to_bits());
        } else {
            field(h, self.fill, false, false);
            field(h, self.border, p.border_xy, p.border_zw);
            field(h, self.params, false, false);
            if self.is_affine_layer() {
                let q64 = |v: f64| (v * 64.0).round() as i64;
                let [delta_x, delta_y] = affine_translation_delta(self.border, origin);
                h.write_i64(q64(f64::from(self.uv[0]) + affine_delta_step(self.uv[0], -delta_x)));
                h.write_i64(q64(f64::from(self.uv[1]) + affine_delta_step(self.uv[1], -delta_y)));
                h.write_u32(self.uv[2].to_bits());
                h.write_u32(self.uv[3].to_bits());
            } else {
                field(h, self.uv, p.uv_xy, false);
            }
        }
        for (k, edge) in self.clip.into_iter().enumerate() {
            if edge.abs() < OPEN_EDGE {
                h.write_i64(q(edge - origin[k & 1]));
            } else {
                h.write_u32(edge.to_bits());
            }
        }
        for word in self.fade {
            h.write_u32(word);
        }
    }
}

/// Conjugation translation delta `[dx - (a * dx + b * dy), dy - (c * dx + d * dy)]` for
/// `T(dx, dy) * A * T(-dx, -dy)`, evaluated in `f64` to avoid near-identity cancellation and
/// premature `f32` overflow before adding into `Instance::uv`.
#[inline(always)]
fn affine_translation_delta([a, b, c, d]: [f32; 4], [dx, dy]: [f32; 2]) -> [f64; 2] {
    let (a, b, c, d) = (f64::from(a), f64::from(b), f64::from(c), f64::from(d));
    let (dx, dy) = (f64::from(dx), f64::from(dy));
    [dx - (a * dx + b * dy), dy - (c * dx + d * dy)]
}

/// Snaps a conjugation delta to `f32` storage precision when both `delta` and `v + delta` stay
/// finite with the same finiteness as the exact `f64` sum, so `Instance::translate_geometry` and
/// `Instance::hash_relative` cancel the exact same rounded step without spurious `f32` overflow.
#[inline(always)]
fn affine_delta_step(v: f32, delta: f64) -> f64 {
    let rounded = delta as f32;
    if rounded.is_finite()
        && (v + rounded).is_finite()
        && ((f64::from(v) + delta) as f32).is_finite()
    {
        f64::from(rounded)
    } else {
        delta
    }
}

#[inline(always)]
fn nudge_affine(v: &mut f32, delta: f64) {
    let step = affine_delta_step(*v, delta);
    if step != 0.0 {
        *v = (f64::from(*v) + step) as f32;
    }
}

#[inline(always)]
fn nudge(v: &mut f32, d: f32) {
    if d != 0.0 {
        *v += d;
    }
}

