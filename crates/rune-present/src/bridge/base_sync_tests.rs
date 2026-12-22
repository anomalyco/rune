//! Regression tests for `PresentBridge` base-stream synchronization (`splice_base_instances` and
//! `insert_base_instances_at_capture`): `base_marks` alignment, cached fingerprint invalidation, and
//! unsigned saturating offset shifts.

use std::sync::Arc;

use bytemuck::Zeroable as _;
use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, KIND_RECT, NO_CLIP};

use super::super::PresentBridge;
use crate::composite::CompositeShift;
use crate::content::{LayerContentKey, RetainedLayerContent};
use crate::geom::PresentRect;
use crate::types::RetainedLayerId;

fn tagged_inst(tag: f32) -> Instance {
    Instance {
        rect: [tag, 0.0, 10.0, 10.0],
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 0.0],
        ..Instance::zeroed()
    }
}

fn tags(instances: &[Instance]) -> Vec<f32> {
    instances.iter().map(|i| i.rect[0]).collect()
}

fn make_content(id: u64, z_slot: usize) -> RetainedLayerContent {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    RetainedLayerContent {
        key: LayerContentKey(id),
        layer_id: RetainedLayerId(id),
        root_node: NodeId(id),
        base_bounds: vp,
        base_clip: vp,
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: Arc::new(vec![tagged_inst(100.0 + id as f32)]),
        marks: None,
        z_slot,
        surface_slot: 0,
        hit_slot: 0,
        wheel_slot: 0,
        help_slot: 0,
        drop_slot: 0,
        overlay_slot: 0,
        overlay_occluders: Vec::new(),
        occluders_overflowed: false,
        targets: Vec::new(),
        wheel_targets: Vec::new(),
        help_targets: Vec::new(),
        overlay_local_rects: Vec::new(),
        glyph_pages_mask: 0,
        fixed_viewport_box: false,
        has_stationary_targets: false,
        content_hash: id,
    }
}

fn cache_fingerprint(bridge: &mut PresentBridge) {
    bridge.saved_base_fingerprint = Some(bridge.compute_base_fingerprint());
}

fn new_bridge() -> PresentBridge {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    PresentBridge::new(vp, 1.0, true, false, rune_core::time::now())
}

#[test]
fn splice_same_len_updates_marks_for_none_and_short_buffers_and_invalidates_fingerprint() {
    let mut bridge = new_bridge();
    bridge.has_base_stream = true;
    bridge.base_instances = vec![tagged_inst(1.0), tagged_inst(2.0), tagged_inst(3.0), tagged_inst(4.0)];
    bridge.base_marks = Some(vec![10, 20, 30, 40]);
    bridge.contents = vec![make_content(1, 0), make_content(2, 0), make_content(3, 0)];
    cache_fingerprint(&mut bridge);

    bridge.splice_base_instances(1, 3, &[tagged_inst(20.0), tagged_inst(30.0)], None);
    assert_eq!(tags(&bridge.base_instances), vec![1.0, 20.0, 30.0, 4.0]);
    assert_eq!(bridge.base_marks, Some(vec![10, 0, 0, 40]));
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = Some(vec![7]);
    cache_fingerprint(&mut bridge);
    bridge.splice_base_instances(1, 2, &[tagged_inst(98.0)], Some(55));
    assert_eq!(tags(&bridge.base_instances), vec![1.0, 98.0, 30.0, 4.0]);
    assert_eq!(bridge.base_marks, Some(vec![7, 55, 0, 0]));
    assert_eq!(
        bridge.base_marks.as_ref().unwrap().len(),
        bridge.base_instances.len()
    );
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = Some(vec![1, 2, 3, 4, 99]);
    cache_fingerprint(&mut bridge);
    bridge.splice_base_instances(0, 1, &[tagged_inst(8.0)], Some(12));
    assert_eq!(bridge.base_marks, Some(vec![12, 2, 3, 4]));
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = None;
    cache_fingerprint(&mut bridge);
    bridge.splice_base_instances(0, 1, &[tagged_inst(5.0)], Some(99));
    assert_eq!(bridge.base_marks, None);
    assert!(bridge.saved_base_fingerprint.is_none());
}

