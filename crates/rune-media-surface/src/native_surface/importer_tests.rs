use super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw};
use super::*;

fn bgra_frame(width: u32, height: u32, bgra: [u8; 4]) -> ByteFrame {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        pixels.extend_from_slice(&bgra);
    }
    ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [pixels, Vec::new()],
    }
}

/// Samples a single `Bgra8Unorm` texture in a custom pipeline and reads back the center pixel.
fn sample_bgra(gpu: &Gpu, texture: &rune_gpu::Texture, format: rune_gpu::TextureFormat) -> [u8; 4] {
    // Vulkan and DX12 keep runtime WGSL compilation behind a lazy OnceLock hook; nextest runs each
    // test in its own process, so register it before compiling inline test shaders.
    crate::register_wgsl_compiler();
    let shader = gpu.device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("sample-bgra-test"),
        source: rune_gpu::ShaderSource::Wgsl(
            r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(pos[i], 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    return textureSample(tex, samp, vec2(0.5, 0.5));
}
"#
            .into(),
        ),
    });
    let bgl = gpu.device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("sample-bgra-test"),
        entries: &[
            rune_gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            rune_gpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let layout = gpu.device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("sample-bgra-test"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = gpu.device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some("sample-bgra-test"),
        layout: Some(&layout),
        vertex: rune_gpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(rune_gpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: None,
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let view = texture.create_view(&Default::default());
    let sampler = gpu.device.create_sampler(&Default::default());
    let bind = gpu.device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("sample-bgra-test"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&view) },
            rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&sampler) },
        ],
    });
    let target = Offscreen::new(&gpu.device, 4, 4);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("sample-bgra-test"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }
    target.copy(&mut encoder);
    gpu.queue.submit([encoder.finish()]);
    let px = target.read(&gpu.device);
    [px[0], px[1], px[2], px[3]]
}

#[test]
fn surface_importer_imports_bgra_and_nv12_and_caches_by_frame() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();

    assert!(importer.import(&gpu.queue, &surface).unwrap().is_none(), "empty surface returns Ok(None)");

    // BGRA: B=40, G=120, R=220, A=255.
    surface.push_bytes(bgra_frame(8, 6, [40, 120, 220, 255]), 7).unwrap();
    let first = importer.import(&gpu.queue, &surface).unwrap().expect("BGRA frame imported");
    assert_eq!(first.format(), Format::Bgra);
    assert_eq!(first.size(), [8, 6]);
    assert_eq!(first.upright_size(), [8, 6]);
    assert_eq!(first.color(), ColorInfo::default());
    assert_eq!(first.orient(), Orient::UP);
    assert!(!first.mirrored());
    assert_eq!(first.frame_id(), 7);
    assert_eq!(first.revision(), surface.revision());
    assert_eq!(first.planes().len(), 1);
    assert_eq!(first.texture(), &first.planes()[0]);
    assert!(first.chroma().is_none());
    assert_eq!(first.texture().format(), rune_gpu::TextureFormat::Bgra8Unorm);

    // Sampling the imported texture in a custom pipeline yields the pushed colour
    // (Offscreen uses Rgba8UnormSrgb, so linear values from Bgra8Unorm are sRGB-encoded on write).
    let sampled = sample_bgra(&gpu, first.texture(), OFFSCREEN_FORMAT);
    assert!(sampled[0] > sampled[1] && sampled[1] > sampled[2] && sampled[3] == 255, "unexpected BGRA sample: {sampled:?}");

    // Unchanged frame hits the cache (identical rune_gpu::Texture handle).
    let cached = importer.import(&gpu.queue, &surface).unwrap().expect("cached BGRA");
    assert_eq!(cached.texture(), first.texture());
    assert_eq!(cached.revision(), first.revision());

    // Toggling mirror bumps revision without re-uploading the underlying texture.
    surface.set_mirrored(true);
    let mirrored = importer.import(&gpu.queue, &surface).unwrap().expect("mirrored BGRA");
    assert_eq!(mirrored.texture(), first.texture(), "mirror toggle must reuse cached texture");
    assert!(mirrored.mirrored());
    assert!(mirrored.revision() > first.revision());

    // Pushing an NV12 frame replaces the cached texture with 2 planes (R8Unorm + Rg8Unorm).
    surface.push_bytes_oriented(synthetic(16, 10, 1), 8, Orient([0, 1, -1, 0])).unwrap();
    let nv12 = importer.import(&gpu.queue, &surface).unwrap().expect("NV12 frame imported");
    assert_ne!(nv12.texture(), first.texture());
    assert_eq!(nv12.format(), Format::Nv12Video);
    assert_eq!(nv12.size(), [16, 10]);
    assert_eq!(nv12.upright_size(), [10, 16], "90-degree orientation swaps upright dimensions");
    assert_eq!(nv12.orient(), Orient([0, 1, -1, 0]));
    assert_eq!(nv12.color(), ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb });
    assert_eq!(nv12.frame_id(), 8);
    assert_eq!(nv12.planes().len(), 2);
    assert_eq!(nv12.texture().format(), rune_gpu::TextureFormat::R8Unorm);
    assert_eq!(nv12.texture().size().width, 16);
    assert_eq!(nv12.texture().size().height, 10);
    let chroma = nv12.chroma().expect("NV12 must expose chroma plane");
    assert_eq!(chroma.format(), rune_gpu::TextureFormat::Rg8Unorm);
    assert_eq!(chroma.size().width, 8);
    assert_eq!(chroma.size().height, 5);

    // Clearing evicts the cached entry and returns Ok(None).
    surface.clear();
    assert!(importer.import(&gpu.queue, &surface).unwrap().is_none());
    assert_eq!(importer.cached_len(), 0);
}

