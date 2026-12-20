//! Integration tests covering Rune's native Metal backend paired with `rune_staging::Staging`.
//!
//! Lives in `tests/` (rather than unit tests inside `src/metal/`) because `rune-staging` depends
//! on `rune-gpu`, while `rune-gpu` takes `rune-staging` only as a `dev-dependency`.

#![cfg(all(
    target_vendor = "apple",
    feature = "metal-backend",
    feature = "metal-wgsl-compiler",
    not(feature = "test-gpu-noop")
))]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_gpu::metal::bench;
use rune_gpu::TextureUsages as U;

const LOAD_WGSL: &str = r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32((vi & 1u) * 2u) - 1.0, 1.0 - f32(((vi >> 1u) & 1u) * 2u), 0.0, 1.0);
}
@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex, vec2<i32>(pos.xy), 0);
}
"#;

const SAMPLE_WGSL: &str = r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    var o: VOut;
    o.pos = vec4<f32>(f32((vi & 1u) * 2u) - 1.0, 1.0 - f32(((vi >> 1u) & 1u) * 2u), 0.0, 1.0);
    o.uv = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    return o;
}
@fragment fn fs(i: VOut) -> @location(0) vec4<f32> { return textureSample(tex, samp, i.uv); }
"#;

fn make_rgba(device: &rune_gpu::Device, size: (u32, u32), usage: U) -> rune_gpu::Texture {
    make_2d(device, size, rune_gpu::TextureFormat::Rgba8Unorm, usage)
}

fn make_2d(
    device: &rune_gpu::Device,
    (width, height): (u32, u32),
    format: rune_gpu::TextureFormat,
    usage: U,
) -> rune_gpu::Texture {
    device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("metal staging test"),
        size: rune_gpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn fill_rgba(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    for c in out.as_chunks_mut::<4>().0 {
        c.copy_from_slice(&px);
    }
    out
}

fn read_rgba(device: &rune_gpu::Device, queue: &rune_gpu::Queue, tex: &rune_gpu::Texture) -> Vec<u8> {
    let (w, h) = (tex.width(), tex.height());
    let row = (w * 4).next_multiple_of(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(row) * u64::from(h),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(h),
            },
        },
        tex.size(),
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let mapped = slice.get_mapped_range().unwrap();
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let start = y * row as usize;
        out.extend_from_slice(&mapped[start..start + (w * 4) as usize]);
    }
    drop(mapped);
    buf.unmap();
    out
}

fn install_metal_wgsl_hooks() {
    use rune_gpu::wgsl_hooks::{
        HookShaderStage, MslEmitRequest, MslEmitResponse, ParsedWgsl, WgslHookTable,
    };
    use rune_wgsl::{MslBindTarget, MslOptions, ValidatedModule, WgslCapabilities, WgslStage};

    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        fn parse_msl(label: &str, source: &str) -> Result<ParsedWgsl, String> {
            let module = rune_wgsl::parse_and_validate_with_caps(source, WgslCapabilities::all())
                .map_err(|e| format!("{label}: {e}"))?;
            Ok(Box::new(module))
        }
        fn emit_msl(parsed: &ParsedWgsl, req: &MslEmitRequest<'_>) -> Result<MslEmitResponse, String> {
            let module = parsed
                .downcast_ref::<ValidatedModule>()
                .ok_or_else(|| "unexpected Metal shader IR representation".to_owned())?;
            let stage = match req.stage {
                HookShaderStage::Vertex => WgslStage::Vertex,
                HookShaderStage::Fragment => WgslStage::Fragment,
                HookShaderStage::Compute => WgslStage::Compute,
            };
            let name = match req.entry_point {
                Some(name) => name.to_owned(),
                None => {
                    let mut eps = module.entry_points().iter().filter(|e| e.stage == stage);
                    match (eps.next(), eps.next()) {
                        (Some(ep), None) => ep.name.clone(),
                        _ => return Err(format!("no single {:?} entry point", req.stage)),
                    }
                }
            };
            let mut opts = MslOptions {
                immediates_buffer: req.immediates_buffer,
                sizes_buffer: req.sizes_buffer,
                entry_point: Some(name.clone()),
                ..Default::default()
            };
            for b in req.bindings {
                opts.binding_map.insert((b.group, b.binding), MslBindTarget { buffer: b.buffer, texture: b.texture, sampler: b.sampler, external_texture: b.external_texture, mutable: b.mutable });
            }
            opts.overrides.extend(req.constants.iter().map(|&(k, v)| (k.to_owned(), v)));
            let out = rune_wgsl::msl::emit_msl(module, &opts).map_err(|e| format!("{name}: {e}"))?;
            let (function, workgroup) = out
                .entry_points
                .first()
                .map(|(n, _, wg)| (n.clone(), *wg))
                .unwrap_or((name, [0; 3]));
            Ok(MslEmitResponse {
                source: out.source,
                function,
                sized_bindings: out.sized_bindings,
                workgroup,
                workgroup_memory: out.workgroup_memory,
            })
        }
        let _installed = rune_gpu::wgsl_hooks::install_wgsl_hooks(WgslHookTable {
            parse_msl,
            emit_msl,
            emit_hlsl: |_| Err("HLSL hook unused in metal_staging".to_owned()),
            emit_spv: |_| Err("SPIR-V hook unused in metal_staging".to_owned()),
            parse_spv: |_, _, _| Err("SPIR-V hook unused in metal_staging".to_owned()),
            emit_spv_stage: |_, _| Err("SPIR-V hook unused in metal_staging".to_owned()),
        });
        rune_gpu::register_metal_wgsl_compiler();
    });
}

