//! Live macOS parity tests for BC1–BC7, ETC2/EAC, and ASTC (LDR, sRGB, HDR, non-square) compressed
//! texture formats on Rune's native Metal backend compared against wgpu's Metal backend (#4569).

use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLDevice, MTLGPUFamily};

use super::*;

const COMPRESSION_FEATURES: wgpu::Features = wgpu::Features::TEXTURE_COMPRESSION_BC
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ETC2)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_HDR)
    .union(wgpu::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D);

fn native_adapter() -> wgpu::Adapter {
    pollster::block_on(instance().request_adapter(&Default::default()))
        .expect("native Metal adapter")
}

fn wgpu_metal_adapter() -> wgpu::Adapter {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL;
    let inst = wgpu::Instance::new(descriptor);
    pollster::block_on(inst.request_adapter(&Default::default())).expect("wgpu Metal adapter")
}

fn device_with(
    adapter: &wgpu::Adapter,
    required_features: wgpu::Features,
) -> (wgpu::Device, wgpu::Queue) {
    let desc = wgpu::DeviceDescriptor {
        required_features,
        required_limits: adapter.limits(),
        ..Default::default()
    };
    pollster::block_on(adapter.request_device(&desc)).expect("Metal device with required features")
}

fn read_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

/// Reads raw compressed blocks from `mip` of `texture` (tightly packed block rows).
fn read_compressed_mip(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    mip: u32,
) -> Vec<u8> {
    let format = texture.format();
    let (bw, bh) = format.block_dimensions();
    let block = format.block_copy_size(None).expect("compressed block size");
    let full = texture.size();
    let virt_w = (full.width >> mip).max(1);
    let virt_h = (full.height >> mip).max(1);
    let phys_w = virt_w.next_multiple_of(bw);
    let phys_h = virt_h.next_multiple_of(bh);
    let row_unpadded = (phys_w / bw) * block;
    let height_blocks = phys_h / bh;
    let row_padded = row_unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("compressed-readback"),
        size: u64::from(row_padded) * u64::from(height_blocks),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: mip,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_padded),
                rows_per_image: Some(height_blocks),
            },
        },
        wgpu::Extent3d {
            width: phys_w,
            height: phys_h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([enc.finish()]);
    let raw = read_buffer(device, &staging);
    let mut packed = Vec::with_capacity((row_unpadded * height_blocks) as usize);
    for r in 0..height_blocks as usize {
        let start = r * row_padded as usize;
        packed.extend_from_slice(&raw[start..start + row_unpadded as usize]);
    }
    packed
}

const SAMPLE_WGSL: &str = r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var<uniform> params: vec4<f32>;

@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(pos[vi], 0.0, 1.0);
}

@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = pos.xy / params.xy;
    return textureSampleLevel(tex, samp, uv, params.z);
}
"#;

/// Samples `view` with linear/trilinear filtering at `lod` across an `out_w × out_h` grid into
/// `Rgba32Float` and returns flattened `f32` RGBA values.
fn sample_view_rgba32f(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    view: &wgpu::TextureView,
    out_w: u32,
    out_h: u32,
    lod: f32,
) -> Vec<f32> {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("sample-compressed"),
        source: wgpu::ShaderSource::Wgsl(SAMPLE_WGSL.into()),
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("linear-clamp"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        ..Default::default()
    });
    let params_data = [out_w as f32, out_h as f32, lod, 0.0f32];
    let params = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("params"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&params, 0, bytemuck::cast_slice(&params_data));

    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            wgpu::BindGroupEntry { binding: 2, resource: params.as_entire_binding() },
        ],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sample-compressed-pipe"),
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
                format: wgpu::TextureFormat::Rgba32Float,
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
        label: Some("sample-out"),
        size: wgpu::Extent3d { width: out_w, height: out_h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let row_unpadded = out_w * 16;
    let row_padded = row_unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sample-readback"),
        size: u64::from(row_padded) * u64::from(out_h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_padded),
                rows_per_image: Some(out_h),
            },
        },
        target.size(),
    );
    queue.submit([enc.finish()]);
    let raw = read_buffer(device, &staging);
    let mut floats = Vec::with_capacity((out_w * out_h * 4) as usize);
    for y in 0..out_h as usize {
        let start = y * row_padded as usize;
        let slice = &raw[start..start + row_unpadded as usize];
        floats.extend_from_slice(bytemuck::cast_slice::<u8, f32>(slice));
    }
    floats
}

fn assert_pixels_close(native: &[f32], reference: &[f32], label: &str) {
    assert_eq!(native.len(), reference.len(), "{label}: length mismatch");
    for (i, (&a, &b)) in native.iter().zip(reference.iter()).enumerate() {
        assert!(
            a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-5,
            "{label}: channel {i} mismatch (native={a}, wgpu={b})",
        );
    }
}

/// Encodes a 4-color opaque BC1 block (`c0 > c1` in RGB565) with custom 2-bit per-texel indices.
fn bc1_block(c0: u16, c1: u16, indices: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&indices.to_le_bytes());
    out
}

