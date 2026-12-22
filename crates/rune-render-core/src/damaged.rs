//! Redrawing part of a frame: the renderer keeps the window's last frame in a texture of its own
//! (`Retained`), redraws only the rectangles that changed into it, and copies it to the
//! drawable (or blits it with a fullscreen triangle without filtering or blending when the
//! drawable lacks `COPY_DST`, such as WebGL2, or on Metal to avoid the AGX blit-encoder pool).
//! wgpu treats a drawable as holding nothing when
//! it's acquired (a `LoadOp::Load` into it loads zeros), so the frame can't be drawn over the
//! drawable itself; the copy or blit costs the GPU a few hundred microseconds where the whole
//! frame's raster costs milliseconds.
//!
//! The window arms the rectangles before the frame draws (`arm_damage`); `draw` (and so a
//! compositor's `Frame::draw_ui`) redraws only them when nothing but the instances draws there,
//! and the window reads back whether it did (`damage_drawn`), every frame: any frame drawn
//! another way leaves the kept texture behind, and the next armed one draws it whole. Every
//! instance still goes through the pass, each scissor kept inside the rectangle
//! (`ActivePass::borrowed_within`), so what lands there is exactly what a whole frame draws there.

mod arm;
pub mod copy_ring;
pub mod cull;
mod draw_armed;
pub(crate) use crate::hash_bits;
pub mod hazards;
pub mod restore;
pub mod retained;
pub mod scroll_blit;
pub mod trim;
pub use copy_ring::{CopyPlan, CopyRing, CopyRingTarget};
#[cfg(any(test, feature = "test-hooks"))]
pub use scroll_blit::ScrollBlitPath;
pub use scroll_blit::{
    SCROLL_BACK_IDLE_FRAMES, SCROLL_BACK_MAX_BYTES, ScrollBack, ScrollBlit, ScrollBlitRecord,
    scroll_blit_fits,
};
pub use cull::{Cull, CullScratch, Runs, cycle_cull, rect_to_u32, u32_rect_to_i32};
pub use trim::DAMAGE_GAUGE;
pub use hazards::{HazardScratch, RetainedHazards};
pub use retained::{
    ACTIVE_TRIM_RELEASE_FRAMES, APPLE_TBDR_BEHIND_RELEASE_FRAMES, APPLE_TBDR_GATE_MIN_BYTES,
    APPLE_TBDR_RETAINED_MAX_BYTES, APPLE_TBDR_SMALL_AREA_FRAMES, Blit, Clear, ClearQuadCache,
    OffsetBlit,
    IS_APPLE_SILICON_TBDR, LOW_FILL_RATE_UMA_GATE_MIN_BYTES, Retained, RetainedDamagePolicy,
    RetainedEffect, RetainedEvent, RetainedSpec, RetainedState, TbdrDamageGate,
    USE_TBDR_RETAINED_GATE, armed_rect_pixels, is_intel_pre_xe_integrated_device_id,
    is_low_fill_rate_uma,
};
pub use hash_bits::{
    EnclosingLayerSig, LayerContentSig, LayerHazard, LayerHazards, LayerPartialMode, f32_bits,
    f32x4_bits, hash_instances, mix_words,
};
pub use hazards::{padded_edges_to_i32, rect_covers};
pub use arm::gather_bounds_inline;
#[cfg(not(target_arch = "wasm32"))]
pub use restore::{restore_via_copy, supports_scroll_blit};
pub use cull::{gather_bounds, patched_bounds};
#[cfg(not(target_arch = "wasm32"))]
pub use cull::{LoopUnitsState, PresentBaseline, Units, backdrop_effects_fit_present, loop_instance_geom_changed, patch_loop_units, units};

use super::*;

/// Rectangles a frame redraws at most.
pub const MAX_RECTS: usize = 8;

const _: () = assert!(MAX_RECTS <= u8::MAX as usize);

/// Fixed-capacity inline list of at most [`MAX_RECTS`] damage rectangles (`Copy`, zero heap
/// allocations).
#[derive(Clone, Copy, Debug)]
pub struct RectList<T> {
    items: [T; MAX_RECTS],
    len: u8,
}

impl<T: Copy + Default> RectList<T> {
    /// Creates an empty inline rectangle list.
    #[inline]
    pub fn new() -> Self {
        Self { items: [T::default(); MAX_RECTS], len: 0 }
    }

