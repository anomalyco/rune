use super::ring::validate_staged_texture_source_len;
use super::texture::resolve_texture_view_range;
use super::{
    PlacedBlock, StagedTextureWritePlan, align_up, can_zero_via_copy, plan_staged_texture_write,
    resolve_texture_copy_plane,
};
use crate::dx12::Dx12Error;
use crate::dx12::command::{build_cube_array_srv, build_srv_desc};
use crate::types::{
    Extent3d, Origin3d, TexelCopyBufferLayout, TextureAspect as Ta, TextureDimension as Td,
    TextureFormat as Tf, TextureViewDescriptor, TextureViewDimension as Tvd,
};
use crate::win_com::DXGI_FORMAT;
use crate::win_com::d3d12::{D3D12_SRV_DIMENSION_TEXTURECUBE, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY};
use crate::win_com::dxgi::*;

const PACKED: TexelCopyBufferLayout =
    TexelCopyBufferLayout { offset: 0, bytes_per_row: None, rows_per_image: None };

#[allow(clippy::too_many_arguments)]
fn stage_plan(
    fmt: Tf,
    raw: DXGI_FORMAT,
    dim: Td,
    tex_size: Extent3d,
    mips: u32,
    mip: u32,
    origin: Origin3d,
    aspect: Ta,
    layout: TexelCopyBufferLayout,
    size: Extent3d,
) -> Result<StagedTextureWritePlan, Dx12Error> {
    let resolved = resolve_texture_copy_plane(fmt, raw, 0, aspect)?;
    plan_staged_texture_write(fmt, dim, tex_size, mips, 1, mip, origin, layout, size, resolved)
}

#[test]
fn staged_write_accepts_stencil_only_and_rejects_partial_or_depth_only() {
    let ext = Extent3d { width: 8, height: 6, depth_or_array_layers: 1 };
    let ok = stage_plan(
        Tf::Depth24PlusStencil8, DXGI_FORMAT_R24G8_TYPELESS, Td::D2, ext, 1, 0,
        Origin3d::ZERO, Ta::StencilOnly, PACKED, ext,
    )
    .expect("full StencilOnly write on Depth24PlusStencil8");
    assert_eq!((ok.plane, ok.footprint_format, ok.dense_row, ok.dst_row_pitch), (1, DXGI_FORMAT_R8_UINT, 8, 256));
    assert_eq!((ok.height_blocks, ok.slice_bytes, ok.total_bytes), (6, 1536, 1536));

    // Full slice on a single array layer of a multi-layer depth-stencil texture succeeds.
    let arr = Extent3d { width: 8, height: 1, depth_or_array_layers: 2 };
    let one = Extent3d { width: 8, height: 1, depth_or_array_layers: 1 };
    let layer_ok = stage_plan(
        Tf::Depth32FloatStencil8, DXGI_FORMAT_R32G8X24_TYPELESS, Td::D2, arr, 1, 0,
        Origin3d { x: 0, y: 0, z: 1 }, Ta::StencilOnly, PACKED, one,
    )
    .expect("full single-layer StencilOnly write");
    assert_eq!((layer_ok.plane, layer_ok.footprint_format, layer_ok.total_bytes), (1, DXGI_FORMAT_R8_UINT, 256));

    // Partial StencilOnly writes (width, height, or non-zero x/y) are rejected.
    for (origin, size) in [
        (Origin3d::ZERO, Extent3d { width: 4, height: 6, depth_or_array_layers: 1 }),
        (Origin3d::ZERO, Extent3d { width: 8, height: 3, depth_or_array_layers: 1 }),
        (Origin3d { x: 1, y: 0, z: 0 }, Extent3d { width: 7, height: 6, depth_or_array_layers: 1 }),
        (Origin3d::ZERO, Extent3d { width: 0, height: 6, depth_or_array_layers: 1 }),
    ] {
        assert!(
            matches!(
                stage_plan(
                    Tf::Depth24PlusStencil8, DXGI_FORMAT_R24G8_TYPELESS, Td::D2, ext, 1, 0,
                    origin, Ta::StencilOnly, PACKED, size,
                ),
                Err(Dx12Error::InvalidArgument(_))
            ),
            "expected partial StencilOnly rejection for origin={origin:?} size={size:?}"
        );
    }

    // Invalid aspects on Depth24PlusStencil8 are rejected.
    for bad in [Ta::All, Ta::DepthOnly, Ta::Plane0, Ta::Plane1] {
        assert!(
            matches!(
                stage_plan(
                    Tf::Depth24PlusStencil8, DXGI_FORMAT_R24G8_TYPELESS, Td::D2, ext, 1, 0,
                    Origin3d::ZERO, bad, PACKED, ext,
                ),
                Err(Dx12Error::InvalidArgument(_))
            ),
            "expected rejection for Depth24PlusStencil8 aspect {bad:?}"
        );
    }
}

