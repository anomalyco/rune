//! macOS Metal helper thread and [`Host`] integration for off-thread spatial-node stall redraw.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use rune_gpu::{CurrentSurfaceTexture, MetalSurfaceLease};
use rune_paint::{Instance, SpatialNode};
use rune_present::FrameExecPath;
use rune_render_core::draw::replay::SpatialFrameReplay;

use super::hit::{StallHitHistory, StallPresentedPose};
use super::snapshot::{CommittedSpatialSnapshot, capture_pending_snapshot};
use super::{
    StallFrameRecord, StallGate, StallHandoff, StallLeaseCore, TIMEOUT_RETRY, TurnOutcome,
    WorkerWake, advance_due, off_thread_redraw_enabled, stall_grace, stall_sample_time,
};
use crate::frame::present_time::metal::Log as PresentLog;
use crate::frame::present_time::slot::{self as present_slot, PresentedTimeSlot};
use crate::render::Gpu;
use crate::runtime::paint::spatial::pose::SavedSpatialPose;
use crate::time::Instant;
use crate::window::host::Host;
use crate::window::surface::Presented;

struct ArmedFrame {
    lease: MetalSurfaceLease,
    gpu: Arc<Gpu>,
    replay: SpatialFrameReplay,
    snapshot: Arc<CommittedSpatialSnapshot>,
    present_log: Option<Arc<PresentLog>>,
    has_layer_hook: bool,
    period: Duration,
    /// Lead between main-thread submit time and its display-link target (`anchor`), keeping
    /// worker samples on the same phase as `FrameClock`.
    lead: Duration,
    /// Initial wake-up deadline (`submitted + period + stall_grace(period)`) anchoring the
    /// worker's pacing phase across overrun turns and `TIMEOUT_RETRY` backoffs.
    first_due: Instant,
}

/// Per-window lazy helper thread holding an exclusive, revocable [`MetalSurfaceLease`].
#[derive(Default)]
pub(crate) struct StallPresent {
    core: Option<Arc<StallLeaseCore<ArmedFrame>>>,
    thread: Option<JoinHandle<()>>,
    lease_active: bool,
    last_handoff: Option<StallHandoff>,
    last_revoke_drew: bool,
    revision: u64,
    drain_scratch: Vec<StallFrameRecord>,
    hit_history: Option<StallHitHistory>,
}

impl StallPresent {
    fn ensure_worker(&mut self) -> Option<&Arc<StallLeaseCore<ArmedFrame>>> {
        if self.core.is_none() {
            let core = Arc::new(StallLeaseCore::new());
            let worker_core = Arc::clone(&core);
            let handle = std::thread::Builder::new()
                .name("rune-stall-present".to_owned())
                .spawn(move || worker_loop(worker_core))
                .ok()?;
            self.core = Some(core);
            self.thread = Some(handle);
        }
        self.core.as_ref()
    }

    fn arm(&mut self, frame: ArmedFrame, first_due: Instant) -> bool {
        let Some(core) = self.ensure_worker() else {
            return false;
        };
        let _ = core.arm(frame, first_due);
        self.lease_active = true;
        true
    }

    fn next_revision(&mut self) -> u64 {
        self.revision = self.revision.wrapping_add(1).max(1);
        self.revision
    }

    fn shutdown(&mut self) -> super::RevokeOutcome {
        self.lease_active = false;
        self.last_handoff = None;
        self.hit_history = None;
        let outcome = self
            .core
            .take()
            .map_or_else(super::RevokeOutcome::default, |c| c.begin_shutdown());
        if let Some(handle) = self.thread.take() {
            handle.join().ok();
        }
        outcome
    }
}

