use super::*;

#[cfg(any(feature = "uber-shaders", test))]
mod chunks;
pub mod classify;
pub mod compact_glyph;
#[cfg(not(any(feature = "uber-shaders", test)))]
pub(crate) mod flat_shadows;
mod frame;
pub mod glyph_pack;
pub mod ground;
pub mod runs;
mod tracked;

pub use tracked::TrackedEncoder;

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
    pinned_mask,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use runs::{
    LARGE_IMAGE_MIN_AREA, MAX_IMAGE_SPAN_RUNS, MAX_RUNS, MIN_OPAQUE_RECT_RUN, MIN_RUN,
    MIN_TRIANGLE_PINNED_RUN, coalesced_pipeline_runs, is_fast_image, is_fast_rect,
    is_opaque_flat_rect, pipeline_runs,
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

    /// Draws a layer-free range of instances (plus interleaved native surfaces when `media` is
    /// enabled), stopping at any effect/backdrop-blur slot in `range`.
    #[doc(hidden)]
    pub fn draw_plain(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        include_end: bool,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        #[cfg(any(feature = "partial-damage", test))]
        if target.is_none() && self.uploads.has_active_spatial_nodes() {
            let renderer_id = self.layers.descriptor_commit.renderer_id();
            if let Some(active) = take_matching_culled_runs(renderer_id) {
                let runs = std::sync::Arc::clone(&active.runs);
                let rect_idx = active.rect_idx;
                let _restore = RestoreCulledRuns(Some(active));
                if let Some(rect_runs) = runs.get(rect_idx) {
                    self.draw_plain_culled(pass, format, range, target, include_end, hook, rect_runs);
                    return;
                }
            }
        }
        self.draw_plain_inner(pass, format, range, target, include_end, hook, None);
    }

    /// Like [`Self::draw_plain`], classifying each unculled batch/segment across `range` so wide
    /// and compact pipeline selection matches an unculled draw, while emitting only the sub-ranges
    /// overlapping ascending disjoint `visible_runs` (and skipping off-run effects/blurs).
    #[cfg(any(feature = "partial-damage", test))]
    pub(crate) fn draw_plain_culled(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        include_end: bool,
        hook: &mut EffectBackdropHook<'_>,
        visible_runs: &[std::ops::Range<u32>],
    ) {
        if visible_runs.is_empty() {
            return;
        }
        self.draw_plain_inner(pass, format, range, target, include_end, hook, Some(visible_runs));
    }

    fn draw_plain_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        include_end: bool,
        hook: &mut EffectBackdropHook<'_>,
        visible_runs: Option<&[std::ops::Range<u32>]>,
    ) {
        #[cfg(feature = "media")]
        {
            let mut cursor = range.start;
            if let Some(s) = &self.surfaces {
                for index in 0..s.len() {
                    let before = s.before_instance(index);
                    if before < range.start || before > range.end || (before == range.end && !include_end) {
                        continue;
                    }
                    if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..before, vr)) {
                        self.draw_with_effects_inner(pass, format, cursor..before, target, hook, visible_runs);
                    }
                    if visible_runs.is_none_or(|vr| vr.iter().any(|r| before >= r.start && before <= r.end)) {
                        match target {
                            None => s.draw_main(pass, index, format, self.layer_blend(target)),
                            Some(_) => s.draw_isolated(pass, index, format, self.layer_blend(target)),
                        }
                    }
                    cursor = before;
                }
            }
            if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..range.end, vr)) {
                self.draw_with_effects_inner(pass, format, cursor..range.end, target, hook, visible_runs);
            }
        }
        #[cfg(not(feature = "media"))]
        {
            let _ = include_end;
            if visible_runs.is_none_or(|vr| range_overlaps_runs(range.clone(), vr)) {
                self.draw_with_effects_inner(pass, format, range, target, hook, visible_runs);
            }
        }
    }

    /// `draw_instances`, split after each effect slot in `range` so `hook` runs at its place.
    pub fn draw_with_effects(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        self.draw_with_effects_inner(pass, format, range, target, hook, None);
    }

    fn draw_with_effects_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        hook: &mut EffectBackdropHook<'_>,
        visible_runs: Option<&[std::ops::Range<u32>]>,
    ) {
        let first = self.effects.partition_point(|(at, _)| *at < range.start);
        let end_idx = first + self.effects[first..].partition_point(|(at, _)| *at < range.end);
        let mut cursor = range.start;
        let mut i = first;
        while i < end_idx {
            let (at, instance) = &self.effects[i];
            if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..*at + 1, vr)) {
                let unscaled = pass.is_unscaled_viewport();
                self.draw_instances_inner(pass, format, cursor..*at + 1, target, range.end, unscaled, visible_runs);
            }
            cursor = *at + 1;
            if visible_runs.is_some_and(|vr| !index_in_runs(*at, vr)) {
                i += 1;
                continue;
            }
            if instance.kind() == Some(Kind::BackdropBlur) {
                self.draw_backdrop_blur(pass, format, *at, instance, target, range.end);
                i += 1;
                continue;
            }
            let (origin, size) = self.target_frame(target);
            let draw_cfg = self.effect_backdrop_at(*at);
            // A partial frame: a slot whose reach (bleed included) misses the rectangle it redraws
            // keeps its pixels.
            if draw_cfg.and_then(|d| d.rect_px).is_none()
                && let Some([bx, by, bw, bh]) = pass.bound()
            {
                let b = instance.layer_bounds();
                let (x0, y0, x1, y1) = (b[0] - origin[0], b[1] - origin[1], b[2] - origin[0], b[3] - origin[1]);
                if x1 <= bx as f32 || x0 >= bx.saturating_add(bw) as f32 || y1 <= by as f32 || y0 >= by.saturating_add(bh) as f32 {
                    i += 1;
                    continue;
                }
            }
            // Scissor to the slot's clip rectangle (and, for opted-in bounded backdrop slots, its
            // clipped screen-space copy rect so shaders can never sample stale uncopied texels).
            let outer = pass.scissor();
            let Some((scissor, copy_px)) = rune_paint::backdrop_math::slot_scissor(
                instance,
                draw_cfg,
                origin,
                size,
                outer,
                pass.bound(),
            ) else {
                i += 1;
                continue;
            };
            // Coalesce consecutive disjoint bounded slots sharing a planned batch into ONE
            // `ActivePass::split`, running all `EffectPhase::Backdrop` hooks before drawing each
            // member (and any clean intervening draws) in painter order.
            if instance.params[0] != 0.0
                && let Some(first_copy) = copy_px
                && let Some(batch_id) = self.effect_backdrop_batch_at(*at)
                && i + 1 < end_idx
                && self.effect_backdrop_batch_at(self.effects[i + 1].0) == Some(batch_id)
            {
                let mut members: Vec<(u32, &Instance, [u32; 4])> = Vec::with_capacity(4);
                let mut copy_rects: Vec<[f32; 4]> = Vec::with_capacity(4);
                members.push((*at, instance, scissor));
                copy_rects.push(first_copy);
                let mut j = i + 1;
                while j < end_idx {
                    let (nat, ninst) = &self.effects[j];
                    if ninst.kind() == Some(Kind::BackdropBlur)
                        || ninst.params[0] == 0.0
                        || self.effect_backdrop_batch_at(*nat) != Some(batch_id)
                    {
                        break;
                    }
                    let ndraw = self.effect_backdrop_at(*nat);
                    let in_bound = ndraw.and_then(|d| d.rect_px).is_some() || match pass.bound() {
                        Some([bx, by, bw, bh]) => {
                            let b = ninst.layer_bounds();
                            let (x0, y0, x1, y1) = (b[0] - origin[0], b[1] - origin[1], b[2] - origin[0], b[3] - origin[1]);
                            !(x1 <= bx as f32 || x0 >= bx.saturating_add(bw) as f32 || y1 <= by as f32 || y0 >= by.saturating_add(bh) as f32)
                        }
                        None => true,
                    };
                    if in_bound
                        && visible_runs.is_none_or(|vr| index_in_runs(*nat, vr))
                        && let Some((nscissor, Some(ncopy))) = rune_paint::backdrop_math::slot_scissor(
                            ninst,
                            ndraw,
                            origin,
                            size,
                            outer,
                            pass.bound(),
                        )
                    {
                        members.push((*nat, ninst, nscissor));
                        copy_rects.push(ncopy);
                    }
                    j += 1;
                }
                let backdrop = pass.split_for_backdrop_batch(
                    self,
                    &members,
                    format,
                    origin,
                    size,
                    target.is_some(),
                    Some(&copy_rects),
                    hook,
                );
                for (m_idx, &(mat, minstance, mscissor)) in members.iter().enumerate() {
                    if m_idx > 0 {
                        if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..mat + 1, vr)) {
                            let unscaled = pass.is_unscaled_viewport();
                            self.draw_instances_inner(pass, format, cursor..mat + 1, target, range.end, unscaled, visible_runs);
                        }
                        cursor = mat + 1;
                    }
                    pass.set_scissor(Some(mscissor), size);
                    hook(EffectPhase::Draw(pass), &EffectSite {
                        index: mat,
                        instance: minstance,
                        mark: effect_mark(minstance),
                        data: minstance.uv,
                        scale: minstance.params[3],
                        opacity: minstance.fill[3],
                        slant: minstance.border[2],
                        format,
                        origin,
                        size,
                        scissor: mscissor,
                        in_layer: target.is_some(),
                        srgb_blend: self.srgb_blend,
                        backdrop,
                        fade_stops: self.fade_stops,
                    });
                    pass.reset_render_state();
                    pass.mark_translucent();
                    pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
                    pass.set_scissor(outer, size);
                }
                i = j;
                continue;
            }
            let copy_single = copy_px.map(|r| [r]);
            let backdrop = if instance.params[0] != 0.0 {
                pass.split_for_backdrop(
                    self,
                    *at,
                    instance,
                    format,
                    origin,
                    size,
                    target.is_some(),
                    scissor,
                    copy_single.as_ref().map(|r| &r[..]),
                    hook,
                )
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
            i += 1;
        }
        if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..range.end, vr)) {
            let unscaled = pass.is_unscaled_viewport();
            self.draw_instances_inner(pass, format, cursor..range.end, target, range.end, unscaled, visible_runs);
        }
    }

    pub fn draw_instances(&self, pass: &mut rune_gpu::RenderPass<'_>, format: rune_gpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, cull_end: u32) {
        let mut active = ActivePass::borrowed(pass);
        self.draw_instances_inner(&mut active, format, range, target, cull_end, false, None);
    }

    fn draw_instances_inner(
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
            if sp_blocks.1 && shadow_all.is_none() {
                ready[variant::PINNED_SLOT_RECT_FAST] = false;
            }
            if sp_blocks.2 && shadow_all.is_none() {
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
        #[cfg(not(feature = "frame-profile"))]
        let force_split = false;
        #[cfg(feature = "frame-profile")]
        let force_split = pinned_forced() == Some(true);
        let mut local_glyph_pack = self.uploads.glyph_pack.is_enabled().then(GlyphPackStats::new);
        let shadow_instances = local_glyph_pack.is_some().then_some(shadow_all).flatten();
        #[cfg(any(test, feature = "test-hooks"))]
        let hoist_toggle = self.uploads.hoist_disjoint_runs;
        #[cfg(not(any(test, feature = "test-hooks")))]
        let hoist_toggle = true;
        let hoist_bounds = if hoist_toggle
            && !spatial_active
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
                                None => resolve_flat_wide_pipeline(
                                    self,
                                    frame_pipeline,
                                    lcd_pipeline,
                                    lcd_atlas_pipeline,
                                    pinned_slice,
                                    shadow_all,
                                    sp_blocks,
                                    is_lcd_pass,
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
                            raw_pass.draw(0..4, run);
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
                                            resolve_flat_wide_pipeline(
                                                self,
                                                frame_pipeline,
                                                lcd_pipeline,
                                                lcd_atlas_pipeline,
                                                pinned_slice,
                                                shadow_all,
                                                sp_blocks,
                                                is_lcd_pass,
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
                        let unfaded = self.uploads.resolve_compact_unfaded(unfaded, sp_blocks.1, &cg.plan.glyphs, compact.clone());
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

#[inline]
pub(crate) fn range_overlaps_runs(range: std::ops::Range<u32>, runs: &[std::ops::Range<u32>]) -> bool {
    if range.is_empty() || runs.is_empty() {
        return false;
    }
    let idx = runs.partition_point(|r| r.end <= range.start);
    runs.get(idx).is_some_and(|r| r.start < range.end)
}

#[inline]
fn index_in_runs(at: u32, runs: &[std::ops::Range<u32>]) -> bool {
    let idx = runs.partition_point(|r| r.end <= at);
    runs.get(idx).is_some_and(|r| r.start <= at)
}

/// Emits coalesced ascending intersections of `range` with ascending `runs`.
pub(crate) fn for_each_range_overlap(
    range: std::ops::Range<u32>,
    runs: &[std::ops::Range<u32>],
    mut emit: impl FnMut(std::ops::Range<u32>),
) {
    if range.is_empty() || runs.is_empty() {
        return;
    }
    let start_idx = runs.partition_point(|r| r.end <= range.start);
    let mut cur: Option<std::ops::Range<u32>> = None;
    for r in &runs[start_idx..] {
        if r.start >= range.end {
            break;
        }
        let lo = r.start.max(range.start);
        let hi = r.end.min(range.end);
        if lo >= hi {
            continue;
        }
        match &mut cur {
            Some(prev) if lo <= prev.end => prev.end = prev.end.max(hi),
            _ => {
                if let Some(prev) = cur.replace(lo..hi) {
                    emit(prev);
                }
            }
        }
    }
    if let Some(prev) = cur {
        emit(prev);
    }
}

#[cfg(any(feature = "uber-shaders", test))]
fn resolve_flat_wide_pipeline<'a>(
    renderer: &'a Renderer,
    frame_pipeline: &'a rune_gpu::RenderPipeline,
    lcd_pipeline: Option<&'a rune_gpu::RenderPipeline>,
    lcd_atlas_pipeline: Option<&'a rune_gpu::RenderPipeline>,
    pinned_slice: Option<&'a [Option<rune_gpu::RenderPipeline>]>,
    shadow_all: Option<&[Instance]>,
    sp_blocks: (bool, bool, bool),
    is_lcd_pass: bool,
    classify: &std::ops::Range<u32>,
    slot: RunPipeline,
) -> &'a rune_gpu::RenderPipeline {
    let resolve_lcd = || {
        if let Some(atlas_pipe) = lcd_atlas_pipeline
            && renderer
                .kinds
                .get(classify.start as usize..classify.end as usize)
                .is_some_and(|ks| !ks.is_empty() && ks.iter().all(|&k| k == RunKind::LcdGlyph))
        {
            atlas_pipe
        } else {
            lcd_pipeline.unwrap_or(frame_pipeline)
        }
    };
    let slot = renderer.uploads.resolve_spatial_pipeline(
        slot,
        shadow_all,
        classify.clone(),
        sp_blocks,
        pinned_slice,
    );
    match (pinned_slice, slot) {
        (None, RunPipeline::General) if is_lcd_pass => &renderer.pipeline,
        (None, RunPipeline::Lcd) => resolve_lcd(),
        (None, _) => frame_pipeline,
        (Some(p), RunPipeline::PinnedRect) => p.get(variant::PINNED_SLOT_RECT).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedRectFast) => p.get(variant::PINNED_SLOT_RECT_FAST).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedRectOpaque) => p.get(variant::PINNED_SLOT_RECT_OPAQUE).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedShadow) => p.get(variant::PINNED_SLOT_SHADOW).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedGlyph) => p.get(variant::PINNED_SLOT_GLYPH).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedGlyphAtlas) => p.get(variant::PINNED_SLOT_GLYPH_ATLAS).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedImage) => p.get(variant::PINNED_SLOT_IMAGE).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedImageFast) => p.get(variant::PINNED_SLOT_IMAGE_FAST).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(p), RunPipeline::PinnedTriangle) => p.get(variant::PINNED_SLOT_TRIANGLE).and_then(Option::as_ref).unwrap_or(&renderer.pipeline),
        (Some(_), RunPipeline::General) => &renderer.pipeline,
        (Some(_), RunPipeline::Lcd) => resolve_lcd(),
    }
}

