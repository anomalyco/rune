//! Live macOS Metal GPU parity tests for Tier 2 argument-buffer binding arrays compared against
//! `wgpu`'s Metal backend (`#4571`).

use std::num::NonZeroU32;
use std::sync::{Arc, Weak};

use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureUsage};
use wgpu::{
    AddressMode, BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor,
    BindGroupLayoutEntry, BindingResource, BindingType, BufferBinding, BufferBindingType,
    BufferDescriptor, BufferUsages, Color, ColorTargetState, ComputePassDescriptor,
    ComputePipelineDescriptor, DeviceDescriptor, Error, ErrorFilter, Extent3d, Features,
    FilterMode, FragmentState, InstanceDescriptor, Limits, LoadOp, MapMode,
    Operations, PipelineLayoutDescriptor, PollType, RenderBundleEncoderDescriptor,
    RenderPassColorAttachment, RenderPassDescriptor, RenderPipelineDescriptor,
    SamplerBindingType, SamplerDescriptor, ShaderModuleDescriptor, ShaderSource, ShaderStages,
    StorageTextureAccess, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDescriptor,
    TextureDimension, TextureFormat, TextureSampleType, TextureUsages, TextureViewDescriptor,
    TextureViewDimension, VertexState,
};

use crate::binding_array::METAL_BINDING_ARRAY_FEATURES;
use super::{FEATURES, MetalDevice, device::fault, instance, raw_device, texture_from_raw};

fn nz(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("non-zero binding count")
}

fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(instance().request_adapter(&Default::default())).expect("native Metal adapter")
}

fn wgpu_metal_adapter() -> wgpu::Adapter {
    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::METAL;
    let inst = wgpu::Instance::new(desc);
    rune_core::task::block_on(inst.request_adapter(&Default::default())).expect("wgpu Metal adapter")
}

fn device_with(adapter: &wgpu::Adapter, required_features: Features) -> (wgpu::Device, wgpu::Queue) {
    let desc = DeviceDescriptor {
        required_features,
        required_limits: adapter.limits(),
        ..Default::default()
    };
    rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal device with required features")
}

fn read_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(MapMode::Read, |_| {});
    device.poll(PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

fn read_texture_rgba8(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture) -> Vec<u8> {
    let size = tex.size();
    let unpadded = size.width * 4;
    let row = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&BufferDescriptor {
        label: None,
        size: u64::from(row) * u64::from(size.height),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &staging,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(size.height),
            },
        },
        size,
    );
    queue.submit([enc.finish()]);
    let raw = read_buffer(device, &staging);
    let mut packed = Vec::with_capacity((unpadded * size.height) as usize);
    for y in 0..size.height as usize {
        let start = y * row as usize;
        packed.extend_from_slice(&raw[start..start + unpadded as usize]);
    }
    packed
}

fn rgba_tex_1x1(device: &wgpu::Device, queue: &wgpu::Queue, pixel: [u8; 4]) -> wgpu::Texture {
    let size = Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
    let tex = device.create_texture(&TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        &pixel,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
        size,
    );
    tex
}

fn rgba_target(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&TextureDescriptor {
        label: None,
        size: Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn color_for_index(i: u32) -> [u8; 4] {
    [(i * 4) as u8, (255u32.saturating_sub(i * 3)) as u8, ((i * 19 + 17) & 0xff) as u8, 255]
}

fn tex_entry(binding: u32, visibility: ShaderStages, filterable: bool, count: Option<u32>) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Texture {
            sample_type: TextureSampleType::Float { filterable },
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        },
        count: count.map(nz),
    }
}

fn clear_pass<'a>(enc: &'a mut wgpu::CommandEncoder, view: &'a wgpu::TextureView) -> wgpu::RenderPass<'a> {
    enc.begin_render_pass(&RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(RenderPassColorAttachment {
            view, depth_slice: None, resolve_target: None,
            ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
        })],
        depth_stencil_attachment: None, timestamp_writes: None,
        occlusion_query_set: None, multiview_mask: None,
    })
}

const GRID_64_WGSL: &str = r#"
enable wgpu_binding_array;
@group(0) @binding(0) var textures: binding_array<texture_2d<f32>, 64>;
@group(0) @binding(1) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) idx: u32,
}

