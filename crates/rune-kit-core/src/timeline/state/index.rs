//! Lazy ID maps and frame-sorted spatial indices for [`TimelineState`](super::TimelineState).
//!
//! Maintains:
//! - SipHash ID maps and per-track clip index lists (`track_clips`) in strictly ascending `clips` order.
//! - Flat frame-sorted `track_spans` (ordered by `(start, raw_end, clip_idx)`) with `prefix_max_end`
//!   for `O(log N + scan)` range/hit queries (a long early span can keep `prefix_max_end` high and
//!   force a backward scan past non-overlapping siblings), `O(log N + R)` downstream ripple scans,
//!   and `O(log N)` non-overlapping conflict checks.
//! - Frame-sorted `snap_points` (`(frame, (clip_idx << 1) | is_end)`) for all clips.
//! - Frame-sorted `markers_by_frame` (`(frame, marker_idx)`) for all markers.
//!
//! All three frame-sorted buffers are rebuilt lazily on first query after a relevant mutation and
//! reuse their `Vec` allocations across rebuilds via `.clear()`.

use std::collections::HashMap;

use rune_core::SmallVec;

use crate::timeline::math::frame_to_x;
use crate::timeline::types::{
    ClipDiff, ClipId, Frame, TimelineClip, TimelineMarker, TimelineRejectReason, TimelineTrack,
    TrackId,
};

/// Sync mask bit for the base ID maps and `track_clips` buckets.
pub(in crate::timeline) const IDX_BASE: u8 = 1 << 0;
/// Sync mask bit for frame-sorted `track_spans` with `prefix_max_end` (implies `IDX_BASE`).
pub(in crate::timeline) const IDX_SPANS: u8 = 1 << 1;
/// Sync mask bit for frame-sorted clip `snap_points` (implies `IDX_BASE`).
pub(in crate::timeline) const IDX_SNAPS: u8 = 1 << 2;
/// Sync mask bit for frame-sorted `markers_by_frame`.
pub(in crate::timeline) const IDX_MARKERS: u8 = 1 << 3;

/// One clip interval inside a track's frame-sorted span slice, augmented with `prefix_max_end`.
#[derive(Clone, Copy)]
pub(in crate::timeline) struct TrackSpan {
    /// Inclusive starting frame (`clip.start`).
    pub(in crate::timeline) start: Frame,
    /// Unclamped ending frame (`clip.end()`), matching overlap and visibility checks.
    pub(in crate::timeline) raw_end: Frame,
    /// Non-shrinking ending frame (`start.saturating_add(duration.max(0))`), guaranteeing
    /// `end >= raw_end` and `end >= start` so range queries never miss negative-duration clips.
    pub(in crate::timeline) end: Frame,
    /// Running maximum of `end` over `0..=i` within the enclosing track bucket.
    pub(in crate::timeline) prefix_max_end: Frame,
    /// Original index inside `TimelineState::clips`.
    pub(in crate::timeline) clip_idx: usize,
}

#[derive(Clone, Copy, Default)]
struct TrackSpanBucket {
    start: usize,
    end: usize,
    /// `true` when any adjacent pair in this bucket's `(start, raw_end, clip_idx)`-sorted slice
    /// already satisfies `next.start < prev.raw_end`.
    has_overlap: bool,
}

/// One clip boundary snap candidate ordered by `(frame, tag)`.
#[derive(Clone, Copy)]
pub(in crate::timeline) struct SnapPoint {
    pub(in crate::timeline) frame: Frame,
    /// `(clip_idx << 1) | usize::from(is_end)` so ascending `tag` matches `(clip_idx, is_end)`.
    pub(in crate::timeline) tag: usize,
}

impl SnapPoint {
    #[inline]
    fn new(frame: Frame, clip_idx: usize, is_end: bool) -> Self {
        Self { frame, tag: (clip_idx << 1) | usize::from(is_end) }
    }

