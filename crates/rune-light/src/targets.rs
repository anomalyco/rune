//! The renderer's size-dependent textures and the bind groups that read them.

#![forbid(unsafe_code)]

use super::*;

/// Length and 64-bit `DefaultHasher` digest of a tightly packed, zero-padding byte slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SliceDigest {
    len: usize,
    hash: u64,
}

/// Computes a bit-exact length and 64-bit SipHash digest (`DefaultHasher`) for `bytes`.
pub(crate) fn slice_digest(bytes: &[u8]) -> SliceDigest {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(bytes);
    SliceDigest { len: bytes.len(), hash: hasher.finish() }
}

/// Writes `bytes` into `buffer` at offset 0 only when non-empty and its digest differs from `cached`.
pub(crate) fn upload_slice_if_changed(
    staging: &rune_staging::Staging,
    buffer: &rune_gpu::Buffer,
    bytes: &[u8],
    cached: &mut Option<SliceDigest>,
) {
    if bytes.is_empty() {
        return;
    }
    let digest = slice_digest(bytes);
    if *cached == Some(digest) {
        return;
    }
    staging.write_buffer(buffer, 0, bytes);
    *cached = Some(digest);
}

/// Cached upload state for two storage slices and one `U`-byte uniform buffer, invalidated on
/// buffer reallocation or when `Staging::lost` advances.
///
/// On staged backends, callers must submit encoders in recording order (or drop an abandoned
/// encoder before recording the next): abandoning frame A's encoder *after* recording frame B into
/// a separate encoder before submitting B can cause B to skip A's upload; [`Self::sync_lost`]
/// repairs subsequent recordings once A's encoder drops and `Staging::lost` increments.
pub(crate) struct UploadCache<const U: usize> {
    lost: u64,
    pub(crate) a: Option<SliceDigest>,
    pub(crate) b: Option<SliceDigest>,
    pub(crate) c: Option<SliceDigest>,
    uniform: Option<[u8; U]>,
}

impl<const U: usize> UploadCache<U> {
    pub(crate) const fn new() -> Self {
        Self { lost: 0, a: None, b: None, c: None, uniform: None }
    }

    pub(crate) fn sync_lost(&mut self, lost: u64) {
        if lost != self.lost {
            *self = Self { lost, ..Self::new() };
        }
    }

    /// Writes the `U`-byte uniform slice when its bytes changed since the last cached upload
    /// (subject to the struct-level in-order encoder submission contract on staged backends).
    pub(crate) fn write_uniform(&mut self, staging: &rune_staging::Staging, buffer: &rune_gpu::Buffer, bytes: &[u8]) {
        let mut raw = [0u8; U];
        raw.copy_from_slice(bytes);
        if self.uniform.as_ref() != Some(&raw) {
            staging.write_buffer(buffer, 0, &raw);
            self.uniform = Some(raw);
        }
    }
}

pub(crate) struct Targets {
    pub(crate) vis_tex: rune_gpu::Texture,
    pub(crate) gb0: rune_gpu::TextureView,
    pub(crate) gb1: rune_gpu::TextureView,
    pub(crate) field: rune_gpu::TextureView,
    pub(crate) vis: rune_gpu::TextureView,
    pub(crate) air: rune_gpu::TextureView,
    pub(crate) field_bg: rune_gpu::BindGroup,
    pub(crate) shadow_bg: rune_gpu::BindGroup,
    /// GI's textures, allocated while GI runs and released when idle.
    pub(crate) gi: Option<GiTargets>,
    /// Last uploaded `prims` (`a`), `lights` (`b`), and `FrameU` (`uniform`, 144 bytes).
    pub(crate) uploads: UploadCache<144>,
}

pub(crate) struct GiTargets {
    pub(crate) scene_emit: rune_gpu::TextureView,
    pub(crate) scene_occ: rune_gpu::TextureView,
    /// Merged radiance per cascade level (index = level).
    pub(crate) levels: Vec<rune_gpu::TextureView>,
    /// Each level's own interval without the merge: black until `inspect` is first on, then written while it's on.
    pub(crate) own: Vec<rune_gpu::TextureView>,
    pub(crate) fluence: rune_gpu::TextureView,
    pub(crate) cascade_bgs: Vec<rune_gpu::BindGroup>,
    pub(crate) own_bgs: Vec<rune_gpu::BindGroup>,
    pub(crate) fluence_bg: rune_gpu::BindGroup,
}

