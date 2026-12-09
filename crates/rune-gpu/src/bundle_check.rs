//! Cross-platform WebGPU validation helpers for `RenderBundleEncoder`, `RenderBundle`,
//! `RenderPipeline` compatibility, and `RenderPass::execute_bundles`.

#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use std::ops::Range;

use crate::features::{SampleCounts, texture_format_features};

/// Maximum number of color attachments supported inline (matching Metal `Apple2+` / `Mac2` and
/// WebGPU core `max_color_attachments`).
pub(crate) const MAX_COLOR_ATTACHMENTS: usize = 8;

/// Stack-allocated attachment compatibility signature shared by render passes, render bundles, and
/// render pipelines so `RenderPass::begin` incurs zero heap allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PassContext {
    colors: [Option<wgpu::TextureFormat>; MAX_COLOR_ATTACHMENTS],
    color_len: u8,
    pub(crate) depth_stencil: Option<wgpu::TextureFormat>,
    pub(crate) sample_count: u32,
    pub(crate) multiview: Option<NonZeroU32>,
    pub(crate) depth_read_only: bool,
    pub(crate) stencil_read_only: bool,
}

impl Default for PassContext {
    fn default() -> Self {
        Self {
            colors: [None; MAX_COLOR_ATTACHMENTS],
            color_len: 0,
            depth_stencil: None,
            sample_count: 1,
            multiview: None,
            depth_read_only: false,
            stencil_read_only: false,
        }
    }
}

impl PassContext {
    /// Builds an inline `PassContext` from attachment formats (truncating at
    /// `MAX_COLOR_ATTACHMENTS`, which callers validate beforehand).
    pub(crate) fn new(
        color_formats: &[Option<wgpu::TextureFormat>],
        depth_stencil: Option<wgpu::TextureFormat>,
        sample_count: u32,
        multiview: Option<NonZeroU32>,
        depth_read_only: bool,
        stencil_read_only: bool,
    ) -> Self {
        let mut colors = [None; MAX_COLOR_ATTACHMENTS];
        let count = color_formats.len().min(MAX_COLOR_ATTACHMENTS);
        colors[..count].copy_from_slice(&color_formats[..count]);
        Self {
            colors,
            color_len: count as u8,
            depth_stencil,
            sample_count,
            multiview,
            depth_read_only,
            stencil_read_only,
        }
    }

    /// Returns the slice of color attachment formats (preserving `None` holes and trailing `None`s).
    pub(crate) fn color_formats(&self) -> &[Option<wgpu::TextureFormat>] {
        &self.colors[..usize::from(self.color_len)]
    }
}

fn sample_count_flag(sample_count: u32) -> Result<wgpu::TextureFormatFeatureFlags, String> {
    use wgpu::TextureFormatFeatureFlags as F;
    match sample_count {
        1 => Ok(F::empty()),
        2 => Ok(F::MULTISAMPLE_X2),
        4 => Ok(F::MULTISAMPLE_X4),
        8 => Ok(F::MULTISAMPLE_X8),
        other => Err(format!(
            "unsupported render bundle sample_count {other} (expected 1, 2, 4, or 8)"
        )),
    }
}

