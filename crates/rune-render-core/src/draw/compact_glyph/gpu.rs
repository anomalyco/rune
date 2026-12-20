#![forbid(unsafe_code)]
//! GPU buffer ownership, explicit [`CompactGpuSync`] state machine, incremental delta upload,
//! and trim/shrink lifecycle for the `24 B` compact gray-glyph stream.

mod pipelines;

use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

fn next_compact_buffer_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        if next != 0 {
            return next;
        }
    }
}

use rune_staging::{GrowBuffer, Staging};

use super::super::classify::{COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES};
use super::COMPACT_GLYPH_BUFFER_MIN_BYTES;
pub use super::build::{CompactGlyphState, CompactLifecycleEffect, CompactLifecycleEvent};
use super::{COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphPlan, CompactGlyphStyle};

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

/// Input events driving [`CompactGpuSync::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactSyncEvent {
    /// Underlying vertex or style GPU buffer was recreated/shrunk and needs a full re-upload.
    BuffersRecreated,
    /// Compact vertices and styles were uploaded and mirrored into the CPU delta shadow.
    UploadedWithShadow,
    /// Quiet/idle trim released the CPU delta shadow while leaving GPU buffers intact.
    ShadowReleased,
    /// Instance upload baseline was forgotten; clear plan, wide-skip ranges, and CPU shadow.
    Forgotten,
}

/// Side effect returned by [`CompactGpuSync::step`] for [`CompactGlyphGpu::apply_sync`] to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactSyncEffect {
    None,
    ClearShadow,
    ClearPlanAndShadow,
}

impl CompactGpuSync {
    #[inline]
    pub const fn is_synced(self) -> bool {
        matches!(self, Self::SyncedWithShadow | Self::SyncedIdle)
    }

    /// Pure transition function keeping GPU sync state and CPU shadow invariants structural.
    #[inline]
    pub fn step(&mut self, event: CompactSyncEvent) -> CompactSyncEffect {
        match (*self, event) {
            (_, CompactSyncEvent::BuffersRecreated) => {
                *self = Self::Unsynced;
                CompactSyncEffect::None
            }
            (_, CompactSyncEvent::UploadedWithShadow) => {
                *self = Self::SyncedWithShadow;
                CompactSyncEffect::None
            }
            (Self::SyncedWithShadow, CompactSyncEvent::ShadowReleased) => {
                *self = Self::SyncedIdle;
                CompactSyncEffect::ClearShadow
            }
            (Self::Unsynced | Self::SyncedIdle, CompactSyncEvent::ShadowReleased) => {
                CompactSyncEffect::ClearShadow
            }
            (_, CompactSyncEvent::Forgotten) => {
                *self = Self::Unsynced;
                CompactSyncEffect::ClearPlanAndShadow
            }
        }
    }
}

/// Explicit state of the `24 B` compact dual-source LCD glyph pipeline for `pipeline_format`.
pub enum CompactLcdPipeline {
    /// Not yet requested on the current format.
    Unbuilt,
    /// Built and ready for `pipeline_format`.
    Built(rune_gpu::RenderPipeline),
    /// Device lacks `DUAL_SOURCE_BLENDING` or compact LCD pipeline compilation failed.
    Unsupported,
}

