//! Paint-time pixel snapping (`El::pixel_snap`). Layout stays fractional; only where a box's
//! fill, border and clips land on the device grid changes, so a 1.1 pt gap at 2× still draws
//! hard edges.
//!
//! Edges snap, not origin plus size: each of a box's four edges rounds to the nearest device
//! pixel, so two boxes that share an edge round it the same way and meet with no seam or
//! overlap. A box at least half a pixel across keeps at least one pixel; a thinner one keeps
//! its exact edges on that axis rather than vanish.
//!
//! Motion: a moving box's edges are corrected toward the rounding of where it comes to rest
//! (every track at its target), not of where it is, so it glides at full sub-pixel precision
//! with no stepping. When the rest changes, each edge eases from the correction it drew with
//! at that moment to the new rest's, in proportion to how far it has left to travel, so a
//! motion starts where the box was and its last frame is the snapped resting rect: no jump at
//! either end. Boxes that move together share their progress, so a child keeps its place
//! against its parent's edges as both glide. Translations that are not animation tracks
//! (scroll offsets, sticky shifts, rows growing above) move a whole subtree together: they snap
//! as one rounded translation, so the rows of a scrolling list stay crisp and keep their
//! spacing every frame. A scaled subtree doesn't snap while the scale moves its edges by a
//! pixel or more; over the last pixel of a scale settling at 1 the snap fades in, so it lands
//! without a jump either. Turned subtrees don't snap.
//!
//! Scaled layers: a node with its own scale (a zoomed canvas, a pressed button) heads a layer,
//! and its subtree snaps against the grid where the scale puts it once the layer holds still.
//! While the layer moves (a zoom, a pinch, a spring), its content draws at its exact sub-pixel
//! edges, except that each box lets go of its resting correction over the first pixel that box
//! moves, so content at the pivot stays put. Once the layer holds still the correction to the
//! grid eases in over [`SETTLE`], so a zoom ends with no pop. Nothing depends on where a box
//! sits against the pivot: whether the layer moves is how far it moves points of the window,
//! and how near its scale is to 1 is one value for the whole layer, how far the scale moves the
//! layer's edges or points of the window. Two layers that draw a point in the same place snap it alike, wherever each
//! is anchored, except while a scale is within a pixel of 1, where each lands on the unscaled
//! grid.
//!
//! Centring: a box whose resting edges sit centred in its parent's on an axis keeps equal
//! whole-pixel gaps to its parent's resting rounding there, and gives up to a pixel of its size
//! for it, as a 16 pt knob in a 20 pt track at 1.25× can't sit 2.5 px from each edge on whole
//! pixels. The gap rounds by size, not position, so the same control draws alike wherever it
//! sits. It is decided at rest, so a glide eases into and out of it.


use rune_motion::{NodeId, Presented, Rect};

use crate::runtime::HashMap;

/// How far each edge of a moving node is from where it comes to rest (device px), and that
/// resting rect (points), which keys its glide.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct Motion {
    by: [f32; 4],
    rest: [f32; 4],
    /// The scale `by` is drawn at: 1 for the unscaled rect, a layer's scale for the drawn one.
    k: f32,
}

/// `p`'s motion toward `rest`, the rect the scene gives while the node is moving. An anchored
/// element is placed from its anchor, not its frame, so its frame's motion doesn't move it; a
/// growth row draws its bottom edge at its top plus its current height.
pub(in crate::runtime) fn motion(p: &Presented, rest: Option<Rect>, s: f32, anchored: bool, growth_row: bool) -> Option<Motion> {
    let rest = rest.filter(|_| !anchored)?;
    let (a, b) = (p.rect.edges(), rest.edges());
    let mut by: [f32; 4] = core::array::from_fn(|k| (a[k] - b[k]) * s);
    if growth_row {
        by[3] = by[1];
    }
    Some(Motion { by, rest: b, k: 1.0 })
}

/// Like [`motion`], built from pre-snapped current and resting device-pixel edges (`r_now`,
/// `r_rest`) so `r_now - by == r_rest` bit-for-bit without ±1/64 px quantization drift when
/// paint-only offset snapping (`off_d_rest`) shifts the exact rect before 1/64 px quantization.
pub(in crate::runtime) fn motion_from_px(
    r_now: [f32; 4],
    r_rest: [f32; 4],
    rest_key: Rect,
    growth_row: bool,
) -> Motion {
    let mut by: [f32; 4] = core::array::from_fn(|k| r_now[k] - r_rest[k]);
    if growth_row {
        by[3] = by[1];
    }
    Motion { by, rest: rest_key.edges(), k: 1.0 }
}

/// Adds an animating `El::press_offset` residual `by_pt` (`current - target`, in points) onto `m`
/// (or builds a `Motion` from `raw_edges` in points), so pressed elements and their subtrees
/// glide sub-pixel smoothly and land snapped at rest.
pub(in crate::runtime) fn with_offset_motion(m: Option<Motion>, raw_edges: [f32; 4], by_pt: [f32; 2], s: f32) -> Option<Motion> {
    if by_pt == [0.0; 2] {
        return m;
    }
    let [dx, dy] = by_pt;
    Some(match m {
        Some(mut m) => {
            m.by[0] += dx * s;
            m.by[2] += dx * s;
            m.by[1] += dy * s;
            m.by[3] += dy * s;
            m.rest[0] -= dx;
            m.rest[2] -= dx;
            m.rest[1] -= dy;
            m.rest[3] -= dy;
            m
        }
        None => Motion {
            by: [dx * s, dy * s, dx * s, dy * s],
            rest: [raw_edges[0] - dx, raw_edges[1] - dy, raw_edges[2] - dx, raw_edges[3] - dy],
            k: 1.0,
        },
    })
}

/// Adds an animating `El::live_w_frac` / `El::live_h_frac` edge delta (`cur_edges - rest_edges`,
/// in points) onto `m`, so smoothed fractional bars glide sub-pixel smoothly and land snapped.
pub(in crate::runtime) fn with_frac_motion(m: Option<Motion>, cur_edges: [f32; 4], rest_edges: [f32; 4], s: f32) -> Option<Motion> {
    let by = core::array::from_fn(|k| (cur_edges[k] - rest_edges[k]) * s);
    if by == [0.0; 4] {
        return m;
    }
    Some(match m {
        Some(mut m) => {
            for k in 0..4 {
                m.by[k] += by[k];
                m.rest[k] += rest_edges[k] - cur_edges[k];
            }
            m
        }
        None => Motion { by, rest: rest_edges, k: 1.0 },
    })
}

