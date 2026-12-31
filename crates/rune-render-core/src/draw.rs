use super::*;

#[cfg(any(feature = "uber-shaders", test))]
mod chunks;
pub mod classify;
pub mod compact_glyph;
mod culled;
#[cfg(not(any(feature = "uber-shaders", test)))]
pub(crate) mod flat_shadows;
mod frame;
pub mod glyph_pack;
pub mod ground;
mod plain;
pub mod replay;
pub mod runs;
mod tracked;

pub use tracked::{ExternalSubmitGuard, TrackedEncoder};

pub(crate) use culled::{emit_culled_wide_runs, for_each_range_overlap, range_overlaps_runs};
#[cfg(any(not(feature = "uber-shaders"), test))]
pub(crate) use culled::FAST_SHAPE_VERTICES;
#[cfg(any(feature = "partial-damage", test))]
pub(crate) use culled::{frame_vertex_count, with_culled_runs};

pub use compact_glyph::{
    COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphRun,
    CompactGlyphStyle, MIN_COMPACT_GLYPH_RUN,
};

// Kept in parent `draw` module so `compact_glyph.rs` and all its submodules stay `#![forbid(unsafe_code)]`.
crate::pod::impl_pod_zeroable!(CompactGlyphInstance { rect: [f32; 4], uv_origin: [u16; 2], style_index: u32 });
crate::pod::impl_pod_zeroable!(CompactGlyphStyle { fill: [f32; 4], clip: [f32; 4], fade: [u32; 4], gamma_and_pad: [f32; 4] });
pub use glyph_pack::GlyphPackRecorder;
pub use glyph_pack::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES,
    GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket, GlyphPackRejectReasons,
    GlyphPackStats, LogicalGlyphStats, WIDE_INSTANCE_BYTES, classify_logical_instances,
};
pub use runs::{
    RunKind, RunPipeline, SpanRunPolicy, can_use_pinned, emit_span_draws, has_draw_pinned,
    is_fast_rect, is_opaque_flat_rect, pinned_mask,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use runs::{
    LARGE_IMAGE_MIN_AREA, MAX_IMAGE_SPAN_RUNS, MAX_RUNS, MIN_OPAQUE_RECT_RUN, MIN_RUN,
    MIN_TRIANGLE_PINNED_RUN, coalesced_pipeline_runs, is_fast_image, pipeline_runs,
};

/// Selects the bounding-box source for draw-time disjoint run hoisting, preferring compact
/// precomputed [`runs::RunBound`]s whenever valid for `kinds_len` (including under
/// `Baseline::Shadow`) and falling back to exact shadow `Instance`s otherwise.
#[inline]
pub(crate) fn select_hoist_bounds<'a>(
    uploads: &'a upload::Uploads,
    kinds_len: usize,
    shadow_all: Option<&'a [Instance]>,
) -> runs::BoundsSource<'a> {
    if uploads.run_bounds_valid_for(kinds_len) {
        runs::BoundsSource::RunBounds(&uploads.run_bounds)
    } else if let Some(insts) = shadow_all {
        runs::BoundsSource::Instances(insts)
    } else {
        runs::BoundsSource::Unavailable
    }
}

impl Renderer {
    /// Draws uploaded instances `range` into a pass whose target has `format` (the renderer's
    /// own, or one added with `add_format`). Call `encode_layers` before opening the pass.
    /// Scopes are atomic: list/range boundaries must not bisect a layer.
    pub fn draw_range(&self, pass: &mut rune_gpu::RenderPass<'_>, format: rune_gpu::TextureFormat, range: std::ops::Range<u32>) {
        if range.is_empty() && range.end != self.count { return; }
        self.submit_uploads();
        self.validate_layer_range(&range);
        let mut active = ActivePass::borrowed(pass);
        self.draw_layer_range(&mut active, format, range, None, &mut |_, _| {});
    }