#[test]
fn surface_importer_evicts_unused_surfaces_after_submitted_frame() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    surface.push_bytes(bgra_frame(4, 4, [10, 20, 30, 255]), 1).unwrap();

    // Frame 0: import and submit -> entry stays cached for Frame 1.
    let a = importer.import(&gpu.queue, &surface).unwrap().unwrap();
    assert_eq!(importer.cached_len(), 1);
    importer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));

    // Frame 1: import again -> cache hit.
    let b = importer.import(&gpu.queue, &surface).unwrap().unwrap();
    assert_eq!(a.texture(), b.texture(), "must stay cached across consecutive frames");
    importer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));

    // Frame 2: compositor stops sampling `surface`, submits frame.
    importer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));

    // Frame 3: prune_stale evicts the unsampled surface.
    importer.prune_stale();
    assert_eq!(importer.cached_len(), 0, "unused surface must be evicted after an unsampled frame");
}

#[test]
fn surface_renderer_shares_cache_between_prepare_and_surface_texture() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let drawn = NativeSurface::new();
    let comp_only = NativeSurface::new();
    drawn.push_bytes(bgra_frame(8, 8, [0, 0, 255, 255]), 1).unwrap();
    comp_only.push_bytes(bgra_frame(8, 8, [0, 255, 0, 255]), 2).unwrap();

    // Frame 0: `drawn` goes through prepare(); `comp_only` goes through surface_texture().
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&drawn, [0.0, 0.0, 8.0, 8.0])], (8, 8));
    let drawn_from_comp = renderer.surface_texture(&gpu.queue, &drawn).unwrap().unwrap();
    let comp_first = renderer.surface_texture(&gpu.queue, &comp_only).unwrap().unwrap();
    assert_eq!(renderer.cached_import_count(), 2);
    renderer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));

    // Frame 1: prepare() with ONLY `drawn` must NOT evict `comp_only` before compositor runs!
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&drawn, [0.0, 0.0, 8.0, 8.0])], (8, 8));
    let drawn_again = renderer.surface_texture(&gpu.queue, &drawn).unwrap().unwrap();
    let comp_second = renderer.surface_texture(&gpu.queue, &comp_only).unwrap().unwrap();
    assert_eq!(drawn_from_comp.texture(), drawn_again.texture(), "shared cache hit for drawn surface");
    assert_eq!(comp_first.texture(), comp_second.texture(), "compositor-only surface survives prepare()");
    renderer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));

    // Frame 2: compositor stops sampling `comp_only`; submit advances gen.
    renderer.prepare(&gpu.device, &gpu.queue, &[], (8, 8));
    renderer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));

    // Frame 3: prepare() now evicts both the removed draw and the unsampled compositor surface.
    renderer.prepare(&gpu.device, &gpu.queue, &[], (8, 8));
    assert_eq!(renderer.cached_import_count(), 0);
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn surface_importer_imports_macos_iosurface_pixel_buffer_zero_copy() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    let buffer = macos::PixelBuffer::from_bytes(&bgra_frame(8, 8, [32, 160, 240, 255])).unwrap();
    surface.push(buffer, 11).unwrap();

    let imported = importer.import(&gpu.queue, &surface).unwrap().expect("IOSurface imported");
    assert_eq!(imported.format(), Format::Bgra);
    assert_eq!(imported.frame_id(), 11);
    assert_eq!(imported.planes().len(), 1);
    assert_eq!(importer.live_planes(), 1);

    let sampled = sample_bgra(&gpu, imported.texture(), OFFSCREEN_FORMAT);
    assert!(sampled[0] > sampled[1] && sampled[1] > sampled[2] && sampled[3] == 255, "unexpected IOSurface sample: {sampled:?}");

    drop(imported);
    surface.clear();
    assert!(importer.import(&gpu.queue, &surface).unwrap().is_none());
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
    assert_eq!(importer.live_planes(), 0, "CVMetalTexture ownership leaked");
}

