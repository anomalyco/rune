//! Transactional drag preview, ripple diff calculation, validation, and atomic commit helpers.

use std::collections::{BTreeMap, BTreeSet};

use super::math::{SnapCandidate, find_best_snap, quantize_delta};
use super::types::{
    ClipDiff, ClipId, Frame, FrameDelta, RippleScope, SnapConfig, TimelineClip, TimelineDragKind,
    TimelineDragPreview, TimelineRejectReason, TimelineTrack, TrackId,
};

/// Context required to evaluate a drag preview without mutating committed state.
pub(crate) struct PreviewInput<'a> {
    pub tracks: &'a [TimelineTrack],
    pub clips: &'a [TimelineClip],
    pub kind: &'a TimelineDragKind,
    pub raw_delta_f64: f64,
    pub px_per_frame: f64,
    pub snap: SnapConfig,
    pub snap_candidates: &'a [SnapCandidate],
    pub alt_bypass: bool,
    pub ripple_scope: RippleScope,
}

/// Computes a full [`TimelineDragPreview`] (snapped/quantized delta, primary diff, ripple diffs,
/// and live validation) strictly without mutating `tracks` or `clips`.
pub(crate) fn compute_drag_preview(
    input: &PreviewInput<'_>,
    custom_validator: Option<&dyn Fn(&TimelineDragPreview) -> Result<(), String>>,
) -> Result<TimelineDragPreview, TimelineRejectReason> {
    let clip_id = input.kind.clip_id();
    let clip = input
        .clips
        .iter()
        .find(|c| &c.id == clip_id)
        .ok_or_else(|| TimelineRejectReason::ClipMissing { clip_id: clip_id.clone() })?;

    let raw_delta = quantize_delta(input.raw_delta_f64);
    let (edges, edge_count) = drag_snap_edges(clip, input.kind, input.raw_delta_f64);
    let (delta, snap_match) = if input.snap.enabled && !input.alt_bypass {
        match find_best_snap(
            &edges[..edge_count],
            input.snap_candidates,
            input.px_per_frame,
            input.snap.threshold_px,
            false,
        ) {
            Some((snapped_delta, matched)) => (snapped_delta, Some(matched)),
            None => (raw_delta, None),
        }
    } else {
        (raw_delta, None)
    };

    let (primary_diff, ripple_diffs, mut rejection) =
        build_diffs_and_validate(input.tracks, input.clips, clip, input.kind, delta, input.ripple_scope);

    let mut preview = TimelineDragPreview {
        kind: input.kind.clone(),
        raw_delta,
        delta,
        snap: snap_match,
        alt_bypass: input.alt_bypass,
        primary_diff,
        ripple_diffs,
        rejection: None,
    };

    if rejection.is_none()
        && let Some(validate) = custom_validator
        && let Err(msg) = validate(&preview)
    {
        rejection = Some(TimelineRejectReason::Custom(msg));
    }
    preview.rejection = rejection;
    Ok(preview)
}

fn drag_snap_edges(
    clip: &TimelineClip,
    kind: &TimelineDragKind,
    raw_delta_f64: f64,
) -> ([(f64, Frame); 2], usize) {
    match kind {
        TimelineDragKind::Move { .. } => (
            [
                (clip.start as f64 + raw_delta_f64, clip.start),
                (clip.end() as f64 + raw_delta_f64, clip.end()),
            ],
            2,
        ),
        TimelineDragKind::TrimStart { .. } => {
            ([(clip.start as f64 + raw_delta_f64, clip.start), (0.0, 0)], 1)
        }
        TimelineDragKind::TrimEnd { .. } => {
            ([(clip.end() as f64 + raw_delta_f64, clip.end()), (0.0, 0)], 1)
        }
    }
}

