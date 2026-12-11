//! Android API 30+ `WindowInsetsAnimation.Callback` IME inset animation state machine.
//!
//! On Android API 30+ under `SOFT_INPUT_ADJUST_NOTHING`, `OnApplyWindowInsetsListener` delivers
//! the final end-state `WindowInsets.Type.ime()` inset as soon as the keyboard begins sliding
//! in or out. Applying that inset immediately snaps content to its final position while the
//! keyboard is still moving.
//!
//! Tracking `onPrepare`, `onStart`, per-frame `onProgress`, and `onEnd` here keeps `safe_area`
//! responsive while suppressing the initial IME jump, forwarding smooth per-frame logical dp
//! updates during `onProgress`, and reconciling the final settled inset on `onEnd` (including
//! overlapping show-to-hide reversals and cancelled animations).
//!
//! Only `onStart` increments `active_count` because Android API 30 delivers no `onEnd` callback
//! when an animation is cancelled between `onPrepare` and `onStart`. `onPrepare` sets a
//! one-shot `prepared` flag that defers at most one end-state `Event::InsetsChanged` before
//! `onStart` (and is cleared on `Start`, `Progress`, `CancelPrepare`, or after deferring that
//! single `InsetsChanged`), so a pre-start cancellation can never leak `active_count > 0` or
//! permanently suppress subsequent settled insets.

use crate::machine::Effects;

use super::{Effect, State, px_to_dp, sanitize_scale};

/// Lifecycle events forwarded from Android API 30+ `WindowInsetsAnimation.Callback` for
/// animations whose `typeMask` includes `WindowInsets.Type.ime()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ImeAnimationEvent {
    /// `onPrepare` for an IME inset animation.
    ///
    /// Arms a one-shot `prepared` flag so the end-state `Event::InsetsChanged` dispatched between
    /// `onPrepare` and `onStart` is deferred without incrementing `active_count`.
    Prepare,
    /// Clears a pending `Prepare` when `onStart` never arrives (for example, an Android API 30
    /// animation cancelled between `onPrepare` and `onStart`, which delivers no `onEnd`).
    ///
    /// Reconciles any deferred `pending_settled_keyboard` when no active animation remains.
    CancelPrepare,
    /// `onStart` for an IME inset animation (paired with a guaranteed `onEnd`).
    ///
    /// Suppresses immediate keyboard-inset jumps from subsequent `Event::InsetsChanged`
    /// dispatches until every active IME animation finishes.
    Start,
    /// Per-frame `onProgress` sample with the interpolated IME bottom overlap in physical pixels.
    Progress {
        keyboard_px: i32,
        scale: f32,
    },
    /// `onEnd` for an active IME inset animation previously tracked from `onStart`.
    ///
    /// When the last active IME animation completes, reconciles `State::keyboard_inset` against
    /// `settled_keyboard_px` (if provided) or the latest deferred `Event::InsetsChanged` target
    /// so interrupted or cancelled animations never stick at an intermediate height.
    End {
        settled_keyboard_px: Option<i32>,
        scale: f32,
    },
}

/// Active IME inset animation tracking embedded in [`State`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ImeInsetAnimation {
    prepared: bool,
    active_count: u32,
    pending_settled_keyboard: Option<f32>,
}

impl ImeInsetAnimation {
    /// Returns whether at least one started IME `WindowInsetsAnimation` is currently in flight.
    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        self.active_count > 0
    }

    /// Returns whether `onPrepare` is awaiting a matching `onStart` or `InsetsChanged`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_prepared(&self) -> bool {
        self.prepared
    }

    /// Clears all in-flight animation tracking (used on config-change detach and destroy so a
    /// recreated `RuneView` never inherits a stuck animation count from a torn-down view).
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.prepared = false;
        self.active_count = 0;
        self.pending_settled_keyboard = None;
    }
}

