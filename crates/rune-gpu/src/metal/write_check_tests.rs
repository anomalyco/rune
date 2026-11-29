use wgpu::{BufferUsages as B, Extent3d, Origin3d, TexelCopyBufferLayout, TextureAspect, TextureDimension, TextureFormat, TextureUsages as T};

use super::bench::gpu;
use super::write_check::{BufferSide, Direction, Place, Target, WriteError, check_buffer_copy, check_texel_copy, check_texture_copy, check_write};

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

/// `rows_per_image` counts block rows, as wgpu-types has it: for a 4×4-block format, two layers
/// of a 16×8 region (4×2 blocks) take `rows_per_image: Some(2)`, and `Some(8)` pads each image
/// to 8 block rows, not 8 texel rows.
#[test]
fn compressed_rows_per_image_counts_block_rows() {
    let bc = Target { format: TextureFormat::Bc1RgbaUnorm, size: Extent3d { width: 64, height: 32, depth_or_array_layers: 4 }, ..rgba(4) };
    let extent = size(16, 8, 2);
    // 32-byte block rows, 2 per image: 64 + 32 + 32 = 128.
    assert_eq!(check(bc, 0, Origin3d::ZERO, extent, layout(0, None, Some(2)), 128), Ok(Some((0..128, 32, 64))));
    assert_eq!(check(bc, 0, Origin3d::ZERO, extent, layout(0, Some(256), Some(8)), 1 << 20), Ok(Some((0..256 * 8 + 256 + 32, 256, 256 * 8))));
    assert_eq!(check(bc, 0, Origin3d::ZERO, extent, layout(0, None, Some(1)), 1 << 20), Err(WriteError::RowsPerImage));
    // A 3D BC texture strides its depth slices the same way.
    let bc3 = Target { dimension: TextureDimension::D3, ..bc };
    assert_eq!(check(bc3, 0, Origin3d { x: 0, y: 0, z: 1 }, size(8, 8, 3), layout(16, Some(16), Some(3)), 16 + 48 * 2 + 32), Ok(Some((16..16 + 48 * 2 + 32, 16, 48))));
}

