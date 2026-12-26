//! Unit tests for pure-Rust WebGPU/Metal render-pass attachment validation (#12208).

#![forbid(unsafe_code)]

use core::num::NonZeroU32;

use crate::CompactWideColorFormat;
use crate::types::{
    Extent3d, Features, LoadOp, Operations, StoreOp, TextureAspect, TextureFormat, TextureUsages,
    TextureViewDimension,
};

use super::{
    AttachmentViewInfo, ColorAttachmentCheck, DepthStencilAttachmentCheck, RenderPassLimits,
    is_color_renderable, validate_render_pass_attachments,
};

fn default_limits() -> RenderPassLimits {
    RenderPassLimits {
        max_color_attachments: 8,
        max_color_attachment_bytes_per_sample: 32,
        device_features: Features::DEPTH32FLOAT_STENCIL8,
    }
}

fn view_2d(format: TextureFormat, width: u32, height: u32, sample_count: u32) -> AttachmentViewInfo {
    AttachmentViewInfo {
        format,
        aspect: TextureAspect::All,
        dimension: TextureViewDimension::D2,
        sample_count,
        usage: TextureUsages::RENDER_ATTACHMENT,
        mip_level_count: 1,
        array_layer_count: 1,
        mip_extent: Extent3d { width, height, depth_or_array_layers: 1 },
        same_device: true,
        compact_format: None,
        parent_is_combined_depth_stencil: format.is_combined_depth_stencil_format(),
    }
}

fn view_3d(format: TextureFormat, width: u32, height: u32, depth: u32) -> AttachmentViewInfo {
    AttachmentViewInfo {
        format,
        aspect: TextureAspect::All,
        dimension: TextureViewDimension::D3,
        sample_count: 1,
        usage: TextureUsages::RENDER_ATTACHMENT,
        mip_level_count: 1,
        array_layer_count: 1,
        mip_extent: Extent3d { width, height, depth_or_array_layers: depth },
        same_device: true,
        compact_format: None,
        parent_is_combined_depth_stencil: format.is_combined_depth_stencil_format(),
    }
}

fn color_2d(view: AttachmentViewInfo) -> Option<ColorAttachmentCheck> {
    Some(ColorAttachmentCheck { view, depth_slice: None, resolve_target: None })
}

fn depth_ops(load: LoadOp<f32>) -> Option<Operations<f32>> {
    Some(Operations { load, store: StoreOp::Store })
}

fn stencil_ops(load: LoadOp<u32>) -> Option<Operations<u32>> {
    Some(Operations { load, store: StoreOp::Store })
}

fn assert_err_contains(res: Result<(), String>, needle: &str, ctx: &str) {
    let err = res.expect_err(&format!("{ctx}: expected validation error containing {needle:?}"));
    assert!(err.contains(needle), "{ctx}: expected {needle:?} in {err:?}");
}