/// How far a gliding box's top (device px) sits below its nearest whole pixel: its glyphs lay
/// out from that pixel (moved by the fraction its resting box sits off the grid, as at rest) and
/// move down by this ([`crate::text::TextSystem::set_glide`]), so they keep their place against
/// the box instead of stepping a pixel at a time, and its last frame lays out as rest does.
pub(in crate::runtime) fn text_glide(top: f32) -> f32 {
    let g = top - top.round();
    if g.abs() < 1.0 / 64.0 { 0.0 } else { g }
}

/// One moving node's glide: its edges' corrections go from `from` to `to` (the resting rect's
/// rounding) as their motion goes from `span` to 0.
#[derive(Clone, Copy)]
struct Glide {
    rest: [f32; 4],
    k: f32,
    /// Resting edges in device px, less the rigid translation.
    rest_px: [f32; 4],
    from: [f32; 4],
    to: [f32; 4],
    span: [f32; 4],
    seen: u32,
    /// The `paint_contained_self` resting origin (device px) this glide was computed against,
    /// or `[0.0; 2]` outside a `paint_contained_self` subtree.
    self_origin: [f32; 2],
    /// Paint-only whole-pixel offset snap delta (device px) this glide was computed against.
    off_d: [f32; 2],
    /// The parent's glide left and resting edges last frame, which edges with no span follow.
    follow: [f32; 4],
    parent: [f32; 4],
}

impl Glide {
    /// Edge `k`'s correction with `m` px left to travel. Past the start (a retarget that carries
    /// it further away) it holds the starting correction.
    fn at(&self, k: usize, to: f32, m: f32, follow: f32) -> f32 {
        to + (self.from[k] - to) * self.left(k, m, follow)
    }

    /// How much of edge `k`'s glide is left, 1 to 0. An edge that doesn't move goes with its
    /// parent's (`follow`), so its centring eases as the parent's edges glide around it.
    fn left(&self, k: usize, m: f32, follow: f32) -> f32 {
        if self.span[k].abs() > 1.0 / 64.0 { (m / self.span[k]).clamp(-1.0, 1.0) } else { follow }
    }
}

/// A box's edges (device px, less its rigid translation): `exact`, and `at` where it draws them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Rest {
    exact: [f32; 4],
    at: [f32; 4],
}

/// A box's edges where it comes to rest, which its children centre against, where it is now,
/// which a child that starts to glide measures the correction it drew with against, and how
/// much of each edge's glide is left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Parent {
    rest: Rest,
    now: Rest,
    left: [f32; 4],
}

impl Parent {
    /// Resting exact and snapped edges for child centre-snapping.
    #[inline]
    pub(in crate::runtime) fn rest(&self) -> Rest {
        self.rest
    }

    /// How far its exact resting top-left sits from where it rests snapped (device px), `rigid`
    /// as it was snapped with: where a text inside lays out from, at rest and through a glide alike.
    pub(in crate::runtime) fn exact_off(&self, rigid: [f32; 2]) -> [f32; 2] {
        core::array::from_fn(|a| self.rest.exact[a] + rigid[a] - self.rest.at[a] - round(rigid[a]))
    }

    /// Whether any edge of this parent is still gliding.
    #[inline]
    pub(in crate::runtime) fn left_moving(&self) -> bool {
        self.left != [0.0; 4]
    }

    /// Its bits, for `paint_keep`'s comparison of inherited snapping geometry.
    pub(in crate::runtime) fn hash_bits(&self, h: &mut impl std::hash::Hasher) {
        for v in self.rest.exact.iter().chain(&self.rest.at).chain(&self.now.exact).chain(&self.now.at).chain(&self.left) {
            h.write_u32(v.to_bits());
        }
    }
}

/// Rigid pixel-snap context (device px) passed to [`Glides::snapped`] and [`Glides::glide`].
#[derive(Clone, Copy, Default)]
pub(in crate::runtime) struct RigidSnap {
    pub(in crate::runtime) rigid: [f32; 2],
    pub(in crate::runtime) self_origin: [f32; 2],
    pub(in crate::runtime) self_delta: [f32; 2],
    pub(in crate::runtime) off_d_rest: [f32; 2],
    pub(in crate::runtime) off_d_now: [f32; 2],
    pub(in crate::runtime) parent_off_shift: [f32; 2],
}

impl RigidSnap {
    #[inline]
    pub(in crate::runtime) fn rigid_only(rigid: [f32; 2]) -> Self {
        Self { rigid, ..Self::default() }
    }
}

/// Paint-only whole-pixel snap delta (device px) for a single `El::offset` / `El::live_offset`
/// axis `v` (points) at `scale`: `round(v * scale) - v * scale`, or `0.0` for zero/non-finite.
#[inline]
pub(in crate::runtime) fn offset_delta_px(v: f32, scale: f32) -> f32 {
    if v == 0.0 || !v.is_finite() || scale <= 0.0 || !scale.is_finite() {
        0.0
    } else {
        round(v * scale) - v * scale
    }
}

/// Applies a paint-only offset snap delta `d_rest` (device px) to exact unquantized edges
/// `exact_edges` (points) before 1/64 px quantization, keeping `(y_base + off) * s + d_rest`
/// free of `snap_rect(y_base + off)`'s ±0.5/64 quantization wobble across fractional offsets.
#[inline]
pub(in crate::runtime) fn offset_snap_rect(
    exact_edges: [f32; 4],
    d_rest: [f32; 2],
    local_size: [f32; 2],
    scale: f32,
) -> [f32; 4] {
    let mut px = [
        quantize_px(exact_edges[0] * scale + d_rest[0]),
        quantize_px(exact_edges[1] * scale + d_rest[1]),
        quantize_px(exact_edges[2] * scale + d_rest[0]),
        quantize_px(exact_edges[3] * scale + d_rest[1]),
    ];
    for (axis, target) in local_size.into_iter().enumerate() {
        let target_px = quantize_px(target * scale);
        if ((px[axis + 2] - px[axis]) - target_px).abs() < 1.0 / 32.0 {
            px[axis + 2] = px[axis] + target_px;
        }
    }
    px
}

