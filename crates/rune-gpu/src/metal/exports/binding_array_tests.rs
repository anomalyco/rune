//! Live Metal GPU tests for `binding_array<texture_2d<f32>, N>` (`Features::TEXTURE_BINDING_ARRAY`)
//! and `RenderPass::multi_draw_(indexed_)indirect(_count)`.

use std::num::NonZeroU32;

use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferDescriptor, BufferUsages, Color, ColorTargetState,
    ColorWrites, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d, Features,
    FilterMode, IndexFormat, InstanceDescriptor, LoadOp, MapMode, MultisampleState, Operations,
    PipelineCompilationOptions, PollType, PrimitiveState, RequestAdapterOptions,
    SamplerBindingType, SamplerDescriptor, ShaderModuleDescriptor, ShaderSource, ShaderStages,
    StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDimension, TextureFormat,
    TextureSampleType, TextureUsages, TextureViewDescriptor, TextureViewDimension,
};

use super as exports;

fn open_adapter() -> Option<exports::Adapter> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default())).ok()
}

#[test]
fn texture_binding_array_requires_feature_and_multi_draw_count_reports_validation() {
    let Some(adapter) = open_adapter() else { return };
    assert!(!adapter.features().contains(Features::MULTI_DRAW_INDIRECT_COUNT));
    let (device, queue) = rune_core::task::block_on(
        adapter.request_device(&DeviceDescriptor::default()),
    )
    .expect("open default metal device");

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let _bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("unrequested_ba"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: NonZeroU32::new(4),
        }],
    });
    let err = rune_core::task::block_on(scope.pop()).expect("missing TEXTURE_BINDING_ARRAY error");
    assert!(err.to_string().contains("TEXTURE_BINDING_ARRAY"), "{err}");

    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt"),
        size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&TextureViewDescriptor::default());
    let ind = device.create_buffer(&BufferDescriptor {
        label: Some("ind"),
        size: 64,
        usage: BufferUsages::INDIRECT,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let s1 = device.push_error_scope(ErrorFilter::Validation);
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("count_err"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.multi_draw_indirect_count(&ind, 0, &ind, 0, 1);
    }
    let e1 = rune_core::task::block_on(s1.pop()).expect("multi_draw_indirect_count error");
    assert!(e1.to_string().contains("MULTI_DRAW_INDIRECT_COUNT"), "{e1}");

    let s2 = device.push_error_scope(ErrorFilter::Validation);
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("idx_count_err"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.multi_draw_indexed_indirect_count(&ind, 0, &ind, 0, 1);
    }
    let e2 = rune_core::task::block_on(s2.pop()).expect("multi_draw_indexed_indirect_count error");
    assert!(e2.to_string().contains("MULTI_DRAW_INDIRECT_COUNT"), "{e2}");
    queue.submit([enc.finish()]);
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn binding_array_and_multi_draw_indexed_indirect_render_distinct_materials() {
    let Some(adapter) = open_adapter() else { return };
    let needed = Features::TEXTURE_BINDING_ARRAY
        | Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
        | Features::INDIRECT_FIRST_INSTANCE;
    if !adapter.features().contains(needed) {
        return;
    }
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: needed,
        ..Default::default()
    }))
    .expect("open metal device with binding array");
    crate::wgsl_hooks_tests::install_test_wgsl_hooks();

    let colors: [[u8; 4]; 4] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];
    let texs: Vec<_> = colors
        .iter()
        .map(|rgba| {
            let t = device.create_texture(&exports::TextureDescriptor {
                label: Some("mat"),
                size: Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                t.as_image_copy(),
                rgba,
                TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
                Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            t
        })
        .collect();
    let views: Vec<_> = texs.iter().map(|t| t.create_view(&TextureViewDescriptor::default())).collect();
    let view_refs: Vec<&exports::TextureView> = views.iter().collect();
    let sampler = device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Nearest,
        min_filter: FilterMode::Nearest,
        ..Default::default()
    });

    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("ba_bgl"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: NonZeroU32::new(4),
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });

    // Length mismatch must fail validation cleanly.
    let bad_scope = device.push_error_scope(ErrorFilter::Validation);
    let _bad_bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("bad_ba_bg"),
        layout: &bgl,
        entries: &[
            exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureViewArray(&view_refs[..2]) },
            exports::BindGroupEntry { binding: 1, resource: exports::BindingResource::Sampler(&sampler) },
        ],
    });
    assert!(rune_core::task::block_on(bad_scope.pop()).is_some(), "expected length mismatch error");

    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("ba_bg"),
        layout: &bgl,
        entries: &[
            exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureViewArray(&view_refs) },
            exports::BindGroupEntry { binding: 1, resource: exports::BindingResource::Sampler(&sampler) },
        ],
    });

    let wgsl = r#"
