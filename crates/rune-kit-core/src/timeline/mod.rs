//! Virtualized, frame-accurate timeline surface ([`Timeline`], [`TimelineState`]) for video,
//! audio, and animation editors.
//!
//! Separates fixed, vertically culled track headers from a GPU-painted [`LiveShape`](rune::LiveShape)
//! ruler and lane canvas (avoiding per-tick and per-clip widget tree overhead), supports
//! cursor-anchored horizontal zoom, quantizes hit testing and edits to integer frames, enforces a
//! zoom-invariant screen-space snap threshold (`~8–12 px` across all zoom levels) with live
//! `Alt`/`Option` bypass and `Δ frames` readout, and models clip moves, trims, and ripple edits as
//! atomic `Begin -> Preview -> Commit | Reject(reason)` transactions.

mod interaction;
mod machine;
mod math;
mod paint;
mod state;
mod transaction;
mod types;
mod view;

pub use machine::TimelineEffect;
pub use machine::TimelineEvent;
pub use machine::TimelineKeyAction;
pub use machine::TimelinePhase;
pub use machine::decode_timeline_key;
pub use machine::step_timeline_phase;
pub use math::RulerTick;
pub use math::SnapCandidate;
pub use math::compute_ruler_ticks;
pub use math::find_best_snap;
pub use math::frame_to_x;
pub use math::quantize_delta;
pub use math::quantize_frame;
pub use math::ruler_major_step_frames;
pub use math::ruler_minor_step_frames;
pub use math::visible_frame_range;
pub use math::x_to_frame;
pub use math::x_to_frame_f64;
pub use math::zoom_around_x;
pub use state::DragValidator;
pub use state::TimelineState;
pub use types::ClipDiff;
pub use types::ClipId;
pub use types::ClipSnapshot;
pub use types::ClipTone;
pub use types::DEFAULT_FPS;
pub use types::DEFAULT_HEADER_WIDTH;
pub use types::DEFAULT_MAX_PX_PER_FRAME;
pub use types::DEFAULT_MIN_CLIP_DURATION;
pub use types::DEFAULT_MIN_PX_PER_FRAME;
pub use types::DEFAULT_PX_PER_FRAME;
pub use types::DEFAULT_RULER_HEIGHT;
pub use types::DEFAULT_SNAP_THRESHOLD_PX;
pub use types::DEFAULT_TRACK_HEIGHT;
pub use types::DEFAULT_TRIM_HANDLE_PX;
pub use types::Frame;
pub use types::FrameDelta;
pub use types::MarkerId;
pub use types::RippleScope;
pub use types::SnapConfig;
pub use types::SnapMatch;
pub use types::SnapSource;
pub use types::TimelineClip;
pub use types::TimelineDragKind;
pub use types::TimelineDragPreview;
pub use types::TimelineDragTransaction;
pub use types::TimelineHit;
pub use types::TimelineMarker;
pub use types::TimelineRejectReason;
pub use types::TimelineTrack;
pub use types::TimelineViewport;
pub use types::TrackId;
pub use types::format_frame_delta;
pub use types::format_timecode;
pub use view::Timeline;
pub use view::track_header_el_key;

#[cfg(test)]
mod interval_index_tests;
#[cfg(test)]
mod tests;