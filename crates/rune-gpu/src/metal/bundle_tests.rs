//! Live macOS Apple Silicon parity and validation tests for native Metal indirect draws
//! (`draw_indirect`, `draw_indexed_indirect`, `multi_draw_indirect`,
//! `multi_draw_indexed_indirect`, `INDIRECT_FIRST_INSTANCE`), `dispatch_workgroups_indirect`,
//! and recorded/replayed render bundles (`RenderBundleEncoder`, `RenderBundle`,
//! `RenderPass::execute_bundles`) compared against `wgpu`'s Metal backend (#4572).

use std::num::{NonZeroU32, NonZeroU64};

use wgpu::{
    BufferUsages as B, Features as F, IndexFormat, ShaderStages as S, TextureFormat as Tf,
    TextureUsages as T,
};

use super::device::fault;
use super::custom_test::instance;

const W: u32 = 32;
const H: u32 = 16;
const ROW_BYTES: u32 = 256;

fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(instance().request_adapter(&Default::default())).expect("native Metal adapter")
}

fn wgpu_adapter() -> wgpu::Adapter {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::METAL;
    rune_core::task::block_on(wgpu::Instance::new(desc).request_adapter(&Default::default()))
        .expect("wgpu Metal adapter")
}

fn device_desc(features: F, max_immediate_size: u32) -> wgpu::DeviceDescriptor<'static> {
    let mut limits = wgpu::Limits::default();
    limits.max_immediate_size = max_immediate_size;
    wgpu::DeviceDescriptor {
        label: Some("indirect-bundle-test"),
        required_features: features,
        required_limits: limits,
        ..Default::default()
    }
}

fn open_pair(features: F, imm: u32) -> ((wgpu::Device, wgpu::Queue), (wgpu::Device, wgpu::Queue)) {
    let desc = device_desc(features, imm);
    (
        rune_core::task::block_on(native_adapter().request_device(&desc)).expect("native device"),
        rune_core::task::block_on(wgpu_adapter().request_device(&desc)).expect("wgpu device"),
    )
}

fn open_native(features: F, imm: u32) -> (wgpu::Device, wgpu::Queue) {
    rune_core::task::block_on(native_adapter().request_device(&device_desc(features, imm)))
        .expect("native device")
}

fn buf(device: &wgpu::Device, size: u64, usage: B) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: None, size, usage, mapped_at_creation: false })
}

fn buf_init(device: &wgpu::Device, queue: &wgpu::Queue, usage: B, bytes: &[u8]) -> wgpu::Buffer {
    let b = buf(device, bytes.len() as u64, usage | B::COPY_DST);
    queue.write_buffer(&b, 0, bytes);
    b
}

fn tex_2d(device: &wgpu::Device, format: Tf, width: u32, height: u32, samples: u32, usage: T) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: samples,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn color_clear(view: &wgpu::TextureView) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        resolve_target: None,
        depth_slice: None,
        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
    }
}

fn clear_pass<'e>(enc: &'e mut wgpu::CommandEncoder, view: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(color_clear(view))],
        ..Default::default()
    })
}

fn readback_rgba(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture) -> Vec<u8> {
    let size = tex.size();
    let out = buf(device, u64::from(ROW_BYTES) * u64::from(size.height), B::COPY_DST | B::MAP_READ);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &out,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ROW_BYTES), rows_per_image: None },
        },
        size,
    );
    queue.submit([enc.finish()]);
    out.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = out.slice(..).get_mapped_range().unwrap();
    let mut pixels = Vec::with_capacity((size.width * size.height * 4) as usize);
    for y in 0..size.height {
        let row = (y * ROW_BYTES) as usize;
        pixels.extend_from_slice(&mapped[row..row + (size.width * 4) as usize]);
    }
    drop(mapped);
    out.unmap();
    pixels
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

fn assert_pixels_eq(label: &str, got: &[u8], want: &[u8]) {
    assert_eq!(got.len(), want.len(), "{label}: buffer length mismatch");
    if got != want {
        let pos = got.iter().zip(want).position(|(a, b)| a != b).unwrap();
        let px = pos / 4;
        panic!(
            "{label}: first diff at pixel ({},{}) byte {pos}: native={:?} wgpu={:?}",
            px % W as usize,
            px / W as usize,
            &got[px * 4..px * 4 + 4],
            &want[px * 4..px * 4 + 4],
        );
    }
}

const INSTANCE_QUAD_WGSL: &str = r#"
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) color: vec4<f32> }
@vertex fn vs(@location(0) xy: vec2<f32>, @location(1) rect: vec4<f32>, @location(2) color: vec4<f32>) -> VOut {
    let p = rect.xy + xy * rect.zw;
    return VOut(vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0), color);
}
@fragment fn fs(i: VOut) -> @location(0) vec4<f32> { return i.color; }
"#;

const FLAT_QUAD_WGSL: &str = r#"
@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u) * 4.0 - 1.0, f32(vi >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 0.25, 0.0, 1.0); }
"#;

