//! Bounded offscreen raster cache for `El::cache()` (`Kind::Layer` with `params[3] == 1.0`) in
//! [`CpuPainter`](super::CpuPainter).
//!
//! When a cached layer first paints (miss), its full unclipped device-pixel bounds (`marker.rect`)
//! are rasterized once into a tightly packed premultiplied sRGB `Bgra8` buffer and retained under
//! `(node_id, signature)` unpacked from `marker.radii` / `marker.uv`. Subsequent frames where only
//! outer translation (`live_offset`), uniform scaling (`live_scale`), outer clip, or opacity change
//! skip binning, damage hashing, and vector rasterization of all inner instances and composite the
//! cached bitmap directly onto dirty tiles:
//! - Exact integer 1:1 translations use a row-wise blit (`copy_from_slice` when opaque, fast
//!   premultiplied BGRA8 source-over with zero-alpha skip when translucent).
//! - Scaled (`live_scale`) or fractional translations use clamped bilinear resampling matching
//!   `shader.wgsl`'s `KIND_LAYER` branch (`uv.z > 0.0`).
//!
//! Memory is strictly capped by [`MAX_CACHE_DIM`] (4096 px per side) and an LRU byte budget
//! (default [`DEFAULT_CACHE_BUDGET`] = 64 MiB), with idle/periodic eviction via
//! [`LayerCache::trim_unused`] and [`LayerCache::give_back`].

use rune_core::HashMap;

use super::bin::{Bins, Layer, Show};
use super::blend::{self, q};
use super::image_stamps::ImageStamps;
use super::raster::{self, Exec};
use super::{Scene, Target};
use rune_paint::{Instance, Kind};
use rune_text::FontSmoothing;

/// Default total byte cap for retained CPU layer bitmaps (64 MiB at 4 bytes/pixel `Bgra8`).
pub(super) const DEFAULT_CACHE_BUDGET: u64 = 64 * 1024 * 1024;
/// Maximum width or height of one cached layer bitmap in device pixels, matching GPU `layers.rs`.
pub(super) const MAX_CACHE_DIM: u32 = rune_paint::MAX_CACHE_DIM;
/// Drawn frames an unshown cached layer stays warm before periodic soft trim drops it, matching
/// GPU `layers/rest.rs`.
const RETAINED_TRIM_GRACE_FRAMES: u64 = 4;
/// Minimum/maximum scale factor ratio when reusing a cached raster for a *non-elided* layer
/// whose `marker.rect` size changed under the same signature. Beyond this band, inner instances
/// are re-rasterized crisp at the new dimensions. (Elided layers from `RuntimeCore` always hit
/// because `RuntimeCore` owns `STATIC_SCALE_SETTLE` crisp re-rasterization.)
const SCALE_RATIO_MIN: f32 = 0.25;
const SCALE_RATIO_MAX: f32 = 4.0;
/// Guard against extreme non-finite or saturating device coordinates when sizing offscreen targets.
pub(super) const MAX_LAYER_COORD: f32 = 1e8;

/// `(node_id, signature)` identifying a cached `El::cache()` layer raster.
#[doc(hidden)]
pub type CacheKey = (u64, u64);

/// Reference to a cached layer entry guaranteed resident for the current frame.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct CacheRef {
    pub key: CacheKey,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    slot: u32,
}

impl CacheRef {
    #[inline]
    fn from_entry(entry: &CacheEntry, slot: u32) -> Self {
        Self {
            key: entry.key,
            generation: entry.generation,
            width: entry.width,
            height: entry.height,
            slot,
        }
    }
}

impl PartialEq for CacheRef {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && self.generation == other.generation
            && self.width == other.width
            && self.height == other.height
    }
}

impl Eq for CacheRef {}

/// Snapshot of CPU layer-cache activity for deterministic tests.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct LayerCacheStats {
    pub entries: usize,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub rasterized_primitives: u64,
    pub evictions: u64,
}

/// Scene-wide switches that alter the pixels rasterized inside an offscreen layer.
/// (`lcd` is always `false` inside layers; `degraded` is never read by the rasterizer, and
/// `native_surfaces` / `compositor` do not alter eligible cached scopes.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CacheFlags {
    srgb_blend: bool,
    smoothing: Option<FontSmoothing>,
    fade_stops: [u32; 2],
    dither: bool,
    spatial_hash: u64,
}

impl CacheFlags {
    #[inline]
    fn of(scene: &Scene<'_>) -> Self {
        Self {
            srgb_blend: scene.srgb_blend,
            smoothing: scene.smoothing,
            fade_stops: [scene.fade_stops[0].to_bits(), scene.fade_stops[1].to_bits()],
            dither: scene.dither,
            spatial_hash: crate::hash_spatial_nodes(scene.spatial_nodes),
        }
    }
}

