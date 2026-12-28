//! Real-GPU tests for `PolygonBuffer`, `LightRenderer::render_with_polygons`, and `Prim::ring`.
//! Skips cleanly when no adapter is found and `RUNE_ALLOW_NO_GPU=1` is set.

use rune::render::Gpu;
use rune_light::{Gi, Light, LightRenderer, PolygonBuffer, Prim, Scene, Settings, cpu};

const W: u32 = 160;
const H: u32 = 120;
const CLAMP: f32 = 256.0;

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x3ff);
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let v = (mant as f32) * 2.0f32.powi(-24);
        return if sign != 0 { -v } else { v };
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7f80_0000 | (mant << 13));
    }
    f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
}

fn make_tex(device: &rune_gpu::Device, queue: &rune_gpu::Queue, format: rune_gpu::TextureFormat) -> rune_gpu::TextureView {
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: None,
        size: rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    drop(enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
        })],
        ..Default::default()
    }));
    queue.submit([enc.finish()]);
    view
}

fn read_rgba16f(device: &rune_gpu::Device, queue: &rune_gpu::Queue, tex: &rune_gpu::Texture, w: u32, h: u32) -> Vec<[f32; 4]> {
    let row_bytes = w * 8;
    let padded = row_bytes.div_ceil(256) * 256;
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("poly readback"),
        size: u64::from(padded * h),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
        },
        rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let data = slice.get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h as usize {
        let row = &data[y * padded as usize..y * padded as usize + row_bytes as usize];
        for px in row.as_chunks::<8>().0 {
            let f = |i: usize| f16_to_f32(u16::from_le_bytes([px[i], px[i + 1]]));
            out.push([f(0), f(2), f(4), f(6)]);
        }
    }
    drop(data);
    buf.unmap();
    out
}

#[test]
fn gpu_field_matches_cpu_for_polygons_holes_rotated_rects_and_rings() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let base = make_tex(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba16Float);
    let text = make_tex(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba16Float);
    let target = make_tex(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut renderer = LightRenderer::new(&gpu.device, &gpu.queue, W, H, rune_gpu::TextureFormat::Rgba8Unorm);

    let mut polys = PolygonBuffer::new();
    let l_shape = polys
        .push_polygon(&[[8.0, 8.0], [28.0, 8.0], [28.0, 28.0], [48.0, 28.0], [48.0, 48.0], [8.0, 48.0]])
        .floating(2.0, 14.0)
        .bevel(3.0, 1.5);
    let outer = [[60.0, 10.0], [104.0, 10.0], [104.0, 54.0], [60.0, 54.0]];
    let hole = [[72.0, 22.0], [92.0, 22.0], [92.0, 42.0], [72.0, 42.0]];
    let frame = polys.push_contours(&[&outer, &hole]).raised(18.0).bevel(2.0, 1.0);
    let diamond = polys.push_rotated_rect(134.0, 36.0, 24.0, 14.0, 0.6).raised(10.0);
    let ring = Prim::ring(52.0, 88.0, 12.0, 24.0).raised(16.0).bevel(2.0, 1.0);
    let prims = [l_shape, frame, diamond, ring];

    let lights = [Light::point(82.0, 32.0, 10.0).radius(1.0)];
    let scene = Scene { prims: &prims, lights: &lights, settings: Settings::default(), emission: None };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.render_with_polygons(&gpu.device, &gpu.queue, &mut enc, &scene, &polys, &base, &text, &target));
    gpu.queue.submit([enc.finish()]);

    let (fw, fh) = renderer.field_size();
    let field_tex = renderer.inspect().field.texture().clone();
    let field = read_rgba16f(&gpu.device, &gpu.queue, &field_tex, fw, fh);
    for fy in 0..fh {
        for fx in 0..fw {
            let p = [(fx as f32 + 0.5) * 2.0, (fy as f32 + 0.5) * 2.0];
            let want = cpu::field_with_polygons(&prims, &polys, p)[0].min(CLAMP);
            let got = field[(fy * fw + fx) as usize][0];
            let tol = 0.05 + want.abs() * 0.002;
            assert!((got - want).abs() <= tol, "field ({fx}, {fy}) p={p:?}: got {got}, want {want}");
        }
    }

    // Light sits inside the hollow square frame's hole: lit inside, shadowed outside.
    let vis_tex = renderer.visibility_texture().clone();
    let vis = read_rgba16f(&gpu.device, &gpu.queue, &vis_tex, fw, fh);
    let vis_at = |x: u32, y: u32| vis[((y / 2) * fw + (x / 2)) as usize][0];
    assert!(vis_at(86, 32) > 0.95, "expected hole interior lit, got {}", vis_at(86, 32));
    assert!(vis_at(114, 32) < 0.05, "expected outside hollow frame shadowed, got {}", vis_at(114, 32));

    // Calling `render` without polygons safely ignores `FLAG_POLYGON` primitives (no OOB read).
    let poly_only = [l_shape, frame, diamond];
    let scene_no_poly = Scene { prims: &poly_only, lights: &lights, settings: Settings::default(), emission: None };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.render(&gpu.device, &gpu.queue, &mut enc, &scene_no_poly, &base, &text, &target));
    gpu.queue.submit([enc.finish()]);
    let field_empty = read_rgba16f(&gpu.device, &gpu.queue, &field_tex, fw, fh);
    assert!(field_empty.iter().all(|px| (px[0] - CLAMP).abs() < 0.5));
}

