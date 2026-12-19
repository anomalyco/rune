//! Render-bundle descriptor validation and render-pass attachment compatibility checks.

#![forbid(unsafe_code)]

use core::num::NonZeroU32;

use crate::types::{DeviceKey, Features, Limits, TextureFormat};

use super::RenderBundleEncoderDescriptor;

/// Maximum number of color attachments tracked inline (matching WebGPU core and Metal).
pub(crate) const MAX_COLOR_ATTACHMENTS: usize = 8;

/// Stack-allocated attachment compatibility signature shared by render bundles and render passes
/// so beginning a render pass incurs zero heap allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PassContext {
    colors: [Option<TextureFormat>; MAX_COLOR_ATTACHMENTS],
    color_len: u8,
    pub(crate) depth_stencil: Option<TextureFormat>,
    pub(crate) sample_count: u32,
    pub(crate) multiview: Option<NonZeroU32>,
    pub(crate) depth_read_only: bool,
    pub(crate) stencil_read_only: bool,
}

impl Default for PassContext {
    fn default() -> Self {
        Self::new(&[], None, 1, None, true, true)
    }
}

impl PassContext {
    /// Builds an inline [`PassContext`] from attachment formats (truncating at
    /// [`MAX_COLOR_ATTACHMENTS`]).
    pub(crate) fn new(
        color_formats: &[Option<TextureFormat>],
        depth_stencil: Option<TextureFormat>,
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

    /// Builds a [`PassContext`] from a render pass's attachment `(format, sample_count)` entries
    /// and depth-stencil `(format, sample_count, has_depth_ops, has_stencil_ops)`.
    pub(crate) fn from_attachments(
        color_len: usize,
        colors: impl IntoIterator<Item = Option<(TextureFormat, u32)>>,
        depth_stencil: Option<(TextureFormat, u32, bool, bool)>,
        multiview: Option<NonZeroU32>,
    ) -> Self {
        let mut fmts = [None; MAX_COLOR_ATTACHMENTS];
        let mut samples = None;
        for (dst, src) in fmts.iter_mut().zip(colors) {
            if let Some((fmt, sc)) = src {
                *dst = Some(fmt);
                samples.get_or_insert(sc.max(1));
            }
        }
        let (ds_fmt, depth_ro, stencil_ro) = match depth_stencil {
            Some((fmt, sc, has_depth_ops, has_stencil_ops)) => {
                samples.get_or_insert(sc.max(1));
                (
                    Some(fmt),
                    !fmt.has_depth_aspect() || !has_depth_ops,
                    !fmt.has_stencil_aspect() || !has_stencil_ops,
                )
            }
            None => (None, true, true),
        };
        Self::new(
            &fmts[..color_len.min(MAX_COLOR_ATTACHMENTS)],
            ds_fmt,
            samples.unwrap_or(1),
            multiview,
            depth_ro,
            stencil_ro,
        )
    }

    /// Returns color attachment formats, preserving `None` holes and trailing `None` entries.
    pub(crate) fn color_formats(&self) -> &[Option<TextureFormat>] {
        &self.colors[..usize::from(self.color_len)]
    }
}

pub(super) fn validate_encoder_descriptor(
    desc: &RenderBundleEncoderDescriptor<'_>,
    features: Features,
    limits: &Limits,
) -> Result<PassContext, String> {
    if desc.multiview.is_some() && !features.contains(Features::MULTIVIEW) {
        return Err("render bundle multiview requires Features::MULTIVIEW".into());
    }
    if !matches!(desc.sample_count, 1 | 2 | 4 | 8) {
        return Err(format!(
            "unsupported render bundle sample_count {} (expected 1, 2, 4, or 8)",
            desc.sample_count
        ));
    }
    let max_colors = usize::try_from(limits.max_color_attachments)
        .unwrap_or(MAX_COLOR_ATTACHMENTS)
        .min(MAX_COLOR_ATTACHMENTS);
    if desc.color_formats.len() > max_colors {
        return Err(format!(
            "render bundle has {} color attachments, exceeding device limit {max_colors}",
            desc.color_formats.len()
        ));
    }
    let mut have_attachment = false;
    for (index, slot) in desc.color_formats.iter().enumerate() {
        let Some(format) = *slot else { continue };
        have_attachment = true;
        if !format.has_color_aspect() {
            return Err(format!(
                "color attachment {index} format {format:?} is not a color format"
            ));
        }
    }
    let (depth_stencil, depth_read_only, stencil_read_only) = match desc.depth_stencil {
        Some(ds) => {
            have_attachment = true;
            let (has_depth, has_stencil) =
                (ds.format.has_depth_aspect(), ds.format.has_stencil_aspect());
            if !has_depth && !has_stencil {
                return Err(format!(
                    "depth-stencil format {:?} has neither depth nor stencil aspect",
                    ds.format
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
        return Err(
            "render bundle must specify at least one color or depth-stencil attachment".into(),
        );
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

/// Validates device ownership and attachment compatibility of `bundle` against `pass`.
pub(super) fn check_bundle_target(
    pass_device: DeviceKey,
    pass: &PassContext,
    bundle_device: DeviceKey,
    bundle: &PassContext,
) -> Result<(), String> {
    if pass_device != bundle_device {
        return Err("render bundle belongs to a different device".into());
    }
    if pass.color_formats() != bundle.color_formats() {
        return Err(format!(
            "render bundle color formats {:?} do not match render pass color formats {:?}",
            bundle.color_formats(),
            pass.color_formats()
        ));
    }
    if pass.depth_stencil != bundle.depth_stencil {
        return Err(format!(
            "render bundle depth-stencil format {:?} does not match render pass format {:?}",
            bundle.depth_stencil, pass.depth_stencil
        ));
    }
    if pass.sample_count != bundle.sample_count {
        return Err(format!(
            "render bundle sample_count {} does not match render pass sample_count {}",
            bundle.sample_count, pass.sample_count
        ));
    }
    if pass.multiview != bundle.multiview {
        return Err(format!(
            "render bundle multiview {:?} does not match render pass multiview {:?}",
            bundle.multiview, pass.multiview
        ));
    }
    if pass.depth_stencil.is_some() {
        if pass.depth_read_only && !bundle.depth_read_only {
            return Err(
                "render bundle writes depth, but render pass depth attachment is read-only".into(),
            );
        }
        if pass.stencil_read_only && !bundle.stencil_read_only {
            return Err(
                "render bundle writes stencil, but render pass stencil attachment is read-only"
                    .into(),
            );
        }
    }
    Ok(())
}
