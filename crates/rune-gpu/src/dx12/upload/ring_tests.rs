use super::{plan_staged_texture_write, resolve_texture_copy_plane, StagedTextureWritePlan};
use crate::dx12::Dx12Error;
use crate::types::{
    Extent3d, Origin3d, TexelCopyBufferLayout, TextureAspect as Ta, TextureDimension as Td,
    TextureFormat as Tf,
};
use crate::win_com::DXGI_FORMAT;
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