fn instance_quad_pipeline(device: &wgpu::Device, format: Tf, samples: u32) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("inst-quad"),
        source: wgpu::ShaderSource::Wgsl(INSTANCE_QUAD_WGSL.into()),
    });
    let v_attrs = [wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
    let i_attrs = [
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 1 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 2 },
    ];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("inst-quad-pipe"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[
                Some(wgpu::VertexBufferLayout { array_stride: 8, step_mode: wgpu::VertexStepMode::Vertex, attributes: &v_attrs }),
                Some(wgpu::VertexBufferLayout { array_stride: 32, step_mode: wgpu::VertexStepMode::Instance, attributes: &i_attrs }),
            ],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
        depth_stencil: None,
        multisample: wgpu::MultisampleState { count: samples, mask: !0, alpha_to_coverage_enabled: false },
        multiview_mask: None,
        cache: None,
    })
}

fn flat_pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, format: Tf, depth: bool) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: wgpu::VertexState { module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: depth.then(|| wgpu::DepthStencilState {
            format: Tf::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[test]
fn indirect_feature_advertisement_matches_wgpu_metal() {
    let ours = native_adapter();
    let theirs = wgpu_adapter();
    assert_eq!(
        ours.features().contains(F::INDIRECT_FIRST_INSTANCE),
        theirs.features().contains(F::INDIRECT_FIRST_INSTANCE),
    );
    assert!(ours.features().contains(F::INDIRECT_FIRST_INSTANCE));
    assert!(!ours.features().contains(F::MULTI_DRAW_INDIRECT_COUNT));
    assert!(ours.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION));
}

#[test]
fn draw_indirect_and_multi_draw_indirect_match_wgpu() {
    let run = |device: &wgpu::Device, queue: &wgpu::Queue| -> Vec<u8> {
        let pipe = instance_quad_pipeline(device, Tf::Rgba8Unorm, 1);
        // 2 dummy vertices so `first_vertex = 2` is exercised.
        let verts: [[f32; 2]; 8] = [
            [-9.0, -9.0], [-9.0, -9.0],
            [0.0, 0.0], [1.0, 0.0], [0.0, 1.0],
            [1.0, 0.0], [1.0, 1.0], [0.0, 1.0],
        ];
        let instances: [[f32; 8]; 4] = [
            [0.0, 0.0, 0.25, 1.0, 1.0, 0.0, 0.0, 1.0],
            [0.25, 0.0, 0.25, 1.0, 0.0, 1.0, 0.0, 1.0],
            [0.5, 0.0, 0.25, 1.0, 0.0, 0.0, 1.0, 1.0],
            [0.75, 0.0, 0.25, 1.0, 1.0, 1.0, 0.0, 1.0],
        ];
        let vb = buf_init(device, queue, B::VERTEX, bytemuck::cast_slice(&verts));
        let inst_b = buf_init(device, queue, B::VERTEX, bytemuck::cast_slice(&instances));
        let args = [
            wgpu::wgt::DrawIndirectArgs { vertex_count: 6, instance_count: 1, first_vertex: 2, first_instance: 0 },
            wgpu::wgt::DrawIndirectArgs { vertex_count: 6, instance_count: 1, first_vertex: 2, first_instance: 1 },
            wgpu::wgt::DrawIndirectArgs { vertex_count: 6, instance_count: 0, first_vertex: 2, first_instance: 2 },
            wgpu::wgt::DrawIndirectArgs { vertex_count: 6, instance_count: 1, first_vertex: 2, first_instance: 3 },
        ];
        let mut raw = vec![0u8; 4];
        raw.extend_from_slice(bytemuck::cast_slice(&args));
        let indirect = buf_init(device, queue, B::INDIRECT, &raw);

        let target = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
        let view = target.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = clear_pass(&mut enc, &view);
            pass.set_pipeline(&pipe);
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.set_vertex_buffer(1, inst_b.slice(..));
            pass.draw_indirect(&indirect, 4);
            pass.multi_draw_indirect(&indirect, 4, 0);
            pass.multi_draw_indirect(&indirect, 20, 3);
        }
        queue.submit([enc.finish()]);
        readback_rgba(device, queue, &target)
    };

    let ((nd, nq), (wd, wq)) = open_pair(F::INDIRECT_FIRST_INSTANCE, 0);
    let (got, want) = (run(&nd, &nq), run(&wd, &wq));
    assert_pixels_eq("draw_indirect+multi_draw_indirect", &got, &want);
    assert_eq!(pixel(&got, W, 4, 8), [255, 0, 0, 255]);
    assert_eq!(pixel(&got, W, 12, 8), [0, 255, 0, 255]);
    assert_eq!(pixel(&got, W, 20, 8), [0, 0, 0, 255]);
    assert_eq!(pixel(&got, W, 28, 8), [255, 255, 0, 255]);
}

/// Core #4572 scenario: compute culling (launched via `dispatch_workgroups_indirect`) writes
/// `DrawIndexedIndirectArgs` into an `INDIRECT | STORAGE` buffer; the following render pass draws
/// survivors with Uint16 + Uint32, non-zero index offsets, `first_index`, negative `base_vertex`,
/// non-zero `first_instance`, `multi_draw_indexed_indirect`, and `draw_indexed_indirect`.
#[test]
fn compute_cull_to_draw_indexed_indirect_and_multi_match_wgpu() {
    const CULL_WGSL: &str = r#"
struct IndexedArgs { index_count: u32, instance_count: u32, first_index: u32, base_vertex: i32, first_instance: u32 }
@group(0) @binding(0) var<storage, read_write> args: array<IndexedArgs>;
@compute @workgroup_size(1)
fn main() {
    args[0] = IndexedArgs(6u, 1u, 2u, 1, 0u);
    args[1] = IndexedArgs(6u, 0u, 2u, 1, 1u);
    args[2] = IndexedArgs(6u, 1u, 8u, -1, 2u);
    args[3] = IndexedArgs(6u, 1u, 1u, 1, 3u);
}
"#;

    let run = |device: &wgpu::Device, queue: &wgpu::Queue| -> Vec<u8> {
        let cs = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cull"),
            source: wgpu::ShaderSource::Wgsl(CULL_WGSL.into()),
        });
        let cull_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("cull-pipe"),
            layout: None,
            module: &cs,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let render_pipe = instance_quad_pipeline(device, Tf::Rgba8Unorm, 1);

        let verts: [[f32; 2]; 5] = [[-9.0, -9.0], [0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let instances: [[f32; 8]; 4] = [
            [0.0, 0.0, 0.25, 1.0, 1.0, 0.0, 0.5, 1.0],
            [0.25, 0.0, 0.25, 1.0, 0.0, 1.0, 0.0, 1.0],
            [0.5, 0.0, 0.25, 1.0, 0.0, 0.5, 1.0, 1.0],
            [0.75, 0.0, 0.25, 1.0, 1.0, 0.8, 0.0, 1.0],
        ];
        // 16 elements (32 bytes) to satisfy Queue::write_buffer's 4-byte COPY_BUFFER_ALIGNMENT.
        let idx16: [u16; 16] = [99, 88, 77, 0, 1, 2, 1, 3, 2, 2, 3, 4, 3, 5, 4, 0];
        let idx32: [u32; 8] = [99, 88, 0, 1, 2, 1, 3, 2];

        let vb = buf_init(device, queue, B::VERTEX, bytemuck::cast_slice(&verts));
        let inst_b = buf_init(device, queue, B::VERTEX, bytemuck::cast_slice(&instances));
        let ib16 = buf_init(device, queue, B::INDEX, bytemuck::cast_slice(&idx16));
        let ib32 = buf_init(device, queue, B::INDEX, bytemuck::cast_slice(&idx32));
        let indirect = buf(device, 4 * 20, B::STORAGE | B::INDIRECT);
        let dispatch_buf = buf_init(
            device,
            queue,
            B::INDIRECT,
            bytemuck::bytes_of(&wgpu::wgt::DispatchIndirectArgs { x: 1, y: 1, z: 1 }),
        );
        let cull_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &cull_pipe.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: indirect.as_entire_binding() }],
        });

        let target = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
        let view = target.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut cpass = enc.begin_compute_pass(&Default::default());
            cpass.set_pipeline(&cull_pipe);
            cpass.set_bind_group(0, &cull_bg, &[]);
            cpass.dispatch_workgroups_indirect(&dispatch_buf, 0);
        }
        {
            let mut rpass = clear_pass(&mut enc, &view);
            rpass.set_pipeline(&render_pipe);
            rpass.set_vertex_buffer(0, vb.slice(..));
            rpass.set_vertex_buffer(1, inst_b.slice(..));
            rpass.set_index_buffer(ib16.slice(2..), IndexFormat::Uint16);
            rpass.multi_draw_indexed_indirect(&indirect, 0, 3);
            rpass.set_index_buffer(ib32.slice(4..), IndexFormat::Uint32);
            rpass.draw_indexed_indirect(&indirect, 60);
        }
        queue.submit([enc.finish()]);
        readback_rgba(device, queue, &target)
    };

    let ((nd, nq), (wd, wq)) = open_pair(F::INDIRECT_FIRST_INSTANCE, 0);
    let (got, want) = (run(&nd, &nq), run(&wd, &wq));
    assert_pixels_eq("compute->draw_indexed_indirect", &got, &want);
    assert_ne!(pixel(&got, W, 4, 8), [0, 0, 0, 255]);
    assert_eq!(pixel(&got, W, 12, 8), [0, 0, 0, 255]);
    assert_ne!(pixel(&got, W, 20, 8), [0, 0, 0, 255]);
    assert_ne!(pixel(&got, W, 28, 8), [0, 0, 0, 255]);
}

