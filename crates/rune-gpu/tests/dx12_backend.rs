//! Real Windows DX12 / WARP integration tests for the direct static `rune_gpu::dx12` backend.
//!
//! Run on Windows with:
//! `cargo test -p rune-gpu --features direct-dx12 --test dx12_backend`

#![cfg(all(target_os = "windows", not(feature = "test-gpu-noop")))]

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use rune_gpu::dx12::types::{
    AddressMode, BindGroupLayoutEntry, BindingType, BlendComponent, BlendFactor, BlendOperation,
    BlendState, BufferBindingType, BufferDescriptor, BufferUsages, Color, ColorTargetState,
    ColorWrites, CommandEncoderDescriptor, DeviceDescriptor, Extent3d, FilterMode, FrontFace,
    InstanceFlags, LoadOp, MapMode, MipmapFilterMode, MultisampleState, Operations, Origin3d,
    PollType, PolygonMode, PowerPreference, PresentMode, PrimitiveState, PrimitiveTopology,
    RequestAdapterOptions, SamplerBindingType, SamplerDescriptor, ShaderStages, StoreOp,
    TexelCopyBufferLayout, TextureDescriptor, TextureDimension, TextureFormat, TextureSampleType,
    TextureUsages, TextureViewDescriptor, TextureViewDimension, VertexAttribute,
    VertexBufferLayout, VertexFormat, VertexStepMode,
};
use rune_gpu::dx12::types::SurfaceColorSpace;
use rune_gpu::dx12::{
    Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindingResource, Dx12Device,
    Dx12FragmentState, Dx12Instance, Dx12PipelineLayoutDescriptor, Dx12Queue,
    Dx12RenderPassColorAttachment, Dx12RenderPassDescriptor, Dx12RenderPipelineDescriptor,
    Dx12VertexState, ensure_factory_has_adapter_luid, map_surface_color_space,
    supports_d3d12_placed_suballocation, swapchain_flags,
};
use rune_win32::Win32::Foundation::LUID;
use rune_gpu::win_com::{
    D3D12_RESOURCE_HEAP_TIER_1, D3D12_RESOURCE_HEAP_TIER_2, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_PRESENT, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
};

fn render_file(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune-render-core").join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"))
        .replace("\r\n", "\n")
}

fn assemble_uber_wgsl() -> (String, String, String) {
    let clip = render_file("src/shaders/clip.wgsl");
    let shader = render_file("src/shaders/shader.wgsl");
    let outline = render_file("src/shaders/outline.wgsl");
    let variant_rs = render_file("src/variant.rs");
    let classic = format!("{clip}\n{shader}");
    let glyph_anchor = "        if i.uv.z > 0.0 || rotated {";
    let outline_branch = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";
    let windfoil = format!("{clip}\n{}\n{outline}", shader.replacen(glyph_anchor, outline_branch, 1));
    let dual_entry = variant_rs
        .split_once("pub const DUAL_ENTRY: &str = r#\"")
        .and_then(|(_, r)| r.split_once("\"#"))
        .expect("DUAL_ENTRY in variant.rs")
        .0;
    let dual_body = windfoil
        .replacen(
            "@fragment\nfn fs(i: Out) -> @location(0) vec4<f32> {",
            "fn fs_premul(i: Out) -> vec4<f32> {",
            1,
        )
        .replacen("const OUTLINE_SUBPIXEL: bool = false;", "const OUTLINE_SUBPIXEL: bool = true;", 1);
    let dual = format!("enable dual_source_blending;\n{dual_body}\n{dual_entry}");
    (classic, windfoil, dual)
}

fn dxbc_path(name: &str) -> std::path::PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let core = manifest.join("../rune-render-core/shaders/dxbc").join(name);
    if core.is_file() {
        core
    } else {
        manifest.join("../rune-render-fx/shaders/dxbc").join(name)
    }
}

fn open_warp() -> (Dx12Instance, Dx12Device, Dx12Queue) {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_warp_adapter()
        .expect("select WARP adapter without waking hardware GPUs");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_backend_warp_test"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    (instance, device, queue)
}

