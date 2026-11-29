use wgpu::{Extent3d, Origin3d, TexelCopyBufferLayout, TextureAspect, TextureDimension, TextureFormat};

use super::bench::gpu;
use super::write_check::{Target, WriteError, check_write};

/// A 64×32 RGBA8 2D texture with 4 layers and 3 mips.
fn rgba(layers: u32) -> Target {
    Target {
        format: TextureFormat::Rgba8Unorm,
        dimension: TextureDimension::D2,
        size: Extent3d { width: 64, height: 32, depth_or_array_layers: layers },
        mips: 3,
        samples: 1,
    }
}

fn size(width: u32, height: u32, depth: u32) -> Extent3d { Extent3d { width, height, depth_or_array_layers: depth } }

fn layout(offset: u64, bytes_per_row: Option<u32>, rows_per_image: Option<u32>) -> TexelCopyBufferLayout {
    TexelCopyBufferLayout { offset, bytes_per_row, rows_per_image }
}

fn check(target: Target, mip: u32, at: Origin3d, extent: Extent3d, layout: TexelCopyBufferLayout, len: usize) -> Result<Option<(std::ops::Range<usize>, usize, usize)>, WriteError> {
    check_write(target, mip, TextureAspect::All, at, extent, layout, len).map(|span| span.map(|s| (s.bytes(), s.row(), s.image())))
}

#[test]
fn a_full_tightly_packed_write_spans_every_byte() {
    let len = 64 * 4 * 32;
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(64, 32, 1), layout(0, Some(256), None), len), Ok(Some((0..len, 256, 256 * 32))));
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(64, 32, 1), layout(0, None, None), len), Ok(Some((0..len, 256, 256 * 32))), "unset strides are tightly packed");
}

#[test]
fn a_partial_write_reads_up_to_its_last_texel_only() {
    // 3 rows of 2 texels at a 40-byte stride after a 12-byte offset: 12 + 2 * 40 + 8 = 100.
    let at = Origin3d { x: 10, y: 5, z: 2 };
    assert_eq!(check(rgba(4), 0, at, size(2, 3, 1), layout(12, Some(40), None), 100), Ok(Some((12..100, 40, 120))));
    assert_eq!(check(rgba(4), 0, at, size(2, 3, 1), layout(12, Some(40), None), 99), Err(WriteError::DataTooShort));
}

#[test]
fn short_data_is_refused() {
    let len = 64 * 4 * 32;
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(64, 32, 1), layout(0, Some(256), None), len - 1), Err(WriteError::DataTooShort));
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(1, 1, 1), layout(0, None, None), 0), Err(WriteError::DataTooShort), "empty data");
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(1, 1, 1), layout(4, None, None), 4), Err(WriteError::DataTooShort), "offset at the end");
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(1, 1, 1), layout(100, None, None), 4), Err(WriteError::DataTooShort), "offset past the end");
}

#[test]
fn overflowing_offsets_and_strides_are_refused() {
    let one = size(1, 1, 1);
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, one, layout(u64::MAX, None, None), 16), Err(WriteError::Overflow));
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, one, layout(u64::MAX - 4, None, None), 16), Err(WriteError::DataTooShort), "ends at u64::MAX");
    // A huge stride times a huge rows_per_image times layers overflows u64.
    let target = Target { size: Extent3d { width: 64, height: 32, depth_or_array_layers: u32::MAX }, ..rgba(1) };
    let at = Origin3d::ZERO;
    assert_eq!(check(target, 0, at, size(1, 2, u32::MAX), layout(0, Some(u32::MAX), Some(u32::MAX)), usize::MAX), Err(WriteError::Overflow));
}

#[test]
fn a_region_past_the_mip_is_refused() {
    let data = 1 << 20;
    let packed = layout(0, None, None);
    assert_eq!(check(rgba(1), 0, Origin3d { x: 63, y: 0, z: 0 }, size(2, 1, 1), packed, data), Err(WriteError::OutOfBounds), "past the width");
    assert_eq!(check(rgba(1), 0, Origin3d { x: 0, y: 31, z: 0 }, size(1, 2, 1), packed, data), Err(WriteError::OutOfBounds), "past the height");
    assert_eq!(check(rgba(1), 0, Origin3d { x: u32::MAX, y: 0, z: 0 }, size(2, 1, 1), packed, data), Err(WriteError::OutOfBounds), "x + width wraps u32");
    assert_eq!(check(rgba(1), 0, Origin3d { x: 0, y: u32::MAX, z: 0 }, size(1, 2, 1), packed, data), Err(WriteError::OutOfBounds), "y + height wraps u32");
    // Mip 1 of 64×32 is 32×16, mip 2 is 16×8.
    assert!(check(rgba(1), 1, Origin3d::ZERO, size(32, 16, 1), packed, data).unwrap().is_some());
    assert_eq!(check(rgba(1), 1, Origin3d::ZERO, size(33, 16, 1), packed, data), Err(WriteError::OutOfBounds));
    assert_eq!(check(rgba(1), 2, Origin3d { x: 0, y: 8, z: 0 }, size(1, 1, 1), packed, data), Err(WriteError::OutOfBounds));
}

