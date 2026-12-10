use super::tests::make_sample_runecap;
use super::*;
use crate::rewind::capture::{MAX_CAPTURE_ELEMENTS, TimelineDelta, TimelineElement, TimelineFrame};

#[test]
fn viewer_jump_index_handles_large_distinct_jump_frame_and_caps_undeclared_live_state() {
    // 1. Frame with 4,096 distinct jumping elements plus a duplicate ID builds linearly and
    //    preserves first-seen deduplicated order.
    let n = 4_096u32;
    let mut cap = make_sample_runecap(0, 0, None, Vec::new(), Vec::new());
    cap.timeline_elements = (1..=n)
        .map(|id| TimelineElement {
            id,
            static_name: None,
            initial_q: Some([0, 0, 1000, 1000, 1000]),
        })
        .collect();
    let mut deltas: Vec<TimelineDelta> = (1..=n)
        .map(|id| TimelineDelta {
            id,
            mask: 0b00010,
            values: [0, 5000, 0, 0, 0],
            jump: true,
        })
        .collect();
    // Duplicate jump on element 1 must not be duplicated in element_ids.
    deltas.push(TimelineDelta {
        id: 1,
        mask: 0b00010,
        values: [0, 5200, 0, 0, 0],
        jump: true,
    });
    cap.timeline_frames = vec![TimelineFrame {
        rel_ms: 0.0,
        deltas,
    }];
    cap.coverage.observed_frames = 1;
    cap.coverage.retained_frames = 1;
    cap.coverage.observed_elements = u64::from(n);
    cap.coverage.retained_elements = n;

    let analysis = CaptureAnalysis::from_runecap(cap);
    assert_eq!(analysis.suspicious_frames().len(), 1);
    match &analysis.suspicious_frames()[0].kind {
        SuspiciousKind::GeometryJump { element_ids, .. } => {
            assert_eq!(element_ids.len(), n as usize);
            assert_eq!(element_ids[0], 1);
            assert_eq!(element_ids[(n - 1) as usize], n);
        }
        other => panic!("expected GeometryJump, got {other:?}"),
    }

    // 2. Direct in-memory `from_runecap` with deltas beyond `MAX_CAPTURE_ELEMENTS` caps live
    //    state size and keeps checkpoint memory within `MAX_CHECKPOINT_BYTES`.
    let mut cap2 = make_sample_runecap(0, 0, None, Vec::new(), Vec::new());
    cap2.timeline_elements.clear();
    let frame0_deltas: Vec<TimelineDelta> = (1..=MAX_CAPTURE_ELEMENTS)
        .map(|id| TimelineDelta {
            id,
            mask: 0b00001,
            values: [100, 0, 0, 0, 0],
            jump: false,
        })
        .collect();
    let frame1_deltas: Vec<TimelineDelta> = (1..=64u32)
        .map(|offset| TimelineDelta {
            id: MAX_CAPTURE_ELEMENTS + offset,
            mask: 0b00001,
            values: [200, 0, 0, 0, 0],
            jump: false,
        })
        .collect();
    cap2.timeline_frames = vec![
        TimelineFrame {
            rel_ms: -16.67,
            deltas: frame0_deltas,
        },
        TimelineFrame {
            rel_ms: 0.0,
            deltas: frame1_deltas,
        },
    ];
    cap2.coverage.observed_frames = 2;
    cap2.coverage.retained_frames = 2;
    cap2.coverage.observed_elements = 0;
    cap2.coverage.retained_elements = 0;

    let analysis2 = CaptureAnalysis::from_runecap(cap2);
    assert_eq!(
        analysis2.frame_elements(1).len(),
        MAX_CAPTURE_ELEMENTS as usize
    );
    assert!(analysis2.checkpoint_bytes() <= MAX_CHECKPOINT_BYTES);
}
