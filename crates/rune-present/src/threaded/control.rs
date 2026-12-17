//! Producer-side submission API for [`ThreadedPresenter`]: snapshots, patches, and control commands.

use rune_core::sync::lock_unpoisoned;
use rune_core::time::Instant;

use super::{Command, SubmitError, ThreadedPacing, ThreadedPresenter, push_bounded_control};
use crate::patch::{ScenePatch, SceneSnapshot};
use crate::types::{DeviceGeneration, FrameId, SurfaceGeneration};

impl ThreadedPresenter {
    /// Submits a full authoritative [`SceneSnapshot`], superseding earlier queued snapshots,
    /// incremental patches, overflow markers, and pending `AdvanceTo` steps.
    pub fn submit_snapshot(&self, snapshot: SceneSnapshot, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        guard.queue.retain(|cmd| {
            !matches!(
                cmd,
                Command::Snapshot { .. }
                    | Command::Patch { .. }
                    | Command::Overflow
                    | Command::AdvanceTo { .. }
            )
        });
        guard.pending_patches = 0;
        guard.queue.push_back(Command::Snapshot { snapshot, now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    /// Submits an incremental [`ScenePatch`] over the bounded channel.
    ///
    /// When the queue is full, contiguous property-only patches coalesce into the tail patch.
    /// Structural deltas are NEVER dropped silently: if the queue cannot fit a non-coalesceable
    /// patch, queued incremental patches are cleared, an in-order overflow barrier is appended,
    /// and [`SubmitError::ChannelFullNeedsSnapshot`] is returned.
    pub fn submit_patch(&self, patch: ScenePatch, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        if guard.pending_patches >= guard.channel_capacity {
            let coalesced = match guard.queue.back_mut() {
                Some(Command::Patch {
                    patch: tail,
                    now_s: tail_t,
                }) => {
                    if tail.try_coalesce_property_only(patch).is_ok() {
                        *tail_t = match (tail_t.is_finite(), now_s.is_finite()) {
                            (true, true) => (*tail_t).max(now_s),
                            (false, true) => now_s,
                            _ => *tail_t,
                        };
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if coalesced {
                self.inbox.wake.notify_one();
                return Ok(());
            }
            guard
                .queue
                .retain(|cmd| !matches!(cmd, Command::Patch { .. }));
            guard.pending_patches = 0;
            if !matches!(guard.queue.back(), Some(Command::Overflow)) {
                guard.queue.push_back(Command::Overflow);
            }
            self.inbox.wake.notify_one();
            return Err(SubmitError::ChannelFullNeedsSnapshot);
        }
        guard.pending_patches += 1;
        guard.queue.push_back(Command::Patch { patch, now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    /// Advances scheduled ticks up to `now_s` on the presenter thread (primarily for deterministic
    /// [`ThreadedPacing::Manual`] equivalence checks). Consecutive calls coalesce to `max(now_s)`.
    pub fn advance_to(&self, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        if !now_s.is_finite() {
            return Ok(());
        }
        if let Some(Command::AdvanceTo { now_s: prev }) = guard.queue.back_mut() {
            *prev = prev.max(now_s);
            self.inbox.wake.notify_one();
            return Ok(());
        }
        push_bounded_control(&mut guard.queue, Command::AdvanceTo { now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub fn notify_surface_changed(
        &self,
        surface_gen: SurfaceGeneration,
    ) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        for cmd in guard.queue.iter_mut().rev() {
            if let Command::SurfaceChanged { surface_gen: prev } = cmd {
                *prev = (*prev).max(surface_gen);
                self.inbox.wake.notify_one();
                return Ok(());
            }
        }
        guard
            .queue
            .push_back(Command::SurfaceChanged { surface_gen });
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub fn notify_device_lost(&self, device_gen: DeviceGeneration) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        for cmd in guard.queue.iter_mut().rev() {
            if let Command::DeviceLost { device_gen: prev } = cmd {
                *prev = (*prev).max(device_gen);
                self.inbox.wake.notify_one();
                return Ok(());
            }
        }
        guard.queue.push_back(Command::DeviceLost { device_gen });
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub fn set_frame_target_present(
        &self,
        frame_id: FrameId,
        target_present_s: f64,
    ) -> Result<(), SubmitError> {
        self.push_control(Command::SetTargetPresent {
            frame_id,
            target_present_s,
        })
    }

    /// Opt-in bridge stamping `frame_id`'s predicted scanout target from
    /// [`crate::timing::encoded::FrameEncoded::presents_at`], deriving `epoch` from `DisplayClock`.
    pub fn record_frame_encoded_target(
        &self,
        frame_id: FrameId,
        encoded: &crate::timing::encoded::FrameEncoded,
    ) -> Result<bool, SubmitError> {
        let ThreadedPacing::DisplayClock { epoch } = self.pacing else {
            return Ok(false);
        };
        let Some(target) = encoded.presents_at() else {
            return Ok(false);
        };
        let target_s = target.saturating_duration_since(epoch).as_secs_f64();
        self.set_frame_target_present(frame_id, target_s)?;
        Ok(true)
    }

    pub fn confirm_presented(
        &self,
        frame_id: FrameId,
        actual_present_s: f64,
    ) -> Result<(), SubmitError> {
        self.push_control(Command::ConfirmPresented {
            frame_id,
            actual_present_s,
        })
    }

    pub fn mark_discarded(&self, frame_id: FrameId) -> Result<(), SubmitError> {
        self.push_control(Command::MarkDiscarded { frame_id })
    }

    /// Resizes the hit-test history ring (clamped to `1..=MAX_HISTORY_CAPACITY`).
    pub fn set_history_capacity(&self, capacity: usize) -> Result<(), SubmitError> {
        self.push_control(Command::SetHistoryCapacity { capacity })
    }

    /// Explicitly retires GPU in-flight resource fences for all frames `<= frame_id`.
    pub fn retire_gpu_frame(&self, frame_id: FrameId) -> Result<(), SubmitError> {
        self.push_control(Command::RetireGpuFrame { frame_id })
    }

    /// Records a host-reported GPU execution duration in milliseconds.
    pub fn record_gpu_ms(&self, gpu_ms: f64) -> Result<(), SubmitError> {
        self.push_control(Command::RecordGpuMs { gpu_ms })
    }

    /// Opt-in bridge ingesting [`crate::timing::presented::FramePresented`] feedback using `DisplayClock`'s epoch.
    ///
    /// Leaves the frame [`crate::FrameStatus::Submitted`] when `presented.presented_at()` is `None`
    /// (does NOT auto-discard, since DXGI can omit overwritten timestamps on displayed frames).
    /// Returns `Ok(false)` on `Manual` pacing or absent timestamps.
    pub fn record_platform_present(
        &self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
    ) -> Result<bool, SubmitError> {
        let ThreadedPacing::DisplayClock { epoch } = self.pacing else {
            return Ok(false);
        };
        self.record_platform_present_with_epoch(frame_id, presented, epoch)
    }

    /// Variant of [`Self::record_platform_present`] taking an explicit monotonic `epoch` (useful
    /// when pacing with [`ThreadedPacing::Manual`]).
    pub fn record_platform_present_with_epoch(
        &self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
        epoch: Instant,
    ) -> Result<bool, SubmitError> {
        match presented.presented_at() {
            Some(actual) => {
                let actual_s = actual.saturating_duration_since(epoch).as_secs_f64();
                self.confirm_presented(frame_id, actual_s)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn push_control(&self, cmd: Command) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        push_bounded_control(&mut guard.queue, cmd);
        self.inbox.wake.notify_one();
        Ok(())
    }
}
