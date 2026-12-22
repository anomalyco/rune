use crate::TextureDescriptor;
use crate::types::{Extent3d, TextureDimension, TextureFormat, TextureUsages};

use super::{
    device_supports_shared_textures, device_supports_shared_textures_for, is_paravirtual_device,
    is_simulator_device, use_shared_texture,
};

fn desc(
    format: TextureFormat,
    usage: TextureUsages,
    sample_count: u32,
) -> TextureDescriptor<'static> {
    TextureDescriptor {
        label: None,
        size: Extent3d { width: 2048, height: 128, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count,
        dimension: TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    }
}

#[test]
fn paravirtual_device_names_are_detected() {
    assert!(is_paravirtual_device("Apple Paravirtual device"));
    assert!(is_paravirtual_device("Apple Paravirtual device GPU"));
    assert!(is_paravirtual_device("APPLE PARAVIRTUAL DEVICE"));
    assert!(is_paravirtual_device("paravirtual"));

    assert!(!is_paravirtual_device("Apple M1"));
    assert!(!is_paravirtual_device("Apple M4 Max"));
    assert!(!is_paravirtual_device("AMD Radeon Pro 5500M"));
    assert!(!is_paravirtual_device("Intel(R) Iris(TM) Plus Graphics"));
    assert!(!is_paravirtual_device("Apple iOS simulator GPU"));
    assert!(!is_paravirtual_device("Apple"));
    assert!(!is_paravirtual_device(""));
}

#[test]
fn simulator_device_names_are_detected() {
    assert!(is_simulator_device("Apple iOS simulator GPU"));
    assert!(is_simulator_device("Apple tvOS simulator GPU"));
    assert!(is_simulator_device("APPLE IOS SIMULATOR GPU"));
    assert!(is_simulator_device("simulator"));

    assert!(!is_simulator_device("Apple M4 Max"));
    assert!(!is_simulator_device("Apple M1"));
    assert!(!is_simulator_device("Apple Paravirtual device"));
    assert!(!is_simulator_device("AMD Radeon Pro 5500M"));
    assert!(!is_simulator_device("Intel(R) Iris(TM) Plus Graphics"));
    assert!(!is_simulator_device("Apple"));
    assert!(!is_simulator_device(""));
}

#[test]
fn paravirtual_devices_do_not_use_shared_textures_even_with_apple_family() {
    assert!(
        !device_supports_shared_textures(true, "Apple Paravirtual device"),
        "paravirtual Metal GPU must keep Private textures even though it reports Apple1..Apple5"
    );
    assert!(
        !device_supports_shared_textures(true, "Apple Paravirtual device GPU"),
        "paravirtual GPU variant must keep Private textures"
    );
    assert!(
        !device_supports_shared_textures(false, "Apple Paravirtual device"),
        "non-Apple-family paravirtual GPU must keep Private textures"
    );
    assert!(
        device_supports_shared_textures_for(true, false, "Apple M1"),
        "physical Apple Silicon keeps Shared textures on non-simulator targets"
    );
    assert!(
        device_supports_shared_textures_for(true, false, "Apple M4 Max"),
        "physical Apple Silicon keeps Shared textures on non-simulator targets"
    );
    assert!(
        !device_supports_shared_textures(false, "Intel(R) Iris(TM) Plus Graphics"),
        "Intel integrated GPU stays Private"
    );
    assert!(
        !device_supports_shared_textures(false, "AMD Radeon Pro 5500M"),
        "discrete AMD GPU stays Private"
    );
}

