use std::collections::{BTreeMap, BTreeSet};

use super::math::{find_best_snap, frame_to_x, visible_frame_range};
use super::paint::visible_track_bands;
use super::state::TimelineState;
use super::state::index::{
    IDX_BASE, IDX_MARKERS, IDX_SNAPS, IDX_SPANS, TimelineIndices, hit_frame_bounds,
    snap_frame_bounds,
};
use super::types::{
    ClipDiff, ClipId, ClipSnapshot, ClipTone, Frame, FrameDelta, MarkerId, RippleScope, SnapConfig,
    SnapSource, TimelineClip, TimelineDragKind, TimelineDragTransaction, TimelineHit,
    TimelineMarker, TimelineRejectReason, TimelineTrack, TrackId, sanitize_track_height,
};

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range_usize(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn range_i64(&mut self, lo: i64, hi_excl: i64) -> i64 {
        let span = (hi_excl as i128 - lo as i128) as u64;
        lo.wrapping_add((self.next_u64() % span) as i64)
    }
}

fn naive_hit_test(state: &TimelineState, lane_x: f32, lane_y: f32) -> TimelineHit {
    let frame = state.x_to_frame(lane_x);
    if !lane_y.is_finite() {
        return TimelineHit::Empty { frame };
    }
    let sy = if state.scroll_y.is_finite() { state.scroll_y.max(0.0) } else { 0.0 };
    let content_y = lane_y + sy;
    if !content_y.is_finite() || content_y < 0.0 {
        return TimelineHit::Empty { frame };
    }
    let mut cursor_y = 0.0_f32;
    let mut track_idx = None;
    for (idx, track) in state.tracks.iter().enumerate() {
        let h = sanitize_track_height(track.height);
        if content_y >= cursor_y && content_y < cursor_y + h {
            track_idx = Some(idx);
            break;
        }
        cursor_y += h;
    }
    let Some(track_idx) = track_idx else {
        return TimelineHit::Empty { frame };
    };
    let track_id = state.tracks[track_idx].id.clone();
    let mut exterior = None;
    for clip in state.clips.iter().rev() {
        if clip.track_id != track_id {
            continue;
        }
        let x0 = frame_to_x(clip.start as f64, state.scroll_frame, state.px_per_frame);
        let x1 = frame_to_x(clip.end() as f64, state.scroll_frame, state.px_per_frame);
        if lane_x < x0 - 2.0 || lane_x > x1 + 2.0 {
            continue;
        }
        let width_px = (x1 - x0).max(0.0);
        let handle = state.trim_handle_px.min(width_px / 3.0);
        if lane_x >= x0 && lane_x <= x1 {
            if width_px >= 6.0 && lane_x - x0 <= handle {
                return TimelineHit::ClipTrimStart { track_id, clip_id: clip.id.clone(), frame };
            }
            if width_px >= 6.0 && x1 - lane_x <= handle {
                return TimelineHit::ClipTrimEnd { track_id, clip_id: clip.id.clone(), frame };
            }
            return TimelineHit::ClipBody { track_id, clip_id: clip.id.clone(), frame };
        }
        if exterior.is_none() && width_px >= 6.0 {
            exterior = Some(if lane_x < x0 {
                TimelineHit::ClipTrimStart {
                    track_id: track_id.clone(),
                    clip_id: clip.id.clone(),
                    frame,
                }
            } else {
                TimelineHit::ClipTrimEnd {
                    track_id: track_id.clone(),
                    clip_id: clip.id.clone(),
                    frame,
                }
            });
        }
    }
    exterior.unwrap_or(TimelineHit::TrackEmpty { track_id, frame })
}

fn naive_visible_clip_ids(state: &TimelineState, overscan_px: f32) -> Vec<ClipId> {
    if state.clips.is_empty() || state.tracks.is_empty() {
        return Vec::new();
    }
    let [_, vh] = state.viewport().viewport_size;
    let (vis_start, vis_end) = state.visible_frame_range(overscan_px);
    let vis_tracks: BTreeSet<&TrackId> = visible_track_bands(&state.tracks, state.scroll_y, vh)
        .into_iter()
        .map(|b| &state.tracks[b.track_index].id)
        .collect();
    state
        .clips
        .iter()
        .filter(|c| vis_tracks.contains(&c.track_id) && c.end() >= vis_start && c.start <= vis_end)
        .map(|c| c.id.clone())
        .collect()
}

fn naive_content_end(state: &TimelineState) -> Frame {
    let clip_end = state.clips.iter().map(TimelineClip::end).max().unwrap_or(0);
    let marker_end = state.markers.iter().map(|m| m.frame).max().unwrap_or(0);
    clip_end.max(marker_end)
}

