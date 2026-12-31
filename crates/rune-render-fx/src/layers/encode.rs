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

mod blend;
mod cull;
pub(super) mod mip_guard;
pub(super) mod opaque;
pub(super) mod shader_in_place;
use cull::{compute_node_depths, inline_clip_scissor, layer_encode_mask, layers_have_dirty_offscreen_work};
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
            Disposition::Inline | Disposition::InlineCutout(_) | Disposition::InlineErase => Some(backdrop_blur::LayerStep::Inline),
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

/// Returns the index of the innermost `plan` entry strictly enclosing `at` (`begin < at < end`),
/// exploiting `plan`'s ascending `begin` order to skip every layer starting at or after `at`.
#[inline]
pub(crate) fn innermost_enclosing_layer(plan: &[Layer], at: u32) -> Option<usize> {
    let hi = plan.partition_point(|l| l.begin < at);
    plan[..hi].iter().rposition(|l| at < l.end)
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
        let mut layer = innermost_enclosing_layer(&fx.plan, at);
        let mut clip: Option<[f32; 4]> = None;
        while let Some(index) = layer {
            let l = fx.plan[index];
            let disposition = fx.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            match disposition {
                Disposition::Skip | Disposition::Cached { .. } | Disposition::Tiled { .. } | Disposition::InlineCutout(_) | Disposition::InlineErase | Disposition::BlurAtlas { .. } => return None,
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
        #[cfg(any(test, feature = "test-hooks"))]
        fx.blur_atlas.reset_encode_counters();
        if !layers_have_dirty_offscreen_work(fx) {
            // Keep cached-strip reader tracking registered before the main pass opens.
            if damage_rects.is_none() && !fx.scroll_fade_blur.active.is_empty() {
                let mut first = true;
                for (i, &d) in fx.planner.dispositions.iter().take(fx.plan.len()).enumerate().rev() {
                    if matches!(d, Disposition::ScrollFadeBlur { .. }) {
                        self.encode_scroll_fade_blur_layer(encoder, i, &mut first, None);
                    }
                }
            }
            return false;
        }
        // Layer passes only carry `beginning_of_pass_write_index`: never pass an empty
        // `RenderPassTimestampWrites { beginning: None, end: None }` on continuation draws.
        let begin_ts = timestamps.filter(|t| t.beginning_of_pass_write_index.is_some());
        let mut first = true;
        let mut recorded_targets: rune_alloc::SmallBuf<(Arc<TargetEncodeSync>, u64), 8> = rune_alloc::SmallBuf::new();
        let mut read_tiled = false;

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

        let (node_depth, max_depth) = compute_node_depths(fx);
        let mut mip_degraded = mip_guard::MipDegradedSet::new(fx.plan.len());
        for depth in (0..=max_depth).rev() {
        for (index, l) in fx.plan.iter().enumerate().rev() {
            if node_depth[index] != depth { continue; }
            let disposition = fx.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            if matches!(disposition, Disposition::ScrollFadeBlur { .. }) {
                if encode_mask.as_ref().is_none_or(|m| m[index]) {
                    self.encode_scroll_fade_blur_layer(encoder, index, &mut first, begin_ts);
                    mip_degraded.invalidate_sfb_if_degraded(fx, index);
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
                    if mip_degraded.finish_descendant_only(index, &tile.target) {
                        mip_guard::record_target_sync(&self.layers.encode_tracker, &tile.target.encode_sync, &mut recorded_targets);
                    }
                }
                if mip_degraded.is_degraded(index) && al.tiles.iter().any(|t| t.needs_render) { mip_degraded.mark_enclosing(&fx.plan, &fx.planner.dispositions, index); }
                continue;
            }
            if shader_in_place::shader_draws_in_place(self, index) { continue; }
            let Some(target) = mip_guard::render_target_or_note_reused(fx, index, disposition, encode_mask.as_deref(), &mut mip_degraded) else { continue };
            debug_assert!(target.stands_for.is_none(), "stand-in target must only be used by in-place element shaders");
            let rect = disposition.rect();
            let active_shader = target.shader.as_ref().filter(|s| s.active());
            let draw_view = active_shader.map_or(&target.view, |s| &s.view);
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
            let layer_tex = draw_view.texture();
            // An empty standalone `El::shader` backs its unread input with a 1×1 stand-in; keep the
            // clear pass for texture initialization and `begin_ts`, without an oversized viewport.
            let stand_in_input = active_shader.is_some()
                && layer_tex.width() == 1
                && layer_tex.height() == 1
                && (rect[2] > 1.0 || rect[3] > 1.0);
            if !stand_in_input {
                pass.set_viewport(0.0, 0.0, rect[2], rect[3], 0.0, 1.0);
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
            } else {
                debug_assert!(
                    l.begin + 1 == l.end && !opaque::layer_has_effect_or_surface(self, l),
                    "1x1 shader input stand-in requires an empty layer scope"
                );
                drop(pass);
            }
            if let Some(shader) = active_shader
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
            if l.render_effect.is_some()
                && let Some(re) = fx.render_effect.as_ref()
            {
                let passes = re.encode_layer(encoder, index, &fx.blur_pool, &target.view);
                for _ in 0..passes {
                    self.frame_draw_counters.add_pass();
                    self.frame_draw_counters.add_draws(1);
                }
            }
            if l.drop_shadow.is_some() {
                self.encode_drop_shadow_blurs(encoder, index, target, &mut recorded_targets);
            }
            if mip_guard::finalize_layer_mip_encode(fx, encoder, index, target, l.mips, &mut mip_degraded) {
                mip_guard::record_target_sync(&self.layers.encode_tracker, &target.encode_sync, &mut recorded_targets);
            }
        }
        self.encode_blur_atlas_depth(encoder, depth, &mut first, begin_ts, &mut recorded_targets);
        mip_degraded.finish_blur_atlas_depth(fx, depth);
        }
        if !recorded_targets.is_empty() {
            self.layers.encode_tracker.record_encoder_buf(encoder, recorded_targets);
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
                let need_bd = !l.blend_mode.is_normal()
                    && super::difference::needs_backdrop_blend(self, fx, index, &l, target.is_some());
                if target.is_none() && shader_in_place::shader_draws_in_place(self, index) {
                    shader_in_place::draw_in_place(self, pass, format, t, l.begin, range.end);
                } else if need_bd
                    && super::difference::is_specialized_layer(&l)
                    && super::difference::try_draw_specialized(
                        self, fx, pass, format, blend_mode, target, &l, disposition.rect(), t,
                        |sp| {
                            if l.drop_shadow.is_some() {
                                self.draw_drop_shadow_pass(sp, format, BlendMode::Normal, t, index);
                            } else if let Some(mb_idx) = l.motion_blur {
                                self.draw_motion_blur_pass(sp, format, BlendMode::Normal, t, mb_idx);
                            } else if let Some(mask_idx) = l.mask {
                                self.draw_masked_pass(sp, format, BlendMode::Normal, t, mask_idx);
                            } else if l.uses_filtered_composite() || matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) {
                                if let Some(pipeline) = super::filter::lookup_pipeline(fx, format, BlendMode::Normal, l.uses_filtered_composite())
                                    && let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index())
                                {
                                    sp.set_pipeline(pipeline);
                                    sp.set_bind_group(0, super::filter::composite_bg(t), &[]);
                                    sp.set_vertex_buffer(0, quad);
                                    self.frame_draw_counters.add_draws(1);
                                    sp.draw(0..4, 0..1);
                                }
                            } else if let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) {
                                sp.set_pipeline(self.layer_composite_pipeline(format));
                                sp.set_bind_group(0, &t.composite, &[]);
                                sp.set_vertex_buffer(0, quad);
                                self.frame_draw_counters.add_draws(1);
                                sp.draw(0..4, 0..1);
                            }
                        },
                    )
                {
                    // Composited via scratch pass + exact W3C/Skia programmable backdrop blend.
                } else if l.drop_shadow.is_some() {
                    self.draw_drop_shadow_layer(pass, format, blend_mode, t, index);
                } else if let Some(mb_idx) = l.motion_blur {
                    self.draw_motion_blur_layer(pass, format, blend_mode, t, mb_idx);
                } else if let Some(mask_idx) = l.mask {
                    self.draw_masked_layer(pass, format, blend_mode, t, mask_idx);
                } else if l.uses_filtered_composite() || matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) {
                    if let Some(pipeline) = super::filter::lookup_pipeline(fx, format, blend_mode, l.uses_filtered_composite()) {
                        if let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) {
                            pass.set_pipeline(pipeline);
                            pass.set_bind_group(0, super::filter::composite_bg(t), &[]);
                            pass.set_vertex_buffer(0, quad);
                            self.frame_draw_counters.add_draws(1);
                            pass.draw(0..4, 0..1);
                        }
                    } else {
                        debug_assert!(false, "prepared affine layer composite pipeline");
                    }
                } else if !l.blend_mode.is_normal() {
                    if need_bd
                        && l.turn.is_none()
                        && super::difference::try_draw(self, fx, pass, format, blend_mode, target, disposition.rect(), t)
                    {
                        // Composited with exact W3C/Skia programmable blend via backdrop copy.
                    } else if let Some((_, _, pipeline)) = fx.blend_pipelines.iter().find(|(f, m, _)| *f == format && *m == blend_mode) {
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
                    opaque::draw_plain_composite(self, fx, pass, format, target, &l, disposition.rect(), t);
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
                opaque::draw_tiled_composite(self, fx, pass, format, target, &l, al);
            } else if let Disposition::InlineCutout(slot) = disposition {
                self.draw_inline_cutout(pass, format, slot, target);
            } else if disposition == Disposition::InlineErase {
                blend::draw_inline_erase(self, fx, pass, format, target, &l);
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

    fn ensure_blend_mode_pipelines(&mut self, device: &rune_gpu::Device) {
        blend::ensure_blend_mode_pipelines(self, device);
    }

    fn ensure_blend_modes_for_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        blend::ensure_blend_modes_for_format(self, device, format);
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

#[cfg(test)]
#[path = "encode_tests.rs"]
mod tests;