#[test]
fn accepts_valid_color_msaa_3d_and_depth_stencil_passes() {
    let limits = default_limits();

    // Standard single 2D color attachment.
    let c = view_2d(TextureFormat::Rgba8Unorm, 64, 32, 1);
    assert!(validate_render_pass_attachments(Some("basic"), limits, &[color_2d(c)], None, None).is_ok());

    // Sparse color slots + matching depth-stencil attachment.
    let ds = DepthStencilAttachmentCheck {
        view: view_2d(TextureFormat::Depth32FloatStencil8, 64, 32, 1),
        depth_ops: depth_ops(LoadOp::Clear(1.0)),
        stencil_ops: stencil_ops(LoadOp::Clear(0)),
    };
    assert!(validate_render_pass_attachments(None, limits, &[None, color_2d(c)], Some(ds), None).is_ok());

    // Depth-only pass with read-only ops (None).
    let ds_only = DepthStencilAttachmentCheck {
        view: view_2d(TextureFormat::Depth32Float, 16, 16, 1),
        depth_ops: None,
        stencil_ops: None,
    };
    assert!(validate_render_pass_attachments(None, limits, &[], Some(ds_only), None).is_ok());

    // Single-aspect DepthOnly view on Depth32Float and StencilOnly view on Stencil8.
    let mut d_only_view = view_2d(TextureFormat::Depth32Float, 16, 16, 1);
    d_only_view.aspect = TextureAspect::DepthOnly;
    assert!(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck {
                view: d_only_view,
                depth_ops: depth_ops(LoadOp::Clear(0.0)),
                stencil_ops: None,
            }),
            None,
        )
        .is_ok()
    );
    let mut s_only_view = view_2d(TextureFormat::Stencil8, 16, 16, 1);
    s_only_view.aspect = TextureAspect::StencilOnly;
    assert!(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck {
                view: s_only_view,
                depth_ops: None,
                stencil_ops: stencil_ops(LoadOp::Clear(7)),
            }),
            None,
        )
        .is_ok()
    );

    // 4x MSAA color + 1x resolve + 4x depth-stencil.
    let msaa = view_2d(TextureFormat::Rgba8UnormSrgb, 32, 32, 4);
    let resolve = view_2d(TextureFormat::Rgba8UnormSrgb, 32, 32, 1);
    let msaa_ds = DepthStencilAttachmentCheck {
        view: view_2d(TextureFormat::Depth24Plus, 32, 32, 4),
        depth_ops: depth_ops(LoadOp::Clear(0.5)),
        stencil_ops: None,
    };
    assert!(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa, depth_slice: None, resolve_target: Some(resolve) })],
            Some(msaa_ds),
            None,
        )
        .is_ok()
    );

    // Single-layer D2Array views are valid for color, MSAA resolve, and depth-stencil attachments
    // (e.g. `create_view` with `dimension: None`, `array_layer_count: Some(1)` on a 2D array).
    let mut arr_color = view_2d(TextureFormat::Rgba8Unorm, 32, 32, 1);
    arr_color.dimension = TextureViewDimension::D2Array;
    let mut arr_ds = view_2d(TextureFormat::Depth32Float, 32, 32, 1);
    arr_ds.dimension = TextureViewDimension::D2Array;
    assert!(
        validate_render_pass_attachments(
            None,
            limits,
            &[color_2d(arr_color)],
            Some(DepthStencilAttachmentCheck {
                view: arr_ds,
                depth_ops: depth_ops(LoadOp::Clear(1.0)),
                stencil_ops: None,
            }),
            None,
        )
        .is_ok()
    );
    let mut arr_resolve = view_2d(TextureFormat::Rgba8UnormSrgb, 32, 32, 1);
    arr_resolve.dimension = TextureViewDimension::D2Array;
    assert!(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa, depth_slice: None, resolve_target: Some(arr_resolve) })],
            None,
            None,
        )
        .is_ok()
    );

    // 3D texture view with in-bounds depth_slice (0 and depth - 1).
    let tex3d = view_3d(TextureFormat::Rgba8Unorm, 16, 8, 4);
    for slice in [0, 3] {
        assert!(
            validate_render_pass_attachments(
                None,
                limits,
                &[Some(ColorAttachmentCheck { view: tex3d, depth_slice: Some(slice), resolve_target: None })],
                None,
                None,
            )
            .is_ok()
        );
    }

    // 4x Rgba8Unorm fits 32 bytes/sample; 8x Rgba8Unorm fits Apple4+ 64 bytes/sample.
    let four = [color_2d(c); 4];
    assert!(validate_render_pass_attachments(None, limits, &four, None, None).is_ok());
    let apple4_limits = RenderPassLimits { max_color_attachment_bytes_per_sample: 64, ..limits };
    let eight = [color_2d(c); 8];
    assert!(validate_render_pass_attachments(None, apple4_limits, &eight, None, None).is_ok());
}

#[test]
fn rejects_empty_pass_excess_attachments_multiview_and_byte_budget() {
    let limits = default_limits();
    let c = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);

    assert_err_contains(
        validate_render_pass_attachments(Some("empty"), limits, &[], None, None),
        "at least one",
        "empty attachments",
    );
    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[None, None], None, None),
        "at least one",
        "all-None color attachments",
    );

    let apple1 = RenderPassLimits { max_color_attachments: 4, ..limits };
    assert_err_contains(
        validate_render_pass_attachments(None, apple1, &[color_2d(c); 5], None, None),
        "more than 4 color attachments",
        "exceeding max_color_attachments",
    );

    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(c); 5], None, None),
        "bytes per sample",
        "5x Rgba8Unorm exceeds 32 bytes/sample",
    );

    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(c)], None, NonZeroU32::new(2)),
        "MULTIVIEW",
        "multiview_mask without feature",
    );
}

