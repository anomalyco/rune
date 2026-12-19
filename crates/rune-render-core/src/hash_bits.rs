//! Shared canonical float-bit hashing and layer-hazard plain-data types.
//!
//! Kept free of GPU, retained-texture, and partial-damage state so callers such as
//! `backdrop_blur` and `layers` can share these types independently of the `damaged` tracker.

#![forbid(unsafe_code)]

use crate::Instance;

/// Expands `[x0, y0, x1, y1]` by `pad` device pixels on each side, rounds outward to integer pixel
/// boundaries, and clamps to `size` (`[x0, y0, x1, y1)`). Returns `None` when any coordinate or
/// padding value is non-finite (or `pad < 0.0`) so callers conservatively fall back to full redraw.
pub fn padded_edges_to_i32(edges: [f32; 4], pad: f32, size: (u32, u32)) -> Option<[i32; 4]> {
    if !edges.iter().all(|v| v.is_finite()) || !pad.is_finite() || pad < 0.0 {
        return None;
    }
    if edges[2] <= edges[0] || edges[3] <= edges[1] {
        return Some([0; 4]);
    }
    let w = size.0.min(i32::MAX as u32) as f32;
    let h = size.1.min(i32::MAX as u32) as f32;
    let x0 = (edges[0] - pad).floor().clamp(0.0, w);
    let y0 = (edges[1] - pad).floor().clamp(0.0, h);
    let x1 = (edges[2] + pad).ceil().clamp(0.0, w);
    let y1 = (edges[3] + pad).ceil().clamp(0.0, h);
    if !(x1 > x0 && y1 > y0) {
        return Some([0; 4]);
    }
    Some([x0 as i32, y0 as i32, x1 as i32, y1 as i32])
}

/// Canonical IEEE-754 `f32` bit pattern with `-0.0` normalized to `+0.0`.
#[inline]
pub fn f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

/// Canonical `f32` bit patterns for a 4-lane vector (`-0.0` normalized to `+0.0`).
#[inline]
pub fn f32x4_bits(a: [f32; 4]) -> [u32; 4] {
    [
        f32_bits(a[0]),
        f32_bits(a[1]),
        f32_bits(a[2]),
        f32_bits(a[3]),
    ]
}

/// Mixes `words` into dual independent 64-bit hash lanes.
#[inline]
pub fn mix_words(h1: &mut u64, h2: &mut u64, words: &[u32]) {
    for &word in words {
        let w = u64::from(word);
        *h1 = (*h1 ^ w).wrapping_mul(0x0100_0000_01b3);
        *h2 = h2
            .wrapping_add(w.wrapping_mul(0xbf58_476d_1ce4_e5b9))
            .rotate_left(27);
        *h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    }
}

/// Dual independent 64-bit hashes over `slice`'s raw words so any change to a child instance inside
/// a turned or blurred layer (including off-viewport or clipped children) invalidates the retained
/// hazard snapshot.
pub fn hash_instances(slice: &[Instance]) -> (u64, u64) {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325 ^ (slice.len() as u64);
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15 ^ (slice.len() as u64).rotate_left(32);
    mix_words(
        &mut h1,
        &mut h2,
        bytemuck::cast_slice::<Instance, u32>(slice),
    );
    h1 ^= h1 >> 30;
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 27;
    h2 ^= h2 >> 31;
    h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    h2 ^= h2 >> 29;
    (h1, h2)
}

/// Folded signature of every enclosing inline clip and isolated ancestor layer (`parent` chain).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnclosingLayerSig {
    pub depth: u32,
    pub hash: (u64, u64),
}

/// Content identity for one active non-in-place isolated `Layer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerContentSig {
    /// Rendered this frame: instance count inside `begin..=end` and dual 64-bit word hash.
    Rendered { len: u32, hash: (u64, u64) },
    /// Reused cached offscreen texture: target allocation identity, cache key, and content size.
    Cached {
        target_identity: u64,
        cache: Option<(u64, u64)>,
        content_size: [u32; 2],
    },
    /// Active `Disposition::Tiled` backing keyed by its `El::cache` node ID, distinct from every
    /// `Cached` target identity and across distinct overlapping tiled nodes without hashing child
    /// instances.
    Tiled { node: u64 },
}

