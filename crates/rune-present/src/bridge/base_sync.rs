//! Base-stream synchronization and capture-order splice helpers for [`PresentBridge`], keeping
//! `base_instances`, `base_marks`, `contents[*].z_slot`, `spliced_captures`, `shifts`, and
//! `base_*_offsets` bit-exact when idle-layer fast paths (`loop_step`, `shape_patch`, and
//! `DotCycle` CA fallback) mutate `RuntimeCore::instances` in place.

use rune_paint::Instance;

use super::latch::used;
use super::{CapturedLayer, PresentBridge};

impl PresentBridge {
    /// Returns `true` when this bridge has been manually driven outside `El::retained_layer`.
    #[inline]
    pub fn is_manual_active(&self) -> bool {
        used() && self.manual_active
    }

    /// Number of eligible retained layers already captured during the current `build()`.
    #[inline]
    pub fn eligible_capture_count(&self) -> usize {
        if !used() {
            return 0;
        }
        self.eligible_capture_count_cold()
    }

    #[cold]
    #[inline(never)]
    fn eligible_capture_count_cold(&self) -> usize {
        self.frame_captures
            .iter()
            .filter(|c| matches!(c, CapturedLayer::Eligible { .. }))
            .count()
    }

    /// Maps a base-stream index recorded after `retained_slot` eligible retained captures into its
    /// composited `RuntimeCore::instances` index, keeping earlier captures behind it and later
    /// captures in front of it even on equal `z_slot`.
    #[inline]
    pub fn composited_offset_for_capture(&self, base_index: usize, retained_slot: usize) -> usize {
        if !used() {
            return base_index;
        }
        let mut add = 0usize;
        for &(z_slot, content_idx, _, inserted) in &self.spliced_captures {
            if z_slot < base_index || (z_slot == base_index && content_idx < retained_slot) {
                add = add.saturating_add(inserted);
            } else if z_slot > base_index {
                break;
            }
        }
        base_index.saturating_add(add)
    }

    /// Mirrors in-place mutations made to composited `instances` at `patched` back into
    /// `base_instances`. Returns `false` and invalidates `has_base_stream` if any index fell
    /// inside a retained splice or out of bounds.
    #[inline]
    pub fn sync_base_instances_from_composited(
        &mut self,
        composited: &[Instance],
        patched: &[u32],
    ) -> bool {
        if !used() {
            return true;
        }
        self.sync_base_instances_from_composited_cold(composited, patched)
    }

    #[cold]
    #[inline(never)]
    fn sync_base_instances_from_composited_cold(
        &mut self,
        composited: &[Instance],
        patched: &[u32],
    ) -> bool {
        if !self.has_base_stream || patched.is_empty() {
            return true;
        }
        for &comp_idx in patched {
            let c = comp_idx as usize;
            let Some(b) = self.shifts.base_index_for(c) else {
                self.has_base_stream = false;
                self.invalidate_base_fingerprint();
                return false;
            };
            if let (Some(src), Some(dst)) = (composited.get(c), self.base_instances.get_mut(b)) {
                *dst = *src;
            } else {
                self.has_base_stream = false;
                self.invalidate_base_fingerprint();
                return false;
            }
        }
        self.invalidate_base_fingerprint();
        true
    }

    /// Mirrors a base-stream leaf splice (`base_start..base_end` -> `new_slice`) into
    /// `base_instances`, `base_marks`, and all base-coordinate slot offsets.
    #[inline]
    pub fn splice_base_instances(
        &mut self,
        base_start: usize,
        base_end: usize,
        new_slice: &[Instance],
        mark: Option<u32>,
    ) {
        if !used() {
            return;
        }
        self.splice_base_instances_cold(base_start, base_end, new_slice, mark);
    }

