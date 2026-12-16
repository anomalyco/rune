//! Data model, identifiers, snap configuration, hit-test results, and transactional drag types
//! for [`Timeline`](super::Timeline) and [`TimelineState`](super::TimelineState).

use std::fmt;

use rune::Color;

/// Whole-frame timeline coordinate (non-negative for committed clip starts and playhead positions).
pub type Frame = i64;

/// Signed whole-frame offset applied by a move, trim, or ripple edit.
pub type FrameDelta = i64;

/// Default frame rate used for timecode display and ruler tick cadence.
pub const DEFAULT_FPS: f64 = 24.0;

/// Default horizontal zoom scale in logical points per frame.
pub const DEFAULT_PX_PER_FRAME: f64 = 8.0;

/// Minimum allowed horizontal zoom scale in logical points per frame.
pub const DEFAULT_MIN_PX_PER_FRAME: f64 = 0.05;

/// Maximum allowed horizontal zoom scale in logical points per frame.
pub const DEFAULT_MAX_PX_PER_FRAME: f64 = 120.0;

/// Default screen-space snap threshold in logical points (constant across all zoom levels).
pub const DEFAULT_SNAP_THRESHOLD_PX: f32 = 10.0;

/// Default height of a single timeline track lane in logical points.
pub const DEFAULT_TRACK_HEIGHT: f32 = 44.0;

/// Default width of the fixed track header column in logical points.
pub const DEFAULT_HEADER_WIDTH: f32 = 180.0;

/// Default height of the time ruler strip in logical points.
pub const DEFAULT_RULER_HEIGHT: f32 = 28.0;

/// Default screen-space hit zone width on each end of a clip for trim drags, in logical points.
pub const DEFAULT_TRIM_HANDLE_PX: f32 = 6.0;

/// Default minimum allowed clip duration in whole frames.
pub const DEFAULT_MIN_CLIP_DURATION: Frame = 1;

macro_rules! id_newtype {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl Clone for $name {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }

            /// Reuses `self`'s string buffer, which a derived `Clone` would drop.
            fn clone_from(&mut self, source: &Self) {
                self.0.clone_from(&source.0);
            }
        }

        impl $name {
            /// Creates a new identifier.
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// Returns the underlying identifier string.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id_newtype!(
    /// Stable identifier for a track lane in [`TimelineState`](super::TimelineState).
    TrackId
);
id_newtype!(
    /// Stable identifier for a clip in [`TimelineState`](super::TimelineState).
    ClipId
);
id_newtype!(
    /// Stable identifier for a marker in [`TimelineState`](super::TimelineState).
    MarkerId
);

/// Semantic colour role resolved against [`Kit`](crate::Kit) tokens for tracks, clips, and markers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClipTone {
    #[default]
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Info,
}

/// A horizontal track lane with a fixed header and virtualized clip lane.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineTrack {
    pub id: TrackId,
    pub name: String,
    pub height: f32,
    pub locked: bool,
    pub muted: bool,
    pub solo: bool,
    /// When `false` (the default), moves and non-ripple trims that collide with another clip on
    /// this track reject cleanly with [`TimelineRejectReason::OverlapConflict`].
    pub allow_overlap: bool,
    pub tone: ClipTone,
}

impl TimelineTrack {
    /// Creates an unlocked, non-overlapping track at [`DEFAULT_TRACK_HEIGHT`].
    #[inline]
    pub fn new(id: impl Into<TrackId>, name: impl Into<String>) -> Self {
        Self::new_inner(id.into(), name.into())
    }

    fn new_inner(id: TrackId, name: String) -> Self {
        Self {
            id,
            name,
            height: DEFAULT_TRACK_HEIGHT,
            locked: false,
            muted: false,
            solo: false,
            allow_overlap: false,
            tone: ClipTone::Neutral,
        }
    }

    /// Sets the track lane height in logical points (clamped to `>= 16.0`).
    pub fn height(mut self, height: f32) -> Self {
        if height.is_finite() {
            self.height = height.max(16.0);
        }
        self
    }

    /// Locks or unlocks the track against clip edits and ripple shifts.
    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    /// Marks the track muted.
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Marks the track soloed.
    pub fn solo(mut self, solo: bool) -> Self {
        self.solo = solo;
        self
    }

    /// Configures whether clips on this track may overlap each other.
    pub fn allow_overlap(mut self, allow: bool) -> Self {
        self.allow_overlap = allow;
        self
    }