impl Drop for StallPresent {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[derive(Default)]
struct WorkerScratch {
    nodes: Vec<SpatialNode>,
    quads: Vec<Instance>,
    quad_buf: Option<(rune_gpu::Buffer, usize)>,
    last_sample_at: Option<Instant>,
    retry_pending: bool,
}

impl WorkerScratch {
    fn reset_epoch(&mut self) {
        self.nodes.clear();
        self.quads.clear();
        self.last_sample_at = None;
        self.retry_pending = false;
    }
}

fn worker_loop(core: Arc<StallLeaseCore<ArmedFrame>>) {
    // Match the main thread and `present_worker` QoS so `wait_timeout` is not pushed late by
    // default-QoS timer coalescing or efficiency-core scheduling while covering an active stall.
    crate::platform::macos::launch::interactive();
    let mut scratch = WorkerScratch::default();
    let mut last_gpu_ptr = 0usize;
    let mut last_epoch = 0u64;
    loop {
        let (epoch, due, armed) = match core.wait_next() {
            WorkerWake::Run {
                epoch,
                due,
                payload,
            } => (epoch, due, payload),
            WorkerWake::Shutdown => break,
        };
        if epoch != last_epoch {
            scratch.reset_epoch();
            last_epoch = epoch;
        }
        let gpu_ptr = Arc::as_ptr(&armed.gpu).addr();
        if gpu_ptr != last_gpu_ptr {
            scratch.quad_buf = None;
            last_gpu_ptr = gpu_ptr;
        }
        let outcome = rune_objc::autoreleasepool(|| {
            run_one_frame(&core, epoch, due, &armed, &mut scratch)
        });
        // Drop the worker's `Arc<ArmedFrame>` before finishing the turn so the main thread is
        // guaranteed no lingering `MetalSurfaceLease` clone remains once `revoke()` returns.
        rune_objc::autoreleasepool(|| drop(armed));
        core.finish_turn(epoch, outcome);
    }
}

fn run_one_frame(
    core: &StallLeaseCore<ArmedFrame>,
    epoch: u64,
    due: Instant,
    armed: &ArmedFrame,
    scratch: &mut WorkerScratch,
) -> TurnOutcome {
    if core.epoch() != epoch || armed.gpu.is_lost() {
        return TurnOutcome::Disarm {
            wrote_gpu: false,
            record: None,
        };
    }
    let started = crate::time::now();
    let sample_at = stall_sample_time(
        armed.snapshot.anchor,
        armed.period,
        started,
        armed.lead,
        scratch.last_sample_at,
    );
    let Some(flat) = armed
        .snapshot
        .flatten_with_quads_at(sample_at, &mut scratch.nodes, &mut scratch.quads)
    else {
        return TurnOutcome::Disarm {
            wrote_gpu: false,
            record: None,
        };
    };
    let done = flat.all_settled || flat.at_horizon;
    if !flat.changed && !scratch.retry_pending {
        return if done {
            TurnOutcome::Disarm {
                wrote_gpu: false,
                record: None,
            }
        } else {
            TurnOutcome::Continue {
                next_due: advance_due(armed.first_due, armed.period, started.max(due)),
                wrote_gpu: false,
                record: None,
            }
        };
    }

    let frame = match armed.lease.get_current_texture() {
        CurrentSurfaceTexture::Success(tex) | CurrentSurfaceTexture::Suboptimal(tex) => tex,
        CurrentSurfaceTexture::Timeout => {
            // `flatten_with_quads_at` already replaced `scratch.nodes`/`quads`, so keep retrying
            // this pose even when the next wake-up snaps to the same refresh-grid instant.
            scratch.retry_pending = true;
            return TurnOutcome::Continue {
                next_due: crate::time::now() + TIMEOUT_RETRY,
                wrote_gpu: false,
                record: None,
            };
        }
        CurrentSurfaceTexture::Occluded
        | CurrentSurfaceTexture::Outdated
        | CurrentSurfaceTexture::Lost
        | CurrentSurfaceTexture::Validation => {
            return TurnOutcome::Disarm {
                wrote_gpu: false,
                record: None,
            };
        }
    };
    scratch.retry_pending = false;

    // Claim the swizzled `nextDrawable` sequence immediately so it never leaks to the next
    // main-thread frame if we abort or discard below.
    let drawable_seq = if armed.has_layer_hook {
        armed.present_log.as_ref().and_then(|log| log.acquired())
    } else {
        None
    };

    if core.epoch() != epoch || armed.gpu.is_lost() {
        drop(frame);
        return TurnOutcome::Disarm {
            wrote_gpu: false,
            record: None,
        };
    }

    let tex_size = frame.texture.size();
    if (tex_size.width, tex_size.height) != armed.replay.size
        || frame.texture.format() != armed.replay.format
    {
        drop(frame);
        return TurnOutcome::Disarm {
            wrote_gpu: false,
            record: None,
        };
    }

    let view = frame
        .texture
        .create_view(&rune_gpu::TextureViewDescriptor::default());
    let cb = armed.replay.encode(
        &armed.gpu.device,
        &armed.gpu.queue,
        &view,
        &scratch.nodes,
        &scratch.quads,
        &mut scratch.quad_buf,
    );
    drop(view);
    let _ = armed.gpu.queue.submit([cb]);
    let encoded = crate::time::now();
    if armed.gpu.is_lost() {
        drop(frame);
        return TurnOutcome::Disarm {
            wrote_gpu: true,
            record: None,
        };
    }
    let presented_slot = (armed.snapshot.rows.len() > 1).then(|| {
        let slot = Arc::new(PresentedTimeSlot::default());
        present_slot::attach(&frame, Arc::clone(&slot)).then_some(slot)
    }).flatten();
    let presented = armed.lease.present_scheduled(frame);
    let present_returned = crate::time::now();
    if presented {
        scratch.last_sample_at = Some(sample_at);
    }
    let record = presented.then_some(StallFrameRecord {
        drawable_seq,
        started,
        encoded,
        present_returned,
        sample_at,
        presented_slot,
    });

    if done || !presented || core.epoch() != epoch {
        TurnOutcome::Disarm {
            wrote_gpu: true,
            record,
        }
    } else {
        TurnOutcome::Continue {
            next_due: advance_due(armed.first_due, armed.period, present_returned.max(due)),
            wrote_gpu: true,
            record,
        }
    }
}

impl Host {
    /// Arms off-thread spatial-node redraw for the frame that just finished presenting, when
    /// eligible and at least one spatial scope has an active analytic motion track.
    pub(crate) fn maybe_arm_stall_present(
        &mut self,
        submitted: Instant,
        corners: f32,
        transactional: bool,
        live_resize: bool,
        hidden_frame: bool,
    ) {
        if self.stall_present.lease_active {
            self.revoke_stall_present();
        }
        // A new main-thread frame just finished presenting, superseding any prior stall poses.
        self.stall_present.hit_history = None;
        let enabled = off_thread_redraw_enabled();
        if !enabled {
            return;
        }
        let (Some(l), Some((gpu, renderer))) = (self.win.as_ref(), self.gpu.as_ref()) else {
            return;
        };
        let Some(surface) = l.surface.as_ref() else {
            return;
        };
        let rt = self.app.rt();
        let (mat_draws, _) = crate::window::shell_hooks::system_material_present_draws(rt);
        let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(rt);
        let has_native_overlays = !mat_draws.is_empty()
            || !nv_draws.is_empty()
            || !rt.paint.host_dot_cycles().is_empty()
            || !rt.paint.host_carets().is_empty();
        let gate = StallGate {
            enabled,
            shown: self.life.shown(),
            uncovered: self.life.uncovered(),
            minimized: l.minimized(),
            finished: self.life.finished(),
            hidden_frame,
            live_resize,
            transactional: transactional || l.native.materials.presents_with_transaction(),
            surface_ok: l.surface_ok,
            cpu_draws: l.native.mode.cpu_draws(),
            gpu_lost: gpu.is_lost(),
            has_compositor: self.app.has_compositor(),
            has_offscreen_pass: l.has_offscreen_pass(),
            has_corners: corners > 0.0 && l.corners.as_ref().is_some_and(|c| c.is_prepared()),
            has_native_overlays,
            virtual_clock: self.virtual_clock_enabled(),
            window_moving: self.window_motion_moving() || self.window_motion_pending(),
            needs_commit: rt.needs_commit(),
            has_pending_captures: rt.has_pending_frame_captures(),
            has_pending_after_presented: rt.has_pending_after_presented(),
            has_surfaces: !rt.surfaces.is_empty(),
            async_pipelines_pending: renderer.async_pipelines_pending(),
        };
        if !gate.eligible() {
            return;
        }
        let anchor = self.clock.last();
        let rev = self.stall_present.next_revision();
        let size = (l.config.width, l.config.height);
        let vp = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let Some(pending) = capture_pending_snapshot(rt, anchor, rev, vp) else {
            return;
        };
        let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
        let Some(replay) = renderer.core.capture_spatial_replay(
            l.config.format,
            size,
            clear,
            &pending.rect_overrides,
        ) else {
            return;
        };
        let Some(snapshot) = pending.bind_replay_quads(&replay.quad_slots) else {
            return;
        };
        let snapshot = Arc::new(snapshot);
        let hit_history = (snapshot.rows.len() > 1)
            .then(|| rt.spatial_pose_stamp())
            .flatten()
            .map(|stamp| StallHitHistory::new(stamp, Arc::clone(&snapshot)));
        let period = l
            .native
            .pacing
            .as_ref()
            .map_or(Duration::from_micros(16_667), |p| p.hw_period())
            .clamp(Duration::from_millis(2), Duration::from_millis(100));
        let lead = anchor.saturating_duration_since(submitted).min(period);
        let first_due = submitted + period + stall_grace(period);
        let has_layer_hook = l.native.present.is_some();
        let present_log = l.native.present_log.clone();
        let lease = surface.lease();
        let gpu_arc = Arc::clone(gpu);
        self.stall_present.last_handoff = Some(StallHandoff {
            anchor,
            period,
            lead,
            last_sample_at: None,
        });
        let _ = rune_gpu::set_metal_surface_off_main_lease(surface, true);
        let armed = self.stall_present.arm(
            ArmedFrame {
                lease,
                gpu: gpu_arc,
                replay,
                snapshot,
                present_log,
                has_layer_hook,
                period,
                lead,
                first_due,
            },
            first_due,
        );
        if armed {
            self.stall_present.hit_history = hit_history;
        } else {
            self.stall_present.last_handoff = None;
            let _ = rune_gpu::set_metal_surface_off_main_lease(surface, false);
        }
    }

