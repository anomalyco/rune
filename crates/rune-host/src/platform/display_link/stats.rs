//! Zero-allocation monotonic display-link admission, unclaim, skip, watchdog, and phase-shift counters.

use std::time::Duration;

use crate::platform::display_link_machine::{DrainDiagnostics, Opportunity, PacingSkip};

#[inline]
const fn skip_to_pacing_code(skip: PacingSkip) -> crate::frame::stage::FramePacingCode {
    match skip {
        PacingSkip::Stale => crate::frame::stage::FramePacingCode::SkipStale,
        PacingSkip::SubmitGap => crate::frame::stage::FramePacingCode::SkipSubmitGap,
        PacingSkip::TargetGap => crate::frame::stage::FramePacingCode::SkipTargetGap,
        PacingSkip::Drain => crate::frame::stage::FramePacingCode::SkipDrain,
    }
}

#[inline]
#[doc(hidden)] pub const fn duration_us_u32(d: Duration) -> u32 {
    let us = d.as_micros();
    if us > u32::MAX as u128 {
        u32::MAX
    } else {
        us as u32
    }
}

/// Zero-allocation monotonic display-link admission, unclaim, skip, watchdog, phase-shift, and
/// transactional counters plus latest tick-freshness gauges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct DisplayLinkStats {
    pub admitted_tick: u64,
    pub admitted_rested: u64,
    pub admitted_urgent: u64,
    pub admitted_slot_retry: u64,
    pub quiet_unclaimed: u64,
    pub display_link_skips_stale: u64,
    pub display_link_skips_submit_gap: u64,
    pub display_link_skips_target_gap: u64,
    pub display_link_skips_drain: u64,
    pub transactional_presents: u64,
    pub watchdog_rebuilds: u64,
    pub ca_target_phase_shifts: u64,
    pub last_tick_age_us: u32,
    pub last_raw_lead_us: i32,
    pub last_tick_interval_us: u32,
    pub drain: DrainDiagnostics,
    pub last_pacing_code: crate::frame::stage::FramePacingCode,
    pending_gate_skips: [u32; 4],
}

