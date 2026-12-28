//! Scaled snap-layer pose tracking, affine rest maps, and horizontal shift verification helpers
//! split from `pixel_snap.rs`.

use super::{RIGID_EPS, round};

/// A scaled layer's drawn rect (device px, less its rigid translation) and composed scale.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct LayerPose {
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub sc: f32,
}

/// A node with its own scale, which heads a scaled layer.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Layer {
    #[doc(hidden)] pub pose: LayerPose,
    #[doc(hidden)] pub seen: u32,
    #[doc(hidden)] pub phase: LayerPhase,
    /// Rests it has left, each its pose there and the weight its correction was drawn with
    /// when the layer left it: the two heaviest, fading out.
    #[doc(hidden)] pub outs: [(LayerPose, f32); 2],
}

/// Whether a scaled layer moves or holds, and since when.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum LayerPhase {
    /// It moved, last at `last`: no correction to the grid.
    Moving { last: f64 },
    /// It holds where it came to rest at `since`, its correction easing in over `SETTLE`.
    Rest { since: f64 },
}

/// A scaled layer's snapping this frame, handed down its subtree.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LayerSnap {
    /// Weight of the snap where the layer is now: 0 while it moves, easing to 1 once it holds.
    #[doc(hidden)] pub to: f32,
    /// Weight of the snap to the unscaled grid: 1 while the scale moves the layer's edges and
    /// points of the window by no more than 1/16 px, fading out over the pixel before, so a
    /// scale settling at 1 lands without a jump.
    #[doc(hidden)] pub near: f32,
    /// The corrections drawn at rests the layer left, fading out: each maps a device px
    /// coordinate now to where it was at that rest (`x * a + b` per axis), with its weight.
    #[doc(hidden)] pub outs: [([f32; 4], f32); 2],
    /// The layer's rigid translation (device px).
    #[doc(hidden)] pub rigid: [f32; 2],
    /// Effective rigid shift (device px) recorded when this layer opened.
    #[doc(hidden)] pub shift: [f32; 2],
    /// Integer vertical scroll-reflow wrap shift (device px) subtracted from `cur` in `layer`.
    #[doc(hidden)] pub shift_y: f32,
}

impl LayerSnap {
    #[inline]
    #[doc(hidden)] pub fn is_settled(&self) -> bool {
        self.to == 1.0 && self.outs[0].1 == 0.0 && self.outs[1].1 == 0.0
    }

    #[inline]
    #[doc(hidden)] pub fn eq_bits(&self, other: &Self) -> bool {
        self.to.to_bits() == other.to.to_bits()
            && self.near.to_bits() == other.near.to_bits()
            && self.rigid.map(f32::to_bits) == other.rigid.map(f32::to_bits)
            && self.shift.map(f32::to_bits) == other.shift.map(f32::to_bits)
            && self.shift_y.to_bits() == other.shift_y.to_bits()
            && self.outs[0].1.to_bits() == other.outs[0].1.to_bits()
            && self.outs[1].1.to_bits() == other.outs[1].1.to_bits()
            && self.outs[0].0.map(f32::to_bits) == other.outs[0].0.map(f32::to_bits)
            && self.outs[1].0.map(f32::to_bits) == other.outs[1].0.map(f32::to_bits)
    }

    #[inline]
    #[doc(hidden)] pub fn hash_base_bits(&self, h: &mut impl std::hash::Hasher) {
        for v in [self.to, self.near, self.shift_y] {
            h.write_u32(v.to_bits());
        }
        for (map, w) in self.outs {
            for v in map {
                h.write_u32(v.to_bits());
            }
            h.write_u32(w.to_bits());
        }
    }

    /// Order-independent 64-bit XOR mask for this layer's vertical `[rigid[1], shift[1]]`,
    /// mixed into `inh_base` after `fold_layer_snap` / `fold_sticky_band` so `shift::plan`
    /// can unmask a settled vertical scroll of a scaled layer while all other consumers still
    /// observe every change.
    #[inline(always)]
    #[doc(hidden)] pub fn y_mix(&self) -> u64 {
        use std::hash::Hasher;
        let (r1, s1) = (self.rigid[1].to_bits(), self.shift[1].to_bits());
        if (r1 | s1) == 0 {
            return 0;
        }
        let mut h = rune_motion::Fx::default();
        h.write_u8(0x64);
        h.write_u64(u64::from(r1) | (u64::from(s1) << 32));
        let m = h.finish();
        if m == 0 { 1 } else { m }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn hash_bits(&self, h: &mut impl std::hash::Hasher) {
        self.hash_base_bits(h);
        for v in [self.rigid[0], self.shift[0], self.rigid[1], self.shift[1]] {
            h.write_u32(v.to_bits());
        }
    }

    /// True when both `self` (current) and `prev` are settled with identical non-X snap state and
    /// rigid X is either unchanged or shifted rigidly by exact integer `ddx_px`.
    #[inline]
    #[doc(hidden)] pub fn horizontal_shift_ok(&self, prev: &Self, ddx_px: f32) -> bool {
        self.is_settled()
            && prev.is_settled()
            && self.near.to_bits() == prev.near.to_bits()
            && self.shift_y.to_bits() == prev.shift_y.to_bits()
            && self.rigid[1].to_bits() == prev.rigid[1].to_bits()
            && self.shift[1].to_bits() == prev.shift[1].to_bits()
            && (self.shift[0] - round(self.rigid[0])).abs() <= RIGID_EPS
            && (prev.shift[0] - round(prev.rigid[0])).abs() <= RIGID_EPS
            && ((self.rigid[0].to_bits() == prev.rigid[0].to_bits()
                && self.shift[0].to_bits() == prev.shift[0].to_bits())
                || (self.rigid[0] == prev.rigid[0] + ddx_px
                    && self.shift[0] == prev.shift[0] + ddx_px))
    }

    /// True when both `self` (current) and `prev` are settled without partial `near` blending,
    /// share identical non-Y snap state, track the subtree's `old_ry` / `new_ry` rigid vertical
    /// translation, and stepped `shift[1]` by exact integer `shift_y`.
    #[inline]
    #[doc(hidden)] pub fn vertical_shift_ok(&self, prev: &Self, old_ry: f32, new_ry: f32, shift_y: f32) -> bool {
        self.is_settled()
            && prev.is_settled()
            && (self.near == 0.0 || self.near == 1.0)
            && self.near.to_bits() == prev.near.to_bits()
            && self.shift_y.to_bits() == prev.shift_y.to_bits()
            && self.rigid[0].to_bits() == prev.rigid[0].to_bits()
            && self.shift[0].to_bits() == prev.shift[0].to_bits()
            && (self.shift[1] - round(self.rigid[1])).abs() <= RIGID_EPS
            && (prev.shift[1] - round(prev.rigid[1])).abs() <= RIGID_EPS
            && self.rigid[1] == new_ry
            && prev.rigid[1] == old_ry
            && self.shift[1] - prev.shift[1] == shift_y
    }
}