fn naive_validate_drag(
    state: &TimelineState,
    kind: &TimelineDragKind,
    delta: FrameDelta,
) -> (Vec<ClipDiff>, Option<TimelineRejectReason>) {
    let clip = state.clips.iter().find(|c| &c.id == kind.clip_id()).unwrap();
    let mut rejection = if clip.locked {
        Some(TimelineRejectReason::ClipLocked { clip_id: clip.id.clone() })
    } else if let Some(src) = state.tracks.iter().find(|t| t.id == clip.track_id) {
        if src.locked {
            Some(TimelineRejectReason::TrackLocked { track_id: src.id.clone() })
        } else if let TimelineDragKind::Move { target_track_id, .. } = kind {
            match state.tracks.iter().find(|t| &t.id == target_track_id) {
                None => Some(TimelineRejectReason::TargetTrackMissing {
                    track_id: target_track_id.clone(),
                }),
                Some(dst) if dst.locked => {
                    Some(TimelineRejectReason::TrackLocked { track_id: dst.id.clone() })
                }
                Some(_) => None,
            }
        } else {
            None
        }
    } else {
        Some(TimelineRejectReason::TargetTrackMissing { track_id: clip.track_id.clone() })
    };

    let (primary, shift, ripple) = match kind {
        TimelineDragKind::Move { target_track_id, .. } => {
            let after_start = clip.start.saturating_add(delta);
            if rejection.is_none() && after_start < 0 {
                rejection = Some(TimelineRejectReason::NegativeFrame {
                    clip_id: clip.id.clone(),
                    attempted_start: after_start,
                });
            }
            (
                ClipDiff {
                    clip_id: clip.id.clone(),
                    before_track_id: clip.track_id.clone(),
                    after_track_id: target_track_id.clone(),
                    before_start: clip.start,
                    after_start,
                    before_duration: clip.duration,
                    after_duration: clip.duration,
                    before_source_in: clip.source_in,
                    after_source_in: clip.source_in,
                    is_ripple: false,
                },
                0,
                false,
            )
        }
        TimelineDragKind::TrimStart { ripple, .. } => {
            let after_dur = clip.duration.saturating_sub(delta);
            let after_in = clip.source_in.saturating_add(delta);
            let after_start = if *ripple { clip.start } else { clip.start.saturating_add(delta) };
            if rejection.is_none() {
                if after_start < 0 {
                    rejection = Some(TimelineRejectReason::NegativeFrame {
                        clip_id: clip.id.clone(),
                        attempted_start: after_start,
                    });
                } else if after_dur < clip.min_duration {
                    rejection = Some(TimelineRejectReason::BelowMinDuration {
                        clip_id: clip.id.clone(),
                        min_duration: clip.min_duration,
                        attempted_duration: after_dur,
                    });
                } else if after_in < 0 {
                    rejection = Some(TimelineRejectReason::BeyondSourceMedia {
                        clip_id: clip.id.clone(),
                        attempted_in: after_in,
                        attempted_end: after_in.saturating_add(after_dur),
                        source_length: clip.source_in.saturating_add(clip.duration),
                    });
                }
            }
            (
                ClipDiff {
                    clip_id: clip.id.clone(),
                    before_track_id: clip.track_id.clone(),
                    after_track_id: clip.track_id.clone(),
                    before_start: clip.start,
                    after_start,
                    before_duration: clip.duration,
                    after_duration: after_dur,
                    before_source_in: clip.source_in,
                    after_source_in: after_in,
                    is_ripple: false,
                },
                delta.saturating_neg(),
                *ripple,
            )
        }
        TimelineDragKind::TrimEnd { ripple, .. } => {
            let after_dur = clip.duration.saturating_add(delta);
            if rejection.is_none() && after_dur < clip.min_duration {
                rejection = Some(TimelineRejectReason::BelowMinDuration {
                    clip_id: clip.id.clone(),
                    min_duration: clip.min_duration,
                    attempted_duration: after_dur,
                });
            }
            (
                ClipDiff {
                    clip_id: clip.id.clone(),
                    before_track_id: clip.track_id.clone(),
                    after_track_id: clip.track_id.clone(),
                    before_start: clip.start,
                    after_start: clip.start,
                    before_duration: clip.duration,
                    after_duration: after_dur,
                    before_source_in: clip.source_in,
                    after_source_in: clip.source_in,
                    is_ripple: false,
                },
                delta,
                *ripple,
            )
        }
    };

    let mut ripple_diffs = Vec::new();
    if ripple && delta != 0 {
        let pivot = clip.end();
        for c in &state.clips {
            if c.start < pivot || c.id == clip.id {
                continue;
            }
            let in_scope = match state.ripple_scope {
                RippleScope::ActiveTrack => c.track_id == clip.track_id,
                RippleScope::AllUnlockedTracks => {
                    state.tracks.iter().any(|t| !t.locked && t.id == c.track_id)
                }
            };
            if !in_scope {
                continue;
            }
            let after_start = c.start.saturating_add(shift);
            if rejection.is_none() {
                if c.locked {
                    rejection = Some(TimelineRejectReason::ClipLocked { clip_id: c.id.clone() });
                } else if after_start < 0 {
                    rejection = Some(TimelineRejectReason::NegativeFrame {
                        clip_id: c.id.clone(),
                        attempted_start: after_start,
                    });
                }
            }
            ripple_diffs.push(ClipDiff {
                clip_id: c.id.clone(),
                before_track_id: c.track_id.clone(),
                after_track_id: c.track_id.clone(),
                before_start: c.start,
                after_start,
                before_duration: c.duration,
                after_duration: c.duration,
                before_source_in: c.source_in,
                after_source_in: c.source_in,
                is_ripple: true,
            });
        }
        ripple_diffs.sort_by(|a, b| a.before_start.cmp(&b.before_start).then_with(|| a.clip_id.cmp(&b.clip_id)));
    }

    if rejection.is_none() && state.clips.len() >= 2 {
        let mut overrides = BTreeMap::new();
        overrides.insert(&primary.clip_id, &primary);
        for d in &ripple_diffs {
            overrides.insert(&d.clip_id, d);
        }
        let mut touched: BTreeSet<&TrackId> = BTreeSet::new();
        touched.insert(&primary.after_track_id);
        for d in &ripple_diffs {
            touched.insert(&d.after_track_id);
        }
        'tracks: for tid in touched {
            let Some(t) = state.tracks.iter().find(|t| &t.id == tid) else { continue };
            if t.allow_overlap {
                continue;
            }
            let mut ivs: Vec<(Frame, Frame, usize, &ClipId)> = state
                .clips
                .iter()
                .enumerate()
                .filter_map(|(i, c)| {
                    let (ct, s, e) = match overrides.get(&c.id) {
                        Some(d) => (&d.after_track_id, d.after_start, d.after_end()),
                        None => (&c.track_id, c.start, c.end()),
                    };
                    (ct == tid).then_some((s, e, i, &c.id))
                })
                .collect();
            ivs.sort_by_key(|&(s, e, i, _)| (s, e, i));
            for w in ivs.windows(2) {
                if w[1].0 < w[0].1 {
                    let (mv, blk) = if w[0].3 == &primary.clip_id { (w[0].3, w[1].3) } else { (w[1].3, w[0].3) };
                    rejection = Some(TimelineRejectReason::OverlapConflict {
                        clip_id: mv.clone(),
                        blocking_clip_id: blk.clone(),
                    });
                    break 'tracks;
                }
            }
        }
    }
    (ripple_diffs, rejection)
}