#[cfg(target_os = "windows")]
#[test]
fn surface_importer_imports_windows_shared_texture_and_signals_fence() {
    use rune_gpu::win_com::{
        D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
        D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_STATE_COMMON,
        D3D12_TEXTURE_LAYOUT_UNKNOWN, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC, ID3D12Fence,
        ID3D12Resource, wide_nul,
    };
    use rune_win32::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};

    let Some(gpu) = Gpu::headless_wgpu() else { return };
    #[allow(unsafe_code)]
    // SAFETY: borrows the live DX12 device to create a shared texture and shared fence for this test.
    let (tex_name, _tex_res, tex_handle, fence_name, fence, fence_handle) = unsafe {
        let raw = gpu.device.try_raw_d3d12_device().expect("DX12 backend");
        let pid = std::process::id();
        let tex_name = format!("Local\\rune-importer-test-tex-{pid}");
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 16,
            Height: 16,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
        };
        let mut resource: Option<ID3D12Resource> = None;
        raw.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_SHARED, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource)
            .expect("shared texture");
        let resource = resource.expect("resource");
        let tex_handle = raw.CreateSharedHandle(&resource, None, GENERIC_ALL, Some(wide_nul(&tex_name).as_ptr())).expect("tex handle");

        let fence_name = format!("Local\\rune-importer-test-fence-{pid}");
        let fence: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_SHARED).expect("shared fence");
        let fence_handle = raw.CreateSharedHandle(&fence, None, GENERIC_ALL, Some(wide_nul(&fence_name).as_ptr())).expect("fence handle");
        (tex_name, resource, tex_handle, fence_name, fence, fence_handle)
    };
    struct CloseOnDrop(HANDLE);
    impl Drop for CloseOnDrop {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid NT handle created by `CreateSharedHandle` and owned uniquely here.
            unsafe { CloseHandle(self.0) };
        }
    }
    let _guards = (CloseOnDrop(tex_handle), CloseOnDrop(fence_handle));

    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    surface
        .push_shared(windows::SharedTexture::named(&tex_name, 16, 16).release_fence(&fence_name, 5), 5)
        .unwrap();

    let imported = importer.import(&gpu.queue, &surface).unwrap().expect("shared texture imported");
    assert_eq!(imported.format(), Format::Bgra);
    assert_eq!(imported.size(), [16, 16]);
    assert_eq!(imported.frame_id(), 5);
    assert_eq!(imported.planes().len(), 1);
    importer.submit(&gpu.queue, gpu.device.create_command_encoder(&Default::default()));
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
    #[allow(unsafe_code)]
    // SAFETY: plain read of the completed fence value on the live shared D3D12 fence.
    let completed = unsafe { fence.GetCompletedValue() };
    assert!(completed >= 5, "release fence should reach 5, got {completed}");

    drop(imported);
    surface.clear();
    assert!(importer.import(&gpu.queue, &surface).unwrap().is_none());
    let win = importer.windows_importer().expect("windows importer");
    assert!(win.cached_texture_names().is_empty(), "cleared surface must prune shared handles");
    assert!(win.copy_pool_counts().is_empty(), "cleared surface must prune copy ring");
}

