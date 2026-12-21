//! The uber render pipeline descriptor, the sampled textures the CPU fills, and the bind group
//! the uber shader reads.

use super::cache;
use crate::{Globals, Renderer, SPATIAL_TABLE_BYTES, dxbc, metallib};

/// Whether a layer-composite pipeline should use shipped `PINNED_SLOT_LAYER` (`uber.fs-k8.dxbc`)
/// instead of the monolithic Windfoil uber fragment shader.
///
/// On Windows D3D12 WARP, monolithic Windfoil `uber.fs.dxbc` hits an LLVM JIT register clobber
/// across `clip_alpha_stops` in `fragment_kind == 8.0`. Non-Windows targets, hardware GPUs (or
/// renderers with `is_software_adapter == false`), non-WARP software backends (such as Vulkan
/// Lavapipe), Classic or runtime-compiled shaders, synthetic `Rgba8Snorm` breaker probes, and
/// explicit `RUNE_PINNED=off` overrides return `false`.
#[doc(hidden)]
#[inline]
pub const fn should_use_warp_pinned_layer_composite(
    is_windows: bool,
    is_software_adapter: bool,
    is_dx12_warp: bool,
    is_precompiled_windfoil: bool,
    format: rune_gpu::TextureFormat,
    pinned_forced: Option<bool>,
) -> bool {
    is_windows
        && is_software_adapter
        && is_dx12_warp
        && is_precompiled_windfoil
        && !matches!(format, rune_gpu::TextureFormat::Rgba8Snorm)
        && !matches!(pinned_forced, Some(false))
}

#[cfg(target_os = "windows")]
#[inline]
fn warp_pinned_layer_composite_enabled(
    device: &rune_gpu::Device,
    uber_key: cache::UberKey,
    is_software_adapter: bool,
    format: rune_gpu::TextureFormat,
) -> bool {
    #[cfg(feature = "frame-profile")]
    let pinned_forced = crate::pinned_forced();
    #[cfg(not(feature = "frame-profile"))]
    let pinned_forced = None;
    should_use_warp_pinned_layer_composite(
        true,
        is_software_adapter,
        rune_gpu::present_policy::is_dx12_warp(&device.adapter_info()),
        matches!(uber_key, cache::UberKey::Windfoil { precompiled: true }),
        format,
        pinned_forced,
    )
}

/// Validates a `build` result paired with [`rune_gpu::health::ScopeErrors`] (`memory`,
/// `internal`, `validation`), calling `publish` and returning `Some(pipeline)` only when `build`
/// returned `Some` and every error scope was clean.
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(crate) fn finish_warp_layer_composite_build<T, E>(
    built: Option<T>,
    errors: rune_gpu::health::ScopeErrors<E>,
    publish: impl FnOnce(&T),
) -> Option<T> {
    if errors.memory.is_some() || errors.internal.is_some() || errors.validation.is_some() {
        return None;
    }
    let pipeline = built?;
    publish(&pipeline);
    Some(pipeline)
}

