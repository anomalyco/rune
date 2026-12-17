//! Keyframe/GOP index representation and single-pass GOP batch scheduling.
//!
//! Grouping requested thumbnail timestamps by their enclosing GOP lets a decoder seek once to the
//! GOP's leading keyframe and emit every requested frame in that GOP during a single forward
//! decode pass.

use crate::clock::{FrameIndex, FrameRate, RationalTime};
use std::collections::BTreeMap;

/// Default grouping window when an asset has no keyframe index (`2` seconds).
pub const DEFAULT_FALLBACK_GOP_WINDOW: RationalTime = RationalTime::from_secs(2);

/// Safety ceiling on synthesized uniform keyframe entries to prevent unbounded allocations.
const MAX_GENERATED_KEYFRAMES: usize = 250_000;

/// Metadata for a single keyframe (random-access point) starting a GOP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyframeEntry {
    /// Exact rational presentation timestamp of the keyframe.
    pub pts: RationalTime,
    /// Optional stream frame index corresponding to `pts`.
    pub frame_index: Option<FrameIndex>,
    /// Optional container byte offset of the keyframe packet.
    pub byte_offset: Option<u64>,
}

impl KeyframeEntry {
    /// Creates a keyframe entry at `pts`.
    #[must_use]
    pub const fn new(pts: RationalTime) -> Self {
        Self { pts, frame_index: None, byte_offset: None }
    }

    /// Attaches an exact stream [`FrameIndex`] to this keyframe entry.
    #[must_use]
    pub const fn with_frame_index(mut self, frame_index: FrameIndex) -> Self {
        self.frame_index = Some(frame_index);
        self
    }

    /// Attaches a container byte offset to this keyframe entry.
    #[must_use]
    pub const fn with_byte_offset(mut self, byte_offset: u64) -> Self {
        self.byte_offset = Some(byte_offset);
        self
    }
}

/// Resolved GOP span enclosing a requested timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GopRange {
    /// Zero-based index of this GOP within the [`GopIndex`].
    pub gop_index: usize,
    /// Presentation timestamp of the leading keyframe to seek to.
    pub keyframe_pts: RationalTime,
    /// Presentation timestamp of the following GOP's keyframe (exclusive upper bound), if any.
    pub next_keyframe_pts: Option<RationalTime>,
    /// Optional stream [`FrameIndex`] of the leading keyframe.
    pub keyframe_frame: Option<FrameIndex>,
}

/// Sorted index of keyframe random-access points for a video stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GopIndex {
    keyframes: Vec<KeyframeEntry>,
}

impl GopIndex {
    /// Creates an empty index representing a stream whose keyframe table is unavailable.
    #[must_use]
    pub const fn unknown() -> Self {
        Self { keyframes: Vec::new() }
    }

