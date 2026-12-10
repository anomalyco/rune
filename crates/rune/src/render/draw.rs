use super::*;

mod classify;
mod glyph_pack;
#[cfg(test)]
mod glyph_pack_tests;
mod ground;
#[cfg(test)]
mod ground_tests;
mod runs;

pub(in crate::render) use glyph_pack::GlyphPackRecorder;
pub(in crate::render) use ground::{GroundFill, ground_of};
pub use glyph_pack::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES,
    GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket, GlyphPackRejectReasons,
    GlyphPackStats, LogicalGlyphStats, WIDE_INSTANCE_BYTES, classify_logical_instances,
};
pub(super) use runs::{
    RunKind, RunPipeline, can_use_pinned, emit_span_draws, has_draw_pinned, pinned_mask,
};
#[cfg(test)]
pub(super) use runs::{
    LARGE_IMAGE_MIN_AREA, MAX_IMAGE_SPAN_RUNS, MAX_RUNS, MIN_RUN, MIN_TRIANGLE_PINNED_RUN,
    coalesced_pipeline_runs, is_fast_image, pipeline_runs,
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
        // An opted-in compositor's partial frame (`Compositor::partial_frames`): only the armed
        // rectangles, as `draw` does.
        if self.armed() && self.armed_for_compositor() && self.draw_armed_with(encoder, view, Some((hook, clear))) { return; }
        self.encode_layers_with_backdrop(encoder, hook);
        let clear = wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        self.draw_target_range_with(encoder, view, self.format, wgpu::LoadOp::Clear(clear), 0..self.count, hook);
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
        if range.is_empty() && range.end != self.count { return; }
        self.validate_layer_range(&range);
        self.flush_uploads(encoder);
        let range = self.cleared_range(&load, format, range);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("frame"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        }).forget_lifetime();
        pass::apply_subrect_viewport(&mut pass, view, self.target_frame(None).1);
        let mut active = ActivePass::owned(pass, encoder, view).with_opaque(load_is_opaque(&load));
        self.draw_layer_range(&mut active, format, range, None, hook);
    }

    /// Uploads a [`ScaledPaint`](crate::ScaledPaint)'s images, surfaces, element shaders, fade
    /// stops, glyph atlas changes, and instances at `scaled.size`.
    ///
    /// When `scaled.grayscale_text` is true (all offscreen scaled repaints), disables dual-source
    /// LCD blending (`lcd_frame = false`) so tilted 3D-plane and off-window textures render crisp
    /// grayscale text without RGB subpixel fringes. Call [`Self::add_format`] first when drawing
    /// into a texture format different from [`Self::format`].
    pub fn prepare_scaled(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut Atlas,
        scaled: &crate::runtime::ScaledPaint,
    ) {
        self.upload_images(device, queue, images);
        if !scaled.surfaces.is_empty() || self.surfaces.is_some() {
            self.prepare_surfaces(device, queue, &scaled.surfaces, scaled.size);
        }
        self.set_fade_stops(scaled.fade_stops);
        self.set_element_shaders(&scaled.element_shaders);
        self.set_layer_masks(&scaled.layer_masks);
        self.set_layer_motion_blurs(&scaled.layer_motion_blurs);
        self.set_layer_scroll_fade_blurs(&scaled.layer_scroll_fade_blurs);
        self.prepare(device, queue, atlas, &scaled.instances, scaled.size);
        if scaled.grayscale_text {
            self.lcd_frame = false;
        }
    }

    /// Uploads `scaled`, encodes its isolated layers, and draws `range` into `view` (registering
    /// `format` automatically) using grayscale text blending when `scaled.grayscale_text` is true.
    ///
    /// Restores the renderer's prior `srgb_blend`, `fade_stops`, pending element shaders, and
    /// `lcd_frame`, and invalidates the cached instance diff so a subsequent
    /// window-scale draw (such as [`Frame::draw_ui`](crate::Frame::draw_ui)) on the same `encoder`
    /// stays unaffected.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_scaled_target_range_with(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        images: &mut crate::pixels::ImageAtlas,
        atlas: &mut Atlas,
        scaled: &crate::runtime::ScaledPaint,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        load: wgpu::LoadOp<wgpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.add_format(device, format);
        let prev_srgb = self.srgb_blend;
        let prev_fade_stops = self.fade_stops;
        let prev_shaders = std::mem::take(&mut self.layers.pending_shaders);
        let prev_masks = std::mem::take(&mut self.layers.pending_masks);
        let prev_motion_blurs = std::mem::take(&mut self.layers.pending_motion_blurs);
        let prev_lcd = self.lcd_frame;

        self.set_srgb_blend(scaled.srgb_blend);
        self.set_fade_stops(scaled.fade_stops);
        self.set_element_shaders(&scaled.element_shaders);
        self.set_layer_masks(&scaled.layer_masks);
        self.set_layer_motion_blurs(&scaled.layer_motion_blurs);
        self.set_layer_scroll_fade_blurs(&scaled.layer_scroll_fade_blurs);
        self.uploads.forget_instances();
        self.upload_images(device, queue, images);
        if !scaled.surfaces.is_empty() || self.surfaces.is_some() {
            self.prepare_surfaces(device, queue, &scaled.surfaces, scaled.size);
        }
        let byte_source = scaled.srgb_blend
            && matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm);
        self.prepare_with_precision(device, queue, atlas, &scaled.instances, scaled.size, byte_source);
        if scaled.grayscale_text {
            self.lcd_frame = false;
        }
        if self.layer_stats().targets > 0 {
            self.add_format(device, format);
        }
        self.encode_layers_with_backdrop(encoder, hook);
        self.draw_target_range_with(encoder, view, format, load, range, hook);

        self.set_srgb_blend(prev_srgb);
        self.set_fade_stops(prev_fade_stops);
        self.layers.pending_shaders = prev_shaders;
        self.layers.pending_masks = prev_masks;
        self.layers.pending_motion_blurs = prev_motion_blurs;
        self.lcd_frame = prev_lcd;
        self.uploads.forget_instances();
    }

    /// `draw_instances`, split after each effect slot in `range` so `hook` runs at its place.
    pub(super) fn draw_with_effects(&self, pass: &mut ActivePass<'_, '_>, format: wgpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        let first = self.effects.partition_point(|(at, _)| *at < range.start);
        let mut cursor = range.start;
        for (at, instance) in self.effects[first..].iter().take_while(|(at, _)| *at < range.end) {
            self.draw_instances(pass, format, cursor..*at + 1, target, range.end);
            cursor = *at + 1;
            if instance.kind() == Some(Kind::BackdropBlur) {
                self.draw_backdrop_blur(pass, format, *at, instance, target);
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
            pass.mark_translucent();
            pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
            pass.set_scissor(outer, size);
        }
        self.draw_instances(pass, format, cursor..range.end, target, range.end);
    }

    fn draw_instances(&self, pass: &mut wgpu::RenderPass<'_>, format: wgpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, cull_end: u32) {
        if range.is_empty() {
            return;
        }
        let cull_active = self.layer_blend(target) != Blend::PlusLighter
            && !self.layer_has_shader(target)
            && !self.uploads.occlusion.is_empty();
        let frame_pipeline = self.draw_pipeline(format, target);
        let lcd_pipeline = match &self.lcd {
            variant::Lcd::Built(lcd) => Some(lcd),
            _ => None,
        };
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
        let pinned = self.pinned.as_deref().and_then(|p| {
            let ready = pinned_mask(p);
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
        let shadow_instances = local_glyph_pack.is_some().then(|| self.uploads.shadow_instances()).flatten();
        let eligible_window_pass = pinned_enabled && target.is_none() && self.vertex_entry == "vs";
        let mut bound: Option<&wgpu::RenderPipeline> = None;
        let mut bound_group: Option<BatchBind> = None;
        let mut vertex_bound = false;
        let start = self.image_batches.partition_point(|(batch, _)| batch.end <= range.start);
        for (batch, bind_kind) in self.image_batches[start..].iter().take_while(|(batch, _)| batch.start < range.end) {
            let span = batch.start.max(range.start)..batch.end.min(range.end);
            let expected_page = match *bind_kind {
                BatchBind::Image(_) => 0,
                BatchBind::Glyph(page) => (page + 1) as u32,
            };
            let mut draw_vis = |vis: std::ops::Range<u32>| {
                if !vertex_bound {
                    pass.set_vertex_buffer(0, self.instances.slice(..));
                    vertex_bound = true;
                    if let Some(stats) = &mut local_glyph_pack {
                        stats.vertex_buffer_binds += 1;
                    }
                }
                if bound_group != Some(*bind_kind) {
                    let bind = match (*bind_kind, target) {
                        (BatchBind::Image(page), Some(index)) => {
                            let t = self.layers.targets[index].as_ref().unwrap();
                            t.images.get(page).and_then(Option::as_ref).unwrap_or(&t.base)
                        }
                        (BatchBind::Image(page), None) => {
                            self.images.get(page).and_then(Option::as_ref).map_or(&self.bind_group, |(_, bind)| bind)
                        }
                        (BatchBind::Glyph(page), Some(index)) => {
                            let t = self.layers.targets[index].as_ref().unwrap();
                            t.glyphs.get(page).and_then(Option::as_ref).unwrap_or(&t.base)
                        }
                        (BatchBind::Glyph(page), None) => {
                            self.atlas_pages.get(page).map_or(&self.bind_group, |(_, bind)| bind)
                        }
                    };
                    pass.set_bind_group(0, bind, &[]);
                    bound_group = Some(*bind_kind);
                    if let Some(stats) = &mut local_glyph_pack {
                        stats.bind_group_binds += 1;
                    }
                }
                let span_len = vis.end - vis.start;
                // A span whose pipelines alternate (a chip behind each token, a terminal's cell backgrounds
                // between its glyphs) draws in one call with `frame_pipeline`: a draw and a pipeline switch
                // per run cost more than the smaller shader saves.
                let is_split = emit_span_draws(&self.kinds, vis, pinned_ready, is_lcd_pass, force_split, |run, slot| {
                    let pipeline = match (pinned_slice, slot) {
                        (None, RunPipeline::General) if is_lcd_pass => &self.pipeline,
                        (None, _) => frame_pipeline,
                        (Some(p), RunPipeline::PinnedRect) => p.get(variant::PINNED_SLOT_RECT).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedShadow) => p.get(variant::PINNED_SLOT_SHADOW).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedGlyph) => p.get(variant::PINNED_SLOT_GLYPH).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedGlyphAtlas) => p.get(variant::PINNED_SLOT_GLYPH_ATLAS).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedImage) => p.get(variant::PINNED_SLOT_IMAGE).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedImageFast) => p.get(variant::PINNED_SLOT_IMAGE_FAST).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedTriangle) => p.get(variant::PINNED_SLOT_TRIANGLE).and_then(Option::as_ref).unwrap_or(&self.pipeline),
                        (Some(_), RunPipeline::General) => &self.pipeline,
                        (Some(_), RunPipeline::Lcd) => lcd_pipeline.unwrap_or(frame_pipeline),
                    };
                    if !bound.is_some_and(|b| std::ptr::eq(b, pipeline)) {
                        pass.set_pipeline(pipeline);
                        bound = Some(pipeline);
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
                    pass.draw(0..4, run);
                });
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
    pub fn glyph_pack_telemetry_enabled(&self) -> bool {
        self.uploads.glyph_pack.is_enabled()
    }

    /// Returns a snapshot of accumulated compact gray-glyph telemetry without resetting counters.
    pub fn glyph_pack_stats(&self) -> GlyphPackStats {
        self.uploads.glyph_pack.snapshot()
    }

    /// Returns accumulated compact gray-glyph telemetry and resets counters to zero.
    pub fn take_glyph_pack_stats(&self) -> GlyphPackStats {
        self.uploads.glyph_pack.take()
    }

    /// Resets accumulated compact gray-glyph telemetry counters without changing the enabled state.
    pub fn reset_glyph_pack_stats(&self) {
        self.uploads.glyph_pack.reset();
    }

    /// The format of the target the renderer was built for (`draw_range` with this format).
    pub fn format(&self) -> wgpu::TextureFormat { self.format }

    /// True when colours are sRGB-encoded for blending: the target is a non-sRGB view and every
    /// pass, offscreen layers included, holds encoded premultiplied values. False means linear
    /// premultiplied values, encoded by the `*Srgb` target on write.
    pub fn srgb_blend(&self) -> bool { self.srgb_blend }

    pub fn submit(&self, queue: &wgpu::Queue, mut encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        self.before_submit(&mut encoder);
        let index = if let Some(s) = &self.surfaces {
            s.submit(queue, encoder)
        } else if let Some(importer) = &self.surface_importer {
            importer.submit(queue, encoder)
        } else {
            queue.submit([encoder.finish()])
        };
        self.first_frame_submitted.store(true, std::sync::atomic::Ordering::Release);
        index
    }

    /// Whether `submit` is `queue.submit` after `before_submit` and nothing more: no native video
    /// surface waits on the frame's submission, so another thread may make it.
    #[cfg(any(target_os = "macos", target_os = "android", test))]
    pub(crate) fn submits_plainly(&self) -> bool {
        self.surfaces.as_ref().is_none_or(|s| s.draws_nothing())
            && self.surface_importer.as_ref().is_none_or(|i| !i.has_pending_submit())
    }

    /// Advances native-surface importer frame generation and records first-frame submission when
    /// a plain worker-thread submission bypasses [`Self::submit`].
    #[cfg(any(target_os = "macos", target_os = "android", test))]
    pub(crate) fn note_plain_submit(&self) {
        if let Some(s) = &self.surfaces {
            s.note_frame_submitted();
        } else if let Some(importer) = &self.surface_importer {
            importer.note_frame_submitted();
        }
        self.first_frame_submitted.store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn draw(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: [f32; 4]) {
        if self.armed() && self.draw_armed(encoder, view) { return; }
        self.draw_timed(encoder, view, clear, None);
    }

    /// Draws over what `view` already holds instead of clearing it (headless overlays).
    pub(crate) fn draw_over(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
        self.draw_load(encoder, view, wgpu::LoadOp::Load, None);
    }

    pub fn draw_timed(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: [f32; 4], timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>) {
        let clear = wgpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        self.draw_load(encoder, view, wgpu::LoadOp::Clear(clear), timestamps);
    }

    fn draw_load(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>, timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>) {
        let timestamps = timestamps.or_else(|| self.surfaces.as_ref().and_then(|s| s.timestamp_writes()));
        self.encode_layers_timed(encoder, timestamps.as_ref(), &mut |_, _| {});
        let timestamps = timestamps.map(|mut t| {
            if self.layer_stats().extra_passes > 0 { t.beginning_of_pass_write_index = None; }
            t
        });
        let blurs = self.has_backdrop_blur();
        let range = self.cleared_range(&load, self.format, 0..self.count);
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
        pass::apply_subrect_viewport(&mut pass, view, self.target_frame(None).1);
        if !blurs {
            self.draw_range(&mut pass, self.format, range);
            return;
        }
        // Backdrop blurs split the frame pass, which needs it owned along with the encoder.
        let pass = pass.forget_lifetime();
        let mut active = ActivePass::owned_timed(pass, encoder, view, timestamps).with_opaque(load_is_opaque(&load));
        self.draw_layer_range(&mut active, self.format, range, None, &mut |_, _| {});
    }
}

/// Whether `load` initializes every destination pixel with opaque alpha (`>= 1.0`).
fn load_is_opaque(load: &wgpu::LoadOp<wgpu::Color>) -> bool {
    matches!(load, wgpu::LoadOp::Clear(c) if c.a >= 1.0)
}