fn windfoil_bind_entries() -> [BindGroupLayoutEntry; 8] {
    let uniform = BindingType::Buffer {
        ty: BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: None,
    };
    let spatial = BindingType::Buffer {
        ty: BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: std::num::NonZeroU64::new(12_288),
    };
    let atlas = BindingType::Texture {
        sample_type: TextureSampleType::Float { filterable: false },
        view_dimension: TextureViewDimension::D2,
        multisampled: false,
    };
    let images = BindingType::Texture {
        sample_type: TextureSampleType::Float { filterable: true },
        view_dimension: TextureViewDimension::D2,
        multisampled: false,
    };
    let outlines = BindingType::Texture {
        sample_type: TextureSampleType::Uint,
        view_dimension: TextureViewDimension::D2,
        multisampled: false,
    };
    let sampler = BindingType::Sampler(SamplerBindingType::Filtering);
    [
        BindGroupLayoutEntry { binding: 0, visibility: ShaderStages::VERTEX_FRAGMENT, ty: uniform, count: None },
        BindGroupLayoutEntry { binding: 1, visibility: ShaderStages::FRAGMENT, ty: atlas, count: None },
        BindGroupLayoutEntry { binding: 2, visibility: ShaderStages::FRAGMENT, ty: images, count: None },
        BindGroupLayoutEntry { binding: 3, visibility: ShaderStages::VERTEX_FRAGMENT, ty: uniform, count: None },
        BindGroupLayoutEntry { binding: 4, visibility: ShaderStages::FRAGMENT, ty: sampler, count: None },
        BindGroupLayoutEntry { binding: 5, visibility: ShaderStages::FRAGMENT, ty: outlines, count: None },
        BindGroupLayoutEntry { binding: 6, visibility: ShaderStages::FRAGMENT, ty: images, count: None },
        BindGroupLayoutEntry { binding: 7, visibility: ShaderStages::VERTEX_FRAGMENT, ty: spatial, count: None },
    ]
}

const UBER_VERTEX_ATTRS: [VertexAttribute; 8] = [
    VertexAttribute { format: VertexFormat::Float32x4, offset: 0, shader_location: 0 },
    VertexAttribute { format: VertexFormat::Float32x4, offset: 16, shader_location: 1 },
    VertexAttribute { format: VertexFormat::Float32x4, offset: 32, shader_location: 2 },
    VertexAttribute { format: VertexFormat::Float32x4, offset: 48, shader_location: 3 },
    VertexAttribute { format: VertexFormat::Float32x4, offset: 64, shader_location: 4 },
    VertexAttribute { format: VertexFormat::Float32x4, offset: 80, shader_location: 5 },
    VertexAttribute { format: VertexFormat::Float32x4, offset: 96, shader_location: 6 },
    VertexAttribute { format: VertexFormat::Uint32x4, offset: 112, shader_location: 7 },
];

#[test]
fn zero_device_adapter_enumeration_and_swapchain_guards() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapters = instance.enumerate_adapters();
    assert!(!adapters.is_empty(), "DXGI must list at least one adapter");
    for a in &adapters {
        assert!(!a.info().name.is_empty(), "adapter must have a DXGI description");
        ensure_factory_has_adapter_luid(instance.raw_factory(), a.luid())
            .expect("enumerated adapter LUID must validate in owning factory");
    }

    // Bogus LUID must fail cleanly before entering DXGI swapchain creation.
    let bogus = LUID { LowPart: 0xDEAD_BEEF, HighPart: 0x7FFF_1234 };
    assert!(
        ensure_factory_has_adapter_luid(instance.raw_factory(), bogus).is_err(),
        "bogus adapter LUID must be rejected before CreateSwapChain"
    );

    // ALLOW_TEARING is enabled strictly for PresentMode::Immediate.
    let imm = swapchain_flags(true, PresentMode::Immediate);
    assert_ne!(imm.0 & DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0, 0);
    assert_ne!(imm.0 & DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0, 0);

    let fifo = swapchain_flags(true, PresentMode::Fifo);
    assert_eq!(fifo.0 & DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0, 0);
    assert_ne!(fifo.0 & DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0, 0);
}

