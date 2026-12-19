//! Persistent chunk-arena draw dispatch for [`Renderer::draw_instances_inner`].
//!
//! Draws the ordered `ChunkArena::active_chunks` intersecting a logical `range: Range<u32>`
//! directly from `ChunkArena::buffer` using each chunk's cached [`RunKind`] and [`BatchBind`]
//! tables while reusing [`crate::pass::PassRenderState`] deduplication and pinned pipelines.

#![forbid(unsafe_code)]

use std::ops::Range;

use super::runs::{
    self, RunKind, RunPipeline, can_use_pinned, emit_span_draws, has_draw_pinned, pinned_mask,
};
use super::set_pipeline_preserving_style_block;
#[cfg(feature = "frame-profile")]
use crate::pinned_forced;
use crate::{ActivePass, BatchBind, Renderer, variant};

#[inline]
fn resolve_lcd<'a>(
    kinds: &[RunKind],
    run: &Range<u32>,
    lcd_atlas: Option<&'a rune_gpu::RenderPipeline>,
    lcd: Option<&'a rune_gpu::RenderPipeline>,
    frame: &'a rune_gpu::RenderPipeline,
) -> &'a rune_gpu::RenderPipeline {
    if let Some(atlas_pipe) = lcd_atlas
        && kinds
            .get(run.start as usize..run.end as usize)
            .is_some_and(|ks| !ks.is_empty() && ks.iter().all(|&k| k == RunKind::LcdGlyph))
    {
        atlas_pipe
    } else {
        lcd.unwrap_or(frame)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn resolve_wide_pipeline<'a>(
    base: &'a rune_gpu::RenderPipeline,
    frame: &'a rune_gpu::RenderPipeline,
    pinned: Option<&'a [Option<rune_gpu::RenderPipeline>]>,
    slot: RunPipeline,
    is_lcd_pass: bool,
    lcd: Option<&'a rune_gpu::RenderPipeline>,
    lcd_atlas: Option<&'a rune_gpu::RenderPipeline>,
    kinds: &[RunKind],
    run: &Range<u32>,
) -> &'a rune_gpu::RenderPipeline {
    let pick = |p: &'a [Option<rune_gpu::RenderPipeline>], idx: usize| {
        p.get(idx).and_then(Option::as_ref).unwrap_or(base)
    };
    match (pinned, slot) {
        (None, RunPipeline::General) if is_lcd_pass => base,
        (None, RunPipeline::Lcd) => resolve_lcd(kinds, run, lcd_atlas, lcd, frame),
        (None, _) => frame,
        (Some(p), RunPipeline::PinnedRect) => pick(p, variant::PINNED_SLOT_RECT),
        (Some(p), RunPipeline::PinnedRectFast) => pick(p, variant::PINNED_SLOT_RECT_FAST),
        (Some(p), RunPipeline::PinnedRectOpaque) => pick(p, variant::PINNED_SLOT_RECT_OPAQUE),
        (Some(p), RunPipeline::PinnedShadow) => pick(p, variant::PINNED_SLOT_SHADOW),
        (Some(p), RunPipeline::PinnedGlyph) => pick(p, variant::PINNED_SLOT_GLYPH),
        (Some(p), RunPipeline::PinnedGlyphAtlas) => pick(p, variant::PINNED_SLOT_GLYPH_ATLAS),
        (Some(p), RunPipeline::PinnedImage) => pick(p, variant::PINNED_SLOT_IMAGE),
        (Some(p), RunPipeline::PinnedImageFast) => pick(p, variant::PINNED_SLOT_IMAGE_FAST),
        (Some(p), RunPipeline::PinnedTriangle) => pick(p, variant::PINNED_SLOT_TRIANGLE),
        (Some(_), RunPipeline::General) => base,
        (Some(_), RunPipeline::Lcd) => resolve_lcd(kinds, run, lcd_atlas, lcd, frame),
    }
}

