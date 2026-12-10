//! CPU-side observation of [`ImagePage`](crate::pixels::ImagePage) content epochs and bounded
//! exact crop-digest caching for [`CpuPainter`](super::CpuPainter), [`damage`](super::damage),
//! and [`LayerCache`](super::cache::LayerCache).
//!
//! Decouples CPU damage tracking from GPU upload debt (`ImagePage::dirty`): CPU-only windows never
//! drain GPU uploads, so `ImagePage::dirty` stays pending for a later CPU→GPU handover while
//! `ImageStamps` observes `(page_id, content_gen)` monotonically and caches exact RGBA texel
//! digests per `(page_id, content_gen, width, data_len, crop)`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Image, Scene};
use crate::render::Instance;

/// Maximum cached exact crop digests retained by one [`CpuPainter`](super::CpuPainter).
pub(super) const MAX_CACHED_CROPS: usize = 512;
/// Drawn frames an untouched crop digest stays warm before periodic soft trim drops it, matching
/// `LayerCache::trim_unused`.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
const CROP_TRIM_GRACE_FRAMES: u64 = 4;

/// Distinct hash tags for missing image pages and empty/degenerate texel crops so a page
/// disappearing or emptying always changes downstream tile and layer-cache digests.
const MISSING_PAGE_TAG: u64 = 0x243f_6a88_85a3_08d3;
const EMPTY_CROP_TAG: u64 = 0x1319_8a2e_0370_7344;

/// FxHash step, matching `damage::mix`.
#[inline]
fn mix(h: u64, w: u64) -> u64 {
    (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95)
}

/// Snapshot of one `Scene::images` page slot observed on the last painted CPU frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObservedPage {
    page_id: u64,
    content_gen: u64,
    width: u32,
    data_len: usize,
}

impl ObservedPage {
    #[inline]
    fn of(page: &Image<'_>) -> Self {
        Self {
            page_id: page.page_id,
            content_gen: page.content_gen,
            width: page.width,
            data_len: page.data.len(),
        }
    }
}

/// Clamped half-open atlas texel rectangle `[x0..x1, y0..y1)` covering every texel
/// [`shade::image`](super::shade::image) can read for a `Kind::Image` instance (including
/// sub-texel crops where `0 < uv.w < 1` or `0 < uv.h < 1`, which sample texel `lo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct TexelCrop {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Exact key for one cached texel digest on one immutable page epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct CropKey {
    page_id: u64,
    content_gen: u64,
    width: u32,
    data_len: usize,
    crop: TexelCrop,
}

#[derive(Debug)]
struct CachedDigest {
    digest: u64,
    last_used: AtomicU64,
}

/// Snapshot of image-stamp hashing activity for deterministic tests.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ImageStampStats {
    pub bytes_hashed: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cached_entries: usize,
}

/// Per-painter observation of image atlas page epochs and bounded crop-digest cache.
#[derive(Default)]
pub(super) struct ImageStamps {
    observed: Vec<ObservedPage>,
    entries: HashMap<CropKey, CachedDigest>,
    stamp: u64,
    #[cfg(test)]
    bytes_hashed: AtomicU64,
    #[cfg(test)]
    cache_hits: AtomicU64,
    #[cfg(test)]
    cache_misses: AtomicU64,
}

impl ImageStamps {
    /// Clears last-frame page observations (called on `CpuPainter::forget` when destination pixels
    /// are discarded while valid `(page_id, content_gen)` crop digests remain reusable).
    pub(super) fn clear_observed(&mut self) {
        self.observed.clear();
    }

