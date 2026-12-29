#![forbid(unsafe_code)]
//! Device capability checks and `DevicePipelineCache` integration for the `24 B` compact gray
//! (`glyph_compact.wgsl`, `glyph_compact_unfaded.wgsl`) and dual-source LCD
//! (`glyph_compact_lcd.wgsl`, `glyph_compact_lcd_unfaded.wgsl`) glyph pipelines.

pub(super) mod lcd;

pub use lcd::supports_compact_lcd_glyphs;
pub(crate) use lcd::{compile_lcd_gray_wgsl_now, compile_lcd_unfaded_wgsl_now, compile_lcd_wgsl_now};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use lcd::{
    get_or_build_lcd_gray_pipeline_cancellable, get_or_build_lcd_pipeline_cancellable,
    get_or_build_lcd_unfaded_pipeline_cancellable,
};
pub(super) use lcd::{
    get_or_build_lcd_gray_pipeline, get_or_build_lcd_pipeline, get_or_build_lcd_unfaded_pipeline,
    try_get_cached_lcd_gray_pipeline, try_get_cached_lcd_pipeline,
    try_get_cached_lcd_unfaded_pipeline,
};

use super::super::classify::COMPACT_STYLE_ENTRY_BYTES;
#[cfg(not(target_arch = "wasm32"))]
use super::build::CompactGlyphBuildOutput;
use super::build::CompactLifecycleEvent;
use super::gpu::{CompactGlyphGpu, CompactLcdPipeline};
use super::{COMPACT_STYLE_BLOCK_BYTES, compact_glyph_vertex_layout};
use crate::{
    Blend, blend_state, metallib,
    pipelines::cache::{self, CompactGlyphBase, UberKey},
    shader_check, uber_wgsl,
};

/// Minimum uniform buffers per shader stage required by `glyph_compact*.wgsl`
/// (`g`, `projection`, `spatial`, and `style_block`).
const MIN_UNIFORM_BUFFERS_PER_STAGE: u32 = 4;

const _: () = {
    assert!(COMPACT_STYLE_BLOCK_BYTES >= COMPACT_STYLE_ENTRY_BYTES);
};

/// Pure adapter-policy and device-limits check behind [`supports_compact_glyphs`].
#[inline]
pub(super) fn supports_compact_glyphs_for(
    info: &rune_gpu::AdapterInfo,
    limits: &rune_gpu::Limits,
    is_linux: bool,
) -> bool {
    !rune_gpu::present_policy::disables_compact_glyphs_for(info, is_linux)
        && limits.max_bind_groups >= 2
        && limits.max_uniform_buffers_per_shader_stage >= MIN_UNIFORM_BUFFERS_PER_STAGE
        && limits.max_uniform_buffer_binding_size >= COMPACT_STYLE_BLOCK_BYTES
}

/// Whether `device`'s hardware/WebGL limits and driver policy support the `24 B` compact gray-glyph
/// pipeline (2 bind groups, 4 uniform buffers in vertex stage, and a 4 KiB uniform binding size).
#[inline]
pub fn supports_compact_glyphs(device: &rune_gpu::Device) -> bool {
    supports_compact_glyphs_for(&device.adapter_info(), &device.limits(), cfg!(target_os = "linux"))
}

#[inline]
pub(super) fn try_get_cached_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    {
        try_get_cached_unfaded_pipeline(device, uber_key, format)
    }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        (format != rune_gpu::TextureFormat::Rgba8Snorm)
            .then(|| cache::for_device(device))
            .flatten()
            .and_then(|c| c.get_compact_glyph_pipeline(uber_key, format))
    }
}

#[inline]
pub(super) fn try_get_cached_unfaded_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    (format != rune_gpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten()
        .and_then(|c| c.get_compact_glyph_unfaded_pipeline(uber_key, format))
}