/// CPU buffer swaps across consecutive submits keep each recorded indirect draw reading its own snapshot.
#[test]
fn indirect_buffer_cpu_swap_across_frames_matches_wgpu() {
    let run = |device: &wgpu::Device, queue: &wgpu::Queue| -> (Vec<u8>, Vec<u8>) {
        let pipe = instance_quad_pipeline(device, Tf::Rgba8Unorm, 1);
        let verts: [[f32; 2]; 6] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let instances: [[f32; 8]; 2] = [
            [0.0, 0.0, 0.5, 1.0, 1.0, 0.0, 0.0, 1.0],
            [0.5, 0.0, 0.5, 1.0, 0.0, 0.0, 1.0, 1.0],
        ];
        let vb = buf_init(device, queue, B::VERTEX, bytemuck::cast_slice(&verts));
        let inst_b = buf_init(device, queue, B::VERTEX, bytemuck::cast_slice(&instances));
        let indirect = buf(device, 16, B::INDIRECT | B::COPY_DST);
        let t1 = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
        let t2 = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);

        for (first_instance, tex) in [(0u32, &t1), (1u32, &t2)] {
            let a = wgpu::wgt::DrawIndirectArgs { vertex_count: 6, instance_count: 1, first_vertex: 0, first_instance };
            queue.write_buffer(&indirect, 0, bytemuck::bytes_of(&a));
            let v = tex.create_view(&Default::default());
            let mut enc = device.create_command_encoder(&Default::default());
            {
                let mut p = clear_pass(&mut enc, &v);
                p.set_pipeline(&pipe);
                p.set_vertex_buffer(0, vb.slice(..));
                p.set_vertex_buffer(1, inst_b.slice(..));
                p.draw_indirect(&indirect, 0);
            }
            queue.submit([enc.finish()]);
        }
        (readback_rgba(device, queue, &t1), readback_rgba(device, queue, &t2))
    };

    let ((nd, nq), (wd, wq)) = open_pair(F::INDIRECT_FIRST_INSTANCE, 0);
    let ((g1, g2), (w1, w2)) = (run(&nd, &nq), run(&wd, &wq));
    assert_pixels_eq("swap frame 1", &g1, &w1);
    assert_pixels_eq("swap frame 2", &g2, &w2);
}