#[test]
fn staged_write_handles_nv12_and_p010_planes_subsampling_and_rejects_invalid_aspects() {
    let ext = Extent3d { width: 8, height: 6, depth_or_array_layers: 1 };
    let uv = Extent3d { width: 4, height: 3, depth_or_array_layers: 1 };

    let y = stage_plan(
        Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::Plane0, PACKED, ext,
    )
    .expect("NV12 Plane0");
    assert_eq!((y.plane, y.footprint_format, y.dense_row, y.dst_row_pitch, y.total_bytes), (0, DXGI_FORMAT_R8_UNORM, 8, 256, 1536));

    let chroma = stage_plan(
        Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::Plane1, PACKED, uv,
    )
    .expect("NV12 Plane1");
    assert_eq!((chroma.plane, chroma.footprint_format, chroma.dense_row, chroma.dst_row_pitch, chroma.total_bytes), (1, DXGI_FORMAT_R8G8_UNORM, 8, 256, 768));

    // Sub-rect inside Plane1 chroma bounds succeeds; luma-sized extent exceeds Plane1 bounds.
    let sub_uv = Extent3d { width: 2, height: 2, depth_or_array_layers: 1 };
    let sub_ok = stage_plan(
        Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d { x: 2, y: 1, z: 0 }, Ta::Plane1, PACKED, sub_uv,
    )
    .expect("NV12 Plane1 sub-rect");
    assert_eq!((sub_ok.dense_row, sub_ok.height_blocks, sub_ok.total_bytes), (4, 2, 512));

    assert!(matches!(
        stage_plan(Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::Plane1, PACKED, ext),
        Err(Dx12Error::InvalidArgument(_))
    ));
    assert!(matches!(
        stage_plan(Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d { x: 3, y: 0, z: 0 }, Ta::Plane1, PACKED, sub_uv),
        Err(Dx12Error::InvalidArgument(_))
    ));

    // P010 Plane1 uses 4 bytes per RG16 chroma texel and aligns multi-layer slice stride to 512 B.
    let p010_arr = Extent3d { width: 8, height: 2, depth_or_array_layers: 2 };
    let p010_uv = Extent3d { width: 4, height: 1, depth_or_array_layers: 2 };
    let p010_ok = stage_plan(
        Tf::P010, DXGI_FORMAT_P010, Td::D2, p010_arr, 1, 0, Origin3d::ZERO, Ta::Plane1, PACKED, p010_uv,
    )
    .expect("P010 multi-layer Plane1");
    assert_eq!((p010_ok.plane, p010_ok.footprint_format, p010_ok.dense_row, p010_ok.dst_row_pitch), (1, DXGI_FORMAT_R16G16_UNORM, 16, 256));
    assert_eq!((p010_ok.slice_bytes, p010_ok.total_bytes), (512, 768));

    // Even mip 1 (4x4 -> 2x2) succeeds for Plane0 (2x2) and Plane1 (1x1).
    let base = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let mip_y = stage_plan(
        Tf::NV12, DXGI_FORMAT_NV12, Td::D2, base, 2, 1, Origin3d::ZERO, Ta::Plane0, PACKED,
        Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
    )
    .expect("NV12 even mip 1 Plane0");
    assert_eq!((mip_y.dense_row, mip_y.height_blocks), (2, 2));
    let mip_uv = stage_plan(
        Tf::NV12, DXGI_FORMAT_NV12, Td::D2, base, 2, 1, Origin3d::ZERO, Ta::Plane1, PACKED,
        Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
    )
    .expect("NV12 even mip 1 Plane1");
    assert_eq!((mip_uv.dense_row, mip_uv.height_blocks), (2, 1));

    // Invalid aspects on NV12, P010, and single-plane color formats are rejected.
    for (fmt, raw, bad) in [
        (Tf::NV12, DXGI_FORMAT_NV12, Ta::All),
        (Tf::NV12, DXGI_FORMAT_NV12, Ta::Plane2),
        (Tf::NV12, DXGI_FORMAT_NV12, Ta::DepthOnly),
        (Tf::NV12, DXGI_FORMAT_NV12, Ta::StencilOnly),
        (Tf::P010, DXGI_FORMAT_P010, Ta::All),
        (Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Ta::Plane0),
        (Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Ta::StencilOnly),
    ] {
        assert!(
            matches!(
                stage_plan(fmt, raw, Td::D2, ext, 1, 0, Origin3d::ZERO, bad, PACKED, ext),
                Err(Dx12Error::InvalidArgument(_))
            ),
            "expected rejection for ({fmt:?}, {bad:?})"
        );
    }
}

#[test]
fn staged_write_rejects_odd_nv12_and_p010_mips_for_both_planes() {
    let one = Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
    for (fmt, raw) in [(Tf::NV12, DXGI_FORMAT_NV12), (Tf::P010, DXGI_FORMAT_P010)] {
        for aspect in [Ta::Plane0, Ta::Plane1] {
            for (w, h, mips, mip) in [
                (5, 4, 1, 0),
                (4, 5, 1, 0),
                (3, 3, 1, 0),
                (6, 4, 2, 1), // mip 1 is 3x2
                (4, 6, 2, 1), // mip 1 is 2x3
                (2, 2, 2, 1), // mip 1 is 1x1
            ] {
                let tex = Extent3d { width: w, height: h, depth_or_array_layers: 1 };
                assert!(
                    matches!(
                        stage_plan(fmt, raw, Td::D2, tex, mips, mip, Origin3d::ZERO, aspect, PACKED, one),
                        Err(Dx12Error::InvalidArgument(_))
                    ),
                    "expected odd mip rejection for ({fmt:?}, {w}x{h}, mip={mip}, {aspect:?})"
                );
            }
        }
    }
}

