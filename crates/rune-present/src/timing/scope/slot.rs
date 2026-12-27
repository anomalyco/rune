//! Shared panic-safe handle to a window's gated `on_frame_observation_when` callback.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use crate::timing::build::{
    FrameAcquireTiming, LayerTargetAllocEvent, ObserverSession, PipelineBuildEvent,
    PresentWorkerTiming, drain_background_pipeline_builds_for,
    has_pending_background_pipeline_builds, register_observer,
};
use crate::timing::encoded::{CompletedPresentTime, FrameEncoded, FramePacingCode, PresentMarginTiming};
use crate::timing::fast_paths::FrameFastPaths;
use crate::timing::gpu::{CompletedGpuTime, GpuMeta};
use crate::timing::stage::{
    FrameGate, FrameObservation, ObservationRegistration, OnFrameObservation,
};
use crate::timing::touch::{TouchEncodedTiming, TouchPresentTiming};

use super::{ACTIVE, NEXT_INSTANCE_ID, OBS_ACTIVE, RestoreSink, SINK};

/// Shared handle to a window's gated `on_frame_observation_when` callback.
#[derive(Clone)]
pub struct ObservationSlot {
    pub(super) instance_id: u64,
    pub(super) gate: FrameGate,
    pub(super) hook: Rc<RefCell<Option<OnFrameObservation>>>,
}