impl DisplayLinkStats {
    #[doc(hidden)] pub fn record_claim(
        &mut self,
        opp: Opportunity,
        skip: Option<PacingSkip>,
        slot_retry: bool,
        observe_gate_skips: bool,
    ) {
        if let Some(reason) = skip {
            match reason {
                PacingSkip::Stale => {
                    self.display_link_skips_stale = self.display_link_skips_stale.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[0] = self.pending_gate_skips[0].saturating_add(1);
                    }
                }
                PacingSkip::SubmitGap => {
                    self.display_link_skips_submit_gap =
                        self.display_link_skips_submit_gap.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[1] = self.pending_gate_skips[1].saturating_add(1);
                    }
                }
                PacingSkip::TargetGap => {
                    self.display_link_skips_target_gap =
                        self.display_link_skips_target_gap.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[2] = self.pending_gate_skips[2].saturating_add(1);
                    }
                }
                PacingSkip::Drain => {
                    self.display_link_skips_drain = self.display_link_skips_drain.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[3] = self.pending_gate_skips[3].saturating_add(1);
                    }
                }
            }
        }
        match opp {
            Opportunity::Wait => {
                self.last_pacing_code = skip.map_or(
                    crate::frame::stage::FramePacingCode::Unknown,
                    skip_to_pacing_code,
                );
            }
            Opportunity::Tick(_) | Opportunity::Now | Opportunity::UrgentNow if slot_retry => {
                self.admitted_slot_retry = self.admitted_slot_retry.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::SlotRetry;
            }
            Opportunity::Tick(_) => {
                self.admitted_tick = self.admitted_tick.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::Tick;
            }
            Opportunity::Now => {
                self.admitted_rested = self.admitted_rested.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::RestedNow;
            }
            Opportunity::UrgentNow => {
                self.admitted_urgent = self.admitted_urgent.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::UrgentNow;
            }
        }
    }

    #[doc(hidden)] pub fn record_unclaim(&mut self) {
        self.quiet_unclaimed = self.quiet_unclaimed.saturating_add(1);
        self.last_pacing_code = crate::frame::stage::FramePacingCode::QuietUnclaimed;
    }

    #[doc(hidden)] pub fn record_transactional(&mut self) {
        self.transactional_presents = self.transactional_presents.saturating_add(1);
    }

    #[doc(hidden)] pub fn record_watchdog_rebuild(&mut self) {
        self.watchdog_rebuilds = self.watchdog_rebuilds.saturating_add(1);
    }

    #[doc(hidden)] pub fn record_tick_sample(
        &mut self,
        phase_shifted: bool,
        tick_age_us: u32,
        raw_lead_us: i32,
        tick_interval_us: Option<u32>,
    ) {
        if phase_shifted {
            self.ca_target_phase_shifts = self.ca_target_phase_shifts.saturating_add(1);
        }
        self.last_tick_age_us = tick_age_us;
        self.last_raw_lead_us = raw_lead_us;
        if let Some(interval_us) = tick_interval_us {
            self.last_tick_interval_us = interval_us;
        }
    }

    #[doc(hidden)] pub fn drain_gate_skips(
        &mut self,
        mut emit: impl FnMut(crate::frame::stage::FramePacingCode),
    ) {
        let codes = [
            crate::frame::stage::FramePacingCode::SkipStale,
            crate::frame::stage::FramePacingCode::SkipSubmitGap,
            crate::frame::stage::FramePacingCode::SkipTargetGap,
            crate::frame::stage::FramePacingCode::SkipDrain,
        ];
        for (slot, code) in self.pending_gate_skips.iter_mut().zip(codes) {
            let count = std::mem::take(slot);
            for _ in 0..count {
                emit(code);
            }
        }
    }

    #[doc(hidden)] pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            admitted_tick: self.admitted_tick.saturating_add(other.admitted_tick),
            admitted_rested: self.admitted_rested.saturating_add(other.admitted_rested),
            admitted_urgent: self.admitted_urgent.saturating_add(other.admitted_urgent),
            admitted_slot_retry: self
                .admitted_slot_retry
                .saturating_add(other.admitted_slot_retry),
            quiet_unclaimed: self.quiet_unclaimed.saturating_add(other.quiet_unclaimed),
            display_link_skips_stale: self
                .display_link_skips_stale
                .saturating_add(other.display_link_skips_stale),
            display_link_skips_submit_gap: self
                .display_link_skips_submit_gap
                .saturating_add(other.display_link_skips_submit_gap),
            display_link_skips_target_gap: self
                .display_link_skips_target_gap
                .saturating_add(other.display_link_skips_target_gap),
            display_link_skips_drain: self
                .display_link_skips_drain
                .saturating_add(other.display_link_skips_drain),
            transactional_presents: self
                .transactional_presents
                .saturating_add(other.transactional_presents),
            watchdog_rebuilds: self.watchdog_rebuilds.saturating_add(other.watchdog_rebuilds),
            ca_target_phase_shifts: self
                .ca_target_phase_shifts
                .saturating_add(other.ca_target_phase_shifts),
            last_tick_age_us: other.last_tick_age_us,
            last_raw_lead_us: other.last_raw_lead_us,
            last_tick_interval_us: other.last_tick_interval_us,
            drain: self.drain.saturating_add(other.drain),
            last_pacing_code: other.last_pacing_code,
            pending_gate_skips: [0; 4],
        }
    }

    #[doc(hidden)] pub const fn to_snapshot(
        self,
        producer_id: u64,
        hw_period: Duration,
        effective_period: Duration,
    ) -> crate::frame::stage::PacingFastPathSnapshot {
        let mut snap = crate::frame::stage::PacingFastPathSnapshot::new().with_producer(producer_id);
        snap.hw_period_us = duration_us_u32(hw_period);
        snap.effective_period_us = duration_us_u32(effective_period);
        snap.admitted_tick = self.admitted_tick;
        snap.admitted_rested = self.admitted_rested;
        snap.admitted_urgent = self.admitted_urgent;
        snap.admitted_slot_retry = self.admitted_slot_retry;
        snap.quiet_unclaimed = self.quiet_unclaimed;
        snap.display_link_skips_stale = self.display_link_skips_stale;
        snap.display_link_skips_submit_gap = self.display_link_skips_submit_gap;
        snap.display_link_skips_target_gap = self.display_link_skips_target_gap;
        snap.display_link_skips_drain = self.display_link_skips_drain;
        snap.transactional_presents = self.transactional_presents;
        snap.watchdog_rebuilds = self.watchdog_rebuilds;
        snap.ca_target_phase_shifts = self.ca_target_phase_shifts;
        snap.last_tick_age_us = self.last_tick_age_us;
        snap.last_raw_lead_us = self.last_raw_lead_us;
        snap.last_tick_interval_us = self.last_tick_interval_us;
        snap.drain_floor_us = self.drain.drain_floor_us;
        snap.drain_plateau_us = self.drain.drain_plateau_us;
        snap.drain_last_pre_skip_lag_us = self.drain.drain_last_pre_skip_lag_us;
        snap.drain_last_post_skip_lag_us = self.drain.drain_last_post_skip_lag_us;
        snap.drain_probes_improved = self.drain.drain_probes_improved;
        snap.drain_probes_unchanged = self.drain.drain_probes_unchanged;
        snap.drain_probes_inconclusive = self.drain.drain_probes_inconclusive;
        snap.drain_floor_latches = self.drain.drain_floor_latches;
        snap
    }
}