/// Encodes a BC7 mode-6 block with two 7-bit endpoints + shared P-bits and a 16-texel gradient.
fn bc7_mode6_block(ep0: [u8; 4], p0: u8, ep1: [u8; 4], p1: u8, indices: [u8; 16]) -> [u8; 16] {
    let mut bits = 1u128 << 6; // mode 6
    let mut put = |offset: u32, width: u32, val: u8| {
        bits |= (u128::from(val) & ((1u128 << width) - 1)) << offset;
    };
    put(7, 7, ep0[0] >> 1);
    put(14, 7, ep1[0] >> 1);
    put(21, 7, ep0[1] >> 1);
    put(28, 7, ep1[1] >> 1);
    put(35, 7, ep0[2] >> 1);
    put(42, 7, ep1[2] >> 1);
    put(49, 7, ep0[3] >> 1);
    put(56, 7, ep1[3] >> 1);
    put(63, 1, p0);
    put(64, 1, p1);
    put(65, 3, indices[0] & 0x7); // anchor index MSB is implicitly 0
    for (i, &idx) in indices.iter().enumerate().skip(1) {
        put(68 + (i as u32 - 1) * 4, 4, idx & 0xf);
    }
    bits.to_le_bytes()
}

/// Encodes a 2D ASTC constant-color void-extent block (valid for every ASTC block dimension).
fn astc_void_extent(hdr: bool, rgba: [u16; 4]) -> [u8; 16] {
    let mut out = [0xFC, if hdr { 0xFF } else { 0xFD }, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0];
    for (i, v) in rgba.iter().enumerate() {
        out[8 + i * 2..10 + i * 2].copy_from_slice(&v.to_le_bytes());
    }
    out
}

/// Encodes an ETC2 RGB8 individual-mode block (`diff = 0`, `flip = 0`, codeword table 0).
fn etc2_rgb8_block(r4: (u8, u8), g4: (u8, u8), b4: (u8, u8), lsb: u16, msb: u16) -> [u8; 8] {
    let mut out = [
        (r4.0 << 4) | (r4.1 & 0xf),
        (g4.0 << 4) | (g4.1 & 0xf),
        (b4.0 << 4) | (b4.1 & 0xf),
        0x00,
        0,
        0,
        0,
        0,
    ];
    out[4..6].copy_from_slice(&msb.to_be_bytes());
    out[6..8].copy_from_slice(&lsb.to_be_bytes());
    out
}

/// Uploads a mip chain into `src` (alternating `queue.write_texture` and
/// `copy_buffer_to_texture`), copies every mip into `dst` via `copy_texture_to_texture`,
/// verifies bit-exact `copy_texture_to_buffer` readback on every mip, and samples `dst` at each
/// mip LOD plus fractional LOD `0.5`.
fn run_mip_chain_roundtrip(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    mips: &[Vec<u8>],
    use_unaligned_write_stride: bool,
) -> Vec<Vec<f32>> {
    let (bw, bh) = format.block_dimensions();
    let block = format.block_copy_size(None).expect("compressed block size");
    let usage = wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_DST
        | wgpu::TextureUsages::COPY_SRC;
    let desc = wgpu::TextureDescriptor {
        label: Some("compressed-mip-chain"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    };
    let src = device.create_texture(&desc);
    let dst = device.create_texture(&desc);

    for (mip_idx, payload) in mips.iter().enumerate() {
        let mip = mip_idx as u32;
        let phys_w = (width >> mip).max(1).next_multiple_of(bw);
        let phys_h = (height >> mip).max(1).next_multiple_of(bh);
        let row_bytes = (phys_w / bw) * block;
        let height_blocks = phys_h / bh;
        assert_eq!(payload.len(), (row_bytes * height_blocks) as usize);
        let copy_ext = wgpu::Extent3d { width: phys_w, height: phys_h, depth_or_array_layers: 1 };

        if mip_idx == 0 && use_unaligned_write_stride && height_blocks > 1 {
            // Unaligned `bytes_per_row` (not a multiple of block size): valid for `write_texture`.
            let unaligned = row_bytes + 4;
            let mut padded = vec![0x5Au8; ((height_blocks - 1) * unaligned + row_bytes) as usize];
            for r in 0..height_blocks as usize {
                let s = r * row_bytes as usize;
                let d = r * unaligned as usize;
                padded[d..d + row_bytes as usize].copy_from_slice(&payload[s..s + row_bytes as usize]);
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &src, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &padded,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(unaligned), rows_per_image: None },
                copy_ext,
            );
        } else if mip_idx % 2 == 1 {
            // Upload via CommandEncoder::copy_buffer_to_texture (256-aligned rows).
            let row_padded = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let mut staged = vec![0u8; (row_padded * height_blocks) as usize];
            for r in 0..height_blocks as usize {
                let s = r * row_bytes as usize;
                let d = r * row_padded as usize;
                staged[d..d + row_bytes as usize].copy_from_slice(&payload[s..s + row_bytes as usize]);
            }
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("compressed-upload"),
                size: staged.len() as u64,
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, &staged);
            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &buf,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(row_padded),
                        rows_per_image: Some(height_blocks),
                    },
                },
                wgpu::TexelCopyTextureInfo { texture: &src, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                copy_ext,
            );
            queue.submit([enc.finish()]);
        } else {
            // Upload via Queue::write_texture (omit bytes_per_row for 1-block-row tail mips).
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &src, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                payload,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: (height_blocks > 1).then_some(row_bytes),
                    rows_per_image: None,
                },
                copy_ext,
            );
        }
    }

    // Copy every mip (including sub-block tail mips) from `src` to `dst`.
    let mut enc = device.create_command_encoder(&Default::default());
    for mip_idx in 0..mips.len() {
        let mip = mip_idx as u32;
        let phys_w = (width >> mip).max(1).next_multiple_of(bw);
        let phys_h = (height >> mip).max(1).next_multiple_of(bh);
        enc.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo { texture: &src, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyTextureInfo { texture: &dst, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::Extent3d { width: phys_w, height: phys_h, depth_or_array_layers: 1 },
        );
    }
    queue.submit([enc.finish()]);

    // Verify bit-exact compressed block round-trip on every mip.
    for (mip_idx, expected) in mips.iter().enumerate() {
        let got = read_compressed_mip(device, queue, &dst, mip_idx as u32);
        assert_eq!(&got, expected, "{format:?} mip {mip_idx} compressed readback mismatch");
    }

    let view = dst.create_view(&Default::default());
    let mut samples = Vec::new();
    for mip_idx in 0..mips.len() {
        samples.push(sample_view_rgba32f(device, queue, &view, 8, 8, mip_idx as f32));
    }
    if mips.len() > 1 {
        samples.push(sample_view_rgba32f(device, queue, &view, 8, 8, 0.5));
    }
    samples
}

