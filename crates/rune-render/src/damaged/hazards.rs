//! Spatial disjointness checks and previous-frame hazard snapshots for GPU partial damage.
//!
//! A frame with a `BackdropBlur` or a turned/blurred `Layer` can still take retained partial
//! damage when:
//! 1. No active `El::shader` layer is present (custom fragment shaders remain globally whole-frame
//!    per #4369).
//! 2. Every active `BackdropBlur` and non-in-place `Layer` has finite geometry matching the
//!    previous kept frame identically (so additions, removals, moves, resizes, angle/blur/clip/
//!    opacity/ancestor changes, and content edits inside turned/blurred layers always trigger a
//!    full redraw).
//! 3. Every armed dirty rectangle is strictly disjoint from both old and new expanded footprints:
//!    each `BackdropBlur`'s `+3σ + 2` sample region plus a 1 px bilinear border (unioned with its
//!    composite quad bounds and transformed through any enclosing isolated layer turns/blurs), and
//!    each turned/blurred `Layer`'s unrotated local bounds and ancestor-transformed screen bounds
//!    plus a 1 px AA/bilinear border. A `BackdropBlur`'s `+3σ` source halo may still be overlapped
//!    when global `fade_stops` are unchanged and the retained frame shares a byte-identical
//!    instance prefix through `blur.at` (so only instances painted strictly after the blur
//!    changed). Its composite quad (`rect ∩ clip + 1 px`) may also be overlapped under the same
//!    prefix proof when the blur is a root single-batch record whose un-overwritten blurred tile is
//!    still resident in `BackdropBlur::pyramid` for the retained frame's pyramid epoch, allowing
//!    `ActivePass::Borrowed` to composite the cached pyramid inside the damage scissor with zero
//!    blur passes. Every blur painted at or after the first changed index, or without a valid
//!    cached tile, still falls back to whole-frame redraw.

use super::cull::rect_empty;
use super::{DamageState, INSTANCE_WORDS, Instance, Kind, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM};

mod in_place;

/// Canonical IEEE-754 `f32` bit pattern with `-0.0` normalized to `+0.0`.
#[inline]
pub fn f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

/// Canonical `f32` bit patterns for a 4-lane vector (`-0.0` normalized to `+0.0`).
#[inline]
pub fn f32x4_bits(a: [f32; 4]) -> [u32; 4] {
    [f32_bits(a[0]), f32_bits(a[1]), f32_bits(a[2]), f32_bits(a[3])]
}

/// Mixes `words` into dual independent 64-bit hash lanes.
#[inline]
pub fn mix_words(h1: &mut u64, h2: &mut u64, words: &[u32]) {
    for &word in words {
        let w = u64::from(word);
        *h1 = (*h1 ^ w).wrapping_mul(0x0100_0000_01b3);
        *h2 = h2.wrapping_add(w.wrapping_mul(0xbf58_476d_1ce4_e5b9)).rotate_left(27);
        *h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    }
}

/// Dual independent 64-bit hashes over `slice`'s raw words so any change to a child instance inside
/// a turned or blurred layer (including off-viewport or clipped children) invalidates the retained
/// hazard snapshot.
pub fn hash_instances(slice: &[Instance]) -> (u64, u64) {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325 ^ (slice.len() as u64);
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15 ^ (slice.len() as u64).rotate_left(32);
    mix_words(&mut h1, &mut h2, bytemuck::cast_slice::<Instance, u32>(slice));
    h1 ^= h1 >> 30;
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 27;
    h2 ^= h2 >> 31;
    h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
    h2 ^= h2 >> 29;
    (h1, h2)
}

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