    #[inline]
    fn clip_idx(self) -> usize {
        self.tag >> 1
    }
}

/// Decodes a [`SnapPoint::tag`] back into `(clip_idx, is_end)`.
#[inline]
pub(in crate::timeline) fn decode_snap_tag(tag: usize) -> (usize, bool) {
    (tag >> 1, (tag & 1) != 0)
}

/// SipHash-backed ID maps, per-track clip index lists, and lazy frame-sorted spatial indices.
#[derive(Default)]
pub(in crate::timeline) struct TimelineIndices {
    pub(in crate::timeline) clip_index: HashMap<ClipId, usize>,
    pub(in crate::timeline) track_index: HashMap<TrackId, usize>,
    pub(in crate::timeline) track_clips: Vec<Vec<usize>>,
    pub(super) clip_track: Vec<Option<usize>>,
    pub(super) orphan_clips: usize,
    pub(super) pending_clip: Option<(usize, Frame, Frame)>,
    pub(super) pending_track: Option<usize>,
    pub(in crate::timeline) track_spans: Vec<TrackSpan>,
    track_span_buckets: Vec<TrackSpanBucket>,
    pub(in crate::timeline) snap_points: Vec<SnapPoint>,
    pub(in crate::timeline) markers_by_frame: Vec<(Frame, usize)>,
    pub(in crate::timeline) spans_rev: u64,
    pub(in crate::timeline) built_spans_rev: u64,
    pub(in crate::timeline) snaps_rev: u64,
    pub(in crate::timeline) built_snaps_rev: u64,
    pub(in crate::timeline) markers_rev: u64,
    pub(in crate::timeline) built_markers_rev: u64,
    max_clip_end: Option<Frame>,
    max_marker_frame: Option<(usize, Frame)>,
}

impl TimelineIndices {
    #[inline]
    pub(super) fn needs_sync(&self, t: usize, c: usize) -> bool {
        self.track_clips.len() != t
            || self.clip_track.len() != c
            || self.pending_clip.is_some()
            || self.pending_track.is_some()
    }

    #[inline]
    pub(super) fn spans_dirty(&self, t: usize) -> bool {
        self.spans_rev != self.built_spans_rev || self.track_span_buckets.len() != t
    }

    #[inline]
    pub(super) fn snaps_dirty(&self, c: usize) -> bool {
        self.snaps_rev != self.built_snaps_rev || self.snap_points.len() != c.saturating_mul(2)
    }

    #[inline]
    pub(super) fn markers_dirty(&self, m: usize) -> bool {
        self.markers_rev != self.built_markers_rev || self.markers_by_frame.len() != m
    }

    #[inline]
    pub(super) fn invalidate_spans(&mut self) {
        self.spans_rev = self.spans_rev.wrapping_add(1);
    }

    #[inline]
    pub(super) fn invalidate_snaps(&mut self) {
        self.snaps_rev = self.snaps_rev.wrapping_add(1);
        self.max_clip_end = None;
    }

    #[inline]
    pub(super) fn invalidate_markers(&mut self) {
        self.markers_rev = self.markers_rev.wrapping_add(1);
        self.max_marker_frame = None;
    }

    #[inline]
    pub(super) fn on_track_pushed(&mut self, adopted_orphans: bool) {
        if !adopted_orphans
            && self.spans_rev == self.built_spans_rev
            && self.track_span_buckets.len() + 1 == self.track_clips.len()
        {
            let pos = self.track_spans.len();
            self.track_span_buckets.push(TrackSpanBucket { start: pos, end: pos, has_overlap: false });
        } else {
            self.invalidate_spans();
        }
    }

    #[inline]
    pub(in crate::timeline) fn bucket_for_track(&self, tracks: &[TimelineTrack], ti: usize) -> usize {
        if self.track_index.len() == tracks.len() {
            ti
        } else {
            self.track_index.get(&tracks[ti].id).copied().unwrap_or(ti)
        }
    }

