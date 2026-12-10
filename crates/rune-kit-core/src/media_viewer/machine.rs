//! Explicit interaction state machine and keyboard decoder for [`MediaViewer`](super::MediaViewer).

use rune::machine::Effects;
use rune::{Key, KeyEvent};

use super::types::{AnnotationId, MediaSlot, NormPoint, ViewerMode};
use crate::timeline::FrameDelta;
use crate::zoom_pan::{ZoomPanKeyAction, decode_zoom_pan_key};

/// Active pointer gesture mode of [`MediaViewerState`](super::MediaViewerState).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum MediaViewerPhase {
    #[default]
    Idle,
    /// Panning the synchronized camera across the zoomed stage.
    Panning {
        anchor_px: [f32; 2],
        start_pan: [f32; 2],
        slot: MediaSlot,
    },
    /// Dragging the A/B split/wipe divider handle.
    DraggingWipe {
        start_position: f32,
    },
    /// Authoring a normalized annotation stroke or geometric shape.
    Drawing {
        slot: MediaSlot,
        stroke_id: AnnotationId,
    },
    /// Dragging the vector eraser across the current frame.
    Erasing {
        slot: MediaSlot,
        last_media: NormPoint,
        erased_any: bool,
    },
}

impl MediaViewerPhase {
    /// True while dragging the A/B wipe divider.
    pub fn is_dragging_wipe(&self) -> bool {
        matches!(self, Self::DraggingWipe { .. })
    }

    /// True while panning the camera.
    pub fn is_panning(&self) -> bool {
        matches!(self, Self::Panning { .. })
    }

    /// True while drawing an annotation stroke.
    pub fn is_drawing(&self) -> bool {
        matches!(self, Self::Drawing { .. })
    }

    /// True while erasing annotations.
    pub fn is_erasing(&self) -> bool {
        matches!(self, Self::Erasing { .. })
    }
}

/// Input events fed into [`step_media_viewer_phase`].
#[derive(Clone, Debug, PartialEq)]
pub enum MediaViewerEvent {
    WipeDown {
        start_position: f32,
    },
    WipeMove {
        position: f32,
    },
    WipeUp,
    WipeCancel,

    PanDown {
        anchor_px: [f32; 2],
        start_pan: [f32; 2],
        slot: MediaSlot,
    },
    PanMove {
        current_px: [f32; 2],
    },
    PanUp,
    PanCancel,

    DrawDown {
        slot: MediaSlot,
        stroke_id: AnnotationId,
    },
    DrawMove,
    DrawUp,
    DrawCancel,

    EraseDown {
        slot: MediaSlot,
        at: NormPoint,
    },
    EraseMove {
        at: NormPoint,
    },
    EraseUp,
    EraseCancel,

    CancelInteraction,
}

/// Effects emitted by [`step_media_viewer_phase`] for [`MediaViewerState`](super::MediaViewerState)
/// to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum MediaViewerEffect {
    SetWipePosition { position: f32 },
    RestoreWipePosition { position: f32 },
    PanFromStart { start_pan: [f32; 2], delta_px: [f32; 2], slot: MediaSlot },
    RestorePan { pan: [f32; 2] },
    CommitStroke,
    CancelStroke,
    EraseSegment { slot: MediaSlot, from: NormPoint, to: NormPoint },
    FinishErase { erased_any: bool },
    CancelErase,
}

/// Pure transition function for [`MediaViewerPhase`].
pub fn step_media_viewer_phase(
    phase: &mut MediaViewerPhase,
    event: MediaViewerEvent,
) -> Effects<MediaViewerEffect> {
    let current = std::mem::take(phase);
    match (current, event) {
        // Wipe divider drag
        (_, MediaViewerEvent::WipeDown { start_position }) => {
            *phase = MediaViewerPhase::DraggingWipe { start_position };
            Effects::none()
        }
        (MediaViewerPhase::DraggingWipe { start_position }, MediaViewerEvent::WipeMove { position }) => {
            *phase = MediaViewerPhase::DraggingWipe { start_position };
            Effects::one(MediaViewerEffect::SetWipePosition { position })
        }
        (MediaViewerPhase::DraggingWipe { .. }, MediaViewerEvent::WipeUp) => {
            *phase = MediaViewerPhase::Idle;
            Effects::none()
        }
        (
            MediaViewerPhase::DraggingWipe { start_position },
            MediaViewerEvent::WipeCancel | MediaViewerEvent::CancelInteraction,
        ) => {
            *phase = MediaViewerPhase::Idle;
            Effects::one(MediaViewerEffect::RestoreWipePosition { position: start_position })
        }

        // Camera pan drag
        (_, MediaViewerEvent::PanDown { anchor_px, start_pan, slot }) => {
            *phase = MediaViewerPhase::Panning { anchor_px, start_pan, slot };
            Effects::none()
        }
        (
            MediaViewerPhase::Panning { anchor_px, start_pan, slot },
            MediaViewerEvent::PanMove { current_px },
        ) => {
            *phase = MediaViewerPhase::Panning { anchor_px, start_pan, slot };
            let delta_px = [current_px[0] - anchor_px[0], current_px[1] - anchor_px[1]];
            Effects::one(MediaViewerEffect::PanFromStart { start_pan, delta_px, slot })
        }
        (MediaViewerPhase::Panning { .. }, MediaViewerEvent::PanUp) => {
            *phase = MediaViewerPhase::Idle;
            Effects::none()
        }
        (
            MediaViewerPhase::Panning { start_pan, .. },
            MediaViewerEvent::PanCancel | MediaViewerEvent::CancelInteraction,
        ) => {
            *phase = MediaViewerPhase::Idle;
            Effects::one(MediaViewerEffect::RestorePan { pan: start_pan })
        }

        // Annotation drawing
        (_, MediaViewerEvent::DrawDown { slot, stroke_id }) => {
            *phase = MediaViewerPhase::Drawing { slot, stroke_id };
            Effects::none()
        }
        (MediaViewerPhase::Drawing { slot, stroke_id }, MediaViewerEvent::DrawMove) => {
            *phase = MediaViewerPhase::Drawing { slot, stroke_id };
            Effects::none()
        }
        (MediaViewerPhase::Drawing { .. }, MediaViewerEvent::DrawUp) => {
            *phase = MediaViewerPhase::Idle;
            Effects::one(MediaViewerEffect::CommitStroke)
        }
        (
            MediaViewerPhase::Drawing { .. },
            MediaViewerEvent::DrawCancel | MediaViewerEvent::CancelInteraction,
        ) => {
            *phase = MediaViewerPhase::Idle;
            Effects::one(MediaViewerEffect::CancelStroke)
        }

        // Annotation erasing
        (_, MediaViewerEvent::EraseDown { slot, at }) => {
            *phase = MediaViewerPhase::Erasing { slot, last_media: at, erased_any: false };
            Effects::one(MediaViewerEffect::EraseSegment { slot, from: at, to: at })
        }
        (
            MediaViewerPhase::Erasing { slot, last_media, erased_any },
            MediaViewerEvent::EraseMove { at },
        ) => {
            *phase = MediaViewerPhase::Erasing { slot, last_media: at, erased_any };
            Effects::one(MediaViewerEffect::EraseSegment { slot, from: last_media, to: at })
        }
        (MediaViewerPhase::Erasing { erased_any, .. }, MediaViewerEvent::EraseUp) => {
            *phase = MediaViewerPhase::Idle;
            Effects::one(MediaViewerEffect::FinishErase { erased_any })
        }
        (
            MediaViewerPhase::Erasing { .. },
            MediaViewerEvent::EraseCancel | MediaViewerEvent::CancelInteraction,
        ) => {
            *phase = MediaViewerPhase::Idle;
            Effects::one(MediaViewerEffect::CancelErase)
        }

        (state, _) => {
            *phase = state;
            Effects::none()
        }
    }
}