    /// Sets the semantic accent tone for this track's header indicator.
    pub fn tone(mut self, tone: ClipTone) -> Self {
        self.tone = tone;
        self
    }
}

/// A frame-accurate clip placed on a [`TimelineTrack`].
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineClip {
    pub id: ClipId,
    pub track_id: TrackId,
    pub label: String,
    /// Inclusive starting frame on the timeline (`>= 0`).
    pub start: Frame,
    /// Duration in whole frames (`>= min_duration`).
    pub duration: Frame,
    /// Media source in-point in whole frames (`>= 0`).
    pub source_in: Frame,
    /// Optional total source media length in whole frames. When `Some(len)`, trims enforce
    /// `0 <= source_in` and `source_in + duration <= len`.
    pub source_length: Option<Frame>,
    /// Minimum allowed duration in whole frames (`>= 1`).
    pub min_duration: Frame,
    pub locked: bool,
    pub tone: ClipTone,
    /// Optional explicit colour override; when `None`, resolved from [`Self::tone`] via `Kit`.
    pub color: Option<Color>,
}

impl TimelineClip {
    /// Creates a new clip at `start` with `duration` whole frames on `track_id`.
    #[inline]
    pub fn new(
        id: impl Into<ClipId>,
        track_id: impl Into<TrackId>,
        start: Frame,
        duration: Frame,
    ) -> Self {
        Self::new_inner(id.into(), track_id.into(), start, duration)
    }

    fn new_inner(id: ClipId, track_id: TrackId, start: Frame, duration: Frame) -> Self {
        let label = id.as_str().to_owned();
        Self {
            id,
            track_id,
            label,
            start: start.max(0),
            duration: duration.max(DEFAULT_MIN_CLIP_DURATION),
            source_in: 0,
            source_length: None,
            min_duration: DEFAULT_MIN_CLIP_DURATION,
            locked: false,
            tone: ClipTone::Accent,
            color: None,
        }
    }

    /// Sets the display label for the clip.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets the media source in-point in whole frames (`>= 0`).
    pub fn source_in(mut self, source_in: Frame) -> Self {
        self.source_in = source_in.max(0);
        self
    }

    /// Sets the total media source length in whole frames.
    pub fn source_length(mut self, source_length: Frame) -> Self {
        self.source_length = Some(source_length.max(1));
        self
    }

    /// Sets the minimum allowed clip duration in whole frames (`>= 1`).
    pub fn min_duration(mut self, min_duration: Frame) -> Self {
        self.min_duration = min_duration.max(1);
        if self.duration < self.min_duration {
            self.duration = self.min_duration;
        }
        self
    }

    /// Locks or unlocks the clip against direct edits and ripple shifts.
    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    /// Sets the semantic tone used to resolve the clip's fill colour.
    pub fn tone(mut self, tone: ClipTone) -> Self {
        self.tone = tone;
        self
    }

    /// Overrides the clip's fill colour explicitly.
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// Exclusive ending frame (`start + duration`).
    #[inline]
    pub fn end(&self) -> Frame {
        self.start.saturating_add(self.duration)
    }

    /// Captures a lightweight before/after [`ClipSnapshot`] of this clip.
    pub fn snapshot(&self) -> ClipSnapshot {
        ClipSnapshot {
            clip_id: self.id.clone(),
            track_id: self.track_id.clone(),
            start: self.start,
            duration: self.duration,
            source_in: self.source_in,
        }
    }
}

/// A named timeline marker anchored to an exact whole frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineMarker {
    pub id: MarkerId,
    pub frame: Frame,
    pub label: String,
    pub tone: ClipTone,
}

impl TimelineMarker {
    /// Creates a marker at whole frame `frame` (clamped to `>= 0`).
    pub fn new(id: impl Into<MarkerId>, frame: Frame) -> Self {
        let id = id.into();
        let label = id.as_str().to_owned();
        Self { id, frame: frame.max(0), label, tone: ClipTone::Warning }
    }

    /// Sets the marker's label.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets the marker's semantic tone.
    pub fn tone(mut self, tone: ClipTone) -> Self {
        self.tone = tone;
        self
    }
}

/// What timeline feature a snapped drag edge aligned to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SnapSource {
    ClipStart(ClipId),
    ClipEnd(ClipId),
    Marker(MarkerId),
    Playhead,
    Grid,
}