fn build_diffs_and_validate(
    tracks: &[TimelineTrack],
    clips: &[TimelineClip],
    clip: &TimelineClip,
    kind: &TimelineDragKind,
    delta: FrameDelta,
    ripple_scope: RippleScope,
) -> (ClipDiff, Vec<ClipDiff>, Option<TimelineRejectReason>) {
    let mut rejection = check_clip_and_track_locks(tracks, clip, kind);

    let (primary_diff, ripple_diffs) = match kind {
        TimelineDragKind::Move { target_track_id, .. } => {
            let after_start = clip.start.saturating_add(delta);
            let diff = ClipDiff {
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
            };
            if rejection.is_none() && after_start < 0 {
                rejection = Some(TimelineRejectReason::NegativeFrame {
                    clip_id: clip.id.clone(),
                    attempted_start: after_start,
                });
            }
            (diff, Vec::new())
        }
        TimelineDragKind::TrimStart { ripple, .. } => {
            let after_duration = clip.duration.saturating_sub(delta);
            let after_source_in = clip.source_in.saturating_add(delta);
            // In ripple TrimStart, trimming the head keeps the edit point at `clip.start` closed
            // and shifts downstream clips by `-delta`. In non-ripple TrimStart, `clip.start` moves
            // by `+delta` and downstream clips stay stationary.
            let after_start = if *ripple { clip.start } else { clip.start.saturating_add(delta) };
            let primary = ClipDiff {
                clip_id: clip.id.clone(),
                before_track_id: clip.track_id.clone(),
                after_track_id: clip.track_id.clone(),
                before_start: clip.start,
                after_start,
                before_duration: clip.duration,
                after_duration,
                before_source_in: clip.source_in,
                after_source_in,
                is_ripple: false,
            };
            if rejection.is_none() {
                rejection = validate_trim_bounds(clip, after_start, after_duration, after_source_in);
            }
            let ripple_diffs = if *ripple && delta != 0 {
                collect_ripple_diffs(
                    tracks,
                    clips,
                    clip,
                    clip.end(),
                    delta.saturating_neg(),
                    ripple_scope,
                    &mut rejection,
                )
            } else {
                Vec::new()
            };
            (primary, ripple_diffs)
        }
        TimelineDragKind::TrimEnd { ripple, .. } => {
            let after_duration = clip.duration.saturating_add(delta);
            let primary = ClipDiff {
                clip_id: clip.id.clone(),
                before_track_id: clip.track_id.clone(),
                after_track_id: clip.track_id.clone(),
                before_start: clip.start,
                after_start: clip.start,
                before_duration: clip.duration,
                after_duration,
                before_source_in: clip.source_in,
                after_source_in: clip.source_in,
                is_ripple: false,
            };
            if rejection.is_none() {
                rejection = validate_trim_bounds(clip, clip.start, after_duration, clip.source_in);
            }
            let ripple_diffs = if *ripple && delta != 0 {
                collect_ripple_diffs(
                    tracks,
                    clips,
                    clip,
                    clip.end(),
                    delta,
                    ripple_scope,
                    &mut rejection,
                )
            } else {
                Vec::new()
            };
            (primary, ripple_diffs)
        }
    };

    if rejection.is_none() {
        rejection = validate_overlaps(tracks, clips, &primary_diff, &ripple_diffs);
    }

    (primary_diff, ripple_diffs, rejection)
}

fn check_clip_and_track_locks(
    tracks: &[TimelineTrack],
    clip: &TimelineClip,
    kind: &TimelineDragKind,
) -> Option<TimelineRejectReason> {
    if clip.locked {
        return Some(TimelineRejectReason::ClipLocked { clip_id: clip.id.clone() });
    }
    let Some(src_track) = tracks.iter().find(|t| t.id == clip.track_id) else {
        return Some(TimelineRejectReason::TargetTrackMissing { track_id: clip.track_id.clone() });
    };
    if src_track.locked {
        return Some(TimelineRejectReason::TrackLocked { track_id: src_track.id.clone() });
    }
    if let TimelineDragKind::Move { target_track_id, .. } = kind {
        let Some(dst_track) = tracks.iter().find(|t| &t.id == target_track_id) else {
            return Some(TimelineRejectReason::TargetTrackMissing {
                track_id: target_track_id.clone(),
            });
        };
        if dst_track.locked {
            return Some(TimelineRejectReason::TrackLocked { track_id: dst_track.id.clone() });
        }
    }
    None
}

fn validate_trim_bounds(
    clip: &TimelineClip,
    after_start: Frame,
    after_duration: Frame,
    after_source_in: Frame,
) -> Option<TimelineRejectReason> {
    if after_start < 0 {
        return Some(TimelineRejectReason::NegativeFrame {
            clip_id: clip.id.clone(),
            attempted_start: after_start,
        });
    }
    if after_duration < clip.min_duration {
        return Some(TimelineRejectReason::BelowMinDuration {
            clip_id: clip.id.clone(),
            min_duration: clip.min_duration,
            attempted_duration: after_duration,
        });
    }
    if let Some(source_length) = clip.source_length {
        let attempted_end = after_source_in.saturating_add(after_duration);
        if after_source_in < 0 || attempted_end > source_length {
            return Some(TimelineRejectReason::BeyondSourceMedia {
                clip_id: clip.id.clone(),
                attempted_in: after_source_in,
                attempted_end,
                source_length,
            });
        }
    } else if after_source_in < 0 {
        return Some(TimelineRejectReason::BeyondSourceMedia {
            clip_id: clip.id.clone(),
            attempted_in: after_source_in,
            attempted_end: after_source_in.saturating_add(after_duration),
            source_length: clip.source_in.saturating_add(clip.duration),
        });
    }
    None
}