fn assert_state_parity(state: &TimelineState, rng: &mut Rng) {
    assert_eq!(state.content_end_frame(), naive_content_end(state));
    for overscan in [0.0_f32, 8.0, 40.0] {
        assert_eq!(state.visible_clip_ids(overscan), naive_visible_clip_ids(state, overscan));
    }
    let [vw, vh] = state.viewport().viewport_size;
    for _ in 0..24 {
        let x = (rng.range_i64(-20, (vw as i64).max(20) + 40) as f32) * 0.5;
        let y = (rng.range_i64(-10, (vh as i64).max(20) + 20) as f32) * 0.5;
        assert_eq!(state.hit_test(x, y), naive_hit_test(state, x, y));
    }
    let exclude = state.clips.first().map(|c| c.id.clone()).unwrap_or_else(|| ClipId::from("none"));
    let cands = state.collect_snap_candidates(&exclude);
    let snap = state.snap_config();
    for _ in 0..16 {
        let r0 = rng.range_i64(-10, 500) as f64 + (rng.range_i64(0, 10) as f64) * 0.1;
        let r1 = r0 + 25.0;
        let edges = [(r0, 10), (r1, 35)];
        let got = state.find_best_snap_for_edges(&edges, &exclude, false);
        let expected = if snap.enabled {
            find_best_snap(&edges, &cands, state.px_per_frame(), snap.threshold_px, false)
        } else {
            None
        };
        assert_eq!(got, expected);
    }
}

#[test]
fn timeline_indices_remain_send() {
    fn assert_send<T: Send>() {}
    assert_send::<TimelineIndices>();
}

