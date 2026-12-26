//! Unit tests for pure-Rust Metal pass validation (`pass_check.rs`).

#![forbid(unsafe_code)]

use core::num::NonZeroU32;

use crate::types::TextureFormat;

use super::{
    DynamicBufferBinding, MAX_COLOR_ATTACHMENTS, MIN_METAL_BUFFER_OFFSET_ALIGNMENT, PassSignature,
    checked_buffer_bind_offset, validate_bind_group_for_pass, validate_buffer_binding,
    validate_compute_pipeline_device, validate_dynamic_offsets, validate_render_pipeline_device,
    validate_render_pipeline_for_pass, validate_unbind_dynamic_offsets,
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
fn dynamic_offsets_validate_count_alignment_bounds_and_overflow() {
    assert_eq!(MIN_METAL_BUFFER_OFFSET_ALIGNMENT, 256);

    let uniform = DynamicBufferBinding {
        binding: 0,
        is_storage: false,
        base_offset: 0,
        bound_size: 64,
        buffer_size: 512,
    };
    let storage = DynamicBufferBinding {
        binding: 1,
        is_storage: true,
        base_offset: 256,
        bound_size: 128,
        buffer_size: 1024,
    };

    // Buffer binding creation-time checks: alignment, offset < buffer_size, non-zero size, range, min_binding_size.
    assert_eq!(validate_buffer_binding("bg", 0, false, 0, None, 512, Some(64), 256, 256), Ok(512));
    assert_eq!(validate_buffer_binding("bg", 0, false, 256, Some(64), 512, Some(64), 256, 256), Ok(64));
    assert_eq!(validate_buffer_binding("bg", 1, true, 512, None, 1024, None, 256, 512), Ok(512));
    assert!(validate_buffer_binding("bg", 0, false, 128, Some(64), 512, None, 256, 256).is_err());
    assert!(validate_buffer_binding("bg", 1, true, 256, Some(64), 512, None, 256, 512).is_err());
    assert!(validate_buffer_binding("bg", 0, false, 256, None, 256, None, 256, 256).is_err());
    assert!(validate_buffer_binding("bg", 0, false, 0, None, 0, None, 256, 256).is_err());
    assert!(validate_buffer_binding("bg", 0, false, 0, Some(0), 256, None, 256, 256).is_err());
    assert!(validate_buffer_binding("bg", 0, false, 256, Some(257), 512, None, 256, 256).is_err());
    assert!(validate_buffer_binding("bg", 0, false, u64::MAX - 255, Some(512), u64::MAX, None, 256, 256).is_err());
    let err = validate_buffer_binding("bg", 0, false, 0, Some(32), 256, Some(64), 256, 256).unwrap_err();
    assert!(err.contains("min_binding_size"), "{err}");

    // Valid offsets at start and exact upper bound.
    assert!(validate_dynamic_offsets(&[], &[], 256, 256).is_ok());
    assert!(validate_dynamic_offsets(&[uniform], &[0], 256, 256).is_ok());
    assert!(validate_dynamic_offsets(&[uniform], &[256], 256, 256).is_ok());
    assert!(validate_dynamic_offsets(&[uniform, storage], &[256, 512], 256, 256).is_ok());

    // Exact buffer end (`256 + 64 == 320` on 320-byte buffer) succeeds; +1 fails.
    let exact = DynamicBufferBinding { buffer_size: 320, ..uniform };
    assert!(validate_dynamic_offsets(&[exact], &[256], 256, 256).is_ok());
    let one_short = DynamicBufferBinding { buffer_size: 319, ..uniform };
    let err = validate_dynamic_offsets(&[one_short], &[256], 256, 256).unwrap_err();
    assert!(err.contains("exceeds buffer size"), "{err}");

    // Count mismatch (too few / too many, matching issue #12210 repro `[0xFFFF_FFF1, 123]`).
    let err = validate_dynamic_offsets(&[uniform], &[], 256, 256).unwrap_err();
    assert!(err.contains("expects 1 dynamic offsets, got 0"), "{err}");
    let err = validate_dynamic_offsets(&[uniform], &[0xFFFF_FFF1, 123], 256, 256).unwrap_err();
    assert!(err.contains("expects 1 dynamic offsets, got 2"), "{err}");
    assert!(validate_unbind_dynamic_offsets(&[]).is_ok());
    assert!(validate_unbind_dynamic_offsets(&[0]).is_err());

    // Unaligned dynamic offset (including issue #12210 `0xFFFF_FFF1`).
    let err = validate_dynamic_offsets(&[uniform], &[0xFFFF_FFF1], 256, 256).unwrap_err();
    assert!(err.contains("not a multiple of 256"), "{err}");
    assert!(validate_dynamic_offsets(&[uniform], &[128], 256, 256).is_err());

    // Respects stricter per-device uniform vs storage alignment limits independently.
    assert!(validate_dynamic_offsets(&[uniform], &[256], 512, 256).is_err());
    assert!(validate_dynamic_offsets(&[storage], &[256], 256, 512).is_err());
    assert!(validate_dynamic_offsets(&[storage], &[512], 256, 512).is_err()); // base 256 + 512 = 768 !% 512
    let aligned_storage = DynamicBufferBinding { base_offset: 512, buffer_size: 2048, ..storage };
    assert!(validate_dynamic_offsets(&[aligned_storage], &[512], 256, 512).is_ok());

    // Aligned but OOB and arithmetic overflow.
    let err = validate_dynamic_offsets(&[uniform], &[512], 256, 256).unwrap_err();
    assert!(err.contains("exceeds buffer size"), "{err}");
    let err = validate_dynamic_offsets(&[uniform], &[0xFFFF_FF00], 256, 256).unwrap_err();
    assert!(err.contains("exceeds buffer size"), "{err}");
    let overflow_base = DynamicBufferBinding { base_offset: u64::MAX - 255, ..uniform };
    assert!(validate_dynamic_offsets(&[overflow_base], &[256], 256, 256).is_err());
    let overflow_end = DynamicBufferBinding { bound_size: u64::MAX, buffer_size: u64::MAX, ..uniform };
    assert!(validate_dynamic_offsets(&[overflow_end], &[256], 256, 256).is_err());
}

#[test]
fn checked_buffer_bind_offset_guards_apply_and_flush() {
    assert_eq!(checked_buffer_bind_offset(0, 256, 64, 512), Some(256));
    assert_eq!(checked_buffer_bind_offset(128, 256, 128, 512), Some(384));
    assert_eq!(checked_buffer_bind_offset(0, 0, 0, 0), Some(0));
    assert_eq!(checked_buffer_bind_offset(0, 256, 257, 512), None);
    assert_eq!(checked_buffer_bind_offset(0, 0xFFFF_FFF1, 64, 256), None);
    assert_eq!(checked_buffer_bind_offset(u64::MAX, 256, 0, u64::MAX), None);
    assert_eq!(checked_buffer_bind_offset(256, 0, u64::MAX, u64::MAX), None);
}

#[test]
fn bind_group_for_pass_rejects_cross_device_and_skips_duplicate_errors_on_same_device_invalid() {
    let uniform = DynamicBufferBinding {
        binding: 0,
        is_storage: false,
        base_offset: 0,
        bound_size: 64,
        buffer_size: 256,
    };

    // Valid same-device group succeeds.
    assert!(validate_bind_group_for_pass(1, 1, false, &[uniform], &[0], 256, 256).is_ok());

    // Cross-device bind group fails even if valid or already invalid on its owning device.
    let err = validate_bind_group_for_pass(1, 2, false, &[uniform], &[0], 256, 256).unwrap_err();
    assert!(err.contains("different device"), "{err}");
    let err = validate_bind_group_for_pass(1, 2, true, &[], &[1, 2], 256, 256).unwrap_err();
    assert!(err.contains("different device"), "{err}");

    // Same-device invalid bind group skips redundant dynamic-offset errors.
    assert!(validate_bind_group_for_pass(1, 1, true, &[], &[0xFFFF_FFF1, 123], 256, 256).is_ok());

    // Same-device valid bind group enforces dynamic offsets.
    assert!(validate_bind_group_for_pass(1, 1, false, &[uniform], &[0xFFFF_FFF1, 123], 256, 256).is_err());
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
