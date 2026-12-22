//! Transactional drag preview, ripple diff calculation, validation, and atomic commit helpers.

use std::collections::{HashMap, HashSet};

use rune_core::SmallVec;

use super::math::{RulerTick, quantize_delta};
use super::state::index::{
    SnapPoint, TimelineIndices, check_sorted_track_overlaps, collect_override_indices,
    collect_snap_clips, collect_snap_markers, decode_snap_tag, snap_frame_bounds,
};
use super::types::{
    ClipDiff, ClipId, Frame, FrameDelta, MarkerId, RippleScope, SnapConfig, SnapMatch, SnapSource,
    TimelineClip, TimelineDragKind, TimelineDragPreview, TimelineMarker, TimelineRejectReason,
    TimelineTrack, TrackId,
};

/// Context required to evaluate a drag preview without mutating committed state.
pub(super) struct PreviewInput<'a> {
    pub tracks: &'a [TimelineTrack],
    pub clips: &'a [TimelineClip],
    pub(super) indices: &'a TimelineIndices,
    pub clip: &'a TimelineClip,
    pub kind: &'a TimelineDragKind,
    pub raw_delta_f64: f64,
    pub snap_match: Option<(FrameDelta, SnapMatch)>,
    pub alt_bypass: bool,
    pub ripple_scope: RippleScope,
}

/// Borrowed inputs for allocation-free snap candidate scanning during drag preview.
pub(super) struct SnapScan<'a> {
    pub edges: &'a [(f64, Frame)],
    pub playhead: Frame,
    pub markers: &'a [TimelineMarker],
    pub(super) markers_by_frame: &'a [(Frame, usize)],
    pub clips: &'a [TimelineClip],
    pub(super) snap_points: &'a [SnapPoint],
    pub exclude_clip: &'a ClipId,
    pub grid_ticks: &'a [RulerTick],
    pub snap: SnapConfig,
    pub px_per_frame: f64,
}