fn build_fullscreen_pipeline(
    device: &rune_gpu::Device,
    wgsl: &str,
    entries: &[rune_gpu::BindGroupLayoutEntry],
) -> (rune_gpu::RenderPipeline, rune_gpu::BindGroupLayout) {
    install_metal_wgsl_hooks();
    let module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("harness"),
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: None,
        entries,
    });
    let pl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some("harness"),
        layout: Some(&pl),
        vertex: rune_gpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(rune_gpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(rune_gpu::ColorTargetState {
                format: rune_gpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
        }),
        primitive: rune_gpu::PrimitiveState {
            topology: rune_gpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    (pipeline, layout)
}

struct DrawHarness {
    pipeline: rune_gpu::RenderPipeline,
    layout: rune_gpu::BindGroupLayout,
    sampler: Option<rune_gpu::Sampler>,
}

impl DrawHarness {
    fn load(device: &rune_gpu::Device) -> Self {
        let entries = [rune_gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            count: None,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                view_dimension: rune_gpu::TextureViewDimension::D2,
                multisampled: false,
            },
        }];
        let (pipeline, layout) = build_fullscreen_pipeline(device, LOAD_WGSL, &entries);
        Self {
            pipeline,
            layout,
            sampler: None,
        }
    }

    fn sample(device: &rune_gpu::Device) -> Self {
        let entries = [
            rune_gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                count: None,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            },
            rune_gpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                count: None,
                ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
            },
        ];
        let (pipeline, layout) = build_fullscreen_pipeline(device, SAMPLE_WGSL, &entries);
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            mag_filter: rune_gpu::FilterMode::Nearest,
            min_filter: rune_gpu::FilterMode::Nearest,
            ..Default::default()
        });
        Self {
            pipeline,
            layout,
            sampler: Some(sampler),
        }
    }

    fn bind(&self, device: &rune_gpu::Device, tex: &rune_gpu::Texture) -> rune_gpu::BindGroup {
        let view = tex.create_view(&Default::default());
        if let Some(sampler) = &self.sampler {
            device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: None,
                layout: &self.layout,
                entries: &[
                    rune_gpu::BindGroupEntry {
                        binding: 0,
                        resource: rune_gpu::BindingResource::TextureView(&view),
                    },
                    rune_gpu::BindGroupEntry {
                        binding: 1,
                        resource: rune_gpu::BindingResource::Sampler(sampler),
                    },
                ],
            })
        } else {
            device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: None,
                layout: &self.layout,
                entries: &[rune_gpu::BindGroupEntry {
                    binding: 0,
                    resource: rune_gpu::BindingResource::TextureView(&view),
                }],
            })
        }
    }

    fn draw_into(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        target: &rune_gpu::TextureView,
        group: &rune_gpu::BindGroup,
        clear: bool,
        scissor: Option<(u32, u32, u32, u32)>,
        instances: u32,
    ) {
        let load = if clear {
            rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT)
        } else {
            rune_gpu::LoadOp::Load
        };
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: rune_gpu::Operations {
                    load,
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, group, &[]);
        if let Some((x, y, w, h)) = scissor {
            pass.set_scissor_rect(x, y, w, h);
        }
        pass.draw(0..4, 0..instances);
    }

    fn submit_draw(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        tex: &rune_gpu::Texture,
    ) -> rune_gpu::Texture {
        let target = make_2d(
            device,
            (tex.width(), tex.height()),
            rune_gpu::TextureFormat::Rgba8Unorm,
            U::RENDER_ATTACHMENT | U::COPY_SRC,
        );
        let (view, group) = (
            target.create_view(&Default::default()),
            self.bind(device, tex),
        );
        let mut enc = device.create_command_encoder(&Default::default());
        self.draw_into(&mut enc, &view, &group, true, None, 1);
        queue.submit([enc.finish()]);
        target
    }

    fn submit_read(&self, d: &rune_gpu::Device, q: &rune_gpu::Queue, tex: &rune_gpu::Texture) -> Vec<u8> {
        read_rgba(d, q, &self.submit_draw(d, q, tex))
    }
}

