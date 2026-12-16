use super::*;
use crate::dx12::upload::{
    is_typeless_dxgi_format, resolve_texture_copy_plane, staged_texture_upload_layout,
};
use crate::types::{
    Extent3d, Origin3d, TexelCopyBufferLayout, TextureAspect as Ta, TextureDimension as Td,
    TextureFormat as Tf,
};
use crate::win_com::dxgi::*;

#[test]
fn planar_depth_stencil_and_nv12_resolve_exact_d3d12_plane_and_footprint_format() {
    let cases = [
        (Tf::Stencil8, DXGI_FORMAT_D24_UNORM_S8_UINT, Ta::All, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
        (Tf::Stencil8, DXGI_FORMAT_R24G8_TYPELESS, Ta::StencilOnly, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
        (Tf::Depth24PlusStencil8, DXGI_FORMAT_R24G8_TYPELESS, Ta::StencilOnly, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
        (Tf::Depth32FloatStencil8, DXGI_FORMAT_R32G8X24_TYPELESS, Ta::StencilOnly, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
        (Tf::Depth16Unorm, DXGI_FORMAT_R16_TYPELESS, Ta::All, 0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), true),
        (Tf::Depth16Unorm, DXGI_FORMAT_D16_UNORM, Ta::DepthOnly, 0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), true),
        (Tf::Depth32Float, DXGI_FORMAT_R32_TYPELESS, Ta::All, 0, DXGI_FORMAT_R32_FLOAT, 4, (1, 1), true),
        (Tf::Depth32Float, DXGI_FORMAT_D32_FLOAT, Ta::DepthOnly, 0, DXGI_FORMAT_R32_FLOAT, 4, (1, 1), true),
        (Tf::Depth32FloatStencil8, DXGI_FORMAT_R32G8X24_TYPELESS, Ta::DepthOnly, 0, DXGI_FORMAT_R32_FLOAT, 4, (1, 1), true),
        (Tf::NV12, DXGI_FORMAT_NV12, Ta::Plane0, 0, DXGI_FORMAT_R8_UNORM, 1, (1, 1), false),
        (Tf::NV12, DXGI_FORMAT_NV12, Ta::Plane1, 1, DXGI_FORMAT_R8G8_UNORM, 2, (2, 2), false),
        (Tf::P010, DXGI_FORMAT_P010, Ta::Plane0, 0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), false),
        (Tf::P010, DXGI_FORMAT_P010, Ta::Plane1, 1, DXGI_FORMAT_R16G16_UNORM, 4, (2, 2), false),
    ];
    for (fmt, raw, aspect, plane, fp, bpb, sub, full) in cases {
        let got = resolve_texture_copy_plane(fmt, raw, 0, aspect).expect("valid planar copy");
        assert_eq!(
            got,
            ResolvedTextureCopyPlane {
                plane,
                footprint_format: fp,
                bytes_per_block: bpb,
                block_dim: (1, 1),
                subsampling: sub,
                requires_full_subresource: full,
            },
            "mismatch for ({fmt:?}, {aspect:?})",
        );
    }

    let invalid = [
        (Tf::Depth24Plus, Ta::All),
        (Tf::Depth24Plus, Ta::DepthOnly),
        (Tf::Depth24PlusStencil8, Ta::All),
        (Tf::Depth24PlusStencil8, Ta::DepthOnly),
        (Tf::Depth32FloatStencil8, Ta::All),
        (Tf::Stencil8, Ta::DepthOnly),
        (Tf::Depth16Unorm, Ta::StencilOnly),
        (Tf::Depth32Float, Ta::StencilOnly),
        (Tf::NV12, Ta::All),
        (Tf::NV12, Ta::Plane2),
        (Tf::P010, Ta::All),
        (Tf::P010, Ta::DepthOnly),
        (Tf::Rgba8Unorm, Ta::DepthOnly),
        (Tf::Rgba8Unorm, Ta::StencilOnly),
        (Tf::Rgba8Unorm, Ta::Plane0),
    ];
    for (fmt, aspect) in invalid {
        let res = resolve_texture_copy_plane(fmt, DXGI_FORMAT_UNKNOWN, 0, aspect);
        assert!(
            matches!(res, Err(Dx12Error::InvalidArgument(_))),
            "expected InvalidArgument for ({fmt:?}, {aspect:?}), got {res:?}",
        );
    }

    assert_eq!(resolve_texture_copy_planes(Tf::Stencil8, 0, Ta::All).unwrap(), ([1, 0], 1, true));
    assert_eq!(resolve_texture_copy_planes(Tf::Stencil8, 0, Ta::StencilOnly).unwrap(), ([1, 0], 1, true));
    assert_eq!(resolve_texture_copy_planes(Tf::Depth24PlusStencil8, 0, Ta::All).unwrap(), ([0, 1], 2, true));
    assert_eq!(resolve_texture_copy_planes(Tf::Depth24PlusStencil8, 0, Ta::DepthOnly).unwrap(), ([0, 0], 1, true));
    assert_eq!(resolve_texture_copy_planes(Tf::Depth24PlusStencil8, 0, Ta::StencilOnly).unwrap(), ([1, 0], 1, true));
    assert_eq!(resolve_texture_copy_planes(Tf::NV12, 0, Ta::All).unwrap(), ([0, 1], 2, false));
    assert_eq!(resolve_texture_copy_planes(Tf::P010, 0, Ta::Plane1).unwrap(), ([1, 0], 1, false));
    assert_eq!(resolve_texture_copy_planes(Tf::Rg8Unorm, 1, Ta::All).unwrap(), ([1, 0], 1, false));
    assert!(matches!(
        resolve_texture_copy_planes(Tf::Stencil8, 0, Ta::DepthOnly),
        Err(Dx12Error::InvalidArgument(_))
    ));
}

#[test]
fn non_srgb_swapchain_resource_preserves_unorm_footprint_while_typeless_uses_view_format() {
    let swap = resolve_texture_copy_plane(
        Tf::Bgra8UnormSrgb, DXGI_FORMAT_B8G8R8A8_UNORM, 0, Ta::All,
    ).unwrap();
    assert_eq!(swap.footprint_format, DXGI_FORMAT_B8G8R8A8_UNORM);
    assert_eq!((swap.plane, swap.bytes_per_block, swap.block_dim, swap.requires_full_subresource), (0, 4, (1, 1), false));

    let typeless_bgra = resolve_texture_copy_plane(
        Tf::Bgra8UnormSrgb, DXGI_FORMAT_B8G8R8A8_TYPELESS, 0, Ta::All,
    ).unwrap();
    assert_eq!(typeless_bgra.footprint_format, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB);

    let typeless_bc1 = resolve_texture_copy_plane(
        Tf::Bc1RgbaUnormSrgb, DXGI_FORMAT_BC1_TYPELESS, 0, Ta::All,
    ).unwrap();
    assert_eq!(typeless_bc1.footprint_format, DXGI_FORMAT_BC1_UNORM_SRGB);
    assert_eq!((typeless_bc1.bytes_per_block, typeless_bc1.block_dim), (8, (4, 4)));

    let unknown = resolve_texture_copy_plane(
        Tf::Rgba8Unorm, DXGI_FORMAT_UNKNOWN, 0, Ta::All,
    ).unwrap();
    assert_eq!(unknown.footprint_format, DXGI_FORMAT_R8G8B8A8_UNORM);

    let wrapped_chroma = resolve_texture_copy_plane(
        Tf::Rg8Unorm, DXGI_FORMAT_NV12, 1, Ta::All,
    ).unwrap();
    assert_eq!((wrapped_chroma.plane, wrapped_chroma.footprint_format), (1, DXGI_FORMAT_R8G8_UNORM));

    assert!(is_typeless_dxgi_format(DXGI_FORMAT_R8G8B8A8_TYPELESS));
    assert!(is_typeless_dxgi_format(DXGI_FORMAT_B8G8R8A8_TYPELESS));
    assert!(is_typeless_dxgi_format(DXGI_FORMAT_R24G8_TYPELESS));
    assert!(is_typeless_dxgi_format(DXGI_FORMAT_R32G8X24_TYPELESS));
    assert!(is_typeless_dxgi_format(DXGI_FORMAT_BC7_TYPELESS));
    assert!(!is_typeless_dxgi_format(DXGI_FORMAT_B8G8R8A8_UNORM));
    assert!(!is_typeless_dxgi_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB));
    assert!(!is_typeless_dxgi_format(DXGI_FORMAT_UNKNOWN));
}

