#![forbid(unsafe_code)]
//! Device capability checks and `DevicePipelineCache` integration for the `24 B` compact gray
//! (`glyph_compact.wgsl`) and dual-source LCD (`glyph_compact_lcd.wgsl`) glyph pipelines.

use super::super::classify::COMPACT_STYLE_ENTRY_BYTES;
use super::build::CompactLifecycleEvent;
use super::gpu::{CompactGlyphGpu, CompactLcdPipeline};
use super::{COMPACT_STYLE_BLOCK_BYTES, compact_glyph_vertex_layout};
use crate::{
    Blend, blend_state, metallib,
    pipelines::cache::{self, CompactGlyphBase, UberKey},
    shader_check, uber_wgsl,
};

/// Minimum uniform buffers per shader stage required by `glyph_compact*.wgsl`
/// (`g`, `projection`, and `style_block`).
const MIN_UNIFORM_BUFFERS_PER_STAGE: u32 = 3;

const _: () = {
    assert!(COMPACT_STYLE_BLOCK_BYTES >= COMPACT_STYLE_ENTRY_BYTES);
};

/// Whether `device`'s hardware/WebGL limits support the `24 B` compact gray-glyph pipeline
/// (2 bind groups, 3 uniform buffers in vertex stage, and a 4 KiB uniform binding size).
#[inline]
pub fn supports_compact_glyphs(device: &wgpu::Device) -> bool {
    let limits = device.limits();
    limits.max_bind_groups >= 2
        && limits.max_uniform_buffers_per_shader_stage >= MIN_UNIFORM_BUFFERS_PER_STAGE
        && limits.max_uniform_buffer_binding_size >= COMPACT_STYLE_BLOCK_BYTES
}

/// Whether `device` supports the `24 B` compact dual-source LCD-glyph pipeline
/// ([`supports_compact_glyphs`] plus `wgpu::Features::DUAL_SOURCE_BLENDING`).
#[inline]
pub fn supports_compact_lcd_glyphs(device: &wgpu::Device) -> bool {
    supports_compact_glyphs(device)
        && device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING)
}