#[test]
fn simulator_devices_do_not_use_shared_textures_even_with_apple_family() {
    assert!(
        !device_supports_shared_textures_for(true, true, "Apple M4 Max"),
        "simulator target forwarding host Apple Silicon GPU name must keep Private textures"
    );
    assert!(
        !device_supports_shared_textures_for(true, false, "Apple iOS simulator GPU"),
        "simulator device name must keep Private textures even on Apple-family GPUs"
    );
    assert!(
        !device_supports_shared_textures(true, "Apple iOS simulator GPU"),
        "simulator device name stays Private through device_supports_shared_textures"
    );
    let expect_host_shared = !cfg!(target_abi = "sim");
    assert_eq!(
        device_supports_shared_textures(true, "Apple M1"),
        expect_host_shared,
        "physical Apple Silicon keeps Shared textures only on non-simulator targets"
    );
    assert_eq!(
        device_supports_shared_textures(true, "Apple M4 Max"),
        expect_host_shared,
        "physical Apple Silicon keeps Shared textures only on non-simulator targets"
    );
}

#[test]
fn sampled_atlases_follow_device_shared_texture_support() {
    use TextureUsages as U;

    let glyph_atlas = desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST, 1);
    let windfoil_atlas = desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT, 1);
    let image_atlas = desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST, 1);
    let outline_store = desc(TextureFormat::Rgba32Uint, U::TEXTURE_BINDING | U::COPY_DST, 1);
    let stand_in = desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING, 1);
    let astc_srgb = desc(
        TextureFormat::Astc {
            block: crate::types::AstcBlock::B4x4,
            channel: crate::types::AstcChannel::UnormSrgb,
        },
        U::TEXTURE_BINDING | U::COPY_DST,
        1,
    );
    let bc7_srgb = desc(TextureFormat::Bc7RgbaUnormSrgb, U::TEXTURE_BINDING | U::COPY_DST, 1);

    let apple_silicon = device_supports_shared_textures_for(true, false, "Apple M4");
    let paravirtual = device_supports_shared_textures_for(true, false, "Apple Paravirtual device");
    let simulator_target = device_supports_shared_textures_for(true, true, "Apple M4 Max");
    let simulator_name =
        device_supports_shared_textures_for(true, false, "Apple iOS simulator GPU");

    assert!(!use_shared_texture(false, &windfoil_atlas));
    for sampled in [&glyph_atlas, &windfoil_atlas, &image_atlas, &outline_store, &stand_in, &astc_srgb, &bc7_srgb] {
        assert!(use_shared_texture(apple_silicon, sampled));
        assert!(!use_shared_texture(paravirtual, sampled));
        assert!(!use_shared_texture(simulator_target, sampled));
        assert!(!use_shared_texture(simulator_name, sampled));
    }

    // Colour render targets, pure GPU R8 render targets, storage, copy-source, multisampled,
    // non-2D renderable R8, and depth-stencil textures always stay Private.
    let r8_3d_render = TextureDescriptor {
        dimension: TextureDimension::D3,
        ..desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT, 1)
    };
    let always_private = [
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::RENDER_ATTACHMENT, 1),
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT | U::COPY_SRC, 1),
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT | U::STORAGE_BINDING, 1),
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT, 4),
        r8_3d_render,
        desc(TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Bgra8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Bgra8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC, 1),
        desc(TextureFormat::Rgba16Float, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::STORAGE_BINDING, 1),
        desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC, 1),
        desc(
            TextureFormat::Astc {
                block: crate::types::AstcBlock::B4x4,
                channel: crate::types::AstcChannel::UnormSrgb,
            },
            U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC,
            1,
        ),
        desc(TextureFormat::Bc7RgbaUnormSrgb, U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC, 1),
        desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST, 4),
        desc(TextureFormat::Depth32Float, U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Depth24PlusStencil8, U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Stencil8, U::TEXTURE_BINDING | U::COPY_DST, 1),
    ];
    for private in &always_private {
        assert!(!use_shared_texture(apple_silicon, private));
        assert!(!use_shared_texture(paravirtual, private));
        assert!(!use_shared_texture(simulator_target, private));
        assert!(!use_shared_texture(simulator_name, private));
    }
}

