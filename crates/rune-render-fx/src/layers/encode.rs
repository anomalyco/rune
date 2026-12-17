use super::drop_shadow::encode::LayersDropShadowEncodeLayerFxExt as _;
use super::fx_ext::{
    LayersBlurAtlasEncodeFxExt as _, LayersCutoutFxExt as _, LayersDropShadowEncodeFxExt as _,
    LayersMaskFxExt as _, LayersMotionBlurGpuFxExt as _, LayersScrollFadeBlurEncodeFxExt as _,
    LayersTilesGpuDrawFxExt as _,
};
use std::ops::Range;
use std::sync::Arc;

use super::plan::{Disposition, Planned};
use super::*;

mod cull;
use cull::{inline_clip_scissor, layer_encode_mask};
pub use crate::layers_core::encode_tracker::{EncodeTracker, EncoderKey, TargetEncodeSync};

/// Returns the sorted indices of top-level `plan` entries whose `[begin, end]` scopes lie inside
/// `range`, advancing `cursor` past each matched scope's `end + 1` via binary search.
///
/// Mirrors [`Renderer::draw_layer_range`]'s `partition_point` + early-break traversal for pure
/// unit-test parity verification against linear scans.
#[cfg(any(test, feature = "test-hooks"))]
pub fn plan_indices_in_range(plan: &[Layer], range: Range<u32>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut cursor = range.start;
    let mut index = plan.partition_point(|l| l.begin < cursor);
    while index < plan.len() {
        let l = plan[index];
        if l.begin >= range.end {
            break;
        }
        if l.begin < cursor {
            index += plan[index..].partition_point(|n| n.begin < cursor);
            continue;
        }
        out.push(index);
        cursor = l.end + 1;
        if cursor >= range.end {
            break;
        }
        index += 1;
    }
    out
}

impl Layers {
    /// Summarizes how the `Kind::Layer` starting at instance index `begin` writes into its
    /// enclosing pass, for `backdrop_blur` batch dependency planning.
    #[inline]
    pub fn layer_step_at(&self, begin: u32) -> Option<backdrop_blur::LayerStep> {
        if self.plan.is_empty() {
            return None;
        }
        super::hooks::get().and_then(|h| (h.layer_step_at)(self, begin))
    }

    pub(crate) fn layer_step_at_impl(&self, begin: u32) -> Option<backdrop_blur::LayerStep> {
        let index = self.plan.binary_search_by_key(&begin, |l| l.begin).ok()?;
        let l = self.plan[index];
        if l.end < begin { return None; }
        let disposition = self.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
        match disposition {
            Disposition::Skip => Some(backdrop_blur::LayerStep::Skip { end: l.end }),
            Disposition::Inline | Disposition::InlineCutout(_) => Some(backdrop_blur::LayerStep::Inline),
            Disposition::Render { rect, .. } | Disposition::Cached { rect, .. } | Disposition::Tiled { rect } | Disposition::ScrollFadeBlur { rect } | Disposition::BlurAtlas { rect } => {
                let has_backing = if matches!(disposition, Disposition::Tiled { .. }) {
                    self.tiled.get(index).is_some_and(|al| !al.tiles.is_empty())
                } else if matches!(disposition, Disposition::ScrollFadeBlur { .. }) {
                    self.scroll_fade_blur.get(index).is_some()
                } else if matches!(disposition, Disposition::BlurAtlas { .. }) {
                    self.blur_atlas.lookup(index).is_some()
                } else {
                    self.targets.get(index).and_then(Option::as_ref).is_some()
                };
                if !has_backing {
                    return Some(backdrop_blur::LayerStep::Skip { end: l.end });
                }
                let grow = shader_consts::GROW_FLAT;
                let rx = l.motion_blur_reach[0];
                let ry = l.motion_blur_reach[1];
                let [dsl, dst, dsr, dsb] = l.drop_shadow_reach;
                let raw = [rect[0] - grow - rx - dsl, rect[1] - grow - ry - dst, rect[0] + rect[2] + grow + rx + dsr, rect[1] + rect[3] + grow + ry + dsb];
                let turned = match l.turn {
                    Some(lt) => lt.forward_bounds(raw),
                    None => raw,
                };
                if !turned.iter().all(|v| v.is_finite()) || !l.clip.iter().all(|v| v.is_finite()) {
                    return Some(backdrop_blur::LayerStep::Barrier);
                }
                if !(l.clip[2] > l.clip[0] && l.clip[3] > l.clip[1]) {
                    return Some(backdrop_blur::LayerStep::Skip { end: l.end });
                }
                let bounds = [
                    turned[0].max(l.clip[0] - 1.0),
                    turned[1].max(l.clip[1] - 1.0),
                    turned[2].min(l.clip[2] + 1.0),
                    turned[3].min(l.clip[3] + 1.0),
                ];
                if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
                    Some(backdrop_blur::LayerStep::Skip { end: l.end })
                } else {
                    Some(backdrop_blur::LayerStep::Composite { end: l.end, bounds })
                }
            }
        }
    }
}

