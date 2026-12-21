//! Presenter worker thread loop, RAII panic exit guard, and O(1) incremental mirror publication.

use std::sync::Arc;
use std::time::Duration;

use rune_core::sync::lock_unpoisoned;
use rune_core::time::now;

use super::engine::PresenterEngine;
use super::feedback::{
    MAX_FEEDBACK_QUEUE, MAX_RELEASED_FENCES, PresenterFeedback, push_feedback_bounded,
};
use super::frame::PresentedFrame;
use super::machine::PresentState;
use super::threaded::{Command, FrameObserver, Inbox, Published, ThreadedPacing};
use super::types::ResourceFence;

/// Maximum single `Condvar::wait_timeout` duration (`4_294_967_294` ms ≈ `49.71` days): 1 ms below
/// `u32::MAX` ms so Windows `dur2timeout` (which maps `>= u32::MAX` ms to `INFINITE` and rounds
/// sub-millisecond nanoseconds up) always waits finitely. `run_worker` recomputes the remaining
/// duration on wake for deadlines farther than `49.71` days away.
const MAX_WAKE_WAIT: Duration = Duration::from_millis((u32::MAX - 1) as u64);

#[inline]
fn clamp_wait_duration(remaining_s: f64) -> Duration {
    Duration::try_from_secs_f64(remaining_s.clamp(0.0, MAX_WAKE_WAIT.as_secs_f64()))
        .unwrap_or(Duration::ZERO)
        .min(MAX_WAKE_WAIT)
}

/// RAII guard ensuring any worker-thread exit (including a panic inside `FrameObserver`) marks
/// both `inbox` and `published` stopped and wakes every waiting `sync()` call without ever
/// holding both locks simultaneously.
struct WorkerExitGuard<'a> {
    inbox: &'a Inbox,
    published: &'a Published,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        {
            let mut guard = lock_unpoisoned(&self.inbox.state);
            guard.shutdown = true;
        }
        self.inbox.wake.notify_all();
        {
            let mut guard = lock_unpoisoned(&self.published.state);
            guard.stopped = true;
            guard.state = PresentState::Stopped;
        }
        self.published.changed.notify_all();
    }
}