#[test]
fn staged_write_rejects_short_row_stride_and_out_of_range_mip() {
    let ext = Extent3d { width: 4, height: 2, depth_or_array_layers: 1 };
    let uv = Extent3d { width: 2, height: 1, depth_or_array_layers: 1 };
    // NV12 Plane1 dense row is 2 * 2 = 4 bytes; bytes_per_row = 3 is too small.
    let short = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(3), rows_per_image: Some(1) };
    assert!(matches!(
        stage_plan(Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::Plane1, short, uv),
        Err(Dx12Error::InvalidArgument(_))
    ));
    let exact = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) };
    assert_eq!(
        stage_plan(Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::Plane1, exact, uv)
            .expect("exact NV12 Plane1 stride")
            .src_row_stride,
        4
    );
    assert!(matches!(
        stage_plan(Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 1, Origin3d::ZERO, Ta::Plane0, PACKED, ext),
        Err(Dx12Error::InvalidArgument(_))
    ));
    let empty = Extent3d { width: 0, height: 0, depth_or_array_layers: 1 };
    assert_eq!(
        stage_plan(Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::All, PACKED, empty)
            .expect("empty RGBA write")
            .total_bytes,
        0
    );
    assert!(matches!(
        stage_plan(Tf::NV12, DXGI_FORMAT_NV12, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::All, PACKED, empty),
        Err(Dx12Error::InvalidArgument(_))
    ));
}

#[test]
fn staged_write_rejects_multisampled_destinations() {
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let empty = Extent3d { width: 0, height: 0, depth_or_array_layers: 1 };
    for samples in [2, 4] {
        for (fmt, raw, aspect, size) in [
            (Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Ta::All, ext),
            (Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Ta::All, empty),
            (Tf::Depth24PlusStencil8, DXGI_FORMAT_R24G8_TYPELESS, Ta::StencilOnly, ext),
        ] {
            let resolved = resolve_texture_copy_plane(fmt, raw, 0, aspect).expect("valid aspect");
            let res = plan_staged_texture_write(
                fmt, Td::D2, ext, 1, samples, 0, Origin3d::ZERO, PACKED, size, resolved,
            );
            assert!(
                matches!(res, Err(Dx12Error::InvalidArgument(msg)) if msg.contains("multisampled")),
                "expected multisampled rejection for ({fmt:?}, {aspect:?}, samples={samples}, size={size:?})"
            );
        }
    }
}

#[test]
fn align_up_supports_power_of_two_non_power_of_two_zero_and_u64_max_overflow() {
    for align in [0, 1] {
        assert_eq!(align_up(0, align), Some(0));
        assert_eq!(align_up(17, align), Some(17));
        assert_eq!(align_up(u64::MAX, align), Some(u64::MAX));
    }
    assert_eq!(align_up(0, 16), Some(0));
    assert_eq!(align_up(1, 16), Some(16));
    assert_eq!(align_up(16, 16), Some(16));
    assert_eq!(align_up(17, 16), Some(32));
    assert_eq!(align_up(u64::MAX - 15, 16), Some(u64::MAX - 15));
    assert_eq!(align_up(u64::MAX - 14, 16), None);
    assert_eq!(align_up(u64::MAX, 256), None);
    assert_eq!(align_up(1, 1u64 << 63), Some(1u64 << 63));
    assert_eq!(align_up((1u64 << 63) + 1, 1u64 << 63), None);
    assert_eq!(align_up(0, 3), Some(0));
    assert_eq!(align_up(1, 3), Some(3));
    assert_eq!(align_up(3, 3), Some(3));
    assert_eq!(align_up(4, 3), Some(6));
    assert_eq!(align_up(10, 6), Some(12));
    assert_eq!(align_up(u64::MAX - 1, 3), Some(u64::MAX));
    assert_eq!(align_up(u64::MAX, 3), Some(u64::MAX));
    assert_eq!(align_up(u64::MAX, 6), None);
    assert_eq!(align_up(u64::MAX, 7), None);
    assert_eq!(align_up(1, u64::MAX), Some(u64::MAX));
    assert_eq!(align_up(u64::MAX, u64::MAX), Some(u64::MAX));
    assert_eq!(align_up(u64::MAX, u64::MAX - 1), None);
}