    pub(super) fn sync(&mut self, tracks: &[TimelineTrack], clips: &[TimelineClip]) {
        if self.track_clips.len() != tracks.len() || self.clip_track.len() != clips.len() {
            self.rebuild(tracks, clips);
            return;
        }
        if let Some(ti) = self.pending_track.take()
            && tracks.get(ti).is_none_or(|t| self.track_index.get(&t.id) != Some(&ti))
        {
            self.rebuild(tracks, clips);
            return;
        }
        let Some((ci, prev_start, prev_duration)) = self.pending_clip.take() else { return };
        let Some(clip) = clips.get(ci) else {
            self.rebuild(tracks, clips);
            return;
        };
        if self.clip_index.get(&clip.id) != Some(&ci) {
            self.rebuild(tracks, clips);
            return;
        }
        let prev = self.clip_track[ci];
        let same = match prev {
            Some(ti) => tracks.get(ti).is_some_and(|t| t.id == clip.track_id),
            None => !self.track_index.contains_key(&clip.track_id),
        };
        if !same {
            self.set_clip_track(ci, prev, self.track_index.get(&clip.track_id).copied());
            self.invalidate_spans();
        }
        if clip.start != prev_start || clip.duration != prev_duration {
            self.invalidate_spans();
            self.invalidate_snaps();
        }
    }

    pub(super) fn rebuild(&mut self, tracks: &[TimelineTrack], clips: &[TimelineClip]) {
        self.track_index.clear();
        self.track_index.reserve(tracks.len());
        for bucket in &mut self.track_clips {
            bucket.clear();
        }
        self.track_clips.resize_with(tracks.len(), Vec::new);
        for (ti, t) in tracks.iter().enumerate() {
            self.track_index.entry(t.id.clone()).or_insert(ti);
        }
        self.clip_index.clear();
        self.clip_index.reserve(clips.len());
        self.clip_track.clear();
        self.clip_track.reserve(clips.len());
        self.orphan_clips = 0;
        let mut max_end = 0;
        for (ci, c) in clips.iter().enumerate() {
            self.clip_index.entry(c.id.clone()).or_insert(ci);
            let ti = self.track_index.get(&c.track_id).copied();
            match ti {
                Some(ti) => self.track_clips[ti].push(ci),
                None => self.orphan_clips += 1,
            }
            self.clip_track.push(ti);
            let end = c.end();
            max_end = if ci == 0 { end } else { max_end.max(end) };
        }
        self.pending_clip = None;
        self.pending_track = None;
        self.invalidate_spans();
        self.invalidate_snaps();
        self.max_clip_end = Some(max_end);
    }

    pub(super) fn set_clip_track(&mut self, ci: usize, prev: Option<usize>, next: Option<usize>) {
        match prev {
            Some(ti) => {
                if let Ok(p) = self.track_clips[ti].binary_search(&ci) {
                    self.track_clips[ti].remove(p);
                }
            }
            None => self.orphan_clips = self.orphan_clips.saturating_sub(1),
        }
        match next {
            Some(ti) => {
                if let Err(p) = self.track_clips[ti].binary_search(&ci) {
                    self.track_clips[ti].insert(p, ci);
                }
            }
            None => self.orphan_clips += 1,
        }
        self.clip_track[ci] = next;
    }