#[test]
fn rejects_missing_usage_cross_device_and_subresource_range_violations() {
    let limits = default_limits();

    // Color without RENDER_ATTACHMENT (exact #12208 repro 1).
    let mut no_rt = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
    no_rt.usage = TextureUsages::TEXTURE_BINDING;
    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(no_rt)], None, None),
        "RENDER_ATTACHMENT",
        "color missing RENDER_ATTACHMENT",
    );

    // Cross-device color, resolve, and depth-stencil views.
    let mut foreign = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
    foreign.same_device = false;
    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(foreign)], None, None),
        "different device",
        "cross-device color",
    );

    let msaa = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 4);
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa, depth_slice: None, resolve_target: Some(foreign) })],
            None,
            None,
        ),
        "different device",
        "cross-device resolve",
    );

    let mut foreign_ds = view_2d(TextureFormat::Depth32Float, 16, 16, 1);
    foreign_ds.same_device = false;
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck { view: foreign_ds, depth_ops: None, stencil_ops: None }),
            None,
        ),
        "different device",
        "cross-device depth-stencil",
    );

    // Depth-stencil without RENDER_ATTACHMENT.
    let mut ds_no_rt = view_2d(TextureFormat::Depth32Float, 16, 16, 1);
    ds_no_rt.usage = TextureUsages::TEXTURE_BINDING;
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck { view: ds_no_rt, depth_ops: None, stencil_ops: None }),
            None,
        ),
        "RENDER_ATTACHMENT",
        "depth-stencil missing RENDER_ATTACHMENT",
    );

    // Multi-mip and multi-layer views on color and depth-stencil.
    let mut multi_mip = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
    multi_mip.mip_level_count = 2;
    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(multi_mip)], None, None),
        "1 mip level",
        "multi-mip color",
    );

    let mut multi_layer = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
    multi_layer.dimension = TextureViewDimension::D2Array;
    multi_layer.array_layer_count = 2;
    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(multi_layer)], None, None),
        "1 array layer",
        "multi-layer D2Array color",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa, depth_slice: None, resolve_target: Some(multi_layer) })],
            None,
            None,
        ),
        "1 array layer",
        "multi-layer D2Array resolve",
    );
    let mut ds_multi_layer = view_2d(TextureFormat::Depth32Float, 16, 16, 1);
    ds_multi_layer.dimension = TextureViewDimension::D2Array;
    ds_multi_layer.array_layer_count = 2;
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck { view: ds_multi_layer, depth_ops: None, stencil_ops: None }),
            None,
        ),
        "1 array layer",
        "multi-layer D2Array depth-stencil",
    );

    for bad_dim in [
        TextureViewDimension::D1,
        TextureViewDimension::Cube,
        TextureViewDimension::CubeArray,
    ] {
        let mut view = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
        view.dimension = bad_dim;
        assert_err_contains(
            validate_render_pass_attachments(None, limits, &[color_2d(view)], None, None),
            "unsupported view dimension",
            &format!("{bad_dim:?} color view"),
        );
    }

    let mut ds_multi_mip = view_2d(TextureFormat::Depth32Float, 16, 16, 1);
    ds_multi_mip.mip_level_count = 2;
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck { view: ds_multi_mip, depth_ops: None, stencil_ops: None }),
            None,
        ),
        "1 mip level",
        "multi-mip depth-stencil",
    );
}

#[test]
fn rejects_invalid_depth_slice_on_2d_and_3d_views() {
    let limits = default_limits();

    // Exact #12208 repro 2: depth_slice: Some(99) on a 2D (or D2Array) view.
    let c2d = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: c2d, depth_slice: Some(99), resolve_target: None })],
            None,
            None,
        ),
        "depth_slice on a D2",
        "2D view with depth_slice Some(99)",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: c2d, depth_slice: Some(0), resolve_target: None })],
            None,
            None,
        ),
        "depth_slice on a D2",
        "2D view with depth_slice Some(0)",
    );
    let mut c2d_arr = c2d;
    c2d_arr.dimension = TextureViewDimension::D2Array;
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: c2d_arr, depth_slice: Some(0), resolve_target: None })],
            None,
            None,
        ),
        "depth_slice on a D2Array",
        "D2Array view with depth_slice Some(0)",
    );

    // 3D view missing depth_slice or out of bounds.
    let c3d = view_3d(TextureFormat::Rgba8Unorm, 16, 16, 4);
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: c3d, depth_slice: None, resolve_target: None })],
            None,
            None,
        ),
        "requires depth_slice",
        "3D view missing depth_slice",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: c3d, depth_slice: Some(4), resolve_target: None })],
            None,
            None,
        ),
        "out of bounds",
        "3D view depth_slice == depth",
    );
}

