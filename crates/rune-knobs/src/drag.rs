//! Explicit drag state machine, live GPU offset handle, and window-margin clamping for the
//! floating [`crate::layer`] panel header.
#![cfg_attr(not(feature = "panel"), allow(dead_code))]

use std::cell::Cell;
use std::rc::Rc;

use crate::Knobs;

pub(crate) const PANEL_PAD: f32 = 10.0;
/// Inset from the window edges for the floating panel's default top-right dock and drag clamp.
pub(crate) const MARGIN: f32 = 12.0;
/// Header row content height (matches the header tool button height).
pub(crate) const HEAD_H: f32 = 22.0;
/// Bottom padding extending the floating header's grab zone toward the group bar / body.
pub(crate) const HEAD_PAD_BOTTOM: f32 = 4.0;
/// Total height of the floating panel's draggable header strip.
pub(crate) const HEADER_STRIP_H: f32 = PANEL_PAD + HEAD_H + HEAD_PAD_BOTTOM;
/// Euclidean pointer travel (in window points) required before a header press promotes to a drag.
pub(crate) const DRAG_SLOP: f32 = 4.0;

pub(crate) type Bounds = ((f32, f32), (f32, f32));

/// Live `[dx, dy]` translation bound via [`rune::El::live_offset`] onto `"knobs-panel"` so active
/// header drags move at display refresh rate on the GPU without calling `lens(s)` on pointer move.
pub(crate) struct DragLive(rune::Live<[f32; 2]>);

impl Default for DragLive {
    fn default() -> Self {
        Self(rune::Live::new([0.0, 0.0]))
    }
}

impl Clone for DragLive {
    fn clone(&self) -> Self {
        Self(rune::Live::new(self.0.get()))
    }
}

impl PartialEq for DragLive {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

impl std::fmt::Debug for DragLive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DragLive").field(&self.0.get()).finish()
    }
}

impl DragLive {
    pub(crate) fn live(&self) -> &rune::Live<[f32; 2]> {
        &self.0
    }

    pub(crate) fn handle(&self) -> rune::Live<[f32; 2]> {
        self.0.clone()
    }

    pub(crate) fn reset(&self) {
        self.0.snap([0.0, 0.0]);
    }
}

/// Shared interior drag phase so `floating_head`'s `.on_drag` handler steps drag state without
/// borrowing `&mut Knobs` through `lens(s)` on press, sub-slop moves, clicks, or active drag moves.
#[derive(Default)]
pub(crate) struct DragCell(Rc<Cell<PanelDrag>>);

impl Clone for DragCell {
    fn clone(&self) -> Self {
        Self(Rc::new(Cell::new(self.0.get())))
    }
}

impl PartialEq for DragCell {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

impl std::fmt::Debug for DragCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DragCell").field(&self.0.get()).finish()
    }
}

impl DragCell {
    pub(crate) fn get(&self) -> PanelDrag {
        self.0.get()
    }

    pub(crate) fn handle(&self) -> Rc<Cell<PanelDrag>> {
        self.0.clone()
    }

    pub(crate) fn reset(&self) {
        self.0.set(PanelDrag::Idle(None));
    }

    pub(crate) fn sync_idle(&self, clamped: [f32; 2], stored: [f32; 2]) {
        if matches!(self.0.get(), PanelDrag::Idle(_)) {
            self.0.set(PanelDrag::Idle(Some((
                sanitize_offset(clamped),
                sanitize_offset(stored),
            ))));
        }
    }
}

/// Explicit drag phase for the floating [`crate::layer`] panel header.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PanelDrag {
    /// Not dragging; optionally caches the latest rendered `(clamped, stored)` resting offsets.
    Idle(Option<([f32; 2], [f32; 2])>),
    /// Pointer is held on the header handle within [`DRAG_SLOP`]; `anchor` is the clamped visible
    /// offset at press, and `before` is the prior stored offset preserved for clicks and cancels.
    Pending {
        anchor: [f32; 2],
        before: [f32; 2],
    },
    /// Active header drag past [`DRAG_SLOP`]; `current` is the clamped offset at the pointer while
    /// `panel_offset` remains pinned at `anchor` and `drag_live` translates by `current - anchor`.
    Dragging {
        anchor: [f32; 2],
        before: [f32; 2],
        current: [f32; 2],
    },
}

