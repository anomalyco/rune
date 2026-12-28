//! Layer-pool residency and per-kind GPU resource collection helpers.

use super::super::plan::Disposition;
use super::super::*;
use crate::residency::{LayerSurfaceClass as C, LayerTally, OwnerResidency};

impl LayersRestResidencyFxExt for crate::Renderer {
    /// Populates `LayerSurfaces` and `BlurSurfaces` residency across monolithic targets, tiled
    /// `El::cache` layers, retained pools, and spares without double-counting blur scratches.
    /// Leaves out the retained damage texture; [`Self::collect_layer_surface_residency`] adds it.
    fn collect_layer_and_blur_residency(
        &self,
        layers_out: &mut OwnerResidency,
        blur_out: &mut OwnerResidency,
    ) {
        self.collect_layer_pool_residency(&mut LayerTally::new(layers_out, None), blur_out);
    }

    /// Populates every `LayerSurfaces` allocation (layer pools and the retained damage texture)
    /// through `tally`, which also records each allocation's class when a capture asks for one.
    fn collect_layer_surface_residency(
        &self,
        tally: &mut LayerTally<'_>,
        blur_out: &mut OwnerResidency,
    ) {
        self.collect_layer_pool_residency(tally, blur_out);
        if let Some((dmg_bytes, dmg_count, current)) = self.retained_damage_residency_with_count() {
            let used = if current { dmg_bytes } else { 0 };
            if current && cfg!(target_arch = "wasm32") {
                tally.add_pinned(C::RetainedDamage, dmg_bytes, used, dmg_count);
            } else {
                tally.add_evictable(C::RetainedDamage, dmg_bytes, used, dmg_count);
            }
        }
    }