/// Whether two half-open `[x0, y0, x1, y1)` device-pixel rectangles share at least one pixel.
#[inline]
pub fn rect_intersects(a: &[i32; 4], b: &[i32; 4]) -> bool {
    !rect_empty(a) && !rect_empty(b) && a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Folded signature of every enclosing inline clip and isolated ancestor layer (`parent` chain).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnclosingLayerSig {
    pub depth: u32,
    pub hash: (u64, u64),
}

/// Snapshot of one active `Kind::BackdropBlur` record's expanded footprint and drawing parameters.
#[derive(Clone, Debug, Eq)]
pub struct BlurHazard {
    /// Instance index in the frame's `instances` slice (excluded from `PartialEq` so unrelated
    /// insertions before the blur do not invalidate a stationary blur for disjoint dirty rects).
    pub at: u32,
    /// Padded `[x0, y0, x1, y1)` pixel bounds of the blur's own composite quad (`rect ∩ clip` +
    /// 1 px AA/border, transformed through any enclosing isolated layers). Overlapping
    /// `rect_bounds` stays on partial damage only when `first_changed > at` and
    /// `pyramid_cached` confirms the blur's tile is still resident in `BackdropBlur::pyramid`.
    pub rect_bounds: [i32; 4],
    /// Padded `[x0, y0, x1, y1)` pixel bounds covering `plan_region` (`+3σ + 2`) with a 1 px
    /// bilinear border, the composite quad bounds, and any enclosing layer turns/blurs.
    pub bounds: [i32; 4],
    /// Exact raw instance words (index-independent so unrelated insertions earlier in the frame
    /// do not invalidate a stationary blur).
    pub instance_words: [u32; INSTANCE_WORDS],
    /// Prepared `plan_region` edges in canonical `f32` bits.
    pub region_bits: [u32; 4],
    /// Whether the record carries soft/rounded fade stops (`instance.fade != [0; 4]`).
    pub has_fade: bool,
    /// Whether `backdrop_blur.records` holds a prepared pyramid slot for this record.
    pub prepared: bool,
    /// True when the blur renders in the root frame pass (`effect_target` returned `None` layer),
    /// where a direct whole draw can only copy the backdrop if `dst` has `COPY_SRC`.
    pub is_root: bool,
    /// Folded signature of enclosing inline clips and isolated ancestor layers, if any.
    pub enclosing: Option<EnclosingLayerSig>,
    /// True when this root blur belongs to a single-batch frame (`batches.len() == 1`) and can
    /// reuse `BackdropBlur::pyramid` once seeded (excluded from `PartialEq`).
    pub cache_eligible: bool,
    /// True when `BackdropBlur::pyramid` currently holds this blur's exact un-overwritten tile
    /// for the retained frame's pyramid epoch and no earlier partial frame mutated `<= at`
    /// (excluded from `PartialEq`).
    pub pyramid_cached: bool,
}

impl PartialEq for BlurHazard {
    fn eq(&self, other: &Self) -> bool {
        self.rect_bounds == other.rect_bounds
            && self.bounds == other.bounds
            && self.instance_words == other.instance_words
            && self.region_bits == other.region_bits
            && self.has_fade == other.has_fade
            && self.prepared == other.prepared
            && self.is_root == other.is_root
            && self.enclosing == other.enclosing
    }
}

/// Content identity for one active non-in-place isolated `Layer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerContentSig {
    /// Rendered this frame: instance count inside `begin..=end` and dual 64-bit word hash.
    Rendered { len: u32, hash: (u64, u64) },
    /// Reused cached offscreen texture: target allocation identity, cache key, and content size.
    Cached { target_identity: u64, cache: Option<(u64, u64)>, content_size: [u32; 2] },
}

/// Snapshot of one active non-in-place (`turn`, `free`, or `blur > 0`) isolated `Layer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerHazard {
    /// Unrotated (local-space) bounds `[x0, y0, x1, y1)` + 1 px pad, catching unrotated child
    /// bounds reported by `Damage::plan` or `arm_loop`.
    pub local_bounds: [i32; 4],
    /// Window/screen-space bounds `[x0, y0, x1, y1)` transformed through this layer's and every
    /// active ancestor's `turn` and `+3σ` `blur` growth + 1 px AA/bilinear pad.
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
    pub content: LayerContentSig,
}

/// Non-in-place layer hazards recorded at the end of `prepare_layers`.
#[derive(Clone, Debug, Default)]
pub struct LayerHazards {
    /// True when any active `Render`/`Cached` layer has a custom `El::shader` (#4369).
    pub has_shader: bool,
    /// True when any active non-in-place layer had non-finite geometry, transform, or clip inputs.
    pub non_finite: bool,
    /// Index-independent snapshot of active turned/free/blurred isolated layers.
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

/// Global blend/fade/viewport parameters checked alongside active spatial hazards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRenderMode {
    pub viewport_matches: bool,
    pub dst_copy_src: bool,
    pub srgb_blend: bool,
    pub fade_stops: [u32; 2],
}

