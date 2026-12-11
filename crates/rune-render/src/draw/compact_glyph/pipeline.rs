#![forbid(unsafe_code)]
//! Device capability check, `DevicePipelineCache` integration, non-blocking native pipeline
//! compilation, format promotion, and `Renderer`-level lifecycle hooks for the `24 B` compact
//! gray-glyph pipeline.

use rune_staging::Staging;

use super::super::classify::COMPACT_STYLE_ENTRY_BYTES;
#[cfg(not(target_arch = "wasm32"))]
use super::CompactGlyphPlan;
#[cfg(not(target_arch = "wasm32"))]
use super::build::{
    BuildPoll, CompactGlyphBuildOutput, collect_extra_formats, spawn_compact_glyph_build,
    take_pipeline_for,
};
use super::build::{CompactGlyphState, CompactLifecycleEffect, CompactLifecycleEvent};
use super::gpu::CompactGlyphGpu;
use super::{COMPACT_STYLE_BLOCK_BYTES, compact_glyph_vertex_layout, has_compact_glyph_candidate};
use crate::{
    Blend, Instance, Renderer, blend_state, metallib,
    pipelines::cache::{self, CompactGlyphBase, UberKey},
    shader_check, uber_wgsl,
};

/// Minimum uniform buffers per shader stage required by `glyph_compact.wgsl`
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
        && u64::from(limits.max_uniform_buffer_binding_size) >= COMPACT_STYLE_BLOCK_BYTES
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

pub(super) fn get_or_build_base(
    device: &wgpu::Device,
    uber_key: UberKey,
    uber_bgl: &wgpu::BindGroupLayout,
) -> CompactGlyphBase {
    let device_cache = cache::for_device(device);
    if let Some(base) = device_cache
        .as_ref()
        .and_then(|c| c.get_compact_glyph_base(uber_key))
    {
        return base;
    }
    let style_bgl = CompactGlyphGpu::style_bgl(device);
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("compact glyph"),
        bind_group_layouts: &[Some(uber_bgl), Some(&style_bgl)],
        immediate_size: 0,
    });
    let base = CompactGlyphBase {
        style_bgl,
        pipeline_layout,
        module: None,
    };
    if let Some(c) = &device_cache {
        c.put_compact_glyph_base(uber_key, base.clone());
    }
    base
}