#[test]
fn lazy_build_and_vec_allocation_reuse() {
    let mut state = TimelineState::new().with_px_per_frame(4.0);
    state.add_track(TimelineTrack::new("v1", "V1").height(40.0));
    state.add_clip(TimelineClip::new("orphan", "v2", 10, 10));
    for i in 0..200_i64 {
        state.add_clip(TimelineClip::new(format!("c{i}"), "v1", (200 - i) * 20, 15));
    }
    for i in 0..50_i64 {
        state.add_marker(TimelineMarker::new(format!("m{i}"), (50 - i) * 30));
    }
    // None of the three frame-sorted buffers should be built before a query touches them.
    {
        let idx = state.borrow_indices_with(IDX_BASE);
        assert_eq!((idx.built_spans_rev, idx.built_snaps_rev, idx.built_markers_rev), (0, 0, 0));
        assert!(idx.track_spans.is_empty());
        assert!(idx.snap_points.is_empty());
        assert!(idx.markers_by_frame.is_empty());
    }

    // Playhead-only snapping leaves clip snap_points and markers_by_frame unbuilt.
    state.set_snap_config(SnapConfig::default().snap_to_clips(false).snap_to_markers(false));
    let _ = state.find_best_snap_for_edges(&[(1.0, 0)], &ClipId::from("none"), false);
    {
        let idx = state.borrow_indices_with(IDX_BASE);
        assert_eq!((idx.built_snaps_rev, idx.built_markers_rev), (0, 0));
    }

    // First hit_test builds only track_spans.
    let _ = state.hit_test(10.0, 10.0);
    let (spans_rev_1, spans_cap, spans_ptr) = {
        let idx = state.borrow_indices_with(IDX_SPANS);
        assert_ne!(idx.built_spans_rev, 0);
        assert_eq!(idx.built_spans_rev, idx.spans_rev);
        assert_eq!((idx.built_snaps_rev, idx.built_markers_rev), (0, 0));
        (idx.built_spans_rev, idx.track_spans.capacity(), idx.track_spans.as_ptr())
    };

    // Label-only clip_mut and empty track append do not trigger a span rebuild.
    state.clip_mut(&"c0".into()).unwrap().label = "Renamed".into();
    state.add_track(TimelineTrack::new("v_empty", "Empty"));
    let _ = state.hit_test(10.0, 10.0);
    assert_eq!(state.borrow_indices_with(IDX_SPANS).built_spans_rev, spans_rev_1);

    // Adding v2 adopts the pre-existing orphan clip and invalidates spans.
    state.add_track(TimelineTrack::new("v2", "V2"));
    assert_eq!(state.borrow_indices_with(IDX_BASE).built_spans_rev, spans_rev_1);
    let _ = state.hit_test(10.0, 90.0);
    let spans_rev_2 = state.borrow_indices_with(IDX_SPANS).built_spans_rev;
    assert_ne!(spans_rev_2, spans_rev_1);

    // Moving a clip in-place reuses the track_spans buffer without reallocating when count stays flat.
    let (cap_after_v2, ptr_after_v2) = {
        let idx = state.borrow_indices_with(IDX_SPANS);
        (idx.track_spans.capacity(), idx.track_spans.as_ptr())
    };
    state.clip_mut(&"c0".into()).unwrap().start = 50;
    let _ = state.hit_test(200.0, 10.0);
    {
        let idx = state.borrow_indices_with(IDX_SPANS);
        assert_ne!(idx.built_spans_rev, spans_rev_2);
        assert_eq!(idx.track_spans.capacity(), cap_after_v2);
        assert_eq!(idx.track_spans.as_ptr(), ptr_after_v2);
        assert!(cap_after_v2 >= spans_cap && !spans_ptr.is_null());
    }

    // Same-frame marker replace does not bump markers_rev; moving a marker rebuilds & reuses capacity.
    state.set_snap_config(SnapConfig::default().snap_to_clips(true).snap_to_markers(true));
    let _ = state.find_best_snap_for_edges(&[(30.0, 0)], &ClipId::from("none"), false);
    let (m_rev_1, m_cap, m_ptr) = {
        let idx = state.borrow_indices_with(IDX_MARKERS);
        assert_ne!(idx.built_markers_rev, 0);
        (idx.built_markers_rev, idx.markers_by_frame.capacity(), idx.markers_by_frame.as_ptr())
    };
    state.add_marker(TimelineMarker::new("m0", 50 * 30).label("Updated"));
    assert_eq!(state.borrow_indices_with(IDX_MARKERS).built_markers_rev, m_rev_1);
    state.add_marker(TimelineMarker::new("m0", 1234));
    let _ = state.find_best_snap_for_edges(&[(1234.0, 0)], &ClipId::from("none"), false);
    {
        let idx = state.borrow_indices_with(IDX_MARKERS);
        assert_ne!(idx.built_markers_rev, m_rev_1);
        assert_eq!(idx.markers_by_frame.capacity(), m_cap);
        assert_eq!(idx.markers_by_frame.as_ptr(), m_ptr);
    }
    let (s_rev_1, s_cap, s_ptr) = {
        let idx = state.borrow_indices_with(IDX_SNAPS);
        assert_eq!(idx.snap_points.len(), state.clips.len() * 2);
        (idx.built_snaps_rev, idx.snap_points.capacity(), idx.snap_points.as_ptr())
    };
    state.clip_mut(&"c1".into()).unwrap().start = 77;
    let _ = state.find_best_snap_for_edges(&[(77.0, 0)], &ClipId::from("none"), false);
    {
        let idx = state.borrow_indices_with(IDX_SNAPS);
        assert_ne!(idx.built_snaps_rev, s_rev_1);
        assert_eq!(idx.snap_points.capacity(), s_cap);
        assert_eq!(idx.snap_points.as_ptr(), s_ptr);
    }
}