/// Per-renderer GPU resources, cached pipelines, and incremental upload state for the `24 B`
/// compact gray and dual-source LCD glyph streams. Allocated lazily on the first eligible run.
pub struct CompactGlyphGpu {
    pub plan: CompactGlyphPlan,
    pub sync: CompactGpuSync,
    /// Sorted disjoint instance ranges skipped from GPU `Renderer::instances` wide uploads.
    pub wide_skipped: Vec<Range<u32>>,
    /// Reusable scratch ping-ponged with `wide_skipped` so dirty frames allocate 0 `Vec`s.
    pub(crate) new_skipped_scratch: Vec<Range<u32>>,
    /// Reusable scratch for dirty wide span ranges passed to `for_each_repair_range`.
    pub(crate) flushed_ranges_scratch: Vec<Range<usize>>,
    prev_glyphs: Vec<CompactGlyphInstance>,
    prev_styles: Vec<CompactGlyphStyle>,
    last_uploaded: rune_core::time::Instant,
    pub vertex_buffer: GrowBuffer,
    pub style_buffer: rune_staging::OwnedBuffer,
    pub style_bind_group: rune_gpu::BindGroup,
    pub(super) style_bgl: rune_gpu::BindGroupLayout,
    style_block_stride: u64,
    style_capacity_blocks: u32,
    force_recreate: bool,
    buffer_generation: u64,
    chunk_used_glyphs: u64,
    chunk_used_style_blocks: u32,
    chunk_has_lcd_runs: bool,
    pub(super) failed_formats: super::chunks::FailedCompactFormats,
    pub(super) pipeline_format: rune_gpu::TextureFormat,
    pub pipeline: rune_gpu::RenderPipeline,
    /// Optional SIMD32 unfaded gray-glyph pipeline (`glyph_compact_unfaded.wgsl`) for `pipeline_format`.
    pub unfaded_pipeline: Option<rune_gpu::RenderPipeline>,
    pub(super) extra_pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    pub(super) extra_unfaded_pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    pub(crate) lcd_pipeline: CompactLcdPipeline,
    /// Optional SIMD32 unfaded dual-source LCD pipeline (`glyph_compact_lcd_unfaded.wgsl`).
    pub(crate) lcd_unfaded_pipeline: Option<rune_gpu::RenderPipeline>,
    /// Precompiled/device-cached single-source grayscale fallbacks (`fs_glyph_compact_lcd_gray`)
    /// for packed 3-texel LCD runs drawn onto non-LCD secondary targets.
    pub(super) lcd_gray_pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    gauge: procwatch::Lease,
}

