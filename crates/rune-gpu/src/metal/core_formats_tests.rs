//! Live macOS parity tests for all 42 WebGPU core texture formats (including `Rgb9e5Ufloat` HDR
//! upload and filtered sampling), all 41 non-`Float64` WebGPU core vertex formats (including
//! `KHR_mesh_quantization` `Snorm8`/`Sint8`/`Snorm16`/`Sint16` plus packed `Unorm10_10_10_2` and
//! `Unorm8x4Bgra`), and 6- & 8-target MRT render passes (dense and sparse) on Rune's native Metal
//! backend compared against wgpu's Metal backend (#4570).

use super::*;

fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(super::custom_test::instance().request_adapter(&Default::default()))
        .expect("native Metal adapter")
}

fn wgpu_metal_adapter() -> wgpu::Adapter {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL;
    let inst = wgpu::Instance::new(descriptor);
    rune_core::task::block_on(inst.request_adapter(&Default::default())).expect("wgpu Metal adapter")
}

fn plain_device(adapter: &wgpu::Adapter) -> (wgpu::Device, wgpu::Queue) {
    let desc = wgpu::DeviceDescriptor {
        required_features: wgpu::Features::empty(),
        required_limits: adapter.limits(),
        ..Default::default()
    };
    rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal device with empty features")
}

fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    bytes_per_texel: u32,
) -> Vec<u8> {
    let size = texture.size();
    let unpadded = size.width * bytes_per_texel;
    let padded = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("core-formats-readback"),
        size: u64::from(padded) * u64::from(size.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(size.height),
            },
        },
        size,
    );
    queue.submit([enc.finish()]);
    let slice = staging.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = slice.get_mapped_range().unwrap();
    let mut out = Vec::with_capacity((unpadded * size.height) as usize);
    for row in 0..size.height as usize {
        let start = row * padded as usize;
        out.extend_from_slice(&mapped[start..start + unpadded as usize]);
    }
    drop(mapped);
    staging.unmap();
    out
}

fn pack_rgb9e5(r_m: u32, g_m: u32, b_m: u32, exp: u32) -> u32 {
    debug_assert!(r_m < 512 && g_m < 512 && b_m < 512 && exp < 32);
    r_m | (g_m << 9) | (b_m << 18) | (exp << 27)
}