#[test]
fn every_mutation_path_and_undo_redo_invalidates_indices() {
    let mut rng = Rng(0xA11C_E551_0000_0001);
    let mut state = TimelineState::new().with_px_per_frame(4.0);
    state.set_viewport_size([400.0, 160.0]);
    state.add_track(TimelineTrack::new("v1", "V1").height(40.0).allow_overlap(true));
    state.add_track(TimelineTrack::new("v2", "V2").height(40.0).allow_overlap(true));
    state.add_clip(TimelineClip::new("c1", "v1", 10, 20));
    state.add_clip(TimelineClip::new("c2", "v1", 40, 20));
    state.add_clip(TimelineClip::new("c3", "v2", 80, 30));
    state.add_marker(TimelineMarker::new("m1", 25));
    state.add_marker(TimelineMarker::new("m2", 75));
    assert_state_parity(&state, &mut rng);

    // Replace clip same pos, moved pos, cross-track, and orphan.
    state.add_clip(TimelineClip::new("c1", "v1", 10, 20).label("same"));
    assert_state_parity(&state, &mut rng);
    let snap_c1: ClipSnapshot = state.clip(&"c1".into()).unwrap().snapshot();
    state.add_clip(TimelineClip::new("c1", "v1", 150, 25));
    assert_state_parity(&state, &mut rng);
    state.add_clip(TimelineClip::new("c2", "v2", 5, 15));
    assert_state_parity(&state, &mut rng);
    state.add_clip(TimelineClip::new("c_orp", "v3", 60, 10));
    assert_state_parity(&state, &mut rng);
    state.add_track(TimelineTrack::new("v3", "V3").height(40.0));
    assert_state_parity(&state, &mut rng);

    // clip_mut start, duration (including 0 and negative), track_id, id.
    state.clip_mut(&"c3".into()).unwrap().start = 12;
    assert_state_parity(&state, &mut rng);
    state.clip_mut(&"c3".into()).unwrap().duration = 0;
    assert_state_parity(&state, &mut rng);
    state.clip_mut(&"c3".into()).unwrap().duration = -4;
    assert_state_parity(&state, &mut rng);
    state.clip_mut(&"c3".into()).unwrap().duration = 18;
    state.clip_mut(&"c3".into()).unwrap().track_id = "v1".into();
    assert_state_parity(&state, &mut rng);
    state.clip_mut(&"c3".into()).unwrap().id = "c3_new".into();
    assert_state_parity(&state, &mut rng);

    // Drag commit (apply_committed_diffs) cross-track and trim.
    state.begin_drag(TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "v1".into() }, 150).unwrap();
    assert!(state.preview_drag(-100.0, Some("v2".into()), true, None).is_some());
    assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Commit { .. })));
    assert_state_parity(&state, &mut rng);

    state.begin_drag(TimelineDragKind::TrimEnd { clip_id: "c1".into(), ripple: false }, 75).unwrap();
    assert!(state.preview_drag(15.0, None, true, None).is_some());
    assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Commit { .. })));
    assert_state_parity(&state, &mut rng);

    // Simulated undo/redo back to snapshot and forward again.
    let redo_c1 = state.clip(&"c1".into()).unwrap().clone();
    state.add_clip(TimelineClip::new(snap_c1.clip_id, snap_c1.track_id, snap_c1.start, snap_c1.duration));
    assert_state_parity(&state, &mut rng);
    state.add_clip(redo_c1);
    assert_state_parity(&state, &mut rng);

    // Marker move & remove, track_mut rename, remove_clip (middle & tail), remove_track.
    state.add_marker(TimelineMarker::new("m1", 200));
    assert_state_parity(&state, &mut rng);
    assert!(state.remove_marker(&MarkerId::from("m2")).is_some());
    assert_state_parity(&state, &mut rng);
    state.track_mut(&"v3".into()).unwrap().id = "v3_renamed".into();
    assert_state_parity(&state, &mut rng);
    assert!(state.remove_clip(&"c2".into()).is_some());
    assert_state_parity(&state, &mut rng);
    assert!(state.remove_clip(&"c_orp".into()).is_some());
    assert_state_parity(&state, &mut rng);
    assert!(state.remove_track(&"v2".into()).is_some());
    assert_state_parity(&state, &mut rng);

    // Direct vector clears auto-invalidate.
    state.clips.clear();
    state.markers.clear();
    assert_state_parity(&state, &mut rng);
}

#[test]
fn randomized_parity_for_queries_snaps_and_overlaps() {
    let mut rng = Rng(0x5EED_CAFE_BABE_1234);
    for allow_overlap in [false, true] {
        for seed_round in 0..8 {
            let mut state = TimelineState::new().with_px_per_frame([0.5, 2.0, 5.0, 12.0][seed_round % 4]);
            state.set_viewport_size([320.0, 110.0]);
            state.set_scroll_frame(rng.range_i64(0, 150) as f64);
            state.set_scroll_y(rng.range_i64(0, 60) as f32);
            state.set_playhead(rng.range_i64(0, 300));
            for t in 0..4 {
                state.add_track(
                    TimelineTrack::new(format!("t{t}"), format!("T{t}"))
                        .height(32.0 + (t as f32) * 8.0)
                        .allow_overlap(allow_overlap || (seed_round % 2 == 0 && t == 3)),
                );
            }
            // Add a nested spanning clip ahead of short clips to ensure prefix_max_end never stops early.
            if allow_overlap {
                state.add_clip(TimelineClip::new("span_all", "t0", 0, 10_000));
            }
            let mut cursors = [0_i64; 4];
            for i in 0..48 {
                let t = rng.range_usize(4);
                let (start, dur) = if !allow_overlap && seed_round % 3 != 0 && t != 3 {
                    let gap = rng.range_i64(0, 8);
                    let s = cursors[t] + gap;
                    let d = rng.range_i64(1, 20);
                    cursors[t] = s + d;
                    (s, d)
                } else {
                    (rng.range_i64(0, 260), rng.range_i64(1, 40))
                };
                let mut clip = TimelineClip::new(format!("c{i}"), format!("t{t}"), start, dur);
                if seed_round % 2 == 1 && i % 11 == 0 {
                    clip.locked = true;
                }
                state.add_clip(clip);
            }
            // Inject duplicate-frame and zero-length clips on overlap rounds.
            if allow_overlap {
                state.clip_mut(&"c1".into()).unwrap().duration = 0;
                state.clip_mut(&"c2".into()).unwrap().start = state.clip(&"c1".into()).unwrap().start;
            }
            for m in 0..24 {
                let f = if m % 4 == 0 { 100 } else { rng.range_i64(0, 300) };
                state.add_marker(TimelineMarker::new(format!("m{m}"), f));
            }
            assert_state_parity(&state, &mut rng);

            // Check drag preview parity (Move, TrimStart, TrimEnd, ripple false/true, both scopes).
            state.set_snap_enabled(false);
            for scope in [RippleScope::ActiveTrack, RippleScope::AllUnlockedTracks] {
                state.set_ripple_scope(scope);
                for step in 0..20 {
                    let ci = rng.range_usize(state.clips.len());
                    let cid = state.clips[ci].id.clone();
                    let target = TrackId::from(format!("t{}", rng.range_usize(4)));
                    let ripple = step % 2 == 1;
                    let kind = match step % 3 {
                        0 => TimelineDragKind::Move { clip_id: cid.clone(), target_track_id: target },
                        1 => TimelineDragKind::TrimStart { clip_id: cid.clone(), ripple },
                        _ => TimelineDragKind::TrimEnd { clip_id: cid.clone(), ripple },
                    };
                    let delta = rng.range_i64(-25, 26);
                    let (exp_ripple, exp_rej) = naive_validate_drag(&state, &kind, delta);
                    if kind.is_ripple() {
                        let got_snaps = state.capture_snapshot(&kind);
                        let primary = state.clip(&cid).unwrap();
                        let pivot = primary.end();
                        let mut exp_snaps = vec![primary.snapshot()];
                        for c in &state.clips {
                            if c.id == primary.id || c.start < pivot { continue; }
                            let ok = match scope {
                                RippleScope::ActiveTrack => c.track_id == primary.track_id,
                                RippleScope::AllUnlockedTracks => state.track(&c.track_id).is_some_and(|t| !t.locked),
                            };
                            if ok { exp_snaps.push(c.snapshot()); }
                        }
                        assert_eq!(got_snaps, exp_snaps);
                    }
                    state.begin_drag(kind, 0).unwrap();
                    let tx = state.preview_drag(delta as f64, None, true, None).unwrap();
                    match tx {
                        TimelineDragTransaction::Preview { preview, .. } => {
                            assert_eq!(preview.ripple_diffs, exp_ripple);
                            assert_eq!(preview.rejection, exp_rej);
                        }
                        other => panic!("expected preview, got {other:?}"),
                    }
                    let _ = state.reject_drag(TimelineRejectReason::Cancelled);
                }
            }
        }
    }
}

