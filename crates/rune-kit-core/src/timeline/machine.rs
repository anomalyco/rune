//! Explicit interaction state machine and keyboard decoder for [`Timeline`](super::Timeline).

use rune::machine::Effects;
use rune::{Key, KeyEvent};

use super::types::{
    ClipSnapshot, Frame, FrameDelta, TimelineDragKind, TimelineDragPreview, TimelineRejectReason,
    TrackId,
};
use crate::zoom_pan::{DRAG_THRESHOLD, ZoomPanKeyAction, decode_zoom_pan_key};

/// Active interaction mode of a [`TimelineState`](super::TimelineState).
///
/// Only the fields valid for the current interaction mode exist in memory.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TimelinePhase {
    #[default]
    Idle,
    /// Scrubbing the playhead along the time ruler.
    ScrubbingPlayhead {
        initial_frame: Frame,
        current_frame: Frame,
    },
    /// Panning the viewport by dragging on empty lane space.
    Panning {
        initial_scroll_frame: f64,
        initial_scroll_y: f32,
        travel: [f32; 2],
        moved: bool,
    },
    /// Transactional clip drag (move, trim-start, trim-end, or ripple trim).
    ///
    /// Committed clip data in `TimelineState` stays untouched until `Commit`.
    DraggingClip {
        tx_id: u64,
        kind: TimelineDragKind,
        anchor_frame: Frame,
        anchor_px: [f32; 2],
        snapshot: Vec<ClipSnapshot>,
        preview: Option<TimelineDragPreview>,
        moved: bool,
    },
}

impl TimelinePhase {
    /// True while a clip drag transaction is in flight.
    pub fn is_dragging_clip(&self) -> bool {
        matches!(self, Self::DraggingClip { .. })
    }

    /// True while actively panning the timeline viewport past the drag threshold.
    pub fn is_panning(&self) -> bool {
        matches!(self, Self::Panning { moved: true, .. })
    }

    /// True while scrubbing the playhead.
    pub fn is_scrubbing_playhead(&self) -> bool {
        matches!(self, Self::ScrubbingPlayhead { .. })
    }

    /// Returns the active drag preview, if currently dragging a clip.
    pub fn active_preview(&self) -> Option<&TimelineDragPreview> {
        match self {
            Self::DraggingClip { preview, .. } => preview.as_ref(),
            _ => None,
        }
    }
}

/// Input event fed into [`step_timeline_phase`].
#[derive(Clone, Debug, PartialEq)]
pub enum TimelineEvent {
    RulerDown {
        initial_frame: Frame,
        target_frame: Frame,
    },
    RulerMove {
        target_frame: Frame,
    },
    RulerUp,
    RulerCancel,

    BgDown {
        scroll_frame: f64,
        scroll_y: f32,
    },
    BgMove {
        travel: [f32; 2],
    },
    BgUp,
    BgCancel,

    ClipDown {
        tx_id: u64,
        kind: TimelineDragKind,
        anchor_frame: Frame,
        anchor_px: [f32; 2],
        snapshot: Vec<ClipSnapshot>,
    },
    ClipMove {
        travel_px: [f32; 2],
        raw_delta_f64: f64,
        target_track_id: Option<TrackId>,
        alt_bypass: bool,
    },
    ClipUp,
    ClipCancel {
        reason: TimelineRejectReason,
    },

    CancelInteraction,
}

/// Side effects returned by [`step_timeline_phase`] for [`TimelineState`](super::TimelineState) to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum TimelineEffect {
    SetPlayhead {
        frame: Frame,
        live_only: bool,
    },
    PanTo {
        scroll_frame: f64,
        scroll_y: f32,
        travel: [f32; 2],
    },
    RestoreViewport {
        scroll_frame: f64,
        scroll_y: f32,
    },
    DragBegin {
        tx_id: u64,
        kind: TimelineDragKind,
        anchor_frame: Frame,
        snapshot: Vec<ClipSnapshot>,
    },
    DragPreview {
        tx_id: u64,
        raw_delta_f64: f64,
        target_track_id: Option<TrackId>,
        alt_bypass: bool,
    },
    DragCommit {
        tx_id: u64,
        kind: TimelineDragKind,
        snapshot: Vec<ClipSnapshot>,
        preview: Option<TimelineDragPreview>,
    },
    DragReject {
        tx_id: u64,
        kind: TimelineDragKind,
        reason: TimelineRejectReason,
        snapshot: Vec<ClipSnapshot>,
    },
}