#[test]
fn metal_adapter_advertises_compressed_features_and_accurate_format_features() {
    use wgpu::{AstcBlock as B, AstcChannel as C, Features as F, TextureFormat as Tf, TextureFormatFeatureFlags as FF, TextureUsages as U};

    assert!(FEATURES.contains(COMPRESSION_FEATURES));
    assert!(
        !crate::backend::wgpu_for(COMPRESSION_FEATURES),
        "requesting Metal compressed texture features must stay on Rune's native Metal backend",
    );

    let adapter = native_adapter();
    let features = adapter.features();
    let (device, _queue) = device_with(&adapter, features & COMPRESSION_FEATURES);
    let raw: &ProtocolObject<dyn MTLDevice> = raw_device(&device).expect("native MTLDevice");

    let expect_bc = super::device::probe_bc_texture_compression(raw)
        .unwrap_or_else(|| raw.supportsFamily(MTLGPUFamily::Mac2));
    let expect_apple2 = raw.supportsFamily(MTLGPUFamily::Apple2);
    let expect_apple3 = raw.supportsFamily(MTLGPUFamily::Apple3);
    let expect_apple6 = raw.supportsFamily(MTLGPUFamily::Apple6);

    assert_eq!(features.contains(F::TEXTURE_COMPRESSION_BC), expect_bc);
    assert_eq!(features.contains(F::TEXTURE_COMPRESSION_BC_SLICED_3D), expect_bc);
    assert_eq!(features.contains(F::TEXTURE_COMPRESSION_ETC2), expect_apple2);
    assert_eq!(features.contains(F::TEXTURE_COMPRESSION_ASTC), expect_apple2);
    assert_eq!(features.contains(F::TEXTURE_COMPRESSION_ASTC_SLICED_3D), expect_apple3);
    assert_eq!(features.contains(F::TEXTURE_COMPRESSION_ASTC_HDR), expect_apple6);

    let forbidden_u = U::RENDER_ATTACHMENT | U::TRANSIENT_ATTACHMENT | U::STORAGE_BINDING | U::STORAGE_ATOMIC;
    let forbidden_f = FF::BLENDABLE | FF::MULTISAMPLE_RESOLVE | FF::MULTISAMPLE_X2 | FF::MULTISAMPLE_X4 | FF::MULTISAMPLE_X8 | FF::MULTISAMPLE_X16;
    let checks = [
        (Tf::Bc1RgbaUnorm, expect_bc),
        (Tf::Bc7RgbaUnormSrgb, expect_bc),
        (Tf::Bc6hRgbFloat, expect_bc),
        (Tf::Etc2Rgb8Unorm, expect_apple2),
        (Tf::Etc2Rgba8UnormSrgb, expect_apple2),
        (Tf::EacRg11Snorm, expect_apple2),
        (Tf::Astc { block: B::B4x4, channel: C::Unorm }, expect_apple2),
        (Tf::Astc { block: B::B5x4, channel: C::UnormSrgb }, expect_apple2),
        (Tf::Astc { block: B::B12x12, channel: C::Unorm }, expect_apple2),
        (Tf::Astc { block: B::B4x4, channel: C::Hdr }, expect_apple6),
    ];
    for (fmt, supported) in checks {
        let ff = adapter.get_texture_format_features(fmt);
        assert!(!ff.allowed_usages.intersects(forbidden_u), "{fmt:?}: forbidden usage in {:?}", ff.allowed_usages);
        assert!(!ff.flags.intersects(forbidden_f), "{fmt:?}: forbidden flag in {:?}", ff.flags);
        if supported {
            assert_eq!(ff.allowed_usages, crate::features::COMPRESSED_TEXTURE_USAGES, "{fmt:?}");
            assert_eq!(ff.flags, FF::FILTERABLE, "{fmt:?}");
        } else {
            assert_eq!(ff.allowed_usages, U::empty(), "{fmt:?}");
            assert_eq!(ff.flags, FF::empty(), "{fmt:?}");
        }
    }
}

