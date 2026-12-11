//! Tests for deferred per-subresource CPU zeroing of `MTLStorageMode::Shared` textures (#6101),
//! verifying that #3806's zero-blit-encoder invariant holds across full writes, partial writes,
//! multi-mip uploads, shader sampling, `copy_texture_to_buffer`, and render-pass load ops.

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;

use objc2_metal::{MTLDevice, MTLGPUFamily, MTLOrigin, MTLRegion, MTLResource, MTLSize, MTLStorageMode, MTLTexture};
use wgpu::TextureUsages as U;

use crate::lazy_init::Subresource;
use super::bench::gpu;
use super::resource::MetalTexture;
use super::{MetalDevice, Shared};

const LOAD_WGSL: &str = r#"
@group(0) @binding(0) var tex: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi & 1u) * 2u) - 1.0;
    let y = 1.0 - f32(((vi >> 1u) & 1u) * 2u);
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex, vec2<i32>(pos.xy), 0);
}
"#;

fn shared_of(device: &wgpu::Device) -> Arc<Shared> { device.as_custom::<MetalDevice>().unwrap().shared.clone() }

fn enable_shared_textures(device: &wgpu::Device) -> bool {
    let shared = shared_of(device);
    if !shared.device.supportsFamily(MTLGPUFamily::Apple1) { return false; }
    shared.set_shared_textures(true);
    true
}

const COMPUTE_LOAD_WGSL: &str = r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<vec4<f32>>;

@compute @workgroup_size(4, 4)
fn cs(@builtin(global_invocation_id) id: vec3<u32>) {
    out[id.y * 4u + id.x] = textureLoad(tex, vec2<i32>(id.xy), 0);
}
"#;

fn make_2d(device: &wgpu::Device, (width, height): (u32, u32), mips: u32, format: wgpu::TextureFormat, usage: U) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("shared lazy test"), size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: mips, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage, view_formats: &[],
    })
}

fn make_shared_test_2d(shared: &Arc<Shared>, (width, height): (u32, u32), format: wgpu::TextureFormat, usage: U) -> wgpu::Texture {
    MetalTexture::new_shared_for_test(shared, &wgpu::TextureDescriptor {
        label: Some("shared test"), size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage, view_formats: &[],
    })
}

/// Writes non-zero sentinel bytes directly into the underlying `MTLTexture` subresource without
/// touching `lazy_init`, proving that deferred zeroing overwrites dirty memory instead of relying
/// on freshly zeroed OS VM pages.
fn pollute_subresource(tex: &wgpu::Texture, mip: u32, layer: u32, byte: u8) {
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    let mtl = raw.raw.as_ref().expect("valid MTLTexture");
    let block = raw.format.block_copy_size(None).expect("uncompressed format") as usize;
    let (w, h) = ((mtl.width() >> mip as usize).max(1), (mtl.height() >> mip as usize).max(1));
    let row = w * block;
    let dirty = vec![byte; row * h];
    let ptr = NonNull::new(dirty.as_ptr().cast_mut()).expect("non-null slice").cast::<core::ffi::c_void>();
    let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w, height: h, depth: 1 } };
    // SAFETY: `dirty` holds `w * h * block` bytes matching `region` at `(mip, layer)`.
    unsafe { mtl.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, mip as usize, layer as usize, ptr, row, 0); }
}

struct LoadHarness { pipeline: wgpu::RenderPipeline, layout: wgpu::BindGroupLayout }

impl LoadHarness {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("load harness"), source: wgpu::ShaderSource::Wgsl(LOAD_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2, multisampled: false,
                },
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("load harness"), layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache: None,
        });
        Self { pipeline, layout }
    }

    fn bind_mip(&self, device: &wgpu::Device, tex: &wgpu::Texture, mip: u32) -> wgpu::BindGroup {
        let view = tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: mip, mip_level_count: Some(1), ..Default::default() });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None, layout: &self.layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        })
    }

    fn draw(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, group: &wgpu::BindGroup) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target, resolve_target: None, depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..4, 0..1);
    }
}

fn read_rgba_texture(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture) -> Vec<u8> {
    let (w, h) = (tex.width(), tex.height());
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"), size: u64::from(row) * u64::from(h), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
        tex.size(),
    );
    queue.submit([enc.finish()]);
    let mapped = map_read_bytes(device, &buf);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize { out.extend_from_slice(&mapped[y * row as usize..y * row as usize + (w * 4) as usize]); }
    out
}

fn fill_rgba(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    for c in out.as_chunks_mut::<4>().0 { c.copy_from_slice(&px); }
    out
}

fn r8_pass(enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>, store: wgpu::StoreOp) {
    let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load, store } })],
        ..Default::default()
    });
}

fn submit_sample(device: &wgpu::Device, queue: &wgpu::Queue, harness: &LoadHarness, tex: &wgpu::Texture, mip: u32) -> wgpu::Texture {
    let (w, h) = ((tex.width() >> mip).max(1), (tex.height() >> mip).max(1));
    let target = make_2d(device, (w, h), 1, wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::COPY_SRC);
    let (view, group) = (target.create_view(&Default::default()), harness.bind_mip(device, tex, mip));
    let mut enc = device.create_command_encoder(&Default::default());
    harness.draw(&mut enc, &view, &group);
    queue.submit([enc.finish()]);
    target
}

