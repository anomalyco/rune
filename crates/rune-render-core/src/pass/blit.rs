//! Exact-texel render-pass backdrop copy for `wgpu::Backend::Metal` (`ActivePass::split`).
//!
//! Opening any `MTLBlitCommandEncoder` on Apple Silicon makes the AGX driver reserve ~42–135 MB
//! of unmapped physical graphics memory outside Metal's own resource accounting (#4136, #4145).
//! Mirroring `render::damaged::restore::restore_via_copy`, this module routes mid-frame backdrop
//! copies (`backdrop_blur` and `El::effect_backdrop(true)`) through a fullscreen `textureLoad`
//! render pass (no filtering, no blending, scissored to each copy rectangle) whenever the backend
//! is Metal and the source texture exposes `TextureUsages::TEXTURE_BINDING`.

use super::{CopyRect, clamp_copy_rect};

/// Bias added to signed `(src - dst)` texel offsets packed into `@builtin(instance_index)`.
///
/// Covers every delta in `[-32768, 32767]` (all 2D textures up to 32768×32768; Metal's maximum 2D
/// texture dimension is 16384), except `(32767, 32767)` whose packed `u32::MAX` cannot form a
/// non-wrapping `packed..packed + 1` draw range.
pub const OFFSET_BIAS: i32 = 32_768;

/// Exact-texel sub-rectangle copy shader: reads `textureLoad(source, dst_px + offset, 0)` with
/// no filtering and no blending. Both views carry the active pass's `format`, so mixed
/// `*Srgb`-texture / `*Unorm`-view targets copy raw channel values without extra sRGB conversion.
#[cfg(not(target_arch = "wasm32"))]
pub const BACKDROP_BLIT_WGSL: &str = r#"
@group(0) @binding(0) var source: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) offset: vec2<i32>,
}

@vertex fn vs(
    @builtin(vertex_index) index: u32,
    @builtin(instance_index) packed: u32,
) -> VsOut {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    let dx = i32(packed & 0xffffu) - 32768;
    let dy = i32((packed >> 16u) & 0xffffu) - 32768;
    return VsOut(vec4(points[index], 0.0, 1.0), vec2(dx, dy));
}

@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
    return textureLoad(source, vec2<i32>(in.pos.xy) + in.offset, 0);
}
"#;
// Keep below the verbatim `r#"` arm so `split_once` extractors read the raw shader.
/// Exact-texel sub-rectangle copy shader on `wasm32`
/// (minified via `crate::wgsl_minify::minify` to preserve the exact WGSL token stream).
#[cfg(target_arch = "wasm32")]
pub const BACKDROP_BLIT_WGSL: &str = "@group(0)@binding(0)var source:texture_2d<f32>;struct VsOut{@builtin(position)pos:vec4<f32>,@location(0)@interpolate(flat)offset:vec2<i32>,}@vertex fn vs(@builtin(vertex_index)index:u32,@builtin(instance_index)packed:u32,)->VsOut{let points=array(vec2(-1.0,-1.0),vec2(3.0,-1.0),vec2(-1.0,3.0));let dx=i32(packed&0xffffu)-32768;let dy=i32((packed>>16u)&0xffffu)-32768;return VsOut(vec4(points[index],0.0,1.0),vec2(dx,dy));}@fragment fn fs(in:VsOut)->@location(0)vec4<f32>{return textureLoad(source,vec2<i32>(in.pos.xy)+in.offset,0);}";

/// Which GPU encoding path `ActivePass::split` uses to populate the pooled backdrop texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackdropCopyPath {
    /// Direct `CommandEncoder::copy_texture_to_texture` (non-Metal backends, or Metal fallback
    /// when the source texture omits `TEXTURE_BINDING`, such as `Offscreen` targets, `wgpu-hal`
    /// Metal drawables, or `CAMetalLayer` drawables configured with `RENDER_ATTACHMENT | COPY_SRC`).
    CopyTexture,
    /// Exact-texel `textureLoad` render pass (`BACKDROP_BLIT_WGSL`), avoiding
    /// `MTLBlitCommandEncoder` on Metal.
    RenderPassBlit,
}