    pub(super) fn ensure_track_spans(&mut self, tracks: &[TimelineTrack], clips: &[TimelineClip]) {
        if !self.spans_dirty(tracks.len()) {
            return;
        }
        self.track_spans.clear();
        self.track_spans.reserve(clips.len().saturating_sub(self.orphan_clips));
        self.track_span_buckets.clear();
        self.track_span_buckets.reserve(tracks.len());
        for members in &self.track_clips {
            let start = self.track_spans.len();
            let mut sorted = true;
            let mut prev_key = (Frame::MIN, Frame::MIN, 0usize);
            for (pos, &ci) in members.iter().enumerate() {
                let clip = &clips[ci];
                let raw_end = clip.end();
                let end = clip.start.saturating_add(clip.duration.max(0));
                let key = (clip.start, raw_end, ci);
                if pos > 0 && key < prev_key {
                    sorted = false;
                }
                prev_key = key;
                self.track_spans.push(TrackSpan {
                    start: clip.start,
                    raw_end,
                    end,
                    prefix_max_end: end,
                    clip_idx: ci,
                });
            }
            let end = self.track_spans.len();
            let slice = &mut self.track_spans[start..end];
            if !sorted {
                rune_core::sort::small_sort_unstable_by(slice, |a, b| {
                    (a.start, a.raw_end, a.clip_idx) < (b.start, b.raw_end, b.clip_idx)
                });
            }
            let mut has_overlap = false;
            if let Some(first) = slice.first() {
                let mut running_max = first.end;
                let mut prev_raw_end = first.raw_end;
                for span in &mut slice[1..] {
                    if span.start < prev_raw_end {
                        has_overlap = true;
                    }
                    if span.end > running_max {
                        running_max = span.end;
                    }
                    span.prefix_max_end = running_max;
                    prev_raw_end = span.raw_end;
                }
            }
            self.track_span_buckets.push(TrackSpanBucket { start, end, has_overlap });
        }
        self.built_spans_rev = self.spans_rev;
    }

    pub(super) fn ensure_snap_points(&mut self, clips: &[TimelineClip]) {
        let needed = clips.len().saturating_mul(2);
        if !self.snaps_dirty(clips.len()) {
            return;
        }
        self.snap_points.clear();
        self.snap_points.reserve(needed);
        let mut sorted = true;
        let mut prev_key = (Frame::MIN, 0usize);
        for (ci, clip) in clips.iter().enumerate() {
            let start_pt = SnapPoint::new(clip.start, ci, false);
            let end_pt = SnapPoint::new(clip.end(), ci, true);
            let sk = (start_pt.frame, start_pt.tag);
            let ek = (end_pt.frame, end_pt.tag);
            if (ci > 0 && sk < prev_key) || ek < sk {
                sorted = false;
            }
            prev_key = ek;
            self.snap_points.push(start_pt);
            self.snap_points.push(end_pt);
        }
        if !sorted {
            rune_core::sort::small_sort_unstable_by(&mut self.snap_points, |a, b| {
                (a.frame, a.tag) < (b.frame, b.tag)
            });
        }
        self.built_snaps_rev = self.snaps_rev;
    }

    pub(super) fn ensure_markers(&mut self, markers: &[TimelineMarker]) {
        if !self.markers_dirty(markers.len()) {
            return;
        }
        self.markers_by_frame.clear();
        self.markers_by_frame.reserve(markers.len());
        let mut sorted = true;
        let mut prev_frame = Frame::MIN;
        for (mi, marker) in markers.iter().enumerate() {
            if mi > 0 && marker.frame < prev_frame {
                sorted = false;
            }
            prev_frame = marker.frame;
            self.markers_by_frame.push((marker.frame, mi));
        }
        if !sorted {
            rune_core::sort::small_sort_unstable_by(&mut self.markers_by_frame, |a, b| a < b);
        }
        self.built_markers_rev = self.markers_rev;
    }

    pub(super) fn content_end_frame(
        &mut self,
        clips: &[TimelineClip],
        markers: &[TimelineMarker],
    ) -> Frame {
        let clip_end = match self.max_clip_end {
            Some(end) => end,
            None => {
                let end = clips.iter().map(TimelineClip::end).max().unwrap_or(0);
                self.max_clip_end = Some(end);
                end
            }
        };
        let marker_end = if !self.markers_dirty(markers.len()) {
            self.markers_by_frame.last().map_or(0, |&(f, _)| f)
        } else {
            match self.max_marker_frame {
                Some((len, end)) if len == markers.len() => end,
                _ => {
                    let end = markers.iter().map(|m| m.frame).max().unwrap_or(0);
                    self.max_marker_frame = Some((markers.len(), end));
                    end
                }
            }
        };
        clip_end.max(marker_end)
    }