/// One retained premultiplied sRGB `Bgra8` bitmap for an `El::cache()` subtree.
pub(super) struct CacheEntry {
    key: CacheKey,
    generation: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) px: Vec<u8>,
    pub(super) opaque: bool,
    has_glyphs: bool,
    atlas_resets: u64,
    image_hash: Option<u64>,
    flags: CacheFlags,
    last_used: u64,
}

impl CacheEntry {
    #[inline]
    fn bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * 4
    }
}

/// LRU-bounded offscreen raster cache owned by [`CpuPainter`](super::CpuPainter).
///
/// Holds an empty `Vec` and empty key index until a frame actually contains an eligible cached
/// layer, performing zero heap allocations on non-cached scenes.
pub(super) struct LayerCache {
    entries: Vec<CacheEntry>,
    by_key: HashMap<CacheKey, u32>,
    bytes: u64,
    budget: u64,
    frame_stamp: u64,
    next_gen: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    hits: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    misses: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    rasterized_primitives: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    evictions: u64,
}

impl Default for LayerCache {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            by_key: HashMap::default(),
            bytes: 0,
            budget: DEFAULT_CACHE_BUDGET,
            frame_stamp: 0,
            next_gen: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            hits: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            misses: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            rasterized_primitives: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            evictions: 0,
        }
    }
}

impl LayerCache {
    /// Resolves `r` to its current slot in `self.entries`, probing `r.slot` first and falling back
    /// to `self.by_key` when a later `swap_remove` relocated the entry.
    #[inline]
    fn slot_of(&self, r: CacheRef) -> Option<usize> {
        let slot = r.slot as usize;
        if let Some(e) = self.entries.get(slot)
            && e.key == r.key
        {
            return (e.generation == r.generation).then_some(slot);
        }
        let &mapped = self.by_key.get(&r.key)?;
        let idx = mapped as usize;
        let e = &self.entries[idx];
        (e.key == r.key && e.generation == r.generation).then_some(idx)
    }

    /// Looks up the resident entry for `cache_ref`.
    #[inline]
    pub(super) fn get(&self, r: CacheRef) -> Option<&CacheEntry> {
        self.slot_of(r).map(|idx| &self.entries[idx])
    }

    /// Whether `cache_ref` is still resident (guards `CpuPainter::localized_patch` after trimming).
    #[inline]
    pub(super) fn contains(&self, r: CacheRef) -> bool {
        self.get(r).is_some()
    }

    /// Advances `frame_stamp` and refreshes `last_used` for every active `cache_ref` in `layers`
    /// when a localized geometry patch commits without running [`Self::plan_and_rasterize`], so
    /// unshown cached layers continue aging toward [`Self::trim_unused`] eviction.
    #[inline]
    pub(super) fn touch_active(&mut self, layers: &[Layer]) {
        if self.entries.is_empty() {
            return;
        }
        self.frame_stamp = self.frame_stamp.wrapping_add(1);
        let stamp = self.frame_stamp;
        for l in layers {
            let Some(r) = l.cache_ref else { continue };
            if let Some(idx) = self.slot_of(r) {
                self.entries[idx].last_used = stamp;
            }
        }
    }

    /// Reports the currently retained `(node_id, signature)` entries into `out` so `RuntimeCore`
    /// can elide cached subtrees on pan (`live_offset`) and during active zoom (`live_scale`).
    /// Performs zero allocations when both cache and `out` are empty.
    pub(super) fn sync_resident(&self, out: &mut HashMap<u64, u64>) {
        if self.entries.is_empty() {
            if !out.is_empty() {
                out.clear();
            }
            return;
        }
        if !out.is_empty() {
            out.clear();
        }
        for e in &self.entries {
            out.insert(e.key.0, e.key.1);
        }
    }

    /// Periodic soft trim during sustained activity: drops unshown cached layers untouched for at
    /// least [`RETAINED_TRIM_GRACE_FRAMES`] frames and removes them from `resident`.
    pub(super) fn trim_unused(&mut self, resident: &mut HashMap<u64, u64>) {
        let stamp = self.frame_stamp;
        let mut i = 0;
        while i < self.entries.len() {
            let keep = stamp.saturating_sub(self.entries[i].last_used) < RETAINED_TRIM_GRACE_FRAMES;
            if keep {
                i += 1;
            } else {
                let evicted = self.remove_at(i);
                resident.remove(&evicted.key.0);
            }
        }
        if self.entries.is_empty() {
            self.release_empty_storage();
        }
    }