impl Default for PanelDrag {
    fn default() -> Self {
        Self::Idle(None)
    }
}

impl PartialEq for PanelDrag {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Idle(_), Self::Idle(_)) => true,
            (
                Self::Pending { anchor: a1, before: b1 },
                Self::Pending { anchor: a2, before: b2 },
            ) => a1 == a2 && b1 == b2,
            (
                Self::Dragging { anchor: a1, before: b1, current: c1 },
                Self::Dragging { anchor: a2, before: b2, current: c2 },
            ) => a1 == a2 && b1 == b2 && c1 == c2,
            _ => false,
        }
    }
}

/// Events driving [`PanelDrag`].
pub(crate) enum PanelDragEvent {
    Down {
        fallback_clamped: [f32; 2],
        fallback_before: [f32; 2],
        menu_open: bool,
    },
    Move {
        dx: f32,
        dy: f32,
        bounds: Option<Bounds>,
    },
    Up {
        dx: f32,
        dy: f32,
        bounds: Option<Bounds>,
        cancelled: bool,
    },
}

/// Effect requested by [`step_panel_drag`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PanelDragStep {
    /// Update `drag_live` (when `Some`) and call `tx.live_only()` without invoking `lens(s)`.
    LiveOnly { live_delta: Option<[f32; 2]> },
    /// Drag crossed [`DRAG_SLOP`] (or `Down` needed to dismiss an open menu): snap `drag_live` to
    /// `live_delta`, call `lens(s)` once to dismiss any open menu, and rebuild with `tx.instant()`
    /// so `Cursor::Grabbing` mounts while all subsequent `Move`s stay `LiveOnly`.
    Promote { live_delta: [f32; 2] },
    /// Drag finished or cancelled: snap `drag_live` to `[0.0, 0.0]`, call `lens(s)` once to commit
    /// `commit_offset` into `panel_offset`, and snap layout with `tx.instant()`.
    Commit { commit_offset: [f32; 2] },
}

pub(crate) fn sanitize_offset(offset: [f32; 2]) -> [f32; 2] {
    [
        if offset[0].is_finite() { offset[0] } else { 0.0 },
        if offset[1].is_finite() { offset[1] } else { 0.0 },
    ]
}

/// Clamps the floating panel's `[dx, dy]` shift from its default top-right dock position
/// `(layer_w - MARGIN - panel_w, MARGIN)` so the panel stays inside `MARGIN` when it fits, and
/// keeps the draggable header reachable when the window shrinks below the panel's size.
pub(crate) fn clamp_panel_offset(offset: [f32; 2], layer: (f32, f32), panel: (f32, f32)) -> [f32; 2] {
    let [dx, dy] = sanitize_offset(offset);
    let (lw, lh) = (
        if layer.0.is_finite() { layer.0.max(0.0) } else { 0.0 },
        if layer.1.is_finite() { layer.1.max(0.0) } else { 0.0 },
    );
    let (pw, ph) = (
        if panel.0.is_finite() { panel.0.max(0.0) } else { 0.0 },
        if panel.1.is_finite() { panel.1.max(0.0) } else { 0.0 },
    );
    if lw <= 0.0 || lh <= 0.0 || pw <= 0.0 || ph <= 0.0 {
        return [dx, dy];
    }
    let default_x = lw - MARGIN - pw;
    let x = if lw >= pw + 2.0 * MARGIN {
        (default_x + dx).clamp(MARGIN, default_x)
    } else {
        (lw - pw).max(0.0) * 0.5
    };
    let default_y = MARGIN;
    let y = if lh >= ph + 2.0 * MARGIN {
        (default_y + dy).clamp(MARGIN, lh - MARGIN - ph)
    } else {
        (lh - HEADER_STRIP_H).clamp(0.0, MARGIN)
    };
    [x - default_x, y - default_y]
}

