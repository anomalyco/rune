//! Regression tests for `PresentBridge` base-stream synchronization (`splice_base_instances` and
//! `insert_base_instances_at_capture`): `base_marks` alignment, armed pose resets, unsigned
//! saturating offset shifts, and scroll-chrome `base_thumb_slot` tracking.

use std::sync::Arc;

use bytemuck::Zeroable as _;
use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, KIND_RECT, NO_CLIP};

use super::super::PresentBridge;
use crate::composite::CompositeShift;
use crate::content::{LayerContentKey, RetainedLayerContent};
use crate::geom::{PopulatedRange, PresentRect};
use crate::pose::{
    ArmedPoseLayer, ArmedScrollChrome, PaintedCoverage, PoseFastPathEffect, PoseFastPathState,
    VerticalNativeChromeSpec,
};
use crate::types::{
    DeviceGeneration, FrameId, RetainedLayerId, SceneGeneration, SurfaceGeneration,
    TargetGeneration,
};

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

fn chrome_with_thumb(base_thumb_slot: Option<u32>) -> ArmedScrollChrome {
    ArmedScrollChrome {
        spec: VerticalNativeChromeSpec {
            viewport_size: [220.0, 160.0],
            max_scroll: [0.0, 320.0],
            strip_width: 8.0,
            thumb_width: 4.0,
            widest_width: 4.0,
            edge_gap: 2.0,
            top_offset: 0.0,
            end_offset: 0.0,
            inset: 4.0,
            min_thumb: 32.0,
            clear_border: 2.0,
            device_pixels: 1.0,
            gutter: false,
            centered: false,
            thumb_only: false,
            rtl: false,
        },
        outer_origin: [0.0, 0.0],
        pinh_dxy: [0.0, 0.0],
        pinh_rigid: [0.0, 0.0],
        hit_clip_pt: NO_CLIP,
        dpi_scale: 1.0,
        arm_logical_scroll_y: 0.0,
        arm_base_scroll_y: 0.0,
        overlay: true,
        track_node: NodeId(100),
        slot_node: NodeId(101),
        thumb_node: NodeId(102),
        press_node: NodeId(103),
        base_thumb_slot,
        thumb_template: base_thumb_slot.map(|_| tagged_inst(999.0)),
    }
}

fn make_content(id: u64, z_slot: usize, base_thumb_slot: Option<u32>) -> RetainedLayerContent {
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
        painted_coverage: PaintedCoverage::default(),
        virtual_window: None,
        scroll_chrome: Some(chrome_with_thumb(base_thumb_slot)),
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        stationary_targets: Default::default(),
        has_stationary_targets: false,
        content_hash: id,
    }
}

fn arm_bridge(bridge: &mut PresentBridge) {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let armed = ArmedPoseLayer {
        layer_id: RetainedLayerId(1),
        layer_generation: TargetGeneration(1),
        root_node: NodeId(1),
        content_key: LayerContentKey(1),
        scene_gen: SceneGeneration(1),
        surface_gen: SurfaceGeneration(1),
        device_gen: DeviceGeneration(1),
        viewport: vp,
        dpi_scale: 1.0,
        base_bounds: vp,
        prefix_end: 1,
        retained_len: 1,
        total_instances: 4,
        base_scroll_offset: Vec2::ZERO,
        painted_coverage: PaintedCoverage::proven(
            PopulatedRange::vertical(0.0, 1_000.0),
            vp,
            false,
            0,
            false,
        ),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        atlas_epoch: 1,
        binding_epoch: 1,
        last_frame_id: FrameId(1),
        last_scroll_offset: Vec2::ZERO,
        last_translation: Vec2::ZERO,
    };
    assert_eq!(bridge.commit_armed_pose(armed), PoseFastPathEffect::None);
    assert!(matches!(bridge.pose_state(), PoseFastPathState::Armed(_)));
    bridge.last_applied_chrome = Some((NodeId(1), 42));
    bridge.saved_base_fingerprint = Some(bridge.compute_base_fingerprint());
}

fn new_bridge() -> PresentBridge {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    PresentBridge::new(vp, 1.0, true, false, rune_core::time::now())
}

