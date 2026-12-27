//! Shared stage-scope and finished-frame (`FrameObservation::Encoded`) reporting for embedded
//! surface hosts (`LayerHost` and `ErasedLayerHost`).

use super::FrameSummary;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::{
    FrameStageScope, HostObservability, StageScopeGuard, WindowObservability,
    new_host_observability,
};
use crate::runtime::RuntimeCore;
use crate::time::Instant;

/// Per-host observability state pairing stage scoping with [`FrameReports`] so stage events and
/// `FrameObservation::Encoded` share the same monotonic `seq`.
///
/// Both fields are single-pointer `Option<Box<_>>` handles (16 bytes total on 64-bit).
#[derive(Default)]
pub(crate) struct EmbedObservability {
    host: HostObservability,
    reports: FrameReports,
}

/// Active per-frame observability scope returned by [`EmbedObservability::begin`].
pub(crate) enum EmbedFrameObs {
    /// Surface is suspended or detached: masks any outer window's stage sink without emitting
    /// `FrameStage::Redraw` or advancing `seq`.
    Masked(#[allow(dead_code)] StageScopeGuard),
    /// Live frame attempt owning `FrameStage::Redraw`, the stage scope, and the latched
    /// observation attempt.
    Active {
        scope: FrameStageScope,
        started: Option<Instant>,
    },
}

impl EmbedObservability {
    pub(crate) fn set(&mut self, obs: WindowObservability, window: Option<&str>) {
        let host = new_host_observability(obs, window);
        let slot = host.observation_slot();
        let track_seq = host.wants_stages();
        self.reports = FrameReports::with_observability(None, track_seq, slot, window);
        self.host = host;
    }

    pub(crate) fn begin(&mut self, suspended: bool) -> EmbedFrameObs {
        if suspended {
            return EmbedFrameObs::Masked(self.host.scope_stages(None));
        }
        let scope = self.host.enter_frame(&mut self.reports);
        let started = self.reports.wanted().then(crate::time::now);
        EmbedFrameObs::Active { scope, started }
    }

    /// Closes `FrameStage::Redraw` and its stage scope before delivering
    /// `FrameObservation::Encoded` for a drawn frame, then ends the latched attempt.
    pub(crate) fn finish(
        &mut self,
        obs: EmbedFrameObs,
        summary: &FrameSummary,
        target: Option<Instant>,
        rt: &RuntimeCore,
    ) {
        let EmbedFrameObs::Active { mut scope, started } = obs else {
            return;
        };
        let saved_attempt = scope.saved_attempt();
        let encoded = if summary.drew { self.reports.stamp() } else { None };
        scope.end();
        if summary.drew {
            if self.reports.wanted() {
                self.reports.set_cache_counts(rt.cache_counts());
            }
            let started_at = started.or(encoded).unwrap_or_else(crate::time::now);
            let update_ms = (summary.cpu_us as f64) / 1000.0;
            let _seq = self.reports.drawn_with_present(
                encoded,
                encoded,
                target,
                started_at,
                update_ms,
                false,
            );
        }
        self.reports.end_attempt(saved_attempt);
    }
}