fn rgba16f_frame(width: u32, height: u32, rgba: [u16; 4], transfer: Transfer) -> ByteFrame {
    let mut pixels = Vec::with_capacity((width * height * 8) as usize);
    for _ in 0..(width * height) {
        for ch in rgba {
            pixels.extend_from_slice(&ch.to_le_bytes());
        }
    }
    ByteFrame {
        width,
        height,
        format: Format::Rgba16Float,
        color: ColorInfo { matrix: Matrix::Bt709, transfer, gamut: ColorGamut::Srgb },
        planes: [pixels, Vec::new()],
    }
}

/// Samples a single filterable float/unorm texture with a linear sampler into an `Rgba16Float`
/// target without clamping, returning `[r, g, b, a]` at pixel `(0, 0)`.
pub(super) fn sample_rgba16f(gpu: &Gpu, texture: &rune_gpu::Texture) -> [f32; 4] {
    sample_rgba16f_on(&gpu.device, &gpu.queue, texture)
}

/// Device/queue variant of [`sample_rgba16f`] for tests requesting optional `rune_gpu::Features`.
pub(super) fn sample_rgba16f_on(device: &rune_gpu::Device, queue: &rune_gpu::Queue, texture: &rune_gpu::Texture) -> [f32; 4] {
    crate::register_wgsl_compiler();
    let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("sample-rgba16f-test"),
        source: rune_gpu::ShaderSource::Wgsl(
            r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(pos[i], 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    return textureSample(tex, samp, vec2(0.5, 0.5));
}
"#
            .into(),
        ),
    });
    let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("sample-rgba16f-test"),
        entries: &[
            rune_gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            rune_gpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("sample-rgba16f-test"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some("sample-rgba16f-test"),
        layout: Some(&layout),
        vertex: rune_gpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(rune_gpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(rune_gpu::ColorTargetState {
                format: rune_gpu::TextureFormat::Rgba16Float,
                blend: None,
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let view = texture.create_view(&Default::default());
    let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
        mag_filter: rune_gpu::FilterMode::Linear,
        min_filter: rune_gpu::FilterMode::Linear,
        ..Default::default()
    });
    let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("sample-rgba16f-test"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&view) },
            rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&sampler) },
        ],
    });
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("sample-rgba16f-target"),
        size: rune_gpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba16Float,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let padded_row = (4u32 * 8).div_ceil(256) * 256;
    let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("sample-rgba16f-readback"),
        size: (padded_row * 4) as u64,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("sample-rgba16f-test"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: rune_gpu::Origin3d::ZERO,
            aspect: rune_gpu::TextureAspect::All,
        },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(4) },
        },
        rune_gpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let out = {
        let data = slice.get_mapped_range().expect("mapped range");
        super::transfer_tests::pixel_f16(&data, 4, 0, 0)
    };
    readback.unmap();
    out
}

