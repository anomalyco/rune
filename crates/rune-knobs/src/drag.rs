//! Explicit drag state machine and window-margin clamping for the floating [`crate::layer`] panel
//! header.
#![cfg_attr(not(feature = "panel"), allow(dead_code))]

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

/// Explicit drag phase for the floating [`crate::layer`] panel header.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PanelDrag {
    #[default]
    Idle,
    /// Pointer is held on the header handle within [`DRAG_SLOP`]; `anchor` is the clamped visible
    /// offset at press, and `before` is the prior stored offset preserved for clicks and cancels.
    Pending {
        anchor: [f32; 2],
        before: [f32; 2],
    },
    /// Active header drag past [`DRAG_SLOP`].
    Dragging {
        anchor: [f32; 2],
        before: [f32; 2],
    },
}

/// Events driving [`PanelDrag`].
pub(crate) enum PanelDragEvent {
    Down { clamped: [f32; 2] },
    Move { dx: f32, dy: f32, bounds: Option<Bounds> },
    Up { cancelled: bool },
}

/// Commit policy requested by a [`PanelDrag`] transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelDragOutcome {
    /// No view-visible state changed; caller may call `tx.live_only()`.
    Unchanged,
    /// Non-position view state changed (cursor, `kbd`, or menu dismissal); rebuild without forcing
    /// `tx.instant()` so a same-frame `on_double_press` keeps its spring.
    Changed,
    /// `panel_offset` moved or restored `before` on cancel; snap layout with `tx.instant()`.
    Moved,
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

impl Knobs {
    pub(crate) fn is_dragging_panel(&self) -> bool {
        matches!(self.panel_drag, PanelDrag::Dragging { .. })
    }

    pub(crate) fn step_panel_drag(&mut self, event: PanelDragEvent) -> PanelDragOutcome {
        match event {
            PanelDragEvent::Down { clamped } => {
                let anchor = sanitize_offset(clamped);
                let before = sanitize_offset(self.panel_offset);
                let was_dragging = self.is_dragging_panel();
                let closed_menu = self.menu_open();
                if closed_menu {
                    self.close_menu();
                }
                let gained_kbd = !self.kbd;
                self.kbd = true;
                self.panel_drag = PanelDrag::Pending { anchor, before };
                if was_dragging || closed_menu || gained_kbd {
                    PanelDragOutcome::Changed
                } else {
                    PanelDragOutcome::Unchanged
                }
            }
            PanelDragEvent::Move { dx, dy, bounds } => {
                if !dx.is_finite() || !dy.is_finite() {
                    return PanelDragOutcome::Unchanged;
                }
                match self.panel_drag {
                    PanelDrag::Idle => PanelDragOutcome::Unchanged,
                    PanelDrag::Pending { anchor, before } => {
                        if dx.hypot(dy) <= DRAG_SLOP {
                            return PanelDragOutcome::Unchanged;
                        }
                        self.panel_drag = PanelDrag::Dragging { anchor, before };
                        let next = moved_offset(anchor, dx, dy, bounds);
                        if next != self.panel_offset {
                            self.panel_offset = next;
                            PanelDragOutcome::Moved
                        } else {
                            PanelDragOutcome::Changed
                        }
                    }
                    PanelDrag::Dragging { anchor, .. } => {
                        let next = moved_offset(anchor, dx, dy, bounds);
                        if next == self.panel_offset {
                            PanelDragOutcome::Unchanged
                        } else {
                            self.panel_offset = next;
                            PanelDragOutcome::Moved
                        }
                    }
                }
            }
            PanelDragEvent::Up { cancelled } => match std::mem::take(&mut self.panel_drag) {
                PanelDrag::Idle | PanelDrag::Pending { .. } => PanelDragOutcome::Unchanged,
                PanelDrag::Dragging { before, .. } => {
                    if cancelled && self.panel_offset != before {
                        self.panel_offset = before;
                        PanelDragOutcome::Moved
                    } else {
                        PanelDragOutcome::Changed
                    }
                }
            },
        }
    }
}
