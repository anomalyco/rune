use super::*;

pub mod classify;
pub mod compact_glyph;
pub mod glyph_pack;
pub mod ground;
pub mod runs;
mod tracked;

pub use tracked::TrackedEncoder;

pub use compact_glyph::{
    COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphRun,
    CompactGlyphStyle, MIN_COMPACT_GLYPH_RUN,
};
pub use glyph_pack::GlyphPackRecorder;
pub use glyph_pack::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES,
    GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket, GlyphPackRejectReasons,
    GlyphPackStats, LogicalGlyphStats, WIDE_INSTANCE_BYTES, classify_logical_instances,
};
pub use runs::{
    RunKind, RunPipeline, SpanRunPolicy, can_use_pinned, emit_span_draws, has_draw_pinned,
    pinned_mask,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use runs::{
    LARGE_IMAGE_MIN_AREA, MAX_IMAGE_SPAN_RUNS, MAX_RUNS, MIN_OPAQUE_RECT_RUN, MIN_RUN,
    MIN_TRIANGLE_PINNED_RUN, coalesced_pipeline_runs, is_fast_image, is_fast_rect,
    is_opaque_flat_rect, pipeline_runs,
};

impl Renderer {
    /// Draws uploaded instances `range` into a pass whose target has `format` (the renderer's
    /// own, or one added with `add_format`). Call `encode_layers` before opening the pass.
    /// Scopes are atomic: list/range boundaries must not bisect a layer.
    pub fn draw_range(&self, pass: &mut wgpu::RenderPass<'_>, format: wgpu::TextureFormat, range: std::ops::Range<u32>) {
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
    /// `draw_with_backdrop`, or `draw_target_range_with` when slots request a backdrop copy.
    pub fn draw_range_with(&self, pass: &mut wgpu::RenderPass<'_>, format: wgpu::TextureFormat, range: std::ops::Range<u32>, hook: &mut EffectHook<'_>) {
        if range.is_empty() && range.end != self.count { return; }
        self.submit_uploads();
        self.validate_layer_range(&range);
        let mut active = ActivePass::borrowed(pass);
        self.draw_layer_range(&mut active, format, range, None, &mut |phase, site| {
            if let EffectPhase::Draw(pass) = phase { hook(pass, site); }
        });
    }

    /// Encodes isolated layers and draws the frame into `view` (cleared to `clear`), calling
    /// `hook` at each effect slot (`El::effect`) in painter order. At slots with
    /// `El::effect_backdrop(true)`, ends the current pass, copies the target up to that slot into
    /// a pooled backdrop texture, re-opens the pass with `LoadOp::Load`, and hands the backdrop
    /// view in `EffectSite::backdrop`.
    pub fn draw_with(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: [f32; 4], hook: &mut EffectHook<'_>) {
        self.draw_with_backdrop(encoder, view, clear, &mut |phase, site| {
            if let EffectPhase::Draw(pass) = phase { hook(pass, site); }
        });
    }

    /// Like `draw_with`, also calling `hook(EffectPhase::Backdrop(encoder), site)` while the
    /// render pass is closed at each backdrop slot (`El::effect_backdrop(true)`) so the compositor
    /// can blur or pre-process `site.backdrop` (e.g. `FxRenderer::blur_backdrop`) before the pass
    /// re-opens for `EffectPhase::Draw(pass)`.
    pub fn draw_with_backdrop(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        hook: &mut EffectBackdropHook<'_>,
    ) {
        let ts = self.claim_active_gpu_timestamp_writes();
        let owns_ring = ts.is_some();
        // An opted-in compositor's partial frame (`Compositor::partial_frames`): only the armed
        // rectangles, as `draw` does.
        if self.armed()
            && self.armed_for_compositor()
            && self.draw_armed_with_timed(encoder, view, Some((hook, clear)), ts.clone(), owns_ring)
        {
            return;
        }
        let layers_wrote_begin = self.encode_layers_timed_inner(encoder, ts.as_ref(), hook);
        let pass_ts = ts.and_then(|mut t| {
            if layers_wrote_begin {
                t.beginning_of_pass_write_index = None;
            }
            (t.beginning_of_pass_write_index.is_some() || t.end_of_pass_write_index.is_some())
                .then_some(t)
        });
        let clear = wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        let _ = self.draw_target_range_with_timed(
            encoder, view, self.format, wgpu::LoadOp::Clear(clear), 0..self.count, hook, pass_ts, owns_ring, true,
        );
    }

    /// Draws `range` into `view` (opening the pass with `load`), splitting the pass on `encoder`
    /// only at backdrop slots (`El::effect_backdrop(true)`) in `range` to copy `view` into
    /// `EffectSite::backdrop` and run `EffectPhase::Backdrop(encoder)` before re-opening with
    /// `LoadOp::Load`. Call `encode_layers_with` / `encode_layers_with_backdrop` before drawing
    /// the first range.
    /// `view` must be a single-sample, full-size, mip-zero 2D target; backdrop slots require
    /// its texture to have `COPY_SRC` usage. These owned passes have no depth/stencil or resolve
    /// attachment. Use `draw_range_with` for a caller-owned pass instead (no backdrop copies).
    pub fn draw_target_range_with(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        load: wgpu::LoadOp<wgpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        let _ = self.draw_target_range_with_timed(encoder, view, format, load, range, hook, None, false, true);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_target_range_with_timed(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        load: wgpu::LoadOp<wgpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        owns_ring: bool,
        allow_cached_blur: bool,
    ) -> Option<u64> {
        if range.is_empty() && range.end != self.count { return None; }
        self.validate_layer_range(&range);
        self.flush_uploads(encoder);
        let raw_range = range;
        let range = self.cleared_range(view, &load, format, raw_range.clone());
        if owns_ring {
            self.frame_draw_counters.mark_timestamps_written();
        }
        self.frame_draw_counters.add_pass();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("frame"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps.clone(),
            occlusion_query_set: None,
            multiview_mask: None,
        }).forget_lifetime();
        let unscaled = pass::apply_subrect_viewport(&mut pass, view, self.target_frame(None).1);
        let root_clear_bits = allow_cached_blur.then(|| self.root_pass_clear_bits(view, &load, &raw_range, unscaled)).flatten();
        let cached_blur_epoch = allow_cached_blur.then(|| self.whole_pass_cached_blur_epoch(view, format, &load, &raw_range, unscaled)).flatten();
        let mut active = ActivePass::owned_timed(pass, encoder, view, timestamps)
            .with_opaque(load_is_opaque(&load))
            .with_unscaled_viewport(unscaled)
            .with_root_clear_bits(root_clear_bits)
            .with_cached_blur_epoch(cached_blur_epoch);
        self.draw_layer_range(&mut active, format, range, None, hook);
        let (reused_epoch, reused_blur) = (active.cached_blur_epoch(), active.reused_blur());
        drop(active);
        if reused_blur { self.record_backdrop_blur_read(encoder); }
        reused_epoch
    }

    /// `draw_instances`, split after each effect slot in `range` so `hook` runs at its place.
    pub fn draw_with_effects(&self, pass: &mut ActivePass<'_, '_>, format: wgpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        let first = self.effects.partition_point(|(at, _)| *at < range.start);
        let mut cursor = range.start;
        for (at, instance) in self.effects[first..].iter().take_while(|(at, _)| *at < range.end) {
            let unscaled = pass.is_unscaled_viewport();
            self.draw_instances_inner(pass, format, cursor..*at + 1, target, range.end, unscaled);
            cursor = *at + 1;
            if instance.kind() == Some(Kind::BackdropBlur) {
                self.draw_backdrop_blur(pass, format, *at, instance, target, range.end);
                continue;
            }
            let (origin, size) = self.target_frame(target);
            // A partial frame: a slot whose reach (bleed included) misses the rectangle it redraws
            // keeps its pixels.
            if let Some([bx, by, bw, bh]) = pass.bound() {
                let b = instance.layer_bounds();
                let (x0, y0, x1, y1) = (b[0] - origin[0], b[1] - origin[1], b[2] - origin[0], b[3] - origin[1]);
                if x1 <= bx as f32 || x0 >= (bx + bw) as f32 || y1 <= by as f32 || y0 >= (by + bh) as f32 { continue; }
            }
            // Scissor to the slot's clip rectangle, so a compositor that ignores `clip` still
            // stays inside its scroll view or clipped ancestor. Inside an inline scope, whose
            // clip is the scissor already set (`draw_layer_range`), both apply: a slot under a
            // rounded ancestor keeps only that mask in `clip`, its rectangular cut on the scope.
            let c = instance.clip;
            let edge = |v: f32, o: f32, max: u32| (v - o).clamp(0.0, max as f32) as u32;
            let (mut x0, mut y0) = (edge(c[0].floor(), origin[0], size[0]), edge(c[1].floor(), origin[1], size[1]));
            let (mut x1, mut y1) = (edge(c[2].ceil(), origin[0], size[0]), edge(c[3].ceil(), origin[1], size[1]));
            let outer = pass.scissor();
            // On a partial frame, also the rectangle it redraws: a slot outside it keeps its pixels.
            for [ox, oy, ow, oh] in [outer, pass.bound()].into_iter().flatten() {
                (x0, y0, x1, y1) = (x0.max(ox), y0.max(oy), x1.min(ox + ow), y1.min(oy + oh));
            }
            if x1 <= x0 || y1 <= y0 { continue; }
            let scissor = [x0, y0, x1 - x0, y1 - y0];
            let backdrop = if instance.params[0] != 0.0 {
                pass.split_for_backdrop(self, *at, instance, format, origin, size, target.is_some(), scissor, hook)
            } else {
                None
            };
            pass.set_scissor(Some(scissor), size);
            hook(EffectPhase::Draw(pass), &EffectSite { index: *at, instance, mark: effect_mark(instance), data: instance.uv, scale: instance.params[3],
                opacity: instance.fill[3], slant: instance.border[2], format, origin, size, scissor, in_layer: target.is_some(), srgb_blend: self.srgb_blend, backdrop, fade_stops: self.fade_stops });
            pass.reset_render_state();
            pass.mark_translucent();
            pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
            pass.set_scissor(outer, size);
        }
        let unscaled = pass.is_unscaled_viewport();
        self.draw_instances_inner(pass, format, cursor..range.end, target, range.end, unscaled);
    }

    pub fn draw_instances(&self, pass: &mut wgpu::RenderPass<'_>, format: wgpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, cull_end: u32) {
        let mut active = ActivePass::borrowed(pass);
        self.draw_instances_inner(&mut active, format, range, target, cull_end, false);
    }

    fn draw_instances_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: wgpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        cull_end: u32,
        unscaled_viewport: bool,
    ) {
        if range.is_empty() {
            return;
        }
        let cull_active = self.layer_blend(target) != Blend::PlusLighter
            && !self.layer_has_shader(target)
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
        let (origin, _) = self.target_frame(target);
        let opaque_safe = unscaled_viewport
            && origin[0].is_finite()
            && origin[1].is_finite()
            && origin[0].fract() == 0.0
            && origin[1].fract() == 0.0;
        let pinned = self.pinned.as_deref().and_then(|p| {
            let mut ready = pinned_mask(p);
            if !opaque_safe {
                ready[variant::PINNED_SLOT_RECT_OPAQUE] = false;
            }
            (pinned_enabled && has_draw_pinned(ready)).then_some((p, ready))
        });
        // Frame-profile builds: `RUNE_PINNED=off` draws every span with the general shader, `all` splits every span
        // whatever its runs; the screen comparison runs both against the general build.
        #[cfg(feature = "frame-profile")]
        let pinned = pinned.filter(|_| pinned_forced() != Some(false));
        let pinned_slice = pinned.map(|(p, _)| p);
        let pinned_ready = pinned.map(|(_, ready)| ready);
        #[cfg(not(feature = "frame-profile"))]
        let force_split = false;
        #[cfg(feature = "frame-profile")]
        let force_split = pinned_forced() == Some(true);
        let mut local_glyph_pack = self.uploads.glyph_pack.is_enabled().then(GlyphPackStats::new);
        let shadow_all = self.uploads.shadow_instances();
        let shadow_instances = local_glyph_pack.is_some().then_some(shadow_all).flatten();
        #[cfg(any(test, feature = "test-hooks"))]
        let hoist_toggle = self.uploads.hoist_disjoint_runs;
        #[cfg(not(any(test, feature = "test-hooks")))]
        let hoist_toggle = true;
        let hoist_bounds = if hoist_toggle
            && target.is_none()
            && self.layer_blend(target) != Blend::PlusLighter
            && !self.layer_has_shader(target)
        {
            if let Some(insts) = shadow_all {
                runs::BoundsSource::Instances(insts)
            } else if self.uploads.run_bounds_valid_for(self.kinds.len()) {
                runs::BoundsSource::RunBounds(&self.uploads.run_bounds)
            } else {
                runs::BoundsSource::Unavailable
            }
        } else {
            runs::BoundsSource::Unavailable
        };
        let hoist_active = !matches!(hoist_bounds, runs::BoundsSource::Unavailable);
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
            _ => &[],
        };
        let renderer_id = self.layers.descriptor_commit.renderer_id();
        let wide_buf_addr = std::ptr::from_ref(self.instances.buffer()).addr();
        let (raw_pass, state) = pass.pass_and_state();
        let mut local_draws: u32 = 0;
        let start = self.image_batches.partition_point(|(batch, _)| batch.end <= range.start);
        for (batch, bind_kind) in self.image_batches[start..].iter().take_while(|(batch, _)| batch.start < range.end) {
            let span = batch.start.max(range.start)..batch.end.min(range.end);
            let expected_page = match *bind_kind {
                BatchBind::Image(_) => 0,
                BatchBind::Glyph(page) => (page + 1) as u32,
            };
            let bind = match (*bind_kind, target) {
                (BatchBind::Image(page), Some(index)) => {
                    let t = self.layers.targets[index].as_ref().unwrap();
                    t.images.get(page).and_then(Option::as_ref).unwrap_or(&t.base)
                }
                (BatchBind::Image(page), None) => self.images.get(page).and_then(Option::as_ref).map_or(&self.bind_group, |(_, b)| b),
                (BatchBind::Glyph(page), Some(index)) => {
                    let t = self.layers.targets[index].as_ref().unwrap();
                    let Some(b) = runs::resolve_glyph_bind(t.glyphs.get(page).and_then(Option::as_ref), &t.base, runs::span_has_glyph(&self.kinds, span.clone()), page) else { continue };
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
                let mut emit_scheduled = |payload: runs::ScheduledDrawPayload| match payload {
                    runs::ScheduledDrawPayload::Wide { start, end, slot } => {
                        let run = start..end;
                        if state.set_vertex(renderer_id, wide_buf_addr) {
                            raw_pass.set_vertex_buffer(0, self.instances.slice(..));
                            if let Some(stats) = &mut local_glyph_pack {
                                stats.vertex_buffer_binds += 1;
                            }
                        }
                        let resolve_lcd = |r: &std::ops::Range<u32>| {
                            if let Some(atlas_pipe) = lcd_atlas_pipeline
                                && self
                                    .kinds
                                    .get(r.start as usize..r.end as usize)
                                    .is_some_and(|ks| {
                                        !ks.is_empty() && ks.iter().all(|&k| k == RunKind::LcdGlyph)
                                    })
                            {
                                atlas_pipe
                            } else {
                                lcd_pipeline.unwrap_or(frame_pipeline)
                            }
                        };
                        let pipeline = match (pinned_slice, slot) {
                            (None, RunPipeline::General) if is_lcd_pass => &self.pipeline,
                            (None, RunPipeline::Lcd) => resolve_lcd(&run),
                            (None, _) => frame_pipeline,
                            (Some(p), RunPipeline::PinnedRect) => p.get(variant::PINNED_SLOT_RECT).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedRectFast) => p.get(variant::PINNED_SLOT_RECT_FAST).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedRectOpaque) => p.get(variant::PINNED_SLOT_RECT_OPAQUE).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedShadow) => p.get(variant::PINNED_SLOT_SHADOW).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedGlyph) => p.get(variant::PINNED_SLOT_GLYPH).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedGlyphAtlas) => p.get(variant::PINNED_SLOT_GLYPH_ATLAS).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedImage) => p.get(variant::PINNED_SLOT_IMAGE).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedImageFast) => p.get(variant::PINNED_SLOT_IMAGE_FAST).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(p), RunPipeline::PinnedTriangle) => p.get(variant::PINNED_SLOT_TRIANGLE).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                            (Some(_), RunPipeline::General) => &self.pipeline,
                            (Some(_), RunPipeline::Lcd) => resolve_lcd(&run),
                        };
                        if set_pipeline_preserving_style_block(state, renderer_id, std::ptr::from_ref(pipeline).addr()) {
                            raw_pass.set_pipeline(pipeline);
                            if let Some(stats) = &mut local_glyph_pack {
                                stats.pipeline_binds += 1;
                            }
                        }
                        if let Some(stats) = &mut local_glyph_pack {
                            if let Some(instances) = shadow_instances {
                                stats.record_emitted_draw(
                                    instances,
                                    run.clone(),
                                    slot,
                                    eligible_window_pass,
                                    expected_page,
                                );
                            } else {
                                stats.record_shadow_absent_draw(&self.kinds, run.clone());
                            }
                        }
                        local_draws = local_draws.saturating_add(1);
                        raw_pass.draw(0..4, run);
                    }
                    runs::ScheduledDrawPayload::Compact {
                        wide_start,
                        wide_end,
                        compact_start,
                        compact_end,
                        style_block,
                        is_lcd,
                        unfaded,
                    } => {
                        let Some(cg) = compact_active else { return };
                        let compact_pipe = if is_lcd {
                            if is_lcd_pass {
                                cg.lcd_pipeline_for_run(format, unfaded)
                            } else {
                                cg.lcd_gray_pipeline_for(format)
                            }
                        } else {
                            cg.pipeline_for_run(format, unfaded)
                        };
                        let Some(compact_pipe) = compact_pipe else { return };
                        if set_pipeline_preserving_style_block(state, renderer_id, std::ptr::from_ref(compact_pipe).addr()) {
                            raw_pass.set_pipeline(compact_pipe);
                            if let Some(stats) = &mut local_glyph_pack {
                                stats.pipeline_binds += 1;
                            }
                        }
                        let compact_buf_addr =
                            std::ptr::from_ref(cg.vertex_buffer.buffer()).addr();
                        if state.set_vertex(renderer_id, compact_buf_addr) {
                            raw_pass.set_vertex_buffer(0, cg.vertex_buffer.slice(..));
                            if let Some(stats) = &mut local_glyph_pack {
                                stats.vertex_buffer_binds += 1;
                            }
                        }
                        let style_bg_addr = std::ptr::from_ref(&cg.style_bind_group).addr();
                        if state.set_style_block(renderer_id, style_bg_addr, style_block) {
                            raw_pass.set_bind_group(1, &cg.style_bind_group, &[cg.dynamic_offset(style_block)]);
                            if let Some(stats) = &mut local_glyph_pack {
                                stats.bind_group_binds += 1;
                            }
                        }
                        let compact = compact_start..compact_end;
                        let wide = wide_start..wide_end;
                        if let Some(stats) = &mut local_glyph_pack {
                            stats.compact_drawn_runs += 1;
                            stats.compact_drawn_glyphs += compact.len() as u64;
                            if let Some(instances) = shadow_instances {
                                let telemetry_slot = if is_lcd && is_lcd_pass {
                                    RunPipeline::Lcd
                                } else {
                                    RunPipeline::PinnedGlyphAtlas
                                };
                                stats.record_emitted_draw(
                                    instances,
                                    wide,
                                    telemetry_slot,
                                    eligible_window_pass,
                                    expected_page,
                                );
                            } else {
                                stats.record_shadow_absent_draw(&self.kinds, wide);
                            }
                        }
                        local_draws = local_draws.saturating_add(1);
                        raw_pass.draw(0..4, compact);
                    }
                };
                let mut scheduler = runs::DisjointHoistScheduler::new();
                compact_glyph::for_each_draw_segment(vis, compact_runs, |seg| match seg {
                    compact_glyph::DrawSegment::Wide(sub) => {
                        compact_glyph::for_each_excluding(sub.start as usize..sub.end as usize, wide_skipped_guard, |safe| {
                            let safe_sub = safe.start as u32..safe.end as u32;
                            // A span whose pipelines alternate (a chip behind each token, a terminal's cell backgrounds
                            // between its glyphs) draws in one call with `frame_pipeline`: a draw and a pipeline switch
                            // per run cost more than the smaller shader saves.
                            let wide_split = emit_span_draws(&self.kinds, safe_sub, pinned_ready, is_lcd_pass, force_split, self.span_run_policy, |run, slot| {
                                let payload = runs::ScheduledDrawPayload::Wide { start: run.start, end: run.end, slot };
                                if hoist_active {
                                    let key = runs::HoistKey::for_wide_run(slot, &self.kinds, run.clone(), lcd_atlas_pipeline.is_some());
                                    let bounds = key.and_then(|_| hoist_bounds.range_bounds(run));
                                    scheduler.push(runs::ScheduledDraw::new(payload, key, bounds), &mut emit_scheduled);
                                } else {
                                    emit_scheduled(payload);
                                }
                            });
                            is_split |= wide_split;
                        });
                    }
                    compact_glyph::DrawSegment::Compact { wide, compact, style_block, is_lcd, unfaded } => {
                        if compact_active.is_none() { return; }
                        is_split = true;
                        let payload = runs::ScheduledDrawPayload::Compact {
                            wide_start: wide.start,
                            wide_end: wide.end,
                            compact_start: compact.start,
                            compact_end: compact.end,
                            style_block,
                            is_lcd,
                            unfaded,
                        };
                        if hoist_active {
                            let key = Some(runs::HoistKey::for_compact(is_lcd, is_lcd_pass, unfaded));
                            let bounds = hoist_bounds.range_bounds(wide);
                            scheduler.push(runs::ScheduledDraw::new(payload, key, bounds), &mut emit_scheduled);
                        } else {
                            emit_scheduled(payload);
                        }
                    }
                });
                if hoist_active {
                    scheduler.finish(&mut emit_scheduled);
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
    pub fn format(&self) -> wgpu::TextureFormat { self.format }

    /// True when colours are sRGB-encoded for blending: the target is a non-sRGB view and every
    /// pass, offscreen layers included, holds encoded premultiplied values. False means linear
    /// premultiplied values, encoded by the `*Srgb` target on write.
    pub fn srgb_blend(&self) -> bool { self.srgb_blend }

    /// Creates a `wgpu::CommandEncoder` wrapped in a [`TrackedEncoder`] RAII guard scoped to this
    /// renderer's descriptor-commit registry, avoiding per-frame descriptor and staging-retirement
    /// completion callbacks while guaranteeing deterministic settlement on submit or `Drop`.
    #[inline]
    pub fn create_command_encoder(
        &self,
        device: &wgpu::Device,
        desc: &wgpu::CommandEncoderDescriptor<'_>,
    ) -> TrackedEncoder {
        self.track_command_encoder(device.create_command_encoder(desc))
    }

    /// Wraps an already-created `wgpu::CommandEncoder` in a [`TrackedEncoder`] scoped to this
    /// renderer's descriptor-commit registry so independent `wgpu::Instance`s never share keys.
    #[inline]
    pub fn track_command_encoder(&self, encoder: wgpu::CommandEncoder) -> TrackedEncoder {
        #[cfg(not(target_arch = "wasm32"))]
        {
            TrackedEncoder::from_encoder_for(encoder, self.layers.descriptor_commit.tracked_table())
        }
        #[cfg(target_arch = "wasm32")]
        {
            TrackedEncoder::from_encoder(encoder)
        }
    }

    /// Submits a [`TrackedEncoder`] created via [`Self::create_command_encoder`] or
    /// [`Self::track_command_encoder`], settling deferred retirements and parked descriptor batches
    /// synchronously after `Queue::submit` or dropping them unconfirmed on unwind.
    pub fn submit_tracked(
        &self,
        queue: &wgpu::Queue,
        mut tracked: TrackedEncoder,
    ) -> wgpu::SubmissionIndex {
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

    pub fn submit(&self, queue: &wgpu::Queue, encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        self.submit_tracked(queue, self.track_command_encoder(encoder))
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

    pub fn draw(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: [f32; 4]) {
        let ts = self.claim_active_gpu_timestamp_writes();
        let owns_ring = ts.is_some();
        if self.armed() && self.draw_armed_with_timed(encoder, view, None, ts.clone(), owns_ring) {
            return;
        }
        let clear = wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        let _ = self.draw_load_inner(encoder, view, wgpu::LoadOp::Clear(clear), ts, owns_ring, true);
    }

    /// Draws over what `view` already holds instead of clearing it (headless overlays).
    pub fn draw_over(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
        let _ = self.draw_load_inner(encoder, view, wgpu::LoadOp::Load, None, false, true);
    }

    pub fn draw_timed(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: [f32; 4], timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>) {
        let clear = wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        let _ = self.draw_load_inner(encoder, view, wgpu::LoadOp::Clear(clear), timestamps, false, true);
    }

    pub(crate) fn draw_load_inner(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        owns_ring: bool,
        allow_cached_blur: bool,
    ) -> Option<u64> {
        rune_staging::track_encoder(encoder);
        #[cfg(feature = "media")]
        let timestamps = timestamps.or_else(|| self.surfaces.as_ref().and_then(|s| s.timestamp_writes()));
        let layers_wrote_begin = self.encode_layers_timed_inner(encoder, timestamps.as_ref(), &mut |_, _| {});
        let timestamps = timestamps.and_then(|mut t| {
            if layers_wrote_begin { t.beginning_of_pass_write_index = None; }
            (t.beginning_of_pass_write_index.is_some() || t.end_of_pass_write_index.is_some()).then_some(t)
        });
        if owns_ring {
            self.frame_draw_counters.mark_timestamps_written();
        }
        let blurs = self.has_backdrop_blur();
        let raw_range = 0..self.count;
        let range = self.cleared_range(view, &load, self.format, raw_range.clone());
        self.frame_draw_counters.add_pass();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("frame"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps.clone(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let unscaled = pass::apply_subrect_viewport(&mut pass, view, self.target_frame(None).1);
        if !blurs {
            if range.is_empty() && range.end != self.count { return None; }
            self.submit_uploads();
            self.validate_layer_range(&range);
            let mut active = ActivePass::borrowed(&mut pass).with_unscaled_viewport(unscaled);
            self.draw_layer_range(&mut active, self.format, range, None, &mut |_, _| {});
            return None;
        }
        // Backdrop blurs split the frame pass, which needs it owned along with the encoder.
        let pass = pass.forget_lifetime();
        let root_clear_bits = allow_cached_blur.then(|| self.root_pass_clear_bits(view, &load, &raw_range, unscaled)).flatten();
        let cached_blur_epoch = allow_cached_blur.then(|| self.whole_pass_cached_blur_epoch(view, self.format, &load, &raw_range, unscaled)).flatten();
        let mut active = ActivePass::owned_timed(pass, encoder, view, timestamps)
            .with_opaque(load_is_opaque(&load))
            .with_unscaled_viewport(unscaled)
            .with_root_clear_bits(root_clear_bits)
            .with_cached_blur_epoch(cached_blur_epoch);
        self.draw_layer_range(&mut active, self.format, range, None, &mut |_, _| {});
        let (reused_epoch, reused_blur) = (active.cached_blur_epoch(), active.reused_blur());
        drop(active);
        if reused_blur { self.record_backdrop_blur_read(encoder); }
        reused_epoch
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

/// Whether `load` initializes every destination pixel with opaque alpha (`>= 1.0`).
fn load_is_opaque(load: &wgpu::LoadOp<wgpu::Color>) -> bool {
    matches!(load, wgpu::LoadOp::Clear(c) if c.a >= 1.0)
}