#[test]
fn validate_staged_texture_source_len_rejects_short_slices_and_overflow_before_alloc() {
    let ext = Extent3d { width: 4, height: 2, depth_or_array_layers: 2 };
    let layout = TexelCopyBufferLayout { offset: 8, bytes_per_row: Some(256), rows_per_image: Some(4) };
    let plan = stage_plan(
        Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::All, layout, ext,
    )
    .expect("valid plan");
    // 8 + (4 * 256) + (256 + 16) = 1304
    assert!(validate_staged_texture_source_len(1304, 8, 2, &plan).is_ok());
    assert!(matches!(
        validate_staged_texture_source_len(1303, 8, 2, &plan),
        Err(Dx12Error::InvalidArgument(_))
    ));
    let one_row = Extent3d { width: 4, height: 1, depth_or_array_layers: 1 };
    let row_plan = stage_plan(
        Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Td::D2, ext, 1, 0, Origin3d::ZERO, Ta::All, layout, one_row,
    )
    .expect("valid single-row plan");
    assert!(validate_staged_texture_source_len(24, 8, 1, &row_plan).is_ok());
    assert!(matches!(
        validate_staged_texture_source_len(23, 8, 1, &row_plan),
        Err(Dx12Error::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_staged_texture_source_len(usize::MAX, u64::MAX, 1, &row_plan),
        Err(Dx12Error::InvalidArgument(_))
    ));
    let huge = StagedTextureWritePlan {
        src_row_stride: u32::MAX,
        src_rows_per_img: u32::MAX,
        height_blocks: u32::MAX,
        dense_row: u32::MAX,
        ..plan
    };
    assert!(matches!(
        validate_staged_texture_source_len(usize::MAX, 0, u32::MAX, &huge),
        Err(Dx12Error::InvalidArgument(_))
    ));
    assert!(validate_staged_texture_source_len(8, 8, 0, &plan).is_ok());
    assert!(matches!(
        validate_staged_texture_source_len(7, 8, 0, &plan),
        Err(Dx12Error::InvalidArgument(_))
    ));
}

#[test]
fn cube_view_defaults_square_face_validation_and_srv_base_layer() {
    let sq12 = Extent3d { width: 16, height: 16, depth_or_array_layers: 12 };
    let rect12 = Extent3d { width: 16, height: 8, depth_or_array_layers: 12 };
    let mk = |dimension, base_array_layer, array_layer_count| TextureViewDescriptor {
        dimension,
        base_array_layer,
        array_layer_count,
        ..Default::default()
    };

    // Cube defaults to 6 layers on larger 2D arrays; CubeArray/D2Array default to remaining layers;
    // D2/D1/D3 default to 1 (matching WebGPU, Vulkan, and Metal).
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(Some(Tvd::Cube), 0, None)).unwrap(), (Tvd::Cube, 4, 6));
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(Some(Tvd::Cube), 6, None)).unwrap(), (Tvd::Cube, 4, 6));
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(Some(Tvd::Cube), 2, None)).unwrap(), (Tvd::Cube, 4, 6));
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(Some(Tvd::CubeArray), 0, None)).unwrap(), (Tvd::CubeArray, 4, 12));
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(Some(Tvd::CubeArray), 6, None)).unwrap(), (Tvd::CubeArray, 4, 6));
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(Some(Tvd::D2Array), 2, None)).unwrap(), (Tvd::D2Array, 4, 10));
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(None, 2, None)).unwrap(), (Tvd::D2Array, 4, 10));
    assert_eq!(resolve_texture_view_range(Td::D2, sq12, 4, 12, &mk(Some(Tvd::D2), 2, None)).unwrap(), (Tvd::D2, 4, 1));
    assert_eq!(resolve_texture_view_range(Td::D1, Extent3d { width: 16, height: 1, depth_or_array_layers: 1 }, 2, 1, &mk(None, 0, None)).unwrap(), (Tvd::D1, 2, 1));
    assert_eq!(resolve_texture_view_range(Td::D3, Extent3d { width: 8, height: 8, depth_or_array_layers: 8 }, 2, 1, &mk(None, 0, None)).unwrap(), (Tvd::D3, 2, 1));

    // Reject insufficient remaining layers, invalid explicit counts, non-D2, and non-square faces.
    for (dim, ext, layers, desc) in [
        (Td::D2, sq12, 12, mk(Some(Tvd::Cube), 7, None)),
        (Td::D2, Extent3d { width: 16, height: 16, depth_or_array_layers: 4 }, 4, mk(Some(Tvd::Cube), 0, None)),
        (Td::D2, sq12, 12, mk(Some(Tvd::Cube), 0, Some(12))),
        (Td::D2, sq12, 12, mk(Some(Tvd::Cube), 0, Some(4))),
        (Td::D2, sq12, 12, mk(Some(Tvd::CubeArray), 2, None)),
        (Td::D2, rect12, 12, mk(Some(Tvd::Cube), 0, None)),
        (Td::D2, rect12, 12, mk(Some(Tvd::CubeArray), 0, None)),
        (Td::D1, sq12, 6, mk(Some(Tvd::Cube), 0, None)),
        (Td::D3, sq12, 1, mk(Some(Tvd::Cube), 0, Some(6))),
    ] {
        assert!(matches!(
            resolve_texture_view_range(dim, ext, 4, layers, &desc),
            Err(Dx12Error::InvalidArgument(_))
        ));
    }

    // Cube SRV at base_layer 0 stays TextureCube; nonzero base_layer upgrades to TextureCubeArray
    // with First2DArrayFace = base_layer and NumCubes = 1 instead of aliasing face 0.
    let cube0 = build_srv_desc(1, Tf::Rgba8Unorm, Ta::All, Tvd::Cube, 1, 2, 0, 6, 0);
    assert_eq!(cube0.ViewDimension, D3D12_SRV_DIMENSION_TEXTURECUBE);
    let cube6 = build_srv_desc(1, Tf::Rgba8Unorm, Ta::All, Tvd::Cube, 1, 2, 6, 6, 0);
    assert_eq!(cube6.ViewDimension, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY);
    let cube6_arr = build_cube_array_srv(Tvd::Cube, 1, 2, 6, 6);
    assert_eq!(
        (cube6_arr.MostDetailedMip, cube6_arr.MipLevels, cube6_arr.First2DArrayFace, cube6_arr.NumCubes),
        (1, 2, 6, 1)
    );
    assert_eq!(cube6_arr.ResourceMinLODClamp.to_bits(), 0);
    let carr = build_srv_desc(1, Tf::Rgba8Unorm, Ta::All, Tvd::CubeArray, 0, 3, 6, 12, 0);
    assert_eq!(carr.ViewDimension, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY);
    let carr_payload = build_cube_array_srv(Tvd::CubeArray, 0, 3, 6, 12);
    assert_eq!(
        (carr_payload.MostDetailedMip, carr_payload.MipLevels, carr_payload.First2DArrayFace, carr_payload.NumCubes),
        (0, 3, 6, 2)
    );
    assert_eq!(carr_payload.ResourceMinLODClamp.to_bits(), 0);
}