#[test]
fn adapter_limits_match_wgpu_metal_color_attachment_limits() {
    let native = native_adapter();
    let wgpu_ad = wgpu_metal_adapter();
    let nl = native.limits();
    let wl = wgpu_ad.limits();
    assert_eq!(nl.max_color_attachments, wl.max_color_attachments);
    assert_eq!(
        nl.max_color_attachment_bytes_per_sample,
        wl.max_color_attachment_bytes_per_sample,
    );
    assert!(nl.max_color_attachments == 8 || nl.max_color_attachments == 4);

    // Lowering `required_limits.max_color_attachments` clamps device limits and enforces validation.
    let (dev4, q4) = rune_core::task::block_on(native.request_device(&wgpu::DeviceDescriptor {
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults(),
        ..Default::default()
    }))
    .expect("downlevel device");
    assert_eq!(dev4.limits().max_color_attachments, 4);
    let scope = dev4.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut enc = dev4.create_command_encoder(&Default::default());
    {
        let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("five-on-four"),
            color_attachments: &[None, None, None, None, None],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    let err = rune_core::task::block_on(scope.pop()).expect("5 attachments must fail on 4-limit device");
    assert!(err.to_string().contains("more than 4 color attachments"), "{err}");
    q4.submit([enc.finish()]);
}

#[test]
fn all_42_core_texture_formats_create_and_roundtrip_without_features() {
    use wgpu::{TextureFormat as Tf, TextureUsages as U};

    let core_formats = [
        Tf::R8Unorm, Tf::R8Snorm, Tf::R8Uint, Tf::R8Sint,
        Tf::R16Uint, Tf::R16Sint, Tf::R16Float,
        Tf::Rg8Unorm, Tf::Rg8Snorm, Tf::Rg8Uint, Tf::Rg8Sint,
        Tf::R32Uint, Tf::R32Sint, Tf::R32Float,
        Tf::Rg16Uint, Tf::Rg16Sint, Tf::Rg16Float,
        Tf::Rgba8Unorm, Tf::Rgba8UnormSrgb, Tf::Rgba8Snorm, Tf::Rgba8Uint, Tf::Rgba8Sint,
        Tf::Bgra8Unorm, Tf::Bgra8UnormSrgb,
        Tf::Rgb9e5Ufloat, Tf::Rgb10a2Uint, Tf::Rgb10a2Unorm, Tf::Rg11b10Ufloat,
        Tf::Rg32Uint, Tf::Rg32Sint, Tf::Rg32Float,
        Tf::Rgba16Uint, Tf::Rgba16Sint, Tf::Rgba16Float,
        Tf::Rgba32Uint, Tf::Rgba32Sint, Tf::Rgba32Float,
        Tf::Stencil8, Tf::Depth16Unorm, Tf::Depth24Plus, Tf::Depth24PlusStencil8, Tf::Depth32Float,
    ];
    assert_eq!(core_formats.len(), 42);

    let native_ad = native_adapter();
    let wgpu_ad = wgpu_metal_adapter();
    let (nd, nq) = plain_device(&native_ad);
    let (wd, wq) = plain_device(&wgpu_ad);
    let size = wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };

    for fmt in core_formats {
        assert!(fmt.required_features().is_empty(), "{fmt:?}");
        let ff = native_ad.get_texture_format_features(fmt);
        assert!(!ff.allowed_usages.is_empty(), "{fmt:?} must advertise usages");

        let usage = if fmt.is_depth_stencil_format() {
            U::RENDER_ATTACHMENT | U::TEXTURE_BINDING
        } else {
            U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("core-format-check"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage,
            view_formats: &[],
        };

        let n_scope = nd.push_error_scope(wgpu::ErrorFilter::Validation);
        let nt = nd.create_texture(&desc);
        let _nv = nt.create_view(&Default::default());
        assert_eq!(rune_core::task::block_on(n_scope.pop()).map(|e| e.to_string()), None, "native {fmt:?}");

        let w_scope = wd.push_error_scope(wgpu::ErrorFilter::Validation);
        let wt = wd.create_texture(&desc);
        let _wv = wt.create_view(&Default::default());
        assert_eq!(rune_core::task::block_on(w_scope.pop()).map(|e| e.to_string()), None, "wgpu {fmt:?}");

        if fmt.is_depth_stencil_format() {
            continue;
        }
        let bpp = fmt.block_copy_size(None).expect("uncompressed color block size");
        let row = size.width * bpp;
        let len = (row * size.height) as usize;
        // Keep top two bits clear so float formats never encounter NaN canonicalization.
        let payload: Vec<u8> = (0..len)
            .map(|i| ((i as u32).wrapping_mul(29).wrapping_add(7) & 0x3F) as u8)
            .collect();
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row),
            rows_per_image: Some(size.height),
        };
        nq.write_texture(nt.as_image_copy(), &payload, layout, size);
        wq.write_texture(wt.as_image_copy(), &payload, layout, size);

        let n_bytes = read_texture(&nd, &nq, &nt, bpp);
        let w_bytes = read_texture(&wd, &wq, &wt, bpp);
        assert_eq!(n_bytes, payload, "native roundtrip mismatch for {fmt:?}");
        assert_eq!(n_bytes, w_bytes, "native vs wgpu mismatch for {fmt:?}");
    }
}