fn make_copy_src_buf(device: &wgpu::Device, queue: &wgpu::Queue, bytes: &[u8]) -> wgpu::Buffer {
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("copy src"), size: bytes.len() as u64, usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    queue.write_buffer(&buf, 0, bytes);
    buf
}

fn map_read_bytes(device: &wgpu::Device, buf: &wgpu::Buffer) -> Vec<u8> {
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    buf.unmap();
    out
}

/// Acceptance checks 1 & 5: creating and fully writing a 1280x960 shared texture runs
/// `zero_shared_subresource` 0 times, opens 0 blit encoders, and reads back exact written bytes.
#[test]
fn full_first_write_skips_cpu_zeroing_and_preserves_exact_bytes() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let shared = shared_of(&device);
    let harness = LoadHarness::new(&device);
    let (w, h) = (1280u32, 960u32);
    let blits_before = shared.blit_encoders();
    let zeros_before = shared.shared_texture_zeros();

    let tex = make_2d(&device, (w, h), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    assert_eq!(raw.raw.as_ref().unwrap().storageMode(), MTLStorageMode::Shared);
    assert!(raw.is_shared());
    assert!(raw.lazy_init.as_ref().is_some_and(|l| l.has_uninit()), "new Shared texture starts uninitialized");
    assert_eq!(raw.zero_count(), 0, "create_texture must not CPU-zero Shared texture");
    assert_eq!(shared.shared_texture_zeros(), zeros_before);
    assert_eq!(shared.blit_encoders(), blits_before);

    pollute_subresource(&tex, 0, 0, 0xCD);
    let mut pattern = vec![0u8; (w * h * 4) as usize];
    for (i, px) in pattern.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px[0] = ((i * 13 + 7) & 255) as u8;
        px[1] = ((i * 29 + 19) & 255) as u8;
        px[2] = ((i * 53 + 41) & 255) as u8;
        px[3] = 255;
    }
    queue.write_texture(tex.as_image_copy(), &pattern, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None }, tex.size());
    assert_eq!(raw.zero_count(), 0, "full first write_texture must call zero_shared_subresource 0 times");
    assert_eq!(shared.shared_texture_zeros(), zeros_before);
    assert!(!raw.lazy_init.as_ref().unwrap().has_uninit(), "full first write marks subresource initialized");
    assert_eq!(shared.blit_encoders(), blits_before, "full first write creates 0 blit encoders");

    let target = submit_sample(&device, &queue, &harness, &tex, 0);
    assert_eq!(shared.blit_encoders(), blits_before, "sampling after full write creates 0 blit encoders");
    assert_eq!(raw.zero_count(), 0, "sampling after full write must not zero");
    assert_eq!(read_rgba_texture(&device, &queue, &target), pattern);

    // Full first write via Staging::write_texture_rows (write_texture_rect_in_place) also skips zeroing.
    let blits_before_staging = shared.blit_encoders();
    let tex2 = make_2d(&device, (64, 64), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw2 = &tex2.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&tex2, 0, 0, 0xCD);
    let staging = rune_staging::Staging::new(&device, &queue);
    let solid = fill_rgba(64, 64, [42, 180, 99, 255]);
    staging.write_texture_rows(&tex2, 0, &solid);
    assert_eq!(staging.stats().direct, 1);
    assert_eq!(raw2.zero_count(), 0, "full write_texture_rows must skip CPU zeroing");
    assert_eq!(shared.blit_encoders(), blits_before_staging);
    let target2 = submit_sample(&device, &queue, &harness, &tex2, 0);
    assert_eq!(shared.blit_encoders(), blits_before_staging);
    assert_eq!(read_rgba_texture(&device, &queue, &target2), solid);
}

