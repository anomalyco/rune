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
pub(crate) use geometry::all_instance_floats_finite;
pub(super) use geometry::patched_slot_preserves_unoccluded_empty;
use geometry::{collect_slot0_occluders, find_occluder, insert_occluder, record_backdrop_blur};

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
    /// Occluder covering this blur (`VISIBLE` if unoccluded); blocks occluders `< covered_by`.
    pub covered_by: u32,
    pub reach: [f32; 4],
}

impl BlurGuard {
    const EMPTY: Self = Self { index: VISIBLE, covered_by: VISIBLE, reach: [0.0; 4] };
}

/// Explicit validity and incremental-rebuild state of [`Occlusion`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum OcclusionState {
    /// Cached map is invalid and requires a full reverse scan.
    #[default]
    Invalid,
    /// Cached map was valid for `prev_len` and `[0..first_changed)` is proven unchanged, so
    /// `ensure` may bound its reverse scan to `[first_changed..)` (or the first fence below it)
    /// when cleanly separable.
    DirtyFrom { first_changed: usize, prev_len: usize, slot0_dirty: bool },
    /// Cached map matches the current uploaded instance slice.
    Valid,
}

struct ReverseScan {
    occluders: [Occluder; MAX_OCCLUDERS],
    occ_len: usize,
    blurs: [BlurGuard; MAX_BLUR_GUARDS],
    blur_len: usize,
    fence_idx: usize,
    any_disable: bool,
    any_occ: bool,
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
    state: OcclusionState,
    /// Conservative flag: `false` proves zero `Kind::Layer` records in the last valid build had
    /// occlusion-disabling flags (`PlusLighter`, non-normal blend mode, shader/mask/blur/shadow).
    any_disable_layer: bool,
    /// `false` proves zero qualifying opaque occluders (`i > 0`) existed in the last valid build.
    any_occluder: bool,
    /// When `true` (discrete GPUs), `ensure` and `sync_surfaces` return immediately with an empty
    /// `occluded_by` map so draw callers skip CPU occlusion culling and draw all instances.
    disabled: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub rebuilds: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub bounded_rebuilds: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub last_scanned: usize,
}

