//! Exclusive, revocable off-UI-thread Metal `PoseOnly` presentation lease for a single opt-in
//! direct retained layer (`RetainedLayerSpec::independent_present`).
//!
//! This module holds the platform-neutral lease state/budget core (`PoseLeaseCore`,
//! `LeaseGateInputs`, `apply_lease_drain_records`), compiled on macOS and in tests on every
//! platform so deterministic concurrency, permit-cap, ordering, and revocation invariants run
//! without requiring live Metal hardware. The macOS `Host` integration lives in `lease/host.rs`.
//!
//! Locking invariant: the UI thread NEVER holds `PoseLeaseCore::inner` across
//! `ThreadedPresenter::sync` / `shutdown`, and the worker thread NEVER touches AppKit or
//! dispatches synchronously to the main queue.

#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use host::ActiveMetalPoseLease;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_motion::Vec2;

use crate::FrameSkip;
use crate::frame::encoded::FrameReports;
use crate::frame::presented::FramePresentReports;
use crate::frame::stage::FrameExecPath;
use crate::present::{
    ArmedPoseLayer, FrameId, PoseFastPathEffect, PoseFastPathEvent, PoseFastPathState,
    PoseFrameInput, PosePlan, PoseTelemetry, PresentBridge, PresentedFrame, step_pose_fast_path,
};
use crate::time::Instant;

/// Maximum combined in-flight host-pending + buffered worker lease records permitted before the
/// worker stops acquiring new drawables and collapses skipped frames into an O(1) range.
#[doc(hidden)] pub const LEASE_REPORT_CAP: usize = 16;

/// Computes remaining worker report permits given `host_in_flight_pending` unconfirmed host draws.
#[cfg_attr(not(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn available_lease_permits(host_in_flight_pending: usize) -> usize {
    LEASE_REPORT_CAP.saturating_sub(host_in_flight_pending)
}

/// Pure eligibility inputs evaluated after `settle_window_frame` before granting a Metal pose lease.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
#[doc(hidden)] pub struct LeaseGateInputs {
    pub single_layer_independent: bool,
    pub is_threaded: bool,
    pub layer_count: usize,
    pub is_animating: bool,
    pub has_armed_pose: bool,
    pub renderer_pose_armed: bool,
    pub has_frame_drawn_hook: bool,
    pub has_stage_or_obs_hook: bool,
    pub is_tracing: bool,
    pub virtual_clock: bool,
    pub has_alpha: bool,
    pub transparent: bool,
    pub hidden: bool,
    pub covered: bool,
    pub minimized: bool,
    pub occluded: bool,
    pub live_resize: bool,
    pub transactional: bool,
    pub compositor_draws_own: bool,
    pub has_pending_captures: bool,
    pub has_corners: bool,
    pub has_native_overlays: bool,
    pub presumes_shown: bool,
    pub cpu_draws: bool,
    pub gpu_lost: bool,
    pub surface_ok: bool,
    pub native_metal: bool,
    pub has_present_hook: bool,
    pub has_pending_ui_work: bool,
}

/// Returns `true` iff every precondition holds and no observer, surface, or lifecycle exclusion
/// requires staying on the standard UI-thread host draw path.
#[inline]
#[doc(hidden)] pub const fn can_grant_lease(g: &LeaseGateInputs) -> bool {
    g.single_layer_independent
        && g.is_threaded
        && g.layer_count == 1
        && g.is_animating
        && g.has_armed_pose
        && g.renderer_pose_armed
        && !g.has_frame_drawn_hook
        && !g.has_stage_or_obs_hook
        && !g.is_tracing
        && !g.virtual_clock
        && !g.has_alpha
        && !g.transparent
        && !g.hidden
        && !g.covered
        && !g.minimized
        && !g.occluded
        && !g.live_resize
        && !g.transactional
        && !g.compositor_draws_own
        && !g.has_pending_captures
        && !g.has_corners
        && !g.has_native_overlays
        && !g.presumes_shown
        && !g.cpu_draws
        && !g.gpu_lost
        && g.surface_ok
        && g.native_metal
        && g.has_present_hook
        && !g.has_pending_ui_work
}