#[test]
fn full_subresource_detection_omits_src_box_and_rejects_partial_depth_stencil_boxes() {
    let ext2d = Extent3d { width: 16, height: 12, depth_or_array_layers: 1 };
    assert!(resolve_copy_src_box(Td::D2, ext2d, Origin3d::ZERO, ext2d, false, "t").unwrap().is_none());
    assert!(resolve_copy_src_box(Td::D2, ext2d, Origin3d::ZERO, ext2d, true, "t").unwrap().is_none());

    let arr = Extent3d { width: 16, height: 12, depth_or_array_layers: 4 };
    let layer_origin = Origin3d { x: 0, y: 0, z: 2 };
    let one_layer = Extent3d { width: 16, height: 12, depth_or_array_layers: 1 };
    assert!(resolve_copy_src_box(Td::D2, arr, layer_origin, one_layer, true, "t").unwrap().is_none());

    let partial = Extent3d { width: 8, height: 6, depth_or_array_layers: 1 };
    let offset = Origin3d { x: 4, y: 2, z: 0 };
    let b = resolve_copy_src_box(Td::D2, ext2d, offset, partial, false, "t").unwrap().expect("color box");
    assert_eq!((b.left, b.top, b.front, b.right, b.bottom, b.back), (4, 2, 0, 12, 8, 1));

    assert!(matches!(
        resolve_copy_src_box(Td::D2, ext2d, Origin3d::ZERO, partial, true, "t"),
        Err(Dx12Error::InvalidArgument(_))
    ));
    assert!(matches!(
        resolve_copy_src_box(Td::D2, ext2d, offset, partial, true, "t"),
        Err(Dx12Error::InvalidArgument(_))
    ));

    let ext3d = Extent3d { width: 8, height: 8, depth_or_array_layers: 4 };
    assert!(resolve_copy_src_box(Td::D3, ext3d, Origin3d::ZERO, ext3d, false, "t").unwrap().is_none());
    let sub3d = Origin3d { x: 0, y: 0, z: 1 };
    let slice3d = Extent3d { width: 8, height: 8, depth_or_array_layers: 2 };
    let b3 = resolve_copy_src_box(Td::D3, ext3d, sub3d, slice3d, false, "t").unwrap().expect("3d box");
    assert_eq!((b3.left, b3.top, b3.front, b3.right, b3.bottom, b3.back), (0, 0, 1, 8, 8, 3));
}

