//! Cadence-gated unfocused retention and cold re-arming for [`super::RetainedState`].
//!
//! Keeps an unfocused window's `"last frame"` texture warm while consecutive non-synthetic partial
//! frames arrive within [`UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL`] (`250 ms`, `>= 4 Hz`), and lets a
//! cold unfocused window re-arm once sustained high-cadence partial updates start — without
//! allocating on slow `1–2 Hz` caret blinks or altering `unfocused_since` (so unrelated spare layer
//! targets still reclaim after [`UNFOCUSED_RETAINED_RELEASE_AFTER`] per `#6612`).

#![forbid(unsafe_code)]

use rune_core::time::Instant;

use super::{
    PromoteResult, Retained, RetainedDamagePolicy, RetainedEffect, RetainedSpec, RetainedState,
    UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL, UNFOCUSED_RETAINED_RELEASE_AFTER, policy, purge,
};

/// Explicit cadence-gated re-arming sub-state for an unallocated unfocused window.
///
/// Preserves the original unfocus timestamp `since` across every phase so
/// [`RetainedState::is_sustained_unfocused`] keeps reporting the true unfocus duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnfocusedCadence {
    /// First non-synthetic partial frame observed at `last_partial_at`; this frame draws whole
    /// unarmed and settles into [`Self::Observed`] when `DrawFailedOrUnarmed` arrives.
    Pending {
        since: Instant,
        last_partial_at: Instant,
    },
    /// One prior non-synthetic partial frame completed at `last_partial_at`; a second matching the
    /// `<= 250 ms` cadence begins priming (`PrimeDirect`) with zero allocation.
    Observed {
        since: Instant,
        last_partial_at: Instant,
    },
    /// Cadence confirmed (`>= 2` consecutive partial frames `<= 250 ms` apart): drawing whole
    /// directly for `spec` with zero allocation; `FinishDraw` promotes to [`Self::Primed`].
    Priming {
        spec: RetainedSpec,
        since: Instant,
        last_partial_at: Instant,
    },
    /// Priming frame completed for `spec`; the next matching partial frame within `250 ms`
    /// requests allocation (`Allocate`) and seeds `cadence_keep_until` in `RetainedState::install`.
    Primed {
        spec: RetainedSpec,
        since: Instant,
        last_partial_at: Instant,
    },
}

impl UnfocusedCadence {
    #[inline]
    pub(super) const fn since(self) -> Instant {
        match self {
            Self::Pending { since, .. }
            | Self::Observed { since, .. }
            | Self::Priming { since, .. }
            | Self::Primed { since, .. } => since,
        }
    }

    #[inline]
    pub(super) const fn last_partial_at(self) -> Instant {
        match self {
            Self::Pending {
                last_partial_at, ..
            }
            | Self::Observed {
                last_partial_at, ..
            }
            | Self::Priming {
                last_partial_at, ..
            }
            | Self::Primed {
                last_partial_at, ..
            } => last_partial_at,
        }
    }

    #[inline]
    pub(super) fn is_stale(self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_partial_at())
            > UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL
    }

    fn advance(self, spec: RetainedSpec, now: Instant) -> (Self, RetainedEffect) {
        let since = self.since();
        if self.is_stale(now) {
            return (
                Self::Pending {
                    since,
                    last_partial_at: now,
                },
                RetainedEffect::None,
            );
        }
        match self {
            Self::Pending { .. } => (
                Self::Pending {
                    since,
                    last_partial_at: now,
                },
                RetainedEffect::None,
            ),
            Self::Observed { .. } | Self::Priming { .. } => (
                Self::Priming {
                    spec,
                    since,
                    last_partial_at: now,
                },
                RetainedEffect::PrimeDirect,
            ),
            Self::Primed { spec: old, .. } if old == spec => (
                Self::Primed {
                    spec,
                    since,
                    last_partial_at: now,
                },
                RetainedEffect::Allocate,
            ),
            Self::Primed { .. } => (
                Self::Priming {
                    spec,
                    since,
                    last_partial_at: now,
                },
                RetainedEffect::PrimeDirect,
            ),
        }
    }
}

impl RetainedState {
    #[inline]
    pub(in crate::damaged) fn unfocused_since(&self) -> Option<Instant> {
        match self {
            Self::ColdUnfocused { since }
            | Self::PrimingUnfocused { since, .. }
            | Self::PrimedUnfocused { since, .. } => Some(*since),
            Self::UnfocusedCadence(gate) => Some(gate.since()),
            Self::Behind {
                unfocused_since, ..
            }
            | Self::Current {
                unfocused_since, ..
            } => *unfocused_since,
            Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => None,
        }
    }

    /// Whether non-scroll partial-damage arming is suppressed while unfocused (no retained
    /// texture allocated). Unfocused scroll-blit arming (`ArmScroll`) and cadence-gated partial
    /// arming (`ArmPartial`) remain allowed.
    #[inline]
    pub fn is_suppressed_unfocused(&self) -> bool {
        matches!(
            self,
            Self::ColdUnfocused { .. }
                | Self::UnfocusedCadence(_)
                | Self::PrimingUnfocused { .. }
                | Self::PrimedUnfocused { .. }
        )
    }