    #[cold]
    #[inline(never)]
    fn splice_base_instances_cold(
        &mut self,
        base_start: usize,
        base_end: usize,
        new_slice: &[Instance],
        mark: Option<u32>,
    ) {
        let orig_len = self.base_instances.len();
        if !self.has_base_stream || base_start > base_end || base_end > orig_len {
            return;
        }
        let old_len = base_end - base_start;
        let new_len = new_slice.len();
        self.invalidate_base_fingerprint();
        if old_len == new_len {
            self.base_instances[base_start..base_end].copy_from_slice(new_slice);
            if let Some(base_marks) = self.base_marks.as_mut() {
                if base_marks.len() != orig_len {
                    base_marks.resize(orig_len, 0);
                }
                base_marks[base_start..base_end].fill(mark.unwrap_or(0));
            }
            for c in &mut self.contents {
                if let Some(sc) = c.scroll_chrome.as_mut()
                    && let Some(slot) = sc.base_thumb_slot
                    && (slot as usize) >= base_start
                    && (slot as usize) < base_end
                {
                    sc.base_thumb_slot = None;
                }
            }
            self.reset_pose_to_full_quiet();
            self.update_gauge();
            return;
        }
        self.base_instances
            .splice(base_start..base_end, new_slice.iter().copied());
        if let Some(base_marks) = self.base_marks.as_mut() {
            if base_marks.len() != orig_len {
                base_marks.resize(orig_len, 0);
            }
            base_marks.splice(
                base_start..base_end,
                core::iter::repeat_n(mark.unwrap_or(0), new_len),
            );
        }
        let shift_usize = |v: &mut usize| {
            if *v >= base_end {
                *v = (*v - old_len).saturating_add(new_len);
            }
        };
        let shift_u32 = |v: &mut u32| {
            if *v as usize >= base_end {
                *v = u32::try_from((*v as usize - old_len).saturating_add(new_len))
                    .unwrap_or(u32::MAX);
            }
        };
        for c in &mut self.contents {
            shift_usize(&mut c.z_slot);
            if let Some(sc) = c.scroll_chrome.as_mut()
                && let Some(mut slot) = sc.base_thumb_slot
            {
                if (slot as usize) >= base_start && (slot as usize) < base_end {
                    sc.base_thumb_slot = None;
                } else {
                    shift_u32(&mut slot);
                    sc.base_thumb_slot = Some(slot);
                }
            }
        }
        for (z_slot, _, _, _) in &mut self.spliced_captures {
            shift_usize(z_slot);
        }
        for e in &mut self.shifts.entries {
            shift_usize(&mut e.z_slot);
        }
        for off in &mut self.base_surface_offsets {
            shift_u32(off);
        }
        for off in &mut self.base_shader_offsets {
            shift_u32(off);
        }
        for off in &mut self.base_mask_offsets {
            shift_u32(off);
        }
        self.reset_pose_to_full_quiet();
        self.update_gauge();
    }

    /// Mirrors a late zero-length base-stream insertion at `(base_at, retained_slot)` (such as a
    /// `DotCycle` CA fallback) into `base_instances`, `base_marks`, `contents[*].z_slot`, and
    /// `shifts`.
    #[inline]
    pub fn insert_base_instances_at_capture(
        &mut self,
        base_at: usize,
        retained_slot: usize,
        new_slice: &[Instance],
        mark: Option<u32>,
    ) {
        if !used() {
            return;
        }
        self.insert_base_instances_at_capture_cold(base_at, retained_slot, new_slice, mark);
    }

