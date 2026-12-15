//! Live macOS parity and validation tests for WebGPU external textures (`EXTERNAL_TEXTURE`,
//! `wgpu::ExternalTexture`, WGSL `texture_external`) on Rune's native Metal backend compared
//! against `wgpu`'s Metal backend (#4573).

use std::sync::{Arc, Weak};

use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};

use super::*;

const IDENTITY_YUV: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

const IDENTITY_GAMUT: [f32; 9] = [
    1.0, 0.0, 0.0,
    0.0, 1.0, 0.0,
    0.0, 0.0, 1.0,
];

const IDENTITY_AFFINE: [f32; 6] = [
    1.0, 0.0,
    0.0, 1.0,
    0.0, 0.0,
];

/// BT.709 video-range (16..235 Y, 16..240 CbCr) YCbCr -> RGB column-major 4x4 matrix.
const BT709_LIMITED_YUV: [f32; 16] = [
    1.1643836, 1.1643836, 1.1643836, 0.0,
    0.0, -0.2132486, 2.1124018, 0.0,
    1.7927411, -0.5329093, 0.0, 0.0,
    -0.9729451, 0.3014827, -1.1334022, 1.0,
];

/// BT.601 video-range YCbCr -> RGB column-major 4x4 matrix.
const BT601_LIMITED_YUV: [f32; 16] = [
    1.1643836, 1.1643836, 1.1643836, 0.0,
    0.0, -0.3917623, 2.0172321, 0.0,
    1.5960268, -0.8129676, 0.0, 0.0,
    -0.8742022, 0.5316678, -1.0856308, 1.0,
];

/// Linear Rec.709 -> Display P3 column-major 3x3 gamut conversion matrix.
const BT709_TO_P3_GAMUT: [f32; 9] = [
    0.822462, 0.033194, 0.017083,
    0.177538, 0.966806, 0.072397,
    0.0, 0.0, 0.910520,
];

const BT709_TF: wgpu::ExternalTextureTransferFunction = wgpu::ExternalTextureTransferFunction {
    a: 1.099,
    b: 0.018,
    g: 2.2222223,
    k: 4.5,
};

const SRGB_TF: wgpu::ExternalTextureTransferFunction = wgpu::ExternalTextureTransferFunction {
    a: 1.055,
    b: 0.0031308,
    g: 2.4,
    k: 12.92,
};

const SAMPLE_WGSL: &str = r#"
@group(0) @binding(0) var ext_tex: texture_external;
@group(0) @binding(1) var ext_smp: sampler;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: Out;
    o.pos = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}

@fragment fn fs(in: Out) -> @location(0) vec4<f32> {
    return textureSampleBaseClampToEdge(ext_tex, ext_smp, in.uv);
}
"#;

const COMPUTE_WGSL: &str = r#"
@group(0) @binding(0) var ext_tex: texture_external;
@group(0) @binding(1) var ext_smp: sampler;
@group(1) @binding(0) var tint_tex: texture_2d<f32>;
@group(1) @binding(1) var<uniform> scale: vec4<f32>;
@group(1) @binding(2) var<storage, read_write> out_buf: array<vec4<f32>>;

@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let dims = textureDimensions(ext_tex);
    let loaded = textureLoad(ext_tex, vec2<u32>(id.x, id.y));
    let uv = (vec2<f32>(f32(id.x), f32(id.y)) + vec2<f32>(0.5, 0.5)) / vec2<f32>(f32(dims.x), f32(dims.y));
    let sampled = textureSampleBaseClampToEdge(ext_tex, ext_smp, uv);
    let tint = textureLoad(tint_tex, vec2<u32>(0u, 0u), 0);
    let base = (id.y * 4u + id.x) * 3u;
    out_buf[base + 0u] = vec4<f32>(f32(dims.x), f32(dims.y), 0.0, 1.0);
    out_buf[base + 1u] = loaded;
    out_buf[base + 2u] = sampled * tint * scale;
}
"#;

fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(instance().request_adapter(&Default::default())).expect("native Metal adapter")
}

fn wgpu_metal_adapter() -> wgpu::Adapter {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL;
    let inst = wgpu::Instance::new(descriptor);
    rune_core::task::block_on(inst.request_adapter(&Default::default())).expect("wgpu Metal adapter")
}

fn device_with(adapter: &wgpu::Adapter, required_features: wgpu::Features) -> (wgpu::Device, wgpu::Queue) {
    let desc = wgpu::DeviceDescriptor {
        required_features,
        required_limits: adapter.limits(),
        ..Default::default()
    };
    rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal device")
}

fn upload_2d(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    bytes_per_texel: u32,
    data: &[u8],
) -> wgpu::Texture {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ext-plane"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * bytes_per_texel),
            rows_per_image: Some(height),
        },
        tex.size(),
    );
    tex
}

fn read_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

fn read_rgba8(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Vec<u8> {
    let size = texture.size();
    let unpadded = size.width * 4;
    let row = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(row) * u64::from(size.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(size.height),
            },
        },
        size,
    );
    queue.submit([encoder.finish()]);
    let raw = read_buffer(device, &staging);
    let mut out = Vec::with_capacity((unpadded * size.height) as usize);
    for y in 0..size.height as usize {
        let start = y * row as usize;
        out.extend_from_slice(&raw[start..start + unpadded as usize]);
    }
    out
}

fn render_external_resource(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    resource: wgpu::BindingResource<'_>,
    filter: wgpu::FilterMode,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("sample-ext"),
        source: wgpu::ShaderSource::Wgsl(SAMPLE_WGSL.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("ext-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::ExternalTexture,
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("ext-pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("ext-rp"),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        min_filter: filter,
        mag_filter: filter,
        ..Default::default()
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("ext-bg"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
        ],
    });
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ext-target"),
        size: wgpu::Extent3d { width: out_w, height: out_h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ext-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
    queue.submit([encoder.finish()]);
    read_rgba8(device, queue, &target)
}

#[test]
fn metal_adapter_advertises_external_texture_and_stays_native() {
    assert!(FEATURES.contains(wgpu::Features::EXTERNAL_TEXTURE));
    assert!(
        !crate::backend::wgpu_for(wgpu::Features::EXTERNAL_TEXTURE),
        "requesting EXTERNAL_TEXTURE must stay on Rune's native Metal backend",
    );
    let native_ad = native_adapter();
    let wgpu_ad = wgpu_metal_adapter();
    assert!(native_ad.features().contains(wgpu::Features::EXTERNAL_TEXTURE));
    assert!(wgpu_ad.features().contains(wgpu::Features::EXTERNAL_TEXTURE));
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn render_msl_lowers_texture_external_to_three_planes_and_params() {
    let wgsl = r#"
@group(0) @binding(0) var ext_tex: texture_external;
@group(0) @binding(1) var ext_smp: sampler;
@group(0) @binding(2) var extra_tex: texture_2d<f32>;
@group(0) @binding(3) var<uniform> tint: vec4<f32>;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i), 0.0, 0.0, 1.0);
}

@fragment fn fs() -> @location(0) vec4<f32> {
    let a = textureSampleBaseClampToEdge(ext_tex, ext_smp, vec2<f32>(0.5, 0.5));
    let b = textureLoad(extra_tex, vec2<u32>(0u, 0u), 0);
    return a * b * tint;
}
"#;
    let entries = [
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::ExternalTexture,
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 3,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        },
    ];
    let [_vs, fs] = render_msl(wgsl, &entries, (3, 0));
    assert!(fs.contains("NagaExternalTextureParams"), "missing params struct:\n{fs}");
    assert!(fs.contains("NagaExternalTextureWrapper"), "missing wrapper struct:\n{fs}");
    assert!(fs.contains("[[texture(0)]]"), "missing plane0 slot:\n{fs}");
    assert!(fs.contains("[[texture(1)]]"), "missing plane1 slot:\n{fs}");
    assert!(fs.contains("[[texture(2)]]"), "missing plane2 slot:\n{fs}");
    assert!(fs.contains("[[buffer(0)]]"), "missing params buffer slot:\n{fs}");
    // Subsequent texture/buffer shift past the 3 plane textures and 1 params buffer.
    assert!(fs.contains("[[texture(3)]]"), "extra_tex should land at texture(3):\n{fs}");
    assert!(fs.contains("[[buffer(1)]]"), "tint uniform should land at buffer(1):\n{fs}");
}