    /// Creates a one-element inline rectangle list.
    #[inline]
    pub fn single(item: T) -> Self {
        let mut out = Self::new();
        out.items[0] = item;
        out.len = 1;
        out
    }

    /// Copies `slice` into an inline list, returning `None` when `slice.len() > MAX_RECTS`.
    #[inline]
    pub fn try_from_slice(slice: &[T]) -> Option<Self> {
        if slice.len() > MAX_RECTS {
            return None;
        }
        let mut out = Self::new();
        out.items[..slice.len()].copy_from_slice(slice);
        out.len = slice.len() as u8;
        Some(out)
    }

    /// Transforms every rectangle in place into a new inline list without allocating.
    #[inline]
    pub fn map<U: Copy + Default>(self, mut f: impl FnMut(T) -> U) -> RectList<U> {
        let mut out = RectList::new();
        let n = usize::from(self.len);
        for (dst, &src) in out.items[..n].iter_mut().zip(&self.items[..n]) {
            *dst = f(src);
        }
        out.len = self.len;
        out
    }
}

impl<T> RectList<T> {
    #[inline]
    pub fn len(&self) -> usize { usize::from(self.len) }

    #[inline]
    pub fn is_empty(&self) -> bool { self.len == 0 }

    #[inline]
    pub fn as_slice(&self) -> &[T] { &self.items[..usize::from(self.len)] }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] { &mut self.items[..usize::from(self.len)] }

    #[inline]
    pub fn clear(&mut self) { self.len = 0; }

    /// Appends `item`, returning `false` without mutating when already at [`MAX_RECTS`].
    #[inline]
    #[must_use]
    pub fn try_push(&mut self, item: T) -> bool {
        let idx = usize::from(self.len);
        if idx >= MAX_RECTS {
            return false;
        }
        self.items[idx] = item;
        self.len += 1;
        true
    }

    #[inline]
    pub fn swap_remove(&mut self, index: usize) -> T
    where
        T: Copy,
    {
        let len = usize::from(self.len);
        assert!(index < len, "RectList::swap_remove index out of bounds");
        let last = len - 1;
        let removed = self.items[index];
        self.items[index] = self.items[last];
        self.len = last as u8;
        removed
    }

    #[inline]
    pub fn retain(&mut self, mut f: impl FnMut(&T) -> bool)
    where
        T: Copy,
    {
        let len = usize::from(self.len);
        let mut write = 0usize;
        for read in 0..len {
            let item = self.items[read];
            if f(&item) {
                self.items[write] = item;
                write += 1;
            }
        }
        self.len = write as u8;
    }

    #[inline]
    pub fn to_vec(&self) -> Vec<T>
    where
        T: Copy,
    {
        self.as_slice().to_vec()
    }
}

impl<T: Copy + Default> Default for RectList<T> {
    #[inline]
    fn default() -> Self { Self::new() }
}

impl<T: PartialEq> PartialEq for RectList<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool { self.as_slice() == other.as_slice() }
}

impl<T: Eq> Eq for RectList<T> {}

impl<T> std::ops::Deref for RectList<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] { self.as_slice() }
}

impl<T> std::ops::DerefMut for RectList<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] { self.as_mut_slice() }
}

impl<T> AsRef<[T]> for RectList<T> {
    #[inline]
    fn as_ref(&self) -> &[T] { self.as_slice() }
}

impl<'a, T> IntoIterator for &'a RectList<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter { self.as_slice().iter() }
}

/// Fullscreen exact-texel blit shader used when the presentation drawable lacks `COPY_DST`
/// (for example WebGL2 canvas targets): copies every texel via `textureLoad` with no filtering
/// and no blending.
#[cfg(not(target_arch = "wasm32"))]
pub const BLIT_WGSL: &str = r#"
@group(0) @binding(0) var source: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[index], 0.0, 1.0);
}
@fragment fn fs(@builtin(position) point: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(source, vec2<i32>(point.xy), 0);
}
"#;
// Keep below the verbatim `r#"` arm so `split_once` extractors read the raw shader.
/// Fullscreen exact-texel blit shader on `wasm32`
/// (minified via `crate::wgsl_minify::minify` to preserve the exact WGSL token stream).
#[cfg(target_arch = "wasm32")]
pub const BLIT_WGSL: &str = "@group(0)@binding(0)var source:texture_2d<f32>;@vertex fn vs(@builtin(vertex_index)index:u32)->@builtin(position)vec4<f32>{let points=array(vec2(-1.0,-1.0),vec2(3.0,-1.0),vec2(-1.0,3.0));return vec4(points[index],0.0,1.0);}@fragment fn fs(@builtin(position)point:vec4<f32>)->@location(0)vec4<f32>{return textureLoad(source,vec2<i32>(point.xy),0);}";