/// Acceptance checks 2 & 5: reading a fresh shared texture via render-pass sampling,
/// `copy_texture_to_buffer`, or `LoadOp::Load` produces all zeros with 0 zeroing blit encoders,
/// while `LoadOp::Clear` marks initialized without CPU zeroing.
#[test]
fn read_before_write_zeroes_on_cpu_for_sample_copy_and_load_op() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let shared = shared_of(&device);
    let harness = LoadHarness::new(&device);

    // 1. Render-pass sampling of an unwritten Shared texture.
    let blits_before = shared.blit_encoders();
    let zeros_before = shared.shared_texture_zeros();
    let sampled = make_2d(&device, (128, 96), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let sampled_raw = &sampled.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&sampled, 0, 0, 0xCD);
    assert_eq!(sampled_raw.zero_count(), 0);

    let target = submit_sample(&device, &queue, &harness, &sampled, 0);
    assert_eq!(sampled_raw.zero_count(), 1, "sampling unwritten Shared texture zeroes once on CPU");
    assert_eq!(shared.shared_texture_zeros(), zeros_before + 1);
    assert!(!sampled_raw.lazy_init.as_ref().unwrap().has_uninit());
    assert_eq!(shared.blit_encoders(), blits_before, "sampling zeroing must create 0 blit encoders");
    assert!(read_rgba_texture(&device, &queue, &target).iter().all(|&b| b == 0));

    // 2. copy_texture_to_buffer on an unwritten Shared texture.
    let copy_src = make_shared_test_2d(&shared, (64, 64), wgpu::TextureFormat::Rgba8Unorm, U::COPY_SRC | U::COPY_DST | U::TEXTURE_BINDING);
    let copy_raw = &copy_src.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&copy_src, 0, 0, 0xCD);
    let blits_before_copy = shared.blit_encoders();
    let copied = read_rgba_texture(&device, &queue, &copy_src);
    assert_eq!(copy_raw.zero_count(), 1, "copy_texture_to_buffer zeroes unwritten Shared texture on CPU");
    assert!(!copy_raw.lazy_init.as_ref().unwrap().has_uninit());
    assert_eq!(shared.blit_encoders(), blits_before_copy + 1, "only the copy_texture_to_buffer blit encoder is created; 0 for zeroing");
    assert!(copied.iter().all(|&b| b == 0), "copy_texture_to_buffer must read all zeros");

    // 3. Render attachment LoadOp::Load vs LoadOp::Clear on Shared R8Unorm.
    let blits_before_load = shared.blit_encoders();
    let r8_load = make_2d(&device, (32, 32), 1, wgpu::TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT);
    let r8_load_raw = &r8_load.as_custom::<MetalTexture>().unwrap().raw;
    assert!(r8_load_raw.is_shared());
    pollute_subresource(&r8_load, 0, 0, 0xCD);
    let r8_load_view = r8_load.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    r8_pass(&mut enc, &r8_load_view, wgpu::LoadOp::Load, wgpu::StoreOp::Store);
    queue.submit([enc.finish()]);
    assert!(!r8_load_raw.lazy_init.as_ref().unwrap().has_uninit());
    assert_eq!(shared.blit_encoders(), blits_before_load, "LoadOp::Load on Shared R8 creates 0 blit encoders");

    let r8_target = submit_sample(&device, &queue, &harness, &r8_load, 0);
    assert_eq!(shared.blit_encoders(), blits_before_load);
    let load_px = read_rgba_texture(&device, &queue, &r8_target);
    assert!(load_px.as_chunks::<4>().0.iter().all(|px| px[0] == 0), "LoadOp::Load on unwritten Shared R8 must read 0");

    let blits_before_clear = shared.blit_encoders();
    let r8_clear = make_2d(&device, (32, 32), 1, wgpu::TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT);
    let r8_clear_raw = &r8_clear.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&r8_clear, 0, 0, 0xCD);
    let r8_clear_view = r8_clear.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    r8_pass(&mut enc, &r8_clear_view, wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }), wgpu::StoreOp::Store);
    queue.submit([enc.finish()]);
    assert_eq!(r8_clear_raw.zero_count(), 0, "LoadOp::Clear must mark initialized without CPU zeroing");
    assert!(!r8_clear_raw.lazy_init.as_ref().unwrap().has_uninit());
    assert_eq!(shared.blit_encoders(), blits_before_clear, "LoadOp::Clear creates 0 blit encoders");
    let r8_clear_target = submit_sample(&device, &queue, &harness, &r8_clear, 0);
    let clear_px = read_rgba_texture(&device, &queue, &r8_clear_target);
    assert!(clear_px.as_chunks::<4>().0.iter().all(|px| px[0] == 255), "LoadOp::Clear wrote 255");
}

/// Acceptance checks 3 & 5: partial first write (100x100 at (10, 10)) via both `Queue::write_texture`
/// and `Staging::write_texture_rect` zeroes the subresource on CPU before writing, keeping the
/// written rectangle intact and every other texel 0 with 0 blit encoders.
#[test]
fn partial_first_write_zeroes_before_writing_rect() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let shared = shared_of(&device);
    let harness = LoadHarness::new(&device);
    let (w, h) = (256u32, 256u32);
    let rect_a = [17u8, 133, 241, 255];
    let rect_b = [250u8, 40, 10, 255];
    let patch_a = fill_rgba(100, 100, rect_a);
    let patch_b = fill_rgba(16, 16, rect_b);

    // 1. Queue::write_texture partial first write + second partial write (no re-zero).
    let blits_before = shared.blit_encoders();
    let tex = make_2d(&device, (w, h), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&tex, 0, 0, 0xCD);
    let write_rect = |t: &wgpu::Texture, x, y, rw, rh, data: &[u8]| {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: t, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(rw * 4), rows_per_image: None },
            wgpu::Extent3d { width: rw, height: rh, depth_or_array_layers: 1 },
        );
    };
    write_rect(&tex, 10, 10, 100, 100, &patch_a);
    assert_eq!(raw.zero_count(), 1, "partial first write zeroes subresource once on CPU");
    assert_eq!(shared.blit_encoders(), blits_before);

    write_rect(&tex, 150, 150, 16, 16, &patch_b);
    assert_eq!(raw.zero_count(), 1, "subsequent partial write must not re-zero");

    let target = submit_sample(&device, &queue, &harness, &tex, 0);
    assert_eq!(shared.blit_encoders(), blits_before, "partial write + sample creates 0 blit encoders");
    let pixels = read_rgba_texture(&device, &queue, &target);
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let want = if (10..110).contains(&x) && (10..110).contains(&y) { &rect_a }
                else if (150..166).contains(&x) && (150..166).contains(&y) { &rect_b }
                else { &[0u8; 4] };
            assert_eq!(&pixels[at..at + 4], want, "queue partial write mismatch at ({x}, {y})");
        }
    }

    // 2. Staging::write_texture_rect (write_texture_rect_in_place) partial first write.
    let blits_before_rect = shared.blit_encoders();
    let tex2 = make_2d(&device, (w, h), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw2 = &tex2.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&tex2, 0, 0, 0xCD);
    let staging = rune_staging::Staging::new(&device, &queue);
    staging.write_texture_rect(&tex2, 10, 10, 100, 100, &patch_a);
    assert_eq!(staging.stats().direct, 1);
    assert_eq!(raw2.zero_count(), 1, "partial write_texture_rect_in_place zeroes once on CPU");
    assert_eq!(shared.blit_encoders(), blits_before_rect);

    let target2 = submit_sample(&device, &queue, &harness, &tex2, 0);
    assert_eq!(shared.blit_encoders(), blits_before_rect);
    let pixels2 = read_rgba_texture(&device, &queue, &target2);
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let want = if (10..110).contains(&x) && (10..110).contains(&y) { &rect_a } else { &[0u8; 4] };
            assert_eq!(&pixels2[at..at + 4], want, "staging partial write mismatch at ({x}, {y})");
        }
    }
}