#[test]
fn splice_grow_and_shrink_sync_marks_shifts_and_saturate_offsets() {
    let mut bridge = new_bridge();
    bridge.has_base_stream = true;
    bridge.base_instances = vec![
        tagged_inst(0.0),
        tagged_inst(1.0),
        tagged_inst(2.0),
        tagged_inst(3.0),
    ];
    bridge.base_marks = Some(vec![1]);
    bridge.contents = vec![make_content(1, 1), make_content(2, 3), make_content(3, 3)];
    bridge.spliced_captures = vec![(1, 0, 0, 2), (3, 1, 0, 5)];
    bridge.shifts.entries = vec![
        CompositeShift {
            z_slot: 1,
            surface_slot: 0,
            inserted: 2,
        },
        CompositeShift {
            z_slot: 3,
            surface_slot: 0,
            inserted: 5,
        },
    ];
    bridge.base_surface_offsets = vec![2, 3, u32::MAX - 1];
    bridge.base_shader_offsets = vec![0, 3, u32::MAX];
    bridge.base_mask_offsets = vec![1, 4, u32::MAX];
    cache_fingerprint(&mut bridge);

    bridge.splice_base_instances(
        1,
        3,
        &[
            tagged_inst(10.0),
            tagged_inst(11.0),
            tagged_inst(12.0),
            tagged_inst(13.0),
        ],
        None,
    );
    assert_eq!(tags(&bridge.base_instances), vec![0.0, 10.0, 11.0, 12.0, 13.0, 3.0]);
    assert_eq!(bridge.base_marks, Some(vec![1, 0, 0, 0, 0, 0]));
    assert_eq!(
        bridge.base_marks.as_ref().unwrap().len(),
        bridge.base_instances.len()
    );
    assert_eq!(bridge.contents[0].z_slot, 1);
    assert_eq!(bridge.contents[1].z_slot, 5);
    assert_eq!(bridge.contents[2].z_slot, 5);
    assert_eq!(bridge.spliced_captures[0].0, 1);
    assert_eq!(bridge.spliced_captures[1].0, 5);
    assert_eq!(bridge.shifts.entries[0].z_slot, 1);
    assert_eq!(bridge.shifts.entries[1].z_slot, 5);
    assert_eq!(bridge.base_surface_offsets, vec![2, 5, u32::MAX]);
    assert_eq!(bridge.base_shader_offsets, vec![0, 5, u32::MAX]);
    assert_eq!(bridge.base_mask_offsets, vec![1, 6, u32::MAX]);
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = Some(vec![10, 20, 30, 40, 50, 60]);
    bridge.base_surface_offsets = vec![1, 5, u32::MAX];
    cache_fingerprint(&mut bridge);
    bridge.splice_base_instances(2, 5, &[tagged_inst(77.0)], Some(88));
    assert_eq!(tags(&bridge.base_instances), vec![0.0, 10.0, 77.0, 3.0]);
    assert_eq!(bridge.base_marks, Some(vec![10, 20, 88, 60]));
    assert_eq!(bridge.contents[0].z_slot, 1);
    assert_eq!(bridge.contents[1].z_slot, 3);
    assert_eq!(bridge.contents[2].z_slot, 3);
    assert_eq!(bridge.base_surface_offsets, vec![1, 3, u32::MAX - 2]);
    assert!(bridge.saved_base_fingerprint.is_none());
}