#[test]
fn device_creation_lazy_command_signatures_and_intel_uma_policy() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let warp = instance.request_warp_adapter().expect("WARP adapter");
    let (dev_a, _q_a) = warp
        .request_device(&DeviceDescriptor::default())
        .expect("WARP device A");
    let hw = instance
        .request_adapter(&RequestAdapterOptions {
            power_preference: PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        })
        .expect("default adapter");
    let (dev_b, _q_b) = hw
        .request_device(&DeviceDescriptor::default())
        .expect("hardware/default device B");

    assert_ne!(dev_a.key(), dev_b.key(), "each Dx12Device gets a unique DeviceKey");
    assert!(!dev_a.is_lost());
    assert!(!dev_b.is_lost());
    assert_eq!(dev_a.error_gen(), 0);
    assert!(
        !dev_a.command_signatures_initialized(),
        "CommandSignatures must stay lazy until first indirect draw/dispatch"
    );

    // Error scopes bump error_gen and deliver cleanly.
    dev_a.push_error_scope(rune_gpu::dx12::types::ErrorFilter::Validation);
    dev_a.record_error(rune_gpu::dx12::types::Error::Validation {
        source: Box::new(std::io::Error::other("synthetic validation")),
        description: "synthetic validation".into(),
    });
    assert_eq!(dev_a.error_gen(), 1);
    assert!(dev_a.pop_error_scope().is_some());

    // Legacy Intel UMA safety policy checks.
    assert!(!supports_d3d12_placed_suballocation(
        0x8086,
        0x9A49,
        true,
        D3D12_RESOURCE_HEAP_TIER_2,
        Some([32, 0, 101, 7095]),
        "Intel(R) Iris(R) Xe Graphics",
    ));
    assert!(!supports_d3d12_placed_suballocation(
        0x8086,
        0x64A0,
        true,
        D3D12_RESOURCE_HEAP_TIER_1,
        Some([32, 0, 101, 6078]),
        "Intel(R) Arc(TM) 140V GPU",
    ));
    assert!(!supports_d3d12_placed_suballocation(
        0x8086,
        0x64A0,
        true,
        D3D12_RESOURCE_HEAP_TIER_2,
        Some([30, 0, 101, 1340]),
        "Intel(R) Arc(TM) 140V GPU",
    ));
    assert!(supports_d3d12_placed_suballocation(
        0x10DE,
        0x2420,
        false,
        D3D12_RESOURCE_HEAP_TIER_2,
        Some([32, 0, 16, 2147]),
        "NVIDIA GeForce RTX 3080 Ti Laptop GPU",
    ));
    assert!(supports_d3d12_placed_suballocation(
        0x8086,
        0x64A0,
        true,
        D3D12_RESOURCE_HEAP_TIER_2,
        Some([32, 0, 101, 6078]),
        "Intel(R) Arc(TM) 140V GPU",
    ));
}

#[test]
fn persistent_upload_texture_write_subrect_copy_and_exact_rgba_readback() {
    let (_instance, device, queue) = open_warp();
    let w = 64u32;
    let h = 64u32;
    let row_bytes = w * 4; // 256-byte aligned!
    let total_bytes = (row_bytes * h) as usize;

    let mut expected = vec![0u8; total_bytes];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            expected[off] = (x * 4) as u8;
            expected[off + 1] = (y * 4) as u8;
            expected[off + 2] = ((x ^ y) * 3) as u8;
            expected[off + 3] = 255;
        }
    }

    let tex = device
        .create_texture(&TextureDescriptor {
            label: Some("upload_src_tex"),
            size: Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC | TextureUsages::TEXTURE_BINDING,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create src texture");

    queue
        .write_texture(
            &tex,
            0,
            Origin3d::ZERO,
            &expected,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(h) },
            Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        )
        .expect("write_texture");

    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("readback_buf"),
            size: total_bytes as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback buffer");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("readback_enc") })
        .expect("create encoder");
    enc.copy_texture_to_buffer(
        &tex,
        0,
        Origin3d::ZERO,
        &readback,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(h) },
        Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    )
    .expect("copy_texture_to_buffer");
    let cmd = enc.finish().expect("finish encoder");
    queue.submit([cmd]).expect("submit");

    let mapped_ok = Arc::new(AtomicBool::new(false));
    let mapped_flag = Arc::clone(&mapped_ok);
    readback.map_async(MapMode::Read, 0..total_bytes as u64, move |res| {
        assert!(res.is_ok(), "readback map_async must succeed");
        mapped_flag.store(true, Ordering::Release);
    });
    device
        .poll(PollType::wait_indefinitely())
        .expect("poll wait");
    assert!(mapped_ok.load(Ordering::Acquire), "map_async callback must fire");

    {
        let view = readback
            .get_mapped_range(0..total_bytes as u64)
            .expect("get_mapped_range");
        assert_eq!(&*view, expected.as_slice(), "readback RGBA bytes must match bit-for-bit");
    }
    readback.unmap().expect("unmap");

    // Verify `set_next_copy_subrects` copies ONLY the staged subrectangles.
    let dst_tex = device
        .create_texture(&TextureDescriptor {
            label: Some("subrect_dst_tex"),
            size: Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create dst texture");
    let zeros = vec![0u8; total_bytes];
    queue
        .write_texture(
            &dst_tex,
            0,
            Origin3d::ZERO,
            &zeros,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(h) },
            Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        )
        .expect("zero dst_tex");
    dst_tex.set_next_copy_subrects(&[[8, 8, 16, 16]]);

    let mut enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("subrect_enc") })
        .expect("create encoder 2");
    enc2.copy_texture_to_texture(
        &tex,
        0,
        Origin3d::ZERO,
        &dst_tex,
        0,
        Origin3d::ZERO,
        Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    )
    .expect("copy_texture_to_texture");
    enc2.copy_texture_to_buffer(
        &dst_tex,
        0,
        Origin3d::ZERO,
        &readback,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(h) },
        Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    )
    .expect("copy dst_tex to readback");
    queue.submit([enc2.finish().expect("finish 2")]).expect("submit 2");
    device.poll(PollType::wait_indefinitely()).expect("poll 2");

    // Verify persistent upload slab reuse: 2 uploads fit into 1 persistently mapped 2 MiB slab!
    let ring_stats = device.upload_ring_stats();
    assert_eq!(ring_stats.total_map_calls, 1, "upload ring must map 2 MiB slab once and recycle");

    readback.map_async(MapMode::Read, 0..total_bytes as u64, |r| assert!(r.is_ok()));
    device.poll(PollType::Poll).expect("poll immediate");
    {
        let view = readback
            .get_mapped_range(0..total_bytes as u64)
            .expect("get_mapped_range 2");
        // Inside [8..24, 8..24) must equal `expected`; outside must stay zero!
        let inside_off = ((12 * w + 12) * 4) as usize;
        assert_eq!(&view[inside_off..inside_off + 4], &expected[inside_off..inside_off + 4]);
        assert_eq!(&view[0..4], &[0, 0, 0, 0]);
    }
    readback.unmap().expect("unmap");
}