/// Result of a successful screen-space snap calculation.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapMatch {
    /// Whole frame the edge snapped to.
    pub frame: Frame,
    /// Feature that supplied `frame`.
    pub source: SnapSource,
    /// Actual distance in logical screen pixels between the raw pointer edge and `frame`.
    pub distance_px: f32,
}

/// Zoom-invariant snapping configuration (threshold is measured in screen pixels at every zoom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapConfig {
    pub enabled: bool,
    /// Maximum screen-space distance in logical points (`~8–12 px` recommended).
    pub threshold_px: f32,
    pub snap_to_clips: bool,
    pub snap_to_markers: bool,
    pub snap_to_playhead: bool,
    pub snap_to_grid: bool,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_px: DEFAULT_SNAP_THRESHOLD_PX,
            snap_to_clips: true,
            snap_to_markers: true,
            snap_to_playhead: true,
            snap_to_grid: true,
        }
    }
}

impl SnapConfig {
    /// Enables or disables snapping globally.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Sets the zoom-invariant screen-space snap threshold in logical points.
    pub fn threshold_px(mut self, threshold_px: f32) -> Self {
        if threshold_px.is_finite() {
            self.threshold_px = threshold_px.max(0.0);
        }
        self
    }

    /// Toggles snapping to other clip start and end boundaries.
    pub fn snap_to_clips(mut self, on: bool) -> Self {
        self.snap_to_clips = on;
        self
    }

    /// Toggles snapping to timeline markers.
    pub fn snap_to_markers(mut self, on: bool) -> Self {
        self.snap_to_markers = on;
        self
    }

    /// Toggles snapping to the playhead frame.
    pub fn snap_to_playhead(mut self, on: bool) -> Self {
        self.snap_to_playhead = on;
        self
    }

    /// Toggles snapping to major ruler grid ticks.
    pub fn snap_to_grid(mut self, on: bool) -> Self {
        self.snap_to_grid = on;
        self
    }
}

/// Which tracks participate in downstream shifts during a ripple trim edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RippleScope {
    /// Only downstream clips on the trimmed clip's own track shift.
    #[default]
    ActiveTrack,
    /// Downstream clips on every unlocked track shift together in lockstep.
    AllUnlockedTracks,
}

/// Kind of transactional clip drag operation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TimelineDragKind {
    /// Translates `clip_id` horizontally (and optionally onto `target_track_id`).
    Move { clip_id: ClipId, target_track_id: TrackId },
    /// Trims the leading edge of `clip_id`, optionally rippling downstream clips.
    TrimStart { clip_id: ClipId, ripple: bool },
    /// Trims the trailing edge of `clip_id`, optionally rippling downstream clips.
    TrimEnd { clip_id: ClipId, ripple: bool },
}

impl TimelineDragKind {
    /// Returns the primary clip identifier targeted by this drag.
    pub fn clip_id(&self) -> &ClipId {
        match self {
            Self::Move { clip_id, .. }
            | Self::TrimStart { clip_id, .. }
            | Self::TrimEnd { clip_id, .. } => clip_id,
        }
    }

    /// True when this drag performs a ripple trim.
    pub fn is_ripple(&self) -> bool {
        matches!(self, Self::TrimStart { ripple: true, .. } | Self::TrimEnd { ripple: true, .. })
    }
}

/// Immutable snapshot of one clip's committed timing prior to a drag transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipSnapshot {
    pub clip_id: ClipId,
    pub track_id: TrackId,
    pub start: Frame,
    pub duration: Frame,
    pub source_in: Frame,
}

impl ClipSnapshot {
    /// Exclusive end frame of the snapshot (`start + duration`).
    #[inline]
    pub fn end(&self) -> Frame {
        self.start.saturating_add(self.duration)
    }
}

/// Before/after diff for one clip affected by a drag preview or committed transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipDiff {
    pub clip_id: ClipId,
    pub before_track_id: TrackId,
    pub after_track_id: TrackId,
    pub before_start: Frame,
    pub after_start: Frame,
    pub before_duration: Frame,
    pub after_duration: Frame,
    pub before_source_in: Frame,
    pub after_source_in: Frame,
    /// `true` when this diff was produced by rippling a downstream clip.
    pub is_ripple: bool,
}

impl ClipDiff {
    /// True when this diff produces no change to track, start, duration, or source in-point.
    pub fn is_noop(&self) -> bool {
        self.before_track_id == self.after_track_id
            && self.before_start == self.after_start
            && self.before_duration == self.after_duration
            && self.before_source_in == self.after_source_in
    }