    /// Builds a normalized [`GopIndex`] from arbitrary keyframe entries.
    ///
    /// Negative timestamps are ignored, entries are sorted ascending by `pts`, and duplicate
    /// timestamps are deduplicated (keeping the first entry in sorted order).
    #[must_use]
    pub fn from_entries(entries: impl IntoIterator<Item = KeyframeEntry>) -> Self {
        let mut keyframes: Vec<KeyframeEntry> =
            entries.into_iter().filter(|entry| !entry.pts.is_negative()).collect();
        if keyframes.is_sorted_by_key(|entry| entry.pts) {
            keyframes.dedup_by_key(|entry| entry.pts);
            return Self { keyframes };
        }
        // `RationalTime` is `(i128, u128)` (wider than `u64`); sort original indices with index
        // tie-breaking so duplicate `pts` keeps the first entry stably without `driftsort`.
        let mut order: Vec<usize> = (0..keyframes.len()).collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| {
            keyframes[a]
                .pts
                .cmp(&keyframes[b].pts)
                .then_with(|| a.cmp(&b))
                .is_lt()
        });
        let mut deduped: Vec<KeyframeEntry> = Vec::with_capacity(order.len());
        for i in order {
            let entry = keyframes[i];
            if deduped.last().is_none_or(|prev| prev.pts != entry.pts) {
                deduped.push(entry);
            }
        }
        Self { keyframes: deduped }
    }

    /// Builds a normalized [`GopIndex`] from keyframe presentation timestamps.
    #[must_use]
    pub fn from_timestamps(timestamps: impl IntoIterator<Item = RationalTime>) -> Self {
        Self::from_entries(timestamps.into_iter().map(KeyframeEntry::new))
    }

    /// Builds a uniform [`GopIndex`] with keyframes spaced by `gop_duration` up through
    /// `media_duration`.
    ///
    /// Returns an empty index if `gop_duration <= 0` or `media_duration < 0`.
    #[must_use]
    pub fn uniform(gop_duration: RationalTime, media_duration: RationalTime) -> Self {
        if gop_duration <= RationalTime::ZERO || media_duration.is_negative() {
            return Self::unknown();
        }
        let mut keyframes = Vec::new();
        let mut cursor = RationalTime::ZERO;
        while cursor <= media_duration && keyframes.len() < MAX_GENERATED_KEYFRAMES {
            keyframes.push(KeyframeEntry::new(cursor));
            let Some(next) = cursor.checked_add(gop_duration) else {
                break;
            };
            if next <= cursor {
                break;
            }
            cursor = next;
        }
        Self { keyframes }
    }

    /// Builds a uniform [`GopIndex`] from an exact [`FrameRate`], GOP length in frames, and total
    /// stream frame count.
    ///
    /// Returns an empty index when `gop_frames == 0` or `total_frames == 0`.
    #[must_use]
    pub fn from_frame_rate(rate: FrameRate, gop_frames: u32, total_frames: u64) -> Self {
        if gop_frames == 0 || total_frames == 0 {
            return Self::unknown();
        }
        let step = u64::from(gop_frames);
        let mut keyframes = Vec::new();
        let mut frame = 0u64;
        while frame < total_frames && keyframes.len() < MAX_GENERATED_KEYFRAMES {
            let Ok(idx_i64) = i64::try_from(frame) else {
                break;
            };
            let idx = FrameIndex::new(idx_i64);
            keyframes.push(KeyframeEntry::new(rate.frame_time(idx)).with_frame_index(idx));
            let Some(next) = frame.checked_add(step) else {
                break;
            };
            frame = next;
        }
        Self { keyframes }
    }

    /// Returns `true` when no keyframe entries are known.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keyframes.is_empty()
    }

    /// Number of indexed keyframes / GOPs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keyframes.len()
    }

    /// Borrowed slice of sorted, deduplicated keyframe entries.
    #[must_use]
    pub fn keyframes(&self) -> &[KeyframeEntry] {
        &self.keyframes
    }

    /// Finds the enclosing [`GopRange`] for `pts` via binary search.
    ///
    /// Returns `None` if the index is empty. Timestamps earlier than the first keyframe map to
    /// GOP `0`.
    #[must_use]
    pub fn gop_for(&self, pts: RationalTime) -> Option<GopRange> {
        if self.keyframes.is_empty() {
            return None;
        }
        let pos = self.keyframes.partition_point(|entry| entry.pts <= pts);
        let gop_index = pos.saturating_sub(1);
        let kf = self.keyframes[gop_index];
        let next_keyframe_pts = self.keyframes.get(gop_index + 1).map(|entry| entry.pts);
        Some(GopRange {
            gop_index,
            keyframe_pts: kf.pts,
            next_keyframe_pts,
            keyframe_frame: kf.frame_index,
        })
    }
}

/// One deduplicated timestamp target inside a [`GopBatch`], mapping back to every original caller
/// slot index that requested it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimestampTarget {
    /// Requested presentation timestamp.
    pub pts: RationalTime,
    /// Original slot indices in the caller's request slice, in ascending slot order.
    pub slots: Vec<usize>,
    /// `true` when `pts` coincides exactly with the batch's leading keyframe (`seek_pts`).
    pub is_keyframe: bool,
}

