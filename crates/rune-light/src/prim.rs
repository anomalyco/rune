//! [`Prim`] and [`Light`]: the lit primitive and the light, in device pixels, with their builders.

#![forbid(unsafe_code)]

use crate::{FLAG_EMISSIVE, FLAG_GI_HINT, FLAG_OCCLUDER, FLAG_POLYGON, FLAG_RAISED, FLAG_RING, FLAG_UNLIT};

/// One lit primitive, in device pixels. Mirrors Rune's `Instance` rect/radii plus lighting fields.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prim {
    /// x, y, w, h (tight axis-aligned bounding box for [`FLAG_POLYGON`] and [`FLAG_RING`]).
    pub rect: [f32; 4],
    /// top-left, top-right, bottom-right, bottom-left for rounded rects; `[edge_start, edge_count, 0, 0]`
    /// for [`FLAG_POLYGON`]; `[outer_radius, inner_radius, 0, 0]` for [`FLAG_RING`].
    pub radii: [f32; 4],
    /// bottom z, top z, bevel width, bevel height
    pub z: [f32; 4],
    /// gloss, roughness, flags, unused
    pub mat: [f32; 4],
    /// linear emitted radiance rgb (GI), unused
    pub emit: [f32; 4],
    /// albedo rgb for bounce, unused
    pub albedo: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Prim>() == 96);
    assert!(std::mem::offset_of!(Prim, rect) == 0);
    assert!(std::mem::offset_of!(Prim, radii) == 16);
    assert!(std::mem::offset_of!(Prim, z) == 32);
    assert!(std::mem::offset_of!(Prim, mat) == 48);
    assert!(std::mem::offset_of!(Prim, emit) == 64);
    assert!(std::mem::offset_of!(Prim, albedo) == 80);
};

impl Prim {
    /// A flat surface (receives light, casts nothing).
    pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Prim {
        Prim {
            rect: [x, y, w, h],
            radii: [0.0; 4],
            z: [0.0, 0.0, 0.0, 0.0],
            mat: [0.0, 0.6, 0.0, 0.0],
            emit: [0.0; 4],
            albedo: [0.5, 0.5, 0.5, 0.0],
        }
    }

    /// A flat circular surface centred at `(cx, cy)` with `radius` in device pixels.
    ///
    /// Non-finite centres or non-positive/non-finite radii return a zero-sized flat primitive.
    pub fn circle(cx: f32, cy: f32, radius: f32) -> Prim {
        let r = sanitize_nonneg(radius);
        let d = r * 2.0;
        if !cx.is_finite() || !cy.is_finite() || r <= 0.0 || !d.is_finite() {
            return Prim::rect(0.0, 0.0, 0.0, 0.0);
        }
        Prim::rect(cx - r, cy - r, d, d).radius(r)
    }

    /// A flat circular annulus (ring) centred at `(cx, cy)` between `inner_radius` and
    /// `outer_radius` in device pixels, evaluated analytically with no [`crate::PolygonBuffer`].
    ///
    /// When `inner_radius <= 0.0` (or non-finite), this falls back to [`Prim::circle`]. When
    /// `outer_radius <= inner_radius`, `outer_radius <= 0.0`, or coordinates are non-finite, an
    /// empty ring primitive is returned that casts and receives nothing.
    pub fn ring(cx: f32, cy: f32, inner_radius: f32, outer_radius: f32) -> Prim {
        let outer = sanitize_nonneg(outer_radius);
        let inner = sanitize_nonneg(inner_radius);
        let d = outer * 2.0;
        if !cx.is_finite() || !cy.is_finite() || outer <= 0.0 || !d.is_finite() || inner >= outer {
            return Prim::rect(0.0, 0.0, 0.0, 0.0).set(FLAG_RING, true);
        }
        if inner <= 0.0 {
            return Prim::circle(cx, cy, outer);
        }
        Prim::rect(cx - outer, cy - outer, d, d)
            .radii([outer, inner, 0.0, 0.0])
            .set(FLAG_RING, true)
    }

