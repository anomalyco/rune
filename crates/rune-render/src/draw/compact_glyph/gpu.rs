//! GPU pipeline caching, `GrowBuffer` residency, incremental delta upload, and trim/shrink
//! lifecycle for the `24 B` compact gray-glyph stream (`glyph_compact.wgsl`).

use std::num::NonZeroU64;
use std::ops::Range;

use rune_staging::{GrowBuffer, Staging};

use super::super::classify::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES,
};
#[cfg(not(target_arch = "wasm32"))]
use super::COMPACT_GLYPH_BUFFER_MIN_BYTES;
use super::{
    COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphPlan, CompactGlyphStyle,
    compact_glyph_vertex_layout, has_compact_glyph_candidate,
};
use crate::{
    Blend, Instance, Renderer, blend_state, metallib,
    pipelines::cache::{self, CompactGlyphBase, UberKey},
    shader_check, uber_wgsl,
};

/// Explicit synchronization state of the GPU compact glyph & style buffers relative to
/// [`CompactGlyphGpu::plan`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompactGpuSync {
    /// GPU buffers have not been uploaded for the active plan (initial, reallocated, or reset).
    #[default]
    Unsynced,
    /// GPU buffers match `plan`; CPU shadow (`prev_glyphs`/`prev_styles`) is resident for
    /// tight delta uploads.
    SyncedWithShadow,
    /// GPU buffers match `plan`; CPU shadow was released during idle rest/trim.
    SyncedIdle,
}

impl CompactGpuSync {
    #[inline]
    pub const fn is_synced(self) -> bool {
        matches!(self, Self::SyncedWithShadow | Self::SyncedIdle)
    }
}

/// Per-renderer GPU resources, cached pipelines, and incremental upload state for the `24 B`
/// compact gray-glyph stream. Allocated lazily on the first frame containing an eligible run.
pub struct CompactGlyphGpu {
    pub plan: CompactGlyphPlan,
    pub sync: CompactGpuSync,
    /// Sorted disjoint instance ranges skipped from GPU `Renderer::instances` wide uploads.
    pub wide_skipped: Vec<Range<u32>>,
    prev_glyphs: Vec<CompactGlyphInstance>,
    prev_styles: Vec<CompactGlyphStyle>,
    pub vertex_buffer: GrowBuffer,
    pub style_buffer: wgpu::Buffer,
    pub style_bind_group: wgpu::BindGroup,
    style_bgl: wgpu::BindGroupLayout,
    style_block_stride: u64,
    style_capacity_blocks: u32,
    pub pipeline: wgpu::RenderPipeline,
    extra_pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    gauge: procwatch::Lease,
}