fn r8_pass(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    view: &rune_gpu::TextureView,
    load: rune_gpu::LoadOp<rune_gpu::Color>,
    store: rune_gpu::StoreOp,
) {
    let mut enc = device.create_command_encoder(&Default::default());
    let _pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        label: Some("r8"),
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: rune_gpu::Operations { load, store },
        })],
        ..Default::default()
    });
    drop(_pass);
    queue.submit([enc.finish()]);
}

struct Heard {
    lock: Arc<Mutex<()>>,
    ran: Arc<AtomicUsize>,
    reentered: Arc<AtomicBool>,
}

impl Heard {
    fn on_done(queue: &rune_gpu::Queue) -> Self {
        let h = Self {
            lock: Default::default(),
            ran: Default::default(),
            reentered: Default::default(),
        };
        let (lock, ran, reentered) = (h.lock.clone(), h.ran.clone(), h.reentered.clone());
        queue.on_submitted_work_done(move || {
            if lock.try_lock().is_err() {
                reentered.store(true, Ordering::SeqCst);
            }
            ran.fetch_add(1, Ordering::SeqCst);
        });
        h
    }
    fn ran(&self) -> usize {
        self.ran.load(Ordering::SeqCst)
    }
    fn reentered(&self) -> bool {
        self.reentered.load(Ordering::SeqCst)
    }
}

#[test]
fn shared_texture_row_copy_grows_without_blit_encoder_or_copy_src() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }
    let staging = rune_staging::Staging::new(&device, &queue);
    let harness = DrawHarness::load(&device);

    let old = make_rgba(&device, (64, 64), U::TEXTURE_BINDING | U::COPY_DST);
    let grown = make_rgba(&device, (64, 128), U::TEXTURE_BINDING | U::COPY_DST);
    assert!(bench::texture_is_shared_storage(&old) && bench::texture_is_shared_storage(&grown));
    assert!(!old.usage().contains(U::COPY_SRC));

    staging.write_texture_rect(&old, 0, 0, 64, 64, &fill_rgba(64, 64, [210, 60, 90, 255]));
    bench::pollute_subresource(&grown, 0, 0, 0xEE);

    let blits_before = bench::blit_encoders(&device);
    assert!(staging.try_copy_texture_rows(&old, &grown, 64));
    assert_eq!(bench::blit_encoders(&device), blits_before);
    assert!(!bench::texture_has_uninit(&grown));

    let px = harness.submit_read(&device, &queue, &grown);
    assert_eq!(&px[0..4], &[210, 60, 90, 255]);
    assert_eq!(&px[63 * 64 * 4..63 * 64 * 4 + 4], &[210, 60, 90, 255]);
    assert_eq!(&px[64 * 64 * 4..64 * 64 * 4 + 4], &[0, 0, 0, 0]);
    assert_eq!(&px[127 * 64 * 4..127 * 64 * 4 + 4], &[0, 0, 0, 0]);
}