    /// Releases cached layers on window rest: always drops entries not drawn in the last frame;
    /// when `all` is true (hidden/minimized rest), drops every retained entry and shrinks storage
    /// so RSS returns to zero. Returns `true` if any active (last-frame) entry was evicted.
    pub(super) fn give_back(&mut self, all: bool, resident: &mut HashMap<u64, u64>) -> bool {
        let stamp = self.frame_stamp;
        if all {
            let had_active = self.entries.iter().any(|e| e.last_used == stamp);
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.evictions += self.entries.len() as u64;
            }
            for e in self.entries.drain(..) {
                resident.remove(&e.key.0);
            }
            self.by_key.clear();
            self.release_empty_storage();
            self.bytes = 0;
            return had_active;
        }
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].last_used == stamp {
                i += 1;
            } else {
                let evicted = self.remove_at(i);
                resident.remove(&evicted.key.0);
            }
        }
        if self.entries.is_empty() {
            self.release_empty_storage();
        }
        false
    }

    /// Sets the byte budget (test-only helper) and evicts LRU entries above the new limit.
    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn set_budget(&mut self, bytes: u64) {
        self.budget = bytes;
        while self.bytes > self.budget {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(idx, _)| idx)
            else {
                break;
            };
            let _evicted = self.remove_at(oldest);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn stats(&self) -> LayerCacheStats {
        LayerCacheStats {
            entries: self.entries.len(),
            bytes: self.bytes,
            hits: self.hits,
            misses: self.misses,
            rasterized_primitives: self.rasterized_primitives,
            evictions: self.evictions,
        }
    }

    /// Resolves cache hits and rasterizes eligible misses in `layers`, assigning `Layer::cache_ref`
    /// only for layers guaranteed resident in `self` for this frame.
    ///
    /// Layers that exceed [`MAX_CACHE_DIM`], exceed `self.budget`, use `Blend::PlusLighter`, are
    /// turned/nested, or cannot fit without evicting another layer used in this same frame keep
    /// `cache_ref = None` and fall back to normal per-tile scratch rendering.
    pub(super) fn plan_and_rasterize(
        &mut self,
        scene: &Scene<'_>,
        layers: &mut [Layer],
        stamps: &mut ImageStamps,
        wide: &dyn Exec,
    ) {
        if !layers.iter().any(|l| l.cache.is_some()) {
            if !self.entries.is_empty() {
                self.frame_stamp = self.frame_stamp.wrapping_add(1);
            }
            return;
        }
        self.frame_stamp = self.frame_stamp.wrapping_add(1);
        let stamp = self.frame_stamp;
        let flags = CacheFlags::of(scene);

        // Pass 1: touch all valid hits first so a sibling miss cannot evict an active hit in the
        // same frame. `layers` is sorted by ascending `begin` (`plan_layers_into`).
        let mut skip_until = 0u32;
        for l in layers.iter_mut() {
            l.cache_ref = None;
            if l.begin < skip_until {
                continue;
            }
            if l.show == Show::Render && l.turn.is_some() {
                skip_until = l.end;
                continue;
            }
            let Some(key) = eligible_key(scene, l) else { continue };
            let has_children = (l.begin as usize) + 1 < (l.end as usize);
            let begin = &scene.instances[l.begin as usize];
            if let Some(&slot) = self.by_key.get(&key) {
                let idx = slot as usize;
                if is_valid(&self.entries[idx], scene, l, begin, flags, has_children, stamps) {
                    let e = &mut self.entries[idx];
                    e.last_used = stamp;
                    l.cache_ref = Some(CacheRef::from_entry(e, slot));
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.hits += 1;
                    }
                    skip_until = l.end;
                } else if self.entries[idx].last_used != stamp {
                    let _stale = self.remove_at(idx);
                }
            }
        }

        // Pass 2: rasterize eligible misses that fit within `MAX_CACHE_DIM` and `self.budget`.
        let mut skip_until = 0u32;
        for l in layers.iter_mut() {
            if l.begin < skip_until {
                continue;
            }
            if l.show == Show::Render && (l.turn.is_some() || l.cache_ref.is_some()) {
                skip_until = l.end;
                continue;
            }
            let Some(key) = eligible_key(scene, l) else { continue };
            let has_children = (l.begin as usize) + 1 < (l.end as usize);
            if !has_children {
                continue;
            }
            // A duplicate key earlier in the same frame may have just populated `key`.
            let begin = &scene.instances[l.begin as usize];
            if let Some(&slot) = self.by_key.get(&key) {
                let idx = slot as usize;
                if is_valid(&self.entries[idx], scene, l, begin, flags, has_children, stamps) {
                    let e = &mut self.entries[idx];
                    e.last_used = stamp;
                    l.cache_ref = Some(CacheRef::from_entry(e, slot));
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.hits += 1;
                    }
                    skip_until = l.end;
                }
                // Keep the existing same-frame entry when a duplicate key has incompatible bounds;
                // this layer falls back to per-tile scratch rendering so `by_key` stays 1:1.
                continue;
            }
            let inner = &scene.instances[l.begin as usize + 1..l.end as usize];
            if scope_needs_gpu(scene, begin, inner) {
                continue;
            }
            let Some((w, h)) = target_size(l.edges) else { continue };
            if w > MAX_CACHE_DIM || h > MAX_CACHE_DIM {
                continue;
            }
            let needed = u64::from(w) * u64::from(h) * 4;
            if needed > self.budget {
                continue;
            }
            // Drop any obsolete raster for the same `node_id` before counting budget so a scale
            // settle or content edit does not double-count memory or evict unrelated caches.
            self.drop_node_before(key.0, stamp);
            if !self.evict_lru_for(needed, stamp) {
                continue;
            }
            let Ok(slot) = u32::try_from(self.entries.len()) else {
                continue;
            };
            let has_glyphs = inner.iter().any(|i| i.kind() == Some(Kind::Glyph));
            let image_hash = inner_image_hash(scene, inner, stamps);
            let d = [-l.edges[0] as f32, -l.edges[1] as f32];
            let moved: Vec<Instance> = inner
                .iter()
                .map(|i| {
                    let mut m = *i;
                    m.translate(d[0], d[1]);
                    m
                })
                .collect();
            let part = scene.part(&moved, (w, h), l.begin + 1);
            let part_bins = Bins::of(&part);
            let mut px = vec![0u8; needed as usize];
            let all: Vec<u32> = (0..part_bins.tile_count() as u32).collect();
            let _report = raster::run(&part, &part_bins, &mut Target::new(&mut px, w, h), &all, wide, wide);
            let opaque = px.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
            self.next_gen = self.next_gen.wrapping_add(1);
            let generation = self.next_gen;
            let cache_ref = self.push_entry(
                CacheEntry {
                    key,
                    generation,
                    width: w,
                    height: h,
                    px,
                    opaque,
                    has_glyphs,
                    atlas_resets: scene.atlas_resets,
                    image_hash,
                    flags,
                    last_used: stamp,
                },
                slot,
            );
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.misses += 1;
                self.rasterized_primitives += inner.len() as u64;
            }
            l.cache_ref = Some(cache_ref);
            skip_until = l.end;
        }
        debug_assert_eq!(self.bytes, self.entries.iter().map(CacheEntry::bytes).sum::<u64>());
        debug_assert_eq!(self.by_key.len(), self.entries.len());
        debug_assert!(self.bytes <= self.budget);
    }

    fn push_entry(&mut self, entry: CacheEntry, slot: u32) -> CacheRef {
        debug_assert_eq!(self.entries.len(), slot as usize);
        let cache_ref = CacheRef::from_entry(&entry, slot);
        let key = entry.key;
        self.bytes += entry.bytes();
        self.entries.push(entry);
        let replaced = self.by_key.insert(key, slot);
        debug_assert_eq!(replaced, None);
        cache_ref
    }

    fn release_empty_storage(&mut self) {
        if self.entries.capacity() > 0 {
            self.entries.shrink_to_fit();
        }
        if self.by_key.capacity() > 0 {
            self.by_key.shrink_to_fit();
        }
    }

    fn remove_at(&mut self, idx: usize) -> CacheEntry {
        let evicted = self.entries.swap_remove(idx);
        let removed = self.by_key.remove(&evicted.key);
        debug_assert_eq!(removed, Some(idx as u32));
        if let Some(moved) = self.entries.get(idx) {
            let prev = self.by_key.insert(moved.key, idx as u32);
            debug_assert_eq!(prev, Some(self.entries.len() as u32));
        }
        self.bytes -= evicted.bytes();
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.evictions += 1;
        }
        evicted
    }

    fn drop_node_before(&mut self, node_id: u64, stamp: u64) {
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].key.0 == node_id && self.entries[i].last_used < stamp {
                let _stale = self.remove_at(i);
            } else {
                i += 1;
            }
        }
    }

    fn evict_lru_for(&mut self, needed: u64, stamp: u64) -> bool {
        let active_bytes: u64 = self
            .entries
            .iter()
            .filter(|e| e.last_used == stamp)
            .map(CacheEntry::bytes)
            .sum();
        if active_bytes.saturating_add(needed) > self.budget {
            return false;
        }
        while self.bytes.saturating_add(needed) > self.budget {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.last_used < stamp)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(idx, _)| idx)
            else {
                return false;
            };
            let _evicted = self.remove_at(oldest);
        }
        true
    }
}