impl CompactGlyphGpu {
    fn style_bgl(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("compact glyph styles"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(COMPACT_STYLE_BLOCK_BYTES),
                },
                count: None,
            }],
        })
    }

    fn style_bind(
        device: &wgpu::Device,
        style_bgl: &wgpu::BindGroupLayout,
        buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("compact glyph styles"),
            layout: style_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer,
                    offset: 0,
                    size: NonZeroU64::new(COMPACT_STYLE_BLOCK_BYTES),
                }),
            }],
        })
    }

    fn style_buffer_and_bind(
        device: &wgpu::Device,
        style_bgl: &wgpu::BindGroupLayout,
        blocks: u32,
        stride: u64,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        let size = u64::from(blocks.max(1)).saturating_mul(stride);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("compact glyph styles"),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = Self::style_bind(device, style_bgl, &buffer);
        (buffer, bind_group)
    }

    fn get_or_build_base(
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
        let style_bgl = Self::style_bgl(device);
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

    fn get_or_build_pipeline(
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
        let built = shader_check::checked_sync(device, || {
            let module = base.module.get_or_insert_with(|| {
                let m = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("compact glyph"),
                    source: wgpu::ShaderSource::Wgsl(uber_wgsl::glyph_compact().into()),
                });
                if let Some(c) = &device_cache {
                    c.put_compact_glyph_base(
                        uber_key,
                        CompactGlyphBase {
                            style_bgl: base.style_bgl.clone(),
                            pipeline_layout: base.pipeline_layout.clone(),
                            module: Some(m.clone()),
                        },
                    );
                }
                m
            });
            let pipeline_cache = cache::borrow_pipeline_cache(device);
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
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
            });
            cache::note_pipeline_compiled(device);
            pipeline
        })
        .ok()?;
        if let Some(c) = &device_cache {
            c.put_compact_glyph_pipeline(uber_key, format, built.clone());
        }
        cache::flush_pipeline_cache_async(device);
        Some(built)
    }

    pub fn try_new(
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
        extra_formats: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
    ) -> Option<Self> {
        let mut base = Self::get_or_build_base(device, uber_key, uber_bgl);
        let pipeline = Self::get_or_build_pipeline(device, uber_key, &mut base, format)?;
        let mut extra_pipelines = Vec::with_capacity(extra_formats.len());
        for &(extra_fmt, _) in extra_formats {
            let p = Self::get_or_build_pipeline(device, uber_key, &mut base, extra_fmt)?;
            extra_pipelines.push((extra_fmt, p));
        }
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(4);
        let style_block_stride = COMPACT_STYLE_BLOCK_BYTES.next_multiple_of(align);
        let style_capacity_blocks = 1u32;
        let (style_buffer, style_bind_group) = Self::style_buffer_and_bind(
            device,
            &base.style_bgl,
            style_capacity_blocks,
            style_block_stride,
        );
        let vertex_buffer = GrowBuffer::new(
            device,
            "compact glyphs",
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            std::mem::size_of::<CompactGlyphInstance>(),
            256,
            0,
        );
        Some(Self {
            plan: CompactGlyphPlan::default(),
            sync: CompactGpuSync::Unsynced,
            wide_skipped: Vec::new(),
            prev_glyphs: Vec::new(),
            prev_styles: Vec::new(),
            vertex_buffer,
            style_buffer,
            style_bind_group,
            style_bgl: base.style_bgl,
            style_block_stride,
            style_capacity_blocks,
            pipeline,
            extra_pipelines,
            gauge: procwatch::Lease::empty(&crate::upload::UPLOADS_GAUGE),
        })
    }

    #[inline]
    pub fn dynamic_offset(&self, block: u32) -> u32 {
        (u64::from(block) * self.style_block_stride) as u32
    }

    #[inline]
    pub fn pipeline_for(
        &self,
        format: wgpu::TextureFormat,
        primary: wgpu::TextureFormat,
    ) -> Option<&wgpu::RenderPipeline> {
        if format == primary {
            Some(&self.pipeline)
        } else {
            self.extra_pipelines
                .iter()
                .find(|(f, _)| *f == format)
                .map(|(_, p)| p)
        }
    }

    /// Ensures a cached compact pipeline exists for `format` (updating `self.pipeline` when
    /// `is_primary` is true).
    pub fn ensure_format(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
        is_primary: bool,
    ) -> bool {
        if !is_primary && self.extra_pipelines.iter().any(|(f, _)| *f == format) {
            return true;
        }
        let mut base = Self::get_or_build_base(device, uber_key, uber_bgl);
        let Some(p) = Self::get_or_build_pipeline(device, uber_key, &mut base, format) else {
            return false;
        };
        if is_primary {
            self.pipeline = p;
        } else {
            self.extra_pipelines.push((format, p));
        }
        true
    }

    /// Rebuilds pipelines after `Renderer::adopt` transitions `Classic -> Windfoil` (changing
    /// group 0's `BindGroupLayout`). Preserves `style_buffer` and `vertex_buffer` contents.
    pub fn rebuild_for_uber(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        primary: wgpu::TextureFormat,
        extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
    ) -> bool {
        let mut base = Self::get_or_build_base(device, uber_key, uber_bgl);
        let Some(primary_pipe) = Self::get_or_build_pipeline(device, uber_key, &mut base, primary)
        else {
            return false;
        };
        let mut next_extra = Vec::with_capacity(extra.len());
        for &(fmt, _) in extra {
            let Some(p) = Self::get_or_build_pipeline(device, uber_key, &mut base, fmt) else {
                return false;
            };
            next_extra.push((fmt, p));
        }
        self.style_bgl = base.style_bgl;
        self.style_bind_group = Self::style_bind(device, &self.style_bgl, &self.style_buffer);
        self.pipeline = primary_pipe;
        self.extra_pipelines = next_extra;
        true
    }

    /// Ensures GPU capacities and uploads only the changed slice of `plan.glyphs` and each
    /// active block of `plan.styles`. Returns `(uploaded_glyphs, uploaded_style_bytes)`.
    pub fn upload_delta(&mut self, device: &wgpu::Device, staging: &Staging) -> (u64, u64) {
        if self.plan.is_empty() {
            self.sync = CompactGpuSync::SyncedWithShadow;
            self.prev_glyphs.clear();
            self.prev_styles.clear();
            self.sync_gauge();
            return (0, 0);
        }

        if self.vertex_buffer.ensure(device, self.plan.glyphs.len()) {
            self.sync = CompactGpuSync::Unsynced;
        }
        let needed_blocks = self.plan.style_blocks.max(1);
        if needed_blocks > self.style_capacity_blocks {
            self.style_capacity_blocks = needed_blocks
                .checked_next_power_of_two()
                .unwrap_or(needed_blocks);
            let (sb, bg) = Self::style_buffer_and_bind(
                device,
                &self.style_bgl,
                self.style_capacity_blocks,
                self.style_block_stride,
            );
            self.style_buffer = sb;
            self.style_bind_group = bg;
            self.sync = CompactGpuSync::Unsynced;
        }

        let mut uploaded_glyphs = 0u64;
        let mut uploaded_style_bytes = 0u64;
        let use_shadow = self.sync == CompactGpuSync::SyncedWithShadow;

        // 1. Tight delta upload for `24 B` compact glyphs.
        let new_g = &self.plan.glyphs;
        if use_shadow {
            let shared = new_g.len().min(self.prev_glyphs.len());
            let first_diff = (0..shared)
                .find(|&i| !glyph_eq(&new_g[i], &self.prev_glyphs[i]))
                .unwrap_or(shared);
            let last_diff = if new_g.len() > self.prev_glyphs.len() {
                new_g.len()
            } else if first_diff < shared {
                (first_diff..shared)
                    .rfind(|&i| !glyph_eq(&new_g[i], &self.prev_glyphs[i]))
                    .map_or(first_diff, |i| i + 1)
            } else {
                first_diff
            };
            if first_diff < last_diff {
                let offset = (first_diff * std::mem::size_of::<CompactGlyphInstance>()) as u64;
                staging.write_buffer(
                    self.vertex_buffer.buffer(),
                    offset,
                    bytemuck::cast_slice(&new_g[first_diff..last_diff]),
                );
                uploaded_glyphs = (last_diff - first_diff) as u64;
            }
        } else {
            staging.write_buffer(
                self.vertex_buffer.buffer(),
                0,
                bytemuck::cast_slice(new_g),
            );
            uploaded_glyphs = new_g.len() as u64;
        }
        self.prev_glyphs.clone_from(new_g);

        // 2. Per-block tight delta upload for `64 B` style entries.
        let new_s = &self.plan.styles;
        for b in 0..self.plan.style_blocks {
            let b_start = (b as usize) * COMPACT_MAX_STYLES;
            let b_end = (b_start + COMPACT_MAX_STYLES).min(new_s.len());
            if b_start >= b_end {
                break;
            }
            let block_slice = &new_s[b_start..b_end];
            let block_byte_base = u64::from(b) * self.style_block_stride;
            if use_shadow {
                let prev_end = (b_start + COMPACT_MAX_STYLES).min(self.prev_styles.len());
                let prev_slice = if b_start < prev_end {
                    &self.prev_styles[b_start..prev_end]
                } else {
                    &[]
                };
                let shared = block_slice.len().min(prev_slice.len());
                let first_diff = (0..shared)
                    .find(|&i| !style_eq(&block_slice[i], &prev_slice[i]))
                    .unwrap_or(shared);
                let last_diff = if block_slice.len() > prev_slice.len() {
                    block_slice.len()
                } else if first_diff < shared {
                    (first_diff..shared)
                        .rfind(|&i| !style_eq(&block_slice[i], &prev_slice[i]))
                        .map_or(first_diff, |i| i + 1)
                } else {
                    first_diff
                };
                if first_diff < last_diff {
                    let off = block_byte_base
                        + (first_diff * std::mem::size_of::<CompactGlyphStyle>()) as u64;
                    let slice = &block_slice[first_diff..last_diff];
                    staging.write_buffer(&self.style_buffer, off, bytemuck::cast_slice(slice));
                    uploaded_style_bytes += (slice.len() as u64) * COMPACT_STYLE_ENTRY_BYTES;
                }
            } else {
                staging.write_buffer(
                    &self.style_buffer,
                    block_byte_base,
                    bytemuck::cast_slice(block_slice),
                );
                uploaded_style_bytes += (block_slice.len() as u64) * COMPACT_STYLE_ENTRY_BYTES;
            }
        }
        self.prev_styles.clone_from(new_s);
        self.sync = CompactGpuSync::SyncedWithShadow;
        self.sync_gauge();
        (uploaded_glyphs, uploaded_style_bytes)
    }

    pub fn forget(&mut self) {
        self.sync = CompactGpuSync::Unsynced;
        self.wide_skipped.clear();
        self.prev_glyphs.clear();
        self.prev_styles.clear();
        self.plan.clear();
        self.sync_gauge();
    }

    /// Logical GPU buffer residency: `(vb_alloc, vb_used, sb_alloc, sb_used)`.
    #[inline]
    pub fn buffer_residency(&self) -> (u64, u64, u64, u64) {
        let vb_alloc = self.vertex_buffer.buffer().size();
        let vb_used = (self.plan.glyphs.len() as u64)
            .saturating_mul(COMPACT_GLYPH_BYTES)
            .min(vb_alloc);
        let sb_alloc = self.style_buffer.size();
        let sb_used = u64::from(self.plan.style_blocks)
            .saturating_mul(self.style_block_stride)
            .min(sb_alloc);
        (vb_alloc, vb_used, sb_alloc, sb_used)
    }

    pub fn heap_bytes(&self) -> usize {
        self.plan.heap_bytes()
            + self.wide_skipped.capacity() * std::mem::size_of::<Range<u32>>()
            + self.prev_glyphs.capacity() * std::mem::size_of::<CompactGlyphInstance>()
            + self.prev_styles.capacity() * std::mem::size_of::<CompactGlyphStyle>()
    }

    #[inline]
    pub fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.heap_bytes());
        }
    }

    /// Releases CPU diff shadows (`prev_glyphs`/`prev_styles`) and shrinks oversized GPU vertex
    /// and style buffers with 4x hysteresis. Returns `true` when any GPU buffer was replaced.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn trim_and_shrink(&mut self, device: &wgpu::Device) -> bool {
        self.prev_glyphs = Vec::new();
        self.prev_styles = Vec::new();
        if self.sync == CompactGpuSync::SyncedWithShadow {
            self.sync = CompactGpuSync::SyncedIdle;
        }
        self.plan.shrink_oversized();
        let ws_target = self.wide_skipped.len().max(16);
        if self.wide_skipped.capacity() > ws_target.saturating_mul(2) {
            self.wide_skipped.shrink_to(ws_target);
        }

        let used_glyph_bytes =
            (self.plan.glyphs.len() as u64).saturating_mul(COMPACT_GLYPH_BYTES);
        let mut gpu_replaced = self.vertex_buffer.shrink_if_oversized(
            device,
            used_glyph_bytes,
            COMPACT_GLYPH_BUFFER_MIN_BYTES,
        );
        let used_blocks = self.plan.style_blocks.max(1);
        if self.style_capacity_blocks > 1
            && self.style_capacity_blocks >= used_blocks.saturating_mul(4)
        {
            let target_blocks = used_blocks
                .checked_next_power_of_two()
                .unwrap_or(used_blocks)
                .max(1);
            if target_blocks < self.style_capacity_blocks {
                self.style_capacity_blocks = target_blocks;
                let (sb, bg) = Self::style_buffer_and_bind(
                    device,
                    &self.style_bgl,
                    self.style_capacity_blocks,
                    self.style_block_stride,
                );
                self.style_buffer = sb;
                self.style_bind_group = bg;
                gpu_replaced = true;
            }
        }
        if gpu_replaced {
            self.sync = CompactGpuSync::Unsynced;
        }
        self.sync_gauge();
        gpu_replaced
    }
}