/// Advances `phase` deterministically for `event`.
pub fn step_timeline_phase(phase: &mut TimelinePhase, event: TimelineEvent) -> Effects<TimelineEffect> {
    let prev = std::mem::take(phase);
    match (prev, event) {
        (_, TimelineEvent::RulerDown { initial_frame, target_frame }) => {
            *phase = TimelinePhase::ScrubbingPlayhead {
                initial_frame,
                current_frame: target_frame,
            };
            Effects::one(TimelineEffect::SetPlayhead { frame: target_frame, live_only: false })
        }
        (
            TimelinePhase::ScrubbingPlayhead { initial_frame, current_frame },
            TimelineEvent::RulerMove { target_frame },
        ) => {
            *phase = TimelinePhase::ScrubbingPlayhead { initial_frame, current_frame: target_frame };
            if target_frame == current_frame {
                Effects::none()
            } else {
                Effects::one(TimelineEffect::SetPlayhead { frame: target_frame, live_only: true })
            }
        }
        (TimelinePhase::ScrubbingPlayhead { .. }, TimelineEvent::RulerUp) => {
            *phase = TimelinePhase::Idle;
            Effects::none()
        }
        (
            TimelinePhase::ScrubbingPlayhead { initial_frame, .. },
            TimelineEvent::RulerCancel | TimelineEvent::CancelInteraction,
        ) => {
            *phase = TimelinePhase::Idle;
            Effects::one(TimelineEffect::SetPlayhead { frame: initial_frame, live_only: false })
        }

        (_, TimelineEvent::BgDown { scroll_frame, scroll_y }) => {
            *phase = TimelinePhase::Panning {
                initial_scroll_frame: if scroll_frame.is_finite() { scroll_frame.max(0.0) } else { 0.0 },
                initial_scroll_y: if scroll_y.is_finite() { scroll_y.max(0.0) } else { 0.0 },
                travel: [0.0, 0.0],
                moved: false,
            };
            Effects::none()
        }
        (
            TimelinePhase::Panning { initial_scroll_frame, initial_scroll_y, travel, moved },
            TimelineEvent::BgMove { travel: next },
        ) => {
            if !next[0].is_finite()
                || !next[1].is_finite()
                || next == travel
                || (!moved && next[0].hypot(next[1]) < DRAG_THRESHOLD)
            {
                *phase = TimelinePhase::Panning {
                    initial_scroll_frame,
                    initial_scroll_y,
                    travel,
                    moved,
                };
                return Effects::none();
            }
            *phase = TimelinePhase::Panning {
                initial_scroll_frame,
                initial_scroll_y,
                travel: next,
                moved: true,
            };
            Effects::one(TimelineEffect::PanTo {
                scroll_frame: initial_scroll_frame,
                scroll_y: initial_scroll_y,
                travel: next,
            })
        }
        (TimelinePhase::Panning { .. }, TimelineEvent::BgUp) => {
            *phase = TimelinePhase::Idle;
            Effects::none()
        }
        (
            TimelinePhase::Panning { initial_scroll_frame, initial_scroll_y, moved, .. },
            TimelineEvent::BgCancel | TimelineEvent::CancelInteraction,
        ) => {
            *phase = TimelinePhase::Idle;
            if moved {
                Effects::one(TimelineEffect::RestoreViewport {
                    scroll_frame: initial_scroll_frame,
                    scroll_y: initial_scroll_y,
                })
            } else {
                Effects::none()
            }
        }

        (_, TimelineEvent::ClipDown { tx_id, kind, anchor_frame, anchor_px, snapshot }) => {
            *phase = TimelinePhase::DraggingClip {
                tx_id,
                kind: kind.clone(),
                anchor_frame,
                anchor_px,
                snapshot: snapshot.clone(),
                preview: None,
                moved: false,
            };
            Effects::one(TimelineEffect::DragBegin { tx_id, kind, anchor_frame, snapshot })
        }
        (
            TimelinePhase::DraggingClip {
                tx_id,
                mut kind,
                anchor_frame,
                anchor_px,
                snapshot,
                preview,
                moved,
            },
            TimelineEvent::ClipMove { travel_px, raw_delta_f64, target_track_id, alt_bypass },
        ) => {
            if !travel_px[0].is_finite() || !travel_px[1].is_finite() || !raw_delta_f64.is_finite() {
                *phase = TimelinePhase::DraggingClip {
                    tx_id,
                    kind,
                    anchor_frame,
                    anchor_px,
                    snapshot,
                    preview,
                    moved,
                };
                return Effects::none();
            }
            let now_moved = moved || travel_px[0].hypot(travel_px[1]) >= DRAG_THRESHOLD;
            if let (TimelineDragKind::Move { target_track_id: dst, .. }, Some(next_track)) =
                (&mut kind, target_track_id.as_ref())
            {
                *dst = next_track.clone();
            }
            *phase = TimelinePhase::DraggingClip {
                tx_id,
                kind,
                anchor_frame,
                anchor_px,
                snapshot,
                preview,
                moved: now_moved,
            };
            if !now_moved {
                Effects::none()
            } else {
                Effects::one(TimelineEffect::DragPreview {
                    tx_id,
                    raw_delta_f64,
                    target_track_id,
                    alt_bypass,
                })
            }
        }
        (
            TimelinePhase::DraggingClip { tx_id, kind, snapshot, preview, moved, .. },
            TimelineEvent::ClipUp,
        ) => {
            *phase = TimelinePhase::Idle;
            if moved {
                Effects::one(TimelineEffect::DragCommit { tx_id, kind, snapshot, preview })
            } else {
                Effects::one(TimelineEffect::DragReject {
                    tx_id,
                    kind,
                    reason: TimelineRejectReason::Cancelled,
                    snapshot,
                })
            }
        }
        (
            TimelinePhase::DraggingClip { tx_id, kind, snapshot, .. },
            TimelineEvent::ClipCancel { reason },
        ) => {
            *phase = TimelinePhase::Idle;
            Effects::one(TimelineEffect::DragReject { tx_id, kind, reason, snapshot })
        }
        (
            TimelinePhase::DraggingClip { tx_id, kind, snapshot, .. },
            TimelineEvent::CancelInteraction,
        ) => {
            *phase = TimelinePhase::Idle;
            Effects::one(TimelineEffect::DragReject {
                tx_id,
                kind,
                reason: TimelineRejectReason::Cancelled,
                snapshot,
            })
        }

        (state, _) => {
            *phase = state;
            Effects::none()
        }
    }
}