    /// Populates per-kind GPU texture and buffer bytes across live, retained, and spare layer
    /// targets, shader/blur scratches, shared projection/quad slabs, and layer pipeline uniforms.
    fn collect_layer_gpu_resources(&self, out: &mut crate::residency::GpuResourceUsage) {
        use crate::residency::{GpuResourceKind as K, texture_logical_bytes};
        let mut add_target = |kind: K, t: &Target| {
            out.kind_mut(kind).add(texture_logical_bytes(&t.texture), 1);
            if let Some(s) = &t.shader {
                out.kind_mut(K::LayerShaderScratch).add(s.bytes(), 1);
                out.kind_mut(K::UniformBuffers).add(s.uniform_bytes(), 1);
            }
            if let Some(bl) = &t.blur {
                out.kind_mut(K::UniformBuffers)
                    .add(bl.uniform_bytes(), bl.uniform_allocations());
            }
        };
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        for t in fx.targets.iter().flatten().chain(
            fx.tiled
                .active
                .iter()
                .flat_map(|al| al.tiles.iter().map(|tile| &tile.target)),
        ) {
            add_target(K::LayerTargetsLive, t);
        }
        for t in fx.retained
            .iter()
            .chain(fx.tiled.retained.iter().map(|rt| &rt.target))
        {
            add_target(K::LayerTargetsRetained, t);
        }
        for t in &fx.spare {
            add_target(K::LayerTargetsSpare, t);
        }
        fx.blur_atlas.collect_gpu_resources(out);
        let pool_bytes = fx.blur_pool.bytes();
        if pool_bytes > 0 {
            out.kind_mut(K::LayerBlurScratch)
                .add(pool_bytes, fx.blur_pool.allocations());
        }
        let (proj_bytes, quad_bytes) = fx.slabs.buffer_bytes();
        if proj_bytes > 0 {
            out.kind_mut(K::UniformBuffers).add(proj_bytes, 1);
        }
        if quad_bytes > 0 {
            out.kind_mut(K::InstanceBuffers).add(quad_bytes, 1);
        }
        if let Some(m) = &fx.mask {
            out.kind_mut(K::UniformBuffers).add(m.uniform_bytes(), 1);
        }
        if let Some(c) = &fx.cutout {
            out.kind_mut(K::UniformBuffers).add(c.uniform_bytes(), 1);
        }
        if let Some(mb) = &fx.motion_blur {
            out.kind_mut(K::UniformBuffers).add(mb.uniform_bytes(), 1);
        }
        fx.drop_shadow.collect_gpu_resources(out);
        if let Some(re) = &fx.render_effect {
            let aux = re.aux_bytes();
            if aux > 0 {
                out.kind_mut(K::LayerBlurScratch).add(aux, re.aux_allocations());
            }
            let ub = re.uniform_bytes();
            if ub > 0 {
                out.kind_mut(K::UniformBuffers).add(ub, 1);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersRestResidencyFxExt {
    fn collect_layer_and_blur_residency(&self, p0: &mut OwnerResidency, p1: &mut OwnerResidency);
    fn collect_layer_surface_residency(&self, p0: &mut LayerTally<'_>, p1: &mut OwnerResidency);
    fn collect_layer_gpu_resources(&self, p0: &mut crate::residency::GpuResourceUsage);
}

impl LayersRestResidencyPrivFxExt for crate::Renderer {

    fn collect_layer_pool_residency(
        &self,
        tally: &mut LayerTally<'_>,
        blur_out: &mut OwnerResidency,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let base_bytes = |t: &Target| crate::residency::texture_logical_bytes(&t.texture);
        let mut active_count = 0u64;
        let mut retained_count = 0u64;
        for (index, slot) in fx.targets.iter().enumerate() {
            let Some(t) = slot else { continue };
            active_count += 1;
            let b = base_bytes(t);
            tally.add_pinned(C::ActiveMonolithic, b, b, 1);
            let cached = matches!(
                fx.planner.dispositions.get(index),
                Some(Disposition::Cached { .. })
            );
            if let Some(s) = &t.shader {
                if cached {
                    tally.add_evictable(C::ShaderScratch, s.bytes(), 0, 1);
                } else {
                    tally.add_pinned(C::ShaderScratch, s.bytes(), s.bytes(), 1);
                }
            }
        }
        for t in fx.tiled
            .active
            .iter()
            .flat_map(|al| al.tiles.iter().map(|tile| &tile.target))
        {
            active_count += 1;
            let b = base_bytes(t);
            tally.add_pinned(C::ActiveTiled, b, b, 1);
            if let Some(s) = &t.shader {
                tally.add_evictable(C::ShaderScratch, s.bytes(), 0, 1);
            }
        }
        let mut add_evictable = |class: C, t: &Target, used_base: bool| {
            let b = base_bytes(t);
            tally.add_evictable(class, b, if used_base { b } else { 0 }, 1);
            if let Some(s) = &t.shader {
                tally.add_evictable(C::ShaderScratch, s.bytes(), 0, 1);
            }
        };
        for t in &fx.retained {
            retained_count += 1;
            add_evictable(C::RetainedMonolithic, t, true);
        }
        for rt in &fx.tiled.retained {
            retained_count += 1;
            add_evictable(C::RetainedTiled, &rt.target, true);
        }
        for t in &fx.spare {
            add_evictable(C::Spare, t, false);
        }
        let pool_bytes = fx.blur_pool.bytes();
        if pool_bytes > 0 {
            let pool_allocs = fx.blur_pool.allocations();
            if fx.has_active_render_blur() {
                blur_out.add_pinned(pool_bytes, pool_bytes, pool_allocs);
            } else {
                blur_out.add_evictable(pool_bytes, 0, pool_allocs);
            }
        }
        active_count = active_count.saturating_add(fx.blur_atlas.collect_residency(tally));
        let sfb = &fx.scroll_fade_blur;
        active_count = active_count.saturating_add(
            tally.attribute(C::ScrollFadeBlur, |l| sfb.collect_residency(l, blur_out)),
        );
        fx.drop_shadow.collect_residency(blur_out);
        let (proj_bytes, quad_bytes) = fx.slabs.buffer_bytes();
        let slab_bytes = proj_bytes.saturating_add(quad_bytes);
        let slab_allocs = u32::from(proj_bytes > 0) + u32::from(quad_bytes > 0);
        if slab_allocs > 0 {
            let used_slots = active_count.saturating_add(retained_count);
            let proj_used = used_slots
                .saturating_mul(fx.slabs.proj_stride())
                .min(proj_bytes);
            let quad_used = used_slots.saturating_mul(slab::QUAD_STRIDE).min(quad_bytes);
            let slab_used = proj_used.saturating_add(quad_used);
            if active_count > 0 {
                tally.add_pinned(C::SharedSlabs, slab_bytes, slab_used, slab_allocs);
            } else {
                tally.add_evictable(C::SharedSlabs, slab_bytes, slab_used, slab_allocs);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersRestResidencyPrivFxExt {
    fn collect_layer_pool_residency(&self, p0: &mut LayerTally<'_>, p1: &mut OwnerResidency);
}