#[test]
fn real_precompiled_dxbc_root_signature_pso_and_render_pass() {
    let (_instance, device, queue) = open_warp();

    // 1. Verify Windfoil uber & pinned `.dxbc` shaders + dual-source blend compile on real D3D12
    //    using our deterministic Root Signature ABI (zero shader compiler DLL loaded!).
    let uber_bgl = device.create_bind_group_layout(Some("windfoil"), &windfoil_bind_entries());
    let uber_pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("windfoil_pl"),
            bind_group_layouts: &[Some(&uber_bgl)],
            immediate_size: 0,
        })
        .expect("create uber root signature");

    let (classic_wgsl, windfoil_wgsl, dual_wgsl) = assemble_uber_wgsl();
    let pin = |base: &str, kind: u32| {
        base.replacen("const PINNED_KIND: f32 = -1.0;", &format!("const PINNED_KIND: f32 = {kind}.0;"), 1)
    };
    // Flat-core shaders resolve immediately; full uber archive stays unloaded until registered.
    let rect_fast_wgsl = render_file("src/shaders/rect_fast.wgsl");
    assert!(rune_gpu::lookup_builtin_dxbc(&rect_fast_wgsl, "vs").is_some(), "rect_fast:vs in flat core");
    assert!(rune_gpu::lookup_builtin_dxbc(&rect_fast_wgsl, "fs").is_some(), "rect_fast:fs in flat core");
    assert!(rune_gpu::lookup_builtin_dxbc(&windfoil_wgsl, "fs").is_none(), "uber:fs stays lazy before register_uber_shader_library");
    rune_gpu::register_uber_shader_library();

    let uber_vs_bytes = rune_gpu::lookup_builtin_dxbc(&windfoil_wgsl, "vs").expect("lookup uber.vs in uber_dx12.dxbc");
    let uber_vs = device
        .create_shader_dxbc(Some("uber.vs"), uber_vs_bytes)
        .expect("load uber.vs from uber_dx12.dxbc");

    let vertex_layout = VertexBufferLayout {
        array_stride: 128,
        step_mode: VertexStepMode::Instance,
        attributes: &UBER_VERTEX_ATTRS,
    };

    let pin_k0 = pin(&classic_wgsl, 0);
    let pin_k1 = pin(&classic_wgsl, 1);
    let pin_k2 = pin(&windfoil_wgsl, 2);
    let pin_k6 = pin(&windfoil_wgsl, 6);
    let pin_k2_atlas = pin(&classic_wgsl, 2);
    let pin_k7 = pin(&classic_wgsl, 7);
    let pin_k8 = pin(&classic_wgsl, 8);
    for (fs_name, wgsl_src) in [
        ("uber.fs", windfoil_wgsl.as_str()),
        ("uber.fs-k0", pin_k0.as_str()),
        ("uber.fs-k1", pin_k1.as_str()),
        ("uber.fs-k2", pin_k2.as_str()),
        ("uber.fs-k6", pin_k6.as_str()),
        ("uber.fs-k2-atlas", pin_k2_atlas.as_str()),
        ("uber.fs-k7", pin_k7.as_str()),
        ("uber.fs-k8", pin_k8.as_str()),
    ] {
        let fs_bytes = rune_gpu::lookup_builtin_dxbc(wgsl_src, "fs")
            .unwrap_or_else(|| panic!("lookup {fs_name} in uber_dx12.dxbc"));
        let fs_mod = device
            .create_shader_dxbc(Some(fs_name), &fs_bytes)
            .expect("load fs dxbc");
        let _pso = device
            .create_render_pipeline(&Dx12RenderPipelineDescriptor {
                label: Some(fs_name),
                layout: &uber_pl,
                vertex: Dx12VertexState {
                    module: &uber_vs,
                    entry_point: "vs",
                    buffers: &[Some(vertex_layout.clone())],
                    constants: &[],
                },
                primitive: PrimitiveState {
                    topology: PrimitiveTopology::TriangleStrip,
                    strip_index_format: None,
                    front_face: FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: None,
                multisample: MultisampleState::default(),
                fragment: Some(Dx12FragmentState {
                    module: &fs_mod,
                    entry_point: "fs",
                    targets: &[Some(ColorTargetState {
                        format: TextureFormat::Bgra8Unorm,
                        blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: ColorWrites::ALL,
                    })],
                    constants: &[],
                }),
            })
            .unwrap_or_else(|e| panic!("CreateGraphicsPipelineState failed for {fs_name}: {e}"));
    }

    // 2. Verify dual-source blending (`uber.vs-dual.dxbc` + `uber.fs-dual.dxbc`) across 4 concurrent
    //    threads exercising `DX12_PSO_LOCK`!
    let dual_vs_bytes = Arc::new(rune_gpu::lookup_builtin_dxbc(&dual_wgsl, "vs").expect("lookup dual vs").to_vec());
    let dual_fs_bytes = Arc::new(rune_gpu::lookup_builtin_dxbc(&dual_wgsl, "fs").expect("lookup dual fs").to_vec());
    let mut handles = Vec::new();
    for t in 0..4 {
        let dev = device.clone();
        let pl = uber_pl.clone();
        let vs_b = Arc::clone(&dual_vs_bytes);
        let fs_b = Arc::clone(&dual_fs_bytes);
        handles.push(thread::spawn(move || {
            let vs = dev.create_shader_dxbc(Some("dual.vs"), &vs_b).expect("dual vs");
            let fs = dev.create_shader_dxbc(Some("dual.fs"), &fs_b).expect("dual fs");
            let dual_blend = BlendState {
                color: BlendComponent {
                    src_factor: BlendFactor::One,
                    dst_factor: BlendFactor::OneMinusSrc1,
                    operation: BlendOperation::Add,
                },
                alpha: BlendComponent {
                    src_factor: BlendFactor::One,
                    dst_factor: BlendFactor::OneMinusSrc1Alpha,
                    operation: BlendOperation::Add,
                },
            };
            dev.create_render_pipeline(&Dx12RenderPipelineDescriptor {
                label: Some(&format!("dual_pso_{t}")),
                layout: &pl,
                vertex: Dx12VertexState {
                    module: &vs,
                    entry_point: "vs",
                    buffers: &[Some(VertexBufferLayout {
                        array_stride: 128,
                        step_mode: VertexStepMode::Instance,
                        attributes: &UBER_VERTEX_ATTRS,
                    })],
                    constants: &[],
                },
                primitive: PrimitiveState {
                    topology: PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: MultisampleState::default(),
                fragment: Some(Dx12FragmentState {
                    module: &fs,
                    entry_point: "fs",
                    targets: &[Some(ColorTargetState {
                        format: TextureFormat::Bgra8Unorm,
                        blend: Some(dual_blend),
                        write_mask: ColorWrites::ALL,
                    })],
                    constants: &[],
                }),
            })
            .expect("concurrent dual-source PSO creation must succeed")
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }

    // 3. Execute a REAL GPU draw using precompiled `alpha.vs.dxbc` + `alpha.fs.dxbc`
    //    (premultiplied -> straight alpha conversion!) and verify rendered RGBA pixels!
    let alpha_bgl = device.create_bind_group_layout(
        Some("alpha_source"),
        &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: false },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    );
    let alpha_pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("alpha_pl"),
            bind_group_layouts: &[Some(&alpha_bgl)],
            immediate_size: 0,
        })
        .expect("alpha pipeline layout");
    let alpha_vs = device
        .create_shader_dxbc(
            Some("alpha.vs"),
            &std::fs::read(dxbc_path("alpha.vs.dxbc")).expect("read alpha.vs.dxbc"),
        )
        .expect("load alpha.vs");
    let alpha_fs = device
        .create_shader_dxbc(
            Some("alpha.fs"),
            &std::fs::read(dxbc_path("alpha.fs.dxbc")).expect("read alpha.fs.dxbc"),
        )
        .expect("load alpha.fs");
    let alpha_pso = device
        .create_render_pipeline(&Dx12RenderPipelineDescriptor {
            label: Some("alpha_pso"),
            layout: &alpha_pl,
            vertex: Dx12VertexState {
                module: &alpha_vs,
                entry_point: "vs",
                buffers: &[],
                constants: &[],
            },
            primitive: PrimitiveState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(Dx12FragmentState {
                module: &alpha_fs,
                entry_point: "fs",
                targets: &[Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
                constants: &[],
            }),
        })
        .expect("create alpha PSO");
    // Drop shader modules immediately — pipeline must remain 100% self-contained!
    drop((alpha_vs, alpha_fs));

    let src_tex = device
        .create_texture(&TextureDescriptor {
            label: Some("premul_src"),
            size: Extent3d { width: 64, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("src_tex");
    // Premultiplied (64, 128, 32, 128) => alpha = 128/255, straight RGB ~= (128, 255, 64, 128)!
    let mut premul_row = vec![0u8; 256];
    for px in premul_row.chunks_exact_mut(4) {
        px.copy_from_slice(&[64, 128, 32, 128]);
    }
    queue
        .write_texture(
            &src_tex,
            0,
            Origin3d::ZERO,
            &premul_row,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) },
            Extent3d { width: 64, height: 1, depth_or_array_layers: 1 },
        )
        .expect("write premul_src");

    let src_view = src_tex
        .create_view(&TextureViewDescriptor::default())
        .expect("src_view");
    let alpha_bg = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("alpha_bg"),
            layout: &alpha_bgl,
            entries: &[Dx12BindGroupEntry {
                binding: 0,
                resource: Dx12BindingResource::TextureView(&src_view),
            }],
        })
        .expect("alpha_bg");

    let dst_rt = device
        .create_texture(&TextureDescriptor {
            label: Some("straight_rt"),
            size: Extent3d { width: 64, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("dst_rt");
    let dst_view = dst_rt
        .create_view(&TextureViewDescriptor::default())
        .expect("dst_view");
    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("alpha_readback"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("readback");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("alpha_draw") })
        .expect("encoder");
    {
        let mut pass = enc
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("alpha_pass"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &dst_view,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::TRANSPARENT),
                        store: StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
            })
            .expect("begin_render_pass");
        pass.set_pipeline(&alpha_pso);
        pass.set_bind_group(0, &alpha_bg, &[]).expect("set_bind_group");
        pass.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        &dst_rt,
        0,
        Origin3d::ZERO,
        &readback,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) },
        Extent3d { width: 64, height: 1, depth_or_array_layers: 1 },
    )
    .expect("copy_texture_to_buffer");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");

    readback.map_async(MapMode::Read, 0..256, |r| assert!(r.is_ok()));
    device.poll(PollType::Poll).expect("poll map");
    {
        let view = readback.get_mapped_range(0..256).expect("mapped range");
        // Straight alpha from premultiplied (64, 128, 32, 128) => (127..=128, 255, 63..=64, 128)
        let px = &view[0..4];
        assert!((126..=129).contains(&px[0]), "R expected ~128, got {}", px[0]);
        assert_eq!(px[1], 255, "G expected 255, got {}", px[1]);
        assert!((62..=65).contains(&px[2]), "B expected ~64, got {}", px[2]);
        assert_eq!(px[3], 128, "A expected 128, got {}", px[3]);
    }
    readback.unmap().expect("unmap");
}

