//! Multi-shot neighbor pre-warming across timeline cut boundaries.

use super::budget::{DecodePriority, FrameKey};
use crate::clock::FrameIndex;

/// Maximum lookahead or lookbehind frames planned on either side of the playhead.
pub(super) const MAX_WARMUP_WINDOW_FRAMES: usize = 4_096;

/// Scrubbing travel direction used to bias lookahead ordering around the playhead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrubDirection {
    /// Playhead is stationary (balanced lookahead).
    #[default]
    Stationary,
    /// Scrubbing forward in time (prioritizes upcoming frames and the next cut).
    Forward,
    /// Scrubbing backward in time (prioritizes preceding frames and the previous cut).
    Backward,
}

impl ScrubDirection {
    /// Derives scrub direction from a signed frame delta (`next - prev`).
    #[must_use]
    pub const fn from_delta(delta: i64) -> Self {
        if delta > 0 {
            Self::Forward
        } else if delta < 0 {
            Self::Backward
        } else {
            Self::Stationary
        }
    }
}

/// One clip/shot placed on a timeline, mapping a half-open timeline frame interval
/// `[timeline_start, timeline_end)` onto contiguous source frames starting at `source_start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimelineClip {
    /// Stream / decoder identifier backing this clip.
    pub stream_id: u64,
    /// Inclusive timeline start frame.
    pub timeline_start: FrameIndex,
    /// Exclusive timeline end frame (`timeline_end > timeline_start`).
    pub timeline_end: FrameIndex,
    /// Source frame index corresponding to `timeline_start`.
    pub source_start: FrameIndex,
}

impl TimelineClip {
    /// Constructs a [`TimelineClip`], returning `None` if `timeline_end <= timeline_start`.
    #[must_use]
    pub const fn new(
        stream_id: u64,
        timeline_start: FrameIndex,
        timeline_end: FrameIndex,
        source_start: FrameIndex,
    ) -> Option<Self> {
        if timeline_end.get() <= timeline_start.get() {
            return None;
        }
        Some(Self { stream_id, timeline_start, timeline_end, source_start })
    }

    /// Returns `true` when `timeline_frame` falls inside `[timeline_start, timeline_end)`.
    #[must_use]
    pub const fn contains(&self, timeline_frame: FrameIndex) -> bool {
        timeline_frame.get() >= self.timeline_start.get()
            && timeline_frame.get() < self.timeline_end.get()
    }

    /// Maps `timeline_frame` to the corresponding source [`FrameIndex`] inside this clip, or
    /// `None` if `timeline_frame` is outside `[timeline_start, timeline_end)`.
    #[must_use]
    pub const fn source_frame(&self, timeline_frame: FrameIndex) -> Option<FrameIndex> {
        if !self.contains(timeline_frame) {
            return None;
        }
        let offset = timeline_frame.diff(self.timeline_start);
        let source = (self.source_start.get() as i128) + offset;
        let clamped = if source < i64::MIN as i128 {
            i64::MIN
        } else if source > i64::MAX as i128 {
            i64::MAX
        } else {
            source as i64
        };
        Some(FrameIndex::new(clamped))
    }

    /// Number of timeline frames spanned by this clip.
    #[must_use]
    pub const fn len(&self) -> u64 {
        let diff = self.timeline_end.diff(self.timeline_start);
        if diff <= 0 { 0 } else { diff as u64 }
    }

    /// Always `false` for clips constructed with [`Self::new`].
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.timeline_end.get() <= self.timeline_start.get()
    }
}

/// Lookahead window sizing for neighbor frame prefetching and adjacent-shot decoder warming.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NeighborWindow {
    /// Frames to keep warm behind the playhead (in the trailing direction).
    pub behind: usize,
    /// Frames to keep warm ahead of the playhead (in the leading direction).
    pub ahead: usize,
    /// Maximum number of concurrent decoders/streams to keep warm across adjacent shots (for
    /// example `3` for previous + active + next shot).
    pub max_warm_streams: usize,
}

impl Default for NeighborWindow {
    fn default() -> Self {
        Self { behind: 3, ahead: 6, max_warm_streams: 3 }
    }
}

impl NeighborWindow {
    /// Creates an explicit [`NeighborWindow`].
    #[must_use]
    pub const fn new(behind: usize, ahead: usize, max_warm_streams: usize) -> Self {
        Self { behind, ahead, max_warm_streams }
    }
}

/// One prioritized frame target produced by [`WarmupPlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameRequest {
    /// Stream and source frame key to fetch or decode.
    pub key: FrameKey,
    /// Timeline frame position this request satisfies.
    pub timeline_frame: FrameIndex,
    /// Priority relative to the current playhead and cut boundary.
    pub priority: DecodePriority,
}