    #[cold]
    #[inline(never)]
    fn insert_base_instances_at_capture_cold(
        &mut self,
        base_at: usize,
        retained_slot: usize,
        new_slice: &[Instance],
        mark: Option<u32>,
    ) {
        let count = new_slice.len();
        let orig_len = self.base_instances.len();
        if !self.has_base_stream || count == 0 || base_at > orig_len {
            return;
        }
        self.base_instances
            .splice(base_at..base_at, new_slice.iter().copied());
        if let Some(base_marks) = self.base_marks.as_mut() {
            if base_marks.len() != orig_len {
                base_marks.resize(orig_len, 0);
            }
            base_marks.splice(
                base_at..base_at,
                core::iter::repeat_n(mark.unwrap_or(0), count),
            );
        }
        let add = u32::try_from(count).unwrap_or(u32::MAX);
        for (idx, c) in self.contents.iter_mut().enumerate() {
            if c.z_slot > base_at || (c.z_slot == base_at && idx >= retained_slot) {
                c.z_slot = c.z_slot.saturating_add(count);
            }
            if let Some(slot) = c
                .scroll_chrome
                .as_mut()
                .and_then(|sc| sc.base_thumb_slot.as_mut())
                && (*slot as usize) >= base_at
            {
                *slot = slot.saturating_add(add);
            }
        }
        for (z_slot, content_idx, _, _) in &mut self.spliced_captures {
            if *z_slot > base_at || (*z_slot == base_at && *content_idx >= retained_slot) {
                *z_slot = z_slot.saturating_add(count);
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut self.spliced_captures, |a, b| {
            (a.0, a.1) < (b.0, b.1)
        });
        self.shifts.clear();
        for &(z_slot, _, surface_slot, inserted) in &self.spliced_captures {
            self.shifts.push_merged(z_slot, surface_slot, inserted);
        }
        for off in &mut self.base_surface_offsets {
            if *off as usize >= base_at {
                *off = off.saturating_add(add);
            }
        }
        for off in &mut self.base_shader_offsets {
            if *off as usize >= base_at {
                *off = off.saturating_add(add);
            }
        }
        for off in &mut self.base_mask_offsets {
            if *off as usize >= base_at {
                *off = off.saturating_add(add);
            }
        }
        self.reset_pose_to_full_quiet();
        self.invalidate_base_fingerprint();
        self.update_gauge();
    }

    /// Remaps saved non-retained `base_instances` and retained layer `contents` / `prev_contents`
    /// streams in place (e.g. when at-rest image-atlas compaction relocates shelf UVs), keeping
    /// recomposition (`recomposite_from_base`) and content hashes synchronized so presenter updates
    /// before the next `build()` never overwrite compacted UVs with stale saved streams.
    #[inline]
    pub fn remap_saved_instances(
        &mut self,
        mut needs_remap: impl FnMut(&[Instance]) -> bool,
        mut remap: impl FnMut(&mut [Instance]) -> bool,
    ) -> bool {
        used() && self.remap_saved_instances_cold(&mut needs_remap, &mut remap)
    }

    #[cold]
    #[inline(never)]
    fn remap_saved_instances_cold(
        &mut self,
        needs_remap: &mut dyn FnMut(&[Instance]) -> bool,
        remap: &mut dyn FnMut(&mut [Instance]) -> bool,
    ) -> bool {
        let mut changed = false;
        if self.has_base_stream && remap(self.base_instances.as_mut_slice()) {
            changed = true;
        }
        let mut remap_content = |content: &mut crate::content::RetainedLayerContent| -> bool {
            if !needs_remap(content.instances.as_slice()) {
                return false;
            }
            let slice = std::sync::Arc::make_mut(&mut content.instances);
            if !remap(slice.as_mut_slice()) {
                return false;
            }
            let stat_n = (content.stationary_span_count as usize)
                .min(crate::pose::POSE_MAX_STATIONARY_SPANS);
            content.content_hash = crate::content::hash_retained_content(
                content.dpi_scale,
                content.base_bounds,
                content.base_clip,
                content.base_scroll_offset,
                slice.as_slice(),
                &content.stationary_spans[..stat_n],
                content.scroll_fade.as_ref(),
            );
            true
        };
        for content in &mut self.contents {
            if remap_content(content) {
                if let Some(meta) = self.committed.get_mut(&content.layer_id) {
                    meta.content_hash = content.content_hash;
                }
                changed = true;
            }
        }
        for content in self.prev_contents.values_mut() {
            if remap_content(content) {
                changed = true;
            }
        }
        if changed {
            self.invalidate_base_fingerprint();
            self.base_stream_rev = self.base_stream_rev.wrapping_add(1);
            self.clear_lazy_pose_arm();
            self.reset_pose_to_full_quiet();
            self.update_gauge();
        }
        changed
    }
}

#[cfg(test)]
#[path = "base_sync_tests.rs"]
mod tests;
