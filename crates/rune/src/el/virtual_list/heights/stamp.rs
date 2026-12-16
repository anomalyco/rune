//! Cached scan stamps for `El::virtual_row_heights` and `El::virtual_row_estimates`: skipping
//! unchanged scans, append-only suffix reads and cross-axis invalidation.

use std::num::NonZeroU64;

use super::env::{KnownHeightsKey, VirtualParkEnv, norm_f32_bits};

/// Cap on incremental append-only `Tracked` read slices kept before a full compacting re-scan.
const MAX_SUFFIX_READS: usize = 16;

#[derive(Clone, Debug)]
pub(in crate::el::virtual_list) struct KnownHeightsStamp {
    heights_id: NonZeroU64,
    version: Option<u64>,
    item_count: usize,
    grid_cols: usize,
    whole_rows: bool,
    scale_bits: u32,
    zoom_bits: u32,
    text_scale_bits: u32,
    languages_gen: u64,
    icon_swap: u64,
    text_epoch: u64,
    bound_bits: (u32, u32, u32),
    committed_cross_bits: Option<u32>,
    reads: crate::tracked::Reads,
    suffix_reads: Vec<crate::tracked::Reads>,
}

impl KnownHeightsStamp {
    #[inline]
    fn env_and_shape_match(&self, key: KnownHeightsKey, grid_cols: usize) -> bool {
        self.grid_cols == grid_cols
            && self.whole_rows == key.whole_rows
            && self.scale_bits == key.scale_bits
            && self.zoom_bits == key.zoom_bits
            && self.text_scale_bits == key.text_scale_bits
            && self.languages_gen == key.languages_gen
            && self.icon_swap == key.icon_swap
            && self.text_epoch == key.text_epoch
            && self.bound_bits == key.bound_bits
            && key
                .committed_cross_bits
                .is_none_or(|c| self.committed_cross_bits.is_none_or(|prev| prev == c))
            && !self.reads.changed()
            && self.suffix_reads.iter().all(|r| !r.changed())
    }

    #[inline]
    pub(in crate::el::virtual_list) fn replay_reads(&self) {
        self.reads.read();
        for r in &self.suffix_reads {
            r.read();
        }
    }
}

/// Cached scan stamp for either `El::virtual_row_heights` or `El::virtual_row_estimates`,
/// boxed so lists without per-row height callbacks pay one pointer instead of ~152 inline bytes.
#[derive(Clone, Debug, Default)]
pub(in crate::el::virtual_list) struct StampSlot {
    stamp: Option<Box<KnownHeightsStamp>>,
    /// `true` when the last checked sync received a callback (even if every row returned `None`,
    /// leaving the per-row vec empty, or if a subsequent cross-axis change cleared `stamp`).
    pub(in crate::el::virtual_list) has_callback: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<StampSlot>() <= 16);

impl StampSlot {
    #[inline]
    pub(in crate::el::virtual_list) fn has_stamp(&self) -> bool {
        self.stamp.is_some()
    }

    /// Heap bytes owned by the boxed [`KnownHeightsStamp`] (including `suffix_reads` vec capacity).
    #[inline]
    pub(in crate::el::virtual_list) fn heap_bytes(&self) -> usize {
        let Some(s) = self.stamp.as_deref() else {
            return 0;
        };
        std::mem::size_of::<KnownHeightsStamp>().saturating_add(
            s.suffix_reads
                .capacity()
                .saturating_mul(std::mem::size_of::<crate::tracked::Reads>()),
        )
    }

    #[inline]
    pub(in crate::el::virtual_list) fn clear_stamp(&mut self) {
        self.stamp = None;
    }

    #[inline]
    pub(in crate::el::virtual_list) fn clear_all(&mut self) {
        self.stamp = None;
        self.has_callback = false;
    }