#[test]
fn rgba_and_bgra_external_texture_render_parity_with_wgpu() {
    let (ndev, nq) = device_with(&native_adapter(), wgpu::Features::EXTERNAL_TEXTURE);
    let (wdev, wq) = device_with(&wgpu_metal_adapter(), wgpu::Features::EXTERNAL_TEXTURE);

    // 4x4 distinct texels (each channel varied so BGRA vs RGBA swizzle is obvious).
    let pixels: Vec<u8> = (0..16u8)
        .flat_map(|i| [20 + i * 14, 240 - i * 12, 60 + (i % 4) * 50, 255])
        .collect();
    // Flip vertically and crop to inner 50% rectangle via sample_transform.
    let crop_flip: [f32; 6] = [0.5, 0.0, 0.0, -0.5, 0.25, 0.75];

    for (fmt, transform, dims) in [
        (wgpu::TextureFormat::Rgba8Unorm, IDENTITY_AFFINE, (4, 4)),
        (wgpu::TextureFormat::Bgra8Unorm, IDENTITY_AFFINE, (0, 0)),
        (wgpu::TextureFormat::Rgba8Unorm, crop_flip, (2, 2)),
    ] {
        let run = |dev: &wgpu::Device, q: &wgpu::Queue| {
            let tex = upload_2d(dev, q, fmt, 4, 4, 4, &pixels);
            let view = tex.create_view(&Default::default());
            let ext = dev.create_external_texture(
                &wgpu::ExternalTextureDescriptor {
                    label: Some("rgba-ext"),
                    width: dims.0,
                    height: dims.1,
                    format: wgpu::ExternalTextureFormat::Rgba,
                    yuv_conversion_matrix: IDENTITY_YUV,
                    gamut_conversion_matrix: IDENTITY_GAMUT,
                    src_transfer_function: Default::default(),
                    dst_transfer_function: Default::default(),
                    sample_transform: transform,
                    load_transform: IDENTITY_AFFINE,
                },
                &[&view],
            );
            render_external_resource(dev, q, wgpu::BindingResource::ExternalTexture(&ext), wgpu::FilterMode::Linear, 8, 8)
        };
        let got = run(&ndev, &nq);
        let want = run(&wdev, &wq);
        assert_eq!(got, want, "parity mismatch for {fmt:?} transform={transform:?}");
        assert!(got.iter().any(|&b| b != 0), "rendered output must be non-black");
    }
}

