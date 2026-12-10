use std::ops::Range;

use rune_staging::Staging;

use crate::upload::image_fast::{self, SpanImageScan};
use crate::{Instance, Renderer, draw};

impl Renderer {
    /// Whether `self.compact_glyphs` is already synchronized with `instances` for `allow_compact`
    /// when `dirty_spans` is empty and the instance count is unchanged.
    #[inline]
    pub(super) fn compact_synced_for(&self, allow_compact: bool) -> bool {
        let effective = allow_compact && self.compact_glyphs_allowed();
        match self.compact_glyphs.active() {
            None => true,
            Some(cg) => {
                cg.sync.is_synced()
                    && (effective || (cg.plan.is_empty() && cg.wide_skipped.is_empty()))
            }
        }
    }

    /// Plans and uploads the `24 B` compact gray-glyph delta, flushes `dirty_spans` to wide
    /// `self.instances` excluding newly compacted runs, repairs any previously skipped slots that
    /// left compact (`prev_wide_skipped \ new_compact_runs`), and updates `wide_skipped`.
    pub(super) fn sync_compact_and_flush_wide(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        instances: &[Instance],
        dirty_spans: &[(Range<usize>, SpanImageScan)],
        allow_compact: bool,
        first_dirty: usize,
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

        let inst_buf = self.instances.buffer();
        for (span, scan) in dirty_spans {
            if new_skipped.is_empty() {
                image_fast::write_promoted_classified(
                    inst_buf,
                    staging,
                    &mut self.uploads.promoted,
                    span.start,
                    &instances[span.clone()],
                    *scan,
                );
            } else {
                draw::compact_glyph::for_each_excluding(span.clone(), &new_skipped, |sub| {
                    let sub_scan = if sub == *span {
                        *scan
                    } else if matches!(scan, SpanImageScan::ProvenNone) {
                        SpanImageScan::ProvenNone
                    } else {
                        SpanImageScan::Unknown
                    };
                    image_fast::write_promoted_classified(
                        inst_buf,
                        staging,
                        &mut self.uploads.promoted,
                        sub.start,
                        &instances[sub],
                        sub_scan,
                    );
                });
            }
        }

        if !prev_skipped.is_empty() {
            flushed_ranges.clear();
            flushed_ranges.extend(dirty_spans.iter().map(|(r, _)| r.clone()));
            draw::compact_glyph::for_each_repair_range(
                &prev_skipped,
                &new_skipped,
                &flushed_ranges,
                instances.len(),
                |repair| {
                    image_fast::write_promoted(
                        inst_buf,
                        staging,
                        &mut self.uploads.promoted,
                        repair.start,
                        &instances[repair],
                    );
                },
            );
        }
        flushed_ranges.clear();

        if outcome.latch_unsupported {
            self.compact_glyphs = draw::compact_glyph::CompactGlyphState::Unsupported;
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