impl CompactGlyphGpu {
    pub(super) fn style_bgl(device: &rune_gpu::Device) -> rune_gpu::BindGroupLayout {
        device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("compact glyph styles"),
            entries: &super::compact_glyph_style_bind_entries(),
        })
    }

    pub(super) fn style_bind(
        device: &rune_gpu::Device,
        style_bgl: &rune_gpu::BindGroupLayout,
        buffer: &rune_gpu::Buffer,
    ) -> rune_gpu::BindGroup {
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("compact glyph styles"),
            layout: style_bgl,
            entries: &[rune_gpu::BindGroupEntry {
                binding: 0,
                resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                    buffer,
                    offset: 0,
                    size: NonZeroU64::new(COMPACT_STYLE_BLOCK_BYTES),
                }),
            }],
        })
    }

    fn style_buffer_and_bind(
        device: &rune_gpu::Device,
        style_bgl: &rune_gpu::BindGroupLayout,
        blocks: u32,
        stride: u64,
    ) -> (rune_staging::OwnedBuffer, rune_gpu::BindGroup) {
        let size = u64::from(blocks.max(1)).saturating_mul(stride);
        let buffer = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("compact glyph styles"),
            size,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let bind_group = Self::style_bind(device, style_bgl, &buffer);
        (buffer, bind_group)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_parts(
        device: &rune_gpu::Device,
        style_bgl: rune_gpu::BindGroupLayout,
        pipeline_format: rune_gpu::TextureFormat,
        pipeline: rune_gpu::RenderPipeline,
        unfaded_pipeline: Option<rune_gpu::RenderPipeline>,
        extra_pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
        extra_unfaded_pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
        lcd_pipeline: CompactLcdPipeline,
        lcd_unfaded_pipeline: Option<rune_gpu::RenderPipeline>,
    ) -> Self {
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(4);
        let style_block_stride = COMPACT_STYLE_BLOCK_BYTES.next_multiple_of(align);
        let style_capacity_blocks = 1u32;
        let (style_buffer, style_bind_group) = Self::style_buffer_and_bind(
            device,
            &style_bgl,
            style_capacity_blocks,
            style_block_stride,
        );
        let vertex_buffer = GrowBuffer::new(
            device,
            "compact glyphs",
            rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            std::mem::size_of::<CompactGlyphInstance>(),
            256,
            0,
        );
        Self {
            plan: CompactGlyphPlan::default(),
            sync: CompactGpuSync::Unsynced,
            wide_skipped: Vec::new(),
            new_skipped_scratch: Vec::new(),
            flushed_ranges_scratch: Vec::new(),
            prev_glyphs: Vec::new(),
            prev_styles: Vec::new(),
            last_uploaded: rune_core::time::now(),
            vertex_buffer,
            style_buffer,
            style_bind_group,
            style_bgl,
            style_block_stride,
            style_capacity_blocks,
            force_recreate: false,
            buffer_generation: next_compact_buffer_generation(),
            chunk_used_glyphs: 0,
            chunk_used_style_blocks: 0,
            chunk_has_lcd_runs: false,
            failed_formats: super::chunks::FailedCompactFormats::default(),
            pipeline_format,
            pipeline,
            unfaded_pipeline,
            extra_pipelines,
            extra_unfaded_pipelines,
            lcd_pipeline,
            lcd_unfaded_pipeline,
            lcd_gray_pipelines: Vec::new(),
            gauge: procwatch::Lease::empty(&crate::upload::UPLOADS_GAUGE),
        }
    }

    /// Drives [`CompactGpuSync::step`] and applies the returned cleanup effect.
    pub fn apply_sync(&mut self, event: CompactSyncEvent) {
        match self.sync.step(event) {
            CompactSyncEffect::None => {}
            CompactSyncEffect::ClearShadow => {
                self.prev_glyphs = Vec::new();
                self.prev_styles = Vec::new();
                if self.sync == CompactGpuSync::SyncedIdle {
                    self.plan.release_cpu_payload();
                }
            }
            CompactSyncEffect::ClearPlanAndShadow => {
                self.wide_skipped.clear();
                self.new_skipped_scratch.clear();
                self.flushed_ranges_scratch.clear();
                self.prev_glyphs.clear();
                self.prev_styles.clear();
                self.plan.clear();
                #[cfg(not(any(feature = "uber-shaders", test)))]
                if let Some(fs) = self.plan.flat_shadows.as_mut() {
                    fs.mark_dirty(self.force_recreate);
                }
            }
        }
    }

    /// Clears the active plan and shadow while preserving `wide_skipped` so the caller can repair
    /// previously skipped wide slots cleanly.
    pub(super) fn clear_plan_preserving_skipped(&mut self) {
        self.plan.clear();
        self.prev_glyphs.clear();
        self.prev_styles.clear();
        self.apply_sync(CompactSyncEvent::UploadedWithShadow);
        self.sync_gauge();
    }

    #[inline]
    pub(crate) fn has_skipped_wide(&self) -> bool {
        !self.wide_skipped.is_empty() || self.chunk_used_glyphs > 0
    }

    #[inline]
    pub(crate) fn has_active_lcd(&self) -> bool {
        self.plan.has_lcd_runs() || self.chunk_has_lcd_runs
    }

    #[inline]
    pub(crate) const fn has_chunk_usage(&self) -> bool {
        self.chunk_used_glyphs > 0
    }

    #[inline]
    pub(crate) fn clear_chunk_usage(&mut self) {
        self.chunk_used_glyphs = 0;
        self.chunk_used_style_blocks = 0;
        self.chunk_has_lcd_runs = false;
    }

    #[inline]
    pub(crate) fn set_chunk_usage(&mut self, glyphs: u64, style_blocks: u32, has_lcd: bool) {
        self.chunk_used_glyphs = glyphs;
        self.chunk_used_style_blocks = style_blocks;
        self.chunk_has_lcd_runs = has_lcd;
    }

    #[inline]
    pub(crate) const fn buffer_generation(&self) -> u64 {
        self.buffer_generation
    }

    #[inline]
    fn bump_buffer_generation(&mut self) {
        self.buffer_generation = next_compact_buffer_generation();
    }

    #[inline]
    pub(crate) const fn style_block_stride(&self) -> u64 {
        self.style_block_stride
    }

    #[inline]
    pub(crate) const fn style_capacity_blocks(&self) -> u32 {
        self.style_capacity_blocks
    }

    #[inline]
    pub(crate) const fn has_force_recreate(&self) -> bool {
        self.force_recreate
    }

    /// Ensures the shared vertex and style buffers can hold `needed_glyphs` and `needed_blocks`
    /// for `ChunkArena` sub-allocations. Returns `true` if either GPU buffer was replaced.
    pub(crate) fn ensure_chunk_buffers(
        &mut self,
        device: &rune_gpu::Device,
        needed_glyphs: usize,
        needed_blocks: u32,
        force_recreate: bool,
    ) -> bool {
        let force = std::mem::take(&mut self.force_recreate) || force_recreate;
        let mut replaced = self
            .vertex_buffer
            .ensure_or_recreate(device, needed_glyphs, force);
        let blocks = needed_blocks.max(1);
        if force || blocks > self.style_capacity_blocks {
            if blocks > self.style_capacity_blocks {
                self.style_capacity_blocks = blocks.checked_next_power_of_two().unwrap_or(blocks);
            }
            let (sb, bg) = Self::style_buffer_and_bind(
                device,
                &self.style_bgl,
                self.style_capacity_blocks,
                self.style_block_stride,
            );
            self.style_buffer = sb;
            self.style_bind_group = bg;
            replaced = true;
        }
        if replaced {
            self.apply_sync(CompactSyncEvent::BuffersRecreated);
            self.bump_buffer_generation();
        }
        replaced
    }

    /// Stages one dirty chunk's packed `24 B` glyph slice and aligned `4 KiB` style blocks at the
    /// allocated offsets inside the shared compact GPU buffers. Returns bytes written to staging.
    pub(crate) fn write_chunk_compact(
        &self,
        staging: &Staging,
        glyph_offset: u32,
        glyphs: &[CompactGlyphInstance],
        style_block_offset: u32,
        style_blocks: u32,
        styles: &[CompactGlyphStyle],
    ) -> u64 {
        let mut bytes = 0u64;
        if !glyphs.is_empty() {
            let off = u64::from(glyph_offset).saturating_mul(COMPACT_GLYPH_BYTES);
            let raw = bytemuck::cast_slice(glyphs);
            staging.write_buffer(self.vertex_buffer.buffer(), off, raw);
            bytes = bytes.saturating_add(raw.len() as u64);
        }
        for b in 0..style_blocks {
            let b_start = (b as usize) * COMPACT_MAX_STYLES;
            let b_end = (b_start + COMPACT_MAX_STYLES).min(styles.len());
            if b_start >= b_end {
                break;
            }
            let off = u64::from(style_block_offset.saturating_add(b))
                .saturating_mul(self.style_block_stride);
            let raw = bytemuck::cast_slice(&styles[b_start..b_end]);
            staging.write_buffer(&self.style_buffer, off, raw);
            bytes = bytes.saturating_add(raw.len() as u64);
        }
        bytes
    }

    #[inline]
    pub fn dynamic_offset(&self, block: u32) -> u32 {
        let byte_offset = u64::from(block).saturating_mul(self.style_block_stride);
        debug_assert!(
            u32::try_from(byte_offset).is_ok(),
            "compact glyph style dynamic offset {byte_offset} overflows u32"
        );
        byte_offset as u32
    }

    /// Ensures GPU capacities and uploads only the changed slice of `plan.glyphs` and each
    /// active block of `plan.styles`. Returns `(uploaded_glyphs, uploaded_style_bytes)`.
    pub fn upload_delta(&mut self, device: &rune_gpu::Device, staging: &Staging) -> (u64, u64) {
        self.upload_delta_from(device, staging, 0)
    }

    /// Like [`Self::upload_delta`], skipping the diff scan and shadow copy over `[0..retained_glyphs)`
    /// retained unchanged by [`CompactGlyphPlan::pack_from`] whenever GPU buffers stay intact and
    /// `self.sync == CompactGpuSync::SyncedWithShadow`.
    pub fn upload_delta_from(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        retained_glyphs: usize,
    ) -> (u64, u64) {
        self.last_uploaded = rune_core::time::now();
        self.clear_chunk_usage();
        if self.plan.is_empty() {
            self.prev_glyphs.clear();
            self.prev_styles.clear();
            self.apply_sync(CompactSyncEvent::UploadedWithShadow);
            self.sync_gauge();
            return (0, 0);
        }

        let force_recreate = std::mem::take(&mut self.force_recreate);
        let _ = self.ensure_chunk_buffers(
            device,
            self.plan.glyphs.len(),
            self.plan.style_blocks,
            force_recreate,
        );

        let mut uploaded_glyphs = 0u64;
        let mut uploaded_style_bytes = 0u64;
        let use_shadow = self.sync == CompactGpuSync::SyncedWithShadow;

        let new_g = &self.plan.glyphs;
        if let Some(range) =
            diff_and_sync_glyph_shadow(new_g, &mut self.prev_glyphs, use_shadow, retained_glyphs)
        {
            let offset = (range.start * std::mem::size_of::<CompactGlyphInstance>()) as u64;
            staging.write_buffer(
                self.vertex_buffer.buffer(),
                offset,
                bytemuck::cast_slice(&new_g[range.clone()]),
            );
            uploaded_glyphs = range.len() as u64;
        }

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
        if !use_shadow || uploaded_style_bytes > 0 || new_s.len() > self.prev_styles.len() {
            self.prev_styles.clone_from(new_s);
        } else {
            self.prev_styles.truncate(new_s.len());
        }
        if uploaded_glyphs > 0 || uploaded_style_bytes > 0 {
            self.bump_buffer_generation();
        }
        self.apply_sync(CompactSyncEvent::UploadedWithShadow);
        self.sync_gauge();
        (uploaded_glyphs, uploaded_style_bytes)
    }

    pub fn forget(&mut self) {
        self.apply_sync(CompactSyncEvent::Forgotten);
        self.sync_gauge();
    }

    /// Marks the compact vertex and style GPU buffers for mandatory reallocation on the next
    /// non-empty upload so held unsubmitted encoders retain sole ownership of the prior buffers.
    #[inline]
    pub fn mark_force_recreate(&mut self) {
        self.force_recreate = true;
        self.forget();
    }

    /// Logical GPU buffer residency: `(vb_alloc, vb_used, sb_alloc, sb_used)`.
    #[inline]
    pub fn buffer_residency(&self) -> (u64, u64, u64, u64) {
        let vb_alloc = self.vertex_buffer.buffer().size();
        let vb_used = (self.plan.uploaded_glyph_count() as u64)
            .max(self.chunk_used_glyphs)
            .saturating_mul(COMPACT_GLYPH_BYTES)
            .min(vb_alloc);
        let sb_alloc = self.style_buffer.size();
        let sb_used = u64::from(self.plan.style_blocks.max(self.chunk_used_style_blocks))
            .saturating_mul(self.style_block_stride)
            .min(sb_alloc);
        (vb_alloc, vb_used, sb_alloc, sb_used)
    }

    pub fn heap_bytes(&self) -> usize {
        self.plan.heap_bytes()
            + self.wide_skipped.capacity() * std::mem::size_of::<Range<u32>>()
            + self.new_skipped_scratch.capacity() * std::mem::size_of::<Range<u32>>()
            + self.flushed_ranges_scratch.capacity() * std::mem::size_of::<Range<usize>>()
            + self.prev_glyphs.capacity() * std::mem::size_of::<CompactGlyphInstance>()
            + self.prev_styles.capacity() * std::mem::size_of::<CompactGlyphStyle>()
            + self.failed_formats.heap_bytes()
    }

    #[inline]
    pub fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.heap_bytes());
        }
    }

    /// Trims CPU delta shadows (`prev_glyphs`/`prev_styles`) and oversized CPU scratch vectors
    /// independently of GPU device availability.
    pub fn trim_cpu_shadow(&mut self, quiet_now: Option<rune_core::time::Instant>) {
        let should_release = quiet_now.is_none_or(|now| {
            now.saturating_duration_since(self.last_uploaded)
                >= crate::upload::block_hash::SHADOW_QUIET_AFTER
        });
        let ws_target = self.wide_skipped.len().max(16);
        if should_release {
            self.apply_sync(CompactSyncEvent::ShadowReleased);
            self.new_skipped_scratch = Vec::new();
            self.flushed_ranges_scratch = Vec::new();
        } else {
            self.new_skipped_scratch.clear();
            if self.new_skipped_scratch.capacity() > ws_target.saturating_mul(2) {
                self.new_skipped_scratch.shrink_to(ws_target);
            }
            self.flushed_ranges_scratch.clear();
            if self.flushed_ranges_scratch.capacity() > 32 {
                self.flushed_ranges_scratch.shrink_to(16);
            }
        }
        self.plan.shrink_oversized();
        if self.wide_skipped.capacity() > ws_target.saturating_mul(2) {
            self.wide_skipped.shrink_to(ws_target);
        }
        self.sync_gauge();
    }

    /// Shrinks oversized GPU vertex and style buffers with 4x hysteresis. Returns `true` when
    /// any GPU buffer was replaced (caller must forget upload baselines).
    pub fn shrink_gpu_buffers_if_oversized(&mut self, device: &rune_gpu::Device) -> bool {
        let used_glyphs = (self.plan.uploaded_glyph_count() as u64).max(self.chunk_used_glyphs);
        let used_blocks = self.plan.style_blocks.max(self.chunk_used_style_blocks);
        self.shrink_chunk_buffers_if_oversized(device, used_glyphs, used_blocks)
    }

    /// Shrinks oversized compact GPU buffers against explicit `(used_glyphs, used_blocks)`
    /// high-water marks (4x hysteresis). Returns `true` when either buffer was replaced.
    pub(crate) fn shrink_chunk_buffers_if_oversized(
        &mut self,
        device: &rune_gpu::Device,
        used_glyphs: u64,
        used_blocks: u32,
    ) -> bool {
        let used_glyph_bytes = used_glyphs.saturating_mul(COMPACT_GLYPH_BYTES);
        let mut gpu_replaced = self.vertex_buffer.shrink_if_oversized(
            device,
            used_glyph_bytes,
            COMPACT_GLYPH_BUFFER_MIN_BYTES,
        );
        let used_blocks = used_blocks.max(1);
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
            self.apply_sync(CompactSyncEvent::BuffersRecreated);
            self.bump_buffer_generation();
        }
        gpu_replaced
    }
}