/// One bounded worker-thread presentation record awaiting ordered UI-thread reporting.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum LeaseRecord {
    Drawn {
        frame_id: FrameId,
        drawable_seq: u64,
        translation: Vec2,
        started_at: Instant,
        encoded_at: Instant,
        present_returned: Instant,
    },
    Skipped {
        at: Instant,
        reason: FrameSkip,
    },
}

/// Records and collapsed discard range drained from [`PoseLeaseCore`] on the UI thread.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct LeaseDrainBatch {
    pub records: Vec<LeaseRecord>,
    pub discarded_range: Option<(FrameId, FrameId)>,
    pub last_drawn: Option<(FrameId, Vec2)>,
    pub worker_revoked: bool,
    pub worker_settled: bool,
}

/// Outcome of acquiring the next drawable on the worker thread.
#[doc(hidden)] pub enum LeaseAcquireResult<T> {
    Ready(T),
    Timeout,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Revoke,
}

#[inline]
fn norm_f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

#[doc(hidden)] pub struct LeaseInner<R> {
    pose_state: PoseFastPathState,
    pose_telemetry: PoseTelemetry,
    target_size_px: [u32; 2],
    atlas_epoch: u64,
    binding_epoch: u64,
    last_projection_bits: [u32; 4],
    last_scissor_px: [u32; 4],
    last_translation_bits: [u32; 2],
    last_frame_id: FrameId,
    max_permits: usize,
    reserved_for_host_pending: usize,
    records: Vec<LeaseRecord>,
    discarded_range: Option<(FrameId, FrameId)>,
    last_drawn: Option<(FrameId, Vec2)>,
    worker_revoked: bool,
    worker_settled: bool,
    resources: Option<R>,
}

impl<R> LeaseInner<R> {
    #[inline]
    const fn available_permits(&self) -> usize {
        self.max_permits.saturating_sub(self.reserved_for_host_pending)
    }

    #[inline]
    fn record_discarded(&mut self, id: FrameId) {
        self.discarded_range = Some(match self.discarded_range {
            Some((lo, hi)) => (lo.min(id), hi.max(id)),
            None => (id, id),
        });
    }

    #[inline]
    fn fail_revoke(
        &mut self,
        revoked: &AtomicBool,
        frame_id: FrameId,
        prev_state: PoseFastPathState,
        prev_telemetry: PoseTelemetry,
    ) -> bool {
        self.pose_state = prev_state;
        self.pose_telemetry = prev_telemetry;
        self.worker_revoked = true;
        revoked.store(true, Ordering::Release);
        self.record_discarded(frame_id);
        self.last_frame_id = frame_id;
        false
    }
}

/// Thread-safe, lock-free-revocable single-layer `PoseOnly` lease state shared between `Host` and
/// the `ThreadedPresenter` worker hook.
#[doc(hidden)] pub struct PoseLeaseCore<R = ()> {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub swap_generation: u64,
    revoked: AtomicBool,
    inner: Mutex<LeaseInner<R>>,
}