#[inline]
fn glyph_eq(a: &CompactGlyphInstance, b: &CompactGlyphInstance) -> bool {
    bytemuck::bytes_of(a) == bytemuck::bytes_of(b)
}

#[inline]
fn style_eq(a: &CompactGlyphStyle, b: &CompactGlyphStyle) -> bool {
    bytemuck::bytes_of(a) == bytemuck::bytes_of(b)
}

impl Renderer {
    #[inline]
    pub(crate) fn compact_glyphs_allowed(&self) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        if !self.compact_glyphs_enabled {
            return false;
        }
        self.vertex_entry == "vs"
    }

    pub(crate) fn forget_compact_glyphs(&mut self) {
        if let Some(cg) = &mut self.compact_glyphs {
            cg.forget();
        }
    }

    pub(crate) fn ensure_compact_glyph_format(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        is_primary: bool,
    ) {
        let Some(cg) = self.compact_glyphs.as_mut() else {
            return;
        };
        if !cg.ensure_format(device, self.uber_key, &self.bind_layout, format, is_primary) {
            self.compact_glyphs = None;
            self.uploads.forget_instances();
        }
    }

    pub(crate) fn rebind_compact_glyphs_for_uber(&mut self, device: &wgpu::Device) {
        let Some(cg) = self.compact_glyphs.as_mut() else {
            return;
        };
        if !cg.rebuild_for_uber(
            device,
            self.uber_key,
            &self.bind_layout,
            self.format,
            &self.extra,
        ) {
            self.compact_glyphs = None;
            self.uploads.forget_instances();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn shrink_compact_glyphs_if_oversized(&mut self, device: &wgpu::Device) -> bool {
        let Some(cg) = self.compact_glyphs.as_mut() else {
            return false;
        };
        cg.trim_and_shrink(device)
    }

    /// Plans and uploads the `24 B` compact gray-glyph stream for `instances` (lazily allocating
    /// [`CompactGlyphGpu`] on the first frame containing an eligible run). Returns
    /// `(uploaded_glyphs, uploaded_style_bytes)` and leaves `cg.plan.runs` current for wide-write
    /// exclusion and draw dispatch.
    pub(crate) fn prepare_compact_glyphs(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        instances: &[Instance],
        allow_compact: bool,
    ) -> (u64, u64) {
        if !allow_compact || !self.compact_glyphs_allowed() {
            if let Some(cg) = &mut self.compact_glyphs {
                cg.plan.clear();
                cg.prev_glyphs.clear();
                cg.prev_styles.clear();
                cg.sync = CompactGpuSync::SyncedWithShadow;
                cg.sync_gauge();
            }
            return (0, 0);
        }
        if self.compact_glyphs.is_none() {
            if !has_compact_glyph_candidate(instances) {
                return (0, 0);
            }
            let mut plan = CompactGlyphPlan::default();
            plan.pack(instances);
            if plan.is_empty() {
                return (0, 0);
            }
            let Some(mut cg) = CompactGlyphGpu::try_new(
                device,
                self.uber_key,
                &self.bind_layout,
                self.format,
                &self.extra,
            ) else {
                return (0, 0);
            };
            cg.plan = plan;
            let stats = cg.upload_delta(device, staging);
            self.compact_glyphs = Some(Box::new(cg));
            return stats;
        }
        let Some(cg) = self.compact_glyphs.as_mut() else {
            return (0, 0);
        };
        cg.plan.pack(instances);
        cg.upload_delta(device, staging)
    }
}