/// Selects the backdrop copy path for a target with `src_usage` on `backend`.
///
/// On `wgpu::Backend::Metal`, prefers [`BackdropCopyPath::RenderPassBlit`] whenever `blit_ready`
/// is true and `src_usage` includes `TEXTURE_BINDING`, falling back to
/// [`BackdropCopyPath::CopyTexture`] when only `COPY_SRC` is present. Non-Metal backends keep
/// direct `copy_texture_to_texture` whenever `COPY_SRC` is present.
#[inline]
pub const fn backdrop_copy_path(
    src_usage: rune_gpu::TextureUsages,
    backend: rune_gpu::Backend,
    blit_ready: bool,
) -> Option<BackdropCopyPath> {
    let can_copy = src_usage.contains(rune_gpu::TextureUsages::COPY_SRC);
    if matches!(backend, rune_gpu::Backend::Metal) {
        if blit_ready && src_usage.contains(rune_gpu::TextureUsages::TEXTURE_BINDING) {
            return Some(BackdropCopyPath::RenderPassBlit);
        }
        return if can_copy { Some(BackdropCopyPath::CopyTexture) } else { None };
    }
    if can_copy { Some(BackdropCopyPath::CopyTexture) } else { None }
}

/// Whether `format` can be sampled as `texture_2d<f32>` via `textureLoad` (unfilterable float).
#[inline]
pub fn supports_render_pass_blit(format: rune_gpu::TextureFormat) -> bool {
    matches!(format.sample_type(None, None), Some(rune_gpu::TextureSampleType::Float { .. }))
}

/// Whether `src_tex` can be sampled through a single-layer, mip-0 `D2` `TEXTURE_BINDING` view
/// matching `view_format`.
///
/// Checking geometry and format family up front lets `BackdropBlit::encode` construct a clean
/// transient `D2` view with `usage: Some(TEXTURE_BINDING)`, avoiding validation failures when
/// the caller's render-pass `TextureView` restricts usage to `RENDER_ATTACHMENT` or wraps the
/// single layer as `D2Array`.
#[inline]
pub fn is_sampleable_d2_source(src_tex: &rune_gpu::Texture, view_format: rune_gpu::TextureFormat) -> bool {
    src_tex.dimension() == rune_gpu::TextureDimension::D2
        && src_tex.sample_count() == 1
        && src_tex.depth_or_array_layers() == 1
        && src_tex.mip_level_count() >= 1
        && src_tex.format().remove_srgb_suffix() == view_format.remove_srgb_suffix()
}

/// Whether `adapter` (or standalone target default when no adapter is attached) runs on
/// `wgpu::Backend::Metal` with non-zero `first_instance` drawing support
/// (`DownlevelFlags::BASE_VERTEX`).
///
/// Older Apple GPU families without base-instance drawing reject the biased `first_instance`
/// range used by [`BACKDROP_BLIT_WGSL`]. Called only when creating a pooled [`super::Backdrop`],
/// never on the steady-state per-frame reuse fast path.
pub fn should_prefer_blit(adapter: Option<&rune_gpu::Adapter>) -> bool {
    if let Some(adapter) = adapter {
        return matches!(adapter.get_info().backend, rune_gpu::Backend::Metal);
    }
    cfg!(target_vendor = "apple")
}

/// Computes the signed `(src_x - dst_x, src_y - dst_y)` texel offset for `rect`.
#[inline]
pub const fn texel_offset(rect: CopyRect) -> Option<[i32; 2]> {
    let dx = rect.src_x as i64 - rect.dst_x as i64;
    let dy = rect.src_y as i64 - rect.dst_y as i64;
    if dx < i32::MIN as i64 || dx > i32::MAX as i64 || dy < i32::MIN as i64 || dy > i32::MAX as i64 {
        return None;
    }
    Some([dx as i32, dy as i32])
}