impl ObservationSlot {
    pub fn new(reg: ObservationRegistration) -> Self {
        Self::with_instance(NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed), reg)
    }

    pub(super) fn with_instance(instance_id: u64, reg: ObservationRegistration) -> Self {
        register_observer(instance_id, reg.gate.downgrade());
        Self {
            instance_id,
            gate: reg.gate,
            hook: Rc::new(RefCell::new(Some(reg.hook))),
        }
    }

    #[inline]
    pub fn observer_id(&self) -> u64 {
        self.instance_id
    }

    #[inline]
    pub fn gate(&self) -> &FrameGate {
        &self.gate
    }

    fn deliver(&self, event: FrameObservation<'_>) {
        self.deliver_with(event, false);
    }

    fn deliver_with(&self, event: FrameObservation<'_>, allow_active_frame: bool) {
        let hook = self.hook.borrow_mut().take();
        if let Some(hook) = hook {
            struct Restore<'a>(
                &'a RefCell<Option<OnFrameObservation>>,
                Option<OnFrameObservation>,
            );
            impl Drop for Restore<'_> {
                fn drop(&mut self) {
                    if let Some(hook) = self.1.take() {
                        *self.0.borrow_mut() = Some(hook);
                    }
                }
            }
            let mut restore = Restore(&self.hook, Some(hook));
            if let Some(hook) = restore.1.as_mut() {
                hook(event);
            }
            return;
        }
        let outer = SINK.with_borrow_mut(|cur| {
            cur.take_if(|s| {
                s.instance_id == self.instance_id
                    && (allow_active_frame || s.seq.is_none())
                    && s.obs_hook.is_some()
            })
        });
        if let Some(sink) = outer {
            ACTIVE.set(false);
            OBS_ACTIVE.set(false);
            let mut restore = RestoreSink(Some(sink));
            if let Some(sink) = restore.0.as_mut()
                && let Some(hook) = sink.obs_hook.as_mut()
            {
                hook(event);
            }
        }
    }

    /// Delivers `FrameObservation::FastPaths(snapshot)` outside any `RefCell` borrow, restoring
    /// the callback even on panic.
    pub fn deliver_fast_paths(&self, snapshot: &FrameFastPaths) {
        self.deliver(FrameObservation::FastPaths(snapshot));
    }

    /// Delivers `FrameObservation::Encoded(frame)` outside any `RefCell` borrow, restoring the
    /// callback even on panic. Handles synchronous redraws nested inside a same-window
    /// `seq == None` scope where the closure is temporarily held in TLS `SINK`.
    pub fn deliver_encoded(&self, frame: &FrameEncoded) {
        self.deliver(FrameObservation::Encoded(frame));
    }

    /// Delivers `FrameObservation::GpuTime(completed)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_gpu_time(&self, completed: CompletedGpuTime) {
        self.deliver_with(FrameObservation::GpuTime(completed), true);
    }

    /// Delivers `FrameObservation::GpuMeta(meta)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_gpu_meta(&self, meta: &GpuMeta) {
        self.deliver_with(FrameObservation::GpuMeta(meta), true);
    }

    /// Delivers `FrameObservation::PresentedTime(completed)` outside any `RefCell` borrow,
    /// including when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_presented_time(&self, completed: CompletedPresentTime) {
        self.deliver_with(FrameObservation::PresentedTime(completed), true);
    }

    /// Delivers `FrameObservation::PresentedTime(completed)` outside any `RefCell` borrow only
    /// when the live `FrameGate` is still enabled at `expected_epoch`.
    #[inline]
    pub fn deliver_presented_time_for_epoch(
        &self,
        expected_epoch: u64,
        completed: CompletedPresentTime,
    ) {
        if self.gate.state() == (true, expected_epoch) {
            self.deliver_with(FrameObservation::PresentedTime(completed), true);
        }
    }

    /// Delivers `FrameObservation::PresentMargin(timing)` outside any `RefCell` borrow only when
    /// the live `FrameGate` is still enabled at `expected_epoch`.
    #[inline]
    pub fn deliver_present_margin_for_epoch(
        &self,
        expected_epoch: u64,
        timing: &PresentMarginTiming,
    ) {
        if self.gate.state() == (true, expected_epoch) {
            self.deliver_with(FrameObservation::PresentMargin(timing), true);
        }
    }

    /// Delivers `FrameObservation::GateSkip(code)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_gate_skip(&self, code: FramePacingCode) {
        self.deliver_with(FrameObservation::GateSkip(code), true);
    }

    /// Delivers `FrameObservation::PipelineBuilt(event)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_pipeline_built(&self, event: &PipelineBuildEvent) {
        self.deliver_with(FrameObservation::PipelineBuilt(event), true);
    }

    /// Delivers `FrameObservation::LayerTargetAllocated(event)` outside any `RefCell` borrow,
    /// including when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_layer_target_allocated(&self, event: &LayerTargetAllocEvent) {
        self.deliver_with(FrameObservation::LayerTargetAllocated(event), true);
    }

    /// Delivers `FrameObservation::Acquire(event)` outside any `RefCell` borrow.
    pub fn deliver_frame_acquire(&self, event: &FrameAcquireTiming) {
        self.deliver_with(FrameObservation::Acquire(event), true);
    }

    /// Delivers `FrameObservation::PresentWorker(event)` outside any `RefCell` borrow.
    pub fn deliver_present_worker(&self, event: &PresentWorkerTiming) {
        self.deliver_with(FrameObservation::PresentWorker(event), true);
    }

    /// Delivers `FrameObservation::TouchEncoded(timing)` outside any `RefCell` borrow, restoring
    /// the callback even on panic.
    pub fn deliver_touch_encoded(&self, timing: &TouchEncodedTiming) {
        self.deliver(FrameObservation::TouchEncoded(timing));
    }

    /// Delivers `FrameObservation::TouchPresented(timing)` outside any `RefCell` borrow only when
    /// the live `FrameGate` is still enabled at `expected_epoch`, including when invoked while
    /// this window's own `FrameStageScope` is open.
    #[inline]
    pub fn deliver_touch_presented_for_epoch(
        &self,
        expected_epoch: u64,
        timing: &TouchPresentTiming,
    ) {
        if self.gate.state() == (true, expected_epoch) {
            self.deliver_with(FrameObservation::TouchPresented(timing), true);
        }
    }

    /// Drains any pending off-UI-thread `PipelineBuildEvent`s belonging to this observer's active
    /// `(observer_id, epoch)` session and delivers them when this window's gate is enabled.
    pub fn drain_background_pipeline_builds(&self) {
        let (enabled, epoch) = self.gate.state();
        if !enabled || !has_pending_background_pipeline_builds() {
            return;
        }
        let session = ObserverSession {
            observer_id: self.instance_id,
            epoch,
        };
        drain_background_pipeline_builds_for(session, |ev| {
            self.deliver_pipeline_built(&ev);
        });
    }
}