#[test]
fn rgba16float_byte_frame_validation_and_linear_transfer() {
    assert_eq!(Format::Bgra.packed_bpp(), Some(4));
    assert_eq!(Format::Rgba16Float.packed_bpp(), Some(8));
    assert_eq!(Format::Nv12Video.packed_bpp(), None);
    assert_eq!(Format::Nv12Full.packed_bpp(), None);

    // Transfer::Linear is an exact unclamped identity (preserves HDR > 1.0 and extended negative values).
    for x in [-65504.0f32, -0.25, -0.0, 0.0, 0.25, 0.5, 1.0, 4.0, 65504.0] {
        assert_eq!(linear(x, Transfer::Linear).to_bits(), x.to_bits(), "linear({x})");
    }

    // Odd dimensions are valid for single-plane Rgba16Float (3 * 5 * 8 = 120 bytes).
    let surface = NativeSurface::new();
    surface.push_bytes(rgba16f_frame(3, 5, [0x4400, 0x3800, 0xb400, 0x3c00], Transfer::Linear), 1).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!(latest.size, [3, 5]);
    assert_eq!(latest.format, Format::Rgba16Float);
    assert_eq!(latest.color.transfer, Transfer::Linear);

    // Wrong plane 0 length or non-empty plane 1 is rejected.
    for bad_len in [0usize, 3 * 5 * 4, 3 * 5 * 8 - 1, 3 * 5 * 8 + 1] {
        let bad = ByteFrame {
            width: 3,
            height: 5,
            format: Format::Rgba16Float,
            color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::Srgb },
            planes: [vec![0u8; bad_len], Vec::new()],
        };
        assert!(surface.push_bytes(bad, 2).is_err(), "expected error for plane0 len {bad_len}");
    }
    let bad_chroma = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Rgba16Float,
        color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::Srgb },
        planes: [vec![0u8; 2 * 2 * 8], vec![0u8; 2]],
    };
    assert!(surface.push_bytes(bad_chroma, 3).is_err(), "Rgba16Float must reject non-empty plane 1");
}

fn assert_rgba16float_byte_import_hdr(gpu: Gpu) {
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    // Exact IEEE 754 binary16 bits for [4.0, 0.5, -0.25, 1.0].
    let hdr_bits = [0x4400u16, 0x3800, 0xb400, 0x3c00];
    surface.push_bytes(rgba16f_frame(4, 4, hdr_bits, Transfer::Linear), 19).unwrap();

    let imported = importer.import(&gpu.queue, &surface).unwrap().expect("Rgba16Float frame imported");
    assert_eq!(imported.format(), Format::Rgba16Float);
    assert_eq!(imported.color().transfer, Transfer::Linear);
    assert_eq!(imported.size(), [4, 4]);
    assert_eq!(imported.frame_id(), 19);
    assert_eq!(imported.planes().len(), 1);
    assert!(imported.chroma().is_none());
    assert_eq!(imported.texture().format(), rune_gpu::TextureFormat::Rgba16Float);

    let sampled = sample_rgba16f(&gpu, imported.texture());
    let expected = [4.0f32, 0.5, -0.25, 1.0];
    for c in 0..4 {
        assert!(
            (sampled[c] - expected[c]).abs() < 1e-3,
            "channel {c} mismatch: got {sampled:?}, expected {expected:?}"
        );
    }
}

#[test]
fn rgba16float_byte_frame_import_preserves_hdr_values() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    assert_rgba16float_byte_import_hdr(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn rgba16float_byte_frame_import_preserves_hdr_values_on_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_rgba16float_byte_import_hdr(gpu);
}

fn p010_solid_frame(width: u32, height: u32, y_code: u16, cb_code: u16, cr_code: u16, format: Format, color: ColorInfo) -> ByteFrame {
    let n = width as usize * height as usize;
    let y_bytes = (y_code << 6).to_le_bytes();
    let cb_bytes = (cb_code << 6).to_le_bytes();
    let cr_bytes = (cr_code << 6).to_le_bytes();
    let mut y_plane = Vec::with_capacity(n * 2);
    for _ in 0..n {
        y_plane.extend_from_slice(&y_bytes);
    }
    let mut uv_plane = Vec::with_capacity(n);
    for _ in 0..(n / 4) {
        uv_plane.extend_from_slice(&cb_bytes);
        uv_plane.extend_from_slice(&cr_bytes);
    }
    ByteFrame { width, height, format, color, planes: [y_plane, uv_plane] }
}