@vertex fn vs(@builtin(vertex_index) vid: u32, @builtin(instance_index) iid: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let col = f32(iid % 8u);
    let row = f32(iid / 8u);
    let p = (vec2<f32>(col, row) + corners[vid]) / 8.0;
    let ndc = vec2<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0);
    return VsOut(vec4<f32>(ndc, 0.0, 1.0), iid);
}

@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(textures[in.idx], samp, vec2<f32>(0.5, 0.5));
}
"#;

fn draw_64_texture_grid(adapter: &wgpu::Adapter, via_bundle: bool, bind_count: u32) -> Vec<u8> {
    let mut feats = Features::TEXTURE_BINDING_ARRAY
        | Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING;
    if bind_count < 64 {
        feats |= Features::PARTIALLY_BOUND_BINDING_ARRAY;
    }
    let (device, queue) = device_with(adapter, feats);
    let textures: Vec<_> = (0..bind_count).map(|i| rgba_tex_1x1(&device, &queue, color_for_index(i))).collect();
    let views: Vec<_> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
    let view_refs: Vec<_> = views.iter().collect();
    let sampler = device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Nearest,
        min_filter: FilterMode::Nearest,
        ..Default::default()
    });
    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("grid64-bgl"),
        entries: &[
            tex_entry(0, ShaderStages::FRAGMENT, true, Some(64)),
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: Some("grid64-bg"),
        layout: &bgl,
        entries: &[
            BindGroupEntry { binding: 0, resource: BindingResource::TextureViewArray(&view_refs) },
            BindGroupEntry { binding: 1, resource: BindingResource::Sampler(&sampler) },
        ],
    });
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("grid64-pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("grid64-wgsl"),
        source: ShaderSource::Wgsl(GRID_64_WGSL.into()),
    });
    let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("grid64-rp"),
        layout: Some(&pl),
        vertex: VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(ColorTargetState::from(TextureFormat::Rgba8Unorm))],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let target = rgba_target(&device, 8, 8);
    let target_view = target.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    if via_bundle {
        let mut rbe = device.create_render_bundle_encoder(&RenderBundleEncoderDescriptor {
            label: Some("grid64-bundle"),
            color_formats: &[Some(TextureFormat::Rgba8Unorm)],
            depth_stencil: None,
            sample_count: 1,
            multiview: None,
        });
        rbe.set_pipeline(&pipeline);
        rbe.set_bind_group(0, &bg, &[]);
        rbe.draw(0..6, 0..bind_count);
        let bundle = rbe.finish(&Default::default());
        // Drop source handles before executing the bundle to verify strong retention.
        drop(bg);
        drop(view_refs);
        drop(views);
        drop(textures);
        drop(sampler);
        let mut pass = clear_pass(&mut enc, &target_view);
        pass.execute_bundles([&bundle]);
    } else {
        let mut pass = clear_pass(&mut enc, &target_view);
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..6, 0..bind_count);
    }
    queue.submit([enc.finish()]);
    read_texture_rgba8(&device, &queue, &target)
}

#[test]
fn adapter_binding_array_features_and_limits_match_wgpu_metal() {
    assert!(FEATURES.contains(METAL_BINDING_ARRAY_FEATURES));
    assert!(
        !crate::backend::wgpu_for(METAL_BINDING_ARRAY_FEATURES),
        "requesting Metal binding-array features must stay on Rune's native Metal backend",
    );
    let native = native_adapter();
    let wgpu = wgpu_metal_adapter();
    assert_eq!(
        native.features() & METAL_BINDING_ARRAY_FEATURES,
        wgpu.features() & METAL_BINDING_ARRAY_FEATURES,
        "binding-array feature mask must match wgpu Metal adapter",
    );
    assert!(!native.features().contains(Features::UNIFORM_BUFFER_BINDING_ARRAYS));
    assert!(!native.features().contains(Features::ACCELERATION_STRUCTURE_BINDING_ARRAY));
    let nl = native.limits();
    let wl = wgpu.limits();
    assert_eq!(nl.max_binding_array_elements_per_shader_stage, wl.max_binding_array_elements_per_shader_stage);
    assert_eq!(nl.max_binding_array_sampler_elements_per_shader_stage, wl.max_binding_array_sampler_elements_per_shader_stage);
}