fn collect_ripple_diffs(
    tracks: &[TimelineTrack],
    clips: &[TimelineClip],
    primary: &TimelineClip,
    ripple_pivot: Frame,
    shift: FrameDelta,
    scope: RippleScope,
    rejection: &mut Option<TimelineRejectReason>,
) -> Vec<ClipDiff> {
    let unlocked_tracks: Option<BTreeSet<&TrackId>> = match scope {
        RippleScope::ActiveTrack => None,
        RippleScope::AllUnlockedTracks => Some(tracks.iter().filter(|t| !t.locked).map(|t| &t.id).collect()),
    };

    let mut diffs = Vec::new();
    for c in clips {
        let in_scope = match &unlocked_tracks {
            Some(set) => set.contains(&c.track_id),
            None => c.track_id == primary.track_id,
        };
        if c.id == primary.id || !in_scope || c.start < ripple_pivot {
            continue;
        }
        let after_start = c.start.saturating_add(shift);
        if rejection.is_none() {
            if c.locked {
                *rejection = Some(TimelineRejectReason::ClipLocked { clip_id: c.id.clone() });
            } else if after_start < 0 {
                *rejection = Some(TimelineRejectReason::NegativeFrame {
                    clip_id: c.id.clone(),
                    attempted_start: after_start,
                });
            }
        }
        diffs.push(ClipDiff {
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
    diffs.sort_unstable_by(|a, b| a.before_start.cmp(&b.before_start).then_with(|| a.clip_id.cmp(&b.clip_id)));
    diffs
}

fn check_track_intervals(
    intervals: &mut [(Frame, Frame, usize, &ClipId)],
    primary_clip_id: &ClipId,
) -> Option<TimelineRejectReason> {
    intervals.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    for pair in intervals.windows(2) {
        let (_, prev_end, _, prev_id) = pair[0];
        let (next_start, _, _, next_id) = pair[1];
        if next_start < prev_end {
            let (moving, blocking) = if *prev_id == *primary_clip_id { (prev_id, next_id) } else { (next_id, prev_id) };
            return Some(TimelineRejectReason::OverlapConflict {
                clip_id: (*moving).clone(),
                blocking_clip_id: (*blocking).clone(),
            });
        }
    }
    None
}

fn validate_overlaps(
    tracks: &[TimelineTrack],
    clips: &[TimelineClip],
    primary: &ClipDiff,
    ripple_diffs: &[ClipDiff],
) -> Option<TimelineRejectReason> {
    if ripple_diffs.is_empty() {
        let track_id = &primary.after_track_id;
        let Some(track) = tracks.iter().find(|t| &t.id == track_id) else {
            return None;
        };
        if track.allow_overlap {
            return None;
        }
        let mut intervals: Vec<(Frame, Frame, usize, &ClipId)> = Vec::with_capacity(clips.len());
        for (idx, c) in clips.iter().enumerate() {
            let (tid, start, end) = if c.id == primary.clip_id {
                (&primary.after_track_id, primary.after_start, primary.after_end())
            } else {
                (&c.track_id, c.start, c.end())
            };
            if tid == track_id {
                intervals.push((start, end, idx, &c.id));
            }
        }
        return check_track_intervals(&mut intervals, &primary.clip_id);
    }

    let mut overrides: BTreeMap<&ClipId, (&TrackId, Frame, Frame)> = BTreeMap::new();
    overrides.insert(
        &primary.clip_id,
        (&primary.after_track_id, primary.after_start, primary.after_end()),
    );
    let mut touched_tracks: BTreeSet<&TrackId> = BTreeSet::new();
    touched_tracks.insert(&primary.after_track_id);
    for d in ripple_diffs {
        overrides.insert(&d.clip_id, (&d.after_track_id, d.after_start, d.after_end()));
        touched_tracks.insert(&d.after_track_id);
    }

    let mut intervals: Vec<(Frame, Frame, usize, &ClipId)> = Vec::with_capacity(clips.len());
    for track_id in touched_tracks {
        let Some(track) = tracks.iter().find(|t| &t.id == track_id) else {
            continue;
        };
        if track.allow_overlap {
            continue;
        }
        intervals.clear();
        for (idx, c) in clips.iter().enumerate() {
            let (tid, start, end) = overrides
                .get(&c.id)
                .copied()
                .unwrap_or((&c.track_id, c.start, c.end()));
            if tid == track_id {
                intervals.push((start, end, idx, &c.id));
            }
        }
        if let Some(conflict) = check_track_intervals(&mut intervals, &primary.clip_id) {
            return Some(conflict);
        }
    }
    None
}

/// Applies validated [`ClipDiff`]s atomically to `clips` in a single pass.
pub(crate) fn apply_diffs(clips: &mut [TimelineClip], diffs: &[ClipDiff]) {
    match diffs {
        [] => {}
        [diff] => {
            for clip in clips.iter_mut() {
                if clip.id == diff.clip_id {
                    clip.track_id.clone_from(&diff.after_track_id);
                    clip.start = diff.after_start;
                    clip.duration = diff.after_duration;
                    clip.source_in = diff.after_source_in;
                }
            }
        }
        _ => {
            let lookup: BTreeMap<&ClipId, &ClipDiff> = diffs.iter().map(|d| (&d.clip_id, d)).collect();
            for clip in clips.iter_mut() {
                if let Some(diff) = lookup.get(&clip.id) {
                    clip.track_id.clone_from(&diff.after_track_id);
                    clip.start = diff.after_start;
                    clip.duration = diff.after_duration;
                    clip.source_in = diff.after_source_in;
                }
            }
        }
    }
}