#[test]
fn fence_completion_empty_encoder_skip_and_descriptor_heap_trimming() {
    let (_instance, device, queue) = open_warp();

    // Empty encoder skips opening a command list (`list.is_none()`).
    let empty_enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("empty") })
        .expect("empty encoder");
    let empty_cb = empty_enc.finish().expect("finish empty");
    let done = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::clone(&done);
    queue.submit([empty_cb]).expect("submit empty");
    queue.on_submitted_work_done(move || done_flag.store(true, Ordering::Release));
    device.poll(PollType::wait_indefinitely()).expect("poll");
    assert!(done.load(Ordering::Acquire), "on_submitted_work_done must fire");
    assert!(device.is_software(), "WARP test device must report software");
    assert!(device.has_drain_marker(), "WARP adapter must activate WriteBufferImmediate DrainTracker");

    // Direct persistently mapped alloc_upload_slice + map_buffer_on_submit round-trip.
    let mut slice = queue.alloc_upload_slice(16, 4).expect("alloc_upload_slice");
    slice.copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    assert_eq!(slice.upload_ref.size, 16);
    drop(slice);

    // Clamped 2048 sampler heap deduplicates identical descriptors.
    let sdesc = SamplerDescriptor {
        label: Some("linear"),
        address_mode_u: AddressMode::ClampToEdge,
        address_mode_v: AddressMode::ClampToEdge,
        address_mode_w: AddressMode::ClampToEdge,
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        mipmap_filter: MipmapFilterMode::Nearest,
        ..Default::default()
    };
    let samplers: Vec<_> = (0..16)
        .map(|_| device.create_sampler(&sdesc).expect("create sampler"))
        .collect();
    let stats = device.descriptor_heap_stats();
    assert_eq!(stats.sampler_capacity, 2048);
    assert_eq!(stats.sampler_unique, 1, "identical samplers must deduplicate");

    // Weak SamplerIndexBuffer cache shares one GPU buffer across bind groups and evicts on drop.
    let bgl = device.create_bind_group_layout(
        Some("samp_bgl"),
        &[BindGroupLayoutEntry { binding: 0, visibility: ShaderStages::FRAGMENT, ty: BindingType::Sampler(SamplerBindingType::Filtering), count: None }],
    );
    let bg1 = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[Dx12BindGroupEntry {
                binding: 0,
                resource: Dx12BindingResource::Sampler(&samplers[0]),
            }],
        })
        .expect("bg1");
    let bg2 = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[Dx12BindGroupEntry {
                binding: 0,
                resource: Dx12BindingResource::Sampler(&samplers[1]),
            }],
        })
        .expect("bg2");
    assert_eq!(device.descriptor_heap_stats().sampler_index_buffers, 1);
    drop((bg1, bg2));
    assert_eq!(device.descriptor_heap_stats().sampler_index_buffers, 0);
    drop(samplers);
    assert_eq!(device.descriptor_heap_stats().sampler_unique, 0);

    // Trailing empty CPU RTV descriptor heaps pop back down to the 1-heap warm floor!
    let tex = device
        .create_texture(&TextureDescriptor {
            label: Some("rtv_burst"),
            size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("rtv tex");
    let views: Vec<_> = (0..150)
        .map(|_| tex.create_view(&TextureViewDescriptor::default()).expect("rtv view"))
        .collect();
    assert!(
        device.descriptor_heap_stats().rtv_heaps >= 3,
        "150 RTVs across 64-slot chunks must allocate >= 3 CPU heaps"
    );
    drop(views);
    assert_eq!(
        device.descriptor_heap_stats().rtv_heaps,
        1,
        "trailing empty CPU heaps must pop back down to the 1-heap warm floor"
    );
}
#[test]
fn concurrent_submits_early_drop_retention_and_upload_slice_pinning() {
    let (_instance, device, queue) = open_warp();

    // 1. Retained UploadSlice prevents slab recycling while slice is alive.
    let mut pinned_slice = queue.alloc_upload_slice(64, 4).expect("alloc pinned slice");
    pinned_slice[0] = 0xAA;
    let cb_empty = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("pin_submit") })
        .expect("enc")
        .finish()
        .expect("finish");
    queue.submit([cb_empty]).expect("submit while slice pinned");
    device.poll(PollType::wait_indefinitely()).expect("poll while slice pinned");
    assert_eq!(
        device.upload_ring_stats().recycled_slabs,
        0,
        "slab with live UploadSlice must NOT be recycled"
    );
    assert_eq!(pinned_slice[0], 0xAA);
    drop(pinned_slice);
    device.poll(PollType::wait_indefinitely()).expect("poll after slice drop");
    assert!(
        device.upload_ring_stats().recycled_slabs >= 1,
        "slab must recycle once all UploadSlice leases drop"
    );

    // 2. Concurrent multi-threaded submissions serialize cleanly with zero race.
    let mut threads = Vec::new();
    for t in 0u8..4 {
        let dev = device.clone();
        let q = queue.clone();
        threads.push(thread::spawn(move || {
            let buf = dev
                .create_buffer(&BufferDescriptor {
                    label: Some("mt_dst"),
                    size: 256,
                    usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                })
                .expect("mt buf");
            let rb = dev
                .create_buffer(&BufferDescriptor {
                    label: Some("mt_rb"),
                    size: 256,
                    usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                })
                .expect("mt rb");
            let payload = vec![0x10 + t; 256];
            q.write_buffer(&buf, 0, &payload).expect("mt write_buffer");
            let mut enc = dev
                .create_command_encoder(&CommandEncoderDescriptor { label: Some("mt_enc") })
                .expect("mt enc");
            enc.copy_buffer_to_buffer(&buf, 0, &rb, 0, 256).expect("mt copy");
            // Drop `buf` immediately after submit — `RetainedResources` must keep it alive!
            let cmd = enc.finish().expect("mt finish");
            q.submit([cmd]).expect("mt submit");
            drop(buf);
            dev.poll(PollType::wait_indefinitely()).expect("mt poll");
            rb.map_async(MapMode::Read, 0..256, |r| assert!(r.is_ok()));
            dev.poll(PollType::wait_indefinitely()).expect("mt poll map");
            let view = rb.get_mapped_range(0..256).expect("mt view");
            assert_eq!(&*view, payload.as_slice());
            drop(view);
            rb.unmap().expect("mt unmap");
        }));
    }
    for th in threads {
        th.join().expect("mt thread join");
    }

    // 3. Non-zero array_layer write_texture + copy_texture_to_buffer round-trip.
    let arr_tex = device
        .create_texture(&TextureDescriptor {
            label: Some("array_tex"),
            size: Extent3d { width: 64, height: 4, depth_or_array_layers: 2 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("array_tex");
    let layer0 = vec![0x11u8; 256 * 4];
    let layer1 = vec![0x77u8; 256 * 4];
    let lay = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) };
    let ext = Extent3d { width: 64, height: 4, depth_or_array_layers: 1 };
    queue.write_texture(&arr_tex, 0, Origin3d { x: 0, y: 0, z: 0 }, &layer0, lay, ext).expect("w0");
    queue.write_texture(&arr_tex, 0, Origin3d { x: 0, y: 0, z: 1 }, &layer1, lay, ext).expect("w1");
    let rb = device
        .create_buffer(&BufferDescriptor {
            label: Some("arr_rb"),
            size: 1024,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("arr_rb");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("arr_copy") })
        .expect("enc");
    enc.copy_texture_to_buffer(&arr_tex, 0, Origin3d { x: 0, y: 0, z: 1 }, &rb, lay, ext)
        .expect("copy layer 1");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    drop(arr_tex);
    device.poll(PollType::wait_indefinitely()).expect("poll");
    rb.map_async(MapMode::Read, 0..1024, |r| assert!(r.is_ok()));
    device.poll(PollType::Poll).expect("poll map");
    let view = rb.get_mapped_range(0..1024).expect("view");
    assert_eq!(&*view, layer1.as_slice());
    drop(view);
    rb.unmap().expect("unmap");
}

