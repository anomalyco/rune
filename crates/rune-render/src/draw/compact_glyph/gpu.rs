#![forbid(unsafe_code)]
//! GPU buffer ownership, explicit [`CompactGpuSync`] state machine, incremental delta upload,
//! and trim/shrink lifecycle for the `24 B` compact gray-glyph stream.

use std::num::NonZeroU64;
use std::ops::Range;

use rune_staging::{GrowBuffer, Staging};

use super::super::classify::{COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES};
use super::COMPACT_GLYPH_BUFFER_MIN_BYTES;
pub use super::build::{CompactGlyphState, CompactLifecycleEffect, CompactLifecycleEvent};
use super::pipeline::{
    build_lcd_gray_fallback_pipeline, get_or_build_base, get_or_build_lcd_pipeline,
    get_or_build_pipeline, supports_compact_glyphs, supports_compact_lcd_glyphs,
};
use super::{COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphPlan, CompactGlyphStyle};
use crate::pipelines::cache::UberKey;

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
    Built(wgpu::RenderPipeline),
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
    pub style_bind_group: wgpu::BindGroup,
    pub(super) style_bgl: wgpu::BindGroupLayout,
    style_block_stride: u64,
    style_capacity_blocks: u32,
    pub(super) pipeline_format: wgpu::TextureFormat,
    pub pipeline: wgpu::RenderPipeline,
    pub(super) extra_pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    pub(crate) lcd_pipeline: CompactLcdPipeline,
    /// Lazy single-source grayscale fallbacks (`fs_glyph_compact_lcd_gray`) allocated only when
    /// `set_format` / `add_format` runs while `wide_skipped` holds active LCD compact runs.
    pub(super) lcd_gray_pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    gauge: procwatch::Lease,
}

