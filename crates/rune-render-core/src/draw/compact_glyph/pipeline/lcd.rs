#![forbid(unsafe_code)]
//! Dual-source LCD (`glyph_compact_lcd.wgsl`, `glyph_compact_lcd_unfaded.wgsl`) and grayscale
//! fallback (`fs_glyph_compact_lcd_gray`) pipeline builders and `DevicePipelineCache` integration.

use super::{build_compact_render_pipeline, build_or_fallback_shaders, supports_compact_glyphs};
use crate::draw::compact_glyph::gpu::{CompactGlyphGpu, CompactLcdPipeline};
use crate::draw::compact_glyph::has_compact_lcd_candidate;
use crate::{
    Blend, blend_state,
    pipelines::cache::{self, CompactGlyphBase, UberKey},
    shader_check, uber_wgsl,
};

/// Whether `device` supports the `24 B` compact dual-source LCD-glyph pipeline
/// ([`supports_compact_glyphs`] plus `wgpu::Features::DUAL_SOURCE_BLENDING`).
#[inline]
pub fn supports_compact_lcd_glyphs(device: &rune_gpu::Device) -> bool {
    supports_compact_glyphs(device)
        && device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING)
}

#[inline]
pub(in crate::draw::compact_glyph) fn try_get_cached_lcd_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    (format != rune_gpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten()
        .and_then(|c| c.get_compact_glyph_lcd_pipeline(uber_key, format))
}

#[inline]
pub(in crate::draw::compact_glyph) fn try_get_cached_lcd_unfaded_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    (format != rune_gpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten()
        .and_then(|c| c.get_compact_glyph_lcd_unfaded_pipeline(uber_key, format))
}

#[inline]
pub(in crate::draw::compact_glyph) fn try_get_cached_lcd_gray_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    (format != rune_gpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten()
        .and_then(|c| c.get_compact_glyph_lcd_gray_pipeline(uber_key, format))
}

pub(in crate::draw::compact_glyph) fn get_or_build_lcd_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    get_or_build_lcd_pipeline_cancellable(device, uber_key, base, format, true, &|| false)
}