    #[inline]
    pub(in crate::timeline) fn track_spans(&self, bucket: usize) -> &[TrackSpan] {
        let b = self.track_span_buckets[bucket];
        &self.track_spans[b.start..b.end]
    }

    #[inline]
    pub(in crate::timeline) fn track_has_overlap(&self, bucket: usize) -> bool {
        self.track_span_buckets[bucket].has_overlap
    }

    /// Visits every span in `bucket` whose `[start, end]` overlaps `[q_start, q_end]`, scanning
    /// backwards from the upper bound and stopping once `prefix_max_end < q_start`.
    #[inline]
    pub(in crate::timeline) fn for_each_overlapping_span(
        &self,
        bucket: usize,
        q_start: Frame,
        q_end: Frame,
        mut visit: impl FnMut(&TrackSpan),
    ) {
        if q_start > q_end {
            return;
        }
        let spans = self.track_spans(bucket);
        let mut i = spans.partition_point(|s| s.start <= q_end);
        while i > 0 && spans[i - 1].prefix_max_end >= q_start {
            i -= 1;
            let span = &spans[i];
            if span.end >= q_start {
                visit(span);
            }
        }
    }

    /// Returns the subslice of `bucket`'s sorted spans with `start >= pivot`.
    #[inline]
    pub(in crate::timeline) fn spans_from(&self, bucket: usize, pivot: Frame) -> &[TrackSpan] {
        let spans = self.track_spans(bucket);
        let lo = spans.partition_point(|s| s.start < pivot);
        &spans[lo..]
    }

    /// Finds the highest-index interior clip hit, or else the highest-index `±2 px` exterior trim
    /// hit (on clips `>= 6 px` wide), preserving exact reverse painter order.
    pub(in crate::timeline) fn find_hit_in_track(
        &self,
        clips: &[TimelineClip],
        bucket: usize,
        lane_x: f32,
        scroll_frame: f64,
        px_per_frame: f64,
    ) -> Option<(usize, bool)> {
        let Some((q_lo, q_hi)) = hit_frame_bounds(lane_x, scroll_frame, px_per_frame) else {
            let mut exterior = None;
            for &ci in self.track_clips[bucket].iter().rev() {
                let clip = &clips[ci];
                let x0 = frame_to_x(clip.start as f64, scroll_frame, px_per_frame);
                let x1 = frame_to_x(clip.end() as f64, scroll_frame, px_per_frame);
                if lane_x < x0 - 2.0 || lane_x > x1 + 2.0 { continue; }
                if lane_x >= x0 && lane_x <= x1 { return Some((ci, true)); }
                if exterior.is_none() && (x1 - x0).max(0.0) >= 6.0 { exterior = Some((ci, false)); }
            }
            return exterior;
        };
        let (mut best_in, mut best_out): (Option<usize>, Option<usize>) = (None, None);
        self.for_each_overlapping_span(bucket, q_lo, q_hi, |span| {
            let ci = span.clip_idx;
            if best_in.is_some_and(|bi| ci <= bi) { return; }
            let clip = &clips[ci];
            let x0 = frame_to_x(clip.start as f64, scroll_frame, px_per_frame);
            let x1 = frame_to_x(clip.end() as f64, scroll_frame, px_per_frame);
            if lane_x < x0 - 2.0 || lane_x > x1 + 2.0 { return; }
            if lane_x >= x0 && lane_x <= x1 {
                best_in = Some(ci);
            } else if best_in.is_none() && best_out.is_none_or(|be| ci > be) && (x1 - x0).max(0.0) >= 6.0 {
                best_out = Some(ci);
            }
        });
        best_in.map(|ci| (ci, true)).or_else(|| best_out.map(|ci| (ci, false)))
    }
}