/// Builds (or retrieves from `DevicePipelineCache`'s dedicated WARP composite family) a `"vs"` +
/// `PINNED_SLOT_LAYER` (`uber.fs-k8.dxbc`) layer-composite pipeline for `(format, blend)` on
/// Windows D3D12 WARP with precompiled Windfoil.
///
/// Wraps `dxbc::uber_pinned_slot` in [`rune_gpu::health::with_error_scopes`] (`Validation`,
/// `OutOfMemory`, `Internal`) because `dxbc::checked_inner` only catches `Validation` and
/// `Internal`; on DX12 `E_OUTOFMEMORY`, the invalid `RenderPipeline` is discarded without
/// publishing into the shared cache. Returns `None` outside Windows DX12 WARP, when
/// `is_software_adapter` is `false`, for `Rgba8Snorm`, when DXBC is disabled, or when creation
/// fails or is refused.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
pub fn warp_pinned_layer_composite(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    uber_key: cache::UberKey,
    is_software_adapter: bool,
    format: rune_gpu::TextureFormat,
    label: &str,
    blend: rune_gpu::BlendState,
) -> Option<rune_gpu::RenderPipeline> {
    #[cfg(target_os = "windows")]
    {
        if !warp_pinned_layer_composite_enabled(device, uber_key, is_software_adapter, format)
            || !dxbc::enabled()
        {
            return None;
        }
        let device_cache = cache::for_device(device);
        if let Some(cached) = device_cache
            .as_ref()
            .and_then(|c| c.get_warp_layer_composite(format, blend))
        {
            return Some(cached);
        }
        let (built, errors) = rune_gpu::health::with_error_scopes(device, || {
            dxbc::uber_pinned_slot(device, crate::variant::PINNED_SLOT_LAYER, |shader| {
                Renderer::pipeline_with(device, layout, shader, format, "vs", label, blend)
            })
            .map(|(_, pipeline)| pipeline)
        });
        finish_warp_layer_composite_build(built, errors, |pipeline| {
            if let Some(c) = &device_cache {
                c.put_warp_layer_composite(format, blend, pipeline.clone());
            }
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

impl Renderer {
    /// Builds or retrieves the Windows DX12 WARP `PINNED_SLOT_LAYER` layer-composite pipeline for
    /// `(format, blend)` using this renderer's layout, uber key, and adapter flag.
    #[doc(hidden)]
    #[inline]
    pub fn warp_pinned_layer_composite(
        &self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        label: &str,
        blend: rune_gpu::BlendState,
    ) -> Option<rune_gpu::RenderPipeline> {
        warp_pinned_layer_composite(
            device,
            &self.layout,
            self.uber_key,
            self.is_software_adapter,
            format,
            label,
            blend,
        )
    }

    /// Whether this renderer routes layer composites for `format` through
    /// [`Self::warp_pinned_layer_composite`], used to keep pinned-layer PSOs out of
    /// `DevicePipelineCache`'s full-uber `uber_pipelines` family.
    #[doc(hidden)]
    #[inline]
    #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
    pub fn uses_warp_pinned_layer_composite(
        &self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        #[cfg(target_os = "windows")]
        {
            warp_pinned_layer_composite_enabled(
                device,
                self.uber_key,
                self.is_software_adapter,
                format,
            )
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    pub fn pipeline_with(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: rune_gpu::BlendState,
    ) -> rune_gpu::RenderPipeline {
        Self::pipeline_with_blend(device, layout, shader, format, vertex_entry, label, Some(blend))
    }

    pub fn pipeline_with_blend(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: Option<rune_gpu::BlendState>,
    ) -> rune_gpu::RenderPipeline {
        Self::pipeline_with_blend_tier(device, layout, shader, format, vertex_entry, label, blend, true)
    }

    /// Like [`Self::pipeline_with_blend`], routing to the auxiliary disk cache (`vk-*.bin` /
    /// `dx-*.bin`) so background pinned-kind shaders never bloat or desynchronize the uber cache.
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
    pub(crate) fn pipeline_with_aux_blend(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: Option<rune_gpu::BlendState>,
    ) -> rune_gpu::RenderPipeline {
        Self::pipeline_with_blend_tier(device, layout, shader, format, vertex_entry, label, blend, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn pipeline_with_blend_tier(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: Option<rune_gpu::BlendState>,
        use_uber_cache: bool,
    ) -> rune_gpu::RenderPipeline {
        let pipeline_cache = if use_uber_cache {
            cache::borrow_uber_pipeline_cache(device)
        } else {
            cache::borrow_pipeline_cache(device)
        };
        let pipeline = shader.create_render_pipeline(
            device,
            &dxbc::RenderPipelineSpec {
                label: Some(label),
                layout: Some(layout),
                vertex_entry: Some(vertex_entry),
                vertex_buffers: &[Some(metallib::uber_vertex_layout())],
                primitive: metallib::uber_primitive(),
                fragment_entry: Some("fs"),
                fragment_constants: &[],
                targets: &[Some(rune_gpu::ColorTargetState {
                    format,
                    blend,
                    write_mask: rune_gpu::ColorWrites::ALL,
                })],
                cache: pipeline_cache.as_deref(),
            },
        );
        if pipeline_cache.is_some() {
            if use_uber_cache {
                cache::note_uber_pipeline_compiled(device);
            } else {
                cache::note_pipeline_compiled(device);
            }
        }
        pipeline
    }

    pub fn image_texture(device: &rune_gpu::Device, width: u32, height: u32) -> rune_gpu::Texture {
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_created();
        // On physical Apple Silicon native Metal, omit `COPY_SRC` so shelf pages stay in
        // `MTLStorageMode::Shared` and grow via direct `Shared -> Shared` row copies with zero
        // `MTLBlitCommandEncoder` (#3806, #6107). Elsewhere (DX12, Vulkan, WebGPU, GL, Intel/PV
        // Metal, and wgpu-Metal), include `COPY_SRC` so shelf growth copies GPU-to-GPU.
        let usage = if device_uses_shared_textures(device) {
            rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST
        } else {
            rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC
        };
        let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
        let tex = Self::texture_with_usage(
            device,
            "image atlas",
            format,
            width,
            height,
            usage,
            plain_view_formats(device, format),
        );
        rune_gpu::init_shared_texture_zero(&tex);
        tex
    }

    /// Dedicated per-image multi-mip RGBA8 texture (`MTLStorageMode::Shared` on Apple Silicon,
    /// zero `COPY_SRC`) created and uploaded off the UI thread (#6107).
    pub(crate) fn standalone_image_texture(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        width: u32,
        height: u32,
        mip_level_count: u32,
    ) -> rune_gpu::Texture {
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_created();
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("image standalone texture"),
            size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: mip_level_count.max(1),
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
            view_formats: plain_view_formats(device, format),
        })
    }

    /// Dedicated per-image multi-mip `Rgba8UnormSrgb` texture for WebGPU
    /// `copyExternalImageToTexture` uploads (and GPU mip generation when `mip_level_count > 1`).
    ///
    /// Always includes `RENDER_ATTACHMENT` — even when `mip_level_count == 1` — as required by
    /// WebGPU §16.2, keeping native [`Self::standalone_image_texture`] free of `RENDER_ATTACHMENT`
    /// so Apple Silicon Metal stays in `MTLStorageMode::Shared`.
    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn external_standalone_image_texture(
        device: &rune_gpu::Device,
        width: u32,
        height: u32,
        mip_level_count: u32,
    ) -> rune_gpu::Texture {
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_created();
        let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("image external standalone texture"),
            size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: mip_level_count.max(1),
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING
                | rune_gpu::TextureUsages::COPY_DST
                | rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: plain_view_formats(device, format),
        })
    }

    /// Dedicated block-compressed image texture (`ASTC` or `BC7`) holding loaded mip levels.
    pub fn block_image_texture(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        width: u32,
        height: u32,
        mip_level_count: u32,
    ) -> rune_gpu::Texture {
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_created();
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("image block texture"),
            size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: mip_level_count.max(1),
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
            view_formats: plain_view_formats(device, format),
        })
    }

    /// A sampled texture the CPU fills with `write_rows`.
    pub fn texture(device: &rune_gpu::Device, label: &str, format: rune_gpu::TextureFormat, width: u32, height: u32) -> rune_gpu::Texture {
        Self::texture_with_usage(
            device,
            label,
            format,
            width,
            height,
            rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
            &[],
        )
    }

    fn texture_with_usage(
        device: &rune_gpu::Device,
        label: &str,
        format: rune_gpu::TextureFormat,
        width: u32,
        height: u32,
        usage: rune_gpu::TextureUsages,
        view_formats: &[rune_gpu::TextureFormat],
    ) -> rune_gpu::Texture {
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some(label),
            size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage,
            view_formats,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bind_group(
        device: &rune_gpu::Device,
        layout: &rune_gpu::BindGroupLayout,
        globals: &rune_gpu::Buffer,
        spatial: &rune_gpu::Buffer,
        outlines: Option<&rune_gpu::Texture>,
        atlas: &rune_gpu::Texture,
        images: &rune_gpu::Texture,
        image_sampler: &rune_gpu::Sampler,
        target: Option<&rune_gpu::Buffer>,
    ) -> rune_gpu::BindGroup {
        Self::bind_group_inner(device, layout, globals, spatial, outlines, atlas, images, image_sampler, target, false, 0)
    }

    /// Like [`Self::bind_group`], but binds `@binding(6)` (`images_plain`) through the image
    /// atlas's plain non-sRGB view when supported by `device`. Callers must pass a texture
    /// created by [`Self::image_texture`] or [`Self::block_image_texture`] (with
    /// `plain_view_formats`), never a layer target.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn image_bind_group(
        device: &rune_gpu::Device,
        layout: &rune_gpu::BindGroupLayout,
        globals: &rune_gpu::Buffer,
        spatial: &rune_gpu::Buffer,
        outlines: Option<&rune_gpu::Texture>,
        atlas: &rune_gpu::Texture,
        images: &rune_gpu::Texture,
        image_sampler: &rune_gpu::Sampler,
        target: Option<&rune_gpu::Buffer>,
    ) -> rune_gpu::BindGroup {
        Self::bind_group_inner(device, layout, globals, spatial, outlines, atlas, images, image_sampler, target, true, 0)
    }

    /// Like [`Self::image_bind_group`], selecting a single `mip` level of `images` (used by
    /// multi-mip block-compressed image textures so the shader samples `mip` via mip-0 loads).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn image_bind_group_mip(
        device: &rune_gpu::Device,
        layout: &rune_gpu::BindGroupLayout,
        globals: &rune_gpu::Buffer,
        spatial: &rune_gpu::Buffer,
        outlines: Option<&rune_gpu::Texture>,
        atlas: &rune_gpu::Texture,
        images: &rune_gpu::Texture,
        image_sampler: &rune_gpu::Sampler,
        target: Option<&rune_gpu::Buffer>,
        mip: u32,
    ) -> rune_gpu::BindGroup {
        Self::bind_group_inner(device, layout, globals, spatial, outlines, atlas, images, image_sampler, target, true, mip)
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_group_inner(
        device: &rune_gpu::Device,
        layout: &rune_gpu::BindGroupLayout,
        globals: &rune_gpu::Buffer,
        spatial: &rune_gpu::Buffer,
        outlines: Option<&rune_gpu::Texture>,
        atlas: &rune_gpu::Texture,
        images: &rune_gpu::Texture,
        image_sampler: &rune_gpu::Sampler,
        target: Option<&rune_gpu::Buffer>,
        alias_plain: bool,
        mip: u32,
    ) -> rune_gpu::BindGroup {
        let atlas_view = atlas.create_view(&Default::default());
        let image_view = sampled_image_view_mip(images, mip);
        let image_plain = plain_image_view_mip(device, images, alias_plain, mip);
        let outline_view = outlines.map(|t| t.create_view(&Default::default()));
        // `globals` is sized to `globals_target_offset + 16` in `try_create_warm`, so its
        // trailing 16-byte stand-in slot sits at `globals.size() - 16` without calling `device.limits()`.
        debug_assert!(globals.size() >= std::mem::size_of::<Globals>() as u64 + 16);
        debug_assert!(spatial.size() >= SPATIAL_TABLE_BYTES as u64);
        let fallback_offset = globals.size() - 16;
        let entries = [
            rune_gpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
            rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::TextureView(&atlas_view) },
            rune_gpu::BindGroupEntry { binding: 2, resource: rune_gpu::BindingResource::TextureView(&image_view) },
            rune_gpu::BindGroupEntry { binding: 3, resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer: target.unwrap_or(globals),
                offset: if target.is_some() { 0 } else { fallback_offset },
                size: std::num::NonZeroU64::new(16),
            }) },
            rune_gpu::BindGroupEntry { binding: 4, resource: rune_gpu::BindingResource::Sampler(image_sampler) },
            rune_gpu::BindGroupEntry { binding: 6, resource: rune_gpu::BindingResource::TextureView(&image_plain) },
            rune_gpu::BindGroupEntry { binding: 7, resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer: spatial,
                offset: 0,
                size: std::num::NonZeroU64::new(SPATIAL_TABLE_BYTES as u64),
            }) },
            // The Windfoil shader's outline store (render/variant.rs); Classic has no binding 5.
            rune_gpu::BindGroupEntry {
                binding: 5,
                resource: rune_gpu::BindingResource::TextureView(outline_view.as_ref().unwrap_or(&atlas_view)),
            },
        ];
        let count = if outline_view.is_some() { 8 } else { 7 };
        device.create_bind_group(&rune_gpu::BindGroupDescriptor { label: None, layout, entries: &entries[..count] })
    }
}