#[test]
fn self_copy_overlap_rejects_shared_subresources_and_allows_disjoint() {
    assert!(subresource_sets_overlap(0, &(0..2), &[0], 0, &(1..3), &[0]));
    assert!(subresource_sets_overlap(0, &(0..1), &[0, 1], 0, &(0..1), &[1]));
    assert!(subresource_sets_overlap(1, &(0..1), &[0], 1, &(0..1), &[0]));

    assert!(!subresource_sets_overlap(0, &(0..2), &[0], 1, &(0..2), &[0]));
    assert!(!subresource_sets_overlap(0, &(0..2), &[0], 0, &(2..4), &[0]));
    assert!(!subresource_sets_overlap(0, &(0..1), &[0], 0, &(0..1), &[1]));
    assert!(!subresource_sets_overlap(0, &(0..0), &[0], 0, &(0..0), &[0]));
}

#[test]
fn placement_alignment_validates_multi_layer_stride_and_pads_staged_uploads() {
    let one_row_2d = Extent3d { width: 4, height: 1, depth_or_array_layers: 2 };
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) };
    assert!(matches!(
        plan_buffer_texture_copy(Td::D2, one_row_2d, (1, 1), 4, false, 4096, layout),
        Err(Dx12Error::InvalidArgument(_))
    ));

    let single_layer = Extent3d { depth_or_array_layers: 1, ..one_row_2d };
    assert!(plan_buffer_texture_copy(Td::D2, single_layer, (1, 1), 4, false, 256, layout).is_ok());

    let bad_off = TexelCopyBufferLayout { offset: 256, ..layout };
    assert!(matches!(
        plan_buffer_texture_copy(Td::D2, single_layer, (1, 1), 4, false, 4096, bad_off),
        Err(Dx12Error::InvalidArgument(_))
    ));

    let aligned_layout = TexelCopyBufferLayout { offset: 512, bytes_per_row: Some(256), rows_per_image: Some(2) };
    let ok = plan_buffer_texture_copy(Td::D2, one_row_2d, (1, 1), 4, false, 2048, aligned_layout).unwrap();
    assert_eq!((ok.row_pitch, ok.slice_bytes), (256, 512));

    assert_eq!(staged_texture_upload_layout(Td::D2, 256, 1, 2).unwrap(), (512, 768));
    assert_eq!(staged_texture_upload_layout(Td::D2, 256, 1, 1).unwrap(), (256, 256));
    assert_eq!(staged_texture_upload_layout(Td::D2, 256, 3, 2).unwrap(), (1024, 1792));
    assert_eq!(staged_texture_upload_layout(Td::D3, 256, 1, 3).unwrap(), (256, 768));
}