    /// Releases all retained observations and cached crop digests (called on full `give_back`).
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", test)),
        allow(dead_code)
    )]
    pub(super) fn clear(&mut self) {
        self.observed.clear();
        self.observed.shrink_to_fit();
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    /// Periodic soft trim during sustained activity: drops cached crop digests untouched for more
    /// than [`CROP_TRIM_GRACE_FRAMES`] frames and shrinks backing storage when emptied or sparse.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", test)),
        allow(dead_code)
    )]
    pub(super) fn trim_unused(&mut self) {
        let stamp = self.stamp;
        let before = self.entries.len();
        self.entries
            .retain(|_, v| stamp.wrapping_sub(*v.last_used.get_mut()) <= CROP_TRIM_GRACE_FRAMES);
        if self.entries.is_empty() && self.entries.capacity() > 0 {
            self.entries.shrink_to_fit();
        } else if self.entries.len() < before
            && self.entries.capacity() > self.entries.len().saturating_mul(4).max(16)
        {
            self.entries.shrink_to_fit();
        }
    }

    /// Releases cached crop digests on window rest: with `all = true` (hidden/minimized rest),
    /// frees all observations and crop digests to zero capacity; with `all = false` (visible
    /// rest), keeps `observed` so wake-up frames stay zero-rehash while dropping crop digests not
    /// used by the last frame and shrinking excess table capacity.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", test)),
        allow(dead_code)
    )]
    pub(super) fn give_back(&mut self, all: bool) {
        if all {
            self.clear();
            return;
        }
        let stamp = self.stamp;
        self.entries.retain(|_, v| stamp.wrapping_sub(*v.last_used.get_mut()) <= 1);
        self.entries.shrink_to_fit();
    }

    /// Whether every image page in `scene` is tracked (`page_id != 0 && content_gen != 0`) and
    /// matches the exact `(page_id, content_gen, width, data_len)` observed on the previous frame.
    pub(super) fn pages_unchanged(&self, scene: &Scene<'_>) -> bool {
        if self.observed.len() != scene.images.len() {
            return false;
        }
        self.observed
            .iter()
            .zip(scene.images.iter())
            .all(|(prev, cur)| cur.is_tracked() && *prev == ObservedPage::of(cur))
    }

    /// Whether the image page referenced by `i` changed (or is untracked/wrapped/added/removed)
    /// relative to the previous painted CPU frame.
    pub(super) fn page_changed(&self, scene: &Scene<'_>, i: &Instance) -> bool {
        let idx = i.params[0] as usize;
        match (self.observed.get(idx), scene.images.get(idx)) {
            (Some(prev), Some(cur)) => !(cur.is_tracked() && *prev == ObservedPage::of(cur)),
            (None, None) => false,
            _ => true,
        }
    }

    /// Records `scene.images` as the new observed baseline and prunes cached crop digests for
    /// superseded epochs, evicted/recreated pages, or wrapped (`0`) generations.
    pub(super) fn observe_scene(&mut self, scene: &Scene<'_>) {
        let unchanged = self.pages_unchanged(scene);
        self.stamp = self.stamp.wrapping_add(1);
        if unchanged {
            return;
        }
        self.observed.clear();
        self.observed.extend(scene.images.iter().map(ObservedPage::of));
        if !self.entries.is_empty() {
            self.entries.retain(|k, _| {
                self.observed.iter().any(|p| {
                    p.page_id != 0
                        && p.content_gen != 0
                        && p.page_id == k.page_id
                        && p.content_gen == k.content_gen
                        && p.width == k.width
                        && p.data_len == k.data_len
                })
            });
        }
    }

    /// Mixes the exact texel digest of `i`'s sampled crop into `h`, hitting the bounded
    /// `(page_id, content_gen, crop)` cache in O(1) whenever the page epoch has not advanced.
    pub(super) fn hash_image(&mut self, scene: &Scene<'_>, i: &Instance, h: u64) -> u64 {
        let Some(page) = scene.images.get(i.params[0] as usize) else {
            return mix(h, MISSING_PAGE_TAG);
        };
        let Some(crop) = texel_crop(page, i) else {
            return mix(h, EMPTY_CROP_TAG);
        };
        if page.is_tracked() {
            let key = CropKey {
                page_id: page.page_id,
                content_gen: page.content_gen,
                width: page.width,
                data_len: page.data.len(),
                crop,
            };
            if let Some(entry) = self.entries.get_mut(&key) {
                *entry.last_used.get_mut() = self.stamp;
                let digest = entry.digest;
                self.record_hit();
                return mix(h, digest);
            }
            let (digest, bytes) = hash_crop_bytes(page, crop);
            self.record_miss(bytes);
            self.insert(key, digest);
            return mix(h, digest);
        }
        let (digest, bytes) = hash_crop_bytes(page, crop);
        self.record_miss(bytes);
        mix(h, digest)
    }

    /// Lock-free read path for parallel instance damage hashing (`damage::hashes`): cache hits
    /// touch `&self.entries` with zero synchronization, while misses hash in parallel and record
    /// into `misses` to be merged via [`Self::absorb_misses`].
    pub(super) fn hash_image_shared(
        &self,
        scene: &Scene<'_>,
        i: &Instance,
        h: u64,
        misses: &Mutex<HashMap<CropKey, u64>>,
    ) -> u64 {
        let Some(page) = scene.images.get(i.params[0] as usize) else {
            return mix(h, MISSING_PAGE_TAG);
        };
        let Some(crop) = texel_crop(page, i) else {
            return mix(h, EMPTY_CROP_TAG);
        };
        if page.is_tracked() {
            let key = CropKey {
                page_id: page.page_id,
                content_gen: page.content_gen,
                width: page.width,
                data_len: page.data.len(),
                crop,
            };
            if let Some(entry) = self.entries.get(&key) {
                entry.last_used.store(self.stamp, Ordering::Relaxed);
                self.record_hit();
                return mix(h, entry.digest);
            }
            {
                let guard = misses.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(&digest) = guard.get(&key) {
                    self.record_hit();
                    return mix(h, digest);
                }
            }
            let (digest, bytes) = hash_crop_bytes(page, crop);
            self.record_miss(bytes);
            let mut guard = misses.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < MAX_CACHED_CROPS {
                guard.entry(key).or_insert(digest);
            }
            return mix(h, digest);
        }
        let (digest, bytes) = hash_crop_bytes(page, crop);
        self.record_miss(bytes);
        mix(h, digest)
    }

    /// Exact texel digest for `Kind::Image` instance `i`, reusing any cached `(page_id,
    /// content_gen, crop)` digest in `self` without mutating cache entries or stats, or hashing
    /// the clamped crop directly when uncached or untracked. Returns `None` when the atlas page is
    /// absent or the sampled UV crop is empty.
    pub(super) fn crop_digest(&self, scene: &Scene<'_>, i: &Instance) -> Option<u64> {
        let page = scene.images.get(i.params[0] as usize)?;
        let crop = texel_crop(page, i)?;
        if page.is_tracked() {
            let key = CropKey {
                page_id: page.page_id,
                content_gen: page.content_gen,
                width: page.width,
                data_len: page.data.len(),
                crop,
            };
            if let Some(entry) = self.entries.get(&key) {
                return Some(entry.digest);
            }
        }
        Some(hash_crop_bytes(page, crop).0)
    }

    /// Absorbs misses collected during parallel [`Self::hash_image_shared`] hashing.
    pub(super) fn absorb_misses(&mut self, misses: HashMap<CropKey, u64>) {
        for (key, digest) in misses {
            self.insert(key, digest);
        }
    }

    /// Hashes an image instance's sampling dependencies (`params[0,2,3]`, `uv`, `fill`, `border`)
    /// together with its cached texel crop digest for `LayerCache` validation.
    pub(super) fn hash_image_with_sampling(
        &mut self,
        scene: &Scene<'_>,
        i: &Instance,
        mut h: u64,
    ) -> u64 {
        h = mix(h, u64::from(i.params[0].to_bits()) | (u64::from(i.params[2].to_bits()) << 32));
        h = mix(h, u64::from(i.params[3].to_bits()) | (u64::from(i.uv[0].to_bits()) << 32));
        h = mix(h, u64::from(i.uv[1].to_bits()) | (u64::from(i.uv[2].to_bits()) << 32));
        h = mix(h, u64::from(i.uv[3].to_bits()) | (u64::from(i.fill[0].to_bits()) << 32));
        h = mix(h, u64::from(i.fill[1].to_bits()) | (u64::from(i.fill[2].to_bits()) << 32));
        h = mix(h, u64::from(i.fill[3].to_bits()) | (u64::from(i.border[0].to_bits()) << 32));
        h = mix(h, u64::from(i.border[1].to_bits()) | (u64::from(i.border[2].to_bits()) << 32));
        h = mix(h, u64::from(i.border[3].to_bits()));
        self.hash_image(scene, i, h)
    }

    fn insert(&mut self, key: CropKey, digest: u64) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.digest = digest;
            *entry.last_used.get_mut() = self.stamp;
            return;
        }
        if self.entries.len() >= MAX_CACHED_CROPS
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used.load(Ordering::Relaxed))
                .map(|(&k, _)| k)
        {
            self.entries.remove(&oldest_key);
        }
        self.entries.insert(key, CachedDigest { digest, last_used: AtomicU64::new(self.stamp) });
    }

    #[inline]
    fn record_hit(&self) {
        #[cfg(test)]
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    fn record_miss(&self, #[cfg_attr(not(test), allow(unused_variables))] bytes: u64) {
        #[cfg(test)]
        {
            self.cache_misses.fetch_add(1, Ordering::Relaxed);
            self.bytes_hashed.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> ImageStampStats {
        ImageStampStats {
            bytes_hashed: self.bytes_hashed.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            cache_misses: self.cache_misses.load(Ordering::Relaxed),
            cached_entries: self.entries.len(),
        }
    }

    #[cfg(test)]
    pub(super) fn reset_stats(&mut self) {
        self.bytes_hashed.store(0, Ordering::Relaxed);
        self.cache_hits.store(0, Ordering::Relaxed);
        self.cache_misses.store(0, Ordering::Relaxed);
    }
}

/// Complete clamped texel footprint read by `shade::image` for `i` on `page`.
///
/// Mirrors `shade/image.rs`: both clamped and wrapped (nearest and bilinear) sampling paths read
/// exclusively within `[lo[0]..=hi[0]] × [lo[1]..=hi[1]]`, including sub-texel crops (`0 < uv < 1`)
/// which sample texel `lo`.
pub(super) fn texel_crop(page: &Image<'_>, i: &Instance) -> Option<TexelCrop> {
    if !(i.rect[2] > 0.0 && i.rect[3] > 0.0 && i.uv[2] > 0.0 && i.uv[3] > 0.0)
        || !i.rect[2].is_finite()
        || !i.rect[3].is_finite()
        || !i.uv[0].is_finite()
        || !i.uv[1].is_finite()
        || !i.uv[2].is_finite()
        || !i.uv[3].is_finite()
    {
        return None;
    }
    if page.width == 0 || page.data.len() < 4 {
        return None;
    }
    let row_bytes = (page.width as usize).checked_mul(4)?;
    if row_bytes == 0 {
        return None;
    }
    let lo_x = i.uv[0] as i32;
    let lo_y = i.uv[1] as i32;
    let hi_x = lo_x.saturating_add((i.uv[2] as i32).saturating_sub(1).max(0));
    let hi_y = lo_y.saturating_add((i.uv[3] as i32).saturating_sub(1).max(0));
    if hi_x < 0 || hi_y < 0 {
        return None;
    }
    let x0 = lo_x.max(0) as u32;
    let y0 = lo_y.max(0) as u32;
    let x1 = (hi_x as u32).saturating_add(1).min(page.width);
    let page_rows = u32::try_from(page.data.len().div_ceil(row_bytes)).unwrap_or(u32::MAX);
    let y1 = (hi_y as u32).saturating_add(1).min(page_rows);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some(TexelCrop { x0, y0, x1, y1 })
}

/// Computes the exact FxHash digest of the RGBA8 texels in `crop` on `page` and returns
/// `(digest, bytes_hashed)`. The digest depends only on the crop coordinates, `page.width`, and
/// actual texel bytes (never on `page_id` or `content_gen`), so an unchanged slot sharing a page
/// with another mutated slot retains an identical digest after conservative rehashing.
fn hash_crop_bytes(page: &Image<'_>, crop: TexelCrop) -> (u64, u64) {
    let w = page.width as usize;
    let x0 = crop.x0 as usize;
    let x1 = crop.x1 as usize;
    let mut h = mix(
        mix(
            0x9e37_79b9_7f4a_7c15u64,
            u64::from(crop.x0) | (u64::from(crop.y0) << 32),
        ),
        u64::from(crop.x1) | (u64::from(crop.y1) << 32),
    );
    h = mix(h, u64::from(page.width));
    let mut bytes = 0u64;
    for y in crop.y0 as usize..crop.y1 as usize {
        let Some(start) = y
            .checked_mul(w)
            .and_then(|r| r.checked_add(x0))
            .and_then(|px| px.checked_mul(4))
        else {
            break;
        };
        let Some(end) = y
            .checked_mul(w)
            .and_then(|r| r.checked_add(x1))
            .and_then(|px| px.checked_mul(4))
        else {
            break;
        };
        if start >= page.data.len() {
            break;
        }
        let clamped_end = end.min(page.data.len());
        let usable_end = start + ((clamped_end - start) & !3);
        let row = &page.data[start..usable_end];
        if row.is_empty() {
            break;
        }
        bytes += row.len() as u64;
        let (chunks, rem) = row.as_chunks::<8>();
        for c in chunks {
            h = mix(h, u64::from_le_bytes(*c));
        }
        if !rem.is_empty() {
            let mut b = [0u8; 8];
            b[..rem.len()].copy_from_slice(rem);
            h = mix(h, u64::from_le_bytes(b));
        }
        h = mix(h, row.len() as u64);
    }
    (h, bytes)
}
