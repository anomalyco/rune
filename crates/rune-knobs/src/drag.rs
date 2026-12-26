//! Explicit drag state machine, live GPU offset handle, and window-margin clamping for the
//! floating [`crate::layer`] panel header.
#![cfg_attr(not(feature = "panel"), allow(dead_code))]

use std::sync::{Arc, Mutex, PoisonError};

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

/// Shared interior drag state and live `[dx, dy]` translation bound via [`rune::El::live_offset`]
/// onto `"knobs-panel"`, so active header drags move at display refresh rate on the GPU without
/// borrowing `&mut Knobs` through `lens(s)` on press, sub-slop moves, clicks, or drag moves.
pub(crate) struct DragInner {
    live: rune::Live<[f32; 2]>,
    state: Mutex<PanelDrag>,
}

impl Default for DragInner {
    fn default() -> Self {
        Self {
            live: rune::Live::new([0.0, 0.0]),
            state: Mutex::new(PanelDrag::Idle(None)),
        }
    }
}

impl DragInner {
    pub(crate) fn live(&self) -> &rune::Live<[f32; 2]> {
        &self.live
    }

    pub(crate) fn snap_live(&self, delta: [f32; 2]) {
        self.live.snap(sanitize_offset(delta));
    }

    pub(crate) fn state(&self) -> PanelDrag {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn step(&self, event: PanelDragEvent) -> PanelDragStep {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        step_panel_drag(&mut state, event)
    }

    pub(crate) fn reset(&self) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = PanelDrag::Idle(None);
        self.live.snap([0.0, 0.0]);
    }

    pub(crate) fn sync_layout(&self, clamped: [f32; 2], bounds: Option<Bounds>) {
        let clamped = sanitize_offset(clamped);
        let delta = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut *state {
                PanelDrag::Idle(_) => {
                    *state = PanelDrag::Idle(None);
                    [0.0, 0.0]
                }
                PanelDrag::Pending { anchor, .. } => {
                    *anchor = clamped;
                    [0.0, 0.0]
                }
                PanelDrag::Dragging { current, .. } => {
                    *current = clamp_to_bounds(*current, bounds);
                    delta_from_pin(*current, clamped)
                }
            }
        };
        self.live.snap(delta);
    }
}

/// [`Send`] + [`Sync`] owner of [`DragInner`] stored on [`Knobs`].
///
/// Cloning [`Knobs`] allocates a fresh independent handle, while [`PartialEq`] ignores transient
/// interior drag state so two [`Knobs`] values compare by their committed state.
#[derive(Default)]
pub(crate) struct DragState(Arc<DragInner>);

impl Clone for DragState {
    fn clone(&self) -> Self {
        Self(Arc::new(DragInner {
            live: rune::Live::new(self.0.live.get()),
            state: Mutex::new(self.0.state()),
        }))
    }
}

impl PartialEq for DragState {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for DragState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragState")
            .field("live", &self.0.live.get())
            .field("state", &self.0.state())
            .finish()
    }
}

impl DragState {
    pub(crate) fn handle(&self) -> Arc<DragInner> {
        Arc::clone(&self.0)
    }

    pub(crate) fn live(&self) -> &rune::Live<[f32; 2]> {
        self.0.live()
    }

    pub(crate) fn state(&self) -> PanelDrag {
        self.0.state()
    }

    pub(crate) fn reset(&self) {
        self.0.reset();
    }

    pub(crate) fn sync_layout(&self, clamped: [f32; 2], bounds: Option<Bounds>) {
        self.0.sync_layout(clamped, bounds);
    }
}

/// Explicit drag phase for the floating [`crate::layer`] panel header.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PanelDrag {
    /// Not dragging; holds only an uncommitted same-frame `stored` offset written by `Commit`
    /// until [`DragInner::sync_layout`] clears it on the next rendered frame.
    Idle(Option<[f32; 2]>),
    /// Pointer is held on the header handle within [`DRAG_SLOP`]; `anchor` is the clamped visible
    /// offset at press, and `before` is the prior stored offset preserved for clicks and cancels.
    Pending {
        anchor: [f32; 2],
        before: [f32; 2],
        uncommitted: bool,
    },
    /// Active header drag past [`DRAG_SLOP`]; `current` is the clamped offset at the pointer while
    /// `panel_offset` remains pinned at layout `pin` and `live` translates by `current - pin`.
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