#[derive(Clone, Copy)]
enum SnapRef<'a> {
    Playhead,
    Marker(&'a MarkerId),
    ClipStart(&'a ClipId),
    ClipEnd(&'a ClipId),
    Grid,
}

impl SnapRef<'_> {
    #[inline]
    fn priority(self) -> u8 {
        match self {
            Self::Playhead => 0,
            Self::Marker(_) => 1,
            Self::ClipStart(_) | Self::ClipEnd(_) => 2,
            Self::Grid => 3,
        }
    }
}

#[inline]
fn consider_snap<'a>(
    best: &mut Option<(f64, FrameDelta, Frame, SnapRef<'a>)>,
    edge: (f64, Frame),
    scale: (f64, f64),
    frame: Frame,
    source: SnapRef<'a>,
) {
    let dist_px = ((frame as f64) - edge.0).abs() * scale.0;
    if dist_px <= scale.1 {
        let replace = match *best {
            None => true,
            Some((bd, _, _, bs)) => {
                dist_px < bd - 1e-6 || ((dist_px - bd).abs() <= 1e-6 && source.priority() < bs.priority())
            }
        };
        if replace {
            *best = Some((dist_px, frame.saturating_sub(edge.1), frame, source));
        }
    }
}

/// Finds the closest snap match without allocating a candidate list or cloning non-winning IDs,
/// preserving exact iteration order and `1e-6` priority tie-breaking of `find_best_snap`.
pub(super) fn pick_best_snap(scan: &SnapScan<'_>) -> Option<(FrameDelta, SnapMatch)> {
    let scale = (scan.px_per_frame, f64::from(scan.snap.threshold_px));
    let mut best: Option<(f64, FrameDelta, Frame, SnapRef<'_>)> = None;
    for &edge in scan.edges {
        if !edge.0.is_finite() { continue; }
        if scan.snap.snap_to_playhead {
            consider_snap(&mut best, edge, scale, scan.playhead, SnapRef::Playhead);
        }
        let bounds = (scan.snap.snap_to_markers || scan.snap.snap_to_clips)
            .then(|| snap_frame_bounds(edge.0, scale.0, scale.1));
        if scan.snap.snap_to_markers
            && let Some((lo, hi)) = bounds
        {
            if let Some(idxs) = collect_snap_markers(scan.markers_by_frame, lo, hi, scan.markers.len()) {
                for &mi in idxs.as_slice() {
                    let m = &scan.markers[mi];
                    consider_snap(&mut best, edge, scale, m.frame, SnapRef::Marker(&m.id));
                }
            } else {
                for m in scan.markers { consider_snap(&mut best, edge, scale, m.frame, SnapRef::Marker(&m.id)); }
            }
        }
        if scan.snap.snap_to_clips
            && let Some((lo, hi)) = bounds
        {
            if let Some(tags) = collect_snap_clips(scan.snap_points, scan.clips, scan.exclude_clip, lo, hi) {
                for &tag in tags.as_slice() {
                    let (ci, is_end) = decode_snap_tag(tag);
                    let c = &scan.clips[ci];
                    if is_end {
                        consider_snap(&mut best, edge, scale, c.end(), SnapRef::ClipEnd(&c.id));
                    } else {
                        consider_snap(&mut best, edge, scale, c.start, SnapRef::ClipStart(&c.id));
                    }
                }
            } else {
                for c in scan.clips {
                    if &c.id == scan.exclude_clip { continue; }
                    consider_snap(&mut best, edge, scale, c.start, SnapRef::ClipStart(&c.id));
                    consider_snap(&mut best, edge, scale, c.end(), SnapRef::ClipEnd(&c.id));
                }
            }
        }
        for tick in scan.grid_ticks {
            if tick.major { consider_snap(&mut best, edge, scale, tick.frame, SnapRef::Grid); }
        }
    }
    best.map(|(dist_px, delta, frame, src)| {
        let source = match src {
            SnapRef::Playhead => SnapSource::Playhead,
            SnapRef::Marker(id) => SnapSource::Marker(id.clone()),
            SnapRef::ClipStart(id) => SnapSource::ClipStart(id.clone()),
            SnapRef::ClipEnd(id) => SnapSource::ClipEnd(id.clone()),
            SnapRef::Grid => SnapSource::Grid,
        };
        (delta, SnapMatch { frame, source, distance_px: dist_px as f32 })
    })
}

/// Computes a full [`TimelineDragPreview`] (snapped/quantized delta, primary diff, ripple diffs,
/// and live validation) strictly without mutating `tracks` or `clips`.
pub(super) fn compute_drag_preview(input: PreviewInput<'_>) -> TimelineDragPreview {
    let raw_delta = quantize_delta(input.raw_delta_f64);
    let (delta, snap_match) = match input.snap_match {
        Some((snapped_delta, matched)) => (snapped_delta, Some(matched)),
        None => (raw_delta, None),
    };
    let (primary_diff, ripple_diffs, rejection) = build_diffs_and_validate(
        input.tracks,
        input.clips,
        input.indices,
        input.clip,
        input.kind,
        delta,
        input.ripple_scope,
    );
    TimelineDragPreview {
        kind: input.kind.clone(),
        raw_delta,
        delta,
        snap: snap_match,
        alt_bypass: input.alt_bypass,
        primary_diff,
        ripple_diffs,
        rejection,
    }
}

pub(crate) fn drag_snap_edges(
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

pub(super) fn build_diffs_and_validate(
    tracks: &[TimelineTrack],
    clips: &[TimelineClip],
    indices: &TimelineIndices,
    clip: &TimelineClip,
    kind: &TimelineDragKind,
    delta: FrameDelta,
    ripple_scope: RippleScope,
) -> (ClipDiff, Vec<ClipDiff>, Option<TimelineRejectReason>) {
    let mut rejection = check_clip_and_track_locks(tracks, indices, clip, kind);
    let unique_clips = indices.clip_index.len() == clips.len();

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
                    indices,
                    unique_clips,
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
                    indices,
                    unique_clips,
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
        rejection = validate_overlaps(tracks, clips, indices, unique_clips, &primary_diff, &ripple_diffs);
    }

    (primary_diff, ripple_diffs, rejection)
}

fn check_clip_and_track_locks(
    tracks: &[TimelineTrack],
    indices: &TimelineIndices,
    clip: &TimelineClip,
    kind: &TimelineDragKind,
) -> Option<TimelineRejectReason> {
    if clip.locked {
        return Some(TimelineRejectReason::ClipLocked { clip_id: clip.id.clone() });
    }
    let Some(src_track) = indices.track_index.get(&clip.track_id).and_then(|&ti| tracks.get(ti)) else {
        return Some(TimelineRejectReason::TargetTrackMissing { track_id: clip.track_id.clone() });
    };
    if src_track.locked {
        return Some(TimelineRejectReason::TrackLocked { track_id: src_track.id.clone() });
    }
    if let TimelineDragKind::Move { target_track_id, .. } = kind {
        let Some(dst_track) = indices.track_index.get(target_track_id).and_then(|&ti| tracks.get(ti)) else {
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
    indices: &TimelineIndices,
    unique_clips: bool,
    primary: &TimelineClip,
    ripple_pivot: Frame,
    shift: FrameDelta,
    scope: RippleScope,
    rejection: &mut Option<TimelineRejectReason>,
) -> Vec<ClipDiff> {
    let mut diffs = Vec::new();
    let need_rej = rejection.is_none();
    let mut best_rej: Option<(usize, TimelineRejectReason)> = None;
    let mut push_clip = |ci: usize, c: &TimelineClip| {
        if c.id == primary.id { return; }
        let after_start = c.start.saturating_add(shift);
        if need_rej && best_rej.as_ref().is_none_or(|(prev, _)| ci < *prev) {
            if c.locked {
                best_rej = Some((ci, TimelineRejectReason::ClipLocked { clip_id: c.id.clone() }));
            } else if after_start < 0 {
                best_rej = Some((ci, TimelineRejectReason::NegativeFrame {
                    clip_id: c.id.clone(),
                    attempted_start: after_start,
                }));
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
    };
    match scope {
        RippleScope::ActiveTrack => {
            if unique_clips && let Some(&ti) = indices.track_index.get(&primary.track_id) {
                for span in indices.spans_from(ti, ripple_pivot) {
                    push_clip(span.clip_idx, &clips[span.clip_idx]);
                }
            } else {
                for (ci, c) in clips.iter().enumerate() {
                    if c.start >= ripple_pivot && c.track_id == primary.track_id { push_clip(ci, c); }
                }
            }
        }
        RippleScope::AllUnlockedTracks if unique_clips && indices.track_index.len() == tracks.len() => {
            for (ti, track) in tracks.iter().enumerate() {
                if track.locked { continue; }
                for span in indices.spans_from(ti, ripple_pivot) {
                    push_clip(span.clip_idx, &clips[span.clip_idx]);
                }
            }
        }
        RippleScope::AllUnlockedTracks => {
            let unlocked = if tracks.len() <= SMALL_LOOKUP_LIMIT {
                UnlockedTracks::Linear(tracks)
            } else {
                let count = tracks.iter().filter(|t| !t.locked).count();
                if count == 0 { return Vec::new(); }
                let mut set = HashSet::with_capacity(count);
                set.extend(tracks.iter().filter(|t| !t.locked).map(|t| &t.id));
                UnlockedTracks::Set(set)
            };
            for (ci, c) in clips.iter().enumerate() {
                if c.start >= ripple_pivot && unlocked.contains(&c.track_id) { push_clip(ci, c); }
            }
        }
    }
    if let Some((_, reason)) = best_rej { *rejection = Some(reason); }
    rune_core::sort::small_sort_unstable_by(&mut diffs, |a, b| a.before_start.cmp(&b.before_start).then_with(|| a.clip_id.cmp(&b.clip_id)).is_lt());
    diffs
}

fn check_track_intervals(
    intervals: &mut [(Frame, Frame, usize, &ClipId)],
    primary_clip_id: &ClipId,
) -> Option<TimelineRejectReason> {
    rune_core::sort::small_sort_unstable_by(intervals, |a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)).is_lt());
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

/// Upper bound on linear-scan or binary-search entries before promoting to SipHash `HashMap`/`HashSet`.
const SMALL_LOOKUP_LIMIT: usize = 16;

type TrackInterval<'a> = (Frame, Frame, usize, &'a ClipId);

enum UnlockedTracks<'a> {
    Linear(&'a [TimelineTrack]),
    Set(HashSet<&'a TrackId>),
}

impl UnlockedTracks<'_> {
    #[inline]
    fn contains(&self, id: &TrackId) -> bool {
        match self {
            Self::Linear(tracks) => tracks.iter().any(|t| !t.locked && &t.id == id),
            Self::Set(set) => set.contains(id),
        }
    }
}

enum DiffLookup<'a> {
    Inline(&'a ClipDiff, &'a [ClipDiff]),
    Map(HashMap<&'a ClipId, &'a ClipDiff>),
}

impl<'a> DiffLookup<'a> {
    fn new(primary: &'a ClipDiff, rest: &'a [ClipDiff]) -> Self {
        if rest.len() < SMALL_LOOKUP_LIMIT {
            return Self::Inline(primary, rest);
        }
        let mut map = HashMap::with_capacity(rest.len() + 1);
        map.insert(&primary.clip_id, primary);
        for d in rest {
            map.insert(&d.clip_id, d);
        }
        Self::Map(map)
    }

    #[inline]
    fn get(&self, id: &ClipId) -> Option<&'a ClipDiff> {
        match self {
            Self::Inline(primary, rest) => {
                // Reverse scan preserves last-wins parity with `BTreeMap::insert`.
                if let Some(d) = rest.iter().rev().find(|d| &d.clip_id == id) {
                    return Some(d);
                }
                (&primary.clip_id == id).then_some(*primary)
            }
            Self::Map(map) => map.get(id).copied(),
        }
    }
}

enum TrackIndex<'a, 'b> {
    Sorted(&'b [&'a TrackId]),
    Map(HashMap<&'a TrackId, usize>),
}

impl<'a, 'b> TrackIndex<'a, 'b> {
    fn new(sorted_unique: &'b [&'a TrackId]) -> Self {
        if sorted_unique.len() <= SMALL_LOOKUP_LIMIT {
            return Self::Sorted(sorted_unique);
        }
        let mut map = HashMap::with_capacity(sorted_unique.len());
        for (idx, &id) in sorted_unique.iter().enumerate() {
            map.insert(id, idx);
        }
        Self::Map(map)
    }

    #[inline]
    fn get(&self, id: &TrackId) -> Option<usize> {
        match self {
            Self::Sorted(ids) => ids.binary_search_by(|probe| (*probe).cmp(id)).ok(),
            Self::Map(map) => map.get(id).copied(),
        }
    }
}

#[inline]
fn effective_clip_span<'a>(
    clip: &'a TimelineClip,
    overrides: &DiffLookup<'a>,
) -> (&'a TrackId, Frame, Frame) {
    if let Some(diff) = overrides.get(&clip.id) {
        (&diff.after_track_id, diff.after_start, diff.after_end())
    } else {
        (&clip.track_id, clip.start, clip.end())
    }
}