/// The glides of the nodes moving now and the scaled layers, owned by the runtime.
#[derive(Default)]
pub(in crate::runtime) struct Glides {
    glides: HashMap<NodeId, Glide>,
    /// One bit per [`glide_bit`] of each node in `glides` since its last prune: a node at rest
    /// whose bit is clear has no glide to let go of, so it skips the lookup.
    gliding: u64,
    layers: HashMap<NodeId, Layer>,
    /// This frame's layers, which `Inherit::layer` indexes from 1.
    now: Vec<LayerSnap>,
    frame: u32,
    t: f64,
    /// The window (device px).
    size: [f32; 2],
    /// A layer's correction still has a visible way to go.
    easing: bool,
}

/// Frames a glide outlives its node's last paint (a cached subtree, a removed node).
const KEEP: u32 = 120;

/// Seconds a still scaled layer's correction to the grid takes to ease in.
pub(in crate::runtime) const SETTLE: f64 = 0.1;

/// A scaled layer's drawn rect (device px, less its rigid translation) and composed scale.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LayerPose { rect: [f32; 4], sc: f32 }

/// A node with its own scale, which heads a scaled layer.
#[derive(Clone, Copy)]
struct Layer {
    pose: LayerPose,
    seen: u32,
    phase: LayerPhase,
    /// Rests it has left, each its pose there and the weight its correction was drawn with
    /// when the layer left it: the two heaviest, fading out.
    outs: [(LayerPose, f32); 2],
}

/// Whether a scaled layer moves or holds, and since when.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LayerPhase {
    /// It moved, last at `last`: no correction to the grid.
    Moving { last: f64 },
    /// It holds where it came to rest at `since`, its correction easing in over `SETTLE`.
    Rest { since: f64 },
}

/// A scaled layer's snapping this frame, handed down its subtree.
#[derive(Clone, Copy)]
struct LayerSnap {
    /// Weight of the snap where the layer is now: 0 while it moves, easing to 1 once it holds.
    to: f32,
    /// Weight of the snap to the unscaled grid: 1 while the scale moves the layer's edges and
    /// points of the window by no more than 1/16 px, fading out over the pixel before, so a
    /// scale settling at 1 lands without a jump.
    near: f32,
    /// The corrections drawn at rests the layer left, fading out: each maps a device px
    /// coordinate now to where it was at that rest (`x * a + b` per axis), with its weight.
    outs: [([f32; 4], f32); 2],
    /// The layer's rigid translation (device px).
    rigid: [f32; 2],
    /// Integer vertical scroll-reflow wrap shift (device px) subtracted from `cur` in `layer`.
    shift_y: f32,
}

const IDENTITY: [f32; 4] = [1.0, 0.0, 1.0, 0.0];

const NO_LAYER: LayerSnap = LayerSnap { to: 0.0, near: 0.0, outs: [(IDENTITY, 0.0); 2], rigid: [0.0; 2], shift_y: 0.0 };

/// The largest distance between matching edges.
fn far(a: [f32; 4], b: [f32; 4]) -> f32 {
    (0..4).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max)
}

/// The map `x * a + b` per axis that takes `from`'s edges to `to`'s, falling back to
/// `to.sc / from.sc` on degenerate (`|w| <= 1e-3`) axes so zero-size wrappers track scale moves.
fn affine(from: LayerPose, to: LayerPose) -> [f32; 4] {
    let mut map = IDENTITY;
    for a in 0..2 {
        let (w, to_w) = (from.rect[a + 2] - from.rect[a], to.rect[a + 2] - to.rect[a]);
        let k = if w.abs() > 1e-3 { to_w / w } else if from.sc > 1e-6 && to.sc.is_finite() { to.sc / from.sc } else { 1.0 };
        (map[a * 2], map[a * 2 + 1]) = (k, (f64::from(to.rect[a]) - f64::from(from.rect[a]) * f64::from(k)) as f32);
    }
    map
}

/// The map `x * a + b` per axis from `unscaled` to `r` under uniform scale `sc`.
fn scale_map(unscaled: [f32; 4], r: [f32; 4], sc: f32) -> [f32; 4] {
    if !sc.is_finite() { return IDENTITY; }
    let (k, mid) = (f64::from(sc), |e: [f32; 4], a: usize| 0.5 * (f64::from(e[a]) + f64::from(e[a + 2])));
    [sc, (mid(r, 0) - mid(unscaled, 0) * k) as f32, sc, (mid(r, 1) - mid(unscaled, 1) * k) as f32]
}

/// How far `map` moves a point of a window `size` across at most (device px).
fn reach(map: [f32; 4], size: [f32; 2]) -> f32 {
    (0..2).map(|a| map[a * 2 + 1].abs().max(((map[a * 2] - 1.0) * size[a] + map[a * 2 + 1]).abs())).fold(0.0, f32::max)
}

impl Glides {
    /// Called once before each paint pass, at animation time `t`, in a window `size` across
    /// (device px).
    pub(in crate::runtime) fn begin_frame(&mut self, t: f64, size: [f32; 2]) {
        self.frame = self.frame.wrapping_add(1);
        (self.t, self.size) = (t, size);
        self.now.clear();
        self.easing = false;
        let frame = self.frame;
        if !self.glides.is_empty() {
            self.glides.retain(|_, g| frame.wrapping_sub(g.seen) < KEEP);
            self.gliding = self.glides.keys().fold(0, |bits, &id| bits | glide_bit(id));
        }
        if !self.layers.is_empty() {
            self.layers.retain(|_, l| frame.wrapping_sub(l.seen) < KEEP);
        }
    }

    pub(in crate::runtime) fn rest(&mut self, node_index: &crate::runtime::NodeIndex) {
        self.glides.retain(|id, _| node_index.contains_key(id));
        self.gliding = self.glides.keys().fold(0, |bits, &id| bits | glide_bit(id));
        self.layers.retain(|id, _| node_index.contains_key(id));
        crate::runtime::rest::shrink_map(&mut self.glides, 16);
        crate::runtime::rest::shrink_map(&mut self.layers, 16);
        crate::runtime::rest::shrink_vec(&mut self.now, 16);
    }