@group(0) @binding(0) var mats: binding_array<texture_2d<f32>, 4>;
@group(0) @binding(1) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) mat_id: u32,
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, @builtin(instance_index) iid: u32) -> VsOut {
    let x0 = select(-1.0, 0.0, iid == 2u);
    let x1 = select(0.0, 1.0, iid == 2u);
    let x = select(x0, x1, (vid & 1u) != 0u);
    let y = select(-1.0, 1.0, (vid & 2u) != 0u);
    var out: VsOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(0.5, 0.5);
    out.mat_id = iid;
    return out;
}

@fragment
fn fs_main(inp: VsOut) -> @location(0) vec4<f32> {
    return textureSample(mats[inp.mat_id], samp, inp.uv);
}
"#;
    let err_scope = device.push_error_scope(ErrorFilter::Validation);
    let int_scope = device.push_error_scope(ErrorFilter::Internal);
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("ba_shader"),
        source: ShaderSource::Wgsl(wgsl.into()),
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("ba_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipe = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("ba_pipe"),
        layout: Some(&pl),
        vertex: exports::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &[Some(ColorTargetState {
                format: TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    if let Some(e) = rune_core::task::block_on(int_scope.pop()) {
        panic!("internal error creating binding_array pipeline: {e}");
    }
    if let Some(e) = rune_core::task::block_on(err_scope.pop()) {
        panic!("validation error creating binding_array pipeline: {e}");
    }

    let indices: [u16; 6] = [0, 1, 2, 2, 1, 3];
    let ibuf = device.create_buffer(&BufferDescriptor {
        label: Some("ibuf"),
        size: 12,
        usage: BufferUsages::INDEX | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&ibuf, 0, bytemuck::cast_slice(&indices));

    // Two DrawIndexedIndirectArgs: (index_count=6, instance_count=1, first_index=0, base_vertex=0, first_instance=1/2).
    let draws: [u32; 10] = [6, 1, 0, 0, 1, 6, 1, 0, 0, 2];
    let ind = device.create_buffer(&BufferDescriptor {
        label: Some("ind_draws"),
        size: 40,
        usage: BufferUsages::INDIRECT | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&ind, 0, bytemuck::cast_slice(&draws));

    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("ba_rt"),
        size: Extent3d { width: 4, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&TextureViewDescriptor::default());
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("ba_rb"),
        size: 256,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("ba_pass"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_pipeline(&pipe);
        rp.set_bind_group(0, &bg, &[]);
        rp.set_index_buffer(ibuf.slice(..), IndexFormat::Uint16);
        rp.multi_draw_indexed_indirect(&ind, 0, 2);
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) },
        },
        Extent3d { width: 4, height: 1, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("wait metal binding_array render");

    let bytes = readback.slice(..).get_mapped_range().expect("mapped pixels");
    assert_eq!(&bytes[0..4], &[0, 255, 0, 255], "left quad should sample mats[1] (green)");
    assert_eq!(&bytes[4..8], &[0, 255, 0, 255], "left quad px 1 should sample mats[1] (green)");
    assert_eq!(&bytes[8..12], &[0, 0, 255, 255], "right quad should sample mats[2] (blue)");
    assert_eq!(&bytes[12..16], &[0, 0, 255, 255], "right quad px 3 should sample mats[2] (blue)");
    drop(bytes);
    readback.unmap();
}
