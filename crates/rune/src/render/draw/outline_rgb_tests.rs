//! GPU pixel/float parity test proving fused single-loop `outline_rgb` in `outline.wgsl` matches
//! the exact 3-sample `outline_coverage` reference across RGB and BGR subpixel modes.

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fused_outline_rgb_matches_three_sample_reference_rgb_and_bgr() {
    use crate::TextStyle;
    use crate::render::{Gpu, variant};
    use crate::text::{FontSmoothing, SubpixelOrder, TextSystem, note_dual_source, outline};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ParityUniform {
        pen_scale_zoom: [f32; 4],
        rec_hint_r_bgr: [f32; 4],
    }

    impl ParityUniform {
        const fn to_rows(&self) -> [[f32; 4]; 2] {
            [self.pen_scale_zoom, self.rec_hint_r_bgr]
        }
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);

    note_dual_source(true);
    let mut text = TextSystem::default();
    text.set_respect_user_font_smoothing(false);
    text.atlas.outlines.set_support(outline::Support::Drawn);
    text.set_font_smoothing(FontSmoothing::WindfoilRgb);
    text.set_emit(outline::Emit::Outline);

    let style = TextStyle::new(16.0, 400.0);
    let mut quads = Vec::new();
    text.glyphs("AgW@8#", style, 1.0, [8.0, 26.0], &mut quads);
    assert!(!quads.is_empty(), "expected Windfoil outline glyph quads");

    let rows = text.atlas.outlines.rows().max(1);
    let mut texels = vec![[0u32; 4]; (outline::WIDTH * rows) as usize];
    let used = text.atlas.outlines.used_texels();
    texels[..used.len()].copy_from_slice(used);

    let outline_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("outline_rgb parity outlines"),
        size: rune_gpu::Extent3d {
            width: outline::WIDTH,
            height: rows,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba32Uint,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        outline_tex.as_image_copy(),
        bytemuck::cast_slice(&texels),
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(outline::WIDTH * 16),
            rows_per_image: Some(rows),
        },
        rune_gpu::Extent3d {
            width: outline::WIDTH,
            height: rows,
            depth_or_array_layers: 1,
        },
    );
    let outline_view = outline_tex.create_view(&Default::default());

    const HARNESS: &str = r#"
struct ParityParams {
    pen_scale_zoom: vec4<f32>,
    rec_hint_r_bgr: vec4<f32>,
};

@group(1) @binding(0) var<uniform> parity: ParityParams;

@vertex
fn vs_parity(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vi & 2u) * 2.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_outline_rgb_fused(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let pen = parity.pen_scale_zoom.xy;
    let scale = parity.pen_scale_zoom.z;
    let zoom = parity.pen_scale_zoom.w;
    let rec = u32(parity.rec_hint_r_bgr.x);
    let hint = u32(parity.rec_hint_r_bgr.y);
    let r = parity.rec_hint_r_bgr.z;
    let bgr = parity.rec_hint_r_bgr.w > 0.5;
    let hw = 0.5 / zoom;
    let local = vec2<f32>(pos.x - pen.x, pen.y - pos.y) / zoom;
    let mean = outline_rgb(rec, hint, local, scale, r, hw, bgr);
    return vec4<f32>(lcd_cov.xyz, mean);
}

