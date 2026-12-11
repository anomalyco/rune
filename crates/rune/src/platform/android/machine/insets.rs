//! Android API 30+ `WindowInsetsAnimation.Callback` IME inset animation state machine.
//!
//! On Android API 30+ under `SOFT_INPUT_ADJUST_NOTHING`, `OnApplyWindowInsetsListener` delivers
//! the final end-state `WindowInsets.Type.ime()` inset as soon as the keyboard begins sliding
//! in or out. Applying that inset immediately snaps content to its final position while the
//! keyboard is still moving.
//!
//! Tracking `onPrepare`/`onStart`, per-frame `onProgress`, and `onEnd` here keeps `safe_area`
//! responsive while suppressing the initial IME jump, forwarding smooth per-frame logical dp
//! updates during `onProgress`, and reconciling the final settled inset on `onEnd` (including
//! overlapping show-to-hide reversals and cancelled animations).

use crate::machine::Effects;

use super::{Effect, State, px_to_dp, sanitize_scale};

/// Lifecycle events forwarded from Android API 30+ `WindowInsetsAnimation.Callback` for
/// animations whose `typeMask` includes `WindowInsets.Type.ime()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ImeAnimationEvent {
    /// `onPrepare` or `onStart` for an IME inset animation.
    ///
    /// Suppresses immediate keyboard-inset jumps from subsequent `Event::InsetsChanged`
    /// dispatches until every active IME animation finishes.
    Start,
    /// Per-frame `onProgress` sample with the interpolated IME bottom overlap in physical pixels.
    Progress {
        keyboard_px: i32,
        scale: f32,
    },
    /// `onEnd` for an active IME inset animation.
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
    active_count: u32,
    pending_settled_keyboard: Option<f32>,
}

impl ImeInsetAnimation {
    /// Returns whether at least one IME `WindowInsetsAnimation` is currently in flight.
    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        self.active_count > 0
    }

    /// Clears all in-flight animation tracking (used on config-change detach and destroy so a
    /// recreated `RuneView` never inherits a stuck animation count from a torn-down view).
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.active_count = 0;
        self.pending_settled_keyboard = None;
    }
}

/// Applies an `OnApplyWindowInsetsListener` update (`Event::InsetsChanged`).
///
/// System-bar and cutout safe-area insets always update immediately. While an IME
/// `WindowInsetsAnimation` is active, the keyboard inset is recorded as the pending settled
/// target instead of snapping `state.keyboard_inset` to the end state up front.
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

/// Advances IME inset animation state for one [`ImeAnimationEvent`].
///
/// Returns `true` when `state.keyboard_inset` changed and a frame should be scheduled.
pub(super) fn step_ime_animation(
    state: &mut State,
    event: ImeAnimationEvent,
    effects: &mut Effects<Effect>,
) -> bool {
    match event {
        ImeAnimationEvent::Start => {
            state.ime_inset_anim.active_count =
                state.ime_inset_anim.active_count.saturating_add(1);
            false
        }
        ImeAnimationEvent::Progress { keyboard_px, scale } => {
            let scale = sanitize_scale(scale);
            let kb = px_to_dp(keyboard_px, scale);
            if kb != state.keyboard_inset {
                state.keyboard_inset = kb;
                effects.push(Effect::SetKeyboardInset(kb));
                true
            } else {
                false
            }
        }
        ImeAnimationEvent::End { settled_keyboard_px, scale } => {
            state.ime_inset_anim.active_count =
                state.ime_inset_anim.active_count.saturating_sub(1);
            let explicit_settled =
                settled_keyboard_px.map(|px| px_to_dp(px, sanitize_scale(scale)));
            if state.ime_inset_anim.is_active() {
                if let Some(kb) = explicit_settled {
                    state.ime_inset_anim.pending_settled_keyboard = Some(kb);
                }
                return false;
            }
            let pending = state.ime_inset_anim.pending_settled_keyboard.take();
            let Some(settled) = explicit_settled.or(pending) else {
                return false;
            };
            if settled != state.keyboard_inset {
                state.keyboard_inset = settled;
                effects.push(Effect::SetKeyboardInset(settled));
                true
            } else {
                false
            }
        }
    }
}
