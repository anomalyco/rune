//! Offscreen GPU drag-image snapshot readback/conversion.

#[cfg(not(target_arch = "wasm32"))]
use super::DragImage;

/// Draws the last frame's instances again offscreen and reads back `rect` (window points), so
/// the drag shows what the user grabbed. `None` for formats it can't read back.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn snapshot(gpu: &crate::render::Gpu, renderer: &crate::render::Renderer, size: (u32, u32), scale: f32, clear: [f32; 4], rect: [f32; 4]) -> Option<DragImage> {
    let format = renderer.format();
    let bgra = match format {
        rune_gpu::TextureFormat::Bgra8UnormSrgb | rune_gpu::TextureFormat::Bgra8Unorm => true,
        rune_gpu::TextureFormat::Rgba8UnormSrgb | rune_gpu::TextureFormat::Rgba8Unorm => false,
        _ => return None,
    };
    let px = crop(rect, scale, size)?;
    let [x, y, w, h] = px;
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("drag image"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let readback = rune_staging::Readback::new(&gpu.device, "drag image readback", w, h, 4);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    readback.copy_from_origin(&mut enc, &texture, rune_gpu::Origin3d { x, y, z: 0 });
    renderer.submit(&gpu.queue, enc);
    readback.buffer().slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok()?;
    let mut rgba = readback.try_take_mapped()?;
    to_straight_rgba(&mut rgba, bgra, format.is_srgb());
    // The crop rounds out to whole pixels, so the image sits exactly over what was drawn.
    Some(DragImage::rgba(w, h, &rgba)?.size(w as f32 / scale, h as f32 / scale).at_origin(x as f32 / scale, y as f32 / scale))
}

/// `rect` (points) in device pixels, clamped to the frame: x, y, w, h. `None` when empty.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn crop(rect: [f32; 4], scale: f32, size: (u32, u32)) -> Option<[u32; 4]> {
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
#[doc(hidden)] pub fn to_straight_rgba(pixels: &mut [u8], bgra: bool, srgb_target: bool) {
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