fn sample_rgb9e5(device: &wgpu::Device, queue: &wgpu::Queue, texels: &[u32; 8]) -> Vec<f32> {
    let wgsl = r#"
        @group(0) @binding(0) var hdr: texture_2d<f32>;
        @group(0) @binding(1) var s_near: sampler;
        @group(0) @binding(2) var s_lin: sampler;
        @vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
            var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
            return vec4(p[vi], 0.0, 1.0);
        }
        @fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
            let x = u32(pos.x);
            let y = u32(pos.y);
            if y == 0u {
                let uv = vec2((f32(x) + 0.5) / 4.0, 0.25);
                return textureSampleLevel(hdr, s_near, uv, 0.0);
            }
            let uv = vec2((f32(x) + 1.0) / 4.0, 0.5);
            return textureSampleLevel(hdr, s_lin, uv, 0.0);
        }
    "#;
    let size = wgpu::Extent3d { width: 4, height: 2, depth_or_array_layers: 1 };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rgb9e5-hdr"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgb9e5Ufloat,
        // Omit COPY_SRC so native Metal exercises MTLStorageMode::Shared when enabled.
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        bytemuck::cast_slice(texels),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(2) },
        size,
    );
    let near = device.create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    });
    let lin = device.create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("rgb9e5-sample"),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("rgb9e5-pipe"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState::from(wgpu::TextureFormat::Rgba32Float))],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&tex.create_view(&Default::default())) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&near) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&lin) },
        ],
    });
    let out = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rgb9e5-out"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let out_view = out.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &out_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
    queue.submit([enc.finish()]);
    let raw = read_texture(device, queue, &out, 16);
    bytemuck::cast_slice::<u8, f32>(&raw).to_vec()
}

#[test]
fn rgb9e5_ufloat_hdr_upload_and_filtered_sampling_matches_wgpu() {
    // Exact binary-rational HDR texels:
    //   exp=18 (scale 1/64): (256, 96, 16) -> (4.0, 1.5, 0.25)
    //   exp=20 (scale 1/16): (0, 192, 8)   -> (0.0, 12.0, 0.5)
    //   exp=21 (scale 1/8):  (256, 1, 16)  -> (32.0, 0.125, 2.0)
    //   zero:                (0, 0, 0)     -> (0.0, 0.0, 0.0)
    let t0 = pack_rgb9e5(256, 96, 16, 18);
    let t1 = pack_rgb9e5(0, 192, 8, 20);
    let t2 = pack_rgb9e5(256, 1, 16, 21);
    let t3 = 0u32;
    let texels = [t0, t1, t2, t3, t3, t2, t1, t0];

    let (wd, wq) = plain_device(&wgpu_metal_adapter());
    let expected = sample_rgb9e5(&wd, &wq, &texels);

    // Analytic check on row 0 nearest samples (4 texels x 4 floats).
    assert_eq!(&expected[0..4], &[4.0, 1.5, 0.25, 1.0]);
    assert_eq!(&expected[4..8], &[0.0, 12.0, 0.5, 1.0]);
    assert_eq!(&expected[8..12], &[32.0, 0.125, 2.0, 1.0]);
    assert_eq!(&expected[12..16], &[0.0, 0.0, 0.0, 1.0]);

    // Verify BOTH Private (staged blit) and Shared (CPU replaceRegion) storage modes on native Metal.
    let (nd, nq) = plain_device(&native_adapter());
    let shared = nd.as_custom::<MetalDevice>().unwrap().shared.clone();
    let supports_shared = shared.device.supportsFamily(objc2_metal::MTLGPUFamily::Apple1);
    for use_shared in [false, true] {
        if use_shared && !supports_shared {
            continue;
        }
        shared.set_shared_textures(use_shared);
        let actual = sample_rgb9e5(&nd, &nq, &texels);
        assert_eq!(actual.len(), expected.len());
        for (i, (&a, &e)) in actual.iter().zip(&expected).enumerate() {
            assert!(
                (a - e).abs() <= 1e-4,
                "Rgb9e5Ufloat parity mismatch (shared={use_shared}) at float {i}: native={a} wgpu={e}",
            );
        }
    }
}

#[derive(Clone, Copy)]
enum AttrKind {
    F1,
    F2,
    F3,
    F4,
    U1,
    U2,
    U3,
    U4,
    I1,
    I2,
    I3,
    I4,
}