/// Semantic keyboard action decoded for [`Timeline`](super::Timeline).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineKeyAction {
    Zoom(ZoomPanKeyAction),
    /// Step the playhead or selected clip by `frames` (`±1` or `±10` with Shift).
    StepFrames(FrameDelta),
    /// Jump playhead to frame `0`.
    JumpStart,
    /// Jump playhead to the end of the timeline content.
    JumpEnd,
    /// Toggle snapping on/off (`S`).
    ToggleSnap,
    /// Cancel an active drag or clear clip selection (`Escape`).
    Escape,
}

/// Decodes a [`KeyEvent`] into a [`TimelineKeyAction`].
pub fn decode_timeline_key(ev: &KeyEvent) -> Option<TimelineKeyAction> {
    if let Some(zoom) = decode_zoom_pan_key(ev) {
        return Some(TimelineKeyAction::Zoom(zoom));
    }
    let m = ev.mods;
    if m.alt {
        return None;
    }
    match &ev.key {
        Key::Escape if !m.cmd && !m.ctrl => Some(TimelineKeyAction::Escape),
        Key::Home if !m.cmd && !m.ctrl => Some(TimelineKeyAction::JumpStart),
        Key::End if !m.cmd && !m.ctrl => Some(TimelineKeyAction::JumpEnd),
        Key::Left if !m.cmd && !m.ctrl => {
            Some(TimelineKeyAction::StepFrames(if m.shift { -10 } else { -1 }))
        }
        Key::Right if !m.cmd && !m.ctrl => {
            Some(TimelineKeyAction::StepFrames(if m.shift { 10 } else { 1 }))
        }
        Key::Text(s) if !m.cmd && !m.ctrl && (s == "s" || s == "S") => {
            Some(TimelineKeyAction::ToggleSnap)
        }
        _ => None,
    }
}