    /// Whether a scaled layer's correction is still easing in or out: the last paint asks for
    /// another frame.
    pub(in crate::runtime) fn easing(&self) -> bool {
        self.easing
    }

    /// Node `id` has its own scale and heads a layer: `r` is its drawn rect and `unscaled` the
    /// same rect before the scales on it and above it (device px edges), and `rigid` its rigid
    /// translation (device px). `cached` content snaps without easing, as its raster isn't
    /// redrawn while the correction eases. The returned index goes in `Inherit::layer`.
    /// Vertical rigid translation (device px) recorded when `layer` opened, if any.
    #[inline]
    pub(in crate::runtime) fn layer_rigid_y(&self, layer: u32) -> Option<f32> {
        layer.checked_sub(1).and_then(|i| self.now.get(i as usize)).map(|l| l.rigid[1])
    }

    pub(in crate::runtime) fn layer(&mut self, id: NodeId, (r, unscaled, sc): ([f32; 4], [f32; 4], f32), rigid: [f32; 2], shift_int_y: i64, cached: bool) -> u32 {
        let shift_y = shift_int_y as f64;
        let cur = LayerPose { rect: [r[0] - rigid[0], (f64::from(r[1]) - f64::from(rigid[1]) - shift_y) as f32, r[2] - rigid[0], (f64::from(r[3]) - f64::from(rigid[1]) - shift_y) as f32], sc };
        let (t, frame, size) = (self.t, self.frame, self.size);
        let l = self.layers.entry(id).or_insert(Layer { pose: cur, seen: frame, phase: LayerPhase::Rest { since: f64::NEG_INFINITY }, outs: [(cur, 0.0); 2] });
        let eased = |since: f64| {
            let x = if cached { 1.0 } else { ((t - since) / SETTLE).clamp(0.0, 1.0) as f32 };
            x * x * (3.0 - 2.0 * x)
        };
        let to;
        if reach(affine(l.pose, cur), size) > 1.0 / 256.0 || (l.pose.sc <= 1e-6) != (sc <= 1e-6) {
            if let LayerPhase::Rest { since } = l.phase {
                // It drew `f` of this rest's correction, and `1 - f` of what the rests before it
                // still drew.
                let f = eased(since);
                let [a, b] = l.outs.map(|(rest, w)| (rest, w * (1.0 - f)));
                let mut outs = [(l.pose, f), a, b];
                outs.sort_by(|x, y| y.1.total_cmp(&x.1));
                l.outs = [outs[0], outs[1]];
            }
            (l.pose, l.phase) = (cur, LayerPhase::Moving { last: t });
            to = 0.0;
        } else {
            let since = match l.phase {
                // Still since its last paint, which already drew it here.
                LayerPhase::Moving { last } => last,
                LayerPhase::Rest { since } => since,
            };
            l.phase = LayerPhase::Rest { since };
            to = eased(since);
            if to == 1.0 {
                l.outs = [(cur, 0.0); 2];
            }
        }
        l.seen = frame;
        let outs = l.outs.map(|(rest, w)| if w > 0.0 && sc > 1e-6 { (affine(cur, rest), w * (1.0 - to)) } else { (IDENTITY, 0.0) });
        let moved = far(r, unscaled).max(reach(scale_map(unscaled, r, sc), size));
        let near = if size[0] <= 0.0 && size[1] <= 0.0 && (sc - 1.0).abs() > 1e-5 { 0.0 } else { ((1.0 - moved) / (1.0 - 1.0 / 16.0)).clamp(0.0, 1.0) };
        self.now.push(LayerSnap { to, near, outs, rigid, shift_y: shift_int_y as f32 });
        self.now.len() as u32
    }

    /// Node `id` is at rest and unscaled: its paint rect `r` (device px edges) snapped, with
    /// `rigid` from `Inherit::rigid` in device px and `parent` from `Inherit::parent`, and its
    /// resting edges for its children.
    #[inline]
    pub(in crate::runtime) fn at_rest(&mut self, id: NodeId, r: [f32; 4], rigid: [f32; 2], parent: Option<Parent>) -> ([f32; 4], Option<Parent>) {
        // Centred in a parent that still glides, it goes with the parent's glide.
        let gliding = |p: &Parent| p.left != [0.0; 4] && (0..2).any(|a| resting(p.rest, a, (r[a] - rigid[a], r[a + 2] - rigid[a])).is_some());
        if let Some(p) = parent.filter(gliding) {
            let (out, parent) = self.glide(id, Motion { by: [0.0; 4], rest: r, k: 1.0 }, r, RigidSnap::rigid_only(rigid), Some(p));
            return (out, Some(parent));
        }
        if self.gliding & glide_bit(id) != 0 {
            self.glides.remove(&id);
        }
        let (out, rest) = snap(r, [0.0; 4], rigid, parent.map(|p| p.rest), |_, c| c);
        (out, Some(Parent { rest, now: rest, left: [0.0; 4] }))
    }