/// A single-pass forward decode batch covering one GOP.
///
/// Targets within a `GopBatch` are guaranteed non-empty and strictly sorted ascending by `pts` so
/// a decoder performs a single keyframe seek to `seek_pts` and steps forward once through
/// [`Self::last_target_pts`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GopBatch {
    /// Zero-based GOP index (from [`GopIndex`] or fallback grouping).
    pub gop_index: usize,
    /// Keyframe presentation timestamp to seek to once before forward decoding.
    pub seek_pts: RationalTime,
    /// Exclusive upper bound (start of the next GOP), if known.
    pub next_keyframe_pts: Option<RationalTime>,
    /// Optional stream frame index of the leading keyframe.
    pub keyframe_frame: Option<FrameIndex>,
    /// Strictly ascending timestamp targets belonging to this GOP.
    pub targets: Vec<TimestampTarget>,
}

impl GopBatch {
    /// Earliest requested target timestamp in this GOP batch.
    #[must_use]
    pub fn first_target_pts(&self) -> Option<RationalTime> {
        self.targets.first().map(|target| target.pts)
    }

    /// Latest requested target timestamp in this GOP batch (where forward decode can stop).
    #[must_use]
    pub fn last_target_pts(&self) -> Option<RationalTime> {
        self.targets.last().map(|target| target.pts)
    }

    /// Number of unique timestamps decoded in this GOP batch.
    #[must_use]
    pub fn target_count(&self) -> usize {
        self.targets.len()
    }

    /// Total caller slots satisfied by this GOP batch (including duplicate timestamp requests).
    #[must_use]
    pub fn slot_count(&self) -> usize {
        self.targets.iter().map(|target| target.slots.len()).sum()
    }

    /// Collects the strictly ascending target timestamps for passing to a GOP decoder.
    #[must_use]
    pub fn target_timestamps(&self) -> Vec<RationalTime> {
        self.targets.iter().map(|target| target.pts).collect()
    }

    /// Number of redundant keyframe seeks eliminated within this GOP compared to per-timestamp
    /// seeking (`target_count - 1`).
    #[must_use]
    pub fn seeks_saved(&self) -> usize {
        self.targets.len().saturating_sub(1)
    }
}

/// Complete GOP-batched decode plan for a `samples_at_timestamps` request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GopBatchPlan {
    /// Total number of slots in the input timestamp slice.
    pub total_slots: usize,
    /// Number of unique valid timestamps scheduled across all batches.
    pub unique_timestamps: usize,
    /// Planned single-pass GOP batches, ordered ascending by `seek_pts`.
    pub batches: Vec<GopBatch>,
    /// Original slot indices that had invalid (negative) timestamps.
    pub invalid_slots: Vec<usize>,
}

impl GopBatchPlan {
    /// Returns `true` when no valid timestamps remain to decode.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// Total keyframe seeks required across all batches (one seek per GOP batch).
    #[must_use]
    pub fn total_seeks(&self) -> usize {
        self.batches.len()
    }

    /// Total redundant seeks eliminated across the plan (`unique_timestamps - total_seeks`).
    #[must_use]
    pub fn seeks_saved(&self) -> usize {
        self.unique_timestamps.saturating_sub(self.batches.len())
    }

    /// Returns batch indices ordered by proximity to `viewport_center` (closest GOP first, ties
    /// broken by ascending `seek_pts`), while keeping targets *within* each GOP strictly
    /// ascending for single-pass forward decoding.
    #[must_use]
    pub fn batch_order_for_viewport(&self, viewport_center: RationalTime) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.batches.len()).collect();
        rune_core::sort::small_sort_unstable_by(&mut indices, |&a, &b| {
            let dist_a = batch_distance(&self.batches[a], viewport_center);
            let dist_b = batch_distance(&self.batches[b], viewport_center);
            dist_a
                .cmp(&dist_b)
                .then_with(|| self.batches[a].seek_pts.cmp(&self.batches[b].seek_pts))
                .then_with(|| a.cmp(&b))
                .is_lt()
        });
        indices
    }
}