#[test]
fn windfoil_r8_render_target_uses_shared_storage_and_zero_blits() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }

    let blits_before = bench::blit_encoders(&device);
    let atlas = make_2d(
        &device,
        (64, 64),
        rune_gpu::TextureFormat::R8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT,
    );
    assert!(bench::texture_is_shared_storage(&atlas));
    assert!(!bench::texture_is_lazy(&atlas));

    let view = atlas.create_view(&Default::default());
    let fill = rune_gpu::Color {
        r: 0.5,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    r8_pass(
        &device,
        &queue,
        &view,
        rune_gpu::LoadOp::Clear(fill),
        rune_gpu::StoreOp::Store,
    );

    let staging = rune_staging::Staging::new(&device, &queue);
    staging.write_texture_rect(&atlas, 8, 8, 16, 16, &vec![200u8; 16 * 16]);
    assert_eq!((staging.stats().direct, staging.stats().chunks), (1, 0));
    assert_eq!(bench::blit_encoders(&device), blits_before);

    r8_pass(
        &device,
        &queue,
        &view,
        rune_gpu::LoadOp::Load,
        rune_gpu::StoreOp::Discard,
    );
    assert!(bench::texture_has_uninit(&atlas));
    r8_pass(
        &device,
        &queue,
        &view,
        rune_gpu::LoadOp::Load,
        rune_gpu::StoreOp::Store,
    );
    assert!(!bench::texture_has_uninit(&atlas));
    assert_eq!(bench::blit_encoders(&device), blits_before);
}

#[test]
fn full_first_write_skips_cpu_zeroing_and_preserves_exact_bytes() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }
    let harness = DrawHarness::load(&device);
    let (w, h) = (1280u32, 960u32);
    let (blits_before, zeros_before) = (
        bench::blit_encoders(&device),
        bench::shared_texture_zeros(&device),
    );

    let tex = make_rgba(&device, (w, h), U::TEXTURE_BINDING | U::COPY_DST);
    assert!(bench::texture_is_shared_storage(&tex) && bench::texture_has_uninit(&tex));
    assert_eq!(
        (
            bench::texture_zero_count(&tex),
            bench::shared_texture_zeros(&device)
        ),
        (0, zeros_before)
    );

    bench::pollute_subresource(&tex, 0, 0, 0xCD);
    let mut pattern = vec![0u8; (w * h * 4) as usize];
    for (i, px) in pattern.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = [
            ((i * 13 + 7) & 255) as u8,
            ((i * 29 + 19) & 255) as u8,
            ((i * 53 + 41) & 255) as u8,
            255,
        ];
    }
    let layout = rune_gpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(w * 4),
        rows_per_image: None,
    };
    queue.write_texture(tex.as_image_copy(), &pattern, layout, tex.size());
    assert_eq!(
        (
            bench::texture_zero_count(&tex),
            bench::shared_texture_zeros(&device)
        ),
        (0, zeros_before)
    );
    assert!(!bench::texture_has_uninit(&tex));
    assert_eq!(bench::blit_encoders(&device), blits_before);
    let target = harness.submit_draw(&device, &queue, &tex);
    assert_eq!(
        (
            bench::blit_encoders(&device),
            bench::texture_zero_count(&tex)
        ),
        (blits_before, 0)
    );
    assert_eq!(read_rgba(&device, &queue, &target), pattern);

    let blits_staging = bench::blit_encoders(&device);
    let tex2 = make_rgba(&device, (64, 64), U::TEXTURE_BINDING | U::COPY_DST);
    bench::pollute_subresource(&tex2, 0, 0, 0xCD);
    let staging = rune_staging::Staging::new(&device, &queue);
    let solid = fill_rgba(64, 64, [42, 180, 99, 255]);
    staging.write_texture_rows(&tex2, 0, &solid);
    assert_eq!(
        (staging.stats().direct, bench::texture_zero_count(&tex2)),
        (1, 0)
    );
    assert_eq!(bench::blit_encoders(&device), blits_staging);
    let target2 = harness.submit_draw(&device, &queue, &tex2);
    assert_eq!(bench::blit_encoders(&device), blits_staging);
    assert_eq!(read_rgba(&device, &queue, &target2), solid);
}