/// Painter-order prefix knowledge for exempting a `BackdropBlur`'s `+3σ` source halo (never its
/// composite `rect_bounds`) when all changed instances occur strictly after `blur.at`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlurPrefix {
    /// Smallest instance index that differs from the frame in `retained` (`usize::MAX` when the
    /// retained prefix up through the last active blur is unchanged), or `None` when unknown.
    pub first_changed: Option<usize>,
    /// Allows a catch-up `KeptDraw::Whole` seed (`prev.is_none()`) when dirty rects overlap only
    /// a blur's `+3σ` source halo (strictly outside `rect_bounds`), so the next frame can verify
    /// the retained prefix and take `KeptDraw::Partial`.
    pub allow_seed_halo: bool,
}

impl BlurPrefix {
    pub const NONE: Self = Self { first_changed: None, allow_seed_halo: false };
}

/// Returns the smallest instance index in `slots`, or `None` when empty.
#[inline]
pub fn min_slot(slots: &[u32]) -> Option<usize> {
    slots.iter().copied().min().map(|i| i as usize)
}

/// Length of the longest exact byte-identical prefix shared by `prev` and `curr`.
#[inline]
pub fn common_prefix_len(prev: &[Instance], curr: &[Instance]) -> usize {
    prev.iter()
        .zip(curr)
        .take_while(|(a, b)| bytemuck::bytes_of(*a) == bytemuck::bytes_of(*b))
        .count()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ArmedPrefixState {
    #[default]
    None,
    Seed { count: u32 },
    Unchanged { common: usize, count: u32 },
    Changed { common: usize, count: u32 },
}

/// Reusable per-renderer scratch for `BackdropBlur` hazard collection and prefix comparison.
#[derive(Clone, Debug, Default)]
pub struct HazardScratch {
    blurs: Vec<BlurHazard>,
    pending_prefix: Vec<Instance>,
    state: ArmedPrefixState,
}

impl HazardScratch {
    pub fn reset_armed(&mut self) {
        self.state = ArmedPrefixState::None;
        self.pending_prefix.clear();
    }

    pub fn clear_and_shrink(&mut self) {
        self.blurs.clear();
        self.blurs.shrink_to_fit();
        self.pending_prefix.clear();
        self.pending_prefix.shrink_to_fit();
        self.state = ArmedPrefixState::None;
    }

    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.blurs.capacity().saturating_mul(std::mem::size_of::<BlurHazard>())
            .saturating_add(self.pending_prefix.capacity().saturating_mul(std::mem::size_of::<Instance>()))
    }

    pub fn trim_unused(&mut self) {
        super::trim::shrink_vec_hysteresis(&mut self.blurs, 16);
        super::trim::shrink_vec_hysteresis(&mut self.pending_prefix, 64);
    }

    fn copy_blur_prefix(&mut self, instances: &[Instance]) {
        self.pending_prefix.clear();
        if let Some(last) = instances.iter().rposition(|i| i.kind() == Some(Kind::BackdropBlur)) {
            self.pending_prefix.extend_from_slice(&instances[..=last]);
        }
    }
}

impl DamageState {
    /// Captures the common prefix (and, only when seeding or changed, the new `0..=last_blur`
    /// slice) against the retained frame's active `BackdropBlur` prefix.
    pub fn record_armed_prefix(&mut self, instances: &[Instance]) {
        self.record_armed_prefix_with_dirty_image(instances, None);
    }

    /// Like [`Self::record_armed_prefix`], clamping `common` at `first_dirty_image` so an in-place
    /// `Pixels` update painted before a `BackdropBlur` never falsely exempts its `+3σ` halo.
    pub fn record_armed_prefix_with_dirty_image(
        &mut self,
        instances: &[Instance],
        first_dirty_image: Option<usize>,
    ) {
        let Ok(count) = u32::try_from(instances.len()) else {
            self.hazard_scratch.reset_armed();
            return;
        };
        if let Some(prev) = self.retained.as_current() {
            let has_prefix = prev.hazards.blurs.is_empty() || !prev.hazards.prefix.is_empty();
            let mut common = if has_prefix { common_prefix_len(&prev.hazards.prefix, instances) } else { 0 };
            if let Some(img_idx) = first_dirty_image {
                common = common.min(img_idx);
            }
            if has_prefix && common == prev.hazards.prefix.len() {
                self.hazard_scratch.pending_prefix.clear();
                self.hazard_scratch.state = ArmedPrefixState::Unchanged { common, count };
            } else {
                self.hazard_scratch.copy_blur_prefix(instances);
                self.hazard_scratch.state = ArmedPrefixState::Changed { common, count };
            }
        } else {
            self.hazard_scratch.copy_blur_prefix(instances);
            self.hazard_scratch.state = ArmedPrefixState::Seed { count };
        }
        self.sync_gauge();
    }
}