#[test]
fn render_64_texture_binding_array_per_instance_and_bundle_match_wgpu() {
    let native = native_adapter();
    let needed = Features::TEXTURE_BINDING_ARRAY
        | Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
        | Features::PARTIALLY_BOUND_BINDING_ARRAY;
    if !native.features().contains(needed) {
        eprintln!("skipped: Metal adapter lacks Tier 2 texture binding arrays");
        return;
    }
    let wgpu = wgpu_metal_adapter();

    // Full 64-texture per-instance grid (issue #4571 acceptance criterion).
    let expected_native = draw_64_texture_grid(&native, false, 64);
    let expected_wgpu = draw_64_texture_grid(&wgpu, false, 64);
    assert_eq!(expected_native, expected_wgpu, "64-texture binding array must match wgpu pixel-for-pixel");
    for i in 0..64u32 {
        let off = (i * 4) as usize;
        assert_eq!(&expected_native[off..off + 4], &color_for_index(i), "texel {i} mismatch");
    }

    // Same 64-texture draw replayed through a RenderBundle after dropping source handles.
    let bundle_native = draw_64_texture_grid(&native, true, 64);
    assert_eq!(bundle_native, expected_wgpu, "RenderBundle replay with 64-texture binding array must match wgpu");

    // Partially bound array: layout declares count=64, bind group supplies only 5 textures.
    let partial_native = draw_64_texture_grid(&native, false, 5);
    let partial_wgpu = draw_64_texture_grid(&wgpu, false, 5);
    assert_eq!(partial_native, partial_wgpu, "partially bound 5/64 texture array must match wgpu");
    for i in 0..5u32 {
        let off = (i * 4) as usize;
        assert_eq!(&partial_native[off..off + 4], &color_for_index(i));
    }
    assert_eq!(&partial_native[5 * 4..6 * 4], &[0, 0, 0, 0]);
}

#[test]
fn sampler_array_and_vertex_fragment_shared_texture_array_match_wgpu() {
    let native = native_adapter();
    let needed = Features::TEXTURE_BINDING_ARRAY
        | Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING;
    if !native.features().contains(needed) {
        eprintln!("skipped: Metal adapter lacks Tier 2 texture/sampler binding arrays");
        return;
    }
    let wgpu = wgpu_metal_adapter();
    let wgsl = r#"
        enable wgpu_binding_array;
        @group(0) @binding(0) var texs: binding_array<texture_2d<f32>, 2>;
        @group(0) @binding(1) var samps: binding_array<sampler, 2>;
        struct VsOut {
            @builtin(position) pos: vec4<f32>,
            @location(0) @interpolate(flat) vcolor: vec4<f32>,
            @location(1) @interpolate(flat) idx: u32,
        }
        @vertex fn vs(@builtin(vertex_index) vid: u32, @builtin(instance_index) iid: u32) -> VsOut {
            var corners = array<vec2<f32>, 6>(
                vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
                vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
            );
            let x = (f32(iid) + corners[vid].x) - 1.0;
            let y = 1.0 - corners[vid].y * 2.0;
            let vc = textureLoad(texs[iid], vec2<i32>(0, 0), 0);
            return VsOut(vec4<f32>(x, y, 0.0, 1.0), vc, iid);
        }
        @fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
            // Sample at u=1.25: sampler[0] is ClampToEdge (right texel), sampler[1] is Repeat (left texel).
            let s = textureSample(texs[in.idx], samps[in.idx], vec2<f32>(1.25, 0.5));
            return vec4<f32>(in.vcolor.r, s.g, s.b, 1.0);
        }
    "#;
    let run = |adapter: &wgpu::Adapter| -> Vec<u8> {
        let (device, queue) = device_with(adapter, needed);
        let make_2x1 = |left: [u8; 4], right: [u8; 4]| {
            let size = Extent3d { width: 2, height: 1, depth_or_array_layers: 1 };
            let t = device.create_texture(&TextureDescriptor {
                label: None, size, mip_level_count: 1, sample_count: 1,
                dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST, view_formats: &[],
            });
            let data = [left[0], left[1], left[2], left[3], right[0], right[1], right[2], right[3]];
            queue.write_texture(
                t.as_image_copy(), &data,
                TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: Some(1) },
                size,
            );
            t
        };
        let t0 = make_2x1([40, 10, 20, 255], [40, 200, 150, 255]);
        let t1 = make_2x1([120, 80, 240, 255], [120, 5, 10, 255]);
        let v0 = t0.create_view(&Default::default());
        let v1 = t1.create_view(&Default::default());
        let s_clamp = device.create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Nearest, min_filter: FilterMode::Nearest,
            ..Default::default()
        });
        let s_repeat = device.create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::Repeat,
            mag_filter: FilterMode::Nearest, min_filter: FilterMode::Nearest,
            ..Default::default()
        });
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: None, source: ShaderSource::Wgsl(wgsl.into()),
        });
        // Explicit PipelineLayout for wgpu parity (wgpu-core 30.0.1 derived layouts hardcode count: None).
        let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                tex_entry(0, ShaderStages::VERTEX | ShaderStages::FRAGMENT, true, Some(2)),
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: Some(nz(2)),
                },
            ],
        });
        let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: Some(&pl),
            vertex: VertexState {
                module: &shader, entry_point: Some("vs"),
                compilation_options: Default::default(), buffers: &[],
            },
            fragment: Some(FragmentState {
                module: &shader, entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState::from(TextureFormat::Rgba8Unorm))],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let bg = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[
                BindGroupEntry { binding: 0, resource: BindingResource::TextureViewArray(&[&v0, &v1]) },
                BindGroupEntry { binding: 1, resource: BindingResource::SamplerArray(&[&s_clamp, &s_repeat]) },
            ],
        });
        let target = rgba_target(&device, 2, 1);
        let tv = target.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = clear_pass(&mut enc, &tv);
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..6, 0..2);
        }
        // Drop samplers before submit to verify retained_samplers keeps gpuResourceIDs alive.
        drop(bg);
        drop(s_clamp);
        drop(s_repeat);
        queue.submit([enc.finish()]);
        read_texture_rgba8(&device, &queue, &target)
    };
    let got_native = run(&native);
    let got_wgpu = run(&wgpu);
    assert_eq!(got_native, got_wgpu);
    assert_eq!(got_native, [40, 200, 150, 255, 120, 80, 240, 255]);
}