    /// `draw_range` that stops at each effect slot (`El::effect`) in `range` and calls `hook`
    /// there, in painter order. Effects inside an isolated layer are reached through
    /// `encode_layers_with`, which draws that layer's pass; scopes nest as in `draw_range`.
    /// Because `pass` is already open, `EffectSite::backdrop` is `None`; use `draw_with`,
    /// `draw_over_with`, `draw_with_backdrop`, `draw_over_with_backdrop`,
    /// `draw_with_backdrop_load`, or `draw_target_range_with` when slots request a backdrop copy.
    pub fn draw_range_with(&self, pass: &mut rune_gpu::RenderPass<'_>, format: rune_gpu::TextureFormat, range: std::ops::Range<u32>, hook: &mut EffectHook<'_>) {
        if range.is_empty() && range.end != self.count { return; }
        self.submit_uploads();
        self.validate_layer_range(&range);
        let mut active = ActivePass::borrowed(pass);
        self.draw_layer_range(&mut active, format, range, None, &mut |phase, site| {
            if let EffectPhase::Draw(pass) = phase { hook(pass, site); }
        });
    }

    pub fn draw_instances(&self, pass: &mut rune_gpu::RenderPass<'_>, format: rune_gpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, cull_end: u32) {
        let mut active = ActivePass::borrowed(pass);
        self.draw_instances_inner(&mut active, format, range, target, cull_end, false, None);
    }