/// How an active non-in-place [`LayerHazard`] interacts with retained partial-damage rectangles.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayerPartialMode {
    /// Spatial spread or coordinate transform (`turn`, `free`, `blur`, `motion_blur`,
    /// `drop_shadow`, `scroll_fade_blur`, or enclosed in any non-pointwise ancestor): must stay
    /// unchanged and strictly disjoint from every dirty rectangle.
    #[default]
    DisjointOnly = 0,
    /// Axis-aligned offscreen pass with non-local intra-layer reads (`El::shader`, no spatial
    /// spread beyond its bounds and no non-pointwise ancestor): may stay partial when unchanged
    /// (disjoint or overlapped) or when added, removed, or changed if `rects` completely covers
    /// both old and new bounds (preserving #4369 soundness).
    SelfContained = 1,
    /// Axis-aligned pointwise 1:1 layer (`El::mask_*` or per-layer `fade_stops`, no spatial
    /// spread and no non-pointwise ancestor): may stay partial when unchanged, when only rendered
    /// children inside it change, or when added, removed, or modified if `rects` completely covers
    /// both old and new bounds.
    Pointwise = 2,
}

/// Snapshot of one active non-in-place isolated `Layer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerHazard {
    /// Unrotated (local-space) bounds `[x0, y0, x1, y1)` + 1 px pad, catching unrotated child
    /// bounds reported by `Damage::plan` or `arm_loop`.
    pub local_bounds: [i32; 4],
    /// Window/screen-space bounds `[x0, y0, x1, y1)` transformed through this layer's and every
    /// active ancestor's `turn`, `+3σ` `blur`, motion-blur, and drop-shadow reach + 1 px pad.
    pub screen_bounds: [i32; 4],
    pub rect_bits: [u32; 4],
    pub clip_bits: [u32; 4],
    pub enclosing: Option<EnclosingLayerSig>,
    pub opacity_bits: u32,
    pub blur_bits: u32,
    pub blend: u8,
    pub turn_bits: Option<[u32; 10]>,
    pub free: bool,
    pub fade: [u32; 4],
    pub hole_bits: [u32; 4],
    /// Dual 64-bit hash of effect-specific parameters (shader spec/uniforms/time/bound textures,
    /// linear mask stops/box/angle, motion blur, drop shadow, scroll-fade blur, or per-layer
    /// `fade_stops`); `(0, 0)` when none of those effects are attached.
    pub effect_sig: (u64, u64),
    /// Partial-damage soundness class for this layer.
    pub partial_mode: LayerPartialMode,
    pub content: LayerContentSig,
}

impl LayerHazard {
    /// Whether `self` and `other` have identical bounds, clip, enclosing chain, compositing
    /// parameters, effect signature, and partial mode (differing at most in `content`).
    #[inline]
    pub fn same_envelope_and_effect(&self, other: &Self) -> bool {
        self.local_bounds == other.local_bounds
            && self.screen_bounds == other.screen_bounds
            && self.rect_bits == other.rect_bits
            && self.clip_bits == other.clip_bits
            && self.enclosing == other.enclosing
            && self.opacity_bits == other.opacity_bits
            && self.blur_bits == other.blur_bits
            && self.blend == other.blend
            && self.turn_bits == other.turn_bits
            && self.free == other.free
            && self.fade == other.fade
            && self.hole_bits == other.hole_bits
            && self.effect_sig == other.effect_sig
            && self.partial_mode == other.partial_mode
    }
}

/// Non-in-place layer hazards recorded at the end of `prepare_layers`.
#[derive(Clone, Debug, Default)]
pub struct LayerHazards {
    /// True when an unsettled/pending `El::shader` compile or `Isolation` breaker check is in
    /// flight, forcing whole-frame redraws until compilation and isolation settle.
    pub has_shader: bool,
    /// True when any active non-in-place layer had non-finite geometry, transform, or clip inputs.
    pub non_finite: bool,
    /// Index-independent snapshot of active non-in-place isolated layers.
    pub entries: Vec<LayerHazard>,
    /// Inclusive `(begin, end)` instance index spans for fast `arm_loop` / `arm_cycle` slot checks.
    pub scopes: Vec<(u32, u32)>,
}

impl LayerHazards {
    pub fn clear(&mut self) {
        self.has_shader = false;
        self.non_finite = false;
        self.entries.clear();
        self.scopes.clear();
    }
}