#[test]
fn snap_ties_excluded_shared_frame_and_dense_fallback() {
    let mut state = TimelineState::new().with_px_per_frame(1.0);
    state.set_snap_config(
        SnapConfig::default()
            .threshold_px(10.0)
            .snap_to_playhead(false)
            .snap_to_grid(false)
            .snap_to_markers(true)
            .snap_to_clips(true),
    );
    state.add_track(TimelineTrack::new("v1", "V1").allow_overlap(true));
    // Zero-length dragged clip at 100 must not hide `other` at 100.
    state.add_clip(TimelineClip::new("drag", "v1", 100, 1));
    state.clip_mut(&"drag".into()).unwrap().duration = 0;
    state.add_clip(TimelineClip::new("other", "v1", 100, 10));
    let m = state.find_best_snap_for_edges(&[(100.0, 100)], &ClipId::from("drag"), false).unwrap();
    assert_eq!(m.1.source, SnapSource::ClipStart(ClipId::from("other")));

    // Removing `other` leaves only `drag` at 100, so snapping misses `100`.
    state.remove_clip(&"other".into());
    assert!(state.find_best_snap_for_edges(&[(100.0, 100)], &ClipId::from("drag"), false).is_none());

    // Equidistant tie: clip at 101 appears before clip at 99, so 101 must win at raw_edge = 100.0.
    state.add_clip(TimelineClip::new("first_101", "v1", 101, 10));
    state.add_clip(TimelineClip::new("second_99", "v1", 99, 10));
    let tie = state.find_best_snap_for_edges(&[(100.0, 50)], &ClipId::from("drag"), false).unwrap();
    assert_eq!(tie.1.source, SnapSource::ClipStart(ClipId::from("first_101")));

    // Duplicate-frame markers pick the earliest inserted marker, and beat clips at equal distance.
    state.add_marker(TimelineMarker::new("m_first", 100));
    state.add_marker(TimelineMarker::new("m_second", 100));
    let mk = state.find_best_snap_for_edges(&[(100.0, 50)], &ClipId::from("drag"), false).unwrap();
    assert_eq!(mk.1.source, SnapSource::Marker(MarkerId::from("m_first")));

    // 100 stacked clips at frame 200 (exercises the O(log N) duplicate-frame run skip) and
    // > 64 distinct frames within threshold (exercises the dense linear-scan fallback).
    for i in 0..100_i64 {
        state.add_clip(TimelineClip::new(format!("stack_{i}"), "v1", 200, 5));
        state.add_clip(TimelineClip::new(format!("dense_{i}"), "v1", 500 + i, 5));
    }
    state.set_snap_config(state.snap_config().threshold_px(200.0));
    let cands = state.collect_snap_candidates(&ClipId::from("drag"));
    for raw in [199.5, 200.0, 520.0, 550.25] {
        let edges = [(raw, 0)];
        assert_eq!(
            state.find_best_snap_for_edges(&edges, &ClipId::from("drag"), false),
            find_best_snap(&edges, &cands, 1.0, 200.0, false),
        );
    }
}