/// Acceptance checks 4 & 5: on a 3-mip shared texture, fully writing mip 0 runs 0 CPU zeroes,
/// a follow-up partial write on mip 0 does not wipe mip 0 or touch mips 1..2, and sampling mip 1
/// zeroes only mip 1 on the CPU while leaving mip 2 uninitialized and creating 0 blit encoders.
#[test]
fn multi_mip_full_write_mip0_and_sample_mip1_zeroes_only_mip1() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let shared = shared_of(&device);
    let harness = LoadHarness::new(&device);
    let blits_before = shared.blit_encoders();

    let tex = make_2d(&device, (64, 64), 3, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    let lazy = raw.lazy_init.as_ref().expect("Shared texture tracks lazy_init");
    for mip in 0..3 {
        pollute_subresource(&tex, mip, 0, 0xCD);
    }
    assert_eq!(raw.zero_count(), 0);

    // Full write mip 0 -> mip 0 not zeroed; mips 1 & 2 stay uninitialized.
    let base_color = [33u8, 199, 77, 255];
    let mip0_data = fill_rgba(64, 64, base_color);
    queue.write_texture(tex.as_image_copy(), &mip0_data, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(64 * 4), rows_per_image: None }, wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 });
    assert_eq!(raw.zero_count(), 0, "full write to mip 0 must not call zero_shared_subresource");
    assert!(!lazy.is_uninit(Subresource { mip: 0, layer: 0 }));
    assert!(lazy.is_uninit(Subresource { mip: 1, layer: 0 }));
    assert!(lazy.is_uninit(Subresource { mip: 2, layer: 0 }));
    assert_eq!(shared.blit_encoders(), blits_before);

    // Partial write on already-initialized mip 0 must NOT zero mip 0 or mips 1..2.
    let patch_color = [200u8, 10, 250, 255];
    let patch = fill_rgba(8, 8, patch_color);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d { x: 4, y: 4, z: 0 }, aspect: wgpu::TextureAspect::All },
        &patch, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8 * 4), rows_per_image: None },
        wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    );
    assert_eq!(raw.zero_count(), 0, "partial write on initialized mip 0 must not zero anything");
    assert!(lazy.is_uninit(Subresource { mip: 1, layer: 0 }));
    assert!(lazy.is_uninit(Subresource { mip: 2, layer: 0 }));

    // Sample mip 1 -> zeroes ONLY mip 1 on CPU, leaving mip 2 uninitialized and 0 blit encoders.
    let target1 = submit_sample(&device, &queue, &harness, &tex, 1);
    assert_eq!(raw.zero_count(), 1, "sampling mip 1 must zero only mip 1");
    assert!(!lazy.is_uninit(Subresource { mip: 1, layer: 0 }));
    assert!(lazy.is_uninit(Subresource { mip: 2, layer: 0 }), "mip 2 must stay uninitialized");
    assert_eq!(shared.blit_encoders(), blits_before, "multi-mip lazy zeroing creates 0 blit encoders");

    // Sample mip 0 to verify its bytes were never clobbered.
    let target0 = submit_sample(&device, &queue, &harness, &tex, 0);
    assert_eq!(raw.zero_count(), 1);
    assert_eq!(shared.blit_encoders(), blits_before);

    let mip1_px = read_rgba_texture(&device, &queue, &target1);
    assert!(mip1_px.iter().all(|&b| b == 0), "mip 1 must read all zeros");

    let mip0_px = read_rgba_texture(&device, &queue, &target0);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let at = ((y * 64 + x) * 4) as usize;
            let want = if (4..12).contains(&x) && (4..12).contains(&y) { &patch_color } else { &base_color };
            assert_eq!(&mip0_px[at..at + 4], want, "mip 0 mismatch at ({x}, {y})");
        }
    }
}