#[test]
fn volume_copy_plan_handles_padded_rows_per_image() {
    let vol = Extent3d { width: 4, height: 2, depth_or_array_layers: 2 };
    let tight = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2) };
    assert_eq!(
        plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 2048, tight).unwrap().volume,
        VolumeCopyPlan::Single { footprint_height: 2, padded: false }
    );

    let one_z = Extent3d { depth_or_array_layers: 1, ..vol };
    let padded_one = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) };
    assert_eq!(
        plan_buffer_texture_copy(Td::D3, one_z, (1, 1), 4, false, 272, padded_one).unwrap().volume,
        VolumeCopyPlan::Single { footprint_height: 2, padded: false }
    );

    let odd_stride = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(3) };
    assert_eq!(
        plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 1536, odd_stride).unwrap().volume,
        VolumeCopyPlan::Single { footprint_height: 3, padded: true }
    );
    assert!(matches!(
        plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 1040, odd_stride),
        Err(Dx12Error::InvalidArgument(_))
    ));

    let bc_vol = Extent3d { width: 8, height: 4, depth_or_array_layers: 2 };
    assert_eq!(
        plan_buffer_texture_copy(Td::D3, bc_vol, (4, 4), 8, false, 2048, odd_stride).unwrap().volume,
        VolumeCopyPlan::Single { footprint_height: 12, padded: true }
    );

    assert_eq!(
        plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 1296, padded_one).unwrap().volume,
        VolumeCopyPlan::PerSlice
    );

    let tall = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2050) };
    assert_eq!(
        plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 2_000_000, tall).unwrap().volume,
        VolumeCopyPlan::PerSlice
    );

    let b = box_from_origin_size(Origin3d::ZERO, vol);
    assert_eq!((b.left, b.top, b.front, b.right, b.bottom, b.back), (0, 0, 0, 4, 2, 2));
}

#[test]
fn typeless_dxgi_format_covers_all_standard_typeless_formats() {
    let typeless = [
        DXGI_FORMAT_R32G32B32A32_TYPELESS,
        DXGI_FORMAT_R32G32B32_TYPELESS,
        DXGI_FORMAT_R16G16B16A16_TYPELESS,
        DXGI_FORMAT_R32G32_TYPELESS,
        DXGI_FORMAT_R32G8X24_TYPELESS,
        DXGI_FORMAT_R10G10B10A2_TYPELESS,
        DXGI_FORMAT_R8G8B8A8_TYPELESS,
        DXGI_FORMAT_R16G16_TYPELESS,
        DXGI_FORMAT_R32_TYPELESS,
        DXGI_FORMAT_R24G8_TYPELESS,
        DXGI_FORMAT_R8G8_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS,
        DXGI_FORMAT_R8_TYPELESS,
        DXGI_FORMAT_BC1_TYPELESS,
        DXGI_FORMAT_BC2_TYPELESS,
        DXGI_FORMAT_BC3_TYPELESS,
        DXGI_FORMAT_BC4_TYPELESS,
        DXGI_FORMAT_BC5_TYPELESS,
        DXGI_FORMAT_B8G8R8A8_TYPELESS,
        DXGI_FORMAT_B8G8R8X8_TYPELESS,
        DXGI_FORMAT_BC6H_TYPELESS,
        DXGI_FORMAT_BC7_TYPELESS,
    ];
    for fmt in typeless {
        assert!(is_typeless_dxgi_format(fmt), "expected typeless for {fmt:?}");
    }
    for fmt in [
        DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
        DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_X24_TYPELESS_G8_UINT,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R16G16_UNORM,
        DXGI_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_BC4_UNORM,
        DXGI_FORMAT_BC5_UNORM,
        DXGI_FORMAT_BC6H_UF16,
        DXGI_FORMAT_NV12,
        DXGI_FORMAT_P010,
        DXGI_FORMAT_UNKNOWN,
    ] {
        assert!(!is_typeless_dxgi_format(fmt), "expected non-typeless-resource for {fmt:?}");
    }
}