impl<R: Send> PoseLeaseCore<R> {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn new(
        swap_generation: u64,
        armed: ArmedPoseLayer,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
        initial_projection: [f32; 4],
        initial_scissor_px: [u32; 4],
        initial_translation: Vec2,
        initial_frame_id: FrameId,
        max_permits: usize,
        resources: R,
    ) -> Self {
        let cap = max_permits.min(LEASE_REPORT_CAP);
        Self {
            swap_generation,
            revoked: AtomicBool::new(false),
            inner: Mutex::new(LeaseInner {
                pose_state: PoseFastPathState::Armed(armed),
                pose_telemetry: PoseTelemetry::default(),
                target_size_px,
                atlas_epoch,
                binding_epoch,
                last_projection_bits: initial_projection.map(norm_f32_bits),
                last_scissor_px: initial_scissor_px,
                last_translation_bits: [
                    norm_f32_bits(initial_translation.x),
                    norm_f32_bits(initial_translation.y),
                ],
                last_frame_id: initial_frame_id,
                max_permits: LEASE_REPORT_CAP,
                reserved_for_host_pending: LEASE_REPORT_CAP.saturating_sub(cap),
                records: Vec::with_capacity(cap),
                discarded_range: None,
                last_drawn: None,
                worker_revoked: false,
                worker_settled: false,
                resources: Some(resources),
            }),
        }
    }

    /// Signals revocation lock-free so future worker ticks exit immediately without blocking.
    #[inline]
    #[doc(hidden)] pub fn mark_revoked(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    /// Returns whether revocation has already been signaled by either side.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }

    /// Marks the lease revoked, waits for any in-flight worker acquire/encode/present to exit, and
    /// extracts `R` so the caller drops GPU/surface handles strictly outside `inner` on the UI thread.
    #[doc(hidden)] pub fn revoke(&self) -> Option<R> {
        self.revoked.store(true, Ordering::Release);
        crate::sync::lock_unpoisoned(&self.inner).resources.take()
    }

    /// Updates `reserved_for_host_pending` after `FramePresentReports` drains completed
    /// confirmations, clamped to `max_permits` ([`LEASE_REPORT_CAP`]).
    #[doc(hidden)] pub fn set_reserved_for_host_pending(&self, host_pending: usize) {
        let mut g = crate::sync::lock_unpoisoned(&self.inner);
        g.reserved_for_host_pending = host_pending.min(g.max_permits);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn reserved_for_host_pending(&self) -> usize {
        crate::sync::lock_unpoisoned(&self.inner).reserved_for_host_pending
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn available_permits(&self) -> usize {
        crate::sync::lock_unpoisoned(&self.inner).available_permits()
    }

    /// Atomically moves all buffered records, collapsed discard range, and worker status flags
    /// into `out` while transferring drained records' permits into `reserved_for_host_pending` so
    /// `host_in_flight_pending + queued_lease_records <= LEASE_REPORT_CAP` holds before the UI
    /// thread registers and drains confirmations on `FramePresentReports`.
    #[doc(hidden)] pub fn drain_into(&self, out: &mut LeaseDrainBatch) {
        let mut g = crate::sync::lock_unpoisoned(&self.inner);
        let drained = g.records.len();
        if drained > 0 {
            g.reserved_for_host_pending = g
                .reserved_for_host_pending
                .saturating_add(drained)
                .min(g.max_permits);
            out.records.append(&mut g.records);
        }
        if let Some((lo, hi)) = g.discarded_range.take() {
            out.discarded_range = Some(match out.discarded_range {
                Some((plo, phi)) => (plo.min(lo), phi.max(hi)),
                None => (lo, hi),
            });
        }
        if let Some(last) = g.last_drawn.take() {
            out.last_drawn = Some(last);
        }
        out.worker_revoked |= g.worker_revoked;
        out.worker_settled |= g.worker_settled;
    }

    /// Handles one worker-emitted [`PresentedFrame`]. Returns `true` when the lease consumed the
    /// frame and the coalesced host wake should be suppressed, or `false` to wake the UI thread.
    #[doc(hidden)] pub fn on_frame<T, A, E, P>(
        &self,
        frame: &PresentedFrame,
        now: impl Fn() -> Instant,
        acquire: A,
        encode: E,
        present: P,
    ) -> bool
    where
        A: FnOnce(&R) -> LeaseAcquireResult<(T, Option<u64>)>,
        E: FnOnce(&R, &T, &PosePlan) -> bool,
        P: FnOnce(&R, T),
    {
        if self.revoked.load(Ordering::Acquire) {
            return false;
        }
        let mut g = crate::sync::lock_unpoisoned(&self.inner);
        let inner = &mut *g;
        if self.revoked.load(Ordering::Acquire) || inner.worker_revoked || inner.resources.is_none() {
            return false;
        }
        if frame.frame_id <= inner.last_frame_id {
            return true;
        }
        let prev_state = inner.pose_state.clone();
        let prev_telemetry = inner.pose_telemetry;
        if frame.layers.len() != 1 {
            return inner.fail_revoke(&self.revoked, frame.frame_id, prev_state, prev_telemetry);
        }

        let sample = frame.layers[0];
        let input = PoseFrameInput {
            frame_id: frame.frame_id,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            viewport: frame.viewport,
            dpi_scale: frame.dpi_scale,
            target_size_px: inner.target_size_px,
            atlas_epoch: inner.atlas_epoch,
            binding_epoch: inner.binding_epoch,
            sample,
        };
        let plan = match step_pose_fast_path(
            &mut inner.pose_state,
            PoseFastPathEvent::BeginPose(input),
            &mut inner.pose_telemetry,
        ) {
            PoseFastPathEffect::DrawPose(plan) if plan.chrome_count == 0 => plan,
            _ => return inner.fail_revoke(&self.revoked, frame.frame_id, prev_state, prev_telemetry),
        };

        // Rest / identical-pose guard: never acquire or redraw an unchanged rendered pose.
        let proj_bits = plan.projection.map(norm_f32_bits);
        let tx = sample.snapped_translation;
        let tx_bits = [norm_f32_bits(tx.x), norm_f32_bits(tx.y)];
        if proj_bits == inner.last_projection_bits
            && plan.scissor_px == inner.last_scissor_px
            && tx_bits == inner.last_translation_bits
        {
            inner.pose_state = prev_state;
            inner.pose_telemetry = prev_telemetry;
            inner.record_discarded(frame.frame_id);
            inner.last_frame_id = frame.frame_id;
            if !frame.has_active_motion {
                inner.worker_settled = true;
                return false;
            }
            return true;
        }

        // Permit check strictly BEFORE calling `get_current_texture()`.
        if inner.records.len() >= inner.available_permits() {
            inner.pose_state = prev_state;
            inner.pose_telemetry = prev_telemetry;
            inner.record_discarded(frame.frame_id);
            inner.last_frame_id = frame.frame_id;
            if !frame.has_active_motion {
                inner.worker_settled = true;
            }
            return false;
        }

        let started_at = now();
        let acquired = match inner.resources.as_ref() {
            Some(res) => acquire(res),
            None => {
                inner.pose_state = prev_state;
                inner.pose_telemetry = prev_telemetry;
                return false;
            }
        };
        let (drawable, drawable_seq) = match acquired {
            LeaseAcquireResult::Ready((drawable, Some(seq))) => (drawable, seq),
            LeaseAcquireResult::Ready((drawable, None)) => {
                drop(drawable);
                return inner.fail_revoke(&self.revoked, frame.frame_id, prev_state, prev_telemetry);
            }
            LeaseAcquireResult::Timeout => {
                inner.pose_state = prev_state;
                inner.pose_telemetry = prev_telemetry;
                let at = now();
                let was_empty = inner.records.is_empty();
                inner.records.push(LeaseRecord::Skipped {
                    at,
                    reason: FrameSkip::Timeout,
                });
                inner.record_discarded(frame.frame_id);
                inner.last_frame_id = frame.frame_id;
                return !was_empty && frame.has_active_motion;
            }
            LeaseAcquireResult::Revoke => {
                return inner.fail_revoke(&self.revoked, frame.frame_id, prev_state, prev_telemetry);
            }
        };

        if !inner.resources.as_ref().is_some_and(|res| encode(res, &drawable, &plan)) {
            drop(drawable);
            return inner.fail_revoke(&self.revoked, frame.frame_id, prev_state, prev_telemetry);
        }
        let encoded_at = now();
        if let Some(res) = inner.resources.as_ref() {
            present(res, drawable);
        } else {
            drop(drawable);
            inner.pose_state = prev_state;
            inner.pose_telemetry = prev_telemetry;
            return false;
        }
        let present_returned = now();

        let _ = step_pose_fast_path(
            &mut inner.pose_state,
            PoseFastPathEvent::SubmitSucceeded {
                encoded_frame_id: plan.encoded_frame_id,
            },
            &mut inner.pose_telemetry,
        );
        let was_empty = inner.records.is_empty();
        inner.records.push(LeaseRecord::Drawn {
            frame_id: plan.encoded_frame_id,
            drawable_seq,
            translation: tx,
            started_at,
            encoded_at,
            present_returned,
        });
        inner.last_projection_bits = proj_bits;
        inner.last_scissor_px = plan.scissor_px;
        inner.last_translation_bits = tx_bits;
        inner.last_frame_id = frame.frame_id;
        inner.last_drawn = Some((plan.encoded_frame_id, tx));
        if !frame.has_active_motion {
            inner.worker_settled = true;
        }
        let should_wake =
            was_empty || inner.records.len() >= inner.available_permits() || inner.worker_settled;
        !should_wake
    }
}

