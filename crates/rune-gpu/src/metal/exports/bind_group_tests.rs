use std::sync::Arc;

use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferSize,
    BufferUsages, Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor, DeviceDescriptor,
    ErrorFilter, Extent3d, IndexFormat, InstanceDescriptor, LoadOp, MultisampleState, Operations,
    PipelineCompilationOptions, PollType, PrimitiveState, RequestAdapterOptions,
    SamplerDescriptor, ShaderStages, StoreOp, TextureDimension, TextureFormat, TextureSampleType,
    TextureUsages, TextureViewDescriptor, TextureViewDimension, VertexAttribute,
    VertexBufferLayout, VertexFormat, VertexStepMode,
};

use super as exports;

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

#[test]
fn bind_group_identity_smallbuf_spill_and_mapped_submit_reject() {
    let Some((device, queue)) = open_metal() else { return };

    let bufs: Vec<_> = (0..5)
        .map(|i| {
            let buf = device.create_buffer(&BufferDescriptor {
                label: None,
                size: 16,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: true,
            });
            if i < 4 {
                buf.unmap();
            }
            buf
        })
        .collect();
    let make_tex = |usage| {
        device.create_texture(&exports::TextureDescriptor {
            label: None,
            size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        })
    };
    let tex_view = make_tex(TextureUsages::TEXTURE_BINDING)
        .create_view(&TextureViewDescriptor::default());
    let rt_view = make_tex(TextureUsages::RENDER_ATTACHMENT)
        .create_view(&TextureViewDescriptor::default());

    let layout_entries: Vec<_> = (0..5)
        .map(|binding| BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        })
        .chain((5..10).map(|binding| BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }))
        .collect();
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &layout_entries,
    });
    let entries: Vec<_> = bufs
        .iter()
        .enumerate()
        .map(|(i, b)| exports::BindGroupEntry {
            binding: i as u32,
            resource: b.as_entire_binding(),
        })
        .chain((5..10).map(|binding| exports::BindGroupEntry {
            binding,
            resource: exports::BindingResource::TextureView(&tex_view),
        }))
        .collect();

    let make_bg = |count| {
        device.create_bind_group(&exports::BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &entries[..count],
        })
    };
    let bg = make_bg(10);
    let bg2 = make_bg(10);
    let bg_clone = bg.clone();
    let group = bg.raw.as_ref().expect("valid bind group");

    assert_eq!(bg, bg_clone);
    assert_ne!(bg, bg2);
    assert!(Arc::ptr_eq(group, bg_clone.raw.as_ref().expect("cloned bind group")));
    assert_eq!(
        core::mem::size_of::<exports::BindGroup>(),
        core::mem::size_of::<Option<Arc<()>>>(),
    );
    assert!(!group.invalid);
    assert!(group.bound_buffers.spilled() && group.bound_buffers.len() == 5);
    assert!(group.sizes.spilled() && group.sizes.len() == 5);
    assert!(group.stages[2].buffers.spilled() && group.stages[2].buffers.len() == 5);
    assert!(group.stages[2].textures.spilled() && group.stages[2].textures.len() == 5);

    // Invalid bind group drops cloned map trackers and resets spilled storage back inline.
    let bad_scope = device.push_error_scope(ErrorFilter::Validation);
    let bad = make_bg(9);
    assert!(rune_core::task::block_on(bad_scope.pop()).is_some());
    assert!(bad.raw.as_ref().is_some_and(|r| {
        r.invalid && r.bound_buffers.is_empty() && !r.bound_buffers.spilled()
    }));

    // Mapped buffer at index 4 (past inline capacity) rejects both compute and render submits.
    let mut enc_compute = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let scope_compute = device.push_error_scope(ErrorFilter::Validation);
    enc_compute
        .begin_compute_pass(&exports::ComputePassDescriptor::default())
        .set_bind_group(0, &bg, &[]);
    assert_eq!(queue.submit([enc_compute.finish()]).index, 0);
    assert!(rune_core::task::block_on(scope_compute.pop()).is_some());

    let mut enc_render = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let scope_render = device.push_error_scope(ErrorFilter::Validation);
    enc_render
        .begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        })
        .set_bind_group(0, &bg, &[]);
    assert_eq!(queue.submit([enc_render.finish()]).index, 0);
    assert!(rune_core::task::block_on(scope_render.pop()).is_some());

    // Unmapping the buffer clears the shared `MetalMapState` flag so a later submit succeeds.
    bufs[4].unmap();
    let mut enc_ok = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let scope_ok = device.push_error_scope(ErrorFilter::Validation);
    enc_ok
        .begin_compute_pass(&exports::ComputePassDescriptor::default())
        .set_bind_group(0, &bg, &[]);
    assert_ne!(queue.submit([enc_ok.finish()]).index, 0);
    device.poll(PollType::wait_indefinitely()).expect("poll ok");
    assert!(rune_core::task::block_on(scope_ok.pop()).is_none());
}