fn check_single_track_overlaps(
    clips: &[TimelineClip],
    track_id: &TrackId,
    primary_clip_id: &ClipId,
    overrides: &DiffLookup<'_>,
) -> Option<TimelineRejectReason> {
    let mut intervals: Vec<TrackInterval<'_>> = Vec::new();
    for (idx, c) in clips.iter().enumerate() {
        let (tid, start, end) = effective_clip_span(c, overrides);
        if tid == track_id {
            intervals.push((start, end, idx, &c.id));
        }
    }
    check_track_intervals(&mut intervals, primary_clip_id)
}

fn check_multi_track_overlaps(
    clips: &[TimelineClip],
    primary_clip_id: &ClipId,
    track_index: &TrackIndex<'_, '_>,
    track_state: &[u8],
    overrides: &DiffLookup<'_>,
) -> Option<TimelineRejectReason> {
    let track_count = track_state.len();
    let mut counts: SmallVec<usize, SMALL_LOOKUP_LIMIT> = SmallVec::with_capacity(track_count);
    for _ in 0..track_count {
        counts.push(0);
    }
    let mut tagged: Vec<(usize, TrackInterval<'_>)> = Vec::new();
    for (idx, c) in clips.iter().enumerate() {
        let (tid, start, end) = effective_clip_span(c, overrides);
        if let Some(ti) = track_index.get(tid)
            && track_state[ti] == 1
        {
            tagged.push((ti, (start, end, idx, &c.id)));
            counts[ti] += 1;
        }
    }
    if tagged.len() < 2 || !counts.iter().any(|&count| count >= 2) {
        return None;
    }
    let mut offsets: SmallVec<usize, SMALL_LOOKUP_LIMIT> = SmallVec::with_capacity(track_count);
    let mut cursor = 0usize;
    for &count in counts.as_slice() {
        offsets.push(cursor);
        cursor += count;
    }
    let mut flat = vec![tagged[0].1; tagged.len()];
    for (ti, interval) in tagged {
        let pos = offsets[ti];
        flat[pos] = interval;
        offsets[ti] = pos + 1;
    }
    let mut start = 0usize;
    for &count in counts.as_slice() {
        let end = start + count;
        if count >= 2
            && let Some(conflict) = check_track_intervals(&mut flat[start..end], primary_clip_id)
        {
            return Some(conflict);
        }
        start = end;
    }
    None
}

fn check_single_track_overlaps_indexed(
    clips: &[TimelineClip],
    indices: &TimelineIndices,
    bucket: usize,
    track_id: &TrackId,
    primary_clip_id: &ClipId,
    overrides: &DiffLookup<'_>,
) -> Option<TimelineRejectReason> {
    let mut intervals: Vec<TrackInterval<'_>> = Vec::with_capacity(indices.track_clips[bucket].len() + 1);
    for &idx in &indices.track_clips[bucket] {
        let c = &clips[idx];
        let (tid, start, end) = effective_clip_span(c, overrides);
        if tid == track_id { intervals.push((start, end, idx, &c.id)); }
    }
    if let Some(&pci) = indices.clip_index.get(primary_clip_id) && &clips[pci].track_id != track_id {
        let (tid, start, end) = effective_clip_span(&clips[pci], overrides);
        if tid == track_id { intervals.push((start, end, pci, &clips[pci].id)); }
    }
    check_track_intervals(&mut intervals, primary_clip_id)
}

fn validate_overlaps(
    tracks: &[TimelineTrack],
    clips: &[TimelineClip],
    indices: &TimelineIndices,
    unique_clips: bool,
    primary: &ClipDiff,
    ripple_diffs: &[ClipDiff],
) -> Option<TimelineRejectReason> {
    if clips.len() < 2 {
        return None;
    }
    let unique = unique_clips && indices.track_index.len() == tracks.len();
    let small_cis = if unique && ripple_diffs.len() < SMALL_LOOKUP_LIMIT {
        collect_override_indices::<SMALL_LOOKUP_LIMIT>(indices, primary, ripple_diffs)
    } else {
        None
    };
    if ripple_diffs.iter().all(|d| d.after_track_id == primary.after_track_id) {
        let track_id = &primary.after_track_id;
        let &bucket = indices.track_index.get(track_id)?;
        if tracks[bucket].allow_overlap {
            return None;
        }
        if let Some(all_cis) = small_cis.as_ref() && !indices.track_has_overlap(bucket) {
            return check_sorted_track_overlaps::<SMALL_LOOKUP_LIMIT>(indices.track_spans(bucket), clips, track_id, primary, ripple_diffs, all_cis.as_slice());
        }
        let overrides = DiffLookup::new(primary, ripple_diffs);
        if unique {
            return check_single_track_overlaps_indexed(clips, indices, bucket, track_id, &primary.clip_id, &overrides);
        }
        return check_single_track_overlaps(clips, track_id, &primary.clip_id, &overrides);
    }

    let mut touched: Vec<&TrackId> =
        Vec::with_capacity((ripple_diffs.len() + 1).min(tracks.len().max(SMALL_LOOKUP_LIMIT)));
    touched.push(&primary.after_track_id);
    for d in ripple_diffs {
        touched.push(&d.after_track_id);
    }
    rune_core::sort::small_sort_unstable_by(&mut touched, |a, b| a < b);
    touched.dedup();

    let track_count = touched.len();
    let track_index = TrackIndex::new(&touched);
    let mut track_state: SmallVec<u8, SMALL_LOOKUP_LIMIT> = SmallVec::with_capacity(track_count);
    for _ in 0..track_count {
        track_state.push(0);
    }
    // Track the first matching entry per ID (matching `Iterator::find`): 0 unseen, 1 check, 2 allow.
    let mut unseen = track_count;
    let mut checked_count = 0usize;
    let mut only_checked = 0usize;
    for track in tracks {
        if let Some(ti) = track_index.get(&track.id)
            && track_state[ti] == 0
        {
            if track.allow_overlap {
                track_state[ti] = 2;
            } else {
                track_state[ti] = 1;
                checked_count += 1;
                only_checked = ti;
            }
            unseen -= 1;
            if unseen == 0 {
                break;
            }
        }
    }
    if checked_count == 0 {
        return None;
    }
    if let Some(all_cis) = small_cis.as_ref() {
        let mut overrides = None;
        for (ti, &tid) in touched.iter().enumerate() {
            if track_state[ti] != 1 { continue; }
            let Some(&bucket) = indices.track_index.get(tid) else { continue };
            let conflict = if !indices.track_has_overlap(bucket) {
                check_sorted_track_overlaps::<SMALL_LOOKUP_LIMIT>(indices.track_spans(bucket), clips, tid, primary, ripple_diffs, all_cis.as_slice())
            } else {
                let ov = overrides.get_or_insert_with(|| DiffLookup::new(primary, ripple_diffs));
                check_single_track_overlaps_indexed(clips, indices, bucket, tid, &primary.clip_id, ov)
            };
            if conflict.is_some() { return conflict; }
        }
        return None;
    }
    let overrides = DiffLookup::new(primary, ripple_diffs);
    if checked_count == 1 {
        return check_single_track_overlaps(clips, touched[only_checked], &primary.clip_id, &overrides);
    }
    check_multi_track_overlaps(clips, &primary.clip_id, &track_index, track_state.as_slice(), &overrides)
}

/// Applies validated [`ClipDiff`]s atomically to `clips` in a single pass.
pub(crate) fn apply_diffs(clips: &mut [TimelineClip], diffs: &[ClipDiff]) {
    let Some((first, rest)) = diffs.split_first() else {
        return;
    };
    let lookup = DiffLookup::new(first, rest);
    for clip in clips.iter_mut() {
        if let Some(diff) = lookup.get(&clip.id) {
            clip.track_id.clone_from(&diff.after_track_id);
            clip.start = diff.after_start;
            clip.duration = diff.after_duration;
            clip.source_in = diff.after_source_in;
        }
    }
}