fn draw_vertex_format(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::VertexFormat,
    kind: AttrKind,
    vertex_bytes: [u8; 16],
) -> Vec<u8> {
    let (in_ty, expr, out_ty, target_fmt, interp) = match kind {
        AttrKind::F1 => ("f32", "vec4<f32>(v, 0.0, 0.0, 1.0)", "vec4<f32>", wgpu::TextureFormat::Rgba32Float, ""),
        AttrKind::F2 => ("vec2<f32>", "vec4<f32>(v, 0.0, 1.0)", "vec4<f32>", wgpu::TextureFormat::Rgba32Float, ""),
        AttrKind::F3 => ("vec3<f32>", "vec4<f32>(v, 1.0)", "vec4<f32>", wgpu::TextureFormat::Rgba32Float, ""),
        AttrKind::F4 => ("vec4<f32>", "v", "vec4<f32>", wgpu::TextureFormat::Rgba32Float, ""),
        AttrKind::U1 => ("u32", "vec4<u32>(v, 0u, 0u, 1u)", "vec4<u32>", wgpu::TextureFormat::Rgba32Uint, "@interpolate(flat) "),
        AttrKind::U2 => ("vec2<u32>", "vec4<u32>(v, 0u, 1u)", "vec4<u32>", wgpu::TextureFormat::Rgba32Uint, "@interpolate(flat) "),
        AttrKind::U3 => ("vec3<u32>", "vec4<u32>(v, 1u)", "vec4<u32>", wgpu::TextureFormat::Rgba32Uint, "@interpolate(flat) "),
        AttrKind::U4 => ("vec4<u32>", "v", "vec4<u32>", wgpu::TextureFormat::Rgba32Uint, "@interpolate(flat) "),
        AttrKind::I1 => ("i32", "vec4<i32>(v, 0, 0, 1)", "vec4<i32>", wgpu::TextureFormat::Rgba32Sint, "@interpolate(flat) "),
        AttrKind::I2 => ("vec2<i32>", "vec4<i32>(v, 0, 1)", "vec4<i32>", wgpu::TextureFormat::Rgba32Sint, "@interpolate(flat) "),
        AttrKind::I3 => ("vec3<i32>", "vec4<i32>(v, 1)", "vec4<i32>", wgpu::TextureFormat::Rgba32Sint, "@interpolate(flat) "),
        AttrKind::I4 => ("vec4<i32>", "v", "vec4<i32>", wgpu::TextureFormat::Rgba32Sint, "@interpolate(flat) "),
    };
    let wgsl = format!(
        "struct Out {{ @builtin(position) pos: vec4<f32>, @location(0) {interp}val: {out_ty} }};
         @vertex fn vs(@builtin(vertex_index) vi: u32, @location(0) v: {in_ty}) -> Out {{
             var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
             return Out(vec4(p[vi], 0.0, 1.0), {expr});
         }}
         @fragment fn fs(i: Out) -> @location(0) {out_ty} {{ return i.val; }}"
    );
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("vf-test"),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let attrs = [wgpu::VertexAttribute { format, offset: 0, shader_location: 0 }];
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("vf-pipe"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: 16,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &attrs,
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState::from(target_fmt))],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    assert_eq!(rune_core::task::block_on(scope.pop()).map(|e| e.to_string()), None, "pipeline {format:?}");

    let mut data = [0u8; 48];
    data[0..16].copy_from_slice(&vertex_bytes);
    data[16..32].copy_from_slice(&vertex_bytes);
    data[32..48].copy_from_slice(&vertex_bytes);
    let vb = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 48,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&vb, 0, &data);

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: target_fmt,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_vertex_buffer(0, vb.slice(..));
        pass.draw(0..3, 0..1);
    }
    queue.submit([enc.finish()]);
    read_texture(device, queue, &target, 16)
}

fn pad16(src: &[u8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..src.len()].copy_from_slice(src);
    out
}