#[test]
fn bind_group_submit_drop_without_poll_releases_shared() {
    let Some((device, queue)) = open_metal() else { return };
    let weak_shared = Arc::downgrade(&device.0.shared);

    let buf = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 16,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: true,
    });
    buf.unmap();
    let tracker = buf.map_tracker.as_ref().expect("mapped_at_creation buffer carries map_tracker");
    let weak_tracker = Arc::downgrade(tracker);
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: buf.as_entire_binding(),
        }],
    });
    let weak_group = Arc::downgrade(bg.raw.as_ref().expect("valid bind group"));

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        cp.set_bind_group(0, &bg, &[]);
    }
    let mut cb = enc.finish();
    assert!(cb.used_buffers.iter().any(|m| Arc::ptr_eq(m, tracker)));

    // Commit without draining so `Pending::keep` is guaranteed to retain `Arc<GroupRaw>` in
    // `Shared::state` when the last external handles drop (no explicit `Device::poll`).
    queue.0.submit_direct_no_drain(cb.raw.take().expect("command buffer"));
    drop((cb, bg, bgl, buf));
    assert!(
        weak_group.upgrade().is_some(),
        "submitted Pending::keep should retain GroupRaw until Shared drains on drop",
    );

    drop((queue, device));
    assert!(
        weak_shared.upgrade().is_none(),
        "Shared leaked after dropping submitted buffer-backed BindGroup without polling",
    );
    assert!(weak_group.upgrade().is_none(), "GroupRaw leaked after Shared dropped");
    assert!(weak_tracker.upgrade().is_none(), "MetalMapState leaked after Shared dropped");
}