#[test]
fn splice_same_len_updates_marks_for_none_and_short_buffers_and_resets_pose() {
    let mut bridge = new_bridge();
    bridge.has_base_stream = true;
    bridge.base_instances = vec![tagged_inst(1.0), tagged_inst(2.0), tagged_inst(3.0), tagged_inst(4.0)];
    bridge.base_marks = Some(vec![10, 20, 30, 40]);
    bridge.contents = vec![
        make_content(1, 0, Some(0)),
        make_content(2, 0, Some(1)),
        make_content(3, 0, Some(3)),
    ];
    arm_bridge(&mut bridge);

    bridge.splice_base_instances(1, 3, &[tagged_inst(20.0), tagged_inst(30.0)], None);
    assert_eq!(tags(&bridge.base_instances), vec![1.0, 20.0, 30.0, 4.0]);
    assert_eq!(bridge.base_marks, Some(vec![10, 0, 0, 40]));
    assert_eq!(bridge.contents[0].scroll_chrome.unwrap().base_thumb_slot, Some(0));
    assert_eq!(bridge.contents[1].scroll_chrome.unwrap().base_thumb_slot, None);
    assert_eq!(bridge.contents[2].scroll_chrome.unwrap().base_thumb_slot, Some(3));
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);
    assert_eq!(bridge.last_applied_chrome, None);
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = Some(vec![7]);
    arm_bridge(&mut bridge);
    bridge.splice_base_instances(1, 2, &[tagged_inst(98.0)], Some(55));
    assert_eq!(tags(&bridge.base_instances), vec![1.0, 98.0, 30.0, 4.0]);
    assert_eq!(bridge.base_marks, Some(vec![7, 55, 0, 0]));
    assert_eq!(
        bridge.base_marks.as_ref().unwrap().len(),
        bridge.base_instances.len()
    );
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);

    bridge.base_marks = Some(vec![1, 2, 3, 4, 99]);
    arm_bridge(&mut bridge);
    bridge.splice_base_instances(0, 1, &[tagged_inst(8.0)], Some(12));
    assert_eq!(bridge.base_marks, Some(vec![12, 2, 3, 4]));
    assert_eq!(bridge.contents[0].scroll_chrome.unwrap().base_thumb_slot, None);

    bridge.base_marks = None;
    arm_bridge(&mut bridge);
    bridge.splice_base_instances(0, 1, &[tagged_inst(5.0)], Some(99));
    assert_eq!(bridge.base_marks, None);
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);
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
    bridge.contents = vec![
        make_content(1, 1, Some(2)),
        make_content(2, 3, Some(3)),
        make_content(3, 3, Some(u32::MAX)),
    ];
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
    arm_bridge(&mut bridge);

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
    assert_eq!(bridge.contents[0].scroll_chrome.unwrap().base_thumb_slot, None);
    assert_eq!(bridge.contents[1].z_slot, 5);
    assert_eq!(bridge.contents[1].scroll_chrome.unwrap().base_thumb_slot, Some(5));
    assert_eq!(bridge.contents[2].z_slot, 5);
    assert_eq!(
        bridge.contents[2].scroll_chrome.unwrap().base_thumb_slot,
        Some(u32::MAX)
    );
    assert_eq!(bridge.spliced_captures[0].0, 1);
    assert_eq!(bridge.spliced_captures[1].0, 5);
    assert_eq!(bridge.shifts.entries[0].z_slot, 1);
    assert_eq!(bridge.shifts.entries[1].z_slot, 5);
    assert_eq!(bridge.base_surface_offsets, vec![2, 5, u32::MAX]);
    assert_eq!(bridge.base_shader_offsets, vec![0, 5, u32::MAX]);
    assert_eq!(bridge.base_mask_offsets, vec![1, 6, u32::MAX]);
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);

    bridge.base_marks = Some(vec![10, 20, 30, 40, 50, 60]);
    bridge.base_surface_offsets = vec![1, 5, u32::MAX];
    bridge.contents[0].scroll_chrome.as_mut().unwrap().base_thumb_slot = Some(2);
    arm_bridge(&mut bridge);
    bridge.splice_base_instances(2, 5, &[tagged_inst(77.0)], Some(88));
    assert_eq!(tags(&bridge.base_instances), vec![0.0, 10.0, 77.0, 3.0]);
    assert_eq!(bridge.base_marks, Some(vec![10, 20, 88, 60]));
    assert_eq!(bridge.contents[0].z_slot, 1);
    assert_eq!(bridge.contents[0].scroll_chrome.unwrap().base_thumb_slot, None);
    assert_eq!(bridge.contents[1].z_slot, 3);
    assert_eq!(bridge.contents[1].scroll_chrome.unwrap().base_thumb_slot, Some(3));
    assert_eq!(bridge.contents[2].z_slot, 3);
    assert_eq!(
        bridge.contents[2].scroll_chrome.unwrap().base_thumb_slot,
        Some(u32::MAX - 2)
    );
    assert_eq!(bridge.base_surface_offsets, vec![1, 3, u32::MAX - 2]);
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);
}