    pub(super) fn draw_instances_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        cull_end: u32,
        unscaled_viewport: bool,
        visible_runs: Option<&[std::ops::Range<u32>]>,
    ) {
        if range.is_empty() {
            return;
        }
        #[cfg(any(feature = "uber-shaders", test))]
        if target.is_none() && self.uploads.is_chunk_mode_active() {
            self.draw_chunks_inner(pass, format, range, unscaled_viewport);
            return;
        }
        let spatial_active = self.uploads.has_active_spatial_nodes();
        let sp_blocks = self.uploads.spatial_fast_path_blocks();
        let cull_active = self.layer_blend(target) != Blend::PlusLighter
            && !self.layer_has_shader(target)
            && !spatial_active
            && !self.uploads.occlusion.is_empty();
        let frame_pipeline = self.draw_pipeline(format, target);
        let lcd_pipeline = self.lcd.uber();
        let lcd_atlas_pipeline = self.lcd.atlas();
        #[cfg(feature = "frame-profile")]
        let lcd_atlas_pipeline = lcd_atlas_pipeline.filter(|_| pinned_forced() != Some(false));
        let is_lcd_pass = lcd_pipeline.is_some_and(|lcd| std::ptr::eq(frame_pipeline, lcd));
        // Pinned pipelines draw runs of one kind (`variant::PINNED`) in paint order on plain
        // `SourceOver` passes matching `self.format` (window and SDR layers) and window LCD passes
        // (never additive layers or extra formats). Non-LCD runs emit `DualOut(c, vec4(c.a))` under
        // `DUAL_ENTRY`; only `RunKind::LcdGlyph` and unrecognised kinds route to `self.lcd`.
        let pinned_enabled = can_use_pinned(
            std::ptr::eq(frame_pipeline, &self.pipeline),
            is_lcd_pass,
            target.is_none(),
            format == self.format,
        );
        let prefer_warp_pinned = pinned_enabled && self.avoid_warp_uber_for_spatial();
        let avoid_warp_uber = prefer_warp_pinned && self.warp_frame_has_spatial();
        #[cfg(any(feature = "uber-shaders", test))]
        let base_pipeline = if avoid_warp_uber {
            self.warp_classic_general_for(format).unwrap_or(&self.pipeline)
        } else {
            &self.pipeline
        };
        let (origin, _) = self.target_frame(target);
        let opaque_safe = unscaled_viewport
            && origin[0].is_finite()
            && origin[1].is_finite()
            && origin[0].fract() == 0.0
            && origin[1].fract() == 0.0;
        let shadow_all = self.uploads.effective_shadow_instances();
        let pinned = self.pinned.as_deref().and_then(|p| {
            let mut ready = pinned_mask(p);
            if !opaque_safe || (sp_blocks.0 && shadow_all.is_none()) {
                ready[variant::PINNED_SLOT_RECT_OPAQUE] = false;
            }
            // Core-and-rim fast shaders place their interior core in prepared `g.viewport` pixels,
            // so mask them off whenever the hardware viewport is scaled or offset.
            if !unscaled_viewport {
                ready[variant::PINNED_SLOT_RECT] = false;
                ready[variant::PINNED_SLOT_GRADIENT] = false;
            }
            if !unscaled_viewport || (sp_blocks.1 && shadow_all.is_none()) {
                ready[variant::PINNED_SLOT_RECT_FAST] = false;
            }
            if !unscaled_viewport || (sp_blocks.2 && shadow_all.is_none()) {
                ready[variant::PINNED_SLOT_IMAGE_FAST] = false;
            }
            (pinned_enabled && has_draw_pinned(ready)).then_some((p, ready))
        });
        // Frame-profile builds: `RUNE_PINNED=off` draws every span with the general shader, `all` splits every span
        // whatever its runs; the screen comparison runs both against the general build.
        #[cfg(feature = "frame-profile")]
        let pinned = pinned.filter(|_| pinned_forced() != Some(false));
        let pinned_slice = pinned.map(|(p, _)| p);
        let pinned_ready = pinned.map(|(_, ready)| ready);
        let warp_force_split = variant::lcd::should_force_split_warp(
            prefer_warp_pinned,
            avoid_warp_uber,
            pinned_ready.is_some(),
        );
        #[cfg(not(feature = "frame-profile"))]
        let force_split = warp_force_split;
        #[cfg(feature = "frame-profile")]
        let force_split = pinned_forced() == Some(true) || warp_force_split;
        let mut local_glyph_pack = self.uploads.glyph_pack.is_enabled().then(GlyphPackStats::new);
        let shadow_instances = local_glyph_pack.is_some().then_some(shadow_all).flatten();
        #[cfg(any(test, feature = "test-hooks"))]
        let hoist_toggle = self.uploads.hoist_disjoint_runs;
        #[cfg(not(any(test, feature = "test-hooks")))]
        let hoist_toggle = true;
        let hoist_bounds = if hoist_toggle
            && !spatial_active
            && !avoid_warp_uber
            && target.is_none()
            && self.layer_blend(target) != Blend::PlusLighter
            && !self.layer_has_shader(target)
        {
            select_hoist_bounds(&self.uploads, self.kinds.len(), shadow_all)
        } else {
            runs::BoundsSource::Unavailable
        };
        let hoist_active = visible_runs.is_none() && !matches!(hoist_bounds, runs::BoundsSource::Unavailable);
        let eligible_window_pass = pinned_enabled && target.is_none() && self.vertex_entry == "vs";
        let compact_gpu = self.compact_glyphs.active();
        let compact_active = compact_gpu.filter(|cg| {
            target.is_none()
                && self.vertex_entry == "vs"
                && self.layer_blend(target) != Blend::PlusLighter
                && !cg.plan.is_empty()
                && cg.sync.is_synced()
                && cg.pipeline_for(format).is_some()
                && (!cg.plan.has_lcd_runs()
                    || (is_lcd_pass && cg.lcd_pipeline_for(format).is_some())
                    || (!is_lcd_pass && cg.lcd_gray_pipeline_for(format).is_some()))
        });
        let compact_runs = compact_active.map_or(&[][..], |cg| &cg.plan.runs[..]);
        let wide_skipped_guard: &[std::ops::Range<u32>] = match (compact_active, compact_gpu) {
            (None, Some(cg)) if target.is_none() && !cg.wide_skipped.is_empty() => {
                debug_assert!(
                    false,
                    "compact glyph pipeline unavailable for root format {format:?} while wide_skipped is non-empty",
                );
                &cg.wide_skipped
            }
            (None, None) if target.is_none() && !self.uploads.orphaned_wide_skipped.is_empty() => {
                &self.uploads.orphaned_wide_skipped
            }
            _ => &[],
        };
        let renderer_id = self.layers.descriptor_commit.renderer_id();
        let wide_buf_addr = std::ptr::from_ref(self.instances.buffer()).addr();
        let (raw_pass, state) = pass.pass_and_state();
        let mut local_draws: u32 = 0;
        let start = self.image_batches.partition_point(|(batch, _)| batch.end <= range.start);
        for (batch, bind_kind) in self.image_batches[start..].iter().take_while(|(batch, _)| batch.start < range.end) {
            let span = batch.start.max(range.start)..batch.end.min(range.end);
            if visible_runs.is_some_and(|vr| !range_overlaps_runs(span.clone(), vr)) {
                continue;
            }
            let expected_page = match *bind_kind {
                BatchBind::Image(_) => 0,
                BatchBind::Glyph(page) => (page + 1) as u32,
            };
            let bind = match (*bind_kind, target) {
                (BatchBind::Image(page), Some(index)) => self.layers.target_image_bind(index, page),
                (BatchBind::Image(page), None) => self.images.get(page).and_then(Option::as_ref).map_or(&self.bind_group, |(_, b)| b),
                (BatchBind::Glyph(page), Some(index)) => {
                    let (page_bind, base) = self.layers.target_glyph_bind(index, page);
                    let Some(b) = runs::resolve_glyph_bind(page_bind, base, runs::span_has_glyph(&self.kinds, span.clone()), page) else { continue };
                    b
                }
                (BatchBind::Glyph(page), None) => {
                    let Some(b) = runs::resolve_glyph_bind(self.atlas_pages.get(page).map(|(_, b)| b), &self.bind_group, runs::span_has_glyph(&self.kinds, span.clone()), page) else { continue };
                    b
                }
            };
            let mut draw_vis = |vis: std::ops::Range<u32>| {
                if vis.is_empty() { return; }
                if state.set_group0(renderer_id, std::ptr::from_ref(bind).addr()) {
                    raw_pass.set_bind_group(0, bind, &[]);
                    if let Some(stats) = &mut local_glyph_pack {
                        stats.bind_group_binds += 1;
                    }
                }
                let span_len = vis.end - vis.start;
                let mut is_split = false;
                let mut coalescer = runs::hoist::ContiguousDrawCoalescer::new();
                let mut emit_gpu = |payload: runs::ScheduledDrawPayload,
                                    resolved_pipeline: Option<&rune_gpu::RenderPipeline>,
                                    local_glyph_pack: &mut Option<GlyphPackStats>| match payload {
                    runs::ScheduledDrawPayload::Wide { start, end, slot } => {
                        let run = start..end;
                        #[cfg(not(any(feature = "uber-shaders", test)))]
                        {
                            let _ = (slot, pinned_slice, resolved_pipeline);
                            flat_shadows::draw_wide_flat_run(
                                raw_pass,
                                state,
                                frame_pipeline,
                                renderer_id,
                                wide_buf_addr,
                                &self.instances,
                                &self.kinds,
                                self.compact_glyphs.flat_shadows(),
                                run,
                                local_glyph_pack.as_mut(),
                                &mut local_draws,
                            );
                        }
                        #[cfg(any(feature = "uber-shaders", test))]
                        {
                            if state.set_vertex(renderer_id, wide_buf_addr) {
                                raw_pass.set_vertex_buffer(0, self.instances.slice(..));
                                if let Some(stats) = local_glyph_pack.as_mut() {
                                    stats.vertex_buffer_binds += 1;
                                }
                            }
                            let pipeline = match resolved_pipeline {
                                Some(pipeline) => pipeline,
                                None => culled::resolve_flat_wide_pipeline(
                                    self,
                                    base_pipeline,
                                    frame_pipeline,
                                    lcd_pipeline,
                                    lcd_atlas_pipeline,
                                    pinned_slice,
                                    shadow_all,
                                    sp_blocks,
                                    is_lcd_pass,
                                    avoid_warp_uber,
                                    &run,
                                    slot,
                                ),
                            };
                            if set_pipeline_preserving_style_block(state, renderer_id, std::ptr::from_ref(pipeline).addr()) {
                                raw_pass.set_pipeline(pipeline);
                                if let Some(stats) = local_glyph_pack.as_mut() {
                                    stats.pipeline_binds += 1;
                                }
                            }
                            local_draws = local_draws.saturating_add(1);
                            raw_pass.draw(0..culled::wide_vertex_count(&self.uber, pinned_slice, pipeline), run);
                        }
                    }
                    runs::ScheduledDrawPayload::Compact {
                        compact_start, compact_end, style_block, is_lcd, unfaded, ..
                    } => {
                        let Some(cg) = compact_active else { return };
                        let compact_pipe = if is_lcd {
                            if is_lcd_pass { cg.lcd_pipeline_for_run(format, unfaded) } else { cg.lcd_gray_pipeline_for(format) }
                        } else {
                            cg.pipeline_for_run(format, unfaded)
                        };
                        let Some(compact_pipe) = compact_pipe else { return };
                        if set_pipeline_preserving_style_block(state, renderer_id, std::ptr::from_ref(compact_pipe).addr()) {
                            raw_pass.set_pipeline(compact_pipe);
                            if let Some(stats) = local_glyph_pack.as_mut() {
                                stats.pipeline_binds += 1;
                            }
                        }
                        let compact_buf_addr = std::ptr::from_ref(cg.vertex_buffer.buffer()).addr();
                        if state.set_vertex(renderer_id, compact_buf_addr) {
                            raw_pass.set_vertex_buffer(0, cg.vertex_buffer.slice(..));
                            if let Some(stats) = local_glyph_pack.as_mut() {
                                stats.vertex_buffer_binds += 1;
                            }
                        }
                        let style_bg_addr = std::ptr::from_ref(&cg.style_bind_group).addr();
                        if state.set_style_block(renderer_id, style_bg_addr, style_block) {
                            raw_pass.set_bind_group(1, &cg.style_bind_group, &[cg.dynamic_offset(style_block)]);
                            if let Some(stats) = local_glyph_pack.as_mut() {
                                stats.bind_group_binds += 1;
                            }
                        }
                        local_draws = local_draws.saturating_add(1);
                        raw_pass.draw(0..4, compact_start..compact_end);
                    }
                };
                let mut emit_scheduled = |payload: runs::ScheduledDrawPayload, resolved_pipeline: Option<&rune_gpu::RenderPipeline>| {
                    if let Some(stats) = &mut local_glyph_pack {
                        match payload {
                            runs::ScheduledDrawPayload::Wide { start, end, slot } => {
                                if let Some(instances) = shadow_instances {
                                    stats.record_emitted_draw(instances, start..end, slot, eligible_window_pass, expected_page);
                                } else {
                                    stats.record_shadow_absent_draw(&self.kinds, start..end);
                                }
                            }
                            runs::ScheduledDrawPayload::Compact { wide_start, wide_end, compact_start, compact_end, is_lcd, .. } => {
                                stats.compact_drawn_runs += 1;
                                stats.compact_drawn_glyphs += u64::from(compact_end - compact_start);
                                if let Some(instances) = shadow_instances {
                                    let telemetry_slot = if is_lcd && is_lcd_pass { RunPipeline::Lcd } else { RunPipeline::PinnedGlyphAtlas };
                                    stats.record_emitted_draw(instances, wide_start..wide_end, telemetry_slot, eligible_window_pass, expected_page);
                                } else {
                                    stats.record_shadow_absent_draw(&self.kinds, wide_start..wide_end);
                                }
                            }
                        }
                    }
                    if resolved_pipeline.is_some() || visible_runs.is_some() {
                        if let Some(ready) = coalescer.finish() {
                            emit_gpu(ready, None, &mut local_glyph_pack);
                        }
                        emit_gpu(payload, resolved_pipeline, &mut local_glyph_pack);
                    } else if let Some(ready) = coalescer.push(payload) {
                        emit_gpu(ready, None, &mut local_glyph_pack);
                    }
                };
                let mut scheduler = runs::DisjointHoistScheduler::new();
                let has_lcd_atlas = lcd_atlas_pipeline.is_some();
                let mut resolve_scheduled = |payload: runs::ScheduledDrawPayload| match payload {
                    runs::ScheduledDrawPayload::Wide { start, end, slot } => {
                        let key = runs::HoistKey::for_wide_run(
                            slot,
                            &self.kinds,
                            start..end,
                            has_lcd_atlas,
                        );
                        let bounds = key.and_then(|_| hoist_bounds.range_bounds(start..end));
                        runs::ScheduledDraw::new(payload, key, bounds)
                    }
                    runs::ScheduledDrawPayload::Compact {
                        wide_start,
                        wide_end,
                        is_lcd,
                        unfaded,
                        ..
                    } => {
                        let key = Some(runs::HoistKey::for_compact(is_lcd, is_lcd_pass, unfaded));
                        let bounds = hoist_bounds.range_bounds(wide_start..wide_end);
                        runs::ScheduledDraw::new(payload, key, bounds)
                    }
                };
                compact_glyph::for_each_draw_segment(vis, compact_runs, |seg| match seg {
                    compact_glyph::DrawSegment::Wide(sub) => {
                        if visible_runs.is_some_and(|vr| !range_overlaps_runs(sub.clone(), vr)) {
                            return;
                        }
                        compact_glyph::for_each_excluding(sub.start as usize..sub.end as usize, wide_skipped_guard, |safe| {
                            let safe_sub = safe.start as u32..safe.end as u32;
                            if visible_runs.is_some_and(|vr| !range_overlaps_runs(safe_sub.clone(), vr)) {
                                return;
                            }
                            // A span whose pipelines alternate (a chip behind each token, a terminal's cell backgrounds
                            // between its glyphs) draws in one call with `frame_pipeline`: a draw and a pipeline switch
                            // per run cost more than the smaller shader saves.
                            let wide_split = emit_culled_wide_runs(
                                &self.kinds,
                                safe_sub,
                                pinned_ready,
                                is_lcd_pass,
                                force_split,
                                self.span_run_policy,
                                visible_runs,
                                |full_run, slot| {
                                    #[cfg(any(feature = "uber-shaders", test))]
                                    {
                                        visible_runs.map(|_| {
                                            culled::resolve_flat_wide_pipeline(
                                                self,
                                                base_pipeline,
                                                frame_pipeline,
                                                lcd_pipeline,
                                                lcd_atlas_pipeline,
                                                pinned_slice,
                                                shadow_all,
                                                sp_blocks,
                                                is_lcd_pass,
                                                avoid_warp_uber,
                                                full_run,
                                                slot,
                                            )
                                        })
                                    }
                                    #[cfg(not(any(feature = "uber-shaders", test)))]
                                    {
                                        let _ = (full_run, slot);
                                        None::<&rune_gpu::RenderPipeline>
                                    }
                                },
                                |run, slot, resolved_pipeline| {
                                    let payload = runs::ScheduledDrawPayload::Wide { start: run.start, end: run.end, slot };
                                    if hoist_active {
                                        scheduler.push_lazy(payload, &mut resolve_scheduled, &mut |p| emit_scheduled(p, None));
                                    } else {
                                        emit_scheduled(payload, resolved_pipeline);
                                    }
                                },
                            );
                            is_split |= wide_split;
                        });
                    }
                    compact_glyph::DrawSegment::Compact { wide, compact, style_block, is_lcd, unfaded } => {
                        let Some(cg) = compact_active else { return };
                        if visible_runs.is_some_and(|vr| !range_overlaps_runs(wide.clone(), vr)) {
                            return;
                        }
                        is_split = true;
                        let unfaded = self.uploads.resolve_compact_unfaded(unfaded, sp_blocks.1, &cg.plan, compact.clone());
                        let mut push_compact = |sub_wide: std::ops::Range<u32>, sub_compact: std::ops::Range<u32>| {
                            let payload = runs::ScheduledDrawPayload::Compact {
                                wide_start: sub_wide.start,
                                wide_end: sub_wide.end,
                                compact_start: sub_compact.start,
                                compact_end: sub_compact.end,
                                style_block,
                                is_lcd,
                                unfaded,
                            };
                            if hoist_active {
                                scheduler.push_lazy(payload, &mut resolve_scheduled, &mut |p| emit_scheduled(p, None));
                            } else {
                                emit_scheduled(payload, None);
                            }
                        };
                        match visible_runs {
                            None => push_compact(wide, compact),
                            Some(vr) => {
                                let (wide_start, compact_start) = (wide.start, compact.start);
                                for_each_range_overlap(wide, vr, |sub_wide| {
                                    let c0 = compact_start + (sub_wide.start - wide_start);
                                    let c1 = c0 + (sub_wide.end - sub_wide.start);
                                    push_compact(sub_wide, c0..c1);
                                });
                            }
                        }
                    }
                });
                if hoist_active {
                    scheduler.finish_lazy(&mut |p| emit_scheduled(p, None));
                }
                if let Some(ready) = coalescer.finish() {
                    emit_gpu(ready, None, &mut local_glyph_pack);
                }
                if let Some(stats) = &mut local_glyph_pack
                    && span_len > 0
                {
                    if is_split {
                        stats.split_spans += 1;
                    } else {
                        stats.unsplit_spans += 1;
                    }
                }
                #[cfg(feature = "frame-profile")]
                PINNED_DRAWN[usize::from(is_split)].fetch_add(u64::from(span_len), std::sync::atomic::Ordering::Relaxed);
            };
            if cull_active {
                self.uploads.occlusion.for_each_visible(span, cull_end, draw_vis);
            } else {
                draw_vis(span);
            }
        }
        self.frame_draw_counters.add_draws(local_draws);
        if let Some(stats) = local_glyph_pack
            && stats.emitted_draws > 0
        {
            self.uploads.glyph_pack.merge(&stats);
            #[cfg(feature = "frame-profile")]
            super::record_glyph_pack_report(&stats);
        }
    }

    /// Enables or disables emitted-draw and upload telemetry for the compact gray-glyph
    /// (`128 B → 24 B`) measurement gate. Off by default in ordinary builds (zero per-glyph work).
    pub fn set_glyph_pack_telemetry(&self, enabled: bool) {
        self.uploads.glyph_pack.set_enabled(enabled);
    }

    /// Whether compact gray-glyph telemetry is currently enabled on this renderer.
    pub fn glyph_pack_telemetry_enabled(&self) -> bool { self.uploads.glyph_pack.is_enabled() }

    /// Returns a snapshot of accumulated compact gray-glyph telemetry without resetting counters.
    pub fn glyph_pack_stats(&self) -> GlyphPackStats { self.uploads.glyph_pack.snapshot() }

    /// Returns accumulated compact gray-glyph telemetry and resets counters to zero.
    pub fn take_glyph_pack_stats(&self) -> GlyphPackStats { self.uploads.glyph_pack.take() }

    /// Resets accumulated compact gray-glyph telemetry counters without changing the enabled state.
    pub fn reset_glyph_pack_stats(&self) { self.uploads.glyph_pack.reset(); }

    /// The format of the target the renderer was built for (`draw_range` with this format).
    pub fn format(&self) -> rune_gpu::TextureFormat { self.format }

    /// True when colours are sRGB-encoded for blending: the target is a non-sRGB view and every
    /// pass, offscreen layers included, holds encoded premultiplied values. False means linear
    /// premultiplied values, encoded by the `*Srgb` target on write.
    pub fn srgb_blend(&self) -> bool { self.srgb_blend }

    /// Whether element-local TPDF dithering is enabled for gradients, soft shadows, and flagged
    /// isolated-layer composites on 8-bit render targets (`true` by default). Floating-point and
    /// 10-bit targets (such as `Rgba16Float` and `Rgb10a2Unorm`) never dither.
    #[inline]
    pub fn dither(&self) -> bool { self.uploads.dither }

    /// Enables or disables element-local TPDF dithering on 8-bit render targets.
    pub fn set_dither(&mut self, enabled: bool) {
        if self.uploads.dither == enabled {
            return;
        }
        self.uploads.dither = enabled;
        self.uploads.dither_mask = None;
        self.invalidate_damage();
        let layer_fmt = self.layer_format();
        if crate::layers_core::policy::is_sdr_8bit(layer_fmt) {
            self.invalidate_layer_format(layer_fmt);
        }
    }

    /// Packed `Globals::pad.y` dither bitmask: bit 0 = main window target is 8-bit SDR,
    /// bit 1 = offscreen layer target is 8-bit SDR; `0` when dithering is disabled.
    #[doc(hidden)]
    #[inline]
    pub fn dither_mask(&self) -> u8 {
        if !self.uploads.dither {
            return 0;
        }
        let win = u8::from(crate::layers_core::policy::is_sdr_8bit(self.format));
        let lay = u8::from(crate::layers_core::policy::is_sdr_8bit(self.layer_format())) << 1;
        win | lay
    }

    /// Creates a `wgpu::CommandEncoder` wrapped in a [`TrackedEncoder`] RAII guard scoped to this
    /// renderer's descriptor-commit registry, avoiding per-frame descriptor and staging-retirement
    /// completion callbacks while guaranteeing deterministic settlement on submit or `Drop`.
    #[inline]
    pub fn create_command_encoder(
        &self,
        device: &rune_gpu::Device,
        desc: &rune_gpu::CommandEncoderDescriptor<'_>,
    ) -> TrackedEncoder {
        self.track_command_encoder(device.create_command_encoder(desc))
    }

    /// Wraps an already-created `wgpu::CommandEncoder` in a [`TrackedEncoder`] scoped to this
    /// renderer's descriptor-commit registry so independent `wgpu::Instance`s never share keys.
    #[inline]
    pub fn track_command_encoder(&self, encoder: rune_gpu::CommandEncoder) -> TrackedEncoder {
        TrackedEncoder::from_encoder_for(encoder, self.layers.descriptor_commit.tracked_table())
    }

    /// Submits a [`TrackedEncoder`] created via [`Self::create_command_encoder`] or
    /// [`Self::track_command_encoder`], settling deferred retirements and parked descriptor batches
    /// synchronously after `Queue::submit` or dropping them unconfirmed on unwind.
    pub fn submit_tracked(
        &self,
        queue: &rune_gpu::Queue,
        mut tracked: TrackedEncoder,
    ) -> rune_gpu::SubmissionIndex {
        self.before_submit(tracked.encoder_mut());
        let encoder = tracked.take();
        #[cfg(feature = "media")]
        let index = if let Some(s) = &self.surfaces {
            s.submit(queue, encoder)
        } else if let Some(importer) = &self.surface_importer {
            importer.submit(queue, encoder)
        } else {
            queue.submit([encoder.finish()])
        };
        #[cfg(not(feature = "media"))]
        let index = queue.submit([encoder.finish()]);
        tracked.settle_submitted();
        self.first_frame_submitted.store(true, std::sync::atomic::Ordering::Release);
        self.uploads.pinned_budget_atlases.unpin_all();
        index
    }

    pub fn submit(&self, queue: &rune_gpu::Queue, encoder: rune_gpu::CommandEncoder) -> rune_gpu::SubmissionIndex {
        self.submit_tracked(queue, self.track_command_encoder(encoder))
    }

    /// Runs [`Self::before_submit`] on `encoder` and captures owned, `'static` post-submit
    /// settlement state without taking ownership of `encoder`, so multiple `Renderer` instances
    /// can share one caller-submitted [`rune_gpu::CommandEncoder`].
    ///
    /// Call [`ExternalSubmitGuard::settle_submitted`] strictly after queue submission succeeds, or
    /// drop the guard on submit error or unwind to unpin budgeted image atlas heads without
    /// confirming unsubmitted layer descriptors.
    pub fn prepare_external_submit(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
    ) -> ExternalSubmitGuard {
        self.before_submit(encoder);
        ExternalSubmitGuard::new(
            rune_staging::encoder_key(encoder),
            self.layers.descriptor_commit.tracked_table(),
            crate::layers_core::encode_tracker::EncoderKey::from_encoder(encoder),
            std::sync::Arc::clone(&self.first_frame_submitted),
            self.uploads.pinned_budget_atlases.take_guard(),
        )
    }

    /// Whether `submit` is `queue.submit` after `before_submit` and nothing more: no native video
    /// surface waits on the frame's submission, so another thread may make it.
    #[cfg(any(target_os = "macos", target_os = "android"))]
    pub fn submits_plainly(&self) -> bool {
        #[cfg(feature = "media")]
        {
            self.surfaces.as_ref().is_none_or(|s| s.draws_nothing())
                && self.surface_importer.as_ref().is_none_or(|i| !i.has_pending_submit())
        }
        #[cfg(not(feature = "media"))]
        { true }
    }

    /// Advances native-surface importer frame generation and records first-frame submission when
    /// a plain worker-thread submission bypasses [`Self::submit`].
    #[cfg(any(target_os = "macos", target_os = "android"))]
    pub fn note_plain_submit(&self) -> crate::PlainSubmitPinGuard {
        #[cfg(feature = "media")]
        if let Some(s) = &self.surfaces {
            s.note_frame_submitted();
        } else if let Some(importer) = &self.surface_importer {
            importer.note_frame_submitted();
        }
        self.first_frame_submitted.store(true, std::sync::atomic::Ordering::Release);
        self.uploads.pinned_budget_atlases.take_guard()
    }

}

/// Switches pipeline on `state` while preserving `bound_style_block` across compatible switches
/// within the same renderer (identical group-0 layout; WebGPU/DX12/Metal preserve bind group 1).
#[inline]
fn set_pipeline_preserving_style_block(
    state: &mut pass::PassRenderState,
    renderer_id: u64,
    pipeline_addr: usize,
) -> bool {
    let key = (renderer_id, pipeline_addr);
    if state.bound_pipeline == Some(key) {
        return false;
    }
    let same_renderer = state.bound_style_block.is_some_and(|(id, _, _)| id == renderer_id);
    state.bound_pipeline = Some(key);
    if !same_renderer {
        state.bound_style_block = None;
    }
    true
}