#[test]
fn polygon_gi_emission_buffer_growth_and_idle_release() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let base = make_tex(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba16Float);
    let text = make_tex(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba16Float);
    let target = make_tex(&gpu.device, &gpu.queue, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut renderer = LightRenderer::new(&gpu.device, &gpu.queue, W, H, rune_gpu::TextureFormat::Rgba8Unorm);
    let vis_before = renderer.visibility_texture().clone();

    let mut polys = PolygonBuffer::new();
    let outer = [[16.0, 16.0], [112.0, 16.0], [112.0, 112.0], [16.0, 112.0]];
    let hole = [[40.0, 40.0], [88.0, 40.0], [88.0, 88.0], [40.0, 88.0]];
    let mut prims = vec![polys.push_contours(&[&outer, &hole]).emissive([2.0, 0.5, 0.1])];
    // Push 80 extra triangles (240 edges) + 8 above = 248, plus 10 more = 278 > INITIAL_POLY_EDGES (256).
    for i in 0..90 {
        let x = 120.0 + (i % 4) as f32 * 4.0;
        let y = 8.0 + (i / 4) as f32 * 4.0;
        prims.push(polys.push_polygon(&[[x, y], [x + 2.0, y], [x, y + 2.0]]).raised(4.0));
    }
    assert!(polys.len() > 256);

    let scene = Scene {
        prims: &prims,
        lights: &[],
        settings: Settings { gi: Some(Gi::default()), ..Settings::default() },
        emission: None,
    };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.render_with_polygons(&gpu.device, &gpu.queue, &mut enc, &scene, &polys, &base, &text, &target));
    gpu.queue.submit([enc.finish()]);
    assert_eq!(*renderer.visibility_texture(), vis_before);

    let (gw, gh) = renderer.inspect().gi_size;
    let emit_tex = renderer.inspect().emission.texture().clone();
    let emit = read_rgba16f(&gpu.device, &gpu.queue, &emit_tex, gw, gh);
    // GI texel is 8 px: (3, 8) -> (28, 68) on the left wall; (8, 8) -> (68, 68) inside the hole.
    assert!(emit[(8 * gw + 3) as usize][0] > 1.0, "expected emissive polygon wall in GI");
    assert_eq!(emit[(8 * gw + 8) as usize][0], 0.0, "expected hollow polygon interior clear in GI");

    // Idle frame releases the lazy polygon buffer and returns false.
    let idle = Scene { prims: &[], lights: &[], settings: Settings::default(), emission: None };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(!renderer.render(&gpu.device, &gpu.queue, &mut enc, &idle, &base, &text, &target));
    gpu.queue.submit([enc.finish()]);
}