/// Returns a headless wgpu `(device, queue)` with `TEXTURE_FORMAT_16BIT_NORM` enabled, or `None`
/// when no GPU is available or the adapter does not advertise that feature.
pub(super) fn headless_wgpu_with_16bit_norm() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        desc.backends = rune_gpu::Backends::DX12;
    }
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = rune_gpu::Instance::new(desc);
    let pick = rune_gpu::pick::pick(&instance, None, false).ok()?;
    if !pick.adapter.features().contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
        return None;
    }
    let required_features = rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM
        | (pick.adapter.features() & rune_gpu::backend::free_features(&pick.adapter));
    let adapter_limits = pick.adapter.limits();
    let required_limits = if adapter_limits.max_inter_stage_shader_variables
        < rune_gpu::Limits::default().max_inter_stage_shader_variables
        || adapter_limits.max_color_attachments < rune_gpu::Limits::default().max_color_attachments
        || adapter_limits.max_compute_workgroup_storage_size
            < rune_gpu::Limits::default().max_compute_workgroup_storage_size
    {
        rune_gpu::Limits::downlevel_defaults()
            .using_resolution(adapter_limits.clone())
            .using_alignment(adapter_limits)
    } else {
        rune_gpu::Limits::default()
            .using_resolution(adapter_limits.clone())
            .using_alignment(adapter_limits)
    };
    rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
        label: Some("rune-media-p010-test"),
        required_features,
        required_limits,
        memory_hints: rune_gpu::MemoryHints::MemoryUsage,
        ..Default::default()
    }))
    .ok()
}

#[test]
fn p010_byte_frame_validation_and_format_helpers() {
    assert_eq!(Format::P010Video.packed_bpp(), None);
    assert_eq!(Format::P010Full.packed_bpp(), None);
    assert_eq!(Format::Bgra.biplanar_bpc(), None);
    assert_eq!(Format::Rgba16Float.biplanar_bpc(), None);
    assert_eq!(Format::Nv12Video.biplanar_bpc(), Some(1));
    assert_eq!(Format::Nv12Full.biplanar_bpc(), Some(1));
    assert_eq!(Format::P010Video.biplanar_bpc(), Some(2));
    assert_eq!(Format::P010Full.biplanar_bpc(), Some(2));
    assert_eq!(Format::P010Video.plane_byte_sizes(8, 6), [96, 48]);
    assert_eq!(Format::P010Full.plane_byte_sizes(8, 6), [96, 48]);

    let bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };
    let surface = NativeSurface::new();
    for format in [Format::P010Video, Format::P010Full] {
        surface.push_bytes(p010_solid_frame(8, 6, 294, 387, 960, format, bt2020), 1).unwrap();
        let latest = surface.latest().unwrap();
        assert_eq!((latest.size, latest.format, latest.color), ([8, 6], format, bt2020));

        // Odd width or height must fail for 4:2:0 P010.
        for (w, h) in [(3u32, 4u32), (4, 3), (3, 3)] {
            let bad = ByteFrame {
                width: w,
                height: h,
                format,
                color: bt2020,
                planes: [vec![0u8; w as usize * h as usize * 2], vec![0u8; w as usize * h as usize]],
            };
            assert!(surface.push_bytes(bad, 2).is_err(), "{format:?} accepted odd {w}x{h}");
        }

        // 8-bit NV12 byte lengths or off-by-one plane sizes must be rejected.
        for (p0, p1) in [(48, 24), (95, 48), (97, 48), (96, 47), (96, 49), (96, 0)] {
            let bad = ByteFrame { width: 8, height: 6, format, color: bt2020, planes: [vec![0u8; p0], vec![0u8; p1]] };
            assert!(surface.push_bytes(bad, 3).is_err(), "{format:?} accepted planes ({p0}, {p1})");
        }
    }
}