#[test]
fn bc1_and_bc7_upload_sample_and_mip_copy_parity_with_wgpu() {
    use wgpu::{Features as F, TextureFormat as Tf};

    let native_ad = native_adapter();
    if !native_ad.features().contains(F::TEXTURE_COMPRESSION_BC) {
        return;
    }
    let wgpu_ad = wgpu_metal_adapter();
    let (ndev, nq) = device_with(&native_ad, F::TEXTURE_COMPRESSION_BC);
    let (wdev, wq) = device_with(&wgpu_ad, F::TEXTURE_COMPRESSION_BC);

    // 12x12 NPOT BC1 mip chain: mip 0 = 12x12 (3x3), mip 1 = 6x6 (2x2), mip 2 = 3x3 (1x1), mip 3 = 1x1 (1x1).
    let bc1_mips = vec![
        [
            bc1_block(0xF800, 0x001F, 0xE4E4_E4E4),
            bc1_block(0x07E0, 0x001F, 0x0055_AAFF),
            bc1_block(0xFFE0, 0xF81F, 0x1B1B_E4E4),
            bc1_block(0x07FF, 0x0000, 0x5A5A_A5A5),
            bc1_block(0xFFFF, 0x0000, 0x3333_CCCC),
            bc1_block(0xF800, 0x07E0, 0xF0F0_0F0F),
            bc1_block(0x001F, 0x0000, 0x1122_3344),
            bc1_block(0xF81F, 0x07E0, 0x8899_AABB),
            bc1_block(0xFFE0, 0x001F, 0xDEAD_BEEF),
        ].concat(),
        [
            bc1_block(0xF800, 0x0000, 0x0000_0000),
            bc1_block(0x07E0, 0x0000, 0x0000_0000),
            bc1_block(0x001F, 0x0000, 0x0000_0000),
            bc1_block(0xFFFF, 0x0000, 0x0000_0000),
        ].concat(),
        bc1_block(0x07FF, 0x001F, 0xAAAA_5555).to_vec(),
        bc1_block(0xF800, 0x07E0, 0x0000_0000).to_vec(),
    ];
    for fmt in [Tf::Bc1RgbaUnorm, Tf::Bc1RgbaUnormSrgb] {
        let got = run_mip_chain_roundtrip(&ndev, &nq, fmt, 12, 12, &bc1_mips, true);
        let want = run_mip_chain_roundtrip(&wdev, &wq, fmt, 12, 12, &bc1_mips, true);
        for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
            assert_pixels_close(g, w, &format!("{fmt:?} pass {i}"));
        }
    }

    // 8x8 BC7 mip chain: mip 0 = 8x8 (2x2), mip 1 = 4x4 (1x1), mip 2 = 2x2 (1x1), mip 3 = 1x1 (1x1).
    let grad = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let solid = [0u8; 16];
    let bc7_mips = vec![
        [
            bc7_mode6_block([240, 32, 64, 255], 0, [32, 224, 192, 128], 1, grad),
            bc7_mode6_block([128, 64, 192, 255], 0, [128, 64, 192, 255], 0, solid),
            bc7_mode6_block([16, 200, 48, 255], 1, [200, 16, 240, 200], 0, grad),
            bc7_mode6_block([254, 180, 20, 255], 1, [20, 80, 254, 255], 0, grad),
        ].concat(),
        bc7_mode6_block([128, 64, 192, 255], 0, [128, 64, 192, 255], 0, solid).to_vec(),
        bc7_mode6_block([40, 200, 120, 255], 0, [200, 40, 120, 255], 1, grad).to_vec(),
        bc7_mode6_block([220, 100, 50, 255], 0, [220, 100, 50, 255], 0, solid).to_vec(),
    ];
    for fmt in [Tf::Bc7RgbaUnorm, Tf::Bc7RgbaUnormSrgb] {
        let got = run_mip_chain_roundtrip(&ndev, &nq, fmt, 8, 8, &bc7_mips, true);
        let want = run_mip_chain_roundtrip(&wdev, &wq, fmt, 8, 8, &bc7_mips, true);
        for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
            assert_pixels_close(g, w, &format!("{fmt:?} pass {i}"));
        }
    }

    // Verify sRGB view aliasing (`view_formats: &[Bc7RgbaUnormSrgb]` on a `Bc7RgbaUnorm` texture).
    let sample_alias = |dev: &wgpu::Device, q: &wgpu::Queue| {
        let tex = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("bc7-alias"),
            size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: Tf::Bc7RgbaUnorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[Tf::Bc7RgbaUnormSrgb],
        });
        let block = bc7_mode6_block([128, 64, 192, 254], 0, [128, 64, 192, 254], 0, solid);
        q.write_texture(
            tex.as_image_copy(),
            &block,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: None, rows_per_image: None },
            tex.size(),
        );
        let lin_v = tex.create_view(&Default::default());
        let srgb_v = tex.create_view(&wgpu::TextureViewDescriptor {
            format: Some(Tf::Bc7RgbaUnormSrgb),
            ..Default::default()
        });
        (
            sample_view_rgba32f(dev, q, &lin_v, 2, 2, 0.0),
            sample_view_rgba32f(dev, q, &srgb_v, 2, 2, 0.0),
        )
    };
    let (n_lin, n_srgb) = sample_alias(&ndev, &nq);
    let (w_lin, w_srgb) = sample_alias(&wdev, &wq);
    assert_pixels_close(&n_lin, &w_lin, "bc7 linear view");
    assert_pixels_close(&n_srgb, &w_srgb, "bc7 srgb alias view");
    assert!(n_lin[0] > 0.45 && n_srgb[0] < 0.3, "sRGB alias must linearize: lin={}, srgb={}", n_lin[0], n_srgb[0]);
}