    /// Node `id`'s paint rect `r` (device px edges) snapped. `unscaled` is the same rect before
    /// the scales on it and above it, `motion` from [`motion`], and `rigid` and `parent` as in
    /// [`Self::at_rest`]. `layer` is `Inherit::layer` and `sc` the node's scale. Its resting
    /// edges come back only where it snaps on the plain grid.
    pub(in crate::runtime) fn snapped(&mut self, id: NodeId, motion: Option<Motion>, (r, unscaled): ([f32; 4], [f32; 4]), snap_ctx: RigidSnap, (layer, sc): (u32, f32), parent: Option<Parent>) -> ([f32; 4], Option<Parent>) {
        let rigid = snap_ctx.rigid;
        // Snapping to the unscaled grid fades in over the last pixel scaling moves the edges, so
        // a scale settling at 1 lands on the grid without a jump. In a layer that is how far
        // its scale moves the layer's edges, the same for every box in it.
        let l = layer.checked_sub(1).map_or(NO_LAYER, |i| self.now[i as usize]);
        let weight = if layer == 0 { ((1.0 - far(r, unscaled)) / (1.0 - 1.0 / 16.0)).clamp(0.0, 1.0) } else { l.near };
        let mut out = r;
        let plain = layer == 0 && weight >= 1.0;
        // Once a scaled layer enters the last pixel of scale toward 1.0 (`weight > 0`), blend
        // every box toward its exact parent-centred resting grid and hold it there once
        // `weight >= 1.0` so neither `l.to` nor the `|sc - 1| <= 1e-5` handoff jumps children.
        let near_unscaled = weight > 0.0;
        let parent = parent.filter(|_| plain || near_unscaled);
        let mut rest = None;
        if weight > 0.0 {
            let (snapped, at) = match motion {
                None => self.at_rest(id, unscaled, rigid, parent),
                Some(m) if l.to == 0.0 || weight >= 1.0 => {
                    let (out, at) = self.glide(id, m, unscaled, snap_ctx, parent);
                    (out, Some(at))
                }
                Some(m) => (snap(unscaled, m.by, rigid, None, |_, c| c).0, None),
            };
            rest = at.filter(|_| plain || near_unscaled);
            for k in 0..4 {
                out[k] += (snapped[k] - r[k]) * weight;
            }
        }
        if layer == 0 || weight >= 1.0 {
            return (out, rest);
        }
        // Translations inside the layer are scaled with it.
        let lr = l.rigid;
        let rigid: [f32; 2] = core::array::from_fn(|a| lr[a] + (rigid[a] - lr[a]) * sc);
        let mut left = 0.0f32;
        for (map, w) in l.outs {
            if w <= 0.0 || weight >= 1.0 {
                continue;
            }
            let m: [f32; 4] = core::array::from_fn(|k| {
                let a = k % 2;
                let base = lr[a] + if a == 1 { l.shift_y } else { 0.0 };
                (r[k] - base) * map[a * 2] + map[a * 2 + 1] + base
            });
            // Each box lets go of it over the first pixel it moves from that rest.
            let w = w * (1.0 - weight) * (1.0 - far(r, m)).clamp(0.0, 1.0);
            let (at, _) = snap(m, [0.0; 4], rigid, None, |_, c| c);
            for k in 0..4 {
                let c = (at[k] - m[k]) * w;
                out[k] += c;
                left = left.max(c.abs());
            }
        }
        let at = match motion {
            Some(m) if l.to > 0.0 => self.glide(id, Motion { by: m.by.map(|v| v * sc), k: sc, ..m }, r, RigidSnap::rigid_only(rigid), None).0,
            _ if l.to > 0.0 => self.at_rest(id, r, rigid, None).0,
            // Moving: where holding still would take it, to know if it has anywhere to go.
            _ => snap(r, [0.0; 4], rigid, None, |_, c| c).0,
        };
        if l.to == 1.0 && weight == 0.0 {
            return (at, None);
        }
        let to_w = l.to * (1.0 - weight);
        for k in 0..4 {
            out[k] += (at[k] - r[k]) * to_w;
            left = left.max((at[k] - r[k]).abs() * (1.0 - l.to) * (1.0 - weight));
        }
        self.easing |= left > 1.0 / 128.0;
        (out, rest)
    }

    fn glide(&mut self, id: NodeId, m: Motion, r: [f32; 4], snap_ctx: RigidSnap, parent: Option<Parent>) -> ([f32; 4], Parent) {
        let RigidSnap { rigid, self_origin, self_delta, off_d_rest, off_d_now, parent_off_shift } = snap_ctx;
        let free: [f32; 4] = core::array::from_fn(|k| r[k] - rigid[k % 2]);
        let (follow, parent_rest) = parent.map_or(([0.0; 4], [0.0; 4]), |p| (p.left, p.rest.exact));
        let mut g = match self.glides.get(&id) {
            Some(g) if g.rest == m.rest && g.k == m.k && g.self_origin == self_origin && g.off_d == off_d_rest => {
                let mut g = *g;
                if g.parent != parent_rest {
                    // The parent retargets and starts its glide over: an edge that follows it
                    // starts over from what it drew.
                    for k in (0..4).filter(|&k| g.span[k].abs() <= 1.0 / 64.0) {
                        g.from[k] = g.at(k, g.to[k], 0.0, g.follow[k]);
                    }
                }
                g
            }
            prev => {
                // Only rebase across a `paint_contained_self` origin change (`self_origin` or
                // `self_delta` non-zero); ordinary scroll/growth glides keep `r_prev == rigid`.
                let r_prev = match prev {
                    Some(g) if g.self_origin != self_origin => [
                        rigid[0] + (g.self_origin[0] - self_origin[0]),
                        rigid[1] + (g.self_origin[1] - self_origin[1]),
                    ],
                    None if self_delta != [0.0; 2] => [rigid[0] + self_delta[0], rigid[1] + self_delta[1]],
                    _ => rigid,
                };
                let shift: [f32; 2] = if r_prev == rigid {
                    [0.0; 2]
                } else {
                    core::array::from_fn(|a| (round(r_prev[a]) - r_prev[a]) - (round(rigid[a]) - rigid[a]))
                };
                let from = match prev {
                    Some(g) => {
                        let off_shift = [quantize_px(g.off_d[0] - off_d_rest[0]), quantize_px(g.off_d[1] - off_d_rest[1])];
                        core::array::from_fn(|k| {
                            g.at(k, g.to[k], (r[k] + off_shift[k % 2] - r_prev[k % 2]) - g.rest_px[k], g.follow[k])
                                + shift[k % 2]
                                + off_shift[k % 2]
                        })
                    }
                    None => {
                        let off_shift = [quantize_px(off_d_now[0] - off_d_rest[0]), quantize_px(off_d_now[1] - off_d_rest[1])];
                        let p_off_shift = [quantize_px(parent_off_shift[0]), quantize_px(parent_off_shift[1])];
                        let r_start = if off_shift == [0.0; 2] {
                            r
                        } else {
                            [r[0] + off_shift[0], r[1] + off_shift[1], r[2] + off_shift[0], r[3] + off_shift[1]]
                        };
                        let p_now = parent.map(|p| {
                            if r_prev == rigid && p_off_shift == [0.0; 2] {
                                p.now
                            } else {
                                Rest {
                                    exact: core::array::from_fn(|k| p.now.exact[k] + (rigid[k % 2] - r_prev[k % 2]) + p_off_shift[k % 2]),
                                    at: core::array::from_fn(|k| p.now.at[k] + (round(rigid[k % 2]) - round(r_prev[k % 2]))),
                                }
                            }
                        });
                        let c = start(r_start, r_prev, p_now);
                        core::array::from_fn(|k| c[k] + shift[k % 2] + off_shift[k % 2])
                    }
                };
                let rest_px = core::array::from_fn(|k| free[k] - m.by[k]);
                Glide { rest: m.rest, k: m.k, rest_px, from, to: from, span: m.by, seen: 0, self_origin, off_d: off_d_rest, follow, parent: parent_rest }
            }
        };
        let (out, rest) = snap(r, m.by, rigid, parent.map(|p| p.rest), |k, c| {
            g.to[k] = c;
            g.at(k, c, m.by[k], follow[k])
        });
        (g.seen, g.follow, g.parent) = (self.frame, follow, parent_rest);
        self.glides.insert(id, g);
        self.gliding |= glide_bit(id);
        let now = Rest { exact: free, at: core::array::from_fn(|k| out[k] - round(rigid[k % 2])) };
        (out, Parent { rest, now, left: core::array::from_fn(|k| g.left(k, m.by[k], follow[k])) })
    }
}