impl LayersEncodeFxExt for crate::Renderer {
    /// Encode isolated scopes before opening a compositor render pass that calls `draw_range`.
    /// `draw`/`draw_timed` do this automatically. Contents are redrawn each presentation so newly
    /// latched native surfaces stay live; textures, not content, are pooled.
    fn encode_layers(&self, encoder: &mut rune_gpu::CommandEncoder) {
        // `self.layers.plan` is only populated behind `LAYER_EFFECTS_HOOK` (`layers::scan`), and
        // `encode_layers_timed` dispatches through that hook directly without rooting it here.
        self.encode_layers_timed(encoder, None, &mut |_, _| {});
    }

    /// `encode_layers` that calls `hook` at each effect slot inside an isolated layer, in painter
    /// order within that layer's pass. The layer's opacity, blur, dissolve and clip then apply to
    /// whatever the hook drew when the layer composites. Slots outside any layer are reached by
    /// `draw_range_with` or `draw_with`.
    fn encode_layers_with(&self, encoder: &mut rune_gpu::CommandEncoder, hook: &mut EffectHook<'_>) {
        self.encode_layers_timed(encoder, None, &mut |phase, site| {
            if let EffectPhase::Draw(pass) = phase { hook(pass, site); }
        });
    }

    /// `encode_layers_with` that also calls `hook(EffectPhase::Backdrop(encoder), site)` outside
    /// the render pass at each backdrop slot (`El::effect_backdrop(true)`) inside an isolated
    /// layer, right after copying the layer's target up to that slot into `EffectSite::backdrop`
    /// and before re-opening the layer's pass for `EffectPhase::Draw(pass)`.
    fn encode_layers_with_backdrop(&self, encoder: &mut rune_gpu::CommandEncoder, hook: &mut EffectBackdropHook<'_>) {
        self.encode_layers_timed(encoder, None, hook);
    }

    /// Resolves which pass will draw effect slot at instance index `at`, returning `None` when an
    /// enclosing layer is skipped or reuses a cached texture. Returns `(target, inline_clip)`,
    /// where `target` is `Some(layer_idx)` for an isolated layer pass or `None` for the main frame
    /// pass, and `inline_clip` is the intersection of any enclosing inline layer clips in window
    /// device pixels.
    fn effect_target(&self, at: u32) -> Option<(Option<usize>, Option<[f32; 4]>)> {
        let Some(fx) = self.layers.fx.layers_ref() else { return Some((None, None)) };
        let mut layer = fx.plan.iter().rposition(|l| at > l.begin && at < l.end);
        let mut clip: Option<[f32; 4]> = None;
        while let Some(index) = layer {
            let l = fx.plan[index];
            let disposition = fx.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            match disposition {
                Disposition::Skip | Disposition::Cached { .. } | Disposition::Tiled { .. } | Disposition::InlineCutout(_) | Disposition::BlurAtlas { .. } => return None,
                Disposition::ScrollFadeBlur { .. } => { layer = l.parent; }
                Disposition::Render { .. } => {
                    if fx.targets[index].is_some() {
                        return Some((Some(index), clip));
                    }
                    return None;
                }
                Disposition::Inline => {
                    if l.clip != NO_CLIP {
                        let next = match clip {
                            Some(c) => [c[0].max(l.clip[0]), c[1].max(l.clip[1]), c[2].min(l.clip[2]), c[3].min(l.clip[3])],
                            None => l.clip,
                        };
                        if !(next[2] > next[0] && next[3] > next[1]) {
                            return None;
                        }
                        clip = Some(next);
                    }
                    layer = l.parent;
                }
            }
        }
        Some((None, clip))
    }

    /// Whether `target` (an isolated layer pass) runs an `El::shader` pass on its contents.
    fn layer_has_shader(&self, target: Option<usize>) -> bool {
        let Some(fx) = self.layers.fx.layers_ref() else { return false };
        target.is_some_and(|p| {
            fx.plan.get(p).is_some_and(|l| l.shader.is_some())
                || fx.targets.get(p).and_then(Option::as_ref).is_some_and(|t| t.shader.as_ref().is_some_and(|s| s.active()))
        })
    }

