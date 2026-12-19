//! Windows UI Automation idle-deactivation and query-silence dormancy state machine.

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::machine::Effects;

/// Query-silence duration before a traversed Windows UIA adapter without an active OS screen
/// reader (`SPI_GETSCREENREADER == FALSE`) enters [`IdleProbe::Dormant`].
#[doc(hidden)] pub const DORMANT_QUERY_SILENCE: Duration = rune_a11y::windows::Adapter::DORMANT_QUERY_SILENCE;
/// Grace period after activation / most recent `WM_GETOBJECT` before checking whether a traversed
/// UIA client left no live listeners or COM references.
#[doc(hidden)] pub const IDLE_DEACTIVATE_GRACE: Duration = Duration::from_secs(10);
/// Shortened grace period for bare root-only `WM_GETOBJECT` probes (Windows Shell, Taskbar, Snap
/// Assist, PowerToys) that never traversed children, hit-tested, inspected non-root nodes, or
/// invoked actions/patterns.
#[doc(hidden)] pub const PROBE_DEACTIVATE_GRACE: Duration = Duration::from_secs(2);
/// Minimum spacing between lazy active-turn checks after the initial one-shot wake saw a live UIA
/// client or external COM reference, so `UiaClientsAreListening` never runs per frame and an idle
/// window with a real screen reader arms zero background timer wakes.
#[doc(hidden)] pub const IDLE_RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// Mode of the Windows UIA idle-deactivation probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleProbe {
    /// Adapter is `Inactive`; no timer armed and no deactivation check needed.
    #[default]
    Inactive,
    /// Adapter was activated or refreshed via `WM_GETOBJECT` and holds a one-shot wake deadline at
    /// `due` so even an otherwise idle window releases a one-off probe's UIA tree.
    Armed { due: crate::time::Instant },
    /// A live UIA client or external COM reference remained when the one-shot wake fired. No
    /// background timer stays armed (`deadline() == None`); future active turns re-check lazily at
    /// most once per [`IDLE_RECHECK_INTERVAL`] starting at `next_check`.
    Listening { next_check: crate::time::Instant },
    /// Adapter entered query-silence dormancy while keeping cached COM providers valid. No
    /// background timer stays armed (`deadline() == None`); an external COM query, `WM_GETOBJECT`,
    /// or `WM_SETTINGCHANGE` with `SPI_GETSCREENREADER == TRUE` wakes it.
    Dormant,
}

impl IdleProbe {
    #[inline]
    #[doc(hidden)] pub fn deadline(&self) -> Option<crate::time::Instant> {
        match *self {
            Self::Armed { due } => Some(due),
            Self::Inactive | Self::Listening { .. } | Self::Dormant => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleProbeEvent {
    GetObject { now: crate::time::Instant, traversed: bool },
    Turn { now: crate::time::Instant },
    Deactivated,
    StillActive { now: crate::time::Instant },
    RenewDormancy { now: crate::time::Instant, remaining: Duration },
    EnteredDormant,
    WokeFromDormant { now: crate::time::Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleProbeEffect {
    ProbeNow,
}

#[doc(hidden)] pub fn step_idle_probe(
    state: &mut IdleProbe,
    event: IdleProbeEvent,
) -> Effects<IdleProbeEffect> {
    match event {
        IdleProbeEvent::GetObject { now, traversed } => {
            let grace = if traversed { IDLE_DEACTIVATE_GRACE } else { PROBE_DEACTIVATE_GRACE };
            *state = IdleProbe::Armed { due: now + grace };
            Effects::none()
        }
        IdleProbeEvent::Deactivated => {
            *state = IdleProbe::Inactive;
            Effects::none()
        }
        IdleProbeEvent::StillActive { now } => {
            *state = IdleProbe::Listening { next_check: now + IDLE_RECHECK_INTERVAL };
            Effects::none()
        }
        IdleProbeEvent::RenewDormancy { now, remaining } => {
            *state = IdleProbe::Armed { due: now + remaining };
            Effects::none()
        }
        IdleProbeEvent::EnteredDormant => {
            *state = IdleProbe::Dormant;
            Effects::none()
        }
        IdleProbeEvent::WokeFromDormant { now } => {
            *state = IdleProbe::Armed { due: now + DORMANT_QUERY_SILENCE };
            Effects::none()
        }
        IdleProbeEvent::Turn { now } => match *state {
            IdleProbe::Inactive | IdleProbe::Dormant => Effects::none(),
            IdleProbe::Armed { due } if now >= due => Effects::one(IdleProbeEffect::ProbeNow),
            IdleProbe::Listening { next_check } if now >= next_check => {
                Effects::one(IdleProbeEffect::ProbeNow)
            }
            IdleProbe::Armed { .. } | IdleProbe::Listening { .. } => Effects::none(),
        },
    }
}