use crate::types::{
    ColorTargetState, ColorWrites, DeviceDescriptor, ErrorFilter, InstanceDescriptor,
    MultisampleState, PipelineCompilationOptions, PrimitiveState, RequestAdapterOptions,
    TextureFormat, VertexAttribute, VertexBufferLayout, VertexFormat, VertexStepMode,
};

use super as exports;

fn open_metal() -> Option<exports::Device> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    let (device, _queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()?;
    Some(device)
}

#[test]
fn create_render_pipeline_rejects_out_of_bounds_targets_vertex_slots_and_attributes() {
    let Some(device) = open_metal() else { return };
    let msl = r#"
#include <metal_stdlib>
using namespace metal;
vertex float4 vs_main(uint vid [[vertex_id]]) { return float4(0.0, 0.0, 0.0, 1.0); }
fragment float4 fs_main() { return float4(1.0); }
"#;
    let lib = device
        .raw_metal_device()
        .new_library_with_source(&rune_objc::NSString::from_str(msl), None)
        .expect("compile native MSL shader library");
    let shader = super::resources::ShaderModule {
        raw: std::sync::Arc::new(super::super::shader::ShaderModule::Library {
            library: Ok(lib),
            entries: vec![
                ("vs_main".to_owned(), [1, 1, 1]),
                ("fs_main".to_owned(), [1, 1, 1]),
            ],
        }),
    };
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("bounds_pl"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let rgba8 = ColorTargetState {
        format: TextureFormat::Rgba8Unorm,
        blend: None,
        write_mask: ColorWrites::ALL,
    };

    // > max_color_attachments (9 targets) must report Validation without touching ObjC subscript 8.
    let nine_targets: Vec<Option<ColorTargetState>> = (0..9).map(|_| Some(rgba8.clone())).collect();
    let scope_ct = device.push_error_scope(ErrorFilter::Validation);
    let bad_ct = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("too_many_targets"),
        layout: Some(&pl),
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
            targets: &nine_targets,
        }),
        multiview_mask: None,
        cache: None,
    });
    assert!(bad_ct.raw().is_none(), "9 color targets must return an invalid render pipeline");
    let msg = rune_core::task::block_on(scope_ct.pop())
        .expect("9 color targets must report a validation error")
        .to_string();
    assert!(msg.contains("too_many_targets") && msg.contains("color targets"), "{msg}");

    // > MAX_BUFFERS (32 vertex buffers) must report Validation without vertex_slot(31) underflow.
    let ok_attr = [VertexAttribute {
        format: VertexFormat::Float32x4,
        offset: 0,
        shader_location: 0,
    }];
    let mut thirty_two_vbs: Vec<Option<VertexBufferLayout<'_>>> = vec![None; 32];
    thirty_two_vbs[31] = Some(VertexBufferLayout {
        array_stride: 16,
        step_mode: VertexStepMode::Vertex,
        attributes: &ok_attr,
    });
    let scope_vb = device.push_error_scope(ErrorFilter::Validation);
    let bad_vb = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("too_many_vbs"),
        layout: Some(&pl),
        vertex: exports::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &thirty_two_vbs,
        },
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &[Some(rgba8.clone())],
        }),
        multiview_mask: None,
        cache: None,
    });
    assert!(bad_vb.raw().is_none(), "32 vertex buffers must return an invalid render pipeline");
    let msg = rune_core::task::block_on(scope_vb.pop())
        .expect("32 vertex buffers must report a validation error")
        .to_string();
    assert!(msg.contains("too_many_vbs") && msg.contains("vertex buffers"), "{msg}");

    // shader_location >= MAX_BUFFERS (31) must report Validation without ObjC NSRangeException.
    let bad_attr = [VertexAttribute {
        format: VertexFormat::Float32x4,
        offset: 0,
        shader_location: 31,
    }];
    let scope_attr = device.push_error_scope(ErrorFilter::Validation);
    let bad_loc = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("bad_attr_loc"),
        layout: Some(&pl),
        vertex: exports::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[Some(VertexBufferLayout {
                array_stride: 16,
                step_mode: VertexStepMode::Vertex,
                attributes: &bad_attr,
            })],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &[Some(rgba8)],
        }),
        multiview_mask: None,
        cache: None,
    });
    assert!(bad_loc.raw().is_none(), "shader_location 31 must return an invalid render pipeline");
    let msg = rune_core::task::block_on(scope_attr.pop())
        .expect("shader_location 31 must report a validation error")
        .to_string();
    assert!(msg.contains("bad_attr_loc") && msg.contains("shader_location 31"), "{msg}");
}
