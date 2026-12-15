//! Live macOS parity tests for `FLOAT32_FILTERABLE`, `RG11B10UFLOAT_RENDERABLE`, and `SHADER_F16`
//! on Rune's native Metal backend compared against wgpu's Metal backend (#4568).

use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLDevice, MTLGPUFamily};

use super::*;

const WANTED: wgpu::Features = wgpu::Features::FLOAT32_FILTERABLE
    .union(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
    .union(wgpu::Features::SHADER_F16);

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
    rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal device with required features")
}

fn read_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    bytes_per_texel: u32,
) -> Vec<u8> {
    let size = texture.size();
    let unpadded = size.width * bytes_per_texel;
    let row = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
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
    let mut packed = Vec::with_capacity((unpadded * size.height) as usize);
    for y in 0..size.height as usize {
        let start = y * row as usize;
        packed.extend_from_slice(&raw[start..start + unpadded as usize]);
    }
    packed
}

/// Exact IEEE 754 binary16 encoding for finite normal binary fractions and zero used by tests.
fn f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    if value == 0.0 {
        return sign;
    }
    assert_eq!(bits & 0x1fff, 0, "{value} must be exactly representable as f16");
    let exp = (((bits >> 23) & 0xff) as i32) - 127 + 15;
    assert!((1..=30).contains(&exp), "{value} exponent out of normal f16 range");
    let frac = ((bits >> 13) & 0x03ff) as u16;
    sign | ((exp as u16) << 10) | frac
}

#[test]
fn metal_adapter_stays_native_and_advertises_supported_features() {
    assert!(FEATURES.contains(WANTED));
    assert!(
        !crate::backend::wgpu_for(WANTED),
        "a compositor requesting FLOAT32_FILTERABLE, RG11B10UFLOAT_RENDERABLE, and SHADER_F16 must stay on Rune's Metal backend",
    );

    let adapter = native_adapter();
    let features = adapter.features();
    assert_eq!(
        crate::backend::free_features(&adapter),
        features - wgpu::Features::all_experimental_mask(),
        "free_features returns the exact non-experimental per-device feature set",
    );

    let (device, _queue) = device_with(&adapter, features & WANTED);
    let raw: &ProtocolObject<dyn MTLDevice> = raw_device(&device).expect("native MTLDevice");
    let supports_f32_filter = super::device::probe_float32_filtering(raw)
        .unwrap_or_else(|| raw.supportsFamily(MTLGPUFamily::Mac2) || raw.supportsFamily(MTLGPUFamily::Apple9));
    let supports_rg11 = raw.supportsFamily(MTLGPUFamily::Apple3)
        || raw.supportsFamily(MTLGPUFamily::Mac2)
        || raw.supportsFamily(MTLGPUFamily::Metal3);
    let supports_f16 = (raw.supportsFamily(MTLGPUFamily::Apple1)
        || raw.supportsFamily(MTLGPUFamily::Mac2)
        || raw.supportsFamily(MTLGPUFamily::Metal3))
        && super::device::msl_version(raw).0 >= crate::features::SHADER_F16_MIN_MSL;

    assert_eq!(features.contains(wgpu::Features::FLOAT32_FILTERABLE), supports_f32_filter);
    assert_eq!(features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE), supports_rg11);
    assert_eq!(features.contains(wgpu::Features::SHADER_F16), supports_f16);
    assert_eq!(
        features.contains(wgpu::Features::PIPELINE_CACHE),
        super::device::supports_binary_archive(raw),
    );
    assert_eq!(device.features(), features & WANTED);
    assert!(crate::backend::serves(&device, WANTED));

    // Texture format features stay consistent with adapter feature flags.
    use wgpu::{TextureFormat as Tf, TextureFormatFeatureFlags as F, TextureUsages as U};
    for fmt in [Tf::R32Float, Tf::Rg32Float, Tf::Rgba32Float] {
        assert_eq!(
            adapter.get_texture_format_features(fmt).flags.contains(F::FILTERABLE),
            supports_f32_filter,
            "{fmt:?} FILTERABLE flag must match FLOAT32_FILTERABLE",
        );
    }
    let rg11 = adapter.get_texture_format_features(Tf::Rg11b10Ufloat);
    assert!(rg11.flags.contains(F::FILTERABLE));
    assert_eq!(rg11.allowed_usages.contains(U::RENDER_ATTACHMENT), supports_rg11);
    assert_eq!(rg11.flags.contains(F::BLENDABLE | F::MULTISAMPLE_RESOLVE), supports_rg11);

    // Requesting a feature the native backend does not offer must fail cleanly.
    let rejected = rune_core::task::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: wgpu::Features::POLYGON_MODE_LINE,
        required_limits: adapter.limits(),
        ..Default::default()
    }));
    assert!(rejected.is_err(), "unsupported required_features must be rejected");
}

