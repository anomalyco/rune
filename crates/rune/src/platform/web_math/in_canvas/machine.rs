//! Explicit state machine for interactive in-canvas window chrome: close-button press tracking,
//! title-bar dragging, and edge/corner resizing.

use crate::el::Cursor;
use crate::machine::Effects;
use crate::ResizeEdge;

use super::{HitRegion, apply_resize_edge, clamp_origin, point_in_rect};

/// Active chrome pointer interaction on an in-canvas window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum InteractionState {
    #[default]
    Idle,
    /// Primary pointer pressed on the close button; closes only if released inside it.
    PressingClose { slot: usize, inside: bool },
    /// Dragging a window by its title bar (or a `.window_drag()` region).
    Dragging { slot: usize, pointer_start: (f32, f32), frame_start: [f32; 4] },
    /// Resizing a window from one of its outer edges or corners.
    Resizing { slot: usize, edge: ResizeEdge, pointer_start: (f32, f32), frame_start: [f32; 4] },
}

impl InteractionState {
    #[inline]
    pub(crate) const fn is_active(self) -> bool {
        !matches!(self, Self::Idle)
    }

    #[inline]
    pub(crate) const fn slot(self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::PressingClose { slot, .. }
            | Self::Dragging { slot, .. }
            | Self::Resizing { slot, .. } => Some(slot),
        }
    }

    #[inline]
    pub(crate) const fn close_pressed_slot(self) -> Option<usize> {
        match self {
            Self::PressingClose { slot, inside: true } => Some(slot),
            _ => None,
        }
    }
}

/// Geometry constraints supplied when advancing an active drag, resize, or close press.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MoveConstraints {
    pub(crate) canvas: (f32, f32),
    pub(crate) min_content: (f32, f32),
    pub(crate) max_content: Option<(f32, f32)>,
    pub(crate) aspect: Option<(f32, f32)>,
    pub(crate) titled: bool,
    pub(crate) close_rect: Option<[f32; 4]>,
}

/// Events fed into [`step`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum InteractionEvent {
    PointerDown {
        slot: usize,
        hit: HitRegion,
        pos: (f32, f32),
        frame: [f32; 4],
    },
    PointerMove {
        pos: (f32, f32),
        constraints: MoveConstraints,
    },
    PointerUp {
        pos: (f32, f32),
        close_rect: Option<[f32; 4]>,
    },
    Cancel,
    WindowRemoved {
        slot: usize,
    },
}

/// Effects returned by [`step`] for [`super::host::InCanvasManager`] to execute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InteractionEffect {
    Focus(usize),
    SetFrame { slot: usize, frame: [f32; 4] },
    RequestClose(usize),
    SetCursor(Cursor),
    Repaint,
}

/// Advances `state` for `event` without performing side effects directly.
pub(crate) fn step(
    state: &mut InteractionState,
    event: InteractionEvent,
) -> Effects<InteractionEffect> {
    let mut out = Effects::none();
    match (*state, event) {
        (InteractionState::Idle, InteractionEvent::PointerDown { slot, hit, pos, frame }) => {
            match hit {
                HitRegion::CloseButton => {
                    *state = InteractionState::PressingClose { slot, inside: true };
                    out.push(InteractionEffect::Focus(slot));
                    out.push(InteractionEffect::SetCursor(Cursor::Pointer));
                    out.push(InteractionEffect::Repaint);
                }
                HitRegion::TitleBar => {
                    *state = InteractionState::Dragging {
                        slot,
                        pointer_start: pos,
                        frame_start: frame,
                    };
                    out.push(InteractionEffect::Focus(slot));
                    out.push(InteractionEffect::SetCursor(Cursor::Grabbing));
                }
                HitRegion::Resize(edge) => {
                    *state = InteractionState::Resizing {
                        slot,
                        edge,
                        pointer_start: pos,
                        frame_start: frame,
                    };
                    out.push(InteractionEffect::Focus(slot));
                    out.push(InteractionEffect::SetCursor(edge.cursor()));
                }
                HitRegion::Content => {}
            }
        }
        (
            InteractionState::PressingClose { slot, inside },
            InteractionEvent::PointerMove { pos, constraints },
        ) => {
            let now_inside = constraints.close_rect.is_some_and(|r| point_in_rect(r, pos));
            if now_inside != inside {
                *state = InteractionState::PressingClose { slot, inside: now_inside };
                out.push(InteractionEffect::Repaint);
            }
            out.push(InteractionEffect::SetCursor(if now_inside {
                Cursor::Pointer
            } else {
                Cursor::Default
            }));
        }
        (
            InteractionState::Dragging { slot, pointer_start, frame_start },
            InteractionEvent::PointerMove { pos, constraints },
        ) => {
            let dx = if pos.0.is_finite() { pos.0 - pointer_start.0 } else { 0.0 };
            let dy = if pos.1.is_finite() { pos.1 - pointer_start.1 } else { 0.0 };
            let (nx, ny) = clamp_origin(
                (frame_start[0] + dx, frame_start[1] + dy),
                (frame_start[2], frame_start[3]),
                constraints.canvas,
                constraints.titled,
            );
            out.push(InteractionEffect::SetFrame {
                slot,
                frame: [nx, ny, frame_start[2], frame_start[3]],
            });
            out.push(InteractionEffect::SetCursor(Cursor::Grabbing));
        }
        (
            InteractionState::Resizing { slot, edge, pointer_start, frame_start },
            InteractionEvent::PointerMove { pos, constraints },
        ) => {
            let dx = if pos.0.is_finite() { pos.0 - pointer_start.0 } else { 0.0 };
            let dy = if pos.1.is_finite() { pos.1 - pointer_start.1 } else { 0.0 };
            let next = apply_resize_edge(
                frame_start,
                edge,
                (dx, dy),
                constraints.canvas,
                constraints.min_content,
                constraints.max_content,
                constraints.aspect,
                constraints.titled,
            );
            out.push(InteractionEffect::SetFrame { slot, frame: next });
            out.push(InteractionEffect::SetCursor(edge.cursor()));
        }
        (InteractionState::PressingClose { slot, .. }, InteractionEvent::PointerUp { pos, close_rect }) => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
            out.push(InteractionEffect::Repaint);
            if close_rect.is_some_and(|r| point_in_rect(r, pos)) {
                out.push(InteractionEffect::RequestClose(slot));
            }
        }
        (InteractionState::Dragging { .. } | InteractionState::Resizing { .. }, InteractionEvent::PointerUp { .. }) => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
        }
        (active, InteractionEvent::Cancel) if active.is_active() => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
            if matches!(active, InteractionState::PressingClose { .. }) {
                out.push(InteractionEffect::Repaint);
            }
        }
        (active, InteractionEvent::WindowRemoved { slot }) if active.slot() == Some(slot) => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
            out.push(InteractionEffect::Repaint);
        }
        _ => {}
    }
    out
}

/// Default hover cursor for a chrome region when no drag/resize is active.
#[inline]
pub(crate) const fn hover_cursor(hit: HitRegion) -> Option<Cursor> {
    match hit {
        HitRegion::CloseButton => Some(Cursor::Pointer),
        HitRegion::TitleBar => Some(Cursor::Grab),
        HitRegion::Resize(edge) => Some(edge.cursor()),
        HitRegion::Content => None,
    }
}