/// Partial `CommandEncoder::copy_buffer_to_texture` into an unwritten non-`RENDER_ATTACHMENT`
/// Shared texture zeroes on the CPU via `clear_on_encoder` instead of attempting a render pass.
#[test]
fn partial_encoder_copy_into_shared_texture_zeroes_on_cpu() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let shared = shared_of(&device);
    let harness = LoadHarness::new(&device);
    let tex = make_2d(&device, (32, 32), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&tex, 0, 0, 0xCD);
    let blits_before = shared.blit_encoders();

    let color = [11u8, 222, 99, 255];
    let row = 256usize;
    let mut src_bytes = vec![0u8; row * 8];
    for y in 0..8usize {
        for x in 0..8usize {
            src_bytes[y * row + x * 4..y * row + x * 4 + 4].copy_from_slice(&color);
        }
    }
    let buf = make_copy_src_buf(&device, &queue, &src_bytes);

    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_texture(
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(8) } },
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d { x: 4, y: 4, z: 0 }, aspect: wgpu::TextureAspect::All },
        wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    assert_eq!(raw.zero_count(), 1, "partial encoder copy zeroes unwritten Shared texture on CPU");
    assert!(!raw.lazy_init.as_ref().unwrap().has_uninit());
    assert_eq!(shared.blit_encoders(), blits_before + 1, "only the copy_buffer_to_texture blit encoder is created; 0 for zeroing");

    let target = submit_sample(&device, &queue, &harness, &tex, 0);
    let pixels = read_rgba_texture(&device, &queue, &target);
    for y in 0..32u32 {
        for x in 0..32u32 {
            let at = ((y * 32 + x) * 4) as usize;
            let want = if (4..12).contains(&x) && (4..12).contains(&y) { &color } else { &[0u8; 4] };
            assert_eq!(&pixels[at..at + 4], want, "encoder copy mismatch at ({x}, {y})");
        }
    }
}

/// Dropping an unfinished `CommandEncoder` or finished unsubmitted `CommandBuffer` after recording
/// a full `copy_buffer_to_texture` or `copy_texture_to_texture` into a Shared texture must leave
/// the mip uninitialized so a later read still zeroes it; submitting commits the deferred init.
#[test]
fn dropped_full_copy_encoder_and_cb_still_zero_shared_texture_on_read() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let harness = LoadHarness::new(&device);
    let color = [11u8, 22, 33, 255];
    let src_bytes = fill_rgba(64, 4, color);
    let src_buf = make_copy_src_buf(&device, &queue, &src_bytes);
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) };
    let buf_copy = || wgpu::TexelCopyBufferInfo { buffer: &src_buf, layout };

    // 1. Drop unfinished encoder and finished unsubmitted command buffer after full buffer->texture copy.
    let tex = make_2d(&device, (64, 4), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&tex, 0, 0, 0xCD);
    {
        let mut enc = device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_texture(buf_copy(), tex.as_image_copy(), tex.size());
        assert!(raw.lazy_init.as_ref().unwrap().has_uninit(), "unsubmitted full copy must defer init");
        assert_eq!(raw.zero_count(), 0);
    }
    assert!(raw.lazy_init.as_ref().unwrap().has_uninit(), "dropping encoder leaves mip uninitialized");
    {
        let mut enc = device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_texture(buf_copy(), tex.as_image_copy(), tex.size());
        let cb = enc.finish();
        assert!(raw.lazy_init.as_ref().unwrap().has_uninit(), "finished unsubmitted cb defers init");
        drop(cb);
    }
    assert!(raw.lazy_init.as_ref().unwrap().has_uninit(), "dropping cb leaves mip uninitialized");

    // 2. Drop finished unsubmitted command buffer after full texture->texture copy.
    let src_tex = make_2d(&device, (64, 4), 1, wgpu::TextureFormat::Rgba8Unorm, U::COPY_SRC | U::COPY_DST);
    queue.write_texture(src_tex.as_image_copy(), &src_bytes, layout, src_tex.size());
    let tex2 = make_2d(&device, (64, 4), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw2 = &tex2.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&tex2, 0, 0, 0xAB);
    {
        let mut enc = device.create_command_encoder(&Default::default());
        enc.copy_texture_to_texture(src_tex.as_image_copy(), tex2.as_image_copy(), tex2.size());
        let cb = enc.finish();
        assert!(raw2.lazy_init.as_ref().unwrap().has_uninit());
        drop(cb);
    }
    assert!(raw2.lazy_init.as_ref().unwrap().has_uninit());

    // Later reads on both textures must still zero them on the CPU and observe exact zeros.
    for (label, t, r) in [("buffer_to_texture", &tex, raw), ("texture_to_texture", &tex2, raw2)] {
        let target = submit_sample(&device, &queue, &harness, t, 0);
        assert_eq!(r.zero_count(), 1, "{label}: read after dropped copy must zero once");
        assert!(!r.lazy_init.as_ref().unwrap().has_uninit());
        assert!(read_rgba_texture(&device, &queue, &target).iter().all(|&b| b == 0), "{label}: must read zeros");
    }

    // 3. Submitting a full copy + same-encoder read skips CPU zeroing, commits init on submit, and reads copied bytes.
    let tex3 = make_2d(&device, (64, 4), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let raw3 = &tex3.as_custom::<MetalTexture>().unwrap().raw;
    pollute_subresource(&tex3, 0, 0, 0xEF);
    let target3 = make_2d(&device, (64, 4), 1, wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::COPY_SRC);
    let view3 = target3.create_view(&Default::default());
    let group3 = harness.bind_mip(&device, &tex3, 0);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_texture(buf_copy(), tex3.as_image_copy(), tex3.size());
    harness.draw(&mut enc, &view3, &group3);
    assert!(raw3.lazy_init.as_ref().unwrap().has_uninit(), "deferred until submit");
    assert_eq!(raw3.zero_count(), 0, "same-encoder read after full copy must not CPU-zero");
    queue.submit([enc.finish()]);
    assert!(!raw3.lazy_init.as_ref().unwrap().has_uninit(), "submit commits deferred full-copy init");
    assert_eq!(raw3.zero_count(), 0);
    assert_eq!(read_rgba_texture(&device, &queue, &target3), src_bytes);
}

