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

use std::fmt::Write as _;

use super::texture_logical_bytes;
use super::super::{Renderer, variant};

/// Coarse GPU allocation class separating textures from buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GpuResourceClass {
    /// 2D GPU textures (render targets, atlases, damage copies, blur pyramids, imported planes).
    Texture,
    /// GPU buffers (instance/vertex buffers, uniform buffers, mapped staging rings).
    Buffer,
}

impl GpuResourceClass {
    /// Stable snake_case identifier for logs and diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Texture => "texture",
            Self::Buffer => "buffer",
        }
    }
}

/// Distinct kinds of GPU textures and buffers owned by a Rune [`Renderer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GpuResourceKind {
    /// Active isolated layer render target textures for the current frame (monolithic + tiled).
    LayerTargetsLive = 0,
    /// Retained offscreen `El::cache` layer textures kept across frames (monolithic + tiled).
    LayerTargetsRetained = 1,
    /// Pooled spare layer target textures parked for reuse (`Layers::spare`).
    LayerTargetsSpare = 2,
    /// Offscreen scratch textures allocated for custom `El::shader` layers.
    LayerShaderScratch = 3,
    /// Gaussian layer blur scratch and reduced-resolution work textures (`layer_blur`).
    LayerBlurScratch = 4,
    /// Full-window retained `"last frame"` partial-damage texture (`damaged`).
    DamageCopy = 5,
    /// Pooled backdrop copy textures for backdrop effects and `El::backdrop_blur`.
    BackdropCopies = 6,
    /// Dual-mip backdrop blur pyramid textures and 1x1 stand-in textures (`backdrop_blur`).
    BackdropBlurPyramid = 7,
    /// GPU glyph mask atlas pages (`R8Unorm`, page 0 and secondary pages).
    GlyphAtlas = 8,
    /// Windfoil GPU glyph outline store texture (`Rgba32Uint`).
    GlyphOutlines = 9,
    /// GPU image atlas shelf/standalone textures and 1x1 stand-in texture.
    ImageAtlas = 10,
    /// Imported native-surface GPU texture planes (video / external compositor surfaces).
    NativeSurfaces = 11,
    /// GPU instance/vertex buffers (main instances, clear quad, Windfoil fill instances, layer quads).
    InstanceBuffers = 12,
    /// GPU uniform buffers (globals, layer projections, blur/shader/mask/motion-blur/fill uniforms).
    UniformBuffers = 13,
    /// Mapped GPU upload staging ring buffers (`staging` and compositor `frame_writes`).
    StagingBuffers = 14,
}

impl GpuResourceKind {
    /// Number of tracked GPU resource kinds.
    pub const COUNT: usize = 15;

    /// Every tracked GPU resource kind in canonical slot order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::LayerTargetsLive,
        Self::LayerTargetsRetained,
        Self::LayerTargetsSpare,
        Self::LayerShaderScratch,
        Self::LayerBlurScratch,
        Self::DamageCopy,
        Self::BackdropCopies,
        Self::BackdropBlurPyramid,
        Self::GlyphAtlas,
        Self::GlyphOutlines,
        Self::ImageAtlas,
        Self::NativeSurfaces,
        Self::InstanceBuffers,
        Self::UniformBuffers,
        Self::StagingBuffers,
    ];

    /// Canonical array index into [`GpuResourceUsage::kinds`].
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Stable snake_case identifier for logs and metrics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LayerTargetsLive => "layer_targets_live",
            Self::LayerTargetsRetained => "layer_targets_retained",
            Self::LayerTargetsSpare => "layer_targets_spare",
            Self::LayerShaderScratch => "layer_shader_scratch",
            Self::LayerBlurScratch => "layer_blur_scratch",
            Self::DamageCopy => "damage_copy",
            Self::BackdropCopies => "backdrop_copies",
            Self::BackdropBlurPyramid => "backdrop_blur_pyramid",
            Self::GlyphAtlas => "glyph_atlas",
            Self::GlyphOutlines => "glyph_outlines",
            Self::ImageAtlas => "image_atlas",
            Self::NativeSurfaces => "native_surfaces",
            Self::InstanceBuffers => "instance_buffers",
            Self::UniformBuffers => "uniform_buffers",
            Self::StagingBuffers => "staging_buffers",
        }
    }

    /// Whether this kind accounts for GPU textures or GPU buffers.
    #[inline]
    pub const fn class(self) -> GpuResourceClass {
        match self {
            Self::LayerTargetsLive
            | Self::LayerTargetsRetained
            | Self::LayerTargetsSpare
            | Self::LayerShaderScratch
            | Self::LayerBlurScratch
            | Self::DamageCopy
            | Self::BackdropCopies
            | Self::BackdropBlurPyramid
            | Self::GlyphAtlas
            | Self::GlyphOutlines
            | Self::ImageAtlas
            | Self::NativeSurfaces => GpuResourceClass::Texture,
            Self::InstanceBuffers | Self::UniformBuffers | Self::StagingBuffers => {
                GpuResourceClass::Buffer
            }
        }
    }

    /// Returns `true` when this kind represents GPU textures.
    #[inline]
    pub const fn is_texture(self) -> bool {
        matches!(self.class(), GpuResourceClass::Texture)
    }

    /// Returns `true` when this kind represents GPU buffers.
    #[inline]
    pub const fn is_buffer(self) -> bool {
        matches!(self.class(), GpuResourceClass::Buffer)
    }
}