#[inline]
fn eligible_key(scene: &Scene<'_>, l: &Layer) -> Option<CacheKey> {
    if l.show != Show::Render || l.additive || l.turn.is_some() || !l.blend_mode.is_normal() {
        return None;
    }
    let key = l.cache?;
    let begin = &scene.instances[l.begin as usize];
    if begin.spatial_id() != 0 {
        return None;
    }
    if scene.has_active_spatial_nodes()
        && scene
            .instances
            .get(l.begin as usize + 1..l.end as usize)
            .is_some_and(|inner| inner.iter().any(|c| c.spatial_id() != 0))
    {
        return None;
    }
    let r = begin.rect;
    if !r.iter().all(|v| v.is_finite()) || r[2] <= 0.0 || r[3] <= 0.0 {
        return None;
    }
    Some(key)
}

#[inline]
fn target_size(edges: [i32; 4]) -> Option<(u32, u32)> {
    let w = edges[2].checked_sub(edges[0]).and_then(|d| u32::try_from(d).ok())?;
    let h = edges[3].checked_sub(edges[1]).and_then(|d| u32::try_from(d).ok())?;
    (w > 0 && h > 0).then_some((w, h))
}

/// Whether this scope or its children use any GPU-only / degradable feature that must not be
/// baked into a retained CPU layer bitmap (e.g. an inner `BackdropBlur` would see `layer_depth == 0`
/// inside `scene.part` and blur the layer's own transparent buffer instead of being skipped, and a
/// degraded blur/turn would freeze an unblurred/unrotated raster).
fn scope_needs_gpu(scene: &Scene<'_>, begin: &Instance, inner: &[Instance]) -> bool {
    if !scene.srgb_blend
        || begin.params[2] != 0.0
        || begin.params[3] == rune_paint::LAYER_SHADER_PARAM
        || begin.params[3] == rune_paint::LAYER_MASK_PARAM
        || begin.params[3] == rune_paint::LAYER_MOTION_BLUR_PARAM
        || begin.params[3] == rune_paint::LAYER_SCROLL_FADE_BLUR_PARAM
        || begin.params[3] == rune_paint::LAYER_DROP_SHADOW_PARAM
        || begin.params[3] == rune_paint::LAYER_RENDER_EFFECT_PARAM
        || begin.is_affine_layer()
        || begin.is_perspective_layer()
        || begin.border[1] != 0.0
        || !begin.layer_filter().is_linear()
        || begin.layer_mips()
    {
        return true;
    }
    inner.iter().any(|inst| match inst.kind() {
        Some(Kind::BackdropBlur) => true,
        Some(Kind::Layer) => {
            inst.params[2] != 0.0
                || inst.params[3] == rune_paint::LAYER_SHADER_PARAM
                || inst.params[3] == rune_paint::LAYER_MASK_PARAM
                || inst.params[3] == rune_paint::LAYER_MOTION_BLUR_PARAM
                || inst.params[3] == rune_paint::LAYER_SCROLL_FADE_BLUR_PARAM
                || inst.params[3] == rune_paint::LAYER_DROP_SHADOW_PARAM
                || inst.params[3] == rune_paint::LAYER_RENDER_EFFECT_PARAM
                || inst.is_affine_layer()
                || inst.is_perspective_layer()
                || (inst.border[1] != 0.0 && super::bin::quarter(inst).is_none())
                || ((!inst.layer_filter().is_linear() || inst.layer_mips()) && (inst.border[1] != 0.0 || inst.params[3] == 1.0))
        }
        Some(Kind::Effect) => scene.compositor || scene.cpu_effects,
        _ => false,
    })
}