    pub(crate) fn from_polygon_range(rect: [f32; 4], start: u32, count: u32) -> Prim {
        Prim::rect(rect[0], rect[1], rect[2], rect[3])
            .radii([start as f32, count as f32, 0.0, 0.0])
            .set(FLAG_POLYGON, true)
    }

    pub fn radius(mut self, r: f32) -> Prim {
        self.radii = [r; 4];
        self
    }

    pub fn radii(mut self, r: [f32; 4]) -> Prim {
        self.radii = r;
        self
    }

    /// Sit on a surface at height `z` (a chip on a card): the base for `raised`, and the receiver height.
    pub fn on(mut self, z: f32) -> Prim {
        self.z[0] = z;
        self.z[1] = z;
        self
    }

    /// Stand `height` px proud of its base and cast shadows.
    pub fn raised(mut self, height: f32) -> Prim {
        self.z[1] = self.z[0] + height;
        self.set(FLAG_OCCLUDER, height > 0.0)
    }

    /// Float between `bottom` and `top` (a popover): its shadow detaches from it.
    pub fn floating(mut self, bottom: f32, top: f32) -> Prim {
        self.z[0] = bottom;
        self.z[1] = top;
        self.set(FLAG_OCCLUDER, true)
    }

    /// Bevel the edge: `width` px of rounded shoulder rising `height` px, for normals and highlights.
    pub fn bevel(mut self, width: f32, height: f32) -> Prim {
        self.z[2] = width;
        self.z[3] = height;
        self.set(FLAG_RAISED, width > 0.0)
    }

    pub fn gloss(mut self, gloss: f32, roughness: f32) -> Prim {
        self.mat[0] = gloss;
        self.mat[1] = roughness;
        self
    }

    /// Glow with linear radiance `rgb` (feeds the GI pass; the pixel itself is never darkened).
    pub fn emissive(mut self, rgb: [f32; 3]) -> Prim {
        self.emit = [rgb[0], rgb[1], rgb[2], 0.0];
        let on = rgb.iter().any(|c| *c > 0.0);
        self.set(FLAG_EMISSIVE, on)
    }

    /// Draw this surface at its designed colour: no ambient, direct light, GI or specular on its own pixels (text
    /// on it too); exposure and the air in front (shafts, bulbs) still apply. With `emissive`, a glowing element
    /// that lights its neighbours but keeps its hue under a lamp.
    ///
    /// ```
    /// use rune_light::{FLAG_EMISSIVE, FLAG_UNLIT, Prim};
    ///
    /// let glow = Prim::rect(16.0, 16.0, 80.0, 32.0)
    ///     .emissive([0.06, 0.32, 1.7])
    ///     .unlit();
    /// assert_eq!(glow.flags() & (FLAG_EMISSIVE | FLAG_UNLIT), FLAG_EMISSIVE | FLAG_UNLIT);
    /// ```
    pub fn unlit(self) -> Prim {
        self.set(FLAG_UNLIT, true)
    }

    /// Turn this rect into a GI hint: the region where the extra emission texture may glow (around an electric
    /// border, say), so the cascades' sphere tracing slows down there instead of stepping over it.
    pub fn gi_hint(mut self) -> Prim {
        let shape = self.flags() & (FLAG_POLYGON | FLAG_RING);
        self.mat[2] = (FLAG_GI_HINT | shape) as f32;
        self
    }

    pub fn albedo(mut self, rgb: [f32; 3]) -> Prim {
        self.albedo = [rgb[0], rgb[1], rgb[2], 0.0];
        self
    }

    pub fn flags(&self) -> u32 {
        self.mat[2] as u32
    }

    fn set(mut self, flag: u32, on: bool) -> Prim {
        let f = if on { self.flags() | flag } else { self.flags() & !flag };
        self.mat[2] = f as f32;
        self
    }

    /// From a Rune uber-quad instance's rect and radii (device px); lighting fields start flat.
    pub fn from_rune(rect: [f32; 4], radii: [f32; 4]) -> Prim {
        Prim::rect(rect[0], rect[1], rect[2], rect[3]).radii(radii)
    }
}