/// Prioritized scrub-window and adjacent-shot decoder warmup plan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WarmupPlan {
    /// Request for the exact playhead frame, if any clip covers the playhead.
    pub playhead: Option<FrameRequest>,
    /// Stream backing the clip at the playhead, if any.
    pub active_stream: Option<u64>,
    /// Streams to keep warm (active shot first, followed by adjacent cut-boundary shots in scrub
    /// order), capped at [`NeighborWindow::max_warm_streams`].
    pub warm_streams: Vec<u64>,
    /// Streams currently holding cached or in-flight frames in [`super::FrameRingCache`] that are
    /// no longer in [`Self::warm_streams`] and can be evicted or parked.
    pub cold_streams: Vec<u64>,
    /// All desired frames across the scrub window, ordered from highest to lowest priority.
    pub desired_frames: Vec<FrameRequest>,
    /// Subset of [`Self::desired_frames`] not yet cached and not already actively decoding.
    pub missing_frames: Vec<FrameRequest>,
    /// Count of stale in-flight decode tickets cancelled when this plan was applied to a cache.
    pub cancelled_tickets: usize,
}

/// Pure planning helper computing a prioritized [`WarmupPlan`] without mutating any cache.
#[must_use]
pub fn build_warmup_plan(
    playhead: FrameIndex,
    direction: ScrubDirection,
    clips: &[TimelineClip],
    window: NeighborWindow,
) -> WarmupPlan {
    let active_clip = find_clip(clips, playhead);
    let active_stream = active_clip.map(|c| c.stream_id);

    let (lead_sign, lead_count, trail_count): (i64, usize, usize) = match direction {
        ScrubDirection::Forward => (1, window.ahead, window.behind),
        ScrubDirection::Backward => (-1, window.ahead, window.behind),
        ScrubDirection::Stationary => (1, window.ahead, window.behind),
    };
    let lead_count = lead_count.min(MAX_WARMUP_WINDOW_FRAMES);
    let trail_count = trail_count.min(MAX_WARMUP_WINDOW_FRAMES);

    let mut offsets: Vec<i64> = Vec::with_capacity(1 + lead_count + trail_count);
    offsets.push(0);
    let max_step = lead_count.max(trail_count);
    for step in 1..=max_step {
        let s = step as i64;
        if step <= lead_count {
            offsets.push(lead_sign * s);
        }
        if step <= trail_count {
            offsets.push(-lead_sign * s);
        }
    }

    let mut desired_frames = Vec::with_capacity(offsets.len());
    let mut playhead_req = None;
    let mut warm_streams = Vec::new();
    if let Some(sid) = active_stream
        && window.max_warm_streams > 0
    {
        warm_streams.push(sid);
    }

    for offset in offsets {
        let tf = playhead.saturating_add(offset);
        let Some(clip) = find_clip(clips, tf) else {
            continue;
        };
        let Some(sf) = clip.source_frame(tf) else {
            continue;
        };
        let priority = if offset == 0 {
            DecodePriority::Playhead
        } else if Some(clip.stream_id) == active_stream {
            DecodePriority::Neighbor
        } else {
            DecodePriority::CutNeighbor
        };
        let req = FrameRequest {
            key: FrameKey::new(clip.stream_id, sf),
            timeline_frame: tf,
            priority,
        };
        if offset == 0 {
            playhead_req = Some(req);
        }
        if !desired_frames.iter().any(|existing: &FrameRequest| existing.key == req.key) {
            desired_frames.push(req);
        }
        push_warm_stream(&mut warm_streams, clip.stream_id, window.max_warm_streams);
    }

    // Also include immediately adjacent clips at cut boundaries (even if the frame window has not
    // yet crossed the cut) so decoders can pre-warm before the playhead reaches the edit point.
    if warm_streams.len() < window.max_warm_streams {
        let mut next_clip: Option<(i128, u64)> = None;
        let mut prev_clip: Option<(i128, u64)> = None;
        for clip in clips {
            if clip.is_empty() {
                continue;
            }
            if clip.timeline_start.get() > playhead.get() {
                let dist = clip.timeline_start.diff(playhead);
                if next_clip.is_none_or(|(best, _)| dist < best) {
                    next_clip = Some((dist, clip.stream_id));
                }
            } else if clip.timeline_end.get() <= playhead.get() {
                let dist = playhead.diff(clip.timeline_end);
                if prev_clip.is_none_or(|(best, _)| dist < best) {
                    prev_clip = Some((dist, clip.stream_id));
                }
            }
        }
        let ordered = match direction {
            ScrubDirection::Backward => [prev_clip, next_clip],
            ScrubDirection::Forward | ScrubDirection::Stationary => [next_clip, prev_clip],
        };
        for candidate in ordered.into_iter().flatten() {
            push_warm_stream(&mut warm_streams, candidate.1, window.max_warm_streams);
        }
    }

    let missing_frames = desired_frames.clone();
    WarmupPlan {
        playhead: playhead_req,
        active_stream,
        warm_streams,
        cold_streams: Vec::new(),
        desired_frames,
        missing_frames,
        cancelled_tickets: 0,
    }
}

fn find_clip(clips: &[TimelineClip], timeline_frame: FrameIndex) -> Option<&TimelineClip> {
    clips.iter().find(|c| c.contains(timeline_frame))
}

fn push_warm_stream(warm_streams: &mut Vec<u64>, stream_id: u64, limit: usize) {
    if warm_streams.len() < limit && !warm_streams.contains(&stream_id) {
        warm_streams.push(stream_id);
    }
}