fn prefix_matches_blurs(slice: &[Instance], blurs: &[BlurHazard]) -> bool {
    blurs.iter().all(|b| {
        slice
            .get(b.at as usize)
            .is_some_and(|inst| bytemuck::bytes_of(inst) == bytemuck::cast_slice::<u32, u8>(&b.instance_words))
    })
}

fn max_blur_prefix_len(blurs: &[BlurHazard]) -> usize {
    blurs.iter().map(|b| (b.at as usize).saturating_add(1)).max().unwrap_or(0)
}

#[inline]
fn blur_hits_rects(
    b: &BlurHazard,
    prev_at: Option<u32>,
    rects: &[[i32; 4]],
    prefix: BlurPrefix,
    fade_unchanged: bool,
) -> bool {
    let hits_rect = rects.iter().any(|r| rect_intersects(r, &b.rect_bounds));
    if !hits_rect && !rects.iter().any(|r| rect_intersects(r, &b.bounds)) {
        return false;
    }
    let prefix_safe = fade_unchanged
        && prev_at.is_none_or(|pa| pa == b.at)
        && prefix.first_changed.is_some_and(|fc| fc > b.at as usize);
    if hits_rect {
        if prev_at.is_none() {
            return !(prefix.allow_seed_halo && b.cache_eligible);
        }
        return !(prefix_safe && b.pyramid_cached);
    }
    !(prefix_safe || (prev_at.is_none() && prefix.allow_seed_halo))
}

/// Non-in-place hazard snapshot captured when the retained damage texture was drawn whole (with
/// `prefix` and blur indices kept current across committed partial frames).
#[derive(Clone, Debug)]
pub struct RetainedHazards {
    pub blurs: Vec<BlurHazard>,
    pub layers: Vec<LayerHazard>,
    pub srgb_blend: bool,
    pub fade_stops: [u32; 2],
    /// Exact instances `0..=max(blur.at)` from the frame stored in `retained` (empty without blurs).
    pub prefix: Vec<Instance>,
    /// Monotonic `BackdropBlur` pyramid epoch populated by the whole draw that seeded `retained`.
    pub pyramid_epoch: Option<u64>,
    /// Smallest instance index mutated by any partial frame since `pyramid_epoch` was captured
    /// (`usize::MAX` while the entire prefix through the last blur has stayed byte-identical).
    pub pyramid_dirty_from: usize,
}

impl Default for RetainedHazards {
    fn default() -> Self {
        Self {
            blurs: Vec::new(),
            layers: Vec::new(),
            srgb_blend: false,
            fade_stops: [0; 2],
            prefix: Vec::new(),
            pyramid_epoch: None,
            pyramid_dirty_from: usize::MAX,
        }
    }
}

impl RetainedHazards {
    pub fn clear(&mut self) {
        self.blurs.clear();
        self.layers.clear();
        self.srgb_blend = false;
        self.fade_stops = [0; 2];
        self.prefix.clear();
        self.pyramid_epoch = None;
        self.pyramid_dirty_from = usize::MAX;
    }

    pub fn replace_from(
        &mut self,
        curr_blurs: &mut Vec<BlurHazard>,
        curr_layers: &[LayerHazard],
        mode: FrameRenderMode,
    ) {
        std::mem::swap(&mut self.blurs, curr_blurs);
        curr_blurs.clear();
        self.layers.clear();
        self.layers.extend_from_slice(curr_layers);
        self.srgb_blend = mode.srgb_blend;
        self.fade_stops = mode.fade_stops;
        self.pyramid_epoch = None;
        self.pyramid_dirty_from = usize::MAX;
    }
}