/// A light, in device pixels. `z` is height above the UI plane.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    /// x, y, z, source radius
    pub pos: [f32; 4],
    /// linear rgb × intensity, range
    pub color: [f32; 4],
    /// spot axis (unit), half-angle (0 = point)
    pub axis: [f32; 4],
    /// shafts, bulb glow, specular, softness
    pub extra: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Light>() == 64);
    assert!(std::mem::offset_of!(Light, pos) == 0);
    assert!(std::mem::offset_of!(Light, color) == 16);
    assert!(std::mem::offset_of!(Light, axis) == 32);
    assert!(std::mem::offset_of!(Light, extra) == 48);
};

impl Light {
    pub fn point(x: f32, y: f32, z: f32) -> Light {
        Light {
            pos: [x, y, z, 12.0],
            color: [1.0, 1.0, 1.0, 2400.0],
            axis: [0.0, 0.0, -1.0, 0.0],
            extra: [0.0, 0.0, 1.0, 1.0],
        }
    }

    /// Linear colour; intensity is separate.
    pub fn color(mut self, rgb: [f32; 3]) -> Light {
        let i = self.intensity_of();
        self.color[0] = sanitize_nonneg(rgb[0]);
        self.color[1] = sanitize_nonneg(rgb[1]);
        self.color[2] = sanitize_nonneg(rgb[2]);
        self.intensity(i)
    }

    /// Irradiance 1.0 at 200 device px from the source (before n·l).
    pub fn intensity(mut self, i: f32) -> Light {
        let target = f64::from(sanitize_nonneg(i));
        let r = f64::from(sanitize_nonneg(self.color[0]));
        let g = f64::from(sanitize_nonneg(self.color[1]));
        let b = f64::from(sanitize_nonneg(self.color[2]));
        let cur = r.max(g).max(b);
        if cur > 0.0 && target > 0.0 {
            self.color[0] = ((r / cur) * target) as f32;
            self.color[1] = ((g / cur) * target) as f32;
            self.color[2] = ((b / cur) * target) as f32;
        } else {
            self.color[..3].copy_from_slice(&[0.0; 3]);
        }
        self
    }

    fn intensity_of(&self) -> f32 {
        sanitize_nonneg(self.color[0]).max(sanitize_nonneg(self.color[1])).max(sanitize_nonneg(self.color[2]))
    }

    /// Source radius: bigger sources throw softer, wider penumbrae and broader highlights.
    pub fn radius(mut self, r: f32) -> Light {
        self.pos[3] = r;
        self
    }

    /// Where the light fades to nothing (windowed inverse square).
    pub fn range(mut self, r: f32) -> Light {
        self.color[3] = r;
        self
    }

    /// Aim a torch-profile cone (Arcade's Outbreak beam) along `axis` with `half_angle` radians.
    pub fn spot(mut self, axis: [f32; 3], half_angle: f32) -> Light {
        let x = f64::from(axis[0]);
        let y = f64::from(axis[1]);
        let z = f64::from(axis[2]);
        let len = (x * x + y * y + z * z).sqrt();
        let dir = if len.is_finite() && len > 0.0 {
            [(x / len) as f32, (y / len) as f32, (z / len) as f32]
        } else {
            [0.0, 0.0, -1.0]
        };
        self.axis = [dir[0], dir[1], dir[2], half_angle];
        self
    }

    /// God rays: in-scatter strength of the air term (flatland wedges at the light's height).
    pub fn shafts(mut self, s: f32) -> Light {
        self.extra[0] = s;
        self
    }

    /// Show the source itself as a soft bloom.
    pub fn bulb(mut self, g: f32) -> Light {
        self.extra[1] = g;
        self
    }

    pub fn specular(mut self, s: f32) -> Light {
        self.extra[2] = s;
        self
    }

    /// Multiplies the radius for shadows only.
    pub fn softness(mut self, s: f32) -> Light {
        self.extra[3] = s;
        self
    }

    /// Scales the whole light (fade in/out: lights cool, never cut).
    pub fn scaled(mut self, k: f32) -> Light {
        for c in &mut self.color[..3] {
            *c *= k;
        }
        self.extra[0] *= k;
        self.extra[1] *= k;
        self
    }
}

fn sanitize_nonneg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[cfg(test)]
#[path = "prim_tests.rs"]
mod tests;
