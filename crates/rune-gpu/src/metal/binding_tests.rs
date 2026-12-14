//! Regression tests for bind-group dirty-bit preservation on compute errors, offset-only rebind
//! `lazy_views` checks, and `execute_bundles` slot-cache resets.

use super::super::bench::{clear, gpu};
use super::super::pass::slot_binds;
use super::super::resource::MetalTexture;
use super::super::write_in_place;
use crate::lazy_init::Subresource;

fn make_buffer(device: &wgpu::Device, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size,
        usage,
        mapped_at_creation: false,
    })
}

fn read_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    let status = std::sync::Arc::new(std::sync::Mutex::new(None));
    let into = status.clone();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        *into.lock().unwrap() = Some(res);
    });
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    status
        .lock()
        .unwrap()
        .take()
        .expect("map callback ran")
        .expect("buffer map succeeded");
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

/// A compute bind-group error (missing dynamic offset) must leave the group's dirty bit set so a
/// second consecutive dispatch without rebinding also fails instead of executing with stale
/// hardware buffers, and a subsequent valid rebind recovers cleanly within the same pass.
#[test]
fn compute_failed_dynamic_offset_blocks_consecutive_dispatches_until_valid_rebind() {
    use wgpu::BufferUsages as B;

    const SHADER: &str = r#"
@group(0) @binding(0) var<storage, read_write> data: array<u32>;
@compute @workgroup_size(1) fn main() {
    data[0] = data[0] + 1u;
}
"#;

    let (device, queue) = gpu();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("dyn_offset_err"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: true,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("dyn_offset_err"),
        layout: Some(&layout),
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });

    let storage = make_buffer(&device, 512, B::STORAGE | B::COPY_SRC | B::COPY_DST);
    queue.write_buffer(&storage, 0, &[0u8; 512]);
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &storage,
                offset: 0,
                size: wgpu::BufferSize::new(256),
            }),
        }],
    });

    let readback = make_buffer(&device, 512, B::COPY_DST | B::MAP_READ);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        // First valid dispatch populates slot 0 (`storage @ 0`) -> words[0] becomes 1.
        pass.set_bind_group(0, &bg, &[0]);
        pass.dispatch_workgroups(1, 1, 1);

        // Bind with missing dynamic offset; BOTH consecutive dispatches must fail validation
        // without running against the stale `storage @ 0` binding.
        let scope1 = device.push_error_scope(wgpu::ErrorFilter::Validation);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(1, 1, 1);
        let err1 = rune_core::task::block_on(scope1.pop());
        assert!(
            matches!(err1, Some(wgpu::Error::Validation { .. })),
            "first invalid dispatch must fail validation, got {err1:?}"
        );

        let scope2 = device.push_error_scope(wgpu::ErrorFilter::Validation);
        pass.dispatch_workgroups(1, 1, 1);
        let err2 = rune_core::task::block_on(scope2.pop());
        assert!(
            matches!(err2, Some(wgpu::Error::Validation { .. })),
            "second consecutive dispatch must preserve dirty bit and fail, got {err2:?}"
        );

        // Rebinding with a valid dynamic offset recovers cleanly in the same pass.
        pass.set_bind_group(0, &bg, &[256]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&storage, 0, &readback, 0, 512);
    queue.submit([encoder.finish()]);

    let bytes = read_buffer(&device, &readback);
    let words: &[u32] = bytemuck::cast_slice(&bytes);
    assert_eq!(
        words[0], 1,
        "failed consecutive dispatches must not mutate stale offset 0"
    );
    assert_eq!(
        words[64], 1,
        "valid dynamic-offset rebind must dispatch at offset 256"
    );
}

/// Rebinding the same `BindGroup` with changed dynamic offsets must still run `group.lazy_views`
/// so a texture discarded by another encoder while the pass is open is scheduled for zero-clear.
#[test]
fn offset_only_rebind_runs_lazy_views_check_on_discarded_texture() {
    use wgpu::{BufferUsages as B, TextureUsages as T};

    let (device, _queue) = gpu();
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lazy_rebind_tex"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: T::RENDER_ATTACHMENT | T::TEXTURE_BINDING,
        view_formats: &[],
    });
    let lazy = tex
        .as_custom::<MetalTexture>()
        .unwrap()
        .raw
        .lazy_init
        .as_ref()
        .expect("render-attachment Rgba8Unorm texture uses lazy_init");
    assert!(lazy.has_uninit(), "fresh texture starts uninitialized");

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: T::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let tex_view = tex.create_view(&Default::default());
    let buf = make_buffer(&device, 512, B::UNIFORM | B::COPY_DST);
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(256),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&tex_view),
            },
        ],
    });

    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = clear(&mut encoder, &target_view);
        pass.set_bind_group(0, &bg, &[0]);
        assert!(!lazy.has_uninit(), "initial bind schedules lazy clear");

        // Simulate another encoder discarding the texture while this pass remains open.
        lazy.mark_discarded(Subresource { mip: 0, layer: 0 });
        assert!(lazy.has_uninit());

        // Offset-only rebind of the same BindGroup must still run `lazy_views`.
        pass.set_bind_group(0, &bg, &[256]);
        assert!(
            !lazy.has_uninit(),
            "offset-only rebind must run lazy_views clear check"
        );
    }
}