#[test]
fn partial_first_write_zeroes_before_writing_rect() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }
    let harness = DrawHarness::load(&device);
    let (w, h) = (256u32, 256u32);
    let (rect_a, rect_b) = ([17u8, 133, 241, 255], [250u8, 40, 10, 255]);
    let (patch_a, patch_b) = (fill_rgba(100, 100, rect_a), fill_rgba(16, 16, rect_b));

    let blits_before = bench::blit_encoders(&device);
    let tex = make_rgba(&device, (w, h), U::TEXTURE_BINDING | U::COPY_DST);
    bench::pollute_subresource(&tex, 0, 0, 0xCD);
    let write_rect = |t: &rune_gpu::Texture, x, y, rw, rh, data: &[u8]| {
        queue.write_texture(
            rune_gpu::TexelCopyTextureInfo {
                texture: t,
                mip_level: 0,
                origin: rune_gpu::Origin3d { x, y, z: 0 },
                aspect: rune_gpu::TextureAspect::All,
            },
            data,
            rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(rw * 4),
                rows_per_image: None,
            },
            rune_gpu::Extent3d {
                width: rw,
                height: rh,
                depth_or_array_layers: 1,
            },
        );
    };
    write_rect(&tex, 10, 10, 100, 100, &patch_a);
    assert_eq!(
        (
            bench::texture_zero_count(&tex),
            bench::blit_encoders(&device)
        ),
        (1, blits_before)
    );
    write_rect(&tex, 150, 150, 16, 16, &patch_b);
    assert_eq!(bench::texture_zero_count(&tex), 1);

    let target = harness.submit_draw(&device, &queue, &tex);
    assert_eq!(bench::blit_encoders(&device), blits_before);
    let pixels = read_rgba(&device, &queue, &target);
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let want = if (10..110).contains(&x) && (10..110).contains(&y) {
                &rect_a
            } else if (150..166).contains(&x) && (150..166).contains(&y) {
                &rect_b
            } else {
                &[0u8; 4]
            };
            assert_eq!(&pixels[at..at + 4], want, "at ({x}, {y})");
        }
    }

    let blits_rect = bench::blit_encoders(&device);
    let tex2 = make_rgba(&device, (w, h), U::TEXTURE_BINDING | U::COPY_DST);
    bench::pollute_subresource(&tex2, 0, 0, 0xCD);
    let staging = rune_staging::Staging::new(&device, &queue);
    staging.write_texture_rect(&tex2, 10, 10, 100, 100, &patch_a);
    assert_eq!(
        (staging.stats().direct, bench::texture_zero_count(&tex2)),
        (1, 1)
    );
    assert_eq!(bench::blit_encoders(&device), blits_rect);
    let target2 = harness.submit_draw(&device, &queue, &tex2);
    assert_eq!(bench::blit_encoders(&device), blits_rect);
    let pixels2 = read_rgba(&device, &queue, &target2);
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let want = if (10..110).contains(&x) && (10..110).contains(&y) {
                &rect_a
            } else {
                &[0u8; 4]
            };
            assert_eq!(&pixels2[at..at + 4], want, "staging at ({x}, {y})");
        }
    }
}