/// Whether a partial-damage pass can clear a scissored rectangle in the retained texture to
/// `clear`: opaque clears overwrite via the blended clear quad, and transparent black
/// (`[0.0; 4]`) overwrites via the non-blending `Clear` pipeline.
#[inline]
pub fn supports_clear(clear: [f32; 4]) -> bool {
    clear[3] == 1.0 || clear == [0.0; 4]
}

/// How `draw_armed` updated the kept frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptDraw {
    /// The kept frame was already current, so only the armed rectangles were redrawn and the
    /// swap chain may present only those rectangles (`Present1` dirty rects on Windows).
    Partial,
    /// The kept frame was already current and only the armed rectangles were redrawn into it,
    /// but the swap-chain restore copied the entire kept texture into a preserving back buffer
    /// (`CopyPlan::Whole`, e.g. during ring seeding or when coalesced history reaches the area
    /// threshold), so the swap chain must present the whole window without classifying the kept
    /// frame as `"kept behind"`.
    PartialWholePresent,
    /// The kept frame was behind (first frame, or the previous frame drew whole — e.g. with a
    /// native surface, blur, effect or turned layer): the whole frame was drawn into the kept
    /// frame to bring it current, so the swap chain must present the whole window on this frame.
    Whole,
}

/// What the armed rectangles came to.
pub type Drawn = Result<KeptDraw, &'static str>;

/// Target metadata shared by partial-frame arming helpers.
#[derive(Clone, Copy)]
pub struct DamageTarget {
    pub clear: [f32; 4],
    pub size: (u32, u32),
    pub format: rune_gpu::TextureFormat,
    pub copy_dst: bool,
}

pub type PaintKey = (u64, (u32, u32));
pub type PaintCache<T> = Option<(PaintKey, T)>;
/// The renderer's side of a partial frame.
pub struct DamageState {
    pub retained: RetainedState,
    /// Adapter-aware retained-damage gating policy (Apple TBDR, low-fill-rate UMA, or Standard).
    pub policy: RetainedDamagePolicy,
    pub blit: Option<Blit>,
    pub offset_blit: Option<OffsetBlit>,
    pub clear_transparent: Option<Clear>,
    pub armed: Vec<[u32; 4]>,
    /// For each armed rectangle, the instances whose quads reach it (`arm_cycle`), when only
    /// those are drawn there; `None` or empty: every instance is.
    pub runs: Option<std::sync::Arc<Runs>>,
    /// Reusable unit/run buffers for `arm_damage_culled` and `arm_loop`.
    pub scratch: CullScratch,
    /// Reusable per-frame `BackdropBlur` hazard and prefix-comparison scratch.
    pub hazard_scratch: HazardScratch,
    /// The paint and target size `arm_cycle` last found its rectangles and runs for, and them.
    pub cycle: PaintCache<Result<std::sync::Arc<Cull>, &'static str>>,
    /// Explicit sync state of `arm_loop`'s cached culling units relative to `Uploads::baseline`.
    #[cfg(not(target_arch = "wasm32"))]
    pub loop_units: LoopUnitsState,
    pub layers_reached: bool,
    pub loop_armed: bool,
    pub use_copy: bool,
    pub clear: [f32; 4],
    pub drawn: Option<Drawn>,
    pub last_restore: restore::RestoreRecord,
    pub copy_ring: CopyRing,
    pub copy_ring_target: CopyRingTarget,
    pub last_copy_plan: copy_ring::CopyPlanRecord,
    /// Optional validated GPU scroll-blit shift armed alongside `armed` dirty strips for this frame.
    pub scroll_blit: Option<ScrollBlit>,
    pub last_scroll_blit: ScrollBlitRecord,
    /// The armed rectangles are a loop-only frame's (`arm_loop`), for `RUNE_LOOP_CHECK=2`.
    #[cfg(not(target_arch = "wasm32"))]
    pub looped: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub pixel: Option<super::pixel_check::Check>,
    /// What a compositor that opted in to partial frames said of this frame.
    pub slots: Slots,
    /// Cleanliness of the previous presented frame and whether this frame ran a matching hooked draw.
    #[cfg(not(target_arch = "wasm32"))]
    pub present_baseline: PresentBaseline,
    /// Resident clear-quad bytes and staging/error epochs for `arm_damage_target` staging dedup.
    pub clear_quad_cache: ClearQuadCache,
    /// Reusable filtered patched-index scratch for `arm_loop_inline`.
    #[cfg(not(target_arch = "wasm32"))]
    pub filtered_patched: Vec<u32>,
    /// Rust-heap gauge lease feeding `rune.render.damage`.
    pub gauge: procwatch::Lease,
}