/// Full `RenderBundle` parity: dynamic-offset uniforms, immediates, direct/indexed/indirect/
/// indexed-indirect draws, dropping user handles before replay, uniform buffer update between
/// frames, empty `execute_bundles`, and dynamic scissor inheritance.
#[test]
fn render_bundle_replay_retention_and_dynamic_state_match_wgpu() {
    const DYN_IMM_WGSL: &str = r#"
struct Imm { rect: vec4<f32> }
var<immediate> imm: Imm;
@group(0) @binding(0) var<uniform> color: vec4<f32>;
@vertex fn vs(@location(0) xy: vec2<f32>) -> @builtin(position) vec4<f32> {
    let p = imm.rect.xy + xy * imm.rect.zw;
    return vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return color; }
"#;

    let run = |device: &wgpu::Device, queue: &wgpu::Queue| -> (Vec<u8>, Vec<u8>) {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dyn-imm"),
            source: wgpu::ShaderSource::Wgsl(DYN_IMM_WGSL.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: S::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None, bind_group_layouts: &[Some(&bgl)], immediate_size: 16,
        });
        let v_attrs = [wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
        let dyn_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("dyn-pipe"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module, entry_point: Some("vs"), compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 8, step_mode: wgpu::VertexStepMode::Vertex, attributes: &v_attrs,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
                targets: &[Some(Tf::Rgba8Unorm.into())],
            }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
            multiview_mask: None, cache: None,
        });

        let align = device.limits().min_uniform_buffer_offset_alignment as usize;
        let mut udata = vec![0u8; align * 2];
        udata[..16].copy_from_slice(bytemuck::cast_slice(&[1.0f32, 0.0, 0.0, 1.0]));
        udata[align..align + 16].copy_from_slice(bytemuck::cast_slice(&[0.0f32, 1.0, 0.0, 1.0]));
        let ubuf = buf_init(device, queue, B::UNIFORM, &udata);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &ubuf, offset: 0, size: NonZeroU64::new(16),
                }),
            }],
        });

        let verts: [[f32; 2]; 6] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx16: [u16; 6] = [0, 1, 2, 1, 4, 2];
        let vb = buf_init(device, queue, B::VERTEX, bytemuck::cast_slice(&verts));
        let ib = buf_init(device, queue, B::INDEX, bytemuck::cast_slice(&idx16));
        let d_args = buf_init(device, queue, B::INDIRECT, bytemuck::bytes_of(&wgpu::wgt::DrawIndirectArgs {
            vertex_count: 6, instance_count: 1, first_vertex: 0, first_instance: 0,
        }));
        let i_args = buf_init(device, queue, B::INDIRECT, bytemuck::bytes_of(&wgpu::wgt::DrawIndexedIndirectArgs {
            index_count: 6, instance_count: 1, first_index: 0, base_vertex: 0, first_instance: 0,
        }));

        let bundle = {
            let mut rbe = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
                label: Some("main-bundle"), color_formats: &[Some(Tf::Rgba8Unorm)],
                depth_stencil: None, sample_count: 1, multiview: None,
            });
            rbe.set_bind_group(0, &bg, &[0]);
            rbe.set_pipeline(&dyn_pipe);
            rbe.set_vertex_buffer(0, vb.slice(..));
            rbe.set_index_buffer(ib.slice(..), IndexFormat::Uint16);
            rbe.set_immediates(0, bytemuck::cast_slice(&[0.0f32, 0.0, 0.25, 1.0]));
            rbe.draw(0..6, 0..1);
            rbe.set_bind_group(0, &bg, &[align as u32]);
            rbe.set_immediates(0, bytemuck::cast_slice(&[0.25f32, 0.0, 0.25, 1.0]));
            rbe.draw_indexed(0..6, 0, 0..1);
            rbe.set_bind_group(0, &bg, &[0]);
            rbe.set_immediates(0, bytemuck::cast_slice(&[0.5f32, 0.0, 0.25, 1.0]));
            rbe.draw_indirect(&d_args, 0);
            rbe.set_bind_group(0, &bg, &[align as u32]);
            rbe.set_immediates(0, bytemuck::cast_slice(&[0.75f32, 0.0, 0.25, 1.0]));
            rbe.draw_indexed_indirect(&i_args, 0);
            rbe.finish(&wgpu::RenderBundleDescriptor { label: Some("main-bundle") })
        };
        drop((dyn_pipe, bg, vb, ib, d_args, i_args, pl, bgl, module));

        let t1 = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
        let v1 = t1.create_view(&Default::default());
        let mut e1 = device.create_command_encoder(&Default::default());
        {
            let mut p = clear_pass(&mut e1, &v1);
            p.set_scissor_rect(0, 0, W, H / 2);
            p.execute_bundles(std::iter::empty::<&wgpu::RenderBundle>());
            p.execute_bundles([&bundle]);
        }
        queue.submit([e1.finish()]);

        queue.write_buffer(&ubuf, 0, bytemuck::cast_slice(&[0.0f32, 1.0, 1.0, 1.0]));
        let t2 = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
        let v2 = t2.create_view(&Default::default());
        let mut e2 = device.create_command_encoder(&Default::default());
        {
            let mut p = clear_pass(&mut e2, &v2);
            p.execute_bundles([&bundle]);
        }
        queue.submit([e2.finish()]);
        (readback_rgba(device, queue, &t1), readback_rgba(device, queue, &t2))
    };

    let ((nd, nq), (wd, wq)) = open_pair(F::IMMEDIATES, 16);
    let ((g1, g2), (w1, w2)) = (run(&nd, &nq), run(&wd, &wq));
    assert_pixels_eq("bundle frame 1 (scissored)", &g1, &w1);
    assert_pixels_eq("bundle frame 2 (updated uniform)", &g2, &w2);
    assert_eq!(pixel(&g1, W, 4, 2), [255, 0, 0, 255]);
    assert_eq!(pixel(&g1, W, 4, 12), [0, 0, 0, 255]);
    assert_eq!(pixel(&g1, W, 12, 2), [0, 255, 0, 255]);
    assert_eq!(pixel(&g2, W, 4, 12), [0, 255, 255, 255]);
    assert_eq!(pixel(&g2, W, 20, 12), [0, 255, 255, 255]);
}