#[test]
fn every_core_vertex_format_draws_with_parity_against_wgpu() {
    use AttrKind as K;
    use wgpu::VertexFormat as V;

    let snorm8 = pad16(bytemuck::cast_slice::<i8, u8>(&[-128, -64, 0, 127]));
    let sint8 = pad16(bytemuck::cast_slice::<i8, u8>(&[-128, -42, 7, 127]));
    let uint8 = pad16(&[0u8, 17, 128, 255]);
    let unorm8 = pad16(&[0u8, 64, 192, 255]);
    let snorm16 = pad16(bytemuck::cast_slice::<i16, u8>(&[-32768, -16384, 0, 32767]));
    let sint16 = pad16(bytemuck::cast_slice::<i16, u8>(&[-32768, -1234, 5678, 32767]));
    let uint16 = pad16(bytemuck::cast_slice::<u16, u8>(&[0, 1024, 32768, 65535]));
    let unorm16 = pad16(bytemuck::cast_slice::<u16, u8>(&[0, 16384, 49152, 65535]));
    let f16 = pad16(bytemuck::cast_slice::<u16, u8>(&[0x3C00, 0xC000, 0x3800, 0x4400])); // 1.0, -2.0, 0.5, 4.0
    let u32s = pad16(bytemuck::cast_slice::<u32, u8>(&[11, 222, 3333, 44444]));
    let i32s = pad16(bytemuck::cast_slice::<i32, u8>(&[-99, -1, 42, 123456]));
    let f32s = pad16(bytemuck::cast_slice::<f32, u8>(&[-1.5, 0.25, 3.75, 16.0]));
    let p10 = pad16(&(1023u32 | (512 << 10) | (256 << 20) | (2 << 30)).to_le_bytes());
    let bgra = pad16(&[0x20u8, 0x60, 0xE0, 0xFF]);

    let cases: [(V, K, [u8; 16]); 41] = [
        (V::Unorm8, K::F1, unorm8),
        (V::Snorm8, K::F1, snorm8),
        (V::Uint8, K::U1, uint8),
        (V::Sint8, K::I1, sint8),
        (V::Unorm8x2, K::F2, unorm8),
        (V::Snorm8x2, K::F2, snorm8),
        (V::Uint8x2, K::U2, uint8),
        (V::Sint8x2, K::I2, sint8),
        (V::Unorm8x4, K::F4, unorm8),
        (V::Snorm8x4, K::F4, snorm8),
        (V::Uint8x4, K::U4, uint8),
        (V::Sint8x4, K::I4, sint8),
        (V::Unorm16, K::F1, unorm16),
        (V::Snorm16, K::F1, snorm16),
        (V::Uint16, K::U1, uint16),
        (V::Sint16, K::I1, sint16),
        (V::Float16, K::F1, f16),
        (V::Unorm16x2, K::F2, unorm16),
        (V::Snorm16x2, K::F2, snorm16),
        (V::Uint16x2, K::U2, uint16),
        (V::Sint16x2, K::I2, sint16),
        (V::Float16x2, K::F2, f16),
        (V::Unorm16x4, K::F4, unorm16),
        (V::Snorm16x4, K::F4, snorm16),
        (V::Uint16x4, K::U4, uint16),
        (V::Sint16x4, K::I4, sint16),
        (V::Float16x4, K::F4, f16),
        (V::Uint32, K::U1, u32s),
        (V::Sint32, K::I1, i32s),
        (V::Float32, K::F1, f32s),
        (V::Uint32x2, K::U2, u32s),
        (V::Sint32x2, K::I2, i32s),
        (V::Float32x2, K::F2, f32s),
        (V::Uint32x3, K::U3, u32s),
        (V::Sint32x3, K::I3, i32s),
        (V::Float32x3, K::F3, f32s),
        (V::Uint32x4, K::U4, u32s),
        (V::Sint32x4, K::I4, i32s),
        (V::Float32x4, K::F4, f32s),
        (V::Unorm10_10_10_2, K::F4, p10),
        (V::Unorm8x4Bgra, K::F4, bgra),
    ];

    let (nd, nq) = plain_device(&native_adapter());
    let (wd, wq) = plain_device(&wgpu_metal_adapter());
    for (fmt, kind, bytes) in cases {
        let n_out = draw_vertex_format(&nd, &nq, fmt, kind, bytes);
        let w_out = draw_vertex_format(&wd, &wq, fmt, kind, bytes);
        match kind {
            K::F1 | K::F2 | K::F3 | K::F4 => {
                let nf: &[f32] = bytemuck::cast_slice(&n_out);
                let wf: &[f32] = bytemuck::cast_slice(&w_out);
                for (i, (&a, &e)) in nf.iter().zip(wf).enumerate() {
                    assert!((a - e).abs() <= 1e-6, "{fmt:?} float[{i}]: native={a} wgpu={e}");
                }
            }
            _ => assert_eq!(n_out, w_out, "{fmt:?} integer readback mismatch"),
        }
    }
}