#[test]
fn nv12_bt709_and_bt601_ycbcr_transfer_and_gamut_parity_with_wgpu() {
    let (ndev, nq) = device_with(&native_adapter(), wgpu::Features::EXTERNAL_TEXTURE);
    let (wdev, wq) = device_with(&wgpu_metal_adapter(), wgpu::Features::EXTERNAL_TEXTURE);

    // 4x4 video-range Y plane + 2x2 interleaved CbCr plane with 4 quadrants (neutral, warm red,
    // green, blue) chosen inside safe non-negative RGB gamut after YCbCr matrix multiply.
    let y_data: [u8; 16] = [
        128, 128, 110, 110,
        128, 128, 110, 110,
        160, 160, 90, 90,
        160, 160, 90, 90,
    ];
    let uv_data: [u8; 8] = [
        128, 128, 100, 200,
        80, 85, 205, 110,
    ];

    let configs = [
        ("bt709-p3-tf", BT709_LIMITED_YUV, BT709_TO_P3_GAMUT, BT709_TF, SRGB_TF),
        ("bt601-srgb-id", BT601_LIMITED_YUV, IDENTITY_GAMUT, Default::default(), Default::default()),
    ];

    for (name, yuv, gamut, src_tf, dst_tf) in configs {
        let run = |dev: &wgpu::Device, q: &wgpu::Queue| {
            let y_tex = upload_2d(dev, q, wgpu::TextureFormat::R8Unorm, 4, 4, 1, &y_data);
            let uv_tex = upload_2d(dev, q, wgpu::TextureFormat::Rg8Unorm, 2, 2, 2, &uv_data);
            let y_view = y_tex.create_view(&Default::default());
            let uv_view = uv_tex.create_view(&Default::default());
            let ext = dev.create_external_texture(
                &wgpu::ExternalTextureDescriptor {
                    label: Some(name),
                    width: 4,
                    height: 4,
                    format: wgpu::ExternalTextureFormat::Nv12,
                    yuv_conversion_matrix: yuv,
                    gamut_conversion_matrix: gamut,
                    src_transfer_function: src_tf,
                    dst_transfer_function: dst_tf,
                    sample_transform: IDENTITY_AFFINE,
                    load_transform: IDENTITY_AFFINE,
                },
                &[&y_view, &uv_view],
            );
            render_external_resource(dev, q, wgpu::BindingResource::ExternalTexture(&ext), wgpu::FilterMode::Linear, 8, 8)
        };
        let got = run(&ndev, &nq);
        let want = run(&wdev, &wq);
        assert_eq!(got, want, "NV12 parity mismatch for {name}");
        // Sanity check that quadrants actually converted to distinct RGB colors (not raw Y grayscale).
        let q_red = &got[(1 * 8 + 6) * 4..(1 * 8 + 6) * 4 + 4];
        let q_green = &got[(6 * 8 + 1) * 4..(6 * 8 + 1) * 4 + 4];
        let q_blue = &got[(6 * 8 + 6) * 4..(6 * 8 + 6) * 4 + 4];
        assert!(q_red[0] > q_red[2] + 60, "{name}: expected warm red quadrant, got {q_red:?}");
        assert!(q_green[1] > q_green[0] + 60 && q_green[1] > q_green[2] + 60, "{name}: expected green quadrant, got {q_green:?}");
        assert!(q_blue[2] > q_blue[0] + 60, "{name}: expected blue quadrant, got {q_blue:?}");
    }
}