/// What a compositor that paints only through the renderer (`Compositor::partial_frames`) said of
/// this frame: none (`draw_with` draws whole), its frame (`draw_with` takes the armed rectangles;
/// effect slots draw it whole), or its frame with unchanged slots (`Frame::effects_unchanged`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Slots { #[default] Off, Armed, Unchanged }

/// The damage state. After a frame panicked holding it, the kept frame may not hold what the state
/// says: it's marked behind and nothing stays armed, so the next armed frame draws whole.
pub fn lock(damage: &std::sync::Mutex<DamageState>) -> std::sync::MutexGuard<'_, DamageState> {
    let mut retired = None;
    let mut retired_scroll = None;
    let guard = damage.lock().unwrap_or_else(|poisoned| {
        let mut d = poisoned.into_inner();
        retired_scroll = d.retained.take_scroll_back();
        let policy = d.policy;
        retired = d.retained.step_with_policy(RetainedEvent::DrawFailedOrUnarmed, policy).1;
        d.armed.clear(); d.hazard_scratch.reset_armed();
        d.scratch.clear_units_cache();
        d.runs = None;
        (d.layers_reached, d.loop_armed, d.use_copy, d.drawn, d.last_restore) = (false, false, false, None, Default::default());
        d.copy_ring.reset();
        d.copy_ring_target = CopyRingTarget::NonPreserving;
        d.last_copy_plan = Default::default();
        d.scroll_blit = None;
        d.last_scroll_blit = Default::default();
        d.clear_quad_cache.invalidate();
        #[cfg(not(target_arch = "wasm32"))]
        { d.present_baseline = PresentBaseline::Stale; d.loop_units.invalidate(); d.filtered_patched.clear(); }
        d.sync_gauge();
        damage.clear_poison();
        d
    });
    if retired.is_some() || retired_scroll.is_some() {
        drop(guard);
        drop(retired);
        drop(retired_scroll);
        return lock(damage);
    }
    guard
}