#[test]
fn subsampled_mip_extent_rejects_odd_nv12_p010_dimensions() {
    for fmt in [Tf::NV12, Tf::P010] {
        for sub in [(1, 1), (2, 2)] {
            for (w, h) in [(5, 4), (4, 5), (3, 4), (1, 1), (5, 7)] {
                let ext = Extent3d { width: w, height: h, depth_or_array_layers: 1 };
                assert!(
                    matches!(subsampled_mip_extent(fmt, ext, sub, "t"), Err(Dx12Error::InvalidArgument(_))),
                    "expected odd rejection for ({fmt:?}, {w}x{h}, sub={sub:?})"
                );
            }
        }
        let even = Extent3d { width: 6, height: 4, depth_or_array_layers: 2 };
        assert_eq!(subsampled_mip_extent(fmt, even, (1, 1), "t").unwrap(), even);
        assert_eq!(
            subsampled_mip_extent(fmt, even, (2, 2), "t").unwrap(),
            Extent3d { width: 3, height: 2, depth_or_array_layers: 2 }
        );
    }
    assert_eq!(
        subsampled_mip_extent(Tf::NV12, Extent3d { width: 2, height: 2, depth_or_array_layers: 1 }, (2, 2), "t").unwrap(),
        Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }
    );
    assert_eq!(
        subsampled_mip_extent(Tf::Rgba8Unorm, Extent3d { width: 3, height: 5, depth_or_array_layers: 1 }, (1, 1), "t").unwrap(),
        Extent3d { width: 3, height: 5, depth_or_array_layers: 1 }
    );
}

#[test]
fn clamp_scissor_rect_saturates_to_i32_max() {
    let as_tuple = |r: rune_win32::Win32::Foundation::RECT| (r.left, r.top, r.right, r.bottom);
    let max_u = i32::MAX as u32;
    assert_eq!(as_tuple(crate::dx12::command::pass::clamp_scissor_rect(0, 0, 0, 0)), (0, 0, 0, 0));
    assert_eq!(
        as_tuple(crate::dx12::command::pass::clamp_scissor_rect(10, 20, 100, 200)),
        (10, 20, 110, 220)
    );
    assert_eq!(
        as_tuple(crate::dx12::command::pass::clamp_scissor_rect(max_u, 0, 0, max_u)),
        (i32::MAX, 0, i32::MAX, i32::MAX)
    );
    assert_eq!(
        as_tuple(crate::dx12::command::pass::clamp_scissor_rect(max_u - 5, 10, 20, max_u)),
        (i32::MAX - 5, 10, i32::MAX, i32::MAX)
    );
    assert_eq!(
        as_tuple(crate::dx12::command::pass::clamp_scissor_rect(
            u32::MAX,
            max_u + 1,
            u32::MAX,
            u32::MAX
        )),
        (i32::MAX, i32::MAX, i32::MAX, i32::MAX)
    );
}

#[test]
fn validate_vertex_and_index_slices_enforce_bounds_alignment_and_overflow() {
    use crate::dx12::command::pass::{validate_index_slice, validate_vertex_slice};
    use crate::types::IndexFormat;

    assert_eq!(validate_vertex_slice(0x1000, 64, 16, 32).unwrap(), (0x1010, 32));
    assert_eq!(validate_vertex_slice(0x1000, 64, 64, 0).unwrap(), (0x1040, 0));
    assert_eq!(
        validate_vertex_slice(0x1000, u64::MAX, 0, u64::from(u32::MAX)).unwrap(),
        (0x1000, u32::MAX)
    );
    for (va, buf_sz, off, sz) in [
        (0x1000, 64, 32, 33),
        (0x1000, 64, 65, 0),
        (0x1000, u64::MAX, u64::MAX - 4, 8),
        (u64::MAX - 8, 64, 16, 4),
        (0x1000, u64::MAX, 0, u64::from(u32::MAX) + 1),
    ] {
        assert!(
            matches!(validate_vertex_slice(va, buf_sz, off, sz), Err(Dx12Error::InvalidArgument(_))),
            "expected vertex slice rejection for ({va:#x}, {buf_sz}, {off}, {sz})"
        );
    }

    assert_eq!(
        validate_index_slice(0x2000, 64, IndexFormat::Uint16, 2, 10).unwrap(),
        (0x2002, 10)
    );
    assert_eq!(
        validate_index_slice(0x2000, 64, IndexFormat::Uint32, 4, 12).unwrap(),
        (0x2004, 12)
    );
    for (va, buf_sz, fmt, off, sz) in [
        (0x2000, 64, IndexFormat::Uint16, 1, 10),
        (0x2000, 64, IndexFormat::Uint32, 2, 12),
        (0x2000, 64, IndexFormat::Uint32, 3, 12),
        (0x2000, 64, IndexFormat::Uint32, 60, 8),
        (0x2000, u64::MAX, IndexFormat::Uint32, u64::MAX - 3, 8),
        (u64::MAX - 4, 64, IndexFormat::Uint32, 8, 4),
        (0x2000, u64::MAX, IndexFormat::Uint32, 0, u64::from(u32::MAX) + 1),
    ] {
        assert!(
            matches!(
                validate_index_slice(va, buf_sz, fmt, off, sz),
                Err(Dx12Error::InvalidArgument(_))
            ),
            "expected index slice rejection for ({va:#x}, {buf_sz}, {fmt:?}, {off}, {sz})"
        );
    }
}