#[test]
fn compute_texture_storage_texture_and_buffer_binding_arrays_match_wgpu() {
    let native = native_adapter();
    if !native.features().contains(METAL_BINDING_ARRAY_FEATURES) {
        eprintln!("skipped: Metal adapter lacks full Tier 2 binding-array feature set");
        return;
    }
    let wgpu = wgpu_metal_adapter();
    let wgsl = r#"
        enable wgpu_binding_array;
        struct DynBuf {
            values: array<u32>,
        }
        struct Ubo {
            bias: vec4<u32>,
        }
        @group(0) @binding(0) var src_tex: binding_array<texture_2d<f32>, 4>;
        @group(0) @binding(1) var dst_tex: binding_array<texture_storage_2d<rgba8unorm, write>, 4>;
        @group(0) @binding(2) var<storage, read> bufs: binding_array<DynBuf, 4>;
        @group(0) @binding(3) var<uniform> ubos: binding_array<Ubo, 2>;
        @group(0) @binding(4) var<storage, read_write> out_words: array<u32>;

        @compute @workgroup_size(4)
        fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
            let i = gid.x;
            let c = textureLoad(src_tex[i], vec2<i32>(0, 0), 0);
            textureStore(dst_tex[i], vec2<i32>(0, 0), vec4<f32>(c.b, c.g, c.r, 1.0));
            let len = arrayLength(&bufs[i].values);
            let bias = ubos[0].bias.x + ubos[1].bias.x;
            out_words[i] = len * 1000u + bufs[i].values[len - 1u] + bias;
        }
    "#;
    let run = |adapter: &wgpu::Adapter| -> (Vec<[u8; 4]>, Vec<u32>, Vec<u32>) {
        let (device, queue) = device_with(adapter, METAL_BINDING_ARRAY_FEATURES);
        let src: Vec<_> = (0..4u32).map(|i| rgba_tex_1x1(&device, &queue, [10 + i as u8 * 10, 50, 200 - i as u8 * 20, 255])).collect();
        let src_views: Vec<_> = src.iter().map(|t| t.create_view(&Default::default())).collect();
        let src_refs: Vec<_> = src_views.iter().collect();
        let dst: Vec<_> = (0..4).map(|_| device.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::STORAGE_BINDING | TextureUsages::COPY_SRC,
            view_formats: &[],
        })).collect();
        let dst_views: Vec<_> = dst.iter().map(|t| t.create_view(&Default::default())).collect();
        let dst_refs: Vec<_> = dst_views.iter().collect();

        // Storage buffers with distinct lengths (1, 2, 3, 4 u32s) to exercise `_mslBufferSizes`.
        let sbufs: Vec<_> = (0..4u32).map(|i| {
            let words: Vec<u32> = (1..=i + 1).map(|k| i * 10 + k).collect();
            let b = device.create_buffer(&BufferDescriptor {
                label: None,
                size: (words.len() * 4) as u64,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&b, 0, bytemuck::cast_slice(&words));
            b
        }).collect();
        let sbuf_binds: Vec<_> = sbufs.iter().map(|b| BufferBinding { buffer: b, offset: 0, size: None }).collect();

        let u0 = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        let u1 = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        queue.write_buffer(&u0, 0, bytemuck::cast_slice(&[5u32, 0, 0, 0]));
        queue.write_buffer(&u1, 0, bytemuck::cast_slice(&[7u32, 0, 0, 0]));

        let out = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC, mapped_at_creation: false,
        });
        let readback = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
        });

        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: None, source: ShaderSource::Wgsl(wgsl.into()),
        });
        let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                tex_entry(0, ShaderStages::COMPUTE, false, Some(4)),
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::COMPUTE,
                    ty: BindingType::StorageTexture {
                        access: StorageTextureAccess::WriteOnly,
                        format: TextureFormat::Rgba8Unorm,
                        view_dimension: TextureViewDimension::D2,
                    },
                    count: Some(nz(4)),
                },
                BindGroupLayoutEntry {
                    binding: 2,
                    visibility: ShaderStages::COMPUTE,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: Some(nz(4)),
                },
                BindGroupLayoutEntry {
                    binding: 3,
                    visibility: ShaderStages::COMPUTE,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: Some(nz(2)),
                },
                BindGroupLayoutEntry {
                    binding: 4,
                    visibility: ShaderStages::COMPUTE,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: None, layout: Some(&pl), module: &shader, entry_point: Some("main"),
            compilation_options: Default::default(), cache: None,
        });
        let bg = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[
                BindGroupEntry { binding: 0, resource: BindingResource::TextureViewArray(&src_refs) },
                BindGroupEntry { binding: 1, resource: BindingResource::TextureViewArray(&dst_refs) },
                BindGroupEntry { binding: 2, resource: BindingResource::BufferArray(&sbuf_binds) },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::BufferArray(&[
                        BufferBinding { buffer: &u0, offset: 0, size: None },
                        BufferBinding { buffer: &u1, offset: 0, size: None },
                    ]),
                },
                BindGroupEntry { binding: 4, resource: out.as_entire_binding() },
            ],
        });

        let dispatch_and_read = |device: &wgpu::Device, queue: &wgpu::Queue| -> Vec<u32> {
            let mut enc = device.create_command_encoder(&Default::default());
            {
                let mut cp = enc.begin_compute_pass(&ComputePassDescriptor { label: None, timestamp_writes: None });
                cp.set_pipeline(&pipeline);
                cp.set_bind_group(0, &bg, &[]);
                cp.dispatch_workgroups(1, 1, 1);
            }
            enc.copy_buffer_to_buffer(&out, 0, &readback, 0, 16);
            queue.submit([enc.finish()]);
            bytemuck::cast_slice(&read_buffer(device, &readback)).to_vec()
        };

        let pass1 = dispatch_and_read(&device, &queue);
        // Update u0 AFTER binding into BufferArray to verify pinned Store keeps the same gpuAddress.
        queue.write_buffer(&u0, 0, bytemuck::cast_slice(&[100u32, 0, 0, 0]));
        let pass2 = dispatch_and_read(&device, &queue);
        let pixels: Vec<[u8; 4]> = dst.iter().map(|t| {
            let p = read_texture_rgba8(&device, &queue, t);
            [p[0], p[1], p[2], p[3]]
        }).collect();
        (pixels, pass1, pass2)
    };
    let (np, n1, n2) = run(&native);
    let (wp, w1, w2) = run(&wgpu);
    assert_eq!(np, wp);
    assert_eq!(n1, w1);
    assert_eq!(n2, w2);
    assert_eq!(n1, [1013, 2024, 3035, 4046]);
    assert_eq!(n2, [1108, 2119, 3130, 4141]);
}