#[inline]
pub(super) fn try_get_cached_pipeline(
    device: &wgpu::Device,
    uber_key: UberKey,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    (format != wgpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten()
        .and_then(|c| c.get_compact_glyph_pipeline(uber_key, format))
}

#[inline]
pub(super) fn try_get_cached_lcd_pipeline(
    device: &wgpu::Device,
    uber_key: UberKey,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    (format != wgpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten()
        .and_then(|c| c.get_compact_glyph_lcd_pipeline(uber_key, format))
}

pub(super) fn get_or_build_base(
    device: &wgpu::Device,
    uber_key: UberKey,
    uber_bgl: &wgpu::BindGroupLayout,
) -> CompactGlyphBase {
    get_or_build_base_cancellable(device, uber_key, uber_bgl, true, &|| false)
        .expect("uncancellable base build cannot cancel")
}

pub(super) fn get_or_build_base_cancellable(
    device: &wgpu::Device,
    uber_key: UberKey,
    uber_bgl: &wgpu::BindGroupLayout,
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
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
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
        lcd_shaders: None,
        lcd_shaders_precompiled: false,
    };
    if publish_cache && let Some(c) = &device_cache {
        c.put_compact_glyph_base(uber_key, base.clone());
    }
    Some(base)
}

pub(super) fn get_or_build_pipeline(
    device: &wgpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    get_or_build_pipeline_cancellable(device, uber_key, base, format, true, &|| false)
}

pub(super) fn get_or_build_pipeline_cancellable(
    device: &wgpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: wgpu::TextureFormat,
    publish_cache: bool,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<wgpu::RenderPipeline> {
    if is_cancelled() {
        return None;
    }
    let device_cache = (format != wgpu::TextureFormat::Rgba8Snorm)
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
    let compile_wgsl = || {
        shader_check::checked_sync(device, || {
            let shaders = crate::dxbc::Shaders::from_wgsl(
                device,
                Some("compact glyph"),
                uber_wgsl::glyph_compact(),
            );
            let pipeline = make(&shaders);
            (shaders, pipeline)
        })
        .ok()
    };
    let mut created_shaders: Option<(crate::dxbc::Shaders, bool)> = None;
    let built = if let Some(shaders) = base.shaders.as_ref() {
        #[cfg(target_os = "windows")]
        let cached_try = if base.shaders_precompiled {
            crate::dxbc::checked(device, "compact glyph", crate::dxbc::WGSL, || make(shaders))
        } else {
            shader_check::checked_sync(device, || make(shaders)).ok()
        };
        #[cfg(not(target_os = "windows"))]
        let cached_try = shader_check::checked_sync(device, || make(shaders)).ok();
        if let Some(pipeline) = cached_try {
            pipeline
        } else if base.shaders_precompiled {
            if is_cancelled() {
                return None;
            }
            let (shaders, pipeline) = compile_wgsl()?;
            created_shaders = Some((shaders, false));
            pipeline
        } else {
            return None;
        }
    } else {
        #[cfg(target_os = "windows")]
        let precompiled = if matches!(uber_key, UberKey::Windfoil { precompiled: true }) {
            crate::dxbc::glyph_compact(device, uber_wgsl::glyph_compact(), &make)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let precompiled: Option<(crate::dxbc::Shaders, wgpu::RenderPipeline)> = None;
        if let Some((shaders, pipeline)) = precompiled {
            created_shaders = Some((shaders, true));
            pipeline
        } else {
            let (shaders, pipeline) = compile_wgsl()?;
            created_shaders = Some((shaders, false));
            pipeline
        }
    };
    if is_cancelled() {
        return None;
    }
    if let Some((shaders, precompiled)) = created_shaders {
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

pub(super) fn get_or_build_lcd_pipeline(
    device: &wgpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    get_or_build_lcd_pipeline_cancellable(device, uber_key, base, format, true, &|| false)
}

pub(super) fn get_or_build_lcd_pipeline_cancellable(
    device: &wgpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: wgpu::TextureFormat,
    publish_cache: bool,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<wgpu::RenderPipeline> {
    if is_cancelled() || !supports_compact_lcd_glyphs(device) {
        return None;
    }
    let device_cache = (format != wgpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten();
    if let Some(pipeline) = device_cache
        .as_ref()
        .and_then(|c| c.get_compact_glyph_lcd_pipeline(uber_key, format))
    {
        return Some(pipeline);
    }
    let make = |shaders: &crate::dxbc::Shaders| {
        build_lcd_pipeline(device, &base.pipeline_layout, shaders, format)
    };
    let compile_wgsl = || {
        shader_check::checked_sync(device, || {
            let shaders = crate::dxbc::Shaders::from_wgsl(
                device,
                Some("compact LCD glyph"),
                uber_wgsl::glyph_compact_lcd(),
            );
            let pipeline = make(&shaders);
            (shaders, pipeline)
        })
        .ok()
    };
    let mut created_shaders: Option<(crate::dxbc::Shaders, bool)> = None;
    let built = if let Some(shaders) = base.lcd_shaders.as_ref() {
        #[cfg(target_os = "windows")]
        let cached_try = if base.lcd_shaders_precompiled {
            crate::dxbc::checked(device, "compact LCD glyph", crate::dxbc::WGSL, || make(shaders))
        } else {
            shader_check::checked_sync(device, || make(shaders)).ok()
        };
        #[cfg(not(target_os = "windows"))]
        let cached_try = shader_check::checked_sync(device, || make(shaders)).ok();
        if let Some(pipeline) = cached_try {
            pipeline
        } else if base.lcd_shaders_precompiled {
            if is_cancelled() {
                return None;
            }
            let (shaders, pipeline) = compile_wgsl()?;
            created_shaders = Some((shaders, false));
            pipeline
        } else {
            return None;
        }
    } else {
        #[cfg(target_os = "windows")]
        let precompiled = if matches!(uber_key, UberKey::Windfoil { precompiled: true }) {
            crate::dxbc::glyph_compact_lcd(device, uber_wgsl::glyph_compact_lcd(), &make)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let precompiled: Option<(crate::dxbc::Shaders, wgpu::RenderPipeline)> = None;
        if let Some((shaders, pipeline)) = precompiled {
            created_shaders = Some((shaders, true));
            pipeline
        } else {
            let (shaders, pipeline) = compile_wgsl()?;
            created_shaders = Some((shaders, false));
            pipeline
        }
    };
    if is_cancelled() {
        return None;
    }
    if let Some((shaders, precompiled)) = created_shaders {
        base.lcd_shaders = Some(shaders);
        base.lcd_shaders_precompiled = precompiled;
    }
    if publish_cache {
        if let Some(c) = &device_cache {
            if base.lcd_shaders.is_some() {
                c.put_compact_glyph_base(uber_key, base.clone());
            }
            c.put_compact_glyph_lcd_pipeline(uber_key, format, built.clone());
        }
        cache::flush_pipeline_cache_async(device);
    }
    Some(built)
}

/// Builds a lazy single-source grayscale fallback pipeline (`fs_glyph_compact_lcd_gray`) from
/// live WGSL for packed 3-texel LCD runs drawn onto a non-LCD target (e.g. `set_format` or
/// `add_format` without an intervening `prepare`).
pub(super) fn build_lcd_gray_fallback_pipeline(
    device: &wgpu::Device,
    uber_key: UberKey,
    uber_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    let base = get_or_build_base(device, uber_key, uber_bgl);
    build_lcd_gray_fallback_pipeline_with_base(device, &base, format)
}

pub(super) fn build_lcd_gray_fallback_pipeline_with_base(
    device: &wgpu::Device,
    base: &CompactGlyphBase,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    let make = |shaders: &crate::dxbc::Shaders| {
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let pipeline = shaders.create_render_pipeline(
            device,
            &crate::dxbc::RenderPipelineSpec {
                label: Some("compact LCD glyph gray fallback"),
                layout: Some(&base.pipeline_layout),
                vertex_entry: Some("vs_glyph_compact"),
                vertex_buffers: &[Some(compact_glyph_vertex_layout())],
                primitive: metallib::uber_primitive(),
                fragment_entry: Some("fs_glyph_compact_lcd_gray"),
                fragment_constants: &[],
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(blend_state(Blend::SourceOver)),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                cache: pipeline_cache.as_deref(),
            },
        );
        cache::note_pipeline_compiled(device);
        pipeline
    };
    if let Some(shaders) = base.shaders.as_ref()
        && !base.shaders_precompiled
    {
        return shader_check::checked_sync(device, || make(shaders)).ok();
    }
    shader_check::checked_sync(device, || {
        let shaders = crate::dxbc::Shaders::from_wgsl(
            device,
            Some("compact glyph"),
            uber_wgsl::glyph_compact(),
        );
        make(&shaders)
    })
    .ok()
}

fn build_pipeline(
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let pipeline_cache = cache::borrow_pipeline_cache(device);
    let pipeline = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("compact glyph"),
            layout: Some(pipeline_layout),
            vertex_entry: Some("vs_glyph_compact"),
            vertex_buffers: &[Some(compact_glyph_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs_glyph_compact"),
            fragment_constants: &[],
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(blend_state(Blend::SourceOver)),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            cache: pipeline_cache.as_deref(),
        },
    );
    cache::note_pipeline_compiled(device);
    pipeline
}

fn build_lcd_pipeline(
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let pipeline_cache = cache::borrow_pipeline_cache(device);
    let pipeline = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("compact LCD glyph"),
            layout: Some(pipeline_layout),
            vertex_entry: Some("vs_glyph_compact_lcd"),
            vertex_buffers: &[Some(compact_glyph_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs_glyph_compact_lcd"),
            fragment_constants: &[],
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(crate::variant::lcd::lcd_blend_state()),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            cache: pipeline_cache.as_deref(),
        },
    );
    cache::note_pipeline_compiled(device);
    pipeline
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn new_base_for_test(
    device: &wgpu::Device,
    uber_bgl: &wgpu::BindGroupLayout,
    shaders: crate::dxbc::Shaders,
    shaders_precompiled: bool,
) -> CompactGlyphBase {
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("compact glyph test"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    CompactGlyphBase {
        style_bgl,
        pipeline_layout,
        shaders: Some(shaders),
        shaders_precompiled,
        lcd_shaders: None,
        lcd_shaders_precompiled: false,
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn build_pipeline_with_base_for_test(
    device: &wgpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    get_or_build_pipeline_cancellable(device, uber_key, base, format, false, &|| false)
}

/// Compiles `glyph_compact.wgsl` directly from WGSL against `uber_bgl`, bypassing precompiled
/// DXBC and `DevicePipelineCache`, so `regen_dxbc` and `pass_dxbc_is_fresh` capture wgpu's HLSL.
pub(crate) fn compile_wgsl_now(
    device: &wgpu::Device,
    uber_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("compact glyph"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    shader_check::checked_sync(device, || {
        let sh = crate::dxbc::Shaders::from_wgsl(device, Some("compact glyph"), uber_wgsl::glyph_compact());
        build_pipeline(device, &layout, &sh, format)
    }).ok()
}

/// Compiles `glyph_compact_lcd.wgsl` directly from WGSL against `uber_bgl`, bypassing precompiled
/// DXBC and `DevicePipelineCache`, so `regen_dxbc` and `pass_dxbc_is_fresh` capture wgpu's HLSL.
pub(crate) fn compile_lcd_wgsl_now(
    device: &wgpu::Device,
    uber_bgl: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    if !supports_compact_lcd_glyphs(device) {
        return None;
    }
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("compact LCD glyph"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    shader_check::checked_sync(device, || {
        let sh = crate::dxbc::Shaders::from_wgsl(device, Some("compact LCD glyph"), uber_wgsl::glyph_compact_lcd());
        build_lcd_pipeline(device, &layout, &sh, format)
    }).ok()
}

/// Publishes background-built compact-glyph base/pipelines into `DevicePipelineCache` strictly on
/// the UI thread after `poll()` receives `Ready` on a live, non-parked renderer.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn publish_compact_glyph_build(
    device: &wgpu::Device,
    uber_key: UberKey,
    base: &CompactGlyphBase,
    primary: (wgpu::TextureFormat, &wgpu::RenderPipeline),
    extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
    lcd: Option<(wgpu::TextureFormat, &wgpu::RenderPipeline)>,
) {
    if let Some(c) = cache::for_device(device) {
        let should_put_base = match c.get_compact_glyph_base(uber_key) {
            None => true,
            Some(existing) => {
                (existing.shaders.is_none() && base.shaders.is_some())
                    || (existing.shaders_precompiled
                        && !base.shaders_precompiled
                        && base.shaders.is_some())
                    || (existing.lcd_shaders.is_none() && base.lcd_shaders.is_some())
                    || (existing.lcd_shaders_precompiled
                        && !base.lcd_shaders_precompiled
                        && base.lcd_shaders.is_some())
            }
        };
        if should_put_base {
            c.put_compact_glyph_base(uber_key, base.clone());
        }
        if primary.0 != wgpu::TextureFormat::Rgba8Snorm {
            c.put_compact_glyph_pipeline(uber_key, primary.0, primary.1.clone());
        }
        for (fmt, pipe) in extra {
            if *fmt != wgpu::TextureFormat::Rgba8Snorm {
                c.put_compact_glyph_pipeline(uber_key, *fmt, pipe.clone());
            }
        }
        if let Some((fmt, pipe)) = lcd
            && fmt != wgpu::TextureFormat::Rgba8Snorm
        {
            c.put_compact_glyph_lcd_pipeline(uber_key, fmt, pipe.clone());
        }
    }
    cache::flush_pipeline_cache_async(device);
}

impl CompactGlyphGpu {
    /// Constructs [`CompactGlyphGpu`] synchronously in O(1) when every required pipeline already
    /// resides in `DevicePipelineCache`; returns `None` without compiling on any cache miss.
    pub(super) fn try_new_cached(
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
        extra_formats: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
        want_lcd: bool,
    ) -> Option<Self> {
        if !supports_compact_glyphs(device) {
            return None;
        }
        let pipeline = try_get_cached_pipeline(device, uber_key, format)?;
        let lcd_pipeline = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                CompactLcdPipeline::Unsupported
            } else {
                CompactLcdPipeline::Built(try_get_cached_lcd_pipeline(device, uber_key, format)?)
            }
        } else {
            CompactLcdPipeline::Unbuilt
        };
        let mut extra_pipelines = Vec::with_capacity(extra_formats.len());
        for &(extra_fmt, _) in extra_formats {
            if extra_fmt == format || extra_pipelines.iter().any(|(f, _)| *f == extra_fmt) {
                continue;
            }
            let p = try_get_cached_pipeline(device, uber_key, extra_fmt)?;
            extra_pipelines.push((extra_fmt, p));
        }
        let base = get_or_build_base(device, uber_key, uber_bgl);
        Some(Self::from_parts(
            device,
            base.style_bgl,
            format,
            pipeline,
            extra_pipelines,
            lcd_pipeline,
        ))
    }

    pub(super) fn try_ensure_lcd_cached(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        format: wgpu::TextureFormat,
    ) -> bool {
        if format != self.pipeline_format {
            return false;
        }
        match self.lcd_pipeline {
            CompactLcdPipeline::Built(_) | CompactLcdPipeline::Unsupported => true,
            CompactLcdPipeline::Unbuilt => {
                if !supports_compact_lcd_glyphs(device) {
                    self.lcd_pipeline = CompactLcdPipeline::Unsupported;
                    return true;
                }
                if let Some(p) = try_get_cached_lcd_pipeline(device, uber_key, format) {
                    self.lcd_pipeline = CompactLcdPipeline::Built(p);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Ensures every secondary format in `extra` has a grayscale LCD fallback whenever
    /// `self.plan.has_lcd_runs()` (rolling back to gray-only if any fails) and records
    /// `SyncBasis` unless a qualifying LCD run still needs an `Unbuilt` LCD pipeline.
    pub(super) fn finalize_lcd_plan(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
        instances: &[crate::Instance],
        want_lcd: bool,
    ) -> bool {
        let lcd_built = self.can_draw_lcd(self.pipeline_format);
        let mut rolled_back = self.plan.has_lcd_runs() && !lcd_built;
        if self.plan.has_lcd_runs() && !rolled_back {
            for &(fmt, _) in extra {
                if fmt != self.pipeline_format
                    && !self.ensure_lcd_gray_fallback(device, uber_key, uber_bgl, fmt)
                {
                    rolled_back = true;
                    break;
                }
            }
        }
        if rolled_back {
            self.plan.pack_with_lcd(instances, false);
        }
        let pending_lcd =
            want_lcd && self.lcd_needs_build(true) && super::has_compact_lcd_candidate(instances);
        if !pending_lcd {
            self.plan.note_sync_basis(want_lcd, lcd_built);
        }
        rolled_back
    }

    pub(super) fn try_ensure_extra_cached(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        format: wgpu::TextureFormat,
    ) -> bool {
        if format == self.pipeline_format || self.extra_pipelines.iter().any(|(f, _)| *f == format)
        {
            return true;
        }
        let Some(p) = try_get_cached_pipeline(device, uber_key, format) else {
            return false;
        };
        self.extra_pipelines.push((format, p));
        true
    }

    pub(super) fn try_promote_cached(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        new_primary: wgpu::TextureFormat,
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
        let old_primary = std::mem::replace(&mut self.pipeline_format, new_primary);
        let old = std::mem::replace(&mut self.pipeline, next);
        if !self.extra_pipelines.iter().any(|(f, _)| *f == old_primary) {
            self.extra_pipelines.push((old_primary, old));
        }
        if !matches!(self.lcd_pipeline, CompactLcdPipeline::Unsupported) {
            self.lcd_pipeline = CompactLcdPipeline::Unbuilt;
        }
        true
    }

    pub(super) fn try_reconcile_extra_cached(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        primary: wgpu::TextureFormat,
        extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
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
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        primary: wgpu::TextureFormat,
        extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
        want_lcd: bool,
    ) -> bool {
        let Some(primary_pipe) = try_get_cached_pipeline(device, uber_key, primary) else {
            return false;
        };
        let lcd_pipeline = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                CompactLcdPipeline::Unsupported
            } else if let Some(p) = try_get_cached_lcd_pipeline(device, uber_key, primary) {
                CompactLcdPipeline::Built(p)
            } else {
                return false;
            }
        } else {
            CompactLcdPipeline::Unbuilt
        };
        let mut next_extra = Vec::with_capacity(extra.len());
        for &(fmt, _) in extra {
            if fmt == primary || next_extra.iter().any(|(f, _)| *f == fmt) {
                continue;
            }
            let Some(p) = try_get_cached_pipeline(device, uber_key, fmt) else {
                return false;
            };
            next_extra.push((fmt, p));
        }
        let base = get_or_build_base(device, uber_key, uber_bgl);
        self.style_bgl = base.style_bgl;
        self.style_bind_group = Self::style_bind(device, &self.style_bgl, &self.style_buffer);
        self.pipeline_format = primary;
        self.pipeline = primary_pipe;
        self.extra_pipelines = next_extra;
        self.lcd_pipeline = lcd_pipeline;
        self.lcd_gray_pipelines.clear();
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
