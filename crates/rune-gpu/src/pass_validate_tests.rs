//! Pure-Rust unit tests for Metal render-pass scissor and viewport validation.

#![forbid(unsafe_code)]

use crate::types::{Extent3d, TextureDimension};

use super::{merge_attachment_extent, validate_scissor_rect, validate_viewport};

#[test]
fn merge_attachment_extent_tracks_color_depth_and_mip_extents() {
    let mut extent = None;
    merge_attachment_extent(&mut extent, (64, 64));
    assert_eq!(extent, Some((64, 64)));

    // Equal depth/stencil or secondary color attachment keeps the common extent.
    merge_attachment_extent(&mut extent, (64, 64));
    assert_eq!(extent, Some((64, 64)));

    // Mismatched attachment narrows to the componentwise minimum so scissor rects stay safe.
    merge_attachment_extent(&mut extent, (32, 96));
    assert_eq!(extent, Some((32, 64)));

    // Mip-level view extent calculation matches Metal's mip dimensions.
    let base = Extent3d { width: 64, height: 32, depth_or_array_layers: 1 };
    let mip2 = base.mip_level_size(2, TextureDimension::D2);
    let mut mip_extent = None;
    merge_attachment_extent(&mut mip_extent, (mip2.width, mip2.height));
    assert_eq!(mip_extent, Some((16, 8)));
}

#[test]
fn validate_scissor_rect_enforces_attachment_bounds_and_overflow() {
    // Full render target, interior sub-rect, and zero-sized edge rects are valid.
    assert_eq!(validate_scissor_rect(0, 0, 64, 64, (64, 64)), Ok(()));
    assert_eq!(validate_scissor_rect(32, 32, 32, 32, (64, 64)), Ok(()));
    assert_eq!(validate_scissor_rect(0, 0, 0, 0, (64, 64)), Ok(()));
    assert_eq!(validate_scissor_rect(64, 64, 0, 0, (64, 64)), Ok(()));
    assert_eq!(validate_scissor_rect(0, 0, 0, 0, (0, 0)), Ok(()));

    // Exact repro from #12174: (32, 32, 64, 64) on a 64x64 target exceeds both axes.
    let repro = validate_scissor_rect(32, 32, 64, 64, (64, 64)).unwrap_err();
    assert!(repro.contains("set_scissor_rect") && repro.contains("64x64"), "{repro}");

    // Single-axis out-of-bounds rejections (width, height, x, y).
    assert!(validate_scissor_rect(0, 0, 65, 64, (64, 64)).is_err());
    assert!(validate_scissor_rect(0, 0, 64, 65, (64, 64)).is_err());
    assert!(validate_scissor_rect(1, 0, 64, 64, (64, 64)).is_err());
    assert!(validate_scissor_rect(0, 1, 64, 64, (64, 64)).is_err());
    assert!(validate_scissor_rect(65, 0, 0, 0, (64, 64)).is_err());
    assert!(validate_scissor_rect(0, 65, 0, 0, (64, 64)).is_err());
    assert!(validate_scissor_rect(0, 0, 1, 1, (0, 0)).is_err());

    // u32 addition overflow must be rejected even against a u32::MAX target extent.
    assert!(validate_scissor_rect(u32::MAX, 0, 1, 1, (64, 64)).is_err());
    assert!(validate_scissor_rect(0, u32::MAX, 1, 1, (64, 64)).is_err());
    assert!(validate_scissor_rect(u32::MAX, 0, 1, 0, (u32::MAX, u32::MAX)).is_err());
    assert!(validate_scissor_rect(0, 1, 0, u32::MAX, (u32::MAX, u32::MAX)).is_err());
}

#[test]
fn validate_viewport_accepts_valid_and_negative_origin_and_rejects_invalid() {
    // Standard viewports, zero-sized viewports, equal depth bounds, and negative origins.
    assert_eq!(validate_viewport(0.0, 0.0, 64.0, 64.0, 0.0, 1.0), Ok(()));
    assert_eq!(validate_viewport(8.0, 14.0, 24.0, 16.0, 0.25, 0.75), Ok(()));
    assert_eq!(validate_viewport(-12.0, -20.0, 128.0, 96.0, 0.0, 1.0), Ok(()));
    assert_eq!(validate_viewport(0.0, 0.0, 0.0, 0.0, 0.0, 1.0), Ok(()));
    assert_eq!(validate_viewport(-0.0, -0.0, -0.0, 16.0, 0.0, 0.0), Ok(()));
    assert_eq!(validate_viewport(0.0, 0.0, 16.0, 16.0, 0.5, 0.5), Ok(()));
    assert_eq!(validate_viewport(0.0, 0.0, 16.0, 16.0, 1.0, 1.0), Ok(()));

    // Negative dimensions rejected.
    let neg_w = validate_viewport(0.0, 0.0, -1.0, 16.0, 0.0, 1.0).unwrap_err();
    assert!(neg_w.contains("set_viewport") && neg_w.contains("non-negative"), "{neg_w}");
    assert!(validate_viewport(0.0, 0.0, 16.0, -0.001, 0.0, 1.0).is_err());

    // Out-of-range or inverted depth bounds rejected.
    let depth_err = validate_viewport(0.0, 0.0, 16.0, 16.0, 0.8, 0.2).unwrap_err();
    assert!(depth_err.contains("set_viewport") && depth_err.contains("depth"), "{depth_err}");
    assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, -0.1, 1.0).is_err());
    assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, 0.0, 1.1).is_err());
    assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, -1.0, -0.5).is_err());
    assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, 1.5, 2.0).is_err());

    // Non-finite values rejected in every parameter slot.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(validate_viewport(bad, 0.0, 16.0, 16.0, 0.0, 1.0).is_err());
        assert!(validate_viewport(0.0, bad, 16.0, 16.0, 0.0, 1.0).is_err());
        assert!(validate_viewport(0.0, 0.0, bad, 16.0, 0.0, 1.0).is_err());
        assert!(validate_viewport(0.0, 0.0, 16.0, bad, 0.0, 1.0).is_err());
        assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, bad, 1.0).is_err());
        assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, 0.0, bad).is_err());
    }
}