#[test]
fn preview_paint_includes_offscreen_same_track_drag_and_duplicate_markers() {
    let make = || {
        let mut s = TimelineState::new().with_px_per_frame(8.0);
        s.set_viewport_size([400.0, 80.0]);
        s.add_track(TimelineTrack::new("v1", "V1").height(40.0).allow_overlap(true));
        s.set_snap_enabled(false);
        s
    };
    // Same-track clip moved from offscreen [50_000, 50_020) into view [10, 30).
    let mut state = make();
    state.add_clip(TimelineClip::new("a", "v1", 5, 10));
    state.add_clip(TimelineClip::new("far", "v1", 50_000, 20));
    state.add_clip(TimelineClip::new("b", "v1", 25, 10));
    state.begin_drag(TimelineDragKind::Move { clip_id: "far".into(), target_track_id: "v1".into() }, 50_000).unwrap();
    assert!(state.preview_drag(-49_990.0, None, true, None).is_some());

    let mut reference = make();
    reference.add_clip(TimelineClip::new("a", "v1", 5, 10));
    reference.add_clip(TimelineClip::new("far", "v1", 10, 20));
    reference.add_clip(TimelineClip::new("b", "v1", 25, 10));
    assert_eq!(state.lanes_shape().get(), reference.lanes_shape().get());

    // Unsorted and duplicate-frame markers paint every visible entry while culling offscreen ones.
    let base_r = state.ruler_shape().get().ops.len();
    let base_o = state.overlay_shape().get().ops.len();
    state.add_marker(TimelineMarker::new("m_late", 30).tone(ClipTone::Info));
    state.add_marker(TimelineMarker::new("m_dup_a", 15).tone(ClipTone::Warning));
    state.add_marker(TimelineMarker::new("m_dup_b", 15).tone(ClipTone::Danger));
    let vis_r = state.ruler_shape().get().ops.len();
    let vis_o = state.overlay_shape().get().ops.len();
    assert_eq!((vis_r - base_r, vis_o - base_o), (3, 3));
    state.add_marker(TimelineMarker::new("m_far", 99_999).tone(ClipTone::Success));
    let (vs, ve) = visible_frame_range(0.0, 8.0, 400.0, 12.0);
    assert!(30 >= vs && 30 <= ve && 99_999 > ve);
    assert_eq!((state.ruler_shape().get().ops.len(), state.overlay_shape().get().ops.len()), (vis_r, vis_o));
}

#[test]
fn empty_single_negative_and_i64_extreme_boundaries() {
    let mut state = TimelineState::new();
    assert_eq!(state.content_end_frame(), 0);
    assert!(state.visible_clip_ids(0.0).is_empty());
    assert_eq!(state.hit_test(0.0, 0.0), TimelineHit::Empty { frame: 0 });
    let default_snap = state.find_best_snap_for_edges(&[(0.0, 0)], &ClipId::from("x"), false).unwrap();
    assert_eq!((default_snap.0, default_snap.1.frame, default_snap.1.source), (0, 0, SnapSource::Playhead));
    state.set_snap_config(SnapConfig::default().snap_to_playhead(false).snap_to_grid(false));
    assert!(state.find_best_snap_for_edges(&[(0.0, 0)], &ClipId::from("x"), false).is_none());

    // All-negative clip & marker end frames match `max` without clamping to 0.
    state.add_track(TimelineTrack::new("v1", "V1").allow_overlap(true));
    state.add_clip(TimelineClip::new("neg", "v1", 0, 1));
    state.clip_mut(&"neg".into()).unwrap().duration = -5;
    assert_eq!(state.content_end_frame(), 0);
    state.markers.push(TimelineMarker {
        id: MarkerId::from("m_neg"),
        frame: -3,
        label: String::new(),
        tone: ClipTone::Neutral,
    });
    assert_eq!(state.content_end_frame(), -3);

    // Extreme i64 frames and f32 cancellation near lane_x = -2.0 at tiny ppf.
    state.add_clip(TimelineClip::new("min", "v1", 0, 1));
    state.clip_mut(&"min".into()).unwrap().start = i64::MIN;
    state.add_clip(TimelineClip::new("max", "v1", 0, 1));
    state.clip_mut(&"max".into()).unwrap().start = i64::MAX - 511;
    state.add_clip(TimelineClip::new("wide", "v1", 99, 10_000_000_000_000));

    state.px_per_frame = 1e-12;
    state.scroll_frame = 0.0;
    assert_eq!(state.hit_test(-2.0, 10.0), naive_hit_test(&state, -2.0, 10.0));
    assert_eq!(
        state.hit_test(-2.0, 10.0),
        TimelineHit::ClipTrimStart { track_id: "v1".into(), clip_id: "wide".into(), frame: 0 },
    );
    assert_eq!(state.hit_test(2.0, 10.0), naive_hit_test(&state, 2.0, 10.0));
    assert_eq!(state.hit_test(f32::NAN, 10.0), naive_hit_test(&state, f32::NAN, 10.0));
    let (h_lo, h_hi) = hit_frame_bounds(-2.0, 0.0, 1e-12).unwrap();
    assert!(h_lo <= 99 && 99 <= h_hi);
    assert!(hit_frame_bounds(f32::NAN, 0.0, 8.0).is_none());
    assert!(hit_frame_bounds(0.0, 0.0, 0.0).is_none());

    let (s_lo, s_hi) = snap_frame_bounds(i64::MAX as f64, 1.0, 10.0);
    assert!(s_lo <= i64::MAX - 511 && s_hi == i64::MAX);
    let (e_lo, e_hi) = snap_frame_bounds(1e30, 1.0, 10.0);
    assert!(e_lo > e_hi);
    assert!(state.update_hover(-2.0, 10.0));
    assert_eq!(state.hovered_clip(), Some(&ClipId::from("wide")));
}