fn moved_offset(anchor: [f32; 2], dx: f32, dy: f32, bounds: Option<Bounds>) -> [f32; 2] {
    let raw = sanitize_offset([anchor[0] + dx, anchor[1] + dy]);
    match bounds {
        Some((layer, panel)) => clamp_panel_offset(raw, layer, panel),
        None => raw,
    }
}

pub(crate) fn step_panel_drag(state: &mut PanelDrag, event: PanelDragEvent) -> PanelDragStep {
    match event {
        PanelDragEvent::Down {
            fallback_clamped,
            fallback_before,
            menu_open,
        } => {
            let (anchor, before, was_dragging) = match *state {
                PanelDrag::Idle(Some((clamped, stored))) => (clamped, stored, false),
                PanelDrag::Idle(None) => (
                    sanitize_offset(fallback_clamped),
                    sanitize_offset(fallback_before),
                    false,
                ),
                PanelDrag::Pending { anchor, before } => (anchor, before, false),
                PanelDrag::Dragging { current, before, .. } => (current, before, true),
            };
            *state = PanelDrag::Pending { anchor, before };
            if menu_open || was_dragging {
                PanelDragStep::Promote {
                    live_delta: [0.0, 0.0],
                }
            } else {
                PanelDragStep::LiveOnly {
                    live_delta: Some([0.0, 0.0]),
                }
            }
        }
        PanelDragEvent::Move { dx, dy, bounds } => {
            if !dx.is_finite() || !dy.is_finite() {
                return PanelDragStep::LiveOnly { live_delta: None };
            }
            match *state {
                PanelDrag::Idle(_) => PanelDragStep::LiveOnly { live_delta: None },
                PanelDrag::Pending { anchor, before } => {
                    if dx.hypot(dy) <= DRAG_SLOP {
                        return PanelDragStep::LiveOnly { live_delta: None };
                    }
                    let current = moved_offset(anchor, dx, dy, bounds);
                    *state = PanelDrag::Dragging {
                        anchor,
                        before,
                        current,
                    };
                    PanelDragStep::Promote {
                        live_delta: [current[0] - anchor[0], current[1] - anchor[1]],
                    }
                }
                PanelDrag::Dragging { anchor, before, .. } => {
                    let current = moved_offset(anchor, dx, dy, bounds);
                    *state = PanelDrag::Dragging {
                        anchor,
                        before,
                        current,
                    };
                    PanelDragStep::LiveOnly {
                        live_delta: Some([current[0] - anchor[0], current[1] - anchor[1]]),
                    }
                }
            }
        }
        PanelDragEvent::Up {
            dx,
            dy,
            bounds,
            cancelled,
        } => match *state {
            PanelDrag::Idle(_) => PanelDragStep::LiveOnly { live_delta: None },
            PanelDrag::Pending { anchor, before } => {
                *state = PanelDrag::Idle(Some((anchor, before)));
                PanelDragStep::LiveOnly {
                    live_delta: Some([0.0, 0.0]),
                }
            }
            PanelDrag::Dragging {
                anchor,
                before,
                current,
            } => {
                let commit_offset = if cancelled {
                    before
                } else if dx.is_finite() && dy.is_finite() {
                    moved_offset(anchor, dx, dy, bounds)
                } else {
                    current
                };
                let final_clamped = match bounds {
                    Some((layer, panel)) => clamp_panel_offset(commit_offset, layer, panel),
                    None => sanitize_offset(commit_offset),
                };
                *state = PanelDrag::Idle(Some((final_clamped, commit_offset)));
                PanelDragStep::Commit { commit_offset }
            }
        },
    }
}

impl Knobs {
    pub(crate) fn current_panel_offset(&self) -> [f32; 2] {
        match self.panel_drag.get() {
            PanelDrag::Dragging { current, .. } => current,
            _ => self.panel_offset,
        }
    }

    pub(crate) fn is_dragging_panel(&self) -> bool {
        matches!(self.panel_drag.get(), PanelDrag::Dragging { .. })
    }

    pub(crate) fn reset_panel_drag(&self) {
        self.panel_drag.reset();
        self.drag_live.reset();
    }
}