/// Node `id`'s bit in `Glides::gliding`.
#[inline(always)]
fn glide_bit(id: NodeId) -> u64 {
    1 << (id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58)
}

/// Rounds half up on the device grid, the same way at every position.
fn round(v: f32) -> f32 {
    (v + 0.5).floor()
}

/// Quantizes a device-pixel offset onto the 1/64 px grid so adding it to a snapped integer
/// coordinate and translating by an integer scroll shift stays bit-exact across `f32` binades.
#[inline(always)]
pub(in crate::runtime) fn quantize_px(v: f32) -> f32 {
    if v.abs() < 131_072.0 { (v * 64.0).round() / 64.0 + 0.0 } else { v }
}

/// `r` (device px edges, `x0, y0, x1, y1`) snapped, and its resting edges. `motion` is how far
/// each edge is from where it comes to rest and `rigid` the translation that snaps as a whole
/// (both device px). On an axis where its rest is centred in `parent`'s, its gaps to the
/// parent's resting rounding match. Each edge's correction toward its resting rounding passes
/// through `ease(edge, correction)`.
#[inline]
pub(in crate::runtime) fn snap(r: [f32; 4], motion: [f32; 4], rigid: [f32; 2], parent: Option<Rest>, mut ease: impl FnMut(usize, f32) -> f32) -> ([f32; 4], Rest) {
    let mut out = r;
    let mut rest = Rest { exact: [0.0; 4], at: [0.0; 4] };
    // A scaled layer's edges and its scaled rigid translation each land a little off the 1/64 px
    // grid, so their difference wobbles by up to 1/128 px frame to frame even while the content
    // holds still against the scroll. Back on the grid it holds, and an edge resting on a half
    // pixel rounds the same way every frame instead of flickering a pixel.
    let grid = |v: f32| (v * 64.0).round() / 64.0;
    #[allow(clippy::needless_range_loop, reason = "axis pairs the box's two edges with the same axis's rigid offset")]
    for axis in 0..2 {
        let (a, b) = (axis, axis + 2);
        let (rest_a, rest_b) = (grid(r[a] - motion[a] - rigid[axis]), grid(r[b] - motion[b] - rigid[axis]));
        (rest.exact[a], rest.exact[b]) = (rest_a, rest_b);
        (rest.at[a], rest.at[b]) = (rest_a, rest_b);
        if rest_b - rest_a < 0.5 {
            continue;
        }
        let shift = round(rigid[axis]);
        let (lo, hi) = parent.and_then(|p| resting(p, axis, (rest_a, rest_b))).unwrap_or_else(|| {
            let lo = round(rest_a);
            (lo, round(rest_b).max(lo + 1.0))
        });
        (rest.at[a], rest.at[b]) = (lo, hi);
        for (k, rest, at) in [(a, rest_a, lo), (b, rest_b, hi)] {
            // Built from the rounded edge, so a box at rest lands exactly on whole pixels.
            let (c, eased) = (at - rest, ease(k, at - rest));
            out[k] = if eased == c { at } else { rest + eased } + shift + motion[k];
        }
    }
    (out, rest)
}

/// Scales a hairline box (`El::hairline`) by half on its thin axis around its midpoint, matching
/// Chromium's `height: 1px; transform: scaleY(0.5)` (or vertical `scaleX(0.5)`): the 1 pt box
/// snaps its origin `r[axis]` and pre-scale extent `round(extent).max(1.0)` to device pixels,
/// then scales `[0, h]` by 0.5 around `0.5 * extent`:
/// - At 1.0x (`extent = 1.0`, `h = 1.0`): `[lo, lo + 1.0]` at 0.50 alpha (exact 0.50 coverage in
///   row `lo`; `KIND_RECT` evaluates `0.5 - sd`, which gives 0.75 on a 0.5 px thin rect).
/// - At 1.5x (`extent = 1.5`, `h = 2.0`): `[lo + 0.375, lo + 1.375]` (0.625 in `lo`, 0.375 in `lo + 1`).
/// - At 2.0x (`extent = 2.0`, `h = 2.0`): `[lo + 0.5, lo + 1.5]` (1.0 device px centred in 2 px).
#[inline]
pub(in crate::runtime) fn hairline(mut r: [f32; 4], exact: [f32; 4]) -> ([f32; 4], f32) {
    let (ew, eh) = ((exact[2] - exact[0]).max(0.0), (exact[3] - exact[1]).max(0.0));
    let axis = usize::from(eh <= ew);
    let extent = quantize_px(if axis == 1 { eh } else { ew });
    let h = round(extent).max(1.0);
    let lo = r[axis];
    if 0.5 * h < 1.0 {
        r[axis] = lo;
        r[axis + 2] = lo + 1.0;
        return (r, 0.5 * h);
    }
    let pad = quantize_px(0.25 * extent);
    r[axis] = lo + pad;
    r[axis + 2] = lo + 0.5 * h + pad;
    (r, 1.0)
}

