//! Baseline "must not change" and optimization tests for `MetalPass` and `MetalComputePass`.

use super::{INLINE_U32, SmallU32, VERTEX_BIND_CALLS};
use super::super::bench::{clear, gpu};
use super::super::*;

const VERTEX_SHADER: &str = r#"
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) color: vec4<f32> };
@vertex fn vs(@builtin(vertex_index) vi: u32, @location(0) rect: vec4<f32>, @location(1) color: vec4<f32>) -> VOut {
    let corner = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let xy = rect.xy + corner * rect.zw;
    var o: VOut;
    o.pos = vec4<f32>(xy.x * 2.0 - 1.0, 1.0 - xy.y * 2.0, 0.0, 1.0);
    o.color = color;
    return o;
}
@fragment fn fs(i: VOut) -> @location(0) vec4<f32> { return i.color; }
"#;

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
    slice.map_async(wgpu::MapMode::Read, move |res| *into.lock().unwrap() = Some(res));
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    status.lock().unwrap().take().expect("map callback ran").expect("buffer map succeeded");
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

fn vertex_binds() -> usize {
    VERTEX_BIND_CALLS.with(std::cell::Cell::get)
}

/// A triangle over the whole target, so a scissor of any half of it sees a draw.
const FLAT_VERTEX: &str = r#"
@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u) * 4.0 - 1.0, f32(vi >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 0.0, 0.0, 1.0); }
"#;