#[test]
fn idle_shared_texture_writes_in_place_and_reads_exact_pixels() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }

    let shared_tex = make_rgba(&device, (64, 64), U::TEXTURE_BINDING | U::COPY_DST);
    assert!(bench::texture_is_shared_storage(&shared_tex));
    queue.submit([]);
    assert_eq!(bench::last_submission_serial(&device), 0);

    for usage in [
        U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT,
        U::TEXTURE_BINDING | U::COPY_DST | U::STORAGE_BINDING,
        U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC,
    ] {
        let priv_tex = make_rgba(&device, (16, 16), usage);
        assert!(bench::texture_is_private_storage(&priv_tex));
    }

    let harness = DrawHarness::sample(&device);
    let target = make_rgba(&device, (64, 64), U::RENDER_ATTACHMENT | U::COPY_SRC);
    let target_view = target.create_view(&Default::default());
    let group = harness.bind(&device, &shared_tex);

    let mut enc = device.create_command_encoder(&Default::default());
    harness.draw_into(&mut enc, &target_view, &group, true, None, 1);
    queue.submit([enc.finish()]);
    assert!(read_rgba(&device, &queue, &target).iter().all(|&b| b == 0));

    let staging = rune_staging::Staging::new(&device, &queue);
    staging.write_texture_rows(&shared_tex, 0, &fill_rgba(64, 32, [220, 40, 20, 255]));
    staging.write_texture_rows(&shared_tex, 32, &fill_rgba(64, 32, [20, 180, 240, 255]));
    assert_eq!((staging.stats().direct, staging.stats().chunks), (2, 0));
    assert!(!staging.busy());

    let mut enc = device.create_command_encoder(&Default::default());
    staging.flush(&mut enc);
    harness.draw_into(&mut enc, &target_view, &group, true, None, 1);
    queue.submit([enc.finish()]);
    let pixels = read_rgba(&device, &queue, &target);
    let px = |x: u32, y: u32| -> [u8; 4] {
        pixels[((y * 64 + x) * 4) as usize..][..4]
            .try_into()
            .unwrap()
    };
    assert_eq!(px(10, 10), [220, 40, 20, 255]);
    assert_eq!(px(10, 48), [20, 180, 240, 255]);

    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let bufs_before = bench::buffers_created(&device);
    let layout = rune_gpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(64 * 4),
        rows_per_image: None,
    };
    queue.write_texture(
        shared_tex.as_image_copy(),
        &fill_rgba(64, 64, [10, 230, 50, 255]),
        layout,
        shared_tex.size(),
    );
    assert_eq!(bench::buffers_created(&device), bufs_before);
    let mut enc = device.create_command_encoder(&Default::default());
    harness.draw_into(&mut enc, &target_view, &group, true, None, 1);
    queue.submit([enc.finish()]);
    assert_eq!(
        &read_rgba(&device, &queue, &target)[0..4],
        &[10, 230, 50, 255]
    );
}