/// A border's or outline's width, or an outline's offset, `w` device px, snapped as Chromium
/// snaps CSS border and outline widths: under a pixel it draws one whole pixel, above that it
/// floors to whole pixels. So 0.5 pt is one crisp pixel at 1×, 1.25× and 1.5×, and 1 pt is one
/// pixel at 1.25× and 1.5×. Zero stays zero; the sign stays.
pub(in crate::runtime) fn line_width(w: f32) -> f32 {
    if w == 0.0 || !w.is_finite() {
        return w;
    }
    // Scene values sit on a 1/64 px grid, so 2.99 px is 3.
    (w.abs() + 1.0 / 64.0).floor().max(1.0).copysign(w)
}

/// Whether a box paints something its children's gaps show against. Elsewhere centring would
/// cost a pixel of size for nothing.
pub(in crate::runtime) fn frames(v: &crate::el::Visual) -> bool {
    let border = v.border_width() > 0.0 && (v.border().a > 0.0 || v.border_bottom.is_some()
        || v.group_border.is_some_and(|c| c.a > 0.0) || v.hover_border.is_some_and(|c| c.a > 0.0) || v.press_border.is_some_and(|c| c.a > 0.0));
    v.fill.a > 0.0 || v.hover().a > 0.0 || v.press().a > 0.0
        || v.group_fill.is_some_and(|c| c.a > 0.0) || v.hover_fill.is_some_and(|c| c.a > 0.0) || v.press_fill.is_some_and(|c| c.a > 0.0)
        || v.gradient.is_some() || v.radial.is_some() || border
}

/// The correction a box at rest last frame drew with, now that it starts to glide from `r`:
/// its rounding here, eased toward its centred one over the first pixel it is off centre.
fn start(r: [f32; 4], rigid: [f32; 2], parent: Option<Rest>) -> [f32; 4] {
    let mut now = [0.0; 4];
    snap(r, [0.0; 4], rigid, None, |k, c| {
        now[k] = c;
        c
    });
    let Some(p) = parent else { return now };
    #[allow(clippy::needless_range_loop, reason = "axis pairs the box's two edges with the same axis's rigid offset")]
    for axis in 0..2 {
        let (a, b) = (axis, axis + 2);
        let (ra, rb) = (r[a] - rigid[axis], r[b] - rigid[axis]);
        if rb - ra < 0.5 {
            continue;
        }
        if let Some((lo, hi)) = centred(p, (a, b), (ra, rb), 1.0) {
            let w = 1.0 - ((ra - p.exact[a]) - (p.exact[b] - rb)).abs();
            now[a] += (lo - ra - now[a]) * w;
            now[b] += (hi - rb - now[b]) * w;
        }
    }
    now
}

/// Resting edges `lo..hi` on `axis` with equal whole-pixel gaps to `parent`'s resting
/// rounding, if the rest `ra..rb` is centred in the parent's and the parent snaps on that axis.
fn resting(parent: Rest, axis: usize, (ra, rb): (f32, f32)) -> Option<(f32, f32)> {
    let (a, b) = (axis, axis + 2);
    if parent.at[a].fract() != 0.0 || parent.at[b].fract() != 0.0 {
        return None;
    }
    // Scene rects sit on a 1/64 px grid, so a centred box can be off by twice that.
    centred(parent, (a, b), (ra, rb), 1.0 / 16.0)
}

/// Edges `lo..hi` on the axis of edges `a` and `b` with equal whole-pixel gaps to `parent`'s
/// drawn edges, if `ra..rb` is centred in its exact ones to within `slack` px.
fn centred(parent: Rest, (a, b): (usize, usize), (ra, rb): (f32, f32), slack: f32) -> Option<(f32, f32)> {
    let ([pa, pb], [qa, qb]) = ([parent.exact[a], parent.exact[b]], [parent.at[a], parent.at[b]]);
    if ((ra - pa) - (pb - rb)).abs() >= slack {
        return None;
    }
    let gap = round((qb - qa - (rb - ra)) / 2.0);
    (qb - qa - 2.0 * gap >= 1.0).then_some((qa + gap, qb - gap))
}

#[cfg(test)]
mod layer_tests {
    use super::*;

    #[test]
    fn a_scaled_layer_eases_to_the_grid_from_its_last_move() {
        let (id, frame) = (NodeId(1), 1.0 / 60.0);
        let mut g = Glides::default();
        let paint = |g: &mut Glides, t: f64, r: [f32; 4]| {
            g.begin_frame(t, [800.0, 600.0]);
            g.layer(id, (r, r, 1.0), [0.0; 2], 0, false);
            (g.layers[&id].phase, g.now[0].to)
        };
        let (a, b) = ([10.3, 10.3, 50.3, 50.3], [12.6, 10.3, 52.6, 50.3]);
        assert_eq!(paint(&mut g, 0.0, a), (LayerPhase::Rest { since: f64::NEG_INFINITY }, 1.0), "first seen still: snapped");
        assert_eq!(paint(&mut g, frame, b), (LayerPhase::Moving { last: frame }, 0.0));
        assert_eq!(g.layers[&id].outs[0], (LayerPose { rect: a, sc: 1.0 }, 1.0), "the rest it left, at the weight it drew");
        let (phase, to) = paint(&mut g, 2.0 * frame, b);
        assert_eq!(phase, LayerPhase::Rest { since: frame }, "at rest from the paint that drew it there");
        assert!(to > 0.0 && to < 1.0, "easing in: {to}");
        assert_eq!(paint(&mut g, frame + 2.0 * SETTLE, b).1, 1.0);
        assert_eq!(g.layers[&id].outs[0].1, 0.0, "the old rest let go once settled");
    }