/// Semantic keyboard action decoded for [`MediaViewer`](super::MediaViewer).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaViewerKeyAction {
    /// Zoom in / zoom out / fit (`+`, `-`, `0`).
    Zoom(ZoomPanKeyAction),
    /// Step the locked playhead (`Left`/`Right` ±1 frame, `Shift+Left`/`Right` ±10 frames).
    StepFrames(FrameDelta),
    /// Switch presentation mode (`1` Single, `2` TwoUp, `3` SplitWipe).
    SetMode(ViewerMode),
    /// Toggle onion-skin frame ghosting (`G`).
    ToggleGhosting,
    /// Nudge A/B wipe divider position by signed delta (`[` / `]`, fine with Shift).
    NudgeWipe(f32),
    /// Undo the last annotation edit (`Cmd/Ctrl+Z`).
    Undo,
    /// Redo an undone annotation edit (`Cmd/Ctrl+Shift+Z` or `Cmd/Ctrl+Y`).
    Redo,
    /// Cancel active drag/stroke or fit a zoomed view (`Escape`).
    Escape,
}

/// Decodes a [`KeyEvent`] into a [`MediaViewerKeyAction`].
pub fn decode_media_viewer_key(ev: &KeyEvent) -> Option<MediaViewerKeyAction> {
    if let Some(zoom) = decode_zoom_pan_key(ev) {
        return Some(MediaViewerKeyAction::Zoom(zoom));
    }
    let m = ev.mods;
    if m.alt {
        return None;
    }
    let cmd_or_ctrl = m.cmd || m.ctrl;
    match &ev.key {
        Key::Escape if !cmd_or_ctrl => Some(MediaViewerKeyAction::Escape),
        Key::Left if !cmd_or_ctrl => {
            Some(MediaViewerKeyAction::StepFrames(if m.shift { -10 } else { -1 }))
        }
        Key::Right if !cmd_or_ctrl => {
            Some(MediaViewerKeyAction::StepFrames(if m.shift { 10 } else { 1 }))
        }
        Key::Command('z' | 'Z') if m.shift => Some(MediaViewerKeyAction::Redo),
        Key::Command('z' | 'Z') => Some(MediaViewerKeyAction::Undo),
        Key::Command('y' | 'Y') => Some(MediaViewerKeyAction::Redo),
        Key::Text(s) if cmd_or_ctrl && (s == "z" || s == "Z") => {
            Some(if m.shift { MediaViewerKeyAction::Redo } else { MediaViewerKeyAction::Undo })
        }
        Key::Text(s) if cmd_or_ctrl && (s == "y" || s == "Y") => Some(MediaViewerKeyAction::Redo),
        Key::Text(s) if !cmd_or_ctrl => match s.as_str() {
            "1" => Some(MediaViewerKeyAction::SetMode(ViewerMode::Single)),
            "2" => Some(MediaViewerKeyAction::SetMode(ViewerMode::TwoUp)),
            "3" => Some(MediaViewerKeyAction::SetMode(ViewerMode::SplitWipe)),
            "g" | "G" => Some(MediaViewerKeyAction::ToggleGhosting),
            "[" | "{" => Some(MediaViewerKeyAction::NudgeWipe(if m.shift { -0.01 } else { -0.05 })),
            "]" | "}" => Some(MediaViewerKeyAction::NudgeWipe(if m.shift { 0.01 } else { 0.05 })),
            _ => None,
        },
        _ => None,
    }
}