impl Renderer {
    pub(super) fn draw_chunks_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: Range<u32>,
        unscaled_viewport: bool,
    ) {
        let Some(arena) = self.uploads.chunks.as_deref() else {
            return;
        };
        let Some(chunk_buf) = arena.buffer.as_ref() else {
            return;
        };
        let sp_blocks = self.uploads.spatial_fast_path_blocks();
        let frame_pipeline = self.draw_pipeline(format, None);
        let lcd_pipeline = self.lcd.uber();
        let lcd_atlas_pipeline = self.lcd.atlas();
        #[cfg(feature = "frame-profile")]
        let lcd_atlas_pipeline = lcd_atlas_pipeline.filter(|_| pinned_forced() != Some(false));
        let is_lcd_pass = lcd_pipeline.is_some_and(|lcd| std::ptr::eq(frame_pipeline, lcd));
        let pinned_enabled = can_use_pinned(
            std::ptr::eq(frame_pipeline, &self.pipeline),
            is_lcd_pass,
            true,
            format == self.format,
        );
        let (origin, _) = self.target_frame(None);
        let opaque_safe = unscaled_viewport
            && origin[0].is_finite()
            && origin[1].is_finite()
            && origin[0].fract() == 0.0
            && origin[1].fract() == 0.0;
        let pinned = self.pinned.as_deref().and_then(|p| {
            let mut ready = pinned_mask(p);
            if !opaque_safe || sp_blocks.0 {
                ready[variant::PINNED_SLOT_RECT_OPAQUE] = false;
            }
            if sp_blocks.1 {
                ready[variant::PINNED_SLOT_RECT_FAST] = false;
            }
            if sp_blocks.2 {
                ready[variant::PINNED_SLOT_IMAGE_FAST] = false;
            }
            (pinned_enabled && has_draw_pinned(ready)).then_some((p, ready))
        });
        #[cfg(feature = "frame-profile")]
        let pinned = pinned.filter(|_| pinned_forced() != Some(false));
        let pinned_slice = pinned.map(|(p, _)| p);
        let pinned_ready = pinned.map(|(_, ready)| ready);
        #[cfg(not(feature = "frame-profile"))]
        let force_split = false;
        #[cfg(feature = "frame-profile")]
        let force_split = pinned_forced() == Some(true);
        let renderer_id = self.layers.descriptor_commit.renderer_id();
        let buf_addr = std::ptr::from_ref(chunk_buf.buffer()).addr();
        let (raw_pass, state) = pass.pass_and_state();
        let mut local_draws: u32 = 0;
        let first_chunk = arena
            .active_chunks
            .partition_point(|ac| ac.logical_start.saturating_add(ac.len) <= range.start);
        for ac in &arena.active_chunks[first_chunk..] {
            if ac.logical_start >= range.end {
                break;
            }
            let Some(slot) = arena.slots.get(&ac.chunk_id) else {
                continue;
            };
            let lo = range.start.max(ac.logical_start) - ac.logical_start;
            let hi = range.end.min(ac.logical_start + ac.len) - ac.logical_start;
            if lo >= hi {
                continue;
            }
            let first_batch = slot.batches.partition_point(|(b, _)| b.end <= lo);
            for (batch, bind_kind) in &slot.batches[first_batch..] {
                if batch.start >= hi {
                    break;
                }
                let span = batch.start.max(lo)..batch.end.min(hi);
                let bind = match *bind_kind {
                    BatchBind::Image(page) => self
                        .images
                        .get(page)
                        .and_then(Option::as_ref)
                        .map_or(&self.bind_group, |(_, b)| b),
                    BatchBind::Glyph(page) => {
                        let Some(b) = runs::resolve_glyph_bind(
                            self.atlas_pages.get(page).map(|(_, b)| b),
                            &self.bind_group,
                            runs::span_has_glyph(&slot.kinds, span.clone()),
                            page,
                        ) else {
                            continue;
                        };
                        b
                    }
                };
                if state.set_group0(renderer_id, std::ptr::from_ref(bind).addr()) {
                    raw_pass.set_bind_group(0, bind, &[]);
                }
                if state.set_vertex(renderer_id, buf_addr) {
                    raw_pass.set_vertex_buffer(0, chunk_buf.slice(..));
                }
                emit_span_draws(
                    &slot.kinds,
                    span,
                    pinned_ready,
                    is_lcd_pass,
                    force_split,
                    self.span_run_policy,
                    |run, pipe_slot| {
                        let pipeline = resolve_wide_pipeline(
                            &self.pipeline,
                            frame_pipeline,
                            pinned_slice,
                            pipe_slot,
                            is_lcd_pass,
                            lcd_pipeline,
                            lcd_atlas_pipeline,
                            &slot.kinds,
                            &run,
                        );
                        if set_pipeline_preserving_style_block(
                            state,
                            renderer_id,
                            std::ptr::from_ref(pipeline).addr(),
                        ) {
                            raw_pass.set_pipeline(pipeline);
                        }
                        local_draws = local_draws.saturating_add(1);
                        raw_pass.draw(0..4, (ac.offset + run.start)..(ac.offset + run.end));
                    },
                );
            }
        }
        self.frame_draw_counters.add_draws(local_draws);
    }
}