/// Returns the indices of markers inside `[vis_start, vis_end]` in ascending `markers` slice order.
pub(in crate::timeline) fn visible_marker_indices(
    markers_by_frame: &[(Frame, usize)],
    vis_start: Frame,
    vis_end: Frame,
) -> SmallVec<usize, 32> {
    let mut out = SmallVec::new();
    if vis_start > vis_end || markers_by_frame.is_empty() {
        return out;
    }
    let start = markers_by_frame.partition_point(|&(f, _)| f < vis_start);
    let slice = &markers_by_frame[start..];
    let end = slice.partition_point(|&(f, _)| f <= vis_end);
    let mut sorted = true;
    let mut prev = 0usize;
    for (pos, &(_, mi)) in slice[..end].iter().enumerate() {
        if pos > 0 && mi < prev {
            sorted = false;
        }
        prev = mi;
        out.push(mi);
    }
    if !sorted {
        rune_core::sort::sort_usize(out.as_mut_slice());
    }
    out
}

/// Collects the lowest-index marker per distinct frame within `[lo_frame, hi_frame]`, sorted by
/// original `marker_idx` to preserve `1e-6` snap tie-breaking. Returns `None` when the window is
/// dense enough that scanning `markers` directly is cheaper.
pub(in crate::timeline) fn collect_snap_markers(
    markers_by_frame: &[(Frame, usize)],
    lo_frame: Frame,
    hi_frame: Frame,
    total_markers: usize,
) -> Option<SmallVec<usize, 64>> {
    let mut out = SmallVec::new();
    if lo_frame > hi_frame || markers_by_frame.is_empty() {
        return Some(out);
    }
    let start = markers_by_frame.partition_point(|&(f, _)| f < lo_frame);
    let slice = &markers_by_frame[start..];
    let end = slice.partition_point(|&(f, _)| f <= hi_frame);
    let window = &slice[..end];
    let fallback_limit = (total_markers / 2).max(64);
    let mut i = 0;
    let mut sorted = true;
    let mut prev_mi = 0usize;
    while i < window.len() {
        if out.len() >= fallback_limit {
            return None;
        }
        let (frame, mi) = window[i];
        if !out.is_empty() && mi < prev_mi {
            sorted = false;
        }
        prev_mi = mi;
        out.push(mi);
        i += 1;
        if i < window.len() && window[i].0 == frame {
            i += window[i..].partition_point(|&(f, _)| f == frame);
        }
    }
    if !sorted {
        rune_core::sort::sort_usize(out.as_mut_slice());
    }
    Some(out)
}

/// Collects the lowest-order non-excluded clip snap tag per distinct frame within
/// `[lo_frame, hi_frame]`, sorted by ascending `tag` (`(clip_idx, is_end)`). Returns `None` when
/// the window is dense enough that scanning `clips` directly is cheaper.
pub(in crate::timeline) fn collect_snap_clips(
    snap_points: &[SnapPoint],
    clips: &[TimelineClip],
    exclude_clip: &ClipId,
    lo_frame: Frame,
    hi_frame: Frame,
) -> Option<SmallVec<usize, 64>> {
    let mut out = SmallVec::new();
    if lo_frame > hi_frame || snap_points.is_empty() {
        return Some(out);
    }
    let start = snap_points.partition_point(|p| p.frame < lo_frame);
    let slice = &snap_points[start..];
    let end = slice.partition_point(|p| p.frame <= hi_frame);
    let window = &slice[..end];
    let fallback_limit = (clips.len() / 2).max(64);
    let mut i = 0;
    let mut sorted = true;
    let mut prev_tag = 0usize;
    while i < window.len() {
        if out.len() >= fallback_limit {
            return None;
        }
        let frame = window[i].frame;
        while i < window.len() && window[i].frame == frame {
            let pt = window[i];
            i += 1;
            if &clips[pt.clip_idx()].id != exclude_clip {
                if !out.is_empty() && pt.tag < prev_tag {
                    sorted = false;
                }
                prev_tag = pt.tag;
                out.push(pt.tag);
                if i < window.len() && window[i].frame == frame {
                    i += window[i..].partition_point(|p| p.frame == frame);
                }
                break;
            }
        }
    }
    if !sorted {
        rune_core::sort::sort_usize(out.as_mut_slice());
    }
    Some(out)
}