/// Packs signed `(dx, dy)` into the `first_instance` argument read by [`BACKDROP_BLIT_WGSL`].
///
/// Returns `None` outside `[-OFFSET_BIAS, OFFSET_BIAS - 1]` or when `packed == u32::MAX` (so
/// `packed..packed + 1` never wraps).
#[inline]
pub const fn pack_texel_offset(dx: i32, dy: i32) -> Option<u32> {
    let min = -OFFSET_BIAS;
    let max = OFFSET_BIAS - 1;
    if dx < min || dx > max || dy < min || dy > max {
        return None;
    }
    let ux = (dx + OFFSET_BIAS) as u32;
    let uy = (dy + OFFSET_BIAS) as u32;
    let packed = (uy << 16) | ux;
    if packed == u32::MAX {
        return None;
    }
    Some(packed)
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub const fn unpack_texel_offset(packed: u32) -> [i32; 2] {
    [
        (packed & 0xffff) as i32 - OFFSET_BIAS,
        ((packed >> 16) & 0xffff) as i32 - OFFSET_BIAS,
    ]
}

/// Picks the color attachment `LoadOp` for the backdrop blit render pass.
///
/// Clears to transparent when `in_layer` (matching the separate layer clear pass) or when a
/// single rect overwrites every destination texel (avoiding a TBDR tile load on Apple Silicon).
/// Partial updates into a non-layer backdrop use `LoadOp::Load` to preserve untouched texels,
/// matching `copy_texture_to_texture`.
#[inline]
pub const fn blit_load_op(in_layer: bool, covers_full_dst: bool) -> rune_gpu::LoadOp<rune_gpu::Color> {
    if in_layer || covers_full_dst {
        rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT)
    } else {
        rune_gpu::LoadOp::Load
    }
}

/// Resolved copy rectangles for one `ActivePass::split` call (zero heap allocations).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CopyPlan<'a> {
    Empty,
    Single(CopyRect),
    Many(&'a [[f32; 4]]),
}

impl CopyPlan<'_> {
    #[inline]
    pub const fn is_empty(self) -> bool {
        matches!(self, Self::Empty)
    }

    #[inline]
    pub const fn covers_full_dst(self, dst_size: [u32; 2]) -> bool {
        matches!(
            self,
            Self::Single(c) if c.dst_x == 0 && c.dst_y == 0 && c.w == dst_size[0] && c.h == dst_size[1]
        )
    }

    pub fn all_offsets_packable(
        self,
        origin: [f32; 2],
        src_size: [u32; 2],
        bd_origin: [u32; 2],
        bd_size: [u32; 2],
    ) -> bool {
        match self {
            Self::Empty => true,
            Self::Single(c) => c.pack_offset().is_some(),
            Self::Many(rects) => rects
                .iter()
                .filter_map(|&r| clamp_copy_rect(r, origin, src_size, bd_origin, bd_size))
                .all(|c| c.pack_offset().is_some()),
        }
    }

    pub fn for_each_rect(
        self,
        origin: [f32; 2],
        src_size: [u32; 2],
        bd_origin: [u32; 2],
        bd_size: [u32; 2],
        mut f: impl FnMut(CopyRect),
    ) {
        match self {
            Self::Empty => {}
            Self::Single(c) => f(c),
            Self::Many(rects) => {
                for &r in rects {
                    if let Some(c) = clamp_copy_rect(r, origin, src_size, bd_origin, bd_size) {
                        f(c);
                    }
                }
            }
        }
    }
}

/// Plans full-target or union/disjoint sub-rectangle backdrop copies without allocating.
pub fn plan_copy<'a>(
    copy: Option<&'a [[f32; 4]]>,
    origin: [f32; 2],
    src_size: [u32; 2],
    bd_origin: [u32; 2],
    bd_size: [u32; 2],
) -> CopyPlan<'a> {
    match copy {
        None => match super::copy_rect::clamp_full_copy_rect(origin, src_size, bd_origin, bd_size) {
            Some(rect) => CopyPlan::Single(rect),
            None => CopyPlan::Empty,
        },
        Some(rects) => {
            let mut union: Option<CopyRect> = None;
            let mut sum_area = 0u64;
            let mut count = 0usize;
            for &r in rects {
                let Some(c) = clamp_copy_rect(r, origin, src_size, bd_origin, bd_size) else {
                    continue;
                };
                sum_area = sum_area.saturating_add(c.area());
                count += 1;
                union = Some(match union {
                    Some(u) => u.union(c),
                    None => c,
                });
            }
            match union {
                Some(u) if count == 1 || u.area() <= sum_area.saturating_mul(2) => CopyPlan::Single(u),
                Some(_) => CopyPlan::Many(rects),
                None => CopyPlan::Empty,
            }
        }
    }
}

/// Per-format exact-texel `textureLoad` render pipeline owned by a Metal pooled [`super::Backdrop`].
///
/// Shader module, layouts, and per-format pipeline are cached in `DevicePipelineCache` (storing
/// no `wgpu::Device` inside the cache), mirroring `damaged::Blit`.
pub struct BackdropBlit {
    pub device: rune_gpu::Device,
    pub layout: rune_gpu::BindGroupLayout,
    pub pipeline: rune_gpu::RenderPipeline,
}