/// Whether `device` uses Rune's native Apple Metal backend with `MTLStorageMode::Shared`
/// sampled textures (physical Apple Silicon).
#[inline]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub(crate) fn device_uses_shared_textures(device: &rune_gpu::Device) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        rune_gpu::metal::uses_shared_textures(device)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Whether `device` supports aliasing an `Rgba8UnormSrgb` image-atlas texture with a plain
/// `Rgba8Unorm` view. `wgpu::Backend::Gl` (WebGL2 and Android/Linux GLES) lacks
/// `DownlevelFlags::VIEW_FORMATS` and ignores view-format reinterpretation.
#[inline]
#[doc(hidden)]
pub fn supports_plain_image_view(device: &rune_gpu::Device) -> bool {
    device.adapter_info().backend != rune_gpu::Backend::Gl
}

/// Extra view formats for a sampled image-atlas texture: `Rgba8Unorm` beside `Rgba8UnormSrgb`
/// when the backend supports view-format aliasing so `images_plain` reads encoded sRGB bytes
/// without hardware sRGB decode + `srgb_encode`.
#[inline]
pub(crate) fn plain_view_formats(
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) -> &'static [rune_gpu::TextureFormat] {
    use rune_gpu::{AstcBlock as B, AstcChannel as C, TextureFormat as F};
    if !supports_plain_image_view(device) {
        return &[];
    }
    match format {
        F::Rgba8UnormSrgb => &[F::Rgba8Unorm],
        F::Bc7RgbaUnormSrgb => &[F::Bc7RgbaUnorm],
        F::Astc { block, channel: C::UnormSrgb } => match block {
            B::B4x4 => &[F::Astc { block: B::B4x4, channel: C::Unorm }],
            B::B5x4 => &[F::Astc { block: B::B5x4, channel: C::Unorm }],
            B::B5x5 => &[F::Astc { block: B::B5x5, channel: C::Unorm }],
            B::B6x5 => &[F::Astc { block: B::B6x5, channel: C::Unorm }],
            B::B6x6 => &[F::Astc { block: B::B6x6, channel: C::Unorm }],
            B::B8x5 => &[F::Astc { block: B::B8x5, channel: C::Unorm }],
            B::B8x6 => &[F::Astc { block: B::B8x6, channel: C::Unorm }],
            B::B8x8 => &[F::Astc { block: B::B8x8, channel: C::Unorm }],
            B::B10x5 => &[F::Astc { block: B::B10x5, channel: C::Unorm }],
            B::B10x6 => &[F::Astc { block: B::B10x6, channel: C::Unorm }],
            B::B10x8 => &[F::Astc { block: B::B10x8, channel: C::Unorm }],
            B::B10x10 => &[F::Astc { block: B::B10x10, channel: C::Unorm }],
            B::B12x10 => &[F::Astc { block: B::B12x10, channel: C::Unorm }],
            B::B12x12 => &[F::Astc { block: B::B12x12, channel: C::Unorm }],
        },
        _ => &[],
    }
}