#[test]
fn splice_saturates_usize_max_and_ignores_invalid_ranges() {
    let mut bridge = new_bridge();
    bridge.base_instances = vec![tagged_inst(1.0), tagged_inst(2.0), tagged_inst(3.0)];
    bridge.contents = vec![make_content(1, usize::MAX, Some(u32::MAX))];
    bridge.spliced_captures = vec![(usize::MAX, 0, 0, 1)];
    bridge.shifts.entries = vec![CompositeShift {
        z_slot: usize::MAX,
        surface_slot: 0,
        inserted: 1,
    }];
    arm_bridge(&mut bridge);

    bridge.splice_base_instances(0, 1, &[tagged_inst(9.0)], Some(1));
    assert!(matches!(bridge.pose_state(), PoseFastPathState::Armed(_)));

    bridge.has_base_stream = true;
    bridge.splice_base_instances(2, 1, &[tagged_inst(9.0)], Some(1));
    bridge.splice_base_instances(1, 4, &[tagged_inst(9.0)], Some(1));
    assert!(matches!(bridge.pose_state(), PoseFastPathState::Armed(_)));

    bridge.splice_base_instances(0, 0, &[tagged_inst(8.0), tagged_inst(9.0)], None);
    assert_eq!(bridge.contents[0].z_slot, usize::MAX);
    assert_eq!(
        bridge.contents[0].scroll_chrome.unwrap().base_thumb_slot,
        Some(u32::MAX)
    );
    assert_eq!(bridge.spliced_captures[0].0, usize::MAX);
    assert_eq!(bridge.shifts.entries[0].z_slot, usize::MAX);

    bridge.splice_base_instances(0, 3, &[tagged_inst(7.0)], None);
    assert_eq!(bridge.contents[0].z_slot, usize::MAX - 2);
}

#[test]
fn insert_at_capture_syncs_marks_shifts_chrome_thumb_slots_and_resets_pose() {
    let mut bridge = new_bridge();
    bridge.has_base_stream = true;
    bridge.base_instances = vec![
        tagged_inst(0.0),
        tagged_inst(1.0),
        tagged_inst(2.0),
        tagged_inst(3.0),
    ];
    bridge.base_marks = Some(vec![9]);
    bridge.contents = vec![
        make_content(1, 1, Some(1)),
        make_content(2, 2, Some(2)),
        make_content(3, 2, Some(u32::MAX)),
    ];
    bridge.spliced_captures = vec![(1, 0, 0, 1), (2, 1, 0, 1), (2, 2, 0, 1)];
    bridge.base_surface_offsets = vec![1, 2, u32::MAX - 1];
    bridge.base_shader_offsets = vec![0, 2];
    bridge.base_mask_offsets = vec![2, u32::MAX];
    arm_bridge(&mut bridge);

    bridge.insert_base_instances_at_capture(2, 2, &[tagged_inst(50.0), tagged_inst(51.0)], None);
    assert_eq!(tags(&bridge.base_instances), vec![0.0, 1.0, 50.0, 51.0, 2.0, 3.0]);
    assert_eq!(bridge.base_marks, Some(vec![9, 0, 0, 0, 0, 0]));
    assert_eq!(
        bridge.base_marks.as_ref().unwrap().len(),
        bridge.base_instances.len()
    );
    assert_eq!(bridge.contents[0].z_slot, 1);
    assert_eq!(bridge.contents[0].scroll_chrome.unwrap().base_thumb_slot, Some(1));
    assert_eq!(bridge.contents[1].z_slot, 2);
    assert_eq!(bridge.contents[1].scroll_chrome.unwrap().base_thumb_slot, Some(4));
    assert_eq!(bridge.contents[2].z_slot, 4);
    assert_eq!(
        bridge.contents[2].scroll_chrome.unwrap().base_thumb_slot,
        Some(u32::MAX)
    );
    assert_eq!(bridge.spliced_captures[0].0, 1);
    assert_eq!(bridge.spliced_captures[1].0, 2);
    assert_eq!(bridge.spliced_captures[2].0, 4);
    assert_eq!(bridge.base_surface_offsets, vec![1, 4, u32::MAX]);
    assert_eq!(bridge.base_shader_offsets, vec![0, 4]);
    assert_eq!(bridge.base_mask_offsets, vec![4, u32::MAX]);
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);
    assert_eq!(bridge.last_applied_chrome, None);
    assert!(bridge.saved_base_fingerprint.is_none());

    bridge.base_marks = Some(vec![1, 2, 3, 4, 5, 6, 99, 100]);
    arm_bridge(&mut bridge);
    bridge.insert_base_instances_at_capture(1, 0, &[tagged_inst(60.0)], Some(77));
    assert_eq!(bridge.base_marks, Some(vec![1, 77, 2, 3, 4, 5, 6]));
    assert_eq!(
        bridge.base_marks.as_ref().unwrap().len(),
        bridge.base_instances.len()
    );
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);

    bridge.base_marks = None;
    arm_bridge(&mut bridge);
    bridge.insert_base_instances_at_capture(0, 0, &[], Some(1));
    bridge.insert_base_instances_at_capture(99, 0, &[tagged_inst(1.0)], Some(1));
    assert!(matches!(bridge.pose_state(), PoseFastPathState::Armed(_)));
    bridge.insert_base_instances_at_capture(0, 0, &[tagged_inst(1.0)], Some(1));
    assert_eq!(bridge.base_marks, None);
    assert_eq!(bridge.pose_state(), &PoseFastPathState::Full);
}