#[test]
fn ripple_duplicate_clip_ids_preserve_insertion_order_and_commit_parity() {
    for scope in [RippleScope::ActiveTrack, RippleScope::AllUnlockedTracks] {
        let mut state = TimelineState::new();
        state.set_snap_enabled(false);
        state.set_ripple_scope(scope);
        state.add_track(TimelineTrack::new("v1", "V1").allow_overlap(true));
        state.add_clip(TimelineClip::new("p", "v1", 0, 10));
        state.add_clip(TimelineClip::new("dup", "v1", 50, 20));
        state.add_clip(TimelineClip::new("dup_second", "v1", 50, 5));
        state.clip_mut(&"dup_second".into()).unwrap().id = "dup".into();

        let kind = TimelineDragKind::TrimEnd { clip_id: "p".into(), ripple: true };
        let begin = state.begin_drag(kind.clone(), 10).unwrap();
        match begin {
            TimelineDragTransaction::Begin { snapshot, .. } => {
                let durs: Vec<Frame> = snapshot.iter().map(|s| s.duration).collect();
                assert_eq!(durs, vec![10, 20, 5]);
            }
            other => panic!("expected begin, got {other:?}"),
        }
        match state.preview_drag(4.0, None, true, None).unwrap() {
            TimelineDragTransaction::Preview { preview, .. } => {
                assert!(preview.rejection.is_none());
                let durs: Vec<Frame> = preview.ripple_diffs.iter().map(|d| d.after_duration).collect();
                assert_eq!(durs, vec![20, 5]);
                let (exp_diffs, exp_rej) = naive_validate_drag(&state, &kind, 4);
                assert_eq!(preview.ripple_diffs, exp_diffs);
                assert_eq!(exp_rej, None);
            }
            other => panic!("expected preview, got {other:?}"),
        }
        assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Commit { delta: 4, .. })));
        // `DiffLookup` applies last-wins per duplicate ID, so both duplicates inherit duration 5.
        assert_eq!((state.clips[1].start, state.clips[1].duration), (54, 5));
        assert_eq!((state.clips[2].start, state.clips[2].duration), (54, 5));
    }
}

#[test]
fn ripple_orphan_clip_includes_downstream_sibling_orphans_on_active_track() {
    let mut state = TimelineState::new();
    state.set_snap_enabled(false);
    state.add_track(TimelineTrack::new("v1", "V1"));
    state.add_clip(TimelineClip::new("real_down", "v1", 60, 10));
    state.add_clip(TimelineClip::new("orp_before", "ghost", 0, 5));
    state.add_clip(TimelineClip::new("orp_primary", "ghost", 10, 10));
    state.add_clip(TimelineClip::new("orp_after_a", "ghost", 20, 10));
    state.add_clip(TimelineClip::new("orp_other", "ghost2", 25, 10));
    state.add_clip(TimelineClip::new("orp_after_b", "ghost", 40, 15));

    let kind = TimelineDragKind::TrimEnd { clip_id: "orp_primary".into(), ripple: true };
    let expected_ids = vec![ClipId::from("orp_primary"), ClipId::from("orp_after_a"), ClipId::from("orp_after_b")];
    let begin_snapshot = match state.begin_drag(kind.clone(), 20).unwrap() {
        TimelineDragTransaction::Begin { snapshot, .. } => {
            let ids: Vec<ClipId> = snapshot.iter().map(|s| s.clip_id.clone()).collect();
            assert_eq!(ids, expected_ids);
            snapshot
        }
        other => panic!("expected begin, got {other:?}"),
    };
    match state.preview_drag(5.0, None, true, None).unwrap() {
        TimelineDragTransaction::Preview { preview, .. } => {
            assert_eq!(preview.rejection, Some(TimelineRejectReason::TargetTrackMissing { track_id: "ghost".into() }));
            let r_ids: Vec<ClipId> = preview.ripple_diffs.iter().map(|d| d.clip_id.clone()).collect();
            assert_eq!(r_ids, vec![ClipId::from("orp_after_a"), ClipId::from("orp_after_b")]);
            assert_eq!(preview.ripple_diffs[0].after_start, 25);
            assert_eq!(preview.ripple_diffs[1].after_start, 45);
        }
        other => panic!("expected preview, got {other:?}"),
    }
    match state.commit_drag().unwrap() {
        TimelineDragTransaction::Reject { reason, restored, .. } => {
            assert_eq!(reason, TimelineRejectReason::TargetTrackMissing { track_id: "ghost".into() });
            assert_eq!(restored, begin_snapshot);
        }
        other => panic!("expected reject, got {other:?}"),
    }

    // AllUnlockedTracks excludes orphans on missing tracks and only ripples real unlocked tracks.
    state.set_ripple_scope(RippleScope::AllUnlockedTracks);
    let all_snaps: Vec<ClipId> = state.capture_snapshot(&kind).into_iter().map(|s| s.clip_id).collect();
    assert_eq!(all_snaps, vec![ClipId::from("orp_primary"), ClipId::from("real_down")]);
}