const CUBEMAP_WGSL: &str = r#"
@group(0) @binding(0) var env_cube: texture_cube<f32>;
@group(0) @binding(1) var env_samp: sampler;
@group(0) @binding(2) var r32_tex: texture_2d<f32>;
@group(0) @binding(3) var rg32_tex: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(pos[vi], 0.0, 1.0);
}

@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let idx = u32(pos.x);
    let row = u32(pos.y);
    if row == 1u {
        let uv = vec2<f32>((f32(idx) + 0.5) / 8.0, 0.35);
        let r = textureSampleLevel(r32_tex, env_samp, uv, 0.0).x;
        let rg = textureSampleLevel(rg32_tex, env_samp, uv, 0.0).xy;
        return vec4<f32>(r, rg.x, rg.y, 1.0);
    }
    // Sample each cube face off-center at fractional mip 0.5 to force trilinear filtering.
    var dir = vec3<f32>(1.0, 0.25, -0.35);
    switch idx {
        case 0u: { dir = vec3<f32>(1.0, 0.25, -0.35); }
        case 1u: { dir = vec3<f32>(-1.0, -0.25, 0.35); }
        case 2u: { dir = vec3<f32>(0.3, 1.0, -0.2); }
        case 3u: { dir = vec3<f32>(-0.3, -1.0, 0.2); }
        case 4u: { dir = vec3<f32>(0.2, -0.3, 1.0); }
        case 5u: { dir = vec3<f32>(-0.2, 0.3, -1.0); }
        case 6u: { dir = vec3<f32>(1.0, 0.9, 0.1); }
        default: { dir = vec3<f32>(-0.6, 0.7, 0.8); }
    }
    return textureSampleLevel(env_cube, env_samp, dir, 0.5);
}
"#;