fn batch_distance(batch: &GopBatch, center: RationalTime) -> RationalTime {
    let first = batch.first_target_pts().unwrap_or(batch.seek_pts);
    let last = batch.last_target_pts().unwrap_or(batch.seek_pts);
    if center < first {
        first.abs_diff(center).unwrap_or(RationalTime::ZERO)
    } else if center > last {
        center.abs_diff(last).unwrap_or(RationalTime::ZERO)
    } else {
        RationalTime::ZERO
    }
}

/// Groups `timestamps` into single-pass [`GopBatch`]es using `index`.
///
/// - Negative timestamps are rejected into [`GopBatchPlan::invalid_slots`].
/// - Identical valid timestamps are deduplicated while retaining every caller slot index.
/// - When `index` is non-empty, timestamps sharing a GOP are grouped into one [`GopBatch`] with
///   targets sorted strictly ascending so the decoder performs a single keyframe seek per GOP.
/// - When `index` is empty, ascending timestamps within `fallback_gop_window` of each batch's
///   initial timestamp are grouped into a single forward pass.
#[must_use]
pub fn plan_gop_batches(
    timestamps: &[RationalTime],
    index: &GopIndex,
    fallback_gop_window: RationalTime,
) -> GopBatchPlan {
    let mut invalid_slots = Vec::new();
    let mut by_pts: BTreeMap<RationalTime, Vec<usize>> = BTreeMap::new();

    for (slot, &pts) in timestamps.iter().enumerate() {
        if pts.is_negative() {
            invalid_slots.push(slot);
            continue;
        }
        by_pts.entry(pts).or_default().push(slot);
    }

    let unique_timestamps = by_pts.len();
    if unique_timestamps == 0 {
        return GopBatchPlan {
            total_slots: timestamps.len(),
            unique_timestamps: 0,
            batches: Vec::new(),
            invalid_slots,
        };
    }

    let batches = if !index.is_empty() {
        let mut grouped: BTreeMap<usize, GopBatch> = BTreeMap::new();
        for (pts, slots) in by_pts {
            let Some(range) = index.gop_for(pts) else {
                continue;
            };
            let is_keyframe = pts == range.keyframe_pts;
            let entry = grouped.entry(range.gop_index).or_insert_with(|| GopBatch {
                gop_index: range.gop_index,
                seek_pts: range.keyframe_pts,
                next_keyframe_pts: range.next_keyframe_pts,
                keyframe_frame: range.keyframe_frame,
                targets: Vec::new(),
            });
            entry.targets.push(TimestampTarget { pts, slots, is_keyframe });
        }
        grouped.into_values().collect()
    } else {
        let use_window = fallback_gop_window > RationalTime::ZERO;
        let mut batches: Vec<GopBatch> = Vec::new();
        for (pts, slots) in by_pts {
            if let Some(current) = batches.last_mut()
                && use_window
                && pts
                    .checked_sub(current.seek_pts)
                    .is_some_and(|delta| delta < fallback_gop_window)
            {
                let is_keyframe = pts == current.seek_pts;
                current.targets.push(TimestampTarget { pts, slots, is_keyframe });
            } else {
                let gop_index = batches.len();
                batches.push(GopBatch {
                    gop_index,
                    seek_pts: pts,
                    next_keyframe_pts: None,
                    keyframe_frame: None,
                    targets: vec![TimestampTarget { pts, slots, is_keyframe: true }],
                });
            }
        }
        batches
    };

    GopBatchPlan {
        total_slots: timestamps.len(),
        unique_timestamps,
        batches,
        invalid_slots,
    }
}