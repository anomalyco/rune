//! Automatic double-space period substitution state (`TextSubstitutions::smart_period`).
//!
//! Tracks the most recent single non-repeat Space typed into a focused field using
//! [`RuntimeCore::input_clock`] (`f64` seconds) so headless tests stay deterministic and
//! `wasm32` builds avoid `std::time::Instant`.
use super::*;

/// Maximum interval (seconds) between two consecutive Space presses that triggers `". "`.
pub(crate) const DOUBLE_SPACE_PERIOD_WINDOW_SECS: f64 = 1.0;

/// Armed first-space snapshot awaiting a quick second Space in the same unchanged field.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct PendingPeriodSpace {
    model_id: u64,
    caret: usize,
    content_rev: u64,
    at: f64,
}

impl PendingPeriodSpace {
    #[inline]
    fn same_entry(self, other: Self) -> bool {
        self.model_id == other.model_id
            && self.caret == other.caret
            && self.content_rev == other.content_rev
            && self.at.to_bits() == other.at.to_bits()
    }
}

/// Whether `ev` is a non-repeat single ASCII Space press without command/control/alt/logo or
/// extended modifiers (Shift is allowed).
#[inline]
pub(crate) fn is_plain_space_key(ev: &KeyEvent, repeat: bool, ext_mod: bool) -> bool {
    !repeat
        && !ext_mod
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && !ev.mods.alt
        && !ev.mods.logo
        && matches!(&ev.key, crate::edit::Key::Text(s) if s == " ")
}

/// Applies `ev` to `edit` and updates `pending` for double-space period substitution inside the
/// caller's `with_focused` closure so `on_input_change` fires once with the final text.
pub(crate) fn apply_focused_key_with_smart_period(
    edit: &mut crate::edit::TextEdit,
    ev: &KeyEvent,
    flow: Option<crate::text::EditFlowRef<'_>>,
    key_platform: crate::KeyPlatform,
    read_only: bool,
    plain_space: bool,
    now: f64,
    pending: &mut Option<PendingPeriodSpace>,
) -> crate::edit::EditOutcome {
    let armed = pending.take();
    if read_only {
        return edit.key_in_read_only_on(ev, flow, key_platform);
    }
    let eligible = plain_space
        && !edit.is_secure()
        && edit.substitutions().smart_period
        && edit.preedit().is_none()
        && edit.anchor == edit.focus
        && !edit.has_extra_carets();
    let before_model = edit.model_id();
    let before_focus = edit.focus;
    let before_rev = edit.content_revision();

    let out = edit.key_in_on(ev, flow, key_platform);
    if !eligible {
        return out;
    }

    let after_rev = edit.content_revision();
    let inserted_single_space = after_rev != before_rev
        && edit.anchor == edit.focus
        && edit.focus == before_focus.saturating_add(1)
        && edit.text.as_bytes().get(before_focus) == Some(&b' ');
    if !inserted_single_space {
        return out;
    }

    if let Some(prev) = armed
        && prev.model_id == before_model
        && prev.caret == before_focus
        && prev.content_rev == before_rev
        && now >= prev.at
        && now - prev.at <= DOUBLE_SPACE_PERIOD_WINDOW_SECS
        && edit.try_substitute_double_space_period(before_focus, edit.focus)
    {
        return out;
    }

    if now.is_finite() && edit.can_arm_double_space_period(before_focus) {
        *pending = Some(PendingPeriodSpace {
            model_id: before_model,
            caret: edit.focus,
            content_rev: after_rev,
            at: now,
        });
    }
    out
}

/// Clears any armed double-space state that was not consumed or replaced while routing a key
/// (such as when `El::on_input_key`, a keymap, focus traversal, or a non-space key returned
/// before [`RuntimeCore::dispatch_focused_key_with_period`]).
#[inline]
pub(super) fn clear_if_unconsumed(
    slot: &mut Option<PendingPeriodSpace>,
    before: Option<PendingPeriodSpace>,
) {
    if let (Some(cur), Some(prev)) = (*slot, before)
        && cur.same_entry(prev)
    {
        *slot = None;
    }
}

impl RuntimeCore {
    pub(super) fn dispatch_focused_key_with_period(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        read_only: bool,
        key_platform: crate::KeyPlatform,
        ext_mod: bool,
        cause: crate::InputCause,
        one: &mut Tx,
    ) -> bool {
        let layout = self.focused_layout();
        let mut pending = self.edit.pending_period_space.take();
        let now = self.input_clock();
        let plain_space =
            cause == crate::InputCause::Typed && is_plain_space_key(ev, one.key_repeat, ext_mod);
        let handled = self.with_focused(
            app,
            cause,
            |e| {
                let view = layout.as_ref().map(TextLayout::view);
                let flow = view.as_ref().map(|f| crate::text::EditFlowRef(f));
                apply_focused_key_with_smart_period(
                    e,
                    ev,
                    flow,
                    key_platform,
                    read_only,
                    plain_space,
                    now,
                    &mut pending,
                )
            },
            one,
        );
        self.edit.pending_period_space = if handled { pending } else { None };
        handled
    }
}
