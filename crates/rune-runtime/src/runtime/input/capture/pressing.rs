//! Pressing-observer lifecycle, pending-transition counters, and opt-in bounds-tracking state on
//! [`PointerState`], kept off [`PressingObserver`] / [`PressingGone`] so those types remain
//! struct-literal compatible.

use super::{PointerState, PressingGone};
use crate::runtime::types::NodePath;

impl PointerState {
    #[inline]
    #[doc(hidden)]
    pub fn next_pressing_id(&mut self) -> u64 {
        self.next_pressing_id = self.next_pressing_id.wrapping_add(1);
        self.next_pressing_id
    }

    #[inline]
    #[doc(hidden)]
    pub fn push_pressing_gone(&mut self, gone: PressingGone) {
        self.pressing_gone.push(gone);
    }

    #[inline]
    #[doc(hidden)]
    pub fn has_pressing_gone(&self, id: u64) -> bool {
        self.pressing_gone.iter().any(|g| g.id == id)
    }

    #[inline]
    #[doc(hidden)]
    pub fn peek_pressing_gone_mut(&mut self, id: u64) -> Option<&mut PressingGone> {
        self.pressing_gone.iter_mut().find(|g| g.id == id)
    }

    #[inline]
    #[doc(hidden)]
    pub fn take_pressing_gone(&mut self, id: u64) -> Option<PressingGone> {
        self.pressing_gone
            .iter()
            .position(|g| g.id == id)
            .map(|i| self.pressing_gone.remove(i))
    }

    #[inline]
    #[doc(hidden)]
    pub fn take_all_pressing_gone(&mut self) -> Vec<PressingGone> {
        self.pressing_pending.clear();
        std::mem::take(&mut self.pressing_gone)
    }

    /// Current path for queued `PressingChange` `id` (following any `rebind_press_path` shift).
    #[inline]
    #[doc(hidden)]
    pub fn pressing_path_for(&self, id: u64) -> Option<&str> {
        if let Some(obs) = self.pressing_observer.as_deref()
            && obs.id == id
        {
            return Some(obs.path.as_str());
        }
        self.pressing_gone
            .iter()
            .find(|g| g.id == id)
            .map(|g| g.path.as_str())
    }

    /// Marks `id` as having delivered `true` to its `on_pressing_change` handler.
    #[inline]
    #[doc(hidden)]
    pub fn mark_pressing_delivered(&mut self, id: u64) {
        if let Some(obs) = self.pressing_observer.as_deref_mut()
            && obs.id == id
        {
            obs.delivered = true;
            return;
        }
        if let Some(g) = self.pressing_gone.iter_mut().find(|g| g.id == id) {
            g.delivered = true;
        }
    }

    /// Drops observer state for `id` when its queued `true` transition could not be delivered.
    #[inline]
    #[doc(hidden)]
    pub fn discard_pressing_id(&mut self, id: u64) {
        if self
            .pressing_observer
            .as_deref()
            .is_some_and(|o| o.id == id)
        {
            self.pressing_observer = None;
        }
        if self.pressing_bounds.is_some_and(|(bid, _)| bid == id) {
            self.pressing_bounds = None;
        }
        self.pressing_pending.retain(|(pid, _)| *pid != id);
        if let Some(i) = self.pressing_gone.iter().position(|g| g.id == id) {
            self.pressing_gone.remove(i);
        }
    }

    /// Records bounds-tracking state `(id, inside)` for an active `El::pressing_tracks_bounds` observer.
    #[inline]
    #[doc(hidden)]
    pub fn set_pressing_bounds(&mut self, id: u64, inside: bool) {
        self.pressing_bounds = Some((id, inside));
    }

    /// Clears bounds-tracking state when observer `id` ends.
    #[inline]
    #[doc(hidden)]
    pub fn clear_pressing_bounds(&mut self, id: u64) {
        if self.pressing_bounds.is_some_and(|(bid, _)| bid == id) {
            self.pressing_bounds = None;
        }
    }

    /// Updates the active bounds-tracking observer's `inside` flag and returns `(id, path)` when it changed.
    #[inline]
    #[doc(hidden)]
    pub fn update_pressing_bounds(&mut self, inside: bool) -> Option<(u64, NodePath)> {
        let obs = self.pressing_observer.as_deref()?;
        let (bid, prev) = self.pressing_bounds?;
        if bid != obs.id || prev == inside {
            return None;
        }
        self.pressing_bounds = Some((bid, inside));
        Some((obs.id, obs.path.clone()))
    }

    /// Marks the active bounds-tracking observer `id` as no longer delivered on a drag-out `false`
    /// transition and returns `(path, fallback_handler)` if it had previously delivered `true`.
    #[inline]
    #[doc(hidden)]
    pub fn take_active_pressing_drag_out(
        &mut self,
        id: u64,
    ) -> Option<(NodePath, crate::el::WindowFocusFn)> {
        if !self.pressing_bounds.is_some_and(|(bid, _)| bid == id) {
            return None;
        }
        let obs = self
            .pressing_observer
            .as_deref_mut()
            .filter(|o| o.id == id && o.delivered)?;
        obs.delivered = false;
        Some((obs.path.clone(), obs.handler.clone()))
    }

    /// Increments the queued `Action::PressingChange` count for observer `id`.
    #[inline]
    #[doc(hidden)]
    pub fn note_pressing_queued(&mut self, id: u64) {
        if let Some((_, count)) = self.pressing_pending.iter_mut().find(|(pid, _)| *pid == id) {
            *count = count.saturating_add(1);
        } else {
            self.pressing_pending.push((id, 1));
        }
    }

    /// Decrements the queued `Action::PressingChange` count for observer `id` and returns how many
    /// transitions remain queued for `id` afterward.
    #[inline]
    #[doc(hidden)]
    pub fn consume_pressing_queued(&mut self, id: u64) -> u32 {
        let Some(pos) = self.pressing_pending.iter().position(|(pid, _)| *pid == id) else {
            return 0;
        };
        let next = self.pressing_pending[pos].1.saturating_sub(1);
        if next == 0 {
            self.pressing_pending.swap_remove(pos);
        } else {
            self.pressing_pending[pos].1 = next;
        }
        next
    }

    /// Clears all queued `Action::PressingChange` counts when the frame action queue is flushed.
    #[inline]
    #[doc(hidden)]
    pub fn clear_pressing_pending(&mut self) {
        self.pressing_pending.clear();
    }
}