fn run_float32_filterable(device: &wgpu::Device, queue: &wgpu::Queue, render_target_usage: bool) -> Vec<f32> {
    use wgpu::{ShaderStages as S, TextureFormat as Tf, TextureUsages as U};
    let mut cube_usage = U::TEXTURE_BINDING | U::COPY_DST;
    if render_target_usage {
        cube_usage |= U::RENDER_ATTACHMENT;
    }
    let cube = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr_env_cube"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 6 },
        mip_level_count: 2,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: Tf::Rgba32Float,
        usage: cube_usage,
        view_formats: &[],
    });
    let mut mip0 = Vec::with_capacity(6 * 4 * 4 * 4);
    for face in 0..6 {
        for y in 0..4 {
            for x in 0..4 {
                mip0.extend_from_slice(&[
                    (face as f32 + 1.0) * 2.0 + x as f32 * 0.5,
                    (y as f32) * 1.25 + face as f32 * 0.25,
                    0.5 + (x + y) as f32 * 0.75,
                    1.0 + face as f32 * 0.5,
                ]);
            }
        }
    }
    queue.write_texture(
        cube.as_image_copy(),
        bytemuck::cast_slice(&mip0),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * 16), rows_per_image: Some(4) },
        wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 6 },
    );
    let mut mip1 = Vec::with_capacity(6 * 2 * 2 * 4);
    for face in 0..6 {
        for y in 0..2 {
            for x in 0..2 {
                mip1.extend_from_slice(&[
                    10.0 + face as f32 + x as f32,
                    5.0 + y as f32 * 2.0,
                    2.5 + face as f32 * 0.5,
                    4.0,
                ]);
            }
        }
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &cube, mip_level: 1, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        bytemuck::cast_slice(&mip1),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(2 * 16), rows_per_image: Some(2) },
        wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 6 },
    );
    let cube_view = cube.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::Cube),
        array_layer_count: Some(6),
        ..Default::default()
    });

    let r32 = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("r32"),
        size: wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: Tf::R32Float,
        usage: U::TEXTURE_BINDING | U::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        r32.as_image_copy(),
        bytemuck::cast_slice(&[0.0f32, 4.0, 2.0, 8.0]),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: None },
        r32.size(),
    );
    let rg32 = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rg32"),
        size: wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: Tf::Rg32Float,
        usage: U::TEXTURE_BINDING | U::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        rg32.as_image_copy(),
        bytemuck::cast_slice(&[1.0f32, 10.0, 3.0, 20.0, 5.0, 30.0, 7.0, 40.0]),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None },
        rg32.size(),
    );

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("trilinear"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        ..Default::default()
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: S::FRAGMENT,
                count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::Cube,
                    multisampled: false,
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: S::FRAGMENT,
                count: None,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: S::FRAGMENT,
                count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: S::FRAGMENT,
                count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            },
        ],
    });
    let r32_view = r32.create_view(&Default::default());
    let rg32_view = rg32.create_view(&Default::default());
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&cube_view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&r32_view) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&rg32_view) },
        ],
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("cubemap_filter"),
        source: wgpu::ShaderSource::Wgsl(CUBEMAP_WGSL.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("cubemap_filter"),
        layout: Some(&layout),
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
            targets: &[Some(wgpu::ColorTargetState {
                format: Tf::Rgba32Float,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let out = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("out_f32"),
        size: wgpu::Extent3d { width: 8, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: Tf::Rgba32Float,
        usage: U::RENDER_ATTACHMENT | U::COPY_SRC,
        view_formats: &[],
    });
    let out_view = out.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &out_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
    queue.submit([encoder.finish()]);
    let bytes = read_texture(device, queue, &out, 16);
    bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

#[test]
fn float32_filterable_cubemap_and_2d_match_wgpu_metal() {
    let native = native_adapter();
    let theirs = wgpu_metal_adapter();
    if !native.features().contains(wgpu::Features::FLOAT32_FILTERABLE) {
        eprintln!("skipped: host Metal device reports supports32BitFloatFiltering == false");
        return;
    }
    assert!(theirs.features().contains(wgpu::Features::FLOAT32_FILTERABLE));
    let (nd, nq) = device_with(&native, wgpu::Features::FLOAT32_FILTERABLE);
    let (wd, wq) = device_with(&theirs, wgpu::Features::FLOAT32_FILTERABLE);

    // Exercise both Shared (sampled-only) and Private (RENDER_ATTACHMENT) cube map storage modes.
    for render_target_usage in [false, true] {
        let got = run_float32_filterable(&nd, &nq, render_target_usage);
        let want = run_float32_filterable(&wd, &wq, render_target_usage);
        assert_eq!(got.len(), want.len());
        // Row 0 face 0 alpha blends mip0 (1.0) and mip1 (4.0) at mip 0.5 -> strictly between 1 and 4.
        assert!(got[3] > 1.5 && got[3] < 3.5, "expected trilinear mip blend, got {}", got[3]);
        for (i, (a, b)) in got.iter().zip(&want).enumerate() {
            assert!(
                (a - b).abs() <= 1e-4,
                "float32 filtered sample mismatch at {i} (rt={render_target_usage}): native={a} wgpu={b}",
            );
        }
    }
}

const RG11B10_WGSL: &str = r#"
@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-0.8, -0.8),
        vec2<f32>(0.9, -0.4),
        vec2<f32>(-0.2, 0.9),
    );
    return vec4<f32>(pos[vi], 0.0, 1.0);
}