/// Validates `desc` against WebGPU and device rules, returning its [`PassContext`] on success.
pub(crate) fn validate_bundle_descriptor(
    desc: &wgpu::RenderBundleEncoderDescriptor<'_>,
    max_color_attachments: usize,
    max_color_attachment_bytes_per_sample: u32,
    device_features: wgpu::Features,
    samples: SampleCounts,
) -> Result<PassContext, String> {
    if desc.multiview.is_some() && !device_features.contains(wgpu::Features::MULTIVIEW) {
        return Err(
            "render bundle multiview requires Features::MULTIVIEW, which is not enabled on this Metal device"
                .into(),
        );
    }
    let msaa_flag = sample_count_flag(desc.sample_count)?;
    let limit = max_color_attachments.min(MAX_COLOR_ATTACHMENTS);
    if desc.color_formats.len() > limit {
        return Err(format!(
            "render bundle has {} color attachments, exceeding device limit {limit}",
            desc.color_formats.len()
        ));
    }

    let mut have_attachment = false;
    let mut total_bytes_per_sample: u32 = 0;

    for (i, slot) in desc.color_formats.iter().enumerate() {
        let Some(format) = *slot else { continue };
        have_attachment = true;
        if !format.has_color_aspect() {
            return Err(format!(
                "color attachment {i} format {format:?} is not a color format"
            ));
        }
        let ff = texture_format_features(format, device_features, samples);
        if !ff.allowed_usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT) {
            return Err(format!(
                "color attachment {i} format {format:?} is not renderable on this Metal device"
            ));
        }
        if !msaa_flag.is_empty() && !ff.flags.contains(msaa_flag) {
            return Err(format!(
                "color attachment {i} format {format:?} does not support sample_count {}",
                desc.sample_count
            ));
        }
        let (Some(cost), Some(align)) =
            (format.target_pixel_byte_cost(), format.target_component_alignment())
        else {
            return Err(format!(
                "color attachment {i} format {format:?} has no render target byte cost"
            ));
        };
        total_bytes_per_sample = total_bytes_per_sample
            .checked_next_multiple_of(align)
            .and_then(|aligned| aligned.checked_add(cost))
            .ok_or_else(|| "color attachment bytes per sample overflow".to_owned())?;
    }

    if total_bytes_per_sample > max_color_attachment_bytes_per_sample {
        return Err(format!(
            "render bundle color attachments use {total_bytes_per_sample} bytes per sample, exceeding device limit {max_color_attachment_bytes_per_sample}"
        ));
    }

    let (depth_stencil, depth_read_only, stencil_read_only) = match desc.depth_stencil {
        Some(ds) => {
            have_attachment = true;
            let has_depth = ds.format.has_depth_aspect();
            let has_stencil = ds.format.has_stencil_aspect();
            if !has_depth && !has_stencil {
                return Err(format!(
                    "depth-stencil format {:?} has neither depth nor stencil aspect",
                    ds.format
                ));
            }
            let ff = texture_format_features(ds.format, device_features, samples);
            if !ff.allowed_usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT) {
                return Err(format!(
                    "depth-stencil format {:?} is not supported on this Metal device",
                    ds.format
                ));
            }
            if !msaa_flag.is_empty() && !ff.flags.contains(msaa_flag) {
                return Err(format!(
                    "depth-stencil format {:?} does not support sample_count {}",
                    ds.format, desc.sample_count
                ));
            }
            (
                Some(ds.format),
                !has_depth || ds.depth_read_only,
                !has_stencil || ds.stencil_read_only,
            )
        }
        None => (None, true, true),
    };

    if !have_attachment {
        return Err("render bundle must specify at least one color or depth-stencil attachment".into());
    }

    Ok(PassContext::new(
        desc.color_formats,
        depth_stencil,
        desc.sample_count,
        desc.multiview,
        depth_read_only,
        stencil_read_only,
    ))
}

fn check_targets_compatible(
    expected_label: &str,
    expected: &PassContext,
    actual_label: &str,
    actual: &PassContext,
) -> Result<(), String> {
    if expected.color_formats() != actual.color_formats() {
        return Err(format!(
            "{actual_label} color formats {:?} do not match {expected_label} color formats {:?}",
            actual.color_formats(),
            expected.color_formats()
        ));
    }
    if expected.depth_stencil != actual.depth_stencil {
        return Err(format!(
            "{actual_label} depth-stencil format {:?} does not match {expected_label} format {:?}",
            actual.depth_stencil, expected.depth_stencil
        ));
    }
    if expected.sample_count != actual.sample_count {
        return Err(format!(
            "{actual_label} sample_count {} does not match {expected_label} sample_count {}",
            actual.sample_count, expected.sample_count
        ));
    }
    if expected.multiview != actual.multiview {
        return Err(format!(
            "{actual_label} multiview {:?} does not match {expected_label} multiview {:?}",
            actual.multiview, expected.multiview
        ));
    }
    Ok(())
}

/// Checks whether a render pipeline is compatible with a render bundle encoder's attachment context
/// and depth/stencil read-only flags.
pub(crate) fn check_pipeline_compatible(
    bundle: &PassContext,
    pipeline: &PassContext,
    writes_depth: bool,
    writes_stencil: bool,
) -> Result<(), String> {
    check_targets_compatible("render bundle", bundle, "render pipeline", pipeline)?;
    if writes_depth && bundle.depth_read_only {
        return Err("render pipeline writes depth, but render bundle depth attachment is read-only".into());
    }
    if writes_stencil && bundle.stencil_read_only {
        return Err("render pipeline writes stencil, but render bundle stencil attachment is read-only".into());
    }
    Ok(())
}

/// Checks whether a finished render bundle is compatible with the active render pass.
pub(crate) fn check_bundle_compatible(
    pass: &PassContext,
    bundle: &PassContext,
) -> Result<(), String> {
    check_targets_compatible("render pass", pass, "render bundle", bundle)?;
    if pass.depth_read_only && !bundle.depth_read_only {
        return Err("render bundle writes depth, but render pass depth attachment is read-only".into());
    }
    if pass.stencil_read_only && !bundle.stencil_read_only {
        return Err("render bundle writes stencil, but render pass stencil attachment is read-only".into());
    }
    Ok(())
}

