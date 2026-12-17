//! Dynamic DirectComposition `CompositeAlphaMode::PreMultiplied` state machine on Windows for
//! [`El::native_view_under`](crate::El::native_view_under).
//!
//! Opaque Windows DirectComposition windows default to `CompositeAlphaMode::Opaque` (except on
//! NVIDIA where `vrr_guard` already holds `PreMultiplied`) so DWM skips full-window alpha
//! blending at rest. While at least one [`NativeViewDraw`] uses [`NativeViewPlacement::Under`],
//! this state machine promotes the swap chain to `PreMultiplied` via `Host::rebind_alpha(true)`,
//! coordinates with `VideoLayers::hold_premultiplied` (when the `media` feature is enabled) so
//! neither subsystem downgrades alpha under the other, and restores `Opaque` once
//! [`OPAQUE_AFTER`] elapses with no active under-hosted views.

#![forbid(unsafe_code)]

use std::time::Duration;

use rune_runtime::native_view::{NativeViewDraw, NativeViewPlacement};

use crate::time::Instant;

/// How long no [`NativeViewPlacement::Under`] view is shown before an opaque Windows
/// DirectComposition swap chain returns to `CompositeAlphaMode::Opaque`.
#[doc(hidden)] pub const OPAQUE_AFTER: Duration = Duration::from_secs(2);

/// Whether any recorded draw in `draws` is hosted beneath Rune's canvas.
#[inline]
#[doc(hidden)] pub fn draws_need_under_alpha(draws: &[NativeViewDraw]) -> bool {
    draws
        .iter()
        .any(|d| d.placement == NativeViewPlacement::Under)
}

/// Whether Windows should suppress `BlendMode::DstOut` hole punches for
/// [`NativeViewPlacement::Under`] draws on the upcoming paint pass (painting the element's normal
/// `.fill(...)` instead of punching a black hole through a CPU GDI buffer or an opaque swap chain).
#[inline]
#[doc(hidden)] pub const fn should_suppress_under_punch(
    has_handover: bool,
    is_premultiplied: bool,
    refused: bool,
) -> bool {
    !has_handover || !is_premultiplied || refused
}

/// Snapshot of window surface and draw state passed to [`WinUnderAlpha::observe`] and
/// [`WinUnderAlpha::poll_opaque_restore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct UnderAlphaInputs {
    /// Whether the latest frame contains at least one [`NativeViewPlacement::Under`] draw.
    #[doc(hidden)] pub has_under: bool,
    /// Whether the window owns a live DirectComposition `Handover` (`Handed` or `Rebinding`).
    #[doc(hidden)] pub has_handover: bool,
    /// Whether the window's DirectComposition `Handover` is currently committing an in-flight
    /// rebind (`SurfaceMode::Rebinding`).
    #[doc(hidden)] pub rebinding: bool,
    /// Whether the swap chain is currently configured with `CompositeAlphaMode::PreMultiplied`.
    #[doc(hidden)] pub is_premultiplied: bool,
    /// Whether premultiplied alpha is permanently held by the window itself (transparent window
    /// or NVIDIA `vrr_guard`).
    #[doc(hidden)] pub fixed_premultiplied: bool,
    /// Whether another subsystem (active `VideoLayers`) currently holds premultiplied alpha.
    #[doc(hidden)] pub external_premultiplied: bool,
    /// Current monotonic timestamp.
    #[doc(hidden)] pub now: Instant,
}

/// Action emitted by [`WinUnderAlpha::observe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UnderAlphaAction {
    /// No swap-chain alpha rebind needed right now.
    None,
    /// An in-flight `SurfaceMode::Rebinding` commit prevented upgrading on this frame; request
    /// one follow-up redraw so the next frame in `SurfaceMode::Handed` upgrades immediately.
    DeferUntilHanded,
    /// Upgrade the swap chain to `CompositeAlphaMode::PreMultiplied` via `Host::rebind_alpha(true)`.
    UpgradeToPremultiplied,
    /// Cooldown elapsed with no active under-host or external holder; keep `Cooldown` latched and
    /// request a redraw so `WindowFrame::gate` restores `CompositeAlphaMode::Opaque` before
    /// acquiring the next drawable.
    RestoreOpaque,
}

/// Explicit state machine managing dynamic `CompositeAlphaMode::PreMultiplied` promotion and
/// delayed opaque restoration for Windows [`El::native_view_under`](crate::El::native_view_under).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum WinUnderAlpha {
    /// No under-hosted native view is holding premultiplied alpha.
    #[default]
    Opaque,
    /// At least one under-hosted native view is active on a DirectComposition handover window.
    Active,
    /// Under-hosted native views went away at `since`; wait [`OPAQUE_AFTER`] before downgrading
    /// an opaque swap chain back to `Opaque`.
    Cooldown { since: Instant },
    /// `Host::rebind_alpha(true)` failed on this surface; stop retrying until reset/device recovery.
    Refused,
}