/// Cross-encoder coherence: when Encoder A records a full copy into an uninitialized Shared
/// texture and Encoder B records `LoadOp::Load`, shader sampling, or `copy_texture_to_buffer`
/// BEFORE A is submitted, submitting A then B preserves A's exact pixels (skipping CPU zeroing),
/// whereas submitting B alone zeroes the texture on the CPU to 0 with 0 extra blit encoders.
#[test]
fn cross_encoder_deferred_cpu_zero_preserves_prior_copy_and_zeroes_alone() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let shared = shared_of(&device);
    let harness = LoadHarness::new(&device);
    let r8_bytes = vec![200u8; 256 * 4];
    let r8_buf = make_copy_src_buf(&device, &queue, &r8_bytes);
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) };
    let r8_copy = || wgpu::TexelCopyBufferInfo { buffer: &r8_buf, layout };

    // 1. LoadOp::Load on Shared R8Unorm target: A then B preserves 200; B alone zeroes to 0.
    for submit_a in [true, false] {
        let tex = make_2d(&device, (256, 4), 1, wgpu::TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT);
        let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
        assert!(raw.is_shared());
        pollute_subresource(&tex, 0, 0, 0xCD);
        let view = tex.create_view(&Default::default());
        let mut enc_a = device.create_command_encoder(&Default::default());
        enc_a.copy_buffer_to_texture(r8_copy(), tex.as_image_copy(), tex.size());
        let blits_after_a = shared.blit_encoders();
        let mut enc_b = device.create_command_encoder(&Default::default());
        r8_pass(&mut enc_b, &view, wgpu::LoadOp::Load, wgpu::StoreOp::Store);
        assert!(raw.lazy_init.as_ref().unwrap().has_uninit(), "deferred until submit");
        assert_eq!(raw.zero_count(), 0);
        if submit_a {
            queue.submit([enc_a.finish(), enc_b.finish()]);
            assert_eq!(raw.zero_count(), 0, "A then B LoadOp::Load must skip CPU zeroing");
        } else {
            drop(enc_a);
            queue.submit([enc_b.finish()]);
            assert_eq!(raw.zero_count(), 1, "B alone LoadOp::Load must CPU-zero");
        }
        assert!(!raw.lazy_init.as_ref().unwrap().has_uninit());
        assert_eq!(shared.blit_encoders(), blits_after_a, "B must create 0 blit encoders");
        let target = submit_sample(&device, &queue, &harness, &tex, 0);
        let want = if submit_a { 200 } else { 0 };
        let px = read_rgba_texture(&device, &queue, &target);
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[0] == want), "submit_a={submit_a}: expected {want}");
    }

    // 2. Shader sampling on Shared Rgba8Unorm: A then B reads A's pixels; B alone reads 0.
    let rgba_bytes = fill_rgba(64, 4, [45, 160, 220, 255]);
    let rgba_buf = make_copy_src_buf(&device, &queue, &rgba_bytes);
    let rgba_copy = || wgpu::TexelCopyBufferInfo { buffer: &rgba_buf, layout };
    for submit_a in [true, false] {
        let tex = make_2d(&device, (64, 4), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
        let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
        pollute_subresource(&tex, 0, 0, 0xCD);
        let target = make_2d(&device, (64, 4), 1, wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::COPY_SRC);
        let tview = target.create_view(&Default::default());
        let group = harness.bind_mip(&device, &tex, 0);
        let mut enc_a = device.create_command_encoder(&Default::default());
        enc_a.copy_buffer_to_texture(rgba_copy(), tex.as_image_copy(), tex.size());
        let blits_after_a = shared.blit_encoders();
        let mut enc_b = device.create_command_encoder(&Default::default());
        harness.draw(&mut enc_b, &tview, &group);
        assert!(raw.lazy_init.as_ref().unwrap().has_uninit());
        assert_eq!(raw.zero_count(), 0);
        if submit_a {
            queue.submit([enc_a.finish(), enc_b.finish()]);
            assert_eq!(raw.zero_count(), 0, "A then B sample must skip CPU zeroing");
            assert_eq!(read_rgba_texture(&device, &queue, &target), rgba_bytes);
        } else {
            drop(enc_a);
            queue.submit([enc_b.finish()]);
            assert_eq!(raw.zero_count(), 1, "B alone sample must CPU-zero");
            assert!(read_rgba_texture(&device, &queue, &target).iter().all(|&b| b == 0));
        }
        assert!(!raw.lazy_init.as_ref().unwrap().has_uninit());
        assert_eq!(shared.blit_encoders(), blits_after_a + 1, "only read_rgba_texture added a blit");
    }

    // 3. copy_texture_to_buffer on Shared R8Unorm target: A then B preserves 200; B alone reads 0.
    for submit_a in [true, false] {
        let tex = make_shared_test_2d(&shared, (256, 4), wgpu::TextureFormat::R8Unorm, U::RENDER_ATTACHMENT | U::COPY_DST | U::COPY_SRC | U::TEXTURE_BINDING);
        let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
        pollute_subresource(&tex, 0, 0, 0xCD);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("r8 readback"), size: r8_bytes.len() as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false,
        });
        let mut enc_a = device.create_command_encoder(&Default::default());
        enc_a.copy_buffer_to_texture(r8_copy(), tex.as_image_copy(), tex.size());
        let mut enc_b = device.create_command_encoder(&Default::default());
        enc_b.copy_texture_to_buffer(tex.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &readback, layout }, tex.size());
        if submit_a {
            queue.submit([enc_a.finish(), enc_b.finish()]);
            assert_eq!(raw.zero_count(), 0, "A then B copy_texture_to_buffer must skip CPU zeroing");
            assert!(map_read_bytes(&device, &readback).iter().all(|&b| b == 200));
        } else {
            drop(enc_a);
            queue.submit([enc_b.finish()]);
            assert_eq!(raw.zero_count(), 1, "B alone copy_texture_to_buffer must CPU-zero");
            assert!(map_read_bytes(&device, &readback).iter().all(|&b| b == 0));
        }
        assert!(!raw.lazy_init.as_ref().unwrap().has_uninit());
    }
}