fn run_six_target_mrt(device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<Vec<u8>> {
    use wgpu::TextureFormat as Tf;
    // Total WebGPU target pixel byte cost: 8 + 4 + 4 + 4 + 4 + 8 = 32 bytes/sample (core default).
    let formats = [
        Tf::Rgba8Unorm,
        Tf::Rgba8Uint,
        Tf::Rgba8Sint,
        Tf::Rg16Sint,
        Tf::R32Float,
        Tf::Rgb10a2Uint,
    ];
    let wgsl = r#"
        struct Out {
            @location(0) t0: vec4<f32>,
            @location(1) t1: vec4<u32>,
            @location(2) t2: vec4<i32>,
            @location(3) t3: vec2<i32>,
            @location(4) t4: f32,
            @location(5) t5: vec4<u32>,
        };
        @vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
            var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
            return vec4(p[vi], 0.0, 1.0);
        }
        @fragment fn fs() -> Out {
            return Out(
                vec4<f32>(0.2, 0.4, 0.6, 1.0),
                vec4<u32>(10u, 20u, 30u, 250u),
                vec4<i32>(-100, -1, 42, 127),
                vec2<i32>(-12345, 23456),
                6.25,
                vec4<u32>(511u, 255u, 1023u, 3u),
            );
        }
    "#;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("mrt6"),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let targets: Vec<Option<wgpu::ColorTargetState>> =
        formats.iter().map(|&f| Some(wgpu::ColorTargetState::from(f))).collect();
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("mrt6-pipe"),
        layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &targets }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let size = wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let textures: Vec<wgpu::Texture> = formats
        .iter()
        .map(|&format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        })
        .collect();
    let views: Vec<wgpu::TextureView> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
    let attachments: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> = views
        .iter()
        .map(|view| {
            Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })
        })
        .collect();
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mrt6-pass"),
            color_attachments: &attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    queue.submit([enc.finish()]);
    textures.iter().map(|t| read_texture(device, queue, t, 4)).collect()
}

#[test]
fn six_target_mixed_mrt_render_pass_matches_wgpu() {
    let native_ad = native_adapter();
    if native_ad.limits().max_color_attachments < 6 {
        return;
    }
    let (nd, nq) = plain_device(&native_ad);
    let (wd, wq) = plain_device(&wgpu_metal_adapter());
    let n_out = run_six_target_mrt(&nd, &nq);
    let w_out = run_six_target_mrt(&wd, &wq);
    for (i, (n, w)) in n_out.iter().zip(&w_out).enumerate() {
        assert_eq!(n, w, "6-target MRT attachment {i} mismatch");
    }
    // Spot-check newly mapped formats in attachments 2, 3, and 5.
    assert_eq!(&n_out[2][..4], bytemuck::cast_slice::<i8, u8>(&[-100, -1, 42, 127]));
    assert_eq!(&n_out[3][..4], bytemuck::cast_slice::<i16, u8>(&[-12345, 23456]));
    assert_eq!(&n_out[5][..4], &(511u32 | (255 << 10) | (1023 << 20) | (3 << 30)).to_le_bytes());
}

fn run_eight_target_mrt(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::TextureFormat,
    wgsl: &str,
    present: [bool; 8],
) -> Vec<Vec<u8>> {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("mrt8"),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let targets: Vec<Option<wgpu::ColorTargetState>> = present
        .iter()
        .map(|&on| on.then(|| wgpu::ColorTargetState::from(format)))
        .collect();
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("mrt8-pipe"),
        layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &targets }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let size = wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let textures: Vec<Option<wgpu::Texture>> = present
        .iter()
        .map(|&on| {
            on.then(|| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            })
        })
        .collect();
    let views: Vec<Option<wgpu::TextureView>> =
        textures.iter().map(|t| t.as_ref().map(|tex| tex.create_view(&Default::default()))).collect();
    let attachments: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> = views
        .iter()
        .map(|v| {
            v.as_ref().map(|view| wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })
        })
        .collect();
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mrt8-pass"),
            color_attachments: &attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_scissor_rect(0, 0, 4, 2);
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    queue.submit([enc.finish()]);
    textures.iter().flatten().map(|t| read_texture(device, queue, t, 4)).collect()
}