/// `execute_bundles` resets the pass's `StageSlots` cache before and after bundle replay so
/// neither bundle draws nor subsequent pass draws skip required binds, producing exact pixels.
#[test]
fn execute_bundles_resets_stage_slot_cache_for_bundle_and_post_bundle_draws() {
    use wgpu::{BufferUsages as B, TextureUsages as T};
    const W: u32 = 48;
    const H: u32 = 8;
    const SHADER: &str = r#"
@group(0) @binding(0) var<uniform> add_color: vec4<f32>;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u) * 4.0 - 1.0, f32(vi >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return textureSample(tex, samp, vec2<f32>(0.5, 0.5)) + add_color;
}
"#;

    let (device, queue) = gpu();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("bundle_slot_reset"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&pl),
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
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shared_buf = make_buffer(&device, 16, B::UNIFORM | B::COPY_DST);
    assert!(write_in_place(
        &shared_buf,
        0,
        bytemuck::cast_slice(&[0.0f32, 0.0, 0.0, 0.0]),
    ));
    let shared_samp = device.create_sampler(&wgpu::SamplerDescriptor::default());
    let make_tex = |rgba: [u8; 4]| {
        let t = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: T::TEXTURE_BINDING | T::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            t.as_image_copy(),
            &rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: None,
            },
            t.size(),
        );
        t.create_view(&Default::default())
    };
    let view_r = make_tex([255, 0, 0, 255]);
    let view_g = make_tex([0, 255, 0, 255]);
    let make_bg = |view: &wgpu::TextureView| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: shared_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&shared_samp),
                },
            ],
        })
    };
    let bg_r = make_bg(&view_r);
    let bg_g = make_bg(&view_g);

    let mut rbe = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
        label: None,
        color_formats: &[Some(wgpu::TextureFormat::Rgba8Unorm)],
        depth_stencil: None,
        sample_count: 1,
        multiview: None,
    });
    rbe.set_pipeline(&pipeline);
    rbe.set_bind_group(0, &bg_g, &[]);
    rbe.draw(0..3, 0..1);
    let bundle = rbe.finish(&wgpu::RenderBundleDescriptor { label: None });

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: T::RENDER_ATTACHMENT | T::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = clear(&mut encoder, &target_view);
        let base = slot_binds();

        // Strip 0: initial draw binds all 3 slots (+3).
        pass.set_scissor_rect(0, 0, 16, H);
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg_r, &[]);
        pass.draw(0..3, 0..1);
        assert_eq!(slot_binds() - base, 3);

        // Strip 1: `execute_bundles` resets `StageSlots` before replay, so all 3 slots bind (+3).
        pass.set_scissor_rect(16, 0, 16, H);
        pass.execute_bundles([&bundle]);
        assert_eq!(
            slot_binds() - base,
            6,
            "pre-bundle reset_bundle_state must clear cached slots"
        );

        // Strip 2: post-bundle `reset_bundle_state` cleared `StageSlots`, so all 3 slots rebind (+3).
        pass.set_scissor_rect(32, 0, 16, H);
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg_r, &[]);
        pass.draw(0..3, 0..1);
        assert_eq!(
            slot_binds() - base,
            9,
            "post-bundle reset_bundle_state must clear cached slots"
        );
    }

    const ROW_STRIDE: u32 = 256;
    let out = make_buffer(
        &device,
        u64::from(ROW_STRIDE) * u64::from(H),
        B::COPY_DST | B::MAP_READ,
    );
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &out,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ROW_STRIDE),
                rows_per_image: Some(H),
            },
        },
        target.size(),
    );
    queue.submit([encoder.finish()]);
    let px = read_buffer(&device, &out);
    let sample = |x: u32| -> [u8; 4] {
        let i = (4 * ROW_STRIDE + x * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    assert_eq!(sample(8), [255, 0, 0, 255], "Strip 0 pre-bundle red");
    assert_eq!(sample(24), [0, 255, 0, 255], "Strip 1 bundle green");
    assert_eq!(sample(40), [255, 0, 0, 255], "Strip 2 post-bundle red");
}
