use super::*;
use crate::clock::{FrameIndex, FrameRate, RationalTime};

#[test]
fn gop_index_normalizes_and_binary_searches_enclosing_keyframes() {
    let idx = GopIndex::from_timestamps([
        RationalTime::from_secs(6),
        RationalTime::from_secs(-2),
        RationalTime::from_secs(0),
        RationalTime::from_secs(2),
        RationalTime::from_secs(2),
        RationalTime::from_secs(4),
    ]);
    assert_eq!(idx.len(), 4);
    assert_eq!(
        idx.keyframes().iter().map(|k| k.pts).collect::<Vec<_>>(),
        vec![
            RationalTime::from_secs(0),
            RationalTime::from_secs(2),
            RationalTime::from_secs(4),
            RationalTime::from_secs(6),
        ]
    );

    let r0 = idx.gop_for(RationalTime::from_millis(1_999)).unwrap();
    assert_eq!(r0.gop_index, 0);
    assert_eq!(r0.keyframe_pts, RationalTime::from_secs(0));
    assert_eq!(r0.next_keyframe_pts, Some(RationalTime::from_secs(2)));

    let r1 = idx.gop_for(RationalTime::from_secs(2)).unwrap();
    assert_eq!(r1.gop_index, 1);
    assert_eq!(r1.keyframe_pts, RationalTime::from_secs(2));
    assert_eq!(r1.next_keyframe_pts, Some(RationalTime::from_secs(4)));

    let r_last = idx.gop_for(RationalTime::from_secs(15)).unwrap();
    assert_eq!(r_last.gop_index, 3);
    assert_eq!(r_last.keyframe_pts, RationalTime::from_secs(6));
    assert_eq!(r_last.next_keyframe_pts, None);
}

#[test]
fn gop_index_from_fractional_ntsc_frame_rate_stays_exact() {
    let idx = GopIndex::from_frame_rate(FrameRate::NTSC_23_976, 48, 144);
    assert_eq!(idx.len(), 3);
    assert_eq!(idx.keyframes()[0].frame_index, Some(FrameIndex::new(0)));
    assert_eq!(idx.keyframes()[1].frame_index, Some(FrameIndex::new(48)));
    assert_eq!(idx.keyframes()[2].frame_index, Some(FrameIndex::new(96)));
    assert_eq!(
        idx.keyframes()[1].pts,
        FrameRate::NTSC_23_976.frame_time(FrameIndex::new(48))
    );
}

#[test]
fn plan_gop_batches_groups_unsorted_and_duplicate_timestamps_into_single_passes() {
    let index = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(10));
    let requested = [
        RationalTime::from_millis(4_500), // slot 0 -> GOP 2 (4s)
        RationalTime::from_millis(500),   // slot 1 -> GOP 0 (0s)
        RationalTime::from_millis(1_200), // slot 2 -> GOP 0 (0s)
        RationalTime::from_millis(4_000), // slot 3 -> GOP 2 (4s, keyframe)
        RationalTime::from_millis(500),   // slot 4 -> duplicate of slot 1
        RationalTime::from_millis(-250),  // slot 5 -> invalid
        RationalTime::from_millis(4_900), // slot 6 -> GOP 2 (4s)
    ];

    let plan = plan_gop_batches(&requested, &index, DEFAULT_FALLBACK_GOP_WINDOW);
    assert_eq!(plan.total_slots, 7);
    assert_eq!(plan.unique_timestamps, 5);
    assert_eq!(plan.invalid_slots, vec![5]);
    assert_eq!(plan.batches.len(), 2);
    assert_eq!(plan.total_seeks(), 2);
    assert_eq!(plan.seeks_saved(), 3);

    // GOP 0: keyframe at 0s, strictly ascending targets [0.5s, 1.2s].
    let b0 = &plan.batches[0];
    assert_eq!(b0.gop_index, 0);
    assert_eq!(b0.seek_pts, RationalTime::from_secs(0));
    assert_eq!(b0.next_keyframe_pts, Some(RationalTime::from_secs(2)));
    assert_eq!(b0.target_count(), 2);
    assert_eq!(b0.slot_count(), 3);
    assert_eq!(b0.seeks_saved(), 1);
    assert_eq!(b0.targets[0].pts, RationalTime::from_millis(500));
    assert_eq!(b0.targets[0].slots, vec![1, 4]);
    assert!(!b0.targets[0].is_keyframe);
    assert_eq!(b0.targets[1].pts, RationalTime::from_millis(1_200));
    assert_eq!(b0.targets[1].slots, vec![2]);

    // GOP 2: keyframe at 4s, strictly ascending targets [4.0s, 4.5s, 4.9s].
    let b1 = &plan.batches[1];
    assert_eq!(b1.gop_index, 2);
    assert_eq!(b1.seek_pts, RationalTime::from_secs(4));
    assert_eq!(b1.first_target_pts(), Some(RationalTime::from_secs(4)));
    assert_eq!(b1.last_target_pts(), Some(RationalTime::from_millis(4_900)));
    assert_eq!(b1.seeks_saved(), 2);
    assert!(b1.targets[0].is_keyframe);
    assert_eq!(b1.targets[0].slots, vec![3]);
    assert_eq!(b1.targets[1].slots, vec![0]);
    assert_eq!(b1.targets[2].slots, vec![6]);
}

#[test]
fn unknown_gop_index_groups_by_fallback_window_and_orders_for_viewport() {
    let ts = [
        RationalTime::from_millis(200),
        RationalTime::from_millis(900),
        RationalTime::from_millis(1_800),
        RationalTime::from_millis(4_100),
        RationalTime::from_millis(4_900),
        RationalTime::from_millis(9_000),
    ];

    let plan = plan_gop_batches(&ts, &GopIndex::unknown(), RationalTime::from_secs(2));
    assert_eq!(plan.batches.len(), 3);
    assert_eq!(plan.batches[0].target_count(), 3);
    assert_eq!(plan.batches[1].target_count(), 2);
    assert_eq!(plan.batches[2].target_count(), 1);
    assert_eq!(plan.seeks_saved(), 3);

    // Viewport centered at 4.5s decodes batch 1 first, then batch 0, then batch 2.
    let order = plan.batch_order_for_viewport(RationalTime::from_millis(4_500));
    assert_eq!(order, vec![1, 0, 2]);

    // Disabling fallback grouping puts each unique timestamp in its own batch.
    let ungrouped = plan_gop_batches(&ts, &GopIndex::unknown(), RationalTime::ZERO);
    assert_eq!(ungrouped.batches.len(), 6);
    assert_eq!(ungrouped.seeks_saved(), 0);
}