@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(1.5 + pos.x * 0.125, 0.75 + pos.y * 0.0625, 3.0, 0.5);
}
"#;

fn run_rg11b10(device: &wgpu::Device, queue: &wgpu::Queue, sample_count: u32) -> Vec<u8> {
    use wgpu::{TextureFormat as Tf, TextureUsages as U};
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("rg11b10"),
        source: wgpu::ShaderSource::Wgsl(RG11B10_WGSL.into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("rg11b10"),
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
            targets: &[Some(wgpu::ColorTargetState {
                format: Tf::Rg11b10Ufloat,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState { count: sample_count, ..Default::default() },
        multiview_mask: None,
        cache: None,
    });
    let make_tex = |samples, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: Tf::Rg11b10Ufloat,
            usage,
            view_formats: &[],
        })
    };
    let resolved = make_tex(1, U::RENDER_ATTACHMENT | U::COPY_SRC);
    let msaa = (sample_count > 1).then(|| make_tex(sample_count, U::RENDER_ATTACHMENT));
    let resolved_view = resolved.create_view(&Default::default());
    let msaa_view = msaa.as_ref().map(|t| t.create_view(&Default::default()));
    let (view, resolve_target) = match &msaa_view {
        Some(mv) => (mv, Some(&resolved_view)),
        None => (&resolved_view, None),
    };
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.25, g: 0.5, b: 1.0, a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    queue.submit([encoder.finish()]);
    read_texture(device, queue, &resolved, 4)
}

#[test]
fn rg11b10ufloat_render_blend_and_msaa_match_wgpu_metal() {
    let native = native_adapter();
    let theirs = wgpu_metal_adapter();
    if !native.features().contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE) {
        eprintln!("skipped: host Metal device lacks RG11B10UFLOAT_RENDERABLE");
        return;
    }
    assert!(theirs.features().contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE));
    let (nd, nq) = device_with(&native, wgpu::Features::RG11B10UFLOAT_RENDERABLE);
    let (wd, wq) = device_with(&theirs, wgpu::Features::RG11B10UFLOAT_RENDERABLE);

    for samples in [1u32, 4] {
        let got = run_rg11b10(&nd, &nq, samples);
        let want = run_rg11b10(&wd, &wq, samples);
        assert_eq!(got, want, "Rg11b10Ufloat output differed from wgpu Metal (sample_count={samples})");
        assert!(got.iter().any(|&b| b != 0), "expected non-zero Rg11b10Ufloat render output");
    }
}

const F16_RENDER_WGSL: &str = r#"
enable f16;
struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f16>,
};
@vertex fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VOut;
    out.pos = vec4<f32>(pos[vi], 0.0, 1.0);
    out.color = vec4<f16>(0.5h, 0.25h, 0.75h, 1.0h);
    return out;
}
@fragment fn fs(in: VOut) -> @location(0) vec4<f32> {
    let tint = vec4<f16>(0.5h, 1.0h, 0.5h, 1.0h);
    return vec4<f32>(in.color * tint);
}
"#;

const F16_COMPUTE_WGSL: &str = r#"
enable f16;
@group(0) @binding(0) var<storage, read> src: array<vec4<f16>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f16>>;
@compute @workgroup_size(4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    let scale = vec4<f16>(1.5h, 0.75h, 2.0h, 0.5h);
    let bias = vec4<f16>(0.25h, 0.5h, 0.125h, 1.0h);
    dst[i] = fma(src[i], scale, bias);
}
"#;