/// Creates the `@binding(2)` (`images`) texture view: exposes the full mip chain when `all_mips`
/// is `true` (used by opt-in mipped layer composites), or restricts to a single mip level otherwise.
#[inline]
pub(crate) fn sampled_image_view(
    images: &rune_gpu::Texture,
    all_mips: bool,
    mip: u32,
) -> rune_gpu::TextureView {
    if all_mips {
        images.create_view(&Default::default())
    } else {
        sampled_image_view_mip(images, mip)
    }
}
/// Creates the `@binding(2)` (`images`) texture view, restricting to a single mip level when
/// `images` carries multiple mips or `mip > 0`.
#[inline]
pub(crate) fn sampled_image_view_mip(images: &rune_gpu::Texture, mip: u32) -> rune_gpu::TextureView {
    if images.mip_level_count() > 1 || mip > 0 {
        let base = mip.min(images.mip_level_count().saturating_sub(1));
        images.create_view(&rune_gpu::TextureViewDescriptor {
            base_mip_level: base,
            mip_level_count: Some(1),
            ..Default::default()
        })
    } else {
        images.create_view(&Default::default())
    }
}

/// Creates the `@binding(6)` (`images_plain`) texture view for mip `mip`: a non-sRGB alias for an
/// aliasable `*_Srgb` image texture (`alias_plain == true`), or the texture's default format
/// otherwise (linear `*_Unorm` textures bypass `images_plain` in `shader.wgsl` via `IMAGE_FLAG_LINEAR`).
#[inline]
pub(crate) fn plain_image_view_mip(
    device: &rune_gpu::Device,
    images: &rune_gpu::Texture,
    alias_plain: bool,
    mip: u32,
) -> rune_gpu::TextureView {
    let format = if alias_plain {
        plain_view_formats(device, images.format()).first().copied()
    } else {
        None
    };
    let (base_mip_level, mip_level_count) = if images.mip_level_count() > 1 || mip > 0 {
        (mip.min(images.mip_level_count().saturating_sub(1)), Some(1))
    } else {
        (0, None)
    };
    images.create_view(&rune_gpu::TextureViewDescriptor {
        format,
        base_mip_level,
        mip_level_count,
        ..Default::default()
    })
}