#[test]
fn p010_16bit_biplanar_and_yu12_triplanar_parity_with_wgpu() {
    let (ndev, nq) = device_with(&native_adapter(), wgpu::Features::EXTERNAL_TEXTURE);
    let wgpu_ad = wgpu_metal_adapter();
    let (wdev, wq) = device_with(
        &wgpu_ad,
        wgpu::Features::EXTERNAL_TEXTURE | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM,
    );

    // P010-style 16-bit unorm planes (10-bit codewords left-shifted by 6 into u16).
    let scale10 = |v8: u8| -> u16 { u16::from(v8) << 8 };
    let y16: [u16; 4] = [scale10(110), scale10(160), scale10(90), scale10(128)];
    let uv16: [u16; 2] = [scale10(100), scale10(200)];
    let run_p010 = |dev: &wgpu::Device, q: &wgpu::Queue| {
        let y_tex = upload_2d(dev, q, wgpu::TextureFormat::R16Unorm, 2, 2, 2, bytemuck::cast_slice(&y16));
        let uv_tex = upload_2d(dev, q, wgpu::TextureFormat::Rg16Unorm, 1, 1, 4, bytemuck::cast_slice(&uv16));
        let y_view = y_tex.create_view(&Default::default());
        let uv_view = uv_tex.create_view(&Default::default());
        let ext = dev.create_external_texture(
            &wgpu::ExternalTextureDescriptor {
                label: Some("p010"),
                width: 2,
                height: 2,
                format: wgpu::ExternalTextureFormat::Nv12,
                yuv_conversion_matrix: BT709_LIMITED_YUV,
                gamut_conversion_matrix: BT709_TO_P3_GAMUT,
                src_transfer_function: BT709_TF,
                dst_transfer_function: SRGB_TF,
                sample_transform: IDENTITY_AFFINE,
                load_transform: IDENTITY_AFFINE,
            },
            &[&y_view, &uv_view],
        );
        render_external_resource(dev, q, wgpu::BindingResource::ExternalTexture(&ext), wgpu::FilterMode::Nearest, 4, 4)
    };
    assert_eq!(run_p010(&ndev, &nq), run_p010(&wdev, &wq), "P010 16-bit bi-planar parity mismatch");

    // YU12 tri-planar 8-bit planes (separate Y, Cb, Cr).
    let y8: [u8; 4] = [128, 110, 160, 90];
    let u8_p: [u8; 4] = [128, 100, 80, 205];
    let v8_p: [u8; 4] = [128, 200, 85, 110];
    let run_yu12 = |dev: &wgpu::Device, q: &wgpu::Queue| {
        let yt = upload_2d(dev, q, wgpu::TextureFormat::R8Unorm, 2, 2, 1, &y8);
        let ut = upload_2d(dev, q, wgpu::TextureFormat::R8Unorm, 2, 2, 1, &u8_p);
        let vt = upload_2d(dev, q, wgpu::TextureFormat::R8Unorm, 2, 2, 1, &v8_p);
        let (yv, uv, vv) = (yt.create_view(&Default::default()), ut.create_view(&Default::default()), vt.create_view(&Default::default()));
        let ext = dev.create_external_texture(
            &wgpu::ExternalTextureDescriptor {
                label: Some("yu12"),
                width: 2,
                height: 2,
                format: wgpu::ExternalTextureFormat::Yu12,
                yuv_conversion_matrix: BT709_LIMITED_YUV,
                gamut_conversion_matrix: IDENTITY_GAMUT,
                src_transfer_function: Default::default(),
                dst_transfer_function: Default::default(),
                sample_transform: IDENTITY_AFFINE,
                load_transform: IDENTITY_AFFINE,
            },
            &[&yv, &uv, &vv],
        );
        render_external_resource(dev, q, wgpu::BindingResource::ExternalTexture(&ext), wgpu::FilterMode::Linear, 4, 4)
    };
    assert_eq!(run_yu12(&ndev, &nq), run_yu12(&wdev, &wq), "YU12 tri-planar parity mismatch");
}

#[test]
fn direct_texture_view_bound_to_external_texture_matches_wgpu() {
    let (ndev, nq) = device_with(&native_adapter(), wgpu::Features::EXTERNAL_TEXTURE);
    let (wdev, wq) = device_with(&wgpu_metal_adapter(), wgpu::Features::EXTERNAL_TEXTURE);
    let pixels: [u8; 16] = [
        255, 40, 80, 255,
        20, 220, 100, 255,
        40, 90, 240, 255,
        200, 180, 60, 255,
    ];
    for fmt in [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Bgra8Unorm] {
        let run = |dev: &wgpu::Device, q: &wgpu::Queue| {
            let tex = upload_2d(dev, q, fmt, 2, 2, 4, &pixels);
            let view = tex.create_view(&Default::default());
            render_external_resource(dev, q, wgpu::BindingResource::TextureView(&view), wgpu::FilterMode::Linear, 4, 4)
        };
        assert_eq!(run(&ndev, &nq), run(&wdev, &wq), "direct TextureView parity mismatch for {fmt:?}");
    }
}

