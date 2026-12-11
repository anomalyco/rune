//! Conservative, bounded-`O(N)` front-to-back opaque-occluder culling for the GPU pass.
//!
//! Preserves the 1:1 index mapping between `Runtime::instances` and the GPU vertex buffer so
//! incremental block uploads, `write_patched`, `EffectSite::index`, native-surface
//! `before_instance` hooks, layer `begin..end` scopes, `draw_range`, and retained damage prefix
//! verification (`RetainedHazards`) stay untouched.

use crate::{Blend, Instance, Kind, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM};

mod geometry;

#[cfg(any(test, feature = "test-hooks"))]
pub use geometry::occluder_opaque_box;
pub use geometry::{candidate_bounds, occluder_opaque_box_max_area};
use geometry::{blur_source_reach, find_occluder, insert_occluder, rects_overlap};

/// Sentinel stored in `Occlusion::occluded_by` when an instance is visible (not occluded).
pub const VISIBLE: u32 = u32::MAX;

/// Maximum active opaque occluders kept during the reverse scan.
pub const MAX_OCCLUDERS: usize = 16;

/// Maximum active `Kind::BackdropBlur` source-reach guards kept during the reverse scan.
/// Exceeding this cap clears both active occluders and guards so culling remains strictly `O(N)`
/// with zero heap allocation.
pub const MAX_BLUR_GUARDS: usize = 16;

/// Minimum inscribed opaque area (`px²`, equivalent to `64 × 64 px`) required for an opaque
/// `Kind::Rect` to enter the active occluder list.
pub const MIN_OCCLUDER_AREA: f32 = 4096.0;

/// Conservative anti-aliasing margin (`px`) subtracted from every occluder edge, corner reach,
/// and rectangular clip edge (strictly wider than the shader's `0.5 px` hard-edge AA ramp).
pub const AA_MARGIN: f32 = 1.0;

/// Maximum finite occluder edge coordinate magnitude (`px`). At `1e6`, `f32` ULP is `<= 0.0625 px`,
/// so `AA_MARGIN = 1.0` always shifts edges inward by at least 16 ULPs.
const MAX_OCCLUDER_COORD: f32 = 1e6;

#[derive(Clone, Copy)]
pub struct Occluder {
    pub index: u32,
    pub opaque: [f32; 4],
    pub area: f32,
}

impl Occluder {
    const EMPTY: Self = Self { index: VISIBLE, opaque: [0.0; 4], area: 0.0 };
}

#[derive(Clone, Copy)]
pub struct BlurGuard {
    pub index: u32,
    pub reach: [f32; 4],
}

impl BlurGuard {
    const EMPTY: Self = Self { index: VISIBLE, reach: [0.0; 4] };
}

/// Reusable per-renderer occlusion state stored on [`super::Uploads`].
#[derive(Default)]
pub struct Occlusion {
    /// Parallel to the uploaded instance slice: `VISIBLE` when the instance must draw, or the
    /// index `k > i` of a later opaque `Kind::Rect` whose inscribed opaque box strictly contains
    /// instance `i` with no intervening layer, effect, native-surface, or overlapping backdrop-blur
    /// fence. Left empty when zero instances are occluded so unoccluded frames skip per-instance
    /// checks during draw encoding.
    pub occluded_by: Vec<u32>,
    pub culled_count: u32,
    /// Sorted, deduplicated `SurfaceRenderer::before_instance` positions matching the last build.
    pub surface_fences: Vec<u32>,
    /// Reusable scratch buffer for sorting native-surface fences without per-frame allocation.
    pub scratch_fences: Vec<u32>,
    /// Reusable stack of open `Kind::LayerEnd` indices seen during the reverse scan.
    pub layer_ends: Vec<u32>,
    /// Instance count this occlusion map was built or validated for.
    pub built_len: usize,
    pub valid: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub rebuilds: u64,
}