#[test]
fn unmappable_buffers_skip_tracker_and_share_layouts_and_sampler_eq() {
    let Some((device, queue)) = open_metal() else { return };
    let scope = device.push_error_scope(ErrorFilter::Validation);

    let make_buf = |usage| {
        device.create_buffer(&BufferDescriptor {
            label: None,
            size: 16,
            usage,
            mapped_at_creation: false,
        })
    };
    let ub = make_buf(BufferUsages::UNIFORM | BufferUsages::COPY_DST);
    let sb = make_buf(BufferUsages::STORAGE | BufferUsages::COPY_DST);
    let vb = make_buf(BufferUsages::VERTEX | BufferUsages::COPY_DST);
    let ib = make_buf(BufferUsages::INDEX | BufferUsages::COPY_DST);
    for b in [&ub, &sb, &vb, &ib] {
        assert!(b.map_tracker.is_none());
        assert!(!b.is_mapped_or_pending());
    }

    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::VERTEX_FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            exports::BindGroupEntry { binding: 0, resource: ub.as_entire_binding() },
            exports::BindGroupEntry { binding: 1, resource: sb.as_entire_binding() },
        ],
    });
    let group = bg.raw.as_ref().expect("valid bind group");
    assert!(!group.invalid && group.bound_buffers.is_empty() && !group.bound_buffers.spilled());

    let rt_view = device
        .create_texture(&exports::TextureDescriptor {
            label: None,
            size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&TextureViewDescriptor::default());
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        rp.set_bind_group(0, &bg, &[]);
        rp.set_vertex_buffer(0, vb.slice(..));
        rp.set_index_buffer(ib.slice(..), IndexFormat::Uint16);
    }
    let cb = enc.finish();
    assert!(cb.used_buffers.is_empty());
    assert_ne!(queue.submit([cb]).index, 0);
    device.poll(PollType::wait_indefinitely()).expect("poll ok");

    // Flattened `Sampler` drops the outer `Arc` while keeping pointer-identity equality.
    assert_eq!(core::mem::size_of::<exports::Sampler>(), core::mem::size_of::<Arc<()>>());
    assert_eq!(core::mem::size_of::<exports::Buffer>(), 2 * core::mem::size_of::<Arc<()>>());
    let smp = device.create_sampler(&SamplerDescriptor::default());
    let smp_clone = smp.clone();
    let smp2 = device.create_sampler(&SamplerDescriptor::default());
    assert_eq!(smp, smp_clone);
    assert_ne!(smp, smp2);
    assert!(Arc::ptr_eq(&smp.raw.raw, &smp_clone.raw.raw));

    // Pipeline layouts stay inline up to 4 groups, handle spilled counts, and share `Arc<[_]>`.
    let pl_empty = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let pl_empty2 = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    assert!(pl_empty.layouts.is_empty());
    assert!(Arc::ptr_eq(&pl_empty.layouts, &pl_empty2.layouts));

    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    assert!(Arc::ptr_eq(&pl.layouts, &pl.clone().layouts));

    let pl_spill = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl), None, Some(&bgl), Some(&bgl), Some(&bgl)],
        immediate_size: 0,
    });
    assert_eq!(pl_spill.layouts.len(), 5);
    assert!(pl_spill.layouts[1].is_none());
    assert!(pl_spill.raw.as_ref().is_some_and(|r| !r.raw.invalid));

    let msl = rune_objc::NSString::from_str(concat!(
        "#include <metal_stdlib>\nusing namespace metal;\n",
        "vertex float4 vs_main(uint vid [[vertex_id]]) { return float4(0.0, 0.0, 0.0, 1.0 + float(vid)); }\n",
        "fragment float4 fs_main() { return float4(1.0); }\n",
    ));
    let lib = device
        .raw_metal_device()
        .new_library_with_source(&msl, None)
        .expect("compile minimal MSL render shader");
    let shader = exports::ShaderModule {
        raw: Arc::new(super::super::shader::ShaderModule::Library {
            library: Ok(lib),
            entries: vec![("vs_main".to_owned(), [1, 1, 1]), ("fs_main".to_owned(), [1, 1, 1])],
        }),
    };
    let make_rp = |layout| {
        device.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: None,
            layout,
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
        })
    };
    // Precompiled MSL libraries reject layouts with a storage-buffer sizes buffer, so use a
    // separate uniform-only bind group layout to verify `RenderPipeline` creation and sharing.
    let rp_bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::VERTEX_FRAGMENT,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let rp_pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&rp_bgl)],
        immediate_size: 0,
    });
    let rp_with_pl = make_rp(Some(&rp_pl));
    assert!(rp_with_pl.0.raw.is_some());
    assert!(Arc::ptr_eq(&rp_with_pl.0.layouts, &rp_pl.layouts));
    assert!(Arc::ptr_eq(&rp_with_pl.get_bind_group_layout(0).raw, &rp_bgl.raw));
    let rp_no_pl = make_rp(None);
    assert!(rp_no_pl.0.raw.is_some());
    assert!(Arc::ptr_eq(&rp_no_pl.0.layouts, &pl_empty.layouts));

    assert!(rune_core::task::block_on(scope.pop()).is_none());
}