/// Depth read-only + MSAA 4x + MRT (`None` hole) + lazy-init texture read inside a bundle.
#[test]
fn render_bundle_depth_msaa_mrt_and_lazy_texture_match_wgpu() {
    const SAMPLE_WGSL: &str = r#"
@group(0) @binding(0) var t: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.5, 1.0);
}
struct Out { @location(0) c0: vec4<f32>, @location(2) c2: vec4<f32> }
@fragment fn fs() -> Out {
    let z = textureLoad(t, vec2<i32>(0, 0), 0);
    return Out(vec4<f32>(0.2 + z.r, 0.4 + z.g, 0.8 + z.b, 1.0), vec4<f32>(1.0 - z.a, 0.5, 0.25, 1.0));
}
"#;

    let run = |device: &wgpu::Device, queue: &wgpu::Queue| -> (Vec<u8>, Vec<u8>) {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mrt-msaa"), source: wgpu::ShaderSource::Wgsl(SAMPLE_WGSL.into()),
        });
        let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mrt-pipe"), layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
                targets: &[Some(Tf::Rgba8Unorm.into()), None, Some(Tf::Rgba8Unorm.into())],
            }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: Tf::Depth32Float, depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(), bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: 4, mask: !0, alpha_to_coverage_enabled: false },
            multiview_mask: None, cache: None,
        });

        let uninit = tex_2d(device, Tf::Rgba8Unorm, 4, 4, 1, T::RENDER_ATTACHMENT | T::TEXTURE_BINDING);
        let uninit_v = uninit.create_view(&Default::default());
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None, layout: &pipe.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&uninit_v) }],
        });

        let mut rbe = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
            label: Some("ro-depth-mrt"),
            color_formats: &[Some(Tf::Rgba8Unorm), None, Some(Tf::Rgba8Unorm)],
            depth_stencil: Some(wgpu::RenderBundleDepthStencil {
                format: Tf::Depth32Float, depth_read_only: true, stencil_read_only: true,
            }),
            sample_count: 4, multiview: None,
        });
        rbe.set_pipeline(&pipe);
        rbe.set_bind_group(0, &bg, &[]);
        rbe.draw(0..3, 0..1);
        let bundle = rbe.finish(&Default::default());

        let m0 = tex_2d(device, Tf::Rgba8Unorm, W, H, 4, T::RENDER_ATTACHMENT);
        let r0 = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
        let m2 = tex_2d(device, Tf::Rgba8Unorm, W, H, 4, T::RENDER_ATTACHMENT);
        let r2 = tex_2d(device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
        let depth = tex_2d(device, Tf::Depth32Float, W, H, 4, T::RENDER_ATTACHMENT);
        let (m0v, r0v, m2v, r2v, dv) = (
            m0.create_view(&Default::default()), r0.create_view(&Default::default()),
            m2.create_view(&Default::default()), r2.create_view(&Default::default()),
            depth.create_view(&Default::default()),
        );
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &m0v, resolve_target: Some(&r0v), depth_slice: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Discard },
                    }),
                    None,
                    Some(wgpu::RenderPassColorAttachment {
                        view: &m2v, resolve_target: Some(&r2v), depth_slice: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Discard },
                    }),
                ],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &dv,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            p.execute_bundles([&bundle]);
        }
        queue.submit([enc.finish()]);
        (readback_rgba(device, queue, &r0), readback_rgba(device, queue, &r2))
    };

    let ((nd, nq), (wd, wq)) = open_pair(F::empty(), 0);
    let ((g0, g2), (w0, w2)) = (run(&nd, &nq), run(&wd, &wq));
    assert_pixels_eq("mrt0+msaa4+lazy", &g0, &w0);
    assert_pixels_eq("mrt2+msaa4+lazy", &g2, &w2);
}