    #[test]
    fn a_node_at_rest_lets_go_of_its_glide_and_others_keep_theirs() {
        let (a, b, size) = (NodeId(7), NodeId(8), [800.0, 600.0]);
        let r = [10.3, 10.3, 50.3, 50.3];
        let m = Motion { by: [4.0, 0.0, 4.0, 0.0], rest: [12.3, 10.3, 52.3, 50.3], k: 1.0 };
        let still = snap(r, [0.0; 4], [0.0; 2], None, |_, c| c).0;
        let mut g = Glides::default();
        g.begin_frame(0.0, size);
        assert_eq!(g.at_rest(a, r, [0.0; 2], None).0, still);
        assert!(g.glides.is_empty() && g.gliding == 0, "nothing glides: at rest records nothing");

        g.begin_frame(1.0 / 60.0, size);
        g.glide(a, m, r, RigidSnap::rigid_only([0.0; 2]), None);
        assert!(g.glides.contains_key(&a) && g.gliding & glide_bit(a) != 0);
        assert_eq!(g.at_rest(b, r, [0.0; 2], None).0, still);
        assert!(g.glides.contains_key(&a) && !g.glides.contains_key(&b), "another node at rest leaves a's glide");

        g.begin_frame(2.0 / 60.0, size);
        assert_eq!(g.at_rest(a, r, [0.0; 2], None).0, still);
        assert!(!g.glides.contains_key(&a), "a at rest lets go of its glide");

        // Gliding again starts over from where it draws at rest, as a node that never glided.
        let mut fresh = Glides::default();
        fresh.begin_frame(3.0 / 60.0, size);
        g.begin_frame(3.0 / 60.0, size);
        assert_eq!(g.glide(a, m, r, RigidSnap::rigid_only([0.0; 2]), None).0, fresh.glide(a, m, r, RigidSnap::rigid_only([0.0; 2]), None).0);

        // Unseen for KEEP frames, a glide goes and its bit with it.
        for f in 0..KEEP { g.begin_frame(4.0 / 60.0 + f as f64 / 60.0, size); }
        assert!(g.glides.is_empty() && g.gliding == 0);
    }

    #[test]
    fn zero_size_and_tiny_layers_compute_near_and_motion_from_scale() {
        let (id, child, frame, size) = (NodeId(21), NodeId(22), 1.0 / 60.0, [800.0, 600.0]);
        let mut g = Glides::default();

        // 0x0 wrapper at rest with scale 0.5: near == 0, child snaps to scaled edges (not unscaled).
        g.begin_frame(0.0, size);
        let anchor = [100.0, 80.0, 100.0, 80.0];
        let layer = g.layer(id, (anchor, anchor, 0.5), [0.0; 2], 0, false);
        assert_eq!(g.now[(layer - 1) as usize].near, 0.0);
        let child_unscaled = [140.3, 120.7, 240.3, 180.7];
        let child_scaled = [120.15, 100.35, 170.15, 130.35];
        let (out, _) = g.snapped(child, None, (child_scaled, child_unscaled), RigidSnap::default(), (layer, 0.5), None);
        assert_eq!(out, [120.0, 100.0, 170.0, 130.0]);

        // Changing scale on the 0x0 wrapper without moving its anchor counts as Moving, and its
        // inverse `outs` map sends current scaled coords back to the previous rest.
        g.begin_frame(frame, size);
        let layer = g.layer(id, (anchor, anchor, 0.75), [0.0; 2], 0, false);
        assert_eq!(g.layers[&id].phase, LayerPhase::Moving { last: frame });
        assert_eq!(g.now[(layer - 1) as usize].to, 0.0);
        let (map, w) = g.now[(layer - 1) as usize].outs[0];
        assert_eq!(w, 1.0);
        assert!((map[0] - (0.5 / 0.75)).abs() < 1e-6);
        assert!(((130.0 * map[0] + map[1]) - 120.0).abs() < 1e-4);

        // Scale collapsing to / leaving 0.0 on a 0x0 wrapper keeps near == 0 and marks Moving.
        g.begin_frame(2.0 * frame, size);
        let layer = g.layer(id, (anchor, anchor, 0.0), [0.0; 2], 0, false);
        assert_eq!(g.now[(layer - 1) as usize].near, 0.0);
        assert_eq!(g.now[(layer - 1) as usize].outs[0].1, 0.0);
        g.begin_frame(2.0 * frame + 2.0 * SETTLE, size);
        g.layer(id, (anchor, anchor, 0.0), [0.0; 2], 0, false);
        assert_eq!(g.now[0].to, 1.0);
        g.begin_frame(3.0 * frame + 2.0 * SETTLE, size);
        g.layer(id, (anchor, anchor, 0.5), [0.0; 2], 0, false);
        assert_eq!(g.now[0].to, 0.0);

        // Tiny 0x1, 1x0, 1x1 wrappers (own edges move 0.25 px < 1 px) still yield near == 0.
        for (k, (u, r)) in [
            ([50.0, 50.0, 50.0, 51.0], [50.0, 50.25, 50.0, 50.75]),
            ([50.0, 50.0, 51.0, 50.0], [50.25, 50.0, 50.75, 50.0]),
            ([50.0, 50.0, 51.0, 51.0], [50.25, 50.25, 50.75, 50.75]),
        ].into_iter().enumerate() {
            g.begin_frame(10.0 + k as f64, size);
            let li = g.layer(NodeId(30 + k as u64), (r, u, 0.5), [0.0; 2], 0, false);
            assert_eq!(g.now[(li - 1) as usize].near, 0.0, "case {k}");
        }

        // Far-panned 0x0 wrapper with sc = 0.999 moves visible window points by > 5 px -> near == 0.
        g.begin_frame(20.0, size);
        let far_anchor = [-5000.0, 0.0, -5000.0, 0.0];
        let li = g.layer(NodeId(40), (far_anchor, far_anchor, 0.999), [0.0; 2], 0, false);
        assert_eq!(g.now[(li - 1) as usize].near, 0.0);

        // Nested cancelling scale (sc == 1.0): shifted stays near == 0, unshifted yields near == 1.
        g.begin_frame(21.0, size);
        let l_shift = g.layer(NodeId(41), ([150.0, 100.0, 150.0, 100.0], [100.0, 100.0, 100.0, 100.0], 1.0), [0.0; 2], 0, false);
        let l_ident = g.layer(NodeId(42), ([100.0, 100.0, 100.0, 100.0], [100.0, 100.0, 100.0, 100.0], 1.0), [0.0; 2], 0, false);
        assert_eq!(g.now[(l_shift - 1) as usize].near, 0.0);
        assert_eq!(g.now[(l_ident - 1) as usize].near, 1.0);

        // Degenerate zero viewport still keeps near == 0 for non-unit scale.
        g.begin_frame(22.0, [0.0, 0.0]);
        let l_zero_vp = g.layer(NodeId(43), ([0.0; 4], [0.0; 4], 0.5), [0.0; 2], 0, false);
        assert_eq!(g.now[(l_zero_vp - 1) as usize].near, 0.0);
    }
}