impl CompactGlyphGpu {
    pub(super) fn style_bgl(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("compact glyph styles"),
            entries: &super::compact_glyph_style_bind_entries(),
        })
    }

    pub(super) fn style_bind(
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
    ) -> (rune_staging::OwnedBuffer, wgpu::BindGroup) {
        let size = u64::from(blocks.max(1)).saturating_mul(stride);
        let buffer = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("compact glyph styles"),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let bind_group = Self::style_bind(device, style_bgl, &buffer);
        (buffer, bind_group)
    }

    pub(super) fn from_parts(
        device: &wgpu::Device,
        style_bgl: wgpu::BindGroupLayout,
        pipeline_format: wgpu::TextureFormat,
        pipeline: wgpu::RenderPipeline,
        extra_pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
        lcd_pipeline: CompactLcdPipeline,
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
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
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
            pipeline_format,
            pipeline,
            extra_pipelines,
            lcd_pipeline,
            lcd_gray_pipelines: Vec::new(),
            gauge: procwatch::Lease::empty(&crate::upload::UPLOADS_GAUGE),
        }
    }

    pub fn try_new(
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
        let mut base = get_or_build_base(device, uber_key, uber_bgl);
        let pipeline = get_or_build_pipeline(device, uber_key, &mut base, format)?;
        let lcd_pipeline = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                CompactLcdPipeline::Unsupported
            } else {
                match get_or_build_lcd_pipeline(device, uber_key, &mut base, format) {
                    Some(p) => CompactLcdPipeline::Built(p),
                    None => CompactLcdPipeline::Unsupported,
                }
            }
        } else {
            CompactLcdPipeline::Unbuilt
        };
        let mut extra_pipelines = Vec::with_capacity(extra_formats.len());
        for &(extra_fmt, _) in extra_formats {
            if extra_fmt == format || extra_pipelines.iter().any(|(f, _)| *f == extra_fmt) {
                continue;
            }
            let p = get_or_build_pipeline(device, uber_key, &mut base, extra_fmt)?;
            extra_pipelines.push((extra_fmt, p));
        }
        Some(Self::from_parts(
            device,
            base.style_bgl,
            format,
            pipeline,
            extra_pipelines,
            lcd_pipeline,
        ))
    }

    /// Drives [`CompactGpuSync::step`] and applies the returned cleanup effect.
    pub fn apply_sync(&mut self, event: CompactSyncEvent) {
        match self.sync.step(event) {
            CompactSyncEffect::None => {}
            CompactSyncEffect::ClearShadow => {
                self.prev_glyphs = Vec::new();
                self.prev_styles = Vec::new();
            }
            CompactSyncEffect::ClearPlanAndShadow => {
                self.wide_skipped.clear();
                self.new_skipped_scratch.clear();
                self.flushed_ranges_scratch.clear();
                self.prev_glyphs.clear();
                self.prev_styles.clear();
                self.plan.clear();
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
    pub fn dynamic_offset(&self, block: u32) -> u32 {
        let byte_offset = u64::from(block).saturating_mul(self.style_block_stride);
        debug_assert!(
            u32::try_from(byte_offset).is_ok(),
            "compact glyph style dynamic offset {byte_offset} overflows u32"
        );
        byte_offset as u32
    }

    #[inline]
    pub fn pipeline_for(&self, format: wgpu::TextureFormat) -> Option<&wgpu::RenderPipeline> {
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
    pub fn lcd_pipeline_for(&self, format: wgpu::TextureFormat) -> Option<&wgpu::RenderPipeline> {
        if format != self.pipeline_format {
            return None;
        }
        match &self.lcd_pipeline {
            CompactLcdPipeline::Built(p) => Some(p),
            CompactLcdPipeline::Unbuilt | CompactLcdPipeline::Unsupported => None,
        }
    }

    #[inline]
    pub fn lcd_gray_pipeline_for(&self, format: wgpu::TextureFormat) -> Option<&wgpu::RenderPipeline> {
        self.lcd_gray_pipelines
            .iter()
            .find(|(f, _)| *f == format)
            .map(|(_, p)| p)
    }

    #[inline]
    pub fn can_draw_lcd(&self, format: wgpu::TextureFormat) -> bool {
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
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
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
                        true
                    }
                    None => {
                        self.lcd_pipeline = CompactLcdPipeline::Unsupported;
                        false
                    }
                }
            }
        }
    }

    /// Ensures a lazy single-source grayscale fallback pipeline (`fs_glyph_compact_lcd_gray`)
    /// exists for `format` when `wide_skipped` holds active compact LCD runs across a format
    /// switch or secondary format registration.
    pub fn ensure_lcd_gray_fallback(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
    ) -> bool {
        if self.lcd_gray_pipelines.iter().any(|(f, _)| *f == format) {
            return true;
        }
        let Some(p) = build_lcd_gray_fallback_pipeline(device, uber_key, uber_bgl, format) else {
            return false;
        };
        self.lcd_gray_pipelines.push((format, p));
        true
    }

    /// Ensures a cached compact pipeline exists for `format`.
    pub fn ensure_extra_format(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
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
        true
    }

    /// Promotes `new_primary` to `self.pipeline` (removing any duplicate from `extra_pipelines`)
    /// and stashes the previous primary in `extra_pipelines`.
    pub fn promote_format(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        new_primary: wgpu::TextureFormat,
    ) -> bool {
        if self.pipeline_format == new_primary {
            return true;
        }
        let next = match self
            .extra_pipelines
            .iter()
            .position(|(f, _)| *f == new_primary)
        {
            Some(i) => self.extra_pipelines.swap_remove(i).1,
            None => {
                let mut base = get_or_build_base(device, uber_key, uber_bgl);
                let Some(p) = get_or_build_pipeline(device, uber_key, &mut base, new_primary)
                else {
                    return false;
                };
                p
            }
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

    /// Ensures `primary` and every format present in `extra` (including formats inserted by
    /// `breaker` or `effect_warm`) have compact pipelines before wide writes are skipped.
    pub fn reconcile_extra_formats(
        &mut self,
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        primary: wgpu::TextureFormat,
        extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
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
        device: &wgpu::Device,
        uber_key: UberKey,
        uber_bgl: &wgpu::BindGroupLayout,
        primary: wgpu::TextureFormat,
        extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
        want_lcd: bool,
    ) -> bool {
        let mut base = get_or_build_base(device, uber_key, uber_bgl);
        let Some(primary_pipe) = get_or_build_pipeline(device, uber_key, &mut base, primary) else {
            return false;
        };
        let lcd_pipeline = if want_lcd {
            if !supports_compact_lcd_glyphs(device) {
                CompactLcdPipeline::Unsupported
            } else {
                match get_or_build_lcd_pipeline(device, uber_key, &mut base, primary) {
                    Some(p) => CompactLcdPipeline::Built(p),
                    None => CompactLcdPipeline::Unsupported,
                }
            }
        } else {
            CompactLcdPipeline::Unbuilt
        };
        let mut next_extra = Vec::with_capacity(extra.len());
        for &(fmt, _) in extra {
            if fmt == primary || next_extra.iter().any(|(f, _)| *f == fmt) {
                continue;
            }
            let Some(p) = get_or_build_pipeline(device, uber_key, &mut base, fmt) else {
                return false;
            };
            next_extra.push((fmt, p));
        }
        self.style_bgl = base.style_bgl;
        self.style_bind_group = Self::style_bind(device, &self.style_bgl, &self.style_buffer);
        self.pipeline_format = primary;
        self.pipeline = primary_pipe;
        self.extra_pipelines = next_extra;
        self.lcd_pipeline = lcd_pipeline;
        self.lcd_gray_pipelines.clear();
        true
    }

    /// Ensures GPU capacities and uploads only the changed slice of `plan.glyphs` and each
    /// active block of `plan.styles`. Returns `(uploaded_glyphs, uploaded_style_bytes)`.
    pub fn upload_delta(&mut self, device: &wgpu::Device, staging: &Staging) -> (u64, u64) {
        self.upload_delta_from(device, staging, 0)
    }

    /// Like [`Self::upload_delta`], skipping the diff scan and shadow copy over `[0..retained_glyphs)`
    /// retained unchanged by [`CompactGlyphPlan::pack_from`] whenever GPU buffers stay intact and
    /// `self.sync == CompactGpuSync::SyncedWithShadow`.
    pub fn upload_delta_from(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        retained_glyphs: usize,
    ) -> (u64, u64) {
        self.last_uploaded = rune_core::time::now();
        if self.plan.is_empty() {
            self.prev_glyphs.clear();
            self.prev_styles.clear();
            self.apply_sync(CompactSyncEvent::UploadedWithShadow);
            self.sync_gauge();
            return (0, 0);
        }

        if self.vertex_buffer.ensure(device, self.plan.glyphs.len()) {
            self.apply_sync(CompactSyncEvent::BuffersRecreated);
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
            self.apply_sync(CompactSyncEvent::BuffersRecreated);
        }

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
        self.apply_sync(CompactSyncEvent::UploadedWithShadow);
        self.sync_gauge();
        (uploaded_glyphs, uploaded_style_bytes)
    }

    pub fn forget(&mut self) {
        self.apply_sync(CompactSyncEvent::Forgotten);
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
            + self.new_skipped_scratch.capacity() * std::mem::size_of::<Range<u32>>()
            + self.flushed_ranges_scratch.capacity() * std::mem::size_of::<Range<usize>>()
            + self.prev_glyphs.capacity() * std::mem::size_of::<CompactGlyphInstance>()
            + self.prev_styles.capacity() * std::mem::size_of::<CompactGlyphStyle>()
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
    pub fn shrink_gpu_buffers_if_oversized(&mut self, device: &wgpu::Device) -> bool {
        let used_glyph_bytes = (self.plan.glyphs.len() as u64).saturating_mul(COMPACT_GLYPH_BYTES);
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
            self.apply_sync(CompactSyncEvent::BuffersRecreated);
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
