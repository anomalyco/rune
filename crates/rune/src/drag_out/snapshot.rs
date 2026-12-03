//! PNG encoding and offscreen GPU drag-image snapshot readback/conversion.

#[cfg(not(target_arch = "wasm32"))]
use super::{DragImage, Placement};

pub(crate) fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)))?;
    if width == 0 || height == 0 || rgba.len() != expected { return None; }
    #[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
    {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut w = enc.write_header().ok()?;
        w.write_image_data(rgba).ok()?;
        w.finish().ok()?;
        Some(out)
    }
    #[cfg(all(target_arch = "wasm32", not(feature = "png")))]
    {
        encode_png_stored(width, height, rgba)
    }
}

/// Minimal dependency-free RGBA8 PNG encoder (uncompressed RFC 1950/1951 stored deflate blocks
/// with an sRGB Perceptual chunk), used on `wasm32` when the `png` feature is off so
/// `ClipboardImage::from_rgba` and `DragImage::from_rgba` keep working without linking `png`,
/// `fdeflate`, or `miniz_oxide`.
#[cfg(any(test, all(target_arch = "wasm32", not(feature = "png"))))]
pub(crate) fn encode_png_stored(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let row_bytes = usize::try_from(width).ok()?.checked_mul(4)?;
    let h = usize::try_from(height).ok()?;
    let raw_len = row_bytes.checked_add(1)?.checked_mul(h)?;
    if width == 0 || height == 0 || rgba.len() != row_bytes.checked_mul(h)? {
        return None;
    }
    let crc32 = |data: &[u8]| -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        !crc
    };
    let push_chunk = |out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    };

    let mut filtered = Vec::with_capacity(raw_len);
    let (mut s1, mut s2) = (1u32, 0u32);
    for row in rgba.chunks_exact(row_bytes) {
        filtered.push(0);
        s2 += s1;
        if s2 >= 65521 { s2 -= 65521; }
        filtered.extend_from_slice(row);
        for &b in row {
            s1 += u32::from(b);
            if s1 >= 65521 { s1 -= 65521; }
            s2 += s1;
            if s2 >= 65521 { s2 -= 65521; }
        }
    }
    let blocks = filtered.len().div_ceil(65535).max(1);
    let mut zlib = Vec::with_capacity(2 + filtered.len() + blocks * 5 + 4);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut off = 0;
    while off < filtered.len() {
        let chunk = (filtered.len() - off).min(65535);
        let last = u8::from(off + chunk == filtered.len());
        let len = chunk as u16;
        zlib.push(last);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&filtered[off..off + chunk]);
        off += chunk;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut out = Vec::with_capacity(8 + 25 + 13 + 12 + zlib.len() + 12);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    push_chunk(&mut out, *b"IHDR", &ihdr);
    push_chunk(&mut out, *b"sRGB", &[0]); // Perceptual
    push_chunk(&mut out, *b"IDAT", &zlib);
    push_chunk(&mut out, *b"IEND", &[]);
    Some(out)
}

/// Draws the last frame's instances again offscreen and reads back `rect` (window points), so
/// the drag shows what the user grabbed. `None` for formats it can't read back.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn snapshot(gpu: &crate::render::Gpu, renderer: &crate::render::Renderer, size: (u32, u32), scale: f32, clear: [f32; 4], rect: [f32; 4]) -> Option<DragImage> {
    let format = renderer.format();
    let bgra = match format {
        wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Bgra8Unorm => true,
        wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Rgba8Unorm => false,
        _ => return None,
    };
    let px = crop(rect, scale, size)?;
    let [x, y, w, h] = px;
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("drag image"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let readback = rune_staging::Readback::new(&gpu.device, "drag image readback", w, h, 4);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    readback.copy_from_origin(&mut enc, &texture, wgpu::Origin3d { x, y, z: 0 });
    gpu.queue.submit([enc.finish()]);
    readback.buffer().slice(..).map_async(wgpu::MapMode::Read, |_| {});
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).ok()?;
    let mut rgba = readback.try_take_mapped()?;
    to_straight_rgba(&mut rgba, bgra, format.is_srgb());
    let mut image = DragImage::rgba(w, h, &rgba)?.size(w as f32 / scale, h as f32 / scale);
    // The crop rounds out to whole pixels, so the image sits exactly over what was drawn.
    image.placement = Placement::At(x as f32 / scale, y as f32 / scale);
    Some(image)
}

/// `rect` (points) in device pixels, clamped to the frame: x, y, w, h. `None` when empty.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn crop(rect: [f32; 4], scale: f32, size: (u32, u32)) -> Option<[u32; 4]> {
    let x0 = (rect[0] * scale).floor().clamp(0.0, size.0 as f32) as u32;
    let y0 = (rect[1] * scale).floor().clamp(0.0, size.1 as f32) as u32;
    let x1 = ((rect[0] + rect[2]) * scale).ceil().clamp(0.0, size.0 as f32) as u32;
    let y1 = ((rect[1] + rect[3]) * scale).ceil().clamp(0.0, size.1 as f32) as u32;
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

/// Frame pixels are premultiplied, in the surface's channel order. On `*Srgb` targets the bytes
/// hold `srgb_encode(linear_rgb * a)` and must be un-premultiplied in linear light; on non-sRGB
/// targets (`srgb_blend`) they hold `srgb_encode(linear_rgb) * a` and divide directly.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn to_straight_rgba(pixels: &mut [u8], bgra: bool, srgb_target: bool) {
    if bgra {
        for p in pixels.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
    }
    if srgb_target {
        crate::render::surface_alpha::straight_alpha(pixels);
    } else {
        for p in pixels.as_chunks_mut::<4>().0 {
            let a = p[3];
            if a == 0 {
                p[..3].fill(0);
            } else if a != 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                }
            }
        }
    }
}