pub(super) fn get_or_build_base(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    uber_bgl: &rune_gpu::BindGroupLayout,
) -> CompactGlyphBase {
    get_or_build_base_cancellable(device, uber_key, uber_bgl, true, &|| false)
        .expect("uncancellable base build cannot cancel")
}

pub(super) fn get_or_build_base_cancellable(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    uber_bgl: &rune_gpu::BindGroupLayout,
    publish_cache: bool,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<CompactGlyphBase> {
    if is_cancelled() {
        return None;
    }
    let device_cache = cache::for_device(device);
    if let Some(base) = device_cache
        .as_ref()
        .and_then(|c| c.get_compact_glyph_base(uber_key))
    {
        return Some(base);
    }
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("compact glyph"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    if is_cancelled() {
        return None;
    }
    let base = CompactGlyphBase {
        style_bgl,
        pipeline_layout,
        shaders: None,
        shaders_precompiled: false,
        unfaded_shaders: None,
        unfaded_shaders_precompiled: false,
        lcd_shaders: None,
        lcd_shaders_precompiled: false,
        lcd_unfaded_shaders: None,
        lcd_unfaded_shaders_precompiled: false,
        lcd_gray_shaders: None,
        lcd_gray_shaders_precompiled: false,
    };
    if publish_cache && let Some(c) = &device_cache {
        c.put_compact_glyph_base(uber_key, base.clone());
    }
    Some(base)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_or_fallback_shaders(
    device: &rune_gpu::Device,
    label: &'static str,
    wgsl: &str,
    cached: Option<&crate::dxbc::Shaders>,
    cached_precompiled: bool,
    is_cancelled: &dyn Fn() -> bool,
    try_dxbc: impl FnOnce() -> Option<(crate::dxbc::Shaders, rune_gpu::RenderPipeline)>,
    make: impl Fn(&crate::dxbc::Shaders) -> rune_gpu::RenderPipeline,
) -> Option<(rune_gpu::RenderPipeline, Option<(crate::dxbc::Shaders, bool)>)> {
    build_or_fallback_shaders_inner::<false>(
        device, label, wgsl, cached, cached_precompiled, is_cancelled, try_dxbc, make,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_or_fallback_shaders_inner<const FLAT: bool>(
    device: &rune_gpu::Device,
    label: &'static str,
    wgsl: &str,
    cached: Option<&crate::dxbc::Shaders>,
    cached_precompiled: bool,
    is_cancelled: &dyn Fn() -> bool,
    try_dxbc: impl FnOnce() -> Option<(crate::dxbc::Shaders, rune_gpu::RenderPipeline)>,
    make: impl Fn(&crate::dxbc::Shaders) -> rune_gpu::RenderPipeline,
) -> Option<(rune_gpu::RenderPipeline, Option<(crate::dxbc::Shaders, bool)>)> {
    let compile_wgsl = || {
        shader_check::checked_sync(device, || {
            let shaders = if FLAT {
                crate::dxbc::Shaders::from_flat_wgsl(device, Some(label), wgsl)
            } else {
                crate::dxbc::Shaders::from_wgsl(device, Some(label), wgsl)
            };
            let pipeline = make(&shaders);
            (shaders, pipeline)
        })
        .ok()
    };
    if let Some(shaders) = cached {
        #[cfg(target_os = "windows")]
        let cached_try = if cached_precompiled {
            crate::dxbc::checked(device, label, crate::dxbc::WGSL, || make(shaders))
        } else {
            shader_check::checked_sync(device, || make(shaders)).ok()
        };
        #[cfg(not(target_os = "windows"))]
        let cached_try = shader_check::checked_sync(device, || make(shaders)).ok();
        if let Some(pipeline) = cached_try {
            return Some((pipeline, None));
        }
        if cached_precompiled {
            if is_cancelled() {
                return None;
            }
            let (shaders, pipeline) = compile_wgsl()?;
            return Some((pipeline, Some((shaders, false))));
        }
        return None;
    }
    if let Some((shaders, pipeline)) = try_dxbc() {
        return Some((pipeline, Some((shaders, true))));
    }
    let (shaders, pipeline) = compile_wgsl()?;
    Some((pipeline, Some((shaders, false))))
}

pub(super) fn get_or_build_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    get_or_build_pipeline_cancellable(device, uber_key, base, format, true, &|| false)
}

pub(super) fn get_or_build_pipeline_cancellable(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
    publish_cache: bool,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<rune_gpu::RenderPipeline> {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    {
        get_or_build_unfaded_pipeline_cancellable(
            device,
            uber_key,
            base,
            format,
            publish_cache,
            is_cancelled,
        )
    }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        if is_cancelled() {
            return None;
        }
        let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
            .then(|| cache::for_device(device))
            .flatten();
        if let Some(pipeline) = device_cache
            .as_ref()
            .and_then(|c| c.get_compact_glyph_pipeline(uber_key, format))
        {
            return Some(pipeline);
        }
        let make = |shaders: &crate::dxbc::Shaders| {
            build_pipeline(device, &base.pipeline_layout, shaders, format)
        };
        let (built, created) = build_or_fallback_shaders(
            device,
            "compact glyph",
            uber_wgsl::glyph_compact(),
            base.shaders.as_ref(),
            base.shaders_precompiled,
            is_cancelled,
            || {
                #[cfg(target_os = "windows")]
                if matches!(uber_key, UberKey::Windfoil { precompiled: true }) {
                    return crate::dxbc::glyph_compact(device, uber_wgsl::glyph_compact(), &make);
                }
                None
            },
            &make,
        )?;
        if is_cancelled() {
            return None;
        }
        if let Some((shaders, precompiled)) = created {
            base.shaders = Some(shaders);
            base.shaders_precompiled = precompiled;
        }
        if publish_cache {
            if let Some(c) = &device_cache {
                if base.shaders.is_some() {
                    c.put_compact_glyph_base(uber_key, base.clone());
                }
                c.put_compact_glyph_pipeline(uber_key, format, built.clone());
            }
            cache::flush_pipeline_cache_async(device);
        }
        Some(built)
    }
}

pub(super) fn get_or_build_unfaded_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    get_or_build_unfaded_pipeline_cancellable(device, uber_key, base, format, true, &|| false)
}

pub(super) fn get_or_build_unfaded_pipeline_cancellable(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
    publish_cache: bool,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<rune_gpu::RenderPipeline> {
    if is_cancelled() {
        return None;
    }
    let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten();
    if let Some(pipeline) = device_cache
        .as_ref()
        .and_then(|c| c.get_compact_glyph_unfaded_pipeline(uber_key, format))
    {
        return Some(pipeline);
    }
    let make = |shaders: &crate::dxbc::Shaders| {
        build_unfaded_pipeline(device, &base.pipeline_layout, shaders, format)
    };
    let (built, created) = build_or_fallback_shaders_inner::<true>(
        device,
        "compact glyph unfaded",
        uber_wgsl::glyph_compact_unfaded(),
        base.unfaded_shaders.as_ref(),
        base.unfaded_shaders_precompiled,
        is_cancelled,
        || {
            #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
            if matches!(uber_key, UberKey::Windfoil { precompiled: true }) {
                return crate::dxbc::glyph_compact_unfaded(
                    device,
                    uber_wgsl::glyph_compact_unfaded(),
                    &make,
                );
            }
            None
        },
        &make,
    )?;
    if is_cancelled() {
        return None;
    }
    if let Some((shaders, precompiled)) = created {
        base.unfaded_shaders = Some(shaders);
        base.unfaded_shaders_precompiled = precompiled;
    }
    if publish_cache {
        if let Some(c) = &device_cache {
            if base.unfaded_shaders.is_some() {
                c.put_compact_glyph_base(uber_key, base.clone());
            }
            c.put_compact_glyph_unfaded_pipeline(uber_key, format, built.clone());
        }
        cache::flush_pipeline_cache_async(device);
    }
    Some(built)
}

pub(super) fn build_compact_render_pipeline(
    device: &rune_gpu::Device,
    label: &'static str,
    pipeline_layout: &rune_gpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    vertex_entry: &'static str,
    fragment_entry: &'static str,
    format: rune_gpu::TextureFormat,
    blend: rune_gpu::BlendState,
) -> rune_gpu::RenderPipeline {
    let pipeline_cache = cache::borrow_pipeline_cache(device);
    let pipeline = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some(label),
            layout: Some(pipeline_layout),
            vertex_entry: Some(vertex_entry),
            vertex_buffers: &[Some(compact_glyph_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some(fragment_entry),
            fragment_constants: &[],
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: Some(blend),
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            cache: pipeline_cache.as_deref(),
        },
    );
    cache::note_pipeline_compiled(device);
    pipeline
}

fn build_pipeline(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    format: rune_gpu::TextureFormat,
) -> rune_gpu::RenderPipeline {
    build_compact_render_pipeline(
        device,
        "compact glyph",
        pipeline_layout,
        shaders,
        "vs_glyph_compact",
        "fs_glyph_compact",
        format,
        blend_state(Blend::SourceOver),
    )
}

fn build_unfaded_pipeline(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    format: rune_gpu::TextureFormat,
) -> rune_gpu::RenderPipeline {
    build_compact_render_pipeline(
        device,
        "compact glyph unfaded",
        pipeline_layout,
        shaders,
        "vs_glyph_compact_unfaded",
        "fs_glyph_compact_unfaded",
        format,
        blend_state(Blend::SourceOver),
    )
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn new_base_for_test(
    device: &rune_gpu::Device,
    uber_bgl: &rune_gpu::BindGroupLayout,
    shaders: crate::dxbc::Shaders,
    shaders_precompiled: bool,
) -> CompactGlyphBase {
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("compact glyph test"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    CompactGlyphBase {
        style_bgl,
        pipeline_layout,
        shaders: Some(shaders),
        shaders_precompiled,
        unfaded_shaders: None,
        unfaded_shaders_precompiled: false,
        lcd_shaders: None,
        lcd_shaders_precompiled: false,
        lcd_unfaded_shaders: None,
        lcd_unfaded_shaders_precompiled: false,
        lcd_gray_shaders: None,
        lcd_gray_shaders_precompiled: false,
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn build_pipeline_with_base_for_test(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    get_or_build_pipeline_cancellable(device, uber_key, base, format, false, &|| false)
}

/// Compiles `glyph_compact.wgsl` directly from WGSL against `uber_bgl`, bypassing precompiled
/// DXBC and `DevicePipelineCache`, so `regen_dxbc` and `pass_dxbc_is_fresh` capture wgpu's HLSL.
pub(crate) fn compile_wgsl_now(
    device: &rune_gpu::Device,
    uber_bgl: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("compact glyph"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    shader_check::checked_sync(device, || {
        let sh = crate::dxbc::Shaders::from_wgsl(device, Some("compact glyph"), uber_wgsl::glyph_compact());
        build_pipeline(device, &layout, &sh, format)
    }).ok()
}

/// Compiles `glyph_compact_unfaded.wgsl` directly from WGSL against `uber_bgl`, bypassing DXBC
/// and `DevicePipelineCache`, for `regen_dxbc` and `pass_dxbc_is_fresh`.
pub(crate) fn compile_unfaded_wgsl_now(
    device: &rune_gpu::Device,
    uber_bgl: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("compact glyph unfaded"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    shader_check::checked_sync(device, || {
        let sh = crate::dxbc::Shaders::from_flat_wgsl(
            device,
            Some("compact glyph unfaded"),
            uber_wgsl::glyph_compact_unfaded(),
        );
        build_unfaded_pipeline(device, &layout, &sh, format)
    }).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn merge_cached_base(existing: Option<CompactGlyphBase>, incoming: &CompactGlyphBase) -> CompactGlyphBase {
    let Some(mut merged) = existing else {
        return incoming.clone();
    };
    let merge_slot = |dst: &mut Option<crate::dxbc::Shaders>,
                          dst_pre: &mut bool,
                          src: &Option<crate::dxbc::Shaders>,
                          src_pre: bool| {
        if src.is_some() && (dst.is_none() || (*dst_pre && !src_pre)) {
            *dst = src.clone();
            *dst_pre = src_pre;
        }
    };
    merge_slot(&mut merged.shaders, &mut merged.shaders_precompiled, &incoming.shaders, incoming.shaders_precompiled);
    merge_slot(&mut merged.unfaded_shaders, &mut merged.unfaded_shaders_precompiled, &incoming.unfaded_shaders, incoming.unfaded_shaders_precompiled);
    merge_slot(&mut merged.lcd_shaders, &mut merged.lcd_shaders_precompiled, &incoming.lcd_shaders, incoming.lcd_shaders_precompiled);
    merge_slot(&mut merged.lcd_unfaded_shaders, &mut merged.lcd_unfaded_shaders_precompiled, &incoming.lcd_unfaded_shaders, incoming.lcd_unfaded_shaders_precompiled);
    merge_slot(&mut merged.lcd_gray_shaders, &mut merged.lcd_gray_shaders_precompiled, &incoming.lcd_gray_shaders, incoming.lcd_gray_shaders_precompiled);
    merged
}

/// Publishes background-built compact-glyph base/pipelines into `DevicePipelineCache` strictly on
/// the UI thread after `poll()` receives `Ready` on a live, non-parked renderer.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn publish_compact_glyph_build(
    device: &rune_gpu::Device,
    built: &CompactGlyphBuildOutput,
) {
    if let Some(c) = cache::for_device(device) {
        let merged = merge_cached_base(c.get_compact_glyph_base(built.uber_key), &built.base);
        c.put_compact_glyph_base(built.uber_key, merged);
        if built.primary.0 != rune_gpu::TextureFormat::Rgba8Snorm {
            c.put_compact_glyph_pipeline(built.uber_key, built.primary.0, built.primary.1.clone());
            if let Some(u) = &built.primary_unfaded {
                c.put_compact_glyph_unfaded_pipeline(built.uber_key, built.primary.0, u.clone());
            }
        }
        for (fmt, pipe) in &built.extra {
            if *fmt != rune_gpu::TextureFormat::Rgba8Snorm {
                c.put_compact_glyph_pipeline(built.uber_key, *fmt, pipe.clone());
            }
        }
        for (fmt, pipe) in &built.extra_unfaded {
            if *fmt != rune_gpu::TextureFormat::Rgba8Snorm {
                c.put_compact_glyph_unfaded_pipeline(built.uber_key, *fmt, pipe.clone());
            }
        }
        if let Some(Some((fmt, pipe))) = &built.lcd
            && *fmt != rune_gpu::TextureFormat::Rgba8Snorm
        {
            c.put_compact_glyph_lcd_pipeline(built.uber_key, *fmt, pipe.clone());
        }
        if let Some((fmt, pipe)) = &built.lcd_unfaded
            && *fmt != rune_gpu::TextureFormat::Rgba8Snorm
        {
            c.put_compact_glyph_lcd_unfaded_pipeline(built.uber_key, *fmt, pipe.clone());
        }
        for (fmt, pipe) in &built.lcd_gray_extra {
            if *fmt != rune_gpu::TextureFormat::Rgba8Snorm {
                c.put_compact_glyph_lcd_gray_pipeline(built.uber_key, *fmt, pipe.clone());
            }
        }
    }
    cache::flush_pipeline_cache_async(device);
}

impl CompactGlyphGpu {
    /// Constructs [`CompactGlyphGpu`] synchronously in O(1) when every required pipeline already
    /// resides in `DevicePipelineCache`; returns `None` without compiling on any cache miss.
    pub(super) fn try_new_cached(
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        format: rune_gpu::TextureFormat,
        extra_formats: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        want_lcd: bool,
    ) -> Option<Self> {
        if !supports_compact_glyphs(device) {
            return None;
        }
        let pipeline = try_get_cached_pipeline(device, uber_key, format)?;
        let unfaded_pipeline = try_get_cached_unfaded_pipeline(device, uber_key, format);
        let (lcd_pipeline, lcd_unfaded_pipeline) = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                (CompactLcdPipeline::Unsupported, None)
            } else {
                let lcd = try_get_cached_lcd_pipeline(device, uber_key, format)?;
                let lcd_u = try_get_cached_lcd_unfaded_pipeline(device, uber_key, format);
                (CompactLcdPipeline::Built(lcd), lcd_u)
            }
        } else {
            (CompactLcdPipeline::Unbuilt, None)
        };
        let mut extra_pipelines = Vec::with_capacity(extra_formats.len());
        let mut extra_unfaded_pipelines = Vec::with_capacity(extra_formats.len());
        for &(extra_fmt, _) in extra_formats {
            if extra_fmt == format || extra_pipelines.iter().any(|(f, _)| *f == extra_fmt) {
                continue;
            }
            let p = try_get_cached_pipeline(device, uber_key, extra_fmt)?;
            extra_pipelines.push((extra_fmt, p));
            if let Some(u) = try_get_cached_unfaded_pipeline(device, uber_key, extra_fmt) {
                extra_unfaded_pipelines.push((extra_fmt, u));
            }
        }
        let base = get_or_build_base(device, uber_key, uber_bgl);
        Some(Self::from_parts(
            device,
            base.style_bgl,
            format,
            pipeline,
            unfaded_pipeline,
            extra_pipelines,
            extra_unfaded_pipelines,
            lcd_pipeline,
            lcd_unfaded_pipeline,
        ))
    }

    pub(super) fn try_ensure_extra_cached(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        if format == self.pipeline_format || self.extra_pipelines.iter().any(|(f, _)| *f == format)
        {
            return true;
        }
        let Some(p) = try_get_cached_pipeline(device, uber_key, format) else {
            return false;
        };
        self.extra_pipelines.push((format, p));
        if !self.extra_unfaded_pipelines.iter().any(|(f, _)| *f == format)
            && let Some(u) = try_get_cached_unfaded_pipeline(device, uber_key, format)
        {
            self.extra_unfaded_pipelines.push((format, u));
        }
        true
    }

    pub(super) fn try_promote_cached(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        new_primary: rune_gpu::TextureFormat,
    ) -> bool {
        if self.pipeline_format == new_primary {
            return true;
        }
        let next = if let Some(i) = self
            .extra_pipelines
            .iter()
            .position(|(f, _)| *f == new_primary)
        {
            self.extra_pipelines.swap_remove(i).1
        } else if let Some(p) = try_get_cached_pipeline(device, uber_key, new_primary) {
            p
        } else {
            return false;
        };
        let next_unfaded = if let Some(i) = self
            .extra_unfaded_pipelines
            .iter()
            .position(|(f, _)| *f == new_primary)
        {
            Some(self.extra_unfaded_pipelines.swap_remove(i).1)
        } else {
            try_get_cached_unfaded_pipeline(device, uber_key, new_primary)
        };
        let old_primary = std::mem::replace(&mut self.pipeline_format, new_primary);
        let old = std::mem::replace(&mut self.pipeline, next);
        if !self.extra_pipelines.iter().any(|(f, _)| *f == old_primary) {
            self.extra_pipelines.push((old_primary, old));
        }
        if let Some(old_u) = std::mem::replace(&mut self.unfaded_pipeline, next_unfaded)
            && !self.extra_unfaded_pipelines.iter().any(|(f, _)| *f == old_primary)
        {
            self.extra_unfaded_pipelines.push((old_primary, old_u));
        }
        if !matches!(self.lcd_pipeline, CompactLcdPipeline::Unsupported) {
            self.lcd_pipeline = CompactLcdPipeline::Unbuilt;
        }
        self.lcd_unfaded_pipeline = None;
        true
    }

    pub(super) fn try_reconcile_extra_cached(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
    ) -> bool {
        if !self.try_promote_cached(device, uber_key, primary) {
            return false;
        }
        for &(fmt, _) in extra {
            if !self.try_ensure_extra_cached(device, uber_key, fmt) {
                return false;
            }
        }
        true
    }

    pub(super) fn try_rebind_cached(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        want_lcd: bool,
    ) -> bool {
        let Some(primary_pipe) = try_get_cached_pipeline(device, uber_key, primary) else {
            return false;
        };
        let primary_unfaded = try_get_cached_unfaded_pipeline(device, uber_key, primary);
        let (lcd_pipeline, lcd_unfaded) = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                (CompactLcdPipeline::Unsupported, None)
            } else if let Some(p) = try_get_cached_lcd_pipeline(device, uber_key, primary) {
                let u = try_get_cached_lcd_unfaded_pipeline(device, uber_key, primary);
                (CompactLcdPipeline::Built(p), u)
            } else {
                return false;
            }
        } else {
            (CompactLcdPipeline::Unbuilt, None)
        };
        let mut next_extra = Vec::with_capacity(extra.len());
        let mut next_extra_unfaded = Vec::with_capacity(extra.len());
        for &(fmt, _) in extra {
            if fmt == primary || next_extra.iter().any(|(f, _)| *f == fmt) {
                continue;
            }
            let Some(p) = try_get_cached_pipeline(device, uber_key, fmt) else {
                return false;
            };
            next_extra.push((fmt, p));
            if let Some(u) = try_get_cached_unfaded_pipeline(device, uber_key, fmt) {
                next_extra_unfaded.push((fmt, u));
            }
        }
        let next_lcd_gray = if self.has_skipped_wide() && self.has_active_lcd() {
            let include_primary = !matches!(lcd_pipeline, CompactLcdPipeline::Built(_));
            let Some(grays) =
                Self::try_collect_cached_lcd_gray(device, uber_key, primary, extra, include_primary)
            else {
                return false;
            };
            grays
        } else {
            Vec::new()
        };
        let base = get_or_build_base(device, uber_key, uber_bgl);
        self.style_bgl = base.style_bgl;
        self.style_bind_group = Self::style_bind(device, &self.style_bgl, &self.style_buffer);
        self.pipeline_format = primary;
        self.pipeline = primary_pipe;
        self.unfaded_pipeline = primary_unfaded;
        self.extra_pipelines = next_extra;
        self.extra_unfaded_pipelines = next_extra_unfaded;
        self.lcd_pipeline = lcd_pipeline;
        self.lcd_unfaded_pipeline = lcd_unfaded;
        self.lcd_gray_pipelines = next_lcd_gray; self.failed_formats.clear_all();
        true
    }
}

/// Outcome of [`crate::Renderer::prepare_compact_glyphs`].
pub(crate) struct CompactPrepareOutcome {
    pub uploaded_glyphs: u64,
    pub uploaded_style_bytes: u64,
    /// Lifecycle transition to apply AFTER `sync_compact_and_flush_wide` repairs any previously
    /// skipped wide slots back into `Renderer::instances`.
    pub deferred_event: Option<CompactLifecycleEvent>,
}

impl CompactPrepareOutcome {
    #[inline]
    pub(super) const fn empty() -> Self {
        Self {
            uploaded_glyphs: 0,
            uploaded_style_bytes: 0,
            deferred_event: None,
        }
    }
}
