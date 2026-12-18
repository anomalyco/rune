//! RAII lifecycle for deferred-fingerprint coalesced text-edit bursts in `drain.rs`.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use super::*;

/// RAII handle for an active deferred-fingerprint text-edit burst; cancels on drop if not finished.
pub(crate) struct ActiveTextBurst {
    #[cfg(feature = "text-edit")]
    token: Option<std::num::NonZeroU64>,
    #[cfg(feature = "text-edit")]
    access: crate::el::EditFn,
}

impl ActiveTextBurst {
    #[inline]
    pub(crate) fn finish(mut self, app: &mut dyn AppDriver) {
        #[cfg(feature = "text-edit")]
        if let Some(token) = self.token.take() {
            if let Some(edit) = (self.access)(app.states()) {
                edit.finish_edit_burst(token);
            }
            crate::edit::TextEdit::cancel_edit_burst(token);
        }
        #[cfg(not(feature = "text-edit"))]
        let _ = app;
    }
}

#[cfg(feature = "text-edit")]
impl Drop for ActiveTextBurst {
    #[inline]
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            crate::edit::TextEdit::cancel_edit_burst(token);
        }
    }
}

#[cfg(feature = "text-edit")]
fn has_upcoming_text_edit(
    pending: &VecDeque<queue::Queued>,
    default_ext: crate::KeyModifierState,
    token: DeferredTextEdit,
) -> bool {
    for q in pending {
        let ext = q
            .mods_snapshot
            .map_or(default_ext, |s| s.key_modifier_state);
        let kind = classify_text_action(&q.action, ext.hyper() || ext.xkb_meta());
        if matches!(kind, TextActionKind::KeyUp | TextActionKind::PhysicalKeyUp)
            && token.allows(kind)
        {
            continue;
        }
        return matches!(
            kind,
            TextActionKind::TextKey | TextActionKind::PhysicalTextKey | TextActionKind::ImeCommit
        ) && token.allows(kind);
    }
    false
}

impl RuntimeCore {
    #[cfg(feature = "text-edit")]
    pub(crate) fn try_begin_text_edit_burst(
        &self,
        app: &mut dyn AppDriver,
        kind: TextActionKind,
        default_ext: crate::KeyModifierState,
        pending: &VecDeque<queue::Queued>,
    ) -> Option<ActiveTextBurst> {
        let token = self.deferred_text_edit_token(app)?;
        if !token.allows(kind) || !has_upcoming_text_edit(pending, default_ext, token) {
            return None;
        }
        let input = self.focused_input()?;
        if input.change.is_some()
            || input.selection_change.is_some()
            || input.edit.is_secure()
            || input.edit.is_composing()
        {
            return None;
        }
        let access = input.access.clone()?;
        let burst_token = access(app.states())?.begin_edit_burst()?;
        Some(ActiveTextBurst {
            token: Some(burst_token),
            access,
        })
    }

    #[cfg(not(feature = "text-edit"))]
    pub(crate) fn try_begin_text_edit_burst(
        &self,
        _app: &mut dyn AppDriver,
        _kind: TextActionKind,
        _default_ext: crate::KeyModifierState,
        _pending: &VecDeque<queue::Queued>,
    ) -> Option<ActiveTextBurst> {
        None
    }
}