/// Computes the minimal changed range of `new_g` against `prev_glyphs` (skipping the
/// guaranteed-unchanged `[0..retained_glyphs)` prefix when `use_shadow` is true) and updates
/// `prev_glyphs` in place without copying `[0..first_diff)`.
pub(crate) fn diff_and_sync_glyph_shadow(
    new_g: &[CompactGlyphInstance],
    prev_glyphs: &mut Vec<CompactGlyphInstance>,
    use_shadow: bool,
    retained_glyphs: usize,
) -> Option<Range<usize>> {
    if !use_shadow {
        prev_glyphs.clear();
        prev_glyphs.extend_from_slice(new_g);
        return (!new_g.is_empty()).then_some(0..new_g.len());
    }
    let shared = new_g.len().min(prev_glyphs.len());
    let scan_start = retained_glyphs.min(shared);
    debug_assert_eq!(
        bytemuck::cast_slice::<CompactGlyphInstance, u8>(&new_g[..scan_start]),
        bytemuck::cast_slice::<CompactGlyphInstance, u8>(&prev_glyphs[..scan_start]),
        "retained_glyphs prefix must be bit-identical to prev_glyphs"
    );
    let first_diff = (scan_start..shared)
        .find(|&i| !glyph_eq(&new_g[i], &prev_glyphs[i]))
        .unwrap_or(shared);
    let last_diff = if new_g.len() > prev_glyphs.len() {
        new_g.len()
    } else if first_diff < shared {
        (first_diff..shared)
            .rfind(|&i| !glyph_eq(&new_g[i], &prev_glyphs[i]))
            .map_or(first_diff, |i| i + 1)
    } else {
        first_diff
    };
    if first_diff < last_diff {
        let overlap_end = last_diff.min(prev_glyphs.len());
        if first_diff < overlap_end {
            prev_glyphs[first_diff..overlap_end].copy_from_slice(&new_g[first_diff..overlap_end]);
        }
        if new_g.len() > prev_glyphs.len() {
            prev_glyphs.extend_from_slice(&new_g[prev_glyphs.len()..]);
        }
    }
    prev_glyphs.truncate(new_g.len());
    (first_diff < last_diff).then_some(first_diff..last_diff)
}