#[test]
fn rejects_format_class_aspect_and_ops_mismatches() {
    let limits = default_limits();

    // Depth, compressed, and non-renderable formats rejected in color slot.
    for fmt in [
        TextureFormat::Depth32Float,
        TextureFormat::Stencil8,
        TextureFormat::Depth24PlusStencil8,
        TextureFormat::Rgba8Snorm,
        TextureFormat::Rgb9e5Ufloat,
        TextureFormat::Bc1RgbaUnorm,
        TextureFormat::Rg11b10Ufloat,
    ] {
        assert!(!is_color_renderable(fmt, limits.device_features));
        let bad = view_2d(fmt, 16, 16, 1);
        assert_err_contains(
            validate_render_pass_attachments(None, limits, &[color_2d(bad)], None, None),
            "not a color-renderable",
            &format!("{fmt:?} as color attachment"),
        );
    }

    // Rg11b10Ufloat accepted when RG11B10UFLOAT_RENDERABLE is enabled.
    let rg11_limits = RenderPassLimits {
        device_features: Features::RG11B10UFLOAT_RENDERABLE,
        ..limits
    };
    assert!(
        validate_render_pass_attachments(
            None,
            rg11_limits,
            &[color_2d(view_2d(TextureFormat::Rg11b10Ufloat, 16, 16, 1))],
            None,
            None,
        )
        .is_ok()
    );

    // Color format rejected in depth-stencil slot.
    let color_as_ds = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck { view: color_as_ds, depth_ops: None, stencil_ops: None }),
            None,
        ),
        "not a depth-stencil format",
        "color format as depth-stencil",
    );

    // Depth32FloatStencil8 without feature rejected.
    let no_ds32 = RenderPassLimits { device_features: Features::empty(), ..limits };
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            no_ds32,
            &[],
            Some(DepthStencilAttachmentCheck {
                view: view_2d(TextureFormat::Depth32FloatStencil8, 16, 16, 1),
                depth_ops: None,
                stencil_ops: None,
            }),
            None,
        ),
        "enabled device features",
        "Depth32FloatStencil8 without feature",
    );

    // Combined depth-stencil with partial aspect rejected (guards X32_Stencil8 Metal abort).
    for aspect in [TextureAspect::DepthOnly, TextureAspect::StencilOnly] {
        let mut partial = view_2d(TextureFormat::Depth32FloatStencil8, 16, 16, 1);
        partial.aspect = aspect;
        assert_err_contains(
            validate_render_pass_attachments(
                None,
                limits,
                &[],
                Some(DepthStencilAttachmentCheck { view: partial, depth_ops: None, stencil_ops: None }),
                None,
            ),
            "aspect",
            &format!("combined depth-stencil with {aspect:?}"),
        );
    }

    // Explicit aspect-specific view formats over a combined depth-stencil parent must not bypass
    // the combined aspect / X32_Stencil8 guard (even under empty device features).
    for (fmt, aspect) in [
        (TextureFormat::Stencil8, TextureAspect::StencilOnly),
        (TextureFormat::Depth32Float, TextureAspect::DepthOnly),
        (TextureFormat::Depth24Plus, TextureAspect::DepthOnly),
        (TextureFormat::Depth32Float, TextureAspect::All),
    ] {
        let mut partial = view_2d(fmt, 16, 16, 1);
        partial.aspect = aspect;
        partial.parent_is_combined_depth_stencil = true;
        for cfg in [limits, no_ds32] {
            assert_err_contains(
                validate_render_pass_attachments(
                    None,
                    cfg,
                    &[],
                    Some(DepthStencilAttachmentCheck {
                        view: partial,
                        depth_ops: None,
                        stencil_ops: None,
                    }),
                    None,
                ),
                "aspect",
                &format!("combined parent with explicit {fmt:?} / {aspect:?}"),
            );
        }
    }

    // Ops mismatched with format aspects and invalid clear depth.
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck {
                view: view_2d(TextureFormat::Stencil8, 16, 16, 1),
                depth_ops: depth_ops(LoadOp::Clear(1.0)),
                stencil_ops: None,
            }),
            None,
        ),
        "depth_ops",
        "depth_ops on Stencil8",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[],
            Some(DepthStencilAttachmentCheck {
                view: view_2d(TextureFormat::Depth32Float, 16, 16, 1),
                depth_ops: None,
                stencil_ops: stencil_ops(LoadOp::Clear(0)),
            }),
            None,
        ),
        "stencil_ops",
        "stencil_ops on Depth32Float",
    );
    for bad_clear in [-0.01f32, 1.01, f32::NAN, f32::INFINITY] {
        assert_err_contains(
            validate_render_pass_attachments(
                None,
                limits,
                &[],
                Some(DepthStencilAttachmentCheck {
                    view: view_2d(TextureFormat::Depth32Float, 16, 16, 1),
                    depth_ops: depth_ops(LoadOp::Clear(bad_clear)),
                    stencil_ops: None,
                }),
                None,
            ),
            "0.0..=1.0",
            &format!("invalid depth clear {bad_clear}"),
        );
    }
}