fn run_f16_render(device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<u8> {
    use wgpu::{TextureFormat as Tf, TextureUsages as U};
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("f16_render"),
        source: wgpu::ShaderSource::Wgsl(F16_RENDER_WGSL.into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("f16_render"),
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
            targets: &[Some(wgpu::ColorTargetState {
                format: Tf::Rgba16Float,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: Tf::Rgba16Float,
        usage: U::RENDER_ATTACHMENT | U::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    queue.submit([encoder.finish()]);
    read_texture(device, queue, &target, 8)
}

fn run_f16_compute(device: &wgpu::Device, queue: &wgpu::Queue, input: &[u16]) -> Vec<u16> {
    use wgpu::BufferUsages as B;
    let byte_len = std::mem::size_of_val(input) as u64;
    let src = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("f16_src"),
        size: byte_len,
        usage: B::STORAGE | B::COPY_DST,
        mapped_at_creation: false,
    });
    let dst = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("f16_dst"),
        size: byte_len,
        usage: B::STORAGE | B::COPY_SRC,
        mapped_at_creation: false,
    });
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("f16_read"),
        size: byte_len,
        usage: B::COPY_DST | B::MAP_READ,
        mapped_at_creation: false,
    });
    queue.write_buffer(&src, 0, bytemuck::cast_slice(input));

    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("f16_compute"),
        source: wgpu::ShaderSource::Wgsl(F16_COMPUTE_WGSL.into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("f16_compute"),
        layout: None,
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: src.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: dst.as_entire_binding() },
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&dst, 0, &staging, 0, byte_len);
    queue.submit([encoder.finish()]);
    let bytes = read_buffer(device, &staging);
    bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

#[test]
fn shader_f16_msl_codegen_render_and_compute_match_wgpu_metal() {
    #[cfg(feature = "metal-wgsl-compiler")]
    {
        let [vs_msl, fs_msl] = render_msl(F16_RENDER_WGSL, &[], (3, 0));
        assert!(vs_msl.contains("half4"), "expected half4 in vertex MSL:\n{vs_msl}");
        assert!(fs_msl.contains("half4"), "expected half4 in fragment MSL:\n{fs_msl}");
    }

    let native = native_adapter();
    let theirs = wgpu_metal_adapter();
    if !native.features().contains(wgpu::Features::SHADER_F16) {
        eprintln!("skipped: host Metal device lacks SHADER_F16");
        return;
    }
    assert!(theirs.features().contains(wgpu::Features::SHADER_F16));
    let (nd, nq) = device_with(&native, wgpu::Features::SHADER_F16);
    let (wd, wq) = device_with(&theirs, wgpu::Features::SHADER_F16);

    let got_render = run_f16_render(&nd, &nq);
    let want_render = run_f16_render(&wd, &wq);
    assert_eq!(got_render, want_render, "f16 render output differed from wgpu Metal");
    let first_pixel: Vec<u16> = got_render[..8]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(first_pixel, [f16_bits(0.25), f16_bits(0.25), f16_bits(0.375), f16_bits(1.0)]);

    let src_f32: [[f32; 4]; 4] = [
        [1.0, 2.0, 0.5, 4.0],
        [2.0, 4.0, 1.0, 0.0],
        [-1.0, 0.0, 0.25, 2.0],
        [0.5, 1.0, 1.5, -1.0],
    ];
    let scale = [1.5f32, 0.75, 2.0, 0.5];
    let bias = [0.25f32, 0.5, 0.125, 1.0];
    let input: Vec<u16> = src_f32.iter().flatten().map(|&v| f16_bits(v)).collect();
    let expected: Vec<u16> = src_f32
        .iter()
        .flat_map(|v| (0..4).map(move |i| f16_bits(v[i] * scale[i] + bias[i])))
        .collect();

    let got_compute = run_f16_compute(&nd, &nq, &input);
    let want_compute = run_f16_compute(&wd, &wq, &input);
    assert_eq!(got_compute, expected, "f16 compute fma values mismatch");
    assert_eq!(got_compute, want_compute, "f16 compute output differed from wgpu Metal");
}
