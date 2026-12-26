use crate::types::{VertexAttribute, VertexBufferLayout, VertexFormat, VertexStepMode};

use super::{
    MAX_BUFFERS, MAX_COLOR_ATTACHMENTS, try_vertex_slot, validate_render_pipeline_bounds,
};

fn layout(attributes: &[VertexAttribute]) -> VertexBufferLayout<'_> {
    VertexBufferLayout {
        array_stride: 16,
        step_mode: VertexStepMode::Vertex,
        attributes,
    }
}

#[test]
fn try_vertex_slot_maps_in_bounds_and_rejects_underflow() {
    assert_eq!(MAX_BUFFERS, 31);
    assert_eq!(MAX_COLOR_ATTACHMENTS, 8);
    assert_eq!(try_vertex_slot(0), Some(30));
    assert_eq!(try_vertex_slot(1), Some(29));
    assert_eq!(try_vertex_slot(7), Some(23));
    assert_eq!(try_vertex_slot(30), Some(0));
    assert_eq!(try_vertex_slot(31), None);
    assert_eq!(try_vertex_slot(32), None);
    assert_eq!(try_vertex_slot(u32::MAX), None);
}

#[test]
fn validates_color_target_count_against_device_and_metal_cap() {
    // 0..=8 accepted when device supports 8.
    assert!(validate_render_pipeline_bounds("p", 0, 8, &[]).is_ok());
    assert!(validate_render_pipeline_bounds("p", 8, 8, &[]).is_ok());
    // 9 rejected even if caller passes a limit larger than Metal's 8-slot array.
    let err = validate_render_pipeline_bounds("p", 9, 8, &[]).unwrap_err();
    assert!(err.contains("p:") && err.contains("9 color targets") && err.contains("maximum 8"), "{err}");
    let clamped = validate_render_pipeline_bounds("p", 9, 16, &[]).unwrap_err();
    assert!(clamped.contains("maximum 8"), "{clamped}");
    // Respects tighter device limit (e.g. Apple1 / lowered required_limits = 4).
    assert!(validate_render_pipeline_bounds("p", 4, 4, &[]).is_ok());
    let apple1 = validate_render_pipeline_bounds("p", 5, 4, &[]).unwrap_err();
    assert!(apple1.contains("5 color targets") && apple1.contains("maximum 4"), "{apple1}");
}

#[test]
fn validates_vertex_buffer_count_up_to_max_buffers() {
    let attrs = [VertexAttribute {
        format: VertexFormat::Float32x4,
        offset: 0,
        shader_location: 0,
    }];
    let exact: Vec<Option<VertexBufferLayout<'_>>> = (0..MAX_BUFFERS)
        .map(|i| (i == MAX_BUFFERS - 1).then(|| layout(&attrs)))
        .collect();
    assert!(validate_render_pipeline_bounds("vb_ok", 1, 8, &exact).is_ok());

    let too_many_none: Vec<Option<VertexBufferLayout<'_>>> = vec![None; MAX_BUFFERS + 1];
    let err = validate_render_pipeline_bounds("vb_none", 1, 8, &too_many_none).unwrap_err();
    assert!(err.contains("vb_none:") && err.contains("32 vertex buffers") && err.contains("maximum 31"), "{err}");

    let mut too_many_some = too_many_none;
    too_many_some[MAX_BUFFERS] = Some(layout(&attrs));
    let err = validate_render_pipeline_bounds("vb_some", 1, 8, &too_many_some).unwrap_err();
    assert!(err.contains("32 vertex buffers"), "{err}");
}

#[test]
fn validates_vertex_attribute_shader_location_bounds() {
    let ok_attrs = [
        VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 },
        VertexAttribute { format: VertexFormat::Float32x2, offset: 8, shader_location: 30 },
    ];
    assert!(validate_render_pipeline_bounds("attr_ok", 1, 8, &[Some(layout(&ok_attrs))]).is_ok());

    for bad_loc in [31u32, 32, 64, u32::MAX] {
        let bad_attrs = [VertexAttribute {
            format: VertexFormat::Float32x4,
            offset: 0,
            shader_location: bad_loc,
        }];
        let buffers = [None, Some(layout(&bad_attrs))];
        let err = validate_render_pipeline_bounds("attr_bad", 1, 8, &buffers).unwrap_err();
        assert!(
            err.contains("attr_bad:")
                && err.contains("slot 1")
                && err.contains(&format!("shader_location {bad_loc}"))
                && err.contains("maximum 30"),
            "unexpected error for location {bad_loc}: {err}",
        );
    }
}