#[test]
fn compute_shader_derived_layout_and_multi_group_slots_match_wgpu() {
    let (ndev, nq) = device_with(&native_adapter(), wgpu::Features::EXTERNAL_TEXTURE);
    let (wdev, wq) = device_with(&wgpu_metal_adapter(), wgpu::Features::EXTERNAL_TEXTURE);

    let y_data: [u8; 16] = [
        128, 128, 110, 110,
        128, 128, 110, 110,
        160, 160, 90, 90,
        160, 160, 90, 90,
    ];
    let uv_data: [u8; 8] = [128, 128, 100, 200, 80, 85, 205, 110];
    let flip_load: [f32; 6] = [1.0, 0.0, 0.0, -1.0, 0.0, 3.0];

    let run = |dev: &wgpu::Device, q: &wgpu::Queue| {
        let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ext-cs"),
            source: wgpu::ShaderSource::Wgsl(COMPUTE_WGSL.into()),
        });
        let pipeline = dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("ext-cp"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let yt = upload_2d(dev, q, wgpu::TextureFormat::R8Unorm, 4, 4, 1, &y_data);
        let uvt = upload_2d(dev, q, wgpu::TextureFormat::Rg8Unorm, 2, 2, 2, &uv_data);
        let (yv, uv) = (yt.create_view(&Default::default()), uvt.create_view(&Default::default()));
        let ext = dev.create_external_texture(
            &wgpu::ExternalTextureDescriptor {
                label: Some("cs-nv12"),
                width: 4,
                height: 4,
                format: wgpu::ExternalTextureFormat::Nv12,
                yuv_conversion_matrix: BT709_LIMITED_YUV,
                gamut_conversion_matrix: BT709_TO_P3_GAMUT,
                src_transfer_function: BT709_TF,
                dst_transfer_function: SRGB_TF,
                sample_transform: IDENTITY_AFFINE,
                load_transform: flip_load,
            },
            &[&yv, &uv],
        );
        let sampler = dev.create_sampler(&wgpu::SamplerDescriptor {
            min_filter: wgpu::FilterMode::Linear,
            mag_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tint_tex = upload_2d(dev, q, wgpu::TextureFormat::Rgba8Unorm, 1, 1, 4, &[255, 128, 200, 255]);
        let tint_view = tint_tex.create_view(&Default::default());
        let scale_buf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        q.write_buffer(&scale_buf, 0, bytemuck::cast_slice(&[0.5f32, 0.75, 1.0, 1.0]));
        let out_size = (16 * 3 * 16) as u64;
        let out_buf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: out_size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback = dev.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: out_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let bg0 = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::ExternalTexture(&ext) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let bg1 = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(1),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&tint_view) },
                wgpu::BindGroupEntry { binding: 1, resource: scale_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: out_buf.as_entire_binding() },
            ],
        });
        let mut encoder = dev.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bg0, &[]);
            pass.set_bind_group(1, &bg1, &[]);
            pass.dispatch_workgroups(4, 4, 1);
        }
        encoder.copy_buffer_to_buffer(&out_buf, 0, &readback, 0, out_size);
        q.submit([encoder.finish()]);
        bytemuck::cast_slice::<u8, f32>(&read_buffer(dev, &readback)).to_vec()
    };

    let got = run(&ndev, &nq);
    let want = run(&wdev, &wq);
    assert_eq!(got.len(), want.len());
    for (i, (&g, &w)) in got.iter().zip(want.iter()).enumerate() {
        assert!((g - w).abs() <= 1e-5, "compute float[{i}] mismatch: native={g} wgpu={w}");
    }
    assert_eq!(&got[0..2], &[4.0, 4.0], "textureDimensions must return (4, 4)");
}