    /// Whether an off-thread stall-present lease is currently armed for this window.
    #[inline]
    pub(crate) fn stall_present_active(&self) -> bool {
        self.stall_present.lease_active
    }

    /// Revokes any active off-thread stall lease and returns the armed frame's refresh-grid
    /// [`StallHandoff`] when the worker actually wrote at least one stall frame.
    pub(crate) fn revoke_stall_present_for_draw(&mut self) -> Option<StallHandoff> {
        self.stall_present.last_revoke_drew = false;
        self.revoke_stall_present();
        if self.stall_present.last_revoke_drew {
            self.stall_present.last_handoff.take()
        } else {
            None
        }
    }

    /// Revokes any active off-thread stall lease, waits for an in-flight worker frame to finish
    /// `wait_until_scheduled`, clears `off_main_lease`, invalidates the renderer's `spatial_buf`
    /// shadow if the worker drew, and registers any worker-presented drawables.
    pub(crate) fn revoke_stall_present(&mut self) {
        if !self.stall_present.lease_active {
            return;
        }
        self.stall_present.lease_active = false;
        let outcome = match self.stall_present.core.as_ref() {
            Some(core) => core.revoke(),
            None => return,
        };
        if let Some(surface) = self.win.as_ref().and_then(|w| w.surface.as_ref()) {
            let _ = rune_gpu::set_metal_surface_off_main_lease(surface, false);
        }
        if outcome.drew_any {
            self.stall_present.last_revoke_drew = true;
            if let Some((_, renderer)) = self.gpu.as_mut() {
                renderer.core.invalidate_spatial_gpu_shadow();
            }
            if let Some(w) = self.win.as_mut() {
                w.damage.reset();
                Presented::invalidate(&mut w.presented);
            }
        }
        if !outcome.records.is_empty() {
            self.apply_stall_present_records(&outcome.records);
        }
        // Drop the snapshot immediately on the common unstalled path; keep it only when the worker
        // actually presented a frame so queued pointer events hit-test against what was on screen.
        if self.stall_present.hit_history.as_ref().is_some_and(StallHitHistory::is_empty) {
            self.stall_present.hit_history = None;
        }
    }