@fragment
fn fs_outline_rgb_ref(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let pen = parity.pen_scale_zoom.xy;
    let scale = parity.pen_scale_zoom.z;
    let zoom = parity.pen_scale_zoom.w;
    let rec = u32(parity.rec_hint_r_bgr.x);
    let hint = u32(parity.rec_hint_r_bgr.y);
    let r = parity.rec_hint_r_bgr.z;
    let bgr = parity.rec_hint_r_bgr.w > 0.5;
    let hw = 0.5 / zoom;
    let local = vec2<f32>(pos.x - pen.x, pen.y - pos.y) / zoom;
    let dir = select(1.0, -1.0, bgr);
    let third = vec2<f32>(dir * 2.0 * hw / 3.0, 0.0);
    let c = vec3<f32>(
        outline_coverage(rec, hint, local - third, scale, r, hw, hw),
        outline_coverage(rec, hint, local, scale, r, hw, hw),
        outline_coverage(rec, hint, local + third, scale, r, hw, hw),
    );
    return vec4<f32>(c, (c.x + c.y + c.z) / 3.0);
}
"#;

    let wgsl = format!("{}\n{HARNESS}", variant::windfoil_wgsl());
    crate::gpu::register_wgsl_compiler();
    let module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("outline_rgb parity"),
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    });

    let bgl0 = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("outline_rgb parity group 0"),
        entries: &[rune_gpu::BindGroupLayoutEntry {
            binding: 5,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Uint,
                view_dimension: rune_gpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    });
    let bgl1 = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("outline_rgb parity group 1"),
        entries: &[rune_gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Buffer {
                ty: rune_gpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("outline_rgb parity layout"),
        bind_group_layouts: &[Some(&bgl0), Some(&bgl1)],
        immediate_size: 0,
    });

    let format = rune_gpu::TextureFormat::Rgba32Float;
    let make_pipe = |entry: &str| {
        device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some(entry),
            layout: Some(&layout),
            vertex: rune_gpu::VertexState {
                module: &module,
                entry_point: Some("vs_parity"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: rune_gpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    };
    let fused_pipe = make_pipe("fs_outline_rgb_fused");
    let ref_pipe = make_pipe("fs_outline_rgb_ref");

    let uniform_buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("outline_rgb parity uniform"),
        size: std::mem::size_of::<ParityUniform>() as u64,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bg0 = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("outline_rgb parity bg0"),
        layout: &bgl0,
        entries: &[rune_gpu::BindGroupEntry {
            binding: 5,
            resource: rune_gpu::BindingResource::TextureView(&outline_view),
        }],
    });
    let bg1 = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("outline_rgb parity bg1"),
        layout: &bgl1,
        entries: &[rune_gpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buf.as_entire_binding(),
        }],
    });

    const W: u32 = 32;
    const H: u32 = 32;
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("outline_rgb parity target"),
        size: rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("outline_rgb parity readback"),
        size: u64::from(W * H * 16),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let render = |pipe: &rune_gpu::RenderPipeline, u: ParityUniform| -> Vec<[f32; 4]> {
        queue.write_buffer(&uniform_buf, 0, bytemuck::bytes_of(&u.to_rows()));
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("outline_rgb parity"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &bg0, &[]);
            pass.set_bind_group(1, &bg1, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            rune_gpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(W * 16),
                    rows_per_image: Some(H),
                },
            },
            rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        );
        queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
        let bytes = slice.get_mapped_range().expect("mapped");
        let out: Vec<[f32; 4]> = bytes
            .chunks_exact(16)
            .map(bytemuck::pod_read_unaligned::<[f32; 4]>)
            .collect();
        drop(bytes);
        readback.unmap();
        out
    };

    let mut saw_asymmetric = false;
    for (idx, q) in quads.iter().enumerate() {
        let o = q.outline.expect("outline quad");
        // Test hinted + unhinted and zoom 1.0 + fractional zoom 1.75 in both RGB and BGR modes.
        for &(zoom, hint, radius) in &[(1.0f32, o.hint, o.radius), (1.75f32, 0u32, 0.0f32)] {
            let rgb_u = ParityUniform {
                pen_scale_zoom: [8.0, 24.0, o.scale, zoom],
                rec_hint_r_bgr: [o.record as f32, hint as f32, radius, 0.0],
            };
            let bgr_u = ParityUniform {
                rec_hint_r_bgr: [o.record as f32, hint as f32, radius, 1.0],
                ..rgb_u
            };
            let rgb_fused = render(&fused_pipe, rgb_u);
            let rgb_ref = render(&ref_pipe, rgb_u);
            let bgr_fused = render(&fused_pipe, bgr_u);
            let bgr_ref = render(&ref_pipe, bgr_u);

            for (px, (((rf, rr), bf), br)) in rgb_fused
                .iter()
                .zip(&rgb_ref)
                .zip(&bgr_fused)
                .zip(&bgr_ref)
                .enumerate()
            {
                for ch in 0..4 {
                    assert!(
                        (rf[ch] - rr[ch]).abs() <= 1e-6,
                        "glyph {idx} zoom {zoom} RGB px {px} ch {ch}: fused {} != ref {}",
                        rf[ch],
                        rr[ch],
                    );
                    assert!(
                        (bf[ch] - br[ch]).abs() <= 1e-6,
                        "glyph {idx} zoom {zoom} BGR px {px} ch {ch}: fused {} != ref {}",
                        bf[ch],
                        br[ch],
                    );
                    assert_eq!(
                        (rf[ch] * 255.0).round() as u8,
                        (rr[ch] * 255.0).round() as u8,
                        "glyph {idx} zoom {zoom} RGB px {px} ch {ch} 8-bit drift",
                    );
                    assert_eq!(
                        (bf[ch] * 255.0).round() as u8,
                        (br[ch] * 255.0).round() as u8,
                        "glyph {idx} zoom {zoom} BGR px {px} ch {ch} 8-bit drift",
                    );
                }
                // BGR swaps the R and B channels while keeping G and mean identical.
                assert!((bf[0] - rf[2]).abs() <= 1e-6, "glyph {idx} px {px}: BGR.r != RGB.b");
                assert!((bf[1] - rf[1]).abs() <= 1e-6, "glyph {idx} px {px}: BGR.g != RGB.g");
                assert!((bf[2] - rf[0]).abs() <= 1e-6, "glyph {idx} px {px}: BGR.b != RGB.r");
                assert!((bf[3] - rf[3]).abs() <= 1e-6, "glyph {idx} px {px}: BGR.mean != RGB.mean");
                if (rf[0] - rf[2]).abs() >= 0.1 {
                    saw_asymmetric = true;
                }
            }
        }
    }
    assert!(saw_asymmetric, "expected non-trivial asymmetric RGB/BGR subpixel coverage");

    // Confirm SubpixelOrder::Bgr is also accepted cleanly when shaping outlines.
    assert!(text.set_subpixel_order(SubpixelOrder::Bgr));
}