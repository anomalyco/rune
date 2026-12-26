//! Unit tests for pure-Rust Metal pass validation (`pass_check.rs`).

#![forbid(unsafe_code)]

use core::num::NonZeroU32;

use crate::types::TextureFormat;

use super::{
    MAX_COLOR_ATTACHMENTS, PassSignature, validate_compute_pipeline_device,
    validate_render_pipeline_device, validate_render_pipeline_for_pass,
};

fn sig(
    colors: &[Option<TextureFormat>],
    depth_stencil: Option<TextureFormat>,
    sample_count: u32,
    multiview: Option<NonZeroU32>,
    depth_read_only: bool,
    stencil_read_only: bool,
) -> PassSignature {
    let mut padded = [None; MAX_COLOR_ATTACHMENTS];
    let n = colors.len().min(MAX_COLOR_ATTACHMENTS);
    padded[..n].copy_from_slice(&colors[..n]);
    PassSignature {
        colors: padded,
        depth_stencil,
        sample_count,
        multiview,
        depth_read_only,
        stencil_read_only,
    }
}

#[test]
fn pipeline_device_and_pass_compatibility_checks() {
    assert!(validate_compute_pipeline_device(1, 1).is_ok());
    let err = validate_compute_pipeline_device(1, 2).unwrap_err();
    assert!(err.contains("different device"), "{err}");

    assert!(validate_render_pipeline_device(1, 1).is_ok());
    let err = validate_render_pipeline_device(1, 2).unwrap_err();
    assert!(err.contains("different device"), "{err}");

    let pass = sig(
        &[Some(TextureFormat::Bgra8UnormSrgb), None],
        Some(TextureFormat::Depth24PlusStencil8),
        4,
        NonZeroU32::new(2),
        false,
        false,
    );
    // Trailing `None` difference is compatible per WebGPU §13.2.1.
    let matching_pipe = sig(
        &[Some(TextureFormat::Bgra8UnormSrgb)],
        Some(TextureFormat::Depth24PlusStencil8),
        4,
        NonZeroU32::new(2),
        false,
        false,
    );
    assert!(validate_render_pipeline_for_pass(1, &pass, 1, &matching_pipe, true, true).is_ok());

    // Cross-device render pipeline rejected.
    let err = validate_render_pipeline_for_pass(1, &pass, 2, &matching_pipe, true, true).unwrap_err();
    assert!(err.contains("different device"), "{err}");

    // Color format mismatch, missing/extra color slot, and shifted hole rejected.
    let wrong_color = sig(&[Some(TextureFormat::Rgba8Unorm)], pass.depth_stencil, 4, pass.multiview, false, false);
    let err = validate_render_pipeline_for_pass(1, &pass, 1, &wrong_color, false, false).unwrap_err();
    assert!(err.contains("color attachment 0"), "{err}");

    let no_color = sig(&[], pass.depth_stencil, 4, pass.multiview, false, false);
    assert!(validate_render_pipeline_for_pass(1, &pass, 1, &no_color, false, false).is_err());

    let extra_color = sig(
        &[Some(TextureFormat::Bgra8UnormSrgb), Some(TextureFormat::Rgba8Unorm)],
        pass.depth_stencil,
        4,
        pass.multiview,
        false,
        false,
    );
    let err = validate_render_pipeline_for_pass(1, &pass, 1, &extra_color, false, false).unwrap_err();
    assert!(err.contains("color attachment 1"), "{err}");

    let shifted_hole = sig(&[None, Some(TextureFormat::Bgra8UnormSrgb)], pass.depth_stencil, 4, pass.multiview, false, false);
    assert!(validate_render_pipeline_for_pass(1, &pass, 1, &shifted_hole, false, false).is_err());

    // Depth-stencil format mismatch / presence mismatch rejected.
    let wrong_ds = sig(&[Some(TextureFormat::Bgra8UnormSrgb)], Some(TextureFormat::Depth32Float), 4, pass.multiview, false, false);
    let err = validate_render_pipeline_for_pass(1, &pass, 1, &wrong_ds, false, false).unwrap_err();
    assert!(err.contains("depth-stencil format"), "{err}");

    let no_ds = sig(&[Some(TextureFormat::Bgra8UnormSrgb)], None, 4, pass.multiview, false, false);
    assert!(validate_render_pipeline_for_pass(1, &pass, 1, &no_ds, false, false).is_err());

    // Sample count mismatch rejected.
    let wrong_samples = sig(&[Some(TextureFormat::Bgra8UnormSrgb)], pass.depth_stencil, 1, pass.multiview, false, false);
    let err = validate_render_pipeline_for_pass(1, &pass, 1, &wrong_samples, false, false).unwrap_err();
    assert!(err.contains("sample_count"), "{err}");

    // Multiview mismatch rejected.
    let wrong_mv = sig(&[Some(TextureFormat::Bgra8UnormSrgb)], pass.depth_stencil, 4, None, false, false);
    let err = validate_render_pipeline_for_pass(1, &pass, 1, &wrong_mv, false, false).unwrap_err();
    assert!(err.contains("multiview"), "{err}");

    // Read-only depth/stencil enforcement.
    let ro_depth_pass = sig(&[Some(TextureFormat::Bgra8UnormSrgb)], Some(TextureFormat::Depth24PlusStencil8), 1, None, true, false);
    let ds_pipe = sig(&[Some(TextureFormat::Bgra8UnormSrgb)], Some(TextureFormat::Depth24PlusStencil8), 1, None, false, false);
    let err = validate_render_pipeline_for_pass(1, &ro_depth_pass, 1, &ds_pipe, true, false).unwrap_err();
    assert!(err.contains("writes depth"), "{err}");
    assert!(validate_render_pipeline_for_pass(1, &ro_depth_pass, 1, &ds_pipe, false, true).is_ok());

    let ro_stencil_pass = sig(&[Some(TextureFormat::Bgra8UnormSrgb)], Some(TextureFormat::Depth24PlusStencil8), 1, None, false, true);
    let err = validate_render_pipeline_for_pass(1, &ro_stencil_pass, 1, &ds_pipe, false, true).unwrap_err();
    assert!(err.contains("writes stencil"), "{err}");
    assert!(validate_render_pipeline_for_pass(1, &ro_stencil_pass, 1, &ds_pipe, true, false).is_ok());
}