#[test]
fn busy_shared_texture_falls_back_to_staged_blit_preserving_order() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }

    let harness = DrawHarness::sample(&device);
    let tex = make_rgba(&device, (32, 32), U::TEXTURE_BINDING | U::COPY_DST);
    let group = harness.bind(&device, &tex);
    let target1 = make_rgba(&device, (32, 32), U::RENDER_ATTACHMENT | U::COPY_SRC);
    let target2 = make_rgba(&device, (32, 32), U::RENDER_ATTACHMENT | U::COPY_SRC);
    let (view1, view2) = (
        target1.create_view(&Default::default()),
        target2.create_view(&Default::default()),
    );
    let staging = rune_staging::Staging::new(&device, &queue);
    let (red, green, blue) = (
        fill_rgba(32, 32, [255, 0, 0, 255]),
        fill_rgba(32, 32, [0, 255, 0, 255]),
        fill_rgba(32, 32, [0, 0, 255, 255]),
    );

    staging.write_texture_rows(&tex, 0, &red);
    assert_eq!(staging.stats().direct, 1);
    let mut enc1 = device.create_command_encoder(&Default::default());
    harness.draw_into(&mut enc1, &view1, &group, true, None, 1);
    let cb1 = enc1.finish();
    assert!(bench::texture_active_uses(&tex) > 0);

    staging.write_texture_rows(&tex, 0, &green);
    assert_eq!(staging.stats().direct, 1);
    assert!(staging.is_pending());
    let mut enc2 = device.create_command_encoder(&Default::default());
    staging.flush(&mut enc2);
    harness.draw_into(&mut enc2, &view2, &group, true, None, 1);
    queue.submit([cb1, enc2.finish()]);
    assert_eq!(
        &read_rgba(&device, &queue, &target1)[0..4],
        &[255, 0, 0, 255]
    );
    assert_eq!(
        &read_rgba(&device, &queue, &target2)[0..4],
        &[0, 255, 0, 255]
    );

    let mut enc3 = device.create_command_encoder(&Default::default());
    harness.draw_into(&mut enc3, &view1, &group, true, None, 1);
    queue.submit([enc3.finish()]);
    let mut hold = device.create_command_encoder(&Default::default());
    harness.draw_into(&mut hold, &view1, &group, true, None, 1);
    let direct_before = staging.stats().direct;
    staging.write_texture_rows(&tex, 0, &red);
    assert_eq!(staging.stats().direct, direct_before);
    drop(hold);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(bench::texture_active_uses(&tex), 0);

    staging.write_texture_rows(&tex, 0, &blue);
    assert_eq!(staging.stats().direct, direct_before);
    let mut enc4 = device.create_command_encoder(&Default::default());
    staging.flush(&mut enc4);
    harness.draw_into(&mut enc4, &view2, &group, true, None, 1);
    queue.submit([enc4.finish()]);
    assert_eq!(
        &read_rgba(&device, &queue, &target2)[0..4],
        &[0, 0, 255, 255]
    );

    let mut enc5 = device.create_command_encoder(&Default::default());
    harness.draw_into(&mut enc5, &view1, &group, true, None, 1);
    let cb5 = enc5.finish();
    let layout = rune_gpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(32 * 4),
        rows_per_image: None,
    };
    queue.write_texture(tex.as_image_copy(), &green, layout, tex.size());
    queue.submit([cb5]);
    assert_eq!(
        &read_rgba(&device, &queue, &target1)[0..4],
        &[0, 255, 0, 255]
    );
}

#[test]
fn inflight_shared_texture_stress_loop_never_writes_in_place_while_gpu_reads() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }

    const FRAMES: u32 = 200;
    const COLS: u32 = 20;
    const TILE: u32 = 16;
    const TARGET_W: u32 = COLS * TILE;
    const TARGET_H: u32 = (FRAMES / COLS) * TILE;

    let harness = DrawHarness::sample(&device);
    let tex = make_rgba(&device, (128, 128), U::TEXTURE_BINDING | U::COPY_DST);
    let group = harness.bind(&device, &tex);
    let target = make_rgba(
        &device,
        (TARGET_W, TARGET_H),
        U::RENDER_ATTACHMENT | U::COPY_SRC,
    );
    let target_view = target.create_view(&Default::default());
    let staging = rune_staging::Staging::new(&device, &queue);
    let color_for = |i: u32| -> [u8; 4] {
        [
            ((i * 37 + 13) & 255) as u8,
            ((i * 73 + 59) & 255) as u8,
            (255 - ((i * 19) & 255)) as u8,
            255,
        ]
    };

    let blits_before = bench::blit_encoders(&device);
    for i in 0..FRAMES {
        staging.write_texture_rows(&tex, 0, &fill_rgba(128, 128, color_for(i)));
        let mut enc = device.create_command_encoder(&Default::default());
        staging.flush(&mut enc);
        harness.draw_into(
            &mut enc,
            &target_view,
            &group,
            i == 0,
            Some(((i % COLS) * TILE, (i / COLS) * TILE, TILE, TILE)),
            512,
        );
        queue.submit([enc.finish()]);
    }

    assert_eq!(bench::blit_encoders(&device), blits_before);
    let stats = staging.stats();
    assert_eq!(
        (stats.writes, stats.direct, stats.chunks),
        (u64::from(FRAMES), u64::from(FRAMES), 0)
    );

    let pixels = read_rgba(&device, &queue, &target);
    for i in 0..FRAMES {
        let (x, y) = ((i % COLS) * TILE + TILE / 2, (i / COLS) * TILE + TILE / 2);
        let at = ((y * TARGET_W + x) * 4) as usize;
        assert_eq!(&pixels[at..at + 4], &color_for(i), "frame {i}");
    }
}

