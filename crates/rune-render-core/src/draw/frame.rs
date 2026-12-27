//! Whole-frame and target-range draw entry points on [`Renderer`].

use crate::pass::{self, ActivePass};
use crate::{EffectBackdropHook, EffectHook, EffectPhase, Renderer};

impl Renderer {
    /// Encodes isolated layers and draws the frame into `view` (cleared to `clear`), calling
    /// `hook` at each effect slot (`El::effect`) in painter order. At slots with
    /// `El::effect_backdrop(true)`, ends the current pass, copies the target up to that slot into
    /// a pooled backdrop texture, re-opens the pass with `LoadOp::Load`, and hands the backdrop
    /// view in `EffectSite::backdrop`.
    ///
    /// Backdrop copies (`El::effect_backdrop(true)` and `El::backdrop_blur`) require the target
    /// texture backing `view` to include `wgpu::TextureUsages::COPY_SRC` (or
    /// `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw_with(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        hook: &mut EffectHook<'_>,
    ) {
        self.draw_with_backdrop(encoder, view, clear, &mut |phase, site| {
            if let EffectPhase::Draw(pass) = phase {
                hook(pass, site);
            }
        });
    }

    /// Like [`Self::draw_with`], preserving what `view` already holds (`wgpu::LoadOp::Load`)
    /// instead of clearing it.
    ///
    /// Backdrop copies (`El::effect_backdrop(true)` and `El::backdrop_blur`) require the target
    /// texture backing `view` to include `wgpu::TextureUsages::COPY_SRC` (or
    /// `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw_over_with(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        hook: &mut EffectHook<'_>,
    ) {
        self.draw_over_with_backdrop(encoder, view, &mut |phase, site| {
            if let EffectPhase::Draw(pass) = phase {
                hook(pass, site);
            }
        });
    }

    /// Like [`Self::draw_with`], also calling `hook(EffectPhase::Backdrop(encoder), site)` while
    /// the render pass is closed at each backdrop slot (`El::effect_backdrop(true)`) so the
    /// compositor can blur or pre-process `site.backdrop` (e.g. `FxRenderer::blur_backdrop`)
    /// before the pass re-opens for `EffectPhase::Draw(pass)`.
    ///
    /// Backdrop copies (`El::effect_backdrop(true)` and `El::backdrop_blur`) require the target
    /// texture backing `view` to include `wgpu::TextureUsages::COPY_SRC` (or
    /// `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw_with_backdrop(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        hook: &mut EffectBackdropHook<'_>,
    ) {
        let clear = rune_gpu::Color {
            r: clear[0] as f64,
            g: clear[1] as f64,
            b: clear[2] as f64,
            a: clear[3] as f64,
        };
        self.draw_with_backdrop_inner(encoder, view, rune_gpu::LoadOp::Clear(clear), hook);
    }

    /// Like [`Self::draw_with_backdrop`], preserving what `view` already holds
    /// (`wgpu::LoadOp::Load`) instead of clearing it.
    ///
    /// Backdrop copies (`El::effect_backdrop(true)` and `El::backdrop_blur`) require the target
    /// texture backing `view` to include `wgpu::TextureUsages::COPY_SRC` (or
    /// `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw_over_with_backdrop(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.draw_with_backdrop_inner(encoder, view, rune_gpu::LoadOp::Load, hook);
    }

    /// Like [`Self::draw_with_backdrop`], opening the frame pass with an explicit `load` operation
    /// (`wgpu::LoadOp::Clear`, `wgpu::LoadOp::Load`, or `wgpu::LoadOp::DontCare`).
    ///
    /// When `load` is `wgpu::LoadOp::Clear`, opted-in partial-frame composition behaves identically
    /// to [`Self::draw_with_backdrop`]. When `load` is `wgpu::LoadOp::Load` or
    /// `wgpu::LoadOp::DontCare`, any armed partial-damage state is disarmed so retained buffers
    /// never overwrite pre-existing target pixels.
    ///
    /// Backdrop copies (`El::effect_backdrop(true)` and `El::backdrop_blur`) require the target
    /// texture backing `view` to include `wgpu::TextureUsages::COPY_SRC` (or
    /// `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw_with_backdrop_load(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.draw_with_backdrop_inner(encoder, view, load, hook);
    }

    fn draw_with_backdrop_inner(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        let ts = self.claim_active_gpu_timestamp_writes();
        let owns_ring = ts.is_some();
        match load {
            rune_gpu::LoadOp::Clear(c) => {
                let clear = [c.r as f32, c.g as f32, c.b as f32, c.a as f32];
                // An opted-in compositor's partial frame (`Compositor::partial_frames`): only the
                // armed rectangles, as `draw` does.
                if self.armed()
                    && self.armed_for_compositor()
                    && self.draw_armed_with_timed(
                        encoder,
                        view,
                        Some((hook, clear)),
                        ts.clone(),
                        owns_ring,
                    )
                {
                    return;
                }
            }
            rune_gpu::LoadOp::Load | rune_gpu::LoadOp::DontCare(_) => {
                if self.armed() {
                    self.disarm_damage();
                }
            }
        }
        let layers_wrote_begin = self.encode_layers_timed_inner(encoder, ts.as_ref(), hook);
        let pass_ts = ts.and_then(|mut t| {
            if layers_wrote_begin {
                t.beginning_of_pass_write_index = None;
            }
            (t.beginning_of_pass_write_index.is_some() || t.end_of_pass_write_index.is_some())
                .then_some(t)
        });
        let _ = self.draw_target_range_with_timed(
            encoder,
            view,
            self.format,
            load,
            0..self.count,
            hook,
            pass_ts,
            owns_ring,
            true,
        );
    }

    /// Draws `range` into `view` (opening the pass with `load`), splitting the pass on `encoder`
    /// only at backdrop slots (`El::effect_backdrop(true)`) in `range` to copy `view` into
    /// `EffectSite::backdrop` and run `EffectPhase::Backdrop(encoder)` before re-opening with
    /// `LoadOp::Load`. Call `encode_layers_with` / `encode_layers_with_backdrop` before drawing
    /// the first range.
    /// `view` must be a single-sample, full-size, mip-zero 2D target; backdrop slots
    /// (`El::effect_backdrop(true)` and `El::backdrop_blur`) require its texture to include
    /// `wgpu::TextureUsages::COPY_SRC` (or `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    /// These owned passes have no depth/stencil or resolve attachment. Use `draw_range_with` for a
    /// caller-owned pass instead (no backdrop copies).
    pub fn draw_target_range_with(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        let _ = self.draw_target_range_with_timed(encoder, view, format, load, range, hook, None, false, true);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_target_range_with_timed(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
        timestamps: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
        owns_ring: bool,
        allow_cached_blur: bool,
    ) -> Option<u64> {
        assert!(
            range.start <= self.count && range.end <= self.count,
            "draw_range {range:?} exceeds instance count {}",
            self.count,
        );
        let load_preserves = matches!(load, rune_gpu::LoadOp::Load);
        let (raw_range, empty_pass_only) = match plan_target_range(
            range,
            self.count,
            load_preserves,
            timestamps.is_some(),
            self.has_active_surfaces(),
        ) {
            TargetRangePlan::Skip => return None,
            TargetRangePlan::EmptyPass { end } => (end..end, true),
            TargetRangePlan::Draw { start, end } => {
                let normalized = start..end;
                self.validate_layer_range(&normalized);
                (normalized, false)
            }
        };
        self.flush_uploads(encoder);
        if owns_ring {
            self.frame_draw_counters.mark_timestamps_written();
        }
        self.frame_draw_counters.add_pass();
        let color_attachments = [Some(rune_gpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: rune_gpu::Operations { load, store: rune_gpu::StoreOp::Store },
        })];
        let pass_desc = rune_gpu::RenderPassDescriptor {
            label: Some("frame"),
            color_attachments: &color_attachments,
            depth_stencil_attachment: None,
            timestamp_writes: timestamps.clone(),
            occlusion_query_set: None,
            multiview_mask: None,
        };
        if empty_pass_only {
            drop(encoder.begin_render_pass(&pass_desc));
            return None;
        }
        let range = self.cleared_range(view, &load, format, raw_range.clone());
        let mut pass = encoder.begin_render_pass(&pass_desc).forget_lifetime();
        let unscaled = pass::apply_subrect_viewport(&mut pass, view, self.target_frame(None).1);
        let root_clear_bits = allow_cached_blur.then(|| self.root_pass_clear_bits(view, &load, &raw_range, unscaled)).flatten();
        let cached_blur_epoch = allow_cached_blur.then(|| self.whole_pass_cached_blur_epoch(view, format, &load, &raw_range, unscaled)).flatten();
        let mut active = ActivePass::owned_timed(pass, encoder, view, timestamps)
            .with_opaque(load_is_opaque(&load))
            .with_unscaled_viewport(unscaled)
            .with_root_clear_bits(root_clear_bits)
            .with_cached_blur_epoch(cached_blur_epoch);
        self.draw_layer_range(&mut active, format, range, None, hook);
        let (reused_epoch, reused_blur, read_tiled) =
            (active.cached_blur_epoch(), active.reused_blur(), active.read_tiled());
        drop(active);
        if reused_blur { self.record_backdrop_blur_read(encoder); }
        if read_tiled { self.record_tiled_layer_reads(encoder); }
        reused_epoch
    }

    /// Encodes isolated layers and draws the frame into `view` (cleared to `clear`).
    ///
    /// Submit `encoder` via [`Self::submit`] (or call [`Self::before_submit`] immediately before
    /// `Queue::submit`) so upload-tracking state clears in sync with GPU submission.
    ///
    /// Backdrop copies (`El::backdrop_blur`) require the target texture backing `view` to include
    /// `wgpu::TextureUsages::COPY_SRC` (or `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw(&self, encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView, clear: [f32; 4]) {
        let ts = self.claim_active_gpu_timestamp_writes();
        let owns_ring = ts.is_some();
        if self.armed() && self.draw_armed_with_timed(encoder, view, None, ts.clone(), owns_ring) {
            return;
        }
        let clear = rune_gpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        let _ = self.draw_load_inner(encoder, view, rune_gpu::LoadOp::Clear(clear), ts, owns_ring, true);
    }

    /// Draws over what `view` already holds instead of clearing it (`wgpu::LoadOp::Load`),
    /// disarming any pending partial-damage state so retained buffers never overwrite pre-existing
    /// target pixels.
    ///
    /// Submit `encoder` via [`Self::submit`] (or call [`Self::before_submit`] immediately before
    /// `Queue::submit`) so upload-tracking state clears in sync with GPU submission.
    ///
    /// Backdrop copies (`El::backdrop_blur`) require the target texture backing `view` to include
    /// `wgpu::TextureUsages::COPY_SRC` (or `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw_over(&self, encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView) {
        if self.armed() {
            self.disarm_damage();
        }
        let ts = self.claim_active_gpu_timestamp_writes();
        let owns_ring = ts.is_some();
        let _ = self.draw_load_inner(encoder, view, rune_gpu::LoadOp::Load, ts, owns_ring, true);
    }

    /// Encodes isolated layers and draws the frame into `view` (cleared to `clear`) with explicit
    /// render-pass GPU timestamp writes.
    ///
    /// Submit `encoder` via [`Self::submit`] (or call [`Self::before_submit`] immediately before
    /// `Queue::submit`) so upload-tracking state clears in sync with GPU submission.
    ///
    /// Backdrop copies (`El::backdrop_blur`) require the target texture backing `view` to include
    /// `wgpu::TextureUsages::COPY_SRC` (or `wgpu::TextureUsages::TEXTURE_BINDING` on Metal).
    pub fn draw_timed(&self, encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView, clear: [f32; 4], timestamps: Option<rune_gpu::RenderPassTimestampWrites<'_>>) {
        let clear = rune_gpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
        let _ = self.draw_load_inner(encoder, view, rune_gpu::LoadOp::Clear(clear), timestamps, false, true);
    }

    pub(crate) fn draw_load_inner(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        timestamps: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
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
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("frame"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps.clone(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let unscaled = pass::apply_subrect_viewport(&mut pass, view, self.target_frame(None).1);
        if !blurs && !self.backdrop_used {
            self.validate_layer_range(&range);
            let mut active = ActivePass::borrowed(&mut pass)
                .with_opaque(load_is_opaque(&load))
                .with_unscaled_viewport(unscaled)
                .with_tracked_encoder(true);
            self.draw_layer_range(&mut active, self.format, range, None, &mut |_, _| {});
            let read_tiled = active.read_tiled();
            drop(active);
            drop(pass);
            if read_tiled { self.record_tiled_layer_reads(encoder); }
            return None;
        }
        // Backdrop blurs split the frame pass, which needs it owned along with the encoder.
        let pass = pass.forget_lifetime();
        let root_clear_bits = (blurs && allow_cached_blur).then(|| self.root_pass_clear_bits(view, &load, &raw_range, unscaled)).flatten();
        let cached_blur_epoch = (blurs && allow_cached_blur).then(|| self.whole_pass_cached_blur_epoch(view, self.format, &load, &raw_range, unscaled)).flatten();
        let mut active = ActivePass::owned_timed(pass, encoder, view, timestamps)
            .with_opaque(load_is_opaque(&load))
            .with_unscaled_viewport(unscaled)
            .with_root_clear_bits(root_clear_bits)
            .with_cached_blur_epoch(cached_blur_epoch);
        self.draw_layer_range(&mut active, self.format, range, None, &mut |_, _| {});
        let (reused_epoch, reused_blur, read_tiled) =
            (active.cached_blur_epoch(), active.reused_blur(), active.read_tiled());
        drop(active);
        if reused_blur { self.record_backdrop_blur_read(encoder); }
        if read_tiled { self.record_tiled_layer_reads(encoder); }
        reused_epoch
    }
}

/// Execution plan for `Renderer::draw_target_range_with_timed` after checking range emptiness,
/// load preservation, timestamps, and tail-surface visibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetRangePlan {
    /// No render pass is needed.
    Skip,
    /// Open and immediately end a render pass (applying `load` / timestamps) without drawing.
    EmptyPass { end: u32 },
    /// Open a render pass and validate/draw `start..end` (instances or tail native surfaces).
    Draw { start: u32, end: u32 },
}