impl Occlusion {
    /// Returns `true` when zero instances are currently marked occluded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.occluded_by.is_empty()
    }

    /// Returns `true` when the cached occlusion map matches the current uploaded instances.
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.valid
    }

    /// Returns `true` when the cached occlusion map is valid for `prev_len` and has zero culled
    /// instances (`occluded_by` empty).
    #[inline]
    pub fn is_valid_empty_for(&self, prev_len: usize) -> bool {
        self.valid
            && self.culled_count == 0
            && self.occluded_by.is_empty()
            && self.built_len == prev_len
            && prev_len < VISIBLE as usize
    }

    /// Updates `built_len` after the caller proved that `[0..first_changed)` is unchanged and
    /// neither `prev[first_changed..]` nor `instances[first_changed..]` breaks empty occlusion.
    #[inline]
    pub fn keep_empty_for(&mut self, new_len: usize) {
        debug_assert!(self.valid && self.culled_count == 0 && self.occluded_by.is_empty());
        self.built_len = new_len;
    }

    /// Fast-path for streaming tail changes when `self` is a valid empty occlusion map for
    /// `prev.len()`: keeps `occluded_by` empty in `O(|tail|)` if no removed, modified, or
    /// appended instance in `prev[first_changed..]` or `new_instances[first_changed..]` can
    /// introduce an opaque occluder or alter layer-scope closing. Returns `true` when kept.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn try_keep_empty_tail(
        &mut self,
        prev: &[Instance],
        new_instances: &[Instance],
        first_changed: usize,
    ) -> bool {
        if !self.is_valid_empty_for(prev.len())
            || first_changed > prev.len()
            || first_changed > new_instances.len()
        {
            return false;
        }
        debug_assert!(super::same(&prev[..first_changed], &new_instances[..first_changed]));
        if prev[first_changed..].iter().any(tail_breaks_empty_occlusion)
            || new_instances[first_changed..]
                .iter()
                .any(tail_breaks_empty_occlusion)
        {
            return false;
        }
        self.built_len = new_instances.len();
        true
    }

    /// Drops the current occlusion map while retaining allocated capacities for reuse.
    #[inline]
    pub fn invalidate(&mut self) {
        self.valid = false;
        self.occluded_by.clear();
        self.culled_count = 0;
        self.built_len = 0;
    }

    /// Retained CPU heap bytes across `occluded_by`, `layer_ends`, `surface_fences`, and
    /// `scratch_fences`.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        (self.occluded_by.capacity()
            + self.layer_ends.capacity()
            + self.surface_fences.capacity()
            + self.scratch_fences.capacity())
            .saturating_mul(std::mem::size_of::<u32>())
    }

    /// Shrinks oversized occlusion vectors with 2× hysteresis during periodic soft trims
    /// (`Uploads::trim_unused_shadow` / `shrink_idle`) while preserving live entries.
    pub fn trim_unused(&mut self) {
        fn shrink_non_empty(v: &mut Vec<u32>, floor: usize) {
            let target = v.len().max(floor);
            if v.capacity() > target.saturating_mul(2) {
                v.shrink_to(target);
            }
        }
        if self.occluded_by.is_empty() {
            if self.occluded_by.capacity() > 0 {
                self.occluded_by = Vec::new();
            }
        } else {
            shrink_non_empty(&mut self.occluded_by, 1024);
        }
        shrink_non_empty(&mut self.layer_ends, 32);
        if self.surface_fences.is_empty() {
            if self.surface_fences.capacity() > 0 {
                self.surface_fences = Vec::new();
            }
        } else {
            shrink_non_empty(&mut self.surface_fences, 16);
        }
        if self.scratch_fences.is_empty() {
            if self.scratch_fences.capacity() > 0 {
                self.scratch_fences = Vec::new();
            }
        } else {
            shrink_non_empty(&mut self.scratch_fences, 16);
        }
    }

    /// Releases heap buffers when the renderer rests (`Renderer::give_back(true)`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn give_back(&mut self) {
        self.valid = false;
        self.culled_count = 0;
        self.built_len = 0;
        self.occluded_by = Vec::new();
        self.surface_fences = Vec::new();
        self.scratch_fences = Vec::new();
        self.layer_ends = Vec::new();
    }

    /// Updates cached native-surface fences and invalidates the map if any fence moved.
    #[cfg(feature = "media")]
    pub fn sync_surfaces(&mut self, surfaces: Option<&rune_media::native_surface::SurfaceRenderer>) {
        let Some(s) = surfaces else {
            if !self.surface_fences.is_empty() {
                self.surface_fences.clear();
                self.invalidate();
            }
            return;
        };
        let count = s.len();
        if count == 0 {
            if !self.surface_fences.is_empty() {
                self.surface_fences.clear();
                self.invalidate();
            }
            return;
        }
        if self.surface_fences.len() == count
            && (0..count).all(|idx| self.surface_fences[idx] == s.before_instance(idx))
        {
            return;
        }
        self.scratch_fences.clear();
        self.scratch_fences.reserve(count);
        for idx in 0..count {
            self.scratch_fences.push(s.before_instance(idx));
        }
        self.scratch_fences.sort_unstable();
        self.scratch_fences.dedup();
        if self.scratch_fences != self.surface_fences {
            std::mem::swap(&mut self.surface_fences, &mut self.scratch_fences);
            self.invalidate();
        }
    }

    /// Rebuilds the occlusion map if instances or native-surface fences changed since the last
    /// `prepare`. Steady unchanged frames return immediately.
    #[cfg(feature = "media")]
    pub fn ensure(
        &mut self,
        instances: &[Instance],
        surfaces: Option<&rune_media::native_surface::SurfaceRenderer>,
    ) {
        self.sync_surfaces(surfaces);
        if self.valid {
            return;
        }
        self.rebuild(instances);
        self.valid = true;
    }

    /// Rebuilds the occlusion map if instances changed since the last `prepare`.
    #[cfg(not(feature = "media"))]
    pub fn ensure(&mut self, instances: &[Instance]) {
        if self.valid {
            return;
        }
        self.rebuild(instances);
        self.valid = true;
    }

    /// Rebuilds occlusion against caller-supplied `fences` (for deterministic unit testing).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn rebuild_with_fences(&mut self, instances: &[Instance], fences: &[u32]) {
        self.surface_fences.clear();
        self.surface_fences.extend_from_slice(fences);
        self.surface_fences.sort_unstable();
        self.surface_fences.dedup();
        self.rebuild(instances);
        self.valid = true;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn culled_count(&self) -> u32 {
        self.culled_count
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn occluded_by(&self, index: usize) -> Option<u32> {
        let k = *self.occluded_by.get(index)?;
        (k != VISIBLE).then_some(k)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn capacity(&self) -> usize {
        self.occluded_by.capacity()
    }

    /// Visits maximal contiguous visible sub-ranges of `span` when drawing a pass that runs
    /// through `cull_end` (exclusive), preserving exact painter order. An instance occluded by
    /// `k >= cull_end` stays visible so partial `draw_range` / `prepare_lists` calls never drop
    /// content whose occluder lies outside the drawn range.
    #[inline]
    pub fn for_each_visible(
        &self,
        span: std::ops::Range<u32>,
        cull_end: u32,
        mut emit: impl FnMut(std::ops::Range<u32>),
    ) {
        if span.is_empty() {
            return;
        }
        if self.occluded_by.is_empty() {
            emit(span);
            return;
        }
        let end = span.end as usize;
        let slice = &self.occluded_by[..end.min(self.occluded_by.len())];
        let mut at = span.start as usize;
        while at < slice.len() {
            while at < slice.len() && slice[at] < cull_end {
                at += 1;
            }
            if at >= slice.len() {
                break;
            }
            let start = at;
            at += 1;
            while at < slice.len() && slice[at] >= cull_end {
                at += 1;
            }
            emit(start as u32..at as u32);
        }
        if slice.len() < end {
            let tail_start = (span.start as usize).max(slice.len());
            if tail_start < end {
                emit(tail_start as u32..end as u32);
            }
        }
    }

    pub fn rebuild(&mut self, instances: &[Instance]) {
        self.occluded_by.clear();
        self.culled_count = 0;
        self.layer_ends.clear();
        self.built_len = instances.len();
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.rebuilds += 1;
        }
        if instances.len() < 2 || instances.len() >= VISIBLE as usize {
            return;
        }

        let mut occluders = [Occluder::EMPTY; MAX_OCCLUDERS];
        let mut occ_len = 0usize;
        let mut blurs = [BlurGuard::EMPTY; MAX_BLUR_GUARDS];
        let mut blur_len = 0usize;
        let mut fence_idx = self.surface_fences.partition_point(|&b| (b as usize) < instances.len());

        for i in (0..instances.len()).rev() {
            // A native surface with `before_instance == b` draws before instance `b`, so stepping
            // to `i < b` crosses that fence and forbids culling across it.
            while fence_idx > 0 && self.surface_fences[fence_idx - 1] as usize > i {
                fence_idx -= 1;
                occ_len = 0;
                blur_len = 0;
            }

            let inst = &instances[i];
            match inst.kind() {
                Some(Kind::LayerEnd) => {
                    occ_len = 0;
                    blur_len = 0;
                    self.layer_ends.push(i as u32);
                    continue;
                }
                Some(Kind::Layer) => {
                    occ_len = 0;
                    blur_len = 0;
                    let end = self
                        .layer_ends
                        .pop()
                        .unwrap_or((instances.len() - 1) as u32) as usize;
                    let disable_inside = inst.layer_blend() == Blend::PlusLighter || !inst.layer_blend_mode().is_normal()
                        || inst.params[3] == LAYER_SHADER_PARAM
                        || inst.params[3] == LAYER_MASK_PARAM
                        || inst.params[3] == LAYER_MOTION_BLUR_PARAM
                        || inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM
                        || inst.params[3] == LAYER_DROP_SHADOW_PARAM;
                    if disable_inside && !self.occluded_by.is_empty() {
                        for slot in &mut self.occluded_by[i..=end] {
                            if *slot != VISIBLE {
                                *slot = VISIBLE;
                                self.culled_count -= 1;
                            }
                        }
                    }
                    continue;
                }
                Some(Kind::Effect) => {
                    occ_len = 0;
                    blur_len = 0;
                    continue;
                }
                Some(Kind::BackdropBlur) => {
                    if occ_len == 0 {
                        continue;
                    }
                    let Some(reach) = blur_source_reach(inst) else {
                        occ_len = 0;
                        blur_len = 0;
                        continue;
                    };
                    if !occluders[..occ_len].iter().any(|o| rects_overlap(o.opaque, reach)) {
                        continue;
                    }
                    if blur_len < MAX_BLUR_GUARDS {
                        blurs[blur_len] = BlurGuard { index: i as u32, reach };
                        blur_len += 1;
                    } else {
                        occ_len = 0;
                        blur_len = 0;
                    }
                    continue;
                }
                None => continue,
                Some(
                    Kind::Rect
                    | Kind::Shadow
                    | Kind::Glyph
                    | Kind::Inset
                    | Kind::Gradient
                    | Kind::Segment
                    | Kind::Triangle
                    | Kind::Image
                    | Kind::Dashed
                    | Kind::Radial,
                ) => {}
            }

            if occ_len > 0
                && let Some(bounds) = candidate_bounds(inst)
                && let Some(occ_index) = find_occluder(&occluders[..occ_len], &blurs[..blur_len], bounds)
            {
                if self.occluded_by.is_empty() {
                    self.occluded_by.resize(instances.len(), VISIBLE);
                }
                self.occluded_by[i] = occ_index;
                self.culled_count += 1;
            }

            if let Some(opaque) = occluder_opaque_box_max_area(inst) {
                let area = (opaque[2] - opaque[0]) * (opaque[3] - opaque[1]);
                insert_occluder(
                    &mut occluders,
                    &mut occ_len,
                    &blurs[..blur_len],
                    Occluder { index: i as u32, opaque, area },
                );
            }
        }

        if self.culled_count == 0 {
            self.occluded_by.clear();
        }
    }
}

