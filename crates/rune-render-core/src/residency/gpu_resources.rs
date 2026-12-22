//! Fine-grained GPU texture and buffer byte accounting by resource kind.
//!
//! Provides a zero-allocation, `Copy` snapshot ([`GpuResourceUsage`]) of logical GPU device bytes
//! and allocation counts owned by a [`Renderer`], separated cleanly into GPU textures and GPU
//! buffers across every Rune resource kind (live/retained/spare layer targets, shader and blur
//! scratches, retained partial-damage copy, backdrop copies and blur pyramid, glyph mask atlas,
//! Windfoil outline store, image atlas, native surface imports, instance/vertex buffers, uniform
//! buffers, and staging rings).
//!
//! All values report **logical** GPU backing bytes (`Σmip max(1, w >> i) * max(1, h >> i) * layers
//! * bpp` for textures; `wgpu::Buffer::size()` for buffers), never OS process RSS or Rust CPU heap.

pub use rune_core::gpu_resources::{
    GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage,
};

use super::super::{Renderer, variant};
use super::texture_logical_bytes;

impl Renderer {
    /// Zero-allocation breakdown of GPU texture and buffer bytes held by this renderer (`window_id = 0`).
    ///
    /// Costs nothing on frames that do not call it; walks the renderer's live pools on demand.
    pub fn gpu_resource_usage(&self) -> GpuResourceUsage {
        self.gpu_resource_usage_for(0)
    }

    /// Zero-allocation breakdown of GPU texture and buffer bytes held by this renderer for `window_id`.
    pub fn gpu_resource_usage_for(&self, window_id: u64) -> GpuResourceUsage {
        let mut out = GpuResourceUsage::new(self.device_key().as_u64(), window_id);
        self.collect_layer_gpu_resources(&mut out);

        if let Some((dmg_bytes, dmg_count, _)) = self.retained_damage_residency_with_count() {
            out.kind_mut(GpuResourceKind::DamageCopy).add(dmg_bytes, dmg_count);
        }
        for bd in &self.backdrops {
            out.kind_mut(GpuResourceKind::BackdropCopies)
                .add(texture_logical_bytes(&bd.texture), 1);
        }
        if let Some(bb) = &self.backdrop_blur {
            let (tex_bytes, tex_count, uni_bytes, uni_count) = bb.gpu_resource_bytes();
            out.kind_mut(GpuResourceKind::BackdropBlurPyramid)
                .add(tex_bytes, tex_count);
            out.kind_mut(GpuResourceKind::UniformBuffers)
                .add(uni_bytes, uni_count);
        }
        if let Some(sp) = self.layers.scaled_pad.as_deref() {
            let (tex_bytes, uni_bytes, vb_bytes) = sp.residency_bytes();
            out.kind_mut(GpuResourceKind::BackdropCopies).add(tex_bytes, 1);
            out.kind_mut(GpuResourceKind::UniformBuffers).add(uni_bytes, 1);
            out.kind_mut(GpuResourceKind::InstanceBuffers).add(vb_bytes, 1);
        }

        let glyph = out.kind_mut(GpuResourceKind::GlyphAtlas);
        glyph.add(texture_logical_bytes(&self.atlas), 1);
        for (tex, _) in &self.atlas_pages {
            glyph.add(texture_logical_bytes(tex), 1);
        }
        if let variant::Uber::Windfoil { outlines, fill, .. } = &self.uber {
            out.kind_mut(GpuResourceKind::GlyphOutlines)
                .add(texture_logical_bytes(outlines), 1);
            let (proj_bytes, proj_count, inst_bytes, inst_count) = fill.buffer_breakdown();
            out.kind_mut(GpuResourceKind::UniformBuffers)
                .add(proj_bytes, proj_count);
            out.kind_mut(GpuResourceKind::InstanceBuffers)
                .add(inst_bytes, inst_count);
        }

        let images = out.kind_mut(GpuResourceKind::ImageAtlas);
        images.add(texture_logical_bytes(&self.stand_in), 1);
        self.for_each_unique_image_texture(|_, tex| {
            images.add(texture_logical_bytes(tex), 1);
        });

        #[cfg(feature = "media")]
        {
            let native = out.kind_mut(GpuResourceKind::NativeSurfaces);
            if let Some(sr) = &self.surfaces {
                let r = sr.residency();
                native.add(r.allocated_bytes, r.allocations);
            }
            if let Some(imp) = &self.surface_importer {
                let r = imp.residency();
                native.add(r.allocated_bytes, r.allocations);
            }
        }

        let st = self.uploads.staging_residency();
        out.kind_mut(GpuResourceKind::StagingBuffers)
            .add(st.allocated_bytes, st.allocations);

        let ib = out.kind_mut(GpuResourceKind::InstanceBuffers);
        ib.add(self.instances.buffer().size(), 1);
        if let Some((alloc, _)) = self.uploads.chunk_buffer_residency() {
            ib.add(alloc, 1);
        }
        if let Some(cg) = self.compact_glyphs.active() {
            let (vb_alloc, _, _, _) = cg.buffer_residency();
            ib.add(vb_alloc, 1);
        }
        #[cfg(not(any(feature = "uber-shaders", test)))]
        if let Some(bytes) = self.compact_glyphs.flat_shadows().and_then(|fs| fs.allocated_gpu_bytes()) {
            ib.add(bytes, 1);
        }
        if let Some(cq) = self.clear_quad.get() {
            ib.add(cq.size(), 1);
        }

        let ub = out.kind_mut(GpuResourceKind::UniformBuffers);
        ub.add(self.globals.size(), 1);
        ub.add(self.spatial_buf.size(), 1);
        if let Some(cg) = self.compact_glyphs.active() {
            let (_, _, sb_alloc, _) = cg.buffer_residency();
            ub.add(sb_alloc, 1);
        }

        out
    }
}