#[test]
fn etc2_and_eac_upload_sample_and_copy_parity_with_wgpu() {
    use wgpu::{Features as F, TextureFormat as Tf};

    let native_ad = native_adapter();
    if !native_ad.features().contains(F::TEXTURE_COMPRESSION_ETC2) {
        return;
    }
    let wgpu_ad = wgpu_metal_adapter();
    let (ndev, nq) = device_with(&native_ad, F::TEXTURE_COMPRESSION_ETC2);
    let wgpu_pair = wgpu_ad
        .features()
        .contains(F::TEXTURE_COMPRESSION_ETC2)
        .then(|| device_with(&wgpu_ad, F::TEXTURE_COMPRESSION_ETC2));

    let etc_mips = vec![
        [
            etc2_rgb8_block((15, 2), (2, 14), (1, 8), 0x0F0F, 0x3333),
            etc2_rgb8_block((8, 8), (4, 4), (12, 12), 0x0000, 0x0000),
            etc2_rgb8_block((3, 12), (10, 5), (15, 1), 0x5555, 0xAAAA),
            etc2_rgb8_block((14, 14), (11, 11), (3, 3), 0xFFFF, 0x0000),
        ].concat(),
        etc2_rgb8_block((15, 15), (0, 0), (0, 0), 0x0000, 0x0000).to_vec(),
        etc2_rgb8_block((0, 0), (15, 15), (0, 0), 0x0000, 0x0000).to_vec(),
        etc2_rgb8_block((0, 0), (0, 0), (15, 15), 0x0000, 0x0000).to_vec(),
    ];
    for fmt in [Tf::Etc2Rgb8Unorm, Tf::Etc2Rgb8UnormSrgb] {
        let got = run_mip_chain_roundtrip(&ndev, &nq, fmt, 8, 8, &etc_mips, true);
        // Mip 1 is solid red; mip 2 is solid green; mip 3 is solid blue.
        assert!(got[1][0] > 0.9 && got[1][1] < 0.05 && got[1][2] < 0.05, "{fmt:?} mip 1 red: {:?}", &got[1][..4]);
        if let Some((wdev, wq)) = &wgpu_pair {
            let want = run_mip_chain_roundtrip(wdev, wq, fmt, 8, 8, &etc_mips, true);
            for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
                assert_pixels_close(g, w, &format!("{fmt:?} pass {i}"));
            }
        }
    }

    // EAC R11 Unorm single-channel block (`base_codeword = 0x80`, multiplier = 0).
    let eac_mips = vec![
        [[0x80, 0x00, 0, 0, 0, 0, 0, 0u8]; 4].concat(),
        vec![0xC0, 0x00, 0, 0, 0, 0, 0, 0],
    ];
    let got_eac = run_mip_chain_roundtrip(&ndev, &nq, Tf::EacR11Unorm, 8, 8, &eac_mips, false);
    assert!((got_eac[0][0] - 0.5).abs() < 0.05, "EacR11Unorm ~0.5: {}", got_eac[0][0]);
    if let Some((wdev, wq)) = &wgpu_pair {
        let want_eac = run_mip_chain_roundtrip(wdev, wq, Tf::EacR11Unorm, 8, 8, &eac_mips, false);
        for (i, (g, w)) in got_eac.iter().zip(want_eac.iter()).enumerate() {
            assert_pixels_close(g, w, &format!("EacR11Unorm pass {i}"));
        }
    }
}