pub(in crate::draw::compact_glyph) fn get_or_build_lcd_pipeline_cancellable(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
    publish_cache: bool,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<rune_gpu::RenderPipeline> {
    if is_cancelled() || !supports_compact_lcd_glyphs(device) {
        return None;
    }
    let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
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
    let (built, created) = build_or_fallback_shaders(
        device,
        "compact LCD glyph",
        uber_wgsl::glyph_compact_lcd(),
        base.lcd_shaders.as_ref(),
        base.lcd_shaders_precompiled,
        is_cancelled,
        || {
            #[cfg(target_os = "windows")]
            if matches!(uber_key, UberKey::Windfoil { precompiled: true }) {
                return crate::dxbc::glyph_compact_lcd(
                    device,
                    uber_wgsl::glyph_compact_lcd(),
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

pub(in crate::draw::compact_glyph) fn get_or_build_lcd_unfaded_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    get_or_build_lcd_unfaded_pipeline_cancellable(device, uber_key, base, format, true, &|| false)
}

pub(in crate::draw::compact_glyph) fn get_or_build_lcd_unfaded_pipeline_cancellable(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
    publish_cache: bool,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<rune_gpu::RenderPipeline> {
    if is_cancelled() || !supports_compact_lcd_glyphs(device) {
        return None;
    }
    let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten();
    if let Some(pipeline) = device_cache
        .as_ref()
        .and_then(|c| c.get_compact_glyph_lcd_unfaded_pipeline(uber_key, format))
    {
        return Some(pipeline);
    }
    let make = |shaders: &crate::dxbc::Shaders| {
        build_lcd_unfaded_pipeline(device, &base.pipeline_layout, shaders, format)
    };
    let (built, created) = build_or_fallback_shaders(
        device,
        "compact LCD glyph unfaded",
        uber_wgsl::glyph_compact_lcd_unfaded(),
        base.lcd_unfaded_shaders.as_ref(),
        base.lcd_unfaded_shaders_precompiled,
        is_cancelled,
        || {
            #[cfg(target_os = "windows")]
            if matches!(uber_key, UberKey::Windfoil { precompiled: true }) {
                return crate::dxbc::glyph_compact_lcd_unfaded(
                    device,
                    uber_wgsl::glyph_compact_lcd_unfaded(),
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
        base.lcd_unfaded_shaders = Some(shaders);
        base.lcd_unfaded_shaders_precompiled = precompiled;
    }
    if publish_cache {
        if let Some(c) = &device_cache {
            if base.lcd_unfaded_shaders.is_some() {
                c.put_compact_glyph_base(uber_key, base.clone());
            }
            c.put_compact_glyph_lcd_unfaded_pipeline(uber_key, format, built.clone());
        }
        cache::flush_pipeline_cache_async(device);
    }
    Some(built)
}

/// Builds or retrieves from `DevicePipelineCache` the single-source grayscale fallback pipeline
/// (`fs_glyph_compact_lcd_gray`), using precompiled `glyph_compact.vs.dxbc` +
/// `glyph_compact_lcd_gray.fs.dxbc` on Windows DX12 so isolated layers and secondary windows never
/// invoke FXC on the UI thread.
pub(in crate::draw::compact_glyph) fn get_or_build_lcd_gray_pipeline(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    get_or_build_lcd_gray_pipeline_cancellable(device, uber_key, base, format, true, &|| false)
}

pub(in crate::draw::compact_glyph) fn get_or_build_lcd_gray_pipeline_cancellable(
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
        .and_then(|c| c.get_compact_glyph_lcd_gray_pipeline(uber_key, format))
    {
        return Some(pipeline);
    }
    let make = |shaders: &crate::dxbc::Shaders| {
        build_lcd_gray_pipeline(device, &base.pipeline_layout, shaders, format)
    };
    let (cached, cached_precompiled) = if base.lcd_gray_shaders.is_some() {
        (base.lcd_gray_shaders.as_ref(), base.lcd_gray_shaders_precompiled)
    } else if base.shaders.is_some() && !base.shaders_precompiled {
        (base.shaders.as_ref(), false)
    } else {
        (None, false)
    };
    let (built, created) = build_or_fallback_shaders(
        device,
        "compact LCD glyph gray fallback",
        uber_wgsl::glyph_compact(),
        cached,
        cached_precompiled,
        is_cancelled,
        || {
            #[cfg(target_os = "windows")]
            if matches!(uber_key, UberKey::Windfoil { precompiled: true }) {
                return crate::dxbc::glyph_compact_lcd_gray(
                    device,
                    uber_wgsl::glyph_compact(),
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
        base.lcd_gray_shaders = Some(shaders);
        base.lcd_gray_shaders_precompiled = precompiled;
    }
    if publish_cache {
        if let Some(c) = &device_cache {
            if base.lcd_gray_shaders.is_some() {
                c.put_compact_glyph_base(uber_key, base.clone());
            }
            c.put_compact_glyph_lcd_gray_pipeline(uber_key, format, built.clone());
        }
        cache::flush_pipeline_cache_async(device);
    }
    Some(built)
}

fn build_lcd_pipeline(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    format: rune_gpu::TextureFormat,
) -> rune_gpu::RenderPipeline {
    build_compact_render_pipeline(
        device,
        "compact LCD glyph",
        pipeline_layout,
        shaders,
        "vs_glyph_compact_lcd",
        "fs_glyph_compact_lcd",
        format,
        crate::variant::lcd::lcd_blend_state(),
    )
}

fn build_lcd_unfaded_pipeline(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    format: rune_gpu::TextureFormat,
) -> rune_gpu::RenderPipeline {
    build_compact_render_pipeline(
        device,
        "compact LCD glyph unfaded",
        pipeline_layout,
        shaders,
        "vs_glyph_compact_lcd_unfaded",
        "fs_glyph_compact_lcd_unfaded",
        format,
        crate::variant::lcd::lcd_blend_state(),
    )
}

fn build_lcd_gray_pipeline(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    shaders: &crate::dxbc::Shaders,
    format: rune_gpu::TextureFormat,
) -> rune_gpu::RenderPipeline {
    build_compact_render_pipeline(
        device,
        "compact LCD glyph gray fallback",
        pipeline_layout,
        shaders,
        "vs_glyph_compact",
        "fs_glyph_compact_lcd_gray",
        format,
        blend_state(Blend::SourceOver),
    )
}

/// Compiles `glyph_compact_lcd.wgsl` directly from WGSL against `uber_bgl`, bypassing DXBC and
/// `DevicePipelineCache`, for `regen_dxbc` and `pass_dxbc_is_fresh`.
pub(crate) fn compile_lcd_wgsl_now(
    device: &rune_gpu::Device,
    uber_bgl: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    if !supports_compact_lcd_glyphs(device) {
        return None;
    }
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("compact LCD glyph"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    shader_check::checked_sync(device, || {
        let sh = crate::dxbc::Shaders::from_wgsl(
            device,
            Some("compact LCD glyph"),
            uber_wgsl::glyph_compact_lcd(),
        );
        build_lcd_pipeline(device, &layout, &sh, format)
    })
    .ok()
}

/// Compiles `glyph_compact_lcd_unfaded.wgsl` directly from WGSL against `uber_bgl`, bypassing DXBC
/// and `DevicePipelineCache`, for `regen_dxbc` and `pass_dxbc_is_fresh`.
pub(crate) fn compile_lcd_unfaded_wgsl_now(
    device: &rune_gpu::Device,
    uber_bgl: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    if !supports_compact_lcd_glyphs(device) {
        return None;
    }
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("compact LCD glyph unfaded"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    shader_check::checked_sync(device, || {
        let sh = crate::dxbc::Shaders::from_wgsl(
            device,
            Some("compact LCD glyph unfaded"),
            uber_wgsl::glyph_compact_lcd_unfaded(),
        );
        build_lcd_unfaded_pipeline(device, &layout, &sh, format)
    })
    .ok()
}

/// Compiles `fs_glyph_compact_lcd_gray` directly from `glyph_compact.wgsl` against `uber_bgl`,
/// bypassing DXBC and `DevicePipelineCache`, for `regen_dxbc` and `pass_dxbc_is_fresh`.
pub(crate) fn compile_lcd_gray_wgsl_now(
    device: &rune_gpu::Device,
    uber_bgl: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("compact LCD glyph gray fallback"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    shader_check::checked_sync(device, || {
        let sh = crate::dxbc::Shaders::from_wgsl(
            device,
            Some("compact LCD glyph gray fallback"),
            uber_wgsl::glyph_compact(),
        );
        build_lcd_gray_pipeline(device, &layout, &sh, format)
    })
    .ok()
}

impl CompactGlyphGpu {
    pub(in crate::draw::compact_glyph) fn try_ensure_lcd_cached(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        format: rune_gpu::TextureFormat,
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
                    self.lcd_unfaded_pipeline =
                        try_get_cached_lcd_unfaded_pipeline(device, uber_key, format);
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
    pub(in crate::draw::compact_glyph) fn finalize_lcd_plan(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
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
            want_lcd && self.lcd_needs_build(true) && has_compact_lcd_candidate(instances);
        if !pending_lcd {
            self.plan.note_sync_basis(want_lcd, lcd_built);
        }
        rolled_back
    }

    /// Incrementally packs `instances` from `first_dirty` under `allow_lcd`, reconciles grayscale
    /// LCD fallbacks via [`Self::finalize_lcd_plan`], and uploads only the changed compact glyph
    /// vertex and style ranges.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::draw::compact_glyph) fn pack_and_upload(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        instances: &[crate::Instance],
        first_dirty: usize,
        want_lcd: bool,
        allow_lcd: bool,
    ) -> (u64, u64) {
        let mut retained_glyphs = self.plan.pack_from_with_lcd(instances, first_dirty, allow_lcd);
        if self.finalize_lcd_plan(device, uber_key, uber_bgl, extra, instances, want_lcd) {
            retained_glyphs = 0;
        }
        self.upload_delta_from(device, staging, retained_glyphs)
    }
}
