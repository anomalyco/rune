//! Pure state machine and handle-geometry helpers for web touch text-selection handles.
//!
//! Tracks whether the active selection was started or manipulated via touch (so desktop mouse
//! selections never display touch grabbers), diffs handle poses synced to `bridge.js`, and
//! computes popup-menu anchor coordinates for reopening Copy / field menus after a handle release.

use crate::runtime::selection::touch_ui::{
    Handle, HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};

/// Visible touch-handle pose synced to `bridge.js` (`syncTouchHandles`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct WebTouchHandlesPose {
    pub(crate) visible: bool,
    pub(crate) start: HandleAnchor,
    pub(crate) end: HandleAnchor,
}

/// Host-side state coordinating web touch selection handles without disturbing desktop mouse
/// selections.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct WebTouchSelectionState {
    /// True once a touch interaction created or manipulated the current range selection.
    touch_owned: bool,
    /// Selection handle currently captured by a DOM pointer drag, if any.
    dragging: Option<Handle>,
    /// Last pose synced to `bridge.js`, used to avoid redundant DOM writes.
    sent: WebTouchHandlesPose,
}

impl WebTouchSelectionState {
    /// Marks the current selection as touch-owned (e.g. after a touch long-press committed).
    #[inline]
    pub(crate) fn note_touch_selection(&mut self) {
        self.touch_owned = true;
    }

    /// Clears touch-handle ownership on desktop mouse input so mouse-made selections never show
    /// touch grabbers.
    #[inline]
    pub(crate) fn on_mouse_input(&mut self) {
        self.touch_owned = false;
        self.dragging = None;
    }

    /// Records that DOM handle `handle` grabbed the selection.
    #[inline]
    pub(crate) fn on_handle_grab(&mut self, handle: Handle) {
        self.touch_owned = true;
        self.dragging = Some(handle);
    }

    /// Ends an active DOM handle drag, returning whether a handle was being dragged.
    #[inline]
    pub(crate) fn on_handle_release(&mut self) -> bool {
        self.dragging.take().is_some()
    }

    /// Whether a DOM touch handle drag is currently active.
    #[inline]
    pub(crate) fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    /// Whether the active selection was started or manipulated via touch.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(crate) fn is_touch_owned(&self) -> bool {
        self.touch_owned || self.dragging.is_some()
    }

    /// Whether [`Self::sync`] needs any selection snapshot or kind from `RuntimeCore`.
    #[inline]
    pub(crate) fn needs_snapshot(&self, touch_select_active: bool) -> bool {
        touch_select_active || self.touch_owned || self.dragging.is_some()
    }

    /// Fast path for [`Self::sync`] when [`Self::needs_snapshot`] is `false`.
    #[inline]
    pub(crate) fn sync_hidden(&mut self) -> Option<WebTouchHandlesPose> {
        debug_assert!(!self.touch_owned && self.dragging.is_none());
        self.commit_pose(WebTouchHandlesPose::default())
    }

    /// Equivalent to [`Self::sync`] when `hide_during_hold_drag` is `true`, needing only `kind`.
    pub(crate) fn sync_kind_hidden(
        &mut self,
        kind: Option<TouchSelectionKind>,
        touch_select_active: bool,
    ) -> Option<WebTouchHandlesPose> {
        let is_range = matches!(
            kind,
            Some(TouchSelectionKind::SelectableRange | TouchSelectionKind::FieldRange)
        );
        self.dragging = None;
        if !is_range {
            self.touch_owned = false;
        } else if touch_select_active {
            self.touch_owned = true;
        }
        self.commit_pose(WebTouchHandlesPose::default())
    }

    /// Clears touch-handle state on window blur or document hide, returning the hidden pose when
    /// handles were previously visible.
    pub(crate) fn on_hide_or_blur(&mut self) -> Option<WebTouchHandlesPose> {
        self.touch_owned = false;
        self.dragging = None;
        if self.sent.visible {
            self.sent = WebTouchHandlesPose::default();
            Some(self.sent)
        } else {
            None
        }
    }

    /// Computes the next handle pose for `snapshot`, returning `Some(pose)` only when the synced
    /// DOM state changed.
    pub(crate) fn sync(
        &mut self,
        snapshot: Option<TouchSelectionSnapshot>,
        touch_select_active: bool,
        hide_during_hold_drag: bool,
    ) -> Option<WebTouchHandlesPose> {
        let range = snapshot.and_then(|snap| {
            matches!(
                snap.kind,
                TouchSelectionKind::SelectableRange | TouchSelectionKind::FieldRange
            )
            .then_some(snap)
        });
        let Some(snap) = range else {
            self.touch_owned = false;
            self.dragging = None;
            return self.commit_pose(WebTouchHandlesPose::default());
        };
        if touch_select_active {
            self.touch_owned = true;
        }
        let next = if self.touch_owned && !hide_during_hold_drag {
            match snap.end {
                Some(end) if snap.start.visible || end.visible => WebTouchHandlesPose {
                    visible: true,
                    start: snap.start,
                    end,
                },
                _ => WebTouchHandlesPose::default(),
            }
        } else {
            WebTouchHandlesPose::default()
        };
        if let Some(active) = self.dragging {
            let active_visible = next.visible
                && match active {
                    Handle::Start => next.start.visible,
                    Handle::End => next.end.visible,
                    Handle::Caret => false,
                };
            if !active_visible {
                self.dragging = None;
            }
        }
        self.commit_pose(next)
    }

    fn commit_pose(&mut self, next: WebTouchHandlesPose) -> Option<WebTouchHandlesPose> {
        if next == self.sent {
            None
        } else {
            self.sent = next;
            Some(next)
        }
    }
}

/// Parses a `bridge.js` handle identifier (`"start"` / `"end"`) into a [`Handle`].
pub(crate) fn parse_handle(raw: &str) -> Option<Handle> {
    match raw {
        "start" => Some(Handle::Start),
        "end" => Some(Handle::End),
        _ => None,
    }
}

/// Computes the view-point anchor `(x, y)` for reopening a Copy / field pop-up menu beside the
/// visible selection after a touch selection handle release.
pub(crate) fn menu_anchor_view(snap: &TouchSelectionSnapshot, zoom: f32) -> (f32, f32) {
    let z = zoom.max(1e-4);
    let r = snap.content_rect;
    if r[2] > r[0] || r[3] > r[1] {
        return (((r[0] + r[2]) * 0.5) / z, r[1] / z);
    }
    if snap.start.visible {
        return (snap.start.x / z, snap.start.top / z);
    }
    if let Some(end) = snap.end
        && end.visible
    {
        return (end.x / z, end.top / z);
    }
    (0.0, 0.0)
}

#[cfg(test)]
#[path = "touch_selection_tests.rs"]
mod tests;