/// Runs [`emit_span_draws`] on the full unculled `span` first so run-length and hybrid pipeline
/// heuristics choose the exact same `(full_run, slot)` as an unculled draw, then intersects each
/// emitted `full_run` with ascending `visible_runs`.
///
/// Invokes `resolve(&full_run, slot)` lazily at most once per `full_run` (zero times when no
/// entry in `visible_runs` overlaps `full_run`, and once across all disjoint intersections).
pub(crate) fn emit_culled_wide_runs<P: Copy>(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned_ready: Option<[bool; variant::PINNED_SLOTS]>,
    is_lcd_pass: bool,
    force_split: bool,
    policy: SpanRunPolicy,
    visible_runs: Option<&[std::ops::Range<u32>]>,
    mut resolve: impl FnMut(&std::ops::Range<u32>, RunPipeline) -> P,
    mut emit: impl FnMut(std::ops::Range<u32>, RunPipeline, P),
) -> bool {
    emit_span_draws(kinds, span, pinned_ready, is_lcd_pass, force_split, policy, |full_run, slot| match visible_runs {
        None => {
            let resolved = resolve(&full_run, slot);
            emit(full_run, slot, resolved);
        }
        Some(vr) => {
            let mut resolved: Option<P> = None;
            for_each_range_overlap(full_run.clone(), vr, |sub_run| {
                let r = *resolved.get_or_insert_with(|| resolve(&full_run, slot));
                emit(sub_run, slot, r);
            });
        }
    })
}