#[test]
fn eight_target_mrt_and_sparse_mrt_render_passes_match_wgpu() {
    let native_ad = native_adapter();
    let wgpu_ad = wgpu_metal_adapter();
    if native_ad.limits().max_color_attachments < 8 {
        return;
    }
    let (nd, nq) = plain_device(&native_ad);
    let (wd, wq) = plain_device(&wgpu_ad);

    // 1. Dense 8 x Rgba8Sint (32 bytes/sample WebGPU cost — works on every Apple2+/Mac2 GPU).
    let sint_wgsl = r#"
        struct Out {
            @location(0) c0: vec4<i32>, @location(1) c1: vec4<i32>,
            @location(2) c2: vec4<i32>, @location(3) c3: vec4<i32>,
            @location(4) c4: vec4<i32>, @location(5) c5: vec4<i32>,
            @location(6) c6: vec4<i32>, @location(7) c7: vec4<i32>,
        };
        @vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
            var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
            return vec4(p[vi], 0.0, 1.0);
        }
        @fragment fn fs() -> Out {
            return Out(
                vec4(-10, 1, 2, 3), vec4(-20, 4, 5, 6), vec4(-30, 7, 8, 9), vec4(-40, 10, 11, 12),
                vec4(-50, 13, 14, 15), vec4(-60, 16, 17, 18), vec4(-70, 19, 20, 21), vec4(-80, 22, 23, 24),
            );
        }
    "#;
    let n_sint = run_eight_target_mrt(&nd, &nq, wgpu::TextureFormat::Rgba8Sint, sint_wgsl, [true; 8]);
    let w_sint = run_eight_target_mrt(&wd, &wq, wgpu::TextureFormat::Rgba8Sint, sint_wgsl, [true; 8]);
    assert_eq!(n_sint, w_sint, "dense 8-target Rgba8Sint MRT mismatch");
    // Top half drawn, bottom half kept cleared to 0 across all 8 attachments.
    for (i, buf) in n_sint.iter().enumerate() {
        assert_eq!(buf[0], (-10 * (i as i8 + 1)) as u8, "drawn pixel in attachment {i}");
        assert_eq!(&buf[32..36], &[0, 0, 0, 0], "cleared pixel in attachment {i}");
    }

    // 2. Dense 8 x Rgba8Unorm (64 bytes/sample WebGPU cost — Apple4+/Apple Silicon & Intel Mac2).
    if wgpu_ad.limits().max_color_attachment_bytes_per_sample >= 64 {
        let unorm_wgsl = r#"
            struct Out {
                @location(0) c0: vec4<f32>, @location(1) c1: vec4<f32>,
                @location(2) c2: vec4<f32>, @location(3) c3: vec4<f32>,
                @location(4) c4: vec4<f32>, @location(5) c5: vec4<f32>,
                @location(6) c6: vec4<f32>, @location(7) c7: vec4<f32>,
            };
            @vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
                var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
                return vec4(p[vi], 0.0, 1.0);
            }
            @fragment fn fs() -> Out {
                return Out(
                    vec4(0.1, 0.2, 0.3, 1.0), vec4(0.2, 0.3, 0.4, 1.0),
                    vec4(0.3, 0.4, 0.5, 1.0), vec4(0.4, 0.5, 0.6, 1.0),
                    vec4(0.5, 0.6, 0.7, 1.0), vec4(0.6, 0.7, 0.8, 1.0),
                    vec4(0.7, 0.8, 0.9, 1.0), vec4(0.8, 0.9, 1.0, 1.0),
                );
            }
        "#;
        let n_unorm = run_eight_target_mrt(&nd, &nq, wgpu::TextureFormat::Rgba8Unorm, unorm_wgsl, [true; 8]);
        let w_unorm = run_eight_target_mrt(&wd, &wq, wgpu::TextureFormat::Rgba8Unorm, unorm_wgsl, [true; 8]);
        assert_eq!(n_unorm, w_unorm, "dense 8-target Rgba8Unorm MRT mismatch");
    }

    // 3. Sparse 8-slot MRT with `None` holes at indices 1, 3, and 5.
    let sparse_wgsl = r#"
        struct Out {
            @location(0) c0: vec4<i32>, @location(2) c2: vec4<i32>,
            @location(4) c4: vec4<i32>, @location(6) c6: vec4<i32>,
            @location(7) c7: vec4<i32>,
        };
        @vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
            var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
            return vec4(p[vi], 0.0, 1.0);
        }
        @fragment fn fs() -> Out {
            return Out(
                vec4(1, -1, 2, -2), vec4(3, -3, 4, -4), vec4(5, -5, 6, -6),
                vec4(7, -7, 8, -8), vec4(9, -9, 10, -10),
            );
        }
    "#;
    let present = [true, false, true, false, true, false, true, true];
    let n_sparse = run_eight_target_mrt(&nd, &nq, wgpu::TextureFormat::Rgba8Sint, sparse_wgsl, present);
    let w_sparse = run_eight_target_mrt(&wd, &wq, wgpu::TextureFormat::Rgba8Sint, sparse_wgsl, present);
    assert_eq!(n_sparse, w_sparse, "sparse 8-slot MRT mismatch");
}

