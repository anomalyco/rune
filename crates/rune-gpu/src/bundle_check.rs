//! Cross-platform WebGPU validation helpers for `RenderBundleEncoder`, `RenderBundle`,
//! `RenderPipeline` compatibility, and `RenderPass::execute_bundles`.

#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use std::ops::Range;

use crate::features::{SampleCounts, texture_format_features};

/// `Ok(())` when `ok` holds, otherwise `Err(err())`: the message is only built on failure.
#[inline]
fn check(ok: bool, err: impl FnOnce() -> String) -> Result<(), String> {
    if ok { Ok(()) } else { Err(fail(err)) }
}

/// Runs the message builder of a failed [`check`] out of line so validation stays spill-free.
#[cold]
#[inline(never)]
fn fail(err: impl FnOnce() -> String) -> String {
    err()
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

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
        Self::new(&[], None, 1, None, false, false)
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
        other => Err(invalid(format_args!(
            "unsupported render bundle sample_count {other} (expected 1, 2, 4, or 8)"
        ))),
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
    let multiview_ok =
        desc.multiview.is_none() || device_features.contains(wgpu::Features::MULTIVIEW);
    check(multiview_ok, || {
        "render bundle multiview requires Features::MULTIVIEW, which is not enabled on this Metal device".into()
    })?;
    let msaa_flag = sample_count_flag(desc.sample_count)?;
    let count = desc.color_formats.len();
    let limit = max_color_attachments.min(MAX_COLOR_ATTACHMENTS);
    check(count <= limit, || {
        format!("render bundle has {count} color attachments, exceeding device limit {limit}")
    })?;
    // Checks a color or depth-stencil `format` renders at `sample_count`, naming it by `at`.
    let sample_count = desc.sample_count;
    let renderable = |format, at: &dyn Fn(&str) -> String, why: &str| -> Result<(), String> {
        let ff = texture_format_features(format, device_features, samples);
        let (usages, flags) = (ff.allowed_usages, ff.flags);
        let renders = usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT);
        check(renders, || at(why))?;
        let msaa_ok = msaa_flag.is_empty() || flags.contains(msaa_flag);
        check(msaa_ok, || {
            at(&format!("does not support sample_count {sample_count}"))
        })
    };

    let mut have_attachment = false;
    let mut total_bytes_per_sample: u32 = 0;

    for (i, slot) in desc.color_formats.iter().enumerate() {
        let Some(format) = *slot else { continue };
        have_attachment = true;
        let at = |what: &str| format!("color attachment {i} format {format:?} {what}");
        check(format.has_color_aspect(), || at("is not a color format"))?;
        renderable(format, &at, "is not renderable on this Metal device")?;
        let cost = format.target_pixel_byte_cost();
        let (Some(cost), Some(align)) = (cost, format.target_component_alignment()) else {
            return Err(at("has no render target byte cost"));
        };
        total_bytes_per_sample = total_bytes_per_sample
            .checked_next_multiple_of(align)
            .and_then(|aligned| aligned.checked_add(cost))
            .ok_or_else(|| "color attachment bytes per sample overflow".to_owned())?;
    }

    let max_bytes = max_color_attachment_bytes_per_sample;
    check(total_bytes_per_sample <= max_bytes, || {
        format!(
            "render bundle color attachments use {total_bytes_per_sample} bytes per sample, exceeding device limit {max_bytes}"
        )
    })?;

    let (depth_stencil, depth_read_only, stencil_read_only) = match desc.depth_stencil {
        Some(ds) => {
            have_attachment = true;
            let (has_depth, has_stencil) =
                (ds.format.has_depth_aspect(), ds.format.has_stencil_aspect());
            let at = |what: &str| format!("depth-stencil format {:?} {what}", ds.format);
            check(has_depth || has_stencil, || {
                at("has neither depth nor stencil aspect")
            })?;
            renderable(ds.format, &at, "is not supported on this Metal device")?;
            let depth_read_only = !has_depth || ds.depth_read_only;
            let stencil_read_only = !has_stencil || ds.stencil_read_only;
            (Some(ds.format), depth_read_only, stencil_read_only)
        }
        None => (None, true, true),
    };

    check(have_attachment, || {
        "render bundle must specify at least one color or depth-stencil attachment".into()
    })?;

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
    let (a, e) = (actual, expected);
    check(e.color_formats() == a.color_formats(), || {
        format!(
            "{actual_label} color formats {:?} do not match {expected_label} color formats {:?}",
            a.color_formats(),
            e.color_formats()
        )
    })?;
    let (a_ds, e_ds) = (a.depth_stencil, e.depth_stencil);
    check(e_ds == a_ds, || {
        format!(
            "{actual_label} depth-stencil format {a_ds:?} does not match {expected_label} format {e_ds:?}"
        )
    })?;
    let (a_sc, e_sc) = (a.sample_count, e.sample_count);
    check(e_sc == a_sc, || {
        format!(
            "{actual_label} sample_count {a_sc} does not match {expected_label} sample_count {e_sc}"
        )
    })?;
    let (a_mv, e_mv) = (a.multiview, e.multiview);
    check(e_mv == a_mv, || {
        format!(
            "{actual_label} multiview {a_mv:?} does not match {expected_label} multiview {e_mv:?}"
        )
    })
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
    check(!(writes_depth && bundle.depth_read_only), || {
        "render pipeline writes depth, but render bundle depth attachment is read-only".into()
    })?;
    check(!(writes_stencil && bundle.stencil_read_only), || {
        "render pipeline writes stencil, but render bundle stencil attachment is read-only".into()
    })
}

