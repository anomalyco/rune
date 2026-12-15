//! Recycled per-frame paint range scratch (`PooledRanges`) and secondary `PaintState` accessors
//! split from `state.rs`.

use super::*;

const MAX_POOLED_RANGES: usize = 4;
const MAX_POOLED_RANGE_CAP: usize = 4096;

thread_local! {
    static RANGE_POOL: std::cell::RefCell<Vec<Vec<(usize, usize, usize)>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// RAII handle to a recycled per-frame `(node_index, start, end)` highlight range buffer
/// (active selection ranges and `Cx::mark_texts` ranges). Derefs to `&[(usize, usize, usize)]`
/// and returns its allocated `Vec` capacity to a bounded UI-thread pool on drop.
pub(in crate::runtime) struct PooledRanges(Vec<(usize, usize, usize)>);

impl PooledRanges {
    #[inline]
    pub(in crate::runtime) fn take() -> Self {
        let mut buf = RANGE_POOL.with(|pool| pool.borrow_mut().pop().unwrap_or_default());
        buf.clear();
        Self(buf)
    }

    #[inline]
    pub(in crate::runtime) fn as_mut_vec(&mut self) -> &mut Vec<(usize, usize, usize)> {
        &mut self.0
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl std::ops::Deref for PooledRanges {
    type Target = [(usize, usize, usize)];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for PooledRanges {
    #[inline]
    fn drop(&mut self) {
        let mut buf = std::mem::take(&mut self.0);
        buf.clear();
        if buf.capacity() > 0 && buf.capacity() <= MAX_POOLED_RANGE_CAP {
            RANGE_POOL.with(|pool| {
                let mut pool = pool.borrow_mut();
                if pool.len() < MAX_POOLED_RANGES {
                    pool.push(buf);
                }
            });
        }
    }
}

/// Releases cached `PooledRanges` buffers when a window enters idle rest.
#[inline]
pub(super) fn clear_range_pool() {
    RANGE_POOL.with(|pool| pool.borrow_mut().clear());
}

#[cfg(test)]
pub(in crate::runtime) fn clear_range_pool_for_test() {
    clear_range_pool();
}

impl PaintState {
    #[inline]
    pub(crate) fn animated_icons(&self) -> bool {
        self.animated_icons
    }

    #[inline]
    pub(in crate::runtime) fn animated_icons_shown(&self) -> bool {
        self.animated_icons_shown
    }

    #[inline]
    pub(in crate::runtime) fn icon_anim_wake(&self) -> Option<f64> {
        self.icon_anim_wake
    }

    #[inline]
    pub(in crate::runtime) fn note_icon_anim_wake(&mut self, at: f64) {
        self.icon_anim_wake = Some(match self.icon_anim_wake {
            Some(prev) => prev.min(at),
            None => at,
        });
    }

    #[inline]
    pub(in crate::runtime) fn icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> crate::PlaybackClock {
        self.icon_anim_clocks.get(&(id, scope_id, icon_key)).copied().unwrap_or_default()
    }

    #[inline]
    pub(in crate::runtime) fn has_icon_playback_clock(&self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> bool {
        self.icon_anim_clocks.contains_key(&(id, scope_id, icon_key))
    }

    #[inline]
    pub(in crate::runtime) fn icon_playback_clock_mut(&mut self, id: NodeId, scope_id: u64, icon_key: crate::text::IconCacheKey) -> &mut crate::PlaybackClock {
        self.icon_anim_clocks.entry((id, scope_id, icon_key)).or_default()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn icon_anim_clock_count(&self) -> usize {
        self.icon_anim_clocks.len()
    }

    #[inline]
    pub(in crate::runtime) fn scale_settling(&self) -> bool {
        self.scale_frame.is_some() || self.pixel_snap.easing()
    }

    #[inline]
    pub(in crate::runtime) fn seen(&self) -> &BitVec {
        &self.seen
    }

    #[inline]
    pub(in crate::runtime) fn was_seen(&self, i: usize, default: bool) -> bool {
        self.seen.get(i).copied().unwrap_or(default)
    }

    #[inline]
    pub(in crate::runtime) fn prune_static_scales(&mut self, scene: &Scene) {
        if !self.static_scales.is_empty() {
            self.static_scales.retain(|id, _| scene.contains(*id));
        }
    }

    #[inline]
    pub(in crate::runtime) fn record_static_scale_target(&mut self, id: NodeId, target: f32) {
        self.static_scales.insert(id, ScaleSettle::Still(target));
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn tracks_static_scale(&self, id: NodeId) -> bool {
        self.static_scales.contains_key(&id)
    }

    #[inline]
    pub(in crate::runtime) fn prune_caches(
        &mut self,
        has_cache: bool,
        scene: &Scene,
        resident_caches: &mut std::collections::HashMap<u64, u64>,
    ) {
        if !has_cache {
            if !self.node_caches.is_empty() { self.node_caches.clear(); }
            if !resident_caches.is_empty() { resident_caches.clear(); }
        } else {
            if !self.node_caches.is_empty() {
                self.node_caches.retain(|id, _| scene.contains(*id));
            }
            if !resident_caches.is_empty() {
                resident_caches.retain(|id, _| scene.contains(NodeId(*id)));
            }
        }
    }

    #[inline]
    pub(in crate::runtime) fn begin_frame(&mut self) {
        self.keep.frame += 1;
        self.drawn_rect_wrote = false;
    }

    #[inline]
    pub(in crate::runtime) fn record_moved(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        self.keep.moved.extend(ids);
    }

    #[inline]
    pub(in crate::runtime) fn note_cycle_other_deadline(&mut self) {
        self.keep.cycles.other_deadline();
    }

    #[inline]
    pub(in crate::runtime) fn take_cycle_check_clock(&mut self) -> Option<f64> {
        self.keep.cycles.check_clock.take()
    }

    pub(in crate::runtime) fn take_cycle_check_t(&mut self) -> Option<f64> {
        self.keep.cycles.check_t.take()
    }

    #[inline]
    pub(in crate::runtime) fn clear_row_lifts(&mut self) {
        self.row_lifts.clear();
    }

    #[inline]
    pub(in crate::runtime) fn push_row_lift(&mut self, ri: usize, lift: f32) {
        self.row_lifts.push((ri, lift));
    }

    #[inline]
    pub(in crate::runtime) fn row_lifts(&self) -> &[(usize, f32)] {
        &self.row_lifts
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn dissolve_scratch(&self) -> &[bool] {
        &self.dissolve_scratch
    }

    #[inline]
    pub(in crate::runtime) fn clear_materials(&mut self) {
        self.materials.clear();
        self.material_fallbacks.clear();
        self.has_materials = false;
        self.wayland_material_blurs.clear();
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        self.windows_material_draws.clear();
    }

    #[cfg_attr(
        not(any(
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            test
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn has_materials(&self) -> bool {
        self.has_materials
    }

    #[inline]
    pub(crate) fn materials(&self) -> &[crate::system_material::MaterialDraw] {
        &self.materials
    }

    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    #[inline]
    pub(crate) fn windows_material_draws(&self) -> &[crate::system_material::MaterialDraw] {
        &self.windows_material_draws
    }

    #[cfg_attr(
        not(any(
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            test
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn wayland_material_blurs(&self) -> &[crate::system_material::WaylandMaterialBlur] {
        &self.wayland_material_blurs
    }

    #[inline]
    pub(in crate::runtime) fn max_native_materials(&self) -> usize {
        self.max_native_materials
    }

    #[inline]
    pub(in crate::runtime) fn set_max_native_materials(&mut self, max: usize) -> bool {
        let clamped = crate::system_material::clamp_max_native_materials(max);
        let changed = self.max_native_materials != clamped;
        if changed {
            self.max_native_materials = clamped;
            self.material_fallback_warned = false;
        }
        changed
    }

    #[inline]
    pub(in crate::runtime) fn material_fallback(&self, id: NodeId) -> bool {
        self.material_fallbacks.contains(&id)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn material_fallback_warned(&self) -> bool {
        self.material_fallback_warned
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    #[inline]
    pub(crate) fn enable_paint_rank(&mut self) {
        self.paint_rank = Some(Vec::new());
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    #[inline]
    pub(in crate::runtime) fn paint_rank(&self, i: usize) -> u32 {
        self.paint_rank.as_ref().and_then(|r| r.get(i)).copied().unwrap_or(i as u32)
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    #[inline]
    pub(crate) fn icon_aprons(&self) -> &[[u32; 3]] {
        &self.icon_aprons
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn quads_copied(&self) -> u64 {
        self.quads_copied
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn text_quad_count(&self) -> usize {
        self.text_quads.len()
    }
}