#[test]
fn a_bad_mip_or_layer_is_refused() {
    let data = 1 << 20;
    let packed = layout(0, None, None);
    assert_eq!(check(rgba(4), 3, Origin3d::ZERO, size(1, 1, 1), packed, data), Err(WriteError::Mip));
    assert_eq!(check(rgba(4), u32::MAX, Origin3d::ZERO, size(1, 1, 1), packed, data), Err(WriteError::Mip));
    assert_eq!(check(rgba(4), 0, Origin3d { x: 0, y: 0, z: 4 }, size(1, 1, 1), packed, data), Err(WriteError::OutOfBounds), "layer past the last");
    assert_eq!(check(rgba(4), 0, Origin3d { x: 0, y: 0, z: 3 }, size(1, 1, 2), layout(0, Some(4), Some(1)), data), Err(WriteError::OutOfBounds), "layers run past the last");
    assert_eq!(check(rgba(4), 0, Origin3d { x: 0, y: 0, z: u32::MAX }, size(1, 1, 2), layout(0, Some(4), Some(1)), data), Err(WriteError::OutOfBounds), "z + layers wraps u32");
    assert!(check(rgba(4), 0, Origin3d { x: 0, y: 0, z: 3 }, size(1, 1, 1), packed, data).unwrap().is_some(), "the last layer");
}

#[test]
fn a_3d_texture_bounds_depth_by_its_mip() {
    let target = Target { dimension: TextureDimension::D3, size: Extent3d { width: 16, height: 16, depth_or_array_layers: 8 }, ..rgba(1) };
    let data = 1 << 20;
    let packed = layout(0, Some(64), Some(16));
    assert!(check(target, 0, Origin3d::ZERO, size(16, 16, 8), packed, data).unwrap().is_some());
    assert!(check(target, 1, Origin3d::ZERO, size(8, 8, 4), layout(0, Some(32), Some(8)), data).unwrap().is_some());
    assert_eq!(check(target, 1, Origin3d::ZERO, size(8, 8, 5), layout(0, Some(32), Some(8)), data), Err(WriteError::OutOfBounds));
}

#[test]
fn multi_layer_writes_span_rows_per_image() {
    // 2 layers of 4×2 texels: 16-byte rows, 3 rows per image, so 48 * 1 + 16 * 1 + 16 = 80.
    let extent = size(4, 2, 2);
    assert_eq!(check(rgba(4), 0, Origin3d::ZERO, extent, layout(0, Some(16), Some(3)), 80), Ok(Some((0..80, 16, 48))));
    assert_eq!(check(rgba(4), 0, Origin3d::ZERO, extent, layout(0, Some(16), Some(3)), 79), Err(WriteError::DataTooShort));
    assert_eq!(check(rgba(4), 0, Origin3d::ZERO, extent, layout(0, Some(16), Some(1)), 1 << 20), Err(WriteError::RowsPerImage));
    assert_eq!(check(rgba(4), 0, Origin3d::ZERO, extent, layout(0, Some(16), None), 64), Ok(Some((0..64, 16, 32))), "unset rows_per_image is the region's height");
}

#[test]
fn a_short_bytes_per_row_is_refused() {
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(4, 2, 1), layout(0, Some(15), None), 1 << 20), Err(WriteError::BytesPerRow));
    assert_eq!(check(rgba(1), 0, Origin3d::ZERO, size(4, 1, 1), layout(0, Some(15), None), 1 << 20), Err(WriteError::BytesPerRow), "even for one row, as wgpu-core");
    assert_eq!(check(rgba(4), 0, Origin3d::ZERO, size(4, 1, 2), layout(0, Some(0), Some(1)), 1 << 20), Err(WriteError::BytesPerRow));
}

#[test]
fn an_empty_region_writes_nothing() {
    for extent in [size(0, 1, 1), size(1, 0, 1), size(1, 1, 0)] {
        assert_eq!(check(rgba(1), 7, Origin3d { x: u32::MAX, y: 0, z: 0 }, extent, layout(u64::MAX, Some(0), None), 0), Ok(None));
    }
}

#[test]
fn compressed_and_uncopyable_formats() {
    let bc = Target { format: TextureFormat::Bc1RgbaUnorm, ..rgba(1) };
    // 8 bytes per 4×4 block: 16×8 texels is 4×2 blocks of 32-byte rows.
    assert_eq!(check(bc, 0, Origin3d { x: 4, y: 4, z: 0 }, size(16, 8, 1), layout(0, None, None), 64), Ok(Some((0..64, 32, 64))));
    assert_eq!(check(bc, 0, Origin3d { x: 2, y: 0, z: 0 }, size(4, 4, 1), layout(0, None, None), 64), Err(WriteError::Unaligned));
    assert_eq!(check(bc, 0, Origin3d::ZERO, size(4, 3, 1), layout(0, None, None), 64), Err(WriteError::Unaligned));
    // Mip 2 of a 12×12 texture is 3×3 texels, which rounds up to one whole block.
    let small = Target { size: Extent3d { width: 12, height: 12, depth_or_array_layers: 1 }, ..bc };
    assert!(check(small, 2, Origin3d::ZERO, size(4, 4, 1), layout(0, None, None), 8).unwrap().is_some());
    let depth_stencil = Target { format: TextureFormat::Depth24PlusStencil8, ..rgba(1) };
    assert_eq!(check_write(depth_stencil, 0, TextureAspect::All, Origin3d::ZERO, size(1, 1, 1), layout(0, None, None), 64), Err(WriteError::Format));
    assert!(check_write(depth_stencil, 0, TextureAspect::StencilOnly, Origin3d::ZERO, size(1, 1, 1), layout(0, None, None), 64).unwrap().is_some());
    let msaa = Target { samples: 4, mips: 1, ..rgba(1) };
    assert_eq!(check(msaa, 0, Origin3d::ZERO, size(1, 1, 1), layout(0, None, None), 64), Err(WriteError::Multisampled));
}

/// `Queue::write_texture` with too few bytes panics as wgpu's validation would, instead of
/// `replaceRegion` reading past the end of the data.
#[test]
#[should_panic(expected = "DataTooShort")]
fn queue_write_texture_refuses_short_data() {
    let (device, queue) = gpu();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: size(64, 64, 1),
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(texture.as_image_copy(), &[0; 4], layout(0, Some(64 * 4), None), texture.size());
}