impl LightRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn targets(
        device: &rune_gpu::Device,
        w: u32,
        h: u32,
        fsz: (u32, u32),
        uniforms: &rune_gpu::Buffer,
        prims: &rune_gpu::Buffer,
        lights: &rune_gpu::Buffer,
        sampler: &rune_gpu::Sampler,
        [field_bgl, shadow_bgl]: [&rune_gpu::BindGroupLayout; 2],
    ) -> Targets {
        use rune_gpu::TextureFormat as Tf;
        use rune_gpu::TextureUsages as U;
        let rt = U::RENDER_ATTACHMENT | U::TEXTURE_BINDING;
        let st = U::STORAGE_BINDING | U::TEXTURE_BINDING | U::COPY_SRC;
        let gb0 = texture(device, "gb0", w, h, 1, Tf::Rgba16Float, rt).create_view(&Default::default());
        let gb1 = texture(device, "gb1", w, h, 1, Tf::R32Uint, rt).create_view(&Default::default());
        let field = texture(device, "field", fsz.0, fsz.1, 1, Tf::Rgba16Float, st).create_view(&Default::default());
        let arr = |label| {
            let t = texture(device, label, fsz.0, fsz.1, 2, Tf::Rgba16Float, st);
            let v = t.create_view(&rune_gpu::TextureViewDescriptor { dimension: Some(rune_gpu::TextureViewDimension::D2Array), ..Default::default() });
            (t, v)
        };
        let (vis_tex, vis) = arr("vis");
        let (_, air) = arr("air");
        let smp = rune_gpu::BindingResource::Sampler(sampler);
        // `lights` stands in for the lazily allocated polygon edge buffer until polygons are drawn.
        let field_bg = bind(
            device,
            field_bgl,
            [frame_binding(uniforms), prims.as_entire_binding(), tv(&field), lights.as_entire_binding()],
        );
        let shadow_bg = bind(device, shadow_bgl, [frame_binding(uniforms), lights.as_entire_binding(), tv(&field), smp, tv(&gb0), tv(&vis), tv(&air)]);
        Targets { vis_tex, gb0, gb1, field, vis, air, field_bg, shadow_bg, gi: None, uploads: UploadCache::new() }
    }

    /// GI's textures and bind groups, allocated lazily while GI runs.
    pub(crate) fn gi_targets(&mut self, device: &rune_gpu::Device) {
        if self.t.gi.is_some() {
            return;
        }
        use rune_gpu::TextureFormat as Tf;
        let st = rune_gpu::TextureUsages::STORAGE_BINDING | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_SRC;
        let gsz = self.gi_size;
        let scene_emit = texture(device, "gi emit", gsz.0, gsz.1, 1, Tf::Rgba16Float, st).create_view(&Default::default());
        let scene_occ = texture(device, "gi occ", gsz.0, gsz.1, 1, Tf::Rgba16Float, st).create_view(&Default::default());
        let level = |label| texture(device, label, gsz.0 * 2, gsz.1 * 2, 1, Tf::Rgba16Float, st).create_view(&Default::default());
        let levels: Vec<rune_gpu::TextureView> = (0..CASCADES).map(|_| level("cascade")).collect();
        let fluence = texture(device, "fluence", gsz.0, gsz.1, 1, Tf::Rgba16Float, st).create_view(&Default::default());
        let (t, black, uniforms, u_stride) = (&self.t, &self.black, &self.uniforms, self.u_stride);
        let smp = rune_gpu::BindingResource::Sampler(&self.sampler);
        // Dispatched top cascade first; each level reads the merged level above it.
        let cascade_bgs = (0..CASCADES as usize)
            .rev()
            .map(|n| {
                let upper = if n + 1 < CASCADES as usize { &levels[n + 1] } else { black };
                bind(
                    device,
                    &self.cascade_bgl,
                    [
                        uniform_binding(uniforms, cascade_slot_offset(u_stride, n, true), std::mem::size_of::<Cascade>() as u64),
                        tv(&scene_emit),
                        tv(&scene_occ),
                        tv(&t.field),
                        smp.clone(),
                        tv(upper),
                        tv(&levels[n]),
                        tv(&t.gb0),
                    ],
                )
            })
            .collect();
        let fluence_bg = bind(device, &self.fluence_bgl, [tv(&levels[0]), tv(&fluence)]);
        let own = vec![black.clone(); CASCADES as usize];
        self.t.gi = Some(GiTargets { scene_emit, scene_occ, levels, own, fluence, cascade_bgs, own_bgs: Vec::new(), fluence_bg });
    }

    /// The per-level textures for `inspect`, allocated lazily while `inspect` is on with GI.
    pub(crate) fn own_targets(&mut self, device: &rune_gpu::Device) {
        let Some(g) = self.t.gi.as_ref().filter(|g| g.own_bgs.is_empty()) else { return };
        let st = rune_gpu::TextureUsages::STORAGE_BINDING | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_SRC;
        let (gw, gh) = (self.gi_size.0 * 2, self.gi_size.1 * 2);
        let own: Vec<rune_gpu::TextureView> =
            (0..CASCADES).map(|_| texture(device, "cascade own", gw, gh, 1, rune_gpu::TextureFormat::Rgba16Float, st).create_view(&Default::default())).collect();
        let (t, uniforms, u_stride) = (&self.t, &self.uniforms, self.u_stride);
        let smp = rune_gpu::BindingResource::Sampler(&self.sampler);
        let own_bgs = (0..CASCADES as usize)
            .rev()
            .map(|n| {
                bind(
                    device,
                    &self.cascade_bgl,
                    [
                        uniform_binding(uniforms, cascade_slot_offset(u_stride, n, false), std::mem::size_of::<Cascade>() as u64),
                        tv(&g.scene_emit),
                        tv(&g.scene_occ),
                        tv(&t.field),
                        smp.clone(),
                        tv(&self.black),
                        tv(&own[n]),
                        tv(&t.gb0),
                    ],
                )
            })
            .collect();
        if let Some(g) = self.t.gi.as_mut() {
            g.own = own;
            g.own_bgs = own_bgs;
        }
    }

    /// Releases GI's textures and the cached bind groups that reference them when GI is inactive.
    pub(crate) fn release_gi_targets(&mut self) {
        if self.t.gi.is_some() {
            self.t.gi = None;
            self.scene_bg.clear();
            self.comp_bg.clear();
        }
    }

    /// Releases the per-level `inspect` cascade textures when inspection is off, restoring the
    /// `1×1` black stand-in slice so [`Self::inspect`] keeps `CASCADES` valid views.
    pub(crate) fn release_own_targets(&mut self) {
        if let Some(g) = self.t.gi.as_mut().filter(|g| !g.own_bgs.is_empty()) {
            g.own = self.blacks.clone();
            g.own_bgs.clear();
        }
    }

    /// Active polygon edge buffer, or `lights` as an unused read-only storage stand-in while empty.
    #[inline]
    pub(crate) fn poly_buffer(&self) -> &rune_gpu::Buffer {
        self.poly_edges.as_ref().map_or(&self.lights, rune_staging::GrowBuffer::buffer)
    }

    /// After `prims` or `poly_edges` was reallocated: rebuild the bind groups that bind them.
    pub(crate) fn rebind_prims(&mut self, device: &rune_gpu::Device) {
        let poly = self.poly_buffer().as_entire_binding();
        self.gbuf_bg = bind(device, &self.gbuf_bgl, [frame_binding(&self.uniforms), self.prims.as_entire_binding(), poly.clone()]);
        self.t.field_bg = bind(device, &self.field_bgl, [frame_binding(&self.uniforms), self.prims.as_entire_binding(), tv(&self.t.field), poly]);
    }
}

#[cfg(test)]
mod upload_cache_tests {
    use super::{UploadCache, slice_digest};

    #[test]
    fn slice_digest_distinguishes_bytes_length_and_signed_zero() {
        let a = slice_digest(&[1, 2, 3, 4]);
        let b = slice_digest(&[1, 2, 3, 5]);
        let c = slice_digest(&[1, 2, 3, 4, 0]);
        assert_eq!(a, slice_digest(&[1, 2, 3, 4]));
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(slice_digest(&0.0f32.to_ne_bytes()), slice_digest(&(-0.0f32).to_ne_bytes()));
    }

    #[test]
    fn upload_cache_sync_lost_invalidates_only_on_change() {
        let mut cache: UploadCache<16> = UploadCache::new();
        cache.a = Some(slice_digest(&[1, 2, 3, 4]));
        cache.b = Some(slice_digest(&[5, 6, 7, 8]));
        cache.uniform = Some([7u8; 16]);
        cache.sync_lost(0);
        assert!(cache.a.is_some() && cache.b.is_some() && cache.uniform.is_some());
        cache.sync_lost(1);
        assert!(cache.a.is_none() && cache.b.is_none() && cache.uniform.is_none());
    }
}
