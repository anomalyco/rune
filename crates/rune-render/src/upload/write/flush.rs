//! Wide `128 B` instance-buffer write accounting, compact-sync readiness checks, and
//! compact-aware dirty-span flushing and repair.

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_staging::{Staging, StagingWriteGuard};

use crate::draw::compact_glyph::{self, CompactGlyphState};
use crate::upload::image_fast::{self, SpanImageScan};
use crate::upload::{WIDE_HOLE_COALESCE_MAX, for_each_excluding_coalesced};
use crate::{Instance, Renderer};

/// Stack-only counter of actual wide `128 B` instance-buffer writes staged during one
/// `Renderer::write_instances` call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WideWriteStats {
    pub(crate) spans: u64,
    pub(crate) bytes: u64,
}

impl WideWriteStats {
    /// Records one staged wide-buffer write.
    #[inline]
    pub(crate) fn observe(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        debug_assert_eq!(bytes.len() % std::mem::size_of::<Instance>(), 0);
        self.spans += 1;
        self.bytes += bytes.len() as u64;
    }

    /// Returns the total wide `Instance` records observed across all staged writes.
    #[inline]
    pub(crate) const fn instances(self) -> u64 {
        self.bytes / (std::mem::size_of::<Instance>() as u64)
    }
}

/// Stages one wide `128 B` instance-buffer write and records it in `stats` when `track` is enabled.
#[inline]
pub(super) fn stage_wide(
    batch: &mut StagingWriteGuard<'_>,
    inst_buf: &rune_gpu::Buffer,
    stats: &mut WideWriteStats,
    track: bool,
    off: u64,
    bytes: &[u8],
) {
    if track {
        stats.observe(bytes);
    }
    batch.write_buffer(inst_buf, off, bytes);
}

/// Earliest slot in `dirty_spans` overlapping `wide_skipped` or containing a glyph/layer marker
/// (valid when `prev_len == instances.len()` and `!rebatch`, so `old.params == new.params`).
#[inline]
pub(super) fn first_compact_dirty_in_spans(
    instances: &[Instance],
    dirty_spans: &[(Range<usize>, SpanImageScan)],
    wide_skipped: &[Range<u32>],
) -> Option<usize> {
    dirty_spans.iter().find_map(|(span, _)| {
        (compact_glyph::span_overlaps_ranges(wide_skipped, span)
            || instances[span.clone()]
                .iter()
                .any(compact_glyph::affects_compact_plan))
        .then_some(span.start)
    })
}

/// Flushes `dirty_spans` to the wide instance buffer (skipping `new_skipped` compact runs
/// subject to hole coalescing) and repairs any previously skipped slots that left compact
/// (`prev_skipped \ new_skipped`), recording actual emitted wide writes in `wide_writes` when
/// `track` is `true`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn flush_wide_with_compact(
    promoted: &mut Vec<Instance>,
    instances: &[Instance],
    dirty_spans: &[(Range<usize>, SpanImageScan)],
    prev_skipped: &[Range<u32>],
    new_skipped: &[Range<u32>],
    flushed_ranges: &mut Vec<Range<usize>>,
    can_keep_prefix: bool,
    first_dirty: usize,
    max_hole: usize,
    track: bool,
    wide_writes: &mut WideWriteStats,
    mut write_wide: impl FnMut(u64, &[u8]),
) {
    let mut emit = |off: u64, bytes: &[u8]| {
        if track {
            wide_writes.observe(bytes);
        }
        write_wide(off, bytes);
    };
    for (span, scan) in dirty_spans {
        if new_skipped.is_empty() || compact_glyph::should_coalesce_wide_span(span, new_skipped) {
            image_fast::write_promoted_with_scan(
                promoted,
                span.start,
                &instances[span.clone()],
                *scan,
                &mut emit,
            );
        } else {
            for_each_excluding_coalesced(span.clone(), new_skipped, max_hole, |sub| {
                let sub_scan = if sub == *span {
                    *scan
                } else if matches!(scan, SpanImageScan::ProvenNone) {
                    SpanImageScan::ProvenNone
                } else {
                    SpanImageScan::Unknown
                };
                image_fast::write_promoted_with_scan(
                    promoted,
                    sub.start,
                    &instances[sub],
                    sub_scan,
                    &mut emit,
                );
            });
        }
    }
    if !prev_skipped.is_empty() {
        let keep = if can_keep_prefix && first_dirty > 0 && !new_skipped.is_empty() {
            let c = prev_skipped
                .partition_point(|r| (r.end as usize) < first_dirty)
                .min(new_skipped.len());
            if prev_skipped[..c] == new_skipped[..c] {
                c
            } else {
                0
            }
        } else {
            0
        };
        let (prev_tail, new_tail) = (&prev_skipped[keep..], &new_skipped[keep..]);
        if !prev_tail.is_empty() {
            let floor = prev_tail[0].start as usize;
            flushed_ranges.clear();
            flushed_ranges.extend(
                dirty_spans
                    .iter()
                    .filter(|(r, _)| r.end > floor)
                    .map(|(r, _)| r.clone()),
            );
            compact_glyph::for_each_repair_range(
                prev_tail,
                new_tail,
                flushed_ranges,
                instances.len(),
                |repair| {
                    image_fast::write_promoted_with(
                        promoted,
                        repair.start,
                        &instances[repair],
                        &mut emit,
                    );
                },
            );
        }
    }
    flushed_ranges.clear();
}