impl BackdropBlit {
    fn make_base(device: &rune_gpu::Device) -> super::super::pipelines::cache::BackdropBlitBase {
        let layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("backdrop blit source"),
            entries: &[rune_gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("backdrop blit"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        super::super::pipelines::cache::BackdropBlitBase { layout, pipeline_layout, module: None }
    }

    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        let cache = super::super::pipelines::cache::for_device(device);
        let mut base_missing = false;
        let mut base = cache.as_ref().and_then(|c| c.get_backdrop_blit_base()).unwrap_or_else(|| {
            base_missing = true;
            Self::make_base(device)
        });
        let pipeline = cache.as_ref().and_then(|c| c.get_backdrop_blit(format)).unwrap_or_else(|| {
            let module = base.module.get_or_insert_with(|| {
                base_missing = false;
                let m = crate::dxbc::shader_from_wgsl(device, Some("backdrop blit"), BACKDROP_BLIT_WGSL);
                if let Some(c) = &cache {
                    c.put_backdrop_blit_base(super::super::pipelines::cache::BackdropBlitBase {
                        layout: base.layout.clone(),
                        pipeline_layout: base.pipeline_layout.clone(),
                        module: Some(m.clone()),
                    });
                }
                m
            });
            let p = super::super::pipelines::fullscreen::fullscreen_pipeline(
                device,
                super::super::pipelines::fullscreen::FullscreenPipeline::tracked(
                    "backdrop blit",
                    &base.pipeline_layout,
                    module,
                    format,
                ),
            );
            if let Some(c) = &cache {
                c.put_backdrop_blit(format, p.clone());
            }
            p
        });
        if base_missing && let Some(c) = &cache {
            c.put_backdrop_blit_base(base.clone());
        }
        Self { device: device.clone(), layout: base.layout, pipeline }
    }

    fn bind_source(&self, src_tex: &rune_gpu::Texture, view_format: rune_gpu::TextureFormat) -> rune_gpu::BindGroup {
        // Build a transient D2 TEXTURE_BINDING view so caller pass views with restricted
        // RENDER_ATTACHMENT-only usage or a 1-layer D2Array dimension still sample cleanly.
        let src_view = src_tex.create_view(&rune_gpu::TextureViewDescriptor {
            label: Some("backdrop blit source view"),
            format: Some(view_format),
            dimension: Some(rune_gpu::TextureViewDimension::D2),
            usage: Some(rune_gpu::TextureUsages::TEXTURE_BINDING),
            aspect: rune_gpu::TextureAspect::All,
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: 0,
            array_layer_count: Some(1),
        });
        self.device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("backdrop blit source"),
            layout: &self.layout,
            entries: &[rune_gpu::BindGroupEntry {
                binding: 0,
                resource: rune_gpu::BindingResource::TextureView(&src_view),
            }],
        })
    }

    /// Encodes `plan` (and optional `in_layer` transparent clear) in a single render pass.
    ///
    /// Caller must verify `is_sampleable_d2_source(src_tex, view_format)` and
    /// `plan.all_offsets_packable(...)` before calling.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        src_tex: &rune_gpu::Texture,
        view_format: rune_gpu::TextureFormat,
        dst_view: &rune_gpu::TextureView,
        dst_size: [u32; 2],
        in_layer: bool,
        plan: CopyPlan<'_>,
        origin: [f32; 2],
        src_size: [u32; 2],
        bd_origin: [u32; 2],
    ) {
        if !in_layer && plan.is_empty() {
            return;
        }
        let load = blit_load_op(in_layer, plan.covers_full_dst(dst_size));
        // Transient per-split view + bind group so swapchain drawables are never pinned across frames.
        let bind = (!plan.is_empty()).then(|| self.bind_source(src_tex, view_format));
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some(if plan.is_empty() { "backdrop clear" } else { "backdrop blit" }),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(bind) = bind.as_ref() {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, bind, &[]);
            plan.for_each_rect(origin, src_size, bd_origin, dst_size, |c| {
                let Some(packed) = c.pack_offset() else { return };
                pass.set_scissor_rect(c.dst_x, c.dst_y, c.w, c.h);
                pass.draw(0..3, packed..packed + 1);
            });
        }
    }
}

