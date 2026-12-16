//! Decode-completion and canonical-follower finalization for [`Image`].

use std::sync::Arc;

use super::Image;
use crate::{DecodeFailure, Decoded, DecodedSlot, ReadyNotifyGuard};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::State;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) type FollowerWake = (ReadyNotifyGuard, Option<rune_core::Waker>);

/// Owns the unwind-safe [`ReadyNotifyGuard`]s and any deferred subscriber panic for an image
/// whose decoded state and pixel subscribers have already been published.
///
/// Holds no strong `Arc<State>`, so callers can drop their last `Arc<State>` before calling
/// [`Self::complete`] to run wakers.
pub(crate) struct PendingReady {
    notify: ReadyNotifyGuard,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    followers: Vec<FollowerWake>,
    first_panic: Option<Box<dyn std::any::Any + Send>>,
}

impl PendingReady {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn new(
        notify: ReadyNotifyGuard,
        followers: Vec<FollowerWake>,
        first_panic: Option<Box<dyn std::any::Any + Send>>,
    ) -> Self {
        Self { notify, followers, first_panic }
    }

    /// Fires queued follower wakers and then `waker`, dropping each [`ReadyNotifyGuard`] only
    /// after its waker returns so external `Image::wait` callers observe waker completion while
    /// re-entrant waits inside a waker do not deadlock. Resumes any deferred subscriber panic
    /// afterward.
    pub(crate) fn complete(self, waker: Option<&rune_core::Waker>) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        for (child_notify, child_waker) in self.followers {
            if let Some(child_waker) = child_waker {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| child_waker())).ok();
            }
            drop(child_notify);
        }
        if let Some(waker) = waker {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker())).ok();
        }
        drop(self.notify);
        if let Some(panic) = self.first_panic {
            std::panic::resume_unwind(panic);
        }
    }
}

impl Image {
    // Pixels (and, under a GPU budget with a live uploader, the device-shared tail) are published
    // before `ready` flips true so `is_ready` (and `wait` when a GPU uploader is live) never
    // observes an undrawable image, and windows wake once when ready.
    pub(crate) fn finish(&self, decoded: Result<Decoded, impl Into<DecodeFailure>>) {
        if let Some(pending) = self.finish_inner(decoded, false, false) {
            pending.complete(None);
        }
    }

    /// Synchronous `ImageCache` completion (`Blocks` or inline `Rgba <= 64x64`): returns `true`
    /// when a GPU budget is active and tail publication + `ready` flip must run off-thread.
    pub(crate) fn finish_sync_for_cache(
        &self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
    ) -> bool {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let defer = self.0.gpu_budget_active();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let defer = false;
        match self.finish_inner(decoded, false, defer) {
            Some(pending) => {
                pending.complete(None);
                false
            }
            None => true,
        }
    }