#[test]
fn placed_block_virgin_cursor_tracks_virgin_recycled_and_coalesced_ranges() {
    let mut block = PlacedBlock::with_heap((), 4096);
    assert_eq!(block.alloc(512, 512), Some((0..512, false)));
    assert_eq!(block.alloc(512, 512), Some((512..1024, false)));
    assert_eq!(block.alloc(512, 512), Some((1024..1536, false)));
    assert_eq!(block.virgin_cursor, 1536);

    // Reusing a freed interior slot marks it recycled without advancing the cursor.
    block.free(512..1024);
    assert_eq!(block.alloc(512, 512), Some((512..1024, true)));
    assert_eq!(block.virgin_cursor, 1536);

    // Coalescing two freed interior slots keeps the entire hole recycled.
    block.free(0..512);
    block.free(512..1024);
    assert_eq!(block.alloc(768, 256), Some((0..768, true)));
    assert_eq!(block.alloc(256, 256), Some((768..1024, true)));

    // Advancing strictly past the high-water mark yields a virgin tail range.
    assert_eq!(block.alloc(512, 512), Some((1536..2048, false)));
    assert_eq!(block.virgin_cursor, 2048);

    // Coalescing a freed range with the virgin tail marks any overlap recycled and advances cursor.
    block.free(1024..1536);
    block.free(1536..2048);
    assert_eq!(block.alloc(1536, 512), Some((1024..2560, true)));
    assert_eq!(block.virgin_cursor, 2560);

    // Tail beyond the new high-water mark remains virgin.
    assert_eq!(block.alloc(512, 512), Some((2560..3072, false)));
    assert_eq!(block.virgin_cursor, 3072);

    // Full-block drain retains the high-water mark while the block remains live.
    for range in [0..768, 768..1024, 1024..2560, 2560..3072] {
        block.free(range);
    }
    assert_eq!(block.live_bytes, 0);
    assert_eq!(block.alloc(512, 512), Some((0..512, true)));
    assert_eq!(block.alloc(4096, 512), None);

    // Alignment-skipped gap below the high-water mark is conservatively treated as recycled.
    let mut aligned = PlacedBlock::with_heap((), 4096);
    assert_eq!(aligned.alloc(256, 512), Some((0..256, false)));
    assert_eq!(aligned.alloc(256, 1024), Some((1024..1280, false)));
    assert_eq!(aligned.alloc(256, 256), Some((256..512, true)));
    assert_eq!(aligned.alloc(256, 256), Some((512..768, true)));
    assert_eq!(aligned.alloc(256, 1024), Some((2048..2304, false)));
}

#[test]
fn can_zero_via_copy_rejects_uncopyable_depth_formats_and_accepts_copyable_ones() {
    let e64 = Extent3d { width: 64, height: 64, depth_or_array_layers: 1 };
    let e6 = Extent3d { width: 6, height: 6, depth_or_array_layers: 1 };
    for (fmt, raw) in [
        (Tf::Depth24Plus, DXGI_FORMAT_R32_TYPELESS),
        (Tf::Depth24Plus, DXGI_FORMAT_D32_FLOAT),
        (Tf::Depth24PlusStencil8, DXGI_FORMAT_R24G8_TYPELESS),
        (Tf::Depth24PlusStencil8, DXGI_FORMAT_D24_UNORM_S8_UINT),
        (Tf::Etc2Rgb8Unorm, DXGI_FORMAT_UNKNOWN),
    ] {
        assert!(!can_zero_via_copy(fmt, raw, Td::D2, e64, 1, 1), "{fmt:?} ({raw:?})");
    }
    assert!(!can_zero_via_copy(Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM, Td::D2, e64, 1, 4));
    assert!(!can_zero_via_copy(Tf::NV12, DXGI_FORMAT_NV12, Td::D2, e6, 2, 1));
    for (fmt, raw) in [
        (Tf::Rgba8Unorm, DXGI_FORMAT_R8G8B8A8_UNORM),
        (Tf::Rgba8UnormSrgb, DXGI_FORMAT_R8G8B8A8_TYPELESS),
        (Tf::Bc1RgbaUnorm, DXGI_FORMAT_BC1_TYPELESS),
        (Tf::Bc7RgbaUnorm, DXGI_FORMAT_BC7_UNORM),
        (Tf::Depth16Unorm, DXGI_FORMAT_R16_TYPELESS),
        (Tf::Depth32Float, DXGI_FORMAT_R32_TYPELESS),
        (Tf::Depth32FloatStencil8, DXGI_FORMAT_R32G8X24_TYPELESS),
        (Tf::Stencil8, DXGI_FORMAT_R24G8_TYPELESS),
        (Tf::NV12, DXGI_FORMAT_NV12),
        (Tf::P010, DXGI_FORMAT_P010),
    ] {
        assert!(can_zero_via_copy(fmt, raw, Td::D2, e64, 1, 1), "{fmt:?} ({raw:?})");
    }
}