impl Renderer {
    /// Whether `self.compact_glyphs` is already synchronized with `instances` for `allow_compact`
    /// when `dirty_spans` is empty and the instance count is unchanged.
    #[inline]
    pub(super) fn compact_synced_for(&self, allow_compact: bool) -> bool {
        let effective = allow_compact && self.compact_glyphs_allowed();
        let effective_lcd = effective && self.compact_lcd_wanted();
        match &self.compact_glyphs {
            CompactGlyphState::Active(cg) => {
                cg.sync.is_synced()
                    && if effective {
                        cg.plan
                            .matches_sync_basis(effective_lcd, cg.can_draw_lcd(self.format))
                    } else {
                        cg.plan.is_empty() && cg.wide_skipped.is_empty()
                    }
            }
            #[cfg(not(target_arch = "wasm32"))]
            CompactGlyphState::Building(_) => !effective,
            #[cfg(not(target_arch = "wasm32"))]
            CompactGlyphState::ActiveBuilding { gpu, .. } => {
                !effective && gpu.plan.is_empty() && gpu.wide_skipped.is_empty()
            }
            CompactGlyphState::Inactive(scratch) => {
                !effective || scratch.matches_sync_basis(effective_lcd, false)
            }
            CompactGlyphState::Unsupported => true,
        }
    }

    /// Flushes `dirty_spans` directly to wide `self.instances` when compact glyph sync is bypassed.
    pub(super) fn flush_wide_dirty_spans(
        &mut self,
        staging: &Staging,
        instances: &[Instance],
        dirty_spans: &[(Range<usize>, SpanImageScan)],
        track_pack: bool,
        wide_writes: &mut WideWriteStats,
    ) {
        if dirty_spans.is_empty() {
            return;
        }
        let inst_buf = self.instances.buffer();
        let mut batch = staging.write_batch();
        for (span, scan) in dirty_spans {
            image_fast::write_promoted_with_scan(
                &mut self.uploads.promoted,
                span.start,
                &instances[span.clone()],
                *scan,
                |off, bytes| stage_wide(&mut batch, inst_buf, wide_writes, track_pack, off, bytes),
            );
        }
    }

    /// Plans and uploads the `24 B` compact gray-glyph delta, flushes `dirty_spans` to wide
    /// `self.instances` excluding newly compacted runs, repairs any previously skipped slots that
    /// left compact (`prev_wide_skipped \ new_compact_runs`), and updates `wide_skipped`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_compact_and_flush_wide(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        instances: &[Instance],
        dirty_spans: &[(Range<usize>, SpanImageScan)],
        allow_compact: bool,
        first_dirty: usize,
        track_pack: bool,
        wide_writes: &mut WideWriteStats,
    ) -> (u64, u64) {
        let outcome =
            self.prepare_compact_glyphs(device, staging, instances, allow_compact, first_dirty);

        let (mut prev_skipped, mut new_skipped, mut flushed_ranges) =
            if let Some(cg) = self.compact_glyphs.active_mut() {
                (
                    std::mem::take(&mut cg.wide_skipped),
                    std::mem::take(&mut cg.new_skipped_scratch),
                    std::mem::take(&mut cg.flushed_ranges_scratch),
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new())
            };

        new_skipped.clear();
        if let Some(cg) = self.compact_glyphs.active()
            && !cg.plan.is_empty()
            && cg.sync.is_synced()
        {
            new_skipped.reserve(cg.plan.runs.len());
            for r in &cg.plan.runs {
                new_skipped.push(r.wide_range());
            }
        }

        {
            let inst_buf = self.instances.buffer();
            let promoted = &mut self.uploads.promoted;
            let mut batch = staging.write_batch();
            flush_wide_with_compact(
                promoted,
                instances,
                dirty_spans,
                &prev_skipped,
                &new_skipped,
                &mut flushed_ranges,
                outcome.deferred_event.is_none(),
                first_dirty,
                WIDE_HOLE_COALESCE_MAX,
                track_pack,
                wide_writes,
                |off, bytes| batch.write_buffer(inst_buf, off, bytes),
            );
        }

        if let Some(event) = outcome.deferred_event {
            self.apply_compact_lifecycle_deferred(event);
        } else if let Some(cg) = self.compact_glyphs.active_mut() {
            prev_skipped.clear();
            cg.wide_skipped = new_skipped;
            cg.new_skipped_scratch = prev_skipped;
            cg.flushed_ranges_scratch = flushed_ranges;
            cg.sync_gauge();
        }

        (outcome.uploaded_glyphs, outcome.uploaded_style_bytes)
    }
}