    /// Origin and size of a pass's target: a layer's bounds, or the frame viewport.
    fn target_frame(&self, target: Option<usize>) -> ([f32; 2], [u32; 2]) {
        match target {
            Some(index) => {
                let b = self.layers.fx.layers_ref().and_then(|fx| fx.planner.dispositions.get(index)).map_or([0.0; 4], |d| d.rect());
                ([b[0], b[1]], [b[2] as u32, b[3] as u32])
            }
            None => ([0.0, 0.0], [self.layers.viewport.0, self.layers.viewport.1]),
        }
    }

    fn encode_layers_timed(&self, encoder: &mut rune_gpu::CommandEncoder, timestamps: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, hook: &mut EffectBackdropHook<'_>) {
        let _ = self.encode_layers_timed_inner(encoder, timestamps, hook);
        if self.layers.fx.layers_ref().is_some_and(|fx| !fx.tiled.active.is_empty()) {
            self.record_tiled_layer_reads(encoder);
        }
    }

    fn encode_layers_timed_inner(&self, encoder: &mut rune_gpu::CommandEncoder, timestamps: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, hook: &mut EffectBackdropHook<'_>) -> bool {
        self.encode_layers_timed_for_rects(encoder, timestamps, hook, None)
    }

    #[inline]
    fn encode_layers_timed_for_rects(&self, encoder: &mut rune_gpu::CommandEncoder, timestamps: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, hook: &mut EffectBackdropHook<'_>, damage_rects: Option<&[[u32; 4]]>) -> bool {
        if let Some(h) = super::hooks::get() {
            (h.encode_layers_timed_for_rects)(self, encoder, timestamps, hook, damage_rects)
        } else {
            debug_assert!(
                self.layers.plan_is_empty(),
                "non-empty layer plan encoded without LAYER_EFFECTS_HOOK registered"
            );
            self.flush_uploads(encoder);
            false
        }
    }