/// Logical GPU byte total and allocation count for one [`GpuResourceKind`] or aggregate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuResourceBytes {
    /// Total logical GPU backing bytes currently allocated.
    pub bytes: u64,
    /// Number of distinct GPU textures or buffers currently allocated.
    pub count: u32,
}

impl GpuResourceBytes {
    /// Zero bytes and zero allocations.
    pub const ZERO: Self = Self { bytes: 0, count: 0 };

    /// Adds `bytes` and `count` using saturating arithmetic.
    #[inline]
    pub fn add(&mut self, bytes: u64, count: u32) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.count = self.count.saturating_add(count);
    }

    /// Accumulates `other` into `self` using saturating arithmetic.
    #[inline]
    pub fn add_assign(&mut self, other: Self) {
        self.add(other.bytes, other.count);
    }

    /// Returns `true` when both `bytes` and `count` are zero.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.bytes == 0 && self.count == 0
    }
}

/// Zero-allocation snapshot of a renderer's GPU texture and buffer bytes broken down by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuResourceUsage {
    /// Monotonic GPU device epoch (`DeviceKey::as_u64()`); `0` when detached.
    pub device_epoch: u64,
    /// Stable per-window identifier (`0` for standalone/headless renderer snapshots).
    pub window_id: u64,
    /// Per-kind logical GPU bytes and counts indexed by [`GpuResourceKind::index`].
    pub kinds: [GpuResourceBytes; GpuResourceKind::COUNT],
}

impl GpuResourceUsage {
    /// Creates an empty snapshot for `(device_epoch, window_id)`.
    #[inline]
    pub const fn new(device_epoch: u64, window_id: u64) -> Self {
        Self {
            device_epoch,
            window_id,
            kinds: [GpuResourceBytes::ZERO; GpuResourceKind::COUNT],
        }
    }

    /// Returns the bytes and allocation count recorded for `kind`.
    #[inline]
    pub const fn kind(&self, kind: GpuResourceKind) -> GpuResourceBytes {
        self.kinds[kind.index()]
    }

    /// Returns the logical GPU bytes recorded for `kind`.
    #[inline]
    pub const fn bytes(&self, kind: GpuResourceKind) -> u64 {
        self.kinds[kind.index()].bytes
    }

    /// Returns the allocation count recorded for `kind`.
    #[inline]
    pub const fn count(&self, kind: GpuResourceKind) -> u32 {
        self.kinds[kind.index()].count
    }

    /// Mutable access to one kind slot for building snapshots.
    #[inline]
    pub fn kind_mut(&mut self, kind: GpuResourceKind) -> &mut GpuResourceBytes {
        &mut self.kinds[kind.index()]
    }

    /// Iterates over every `(GpuResourceKind, GpuResourceBytes)` pair in canonical order.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (GpuResourceKind, GpuResourceBytes)> + '_ {
        GpuResourceKind::ALL
            .into_iter()
            .map(|k| (k, self.kinds[k.index()]))
    }

    /// Sum of all [`GpuResourceClass::Texture`] kinds.
    pub fn texture_totals(&self) -> GpuResourceBytes {
        let mut total = GpuResourceBytes::ZERO;
        for k in GpuResourceKind::ALL {
            if k.is_texture() {
                total.add_assign(self.kinds[k.index()]);
            }
        }
        total
    }

    /// Sum of all [`GpuResourceClass::Buffer`] kinds.
    pub fn buffer_totals(&self) -> GpuResourceBytes {
        let mut total = GpuResourceBytes::ZERO;
        for k in GpuResourceKind::ALL {
            if k.is_buffer() {
                total.add_assign(self.kinds[k.index()]);
            }
        }
        total
    }

    /// Sum of all GPU textures and buffers across every kind.
    pub fn total(&self) -> GpuResourceBytes {
        let mut total = self.texture_totals();
        total.add_assign(self.buffer_totals());
        total
    }

    /// Sum of live, retained, and spare isolated layer target textures.
    pub fn layer_target_totals(&self) -> GpuResourceBytes {
        let mut total = self.kind(GpuResourceKind::LayerTargetsLive);
        total.add_assign(self.kind(GpuResourceKind::LayerTargetsRetained));
        total.add_assign(self.kind(GpuResourceKind::LayerTargetsSpare));
        total
    }

    /// Formats a concise single-line summary listing total, texture, buffer, and non-zero kind bytes.
    pub fn format_summary(&self) -> String {
        let total = self.total();
        let tex = self.texture_totals();
        let buf = self.buffer_totals();
        let mut out = String::with_capacity(192);
        write!(
            out,
            "total={}B({}) textures={}B({}) buffers={}B({})",
            total.bytes, total.count, tex.bytes, tex.count, buf.bytes, buf.count
        )
        .ok();
        for (k, v) in self.iter() {
            if !v.is_empty() {
                write!(out, " {}={}B({})", k.as_str(), v.bytes, v.count).ok();
            }
        }
        out
    }
}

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
        if let Some(cg) = self.compact_glyphs.active() {
            let (vb_alloc, _, _, _) = cg.buffer_residency();
            ib.add(vb_alloc, 1);
        }
        if let Some(cq) = self.clear_quad.get() {
            ib.add(cq.size(), 1);
        }

        let ub = out.kind_mut(GpuResourceKind::UniformBuffers);
        ub.add(self.globals.size(), 1);
        if let Some(cg) = self.compact_glyphs.active() {
            let (_, _, sb_alloc, _) = cg.buffer_residency();
            ub.add(sb_alloc, 1);
        }

        out
    }
}