/// Emits `on_frame_encoded` for every drained lease record and registers `(drawable_seq, frame_seq)`
/// in `frame_presented` + `bridge` **before** `frame_presented.drain_with` runs, guaranteeing
/// strict `on_frame_encoded(seq)` -> `on_frame_presented(seq)` ordering.
#[doc(hidden)] pub fn apply_lease_drain_records(
    batch: &mut LeaseDrainBatch,
    frame_reports: &mut FrameReports,
    frame_presented: &mut FramePresentReports,
    mut bridge: Option<&mut PresentBridge>,
) {
    let mut drawn_ids = Vec::with_capacity(batch.records.len());
    for record in batch.records.drain(..) {
        match record {
            LeaseRecord::Drawn {
                frame_id,
                drawable_seq,
                translation,
                started_at,
                encoded_at,
                present_returned,
            } => {
                drawn_ids.push(frame_id);
                frame_reports.set_exec_path(FrameExecPath::PoseOnly);
                frame_reports.set_paint_passes(0);
                frame_reports.set_present_meta(
                    Some(frame_id),
                    Some(drawable_seq),
                    Some(translation),
                );
                let frame_seq = frame_reports.drawn_with_present(
                    Some(encoded_at),
                    Some(present_returned),
                    None,
                    started_at,
                    0.0,
                    false,
                );
                if let Some(b) = bridge.as_deref_mut() {
                    b.note_host_frame_encoded_for_id(
                        frame_id,
                        frame_seq,
                        Some(drawable_seq),
                        None,
                    );
                }
                if let Some(seq) = frame_seq {
                    frame_presented.push_pending(drawable_seq, seq);
                }
            }
            LeaseRecord::Skipped { at, reason } => {
                let exec_path = match reason {
                    FrameSkip::Timeout => FrameExecPath::SkippedTimeout,
                    FrameSkip::Covered => FrameExecPath::SkippedCovered,
                    FrameSkip::Surface => FrameExecPath::SkippedSurface,
                    _ => FrameExecPath::Unknown,
                };
                frame_reports.set_exec_path(exec_path);
                frame_reports.skipped_at(reason, at);
            }
        }
    }
    if let Some(b) = bridge {
        if let Some((frame_id, translation)) = batch.last_drawn.take() {
            b.note_lease_frame_presented(frame_id, translation);
        }
        if let Some((lo, hi)) = batch.discarded_range.take() {
            b.mark_discarded_range(lo, hi, &drawn_ids);
        }
    } else {
        batch.last_drawn = None;
        batch.discarded_range = None;
    }
}