/// Every write's span and refusal matches wgpu-types' own layout arithmetic, for plain,
/// compressed and non-square-block formats across strides, rows per image, layers and offsets.
#[test]
fn spans_match_wgpu_types_copy_info() {
    use wgpu::wgt::BufferTextureCopyInfoError as E;
    let astc = TextureFormat::Astc { block: wgpu::AstcBlock::B8x5, channel: wgpu::AstcChannel::Unorm };
    let formats = [TextureFormat::R8Unorm, TextureFormat::Rgba8Unorm, TextureFormat::Rgba32Float, TextureFormat::Bc1RgbaUnorm, TextureFormat::Bc7RgbaUnorm, astc];
    let mut cases = 0;
    for format in formats {
        let (bw, bh) = format.block_dimensions();
        let block = format.block_copy_size(None).unwrap();
        for dimension in [TextureDimension::D2, TextureDimension::D3] {
            let target = Target { format, dimension, size: Extent3d { width: 64, height: 40, depth_or_array_layers: 6 }, mips: 1, samples: 1 };
            for (w, h) in [(1, 1), (2, 3), (5, 1), (3, 8)] {
                let dense = w * block;
                for depth in 1..=3 {
                    for bytes_per_row in [None, Some(dense), Some(dense - 1), Some(dense + block), Some(256)] {
                        for rows_per_image in [None, Some(h - 1), Some(h), Some(h * bh), Some(h + 3)] {
                            for offset in [0, 16] {
                                let extent = size(w * bw, h * bh, depth);
                                let l = layout(offset, bytes_per_row, rows_per_image);
                                let want = match l.get_buffer_texture_copy_info(format, TextureAspect::All, &extent) {
                                    Ok(info) => Ok((info.offset as usize, (info.offset + info.bytes_in_copy) as usize, info.row_stride_bytes as usize, info.image_stride_bytes as usize)),
                                    Err(E::InvalidBytesPerRow) => Err(WriteError::BytesPerRow),
                                    Err(E::InvalidRowsPerImage) => Err(WriteError::RowsPerImage),
                                    Err(_) => Err(WriteError::Overflow),
                                };
                                let what = format!("{format:?} {dimension:?} {extent:?} {l:?}");
                                let got = check(target, 0, Origin3d::ZERO, extent, l, 1 << 20).map(|s| { let (b, row, image) = s.unwrap(); (b.start, b.end, row, image) });
                                assert_eq!(got, want, "{what}");
                                if let Ok((_, end, _, _)) = want {
                                    assert_eq!(check(target, 0, Origin3d::ZERO, extent, l, end).map(|s| s.unwrap().0.end), Ok(end), "{what}: exactly enough data");
                                    assert_eq!(check(target, 0, Origin3d::ZERO, extent, l, end - 1), Err(WriteError::DataTooShort), "{what}: one byte short");
                                }
                                cases += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cases, 6 * 2 * 4 * 3 * 5 * 5 * 2);
}

fn place(target: Target, mip: u32, origin: Origin3d) -> Place {
    Place { target, usage: T::COPY_SRC | T::COPY_DST, mip, aspect: TextureAspect::All, origin }
}

fn side(size: u64) -> BufferSide { BufferSide { size, usage: B::COPY_SRC | B::COPY_DST } }

fn texel(target: Target, direction: Direction, l: TexelCopyBufferLayout, extent: Extent3d, len: u64) -> Result<Option<(std::ops::Range<usize>, usize, usize)>, WriteError> {
    check_texel_copy(place(target, 0, Origin3d::ZERO), direction, side(len), l, extent).map(|span| span.map(|s| (s.bytes(), s.row(), s.image())))
}

#[test]
fn buffer_copies_match_wgpu_core() {
    let ok = |from, to, size| check_buffer_copy(side(64), from, side(64), to, size, false);
    assert_eq!(ok(8, 24, Some(16)), Ok(16));
    assert_eq!(ok(32, 0, None), Ok(32), "an unset size is the rest of the source");
    assert_eq!(ok(64, 0, None), Ok(0), "the rest of the source from its end is empty");
    assert_eq!(ok(0, 64, Some(0)), Ok(0), "an empty copy at the end of the destination");
    assert_eq!(ok(0, 0, Some(64)), Ok(64));
    assert_eq!(ok(0, 0, Some(6)), Err(WriteError::UnalignedBuffer));
    assert_eq!(ok(2, 0, Some(8)), Err(WriteError::UnalignedBuffer));
    assert_eq!(ok(0, 2, Some(8)), Err(WriteError::UnalignedBuffer));
    assert_eq!(ok(68, 0, None), Err(WriteError::OutOfBounds), "source offset past the end");
    assert_eq!(ok(68, 0, Some(0)), Err(WriteError::OutOfBounds), "even for an empty copy, as wgpu-core");
    assert_eq!(ok(32, 0, Some(36)), Err(WriteError::OutOfBounds));
    assert_eq!(ok(0, 32, Some(36)), Err(WriteError::OutOfBounds));
    assert_eq!(ok(0, 68, Some(0)), Err(WriteError::OutOfBounds));
    assert_eq!(ok(0, u64::MAX - 3, Some(8)), Err(WriteError::OutOfBounds), "an end past u64::MAX");
    assert_eq!(ok(0, 0, Some(u64::MAX - 3)), Err(WriteError::OutOfBounds));
    assert_eq!(check_buffer_copy(side(64), 0, side(64), 32, Some(16), true), Err(WriteError::SameBuffer));
    let only = |usage| BufferSide { size: 64, usage };
    assert_eq!(check_buffer_copy(only(B::COPY_DST), 0, side(64), 0, Some(4), false), Err(WriteError::Usage));
    assert_eq!(check_buffer_copy(side(64), 0, only(B::COPY_SRC | B::MAP_READ), 0, Some(4), false), Err(WriteError::Usage));
}

#[test]
fn encoder_buffer_texture_copies_add_wgpu_cores_alignment_rules() {
    use Direction::*;
    let t = rgba(2);
    // 256-byte rows: two layers of 4×2 texels, 3 rows per image: 768 + 256 + 16.
    assert_eq!(texel(t, BufferToTexture, layout(0, Some(256), Some(3)), size(4, 2, 2), 1 << 20), Ok(Some((0..1040, 256, 768))));
    assert_eq!(texel(t, TextureToBuffer, layout(0, Some(256), Some(3)), size(4, 2, 2), 1039), Err(WriteError::DataTooShort));
    assert_eq!(texel(t, BufferToTexture, layout(0, Some(16), Some(3)), size(4, 2, 2), 1 << 20), Err(WriteError::UnalignedBytesPerRow), "queue writes allow it");
    assert_eq!(texel(t, BufferToTexture, layout(0, Some(16), None), size(4, 1, 1), 1 << 20), Err(WriteError::UnalignedBytesPerRow), "checked whenever set");
    assert_eq!(texel(t, BufferToTexture, layout(0, None, None), size(4, 1, 1), 16), Ok(Some((0..16, 16, 16))), "one row needs no stride");
    assert_eq!(texel(t, BufferToTexture, layout(0, None, None), size(4, 2, 1), 1 << 20), Err(WriteError::UnspecifiedBytesPerRow));
    assert_eq!(texel(t, BufferToTexture, layout(0, Some(256), None), size(4, 2, 1), 1 << 20), Ok(Some((0..272, 256, 512))), "one image needs no rows per image");
    assert_eq!(texel(t, TextureToBuffer, layout(0, Some(256), None), size(4, 1, 2), 1 << 20), Err(WriteError::UnspecifiedRowsPerImage));
    assert_eq!(texel(t, BufferToTexture, layout(6, None, None), size(1, 1, 1), 64), Err(WriteError::UnalignedOffset));
    assert_eq!(texel(t, BufferToTexture, layout(4, None, None), size(1, 1, 1), 64), Ok(Some((4..8, 4, 4))), "offsets need only the texel size");
    let bc = Target { format: TextureFormat::Bc1RgbaUnorm, ..rgba(2) };
    assert_eq!(texel(bc, BufferToTexture, layout(4, None, None), size(4, 4, 1), 64), Err(WriteError::UnalignedOffset), "a whole 8-byte block");
    assert_eq!(texel(bc, BufferToTexture, layout(8, Some(256), Some(2)), size(8, 8, 2), 1 << 20), Ok(Some((8..8 + 512 + 256 + 16, 256, 512))));
}

#[test]
fn encoder_buffer_texture_copies_check_usage_aspect_and_depth_stencil() {
    use Direction::*;
    let copy = |p: Place, d, len| check_texel_copy(p, d, side(len), layout(0, Some(256), None), size(p.target.size.width, 1, 1)).map(|s| s.is_some());
    let t = rgba(1);
    assert_eq!(check_texel_copy(Place { usage: T::COPY_SRC, ..place(t, 0, Origin3d::ZERO) }, BufferToTexture, side(1 << 20), layout(0, None, None), size(1, 1, 1)), Err(WriteError::Usage));
    assert_eq!(check_texel_copy(place(t, 0, Origin3d::ZERO), TextureToBuffer, BufferSide { size: 64, usage: B::COPY_SRC }, layout(0, None, None), size(1, 1, 1)), Err(WriteError::Usage));
    assert_eq!(check_texel_copy(Place { aspect: TextureAspect::DepthOnly, ..place(t, 0, Origin3d::ZERO) }, BufferToTexture, side(64), layout(0, None, None), size(1, 1, 1)), Err(WriteError::Aspect));
    let depth = |format| Target { format, size: Extent3d { width: 8, height: 1, depth_or_array_layers: 1 }, mips: 1, ..rgba(1) };
    let at = |format, aspect| Place { aspect, ..place(depth(format), 0, Origin3d::ZERO) };
    use TextureAspect::{All, DepthOnly, StencilOnly};
    use TextureFormat::{Depth24Plus, Depth24PlusStencil8, Depth32Float, Depth32FloatStencil8, Stencil8};
    assert_eq!(copy(at(Depth32Float, All), TextureToBuffer, 1 << 20), Ok(true));
    assert_eq!(copy(at(Depth32Float, DepthOnly), BufferToTexture, 1 << 20), Err(WriteError::DepthStencil), "depth32float can't be written from a buffer");
    assert_eq!(copy(at(Depth24Plus, All), TextureToBuffer, 1 << 20), Err(WriteError::DepthStencil));
    assert_eq!(copy(at(Depth24PlusStencil8, DepthOnly), TextureToBuffer, 1 << 20), Err(WriteError::DepthStencil));
    assert_eq!(copy(at(Depth24PlusStencil8, StencilOnly), BufferToTexture, 1 << 20), Ok(true));
    assert_eq!(copy(at(Depth32FloatStencil8, DepthOnly), TextureToBuffer, 1 << 20), Ok(true));
    assert_eq!(copy(at(Depth32FloatStencil8, DepthOnly), BufferToTexture, 1 << 20), Err(WriteError::DepthStencil));
    assert_eq!(copy(at(Depth32FloatStencil8, All), TextureToBuffer, 1 << 20), Err(WriteError::Format), "two aspects at once");
    assert_eq!(copy(at(Stencil8, StencilOnly), BufferToTexture, 1 << 20), Ok(true));
    assert_eq!(check_texel_copy(at(Depth32Float, All), TextureToBuffer, side(64), layout(0, None, None), size(4, 1, 1)), Err(WriteError::PartialCopy), "depth copies whole mips");
    assert_eq!(check_texel_copy(at(Stencil8, StencilOnly), BufferToTexture, side(64), layout(2, None, None), size(8, 1, 1)), Err(WriteError::UnalignedOffset), "depth and stencil offsets are 4-aligned");
    let msaa = Target { samples: 4, mips: 1, size: Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, ..rgba(1) };
    assert_eq!(check_texel_copy(place(msaa, 0, Origin3d::ZERO), TextureToBuffer, side(64), layout(0, None, None), size(1, 1, 1)), Err(WriteError::Multisampled));
}

#[test]
fn an_empty_encoder_copy_is_still_validated() {
    use Direction::*;
    let t = rgba(1);
    for extent in [size(0, 1, 1), size(1, 0, 1), size(1, 1, 0)] {
        assert_eq!(texel(t, BufferToTexture, layout(0, None, None), extent, 0), Ok(None), "{extent:?}");
        assert_eq!(check_texel_copy(place(t, 3, Origin3d::ZERO), BufferToTexture, side(64), layout(0, None, None), extent), Err(WriteError::Mip), "{extent:?}");
        assert_eq!(check_texel_copy(place(t, 0, Origin3d { x: 65, y: 0, z: 0 }), TextureToBuffer, side(64), layout(0, None, None), extent), Err(WriteError::OutOfBounds), "{extent:?}");
        assert_eq!(texel(t, BufferToTexture, layout(2, None, None), extent, 64), Err(WriteError::UnalignedOffset), "{extent:?}");
        assert_eq!(texel(t, BufferToTexture, layout(128, None, None), extent, 64), Err(WriteError::DataTooShort), "{extent:?}: offset past the buffer");
        let p = place(t, 0, Origin3d::ZERO);
        assert_eq!(check_texture_copy(p, p, false, extent), Ok(false), "{extent:?}");
    }
    // Zero layers of a multi-row region still need a stride, as wgpu-core.
    assert_eq!(texel(t, BufferToTexture, layout(0, None, None), size(4, 2, 0), 64), Err(WriteError::UnspecifiedBytesPerRow));
}

#[test]
fn texture_copies_match_wgpu_core() {
    let t = rgba(2);
    let at = |mip, x, y, z| place(t, mip, Origin3d { x, y, z });
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), at(1, 0, 0, 1), false, size(32, 16, 1)), Ok(true));
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), at(1, 1, 0, 1), false, size(32, 16, 1)), Err(WriteError::OutOfBounds), "past mip 1");
    assert_eq!(check_texture_copy(at(3, 0, 0, 0), at(0, 0, 0, 0), false, size(1, 1, 1)), Err(WriteError::Mip));
    assert_eq!(check_texture_copy(at(0, 0, 0, 1), at(0, 0, 0, 0), false, size(4, 4, 2)), Err(WriteError::OutOfBounds), "past the last layer");
    // Within one texture: other layers or another mip are fine, overlapping layers of one mip aren't.
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), at(0, 0, 0, 1), true, size(4, 4, 1)), Ok(true));
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), at(1, 0, 0, 0), true, size(4, 4, 2)), Ok(true));
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), at(0, 8, 8, 0), true, size(4, 4, 1)), Err(WriteError::SameSubresource), "disjoint texels of one layer");
    let t4 = rgba(4);
    assert_eq!(check_texture_copy(place(t4, 0, Origin3d::ZERO), place(t4, 0, Origin3d { x: 0, y: 0, z: 1 }), true, size(4, 4, 2)), Err(WriteError::SameSubresource), "layers 0..2 onto 1..3");
    assert_eq!(check_texture_copy(place(t4, 0, Origin3d::ZERO), place(t4, 0, Origin3d { x: 0, y: 0, z: 2 }), true, size(4, 4, 2)), Ok(true), "layers 0..2 onto 2..4");
    let three = Target { dimension: TextureDimension::D3, size: Extent3d { width: 16, height: 16, depth_or_array_layers: 8 }, ..rgba(1) };
    let at3 = |z| place(three, 0, Origin3d { x: 0, y: 0, z });
    assert_eq!(check_texture_copy(at3(0), at3(1), true, size(4, 4, 4)), Ok(true), "wgpu-core counts a 3D copy as one layer at origin.z");
    assert_eq!(check_texture_copy(at3(2), at3(2), true, size(4, 4, 4)), Err(WriteError::SameSubresource));
    // Formats, sample counts, aspects and usage.
    let srgb = Target { format: TextureFormat::Rgba8UnormSrgb, ..t };
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), place(srgb, 0, Origin3d::ZERO), false, size(4, 4, 1)), Ok(true), "sRGB twins copy");
    let bgra = Target { format: TextureFormat::Bgra8Unorm, ..t };
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), place(bgra, 0, Origin3d::ZERO), false, size(4, 4, 1)), Err(WriteError::Formats));
    let msaa = Target { samples: 4, mips: 1, ..rgba(1) };
    assert_eq!(check_texture_copy(place(rgba(1), 0, Origin3d::ZERO), place(msaa, 0, Origin3d::ZERO), false, size(64, 32, 1)), Err(WriteError::Samples));
    assert_eq!(check_texture_copy(place(msaa, 0, Origin3d::ZERO), place(msaa, 0, Origin3d { x: 0, y: 0, z: 0 }), false, size(64, 32, 1)), Ok(true), "whole multisampled copies");
    assert_eq!(check_texture_copy(place(msaa, 0, Origin3d::ZERO), place(msaa, 0, Origin3d::ZERO), false, size(32, 32, 1)), Err(WriteError::PartialCopy));
    let ds = Target { format: TextureFormat::Depth24PlusStencil8, mips: 1, ..rgba(1) };
    let whole = size(64, 32, 1);
    assert_eq!(check_texture_copy(place(ds, 0, Origin3d::ZERO), place(ds, 0, Origin3d::ZERO), false, whole), Ok(true));
    let depth_only = Place { aspect: TextureAspect::DepthOnly, ..place(ds, 0, Origin3d::ZERO) };
    assert_eq!(check_texture_copy(depth_only, place(ds, 0, Origin3d::ZERO), false, whole), Err(WriteError::PartialAspect));
    let d32 = Target { format: TextureFormat::Depth32Float, ..ds };
    let d32_depth = Place { aspect: TextureAspect::DepthOnly, ..place(d32, 0, Origin3d::ZERO) };
    assert_eq!(check_texture_copy(d32_depth, d32_depth, false, whole), Ok(true), "depth-only is all of depth32float");
    assert_eq!(check_texture_copy(Place { aspect: TextureAspect::StencilOnly, ..at(0, 0, 0, 0) }, at(0, 0, 0, 1), false, size(4, 4, 1)), Err(WriteError::Aspect));
    assert_eq!(check_texture_copy(Place { usage: T::COPY_DST, ..at(0, 0, 0, 0) }, at(0, 0, 0, 1), false, size(4, 4, 1)), Err(WriteError::Usage));
    assert_eq!(check_texture_copy(at(0, 0, 0, 0), Place { usage: T::COPY_SRC | T::TEXTURE_BINDING, ..at(0, 0, 0, 1) }, false, size(4, 4, 1)), Err(WriteError::Usage));
}
