#![forbid(unsafe_code)]
//! Pipeline lookup, synchronous construction, format promotion, and uber-layout rebinding for
//! [`super::CompactGlyphGpu`].

use super::{CompactGlyphGpu, CompactLcdPipeline};
#[cfg(not(target_arch = "wasm32"))]
use crate::draw::compact_glyph::build::{
    CompactGlyphBuildOutput, take_pipeline_for, take_unfaded_pipeline_for,
};
use crate::draw::compact_glyph::pipeline::{
    get_or_build_base, get_or_build_lcd_gray_pipeline, get_or_build_lcd_pipeline,
    get_or_build_lcd_unfaded_pipeline, get_or_build_pipeline, get_or_build_unfaded_pipeline,
    supports_compact_glyphs, supports_compact_lcd_glyphs, try_get_cached_lcd_gray_pipeline,
};
use crate::pipelines::cache::{CompactGlyphBase, UberKey};

#[cfg(all(test, not(target_arch = "wasm32")))]
std::thread_local! {
    static REFUSE_COMPACT_REBUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl CompactGlyphGpu {
    /// Tests: forces [`Self::rebuild_for_uber`] to return `false` on the current thread so the
    /// failed synchronous uber-rebind path is deterministic across all GPU backends.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(in crate::draw::compact_glyph) fn with_rebuild_for_uber_refused<R>(
        refuse: bool,
        f: impl FnOnce() -> R,
    ) -> R {
        struct Guard(bool);
        impl Drop for Guard {
            fn drop(&mut self) {
                REFUSE_COMPACT_REBUILD.with(|c| c.set(self.0));
            }
        }
        let _guard = Guard(REFUSE_COMPACT_REBUILD.with(|c| c.replace(refuse)));
        f()
    }
    /// Verifies and caches `glyph_compact_unfaded` for `format` when booting or switching formats
    /// in `Uber::FlatCore`, where text cannot fall back to a wide uber shader.
    #[cfg(not(any(feature = "uber-shaders", test)))]
    pub(crate) fn ensure_flat_core_pipeline(
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        if !supports_compact_glyphs(device) {
            return false;
        }
        let mut base = get_or_build_base(device, uber_key, uber_bgl);
        get_or_build_unfaded_pipeline(device, uber_key, &mut base, format).is_some()
    }

    pub fn try_new(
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
        let mut base = get_or_build_base(device, uber_key, uber_bgl);
        let pipeline = get_or_build_pipeline(device, uber_key, &mut base, format)?;
        let unfaded_pipeline = get_or_build_unfaded_pipeline(device, uber_key, &mut base, format);
        let (lcd_pipeline, lcd_unfaded_pipeline) = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                (CompactLcdPipeline::Unsupported, None)
            } else {
                match get_or_build_lcd_pipeline(device, uber_key, &mut base, format) {
                    Some(p) => {
                        let u =
                            get_or_build_lcd_unfaded_pipeline(device, uber_key, &mut base, format);
                        (CompactLcdPipeline::Built(p), u)
                    }
                    None => (CompactLcdPipeline::Unsupported, None),
                }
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
            let p = get_or_build_pipeline(device, uber_key, &mut base, extra_fmt)?;
            extra_pipelines.push((extra_fmt, p));
            if let Some(u) = get_or_build_unfaded_pipeline(device, uber_key, &mut base, extra_fmt) {
                extra_unfaded_pipelines.push((extra_fmt, u));
            }
        }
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

    #[inline]
    pub fn pipeline_for(&self, format: rune_gpu::TextureFormat) -> Option<&rune_gpu::RenderPipeline> {
        if format == self.pipeline_format {
            Some(&self.pipeline)
        } else {
            self.extra_pipelines
                .iter()
                .find(|(f, _)| *f == format)
                .map(|(_, p)| p)
        }
    }

    #[inline]
    pub fn unfaded_pipeline_for(
        &self,
        format: rune_gpu::TextureFormat,
    ) -> Option<&rune_gpu::RenderPipeline> {
        if format == self.pipeline_format {
            self.unfaded_pipeline.as_ref()
        } else {
            self.extra_unfaded_pipelines
                .iter()
                .find(|(f, _)| *f == format)
                .map(|(_, p)| p)
        }
    }

    /// Selects the SIMD32 unfaded gray-glyph pipeline when `unfaded` and ready, falling back
    /// cleanly to the `clip.wgsl`-backed compact gray pipeline.
    #[inline]
    pub fn pipeline_for_run(
        &self,
        format: rune_gpu::TextureFormat,
        unfaded: bool,
    ) -> Option<&rune_gpu::RenderPipeline> {
        if unfaded
            && let Some(p) = self.unfaded_pipeline_for(format)
        {
            return Some(p);
        }
        self.pipeline_for(format)
    }

    #[inline]
    pub fn lcd_pipeline_for(&self, format: rune_gpu::TextureFormat) -> Option<&rune_gpu::RenderPipeline> {
        if format != self.pipeline_format {
            return None;
        }
        match &self.lcd_pipeline {
            CompactLcdPipeline::Built(p) => Some(p),
            CompactLcdPipeline::Unbuilt | CompactLcdPipeline::Unsupported => None,
        }
    }

    /// Selects the SIMD32 unfaded dual-source LCD pipeline when `unfaded` and ready, falling back
    /// cleanly to the `clip.wgsl`-backed compact LCD pipeline.
    #[inline]
    pub fn lcd_pipeline_for_run(
        &self,
        format: rune_gpu::TextureFormat,
        unfaded: bool,
    ) -> Option<&rune_gpu::RenderPipeline> {
        if format != self.pipeline_format {
            return None;
        }
        if unfaded
            && matches!(self.lcd_pipeline, CompactLcdPipeline::Built(_))
            && let Some(p) = &self.lcd_unfaded_pipeline
        {
            return Some(p);
        }
        self.lcd_pipeline_for(format)
    }

    #[inline]
    pub fn lcd_gray_pipeline_for(
        &self,
        format: rune_gpu::TextureFormat,
    ) -> Option<&rune_gpu::RenderPipeline> {
        self.lcd_gray_pipelines
            .iter()
            .find(|(f, _)| *f == format)
            .map(|(_, p)| p)
    }

    #[inline]
    pub fn can_draw_lcd(&self, format: rune_gpu::TextureFormat) -> bool {
        self.lcd_pipeline_for(format).is_some()
    }

    #[inline]
    pub fn lcd_needs_build(&self, want_lcd: bool) -> bool {
        want_lcd && matches!(self.lcd_pipeline, CompactLcdPipeline::Unbuilt)
    }

    /// Synchronously builds the compact dual-source LCD pipeline for `self.pipeline_format`,
    /// transitioning `lcd_pipeline` to `Built` or `Unsupported`.
    pub fn ensure_lcd_format(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        if format != self.pipeline_format {
            return false;
        }
        match self.lcd_pipeline {
            CompactLcdPipeline::Built(_) => true,
            CompactLcdPipeline::Unsupported => false,
            CompactLcdPipeline::Unbuilt => {
                if !supports_compact_lcd_glyphs(device) {
                    self.lcd_pipeline = CompactLcdPipeline::Unsupported;
                    return false;
                }
                let mut base = get_or_build_base(device, uber_key, uber_bgl);
                match get_or_build_lcd_pipeline(device, uber_key, &mut base, format) {
                    Some(p) => {
                        self.lcd_pipeline = CompactLcdPipeline::Built(p);
                        self.lcd_unfaded_pipeline =
                            get_or_build_lcd_unfaded_pipeline(device, uber_key, &mut base, format);
                        true
                    }
                    None => {
                        self.lcd_pipeline = CompactLcdPipeline::Unsupported;
                        self.lcd_unfaded_pipeline = None;
                        false
                    }
                }
            }
        }
    }

    /// Ensures a precompiled/device-cached single-source grayscale fallback pipeline
    /// (`fs_glyph_compact_lcd_gray`) exists for `format` when `wide_skipped` holds active compact
    /// LCD runs across a format switch or secondary format registration.
    pub fn ensure_lcd_gray_fallback(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        if self.lcd_gray_pipelines.iter().any(|(f, _)| *f == format) {
            return true;
        }
        if let Some(p) = try_get_cached_lcd_gray_pipeline(device, uber_key, format) {
            self.lcd_gray_pipelines.push((format, p));
            return true;
        }
        let mut base = get_or_build_base(device, uber_key, uber_bgl);
        let Some(p) = get_or_build_lcd_gray_pipeline(device, uber_key, &mut base, format) else {
            return false;
        };
        self.lcd_gray_pipelines.push((format, p));
        true
    }

    /// Collects the primary and distinct secondary compact gray pipelines (plus optional unfaded
    /// variants) from a completed background build or `DevicePipelineCache`.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::type_complexity)]
    pub(in crate::draw::compact_glyph) fn collect_built_pipelines(
        device: &rune_gpu::Device,
        uber_key: UberKey,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        built: &CompactGlyphBuildOutput,
    ) -> Option<(
        rune_gpu::RenderPipeline,
        Option<rune_gpu::RenderPipeline>,
        Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
        Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    )> {
        let primary_pipe = take_pipeline_for(device, uber_key, primary, built)?;
        let primary_unfaded = take_unfaded_pipeline_for(device, uber_key, primary, built);
        let mut extra_pipes = Vec::with_capacity(extra.len());
        let mut extra_unfaded = Vec::with_capacity(extra.len());
        for &(fmt, _) in extra {
            if fmt == primary || extra_pipes.iter().any(|(f, _)| *f == fmt) {
                continue;
            }
            let p = take_pipeline_for(device, uber_key, fmt, built)?;
            extra_pipes.push((fmt, p));
            if let Some(u) = take_unfaded_pipeline_for(device, uber_key, fmt, built) {
                extra_unfaded.push((fmt, u));
            }
        }
        Some((primary_pipe, primary_unfaded, extra_pipes, extra_unfaded))
    }

    /// Whether `primary` and every format in `extra` already have a compact gray pipeline.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(in crate::draw::compact_glyph) fn has_all_gray_formats(
        &self,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
    ) -> bool {
        self.pipeline_for(primary).is_some()
            && extra.iter().all(|&(fmt, _)| self.pipeline_for(fmt).is_some())
    }

    /// Builds (or retrieves from cache) grayscale LCD fallback pipelines for `primary` (when
    /// `include_primary`) and every distinct secondary format in `extra` while `wide_skipped`
    /// holds active packed LCD runs, returning `None` on failure without mutating `self`.
    pub(in crate::draw::compact_glyph) fn ensure_lcd_gray_for_active_skipped(
        &self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        base: &mut CompactGlyphBase,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        include_primary: bool,
    ) -> Option<Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>> {
        if !self.has_skipped_wide() || !self.has_active_lcd() {
            return Some(Vec::new());
        }
        let mut out = Vec::with_capacity(usize::from(include_primary) + extra.len());
        if include_primary {
            out.push((primary, get_or_build_lcd_gray_pipeline(device, uber_key, base, primary)?));
        }
        for &(fmt, _) in extra {
            if fmt == primary || out.iter().any(|(f, _)| *f == fmt) {
                continue;
            }
            out.push((fmt, get_or_build_lcd_gray_pipeline(device, uber_key, base, fmt)?));
        }
        Some(out)
    }

    /// Looks up cached grayscale LCD fallback pipelines for `primary` (when `include_primary`) and
    /// every distinct secondary format in `extra`, returning `None` on any cache miss without
    /// compiling pipelines or mutating existing state.
    pub(in crate::draw::compact_glyph) fn try_collect_cached_lcd_gray(
        device: &rune_gpu::Device,
        uber_key: UberKey,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        include_primary: bool,
    ) -> Option<Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>> {
        let mut out = Vec::with_capacity(usize::from(include_primary) + extra.len());
        if include_primary {
            out.push((primary, try_get_cached_lcd_gray_pipeline(device, uber_key, primary)?));
        }
        for &(fmt, _) in extra {
            if fmt == primary || out.iter().any(|(f, _)| *f == fmt) {
                continue;
            }
            out.push((fmt, try_get_cached_lcd_gray_pipeline(device, uber_key, fmt)?));
        }
        Some(out)
    }

    /// Ensures a cached compact pipeline exists for `format`.
    pub fn ensure_extra_format(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        if format == self.pipeline_format || self.extra_pipelines.iter().any(|(f, _)| *f == format)
        {
            return true;
        }
        let mut base = get_or_build_base(device, uber_key, uber_bgl);
        let Some(p) = get_or_build_pipeline(device, uber_key, &mut base, format) else {
            return false;
        };
        self.extra_pipelines.push((format, p));
        if !self.extra_unfaded_pipelines.iter().any(|(f, _)| *f == format)
            && let Some(u) = get_or_build_unfaded_pipeline(device, uber_key, &mut base, format)
        {
            self.extra_unfaded_pipelines.push((format, u));
        }
        true
    }

    /// Promotes `new_primary` to `self.pipeline` (removing any duplicate from `extra_pipelines`)
    /// and stashes the previous primary in `extra_pipelines`.
    pub fn promote_format(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        new_primary: rune_gpu::TextureFormat,
    ) -> bool {
        if self.pipeline_format == new_primary {
            return true;
        }
        let (next, next_unfaded) = match self
            .extra_pipelines
            .iter()
            .position(|(f, _)| *f == new_primary)
        {
            Some(i) => {
                let p = self.extra_pipelines.swap_remove(i).1;
                let u = self
                    .extra_unfaded_pipelines
                    .iter()
                    .position(|(f, _)| *f == new_primary)
                    .map(|j| self.extra_unfaded_pipelines.swap_remove(j).1);
                (p, u)
            }
            None => {
                let mut base = get_or_build_base(device, uber_key, uber_bgl);
                let Some(p) = get_or_build_pipeline(device, uber_key, &mut base, new_primary)
                else {
                    return false;
                };
                let u = get_or_build_unfaded_pipeline(device, uber_key, &mut base, new_primary);
                (p, u)
            }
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

    /// Ensures `primary` and every format present in `extra` (including formats inserted by
    /// `breaker` or `effect_warm`) have compact pipelines before wide writes are skipped.
    pub fn reconcile_extra_formats(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
    ) -> bool {
        if !self.promote_format(device, uber_key, uber_bgl, primary) {
            return false;
        }
        for &(fmt, _) in extra {
            if !self.ensure_extra_format(device, uber_key, uber_bgl, fmt) {
                return false;
            }
        }
        true
    }

    /// Rebuilds pipelines after `Renderer::adopt` transitions `Classic -> Windfoil` (changing
    /// group 0's `BindGroupLayout`). Preserves `style_buffer` and `vertex_buffer` contents.
    pub fn rebuild_for_uber(
        &mut self,
        device: &rune_gpu::Device,
        uber_key: UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        want_lcd: bool,
    ) -> bool {
        #[cfg(all(test, not(target_arch = "wasm32")))]
        if REFUSE_COMPACT_REBUILD.with(std::cell::Cell::get) {
            return false;
        }
        let mut base = get_or_build_base(device, uber_key, uber_bgl);
        let Some(primary_pipe) = get_or_build_pipeline(device, uber_key, &mut base, primary) else {
            return false;
        };
        let primary_unfaded = get_or_build_unfaded_pipeline(device, uber_key, &mut base, primary);
        let (lcd_pipeline, lcd_unfaded) = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                (CompactLcdPipeline::Unsupported, None)
            } else {
                match get_or_build_lcd_pipeline(device, uber_key, &mut base, primary) {
                    Some(p) => {
                        let u =
                            get_or_build_lcd_unfaded_pipeline(device, uber_key, &mut base, primary);
                        (CompactLcdPipeline::Built(p), u)
                    }
                    None => (CompactLcdPipeline::Unsupported, None),
                }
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
            let Some(p) = get_or_build_pipeline(device, uber_key, &mut base, fmt) else {
                return false;
            };
            next_extra.push((fmt, p));
            if let Some(u) = get_or_build_unfaded_pipeline(device, uber_key, &mut base, fmt) {
                next_extra_unfaded.push((fmt, u));
            }
        }
        let include_primary = !matches!(lcd_pipeline, CompactLcdPipeline::Built(_));
        let Some(next_lcd_gray) = self.ensure_lcd_gray_for_active_skipped(
            device,
            uber_key,
            &mut base,
            primary,
            &next_extra,
            include_primary,
        ) else {
            return false;
        };
        self.style_bgl = base.style_bgl;
        self.style_bind_group = Self::style_bind(device, &self.style_bgl, &self.style_buffer);
        self.pipeline_format = primary;
        self.pipeline = primary_pipe;
        self.unfaded_pipeline = primary_unfaded;
        self.extra_pipelines = next_extra;
        self.extra_unfaded_pipelines = next_extra_unfaded;
        self.lcd_pipeline = lcd_pipeline;
        self.lcd_unfaded_pipeline = lcd_unfaded;
        self.lcd_gray_pipelines = next_lcd_gray;
        self.failed_formats.clear_all();
        true
    }
}
