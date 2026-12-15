//! Integration tests covering Rune's native Metal backend paired with `rune_staging::Staging`.
//!
//! Lives in `tests/` (rather than unit tests inside `src/metal/`) because `rune-staging` depends
//! on `rune-gpu`, while `rune-gpu` takes `rune-staging` only as a `dev-dependency`.

#![cfg(all(
    target_vendor = "apple",
    feature = "metal-backend",
    feature = "metal-wgsl-compiler"
))]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_gpu::metal::bench;
use wgpu::TextureUsages as U;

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

fn make_2d(
    device: &wgpu::Device,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
    usage: U,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("metal staging test"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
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

fn read_rgba(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture) -> Vec<u8> {
    let (w, h) = (tex.width(), tex.height());
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(row) * u64::from(h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(h),
            },
        },
        tex.size(),
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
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

fn build_fullscreen_pipeline(
    device: &wgpu::Device,
    wgsl: &str,
    entries: &[wgpu::BindGroupLayoutEntry],
) -> (wgpu::RenderPipeline, wgpu::BindGroupLayout) {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("harness"),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries,
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("harness"),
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
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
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
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: Option<wgpu::Sampler>,
}

impl DrawHarness {
    fn load(device: &wgpu::Device) -> Self {
        let entries = [wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            count: None,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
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

    fn sample(device: &wgpu::Device) -> Self {
        let entries = [
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                count: None,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            },
        ];
        let (pipeline, layout) = build_fullscreen_pipeline(device, SAMPLE_WGSL, &entries);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        Self {
            pipeline,
            layout,
            sampler: Some(sampler),
        }
    }

    fn bind(&self, device: &wgpu::Device, tex: &wgpu::Texture) -> wgpu::BindGroup {
        let view = tex.create_view(&Default::default());
        if let Some(sampler) = &self.sampler {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            })
        } else {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                }],
            })
        }
    }

    fn draw_into(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        group: &wgpu::BindGroup,
        clear: bool,
        scissor: Option<(u32, u32, u32, u32)>,
        instances: u32,
    ) {
        let load = if clear {
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
        } else {
            wgpu::LoadOp::Load
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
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

    fn submit_read(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        tex: &wgpu::Texture,
    ) -> Vec<u8> {
        let target = make_2d(
            device,
            (tex.width(), tex.height()),
            wgpu::TextureFormat::Rgba8Unorm,
            U::RENDER_ATTACHMENT | U::COPY_SRC,
        );
        let (view, group) = (
            target.create_view(&Default::default()),
            self.bind(device, tex),
        );
        let mut enc = device.create_command_encoder(&Default::default());
        self.draw_into(&mut enc, &view, &group, true, None, 1);
        queue.submit([enc.finish()]);
        read_rgba(device, queue, &target)
    }
}

fn r8_pass(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    store: wgpu::StoreOp,
) {
    let mut enc = device.create_command_encoder(&Default::default());
    let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("r8"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load, store },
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
    fn on_done(queue: &wgpu::Queue) -> Self {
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

    let old = make_2d(
        &device,
        (64, 64),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    let grown = make_2d(
        &device,
        (64, 128),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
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
        wgpu::TextureFormat::R8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT,
    );
    assert!(bench::texture_is_shared_storage(&atlas));
    assert!(!bench::texture_is_lazy(&atlas));

    let view = atlas.create_view(&Default::default());
    let fill = wgpu::Color {
        r: 0.5,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    r8_pass(
        &device,
        &queue,
        &view,
        wgpu::LoadOp::Clear(fill),
        wgpu::StoreOp::Store,
    );

    let staging = rune_staging::Staging::new(&device, &queue);
    staging.write_texture_rect(&atlas, 8, 8, 16, 16, &vec![200u8; 16 * 16]);
    assert_eq!((staging.stats().direct, staging.stats().chunks), (1, 0));
    assert_eq!(bench::blit_encoders(&device), blits_before);

    r8_pass(
        &device,
        &queue,
        &view,
        wgpu::LoadOp::Load,
        wgpu::StoreOp::Discard,
    );
    assert!(bench::texture_has_uninit(&atlas));
    r8_pass(
        &device,
        &queue,
        &view,
        wgpu::LoadOp::Load,
        wgpu::StoreOp::Store,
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

    let tex = make_2d(
        &device,
        (w, h),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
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
    let layout = wgpu::TexelCopyBufferLayout {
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
    assert_eq!(harness.submit_read(&device, &queue, &tex), pattern);
    assert_eq!(
        (
            bench::blit_encoders(&device),
            bench::texture_zero_count(&tex)
        ),
        (blits_before, 0)
    );

    let blits_staging = bench::blit_encoders(&device);
    let tex2 = make_2d(
        &device,
        (64, 64),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    bench::pollute_subresource(&tex2, 0, 0, 0xCD);
    let staging = rune_staging::Staging::new(&device, &queue);
    let solid = fill_rgba(64, 64, [42, 180, 99, 255]);
    staging.write_texture_rows(&tex2, 0, &solid);
    assert_eq!(
        (staging.stats().direct, bench::texture_zero_count(&tex2)),
        (1, 0)
    );
    assert_eq!(bench::blit_encoders(&device), blits_staging);
    assert_eq!(harness.submit_read(&device, &queue, &tex2), solid);
    assert_eq!(bench::blit_encoders(&device), blits_staging);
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
    let tex = make_2d(
        &device,
        (w, h),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    bench::pollute_subresource(&tex, 0, 0, 0xCD);
    let write_rect = |t: &wgpu::Texture, x, y, rw, rh, data: &[u8]| {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: t,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(rw * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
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

    let pixels = harness.submit_read(&device, &queue, &tex);
    assert_eq!(bench::blit_encoders(&device), blits_before);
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
    let tex2 = make_2d(
        &device,
        (w, h),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    bench::pollute_subresource(&tex2, 0, 0, 0xCD);
    let staging = rune_staging::Staging::new(&device, &queue);
    staging.write_texture_rect(&tex2, 10, 10, 100, 100, &patch_a);
    assert_eq!(
        (staging.stats().direct, bench::texture_zero_count(&tex2)),
        (1, 1)
    );
    assert_eq!(bench::blit_encoders(&device), blits_rect);
    let pixels2 = harness.submit_read(&device, &queue, &tex2);
    assert_eq!(bench::blit_encoders(&device), blits_rect);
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

    let shared_tex = make_2d(
        &device,
        (64, 64),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    assert!(bench::texture_is_shared_storage(&shared_tex));
    queue.submit([]);
    assert_eq!(bench::last_submission_serial(&device), 0);

    for usage in [
        U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT,
        U::TEXTURE_BINDING | U::COPY_DST | U::STORAGE_BINDING,
        U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC,
    ] {
        let priv_tex = make_2d(&device, (16, 16), wgpu::TextureFormat::Rgba8Unorm, usage);
        assert!(bench::texture_is_private_storage(&priv_tex));
    }

    let harness = DrawHarness::sample(&device);
    let target = make_2d(
        &device,
        (64, 64),
        wgpu::TextureFormat::Rgba8Unorm,
        U::RENDER_ATTACHMENT | U::COPY_SRC,
    );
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

    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let bufs_before = bench::buffers_created(&device);
    let layout = wgpu::TexelCopyBufferLayout {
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
    let tex = make_2d(
        &device,
        (32, 32),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    let group = harness.bind(&device, &tex);
    let target1 = make_2d(
        &device,
        (32, 32),
        wgpu::TextureFormat::Rgba8Unorm,
        U::RENDER_ATTACHMENT | U::COPY_SRC,
    );
    let target2 = make_2d(
        &device,
        (32, 32),
        wgpu::TextureFormat::Rgba8Unorm,
        U::RENDER_ATTACHMENT | U::COPY_SRC,
    );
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
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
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
    let layout = wgpu::TexelCopyBufferLayout {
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
    let tex = make_2d(
        &device,
        (128, 128),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    let group = harness.bind(&device, &tex);
    let target = make_2d(
        &device,
        (TARGET_W, TARGET_H),
        wgpu::TextureFormat::Rgba8Unorm,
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
    let tex = make_2d(
        &device,
        (32, 32),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    let group = harness.bind(&device, &tex);
    let target = make_2d(
        &device,
        (32, 32),
        wgpu::TextureFormat::Rgba8Unorm,
        U::RENDER_ATTACHMENT | U::COPY_SRC,
    );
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
                let layout = wgpu::TexelCopyBufferLayout {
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
        device.poll(wgpu::PollType::Poll).unwrap();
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

    let sampled = make_2d(
        &device,
        (32, 32),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING | U::COPY_DST,
    );
    assert!(
        bench::texture_is_private_storage(&sampled) && !bench::texture_has_uses_tracker(&sampled)
    );
    let dummy = make_2d(
        &device,
        (1, 1),
        wgpu::TextureFormat::Rgba8Unorm,
        U::TEXTURE_BINDING,
    );
    assert!(bench::texture_is_private_storage(&dummy));

    let harness = DrawHarness::sample(&device);
    let target = make_2d(
        &device,
        (32, 32),
        wgpu::TextureFormat::Rgba8Unorm,
        U::RENDER_ATTACHMENT | U::COPY_SRC,
    );
    let view = target.create_view(&Default::default());
    let group = harness.bind(&device, &sampled);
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
    let pixels = read_rgba(&device, &queue, &target);
    let at = ((12 * 32 + 12) * 4) as usize;
    assert_eq!(&pixels[at..at + 4], &[40, 200, 120, 255]);
    assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
}
