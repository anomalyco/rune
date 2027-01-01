//! Focus-retention checks for `sync_requested_focus`, including live-model verification when a
//! reused `region` or `memo` still holds a pre-focus `InputSpec` snapshot.

use super::*;

impl RuntimeCore {
    /// A reused `region` or `memo` (either after `discard_measured` rolls back a tentative pass in
    /// `settle_reads_and_focus`, or when a cached `Built` root is re-flattened on a later commit)
    /// can leave the currently focused node's `InputSpec` snapshot at `edit.focused == false` even
    /// though the app's live `TextEdit` is still focused.
    ///
    /// Returns the focused slot only when it is still present, focusable, visible, enabled, and its
    /// live `TextEdit` reports `focused == true`. Fields whose snapshot already says `true` are
    /// skipped so a `Tracked<TextEdit>` is never mutably borrowed on unrelated commits.
    #[cold]
    #[inline(never)]
    pub(super) fn focused_input_live_slot(&self, app: &mut dyn AppDriver) -> Option<usize> {
        let p = self.kbd.focus.path()?;
        let mut candidate: Option<(usize, crate::el::EditFn)> = None;
        let _ = any_present_node_at_path(&self.tree, p, |j, n| {
            let Some(inp) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()) else {
                return false;
            };
            if inp.edit.focused {
                return false;
            }
            let Some(access) = inp.access.as_ref() else {
                return false;
            };
            if !self.locally_focusable(n)
                || n.inert()
                || !node_visible_tree(&self.tree, j)
                || ancestor_disabled_tree(&self.tree, j)
            {
                return false;
            }
            if candidate.is_none() {
                candidate = Some((j, access.clone()));
            }
            true
        });
        let (slot, access) = candidate?;
        access(app.states()).is_some_and(|edit| edit.focused).then_some(slot)
    }

    #[inline(never)]
    pub(super) fn is_input_focused(&self, p: &str, live_focused_slot: Option<usize>) -> bool {
        any_present_node_at_path(&self.tree, p, |j, n| {
            self.locally_focusable(n)
                && n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref())
                    .is_some_and(|i| i.access.is_none() || i.edit.focused || live_focused_slot == Some(j))
                && !n.inert() && !ancestor_disabled_tree(&self.tree, j)
        }) || self.commit.virtual_inputs.get(p).is_some_and(|i| i.edit.focused)
    }

    #[inline(never)]
    pub(super) fn can_keep_focus_path(
        &self,
        new_geom: types::NodeGeom<'_>,
        p: &str,
        live_focused_slot: Option<usize>,
    ) -> bool {
        any_present_node_at_path(&self.tree, p, |j, n| {
            (self.locally_focusable(n)
                || (!n.focus.disabled && !n.hidden()
                    && n.handlers.get().is_some_and(|h| h.modal.is_some())
                    && self.kbd.modal_holds(p)))
                && n.input.as_ref().is_none_or(|inp| {
                    inp.access.is_none() || inp.edit.focused || live_focused_slot == Some(j)
                })
                && (node_sized_tree(&self.tree, new_geom, j) || n.input.is_some())
                && node_visible_tree(&self.tree, j) && !ancestor_disabled_tree(&self.tree, j)
        }) || self.commit.virtual_inputs.get(p).is_some_and(|i| i.edit.focused)
            || self.virtual_focus_can_keep_in(new_geom, p)
    }
}