#[test]
fn pass_validation_wiring_reports_errors_and_accepts_valid_draw_and_dispatch() {
    let Some((d1, q1)) = open_metal() else { return };
    let Some((d2, _q2)) = open_metal() else { return };

    let pop_validation = |dev: &exports::Device, f: &mut dyn FnMut()| {
        let scope = dev.push_error_scope(ErrorFilter::Validation);
        f();
        rune_core::task::block_on(scope.pop())
    };
    let make_bgl = |dev: &exports::Device, visibility, min_binding_size| {
        dev.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
            label: None,
            entries: &[BindGroupLayoutEntry {
                binding: 0,
                visibility,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size,
                },
                count: None,
            }],
        })
    };
    let make_buf = |dev: &exports::Device, size, usage| {
        dev.create_buffer(&BufferDescriptor {
            label: None,
            size,
            usage,
            mapped_at_creation: false,
        })
    };

    let rp_bgl1 = make_bgl(&d1, ShaderStages::VERTEX, BufferSize::new(64));
    let rp_bgl2 = make_bgl(&d2, ShaderStages::VERTEX, BufferSize::new(64));
    let cp_bgl1 = make_bgl(&d1, ShaderStages::COMPUTE, BufferSize::new(64));
    let cp_bgl2 = make_bgl(&d2, ShaderStages::COMPUTE, BufferSize::new(64));

    let ubuf1 = make_buf(&d1, 256, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
    let ubuf2 = make_buf(&d2, 256, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
    let vb1 = make_buf(&d1, 64, BufferUsages::VERTEX);
    let vb2 = make_buf(&d2, 64, BufferUsages::VERTEX);

    // Creation-time buffer binding validation: OOB range, offset >= size, unaligned base, < min_binding_size.
    for (offset, size, why) in [
        (0u64, BufferSize::new(512), "range exceeds buffer size"),
        (256, None, "offset >= buffer size"),
        (128, BufferSize::new(64), "unaligned base offset"),
        (0, BufferSize::new(32), "size below min_binding_size"),
    ] {
        let err = pop_validation(&d1, &mut || {
            let _bg = d1.create_bind_group(&exports::BindGroupDescriptor {
                label: None,
                layout: &rp_bgl1,
                entries: &[exports::BindGroupEntry {
                    binding: 0,
                    resource: exports::BindingResource::Buffer(exports::BufferBinding {
                        buffer: &ubuf1,
                        offset,
                        size,
                    }),
                }],
            });
        });
        assert!(err.is_some(), "expected creation validation error for {why}");
    }

    let make_dyn_bg = |dev: &exports::Device, layout: &exports::BindGroupLayout, buf: &exports::Buffer| {
        dev.create_bind_group(&exports::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[exports::BindGroupEntry {
                binding: 0,
                resource: exports::BindingResource::Buffer(exports::BufferBinding {
                    buffer: buf,
                    offset: 0,
                    size: BufferSize::new(64),
                }),
            }],
        })
    };
    let bg1 = make_dyn_bg(&d1, &rp_bgl1, &ubuf1);
    let bg2 = make_dyn_bg(&d2, &rp_bgl2, &ubuf2);
    let cbg1 = make_dyn_bg(&d1, &cp_bgl1, &ubuf1);
    let cbg2 = make_dyn_bg(&d2, &cp_bgl2, &ubuf2);

    let compile_shader = |dev: &exports::Device, src: &str, entries: Vec<(String, [u32; 3])>| {
        let msl = rune_objc::NSString::from_str(src);
        let lib = dev
            .raw_metal_device()
            .new_library_with_source(&msl, None)
            .expect("compile test MSL shader");
        exports::ShaderModule {
            raw: Arc::new(super::super::shader::ShaderModule::Library {
                library: Ok(lib),
                entries,
            }),
        }
    };
    let render_src = concat!(
        "#include <metal_stdlib>\nusing namespace metal;\n",
        "struct VertIn { float2 pos [[attribute(0)]]; };\n",
        "vertex float4 vs_main(VertIn in [[stage_in]], constant float4& u [[buffer(0)]]) {\n",
        "  return float4(in.pos, 0.0, 1.0) + u * 0.0;\n",
        "}\n",
        "fragment float4 fs_main() { return float4(1.0); }\n",
    );
    let compute_src = concat!(
        "#include <metal_stdlib>\nusing namespace metal;\n",
        "kernel void cs_main(constant float4& u [[buffer(0)]]) { (void)u; }\n",
    );
    let rs1 = compile_shader(&d1, render_src, vec![("vs_main".into(), [1, 1, 1]), ("fs_main".into(), [1, 1, 1])]);
    let rs2 = compile_shader(&d2, render_src, vec![("vs_main".into(), [1, 1, 1]), ("fs_main".into(), [1, 1, 1])]);
    let cs1 = compile_shader(&d1, compute_src, vec![("cs_main".into(), [1, 1, 1])]);
    let cs2 = compile_shader(&d2, compute_src, vec![("cs_main".into(), [1, 1, 1])]);

    let rp_pl1 = d1.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&rp_bgl1)],
        immediate_size: 0,
    });
    let rp_pl2 = d2.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&rp_bgl2)],
        immediate_size: 0,
    });
    let cp_pl1 = d1.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&cp_bgl1)],
        immediate_size: 0,
    });
    let cp_pl2 = d2.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&cp_bgl2)],
        immediate_size: 0,
    });

    let vattrs = [VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
    let vbufs = [Some(VertexBufferLayout {
        array_stride: 8,
        step_mode: VertexStepMode::Vertex,
        attributes: &vattrs,
    })];
    let make_rp = |dev: &exports::Device, pl: &exports::PipelineLayout, sh: &exports::ShaderModule, fmt, count| {
        dev.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: None,
            layout: Some(pl),
            vertex: exports::VertexState {
                module: sh,
                entry_point: Some("vs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                buffers: &vbufs,
            },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState { count, ..Default::default() },
            fragment: Some(exports::FragmentState {
                module: sh,
                entry_point: Some("fs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                targets: &[Some(ColorTargetState {
                    format: fmt,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    };
    let rp_ok = make_rp(&d1, &rp_pl1, &rs1, TextureFormat::Rgba8Unorm, 1);
    let rp_wrong_fmt = make_rp(&d1, &rp_pl1, &rs1, TextureFormat::Bgra8Unorm, 1);
    let rp_wrong_msaa = make_rp(&d1, &rp_pl1, &rs1, TextureFormat::Rgba8Unorm, 4);
    let rp_d2 = make_rp(&d2, &rp_pl2, &rs2, TextureFormat::Rgba8Unorm, 1);

    let make_cp = |dev: &exports::Device, pl: &exports::PipelineLayout, sh: &exports::ShaderModule| {
        dev.create_compute_pipeline(&exports::ComputePipelineDescriptor {
            label: None,
            layout: Some(pl),
            module: sh,
            entry_point: Some("cs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            cache: None,
        })
    };
    let cp_ok = make_cp(&d1, &cp_pl1, &cs1);
    let cp_d2 = make_cp(&d2, &cp_pl2, &cs2);

    let rt = d1.create_texture(&exports::TextureDescriptor {
        label: None,
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let rt_view = rt.create_view(&TextureViewDescriptor::default());

    let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        assert!(pop_validation(&d1, &mut || rp.set_vertex_buffer(0, vb2.slice(..))).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_vertex_buffer(0, vb1.slice(1..))).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_bind_group(0, &bg1, &[0xFFFF_FFF1, 123])).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_bind_group(0, &bg1, &[0xFFFF_FFF1])).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_bind_group(0, &bg1, &[256])).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_bind_group(0, &bg2, &[0])).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_pipeline(&rp_d2)).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_pipeline(&rp_wrong_fmt)).is_some());
        assert!(pop_validation(&d1, &mut || rp.set_pipeline(&rp_wrong_msaa)).is_some());

        // Valid same-device pipeline, bind group, vertex buffer, and draw report zero errors.
        let valid_err = pop_validation(&d1, &mut || {
            rp.set_pipeline(&rp_ok);
            rp.set_bind_group(0, &bg1, &[0]);
            rp.set_vertex_buffer(0, vb1.slice(..));
            rp.draw(0..3, 0..1);
        });
        assert!(valid_err.is_none(), "valid render draw errored: {valid_err:?}");
    }
    {
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        assert!(pop_validation(&d1, &mut || cp.set_pipeline(&cp_d2)).is_some());
        assert!(pop_validation(&d1, &mut || cp.set_bind_group(0, &cbg2, &[0])).is_some());
        assert!(pop_validation(&d1, &mut || cp.set_bind_group(0, &cbg1, &[0, 0])).is_some());
        assert!(pop_validation(&d1, &mut || cp.set_bind_group(0, &cbg1, &[0xFFFF_FFF1])).is_some());
        assert!(pop_validation(&d1, &mut || cp.set_bind_group(0, &cbg1, &[256])).is_some());

        // Valid same-device compute pipeline, bind group, and dispatch report zero errors.
        let valid_err = pop_validation(&d1, &mut || {
            cp.set_pipeline(&cp_ok);
            cp.set_bind_group(0, &cbg1, &[0]);
            cp.dispatch_workgroups(1, 1, 1);
        });
        assert!(valid_err.is_none(), "valid compute dispatch errored: {valid_err:?}");
    }
    q1.submit([enc.finish()]);
    d1.poll(PollType::wait_indefinitely()).expect("poll metal validation pass");
}