#[test]
fn lazy_init_and_foreign_owner_retention_work_for_texture_binding_arrays() {
    let native = native_adapter();
    if !native.features().contains(Features::TEXTURE_BINDING_ARRAY) {
        eprintln!("skipped: Metal adapter lacks Tier 2 texture binding arrays");
        return;
    }
    let (device, queue) = device_with(&native, Features::TEXTURE_BINDING_ARRAY);

    // 1. Uninitialized Private RENDER_ATTACHMENT | TEXTURE_BINDING texture inside TextureViewArray
    // must trigger LazyInit zero-clear before sampling.
    let lazy_tex = device.create_texture(&TextureDescriptor {
        label: Some("lazy-arr-tex"),
        size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let lazy_view = lazy_tex.create_view(&TextureViewDescriptor::default());

    // 2. Foreign texture_from_raw with Owner sentinel inside the same TextureViewArray.
    let raw_dev = raw_device(&device).expect("native MTLDevice");
    let raw_desc = MTLTextureDescriptor::new();
    raw_desc.setPixelFormat(MTLPixelFormat::RGBA8Unorm);
    // SAFETY: nonzero 2D dimensions within Metal device limits.
    #[allow(unsafe_code)]
    unsafe {
        raw_desc.setWidth(2);
        raw_desc.setHeight(2);
    }
    raw_desc.setUsage(MTLTextureUsage::ShaderRead);
    raw_desc.setStorageMode(MTLStorageMode::Shared);
    let raw_mtl = raw_dev.newTextureWithDescriptor(&raw_desc).expect("raw MTLTexture");
    let sentinel = Arc::new(99u32);
    let weak: Weak<u32> = Arc::downgrade(&sentinel);
    let foreign_tex = texture_from_raw(
        raw_mtl,
        &TextureDescriptor {
            label: Some("foreign-arr-tex"),
            size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        sentinel,
    );
    let foreign_view = foreign_tex.create_view(&Default::default());

    let wgsl = r#"
        enable wgpu_binding_array;
        @group(0) @binding(0) var texs: binding_array<texture_2d<f32>, 2>;
        @group(0) @binding(1) var<storage, read_write> out: vec4<f32>;
        @compute @workgroup_size(1) fn main() {
            out = textureLoad(texs[0], vec2<i32>(0, 0), 0) + textureLoad(texs[1], vec2<i32>(0, 0), 0) * 0.0;
        }
    "#;
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: None, source: ShaderSource::Wgsl(wgsl.into()),
    });
    let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None, layout: None, module: &shader, entry_point: Some("main"),
        compilation_options: Default::default(), cache: None,
    });
    let out = device.create_buffer(&BufferDescriptor {
        label: None, size: 16, usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC, mapped_at_creation: false,
    });
    let staging = device.create_buffer(&BufferDescriptor {
        label: None, size: 16, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            BindGroupEntry { binding: 0, resource: BindingResource::TextureViewArray(&[&lazy_view, &foreign_view]) },
            BindGroupEntry { binding: 1, resource: out.as_entire_binding() },
        ],
    });
    drop(foreign_view);
    drop(foreign_tex);
    assert!(weak.upgrade().is_some(), "BindGroup must retain foreign Owner for TextureViewArray");

    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut cp = enc.begin_compute_pass(&ComputePassDescriptor { label: None, timestamp_writes: None });
        cp.set_pipeline(&pipeline);
        cp.set_bind_group(0, &bg, &[]);
        cp.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&out, 0, &staging, 0, 16);
    drop(bg);
    assert!(weak.upgrade().is_some(), "CommandEncoder must retain foreign Owner until submit completes");

    queue.submit([enc.finish()]);
    let bytes = read_buffer(&device, &staging);
    let vals: &[f32] = bytemuck::cast_slice(&bytes);
    assert_eq!(vals, &[0.0, 0.0, 0.0, 0.0], "lazy Private texture inside TextureViewArray must read as zero");
    device.poll(PollType::wait_indefinitely()).unwrap();
    assert!(weak.upgrade().is_none(), "foreign Owner must release once GPU work retires");
}