#[inline]
fn glyph_eq(a: &CompactGlyphInstance, b: &CompactGlyphInstance) -> bool {
    bytemuck::bytes_of(a) == bytemuck::bytes_of(b)
}

#[inline]
fn style_eq(a: &CompactGlyphStyle, b: &CompactGlyphStyle) -> bool {
    bytemuck::bytes_of(a) == bytemuck::bytes_of(b)
}

#[cfg(test)]
mod idle_payload_tests {
    use bytemuck::Zeroable;

    use super::*;
    use crate::{Instance, KIND_GLYPH, NO_CLIP};

    fn gray_glyph(x: f32, page: u32) -> Instance {
        Instance {
            rect: [x, 10.0, 8.0, 14.0],
            uv: [4.0, 8.0, 0.0, 0.0],
            fill: [1.0, 1.0, 1.0, 1.0],
            clip: NO_CLIP,
            params: [0.0, KIND_GLYPH, page as f32, 1.0],
            ..Instance::zeroed()
        }
    }

    #[test]
    fn synced_idle_payload_release_preserves_uploaded_count_and_repacks_cleanly() {
        // Two distinct runs (`0..12` on page 0 and `12..24` on page 1) so an edit at index 18
        // has `keep_runs == 1` (`runs[0].wide_end < first_dirty < runs[1].wide_end`) and genuinely
        // exercises the `retained_glyphs > self.glyphs.len()` fallback in `pack_from_with_lcd`.
        let mut instances: Vec<Instance> = (0..12)
            .map(|i| gray_glyph(i as f32 * 9.0, 0))
            .chain((12..24).map(|i| gray_glyph(i as f32 * 9.0, 1)))
            .collect();
        let mut plan = CompactGlyphPlan::default();
        plan.pack_with_lcd(&instances, false);
        assert_eq!(plan.runs.len(), 2);
        assert_eq!(plan.runs[0].wide_range(), 0..12);
        assert_eq!(plan.runs[1].wide_range(), 12..24);
        assert_eq!(plan.uploaded_glyph_count(), 24);
        assert_eq!(plan.glyphs.len(), 24);
        assert_eq!(plan.styles.len(), 1);

        let before_bytes = plan.heap_bytes();
        plan.release_cpu_payload();
        assert_eq!(plan.uploaded_glyph_count(), 24, "uploaded_glyph_count must stay exact when idle");
        assert_eq!(plan.glyphs.capacity(), 0);
        assert_eq!(plan.styles.capacity(), 0);
        assert!(plan.heap_bytes() < before_bytes);

        // Mutate inside run 1 (`first_dirty = 18`, strictly past `runs[0].wide_end == 12` and
        // strictly inside `runs[1].wide_end == 24`): must detect empty `glyphs`, fall back to
        // `pack_with_lcd`, return `retained == 0`, and restore full bit-identical arrays.
        let first_dirty = 18usize;
        assert!((plan.runs[0].wide_end as usize) < first_dirty);
        assert!(first_dirty < (plan.runs[1].wide_end as usize));
        instances[first_dirty].rect[0] += 1.5;
        let retained = plan.pack_from_with_lcd(&instances, first_dirty, false);
        assert_eq!(retained, 0, "released CPU payload with kept prefix must force full repack");
        let mut fresh = CompactGlyphPlan::default();
        fresh.pack_with_lcd(&instances, false);
        assert_eq!(plan.runs, fresh.runs);
        assert_eq!(plan.glyphs, fresh.glyphs);
        assert_eq!(plan.styles, fresh.styles);
        assert_eq!(plan.uploaded_glyph_count(), 24);
    }
}
