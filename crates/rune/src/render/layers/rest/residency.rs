//! Layer-pool residency and per-kind GPU resource collection helpers.

use super::super::plan::Disposition;
use super::super::*;

impl Renderer {
    /// Populates `LayerSurfaces` and `BlurSurfaces` residency across monolithic targets, tiled
    /// `El::cache` layers, retained pools, and spares without double-counting blur scratches.
    pub(in crate::render) fn collect_layer_and_blur_residency(
        &self,
        layers_out: &mut crate::render::residency::OwnerResidency,
        blur_out: &mut crate::render::residency::OwnerResidency,
    ) {
        let base_bytes = |t: &Target| crate::render::residency::texture_logical_bytes(&t.texture);
        let mut active_count = 0u64;
        let mut retained_count = 0u64;
        for (index, slot) in self.layers.targets.iter().enumerate() {
            let Some(t) = slot else { continue };
            active_count += 1;
            let b = base_bytes(t);
            layers_out.add_pinned(b, b, 1);
            let cached = matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Cached { .. }));
            if let Some(s) = &t.shader {
                if cached { layers_out.add_evictable(s.bytes(), 0, 1); } else { layers_out.add_pinned(s.bytes(), s.bytes(), 1); }
            }
            if let Some(bl) = &t.blur {
                if cached { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); } else { blur_out.add_pinned(bl.bytes(), bl.bytes(), bl.allocations()); }
            }
        }
        for t in self.layers.tiled.active.iter().flat_map(|al| al.tiles.iter().map(|tile| &tile.target)) {
            active_count += 1;
            let b = base_bytes(t);
            layers_out.add_pinned(b, b, 1);
            if let Some(s) = &t.shader { layers_out.add_evictable(s.bytes(), 0, 1); }
            if let Some(bl) = &t.blur { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); }
        }
        let mut add_evictable = |t: &Target, used_base: bool| {
            let b = base_bytes(t);
            layers_out.add_evictable(b, if used_base { b } else { 0 }, 1);
            if let Some(s) = &t.shader { layers_out.add_evictable(s.bytes(), 0, 1); }
            if let Some(bl) = &t.blur { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); }
        };
        for t in self.layers.retained.iter().chain(self.layers.tiled.retained.iter().map(|rt| &rt.target)) {
            retained_count += 1;
            add_evictable(t, true);
        }
        for t in &self.layers.spare { add_evictable(t, false); }
        active_count = active_count.saturating_add(
            self.layers.scroll_fade_blur.collect_residency(layers_out, blur_out),
        );
        let (proj_bytes, quad_bytes) = self.layers.slabs.buffer_bytes();
        let slab_bytes = proj_bytes.saturating_add(quad_bytes);
        let slab_allocs = u32::from(proj_bytes > 0) + u32::from(quad_bytes > 0);
        if slab_allocs > 0 {
            let used_slots = active_count.saturating_add(retained_count);
            let proj_used = used_slots
                .saturating_mul(self.layers.slabs.proj_stride())
                .min(proj_bytes);
            let quad_used = used_slots
                .saturating_mul(slab::QUAD_STRIDE)
                .min(quad_bytes);
            let slab_used = proj_used.saturating_add(quad_used);
            if active_count > 0 {
                layers_out.add_pinned(slab_bytes, slab_used, slab_allocs);
            } else {
                layers_out.add_evictable(slab_bytes, slab_used, slab_allocs);
            }
        }
    }

    /// Populates per-kind GPU texture and buffer bytes across live, retained, and spare layer
    /// targets, shader/blur scratches, shared projection/quad slabs, and layer pipeline uniforms.
    pub(in crate::render) fn collect_layer_gpu_resources(
        &self,
        out: &mut crate::render::residency::GpuResourceUsage,
    ) {
        use crate::render::residency::{GpuResourceKind as K, texture_logical_bytes};
        let mut add_target = |kind: K, t: &Target| {
            out.kind_mut(kind).add(texture_logical_bytes(&t.texture), 1);
            if let Some(s) = &t.shader {
                out.kind_mut(K::LayerShaderScratch).add(s.bytes(), 1);
                out.kind_mut(K::UniformBuffers).add(s.uniform_bytes(), 1);
            }
            if let Some(bl) = &t.blur {
                out.kind_mut(K::LayerBlurScratch).add(bl.bytes(), bl.allocations());
                out.kind_mut(K::UniformBuffers)
                    .add(bl.uniform_bytes(), bl.uniform_allocations());
            }
        };
        for t in self.layers.targets.iter().flatten().chain(
            self.layers
                .tiled
                .active
                .iter()
                .flat_map(|al| al.tiles.iter().map(|tile| &tile.target)),
        ) {
            add_target(K::LayerTargetsLive, t);
        }
        for t in self
            .layers
            .retained
            .iter()
            .chain(self.layers.tiled.retained.iter().map(|rt| &rt.target))
        {
            add_target(K::LayerTargetsRetained, t);
        }
        for t in &self.layers.spare {
            add_target(K::LayerTargetsSpare, t);
        }
        let (proj_bytes, quad_bytes) = self.layers.slabs.buffer_bytes();
        if proj_bytes > 0 {
            out.kind_mut(K::UniformBuffers).add(proj_bytes, 1);
        }
        if quad_bytes > 0 {
            out.kind_mut(K::InstanceBuffers).add(quad_bytes, 1);
        }
        if let Some(m) = &self.layers.mask {
            out.kind_mut(K::UniformBuffers).add(m.uniform_bytes(), 1);
        }
        if let Some(mb) = &self.layers.motion_blur {
            out.kind_mut(K::UniformBuffers).add(mb.uniform_bytes(), 1);
        }
    }
}