#[test]
fn resolve_texture_view_range_enforces_dimension_compatibility_and_single_layer_views() {
    let ext1 = Extent3d { width: 16, height: 1, depth_or_array_layers: 1 };
    let ext1_4 = Extent3d { width: 16, height: 1, depth_or_array_layers: 4 };
    let sq4 = Extent3d { width: 8, height: 8, depth_or_array_layers: 4 };
    let ext3 = Extent3d { width: 8, height: 8, depth_or_array_layers: 8 };
    let mk = |dimension, base_array_layer, array_layer_count| TextureViewDescriptor {
        dimension,
        base_array_layer,
        array_layer_count,
        ..Default::default()
    };

    assert_eq!(resolve_texture_view_range(Td::D1, ext1, 2, 1, &mk(Some(Tvd::D1), 0, Some(1))).unwrap(), (Tvd::D1, 2, 1));
    assert_eq!(resolve_texture_view_range(Td::D2, sq4, 2, 4, &mk(Some(Tvd::D2), 2, Some(1))).unwrap(), (Tvd::D2, 2, 1));
    assert_eq!(resolve_texture_view_range(Td::D3, ext3, 2, 1, &mk(Some(Tvd::D3), 0, Some(1))).unwrap(), (Tvd::D3, 2, 1));

    for (dim, ext, layers, desc) in [
        (Td::D1, ext1, 1, mk(Some(Tvd::D2), 0, Some(1))),
        (Td::D1, ext1, 1, mk(Some(Tvd::D2Array), 0, Some(1))),
        (Td::D1, ext1, 1, mk(Some(Tvd::D3), 0, Some(1))),
        (Td::D2, sq4, 4, mk(Some(Tvd::D1), 0, Some(1))),
        (Td::D2, sq4, 4, mk(Some(Tvd::D3), 0, Some(1))),
        (Td::D3, ext3, 1, mk(Some(Tvd::D1), 0, Some(1))),
        (Td::D3, ext3, 1, mk(Some(Tvd::D2), 0, Some(1))),
        (Td::D3, ext3, 1, mk(Some(Tvd::D2Array), 0, Some(1))),
        (Td::D3, ext3, 1, mk(Some(Tvd::CubeArray), 0, Some(6))),
        (Td::D3, ext3, 1, mk(None, 1, None)),
        (Td::D3, ext3, 8, mk(Some(Tvd::D3), 1, Some(1))),
        (Td::D3, ext3, 1, mk(Some(Tvd::D3), 0, Some(0))),
        (Td::D3, ext3, 8, mk(Some(Tvd::D3), 0, Some(2))),
        (Td::D1, ext1_4, 4, mk(Some(Tvd::D1), 0, Some(2))),
        (Td::D1, ext1_4, 4, mk(None, 0, Some(2))),
        (Td::D1, ext1_4, 4, mk(Some(Tvd::D1), 1, Some(1))),
        (Td::D2, sq4, 4, mk(Some(Tvd::D2), 0, Some(2))),
        (Td::D2, sq4, 4, mk(Some(Tvd::D2), 1, Some(2))),
    ] {
        assert!(
            matches!(resolve_texture_view_range(dim, ext, 2, layers, &desc), Err(Dx12Error::InvalidArgument(_))),
            "expected InvalidArgument for dim={dim:?} desc={desc:?}"
        );
    }
}

