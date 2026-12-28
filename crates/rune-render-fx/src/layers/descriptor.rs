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
        layers.slabs.write_quad_cached(
            t.slab_slot.index(),
            &quad,
            ctx,
            &mut core.descriptor_commit,
        );
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersDescriptorFxExt {
    fn write_layer_quad(&mut self, p0: usize, p1: [f32; 4], p2: bool, p3: DescriptorCtx);
}


#[cfg(test)]
#[path = "descriptor_tests.rs"]
mod descriptor_tests;