fn is_valid(
    entry: &CacheEntry,
    scene: &Scene<'_>,
    l: &Layer,
    begin: &Instance,
    flags: CacheFlags,
    has_children: bool,
    stamps: &mut ImageStamps,
) -> bool {
    if !has_children {
        // Elided `El::cache()` scope from `RuntimeCore`: baked pixels stay valid across
        // `ImagePage::dirty` (never cleared on CPU-only windows), `atlas_resets`, `fade_stops`,
        // and `scene.degraded` flips. Mirrors GPU `render/layers/plan.rs`.
        return true;
    }
    if entry.flags != flags {
        return false;
    }
    if entry.has_glyphs && entry.atlas_resets != scene.atlas_resets {
        return false;
    }
    if let Some(want_hash) = entry.image_hash {
        let inner = &scene.instances[l.begin as usize + 1..l.end as usize];
        if inner_image_hash(scene, inner, stamps) != Some(want_hash) {
            return false;
        }
    }
    let rx = begin.rect[2] / entry.width as f32;
    let ry = begin.rect[3] / entry.height as f32;
    (SCALE_RATIO_MIN..=SCALE_RATIO_MAX).contains(&rx)
        && (SCALE_RATIO_MIN..=SCALE_RATIO_MAX).contains(&ry)
}

