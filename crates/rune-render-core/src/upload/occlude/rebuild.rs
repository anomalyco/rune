//! Reverse-scan full and bounded incremental builders for [`Occlusion`].

#![forbid(unsafe_code)]

use crate::{Instance, Kind};

use super::geometry::{
    candidate_bounds, collect_slot0_occluders, find_occluder, insert_occluder,
    occluder_opaque_box_max_area, record_backdrop_blur,
};
use super::{
    BlurGuard, MAX_BLUR_GUARDS, MAX_OCCLUDERS, Occluder, Occlusion, VISIBLE,
    layer_disables_occlusion,
};

struct ReverseScan {
    occluders: [Occluder; MAX_OCCLUDERS],
    occ_len: usize,
    blurs: [BlurGuard; MAX_BLUR_GUARDS],
    blur_len: usize,
    fence_idx: usize,
    any_disable: bool,
    any_occ: bool,
}

impl Occlusion {
    #[inline]
    fn scan_step(
        &mut self,
        instances: &[Instance],
        i: usize,
        st: &mut ReverseScan,
        stop_on_fence: bool,
        clear_prior: bool,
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
        if clear_prior && self.occluded_by[i] != VISIBLE {
            self.occluded_by[i] = VISIBLE;
            self.culled_count -= 1;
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
            let _ = self.scan_step(instances, i, &mut st, false, false);
        }

        self.any_disable_layer = st.any_disable;
        self.any_occluder = st.any_occ;
        if self.culled_count == 0 {
            self.occluded_by.clear();
        }
    }

    /// Bounded reverse occlusion rebuild reusing cached entries below `first_changed` when
    /// separable: an empty prior map with zero prior occluders and `occ_len == 0` at
    /// `first_changed`, or a structural `Layer`/`LayerEnd`/`Effect`/native-surface fence at or
    /// below `first_changed`, with zero occlusion-disabling layers in the prior build (and at
    /// slot `0` when `slot0_dirty`). When the prior map is non-empty and `first_changed` is not
    /// directly fenced, the reverse walk continues backward through `(prefix_lo..first_changed)`
    /// to the nearest enclosing fence, clearing and recomputing each visited slot while leaving
    /// everything below that fence intact. Falls back to full [`Self::rebuild`] when `prefix_ok`
    /// does not hold.
    pub(super) fn rebuild_from(
        &mut self,
        instances: &[Instance],
        first_changed: usize,
        prev_len: usize,
        slot0_dirty: bool,
    ) {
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
            let _ = self.scan_step(instances, i, &mut st, false, false);
        }

        let prefix_lo = usize::from(slot0_dirty);
        let mut stopped_early = boundary_fenced || (prev_no_occluders && st.occ_len == 0);
        let mut stopped_at = stopped_early.then_some(first_changed);
        if !stopped_early {
            let clear_prior = !prev_empty;
            for i in (prefix_lo..first_changed).rev() {
                if self.scan_step(instances, i, &mut st, true, clear_prior) {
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
            let _ = self.scan_step(instances, 0, &mut st, false, false);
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