    /// Revokes any active lease and joins the helper thread (called before destroying the window,
    /// surface, or GPU device).
    pub(crate) fn shutdown_stall_present(&mut self) {
        if self.stall_present.core.is_none() && self.stall_present.thread.is_none() {
            return;
        }
        let outcome = self.stall_present.shutdown();
        if let Some(surface) = self.win.as_ref().and_then(|w| w.surface.as_ref()) {
            let _ = rune_gpu::set_metal_surface_off_main_lease(surface, false);
        }
        if outcome.drew_any {
            if let Some((_, renderer)) = self.gpu.as_mut() {
                renderer.core.invalidate_spatial_gpu_shadow();
            }
            if let Some(w) = self.win.as_mut() {
                w.damage.reset();
                Presented::invalidate(&mut w.presented);
            }
        }
    }

    /// Drains any buffered worker-presented drawable records into `frame_reports` and
    /// `frame_presented` without revoking the lease.
    pub(crate) fn drain_stall_present_records(&mut self) {
        let Some(core) = self.stall_present.core.as_ref() else {
            return;
        };
        let mut scratch = std::mem::take(&mut self.stall_present.drain_scratch);
        scratch.clear();
        core.drain_records(&mut scratch);
        if !scratch.is_empty() {
            self.apply_stall_present_records(&scratch);
            scratch.clear();
        }
        self.stall_present.drain_scratch = scratch;
    }