#[test]
fn unsupported_formats_and_over_limit_mrt_report_validation_without_panicking() {
    use wgpu::{ErrorFilter, TextureFormat as Tf, TextureUsages as U, VertexFormat as Vf};

    let ad = native_adapter();
    let (dev, q) = plain_device(&ad);
    let max = dev.limits().max_color_attachments as usize;

    for fmt in [Tf::NV12, Tf::P010, Tf::R64Uint, Tf::R16Snorm, Tf::Rg16Snorm, Tf::Rgba16Snorm] {
        let ff = ad.get_texture_format_features(fmt);
        assert_eq!(ff.allowed_usages, U::empty(), "{fmt:?} must advertise empty usages");
        let scope = dev.push_error_scope(ErrorFilter::Validation);
        let tex = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("unmapped"),
            size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: U::TEXTURE_BINDING | U::COPY_DST,
            view_formats: &[],
        });
        assert!(rune_core::task::block_on(scope.pop()).is_some(), "{fmt:?} must emit Validation");
        let _v = tex.create_view(&Default::default());
    }

    let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4(0.0); }
             @fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }"
                .into(),
        ),
    });

    for vf in [Vf::Float64, Vf::Float64x2, Vf::Float64x3, Vf::Float64x4] {
        let internal = dev.push_error_scope(ErrorFilter::Internal);
        let validation = dev.push_error_scope(ErrorFilter::Validation);
        let attrs = [wgpu::VertexAttribute { format: vf, offset: 0, shader_location: 0 }];
        let _p = dev.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bad-vf"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 32,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attrs,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState::from(Tf::Rgba8Unorm))],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        assert!(rune_core::task::block_on(validation.pop()).is_some(), "{vf:?} must emit Validation");
        assert!(rune_core::task::block_on(internal.pop()).is_none(), "{vf:?} must not emit Internal");
    }

    // Over-limit render pass (> max_color_attachments) emits Validation instead of panicking.
    let scope = dev.push_error_scope(ErrorFilter::Validation);
    let mut enc = dev.create_command_encoder(&Default::default());
    let too_many: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> = vec![None; max + 1];
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("over-limit"),
            color_attachments: &too_many,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.draw(0..3, 0..1);
    }
    assert!(rune_core::task::block_on(scope.pop()).is_some(), "over-limit pass must emit Validation");
    q.submit([enc.finish()]);
    dev.poll(wgpu::PollType::wait_indefinitely()).unwrap();
}