/// Validates that every rect in `rects` (`[x0, y0, x1, y1)` half-open device pixels) is strictly
/// disjoint from all active `BackdropBlur` footprints (exempting only the `+3σ` source halo outside
/// `rect_bounds` when `prefix` proves every change is painted strictly after `blur.at`) and
/// non-in-place `Layer` local/screen bounds, and when `prev` is `Some` (retained texture is
/// current), that no `BackdropBlur` or non-in-place `Layer` was added, removed, moved, or changed.
pub fn check_hazards_for_rects(
    prev: Option<&RetainedHazards>,
    curr_blurs: &[BlurHazard],
    curr_layers: &LayerHazards,
    rects: &[[i32; 4]],
    mode: FrameRenderMode,
    prefix: BlurPrefix,
) -> Result<(), &'static str> {
    if let Some(prev) = prev {
        if prev.blurs != curr_blurs {
            return Err("backdrop blur");
        }
        let fade_unchanged = prev.fade_stops == mode.fade_stops;
        if prev.blurs.iter().zip(curr_blurs).any(|(pb, cb)| {
            blur_hits_rects(cb, Some(pb.at), rects, prefix, fade_unchanged)
        }) {
            return Err("backdrop blur");
        }
    }
    if !curr_blurs.is_empty()
        && (!mode.viewport_matches
            || (!mode.dst_copy_src && curr_blurs.iter().any(|b| b.is_root))
            || (prev.is_none()
                && curr_blurs.iter().any(|b| blur_hits_rects(b, None, rects, prefix, true))))
    {
        return Err("backdrop blur");
    }
    if curr_layers.has_shader || curr_layers.non_finite {
        return Err("layer");
    }
    let layer_hit = |l: &LayerHazard| {
        rects.iter().any(|r| rect_intersects(r, &l.local_bounds) || rect_intersects(r, &l.screen_bounds))
    };
    if let Some(prev) = prev
        && (prev.layers != curr_layers.entries || prev.layers.iter().any(layer_hit))
    {
        return Err("layer");
    }
    if !curr_layers.entries.is_empty() && (!mode.viewport_matches || curr_layers.entries.iter().any(layer_hit)) {
        return Err("layer");
    }
    if let Some(prev) = prev
        && (!curr_blurs.is_empty() || !curr_layers.entries.is_empty())
    {
        let why = if !curr_blurs.is_empty() { "backdrop blur" } else { "layer" };
        if prev.srgb_blend != mode.srgb_blend {
            return Err(why);
        }
        let uses_fade = curr_blurs.iter().any(|b| b.has_fade)
            || curr_layers.entries.iter().any(|l| l.fade != [0; 4]);
        if uses_fade && prev.fade_stops != mode.fade_stops {
            return Err(why);
        }
    }
    Ok(())
}

/// Rejects loop-only patching (`arm_loop` / `arm_cycle`) when any patched slot is a `BackdropBlur`,
/// a non-in-place `Kind::Layer` (blurred, turned, non-finite, or `El::shader`), or lies inside an
/// active non-in-place layer's `begin..=end` scope.
pub fn check_patched_slots(
    slots: &[u32],
    instances: &[Instance],
    held: Option<&[Instance]>,
    layers: &LayerHazards,
) -> Result<(), &'static str> {
    if layers.has_shader || layers.non_finite {
        return Err("layer");
    }
    let is_unsafe_layer = |inst: &Instance| {
        inst.kind() == Some(Kind::Layer)
            && (!inst.params[2].is_finite()
                || inst.params[2] > 0.0
                || !inst.border[1].is_finite()
                || inst.border[1] != 0.0
                || inst.params[3] == LAYER_SHADER_PARAM
                || inst.params[3] == LAYER_MASK_PARAM
                || inst.params[3] == LAYER_MOTION_BLUR_PARAM
                || inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM
                || inst.params[3] == LAYER_DROP_SHADOW_PARAM
                || inst.is_affine_layer()
                || inst.is_perspective_layer()
                || inst.layer_fade_stops().is_some())
    };
    for &slot in slots {
        let idx = slot as usize;
        for inst in [instances.get(idx), held.and_then(|h| h.get(idx))].into_iter().flatten() {
            if inst.kind() == Some(Kind::BackdropBlur) {
                return Err("backdrop blur");
            }
            if is_unsafe_layer(inst) {
                return Err("layer");
            }
        }
        if layers.scopes.iter().any(|&(begin, end)| (begin..=end).contains(&slot)) {
            return Err("layer");
        }
    }
    Ok(())
}