    /// Temporarily applies the off-thread stall-frame spatial pose that was visible at the current
    /// input event's arrival timestamp, returning the saved committed pose to restore immediately
    /// after hit-testing. Zero locks and zero allocations when no stall frame was presented.
    pub(crate) fn enter_stall_hit_pose(&mut self) -> Option<SavedSpatialPose> {
        self.stall_present.hit_history.as_ref()?;
        if self
            .stall_present
            .core
            .as_ref()
            .is_some_and(|core| core.has_pending_records())
        {
            self.drain_stall_present_records();
        }
        let history = self.stall_present.hit_history.as_mut()?;
        if history.is_empty() {
            return None;
        }
        let rt = self.app.rt_mut();
        if rt.spatial_pose_stamp() != Some(history.stamp) {
            self.stall_present.hit_history = None;
            return None;
        }
        history.apply_to(rt, crate::input::time::current(), present_slot::media_clock)
    }

    fn apply_stall_present_records(&mut self, records: &[StallFrameRecord]) {
        for rec in records {
            if let Some(handoff) = self.stall_present.last_handoff.as_mut() {
                handoff.last_sample_at = Some(
                    handoff
                        .last_sample_at
                        .map_or(rec.sample_at, |prev| prev.max(rec.sample_at)),
                );
            }
            if let Some(drawable_seq) = rec.drawable_seq {
                let frame_seq = self.frame_reports.drawn_buffered(
                    rec.started,
                    rec.encoded,
                    rec.present_returned,
                    FrameExecPath::PoseOnly,
                    0,
                    (None, Some(drawable_seq), None),
                );
                if let Some(frame_seq) = frame_seq {
                    self.frame_presented
                        .push_pending(drawable_seq, frame_seq);
                }
            }
            if let Some(history) = self.stall_present.hit_history.as_mut() {
                history.push(StallPresentedPose {
                    sample_at: rec.sample_at,
                    fallback_visible_at: rec.present_returned.max(rec.sample_at),
                    presented_slot: rec.presented_slot.clone(),
                });
            }
        }
    }
}