#[test]
fn splice_saturates_usize_max_and_ignores_invalid_ranges() {
    let mut bridge = new_bridge();
    bridge.base_instances = vec![tagged_inst(1.0), tagged_inst(2.0), tagged_inst(3.0)];
    bridge.contents = vec![make_content(1, usize::MAX)];
    bridge.spliced_captures = vec![(usize::MAX, 0, 0, 1)];
    bridge.shifts.entries = vec![CompositeShift {
        z_slot: usize::MAX,
        surface_slot: 0,
        inserted: 1,
    }];
    cache_fingerprint(&mut bridge);

    bridge.splice_base_instances(0, 1, &[tagged_inst(9.0)], Some(1));
    assert!(bridge.saved_base_fingerprint.is_some());

    bridge.has_base_stream = true;
    bridge.splice_base_instances(2, 1, &[tagged_inst(9.0)], Some(1));
    bridge.splice_base_instances(1, 4, &[tagged_inst(9.0)], Some(1));
    assert!(bridge.saved_base_fingerprint.is_some());

    bridge.splice_base_instances(0, 0, &[tagged_inst(8.0), tagged_inst(9.0)], None);
    assert_eq!(bridge.contents[0].z_slot, usize::MAX);
    assert_eq!(bridge.spliced_captures[0].0, usize::MAX);
    assert_eq!(bridge.shifts.entries[0].z_slot, usize::MAX);
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.splice_base_instances(0, 3, &[tagged_inst(7.0)], None);
    assert_eq!(bridge.contents[0].z_slot, usize::MAX - 2);
}

#[test]
fn insert_at_capture_syncs_marks_and_shifts() {
    let mut bridge = new_bridge();
    bridge.has_base_stream = true;
    bridge.base_instances = vec![
        tagged_inst(0.0),
        tagged_inst(1.0),
        tagged_inst(2.0),
        tagged_inst(3.0),
    ];
    bridge.base_marks = Some(vec![9]);
    bridge.contents = vec![make_content(1, 1), make_content(2, 2), make_content(3, 2)];
    bridge.spliced_captures = vec![(1, 0, 0, 1), (2, 1, 0, 1), (2, 2, 0, 1)];
    bridge.base_surface_offsets = vec![1, 2, u32::MAX - 1];
    bridge.base_shader_offsets = vec![0, 2];
    bridge.base_mask_offsets = vec![2, u32::MAX];
    cache_fingerprint(&mut bridge);

    bridge.insert_base_instances_at_capture(2, 2, &[tagged_inst(50.0), tagged_inst(51.0)], None);
    assert_eq!(tags(&bridge.base_instances), vec![0.0, 1.0, 50.0, 51.0, 2.0, 3.0]);
    assert_eq!(bridge.base_marks, Some(vec![9, 0, 0, 0, 0, 0]));
    assert_eq!(
        bridge.base_marks.as_ref().unwrap().len(),
        bridge.base_instances.len()
    );
    assert_eq!(bridge.contents[0].z_slot, 1);
    assert_eq!(bridge.contents[1].z_slot, 2);
    assert_eq!(bridge.contents[2].z_slot, 4);
    assert_eq!(bridge.spliced_captures[0].0, 1);
    assert_eq!(bridge.spliced_captures[1].0, 2);
    assert_eq!(bridge.spliced_captures[2].0, 4);
    assert_eq!(bridge.base_surface_offsets, vec![1, 4, u32::MAX]);
    assert_eq!(bridge.base_shader_offsets, vec![0, 4]);
    assert_eq!(bridge.base_mask_offsets, vec![4, u32::MAX]);
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = Some(vec![1, 2, 3, 4, 5, 6, 99, 100]);
    cache_fingerprint(&mut bridge);
    bridge.insert_base_instances_at_capture(1, 0, &[tagged_inst(60.0)], Some(77));
    assert_eq!(bridge.base_marks, Some(vec![1, 77, 2, 3, 4, 5, 6]));
    assert_eq!(
        bridge.base_marks.as_ref().unwrap().len(),
        bridge.base_instances.len()
    );
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = None;
    cache_fingerprint(&mut bridge);
    bridge.insert_base_instances_at_capture(0, 0, &[], Some(1));
    bridge.insert_base_instances_at_capture(99, 0, &[tagged_inst(1.0)], Some(1));
    assert!(bridge.saved_base_fingerprint.is_some());
    bridge.insert_base_instances_at_capture(0, 0, &[tagged_inst(1.0)], Some(1));
    assert_eq!(bridge.base_marks, None);
    assert!(bridge.saved_base_fingerprint.is_none());
}