#[test]
fn p010_byte_frame_import_errors_cleanly_without_16bit_norm_feature() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    if rune_gpu::backend::native(&gpu.device)
        || gpu.device.features().contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    {
        return;
    }
    let bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };
    let surface = NativeSurface::new();
    surface.push_bytes(p010_solid_frame(4, 4, 294, 387, 960, Format::P010Video, bt2020), 1).unwrap();
    let mut importer = SurfaceImporter::new(&gpu.device);
    let err = importer.import(&gpu.queue, &surface).unwrap_err();
    assert!(err.contains("TEXTURE_FORMAT_16BIT_NORM"), "unexpected error: {err}");
}

fn assert_p010_byte_import(device: &rune_gpu::Device, queue: &rune_gpu::Queue) {
    let mut importer = SurfaceImporter::new(device);
    let surface = NativeSurface::new();
    let bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };
    for (id, format, codes) in [
        (31u64, Format::P010Video, [294u16, 387, 960]),
        (32u64, Format::P010Full, [269u16, 369, 1023]),
    ] {
        surface.push_bytes(p010_solid_frame(8, 6, codes[0], codes[1], codes[2], format, bt2020), id).unwrap();
        let imported = importer.import(queue, &surface).unwrap().expect("P010 frame imported");
        assert_eq!(imported.format(), format);
        assert_eq!(imported.color(), bt2020);
        assert_eq!(imported.size(), [8, 6]);
        assert_eq!(imported.planes().len(), 2);
        assert_eq!(imported.texture().format(), rune_gpu::TextureFormat::R16Unorm);
        assert_eq!((imported.texture().width(), imported.texture().height()), (8, 6));
        let chroma = imported.chroma().expect("P010 chroma plane");
        assert_eq!(chroma.format(), rune_gpu::TextureFormat::Rg16Unorm);
        assert_eq!((chroma.width(), chroma.height()), (4, 3));

        let y_sample = sample_rgba16f_on(device, queue, imported.texture())[0];
        let uv_sample = sample_rgba16f_on(device, queue, chroma);
        let want_y = (codes[0] << 6) as f32 / 65_535.0;
        let want_cb = (codes[1] << 6) as f32 / 65_535.0;
        let want_cr = (codes[2] << 6) as f32 / 65_535.0;
        assert!((y_sample - want_y).abs() < 5e-4, "{format:?} Y: got {y_sample}, want {want_y}");
        assert!((uv_sample[0] - want_cb).abs() < 5e-4, "{format:?} Cb: got {}, want {want_cb}", uv_sample[0]);
        assert!((uv_sample[1] - want_cr).abs() < 5e-4, "{format:?} Cr: got {}, want {want_cr}", uv_sample[1]);
    }
}

#[test]
fn p010_byte_frame_import_preserves_10bit_planes_wgpu() {
    let Some((device, queue)) = headless_wgpu_with_16bit_norm() else { return };
    assert_p010_byte_import(&device, &queue);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn p010_byte_frame_import_preserves_10bit_planes_native_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_p010_byte_import(&gpu.device, &gpu.queue);
}