    /// Exclusive ending frame after applying this diff.
    #[inline]
    pub fn after_end(&self) -> Frame {
        self.after_start.saturating_add(self.after_duration)
    }
}

/// Structured reason explaining why a drag transaction could not commit and rolled back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineRejectReason {
    TrackLocked { track_id: TrackId },
    ClipLocked { clip_id: ClipId },
    OverlapConflict { clip_id: ClipId, blocking_clip_id: ClipId },
    NegativeFrame { clip_id: ClipId, attempted_start: Frame },
    BelowMinDuration { clip_id: ClipId, min_duration: Frame, attempted_duration: Frame },
    BeyondSourceMedia {
        clip_id: ClipId,
        attempted_in: Frame,
        attempted_end: Frame,
        source_length: Frame,
    },
    TargetTrackMissing { track_id: TrackId },
    ClipMissing { clip_id: ClipId },
    Cancelled,
    Custom(String),
}

impl fmt::Display for TimelineRejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TrackLocked { track_id } => write!(f, "track '{track_id}' is locked"),
            Self::ClipLocked { clip_id } => write!(f, "clip '{clip_id}' is locked"),
            Self::OverlapConflict { clip_id, blocking_clip_id } => {
                write!(f, "clip '{clip_id}' overlaps '{blocking_clip_id}'")
            }
            Self::NegativeFrame { clip_id, attempted_start } => {
                write!(f, "clip '{clip_id}' would start before frame 0 ({attempted_start})")
            }
            Self::BelowMinDuration { clip_id, min_duration, attempted_duration } => write!(
                f,
                "clip '{clip_id}' duration {attempted_duration} is below minimum {min_duration}"
            ),
            Self::BeyondSourceMedia { clip_id, attempted_in, attempted_end, source_length } => {
                write!(
                    f,
                    "clip '{clip_id}' range [{attempted_in}, {attempted_end}) exceeds source length {source_length}"
                )
            }
            Self::TargetTrackMissing { track_id } => {
                write!(f, "target track '{track_id}' does not exist")
            }
            Self::ClipMissing { clip_id } => write!(f, "clip '{clip_id}' does not exist"),
            Self::Cancelled => f.write_str("drag cancelled"),
            Self::Custom(msg) => f.write_str(msg),
        }
    }
}

/// Live preview of an in-flight transactional drag (computed without mutating committed clips).
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineDragPreview {
    pub kind: TimelineDragKind,
    /// Whole-frame delta before snapping was applied.
    pub raw_delta: FrameDelta,
    /// Effective whole-frame delta after snapping (or equal to `raw_delta` when unsnapped / Alt).
    pub delta: FrameDelta,
    /// Active snap target, if the drag snapped within `SnapConfig::threshold_px`.
    pub snap: Option<SnapMatch>,
    /// True when the `Alt` / `Option` modifier bypassed snapping for this preview.
    pub alt_bypass: bool,
    /// Preview diff for the directly dragged clip.
    pub primary_diff: ClipDiff,
    /// Preview diffs for every downstream clip shifted by a ripple edit.
    pub ripple_diffs: Vec<ClipDiff>,
    /// Validation failure, if releasing at this preview would reject and roll back.
    pub rejection: Option<TimelineRejectReason>,
}

impl TimelineDragPreview {
    /// Returns `true` when this preview satisfies all timeline invariants.
    pub fn is_valid(&self) -> bool {
        self.rejection.is_none()
    }

    /// Collects the primary diff followed by all ripple diffs in deterministic order.
    pub fn all_diffs(&self) -> Vec<ClipDiff> {
        let mut out = Vec::with_capacity(1 + self.ripple_diffs.len());
        out.push(self.primary_diff.clone());
        out.extend_from_slice(&self.ripple_diffs);
        out
    }

    /// Formats the live `Δ frames` readout string (e.g. `"Δ +12f"`, `"Δ -4f"`, `"Δ 0f"`).
    pub fn delta_readout(&self) -> String {
        format_frame_delta(self.delta)
    }
}

