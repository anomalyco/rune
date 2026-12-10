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
        let base_bytes = |t: &Target| crate::render::residency::texture_logical_bytes(&t.texture)
            .saturating_add(t.projection.size()).saturating_add(t.quad.size());
        for (index, slot) in self.layers.targets.iter().enumerate() {
            let Some(t) = slot else { continue };
            let b = base_bytes(t);
            layers_out.add_pinned(b, b, 3);
            let cached = matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Cached { .. }));
            if let Some(s) = &t.shader {
                if cached { layers_out.add_evictable(s.bytes(), 0, 1); } else { layers_out.add_pinned(s.bytes(), s.bytes(), 1); }
            }
            if let Some(bl) = &t.blur {
                if cached { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); } else { blur_out.add_pinned(bl.bytes(), bl.bytes(), bl.allocations()); }
            }
        }
        for t in self.layers.tiled.active.iter().flat_map(|al| al.tiles.iter().map(|tile| &tile.target)) {
            let b = base_bytes(t);
            layers_out.add_pinned(b, b, 3);
            if let Some(s) = &t.shader { layers_out.add_evictable(s.bytes(), 0, 1); }
            if let Some(bl) = &t.blur { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); }
        }
        let mut add_evictable = |t: &Target, used_base: bool| {
            let b = base_bytes(t);
            layers_out.add_evictable(b, if used_base { b } else { 0 }, 3);
            if let Some(s) = &t.shader { layers_out.add_evictable(s.bytes(), 0, 1); }
            if let Some(bl) = &t.blur { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); }
        };
        for t in self.layers.retained.iter().chain(self.layers.tiled.retained.iter().map(|rt| &rt.target)) {
            add_evictable(t, true);
        }
        for t in &self.layers.spare { add_evictable(t, false); }
        self.layers.scroll_fade_blur.collect_residency(layers_out, blur_out);
    }

    /// Populates per-kind GPU texture and buffer bytes across live, retained, and spare layer
    /// targets, shader/blur scratches, and layer pipeline uniform slabs.
    pub(in crate::render) fn collect_layer_gpu_resources(
        &self,
        out: &mut crate::render::residency::GpuResourceUsage,
    ) {
        use crate::render::residency::{GpuResourceKind as K, texture_logical_bytes};
        let mut add_target = |kind: K, t: &Target| {
            out.kind_mut(kind).add(texture_logical_bytes(&t.texture), 1);
            out.kind_mut(K::UniformBuffers).add(t.projection.size(), 1);
            out.kind_mut(K::InstanceBuffers).add(t.quad.size(), 1);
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
        if let Some(m) = &self.layers.mask {
            out.kind_mut(K::UniformBuffers).add(m.uniform_bytes(), 1);
        }
        if let Some(mb) = &self.layers.motion_blur {
            out.kind_mut(K::UniformBuffers).add(mb.uniform_bytes(), 1);
        }
    }
}