/// Same-encoder `StoreOp::Discard` -> fragment or compute shader sampling on a Shared texture must
/// emit an ordered in-stream GPU clear between the passes (0 blit encoders, 0 CPU zeroes) so Pass 2
/// observes exact zeros `(0, 0, 0, 0)` rather than Pass 1's discarded color or pre-pass bytes.
#[test]
fn same_encoder_discard_before_shader_sample_clears_in_stream() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return }
    let shared = shared_of(&device);
    let harness = LoadHarness::new(&device);
    let non_zero = wgpu::Color { r: 1.0, g: 0.5, b: 0.25, a: 1.0 };

    // 1. Fragment shader sampling after same-encoder StoreOp::Discard on Shared Rgba8Unorm.
    let tex = make_shared_test_2d(&shared, (16, 16), wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST);
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    let seed = fill_rgba(16, 16, [200, 150, 100, 255]);
    queue.write_texture(tex.as_image_copy(), &seed, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16 * 4), rows_per_image: None }, tex.size());
    let tex_view = tex.create_view(&Default::default());
    let target = make_2d(&device, (16, 16), 1, wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::COPY_SRC);
    let target_view = target.create_view(&Default::default());
    let group = harness.bind_mip(&device, &tex, 0);
    let blits_before = shared.blit_encoders();
    let mut enc = device.create_command_encoder(&Default::default());
    r8_pass(&mut enc, &tex_view, wgpu::LoadOp::Clear(non_zero), wgpu::StoreOp::Discard);
    harness.draw(&mut enc, &target_view, &group);
    queue.submit([enc.finish()]);
    assert_eq!(raw.zero_count(), 0, "same-encoder discard clears in stream without pre-submit CPU zero");
    assert!(!raw.lazy_init.as_ref().unwrap().has_uninit());
    assert_eq!(shared.blit_encoders(), blits_before, "in-stream clear pass creates 0 blit encoders");
    let px = read_rgba_texture(&device, &queue, &target);
    assert!(px.as_chunks::<4>().0.iter().all(|&p| p == [0, 0, 0, 0]), "fragment sample after discard must read (0, 0, 0, 0)");

    // 2. Compute shader sampling after same-encoder StoreOp::Discard on Shared Rgba8Unorm.
    let cs_tex = make_shared_test_2d(&shared, (4, 4), wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST);
    let cs_raw = &cs_tex.as_custom::<MetalTexture>().unwrap().raw;
    let cs_seed = fill_rgba(4, 4, [220, 180, 90, 255]);
    queue.write_texture(cs_tex.as_image_copy(), &cs_seed, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * 4), rows_per_image: None }, cs_tex.size());
    let cs_view = cs_tex.create_view(&Default::default());
    let cs_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("cs load"), source: wgpu::ShaderSource::Wgsl(COMPUTE_LOAD_WGSL.into()),
    });
    let cs_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0, visibility: wgpu::ShaderStages::COMPUTE, count: None,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1, visibility: wgpu::ShaderStages::COMPUTE, count: None,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
            },
        ],
    });
    let cs_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&cs_bgl)], immediate_size: 0 });
    let cs_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("cs load"), layout: Some(&cs_pl), module: &cs_mod, entry_point: Some("cs"), compilation_options: Default::default(), cache: None,
    });
    let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("cs out"), size: 256, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    queue.write_buffer(&out_buf, 0, &[0xFF; 256]);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("cs readback"), size: 256, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let cs_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None, layout: &cs_bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&cs_view) },
            wgpu::BindGroupEntry { binding: 1, resource: out_buf.as_entire_binding() },
        ],
    });
    let mut cs_enc = device.create_command_encoder(&Default::default());
    r8_pass(&mut cs_enc, &cs_view, wgpu::LoadOp::Clear(non_zero), wgpu::StoreOp::Discard);
    {
        let mut cpass = cs_enc.begin_compute_pass(&Default::default());
        cpass.set_pipeline(&cs_pipe);
        cpass.set_bind_group(0, &cs_bg, &[]);
        cpass.dispatch_workgroups(1, 1, 1);
    }
    cs_enc.copy_buffer_to_buffer(&out_buf, 0, &readback, 0, 256);
    queue.submit([cs_enc.finish()]);
    assert_eq!(cs_raw.zero_count(), 0);
    assert!(!cs_raw.lazy_init.as_ref().unwrap().has_uninit());
    let cs_bytes = map_read_bytes(&device, &readback);
    assert!(cs_bytes.as_chunks::<4>().0.iter().all(|&b| f32::from_le_bytes(b) == 0.0), "compute sample after discard must read (0, 0, 0, 0)");

    // 3. Production device.create_texture Shared R8Unorm atlas: polluted -> Clear+Discard -> sample.
    let r8 = make_2d(&device, (16, 16), 1, wgpu::TextureFormat::R8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST);
    let r8_raw = &r8.as_custom::<MetalTexture>().unwrap().raw;
    assert!(r8_raw.is_shared());
    pollute_subresource(&r8, 0, 0, 0xCD);
    let r8_view = r8.create_view(&Default::default());
    let r8_group = harness.bind_mip(&device, &r8, 0);
    let blits_r8 = shared.blit_encoders();
    let mut r8_enc = device.create_command_encoder(&Default::default());
    r8_pass(&mut r8_enc, &r8_view, wgpu::LoadOp::Clear(non_zero), wgpu::StoreOp::Discard);
    harness.draw(&mut r8_enc, &target_view, &r8_group);
    queue.submit([r8_enc.finish()]);
    assert_eq!(r8_raw.zero_count(), 0);
    assert!(!r8_raw.lazy_init.as_ref().unwrap().has_uninit());
    assert_eq!(shared.blit_encoders(), blits_r8);
    let r8_px = read_rgba_texture(&device, &queue, &target);
    assert!(r8_px.as_chunks::<4>().0.iter().all(|p| p[0] == 0), "R8Unorm sample after discard must read 0");
}