#[inline]
fn floor_frame_inclusive(raw: f64) -> Option<Frame> {
    const MIN_F: f64 = i64::MIN as f64;
    const MAX_F: f64 = i64::MAX as f64;
    if raw.is_nan() || raw <= MIN_F {
        return Some(i64::MIN);
    }
    if raw > MAX_F {
        return None;
    }
    // Step down one ULP after `floor()` so even at `raw == 2^63` (`MAX_F`), every `i64` rounding
    // up to `2^63` is covered and the `as Frame` cast stays strictly in range.
    Some(raw.floor().next_down().floor().max(MIN_F) as Frame)
}

#[inline]
fn ceil_frame_inclusive(raw: f64) -> Option<Frame> {
    const MIN_F: f64 = i64::MIN as f64;
    const MAX_F: f64 = i64::MAX as f64;
    if raw.is_nan() || raw >= MAX_F {
        return Some(i64::MAX);
    }
    if raw < MIN_F {
        return None;
    }
    let stepped = raw.ceil().next_up().ceil();
    Some(if stepped >= MAX_F { i64::MAX } else { stepped as Frame })
}

/// Returns a conservative inclusive `[lo, hi]` frame range covering every `frame: Frame` with
/// `|frame as f64 - raw_edge| * px_per_frame <= limit`.
pub(in crate::timeline) fn snap_frame_bounds(
    raw_edge: f64,
    px_per_frame: f64,
    limit: f64,
) -> (Frame, Frame) {
    let ppf_dn = px_per_frame.next_down();
    if ppf_dn <= 0.0 || !ppf_dn.is_finite() {
        return (i64::MIN, i64::MAX);
    }
    let radius = (limit.next_up() / ppf_dn).next_up();
    if !radius.is_finite() {
        return (i64::MIN, i64::MAX);
    }
    let raw_lo = (raw_edge - radius).next_down();
    let raw_hi = (raw_edge + radius).next_up();
    let (Some(lo), Some(hi)) = (floor_frame_inclusive(raw_lo), ceil_frame_inclusive(raw_hi)) else {
        return (1, 0);
    };
    (lo, hi)
}

/// Returns a conservative inclusive `[lo, hi]` frame range covering every clip matching the `±2 px`
/// hit-test band around `lane_x`, or `None` when inputs are non-finite / non-positive scale.
pub(in crate::timeline) fn hit_frame_bounds(
    lane_x: f32,
    scroll_frame: f64,
    px_per_frame: f64,
) -> Option<(Frame, Frame)> {
    if !lane_x.is_finite()
        || !scroll_frame.is_finite()
        || !px_per_frame.is_finite()
        || px_per_frame <= 0.0
    {
        return None;
    }
    let ppf_dn = px_per_frame.next_down();
    let ppf_up = px_per_frame.next_up();
    if ppf_dn <= 0.0 || !ppf_up.is_finite() {
        return Some((i64::MIN, i64::MAX));
    }
    // Invert `lane_x >= (x0 - 2.0)` and `lane_x <= (x1 + 2.0)` in `f64` from the widened `f32`
    // neighbors so cancellation near `lane_x == ±2.0` cannot drop matching clips.
    let raw_x_lo = (f64::from(lane_x.next_down()) - 2.0).next_down();
    let raw_x_hi = (f64::from(lane_x.next_up()) + 2.0).next_up();
    let x_lo = f64::from((raw_x_lo as f32).next_down()).next_down();
    let x_hi = f64::from((raw_x_hi as f32).next_up()).next_up();
    let dx_lo = (if x_lo >= 0.0 { x_lo / ppf_up } else { x_lo / ppf_dn }).next_down();
    let dx_hi = (if x_hi >= 0.0 { x_hi / ppf_dn } else { x_hi / ppf_up }).next_up();
    let raw_lo = (scroll_frame + dx_lo).next_down();
    let raw_hi = (scroll_frame + dx_hi).next_up();
    let (Some(lo), Some(hi)) = (floor_frame_inclusive(raw_lo), ceil_frame_inclusive(raw_hi)) else {
        return Some((1, 0));
    };
    Some((lo, hi))
}