fn inner_image_hash(scene: &Scene<'_>, inner: &[Instance], stamps: &mut ImageStamps) -> Option<u64> {
    let mut found = false;
    let mut h = 0x9e37_79b9_7f4a_7c15u64;
    for inst in inner {
        if inst.kind() == Some(Kind::Image) {
            found = true;
            h = stamps.hash_image_with_sampling(scene, inst, h);
        }
    }
    found.then_some(h)
}

/// Converts a premultiplied BGRA8 pixel to premultiplied RGBA `f32` scaled by `k`.
#[inline]
pub(super) fn bgra_to_rgba(p: [u8; 4], k: f32) -> [f32; 4] {
    [p[2] as f32 * k, p[1] as f32 * k, p[0] as f32 * k, p[3] as f32 * k]
}

/// Samples `entry` bilinearly at `(local_x, local_y)` (clamped to `[0, size - 1]`), matching
/// `shader.wgsl`'s `KIND_LAYER` branch. Returns `None` when all four contributing texels are zero,
/// otherwise `(bgra_255, all_opaque)`.
#[inline]
pub(super) fn sample_bilinear(
    row0: &[u8],
    row1: &[u8],
    local_x: f32,
    fy: f32,
    max_x: i32,
) -> Option<([f32; 4], bool)> {
    let clamped = local_x.clamp(-1.0, max_x as f32);
    let bx = clamped.floor();
    let fx = (local_x - bx).clamp(0.0, 1.0);
    let bx = bx as i32;
    let i0 = bx.clamp(0, max_x) as usize * 4;
    let i1 = (bx + 1).clamp(0, max_x) as usize * 4;
    let p00 = [row0[i0], row0[i0 + 1], row0[i0 + 2], row0[i0 + 3]];
    let p10 = [row0[i1], row0[i1 + 1], row0[i1 + 2], row0[i1 + 3]];
    let p01 = [row1[i0], row1[i0 + 1], row1[i0 + 2], row1[i0 + 3]];
    let p11 = [row1[i1], row1[i1 + 1], row1[i1 + 2], row1[i1 + 3]];
    let any = u32::from_ne_bytes(p00)
        | u32::from_ne_bytes(p10)
        | u32::from_ne_bytes(p01)
        | u32::from_ne_bytes(p11);
    if any == 0 {
        return None;
    }
    let wx0 = 1.0 - fx;
    let wy0 = 1.0 - fy;
    let (w00, w10, w01, w11) = (wx0 * wy0, fx * wy0, wx0 * fy, fx * fy);
    let b = p00[0] as f32 * w00 + p10[0] as f32 * w10 + p01[0] as f32 * w01 + p11[0] as f32 * w11;
    let g = p00[1] as f32 * w00 + p10[1] as f32 * w10 + p01[1] as f32 * w01 + p11[1] as f32 * w11;
    let r = p00[2] as f32 * w00 + p10[2] as f32 * w10 + p01[2] as f32 * w01 + p11[2] as f32 * w11;
    let a = p00[3] as f32 * w00 + p10[3] as f32 * w10 + p01[3] as f32 * w01 + p11[3] as f32 * w11;
    let all_opaque = (p00[3] & p10[3] & p01[3] & p11[3]) == 255;
    Some(([b, g, r, a], all_opaque))
}