/// Transactional drag lifecycle emitted by [`TimelineState`](super::TimelineState) and
/// [`Timeline`](super::Timeline): `Begin -> Preview* -> Commit | Reject`.
#[derive(Clone, Debug, PartialEq)]
pub enum TimelineDragTransaction {
    /// Drag started; committed clips are captured in `snapshot` and untouched until `Commit`.
    Begin {
        id: u64,
        kind: TimelineDragKind,
        anchor_frame: Frame,
        snapshot: Vec<ClipSnapshot>,
    },
    /// Live preview update containing quantized/snapped delta, ripple diffs, and validity status.
    Preview {
        id: u64,
        preview: TimelineDragPreview,
    },
    /// Drag released validly; underlying model state was written atomically once.
    Commit {
        id: u64,
        kind: TimelineDragKind,
        delta: FrameDelta,
        diffs: Vec<ClipDiff>,
    },
    /// Drag was invalid or cancelled; underlying model state remained untouched / rolled back.
    Reject {
        id: u64,
        kind: TimelineDragKind,
        reason: TimelineRejectReason,
        restored: Vec<ClipSnapshot>,
    },
}

/// Whole-frame hit-test result in lane-local coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineHit {
    ClipTrimStart { track_id: TrackId, clip_id: ClipId, frame: Frame },
    ClipTrimEnd { track_id: TrackId, clip_id: ClipId, frame: Frame },
    ClipBody { track_id: TrackId, clip_id: ClipId, frame: Frame },
    TrackEmpty { track_id: TrackId, frame: Frame },
    Empty { frame: Frame },
}

impl TimelineHit {
    /// Quantized whole frame under the tested pointer coordinate.
    pub fn frame(&self) -> Frame {
        match self {
            Self::ClipTrimStart { frame, .. }
            | Self::ClipTrimEnd { frame, .. }
            | Self::ClipBody { frame, .. }
            | Self::TrackEmpty { frame, .. }
            | Self::Empty { frame } => *frame,
        }
    }
}

/// Snapshot of the timeline's horizontal/vertical viewport camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineViewport {
    /// Fractional frame aligned to the left edge (`x = 0`) of the lane surface (`>= 0.0`).
    pub scroll_frame: f64,
    /// Vertical scroll offset in logical points (`>= 0.0`).
    pub scroll_y: f32,
    /// Horizontal zoom scale in logical points per frame.
    pub px_per_frame: f64,
    pub min_px_per_frame: f64,
    pub max_px_per_frame: f64,
    /// Lane viewport dimensions `[width, height]` in logical points.
    pub viewport_size: [f32; 2],
}

impl Default for TimelineViewport {
    fn default() -> Self {
        Self {
            scroll_frame: 0.0,
            scroll_y: 0.0,
            px_per_frame: DEFAULT_PX_PER_FRAME,
            min_px_per_frame: DEFAULT_MIN_PX_PER_FRAME,
            max_px_per_frame: DEFAULT_MAX_PX_PER_FRAME,
            viewport_size: [800.0, 320.0],
        }
    }
}

/// Formats a signed frame delta for the live drag readout (`"Δ +12f"`, `"Δ -4f"`, `"Δ 0f"`).
pub fn format_frame_delta(delta: FrameDelta) -> String {
    if delta > 0 {
        format!("Δ +{delta}f")
    } else if delta < 0 {
        format!("Δ {delta}f")
    } else {
        "Δ 0f".to_owned()
    }
}

/// Converts a frame rate to a positive whole [`Frame`] per second, falling back to `24` for
/// non-finite or sub-1 values and saturating at `i64::MAX`.
#[inline]
pub(crate) fn sanitize_fps_rate(fps: f64) -> Frame {
    if !fps.is_finite() || fps < 1.0 {
        return 24;
    }
    let rounded = fps.round();
    if rounded >= (i64::MAX as f64) {
        i64::MAX
    } else {
        (rounded as Frame).max(1)
    }
}

/// Clamps finite track lane heights to at least `16.0` and falls back to [`DEFAULT_TRACK_HEIGHT`]
/// for non-finite values.
#[inline]
pub(crate) fn sanitize_track_height(height: f32) -> f32 {
    if height.is_finite() { height.max(16.0) } else { DEFAULT_TRACK_HEIGHT }
}

/// Formats a non-negative whole frame as `HH:MM:SS:FF` at `fps` frames per second.
pub fn format_timecode(frame: Frame, fps: f64) -> String {
    let f = frame.max(0);
    let rate = sanitize_fps_rate(fps);
    let ff = f % rate;
    let total_secs = f / rate;
    let ss = total_secs % 60;
    let mm = (total_secs / 60) % 60;
    let hh = total_secs / 3600;
    format!("{hh:02}:{mm:02}:{ss:02}:{ff:02}")
}