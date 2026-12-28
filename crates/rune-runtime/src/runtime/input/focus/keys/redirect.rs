//! Same-frame focus moves to already-mounted elements when nothing else needs a commit.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct FocusHop {
    pub(super) reveal: bool,
    pub(super) may_redirect: bool,
}

impl RuntimeCore {
    /// Focuses `target` and, when `hop.reveal` is set, scrolls it into view unless it reveals its
    /// own caret or a focus callback redirects focus. When `hop.may_redirect` is set, a
    /// `Tx::live_only` focus callback that asks for an already-mounted, reachable, non-input
    /// element moves focus there immediately (at most one hop) instead of latching a commit solely
    /// to move focus.
    pub(super) fn focus_and_reveal_hop(
        &mut self,
        app: &mut dyn AppDriver,
        target: usize,
        ring: bool,
        link_entry: link_focus::LinkFocusEntry,
        hop: FocusHop,
        tx: &mut Tx,
    ) -> (bool, bool) {
        let path = self.tree.node(target).path.clone();
        let key = self.tree.node(target).key.clone();
        let reveal_caret = self.tree.node(target).input.as_ref().is_some_and(|i| i.reveal_caret_on_focus);
        let (changed, cb_changed, cb_tx) =
            self.set_focus_collecting_with_links(app, Some(path.to_string()), ring, true, link_entry);
        if let Some(mut cb_tx) = cb_tx {
            if hop.may_redirect
                && let Some(to) = self.mounted_focus_target(Some(target), &cb_tx)
                && let Some((_, _, asked_ring, ask)) = cb_tx.take_cold(|cold| &mut cold.focus_to)
            {
                self.note_immediate_explicit_focus();
                self.latch_requests(app, &mut cb_tx);
                self.schedule_tx_wakes(&mut cb_tx);
                merge(tx, cb_tx);
                let next_hop = FocusHop {
                    reveal: matches!(
                        ask,
                        crate::el::FocusAsk::FocusReveal | crate::el::FocusAsk::WhenShownReveal
                    ),
                    may_redirect: false,
                };
                let (hop_changed, hop_cb_changed) = self.focus_and_reveal_hop(
                    app,
                    to,
                    asked_ring,
                    link_focus::LinkFocusEntry::None,
                    next_hop,
                    tx,
                );
                return (changed || hop_changed, cb_changed || hop_cb_changed);
            }
            let cb_asked_focus = cb_tx.blur
                || cb_tx.cold().is_some_and(|c| {
                    c.focus_to.is_some()
                        || matches!(c.menu_return_focus, Some(crate::el::MenuReturnFocusOp::Restore))
                });
            let prev_req = self.kbd.focus_request.clone();
            self.latch_requests(app, &mut cb_tx);
            self.schedule_tx_wakes(&mut cb_tx);
            let redirected = (cb_asked_focus || self.kbd.focus_request != prev_req)
                && match &self.kbd.focus_request {
                    Some(focus_machine::FocusRequest::Blur | focus_machine::FocusRequest::StepIn { .. }) => true,
                    Some(focus_machine::FocusRequest::Focus(scope, to, _, ask)) => {
                        let out_of_scope = scope.as_deref().is_some_and(|s| {
                            s.is_empty()
                                || !self
                                    .tree
                                    .get_node(target)
                                    .and_then(|n| n.parent())
                                    .is_some_and(|p| super::super::focus_scope_matches(&self.tree.node(p).path, s, *ask))
                        });
                        out_of_scope || (to != &path && key.as_deref() != Some(to.as_str()))
                    }
                    None => false,
                };
            if hop.reveal && !reveal_caret && !redirected {
                let (tx_x, tx_y) = self.scroll_overrides_target_axes(tx, target);
                let (cb_x, cb_y) = self.scroll_overrides_target_axes(&cb_tx, target);
                if let Some(r) = crate::runtime::ScrollReveal::for_focus(None, path.to_string())
                    .without_axes(tx_x || cb_x, tx_y || cb_y)
                {
                    tx.cold_mut().scroll_to.push(r);
                }
            }
            merge(tx, cb_tx);
        } else if hop.reveal && !reveal_caret {
            let (skip_x, skip_y) = self.scroll_overrides_target_axes(tx, target);
            if let Some(r) = crate::runtime::ScrollReveal::for_focus(None, path.to_string())
                .without_axes(skip_x, skip_y)
            {
                tx.cold_mut().scroll_to.push(r);
            }
        }
        (changed, cb_changed)
    }

    /// Applies a `Tx::live_only` handler's programmatic focus request immediately when its target
    /// is already mounted and reachable and nothing else waits for a commit. Returns `true` when
    /// moving focus (or a resulting focus callback) dirtied the commit.
    #[cold]
    #[inline(never)]
    pub(crate) fn focus_mounted_ask(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        let Some(to) = self.mounted_focus_target(self.focused_index(), tx) else {
            return false;
        };
        let Some((_, _, ring, ask)) = tx.take_cold(|cold| &mut cold.focus_to) else {
            return false;
        };
        self.note_immediate_explicit_focus();
        let hop = FocusHop {
            reveal: matches!(
                ask,
                crate::el::FocusAsk::FocusReveal | crate::el::FocusAsk::WhenShownReveal
            ),
            may_redirect: true,
        };
        let (_, cb_changed) = self.focus_and_reveal_hop(
            app,
            to,
            ring,
            link_focus::LinkFocusEntry::None,
            hop,
            tx,
        );
        cb_changed || self.commit.dirty
    }

    #[inline]
    fn note_immediate_explicit_focus(&mut self) {
        self.kbd.pending_virtual_focus = None;
        self.kbd.pending_nav_key = false;
        self.kbd.set_focus_returned(false);
        self.kbd.focus_blurred = false;
    }

    /// Resolves `tx`'s programmatic focus ask against the current built tree when it can move
    /// immediately without a view rebuild. Leaves unmounted targets, text fields, inline links,
    /// focus-return/step asks, modal-blocked/inert/exiting nodes, and any frame with pending
    /// commit work on the normal commit path.
    fn mounted_focus_target(&self, current: Option<usize>, tx: &Tx) -> Option<usize> {
        let cold = tx.cold()?;
        let (scope, key, ring, ask) = cold.focus_to.as_ref()?;
        if !matches!(
            ask,
            crate::el::FocusAsk::Focus
                | crate::el::FocusAsk::FocusReveal
                | crate::el::FocusAsk::FocusPath
                | crate::el::FocusAsk::WhenShown
                | crate::el::FocusAsk::WhenShownReveal
        ) {
            return None;
        }
        if !self.tree.built
            || tx.blur
            || cold.menu_return_focus.is_some()
            || cold.keyboard_cues.is_some()
            || !cold.retained_invalidations.is_empty()
            || self.kbd.focus_request.is_some()
            || self.kbd.focus_owed.is_some()
            || self.kbd.pending_focus_step.is_some()
            || self.commit.dirty
            || self.commit.state_dirty
            || self.commit.relayout
            || self.commit.is_settling()
            || self.commit.retained.has_pending_live()
            || self.commit.panic.caught_in_frame()
            || self.focused_input().is_some()
        {
            return None;
        }
        let mut return_suppressed = false;
        let (path, link, ..) = self.resolve_asked_focus(
            self.tree.geom(&self.commit.layout),
            (scope.clone(), key.clone(), *ring, *ask),
            &mut return_suppressed,
        )?;
        if link.is_some() {
            return None;
        }
        let to = self.tree.index_of_path(&path)?;
        (current != Some(to) && self.tree.node(to).input.is_none() && self.can_focus(to))
            .then_some(to)
    }
}