/// Writes or blends a bilinear sample (`bgra` in `0.0..=255.0`) straight into an 8-bit `Bgra8`
/// window pixel at full opacity and full clip coverage.
#[inline]
pub(super) fn put_bilinear_opaque_or_over(dst: &mut [u8], bgra: [f32; 4], all_opaque: bool) {
    if all_opaque {
        dst[..4].copy_from_slice(&[q(bgra[0]), q(bgra[1]), q(bgra[2]), 255]);
    } else {
        blend::over_bgra8_px(dst, [q(bgra[0]), q(bgra[1]), q(bgra[2]), q(bgra[3])]);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CacheEntry, CacheFlags, CacheKey, CacheRef, HashMap, LayerCache,
        RETAINED_TRIM_GRACE_FRAMES,
    };
    use crate::Scene;
    use crate::bin::{Layer, Show};
    use crate::image_stamps::ImageStamps;
    use crate::raster::Spawn;
    use rune_core::BlendMode;
    use rune_image::pixels::ImageAtlas;
    use rune_paint::{Instance, KIND_RECT, LayerSpec, NO_CLIP};
    use rune_text::Atlas;

    fn test_entry(key: CacheKey, generation: u64, last_used: u64) -> CacheEntry {
        CacheEntry {
            key,
            generation,
            width: 4,
            height: 4,
            px: vec![255; 64],
            opaque: true,
            has_glyphs: false,
            atlas_resets: 0,
            image_hash: None,
            flags: CacheFlags {
                srgb_blend: true,
                smoothing: None,
                fade_stops: [0, 0],
                dither: false,
                spatial_hash: 0,
            },
            last_used,
        }
    }

    fn push(cache: &mut LayerCache, key: CacheKey, last_used: u64) -> CacheRef {
        cache.next_gen = cache.next_gen.wrapping_add(1);
        let slot = u32::try_from(cache.entries.len()).expect("test slot fits in u32");
        cache.push_entry(test_entry(key, cache.next_gen, last_used), slot)
    }

    fn cached_layer(begin: u32, key: CacheKey, size: i32) -> Layer {
        let rect = [0, 0, size, size];
        Layer {
            begin,
            end: begin + 2,
            show: Show::Render,
            bounds: rect,
            vis: rect,
            edges: rect,
            additive: false,
            blend_mode: BlendMode::Normal,
            hole: [0.0; 4],
            turn: None,
            cache: Some(key),
            cache_ref: None,
            cpu_effect: false, dither: Default::default(),
        }
    }

    fn layer_with_ref(r: CacheRef) -> Layer {
        Layer { cache_ref: Some(r), ..cached_layer(0, r.key, 4) }
    }

    fn push_cached_scope(out: &mut Vec<Instance>, size: f32) {
        let rect = [0.0, 0.0, size, size];
        let mut begin = Instance::begin_layer(rect, NO_CLIP, LayerSpec::default());
        begin.params[3] = 1.0;
        out.push(begin);
        out.push(Instance {
            rect,
            radii: [0.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        });
        out.push(Instance::end_layer());
    }

    fn assert_index_synced(cache: &LayerCache) {
        assert_eq!(cache.by_key.len(), cache.entries.len());
        for (idx, entry) in cache.entries.iter().enumerate() {
            assert_eq!(cache.by_key.get(&entry.key), Some(&(idx as u32)));
        }
    }

    #[test]
    fn default_has_zero_capacity_and_empty_shrink_releases_index() {
        let mut cache = LayerCache::default();
        assert_eq!(cache.entries.capacity(), 0);
        assert_eq!(cache.by_key.capacity(), 0);

        let mut resident = HashMap::default();
        let r0 = push(&mut cache, (1, 10), 1);
        let r1 = push(&mut cache, (2, 20), 1);
        cache.sync_resident(&mut resident);
        assert!(cache.by_key.capacity() > 0);
        assert!(cache.contains(r0) && cache.contains(r1));

        cache.frame_stamp = 1 + RETAINED_TRIM_GRACE_FRAMES;
        cache.trim_unused(&mut resident);
        assert!(cache.entries.is_empty());
        assert!(cache.by_key.is_empty());
        assert_eq!(cache.entries.capacity(), 0);
        assert_eq!(cache.by_key.capacity(), 0);
        assert!(resident.is_empty());

        let _r2 = push(&mut cache, (3, 30), 2);
        cache.frame_stamp = 2;
        assert!(cache.give_back(true, &mut resident));
        assert!(cache.by_key.is_empty());
        assert_eq!(cache.entries.capacity(), 0);
        assert_eq!(cache.by_key.capacity(), 0);
        assert_eq!(cache.bytes, 0);

        let _r3 = push(&mut cache, (4, 40), 2);
        cache.frame_stamp = 3;
        assert!(!cache.give_back(false, &mut resident));
        assert!(cache.by_key.is_empty());
        assert_eq!(cache.entries.capacity(), 0);
        assert_eq!(cache.by_key.capacity(), 0);
    }

    #[test]
    fn slot_lookup_tracks_swap_remove_touch_and_stale_generations() {
        let mut cache = LayerCache::default();
        let r0 = push(&mut cache, (10, 1), 1);
        let r1 = push(&mut cache, (20, 2), 1);
        let r2 = push(&mut cache, (30, 3), 1);
        assert_eq!((r0.slot, r1.slot, r2.slot), (0, 1, 2));
        assert_index_synced(&cache);

        // Removing slot 0 swaps `r2` into slot 0; `r2` still resolves via `by_key`.
        let evicted = cache.remove_at(0);
        assert_eq!(evicted.key, (10, 1));
        assert_index_synced(&cache);
        assert!(cache.get(r0).is_none());
        assert_eq!(cache.get(r2).map(|e| e.generation), Some(r2.generation));
        assert_eq!(cache.get(r1).map(|e| e.generation), Some(r1.generation));

        // Equality ignores the private `slot` hint when identity fields match.
        let moved_r2 = CacheRef::from_entry(&cache.entries[0], 0);
        assert_ne!(r2.slot, moved_r2.slot);
        assert_eq!(r2, moved_r2);

        // `touch_active` refreshes `r2` even with its pre-swap slot hint.
        cache.frame_stamp = 5;
        let layers = [layer_with_ref(r2)];
        cache.touch_active(&layers);
        assert_eq!(cache.get(r2).map(|e| e.last_used), Some(6));
        assert_eq!(cache.get(r1).map(|e| e.last_used), Some(1));

        // `give_back(false, ..)` drops untouched `r1` and keeps moved, touched `r2`.
        let mut resident = HashMap::default();
        cache.sync_resident(&mut resident);
        assert!(!cache.give_back(false, &mut resident));
        assert!(cache.contains(r2));
        assert!(!cache.contains(r1));
        assert_index_synced(&cache);

        // Re-inserting evicted key `(10, 1)` bumps generation; stale refs miss on both paths.
        let r0_new = push(&mut cache, (10, 1), 6);
        assert_ne!(r0, r0_new);
        assert_ne!(r0.slot, r0_new.slot);
        assert!(cache.get(r0).is_none());
        let r0_same_slot = CacheRef { slot: r0_new.slot, ..r0 };
        assert!(cache.get(r0_same_slot).is_none());
        assert_eq!(cache.get(r0_new).map(|e| e.generation), Some(r0_new.generation));
        assert_index_synced(&cache);
    }

    #[test]
    fn warm_duplicate_key_keeps_claimed_entry_and_falls_back_for_incompatible_sibling() {
        let key: CacheKey = (7, 99);
        let (atlas, images) = (Atlas::new(), ImageAtlas::default());
        let exec = Spawn(1);
        let mut cache = LayerCache::default();
        let mut stamps = ImageStamps::default();

        // Frame 1: warm `key` at 16x16.
        let mut frame1_instances = Vec::new();
        push_cached_scope(&mut frame1_instances, 16.0);
        let frame1 = Scene::new(&frame1_instances, &atlas, &images, (160, 160), [0.0; 4])
            .srgb_blend(true);
        let mut frame1_layers = [cached_layer(0, key, 16)];
        cache.plan_and_rasterize(&frame1, &mut frame1_layers, &mut stamps, &exec);
        let warm_ref = frame1_layers[0].cache_ref.expect("frame 1 caches 16x16 layer");
        assert!(cache.contains(warm_ref));

        // Frame 2: 16x16 claims `warm_ref` in Pass 1; 128x128 shares `key` (ratio 8.0 > 4.0) and
        // must keep the claimed entry intact, returning `None` for per-tile fallback.
        let mut frame2_instances = Vec::new();
        push_cached_scope(&mut frame2_instances, 16.0);
        push_cached_scope(&mut frame2_instances, 128.0);
        let frame2 = Scene::new(&frame2_instances, &atlas, &images, (160, 160), [0.0; 4])
            .srgb_blend(true);
        let mut frame2_layers = [cached_layer(0, key, 16), cached_layer(3, key, 128)];
        cache.plan_and_rasterize(&frame2, &mut frame2_layers, &mut stamps, &exec);

        let ref_a = frame2_layers[0].cache_ref.expect("first layer keeps cached entry");
        assert_eq!(ref_a, warm_ref);
        assert_eq!(frame2_layers[1].cache_ref, None);
        for l in &frame2_layers {
            if let Some(r) = l.cache_ref {
                assert!(cache.contains(r));
                assert_eq!(cache.get(r).map(|e| (e.width, e.height)), Some((16, 16)));
            }
        }
        assert_eq!(cache.entries.len(), 1);
        assert_index_synced(&cache);
    }
}