#[test]
fn copy_slot_bytes_deduplicates_single_plane_and_counts_1x1_textures() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let make = |w, h, fmt| {
        gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("copy-slot-residency-test"),
            size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: fmt,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    // Single-plane BGRA8 stored as [t0.clone(), t0]: counted once, never 2x.
    let single = make(128, 64, rune_gpu::TextureFormat::Bgra8Unorm);
    assert_eq!(pipeline::copy_slot_bytes(&[single.clone(), single]), (128 * 64 * 4, 1));
    // Valid 1x1 single-plane texture is counted (not dropped by a > 1 filter).
    let tiny = make(1, 1, rune_gpu::TextureFormat::Rgba16Float);
    assert_eq!(pipeline::copy_slot_bytes(&[tiny.clone(), tiny]), (8, 1));
    // Biplanar NV12 (distinct Y + UV planes): counts both planes.
    let y = make(128, 64, rune_gpu::TextureFormat::R8Unorm);
    let uv = make(64, 32, rune_gpu::TextureFormat::Rg8Unorm);
    assert_eq!(pipeline::copy_slot_bytes(&[y, uv]), (128 * 64 + 64 * 32 * 2, 2));
}

#[test]
fn keep_previous_import_preserves_last_good_frame_and_retries_next_frame() {
    let mut _gpu_guard = None;
    let (device, queue) = {
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = rune_gpu::Backends::NOOP;
        desc.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(desc);
        if let Ok(adapter) = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        ) && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
        {
            pair
        } else {
            let Some(gpu) = Gpu::headless_wgpu() else { return };
            let pair = (gpu.device.clone(), gpu.queue.clone());
            _gpu_guard = Some(gpu);
            pair
        }
    };
    let mut importer = SurfaceImporter::new(&device);
    let surface = NativeSurface::new();

    // 1. Initial copy failure with no cached frame records the error and caches nothing blank.
    surface.push_bytes(bgra_frame(8, 6, [0, 0, 255, 255]), 1).unwrap();
    let (frame1, _, rev1) = surface.latest_snapshot().expect("frame 1");
    let no_back = "copyExternalImageToTexture failed: no back resource".to_owned();
    let initial = importer
        .apply_keep_previous_for_draw(&surface, &frame1, rev1, no_back.clone())
        .expect("keep-previous draw fallback must not error");
    assert!(initial.is_none(), "initial failure must not fabricate a blank cached frame");
    assert_eq!(importer.cached_len(), 0);
    assert_eq!(surface.last_error().as_deref(), Some(no_back.as_str()));

    // 2. Retrying frame 1 succeeds, caches it, and clears last_error.
    let landed1 = importer.import(&queue, &surface).unwrap().expect("frame 1 imported");
    assert_eq!(landed1.frame_id(), 1);
    assert_eq!(landed1.revision(), rev1);
    assert_eq!(importer.cached_len(), 1);
    assert_eq!(surface.last_error(), None);

    // 3. Subsequent copy failure on frame 2 keeps frame 1 and its earlier revision on draw,
    //    and returns Err on direct import without evicting the cached texture.
    surface.push_bytes(bgra_frame(8, 6, [0, 255, 0, 255]), 2).unwrap();
    let (frame2, mirrored2, rev2) = surface.latest_snapshot().expect("frame 2");
    assert!(rev2 > rev1);
    let (kept_frame_id, kept_rev) = importer
        .apply_keep_previous_for_draw(&surface, &frame2, rev2, no_back.clone())
        .unwrap()
        .expect("draw fallback must keep last good cached frame");
    assert_eq!(kept_frame_id, 1, "must keep frame 1 rather than frame 2");
    assert_eq!(kept_rev, rev1, "must preserve frame 1 revision until frame 2 lands");
    assert_eq!(importer.cached_len(), 1);
    assert_eq!(surface.last_error().as_deref(), Some(no_back.as_str()));

    let direct_err = importer
        .apply_keep_previous_direct(&queue, &surface, &frame2, mirrored2, rev2, no_back.clone())
        .unwrap_err();
    assert_eq!(direct_err, no_back);
    assert_eq!(importer.cached_len(), 1, "direct keep-previous error must not evict cache");

    // 4. Next import retries frame 2 (not hitting frame 1's cache entry) and clears last_error.
    let landed2 = importer.import(&queue, &surface).unwrap().expect("frame 2 imported");
    assert_eq!(landed2.frame_id(), 2);
    assert_eq!(landed2.revision(), rev2);
    assert_eq!(surface.last_error(), None);
}