pub(super) fn get_or_build_pipeline(
    device: &wgpu::Device,
    uber_key: UberKey,
    base: &mut CompactGlyphBase,
    format: wgpu::TextureFormat,
) -> Option<wgpu::RenderPipeline> {
    let device_cache = (format != wgpu::TextureFormat::Rgba8Snorm)
        .then(|| cache::for_device(device))
        .flatten();
    if let Some(pipeline) = device_cache
        .as_ref()
        .and_then(|c| c.get_compact_glyph_pipeline(uber_key, format))
    {
        return Some(pipeline);
    }
    let mut created_module: Option<crate::dxbc::TrackedShader> = None;
    let built = shader_check::checked_sync(device, || {
        let module: &crate::dxbc::TrackedShader = match base.module.as_ref() {
            Some(m) => m,
            None => created_module.insert(crate::dxbc::TrackedShader::from_wgsl(
                device,
                Some("compact glyph"),
                uber_wgsl::glyph_compact(),
            )),
        };
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let pipeline = module.create_render_pipeline(
            device,
            &crate::dxbc::RenderPipelineSpec {
                label: Some("compact glyph"),
                layout: Some(&base.pipeline_layout),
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
    })
    .ok()?;
    // Publish newly compiled module only after `checked_sync` validated both module and PSO.
    if let Some(m) = created_module {
        base.module = Some(m);
        if let Some(c) = &device_cache {
            c.put_compact_glyph_base(uber_key, base.clone());
        }
    }
    if let Some(c) = &device_cache {
        c.put_compact_glyph_pipeline(uber_key, format, built.clone());
    }
    cache::flush_pipeline_cache_async(device);
    Some(built)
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
    ) -> Option<Self> {
        if !supports_compact_glyphs(device) {
            return None;
        }
        let pipeline = try_get_cached_pipeline(device, uber_key, format)?;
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
            pipeline,
            extra_pipelines,
        ))
    }

    pub(super) fn try_ensure_extra_cached(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        format: wgpu::TextureFormat,
        primary: wgpu::TextureFormat,
    ) -> bool {
        if format == primary || self.extra_pipelines.iter().any(|(f, _)| *f == format) {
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
        old_primary: wgpu::TextureFormat,
        new_primary: wgpu::TextureFormat,
    ) -> bool {
        if old_primary == new_primary {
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
        let old = std::mem::replace(&mut self.pipeline, next);
        if !self.extra_pipelines.iter().any(|(f, _)| *f == old_primary) {
            self.extra_pipelines.push((old_primary, old));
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
        for &(fmt, _) in extra {
            if !self.try_ensure_extra_cached(device, uber_key, fmt, primary) {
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
    ) -> bool {
        let Some(primary_pipe) = try_get_cached_pipeline(device, uber_key, primary) else {
            return false;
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
        self.pipeline = primary_pipe;
        self.extra_pipelines = next_extra;
        true
    }
}

/// Outcome of [`Renderer::prepare_compact_glyphs`].
pub(crate) struct CompactPrepareOutcome {
    pub uploaded_glyphs: u64,
    pub uploaded_style_bytes: u64,
    /// Lifecycle transition to apply AFTER `sync_compact_and_flush_wide` repairs any previously
    /// skipped wide slots back into `Renderer::instances`.
    pub deferred_event: Option<CompactLifecycleEvent>,
}

impl CompactPrepareOutcome {
    #[inline]
    const fn empty() -> Self {
        Self {
            uploaded_glyphs: 0,
            uploaded_style_bytes: 0,
            deferred_event: None,
        }
    }
}

impl Renderer {
    #[inline]
    fn apply_compact_lifecycle(&mut self, event: CompactLifecycleEvent) {
        if self.compact_glyphs.step(event) == CompactLifecycleEffect::ForgetInstances {
            self.forget_instances();
        }
    }

    #[inline]
    pub(crate) fn compact_glyphs_allowed(&self) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        if !self.compact_glyphs_enabled {
            return false;
        }
        self.vertex_entry == "vs" && !self.compact_glyphs.is_unsupported()
    }

    pub(crate) fn forget_compact_glyphs(&mut self) {
        if let Some(cg) = self.compact_glyphs.active_mut() {
            cg.forget();
        }
    }

    pub(crate) fn ensure_compact_glyph_extra_format(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        let Some(cg) = self.compact_glyphs.active_mut() else {
            return;
        };
        if cg.try_ensure_extra_cached(device, self.uber_key, format, self.format) {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if !cg.ensure_extra_format(
            device,
            self.uber_key,
            &self.bind_layout,
            format,
            self.format,
        ) {
            self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let event = if host_lost {
                CompactLifecycleEvent::ResetToInactive
            } else {
                let extra_formats = collect_extra_formats(self.format, &self.extra, Some(format));
                match spawn_compact_glyph_build(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    extra_formats,
                    self.frame_wake.clone(),
                    CompactGlyphPlan::default(),
                ) {
                    Some(job) => CompactLifecycleEvent::BuildStarted(job),
                    None => CompactLifecycleEvent::Failed,
                }
            };
            self.apply_compact_lifecycle(event);
        }
    }

    pub(crate) fn promote_compact_glyph_format(
        &mut self,
        device: &wgpu::Device,
        old_format: wgpu::TextureFormat,
        new_format: wgpu::TextureFormat,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        let Some(cg) = self.compact_glyphs.active_mut() else {
            return;
        };
        if cg.try_promote_cached(device, self.uber_key, old_format, new_format) {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if !cg.promote_format(
            device,
            self.uber_key,
            &self.bind_layout,
            old_format,
            new_format,
        ) {
            self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let event = if host_lost {
                CompactLifecycleEvent::ResetToInactive
            } else {
                let extra_formats =
                    collect_extra_formats(new_format, &self.extra, Some(old_format));
                match spawn_compact_glyph_build(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    new_format,
                    extra_formats,
                    self.frame_wake.clone(),
                    CompactGlyphPlan::default(),
                ) {
                    Some(job) => CompactLifecycleEvent::BuildStarted(job),
                    None => CompactLifecycleEvent::Failed,
                }
            };
            self.apply_compact_lifecycle(event);
        }
    }

    pub(crate) fn rebind_compact_glyphs_for_uber(&mut self, device: &wgpu::Device) {
        let supported = supports_compact_glyphs(device);
        if !supported {
            self.apply_compact_lifecycle(CompactLifecycleEvent::UberChanged { supported: false });
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        let next_event = if let CompactGlyphState::Active(cg) = &mut self.compact_glyphs {
            if cg.try_rebind_cached(
                device,
                self.uber_key,
                &self.bind_layout,
                self.format,
                &self.extra,
            ) {
                None
            } else {
                #[cfg(target_arch = "wasm32")]
                {
                    (!cg.rebuild_for_uber(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                        &self.extra,
                    ))
                    .then_some(CompactLifecycleEvent::Failed)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    Some(if host_lost {
                        CompactLifecycleEvent::ResetToInactive
                    } else {
                        let extra_formats = collect_extra_formats(self.format, &self.extra, None);
                        match spawn_compact_glyph_build(
                            device,
                            self.uber_key,
                            &self.bind_layout,
                            self.format,
                            extra_formats,
                            self.frame_wake.clone(),
                            CompactGlyphPlan::default(),
                        ) {
                            Some(job) => CompactLifecycleEvent::BuildStarted(job),
                            None => CompactLifecycleEvent::Failed,
                        }
                    })
                }
            }
        } else {
            Some(CompactLifecycleEvent::UberChanged { supported: true })
        };
        if let Some(event) = next_event {
            self.apply_compact_lifecycle(event);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_compact_glyph_cpu_shadow(
        &mut self,
        quiet_now: Option<rune_core::time::Instant>,
    ) {
        match &mut self.compact_glyphs {
            CompactGlyphState::Active(cg) => cg.trim_cpu_shadow(quiet_now),
            CompactGlyphState::Inactive(plan) => plan.shrink_oversized(),
            CompactGlyphState::Building(job) => job.plan.shrink_oversized(),
            CompactGlyphState::Unsupported => {}
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn shrink_compact_glyphs_if_oversized(&mut self, device: &wgpu::Device) -> bool {
        let Some(cg) = self.compact_glyphs.active_mut() else {
            return false;
        };
        cg.shrink_gpu_buffers_if_oversized(device)
    }

    /// Test-only: waits for any in-flight native background compact-glyph pipeline build thread
    /// to finish so the next `prepare` deterministically promotes `Building -> Active`.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn wait_compact_glyphs(&mut self) {
        if let CompactGlyphState::Building(job) = &mut self.compact_glyphs {
            job.join_worker();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_compact_glyph_build(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        instances: &[Instance],
        built: CompactGlyphBuildOutput,
    ) -> CompactPrepareOutcome {
        let mut plan = match &mut self.compact_glyphs {
            CompactGlyphState::Building(job) => std::mem::take(&mut job.plan),
            _ => CompactGlyphPlan::default(),
        };
        if built.uber_key != self.uber_key {
            let supported = supports_compact_glyphs(device);
            self.apply_compact_lifecycle(CompactLifecycleEvent::UberChanged { supported });
            if let CompactGlyphState::Inactive(dst) = &mut self.compact_glyphs {
                plan.clear();
                *dst = plan;
            }
            return CompactPrepareOutcome::empty();
        }
        let mut missing = false;
        let primary_pipe = take_pipeline_for(device, self.uber_key, self.format, &built);
        let mut extra_pipes = Vec::with_capacity(self.extra.len());
        if primary_pipe.is_some() {
            for &(fmt, _) in &self.extra {
                if fmt == self.format || extra_pipes.iter().any(|(f, _)| *f == fmt) {
                    continue;
                }
                if let Some(p) = take_pipeline_for(device, self.uber_key, fmt, &built) {
                    extra_pipes.push((fmt, p));
                } else {
                    missing = true;
                    break;
                }
            }
        } else {
            missing = true;
        }
        if !missing && let Some(primary_pipe) = primary_pipe {
            let mut cg =
                CompactGlyphGpu::from_parts(device, built.style_bgl, primary_pipe, extra_pipes);
            cg.plan = plan;
            cg.plan.pack(instances);
            let (uploaded_glyphs, uploaded_style_bytes) = cg.upload_delta_from(device, staging, 0);
            self.apply_compact_lifecycle(CompactLifecycleEvent::Activated(Box::new(cg)));
            return CompactPrepareOutcome {
                uploaded_glyphs,
                uploaded_style_bytes,
                deferred_event: None,
            };
        }
        if self.is_host_lost_or_terminal_failed() {
            self.apply_compact_lifecycle(CompactLifecycleEvent::ResetToInactive);
            return CompactPrepareOutcome::empty();
        }
        let extra_formats = collect_extra_formats(self.format, &self.extra, None);
        let event = match spawn_compact_glyph_build(
            device,
            self.uber_key,
            &self.bind_layout,
            self.format,
            extra_formats,
            self.frame_wake.clone(),
            plan,
        ) {
            Some(job) => CompactLifecycleEvent::BuildStarted(job),
            None => CompactLifecycleEvent::Failed,
        };
        self.apply_compact_lifecycle(event);
        CompactPrepareOutcome::empty()
    }

    /// Plans and uploads the `24 B` compact gray-glyph stream for `instances`.
    ///
    /// On a `DevicePipelineCache` hit, [`CompactGlyphGpu`] constructs immediately with zero
    /// compilation cost. On a cache miss on native targets, pipeline compilation runs off the UI
    /// thread (`CompactGlyphState::Building`) while frames fall back cleanly to the pixel-identical
    /// wide `128 B` stream, notifying `frame_wake` on completion.
    pub(crate) fn prepare_compact_glyphs(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        instances: &[Instance],
        allow_compact: bool,
        first_dirty: usize,
    ) -> CompactPrepareOutcome {
        if !allow_compact || !self.compact_glyphs_allowed() {
            if let Some(cg) = self.compact_glyphs.active_mut() {
                cg.clear_plan_preserving_skipped();
            }
            return CompactPrepareOutcome::empty();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let poll_res = if let CompactGlyphState::Building(job) = &mut self.compact_glyphs {
            Some(job.poll())
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(poll_res) = poll_res {
            return match poll_res {
                BuildPoll::Pending => CompactPrepareOutcome::empty(),
                BuildPoll::Failed => {
                    self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
                    CompactPrepareOutcome::empty()
                }
                BuildPoll::Ready(built) => {
                    self.finish_compact_glyph_build(device, staging, instances, built)
                }
            };
        }
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        enum InactiveStep {
            Stay,
            Event(CompactLifecycleEvent),
            Activated {
                gpu: Box<CompactGlyphGpu>,
                uploaded_glyphs: u64,
                uploaded_style_bytes: u64,
            },
        }
        let inactive_step = if let CompactGlyphState::Inactive(scratch) = &mut self.compact_glyphs {
            if !has_compact_glyph_candidate(instances) {
                Some(InactiveStep::Stay)
            } else {
                scratch.pack(instances);
                if scratch.is_empty() {
                    Some(InactiveStep::Stay)
                } else if !supports_compact_glyphs(device) {
                    Some(InactiveStep::Event(CompactLifecycleEvent::Failed))
                } else if let Some(mut cg) = CompactGlyphGpu::try_new_cached(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                ) {
                    std::mem::swap(&mut cg.plan, scratch);
                    let (uploaded_glyphs, uploaded_style_bytes) =
                        cg.upload_delta_from(device, staging, 0);
                    Some(InactiveStep::Activated {
                        gpu: Box::new(cg),
                        uploaded_glyphs,
                        uploaded_style_bytes,
                    })
                } else {
                    #[cfg(target_arch = "wasm32")]
                    {
                        if let Some(mut cg) = CompactGlyphGpu::try_new(
                            device,
                            self.uber_key,
                            &self.bind_layout,
                            self.format,
                            &self.extra,
                        ) {
                            std::mem::swap(&mut cg.plan, scratch);
                            let (uploaded_glyphs, uploaded_style_bytes) =
                                cg.upload_delta_from(device, staging, 0);
                            Some(InactiveStep::Activated {
                                gpu: Box::new(cg),
                                uploaded_glyphs,
                                uploaded_style_bytes,
                            })
                        } else {
                            Some(InactiveStep::Event(CompactLifecycleEvent::Failed))
                        }
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        if host_lost {
                            scratch.clear();
                            Some(InactiveStep::Stay)
                        } else {
                            let plan = std::mem::take(scratch);
                            let extra_formats =
                                collect_extra_formats(self.format, &self.extra, None);
                            let event = match spawn_compact_glyph_build(
                                device,
                                self.uber_key,
                                &self.bind_layout,
                                self.format,
                                extra_formats,
                                self.frame_wake.clone(),
                                plan,
                            ) {
                                Some(job) => CompactLifecycleEvent::BuildStarted(job),
                                None => CompactLifecycleEvent::Failed,
                            };
                            Some(InactiveStep::Event(event))
                        }
                    }
                }
            }
        } else {
            None
        };
        if let Some(step) = inactive_step {
            return match step {
                InactiveStep::Stay => CompactPrepareOutcome::empty(),
                InactiveStep::Event(event) => {
                    self.apply_compact_lifecycle(event);
                    CompactPrepareOutcome::empty()
                }
                InactiveStep::Activated {
                    gpu,
                    uploaded_glyphs,
                    uploaded_style_bytes,
                } => {
                    self.apply_compact_lifecycle(CompactLifecycleEvent::Activated(gpu));
                    CompactPrepareOutcome {
                        uploaded_glyphs,
                        uploaded_style_bytes,
                        deferred_event: None,
                    }
                }
            };
        }
        if let CompactGlyphState::Active(cg) = &mut self.compact_glyphs {
            #[cfg(target_arch = "wasm32")]
            if !cg.try_reconcile_extra_cached(device, self.uber_key, self.format, &self.extra)
                && !cg.reconcile_extra_formats(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                )
            {
                cg.clear_plan_preserving_skipped();
                return CompactPrepareOutcome {
                    uploaded_glyphs: 0,
                    uploaded_style_bytes: 0,
                    deferred_event: Some(CompactLifecycleEvent::Failed),
                };
            }
            #[cfg(not(target_arch = "wasm32"))]
            if !cg.try_reconcile_extra_cached(device, self.uber_key, self.format, &self.extra) {
                cg.clear_plan_preserving_skipped();
                let deferred_event = if host_lost {
                    Some(CompactLifecycleEvent::ResetToInactive)
                } else {
                    let extra_formats = collect_extra_formats(self.format, &self.extra, None);
                    match spawn_compact_glyph_build(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                        extra_formats,
                        self.frame_wake.clone(),
                        CompactGlyphPlan::default(),
                    ) {
                        Some(job) => Some(CompactLifecycleEvent::BuildStarted(job)),
                        None => Some(CompactLifecycleEvent::Failed),
                    }
                };
                return CompactPrepareOutcome {
                    uploaded_glyphs: 0,
                    uploaded_style_bytes: 0,
                    deferred_event,
                };
            }
            let retained_glyphs = cg.plan.pack_from(instances, first_dirty);
            let (uploaded_glyphs, uploaded_style_bytes) =
                cg.upload_delta_from(device, staging, retained_glyphs);
            return CompactPrepareOutcome {
                uploaded_glyphs,
                uploaded_style_bytes,
                deferred_event: None,
            };
        }
        CompactPrepareOutcome::empty()
    }
}