impl Renderer {
    /// The damage state, recovered when a frame panicked holding it: the kept frame may not hold
    /// what the state says, so it's marked behind and nothing stays armed (`lock`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn lock_damage(&self) -> std::sync::MutexGuard<'_, DamageState> {
        lock(&self.damage)
    }

    /// The armed frame redraws its rectangles over a current kept frame, and no layer is among
    /// what it draws there: `prepare` leaves the layers as the last frame planned and drew them.
    /// Per `DamageState::runs`, `None` or a slice shorter than the armed rect count (including
    /// outer-empty `Some(vec![])`) falls back to unculled `draw_layer_range`, whereas
    /// `Some(vec![vec![]])` covers one armed rect with zero reaching runs.
    pub fn cycle_leaves_layers(&self) -> bool {
        let d = lock(&self.damage);
        let rect_count = d.armed.len().min(MAX_RECTS);
        d.loop_armed
            && rect_count > 0
            && d.runs.as_ref().is_some_and(|r| r.len() >= rect_count)
            && !d.layers_reached
            && d.retained.is_current()
    }

    /// After every frame: whether it redrew only the armed rectangles, or why not. A frame that
    /// drew any other way leaves the kept frame behind.
    pub fn damage_drawn(&self) -> Drawn {
        let mut d = lock(&self.damage);
        d.armed.clear(); d.loop_armed = false; d.hazard_scratch.reset_armed();
        #[cfg(not(target_arch = "wasm32"))]
        let (stale, loop_units_changed) = {
            d.looped = false;
            let prev_loop_bytes = d.loop_units.heap_bytes();
            d.loop_units.on_frame_ended();
            let changed = d.loop_units.heap_bytes() != prev_loop_bytes;
            // The check may wait on the GPU to resolve: not while the damage state is locked.
            let pixel = d.pixel.take();
            drop(d);
            let pixel = pixel.map(|mut c| { c.frame_ended(); c });
            d = lock(&self.damage);
            let stale = match pixel {
                Some(c) if d.pixel.is_none() => { d.pixel = Some(c); None }
                other => other,
            };
            (stale, changed)
        };
        #[cfg(target_arch = "wasm32")]
        let loop_units_changed = false;
        let slots = std::mem::replace(&mut d.slots, Slots::Off);
        d.copy_ring_target = CopyRingTarget::NonPreserving;
        d.scroll_blit = None;
        let drawn = d.drawn.take().unwrap_or(Err("not armed"));
        let (retired, retired_scroll) = if drawn.is_err() {
            d.copy_ring.reset();
            d.clear_quad_cache.invalidate();
            let policy = d.policy;
            let retired = d.retained.step_with_policy(RetainedEvent::DrawFailedOrUnarmed, policy).1;
            // Preserve `ScrollBack` across transient whole-frame transitions to `Behind` while
            // `Retained` remains allocated at the matching `(size, format)`, retiring only via
            // idle grace or when `Retained` itself is released/trimmed/resized.
            let scroll = if retired.is_none() {
                d.retained.tick_scroll_back_idle()
            } else {
                None
            };
            (retired, scroll)
        } else {
            (None, None)
        };
        if retired.is_some() || retired_scroll.is_some() || loop_units_changed { d.sync_gauge(); }
        #[cfg(not(target_arch = "wasm32"))]
        d.present_baseline.finish_frame(
            drawn.is_ok() && self.in_place_besides_effects().is_ok(),
            drawn == Err("effect") && slots != Slots::Off && self.in_place_besides_effects().is_ok(),
        );
        #[cfg(target_arch = "wasm32")]
        let _ = slots;
        drop(d);
        drop(retired);
        drop(retired_scroll);
        #[cfg(not(target_arch = "wasm32"))]
        drop(stale);
        drawn
    }

    /// Disarms any pending partial-damage rectangles before encoding a forced whole-frame draw
    /// (such as Win32 drag-resize into a shared target or a compositor target/clear mismatch)
    /// without advancing `RetainedState::Behind` frame expiry — the completed frame still reports
    /// once via [`Self::damage_drawn`].
    pub fn disarm_damage(&self) {
        let mut d = lock(&self.damage);
        d.armed.clear();
        #[cfg(not(target_arch = "wasm32"))]
        if d.loop_armed { d.loop_units.invalidate(); }
        d.loop_armed = false;
        d.hazard_scratch.reset_armed();
        let old_runs = d.runs.take();
        d.scratch.stash_runs(old_runs);
        d.layers_reached = false;
        d.drawn = None;
        d.slots = Slots::Off;
        d.copy_ring.reset();
        d.copy_ring_target = CopyRingTarget::NonPreserving;
        d.scroll_blit = None;
        d.last_scroll_blit = Default::default();
        let retired_scroll = d.retained.take_scroll_back();
        d.clear_quad_cache.invalidate();
        #[cfg(not(target_arch = "wasm32"))]
        {
            d.looped = false;
        }
        d.sync_gauge();
        drop(d);
        drop(retired_scroll);
    }

    /// Disarms any pending partial-damage rectangles when armed for a different `viewport` or
    /// `clear` colour (for example when a compositor mutates `Frame::size` after `Frame::prepare_ui`
    /// and then calls `Frame::draw_ui`).
    pub fn disarm_damage_if_target_differs(&self, viewport: (u32, u32), clear: [f32; 4]) {
        let matches = {
            let d = lock(&self.damage);
            if d.armed.is_empty() {
                true
            } else {
                let armed_size = d
                    .retained
                    .priming_spec()
                    .map(|s| s.size)
                    .or_else(|| {
                        d.retained
                            .as_allocated()
                            .map(|k| (k.texture.width(), k.texture.height()))
                    });
                armed_size == Some(viewport) && d.clear == clear
            }
        };
        if !matches {
            self.disarm_damage();
        }
    }

    /// Whether the frame about to be armed is an opted-in compositor's, set every frame before arming.
    #[cfg(any(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn arm_for_compositor(&self, on: bool) {
        lock(&self.damage).slots = if on { Slots::Armed } else { Slots::Off };
    }

    /// This frame's effect slots paint what they painted in the last (`Frame::effects_unchanged`);
    /// nothing unless it's an opted-in compositor's frame.
    pub fn effects_unchanged(&self) {
        let mut d = lock(&self.damage);
        if d.slots == Slots::Armed { d.slots = Slots::Unchanged; }
    }

    /// Whether the armed frame is an opted-in compositor's (`arm_for_compositor`).
    pub fn armed_for_compositor(&self) -> bool {
        lock(&self.damage).slots != Slots::Off
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn in_place_besides_effects(&self) -> Result<(), &'static str> {
        if self.has_backdrop_blur() { return Err("backdrop blur"); }
        if !self.layers.in_place() { return Err("layer"); }
        if self.has_active_surfaces() { return Err("surface"); }
        Ok(())
    }

    /// Whether this frame can redraw only part of its target: nothing draws there but its own
    /// instances (no turned or blurred layer, effect slot, backdrop blur or native surface moves
    /// pixels the instances don't say). With `slots`, effect slots may draw there
    /// too: their hook paints what it painted in the last frame (`Compositor::partial_frames`),
    /// unless one asks for a backdrop, which needs the whole target up to it.
    pub fn redraws_in_place(&self, slots: bool) -> Result<(), &'static str> {
        let backdrop = |i: &Instance| i.kind() == Some(Kind::BackdropBlur) || i.params[0] != 0.0;
        if !self.effects.is_empty() && !(slots && !self.effects.iter().any(|(_, i)| backdrop(i))) { return Err("effect"); }
        self.in_place_besides_effects()
    }

    /// Whether a whole-frame GPU fallback (`Err("effect")`) caused solely by `El::effect_backdrop(true)`
    /// slots may still present only `present` dirty rects (`Present1` / `VK_KHR_incremental_present`)
    /// because every backdrop slot lies inside a `present` rect. Must be called before
    /// `damage_drawn()` clears per-frame slot state.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn can_present_whole_as_partial(&self, present: &[[i32; 4]], size: (u32, u32)) -> bool {
        let d = lock(&self.damage);
        let ready = d.drawn == Some(Err("effect"))
            && d.slots == Slots::Unchanged
            && d.present_baseline.can_present_partial();
        drop(d);
        ready
            && self.in_place_besides_effects().is_ok()
            && backdrop_effects_fit_present(&self.effects, present, size)
    }

    /// Declares whether the current frame's presentation target preserves back-buffer contents
    /// across swap-chain flips (`CopyRingTarget::Preserving`) or must always receive a full-frame
    /// copy (`CopyRingTarget::NonPreserving`). Cleared back to `NonPreserving` in `damage_drawn`.
    pub fn set_damage_copy_target(&self, target: CopyRingTarget) {
        lock(&self.damage).copy_ring_target = target;
    }

    /// Clears any unconsumed verified-prefix hint on the partial-damage cull scratch.
    #[inline]
    pub(crate) fn clear_damage_verified_prefix(&self) {
        lock(&self.damage).scratch.clear_pending_verified_prefix();
    }

    /// Records a one-shot verified unchanged leading instance prefix (`verified_prefix`) validated
    /// against `Baseline::Shadow` generation `base_stream_gen` for the upcoming `instances_id`
    /// (`(ptr, len)`) assigned generation `next_stream_gen`.
    #[inline]
    pub(crate) fn set_damage_verified_prefix(
        &self,
        base_stream_gen: u64,
        next_stream_gen: u64,
        instances_id: (usize, usize),
        verified_prefix: usize,
    ) {
        lock(&self.damage).scratch.set_pending_verified_prefix(
            base_stream_gen,
            next_stream_gen,
            instances_id,
            verified_prefix,
        );
    }

    /// Rectangles are armed for the next `draw` (asked before it looks up its target's texture).
    pub fn armed(&self) -> bool {
        !lock(&self.damage).armed.is_empty()
    }

}

#[cfg(test)]
#[path = "inline_wgsl_fast_tests.rs"]
mod inline_wgsl_fast_tests;