#[test]
fn unpolled_submitted_buffer_copy_drops_sync_state_without_cycle() {
    use std::sync::{Arc, Mutex, Weak};

    use crate::dx12::{BufferMapState, Dx12Instance};
    use crate::types::{
        BufferAsyncError, BufferDescriptor, BufferUsages, CommandEncoderDescriptor,
        DeviceDescriptor, InstanceFlags, MapMode, RequestAdapterOptions,
    };

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_buffer_sync_weak_cycle"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    let sync_weak = Arc::downgrade(&device.sync);
    assert_eq!(Weak::strong_count(&sync_weak), 2);

    let src = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create src buffer");
    let dst = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create dst buffer");
    let staged = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
        .expect("create staged default buffer");
    assert_eq!(Weak::strong_count(&sync_weak), 2);

    queue.write_buffer(&src, 0, &[0xABu8; 64]).expect("stage write_buffer");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder");
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, 64).expect("record copy_buffer_to_buffer");
    queue.submit([enc.finish().expect("finish encoder")]).expect("submit without poll");
    queue.write_buffer(&src, 0, &[0xCDu8; 64]).expect("stage unsubmitted write_buffer");
    assert_eq!(Weak::strong_count(&sync_weak), 2);

    // Drop device, queue, and src without polling while dst/staged remain alive; Dx12SyncState
    // must drop synchronously despite retained in-flight and staged buffer handles.
    drop((device, queue, src));
    assert_eq!(Weak::strong_count(&sync_weak), 0);

    assert!(matches!(dst.upgrade_sync(), Err(Dx12Error::DeviceLost(_))));
    let map_res = Arc::new(Mutex::new(None));
    let map_res_cb = Arc::clone(&map_res);
    dst.map_async(MapMode::Read, 0..64, move |res| {
        *map_res_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(*map_res.lock().unwrap(), Some(Err(BufferAsyncError)));
    assert_eq!(dst.map_state(), BufferMapState::Unmapped);
    let submit_map_res = Arc::new(Mutex::new(None));
    let submit_map_res_cb = Arc::clone(&submit_map_res);
    dst.map_buffer_on_submit(MapMode::Read, 0..64, move |res| {
        *submit_map_res_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(*submit_map_res.lock().unwrap(), Some(Err(BufferAsyncError)));
    assert!(staged.unmap().is_ok());
    assert_eq!(staged.map_state(), BufferMapState::Unmapped);
    dst.destroy();
    assert_eq!(dst.map_state(), BufferMapState::Destroyed);
    drop((dst, staged, instance));
}

#[test]
fn pending_map_on_submit_fails_cleanly_when_device_drops_without_submit() {
    use std::sync::{Arc, Mutex, Weak};

    use crate::dx12::{BufferMapState, Dx12Instance};
    use crate::types::{
        BufferAsyncError, BufferDescriptor, BufferUsages, DeviceDescriptor, InstanceFlags, MapMode,
        RequestAdapterOptions,
    };

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_pending_map_teardown"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    let sync_weak = Arc::downgrade(&device.sync);

    let buf = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback buffer");
    let pending_res = Arc::new(Mutex::new(None));
    let pending_res_cb = Arc::clone(&pending_res);
    buf.map_buffer_on_submit(MapMode::Read, 0..64, move |res| {
        *pending_res_cb.lock().unwrap() = Some(res);
    });
    assert!(matches!(buf.map_state(), BufferMapState::PendingMap { .. }));
    assert!(pending_res.lock().unwrap().is_none());
    assert_eq!(Weak::strong_count(&sync_weak), 2);

    // Drop device and queue with no subsequent submission; teardown must drop Dx12SyncState and
    // fail the unsubmitted map callback instead of leaving `buf` stuck in `PendingMap`.
    drop((device, queue));
    assert_eq!(Weak::strong_count(&sync_weak), 0);
    assert_eq!(*pending_res.lock().unwrap(), Some(Err(BufferAsyncError)));
    assert_eq!(buf.map_state(), BufferMapState::Unmapped);

    let after_res = Arc::new(Mutex::new(None));
    let after_res_cb = Arc::clone(&after_res);
    buf.map_async(MapMode::Read, 0..64, move |res| {
        *after_res_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(*after_res.lock().unwrap(), Some(Err(BufferAsyncError)));
    assert_eq!(buf.map_state(), BufferMapState::Unmapped);
    drop((buf, instance));
}

#[test]
fn upload_ring_has_staged_tracks_buffer_texture_and_flush() {
    use crate::dx12::Dx12Instance;
    use crate::types::{
        BufferDescriptor, BufferUsages, DeviceDescriptor, InstanceFlags, RequestAdapterOptions,
        TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
    };

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_upload_ring_has_staged"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    let ring = &device.sync.upload_ring;
    assert!(!ring.has_staged());

    let dst = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create default buffer");
    queue.write_buffer(&dst, 0, &[]).expect("empty buffer write");
    assert!(!ring.has_staged());

    queue.write_buffer(&dst, 0, &[1, 2, 3, 4]).expect("stage buffer write");
    assert!(ring.has_staged());
    queue.submit([]).expect("flush staged buffer write");
    assert!(!ring.has_staged());

    let tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create texture");
    queue
        .write_texture(
            &tex,
            0,
            Origin3d::ZERO,
            &[0xAA; 64],
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
            Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        )
        .expect("stage texture write");
    assert!(ring.has_staged());
    queue.submit([]).expect("flush staged texture write");
    assert!(!ring.has_staged());
}

#[test]
fn staged_upload_guard_recycles_and_caps_copies_capacity() {
    use super::ring::STAGED_COPIES_RETAIN_CAP;
    use super::UploadRing;

    let ring = UploadRing::new();
    assert_eq!(ring.staged_buf_for_test().0, 0);
    assert_eq!(ring.drop_empty_guard_with_capacity_for_test(0), 0);

    let cap = ring.drop_empty_guard_with_capacity_for_test(16);
    assert!(cap >= 16 && cap <= STAGED_COPIES_RETAIN_CAP);
    let ptr = ring.staged_buf_for_test().1;

    // A smaller recycled vector must not displace a larger retained buffer.
    assert_eq!(ring.drop_empty_guard_with_capacity_for_test(4), cap);
    assert_eq!(ring.staged_buf_for_test().1, ptr);

    // An oversized burst vector is shrunk to the retain cap before recycling.
    let capped = ring.drop_empty_guard_with_capacity_for_test(STAGED_COPIES_RETAIN_CAP * 4);
    assert!(capped >= cap && capped <= STAGED_COPIES_RETAIN_CAP);
}

#[test]
fn upload_ring_batches_copy_dest_barriers_and_reuses_staged_vec() {
    use crate::dx12::Dx12Instance;
    use crate::types::{
        BufferDescriptor, BufferUsages, DeviceDescriptor, InstanceFlags, RequestAdapterOptions,
        TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
    };
    use crate::win_com::d3d12::D3D12_RESOURCE_STATE_COPY_DEST;

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_upload_ring_batched_barriers"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    let ring = &device.sync.upload_ring;
    let mk_buf = || {
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
            .expect("create default buffer")
    };
    let (buf_a, buf_b, buf_c) = (mk_buf(), mk_buf(), mk_buf());
    let tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create texture");
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) };
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };

    // 6 staged copies across 4 unique destinations (buf_a and tex repeated) -> 1 ResourceBarrier
    // call with 4 deduplicated transitions.
    queue.write_buffer(&buf_a, 0, &[1, 2, 3, 4]).expect("a1");
    queue.write_buffer(&buf_b, 0, &[5, 6, 7, 8]).expect("b");
    queue.write_buffer(&buf_a, 4, &[9, 10, 11, 12]).expect("a2");
    queue.write_buffer(&buf_c, 0, &[13, 14, 15, 16]).expect("c");
    queue.write_texture(&tex, 0, Origin3d::ZERO, &[0xAA; 64], layout, ext).expect("t1");
    queue.write_texture(&tex, 0, Origin3d::ZERO, &[0xBB; 64], layout, ext).expect("t2");
    let (cap1, ptr1) = ring.staged_buf_for_test();
    assert!(cap1 >= 6);

    queue.submit([]).expect("flush batch 1");
    assert_eq!(ring.last_barrier_batch_for_test(), (1, 4));
    assert_eq!(ring.staged_buf_for_test(), (cap1, ptr1));
    assert_eq!(buf_a.committed_state(), D3D12_RESOURCE_STATE_COPY_DEST);
    assert_eq!(tex.committed_subresource_state(0), D3D12_RESOURCE_STATE_COPY_DEST);

    // Re-writing already-COPY_DEST destinations reuses the exact staged Vec and emits 0 barriers.
    queue.write_buffer(&buf_a, 0, &[0; 4]).expect("a3");
    queue.write_texture(&tex, 0, Origin3d::ZERO, &[0xCC; 64], layout, ext).expect("t3");
    assert_eq!(ring.staged_buf_for_test(), (cap1, ptr1));
    queue.submit([]).expect("flush batch 2");
    assert_eq!(ring.last_barrier_batch_for_test(), (0, 0));
    assert_eq!(ring.staged_buf_for_test(), (cap1, ptr1));
}

#[test]
fn upload_ring_trim_keeps_one_warm_slab_and_preserves_in_flight() {
    use super::UploadRing;
    use super::ring::{MAX_RECYCLED_SLABS, TRIM_RETAIN_SLABS, UPLOAD_SLAB_SIZE};
    use crate::dx12::Dx12Instance;
    use crate::types::{DeviceDescriptor, InstanceFlags, RequestAdapterOptions};

    assert_eq!(UPLOAD_SLAB_SIZE, 2 * 1024 * 1024);
    assert_eq!(MAX_RECYCLED_SLABS, 2);
    assert_eq!(TRIM_RETAIN_SLABS, 1);

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, _queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_upload_ring_trim"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    let ring = UploadRing::new();
    let raw = &device.raw;

    ring.trim();
    assert_eq!(ring.stats().recycled_slabs, 0);

    // Seal 4 pooled slabs; retiring 1..=3 caps recycled slabs at 2 while serial 4 stays in flight.
    for serial in 1..=4u64 {
        drop(ring.alloc_upload_slice(raw, 64, 16).expect("alloc pooled slab"));
        ring.seal_active_serial(serial);
    }
    ring.retire_up_to(3);
    let s = ring.stats();
    assert_eq!((s.active_slabs, s.in_flight_slabs, s.recycled_slabs), (0, 1, MAX_RECYCLED_SLABS));

    // trim() keeps 1 warm slab, never drops the in-flight slab, and is idempotent.
    ring.trim();
    let s = ring.stats();
    assert_eq!((s.active_slabs, s.in_flight_slabs, s.recycled_slabs), (0, 1, TRIM_RETAIN_SLABS));
    ring.trim();
    assert_eq!(ring.stats().recycled_slabs, TRIM_RETAIN_SLABS);

    // Retiring serial 4 refills recycled to 2; an oversized transient slice stays active (does not
    // consume a recycled slab), survives trim(), and drops immediately when retired.
    ring.retire_up_to(4);
    let pinned = ring
        .alloc_upload_slice(raw, UPLOAD_SLAB_SIZE / 2 + 256, 256)
        .expect("alloc oversized transient slab");
    assert_eq!((ring.stats().active_slabs, ring.stats().recycled_slabs), (1, MAX_RECYCLED_SLABS));
    ring.trim();
    let s = ring.stats();
    assert_eq!((s.active_slabs, s.in_flight_slabs, s.recycled_slabs), (1, 0, TRIM_RETAIN_SLABS));
    drop(pinned);
    ring.seal_active_serial(5);
    ring.retire_up_to(5);
    let s = ring.stats();
    assert_eq!((s.active_slabs, s.in_flight_slabs, s.recycled_slabs), (0, 0, TRIM_RETAIN_SLABS));

    // An allocation at exact `UPLOAD_SLAB_SIZE / 2` (1 MiB) stays pooled on a grown slab (leaving
    // the smaller 256 KiB warm slab untouched); retiring pools it and `trim()` drops it back to 1.
    let half = ring.alloc_upload_slice(raw, UPLOAD_SLAB_SIZE / 2, 256).expect("alloc half-slab");
    assert_eq!((ring.stats().active_slabs, ring.stats().recycled_slabs), (1, TRIM_RETAIN_SLABS));
    drop(half);
    ring.seal_active_serial(6);
    ring.retire_up_to(6);
    assert_eq!(ring.stats().recycled_slabs, MAX_RECYCLED_SLABS);
    ring.trim();
    assert_eq!(ring.stats().recycled_slabs, TRIM_RETAIN_SLABS);
}