/// State isolation across pass -> bundle A -> bundle B -> pass, including resetting
/// `unclipped_depth` (`MTLDepthClipMode::Clamp`) and `depth_stencil` across boundaries.
#[test]
fn render_bundle_state_isolation_between_pass_and_bundles() {
    const DEPTH_WGSL: &str = r#"
var<immediate> z_rgb: vec4<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, z_rgb.x, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(z_rgb.yzw, 1.0); }
"#;

    let (device, queue) = open_native(F::IMMEDIATES | F::DEPTH_CLIP_CONTROL, 16);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("iso"), source: wgpu::ShaderSource::Wgsl(DEPTH_WGSL.into()),
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None, bind_group_layouts: &[], immediate_size: 16,
    });
    let make_pipe = |unclipped: bool| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None, layout: Some(&pl),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(Tf::Rgba8Unorm.into())],
        }),
        primitive: wgpu::PrimitiveState { unclipped_depth: unclipped, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: Tf::Depth32Float, depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: Default::default(), bias: Default::default(),
        }),
        multisample: Default::default(), multiview_mask: None, cache: None,
    });
    let unclipped_pipe = make_pipe(true);
    let clipped_pipe = make_pipe(false);
    let rbe_desc = wgpu::RenderBundleEncoderDescriptor {
        label: None,
        color_formats: &[Some(Tf::Rgba8Unorm)],
        depth_stencil: Some(wgpu::RenderBundleDepthStencil {
            format: Tf::Depth32Float, depth_read_only: false, stencil_read_only: true,
        }),
        sample_count: 1, multiview: None,
    };

    // Bundle A: unclipped z=1.5 clamps to 1.0 -> passes LessEqual -> green.
    let mut a = device.create_render_bundle_encoder(&rbe_desc);
    a.set_pipeline(&unclipped_pipe);
    a.set_immediates(0, bytemuck::cast_slice(&[1.5f32, 0.0, 1.0, 0.0]));
    a.draw(0..3, 0..1);
    let bundle_a = a.finish(&Default::default());

    // Bundle B: clipped z=1.5 must be clipped (must NOT inherit Clamp from A).
    let mut b = device.create_render_bundle_encoder(&rbe_desc);
    b.set_pipeline(&clipped_pipe);
    b.set_immediates(0, bytemuck::cast_slice(&[1.5f32, 1.0, 0.0, 0.0]));
    b.draw(0..3, 0..1);
    let bundle_b = b.finish(&Default::default());

    let color = tex_2d(&device, Tf::Rgba8Unorm, W, H, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
    let depth = tex_2d(&device, Tf::Depth32Float, W, H, 1, T::RENDER_ATTACHMENT);
    let (cv, dv) = (color.create_view(&Default::default()), depth.create_view(&Default::default()));
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(color_clear(&cv))],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &dv,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        p.set_pipeline(&unclipped_pipe);
        p.execute_bundles([&bundle_a, &bundle_b]);
        // Pass pipeline is unbound after execute_bundles: draw does nothing.
        p.set_immediates(0, bytemuck::cast_slice(&[0.2f32, 0.0, 0.0, 1.0]));
        p.draw(0..3, 0..1);
    }
    queue.submit([enc.finish()]);
    assert_eq!(pixel(&readback_rgba(&device, &queue, &color), W, 8, 8), [0, 255, 0, 255]);

    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut no_pipe = device.create_render_bundle_encoder(&rbe_desc);
    no_pipe.draw(0..3, 0..1);
    drop(no_pipe.finish(&Default::default()));
    assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));
}