    fn encode_layers_timed_for_rects_impl(&self, encoder: &mut rune_gpu::CommandEncoder, timestamps: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, hook: &mut EffectBackdropHook<'_>, damage_rects: Option<&[[u32; 4]]>) -> bool {
        let Some(fx) = self.layers.fx.layers_ref() else {
            self.flush_uploads(encoder);
            return false;
        };
        fx.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
        #[cfg(any(test, feature = "test-hooks"))]
        fx.tiled.drawn_instances.store(0, std::sync::atomic::Ordering::Relaxed);
        self.flush_uploads(encoder);
        // Layer passes only carry `beginning_of_pass_write_index`: never pass an empty
        // `RenderPassTimestampWrites { beginning: None, end: None }` on continuation draws.
        let begin_ts = timestamps.filter(|t| t.beginning_of_pass_write_index.is_some());
        let mut first = true;
        let mut recorded_targets: Vec<(Arc<TargetEncodeSync>, u64)> = Vec::new();
        let mut read_tiled = false;
        #[cfg(any(test, feature = "test-hooks"))]
        fx.blur_atlas.reset_encode_counters();

        let encode_mask = damage_rects.filter(|_| !fx.plan.is_empty()).map(|rects| {
            layer_encode_mask(
                &fx.plan, &fx.planner.dispositions,
                |i| if matches!(fx.planner.dispositions.get(i), Some(Disposition::Tiled { .. })) {
                    fx.tiled.get(i).is_some_and(|al| al.tiles.iter().any(|t| t.needs_render))
                } else {
                    fx.targets.get(i).and_then(Option::as_ref).is_some_and(|t| !t.skip_render)
                },
                |i| {
                    let active = fx.scroll_fade_blur.get(i)?;
                    let (mut vis, mut any) = ([None; 4], false);
                    for (slot, st) in vis.iter_mut().zip(&active.strips) {
                        if let Some(st) = st.as_ref().filter(|s| !s.skip_render) { *slot = Some(st.geom.vis_rect); any = true; }
                    }
                    Some((vis, any))
                },
                rects,
            )
        });

        // Compute offscreen isolation depth across BOTH Render/Tiled/ScrollFadeBlur targets and
        // BlurAtlas pages so post-order encoding (max_depth -> 0) has zero dependency cycles.
        let plan_len = fx.plan.len();
        let mut node_depth = vec![0u16; plan_len];
        let mut max_depth = 0u16;
        for (i, l) in fx.plan.iter().enumerate() {
            let mut d = match l.parent {
                Some(p) => {
                    let pd = node_depth[p];
                    let p_off = matches!(
                        fx.planner.dispositions.get(p),
                        Some(
                            Disposition::Render { .. }
                                | Disposition::Cached { .. }
                                | Disposition::Tiled { .. }
                                | Disposition::ScrollFadeBlur { .. }
                                | Disposition::BlurAtlas { .. }
                        )
                    );
                    pd.saturating_add(u16::from(p_off))
                }
                None => 0,
            };
            if matches!(fx.planner.dispositions.get(i), Some(Disposition::BlurAtlas { .. }))
                && let Some((page_idx, _)) = fx.blur_atlas.lookup(i)
                && let Some(page) = fx.blur_atlas.active_pages().get(page_idx)
            {
                d = d.max(page.depth);
            }
            node_depth[i] = d;
            max_depth = max_depth.max(d);
        }
        for page in fx.blur_atlas.active_pages() {
            max_depth = max_depth.max(page.depth);
        }

        for depth in (0..=max_depth).rev() {
        for (index, l) in fx.plan.iter().enumerate().rev() {
            if node_depth[index] != depth { continue; }
            let disposition = fx.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            if matches!(disposition, Disposition::ScrollFadeBlur { .. }) {
                if encode_mask.as_ref().is_none_or(|m| m[index]) {
                    self.encode_scroll_fade_blur_layer(encoder, index, &mut first, begin_ts);
                }
                continue;
            }
            if matches!(disposition, Disposition::Tiled { .. }) {
                let Some(al) = fx.tiled.get(index) else { continue };
                for tile in &al.tiles {
                    if !tile.needs_render { continue; }
                    self.layer_encode_passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.frame_draw_counters.add_pass();
                    let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                        label: Some("tiled cache"),
                        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                            view: &tile.target.view, depth_slice: None, resolve_target: None,
                            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                        })], depth_stencil_attachment: None,
                        timestamp_writes: if first { begin_ts.map(|t| rune_gpu::RenderPassTimestampWrites {
                            query_set: t.query_set, beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                            end_of_pass_write_index: None,
                        }) } else { None },
                        occlusion_query_set: None, multiview_mask: None,
                    });
                    first = false;
                    pass.set_viewport(0.0, 0.0, tile.rect[2], tile.rect[3], 0.0, 1.0);
                    self.draw_tile_range(
                        &mut pass, self.layer_format(), l.begin + 1..l.end, index, &tile.target,
                        &tile.visible_runs,
                        [tile.rect[0], tile.rect[1]], [tile.rect[2] as u32, tile.rect[3] as u32], None,
                    );
                    let seq = self.layers.encode_tracker.alloc_seq();
                    tile.target.encode_sync.on_record(seq);
                    recorded_targets.push((Arc::clone(&tile.target.encode_sync), seq));
                }
                continue;
            }
            if !matches!(disposition, Disposition::Render { .. }) { continue; }
            if encode_mask.as_ref().is_some_and(|m| !m[index]) { continue; }
            let Some(target) = &fx.targets[index] else { continue };
            if target.skip_render { continue; }
            let rect = disposition.rect();
            let draw_view = target.shader.as_ref().filter(|s| s.active()).map_or(&target.view, |s| &s.view);
            self.layer_encode_passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.frame_draw_counters.add_pass();
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("isolated group"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: draw_view, depth_slice: None, resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })], depth_stencil_attachment: None,
                timestamp_writes: if first { begin_ts.map(|t| rune_gpu::RenderPassTimestampWrites {
                    query_set: t.query_set, beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                    end_of_pass_write_index: None,
                }) } else { None },
                occlusion_query_set: None, multiview_mask: None,
            }).forget_lifetime();
            first = false;
            pass.set_viewport(0.0, 0.0, rect[2], rect[3], 0.0, 1.0);
            let layer_tex = draw_view.texture();
            let unscaled = rect[2].is_finite()
                && rect[3].is_finite()
                && rect[2] > 0.0
                && rect[3] > 0.0
                && rect[2].fract() == 0.0
                && rect[3].fract() == 0.0
                && (rect[2] as u32) <= layer_tex.width()
                && (rect[3] as u32) <= layer_tex.height();
            let mut active = ActivePass::owned(pass, encoder, draw_view).with_unscaled_viewport(unscaled);
            self.draw_layer_range(&mut active, self.layer_format(), l.begin + 1..l.end, Some(index), hook);
            read_tiled |= active.read_tiled();
            drop(active);
            if let Some(shader) = target.shader.as_ref().filter(|s| s.active())
                && let Some(sh) = element_shader::hooks::get()
            {
                (sh.encode_layer_shader)(
                    self.layers.element_shaders.as_ref().unwrap(),
                    encoder,
                    shader,
                    &target.view,
                );
            }
            if let Some(blur) = &target.blur {
                for _ in 0..blur.passes() {
                    self.frame_draw_counters.add_pass();
                    self.frame_draw_counters.add_draws(1);
                }
                fx.blur.as_ref().unwrap().encode(encoder, blur, &fx.blur_pool, &target.view);
            }
            if l.drop_shadow.is_some() {
                self.encode_drop_shadow_blurs(encoder, index, target, &mut recorded_targets);
            }
            let seq = self.layers.encode_tracker.alloc_seq();
            target.encode_sync.on_record(seq);
            recorded_targets.push((Arc::clone(&target.encode_sync), seq));
        }
        self.encode_blur_atlas_depth(encoder, depth, &mut first, begin_ts, &mut recorded_targets);
        }
        if !recorded_targets.is_empty() {
            self.layers.encode_tracker.record_encoder(encoder, recorded_targets);
        }
        if read_tiled {
            self.record_tiled_layer_reads(encoder);
        }
        !first && begin_ts.is_some()
    }

    fn layer_composite_pipeline(&self, format: rune_gpu::TextureFormat) -> &rune_gpu::RenderPipeline {
        #[cfg(feature = "frame-profile")]
        let allowed = super::super::pinned_forced() != Some(false);
        #[cfg(not(feature = "frame-profile"))]
        let allowed = true;
        if allowed && format == self.format
            && let Some(p) = self.pinned.as_deref().and_then(|p| p.get(variant::PINNED_SLOT_LAYER)).and_then(Option::as_ref)
        {
            return p;
        }
        &self.layers.fx.layers_ref().expect("Renderer::add_format first").pipelines.iter().find(|(f, _)| *f == format).expect("Renderer::add_format first").1
    }

    #[inline]
    fn draw_layer_range(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, range: Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        if self.layers.plan_is_empty() {
            let include_end = range.end == self.count;
            self.draw_plain(pass, format, range, target, include_end, hook);
            return;
        }
        if let Some(h) = super::hooks::get() {
            (h.draw_layer_range)(self, pass, format, range, target, hook);
        } else {
            debug_assert!(
                false,
                "non-empty layer plan drawn without LAYER_EFFECTS_HOOK registered"
            );
            let include_end = range.end == self.count;
            self.draw_plain(pass, format, range, target, include_end, hook);
        }
    }

    fn draw_layer_range_impl(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, range: Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            let include_end = range.end == self.count;
            self.draw_plain(pass, format, range, target, include_end, hook);
            return;
        };
        let plan = &fx.plan;
        let mut cursor = range.start;
        let mut index = plan.partition_point(|l| l.begin < cursor);
        #[cfg(feature = "media")]
        let plan_start = index;
        while index < plan.len() {
            let l = plan[index];
            if l.begin >= range.end {
                break;
            }
            if l.begin < cursor {
                index += plan[index..].partition_point(|n| n.begin < cursor);
                continue;
            }
            assert!(l.end < range.end, "draw_range must not split a layer scope");
            self.draw_plain(pass, format, cursor..l.begin, target, true, hook);
            let disposition = fx.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            if let (Disposition::Render { .. } | Disposition::Cached { .. }, Some(t)) = (disposition, &fx.targets[index]) {
                let blend_mode = if !l.blend_mode.is_normal() {
                    l.blend_mode
                } else {
                    BlendMode::from(self.layer_blend(target))
                };
                if l.drop_shadow.is_some() {
                    self.draw_drop_shadow_layer(pass, format, blend_mode, t, index);
                } else if let Some(mb_idx) = l.motion_blur {
                    self.draw_motion_blur_layer(pass, format, blend_mode, t, mb_idx);
                } else if let Some(mask_idx) = l.mask {
                    self.draw_masked_layer(pass, format, blend_mode, t, mask_idx);
                } else if matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) {
                    if let Some(pipeline) = fx.affine.as_ref().and_then(|a| a.get(format, blend_mode)) {
                        if let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) {
                            pass.set_pipeline(pipeline);
                            pass.set_bind_group(0, &t.composite, &[]);
                            pass.set_vertex_buffer(0, quad);
                            self.frame_draw_counters.add_draws(1);
                            pass.draw(0..4, 0..1);
                        }
                    } else {
                        debug_assert!(false, "prepared affine layer composite pipeline");
                    }
                } else if !l.blend_mode.is_normal() {
                    if let Some((_, _, pipeline)) = fx.blend_pipelines.iter().find(|(f, m, _)| *f == format && *m == blend_mode) {
                        if let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) {
                            pass.set_pipeline(pipeline);
                            pass.set_bind_group(0, &t.composite, &[]);
                            pass.set_vertex_buffer(0, quad);
                            self.frame_draw_counters.add_draws(1);
                            pass.draw(0..4, 0..1);
                        }
                    } else {
                        debug_assert!(false, "prepared blend mode layer composite pipeline");
                    }
                } else {
                    let pipeline = if self.layer_blend(target) == Blend::PlusLighter {
                        &self.layers.additive.as_ref().expect("prepared dissolve").1
                    } else { self.layer_composite_pipeline(format) };
                    if let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) {
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, &t.composite, &[]);
                        pass.set_vertex_buffer(0, quad);
                        self.frame_draw_counters.add_draws(1);
                        pass.draw(0..4, 0..1);
                    }
                }
            } else if matches!(disposition, Disposition::BlurAtlas { .. }) {
                if let Some((page_idx, start_slot)) = fx.blur_atlas.lookup(index)
                    && let Some(start_source) = fx.blur_atlas
                        .active_pages()
                        .get(page_idx)
                        .and_then(|p| p.tiles.get(start_slot))
                        .map(|t| t.source)
                {
                    let mut end_slot = start_slot as u32 + 1;
                    let mut run_end = l.end;
                    let mut next_idx = index + 1;
                    // Coalesce contiguous sibling BlurAtlas tiles on the same page and composite
                    // source texture with zero intervening primitives into one instanced draw call.
                    while next_idx < plan.len() {
                        let nl = plan[next_idx];
                        if nl.begin != run_end + 1 || nl.end >= range.end {
                            break;
                        }
                        if !matches!(fx.planner.dispositions.get(next_idx), Some(Disposition::BlurAtlas { .. })) {
                            break;
                        }
                        if fx.blur_atlas.lookup(next_idx) != Some((page_idx, end_slot as usize)) {
                            break;
                        }
                        let next_source = fx.blur_atlas
                            .active_pages()
                            .get(page_idx)
                            .and_then(|p| p.tiles.get(end_slot as usize))
                            .map(|t| t.source);
                        if next_source != Some(start_source) {
                            break;
                        }
                        end_slot += 1;
                        run_end = nl.end;
                        index = next_idx;
                        next_idx += 1;
                    }
                    self.draw_blur_atlas_run(pass, format, page_idx, start_slot as u32..end_slot, start_source, target);
                    cursor = run_end + 1;
                    if cursor >= range.end {
                        break;
                    }
                    index += 1;
                    continue;
                }
            } else if matches!(disposition, Disposition::ScrollFadeBlur { .. }) {
                self.draw_scroll_fade_blur_layer(pass, format, index, target, hook);
            } else if let (Disposition::Tiled { .. }, Some(al)) = (disposition, fx.tiled.get(index))
                && !al.tiles.is_empty()
            {
                let pipeline = if self.layer_blend(target) == Blend::PlusLighter {
                    &self.layers.additive.as_ref().expect("prepared dissolve").1
                } else { self.layer_composite_pipeline(format) };
                pass.set_pipeline(pipeline);
                let mut drew_tile = false;
                for tile in &al.tiles {
                    if let Some(quad) = fx.slabs.quad_slice(tile.target.slab_slot.index()) {
                        pass.set_bind_group(0, &tile.target.composite, &[]);
                        pass.set_vertex_buffer(0, quad);
                        self.frame_draw_counters.add_draws(1);
                        pass.draw(0..4, 0..1);
                        drew_tile = true;
                    }
                }
                if drew_tile {
                    pass.mark_read_tiled();
                }
            } else if let Disposition::InlineCutout(slot) = disposition {
                self.draw_inline_cutout(pass, format, slot, target);
            } else if disposition == Disposition::Inline {
                // An opaque group that needs no target, or any group while layers can't isolate
                // (`breaker`).
                if l.clip != NO_CLIP {
                    let (origin, size) = self.target_frame(target);
                    let outer = pass.scissor();
                    if let Some(scissor) = inline_clip_scissor(l.clip, origin, size, outer, pass.bound()) {
                        pass.set_scissor(Some(scissor), size);
                        self.draw_layer_range(pass, format, l.begin + 1..l.end, target, hook);
                        pass.set_scissor(outer, size);
                    }
                } else {
                    self.draw_layer_range(pass, format, l.begin + 1..l.end, target, hook);
                }
            }
            cursor = l.end + 1;
            if cursor >= range.end {
                break;
            }
            index += 1;
        }
        #[cfg(feature = "media")]
        let include_end = range.end == self.count
            || (self.surfaces.is_some() && plan[..plan_start].iter().any(|l| l.end == range.end));
        #[cfg(not(feature = "media"))]
        let include_end = range.end == self.count;
        self.draw_plain(pass, format, cursor..range.end, target, include_end, hook);
    }

    /// Ensures lazy fixed-function composite pipelines exist for every non-`Normal` [`BlendMode`]
    /// used by visible standard layers this frame, across all active target formats.
    fn ensure_blend_mode_pipelines(&mut self, device: &rune_gpu::Device) {
        const _: () = assert!(BlendMode::COUNT <= 16);
        let mut mode_bits = 0u16;
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        for l in &fx.plan {
            if l.planned == Planned::Hidden || l.blend_mode.is_normal() {
                continue;
            }
            if l.mask.is_some() || l.motion_blur.is_some() || matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) {
                continue;
            }
            mode_bits |= 1u16 << l.blend_mode.as_u8();
        }
        if mode_bits == 0 {
            return;
        }
        let mut formats: Vec<rune_gpu::TextureFormat> =
            Vec::with_capacity(2 + self.layers.explicit_formats.len() + self.extra.len());
        for fmt in [self.format, self.layer_format()]
            .into_iter()
            .chain(self.layers.explicit_formats.iter().copied())
            .chain(self.extra.iter().map(|&(f, _)| f))
        {
            if !formats.contains(&fmt) {
                formats.push(fmt);
            }
        }
        for mode in BlendMode::ALL {
            if (mode_bits & (1u16 << mode.as_u8())) == 0 {
                continue;
            }
            for &fmt in &formats {
                self.ensure_blend_mode_pipeline(device, fmt, mode);
            }
        }
    }

    /// Ensures any already-compiled [`BlendMode`] composite pipelines also exist for `format`.
    fn ensure_blend_modes_for_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        let mut mode_bits = 0u16;
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        for &(_, mode, _) in &fx.blend_pipelines {
            mode_bits |= 1u16 << mode.as_u8();
        }
        if mode_bits == 0 {
            return;
        }
        for mode in BlendMode::ALL {
            if (mode_bits & (1u16 << mode.as_u8())) != 0 {
                self.ensure_blend_mode_pipeline(device, format, mode);
            }
        }
    }

    fn validate_layer_range(&self, range: &Range<u32>) {
        assert!(
            range.start <= self.count && range.end <= self.count,
            "draw_range {range:?} exceeds instance count {}",
            self.count,
        );
        if let Some(fx) = self.layers.fx.layers_ref() {
        for l in &fx.plan {
            assert!(!(l.begin < range.start && range.start <= l.end)
                && !(l.begin < range.end && range.end <= l.end), "draw_range must not split a layer scope");
        }
        }
    }

    /// Draws ascending culled instance runs for one partial-damage rectangle, restoring enclosing
    /// `Disposition::Inline` clips around interior runs and skipping runs clipped empty.
    #[inline]
    fn draw_culled_layer_runs(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, runs: &[Range<u32>], hook: &mut EffectBackdropHook<'_>, open: &mut Vec<usize>) {
        if self.layers.plan_is_empty() {
            for run in runs {
                self.draw_plain(pass, format, run.clone(), None, run.end == self.count, hook);
            }
            return;
        }
        if let Some(h) = super::hooks::get() {
            (h.draw_culled_layer_runs)(self, pass, format, runs, hook, open);
        } else {
            debug_assert!(
                false,
                "non-empty layer plan culled-drawn without LAYER_EFFECTS_HOOK registered"
            );
            for run in runs {
                self.draw_plain(pass, format, run.clone(), None, run.end == self.count, hook);
            }
        }
    }

    fn draw_culled_layer_runs_impl(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, runs: &[Range<u32>], hook: &mut EffectBackdropHook<'_>, open: &mut Vec<usize>) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            for run in runs {
                self.draw_plain(pass, format, run.clone(), None, run.end == self.count, hook);
            }
            return;
        };
        let plan = &fx.plan;
        let ((origin, size), bound) = (self.target_frame(None), pass.bound());
        open.clear();
        let (mut plan_idx, mut skip_until) = (0usize, 0u32);
        for run in runs {
            if run.is_empty() || run.end <= skip_until { continue; }
            while open.last().is_some_and(|&top| plan[top].end < run.start) { open.pop(); }
            while plan_idx < plan.len() && plan[plan_idx].begin < run.start {
                let l = plan[plan_idx];
                if l.end >= run.end { open.push(plan_idx); plan_idx += 1; }
                else if l.end < run.start { plan_idx += 1 + plan[plan_idx + 1..].partition_point(|n| n.begin <= l.end); }
                else { plan_idx += 1; }
            }
            if open.is_empty() { self.draw_layer_range(pass, format, run.clone(), None, hook); continue; }
            let (mut clipped_out, mut scissor, mut fallback_scope) = (false, None, None);
            for &idx in &*open {
                let l = plan[idx];
                let disp = fx.planner.dispositions.get(idx).copied().unwrap_or(Disposition::Skip);
                match disp {
                    Disposition::Inline => {}
                    Disposition::Skip if l.planned == Planned::Inline => {}
                    Disposition::Skip => { clipped_out = true; break; }
                    other => {
                        debug_assert!(false, "culled run {run:?} split non-inline layer {idx} ({other:?})");
                        fallback_scope = Some(l.begin..l.end + 1);
                        break;
                    }
                }
                if l.clip != NO_CLIP {
                    match inline_clip_scissor(l.clip, origin, size, scissor, bound) {
                        Some(sc) => scissor = Some(sc),
                        None => { clipped_out = true; break; }
                    }
                }
            }
            if clipped_out { continue; }
            let draw_range = match fallback_scope {
                Some(scope) => { skip_until = scope.end; scope }
                None => run.clone(),
            };
            if scissor.is_some() {
                let outer = pass.scissor();
                pass.set_scissor(scissor, size);
                self.draw_layer_range(pass, format, draw_range, None, hook);
                pass.set_scissor(outer, size);
            } else {
                self.draw_layer_range(pass, format, draw_range, None, hook);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersEncodeFxExt {
    fn encode_layers(&self, p0: &mut rune_gpu::CommandEncoder);
    fn encode_layers_with(&self, p0: &mut rune_gpu::CommandEncoder, p1: &mut EffectHook<'_>);
    fn encode_layers_with_backdrop(&self, p0: &mut rune_gpu::CommandEncoder, p1: &mut EffectBackdropHook<'_>);
    fn effect_target(&self, p0: u32) -> Option<(Option<usize>, Option<[f32; 4]>)>;
    fn layer_has_shader(&self, p0: Option<usize>) -> bool;
    fn target_frame(&self, p0: Option<usize>) -> ([f32; 2], [u32; 2]);
    fn encode_layers_timed(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>);
    fn encode_layers_timed_inner(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>) -> bool;
    fn encode_layers_timed_for_rects(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>, p3: Option<&[[u32; 4]]>) -> bool;
    fn encode_layers_timed_for_rects_impl(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>, p3: Option<&[[u32; 4]]>) -> bool;
    fn layer_composite_pipeline(&self, p0: rune_gpu::TextureFormat) -> &rune_gpu::RenderPipeline;
    fn draw_layer_range(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: Option<usize>, p4: &mut EffectBackdropHook<'_>);
    fn draw_layer_range_impl(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: Option<usize>, p4: &mut EffectBackdropHook<'_>);
    fn ensure_blend_mode_pipelines(&mut self, p0: &rune_gpu::Device);
    fn ensure_blend_modes_for_format(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat);
    fn validate_layer_range(&self, p0: &Range<u32>);
    fn draw_culled_layer_runs(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: &[Range<u32>], p3: &mut EffectBackdropHook<'_>, p4: &mut Vec<usize>);
    fn draw_culled_layer_runs_impl(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: &[Range<u32>], p3: &mut EffectBackdropHook<'_>, p4: &mut Vec<usize>);
}

impl LayersEncodePrivFxExt for crate::Renderer {

    fn ensure_blend_mode_pipeline(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, mode: BlendMode) {
        if self.layers.fx.layers_ref().is_some_and(|fx| fx.blend_pipelines.iter().any(|(f, m, _)| *f == format && *m == mode)) {
            return;
        }
        let blend = blend_mode_state(mode);
        let layout = &self.layout;
        let make = |s: &dxbc::Shaders| Self::pipeline_with(device, layout, s, format, "vs", "layer blend", blend);
        let pipeline = if let Some(s) = self.shader.as_ref() {
            make(s)
        } else {
            let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
                .then(|| super::super::pipelines::cache::for_device(device))
                .flatten();
            if let Some(s) = device_cache.as_ref().and_then(|c| c.get_uber(self.uber_key)).and_then(|u| u.shader) {
                let p = make(&s);
                self.shader = Some(s);
                p
            } else {
                let (rebuilt, p) = Self::compile_uber_for_key(device, self.uber_key, make);
                if let Some(c) = &device_cache {
                    c.set_uber_shader(self.uber_key, rebuilt.clone());
                }
                self.shader = Some(rebuilt);
                p
            }
        };
        self.layers.fx.layers_or_init().blend_pipelines.push((format, mode, pipeline));
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersEncodePrivFxExt {
    fn ensure_blend_mode_pipeline(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat, p2: BlendMode);
}


#[cfg(test)]
#[path = "encode_tests.rs"]
mod tests;