/// Checks whether a finished render bundle is compatible with the active render pass.
pub(crate) fn check_bundle_compatible(
    pass: &PassContext,
    bundle: &PassContext,
) -> Result<(), String> {
    check_targets_compatible("render pass", pass, "render bundle", bundle)?;
    check(!(pass.depth_read_only && !bundle.depth_read_only), || {
        "render bundle writes depth, but render pass depth attachment is read-only".into()
    })?;
    check(
        !(pass.stencil_read_only && !bundle.stencil_read_only),
        || "render bundle writes stencil, but render pass stencil attachment is read-only".into(),
    )
}

/// Checks a buffer binding's `offset` and optional `size` against `buffer_size` (and the platform
/// pointer width) for a `kind` (`"index"` or `"vertex"`) buffer, returning the bound byte length.
fn check_buffer_range(
    kind: &str,
    offset: wgpu::BufferAddress,
    size: Option<wgpu::BufferSize>,
    buffer_size: wgpu::BufferAddress,
) -> Result<wgpu::BufferAddress, String> {
    check(offset <= buffer_size, || {
        format!("{kind} buffer offset {offset} exceeds buffer size {buffer_size}")
    })?;
    let len = match size {
        Some(bound) => {
            let len = bound.get();
            let end = offset.checked_add(len).ok_or_else(|| {
                format!("{kind} buffer range offset {offset} + size {len} overflows")
            })?;
            check(end <= buffer_size, || {
                format!("{kind} buffer range {offset}..{end} exceeds buffer size {buffer_size}")
            })?;
            len
        }
        None => buffer_size - offset,
    };
    check(usize::try_from(offset).is_ok(), || {
        format!("{kind} buffer offset {offset} exceeds platform pointer width")
    })?;
    Ok(len)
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
    check(usage.contains(wgpu::BufferUsages::INDEX), || {
        "index buffer is missing BufferUsages::INDEX".into()
    })?;
    let stride = index_format_stride(format);
    check(offset.is_multiple_of(stride), || {
        format!("index buffer offset {offset} must be a multiple of {stride} bytes for {format:?}")
    })?;
    Ok(check_buffer_range("index", offset, size, buffer_size)? / stride)
}

/// Validates an indexed draw's `indices` range against the bound index buffer's `index_limit`.
pub(crate) fn validate_indexed_draw_range(
    indices: &Range<u32>,
    index_limit: u64,
) -> Result<(), String> {
    let Range { start, end } = indices;
    // An empty range (`start >= end`) checks `start`, any other its `end`.
    let last = u64::from(indices.start.max(indices.end));
    check(last <= index_limit, || {
        format!(
            "draw_indexed range {start}..{end} exceeds bound index buffer limit of {index_limit} indices"
        )
    })
}

/// Validates a vertex buffer binding.
pub(crate) fn validate_vertex_buffer(
    usage: wgpu::BufferUsages,
    offset: wgpu::BufferAddress,
    size: Option<wgpu::BufferSize>,
    buffer_size: wgpu::BufferAddress,
) -> Result<(), String> {
    check(usage.contains(wgpu::BufferUsages::VERTEX), || {
        "vertex buffer is missing BufferUsages::VERTEX".into()
    })?;
    let align = wgpu::VERTEX_ALIGNMENT;
    check(offset.is_multiple_of(align), || {
        format!("vertex buffer offset {offset} must be a multiple of {align} bytes")
    })?;
    check_buffer_range("vertex", offset, size, buffer_size).map(|_| ())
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
    check(offset.is_multiple_of(align), || {
        format!("immediate offset {offset} must be a multiple of {align} bytes")
    })?;
    check(data_len.is_multiple_of(align as usize), || {
        format!("immediate data length {data_len} must be a multiple of {align} bytes")
    })?;
    let len_u32 = u32::try_from(data_len)
        .map_err(|_| invalid(format_args!("immediate data length {data_len} exceeds u32 range")))?;
    let end = offset
        .checked_add(len_u32)
        .ok_or_else(|| invalid(format_args!("immediate range offset {offset} + length {len_u32} overflows")))?;
    let cap = layout_immediates.min(max_immediate_size);
    check(end <= cap, || {
        format!("immediate range {offset}..{end} exceeds pipeline immediate size {cap}")
    })
}

#[cfg(test)]
#[path = "bundle_check_tests.rs"]
mod tests;