/// Uncached [`BackdropBlit`] pipelines built inside an effect-warm error scope, published into
/// `DevicePipelineCache` only after GPU error scopes confirm zero errors.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub struct WarmedBackdropBlit {
    base: Option<super::super::pipelines::cache::BackdropBlitBase>,
    pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WarmedBackdropBlit {
    /// Builds missing `BackdropBlit` pipelines for `format` (and `layer_format` when distinct)
    /// without mutating `DevicePipelineCache`, dropping the temporary WGSL shader module.
    pub fn build_uncached(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        layer_format: rune_gpu::TextureFormat,
        cancelled: &dyn Fn() -> bool,
    ) -> Self {
        let cache = super::super::pipelines::cache::for_device(device);
        let mut formats = Vec::with_capacity(2);
        if !cancelled()
            && supports_render_pass_blit(format)
            && cache.as_ref().and_then(|c| c.get_backdrop_blit(format)).is_none()
        {
            formats.push(format);
        }
        if layer_format != format
            && !cancelled()
            && supports_render_pass_blit(layer_format)
            && cache.as_ref().and_then(|c| c.get_backdrop_blit(layer_format)).is_none()
        {
            formats.push(layer_format);
        }
        if formats.is_empty() {
            return Self { base: None, pipelines: Vec::new() };
        }
        let cached_base = cache.as_ref().and_then(|c| c.get_backdrop_blit_base());
        let base_missing = cached_base.is_none();
        let mut base = cached_base.unwrap_or_else(|| BackdropBlit::make_base(device));
        let module = base.module.take().unwrap_or_else(|| {
            crate::dxbc::shader_from_wgsl(device, Some("backdrop blit"), BACKDROP_BLIT_WGSL)
        });
        let mut pipelines = Vec::with_capacity(formats.len());
        for fmt in formats {
            if cancelled() {
                return Self { base: None, pipelines: Vec::new() };
            }
            let p = super::super::pipelines::fullscreen::fullscreen_pipeline(
                device,
                super::super::pipelines::fullscreen::FullscreenPipeline::tracked(
                    "backdrop blit",
                    &base.pipeline_layout,
                    &module,
                    fmt,
                ),
            );
            pipelines.push((fmt, p));
        }
        Self { base: base_missing.then_some(base), pipelines }
    }

    /// Publishes validated `BackdropBlit` layouts (`module: None`) and pipelines into
    /// `DevicePipelineCache`.
    pub fn publish(self, device: &rune_gpu::Device) {
        let Some(cache) = super::super::pipelines::cache::for_device(device) else {
            return;
        };
        if let Some(base) = self.base
            && cache.get_backdrop_blit_base().is_none()
        {
            cache.put_backdrop_blit_base(base);
        }
        for (fmt, pipe) in self.pipelines {
            if cache.get_backdrop_blit(fmt).is_none() {
                cache.put_backdrop_blit(fmt, pipe);
            }
        }
    }
}

/// Explicit per-backdrop copy state carried on [`super::Backdrop`].
pub enum BackdropCopyMode {
    /// Non-Metal backends (or non-float formats): allocates no extra pipeline or `Device` clone.
    CopyTexture,
    /// `wgpu::Backend::Metal`: holds the exact-texel `textureLoad` pipeline and prefers it when
    /// the source texture exposes `TEXTURE_BINDING`, falling back to `COPY_SRC` otherwise.
    PreferBlit(BackdropBlit),
}

/// Zero-sized in non-test builds; records the most recent copy path used for a pooled backdrop.
#[derive(Default)]
pub struct CopyRecord(#[cfg(any(test, feature = "test-hooks"))] std::sync::atomic::AtomicU8);

impl CopyRecord {
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(unused_variables))]
    pub fn record(&self, path: BackdropCopyPath) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            let value = match path {
                BackdropCopyPath::CopyTexture => 1,
                BackdropCopyPath::RenderPassBlit => 2,
            };
            self.0.store(value, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn get(&self) -> Option<BackdropCopyPath> {
        match self.0.load(std::sync::atomic::Ordering::Relaxed) {
            1 => Some(BackdropCopyPath::CopyTexture),
            2 => Some(BackdropCopyPath::RenderPassBlit),
            _ => None,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn clear(&self) {
        self.0.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}