#[cfg(all(
    target_vendor = "apple",
    feature = "metal-backend",
    feature = "metal-wgsl-compiler",
    not(feature = "test-gpu-noop"),
))]
#[test]
fn shared_texture_strip_copies_preserve_partial_final_strips() {
    use crate::metal::bench;

    const LOAD_WGSL: &str = "\
@group(0) @binding(0) var tex: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32((vi & 1u) * 2u) - 1.0, 1.0 - f32(((vi >> 1u) & 1u) * 2u), 0.0, 1.0);
}
@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex, vec2<i32>(pos.xy), 0);
}";

    let instance = crate::metal::instance();
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&Default::default())) else {
        return;
    };
    let Ok((device, queue)) = rune_core::task::block_on(adapter.request_device(&Default::default())) else {
        return;
    };
    if !bench::enable_shared_textures(&device) {
        return;
    }
    crate::register_metal_wgsl_compiler();

    let make_rgba = |width: u32, height: u32, usage: TextureUsages| {
        device.create_texture(&TextureDescriptor {
            label: Some("shared strip test"),
            size: Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        })
    };
    let write_full = |tex: &crate::Texture, data: &[u8]| {
        assert!(crate::metal::write_shared_texture_disjoint(
            tex,
            0,
            crate::Origin3d::ZERO,
            data,
            crate::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(tex.width() * 4),
                rows_per_image: Some(tex.height()),
            },
            tex.size(),
        ));
    };
    let pattern = |w: u32, h: u32| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                out.extend_from_slice(&[
                    ((x.wrapping_mul(3) ^ y.wrapping_mul(17)) & 0xFF) as u8,
                    ((y.wrapping_mul(29).wrapping_add(11)) & 0xFF) as u8,
                    ((x.wrapping_add(y.wrapping_mul(7)) ^ 0x5A) & 0xFF) as u8,
                    0xFF,
                ]);
            }
        }
        out
    };

    let module = device.create_shader_module(crate::ShaderModuleDescriptor {
        label: Some("strip readback"),
        source: crate::ShaderSource::Wgsl(LOAD_WGSL.into()),
    });
    let bgl = device.create_bind_group_layout(&crate::BindGroupLayoutDescriptor {
        label: None,
        entries: &[crate::BindGroupLayoutEntry {
            binding: 0,
            visibility: crate::ShaderStages::FRAGMENT,
            count: None,
            ty: crate::BindingType::Texture {
                sample_type: crate::TextureSampleType::Float { filterable: false },
                view_dimension: crate::TextureViewDimension::D2,
                multisampled: false,
            },
        }],
    });
    let pl = device.create_pipeline_layout(&crate::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&crate::RenderPipelineDescriptor {
        label: Some("strip readback"),
        layout: Some(&pl),
        vertex: crate::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(crate::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(crate::ColorTargetState {
                format: TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: crate::ColorWrites::ALL,
            })],
        }),
        primitive: crate::PrimitiveState {
            topology: crate::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let read_rgba = |tex: &crate::Texture| -> Vec<u8> {
        let (w, h) = (tex.width(), tex.height());
        let target = make_rgba(w, h, TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC);
        let target_view = target.create_view(&Default::default());
        let src_view = tex.create_view(&Default::default());
        let group = device.create_bind_group(&crate::BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[crate::BindGroupEntry {
                binding: 0,
                resource: crate::BindingResource::TextureView(&src_view),
            }],
        });
        let row = (w * 4).next_multiple_of(crate::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buf = device.create_buffer(&crate::BufferDescriptor {
            label: Some("strip readback buf"),
            size: u64::from(row) * u64::from(h),
            usage: crate::BufferUsages::COPY_DST | crate::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&crate::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(crate::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: crate::Operations {
                        load: crate::LoadOp::Clear(crate::Color::TRANSPARENT),
                        store: crate::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..4, 0..1);
        }
        enc.copy_texture_to_buffer(
            target.as_image_copy(),
            crate::TexelCopyBufferInfo {
                buffer: &buf,
                layout: crate::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            target.size(),
        );
        queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        slice.map_async(crate::MapMode::Read, |_| {});
        device.poll(crate::PollType::wait_indefinitely()).expect("poll readback");
        let mapped = slice.get_mapped_range().expect("map readback");
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let start = y * row as usize;
            out.extend_from_slice(&mapped[start..start + (w * 4) as usize]);
        }
        drop(mapped);
        buf.unmap();
        out
    };

    let shared_usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
    let copy_rows = crate::direct::try_direct_copy_texture_rows().expect("metal copy_texture_rows hook");

    // Seed heap with non-zero bytes matching the 256 KiB max strip scratch allocation.
    drop(std::hint::black_box(vec![0xA5u8; 256 << 10]));

    // 1. `copy_shared_texture_rows`: width=64 (strip_rows=64), height=131 (131 % 64 == 3), 4 tail rows.
    let (rw, rh, dst_h) = (64u32, 131u32, 135u32);
    let src_data = pattern(rw, rh);
    let src = make_rgba(rw, rh, shared_usage);
    let dst = make_rgba(rw, dst_h, shared_usage);
    assert!(bench::texture_is_shared_storage(&src) && bench::texture_is_shared_storage(&dst));
    write_full(&src, &src_data);
    bench::pollute_subresource(&dst, 0, 0, 0xEE);
    let blits = bench::blit_encoders(&device);
    assert!(copy_rows(&src, &dst, rh));
    assert_eq!(bench::blit_encoders(&device), blits);
    assert!(!bench::texture_has_uninit(&dst));
    let mut expected_rows = src_data;
    expected_rows.resize((rw * dst_h * 4) as usize, 0);
    assert_eq!(read_rgba(&dst), expected_rows);

    // 2. `copy_shared_texture_rect`: 64x80 with offset rect 29x67 (strip_rows=64, 67 % 64 == 3).
    let (tw, th) = (64u32, 80u32);
    let rsrc_data = pattern(tw, th);
    let rsrc = make_rgba(tw, th, shared_usage);
    let rdst = make_rgba(tw, th, shared_usage);
    write_full(&rsrc, &rsrc_data);
    write_full(&rdst, &vec![0x55u8; (tw * th * 4) as usize]);
    drop(std::hint::black_box(vec![0x5Au8; 29 * 4 * 64]));
    assert!(crate::copy_shared_texture_rect(&rsrc, &rdst, 0, 0, 0, 10));
    assert!(crate::copy_shared_texture_rect(&rsrc, &rdst, 0, 0, 10, 0));
    let blits = bench::blit_encoders(&device);
    assert!(crate::copy_shared_texture_rect(&rsrc, &rdst, 3, 5, 29, 67));
    assert_eq!(bench::blit_encoders(&device), blits);
    let got_rect = read_rgba(&rdst);
    for y in 0..th {
        for x in 0..tw {
            let off = ((y * tw + x) * 4) as usize;
            let want = if (3..32).contains(&x) && (5..72).contains(&y) {
                &rsrc_data[off..off + 4]
            } else {
                &[0x55, 0x55, 0x55, 0x55]
            };
            assert_eq!(&got_rect[off..off + 4], want, "mismatch at ({x}, {y})");
        }
    }

    // 3. `copy_shared_texture_rect` with strip_rows < 64: width=2048 (row_bytes=8192, strip_rows=32),
    // height=37 (37 % 32 == 5).
    let (ww, wh) = (2048u32, 37u32);
    let wsrc_data = pattern(ww, wh);
    let wsrc = make_rgba(ww, wh, shared_usage);
    let wdst = make_rgba(ww, wh, shared_usage);
    write_full(&wsrc, &wsrc_data);
    write_full(&wdst, &vec![0x33u8; (ww * wh * 4) as usize]);
    drop(std::hint::black_box(vec![0xC3u8; 256 << 10]));
    let blits = bench::blit_encoders(&device);
    assert!(crate::copy_shared_texture_rect(&wsrc, &wdst, 0, 0, ww, wh));
    assert_eq!(bench::blit_encoders(&device), blits);
    assert_eq!(read_rgba(&wdst), wsrc_data);
}
