//! Feed frame observations into the live bar chart.

#[cfg(test)]
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameObservation, FrameOutcome, Shape, Waker};

use super::{
    LiveChartEvent, MonitorCore, PerfObserverHandle, SelfDraw, active_budget_ms,
    step_live_chart_pace,
};
use crate::Capture;
use crate::ui::charts::{ChartOpts, PerfChartKind, build_live_shape};
use crate::ui::ring::{CeilEvent, LiveBar, step_ceil};

use crate::ui::theme::PerfTheme;

impl PerfObserverHandle {
    /// Feeds one [`FrameObservation`] from `App::on_frame_observation_when` on the UI thread.
    ///
    /// Performs zero allocations and never mutates the live bar ring while frozen.
    pub fn observe(&self, event: FrameObservation<'_>) {
        let Ok(mut core) = self.core.try_borrow_mut() else {
            return;
        };
        let FrameObservation::Encoded(enc) = event else {
            core.monitor.observe(event);
            return;
        };
        let has_input = enc.input_to_frame().is_some();
        let is_drawn = enc.outcome() == FrameOutcome::Drawn;
        let at = enc.at();
        let was_frozen = core.monitor.snapshot(at).capture() == Capture::Frozen;
        let prev_ceil = core.ceil_state.rung_ms();

        core.monitor.observe(event);
        let wake = self.finish_encoded(&mut core, at, is_drawn, has_input, was_frozen, prev_ceil);
        drop(core);
        if let Some(wake) = wake {
            wake();
        }
    }

    fn finish_encoded(
        &self,
        core: &mut MonitorCore,
        at: Instant,
        is_drawn: bool,
        has_input: bool,
        was_frozen: bool,
        prev_ceil: f32,
    ) -> Option<Waker> {
        if was_frozen {
            step_ceil(&mut core.ceil_state, CeilEvent::Frozen);
            return None;
        }
        let just_froze = !was_frozen && core.monitor.snapshot(at).capture() == Capture::Frozen;
        let is_unprompted_self_draw =
            core.self_draw == SelfDraw::IgnoreNextUnprompted && !has_input && !just_froze;
        let mut breached = false;
        if is_drawn && let Some(sample) = core.monitor.latest_frame().copied() {
            let bar = LiveBar::from_sample(&sample);
            let budget_ms = active_budget_ms(core);
            let breaches_or_spikes = bar
                .work_ms_pos()
                .is_some_and(|ms| ms > budget_ms || ms > prev_ceil);
            breached = breaches_or_spikes;
            if !is_unprompted_self_draw || breaches_or_spikes {
                core.live_ring.push(bar);
                let latest_p995 = bar.p995_ms_opt();
                let raw_rung = core.live_ring.raw_ceil_rung(budget_ms, latest_p995);
                step_ceil(
                    &mut core.ceil_state,
                    CeilEvent::Sample { raw_rung, now: at },
                );
                let ceil_changed = core.ceil_state.rung_ms() != prev_ceil;
                if step_live_chart_pace(
                    &mut core.live_chart_pace,
                    LiveChartEvent::BarPushed {
                        now: at,
                        immediate: just_froze || ceil_changed || breaches_or_spikes,
                    },
                ) {
                    self.bump_drawn_gen();
                }
            }
        }
        let ceil_stepped_up = core.ceil_state.rung_ms() > prev_ceil;
        if core.self_draw == SelfDraw::IgnoreNextUnprompted {
            if is_drawn {
                core.self_draw = SelfDraw::Normal;
                if !has_input && !just_froze && !ceil_stepped_up && !breached {
                    return None;
                }
            } else if !has_input {
                return None;
            }
        }

        core.raw_gen = core.raw_gen.wrapping_add(1);
        (just_froze || ceil_stepped_up || breached)
            .then(|| core.waker.clone())
            .flatten()
    }

    /// Paints a live frame bar chart into Rune's recycled [`Shape`] buffer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_live_chart(
        &self,
        kind: PerfChartKind,
        budget_ms: f32,
        theme: &PerfTheme,
        size: [f32; 2],
        scale: f32,
        opts: &ChartOpts,
        shape: Shape,
    ) -> Shape {
        let Ok(core) = self.core.try_borrow() else {
            return shape;
        };
        build_live_shape(
            kind,
            &core.live_ring,
            budget_ms,
            core.ceil_state.rung_ms(),
            theme,
            size,
            scale,
            opts,
            shape,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe_encoded_parts_for_test(
        &self,
        at: Instant,
        seq: u64,
        outcome: FrameOutcome,
        update_ms: Option<f64>,
        encode_ms: Option<f64>,
        input_to_frame: Option<Duration>,
        cache: Option<rune::FrameCacheCounts>,
    ) {
        let mut core = self.core.borrow_mut();
        let has_input = input_to_frame.is_some();
        let is_drawn = outcome == FrameOutcome::Drawn;
        let was_frozen = core.monitor.snapshot(at).capture() == Capture::Frozen;
        let prev_ceil = core.ceil_state.rung_ms();
        core.monitor.observe_encoded_parts(
            at,
            seq,
            outcome,
            update_ms,
            encode_ms,
            input_to_frame,
            cache,
        );
        let wake = self.finish_encoded(&mut core, at, is_drawn, has_input, was_frozen, prev_ceil);
        drop(core);
        if let Some(wake) = wake {
            wake();
        }
    }

    #[cfg(test)]
    pub(crate) fn observe_fast_paths_for_test(&self, fp: &rune::FrameFastPaths) {
        self.core.borrow_mut().monitor.observe_fast_paths(fp);
    }

    #[cfg(test)]
    pub(crate) fn observe_stage_parts_for_test(
        &self,
        at: Instant,
        stage: rune::FrameStage,
        boundary: rune::StageBoundary,
        seq: Option<u64>,
    ) {
        self.core
            .borrow_mut()
            .monitor
            .observe_stage_parts(at, stage, boundary, seq);
    }
}