#[doc(hidden)] pub const IDENTITY: [f32; 4] = [1.0, 0.0, 1.0, 0.0];

#[doc(hidden)] pub const NO_LAYER: LayerSnap = LayerSnap {
    to: 0.0,
    near: 0.0,
    outs: [(IDENTITY, 0.0); 2],
    rigid: [0.0; 2],
    shift: [0.0; 2],
    shift_y: 0.0,
};

/// The largest distance between matching edges.
#[doc(hidden)] pub fn far(a: [f32; 4], b: [f32; 4]) -> f32 {
    (0..4).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max)
}

/// The map `x * a + b` per axis that takes `from`'s edges to `to`'s, falling back to
/// `to.sc / from.sc` on degenerate (`|w| <= 1e-3`) axes so zero-size wrappers track scale moves.
#[doc(hidden)] pub fn affine(from: LayerPose, to: LayerPose) -> [f32; 4] {
    let mut map = IDENTITY;
    for a in 0..2 {
        let (w, to_w) = (from.rect[a + 2] - from.rect[a], to.rect[a + 2] - to.rect[a]);
        let k = if w.abs() > 1e-3 {
            to_w / w
        } else if from.sc > 1e-6 && to.sc.is_finite() {
            to.sc / from.sc
        } else {
            1.0
        };
        (map[a * 2], map[a * 2 + 1]) = (k, (f64::from(to.rect[a]) - f64::from(from.rect[a]) * f64::from(k)) as f32);
    }
    map
}

/// The map `x * a + b` per axis from `unscaled` to `r` under uniform scale `sc`.
#[doc(hidden)] pub fn scale_map(unscaled: [f32; 4], r: [f32; 4], sc: f32) -> [f32; 4] {
    if !sc.is_finite() {
        return IDENTITY;
    }
    let (k, mid) = (f64::from(sc), |e: [f32; 4], a: usize| 0.5 * (f64::from(e[a]) + f64::from(e[a + 2])));
    [sc, (mid(r, 0) - mid(unscaled, 0) * k) as f32, sc, (mid(r, 1) - mid(unscaled, 1) * k) as f32]
}

/// How far `map` moves a point of a window `size` across at most (device px).
#[doc(hidden)] pub fn reach(map: [f32; 4], size: [f32; 2]) -> f32 {
    (0..2)
        .map(|a| map[a * 2 + 1].abs().max(((map[a * 2] - 1.0) * size[a] + map[a * 2 + 1]).abs()))
        .fold(0.0, f32::max)
}

/// Whether any enclosing scroll viewport above `node_idx` (stopping at `El::above`) is actively
/// moving on either axis, so a scaled layer coming to rest inside it lands on the pixel grid at
/// once instead of easing over `SETTLE` and forcing full-page repaints during the scroll.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn enclosing_scroll_moving(
    tree: &crate::runtime::types::TreeState,
    scrolls: &crate::runtime::HashMap<rune_motion::NodeId, crate::runtime::types::ScrollState>,
    node_idx: usize,
) -> bool {
    if scrolls.is_empty() {
        return false;
    }
    let n = tree.node(node_idx);
    let mut cur = n.parent().filter(|_| n.above.is_none());
    while let Some(p) = cur {
        let pn = tree.node(p);
        let (axes_y, axes_x) = (pn.scroll.is_some(), pn.scroll_axes.x());
        if (axes_y || axes_x)
            && let Some(st) = scrolls.get(&pn.id)
            && (st.direct()
                || st.moving()
                || (axes_y && st.coast() != 0.0)
                || (axes_x && !matches!(st.x.motion, crate::runtime::types::XMotion::Rest)))
        {
            return true;
        }
        cur = pn.parent().filter(|_| pn.above.is_none());
    }
    false
}