    /// Whether the window has been continuously unfocused for at least
    /// [`UNFOCUSED_RETAINED_RELEASE_AFTER`] (`2 s`).
    #[inline]
    pub fn is_sustained_unfocused(&self, now: Instant) -> bool {
        self.unfocused_since().is_some_and(|since| {
            now.saturating_duration_since(since) >= UNFOCUSED_RETAINED_RELEASE_AFTER
        })
    }

    #[inline]
    pub(in crate::damaged) fn is_retained_unfocused_expired(&self, now: Instant) -> bool {
        if let Self::UnfocusedCadence(gate) = self {
            return gate.is_stale(now);
        }
        let keep_until = match self {
            Self::Behind {
                cadence_keep_until, ..
            }
            | Self::Current {
                cadence_keep_until, ..
            } => *cadence_keep_until,
            _ => None,
        };
        policy::is_unfocused_retained_expired(
            self.unfocused_since(),
            keep_until,
            now,
            UNFOCUSED_RETAINED_RELEASE_AFTER,
        )
    }

    /// Settles a just-observed unfocused partial frame (`Pending`) into `Observed` when its
    /// unarmed whole-frame draw completes, or drops it to `ColdUnfocused` if `> 250 ms` elapsed.
    pub(super) fn settle_unfocused_cadence_unarmed(&mut self, now: Instant) -> bool {
        let Self::UnfocusedCadence(gate) = self else {
            return false;
        };
        let UnfocusedCadence::Pending {
            since,
            last_partial_at,
        } = *gate
        else {
            return false;
        };
        let stale = gate.is_stale(now);
        *self = if stale {
            Self::ColdUnfocused { since }
        } else {
            Self::UnfocusedCadence(UnfocusedCadence::Observed {
                since,
                last_partial_at,
            })
        };
        true
    }

    /// Handles [`super::RetainedEvent::ArmPartial`] for a visible unfocused non-synthetic partial
    /// frame without touching `unfocused_since` or bypassing TBDR admission gates.
    pub(super) fn step_arm_partial(
        &mut self,
        spec: RetainedSpec,
        armed_pixels: u64,
        policy: RetainedDamagePolicy,
        now: impl FnOnce() -> Instant,
    ) -> (RetainedEffect, Option<Retained>) {
        let Some(since) = self.unfocused_since() else {
            return (RetainedEffect::None, None);
        };
        if policy.exceeds_cap_for(spec.size, spec.format) {
            return (RetainedEffect::None, self.release_preserving_focus());
        }
        let t = now();
        let tbdr_gated = policy.gates_small_area_for(spec.size, spec.format);
        let expired = self.is_retained_unfocused_expired(t);
        match self {
            Self::Behind {
                retained,
                unfocused_since: Some(_),
                cadence_keep_until,
                last_partial_at,
                frames_since_partial,
                ..
            }
            | Self::Current {
                retained,
                unfocused_since: Some(_),
                cadence_keep_until,
                last_partial_at,
                frames_since_partial,
            } if !expired && retained.matches(spec) => {
                if tbdr_gated && !spec.is_small_area(armed_pixels) {
                    return (RetainedEffect::None, None);
                }
                if purge::promote_non_volatile(retained) == PromoteResult::Purged {
                    let retired = self.release();
                    *self = Self::ColdUnfocused { since };
                    return (RetainedEffect::None, retired);
                }
                *cadence_keep_until = policy::refresh_unfocused_cadence_until(
                    Some(since),
                    *cadence_keep_until,
                    *frames_since_partial,
                    *last_partial_at,
                    t,
                    UNFOCUSED_RETAINED_RELEASE_AFTER,
                );
                (RetainedEffect::Reuse, None)
            }
            _ if tbdr_gated => (RetainedEffect::None, self.release_preserving_focus()),
            Self::Behind { .. } | Self::Current { .. } => {
                let retired = self.release();
                *self = Self::UnfocusedCadence(UnfocusedCadence::Pending {
                    since,
                    last_partial_at: t,
                });
                (RetainedEffect::None, retired)
            }
            Self::UnfocusedCadence(gate) => {
                let (next, effect) = gate.advance(spec, t);
                *self = Self::UnfocusedCadence(next);
                (effect, None)
            }
            Self::ColdUnfocused { .. }
            | Self::PrimingUnfocused { .. }
            | Self::PrimedUnfocused { .. } => {
                *self = Self::UnfocusedCadence(UnfocusedCadence::Pending {
                    since,
                    last_partial_at: t,
                });
                (RetainedEffect::None, None)
            }
            Self::Cold | Self::TbdrGate(_) | Self::Priming(_) | Self::Primed(_) => {
                unreachable!("unfocused_since was verified above")
            }
        }
    }
}