#[test]
fn astc_4x4_nonsquare_and_hdr_upload_sample_and_copy_parity_with_wgpu() {
    use wgpu::{AstcBlock as B, AstcChannel as C, Features as F, TextureFormat as Tf};

    let native_ad = native_adapter();
    if !native_ad.features().contains(F::TEXTURE_COMPRESSION_ASTC) {
        return;
    }
    let wgpu_ad = wgpu_metal_adapter();
    let has_hdr = native_ad.features().contains(F::TEXTURE_COMPRESSION_ASTC_HDR);
    let mut nreq = F::TEXTURE_COMPRESSION_ASTC;
    if has_hdr {
        nreq |= F::TEXTURE_COMPRESSION_ASTC_HDR;
    }
    let (ndev, nq) = device_with(&native_ad, nreq);
    let wgpu_astc = wgpu_ad.features().contains(F::TEXTURE_COMPRESSION_ASTC);
    let wgpu_hdr = wgpu_ad.features().contains(F::TEXTURE_COMPRESSION_ASTC_HDR);
    let wgpu_pair = wgpu_astc.then(|| {
        let mut wreq = F::TEXTURE_COMPRESSION_ASTC;
        if wgpu_hdr {
            wreq |= F::TEXTURE_COMPRESSION_ASTC_HDR;
        }
        device_with(&wgpu_ad, wreq)
    });

    // 8x8 ASTC 4x4 LDR & sRGB full mip chain (8x8, 4x4, 2x2, 1x1).
    let ldr_mips = vec![
        [
            astc_void_extent(false, [0x8080, 0x4040, 0xC0C0, 0xFFFF]),
            astc_void_extent(false, [0xFFFF, 0x2020, 0x1010, 0xFFFF]),
            astc_void_extent(false, [0x1010, 0xE0E0, 0x3030, 0x8080]),
            astc_void_extent(false, [0x2020, 0x3030, 0xFFFF, 0xFFFF]),
        ].concat(),
        astc_void_extent(false, [0x8080, 0x8080, 0x8080, 0xFFFF]).to_vec(),
        astc_void_extent(false, [0x4040, 0xC0C0, 0x2020, 0xFFFF]).to_vec(),
        astc_void_extent(false, [0xC0C0, 0x2020, 0x8080, 0xFFFF]).to_vec(),
    ];
    let mut mip1_r = [0.0f32; 2];
    for (ci, channel) in [C::Unorm, C::UnormSrgb].into_iter().enumerate() {
        let fmt = Tf::Astc { block: B::B4x4, channel };
        let got = run_mip_chain_roundtrip(&ndev, &nq, fmt, 8, 8, &ldr_mips, true);
        mip1_r[ci] = got[1][0];
        if let Some((wdev, wq)) = &wgpu_pair {
            let want = run_mip_chain_roundtrip(wdev, wq, fmt, 8, 8, &ldr_mips, true);
            for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
                assert_pixels_close(g, w, &format!("{fmt:?} pass {i}"));
            }
        }
    }
    assert!(mip1_r[0] > 0.45 && mip1_r[1] < 0.3, "ASTC sRGB must linearize: unorm={}, srgb={}", mip1_r[0], mip1_r[1]);

    // Non-square 10x8 ASTC 5x4 full mip chain: mip 0 = 10x8 (2x2), mip 1 = 5x4 (1x1), mip 2 = 2x2 (1x1), mip 3 = 1x1 (1x1).
    let astc_5x4 = Tf::Astc { block: B::B5x4, channel: C::Unorm };
    let got_5x4 = run_mip_chain_roundtrip(&ndev, &nq, astc_5x4, 10, 8, &ldr_mips, true);
    if let Some((wdev, wq)) = &wgpu_pair {
        let want_5x4 = run_mip_chain_roundtrip(wdev, wq, astc_5x4, 10, 8, &ldr_mips, true);
        for (i, (g, w)) in got_5x4.iter().zip(want_5x4.iter()).enumerate() {
            assert_pixels_close(g, w, &format!("ASTC 5x4 pass {i}"));
        }
    }

    // ASTC 4x4 HDR (Apple6+): values > 1.0 survive without LDR clamping.
    if has_hdr {
        let hdr_fmt = Tf::Astc { block: B::B4x4, channel: C::Hdr };
        // f16 exact bits: 2.0 = 0x4000, 0.5 = 0x3800, 4.0 = 0x4400, 1.0 = 0x3C00.
        let hdr_mips = vec![
            vec![astc_void_extent(true, [0x4000, 0x3800, 0x4400, 0x3C00]); 4].concat(),
            astc_void_extent(true, [0x4400, 0x4000, 0x3800, 0x3C00]).to_vec(),
        ];
        let got_hdr = run_mip_chain_roundtrip(&ndev, &nq, hdr_fmt, 8, 8, &hdr_mips, false);
        assert_pixels_close(&got_hdr[0][..4], &[2.0, 0.5, 4.0, 1.0], "ASTC HDR mip 0 values");
        if wgpu_hdr && let Some((wdev, wq)) = &wgpu_pair {
            let want_hdr = run_mip_chain_roundtrip(wdev, wq, hdr_fmt, 8, 8, &hdr_mips, false);
            for (i, (g, w)) in got_hdr.iter().zip(want_hdr.iter()).enumerate() {
                assert_pixels_close(g, w, &format!("ASTC HDR pass {i}"));
            }
        }
    }
}