impl WinUnderAlpha {
    /// Whether `El::native_view_under` currently holds premultiplied alpha (active or cooling down),
    /// used to arbitrate `VideoLayers::hold_premultiplied(...)` when the `media` feature is enabled.
    #[cfg_attr(not(any(feature = "media", test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn is_holding_premultiplied(self) -> bool {
        matches!(self, Self::Active | Self::Cooldown { .. })
    }

    /// Whether `Host::rebind_alpha(true)` previously failed on this surface.
    #[inline]
    #[doc(hidden)] pub const fn is_refused(self) -> bool {
        matches!(self, Self::Refused)
    }

    /// Next monotonic instant when an idle window should wake to restore `Opaque` alpha, or `None`
    /// when not cooling down.
    #[inline]
    #[doc(hidden)] pub fn opaque_deadline(self) -> Option<Instant> {
        match self {
            Self::Cooldown { since } => Some(since + OPAQUE_AFTER),
            Self::Opaque | Self::Active | Self::Refused => None,
        }
    }

    /// Whether the cooldown deadline has elapsed as of `now`.
    #[inline]
    #[doc(hidden)] pub fn opaque_due(self, now: Instant) -> bool {
        matches!(
            self,
            Self::Cooldown { since } if now.saturating_duration_since(since) >= OPAQUE_AFTER
        )
    }

    /// Advances the state machine after stepping a GPU frame on Windows.
    ///
    /// When `Cooldown` elapses during post-step observation, this keeps `Cooldown` latched and
    /// returns [`UnderAlphaAction::RestoreOpaque`] (requesting a follow-up redraw) so
    /// [`Self::poll_opaque_restore`] in `WindowFrame::gate` executes `rebind_alpha(false)` before
    /// acquiring the next drawable instead of losing the restore transition.
    #[doc(hidden)] pub fn observe(&mut self, inputs: UnderAlphaInputs) -> UnderAlphaAction {
        if !inputs.has_handover {
            if !matches!(*self, Self::Refused) {
                *self = Self::Opaque;
            }
            return UnderAlphaAction::None;
        }

        if inputs.has_under {
            if matches!(*self, Self::Refused) {
                if inputs.is_premultiplied {
                    *self = Self::Active;
                }
                return UnderAlphaAction::None;
            }
            if inputs.is_premultiplied {
                *self = Self::Active;
                return UnderAlphaAction::None;
            }
            if inputs.rebinding {
                return UnderAlphaAction::DeferUntilHanded;
            }
            *self = Self::Active;
            return UnderAlphaAction::UpgradeToPremultiplied;
        }

        match *self {
            Self::Opaque | Self::Refused => UnderAlphaAction::None,
            Self::Active => {
                if inputs.fixed_premultiplied || !inputs.is_premultiplied {
                    *self = Self::Opaque;
                } else {
                    *self = Self::Cooldown { since: inputs.now };
                }
                UnderAlphaAction::None
            }
            Self::Cooldown { since } => {
                if inputs.fixed_premultiplied || !inputs.is_premultiplied {
                    *self = Self::Opaque;
                    return UnderAlphaAction::None;
                }
                if inputs.now.saturating_duration_since(since) < OPAQUE_AFTER {
                    return UnderAlphaAction::None;
                }
                if inputs.rebinding {
                    return UnderAlphaAction::DeferUntilHanded;
                }
                if inputs.external_premultiplied {
                    *self = Self::Opaque;
                    UnderAlphaAction::None
                } else {
                    UnderAlphaAction::RestoreOpaque
                }
            }
        }
    }

    /// Pre-acquire cooldown check run at the top of `WindowFrame::gate` before acquiring a
    /// drawable: returns `true` when the swap chain should be rebound back to `Opaque` now.
    #[doc(hidden)] pub fn poll_opaque_restore(&mut self, inputs: UnderAlphaInputs) -> bool {
        let Self::Cooldown { since } = *self else {
            return false;
        };
        if !inputs.has_handover || inputs.fixed_premultiplied || !inputs.is_premultiplied {
            *self = Self::Opaque;
            return false;
        }
        if inputs.now.saturating_duration_since(since) < OPAQUE_AFTER || inputs.rebinding {
            return false;
        }
        *self = Self::Opaque;
        !inputs.external_premultiplied
    }

    /// Records a `Host::rebind_alpha` failure so the window never retries every frame.
    #[inline]
    #[doc(hidden)] pub fn on_rebind_failed(&mut self, premultiplied: bool) {
        *self = if premultiplied { Self::Refused } else { Self::Opaque };
    }

    /// Resets state to [`Self::Opaque`] after device loss, surface replacement, or window teardown.
    #[inline]
    #[doc(hidden)] pub fn reset(&mut self) {
        *self = Self::Opaque;
    }
}