#[cfg(any(feature = "partial-damage", test))]
struct ActiveCulledRuns {
    renderer_id: u64,
    runs: std::sync::Arc<crate::damaged::Runs>,
    rect_idx: usize,
}

#[cfg(any(feature = "partial-damage", test))]
rune_core::tls::thread_local! {
    static ACTIVE_CULLED_RUNS: std::cell::RefCell<Option<ActiveCulledRuns>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(feature = "partial-damage", test))]
struct RestoreCulledRuns(Option<ActiveCulledRuns>);

#[cfg(any(feature = "partial-damage", test))]
impl Drop for RestoreCulledRuns {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_CULLED_RUNS.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

#[cfg(any(feature = "partial-damage", test))]
fn take_matching_culled_runs(renderer_id: u64) -> Option<ActiveCulledRuns> {
    ACTIVE_CULLED_RUNS.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|a| a.renderer_id == renderer_id) {
            slot.take()
        } else {
            None
        }
    })
}

/// Scopes `runs[rect_idx]` for root `draw_plain` calls emitted by `fx::draw_layer_range` while
/// traversing an overlapping top-level layer scope. Cleared while executing `draw_plain_culled`
/// so re-entrant compositor hooks cannot inherit the outer rect's cull runs.
#[cfg(any(feature = "partial-damage", test))]
pub(crate) fn with_culled_runs<R>(
    renderer_id: u64,
    runs: std::sync::Arc<crate::damaged::Runs>,
    rect_idx: usize,
    f: impl FnOnce() -> R,
) -> R {
    let prev = ACTIVE_CULLED_RUNS.with(|cell| {
        cell.borrow_mut().replace(ActiveCulledRuns { renderer_id, runs, rect_idx })
    });
    let _restore = RestoreCulledRuns(prev);
    f()
}
