//! FX-side descriptor extensions (`Target::recycle`, `Layers` invalidation/counters, and
//! `Renderer::write_layer_quad`). Core `DescriptorCtx`, `DescriptorCommit`, `SlotMeta`, and the
//! tracked-encoder registry live in `crate::layers_core::descriptor`.

use super::super::{Instance, LayerSpec, LayerTransform};
use super::{CompositeGlobalsState, Layers, LayersFxSlotExt as _, Target};

pub use crate::layers_core::descriptor::{
    BatchGuard, DescriptorCommit, DescriptorCtx, DescriptorSlot, PROJECTION_BYTES, QUAD_BYTES,
    SCROLL_FADE_BLUR_UNIFORM_BYTES, SlotMeta, SlotSync,
};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)]
pub use crate::layers_core::descriptor::TrackedDescriptorRegistry;
#[allow(unused_imports)]
pub(crate) use crate::layers_core::descriptor::{
    TrackedDescriptorTable, confirm_tracked_encoder, drop_tracked_encoder, register_tracked_encoder,
};

const _: () = {
    assert!(
        std::mem::size_of::<super::scroll_fade_blur::ScrollFadeBlurUniforms>()
            == SCROLL_FADE_BLUR_UNIFORM_BYTES
    );
};

impl Target {
    /// Resets cached identity, render-reuse, blur scratch, and page bindings before recycling
    /// this physical target into `spare` or `recycled`.
    #[inline]
    pub fn recycle(&mut self) {
        self.cache = None;
        self.cached_images.clear();
        self.cached_image_rects.clear();
        self.image_invalidated = false;
        self.opaque_rect = None;
        self.invalidate_render_reuse();
        self.clear_page_bindings();
        self.blur = None;
        if self.composite_globals.take().is_some() {
            self.composite_globals_state = CompositeGlobalsState::Stale;
        }
    }
}

impl Layers {
    /// Invalidates cached GPU descriptor confirmation on every live/retained/spare slab slot and
    /// scroll-fade-blur strip without clearing `descriptor_commit` (pending writes remain tracked
    /// as long as `Staging` retains their copies).
    pub fn forget_descriptors(&mut self) {
        self.slabs.invalidate_all();
        self.scroll_fade_blur.forget_descriptors();
        if let Some(m) = &mut self.mask {
            m.forget_descriptors();
        }
        if let Some(c) = &mut self.cutout {
            c.forget_descriptors();
        }
        if let Some(d) = &mut self.difference {
            d.clear_bindings();
        }
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare) {
            if let Some((_, cached)) = &mut t.composite_globals {
                *cached = [u32::MAX; 8];
            }
        }
    }

    /// Resets all FX-side layer reuse, blur-uniform, and descriptor caches after `Staging::lost()` grows.
    pub fn on_upload_loss(&mut self) {
        self.invalidate_all_render_reuse();
        self.forget_blur_uniforms();
        self.forget_descriptors();
    }
}

impl LayersDescriptorFxExt for crate::Renderer {
    /// Builds and stages the composite quad descriptor for layer `index` (`Cached` or `Render`).
    #[inline]
    fn write_layer_quad(
        &mut self,
        index: usize,
        rect: [f32; 4],
        cached_uv: bool,
        ctx: DescriptorCtx,
    ) {
        let float_layer = !crate::layers_core::policy::is_sdr_8bit(self.layer_format());
        let core = &mut self.layers;
        let Some(layers) = core.fx.layers_mut() else {
            return;
        };
        let l = layers.plan[index];
        let Some(t) = layers.targets[index].as_ref() else {
            return;
        };
        let quad = build_layer_quad(&l, t, rect, cached_uv, float_layer);
        layers.slabs.write_quad_cached(
            t.slab_slot.index(),
            &quad,
            ctx,
            &mut core.descriptor_commit,
        );
    }
}