#[test]
fn rejects_extent_sample_count_and_resolve_target_mismatches() {
    let limits = default_limits();
    let c16 = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 1);
    let c32 = view_2d(TextureFormat::Rgba8Unorm, 32, 16, 1);
    let msaa16 = view_2d(TextureFormat::Rgba8Unorm, 16, 16, 4);

    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(c16), color_2d(c32)], None, None),
        "extent",
        "mismatched color extents",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[color_2d(c16)],
            Some(DepthStencilAttachmentCheck {
                view: view_2d(TextureFormat::Depth32Float, 32, 16, 1),
                depth_ops: None,
                stencil_ops: None,
            }),
            None,
        ),
        "extent",
        "mismatched color/depth extent",
    );
    assert_err_contains(
        validate_render_pass_attachments(None, limits, &[color_2d(c16), color_2d(msaa16)], None, None),
        "sample_count",
        "mismatched color sample counts",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[color_2d(msaa16)],
            Some(DepthStencilAttachmentCheck {
                view: view_2d(TextureFormat::Depth32Float, 16, 16, 1),
                depth_ops: None,
                stencil_ops: None,
            }),
            None,
        ),
        "sample_count",
        "mismatched color/depth sample count",
    );

    // Resolve target invariants.
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: c16, depth_slice: None, resolve_target: Some(c16) })],
            None,
            None,
        ),
        "multisampled",
        "resolve on single-sample color",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa16, depth_slice: None, resolve_target: Some(msaa16) })],
            None,
            None,
        ),
        "sample_count == 1",
        "multisampled resolve target",
    );
    let bgra16 = view_2d(TextureFormat::Bgra8Unorm, 16, 16, 1);
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa16, depth_slice: None, resolve_target: Some(bgra16) })],
            None,
            None,
        ),
        "format",
        "resolve format mismatch",
    );
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa16, depth_slice: None, resolve_target: Some(c32) })],
            None,
            None,
        ),
        "extent",
        "resolve extent mismatch",
    );
    let mut res_no_rt = c16;
    res_no_rt.usage = TextureUsages::TEXTURE_BINDING;
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: msaa16, depth_slice: None, resolve_target: Some(res_no_rt) })],
            None,
            None,
        ),
        "RENDER_ATTACHMENT",
        "resolve missing RENDER_ATTACHMENT",
    );
    let uint_msaa = view_2d(TextureFormat::Rgba8Uint, 16, 16, 4);
    let uint_res = view_2d(TextureFormat::Rgba8Uint, 16, 16, 1);
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: uint_msaa, depth_slice: None, resolve_target: Some(uint_res) })],
            None,
            None,
        ),
        "multisample resolve",
        "integer format resolve rejected",
    );
    let mut hdr_compact = view_2d(TextureFormat::Rgba16Float, 16, 16, 4);
    hdr_compact.compact_format = Some(CompactWideColorFormat::Bgr10Xr);
    let hdr_plain = view_2d(TextureFormat::Rgba16Float, 16, 16, 1);
    assert_err_contains(
        validate_render_pass_attachments(
            None,
            limits,
            &[Some(ColorAttachmentCheck { view: hdr_compact, depth_slice: None, resolve_target: Some(hdr_plain) })],
            None,
            None,
        ),
        "format",
        "compact wide-color backing mismatch",
    );
}