#[test]
fn query_validators_enforce_counts_types_ranges_and_destination_rules() {
    use crate::dx12::command::pass::{
        validate_query_resolve, validate_query_set_count, validate_timestamp_write,
    };
    use crate::types::{
        BufferUsages, QUERY_RESOLVE_BUFFER_ALIGNMENT, QUERY_SET_MAX_QUERIES, QUERY_SIZE, QueryType,
    };

    assert!(validate_query_set_count(1).is_ok());
    assert!(validate_query_set_count(QUERY_SET_MAX_QUERIES).is_ok());
    assert!(matches!(validate_query_set_count(0), Err(Dx12Error::InvalidArgument(_))));
    assert!(matches!(
        validate_query_set_count(QUERY_SET_MAX_QUERIES + 1),
        Err(Dx12Error::InvalidArgument(_))
    ));

    assert!(validate_timestamp_write(QueryType::Timestamp, 4, 0).is_ok());
    assert!(validate_timestamp_write(QueryType::Timestamp, 4, 3).is_ok());
    assert!(matches!(
        validate_timestamp_write(QueryType::Timestamp, 4, 4),
        Err(Dx12Error::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_timestamp_write(QueryType::Occlusion, 4, 0),
        Err(Dx12Error::InvalidArgument(_))
    ));

    let qr = BufferUsages::QUERY_RESOLVE;
    let align = QUERY_RESOLVE_BUFFER_ALIGNMENT;
    let qsz = u64::from(QUERY_SIZE);
    assert_eq!(validate_query_resolve(4, &(1..3), qr, D3D12_HEAP_TYPE_DEFAULT, align + 2 * qsz, align).unwrap(), 2);
    assert_eq!(validate_query_resolve(4, &(0..4), qr, D3D12_HEAP_TYPE_READBACK, 4 * qsz, 0).unwrap(), 4);
    assert_eq!(validate_query_resolve(4, &(4..4), qr, D3D12_HEAP_TYPE_DEFAULT, 0, 0).unwrap(), 0);

    let bad_cases = [
        (4, 3..2, qr, D3D12_HEAP_TYPE_DEFAULT, 512, 0),
        (4, 0..5, qr, D3D12_HEAP_TYPE_DEFAULT, 512, 0),
        (4, 5..5, qr, D3D12_HEAP_TYPE_DEFAULT, 512, 0),
        (4, 0..1, BufferUsages::COPY_DST, D3D12_HEAP_TYPE_DEFAULT, 512, 0),
        (4, 0..1, qr, D3D12_HEAP_TYPE_UPLOAD, 512, 0),
        (4, 0..1, qr, D3D12_HEAP_TYPE_DEFAULT, 512, qsz),
        (4, 0..1, qr, D3D12_HEAP_TYPE_DEFAULT, qsz - 1, 0),
        (4, 0..2, qr, D3D12_HEAP_TYPE_DEFAULT, align + qsz, align),
        (64, 0..32, qr, D3D12_HEAP_TYPE_DEFAULT, u64::MAX, u64::MAX - (align - 1)),
    ];
    for (cnt, range, usage, heap, dst_sz, dst_off) in bad_cases {
        assert!(
            matches!(
                validate_query_resolve(cnt, &range, usage, heap, dst_sz, dst_off),
                Err(Dx12Error::InvalidArgument(_))
            ),
            "expected resolve rejection for ({cnt}, {range:?}, {:#x}, {heap:?}, {dst_sz}, {dst_off})", usage.bits()
        );
    }

    assert!(is_block_aligned(0, 0, (4, 4)));
    assert!(is_block_aligned(4, 8, (4, 4)));
    assert!(!is_block_aligned(2, 0, (4, 4)));
    assert!(!is_block_aligned(0, 6, (4, 4)));
    assert!(is_block_aligned(5, 4, (5, 4)));
    assert!(!is_block_aligned(4, 5, (5, 4)));
}

#[test]
fn map_buffer_and_texture_uses_preserve_combined_states_and_query_resolve() {
    use crate::dx12::exports::command::{map_buffer_uses, map_texture_uses};
    use crate::types::{BufferUses, TextureUses};

    let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    assert_eq!(map_buffer_uses(BufferUses::empty()), D3D12_RESOURCE_STATE_COMMON);
    assert_eq!(map_buffer_uses(BufferUses::QUERY_RESOLVE), D3D12_RESOURCE_STATE_COPY_DEST);
    assert_eq!(map_buffer_uses(BufferUses::STORAGE_READ_ONLY), srv);
    assert_eq!(
        map_buffer_uses(BufferUses::STORAGE_READ_WRITE),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    );
    assert_eq!(
        map_buffer_uses(
            BufferUses::VERTEX | BufferUses::INDEX | BufferUses::INDIRECT | BufferUses::COPY_SRC
        ),
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            | D3D12_RESOURCE_STATE_INDEX_BUFFER
            | D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
            | D3D12_RESOURCE_STATE_COPY_SOURCE
    );

    assert_eq!(map_texture_uses(TextureUses::empty()), D3D12_RESOURCE_STATE_COMMON);
    assert_eq!(map_texture_uses(TextureUses::COLOR_TARGET), D3D12_RESOURCE_STATE_RENDER_TARGET);
    assert_eq!(map_texture_uses(TextureUses::DEPTH_STENCIL_READ), D3D12_RESOURCE_STATE_DEPTH_READ);
    assert_eq!(
        map_texture_uses(TextureUses::DEPTH_STENCIL_WRITE | TextureUses::DEPTH_STENCIL_READ),
        D3D12_RESOURCE_STATE_DEPTH_WRITE
    );
    assert_eq!(
        map_texture_uses(TextureUses::STORAGE_READ_ONLY),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    );
    assert_eq!(
        map_texture_uses(TextureUses::RESOURCE | TextureUses::COPY_SRC),
        srv | D3D12_RESOURCE_STATE_COPY_SOURCE
    );
    assert_eq!(map_texture_uses(TextureUses::COPY_DST), D3D12_RESOURCE_STATE_COPY_DEST);
    assert_eq!(map_texture_uses(TextureUses::PRESENT), D3D12_RESOURCE_STATE_PRESENT);
}

#[test]
fn map_buffer_on_submit_invokes_error_callback_outside_locks_when_unavailable() {
    use std::sync::{Arc, Mutex};
    use crate::dx12::exports::command::CommandEncoder;
    use crate::error_hub::ErrorHub;
    use crate::types::{BufferAsyncError, MapMode};

    for active_pass in [false, true] {
        let hub = ErrorHub::new();
        let before = hub.error_gen();
        let (enc, lock) = CommandEncoder::new_for_test(Arc::clone(&hub), active_pass);
        let mut got = None;
        enc.stage_map_or_fail(
            |res| {
                assert!(lock.try_lock().is_ok(), "callback must run outside encoder lock");
                got = Some(res);
            },
            |_, _| panic!("stage closure must not run when encoder is unavailable"),
        );
        assert_eq!(got, Some(Err(BufferAsyncError)));
        if active_pass {
            assert!(hub.error_gen() > before, "active pass must report validation error");
        } else {
            assert_eq!(hub.error_gen(), before, "finished encoder must not report validation error");
        }
    }

    let hub = ErrorHub::new();
    let (mut enc, _) = CommandEncoder::new_for_test(Arc::clone(&hub), false);
    let invalid_buf = CommandEncoder::invalid_buffer_for_test(hub);
    let got = Arc::new(Mutex::new(None));
    let got_cb = Arc::clone(&got);
    enc.map_buffer_on_submit(&invalid_buf, MapMode::Read, .., move |res| {
        *got_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(*got.lock().unwrap(), Some(Err(BufferAsyncError)));
}