/// Builds the 128-byte composite quad [`Instance`] for a planned `Render` or `Cached` layer.
#[inline]
pub(super) fn build_layer_quad(
    l: &super::Layer,
    t: &Target,
    rect: [f32; 4],
    cached_uv: bool,
    float_layer: bool,
) -> Instance {
    let mut quad = Instance::begin_layer(
        rect,
        l.clip,
        LayerSpec {
            opacity: l.opacity,
            blend: l.blend,
            ..Default::default()
        },
    );
    quad.fade = l.fade;
    if cached_uv {
        if (t.content_size[0] - rect[2]).abs() > 0.5
            || (t.content_size[1] - rect[3]).abs() > 0.5
        {
            quad.uv = [0.0, 0.0, t.content_size[0], t.content_size[1]];
        }
    } else {
        quad.radii = l.hole;
    }
    if l.uses_filtered_composite() {
        let lt = match l.turn {
            Some(x @ (LayerTransform::Affine(_) | LayerTransform::Perspective(_))) => x,
            Some(LayerTransform::Rotate { angle, pivot }) => {
                LayerTransform::Affine(super::filter::rotate_to_affine(angle, pivot))
            }
            None => LayerTransform::Affine([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        };
        let has_mips = l.mips
            && t.texture.mip_level_count() > 1
            && ((!cached_uv && !t.skip_render) || super::filter::target_mips_valid(t));
        quad = quad
            .with_layer_transform(lt)
            .with_layer_filter(l.filter)
            .with_layer_mips(has_mips);
    } else if let Some(lt) = l.turn {
        quad = quad.with_layer_transform(lt);
        if l.hw_bilinear && matches!(lt, LayerTransform::Affine(_)) {
            quad.fill[0] = 1.0;
        }
    }
    let comp_dither = if l.blur > 0.0 {
        rune_paint::dither::LayerDither::Full
    } else if float_layer {
        l.dither
    } else {
        rune_paint::dither::LayerDither::None
    };
    if comp_dither != rune_paint::dither::LayerDither::None {
        quad = quad.with_layer_dither(comp_dither);
    }
    quad
}

/// Captures already-rendered top-level plain `Kind::Layer` composites for off-thread stall
/// replay, failing closed (`None`) on inline, tiled, blurred, masked, shaded, or blended layers.
pub(super) fn capture_replay_layers(
    renderer: &crate::Renderer,
    format: rune_gpu::TextureFormat,
) -> Option<Vec<rune_render_core::draw::replay::ReplayLayerEntry>> {
    use rune_render_core::draw::replay::ReplayLayerEntry;
    use super::plan::Disposition;

    let fx = renderer.layers.fx.layers_ref()?;
    let staging = renderer.uploads.staging.as_ref()?;
    let ctx = DescriptorCtx::from_renderer(renderer, staging);
    if ctx.device_lost || renderer.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    let float_layer = !crate::layers_core::policy::is_sdr_8bit(renderer.layer_format());
    let plan = &fx.plan;
    let mut out = Vec::new();
    let mut cursor = 0u32;
    let mut index = 0usize;
    while index < plan.len() {
        let l = plan[index];
        if l.begin < cursor {
            index += plan[index..].partition_point(|n| n.begin < cursor);
            continue;
        }
        if l.end < l.begin || l.end >= renderer.count {
            return None;
        }
        let disp = fx
            .planner
            .dispositions
            .get(index)
            .copied()
            .unwrap_or(Disposition::Skip);
        match disp {
            Disposition::Skip => out.push(ReplayLayerEntry::Skip {
                begin: l.begin,
                end: l.end,
            }),
            Disposition::Render { rect, cache } | Disposition::Cached { rect, cache } => {
                // Fail closed when a target was released or skipped by partial-damage culling so
                // full-frame stall replay never omits a layer or composites blank/stale pixels.
                let t = fx.targets.get(index).and_then(Option::as_ref)?;
                if !t.encode_sync.is_confirmed()
                    || !super::filter::target_cache_ready(t)
                    || t.image_invalidated
                    || t.encoded_lost_gen != ctx.lost_gen
                    || t.encoded_error_gen != ctx.error_gen
                    || (cache.is_none()
                        && (!fx.slabs.projection_is_submitted(t.slab_slot.index(), ctx)
                            || super::scan::reuse::target_spatial_stale(renderer, t)))
                    || t.stands_for.is_some()
                    || t.composite_globals_state == CompositeGlobalsState::Stale
                    || !l.blend_mode.is_normal()
                    || l.blend != crate::Blend::SourceOver
                    || l.blur > 0.0
                    || l.blur_atlas
                    || l.shader.is_some()
                    || l.mask.is_some()
                    || l.motion_blur.is_some()
                    || l.scroll_fade_blur.is_some()
                    || l.drop_shadow.is_some()
                    || l.render_effect.is_some()
                    || l.hole != [0.0; 4]
                    || l.uses_filtered_composite()
                {
                    return None;
                }
                let (is_affine, pipeline, bind_group) = match l.turn {
                    None => {
                        #[cfg(feature = "frame-profile")]
                        let allowed = crate::pinned_forced() != Some(false);
                        #[cfg(not(feature = "frame-profile"))]
                        let allowed = true;
                        let pinned = if allowed && format == renderer.format {
                            renderer
                                .pinned
                                .as_deref()
                                .and_then(|p| p.get(crate::variant::PINNED_SLOT_LAYER))
                                .and_then(Option::as_ref)
                        } else {
                            None
                        };
                        let pipe = pinned.or_else(|| {
                            fx.pipelines
                                .iter()
                                .find(|(f, _)| *f == format)
                                .map(|(_, p)| p)
                        })?;
                        (false, pipe.clone(), t.composite.clone())
                    }
                    Some(LayerTransform::Affine(_)) => {
                        let pipe = super::filter::lookup_pipeline(
                            fx,
                            format,
                            crate::BlendMode::Normal,
                            false,
                        )?;
                        (true, pipe.clone(), super::filter::composite_bg(t).clone())
                    }
                    _ => return None,
                };
                let cached_uv = matches!(disp, Disposition::Cached { .. });
                let base_quad = build_layer_quad(&l, t, rect, cached_uv, float_layer);
                out.push(ReplayLayerEntry::Composite {
                    begin: l.begin,
                    end: l.end,
                    pipeline,
                    bind_group,
                    base_quad,
                    rect,
                    is_affine,
                    hw_bilinear: l.hw_bilinear,
                    // Targets without a `rendered_sig` (e.g. nested cached/effect children or
                    // `Disposition::Cached`) leave `rendered_spatial_mask` zeroed; treat their
                    // dependencies as all slots so replay fails closed if any spatial node moves.
                    spatial_mask: if t.rendered_sig.is_some() {
                        t.rendered_spatial_mask
                    } else {
                        [u64::MAX; 4]
                    },
                });
            }
            _ => return None,
        }
        cursor = l.end + 1;
        index += 1;
    }
    Some(out)
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersDescriptorFxExt {
    fn write_layer_quad(&mut self, p0: usize, p1: [f32; 4], p2: bool, p3: DescriptorCtx);
}


#[cfg(test)]
#[path = "descriptor_tests.rs"]
mod descriptor_tests;