    #[inline]
    pub(super) fn note_cross(&mut self, prev_measured: Option<u32>, bits: u32) {
        let Some(stamp) = self.stamp.as_mut() else {
            return;
        };
        if prev_measured.is_some_and(|prev| prev != bits) {
            self.stamp = None;
        } else {
            match stamp.committed_cross_bits {
                None => stamp.committed_cross_bits = Some(bits),
                Some(c) if c != bits => self.stamp = None,
                Some(_) => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn nested_holds(
        &self,
        vec_empty: bool,
        item_count: usize,
        grid_cols: usize,
        horizontal: bool,
        env: VirtualParkEnv,
        cross_bits: Option<u32>,
        shared_scroll_cross_bound: Option<f32>,
        state_unchanged: bool,
    ) -> bool {
        if !self.has_callback {
            return vec_empty && self.stamp.is_none();
        }
        let Some(stamp) = self.stamp.as_ref() else {
            return false;
        };
        let bounds_match = if horizontal {
            stamp.bound_bits.1 == env.viewport_bits.1
                && shared_scroll_cross_bound.is_none_or(|b| stamp.bound_bits.0 == norm_f32_bits(b))
        } else {
            stamp.bound_bits.2 == env.viewport_bits.0
                && shared_scroll_cross_bound.is_none_or(|b| stamp.bound_bits.1 == norm_f32_bits(b))
        };
        stamp.item_count == item_count
            && stamp.grid_cols == grid_cols
            && stamp.scale_bits == env.scale_bits
            && stamp.zoom_bits == env.zoom_bits
            && stamp.text_scale_bits == env.text_scale_bits
            && stamp.languages_gen == env.languages_gen
            && stamp.icon_swap == env.icon_swap
            && stamp.text_epoch == env.text_epoch
            && bounds_match
            && cross_bits.is_some()
            && stamp.committed_cross_bits == cross_bits
            && (stamp.version.is_some() || state_unchanged)
            && !stamp.reads.changed()
            && stamp.suffix_reads.iter().all(|r| !r.changed())
    }

    #[inline]
    pub(super) fn replay_reads(&self) {
        if let Some(stamp) = self.stamp.as_ref() {
            stamp.replay_reads();
        }
    }

    #[inline]
    pub(in crate::el::virtual_list) fn would_skip(
        &self,
        heights_id: NonZeroU64,
        key: KnownHeightsKey,
        item_count: usize,
        grid_cols: usize,
        same_keys: bool,
        allow_unchanged_skip: bool,
    ) -> bool {
        same_keys
            && self.stamp.as_ref().is_some_and(|stamp| {
                stamp.item_count == item_count
                    && stamp.env_and_shape_match(key, grid_cols)
                    && stamp.version == key.version
                    && (key.version.is_some()
                        || (allow_unchanged_skip && stamp.heights_id == heights_id))
            })
    }

    #[inline]
    pub(in crate::el::virtual_list) fn would_suffix(
        &self,
        start: usize,
        key: KnownHeightsKey,
        grid_cols: usize,
    ) -> bool {
        grid_cols == 0
            && key.version.is_some()
            && self.stamp.as_ref().is_some_and(|s| {
                s.version == key.version
                    && s.item_count == start
                    && s.suffix_reads.len() < MAX_SUFFIX_READS
                    && s.env_and_shape_match(key, 0)
            })
    }

    #[inline]
    pub(in crate::el::virtual_list) fn try_skip(
        &mut self,
        heights_id: NonZeroU64,
        key: KnownHeightsKey,
        item_count: usize,
        grid_cols: usize,
        same_keys: bool,
        allow_unchanged_skip: bool,
    ) -> bool {
        if same_keys
            && let Some(stamp) = self.stamp.as_mut()
            && stamp.item_count == item_count
            && stamp.env_and_shape_match(key, grid_cols)
            && stamp.version == key.version
            && (key.version.is_some() || (allow_unchanged_skip && stamp.heights_id == heights_id))
        {
            if stamp.committed_cross_bits.is_none() && key.committed_cross_bits.is_some() {
                stamp.committed_cross_bits = key.committed_cross_bits;
            }
            stamp.replay_reads();
            return true;
        }
        false
    }

    #[inline]
    pub(in crate::el::virtual_list) fn take_for_suffix(
        &mut self,
        start: usize,
        key: KnownHeightsKey,
        grid_cols: usize,
    ) -> Option<Box<KnownHeightsStamp>> {
        if self.would_suffix(start, key, grid_cols) {
            self.stamp.take()
        } else {
            None
        }
    }

    #[inline]
    pub(in crate::el::virtual_list) fn finish_suffix(
        &mut self,
        mut stamp: Box<KnownHeightsStamp>,
        heights_id: NonZeroU64,
        item_count: usize,
        committed_cross_bits: Option<u32>,
        suffix_reads: crate::tracked::Reads,
    ) {
        stamp.heights_id = heights_id;
        stamp.item_count = item_count;
        if stamp.committed_cross_bits.is_none() && committed_cross_bits.is_some() {
            stamp.committed_cross_bits = committed_cross_bits;
        }
        stamp.suffix_reads.push(suffix_reads);
        self.stamp = Some(stamp);
    }

    #[inline]
    pub(in crate::el::virtual_list) fn record_full(
        &mut self,
        heights_id: NonZeroU64,
        key: KnownHeightsKey,
        item_count: usize,
        grid_cols: usize,
        reads: crate::tracked::Reads,
    ) {
        self.stamp = Some(Box::new(KnownHeightsStamp {
            heights_id,
            version: key.version,
            item_count,
            grid_cols,
            whole_rows: key.whole_rows,
            scale_bits: key.scale_bits,
            zoom_bits: key.zoom_bits,
            text_scale_bits: key.text_scale_bits,
            languages_gen: key.languages_gen,
            icon_swap: key.icon_swap,
            text_epoch: key.text_epoch,
            bound_bits: key.bound_bits,
            committed_cross_bits: key.committed_cross_bits,
            reads,
            suffix_reads: Vec::new(),
        }));
    }
}