/// A render pipeline an error scope caught has no state. Setting it draws nothing, rather than
/// leaving the pipeline bound before it to draw again with the buffers this one would have used.
#[test]
fn a_pipeline_an_error_scope_caught_draws_nothing() {
    use wgpu::{BufferUsages as B, TextureUsages as T};
    const W: u32 = 8;
    const H: u32 = 4;
    let (device, queue) = gpu();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("flat"),
        source: wgpu::ShaderSource::Wgsl(FLAT_VERTEX.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None, bind_group_layouts: &[], immediate_size: 0,
    });
    let pipeline = |label: &str, module: &wgpu::ShaderModule| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&layout),
        vertex: wgpu::VertexState { module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let valid = pipeline("valid", &module);
    // An explicit layout, so this covers the stale pipeline alone: the broken module's failure is
    // compile's, not layout derivation's.
    let broken = {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("broken module"),
            source: wgpu::ShaderSource::Wgsl("@vertex fn vs() -> @builtin(position) vec4<f32> { return missing_symbol; }".into()),
        });
        drop(pollster::block_on(scope.pop()));
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = pipeline("broken", &module);
        let error = pollster::block_on(scope.pop());
        assert!(matches!(error, Some(wgpu::Error::Validation { .. })), "the broken pipeline: got {error:?}");
        pipeline
    };

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: T::RENDER_ATTACHMENT | T::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let out = make_buffer(&device, 256 * u64::from(H), B::COPY_DST | B::MAP_READ);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&valid);
        pass.set_scissor_rect(0, 0, W / 2, H);
        pass.draw(0..3, 0..1);
        // The broken pipeline must not draw with the valid one still bound.
        pass.set_pipeline(&broken);
        pass.set_scissor_rect(W / 2, 0, W / 2, H);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo {
        buffer: &out,
        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(H) },
    }, target.size());
    queue.submit([encoder.finish()]);
    let px = read_buffer(&device, &out);
    let sample = |x: u32, y: u32| -> [u8; 4] {
        let i = (y * 256 + x * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    assert_eq!(sample(1, 1), [255, 0, 0, 255], "the valid pipeline drew");
    assert_eq!(sample(W / 2 + 1, 1), [0, 0, 255, 255], "the broken pipeline drew nothing");
}

/// Unbinding a depth-stencil pipeline via a broken pipeline resets the encoder with a real default
/// `MTLDepthStencilState` (never `nil`, which Metal validation and paravirtual GPUs reject),
/// allowing a subsequent valid pipeline in the same pass to draw cleanly.
#[test]
fn unbinding_a_depth_stencil_pipeline_resets_with_default_state() {
    use wgpu::{BufferUsages as B, TextureUsages as T};
    const W: u32 = 12;
    const H: u32 = 4;
    let (device, queue) = gpu();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("flat_depth"),
        source: wgpu::ShaderSource::Wgsl(FLAT_VERTEX.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None, bind_group_layouts: &[], immediate_size: 0,
    });
    let make_pipeline = |label: &str, module: &wgpu::ShaderModule| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&layout),
        vertex: wgpu::VertexState { module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let valid = make_pipeline("valid_depth", &module);
    let broken = {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let bad = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("broken_depth_module"),
            source: wgpu::ShaderSource::Wgsl("@vertex fn vs() -> @builtin(position) vec4<f32> { return missing_symbol; }".into()),
        });
        drop(pollster::block_on(scope.pop()));
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let p = make_pipeline("broken_depth", &bad);
        assert!(matches!(pollster::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));
        p
    };

    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: T::RENDER_ATTACHMENT | T::COPY_SRC,
        view_formats: &[],
    });
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: T::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let color_view = color.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());
    let out = make_buffer(&device, 256 * u64::from(H), B::COPY_DST | B::MAP_READ);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_pipeline(&valid);
        pass.set_scissor_rect(0, 0, 4, H);
        pass.draw(0..3, 0..1);
        pass.set_pipeline(&broken);
        pass.set_scissor_rect(4, 0, 4, H);
        pass.draw(0..3, 0..1);
        pass.set_pipeline(&valid);
        pass.set_scissor_rect(8, 0, 4, H);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_texture_to_buffer(color.as_image_copy(), wgpu::TexelCopyBufferInfo {
        buffer: &out,
        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(H) },
    }, color.size());
    queue.submit([encoder.finish()]);
    let px = read_buffer(&device, &out);
    let sample = |x: u32, y: u32| -> [u8; 4] {
        let i = (y * 256 + x * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    assert_eq!(sample(1, 1), [255, 0, 0, 255], "first valid depth pipeline drew");
    assert_eq!(sample(5, 1), [0, 0, 255, 255], "broken pipeline drew nothing");
    assert_eq!(sample(9, 1), [255, 0, 0, 255], "valid depth pipeline drew after reset");
}

#[test]
fn small_u32_stays_inline_and_spills_cleanly() {
    let mut s = SmallU32::default();
    assert!(matches!(s, SmallU32::Inline { len: 0, .. }));
    assert!(s.as_slice().is_empty());

    // Inline up to INLINE_U32 elements.
    let inline_data: Vec<u32> = (0..INLINE_U32 as u32).map(|i| i * 16).collect();
    s.set_slice(&inline_data);
    assert!(matches!(s, SmallU32::Inline { .. }));
    assert_eq!(s.as_slice(), inline_data.as_slice());

    s.clear();
    assert!(matches!(s, SmallU32::Inline { len: 0, .. }));
    for i in 0..INLINE_U32 as u32 {
        s.push(i + 1);
    }
    assert!(matches!(s, SmallU32::Inline { .. }));
    assert_eq!(s.as_slice().len(), INLINE_U32);

    // Pushing past INLINE_U32 spills to Heap preserving all prior elements.
    s.push(999);
    assert!(matches!(s, SmallU32::Heap(_)));
    assert_eq!(s.as_slice().len(), INLINE_U32 + 1);
    assert_eq!(s.as_slice()[0], 1);
    assert_eq!(s.as_slice()[INLINE_U32], 999);

    // Reusing a spilled SmallU32 keeps its heap allocation across set_slice/clear.
    let ptr = s.as_slice().as_ptr();
    s.set_slice(&[7, 8, 9]);
    assert_eq!(s.as_slice(), &[7, 8, 9]);
    assert_eq!(s.as_slice().as_ptr(), ptr, "spilled SmallU32 must reuse heap allocation");
}

/// Vertex buffer deduplication skips redundant `setVertexBuffer:offset:atIndex:` ObjC calls
/// while still binding on offset changes, buffer switches, and mid-pass `write_in_place` swaps,
/// and producing pixel-exact output.
#[test]
fn vertex_buffer_switch_offset_rebind_and_mid_pass_swap_render_correctly() {
    use wgpu::{BufferUsages as B, TextureUsages as T};
    const W: u32 = 80;
    const H: u32 = 16;

    let (device, queue) = gpu();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("vb_test"),
        source: wgpu::ShaderSource::Wgsl(VERTEX_SHADER.into()),
    });
    let attrs = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4];
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("vb_test"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: 32,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &attrs,
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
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

    // Five 16-pixel-wide strips across W=80:
    // S0 [0..16):  buf_a @ 0 (red), redundant rebind deduped
    // S1 [16..32): buf_a @ 32 (green), offset change binds once, repeat deduped
    // S2 [32..48): buf_b @ 0 (blue), buffer switch binds once, repeat deduped
    // S3 [48..64): buf_a swapped in-place to yellow + re-called with buf_a @ 0 -> binds new storage
    // S4 [64..80): buf_a swapped in-place to cyan WITHOUT re-calling set_vertex_buffer -> rebind() binds
    let buf_a = make_buffer(&device, 64, B::VERTEX | B::COPY_DST);
    let buf_b = make_buffer(&device, 32, B::VERTEX | B::COPY_DST);
    let unrelated = make_buffer(&device, 32, B::VERTEX | B::COPY_DST);
    let a_init: [[f32; 8]; 2] = [
        [0.0, 0.0, 0.2, 1.0, 1.0, 0.0, 0.0, 1.0],
        [0.2, 0.0, 0.2, 1.0, 0.0, 1.0, 0.0, 1.0],
    ];
    let b_init: [f32; 8] = [0.4, 0.0, 0.2, 1.0, 0.0, 0.0, 1.0, 1.0];
    assert!(write_in_place(&buf_a, 0, bytemuck::cast_slice(&a_init)));
    assert!(write_in_place(&buf_b, 0, bytemuck::cast_slice(&b_init)));
    assert!(write_in_place(&unrelated, 0, &[1u8; 32]));

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: T::RENDER_ATTACHMENT | T::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = clear(&mut encoder, &view);
        pass.set_pipeline(&pipeline);
        let base = vertex_binds();

        // S0: bind buf_a @ 0 twice -> only 1 Metal setVertexBuffer call.
        pass.set_vertex_buffer(0, buf_a.slice(..));
        assert_eq!(vertex_binds() - base, 1);
        pass.set_vertex_buffer(0, buf_a.slice(..));
        assert_eq!(vertex_binds() - base, 1, "identical buffer+offset must dedup");
        pass.draw(0..4, 0..1);

        // S1: same buffer, different offset (32) -> 2nd bind; repeating dedups.
        pass.set_vertex_buffer(0, buf_a.slice(32..));
        assert_eq!(vertex_binds() - base, 2);
        pass.set_vertex_buffer(0, buf_a.slice(32..));
        assert_eq!(vertex_binds() - base, 2, "identical non-zero offset must dedup");
        pass.draw(0..4, 0..1);

        // S2: different buffer buf_b @ 0 -> 3rd bind; repeating dedups.
        pass.set_vertex_buffer(0, buf_b.slice(..));
        assert_eq!(vertex_binds() - base, 3);
        pass.set_vertex_buffer(0, buf_b.slice(..));
        assert_eq!(vertex_binds() - base, 3);
        pass.draw(0..4, 0..1);

        // S3: bind buf_a @ 0 (4th), swap buf_a in place, re-call set_vertex_buffer(0, buf_a @ 0) -> 5th bind!
        // Subsequent draw's rebind() sees buf_a already holds current storage -> stays at 5!
        pass.set_vertex_buffer(0, buf_a.slice(..));
        assert_eq!(vertex_binds() - base, 4);
        let a_yellow: [f32; 8] = [0.6, 0.0, 0.2, 1.0, 1.0, 1.0, 0.0, 1.0];
        assert!(write_in_place(&buf_a, 0, bytemuck::cast_slice(&a_yellow)));
        pass.set_vertex_buffer(0, buf_a.slice(..));
        assert_eq!(vertex_binds() - base, 5, "swapped storage must not be falsely deduped");
        pass.draw(0..4, 0..1);
        assert_eq!(vertex_binds() - base, 5, "rebind() must skip already-current vertex buffer");

        // S4: swap buf_a again WITHOUT calling set_vertex_buffer -> draw()'s rebind() emits 6th bind!
        let a_cyan: [f32; 8] = [0.8, 0.0, 0.2, 1.0, 0.0, 1.0, 1.0, 1.0];
        assert!(write_in_place(&buf_a, 0, bytemuck::cast_slice(&a_cyan)));
        pass.draw(0..4, 0..1);
        assert_eq!(vertex_binds() - base, 6, "rebind() must rebind swapped vertex buffer");

        // Unrelated buffer swap bumps global SWAPS; re-calling set_vertex_buffer with unchanged buf_a dedups!
        pass.set_vertex_buffer(1, unrelated.slice(..));
        assert_eq!(vertex_binds() - base, 7);
        assert!(write_in_place(&unrelated, 0, &[2u8; 32]));
        pass.set_vertex_buffer(0, buf_a.slice(..));
        assert_eq!(vertex_binds() - base, 7, "unrelated buffer swap must not rebind unchanged slot 0");

        // Unbinding a bound slot emits 1 bind; unbinding an already-unbound slot dedups; rebinding emits 1 bind.
        pass.set_vertex_buffer(1, None::<wgpu::BufferSlice<'_>>);
        assert_eq!(vertex_binds() - base, 8);
        pass.set_vertex_buffer(1, None::<wgpu::BufferSlice<'_>>);
        assert_eq!(vertex_binds() - base, 8, "unbinding an already-empty slot must dedup");
        pass.set_vertex_buffer(1, unrelated.slice(..));
        assert_eq!(vertex_binds() - base, 9, "rebinding after None must emit bind");
    }

    const ROW_STRIDE: u32 = 512; // 80 * 4 = 320, rounded up to 256-byte alignment.
    let out = make_buffer(&device, u64::from(ROW_STRIDE) * u64::from(H), B::COPY_DST | B::MAP_READ);
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &out,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ROW_STRIDE), rows_per_image: Some(H) },
        },
        target.size(),
    );
    queue.submit([encoder.finish()]);
    let px = read_buffer(&device, &out);
    let sample = |x: u32| -> [u8; 4] {
        let i = (8 * ROW_STRIDE + x * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    assert_eq!(sample(8), [255, 0, 0, 255], "S0 red from buf_a @ 0");
    assert_eq!(sample(24), [0, 255, 0, 255], "S1 green from buf_a @ 32");
    assert_eq!(sample(40), [0, 0, 255, 255], "S2 blue from buf_b @ 0");
    assert_eq!(sample(56), [255, 255, 0, 255], "S3 yellow from swapped buf_a @ 0");
    assert_eq!(sample(72), [0, 255, 255, 255], "S4 cyan from rebind()-swapped buf_a @ 0");
}

#[test]
fn windfoil_r8_render_target_uses_shared_storage_and_zero_blits() {
    use objc2_metal::{MTLDevice, MTLGPUFamily, MTLResource, MTLStorageMode};
    use super::super::resource::MetalTexture;
    use wgpu::TextureUsages as U;

    let (device, queue) = gpu();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    if !shared.device.supportsFamily(MTLGPUFamily::Apple1) {
        return;
    }
    shared.set_shared_textures(true);

    let blits_before = shared.blit_encoders();
    let atlas = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glyph atlas"),
        size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let mtl = atlas.as_custom::<MetalTexture>().unwrap();
    assert_eq!(mtl.raw.raw.as_ref().unwrap().storageMode(), MTLStorageMode::Shared);
    assert!(mtl.raw.is_shared());
    assert!(!mtl.raw.is_lazy(), "Shared R8Unorm atlas is CPU-zeroed on creation, not lazy-cleared");

    // Render into the Shared R8Unorm atlas (like Windfoil FillPass), then upload a CPU icon rect
    // via Staging::write_texture_rect — zero MTLBlitCommandEncoders created.
    let view = atlas.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("windfoil fill"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.5, g: 0.0, b: 0.0, a: 1.0 }), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    queue.submit([encoder.finish()]);

    let staging = rune_staging::Staging::new(&device, &queue);
    let patch = vec![200u8; 16 * 16];
    staging.write_texture_rect(&atlas, 8, 8, 16, 16, &patch);
    assert_eq!(staging.stats().direct, 1, "Shared R8Unorm atlas upload must go direct via replaceRegion");
    assert_eq!(staging.stats().chunks, 0, "no staging chunks allocated for direct atlas write");
    assert_eq!(shared.blit_encoders(), blits_before, "Windfoil Shared R8Unorm atlas must create 0 blit encoders");

    // StoreOp::Discard marks the Shared render target uninitialized so a follow-up LoadOp::Load
    // promotes to Clear(0) rather than exposing discarded contents.
    let mut discard_enc = device.create_command_encoder(&Default::default());
    {
        let _pass = discard_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("discard r8"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Discard },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    queue.submit([discard_enc.finish()]);
    assert!(mtl.raw.lazy_init.as_ref().is_some_and(|l| l.has_uninit()), "StoreOp::Discard marks Shared R8 target for clear");
    let mut reload_enc = device.create_command_encoder(&Default::default());
    {
        let _pass = reload_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("reload r8"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    queue.submit([reload_enc.finish()]);
    assert!(!mtl.raw.lazy_init.as_ref().is_some_and(|l| l.has_uninit()), "follow-up Load promoted to Clear(0) and cleared flag");
    assert_eq!(shared.blit_encoders(), blits_before, "StoreOp::Discard cycle must still create 0 blit encoders");
}