pub(super) fn run_worker(
    mut engine: PresenterEngine,
    pacing: ThreadedPacing,
    inbox: &Inbox,
    published: &Published,
    mut on_frame: Option<FrameObserver>,
) {
    let _exit_guard = WorkerExitGuard { inbox, published };
    let mut batch = Vec::new();
    let mut emitted_frames: Vec<Arc<PresentedFrame>> = Vec::new();
    let mut publish_feedback: Vec<PresenterFeedback> = Vec::new();
    let mut publish_fences: Vec<ResourceFence> = Vec::new();
    let mut worker_wakeups = 0u64;

    loop {
        let (shutting_down, due_tick) = {
            let mut guard = lock_unpoisoned(&inbox.state);
            loop {
                if guard.shutdown {
                    break (true, None);
                }
                if !guard.queue.is_empty() {
                    batch.extend(guard.queue.drain(..));
                    guard.pending_patches = 0;
                    break (false, None);
                }
                match (pacing, engine.next_wake()) {
                    (ThreadedPacing::DisplayClock { epoch }, Some((attempt, due_s))) => {
                        let cur_s = now().saturating_duration_since(epoch).as_secs_f64();
                        if !due_s.is_finite() || cur_s + 1e-6 >= due_s {
                            break (false, Some((attempt, cur_s)));
                        }
                        let wait = clamp_wait_duration(due_s - cur_s);
                        let (next_guard, _) = match inbox.wake.wait_timeout(guard, wait) {
                            Ok(pair) => pair,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        guard = next_guard;
                    }
                    // Settled / uninitialized / manual mode: sleep indefinitely (zero idle wakeups).
                    _ => {
                        guard = match inbox.wake.wait(guard) {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                    }
                }
            }
        };

        if shutting_down {
            engine.shutdown();
            publish_state(
                &mut engine,
                published,
                worker_wakeups,
                None,
                true,
                &mut publish_feedback,
                &mut publish_fences,
            );
            break;
        }

        worker_wakeups = worker_wakeups.saturating_add(1);
        let mut highest_sync: Option<u64> = None;
        let mut pending_patch_time: Option<f64> = None;

        for cmd in batch.drain(..) {
            if !matches!(cmd, Command::Patch { .. })
                && let Some(pt) = pending_patch_time.take()
                && let Some(frame) = engine.flush_deferred_frame(pt)
            {
                emitted_frames.push(frame);
            }
            match cmd {
                Command::Snapshot { snapshot, now_s } => {
                    if let Some(frame) = engine.apply_snapshot(snapshot, now_s) {
                        emitted_frames.push(frame);
                    }
                }
                Command::Patch { patch, now_s } => {
                    // Defer frame sampling across consecutive patches in the same drained batch
                    // so burst updates emit one PresentedFrame instead of one per patch.
                    if engine.apply_patch(patch, now_s, false).is_ok() {
                        pending_patch_time = Some(now_s);
                    }
                }
                Command::Overflow => {
                    engine.handle_channel_overflow();
                }
                Command::AdvanceTo { now_s } => {
                    emitted_frames.extend(engine.advance_to(now_s));
                }
                Command::SurfaceChanged { surface_gen } => {
                    engine.notify_surface_changed(surface_gen);
                }
                Command::DeviceLost { device_gen } => {
                    engine.notify_device_lost(device_gen);
                }
                Command::ConfirmPresented {
                    frame_id,
                    actual_present_s,
                } => {
                    let _ = engine.confirm_presented(frame_id, actual_present_s);
                }
                Command::MarkDiscarded { frame_id } => {
                    let _ = engine.mark_discarded(frame_id);
                }
                Command::SetTargetPresent {
                    frame_id,
                    target_present_s,
                } => {
                    let _ = engine.set_frame_target_present(frame_id, target_present_s);
                }
                Command::RetireGpuFrame { frame_id } => {
                    engine.retire_gpu_frame(frame_id);
                }
                Command::RecordGpuMs { gpu_ms } => {
                    engine.record_gpu_ms(gpu_ms);
                }
                Command::SetHistoryCapacity { capacity } => {
                    engine.set_history_capacity(capacity);
                }
                Command::Sync { ticket } => {
                    highest_sync = Some(highest_sync.map_or(ticket, |prev| prev.max(ticket)));
                }
            }
        }

        if let Some(pt) = pending_patch_time.take()
            && let Some(frame) = engine.flush_deferred_frame(pt)
        {
            emitted_frames.push(frame);
        }

        if let Some((attempt, tick_s)) = due_tick {
            if let Some(frame) = engine.tick(attempt, tick_s) {
                emitted_frames.push(frame);
            }
        } else if let ThreadedPacing::DisplayClock { epoch } = pacing
            && let Some((attempt, due_s)) = engine.next_wake()
        {
            // Check due ticks after draining burst commands so steady message streams never starve
            // display-paced presentation.
            let cur_s = now().saturating_duration_since(epoch).as_secs_f64();
            if (!due_s.is_finite() || cur_s + 1e-6 >= due_s)
                && let Some(frame) = engine.tick(attempt, cur_s)
            {
                emitted_frames.push(frame);
            }
        }

        // Notify observer callbacks with ZERO internal mutexes held before advancing `sync_done`.
        if let Some(cb) = on_frame.as_mut() {
            for frame in &emitted_frames {
                cb(frame);
            }
        }
        emitted_frames.clear();
        if batch.capacity() > 256 {
            batch.shrink_to(64);
        }
        if emitted_frames.capacity() > 64 {
            emitted_frames.shrink_to(16);
        }

        publish_state(
            &mut engine,
            published,
            worker_wakeups,
            highest_sync,
            false,
            &mut publish_feedback,
            &mut publish_fences,
        );
    }
}

#[inline]
pub(crate) fn reset_publish_scratch<T>(buf: &mut Vec<T>) {
    buf.clear();
    if buf.capacity() > 64 {
        buf.shrink_to(64);
    }
}

fn publish_state(
    engine: &mut PresenterEngine,
    published: &Published,
    worker_wakeups: u64,
    highest_sync: Option<u64>,
    stopped: bool,
    new_feedback: &mut Vec<PresenterFeedback>,
    new_fences: &mut Vec<ResourceFence>,
) {
    engine.drain_feedback_and_fences_into(new_feedback, new_fences);

    let mut retired_targets = None;
    {
        let mut guard = lock_unpoisoned(&published.state);
        guard.state = *engine.state();
        for delta in engine.drain_ring_deltas() {
            guard.history.apply_delta(delta);
        }
        let next_targets_gen = engine.targets_gen();
        if guard.targets_gen != next_targets_gen {
            retired_targets = Some(std::mem::replace(
                &mut guard.targets,
                Arc::clone(engine.targets_arc()),
            ));
            guard.targets_gen = next_targets_gen;
        }
        guard.stats = engine.stats().clone();
        guard.active_fences = engine.active_fence_count();
        guard.worker_wakeups = worker_wakeups;
        if !new_fences.is_empty() {
            guard.released_fences.push_filtering(
                std::mem::take(new_fences),
                MAX_RELEASED_FENCES,
                |f| engine.fence_ref_count(f) == 0,
            );
        }
        // Filter out any previously buffered released token that a newer snapshot/patch re-pinned.
        guard
            .released_fences
            .retain(|f| engine.fence_ref_count(f) == 0, MAX_RELEASED_FENCES);
        for item in new_feedback.drain(..) {
            push_feedback_bounded(&mut guard.feedback, item, MAX_FEEDBACK_QUEUE);
        }
        if let Some(ticket) = highest_sync {
            guard.sync_done = guard.sync_done.max(ticket);
        }
        if stopped {
            guard.stopped = true;
        }
    }
    // `ThreadedPresenter::sync` is the sole waiter and only checks `sync_done` and `stopped`.
    if highest_sync.is_some() || stopped {
        published.changed.notify_all();
    }
    drop(retired_targets);
    reset_publish_scratch(new_feedback);
    reset_publish_scratch(new_fences);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{MAX_WAKE_WAIT, clamp_wait_duration};

    #[test]
    fn clamp_wait_duration_handles_bounds_and_non_finite() {
        assert_eq!(MAX_WAKE_WAIT.as_millis(), u128::from(u32::MAX - 1));
        assert_eq!(MAX_WAKE_WAIT.subsec_nanos() % 1_000_000, 0);
        assert_eq!(clamp_wait_duration(-5.0), Duration::ZERO);
        assert_eq!(clamp_wait_duration(-0.0), Duration::ZERO);
        assert_eq!(clamp_wait_duration(0.0), Duration::ZERO);
        assert_eq!(clamp_wait_duration(0.5), Duration::from_millis(500));
        assert_eq!(clamp_wait_duration(30.0), Duration::from_secs(30));
        for input in [
            MAX_WAKE_WAIT.as_secs_f64(),
            4_294_967.293_9,
            4_294_967.294,
            4_294_967.295,
            31_536_000.0,
            1e12,
            f64::INFINITY,
        ] {
            let d = clamp_wait_duration(input);
            assert!(d <= MAX_WAKE_WAIT);
            assert!(d >= Duration::from_secs(4_294_967));
            if d.as_millis() == u128::from(u32::MAX - 1) {
                assert_eq!(d.subsec_nanos() % 1_000_000, 0);
            }
            let rounded_ms = d.as_millis() + u128::from(d.subsec_nanos() % 1_000_000 != 0);
            assert!(rounded_ms < u128::from(u32::MAX));
        }
        assert_eq!(clamp_wait_duration(f64::NEG_INFINITY), Duration::ZERO);
        assert_eq!(clamp_wait_duration(f64::NAN), Duration::ZERO);
    }
}