/// Comprehensive validation error-scope checks for indirect draws and render bundles (zero panics,
/// silent OOM propagation, and clean queue recovery).
#[test]
fn indirect_and_render_bundle_validation_reports_errors_without_panicking() {
    let (device, queue) = open_native(F::IMMEDIATES, 16);
    let (other_device, _) = open_native(F::empty(), 0);

    let flat_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("flat"), source: wgpu::ShaderSource::Wgsl(FLAT_QUAD_WGSL.into()),
    });
    let pipe = flat_pipeline(&device, &flat_mod, Tf::Rgba8Unorm, false);
    let bgra_pipe = flat_pipeline(&device, &flat_mod, Tf::Bgra8Unorm, false);
    let depth_write_pipe = flat_pipeline(&device, &flat_mod, Tf::Rgba8Unorm, true);

    let tex = tex_2d(&device, Tf::Rgba8Unorm, 4, 4, 1, T::RENDER_ATTACHMENT | T::COPY_SRC);
    let view = tex.create_view(&Default::default());
    let depth = tex_2d(&device, Tf::Depth32Float, 4, 4, 1, T::RENDER_ATTACHMENT);
    let dview = depth.create_view(&Default::default());

    let no_indirect = buf(&device, 64, B::STORAGE | B::VERTEX);
    let good_indirect = buf(&device, 32, B::INDIRECT);
    let good_idx = buf(&device, 16, B::INDEX);
    let good_vtx = buf(&device, 16, B::VERTEX);
    let foreign_indirect = buf(&other_device, 32, B::INDIRECT);

    macro_rules! expect_pass_err {
        ($label:expr, |$p:ident| $body:expr) => {{
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let mut enc = device.create_command_encoder(&Default::default());
            {
                let mut $p = clear_pass(&mut enc, &view);
                $body;
            }
            let err = rune_core::task::block_on(scope.pop());
            assert!(matches!(err, Some(wgpu::Error::Validation { .. })), "{}: got {err:?}", $label);
        }};
    }

    macro_rules! expect_rbe_err {
        ($label:expr, $desc:expr, |$r:ident| $body:expr) => {{
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let mut $r = device.create_render_bundle_encoder(&$desc);
            $body;
            drop($r.finish(&Default::default()));
            let err = rune_core::task::block_on(scope.pop());
            assert!(matches!(err, Some(wgpu::Error::Validation { .. })), "{}: got {err:?}", $label);
        }};
    }

    // 1. RenderPass indirect draw validation.
    expect_pass_err!("missing INDIRECT", |p| { p.set_pipeline(&pipe); p.draw_indirect(&no_indirect, 0); });
    expect_pass_err!("misaligned draw_indirect", |p| { p.set_pipeline(&pipe); p.draw_indirect(&good_indirect, 2); });
    expect_pass_err!("oob draw_indirect", |p| { p.set_pipeline(&pipe); p.draw_indirect(&good_indirect, 20); });
    expect_pass_err!("oob draw_indexed_indirect", |p| {
        p.set_pipeline(&pipe);
        p.set_index_buffer(good_idx.slice(..), IndexFormat::Uint16);
        p.draw_indexed_indirect(&good_indirect, 16);
    });
    expect_pass_err!("multi_draw count 0 offset > size", |p| { p.set_pipeline(&pipe); p.multi_draw_indirect(&good_indirect, 36, 0); });
    expect_pass_err!("multi_draw overrun", |p| { p.set_pipeline(&pipe); p.multi_draw_indirect(&good_indirect, 0, 3); });
    expect_pass_err!("draw_indirect without pipeline", |p| p.draw_indirect(&good_indirect, 0));
    expect_pass_err!("draw_indexed_indirect without index buffer", |p| { p.set_pipeline(&pipe); p.draw_indexed_indirect(&good_indirect, 0); });
    expect_pass_err!("cross-device indirect buffer", |p| { p.set_pipeline(&pipe); p.draw_indirect(&foreign_indirect, 0); });
    expect_pass_err!("multi_draw_indexed_indirect_count unsupported", |p| {
        p.set_pipeline(&pipe);
        p.multi_draw_indexed_indirect_count(&good_indirect, 0, &good_indirect, 0, 1);
    });

    // 2. ComputePass cross-device dispatch_workgroups_indirect validation.
    {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut cp = enc.begin_compute_pass(&Default::default());
            cp.dispatch_workgroups_indirect(&foreign_indirect, 0);
        }
        assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));
    }

    // 3. RenderBundleEncoder descriptor validation (never panics).
    let bad_descs = [
        ("empty", wgpu::RenderBundleEncoderDescriptor { label: None, color_formats: &[], depth_stencil: None, sample_count: 1, multiview: None }),
        ("depth in color", wgpu::RenderBundleEncoderDescriptor { label: None, color_formats: &[Some(Tf::Depth32Float)], depth_stencil: None, sample_count: 1, multiview: None }),
        ("non-renderable", wgpu::RenderBundleEncoderDescriptor { label: None, color_formats: &[Some(Tf::Rgb9e5Ufloat)], depth_stencil: None, sample_count: 1, multiview: None }),
        ("color in depth", wgpu::RenderBundleEncoderDescriptor { label: None, color_formats: &[], depth_stencil: Some(wgpu::RenderBundleDepthStencil { format: Tf::Rgba8Unorm, depth_read_only: false, stencil_read_only: false }), sample_count: 1, multiview: None }),
        ("sample_count 3", wgpu::RenderBundleEncoderDescriptor { label: None, color_formats: &[Some(Tf::Rgba8Unorm)], depth_stencil: None, sample_count: 3, multiview: None }),
        ("multiview", wgpu::RenderBundleEncoderDescriptor { label: None, color_formats: &[Some(Tf::Rgba8Unorm)], depth_stencil: None, sample_count: 1, multiview: NonZeroU32::new(1) }),
    ];
    for (label, d) in bad_descs {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let bad_bundle = device.create_render_bundle_encoder(&d).finish(&Default::default());
        assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })), "{label}");
        expect_pass_err!(label, |p| p.execute_bundles([&bad_bundle]));
    }

    let rgba_desc = wgpu::RenderBundleEncoderDescriptor {
        label: None, color_formats: &[Some(Tf::Rgba8Unorm)], depth_stencil: None, sample_count: 1, multiview: None,
    };
    let ro_depth_desc = wgpu::RenderBundleEncoderDescriptor {
        label: None, color_formats: &[Some(Tf::Rgba8Unorm)],
        depth_stencil: Some(wgpu::RenderBundleDepthStencil { format: Tf::Depth32Float, depth_read_only: true, stencil_read_only: true }),
        sample_count: 1, multiview: None,
    };

    // 4. Dropping an unfinished encoder is harmless.
    drop(device.create_render_bundle_encoder(&rgba_desc));

    // 5. Recording validation (reported on finish).
    expect_rbe_err!("bad pipeline format", rgba_desc, |r| r.set_pipeline(&bgra_pipe));
    expect_rbe_err!("depth write in ro bundle", ro_depth_desc, |r| r.set_pipeline(&depth_write_pipe));
    expect_rbe_err!("draw_indexed no index buf", rgba_desc, |r| { r.set_pipeline(&pipe); r.draw_indexed(0..3, 0, 0..1); });
    expect_rbe_err!("draw_indexed oob", rgba_desc, |r| {
        r.set_pipeline(&pipe); r.set_index_buffer(good_idx.slice(..), IndexFormat::Uint32); r.draw_indexed(0..5, 0, 0..1);
    });
    expect_rbe_err!("missing INDEX usage", rgba_desc, |r| r.set_index_buffer(good_vtx.slice(..), IndexFormat::Uint16));
    expect_rbe_err!("missing VERTEX usage", rgba_desc, |r| r.set_vertex_buffer(0, good_idx.slice(..)));
    expect_rbe_err!("vertex slot >= 8", rgba_desc, |r| r.set_vertex_buffer(8, good_vtx.slice(..)));
    expect_rbe_err!("indirect missing INDIRECT", rgba_desc, |r| { r.set_pipeline(&pipe); r.draw_indirect(&no_indirect, 0); });
    expect_rbe_err!("indirect misaligned", rgba_desc, |r| { r.set_pipeline(&pipe); r.draw_indirect(&good_indirect, 2); });
    expect_rbe_err!("immediates no pipeline", rgba_desc, |r| r.set_immediates(0, &[0u8; 4]));

    // 6. Pass compatibility checks.
    let bgra_bundle = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
        label: None, color_formats: &[Some(Tf::Bgra8Unorm)], depth_stencil: None, sample_count: 1, multiview: None,
    }).finish(&Default::default());
    expect_pass_err!("mismatched format", |p| p.execute_bundles([&bgra_bundle]));

    let foreign_bundle = other_device.create_render_bundle_encoder(&rgba_desc).finish(&Default::default());
    expect_pass_err!("cross-device bundle", |p| p.execute_bundles([&foreign_bundle]));

    let rw_depth_bundle = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
        label: None, color_formats: &[Some(Tf::Rgba8Unorm)],
        depth_stencil: Some(wgpu::RenderBundleDepthStencil { format: Tf::Depth32Float, depth_read_only: false, stencil_read_only: true }),
        sample_count: 1, multiview: None,
    }).finish(&Default::default());
    {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(color_clear(&view))],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &dview, depth_ops: None, stencil_ops: None }),
                ..Default::default()
            });
            p.execute_bundles([&rw_depth_bundle]);
        }
        assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));
    }

    // 7. OOM buffer propagates silently without spurious validation errors.
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    device.as_custom::<super::MetalDevice>().unwrap().shared.set_faults(fault::BUFFER);
    let oom_buf = buf(&device, 32, B::INDIRECT | B::INDEX | B::VERTEX);
    assert!(matches!(rune_core::task::block_on(oom_scope.pop()), Some(wgpu::Error::OutOfMemory { .. })));

    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut oom_rbe = device.create_render_bundle_encoder(&rgba_desc);
    oom_rbe.set_pipeline(&pipe);
    oom_rbe.set_vertex_buffer(0, oom_buf.slice(..));
    oom_rbe.set_index_buffer(oom_buf.slice(..), IndexFormat::Uint16);
    oom_rbe.draw_indirect(&oom_buf, 0);
    oom_rbe.draw_indexed_indirect(&oom_buf, 0);
    let oom_bundle = oom_rbe.finish(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut p = clear_pass(&mut enc, &view);
        p.set_pipeline(&pipe);
        p.draw_indirect(&oom_buf, 0);
        p.execute_bundles([&oom_bundle]);
    }
    queue.submit([enc.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(rune_core::task::block_on(val_scope.pop()).is_none());

    // 8. Queue stays healthy after all captured errors.
    let mut ok_rbe = device.create_render_bundle_encoder(&rgba_desc);
    ok_rbe.set_pipeline(&pipe);
    ok_rbe.draw(0..3, 0..1);
    let ok_bundle = ok_rbe.finish(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    clear_pass(&mut enc, &view).execute_bundles([&ok_bundle]);
    queue.submit([enc.finish()]);
    assert_eq!(pixel(&readback_rgba(&device, &queue, &tex), 4, 1, 1), [255, 64, 0, 255]);
}