    /// Worker completion: stores the decoded frame, drops `self` (the worker's strong
    /// `Arc<State>`) before invoking any waker so dropping the caller's handle immediately after
    /// wake releases `State`, fires `waker` once when `ready` flips true, and notifies
    /// `Image::wait` waiters strictly after `waker` returns.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn finish_from_worker(
        self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
        waker: &rune_core::Waker,
    ) {
        let pending = self.finish_inner(decoded, true, false);
        drop(self);
        if let Some(pending) = pending {
            pending.complete(Some(waker));
        }
    }

    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
    fn finish_inner(
        &self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
        on_worker: bool,
        defer_sync_tail: bool,
    ) -> Option<PendingReady> {
        let reload = self.0.reload.lock().unwrap_or_else(|e| e.into_inner()).take();
        use crate::gpu_upload::BudgetTailPublish;
        let (slot, has_mips, still_non_empty, budget_outcome) = match (decoded, reload) {
            (Ok(decoded), Some(reload)) if decoded.motion.is_none() && decoded.is_non_empty() => {
                let decoded = Arc::new(decoded);
                let handle = crate::GpuOnlyImage::new(
                    Arc::clone(&decoded),
                    reload,
                    Arc::downgrade(&self.0),
                );
                self.0.pixels.store_gpu_only(Arc::clone(&handle), Arc::clone(&decoded));
                let outcome = if on_worker {
                    crate::gpu_upload::publish_budget_tails_on_decode(&self.0, &decoded, Some(&handle))
                } else {
                    BudgetTailPublish::NotBudgeted
                };
                (Ok(DecodedSlot::GpuOnly(handle)), true, true, outcome)
            }
            (Ok(decoded), reload) => {
                drop(reload);
                let still = decoded.motion.is_none() && decoded.is_non_empty();
                let decoded = Arc::new(decoded);
                self.0.pixels.store_mips(Arc::clone(&decoded));
                let outcome = if on_worker && still {
                    crate::gpu_upload::publish_budget_tails_on_decode(&self.0, &decoded, None)
                } else {
                    BudgetTailPublish::NotBudgeted
                };
                (Ok(DecodedSlot::Retained(decoded)), true, still, outcome)
            }
            (Err(err), reload) => {
                drop(reload);
                (Err(err.into()), false, false, BudgetTailPublish::NotBudgeted)
            }
        };
        if self.0.decoded.set(slot).is_err() {
            return None;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if still_non_empty && defer_sync_tail {
            self.0.notify_wait_deferred();
            return None;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if on_worker && still_non_empty && self.0.gpu_budget_active() {
            match budget_outcome {
                BudgetTailPublish::NoUploader | BudgetTailPublish::NotBudgeted => {
                    let _notify = self.0.begin_deferred_notify();
                    crate::gpu_upload::defer_pre_device_tail(Arc::downgrade(&self.0));
                    self.notify_followers_decoded();
                    return None;
                }
                BudgetTailPublish::Rejected(rejected_gen) => {
                    let _notify = self.0.begin_deferred_notify();
                    crate::gpu_upload::defer_rejected_tail(Arc::downgrade(&self.0), rejected_gen);
                    self.notify_followers_decoded();
                    return None;
                }
                BudgetTailPublish::Published(_) => {}
            }
        }
        let notify = self.0.begin_ready_notify()?;
        let mut first_panic = None;
        if has_mips {
            if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.0.pixels.notify_all();
            })) {
                first_panic = Some(panic);
            }
            if let BudgetTailPublish::Published(plan) = budget_outcome {
                crate::gpu_upload::start_budget_heads_after_decode(&self.0, plan);
            } else if self.0.gpu.warm_requested() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let mut followers = Vec::new();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.drain_followers_into(&mut followers);
        })) && first_panic.is_none()
        {
            first_panic = Some(panic);
        }
        Some(PendingReady {
            notify,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            followers,
            first_panic,
        })
    }

    /// Transitions `followers` from `Decoding` -> `AwaitingTail` and populates every follower's
    /// `pixels` & `decoded` immediately on CPU decode completion so pure-CPU `wait()` never
    /// deadlocks while tail publication is deferred before device registration.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn notify_followers_decoded(&self) {
        let snapshot: Vec<std::sync::Weak<State>> = {
            let mut guard = self.0.followers.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *guard, crate::Followers::Done) {
                crate::Followers::Decoding(list) => {
                    let weaks = list.iter().map(|(w, _)| w.clone()).collect();
                    *guard = crate::Followers::AwaitingTail(list);
                    weaks
                }
                other => {
                    *guard = other;
                    return;
                }
            }
        };
        let mut first_panic = None;
        for weak in snapshot {
            if let Some(follower) = weak.upgrade()
                && let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    Image::new(follower).populate_decoded_from_canonical(&self.0, true);
                }))
                && first_panic.is_none()
            {
                first_panic = Some(panic);
            }
        }
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }

    /// Transitions `followers` to `Done`, copies this canonical decode + published tails into
    /// every live follower `State`, and appends each follower's deferred wake to `pending_wakes`
    /// so callers can drop their strong `Arc<State>` before firing follower wakers.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn drain_followers_into(&self, pending_wakes: &mut Vec<FollowerWake>) {
        let list = {
            let mut guard = self.0.followers.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *guard, crate::Followers::Done) {
                crate::Followers::Decoding(v) | crate::Followers::AwaitingTail(v) => v,
                crate::Followers::Done => return,
            }
        };
        let mut first_panic = None;
        for (weak, waker) in list {
            let Some(follower) = weak.upgrade() else {
                continue;
            };
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Image::new(follower).finish_from_canonical_pending(&self.0)
            })) {
                Ok(Some(pending)) => {
                    pending_wakes.extend(pending.followers);
                    pending_wakes.push((pending.notify, Some(waker)));
                    if first_panic.is_none() {
                        first_panic = pending.first_panic;
                    }
                }
                Ok(None) => {}
                Err(panic) if first_panic.is_none() => first_panic = Some(panic),
                Err(_) => {}
            }
        }
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }

    /// Populates a follower's `pixels` and `decoded` from `canonical` (idempotently) while keeping
    /// a strong `Arc<State>` reference to `canonical` for the follower's lifetime so dropping the
    /// original handle never expires `level_id` dedup while any follower stays alive.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn populate_decoded_from_canonical(&self, canonical: &Arc<State>, deferred: bool) -> bool {
        self.0.set_following(Some(Arc::clone(canonical)));
        if self.0.decoded.get().is_some() {
            return matches!(self.0.decoded.get(), Some(Ok(_)));
        }
        let _ = self.0.reload.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (slot, has_mips) = match canonical.decoded.get() {
            Some(Ok(DecodedSlot::Retained(decoded))) => {
                self.0.pixels.store_mips(Arc::clone(decoded));
                (Ok(DecodedSlot::Retained(Arc::clone(decoded))), true)
            }
            Some(Ok(DecodedSlot::GpuOnly(handle))) => {
                handle.attach_follower_state(Arc::downgrade(&self.0));
                self.0.pixels.store_gpu_only_opt(Arc::clone(handle), handle.snapshot());
                (Ok(DecodedSlot::GpuOnly(Arc::clone(handle))), true)
            }
            Some(Err(f)) => (Err(DecodeFailure { error: f.error.clone(), not_found: f.not_found }), false),
            None => (Err(DecodeFailure::from(crate::ImageError("canonical decode cancelled".into()))), false),
        };
        let set_ok = self.0.decoded.set(slot).is_ok();
        if deferred {
            let _notify = self.0.begin_deferred_notify();
            if set_ok && has_mips && !self.0.has_any_live_uploader() {
                self.0.pixels.notify_all();
            }
        }
        matches!(self.0.decoded.get(), Some(Ok(_)))
    }

    /// Finalizes a follower `State` from a ready canonical `State` and returns its
    /// [`PendingReady`] so worker callers can drop both follower and canonical `Arc<State>` before
    /// invoking `waker`.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn finish_from_canonical_pending(&self, canonical: &Arc<State>) -> Option<PendingReady> {
        let has_mips = self.populate_decoded_from_canonical(canonical, false);
        if has_mips {
            let pixel_gen = self.0.pixels.inner.generation.load(std::sync::atomic::Ordering::Acquire);
            for mut tail in canonical.gpu.clone_live_tails() {
                tail.generation = pixel_gen;
                self.0.gpu.publish_tail(tail);
            }
        }
        let notify = self.0.begin_ready_notify()?;
        let mut first_panic = None;
        if has_mips {
            if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.0.pixels.notify_all();
            })) {
                first_panic = Some(panic);
            }
            if self.0.gpu.warm_requested() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
            }
        }
        let mut followers = Vec::new();
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.drain_followers_into(&mut followers);
        })) && first_panic.is_none()
        {
            first_panic = Some(panic);
        }
        Some(PendingReady { notify, followers, first_panic })
    }

    /// Finalizes a follower `State` from a ready canonical `State`, sharing the canonical
    /// `Arc<Decoded>` / `Arc<GpuOnlyImage>` and cloning `PublishedTail` (`Arc` texture + `Arc`
    /// lease) so concurrent KTX2 widths decode once and occupy one tail slot.
    #[cfg(all(test, feature = "png", feature = "gif", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn finish_from_canonical(&self, canonical: &Arc<State>, waker: Option<&rune_core::Waker>) {
        if let Some(pending) = self.finish_from_canonical_pending(canonical) {
            pending.complete(waker);
        }
    }
}