/// Events driving [`PanelDrag`].
pub(crate) enum PanelDragEvent {
    Down {
        fallback_clamped: [f32; 2],
        fallback_before: [f32; 2],
        bounds: Option<Bounds>,
        menu_open: bool,
    },
    Move {
        dx: f32,
        dy: f32,
        pin: [f32; 2],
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
    /// Update `live` (when `Some`) and call `tx.live_only()` without invoking `lens(s)`.
    LiveOnly { live_delta: Option<[f32; 2]> },
    /// Drag crossed [`DRAG_SLOP`] (or `Down` needed to dismiss an open menu): snap `live` to
    /// `live_delta`, call `lens(s)` once to dismiss any open menu, and rebuild with `tx.instant()`
    /// so `Cursor::Grabbing` mounts while all subsequent `Move`s stay `LiveOnly`.
    Promote { live_delta: [f32; 2] },
    /// Drag finished or cancelled: snap `live` to `[0.0, 0.0]`, call `lens(s)` once to commit
    /// `commit_offset` into `panel_offset`, and snap layout with `tx.instant()`.
    Commit { commit_offset: [f32; 2] },
}

fn clean_f32(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

pub(crate) fn sanitize_offset(offset: [f32; 2]) -> [f32; 2] {
    [clean_f32(offset[0]), clean_f32(offset[1])]
}

pub(crate) fn clamp_to_bounds(offset: [f32; 2], bounds: Option<Bounds>) -> [f32; 2] {
    match bounds {
        Some((layer, panel)) => clamp_panel_offset(offset, layer, panel),
        None => sanitize_offset(offset),
    }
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
    let x = if default_x >= MARGIN {
        (default_x + dx).clamp(MARGIN, default_x)
    } else {
        (lw - pw).max(0.0) * 0.5
    };
    let default_y = MARGIN;
    let max_y = lh - MARGIN - ph;
    let y = if max_y >= MARGIN {
        (default_y + dy).clamp(MARGIN, max_y)
    } else {
        (lh - HEADER_STRIP_H).clamp(0.0, MARGIN)
    };
    sanitize_offset([x - default_x, y - default_y])
}

fn moved_offset(anchor: [f32; 2], dx: f32, dy: f32, bounds: Option<Bounds>) -> [f32; 2] {
    clamp_to_bounds([anchor[0] + dx, anchor[1] + dy], bounds)
}

fn delta_from_pin(current: [f32; 2], pin: [f32; 2]) -> [f32; 2] {
    let pin = sanitize_offset(pin);
    sanitize_offset([current[0] - pin[0], current[1] - pin[1]])
}

pub(crate) fn step_panel_drag(state: &mut PanelDrag, event: PanelDragEvent) -> PanelDragStep {
    match event {
        PanelDragEvent::Down {
            fallback_clamped,
            fallback_before,
            bounds,
            menu_open,
        } => {
            let (anchor, before, uncommitted, was_dragging) = match *state {
                PanelDrag::Idle(Some(stored)) => (
                    clamp_to_bounds(stored, bounds),
                    sanitize_offset(stored),
                    true,
                    false,
                ),
                PanelDrag::Idle(None) => (
                    sanitize_offset(fallback_clamped),
                    sanitize_offset(fallback_before),
                    false,
                    false,
                ),
                PanelDrag::Pending {
                    anchor,
                    before,
                    uncommitted,
                } => (anchor, before, uncommitted, false),
                PanelDrag::Dragging { before, .. } => {
                    (sanitize_offset(fallback_clamped), before, false, true)
                }
            };
            *state = PanelDrag::Pending {
                anchor,
                before,
                uncommitted,
            };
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
        PanelDragEvent::Move {
            dx,
            dy,
            pin,
            bounds,
        } => {
            if !dx.is_finite() || !dy.is_finite() {
                return PanelDragStep::LiveOnly { live_delta: None };
            }
            match *state {
                PanelDrag::Idle(_) => PanelDragStep::LiveOnly { live_delta: None },
                PanelDrag::Pending { anchor, before, .. } => {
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
                        live_delta: delta_from_pin(current, pin),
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
                        live_delta: Some(delta_from_pin(current, pin)),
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
            PanelDrag::Pending {
                before,
                uncommitted,
                ..
            } => {
                *state = PanelDrag::Idle(uncommitted.then_some(before));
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
                *state = PanelDrag::Idle(Some(commit_offset));
                PanelDragStep::Commit { commit_offset }
            }
        },
    }
}

impl Knobs {
    pub(crate) fn current_panel_offset(&self) -> [f32; 2] {
        match self.panel_drag.state() {
            PanelDrag::Dragging { current, .. } => current,
            _ => self.panel_offset,
        }
    }

    pub(crate) fn is_dragging_panel(&self) -> bool {
        matches!(self.panel_drag.state(), PanelDrag::Dragging { .. })
    }

    pub(crate) fn reset_panel_drag(&self) {
        self.panel_drag.reset();
    }
}