#[test]
fn binding_array_validation_and_oom_report_into_error_scopes_without_panicking() {
    let native = native_adapter();
    // 1. Without TEXTURE_BINDING_ARRAY enabled, count: Some(64) reports Validation (never panics!).
    let (plain_dev, _plain_q) = rune_core::task::block_on(native.request_device(&DeviceDescriptor::default())).unwrap();
    let scope = plain_dev.push_error_scope(ErrorFilter::Validation);
    let bad_bgl = plain_dev.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("unrequested"),
        entries: &[tex_entry(0, ShaderStages::FRAGMENT, true, Some(64))],
    });
    let err = rune_core::task::block_on(scope.pop()).expect("missing feature must report Validation");
    assert!(err.to_string().contains("TEXTURE_BINDING_ARRAY"), "{err}");
    // Downstream pipeline layout / bind group propagate invalid silently.
    let scope = plain_dev.push_error_scope(ErrorFilter::Validation);
    let _bad_pl = plain_dev.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None, bind_group_layouts: &[Some(&bad_bgl)], immediate_size: 0,
    });
    let _bad_bg = plain_dev.create_bind_group(&BindGroupDescriptor {
        label: None, layout: &bad_bgl, entries: &[],
    });
    assert!(rune_core::task::block_on(scope.pop()).is_none());

    if !native.features().contains(Features::TEXTURE_BINDING_ARRAY) {
        return;
    }

    // 2. Device with ONLY TEXTURE_BINDING_ARRAY (no PARTIALLY_BOUND, no NON_UNIFORM_INDEXING).
    let (dev, queue) = rune_core::task::block_on(native.request_device(&DeviceDescriptor {
        required_features: Features::TEXTURE_BINDING_ARRAY,
        required_limits: Limits {
            max_binding_array_elements_per_shader_stage: 4,
            max_binding_array_sampler_elements_per_shader_stage: 2,
            ..Limits::default()
        },
        ..Default::default()
    }))
    .unwrap();
    let tex = rgba_tex_1x1(&dev, &queue, [1, 2, 3, 4]);
    let view = tex.create_view(&Default::default());
    let plain_sampler = plain_dev.create_sampler(&SamplerDescriptor::default());

    // Limit exceeded -> Validation.
    let s = dev.push_error_scope(ErrorFilter::Validation);
    drop(dev.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &[tex_entry(0, ShaderStages::FRAGMENT, true, Some(5))] }));
    assert!(matches!(rune_core::task::block_on(s.pop()), Some(Error::Validation { .. })));

    let bgl4 = dev.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &[tex_entry(0, ShaderStages::FRAGMENT, true, Some(4))] });
    // Partial length without PARTIALLY_BOUND_BINDING_ARRAY, zero-length, and scalar->array -> Validation.
    for bad_res in [
        BindingResource::TextureViewArray(&[&view, &view]),
        BindingResource::TextureViewArray(&[]),
        BindingResource::TextureView(&view),
    ] {
        let s = dev.push_error_scope(ErrorFilter::Validation);
        drop(dev.create_bind_group(&BindGroupDescriptor { label: None, layout: &bgl4, entries: &[BindGroupEntry { binding: 0, resource: bad_res }] }));
        assert!(matches!(rune_core::task::block_on(s.pop()), Some(Error::Validation { .. })));
    }
    // Cross-device sampler (without supportArgumentBuffers) -> Validation.
    let sbgl = dev.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &[BindGroupLayoutEntry {
            binding: 0, visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Sampler(SamplerBindingType::Filtering), count: Some(nz(1)),
        }],
    });
    let s = dev.push_error_scope(ErrorFilter::Validation);
    drop(dev.create_bind_group(&BindGroupDescriptor {
        label: None, layout: &sbgl,
        entries: &[BindGroupEntry { binding: 0, resource: BindingResource::SamplerArray(&[&plain_sampler]) }],
    }));
    assert!(matches!(rune_core::task::block_on(s.pop()), Some(Error::Validation { .. })));

    // Non-uniform indexing without SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
    // routes strictly to Validation (not Internal).
    let non_uniform_mod = dev.create_shader_module(ShaderModuleDescriptor {
        label: None, source: ShaderSource::Wgsl(GRID_64_WGSL.replace(", 64>", ", 4>").into()),
    });
    let internal = dev.push_error_scope(ErrorFilter::Internal);
    let validation = dev.push_error_scope(ErrorFilter::Validation);
    let _rp = dev.create_render_pipeline(&RenderPipelineDescriptor {
        label: None, layout: None,
        vertex: VertexState { module: &non_uniform_mod, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(FragmentState {
            module: &non_uniform_mod, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(ColorTargetState::from(TextureFormat::Rgba8Unorm))],
        }),
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
        multiview_mask: None, cache: None,
    });
    assert!(matches!(rune_core::task::block_on(validation.pop()), Some(Error::Validation { .. })));
    assert!(rune_core::task::block_on(internal.pop()).is_none());

    // Unbounded binding_array cannot auto-derive pipeline layout -> Validation.
    let unbounded = dev.create_shader_module(ShaderModuleDescriptor {
        label: None,
        source: ShaderSource::Wgsl(
            "enable wgpu_binding_array; @group(0) @binding(0) var t: binding_array<texture_2d<f32>>; @compute @workgroup_size(1) fn main() { let _c = textureLoad(t[0], vec2<i32>(0, 0), 0); }".into(),
        ),
    });
    let s = dev.push_error_scope(ErrorFilter::Validation);
    let _cp_unb = dev.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None, layout: None, module: &unbounded, entry_point: Some("main"),
        compilation_options: Default::default(), cache: None,
    });
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("unbounded")));

    // Argument-buffer allocation OOM fault injection -> ErrorFilter::OutOfMemory without device loss.
    let sh = dev.as_custom::<MetalDevice>().unwrap().shared.clone();
    sh.set_faults(fault::ARGUMENT_BUFFER);
    let oom = dev.push_error_scope(ErrorFilter::OutOfMemory);
    let oom_bg = dev.create_bind_group(&BindGroupDescriptor {
        label: Some("oom-bg"),
        layout: &bgl4,
        entries: &[BindGroupEntry { binding: 0, resource: BindingResource::TextureViewArray(&[&view, &view, &view, &view]) }],
    });
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(Error::OutOfMemory { .. })));
    assert!(oom_bg.as_custom::<super::layout::BindGroup>().unwrap().raw.invalid);

    // Shader/layout binding-array mismatch routes strictly to Validation (not Internal).
    let scalar_bgl = dev.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &[tex_entry(0, ShaderStages::COMPUTE, false, None)],
    });
    let scalar_pl = dev.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None, bind_group_layouts: &[Some(&scalar_bgl)], immediate_size: 0,
    });
    let arr_cs = dev.create_shader_module(ShaderModuleDescriptor {
        label: None,
        source: ShaderSource::Wgsl(
            "enable wgpu_binding_array; @group(0) @binding(0) var t: binding_array<texture_2d<f32>, 2>; @compute @workgroup_size(1) fn main() { let _c = textureLoad(t[0], vec2<i32>(0, 0), 0); }".into(),
        ),
    });
    let internal = dev.push_error_scope(ErrorFilter::Internal);
    let validation = dev.push_error_scope(ErrorFilter::Validation);
    let _cp_mis = dev.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None, layout: Some(&scalar_pl), module: &arr_cs, entry_point: Some("main"),
        compilation_options: Default::default(), cache: None,
    });
    assert!(matches!(rune_core::task::block_on(validation.pop()), Some(Error::Validation { .. })));
    assert!(rune_core::task::block_on(internal.pop()).is_none());

    // Dynamic offset on buffer binding array -> Validation.
    if native.features().contains(Features::BUFFER_BINDING_ARRAY) {
        let (bdev, _) = device_with(&native, Features::BUFFER_BINDING_ARRAY);
        let s = bdev.push_error_scope(ErrorFilter::Validation);
        let _dyn_bgl = bdev.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[BindGroupLayoutEntry {
                binding: 0, visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: None,
                },
                count: Some(nz(2)),
            }],
        });
        assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("dynamic offsets")));
    }
}