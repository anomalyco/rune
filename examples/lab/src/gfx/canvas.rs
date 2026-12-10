//! Per-canvas frame context: the lab state, the canvas's origin, scale and presence, and the effect
//! layers that anchor to the nodes they decorate.

use rune_fx::{FxLayer, Rect, Shape};

use crate::Lab;
use crate::knobs::{FX_COLORS, Scene};

#[derive(Clone, Copy)]
pub(super) enum Anchor {
    Under(u8),
    Over(u8),
    /// Over everything in the canvas.
    Top,
}

pub(super) struct Lay {
    pub(super) layer: FxLayer,
    pub(super) scene: Scene,
    pub(super) anchor: Anchor,
}

/// One canvas on screen this frame.
pub(super) struct Cv<'a> {
    pub(super) s: &'a Lab,
    pub(super) sc: Scene,
    pub(super) t: f32,
    pub(super) now: f64,
    pub(super) scale: f32,
    pub(super) origin: [f32; 2],
    /// Canvas opacity (presence): lights and effects scale with it.
    pub(super) a: f32,
    pub(super) pointer: Option<[f32; 2]>,
    pub(super) reduced: bool,
    pub(super) viewport: Rect,
}

impl Cv<'_> {
    pub(super) fn k(&self, id: &str) -> f32 {
        self.s.k(self.sc, id)
    }
    pub(super) fn on(&self, id: &str) -> bool {
        self.s.on(self.sc, id)
    }
    /// Canvas points → window points.
    pub(super) fn w(&self, p: [f32; 2]) -> [f32; 2] {
        [self.origin[0] + p[0], self.origin[1] + p[1]]
    }
    /// Canvas points → device pixels.
    pub(super) fn px(&self, p: [f32; 2]) -> [f32; 2] {
        let q = self.w(p);
        [q[0] * self.scale, q[1] * self.scale]
    }
    pub(super) fn rounded(&self, r: Rect, radius: f32) -> Shape {
        Shape::rounded(self.origin[0] + r.x, self.origin[1] + r.y, r.w, r.h, radius)
    }
    /// The whole viewport; the stage scissor clips it, so full-stage effects don't stop at the canvas edge.
    pub(super) fn everywhere(&self) -> Shape {
        let v = self.viewport;
        Shape::rounded(v.x, v.y, v.w, v.h, 0.0)
    }
    pub(super) fn capsule(&self, r: Rect) -> Shape {
        Shape::capsule(self.origin[0] + r.x, self.origin[1] + r.y, r.w, r.h)
    }
    pub(super) fn circle(&self, c: [f32; 3]) -> Shape {
        let q = self.w([c[0], c[1]]);
        Shape::circle(q[0], q[1], c[2])
    }
    pub(super) fn swatch(&self) -> u32 {
        FX_COLORS[(self.k("color") as usize).min(FX_COLORS.len() - 1)]
    }
}