/// Returns `true` when replacing `old` with `new` at the same index in a same-length instance
/// slice is guaranteed to leave [`Occlusion::rebuild`] with an identical `occluded_by` map,
/// allowing a valid occlusion map to be reused without rescanning all `N` instances.
#[inline]
pub fn preserves_occlusion(old: &Instance, new: &Instance) -> bool {
    let old_kind = old.kind();
    if old_kind != new.kind() {
        return false;
    }
    let Some(kind) = old_kind else {
        return true;
    };
    if matches!(kind, Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur) {
        return false;
    }
    if candidate_bounds(old) != candidate_bounds(new) {
        return false;
    }
    kind != Kind::Rect || occluder_opaque_box_max_area(old) == occluder_opaque_box_max_area(new)
}

/// Returns `true` when `inst` in a changed/appended/removed tail can break an otherwise empty
/// occlusion map (either an opaque occluder passing `occluder_opaque_box_max_area` or a
/// `Kind::Layer` / `Kind::LayerEnd` marker that can shift layer-scope pairing during reverse scan).
#[inline]
pub fn tail_breaks_empty_occlusion(inst: &Instance) -> bool {
    match inst.kind() {
        Some(Kind::Layer | Kind::LayerEnd) => true,
        Some(Kind::Rect) => {
            inst.fill[3] == 1.0
                && inst.rect[2] > 0.0
                && inst.rect[3] > 0.0
                && inst.rect[2] * inst.rect[3] >= MIN_OCCLUDER_AREA
                && occluder_opaque_box_max_area(inst).is_some()
        }
        _ => false,
    }
}