#[test]
fn compressed_texture_validation_rejects_invalid_usages_and_missing_features_without_panicking() {
    use wgpu::{AstcBlock as B, AstcChannel as C, ErrorFilter, Features as F, TextureFormat as Tf, TextureUsages as U};

    let adapter = native_adapter();
    let sample_copy = U::TEXTURE_BINDING | U::COPY_DST;

    // 1. Device without compression features rejects compressed textures via Validation error scope.
    let (plain_dev, plain_q) = device_with(&adapter, F::empty());
    for fmt in [
        Tf::Bc7RgbaUnormSrgb,
        Tf::Etc2Rgb8Unorm,
        Tf::Astc { block: B::B4x4, channel: C::Unorm },
        Tf::Astc { block: B::B4x4, channel: C::Hdr },
        Tf::NV12,
        Tf::R64Uint,
    ] {
        let scope = plain_dev.push_error_scope(ErrorFilter::Validation);
        let invalid = plain_dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("rejected-format"),
            size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: sample_copy,
            view_formats: &[],
        });
        let err = pollster::block_on(scope.pop());
        assert!(err.is_some(), "{fmt:?} must report a Validation error without panicking");
        // Follow-up view creation on the invalid handle must also not panic.
        let _view = invalid.create_view(&Default::default());
    }
    plain_q.submit([]);
    plain_dev.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    // 2. Device WITH compression features still rejects RENDER_ATTACHMENT, STORAGE_BINDING, MSAA,
    //    misaligned extents, and render pipelines targeting compressed formats without panicking.
    let enabled = adapter.features() & COMPRESSION_FEATURES;
    if enabled.is_empty() {
        return;
    }
    let test_fmt = if enabled.contains(F::TEXTURE_COMPRESSION_BC) {
        Tf::Bc7RgbaUnormSrgb
    } else {
        Tf::Astc { block: B::B4x4, channel: C::Unorm }
    };
    let (dev, q) = device_with(&adapter, enabled);

    let bad_descs = [
        ("render-attachment", 8, 8, 1, sample_copy | U::RENDER_ATTACHMENT),
        ("storage-binding", 8, 8, 1, sample_copy | U::STORAGE_BINDING),
        ("multisampled", 8, 8, 4, sample_copy),
        ("unaligned-extent", 5, 8, 1, sample_copy),
    ];
    for (label, w, h, samples, usage) in bad_descs {
        let scope = dev.push_error_scope(ErrorFilter::Validation);
        let invalid = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: test_fmt,
            usage,
            view_formats: &[],
        });
        let err = pollster::block_on(scope.pop());
        assert!(err.is_some(), "{label} must report Validation error for {test_fmt:?}");
        let _view = invalid.create_view(&Default::default());
    }

    // Render pipeline targeting a compressed color format must report Validation, not panic.
    let shader = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }
             @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }"
                .into(),
        ),
    });
    let scope = dev.push_error_scope(ErrorFilter::Validation);
    let _pipe = dev.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("compressed-target-pipe"),
        layout: None,
        vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState::from(test_fmt))],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let err = pollster::block_on(scope.pop());
    assert!(err.is_some(), "render pipeline targeting {test_fmt:?} must fail validation");

    // Device and queue remain completely healthy afterwards.
    let ok = dev.create_texture(&wgpu::TextureDescriptor {
        label: Some("healthy-after-errors"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: test_fmt,
        usage: sample_copy,
        view_formats: &[],
    });
    let _view = ok.create_view(&Default::default());
    q.submit([]);
    dev.poll(wgpu::PollType::wait_indefinitely()).unwrap();
}