#[test]
fn texture_from_raw_external_texture_retains_owner_until_destroy_and_retire() {
    let (device, queue) = device_with(&native_adapter(), wgpu::Features::EXTERNAL_TEXTURE);
    let raw_dev = raw_device(&device).expect("native MTLDevice");

    let make_raw = |fmt: MTLPixelFormat, w: usize, h: usize| {
        let d = MTLTextureDescriptor::new();
        d.setTextureType(MTLTextureType::Type2D);
        d.setPixelFormat(fmt);
        // SAFETY: nonzero 2D dimensions within Metal device limits.
        #[allow(unsafe_code)]
        unsafe {
            d.setWidth(w);
            d.setHeight(h);
        }
        d.setUsage(MTLTextureUsage::ShaderRead);
        d.setStorageMode(MTLStorageMode::Shared);
        raw_dev.newTextureWithDescriptor(&d).expect("raw MTLTexture")
    };

    let sentinel = Arc::new(42u32);
    let weak: Weak<u32> = Arc::downgrade(&sentinel);
    let y_desc = wgpu::TextureDescriptor {
        label: Some("cv-y"),
        size: wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    let uv_desc = wgpu::TextureDescriptor {
        label: Some("cv-uv"),
        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        format: wgpu::TextureFormat::Rg8Unorm,
        ..y_desc
    };
    let y_tex = texture_from_raw(make_raw(MTLPixelFormat::R8Unorm, 2, 2), &y_desc, sentinel.clone());
    let uv_tex = texture_from_raw(make_raw(MTLPixelFormat::RG8Unorm, 1, 1), &uv_desc, sentinel);
    let y_view = y_tex.create_view(&Default::default());
    let uv_view = uv_tex.create_view(&Default::default());
    let ext = device.create_external_texture(
        &wgpu::ExternalTextureDescriptor {
            label: Some("cv-ext"),
            width: 2,
            height: 2,
            format: wgpu::ExternalTextureFormat::Nv12,
            yuv_conversion_matrix: BT709_LIMITED_YUV,
            gamut_conversion_matrix: IDENTITY_GAMUT,
            src_transfer_function: Default::default(),
            dst_transfer_function: Default::default(),
            sample_transform: IDENTITY_AFFINE,
            load_transform: IDENTITY_AFFINE,
        },
        &[&y_view, &uv_view],
    );
    drop(y_view);
    drop(uv_view);
    drop(y_tex);
    drop(uv_tex);
    assert!(weak.strong_count() > 0, "ExternalTexture must keep CoreVideo owner alive");

    let px = render_external_resource(&device, &queue, wgpu::BindingResource::ExternalTexture(&ext), wgpu::FilterMode::Nearest, 2, 2);
    assert_eq!(px.len(), 2 * 2 * 4);
    ext.destroy();
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(weak.strong_count(), 0, "ExternalTexture::destroy must release CoreVideo owner promptly once GPU work retires");
}

#[test]
fn external_texture_validation_and_oom_report_errors_without_panicking() {
    let adapter = native_adapter();
    let (no_feat_dev, _q0) = device_with(&adapter, wgpu::Features::empty());
    let (device, queue) = device_with(&adapter, wgpu::Features::EXTERNAL_TEXTURE);
    let (other_dev, _q2) = device_with(&adapter, wgpu::Features::EXTERNAL_TEXTURE);

    let rgba_desc = wgpu::ExternalTextureDescriptor {
        label: Some("val-rgba"),
        width: 2,
        height: 2,
        format: wgpu::ExternalTextureFormat::Rgba,
        yuv_conversion_matrix: IDENTITY_YUV,
        gamut_conversion_matrix: IDENTITY_GAMUT,
        src_transfer_function: Default::default(),
        dst_transfer_function: Default::default(),
        sample_transform: IDENTITY_AFFINE,
        load_transform: IDENTITY_AFFINE,
    };

    // 1. Missing EXTERNAL_TEXTURE feature on create_external_texture & create_bind_group_layout.
    let s = no_feat_dev.push_error_scope(wgpu::ErrorFilter::Validation);
    let _inv = no_feat_dev.create_external_texture(&rgba_desc, &[]);
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("EXTERNAL_TEXTURE")));

    let s = no_feat_dev.push_error_scope(wgpu::ErrorFilter::Validation);
    let bad_bgl = no_feat_dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("no-feat-bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::ExternalTexture,
            count: None,
        }],
    });
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("EXTERNAL_TEXTURE")));
    // Propagating invalid BGL through PipelineLayout and RenderPipeline must not panic or double-error.
    let bad_pl = no_feat_dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bad_bgl)],
        immediate_size: 0,
    });
    let m = no_feat_dev.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(SAMPLE_WGSL.into()),
    });
    let _bad_rp = no_feat_dev.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&bad_pl),
        vertex: wgpu::VertexState { module: &m, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &m,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState::from(wgpu::TextureFormat::Rgba8Unorm))],
        }),
        multiview_mask: None,
        cache: None,
    });

    // 2. Wrong plane count and wrong component count.
    let y = upload_2d(&device, &queue, wgpu::TextureFormat::R8Unorm, 2, 2, 1, &[128; 4]);
    let y_view = y.create_view(&Default::default());
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _bad_cnt = device.create_external_texture(&rgba_desc, &[]);
    assert!(rune_core::task::block_on(s.pop()).is_some());

    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _bad_fmt = device.create_external_texture(&rgba_desc, &[&y_view]);
    assert!(rune_core::task::block_on(s.pop()).is_some());

    // 3. Cross-device plane view and cross-device external texture.
    let other_tex = other_dev.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let other_view = other_tex.create_view(&Default::default());
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _cross = device.create_external_texture(&rgba_desc, &[&other_view]);
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("different device")));

    let other_ext = other_dev.create_external_texture(&rgba_desc, &[&other_view]);
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::ExternalTexture,
            count: None,
        }],
    });
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _cross_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::ExternalTexture(&other_ext) }],
    });
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("different device")));

    // 4. Destroyed external texture fails bind group creation with Validation.
    let good_tex = upload_2d(&device, &queue, wgpu::TextureFormat::Rgba8Unorm, 2, 2, 4, &[255; 16]);
    let good_view = good_tex.create_view(&Default::default());
    let ext = device.create_external_texture(&rgba_desc, &[&good_view]);
    ext.destroy();
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _destroyed_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::ExternalTexture(&ext) }],
    });
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("destroyed")));

    // 5. Invalid direct TextureView (sRGB format) and mismatched resource type report Validation.
    let srgb_tex = upload_2d(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, 2, 2, 4, &[255; 16]);
    let srgb_view = srgb_tex.create_view(&Default::default());
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _bad_tv_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&srgb_view) }],
    });
    assert!(rune_core::task::block_on(s.pop()).is_some());

    let smp = device.create_sampler(&Default::default());
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _wrong_res = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Sampler(&smp) }],
    });
    assert!(rune_core::task::block_on(s.pop()).is_some());

    // 6. OOM allocating the 208-byte params buffer reports OutOfMemory and yields an invalid handle.
    device.as_custom::<MetalDevice>().unwrap().shared.set_faults(super::device::fault::BUFFER_BYTES);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let oom_ext = device.create_external_texture(&rgba_desc, &[&good_view]);
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    // Rendering with the invalid external texture skips cleanly, leaving the opaque Color::BLACK clear untouched.
    let skipped = render_external_resource(&device, &queue, wgpu::BindingResource::ExternalTexture(&oom_ext), wgpu::FilterMode::Nearest, 2, 2);
    assert!(
        skipped.chunks_exact(4).all(|px| px == [0, 0, 0, 255]),
        "expected untouched Color::BLACK clear pixels, got {skipped:?}",
    );
}
