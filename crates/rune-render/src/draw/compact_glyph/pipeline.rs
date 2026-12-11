#![forbid(unsafe_code)]
//! Device capability check, `DevicePipelineCache` integration, format promotion, and
//! `Renderer`-level lifecycle hooks for the `24 B` compact gray-glyph pipeline.

use rune_staging::Staging;

use super::super::classify::COMPACT_STYLE_ENTRY_BYTES;
use super::gpu::{CompactGlyphGpu, CompactGlyphState};
use super::{
    COMPACT_STYLE_BLOCK_BYTES, CompactGlyphPlan, compact_glyph_vertex_layout,
    has_compact_glyph_candidate,
};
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
        let pipeline = module.with_module(|module| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("compact glyph"),
                layout: Some(&base.pipeline_layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some("vs_glyph_compact"),
                    compilation_options: Default::default(),
                    buffers: &[Some(compact_glyph_vertex_layout())],
                },
                primitive: metallib::uber_primitive(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some("fs_glyph_compact"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend_state(Blend::SourceOver)),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: pipeline_cache.as_deref(),
            })
        });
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

/// Outcome of [`Renderer::prepare_compact_glyphs`].
pub(crate) struct CompactPrepareOutcome {
    pub uploaded_glyphs: u64,
    pub uploaded_style_bytes: u64,
    pub latch_unsupported: bool,
}

impl Renderer {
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
        let Some(cg) = self.compact_glyphs.active_mut() else {
            return;
        };
        if !cg.ensure_extra_format(
            device,
            self.uber_key,
            &self.bind_layout,
            format,
            self.format,
        ) {
            self.compact_glyphs = CompactGlyphState::Unsupported;
            self.forget_instances();
        }
    }

    pub(crate) fn promote_compact_glyph_format(
        &mut self,
        device: &wgpu::Device,
        old_format: wgpu::TextureFormat,
        new_format: wgpu::TextureFormat,
    ) {
        let Some(cg) = self.compact_glyphs.active_mut() else {
            return;
        };
        if !cg.promote_format(
            device,
            self.uber_key,
            &self.bind_layout,
            old_format,
            new_format,
        ) {
            self.compact_glyphs = CompactGlyphState::Unsupported;
            self.forget_instances();
        }
    }

    pub(crate) fn rebind_compact_glyphs_for_uber(&mut self, device: &wgpu::Device) {
        match &mut self.compact_glyphs {
            CompactGlyphState::Active(cg) => {
                if !cg.rebuild_for_uber(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                ) {
                    self.compact_glyphs = CompactGlyphState::Unsupported;
                    self.forget_instances();
                }
            }
            CompactGlyphState::Unsupported => {
                if supports_compact_glyphs(device) {
                    self.compact_glyphs = CompactGlyphState::Inactive(CompactGlyphPlan::default());
                }
            }
            CompactGlyphState::Inactive(_) => {}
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

    /// Plans and uploads the `24 B` compact gray-glyph stream for `instances` (lazily allocating
    /// [`CompactGlyphGpu`] on the first frame containing an eligible run, or latching
    /// [`CompactGlyphState::Unsupported`] on limit/compile rejection).
    ///
    /// When `first_dirty > 0` on an already active compact stream, re-packs incrementally via
    /// [`CompactGlyphPlan::pack_from`] and skips unchanged prefix diffing in
    /// [`CompactGlyphGpu::upload_delta_from`].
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
            return CompactPrepareOutcome {
                uploaded_glyphs: 0,
                uploaded_style_bytes: 0,
                latch_unsupported: false,
            };
        }
        match &mut self.compact_glyphs {
            CompactGlyphState::Unsupported => CompactPrepareOutcome {
                uploaded_glyphs: 0,
                uploaded_style_bytes: 0,
                latch_unsupported: false,
            },
            CompactGlyphState::Inactive(scratch) => {
                if !has_compact_glyph_candidate(instances) {
                    return CompactPrepareOutcome {
                        uploaded_glyphs: 0,
                        uploaded_style_bytes: 0,
                        latch_unsupported: false,
                    };
                }
                scratch.pack(instances);
                if scratch.is_empty() {
                    return CompactPrepareOutcome {
                        uploaded_glyphs: 0,
                        uploaded_style_bytes: 0,
                        latch_unsupported: false,
                    };
                }
                let Some(mut cg) = CompactGlyphGpu::try_new(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                ) else {
                    self.compact_glyphs = CompactGlyphState::Unsupported;
                    return CompactPrepareOutcome {
                        uploaded_glyphs: 0,
                        uploaded_style_bytes: 0,
                        latch_unsupported: false,
                    };
                };
                std::mem::swap(&mut cg.plan, scratch);
                let (uploaded_glyphs, uploaded_style_bytes) =
                    cg.upload_delta_from(device, staging, 0);
                self.compact_glyphs = CompactGlyphState::Active(Box::new(cg));
                CompactPrepareOutcome {
                    uploaded_glyphs,
                    uploaded_style_bytes,
                    latch_unsupported: false,
                }
            }
            CompactGlyphState::Active(cg) => {
                if !cg.reconcile_extra_formats(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                ) {
                    cg.clear_plan_preserving_skipped();
                    return CompactPrepareOutcome {
                        uploaded_glyphs: 0,
                        uploaded_style_bytes: 0,
                        latch_unsupported: true,
                    };
                }
                let retained_glyphs = cg.plan.pack_from(instances, first_dirty);
                let (uploaded_glyphs, uploaded_style_bytes) =
                    cg.upload_delta_from(device, staging, retained_glyphs);
                CompactPrepareOutcome {
                    uploaded_glyphs,
                    uploaded_style_bytes,
                    latch_unsupported: false,
                }
            }
        }
    }
}