/// Resolves `[primary_ci, ripple_ci_0, ...]` when every diff exists in `clip_index`.
pub(in crate::timeline) fn collect_override_indices<const N: usize>(
    indices: &TimelineIndices,
    primary: &ClipDiff,
    ripple_diffs: &[ClipDiff],
) -> Option<SmallVec<usize, N>> {
    let mut cis = SmallVec::new();
    cis.push(*indices.clip_index.get(&primary.clip_id)?);
    for d in ripple_diffs { cis.push(*indices.clip_index.get(&d.clip_id)?); }
    Some(cis)
}

fn overlap_conflict(prev_ci: usize, next_ci: usize, primary_ci: usize, clips: &[TimelineClip]) -> TimelineRejectReason {
    let (moving, blocking) = if prev_ci == primary_ci { (prev_ci, next_ci) } else { (next_ci, prev_ci) };
    TimelineRejectReason::OverlapConflict { clip_id: clips[moving].id.clone(), blocking_clip_id: clips[blocking].id.clone() }
}

/// Checks overlaps for `<= N` modified clips against a non-overlapping sorted track in `O(M log K)`
/// with zero heap allocation, returning the first conflict in `(start, raw_end, clip_idx)` order.
pub(in crate::timeline) fn check_sorted_track_overlaps<const N: usize>(
    spans: &[TrackSpan],
    clips: &[TimelineClip],
    track_id: &TrackId,
    primary: &ClipDiff,
    ripple_diffs: &[ClipDiff],
    all_cis: &[usize],
) -> Option<TimelineRejectReason> {
    let primary_ci = all_cis[0];
    let mut moved: SmallVec<(Frame, Frame, usize), N> = SmallVec::new();
    if &primary.after_track_id == track_id {
        moved.push((primary.after_start, primary.after_end(), primary_ci));
    }
    for (d, &ci) in ripple_diffs.iter().zip(&all_cis[1..]) {
        if &d.after_track_id == track_id { moved.push((d.after_start, d.after_end(), ci)); }
    }
    if moved.len() > 1 { rune_core::sort::small_sort_unstable_by(moved.as_mut_slice(), |a, b| a < b); }
    let slice = moved.as_slice();
    for (j, &(ms, me, mci)) in slice.iter().enumerate() {
        let pos = spans.partition_point(|s| (s.start, s.raw_end, s.clip_idx) < (ms, me, mci));
        let prev_s = spans[..pos].iter().rev().find(|s| !all_cis.contains(&s.clip_idx)).map(|s| (s.start, s.raw_end, s.clip_idx));
        let prev_m = if j > 0 { Some(slice[j - 1]) } else { None };
        let prev = match (prev_s, prev_m) { (Some(a), Some(b)) => Some(a.max(b)), (a, b) => a.or(b) };
        if let Some((_, pe, pci)) = prev && ms < pe { return Some(overlap_conflict(pci, mci, primary_ci, clips)); }
        if let Some(ns) = spans[pos..].iter().find(|s| !all_cis.contains(&s.clip_idx))
            && slice.get(j + 1).is_none_or(|&nm| (ns.start, ns.raw_end, ns.clip_idx) < nm)
            && ns.start < me
        {
            return Some(overlap_conflict(mci, ns.clip_idx, primary_ci, clips));
        }
    }
    None
}