#[test]
fn texture_writes_reap_completed_work_without_running_its_callbacks() {
    let (device, queue) = bench::gpu();
    if !bench::enable_shared_textures(&device) {
        return;
    }
    let harness = DrawHarness::sample(&device);
    let tex = make_rgba(&device, (32, 32), U::TEXTURE_BINDING | U::COPY_DST);
    let group = harness.bind(&device, &tex);
    let target = make_rgba(&device, (32, 32), U::RENDER_ATTACHMENT | U::COPY_SRC);
    let view = target.create_view(&Default::default());
    let staging = rune_staging::Staging::new(&device, &queue);
    for (through_staging, px) in [(false, [0, 255, 0, 255]), (true, [0, 0, 255, 255])] {
        let mut enc = device.create_command_encoder(&Default::default());
        harness.draw_into(&mut enc, &view, &group, true, None, 1);
        queue.submit([enc.finish()]);
        let heard = Heard::on_done(&queue);
        bench::complete_unretired(&device);
        assert!(bench::texture_active_uses(&tex) > 0);
        let pixels = fill_rgba(32, 32, px);
        let direct = staging.stats().direct;
        {
            let _held = heard.lock.lock().unwrap();
            if through_staging {
                staging.write_texture_rows(&tex, 0, &pixels);
            } else {
                let layout = rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(32 * 4),
                    rows_per_image: None,
                };
                queue.write_texture(tex.as_image_copy(), &pixels, layout, tex.size());
            }
            assert_eq!(heard.ran(), 0);
        }
        assert_eq!(bench::texture_active_uses(&tex), 0);
        if through_staging {
            assert_eq!(staging.stats().direct, direct + 1);
        }
        device.poll(rune_gpu::PollType::Poll).unwrap();
        assert_eq!(heard.ran(), 1);
        assert!(!heard.reentered());
        let mut enc = device.create_command_encoder(&Default::default());
        harness.draw_into(&mut enc, &view, &group, true, None, 1);
        queue.submit([enc.finish()]);
        assert_eq!(&read_rgba(&device, &queue, &target)[0..4], &px);
    }
}

#[test]
fn non_shared_devices_use_private_storage_and_staged_uploads() {
    let (device, queue) = bench::gpu();
    assert_eq!(
        bench::shared_textures_enabled(&device),
        bench::default_shared_textures_expected(&device)
    );
    bench::set_shared_textures(&device, false);

    let sampled = make_rgba(&device, (32, 32), U::TEXTURE_BINDING | U::COPY_DST);
    assert!(
        bench::texture_is_private_storage(&sampled) && !bench::texture_has_uses_tracker(&sampled)
    );
    let dummy = make_rgba(&device, (1, 1), U::TEXTURE_BINDING);
    assert!(bench::texture_is_private_storage(&dummy));

    let harness = DrawHarness::sample(&device);
    let target = make_rgba(&device, (32, 32), U::RENDER_ATTACHMENT | U::COPY_SRC);
    let (view, group) = (
        target.create_view(&Default::default()),
        harness.bind(&device, &sampled),
    );
    let staging = rune_staging::Staging::new(&device, &queue);
    staging.write_texture_rect(
        &sampled,
        8,
        8,
        16,
        16,
        &fill_rgba(16, 16, [40, 200, 120, 255]),
    );
    assert_eq!(staging.stats().direct, 0);
    assert!(staging.is_pending());

    let mut enc = device.create_command_encoder(&Default::default());
    staging.flush(&mut enc);
    harness.draw_into(&mut enc, &view, &group, true, None, 1);
    queue.submit([enc.finish()]);
    let px = read_rgba(&device, &queue, &target);
    let at = ((12 * 32 + 12) * 4) as usize;
    assert_eq!(
        (&px[at..at + 4], &px[0..4]),
        (&[40, 200, 120, 255][..], &[0, 0, 0, 0][..])
    );
}