/// Applies an `OnApplyWindowInsetsListener` update (`Event::InsetsChanged`).
///
/// System-bar and cutout safe-area insets always update immediately. While an IME
/// `WindowInsetsAnimation` is active (or once while `prepared` between `onPrepare` and `onStart`),
/// the keyboard inset is recorded as the pending settled target instead of snapping
/// `state.keyboard_inset` to the end state up front.
///
/// Returns `true` when at least one visible inset changed and a frame should be scheduled.
pub(super) fn apply_window_insets(
    state: &mut State,
    safe_area_px: [i32; 4],
    keyboard_px: i32,
    scale: f32,
    effects: &mut Effects<Effect>,
) -> bool {
    let scale = sanitize_scale(scale);
    let safe = safe_area_px.map(|px| px_to_dp(px, scale));
    let kb = px_to_dp(keyboard_px, scale);
    let mut changed = false;
    if safe != state.safe_area {
        state.safe_area = safe;
        effects.push(Effect::SetSafeArea(safe));
        changed = true;
    }
    if state.ime_inset_anim.is_active() {
        state.ime_inset_anim.pending_settled_keyboard = Some(kb);
    } else if state.ime_inset_anim.prepared {
        state.ime_inset_anim.prepared = false;
        state.ime_inset_anim.pending_settled_keyboard = Some(kb);
    } else {
        state.ime_inset_anim.pending_settled_keyboard = None;
        if kb != state.keyboard_inset {
            state.keyboard_inset = kb;
            effects.push(Effect::SetKeyboardInset(kb));
            changed = true;
        }
    }
    changed
}

fn apply_settled_keyboard(
    state: &mut State,
    settled: f32,
    effects: &mut Effects<Effect>,
) -> bool {
    if settled != state.keyboard_inset {
        state.keyboard_inset = settled;
        effects.push(Effect::SetKeyboardInset(settled));
        true
    } else {
        false
    }
}

/// Advances IME inset animation state for one [`ImeAnimationEvent`].
///
/// Returns `true` when `state.keyboard_inset` changed and a frame should be scheduled.
pub(super) fn step_ime_animation(
    state: &mut State,
    event: ImeAnimationEvent,
    effects: &mut Effects<Effect>,
) -> bool {
    match event {
        ImeAnimationEvent::Prepare => {
            state.ime_inset_anim.prepared = true;
            false
        }
        ImeAnimationEvent::CancelPrepare => {
            state.ime_inset_anim.prepared = false;
            if state.ime_inset_anim.is_active() {
                return false;
            }
            let Some(settled) = state.ime_inset_anim.pending_settled_keyboard.take() else {
                return false;
            };
            apply_settled_keyboard(state, settled, effects)
        }
        ImeAnimationEvent::Start => {
            state.ime_inset_anim.prepared = false;
            state.ime_inset_anim.active_count =
                state.ime_inset_anim.active_count.saturating_add(1);
            false
        }
        ImeAnimationEvent::Progress { keyboard_px, scale } => {
            state.ime_inset_anim.prepared = false;
            let scale = sanitize_scale(scale);
            let kb = px_to_dp(keyboard_px, scale);
            apply_settled_keyboard(state, kb, effects)
        }
        ImeAnimationEvent::End { settled_keyboard_px, scale } => {
            state.ime_inset_anim.active_count =
                state.ime_inset_anim.active_count.saturating_sub(1);
            let explicit_settled =
                settled_keyboard_px.map(|px| px_to_dp(px, sanitize_scale(scale)));
            if state.ime_inset_anim.is_active() || state.ime_inset_anim.prepared {
                if let Some(kb) = explicit_settled {
                    state.ime_inset_anim.pending_settled_keyboard = Some(kb);
                }
                return false;
            }
            let pending = state.ime_inset_anim.pending_settled_keyboard.take();
            let Some(settled) = explicit_settled.or(pending) else {
                return false;
            };
            apply_settled_keyboard(state, settled, effects)
        }
    }
}