impl Occlusion {
    /// Returns `true` when CPU occlusion culling is disabled for the attached adapter.
    #[inline]
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Enables or disables CPU occlusion culling, dropping any cached `occluded_by` entries and
    /// scratch buffers when disabled so adapter switches never expose stale culling state.
    #[inline]
    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
        if disabled {
            self.give_back();
        }
    }

    /// Returns `true` when zero instances are currently marked occluded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.occluded_by.is_empty()
    }

    /// Returns `true` when the cached occlusion map matches the current uploaded instances.
    #[inline]
    pub fn is_valid(&self) -> bool {
        matches!(self.state, OcclusionState::Valid)
    }

    /// Returns `true` when the cached map is valid for `prev_len` with zero culled instances.
    #[inline]
    pub fn is_valid_empty_for(&self, prev_len: usize) -> bool {
        matches!(self.state, OcclusionState::Valid)
            && self.culled_count == 0
            && self.occluded_by.is_empty()
            && self.built_len == prev_len
            && prev_len < VISIBLE as usize
    }

    /// Returns `true` when valid, empty for `len`, and free of occluders or disabling layers.
    #[inline]
    pub(super) fn can_keep_unoccluded_empty(&self, len: usize) -> bool {
        self.is_valid_empty_for(len) && !self.any_occluder && !self.any_disable_layer
    }

    /// Updates `built_len` after proving `[0..first_changed)` unchanged and the tail stays empty.
    #[inline]
    pub fn keep_empty_for(&mut self, new_len: usize) {
        debug_assert!(self.is_valid() && self.culled_count == 0 && self.occluded_by.is_empty());
        self.built_len = new_len;
    }

    /// Keeps a valid empty map in `O(|tail|)` when `[0..first_changed)` is unchanged and neither
    /// `prev[first_changed..]` nor `new_instances[first_changed..]` can break empty occlusion.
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
            || new_instances[first_changed..].iter().any(tail_breaks_empty_occlusion)
        {
            return false;
        }
        self.built_len = new_instances.len();
        true
    }

    /// Drops the current occlusion map while retaining allocated capacities for reuse.
    #[inline]
    pub fn invalidate(&mut self) {
        self.state = OcclusionState::Invalid;
        self.occluded_by.clear();
        self.culled_count = 0;
        self.built_len = 0;
        self.any_disable_layer = false;
        self.any_occluder = false;
    }

    /// Marks `[first_changed..)` dirty while preserving the cached `[0..first_changed)` prefix
    /// snapshot so `ensure` can stop its reverse scan at `first_changed` (or the first fence
    /// below it) when cleanly separable.
    #[inline]
    pub fn invalidate_from(&mut self, first_changed: usize) {
        self.invalidate_from_inner(first_changed, false);
    }

    #[inline]
    pub(super) fn invalidate_slot0_and_from(&mut self, first_after_zero: usize) {
        self.invalidate_from_inner(first_after_zero, true);
    }

    #[inline]
    fn invalidate_from_inner(&mut self, first_changed: usize, slot0_dirty: bool) {
        if first_changed == 0 {
            self.invalidate();
            return;
        }
        match self.state {
            OcclusionState::Valid if first_changed <= self.built_len => {
                self.state = OcclusionState::DirtyFrom { first_changed, prev_len: self.built_len, slot0_dirty };
            }
            OcclusionState::DirtyFrom { first_changed: prev_fc, prev_len, slot0_dirty: prev_s0 } => {
                self.state = OcclusionState::DirtyFrom { first_changed: prev_fc.min(first_changed), prev_len, slot0_dirty: prev_s0 || slot0_dirty };
            }
            _ => self.invalidate(),
        }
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
    pub fn give_back(&mut self) {
        self.state = OcclusionState::Invalid;
        self.culled_count = 0;
        self.built_len = 0;
        self.any_disable_layer = false;
        self.any_occluder = false;
        self.occluded_by = Vec::new();
        self.surface_fences = Vec::new();
        self.scratch_fences = Vec::new();
        self.layer_ends = Vec::new();
    }

    /// Updates cached native-surface fences and invalidates the map if any fence moved.
    #[cfg(feature = "media")]
    pub fn sync_surfaces(
        &mut self,
        surfaces: Option<&dyn crate::surface_hooks::SurfaceRendererBackend>,
    ) {
        if self.disabled {
            return;
        }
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
        rune_core::sort::sort_u32(&mut self.scratch_fences);
        self.scratch_fences.dedup();
        if self.scratch_fences != self.surface_fences {
            std::mem::swap(&mut self.surface_fences, &mut self.scratch_fences);
            self.invalidate();
        }
    }

    #[inline]
    fn ensure_inner(&mut self, instances: &[Instance]) {
        if self.disabled {
            return;
        }
        match self.state {
            OcclusionState::Valid => return,
            OcclusionState::DirtyFrom { first_changed, prev_len, slot0_dirty } => {
                self.rebuild_from(instances, first_changed, prev_len, slot0_dirty);
            }
            OcclusionState::Invalid => self.rebuild(instances),
        }
        self.state = OcclusionState::Valid;
    }

    /// Rebuilds the occlusion map if instances or native-surface fences changed since the last
    /// `prepare`. Steady unchanged frames return immediately.
    #[cfg(feature = "media")]
    pub fn ensure(
        &mut self,
        instances: &[Instance],
        surfaces: Option<&dyn crate::surface_hooks::SurfaceRendererBackend>,
    ) {
        self.sync_surfaces(surfaces);
        self.ensure_inner(instances);
    }

    /// Rebuilds the occlusion map if instances changed since the last `prepare`.
    #[cfg(not(feature = "media"))]
    pub fn ensure(&mut self, instances: &[Instance]) {
        self.ensure_inner(instances);
    }

    /// Runs `ensure` against the currently installed `surface_fences` (feature-independent test hook).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn ensure_for_test(&mut self, instances: &[Instance]) {
        self.ensure_inner(instances);
    }

    /// Rebuilds occlusion against caller-supplied `fences` (for deterministic unit testing).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn rebuild_with_fences(&mut self, instances: &[Instance], fences: &[u32]) {
        self.surface_fences.clear();
        self.surface_fences.extend_from_slice(fences);
        rune_core::sort::sort_u32(&mut self.surface_fences);
        self.surface_fences.dedup();
        self.rebuild(instances);
        self.state = OcclusionState::Valid;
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

    /// Returns `true` when instance `index` is fully occluded by an opaque rect at painter index
    /// `< cull_end` in the current pass.
    #[inline]
    pub fn is_occluded_within(&self, index: u32, cull_end: u32) -> bool {
        self.occluded_by.get(index as usize).is_some_and(|&occ| occ < cull_end)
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

    #[inline]
    fn scan_step(
        &mut self,
        instances: &[Instance],
        i: usize,
        st: &mut ReverseScan,
        stop_on_fence: bool,
    ) -> bool {
        // A native surface with `before_instance == b` draws before instance `b`, so stepping
        // to `i < b` crosses that fence and forbids culling across it.
        let mut hit_surface_fence = false;
        while st.fence_idx > 0 && self.surface_fences[st.fence_idx - 1] as usize > i {
            st.fence_idx -= 1;
            st.occ_len = 0;
            st.blur_len = 0;
            hit_surface_fence = true;
        }
        if stop_on_fence && hit_surface_fence {
            return true;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.last_scanned += 1;
        }

        let inst = &instances[i];
        let kind = match inst.kind() {
            Some(Kind::LayerEnd) => {
                st.occ_len = 0;
                st.blur_len = 0;
                self.layer_ends.push(i as u32);
                return stop_on_fence;
            }
            Some(Kind::Layer) => {
                st.occ_len = 0;
                st.blur_len = 0;
                let end = self
                    .layer_ends
                    .pop()
                    .unwrap_or((instances.len() - 1) as u32) as usize;
                let disable_inside = layer_disables_occlusion(inst);
                if disable_inside {
                    st.any_disable = true;
                    if !self.occluded_by.is_empty() {
                        for slot in &mut self.occluded_by[i..=end] {
                            if *slot != VISIBLE {
                                *slot = VISIBLE;
                                self.culled_count -= 1;
                            }
                        }
                    }
                }
                return stop_on_fence && !disable_inside;
            }
            Some(Kind::Effect) => {
                st.occ_len = 0;
                st.blur_len = 0;
                return stop_on_fence;
            }
            Some(Kind::BackdropBlur) => {
                let covered_by = record_backdrop_blur(
                    inst, i, &st.occluders, &mut st.occ_len, &mut st.blurs, &mut st.blur_len,
                );
                if covered_by != VISIBLE {
                    if self.occluded_by.is_empty() {
                        self.occluded_by.resize(instances.len(), VISIBLE);
                    }
                    self.occluded_by[i] = covered_by;
                    self.culled_count += 1;
                }
                return false;
            }
            None => return false,
            Some(
                k @ (Kind::Rect
                | Kind::Shadow
                | Kind::Glyph
                | Kind::Inset
                | Kind::Gradient
                | Kind::Segment
                | Kind::Triangle
                | Kind::Image
                | Kind::Dashed
                | Kind::Radial),
            ) => k,
        };

        if st.occ_len > 0
            && let Some(bounds) = candidate_bounds(inst)
            && let Some(occ_index) =
                find_occluder(&st.occluders[..st.occ_len], &st.blurs[..st.blur_len], bounds)
        {
            if self.occluded_by.is_empty() {
                self.occluded_by.resize(instances.len(), VISIBLE);
            }
            self.occluded_by[i] = occ_index;
            self.culled_count += 1;
        }

        if kind == Kind::Rect
            && let Some(opaque) = occluder_opaque_box_max_area(inst)
        {
            if i > 0 {
                st.any_occ = true;
            }
            let area = (opaque[2] - opaque[0]) * (opaque[3] - opaque[1]);
            insert_occluder(
                &mut st.occluders,
                &mut st.occ_len,
                &st.blurs[..st.blur_len],
                Occluder { index: i as u32, opaque, area },
            );
        }
        false
    }

    pub fn rebuild(&mut self, instances: &[Instance]) {
        self.occluded_by.clear();
        self.culled_count = 0;
        self.layer_ends.clear();
        self.built_len = instances.len();
        self.any_disable_layer = false;
        self.any_occluder = false;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.rebuilds += 1;
            self.last_scanned = 0;
        }
        if instances.len() >= VISIBLE as usize {
            self.any_disable_layer = true;
            self.any_occluder = true;
            return;
        }
        if instances.len() < 2 {
            if let Some(inst) = instances.first() {
                if inst.kind() == Some(Kind::Layer) && layer_disables_occlusion(inst) {
                    self.any_disable_layer = true;
                }
            }
            return;
        }

        let mut st = ReverseScan {
            occluders: [Occluder::EMPTY; MAX_OCCLUDERS],
            occ_len: 0,
            blurs: [BlurGuard::EMPTY; MAX_BLUR_GUARDS],
            blur_len: 0,
            fence_idx: self
                .surface_fences
                .partition_point(|&b| (b as usize) < instances.len()),
            any_disable: false,
            any_occ: false,
        };
        for i in (0..instances.len()).rev() {
            let _ = self.scan_step(instances, i, &mut st, false);
        }

        self.any_disable_layer = st.any_disable;
        self.any_occluder = st.any_occ;
        if self.culled_count == 0 {
            self.occluded_by.clear();
        }
    }

    /// Bounded reverse occlusion rebuild reusing cached `[0..first_changed)` when separable
    /// (empty prior map with zero prior occluders and `occ_len == 0` at `first_changed`, or a
    /// structural `Layer`/`LayerEnd`/`Effect`/native-surface fence at or below `first_changed`,
    /// with zero occlusion-disabling layers in `[0..first_changed)`). Falls back to full
    /// [`Self::rebuild`] on any non-separable case.
    fn rebuild_from(&mut self, instances: &[Instance], first_changed: usize, prev_len: usize, slot0_dirty: bool) {
        let len = instances.len();
        let prev_empty = self.occluded_by.is_empty();
        let slot0_ok = !slot0_dirty
            || instances.first().is_some_and(|i| i.kind() != Some(Kind::Layer) || !layer_disables_occlusion(i));
        let prefix_ok = slot0_ok
            && first_changed > 0
            && first_changed <= len
            && first_changed <= prev_len
            && len >= 2
            && len < VISIBLE as usize
            && !self.any_disable_layer
            && (prev_empty || (self.occluded_by.len() == prev_len && self.culled_count > 0));
        if !prefix_ok {
            self.rebuild(instances);
            return;
        }

        // A fence at `first_changed - 1` (or a native-surface fence at `first_changed`) resets
        // `occ_len` and `blur_len` to 0 in both the prior and current frames, decoupling
        // `[0..first_changed)` from `[first_changed..)` unconditionally.
        let slot0_only = slot0_dirty && first_changed == len && len == prev_len;
        let prev_boundary = &instances[first_changed - 1];
        let boundary_fenced = slot0_only
            || matches!(prev_boundary.kind(), Some(Kind::LayerEnd | Kind::Effect))
            || (prev_boundary.kind() == Some(Kind::Layer) && !layer_disables_occlusion(prev_boundary))
            || self.surface_fences.binary_search(&(first_changed as u32)).is_ok();
        let prev_no_occluders = prev_empty && !self.any_occluder;
        if !prev_empty && !boundary_fenced {
            self.rebuild(instances);
            return;
        }

        if !prev_empty {
            for &slot in &self.occluded_by[first_changed..] {
                if slot != VISIBLE {
                    self.culled_count -= 1;
                }
            }
            self.occluded_by.truncate(first_changed);
            self.occluded_by.resize(len, VISIBLE);
        } else {
            self.culled_count = 0;
        }
        if slot0_dirty && !self.occluded_by.is_empty() && self.occluded_by[0] != VISIBLE {
            self.occluded_by[0] = VISIBLE;
            self.culled_count -= 1;
        }
        self.layer_ends.clear();
        self.built_len = len;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.rebuilds += 1;
            self.last_scanned = 0;
        }

        let mut st = ReverseScan {
            occluders: [Occluder::EMPTY; MAX_OCCLUDERS],
            occ_len: 0,
            blurs: [BlurGuard::EMPTY; MAX_BLUR_GUARDS],
            blur_len: 0,
            fence_idx: self.surface_fences.partition_point(|&b| (b as usize) < len),
            any_disable: false,
            any_occ: self.any_occluder,
        };
        for i in (first_changed..len).rev() {
            let _ = self.scan_step(instances, i, &mut st, false);
        }

        let prefix_lo = usize::from(slot0_dirty);
        let mut stopped_early = boundary_fenced || (prev_no_occluders && st.occ_len == 0);
        let mut stopped_at = stopped_early.then_some(first_changed);
        if !stopped_early {
            for i in (prefix_lo..first_changed).rev() {
                if self.scan_step(instances, i, &mut st, true) {
                    stopped_early = i > prefix_lo;
                    stopped_at = Some(i + 1);
                    break;
                }
            }
        }
        if slot0_dirty {
            #[cfg(any(test, feature = "test-hooks"))]
            let mut s0_scanned = 0usize;
            if let Some(limit) = stopped_at {
                if self.any_occluder && limit > 1 {
                    let scanned = collect_slot0_occluders(
                        instances, limit, &self.surface_fences,
                        &mut st.occluders, &mut st.occ_len, &mut st.blurs, &mut st.blur_len,
                    );
                    #[cfg(any(test, feature = "test-hooks"))]
                    { s0_scanned = scanned; }
                    if 1 + scanned >= limit {
                        stopped_early = false;
                    }
                } else {
                    st.occ_len = 0;
                    st.blur_len = 0;
                }
                st.fence_idx = 0;
            }
            let _ = self.scan_step(instances, 0, &mut st, false);
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.last_scanned += s0_scanned;
            }
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if stopped_early {
            self.bounded_rebuilds += 1;
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        let _ = stopped_early;

        self.any_disable_layer = st.any_disable;
        self.any_occluder = st.any_occ;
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

#[inline]
fn layer_disables_occlusion(inst: &Instance) -> bool {
    inst.layer_blend() == Blend::PlusLighter
        || !inst.layer_blend_mode().is_normal()
        || inst.params[3] == LAYER_SHADER_PARAM
        || inst.params[3] == LAYER_MASK_PARAM
        || inst.params[3] == LAYER_MOTION_BLUR_PARAM
        || inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM
        || inst.params[3] == LAYER_DROP_SHADOW_PARAM
}

/// Returns `true` when `inst` is a `Kind::Layer` marker with no opacity, blend, isolation,
/// blur, effect, fade, transform, cutout, or occlusion-disabling flags.
#[inline]
#[doc(hidden)]
pub fn is_pure_inline_layer_marker(inst: &Instance) -> bool {
    inst.kind() == Some(Kind::Layer)
        && inst.fill[3].clamp(0.0, 1.0) == 1.0
        && inst.layer_blend() == Blend::SourceOver
        && inst.layer_blend_mode().is_normal()
        && !inst.layer_isolated()
        && inst.layer_filter().is_linear()
        && !inst.layer_mips()
        && rune_paint::layer_blur_sigma(inst.params[2]) == 0.0
        && inst.params[3] == 0.0
        && inst.fade == [0; 4]
        && inst.layer_transform().is_none()
        && inst.radii[3] == 0.0
}

/// Returns `true` when `inst` in a changed/appended/removed tail can break an otherwise empty
/// occlusion map: a qualifying opaque `Kind::Rect` occluder (`>= MIN_OCCLUDER_AREA`) or a
/// non-inline `Kind::Layer` marker carrying opacity, filter, mask, blend, or disable flags.
///
/// Pure inline `Kind::Layer` and `Kind::LayerEnd` markers never introduce occluders or alter
/// prefix `layer_ends` pairing above `first_changed` (LIFO `< first_changed` entries sit strictly
/// above tail entries, and popping any tail entry or `unwrap_or(len - 1)` clears all of
/// `i..first_changed` identically while `[first_changed..)` stays unoccluded).
#[inline]
pub fn tail_breaks_empty_occlusion(inst: &Instance) -> bool {
    match inst.kind() {
        Some(Kind::LayerEnd) => false,
        Some(Kind::Layer) => !is_pure_inline_layer_marker(inst),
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

#[cfg(test)]
#[path = "occlude_tests.rs"]
mod occlude_tests;