/// Byte stride for one index element of `format`.
pub(crate) const fn index_format_stride(format: wgpu::IndexFormat) -> wgpu::BufferAddress {
    match format {
        wgpu::IndexFormat::Uint16 => 2,
        wgpu::IndexFormat::Uint32 => 4,
    }
}

/// Validates an index buffer binding and returns the number of accessible indices (`index_limit`).
pub(crate) fn validate_index_buffer(
    usage: wgpu::BufferUsages,
    format: wgpu::IndexFormat,
    offset: wgpu::BufferAddress,
    size: Option<wgpu::BufferSize>,
    buffer_size: wgpu::BufferAddress,
) -> Result<u64, String> {
    if !usage.contains(wgpu::BufferUsages::INDEX) {
        return Err("index buffer is missing BufferUsages::INDEX".into());
    }
    let stride = index_format_stride(format);
    if !offset.is_multiple_of(stride) {
        return Err(format!(
            "index buffer offset {offset} must be a multiple of {stride} bytes for {format:?}"
        ));
    }
    if offset > buffer_size {
        return Err(format!(
            "index buffer offset {offset} exceeds buffer size {buffer_size}"
        ));
    }
    let effective_size = match size {
        Some(bound) => {
            let len = bound.get();
            let end = offset.checked_add(len).ok_or_else(|| {
                format!("index buffer range offset {offset} + size {len} overflows")
            })?;
            if end > buffer_size {
                return Err(format!(
                    "index buffer range {offset}..{end} exceeds buffer size {buffer_size}"
                ));
            }
            len
        }
        None => buffer_size - offset,
    };
    if usize::try_from(offset).is_err() {
        return Err(format!("index buffer offset {offset} exceeds platform pointer width"));
    }
    Ok(effective_size / stride)
}

/// Validates an indexed draw's `indices` range against the bound index buffer's `index_limit`.
pub(crate) fn validate_indexed_draw_range(
    indices: &Range<u32>,
    index_limit: u64,
) -> Result<(), String> {
    let last = if indices.is_empty() {
        u64::from(indices.start)
    } else {
        u64::from(indices.end)
    };
    if last > index_limit {
        return Err(format!(
            "draw_indexed range {}..{} exceeds bound index buffer limit of {index_limit} indices",
            indices.start, indices.end
        ));
    }
    Ok(())
}

/// Validates a vertex buffer binding.
pub(crate) fn validate_vertex_buffer(
    usage: wgpu::BufferUsages,
    offset: wgpu::BufferAddress,
    size: Option<wgpu::BufferSize>,
    buffer_size: wgpu::BufferAddress,
) -> Result<(), String> {
    if !usage.contains(wgpu::BufferUsages::VERTEX) {
        return Err("vertex buffer is missing BufferUsages::VERTEX".into());
    }
    if !offset.is_multiple_of(wgpu::VERTEX_ALIGNMENT) {
        return Err(format!(
            "vertex buffer offset {offset} must be a multiple of {} bytes",
            wgpu::VERTEX_ALIGNMENT
        ));
    }
    if offset > buffer_size {
        return Err(format!(
            "vertex buffer offset {offset} exceeds buffer size {buffer_size}"
        ));
    }
    if let Some(bound) = size {
        let len = bound.get();
        let end = offset.checked_add(len).ok_or_else(|| {
            format!("vertex buffer range offset {offset} + size {len} overflows")
        })?;
        if end > buffer_size {
            return Err(format!(
                "vertex buffer range {offset}..{end} exceeds buffer size {buffer_size}"
            ));
        }
    }
    if usize::try_from(offset).is_err() {
        return Err(format!("vertex buffer offset {offset} exceeds platform pointer width"));
    }
    Ok(())
}

/// Validates a `set_immediates` call against WebGPU alignment and the pipeline layout's declared
/// immediate byte size.
pub(crate) fn validate_immediates(
    offset: u32,
    data_len: usize,
    layout_immediates: u32,
    max_immediate_size: u32,
) -> Result<(), String> {
    let align = wgpu::IMMEDIATE_DATA_ALIGNMENT;
    if !offset.is_multiple_of(align) {
        return Err(format!(
            "immediate offset {offset} must be a multiple of {align} bytes"
        ));
    }
    if !data_len.is_multiple_of(align as usize) {
        return Err(format!(
            "immediate data length {data_len} must be a multiple of {align} bytes"
        ));
    }
    let len_u32 = u32::try_from(data_len).map_err(|_| {
        format!("immediate data length {data_len} exceeds u32 range")
    })?;
    let end = offset.checked_add(len_u32).ok_or_else(|| {
        format!("immediate range offset {offset} + length {len_u32} overflows")
    })?;
    let cap = layout_immediates.min(max_immediate_size);
    if end > cap {
        return Err(format!(
            "immediate range {offset}..{end} exceeds pipeline immediate size {cap}"
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "bundle_check_tests.rs"]
mod tests;