#[test]
fn mapped_range_exclusivity_present_barrier_and_color_space_guards() {
    let (_instance, device, queue) = open_warp();

    // 1. Mapped range exclusivity & unmap rejection while views are live.
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("excl_upload"),
            size: 128,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
        .expect("excl_upload");
    assert!(queue.write_buffer(&buf, 0, &[1, 2, 3, 4]).is_err(), "write_buffer while mapped must fail");
    let r1 = buf.get_mapped_range(0..64).expect("r1");
    let r2 = buf.get_mapped_range(0..64).expect("overlapping read r2 allowed");
    assert!(buf.get_mapped_range_mut(32..96).is_err(), "overlapping mut view must fail");
    let mut w_disjoint = buf.get_mapped_range_mut(64..128).expect("disjoint mut view allowed");
    w_disjoint[0] = 42;
    assert!(buf.get_mapped_range_mut(64..96).is_err(), "overlapping mut/mut must fail");
    assert!(buf.unmap().is_err(), "unmap must fail while views are live");
    drop((r1, r2, w_disjoint));
    buf.unmap().expect("unmap succeeds once all views drop");
    queue.write_buffer(&buf, 0, &[9, 8, 7, 6]).expect("write_buffer succeeds once unmapped");

    // 2. PRESENT barrier flush & abandoned encoder state isolation.
    let tex = device
        .create_texture(&TextureDescriptor {
            label: Some("present_tex"),
            size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("present_tex");
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("view");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("present_enc") })
        .expect("enc");
    {
        let _pass = enc
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("clear_for_present"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::BLUE), store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("begin_render_pass");
    }
    enc.transition_for_present(&tex);
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    assert_eq!(tex.committed_subresource_state(0), D3D12_RESOURCE_STATE_PRESENT);

    // Abandoned encoder must NOT mutate committed texture state.
    let mut abandoned = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("abandoned") })
        .expect("abandoned");
    abandoned.queue_texture_transition(&tex, D3D12_RESOURCE_STATE_COPY_SOURCE);
    drop(abandoned);
    assert_eq!(tex.committed_subresource_state(0), D3D12_RESOURCE_STATE_PRESENT);

    // 3. Exact DXGI color space validation (rejects mislabeled DisplayP3 / HLG).
    assert!(map_surface_color_space(SurfaceColorSpace::Srgb).is_ok());
    assert!(map_surface_color_space(SurfaceColorSpace::ExtendedSrgbLinear).is_ok());
    assert!(map_surface_color_space(SurfaceColorSpace::Bt2100Pq).is_ok());
    assert!(map_surface_color_space(SurfaceColorSpace::DisplayP3).is_err());
    assert!(map_surface_color_space(SurfaceColorSpace::Bt2100Hlg).is_err());
}