/// Growing an Apple Silicon `MTLStorageMode::Shared` image shelf texture (no `COPY_SRC`) copies
/// rows `0..old_h` directly via `getBytes` + `replaceRegion` and zeroes grown tail rows
/// `old_h..new_h` with 0 `MTLBlitCommandEncoder`s (#3806, #6107).
#[test]
fn shared_texture_row_copy_grows_without_blit_encoder_or_copy_src() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return; }
    let shared = shared_of(&device);
    let staging = rune_staging::Staging::new(&device, &queue);
    let harness = LoadHarness::new(&device);

    let old = make_2d(&device, (64, 64), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let grown = make_2d(&device, (64, 128), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    assert!(old.as_custom::<MetalTexture>().unwrap().raw.is_shared());
    assert!(grown.as_custom::<MetalTexture>().unwrap().raw.is_shared());
    assert!(!old.usage().contains(U::COPY_SRC));

    let fill = fill_rgba(64, 64, [210, 60, 90, 255]);
    staging.write_texture_rect(&old, 0, 0, 64, 64, &fill);
    pollute_subresource(&grown, 0, 0, 0xEE);

    let blits_before = shared.blit_encoders();
    assert!(
        staging.try_copy_texture_rows(&old, &grown, 64),
        "Shared-to-Shared row copy must succeed without COPY_SRC"
    );
    assert_eq!(
        shared.blit_encoders(),
        blits_before,
        "Shared shelf growth copy must open 0 MTLBlitCommandEncoders (#3806)"
    );
    assert!(
        !grown.as_custom::<MetalTexture>().unwrap().raw.lazy_init.as_ref().unwrap().has_uninit(),
        "grown mip 0 must be marked initialized"
    );

    let target = make_2d(&device, (64, 128), 1, wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::COPY_SRC);
    let target_view = target.create_view(&Default::default());
    let group = harness.bind_mip(&device, &grown, 0);
    let mut enc = device.create_command_encoder(&Default::default());
    harness.draw(&mut enc, &target_view, &group);
    queue.submit([enc.finish()]);

    let px = read_rgba_texture(&device, &queue, &target);
    assert_eq!(&px[0..4], &[210, 60, 90, 255], "copied top row must preserve pixels");
    let row63 = 63 * 64 * 4;
    assert_eq!(&px[row63..row63 + 4], &[210, 60, 90, 255], "copied last old row must preserve pixels");
    let row64 = 64 * 64 * 4;
    assert_eq!(&px[row64..row64 + 4], &[0, 0, 0, 0], "newly grown tail rows must be zeroed");
    let last = 127 * 64 * 4;
    assert_eq!(&px[last..last + 4], &[0, 0, 0, 0], "final grown row must be zeroed");
}