/// Acceptance check #3 (#6505): on physical Apple Silicon unified memory, sampled ASTC 4×4 sRGB
/// and BC7 sRGB textures allocate as `MTLStorageMode::Shared`, write two mip levels via
/// `replaceRegion` with ZERO `MTLBlitCommandEncoder`s, support non-waiting disjoint sub-region
/// writes, and read back bit-exact raw blocks.
#[test]
#[allow(unsafe_code)]
fn shared_astc_and_bc7_replace_region_zero_blits_and_bit_exact_readback() {
    use std::ptr::NonNull;
    use objc2_metal::{MTLOrigin, MTLRegion, MTLSize, MTLTexture};
    use wgpu::{AstcBlock as B, AstcChannel as C, Features as F, TextureFormat as Tf, TextureUsages as U};

    let adapter = native_adapter();
    let feats = adapter.features();
    let wanted = feats & (F::TEXTURE_COMPRESSION_ASTC | F::TEXTURE_COMPRESSION_BC);
    if wanted.is_empty() {
        return;
    }
    let (dev, q) = device_with(&adapter, wanted);
    if !uses_shared_textures(&dev) {
        return;
    }
    let shared_dev = dev.as_custom::<MetalDevice>().expect("native MetalDevice").shared.clone();

    let read_shared_blocks = |tex: &wgpu::Texture, mip: u32, w: u32, h: u32| -> Vec<u8> {
        let mtl = tex.as_custom::<resource::MetalTexture>().expect("MetalTexture");
        assert!(mtl.raw.is_shared(), "sampled compressed texture must be Shared on Apple Silicon");
        let raw = mtl.raw.raw.as_ref().expect("live MTLTexture");
        let bpr = (w.div_ceil(4) as usize) * 16;
        let rows = h.div_ceil(4) as usize;
        let mut out = vec![0u8; bpr * rows];
        let ptr = NonNull::new(out.as_mut_ptr()).expect("non-null").cast::<core::ffi::c_void>();
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize { width: w as usize, height: h as usize, depth: 1 },
        };
        // SAFETY: `out` holds exact `bpr * rows` bytes for this `Shared` 2D compressed mip.
        unsafe {
            raw.getBytes_bytesPerRow_bytesPerImage_fromRegion_mipmapLevel_slice(
                ptr,
                bpr,
                0,
                region,
                mip as usize,
                0,
            );
        }
        out
    };

    let mut formats = Vec::new();
    if wanted.contains(F::TEXTURE_COMPRESSION_ASTC) {
        formats.push((
            Tf::Astc { block: B::B4x4, channel: C::UnormSrgb },
            astc_void_extent(false, [0xA0A0, 0x3030, 0xE0E0, 0xFFFF]),
            astc_void_extent(false, [0x2020, 0xD0D0, 0x4040, 0xFFFF]),
        ));
    }
    if wanted.contains(F::TEXTURE_COMPRESSION_BC) {
        let solid = [0u8; 16];
        formats.push((
            Tf::Bc7RgbaUnormSrgb,
            bc7_mode6_block([220, 40, 180, 255], 0, [220, 40, 180, 255], 0, solid),
            bc7_mode6_block([40, 200, 90, 255], 0, [40, 200, 90, 255], 0, solid),
        ));
    }

    for (fmt, blk0, blk1) in formats {
        let blits_before = shared_dev.blit_encoders();
        let tex = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("shared-compressed-2mip"),
            size: wgpu::Extent3d { width: 16, height: 12, depth_or_array_layers: 1 },
            mip_level_count: 2,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: U::TEXTURE_BINDING | U::COPY_DST,
            view_formats: &[],
        });

        // Mip 0: 16x12 (4x3 blocks = 12 blocks); Mip 1: 8x6 -> physical 8x8 (2x2 blocks = 4 blocks).
        let mut mip0 = Vec::with_capacity(12 * 16);
        for i in 0..12u8 {
            let mut b = blk0;
            b[15] ^= i;
            mip0.extend_from_slice(&b);
        }
        let mut mip1 = Vec::with_capacity(4 * 16);
        for i in 0..4u8 {
            let mut b = blk1;
            b[14] ^= i;
            mip1.extend_from_slice(&b);
        }

        q.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &mip0,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * 16), rows_per_image: Some(3) },
            wgpu::Extent3d { width: 16, height: 12, depth_or_array_layers: 1 },
        );
        q.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 1,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &mip1,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(2 * 16), rows_per_image: Some(2) },
            wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        );

        assert_eq!(
            shared_dev.blit_encoders(),
            blits_before,
            "{fmt:?}: Shared compressed 2-mip write must open 0 MTLBlitCommandEncoders"
        );
        assert_eq!(read_shared_blocks(&tex, 0, 16, 12), mip0, "{fmt:?}: mip 0 must read back bit-exact");
        assert_eq!(read_shared_blocks(&tex, 1, 8, 6), mip1, "{fmt:?}: mip 1 (non-block-multiple virtual height 6) must read back bit-exact");

        // Disjoint sub-region write at block (1, 1) = texel (4, 4) of mip 0 with zero blits.
        let mut patched = blk1;
        patched[13] ^= 0x5A;
        assert!(
            crate::write_shared_texture_disjoint(
                &tex,
                0,
                wgpu::Origin3d { x: 4, y: 4, z: 0 },
                &patched,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(1) },
                wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            ),
            "{fmt:?}: disjoint Shared sub-region write must succeed in place"
        );
        assert_eq!(shared_dev.blit_encoders(), blits_before);
        let mut expected_mip0 = mip0;
        let patch_idx = (1 * 4 + 1) * 16;
        expected_mip0[patch_idx..patch_idx + 16].copy_from_slice(&patched);
        assert_eq!(
            read_shared_blocks(&tex, 0, 16, 12),
            expected_mip0,
            "{fmt:?}: disjoint sub-region patch must read back bit-exact"
        );
    }
}