/// Whether `draw_target_range_with_timed` must open a render pass for `range`.
///
/// Non-empty ranges always open a pass. Empty or inverted ranges still open a pass when `load`
/// does not preserve existing target pixels (`LoadOp::Clear` or `LoadOp::DontCare`) or when GPU
/// timestamps are requested; a preserving empty range only opens a pass at the tail
/// (`count..count`) when active native surfaces may sit after the final instance.
fn target_range_opens_pass(
    range: &std::ops::Range<u32>,
    count: u32,
    load_preserves_target: bool,
    has_timestamps: bool,
    has_active_surfaces: bool,
) -> bool {
    if range.start < range.end {
        return true;
    }
    if !load_preserves_target || has_timestamps {
        return true;
    }
    range.start == range.end && range.end == count && has_active_surfaces
}

/// Classifies `range` for `draw_target_range_with_timed`, normalizing inverted ranges
/// (`start > end`) to `end..end` without promoting them to the tail-surface draw path.
fn plan_target_range(
    range: std::ops::Range<u32>,
    count: u32,
    load_preserves_target: bool,
    has_timestamps: bool,
    has_active_surfaces: bool,
) -> TargetRangePlan {
    if !target_range_opens_pass(
        &range,
        count,
        load_preserves_target,
        has_timestamps,
        has_active_surfaces,
    ) {
        return TargetRangePlan::Skip;
    }
    if range.start < range.end {
        return TargetRangePlan::Draw { start: range.start, end: range.end };
    }
    if range.start == range.end && range.end == count && has_active_surfaces {
        return TargetRangePlan::Draw { start: count, end: count };
    }
    TargetRangePlan::EmptyPass { end: range.end }
}

/// Whether `load` initializes every destination pixel with opaque alpha (`>= 1.0`).
fn load_is_opaque(load: &rune_gpu::LoadOp<rune_gpu::Color>) -> bool {
    matches!(load, rune_gpu::LoadOp::Clear(c) if c.a >= 1.0)
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
