//! Decode-completion and canonical-follower finalization for [`Image`].

use std::sync::Arc;

use super::Image;
use crate::{DecodeFailure, Decoded, DecodedSlot, ReadyNotifyGuard, State};

type PanicPayload = Box<dyn std::any::Any + Send>;

/// Wake handles cloned from `State::pixels` without retaining any strong `Arc<State>` (omitting
/// `Pixels::keep`), so pixel subscribers can run strictly after dropping all worker `Arc<State>`.
pub(crate) struct PendingPixels {
    source: Arc<rune_core::live::Source>,
    inner: Arc<crate::pixels::FrameInner>,
}

impl PendingPixels {
    pub(crate) fn from_state(state: &State) -> Self {
        Self {
            source: Arc::clone(&state.pixels.source),
            inner: Arc::clone(&state.pixels.inner),
        }
    }

    pub(super) fn notify(&self) {
        self.source.notify();
        self.inner.derived.notify();
    }
}

fn notify_pixels_caught(pixels: Option<&PendingPixels>, first_panic: &mut Option<PanicPayload>) {
    if let Some(pixels) = pixels
        && let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pixels.notify();
        }))
        && first_panic.is_none()
    {
        *first_panic = Some(panic);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct PendingFollower {
    notify: ReadyNotifyGuard,
    pixels: Option<PendingPixels>,
    waker: rune_core::Waker,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct PendingDeferredFollower {
    notify: ReadyNotifyGuard,
    pixels: Option<PendingPixels>,
}

/// Owns the unwind-safe deferred [`ReadyNotifyGuard`]s, pixel wake handles, and any panic captured
/// while populating a deferred follower and its transitive descendants.
///
/// Holds no strong `Arc<State>`, so callers can drop their outer `Arc<State>` before calling
/// [`Self::complete`] to notify pixel subscribers.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct PendingDeferredFollowers {
    followers: Vec<PendingDeferredFollower>,
    first_panic: Option<PanicPayload>,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl PendingDeferredFollowers {
    /// Notifies every queued deferred follower's pixel subscribers while retaining all of their
    /// [`ReadyNotifyGuard`]s in the returned `Vec`. Callers must keep the returned guards alive
    /// until after any later callbacks and tail publication scheduling finish, so an uploader
    /// registering between callbacks cannot cause a later subscriber calling `wait_ready()` on an
    /// earlier follower to deadlock on this thread.
    fn complete_into(self, first_panic: &mut Option<PanicPayload>) -> Vec<ReadyNotifyGuard> {
        if first_panic.is_none() {
            *first_panic = self.first_panic;
        }
        let mut guards = Vec::with_capacity(self.followers.len());
        for follower in self.followers {
            guards.push(follower.notify);
            notify_pixels_caught(follower.pixels.as_ref(), first_panic);
        }
        guards
    }

    pub(crate) fn complete(self) {
        let mut first_panic = None;
        let guards = self.complete_into(&mut first_panic);
        drop(guards);
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn push_decoding_followers(
    parent: &Arc<State>,
    worklist: &mut Vec<(std::sync::Weak<State>, Arc<State>)>,
) {
    let weaks: Vec<std::sync::Weak<State>> = {
        let mut guard = parent.followers.lock().unwrap_or_else(|e| e.into_inner());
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
    worklist.reserve(weaks.len());
    for weak in weaks.into_iter().rev() {
        worklist.push((weak, Arc::clone(parent)));
    }
}

/// Iteratively populates deferred followers and their transitive descendants from `worklist`
/// (`(follower, parent)` pairs) without recursion or invoking pixel subscribers, transitioning each
/// visited node's `followers` from `Decoding` to `AwaitingTail` only after populating its `decoded`
/// slot and acquiring its deferred [`ReadyNotifyGuard`].
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn drain_deferred_worklist(
    mut worklist: Vec<(std::sync::Weak<State>, Arc<State>)>,
) -> PendingDeferredFollowers {
    let mut followers = Vec::with_capacity(worklist.len());
    let mut first_panic = None;
    while let Some((weak, parent)) = worklist.pop() {
        let Some(follower) = weak.upgrade() else {
            continue;
        };
        let follower_img = Image::new(follower);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (newly_set_mips, _) = follower_img.populate_decoded_from_canonical_core(&parent);
            let notify = follower_img.0.begin_deferred_notify();
            let pixels = (newly_set_mips && !follower_img.0.has_any_live_uploader())
                .then(|| PendingPixels::from_state(&follower_img.0));
            PendingDeferredFollower { notify, pixels }
        })) {
            Ok(pending) => {
                followers.push(pending);
                if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    push_decoding_followers(&follower_img.0, &mut worklist);
                })) && first_panic.is_none()
                {
                    first_panic = Some(panic);
                }
            }
            Err(panic) if first_panic.is_none() => first_panic = Some(panic),
            Err(_) => {}
        }
    }
    PendingDeferredFollowers { followers, first_panic }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
enum DeferredTail {
    PreDevice(std::sync::Weak<State>),
    Rejected(std::sync::Weak<State>, u64),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct PendingDeferred {
    notify: ReadyNotifyGuard,
    followers: PendingDeferredFollowers,
    tail: DeferredTail,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl PendingDeferred {
    fn complete(self) {
        let mut first_panic = None;
        let follower_guards = self.followers.complete_into(&mut first_panic);
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match self.tail {
            DeferredTail::PreDevice(weak) => crate::gpu_upload::defer_pre_device_tail(weak),
            DeferredTail::Rejected(weak, rejected_gen) => {
                crate::gpu_upload::defer_rejected_tail(weak, rejected_gen);
            }
        })) && first_panic.is_none()
        {
            first_panic = Some(panic);
        }
        drop(follower_guards);
        drop(self.notify);
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }
}

enum FinishPending {
    None,
    Ready(PendingReady),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Deferred(PendingDeferred),
}

/// Owns the unwind-safe [`ReadyNotifyGuard`]s, pixel wake handles, and any deferred panic for an
/// image whose decoded state (and all transitive followers' states) have already been published.
///
/// Holds no strong `Arc<State>`, so callers can drop their last `Arc<State>` before calling
/// [`Self::complete`] to run pixel subscribers and completion wakers.
pub(crate) struct PendingReady {
    notify: ReadyNotifyGuard,
    pixels: Option<PendingPixels>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    followers: Vec<PendingFollower>,
    first_panic: Option<PanicPayload>,
}

impl PendingReady {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn new(
        notify: ReadyNotifyGuard,
        pixels: Option<PendingPixels>,
        followers: Vec<PendingFollower>,
        first_panic: Option<PanicPayload>,
    ) -> Self {
        Self { notify, pixels, followers, first_panic }
    }

    /// Fires queued follower pixel subscribers and wakers, then this image's pixel subscribers and
    /// `waker`, dropping each [`PendingPixels`] handle before invoking its waker or dropping its
    /// [`ReadyNotifyGuard`] so the worker releases `Arc<FrameInner>` / `Arc<GpuResidentSlot>`
    /// before `waker()` or `Image::wait` observes completion. Each [`ReadyNotifyGuard`] still drops
    /// only after its waker returns so external `Image::wait` callers observe waker completion
    /// while re-entrant waits inside subscribers or wakers do not deadlock. Resumes any deferred
    /// subscriber panic afterward.
    pub(crate) fn complete(self, waker: Option<&rune_core::Waker>) {
        let PendingReady {
            notify,
            pixels,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            followers,
            mut first_panic,
        } = self;
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        for follower in followers {
            notify_pixels_caught(follower.pixels.as_ref(), &mut first_panic);
            drop(follower.pixels);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (follower.waker)();
            }))
            .ok();
            drop(follower.notify);
        }
        notify_pixels_caught(pixels.as_ref(), &mut first_panic);
        drop(pixels);
        if let Some(waker) = waker {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker())).ok();
        }
        drop(notify);
        if let Some(panic) = first_panic {
            std::panic::resume_unwind(panic);
        }
    }
}

impl Image {
    // Pixels (and, under a GPU budget with a live uploader, the device-shared tail) are published
    // before `ready` flips true so `is_ready` (and `wait` when a GPU uploader is live) never
    // observes an undrawable image, and windows wake once when ready.
    pub(crate) fn finish(&self, decoded: Result<Decoded, impl Into<DecodeFailure>>) {
        if let FinishPending::Ready(pending) = self.finish_inner(decoded, false, false, false) {
            pending.complete(None);
        }
    }

    /// Publishes an initial stale persistent decode into [`DecodedSlot::Swappable`] so a follow-up
    /// [`Image::replace_decoded`] drops it cleanly without retaining the stale allocation.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    pub(crate) fn finish_swappable(&self, decoded: Result<Decoded, impl Into<DecodeFailure>>) {
        if let FinishPending::Ready(pending) = self.finish_inner(decoded, false, false, true) {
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
        match self.finish_inner(decoded, false, defer, false) {
            FinishPending::Ready(pending) => {
                pending.complete(None);
                false
            }
            _ => true,
        }
    }

    /// Worker completion: stores the decoded frame, populates all follower states, drops `self`
    /// (the worker's strong `Arc<State>`) before invoking any pixel subscriber, waker, or deferred
    /// tail parking/flush so dropping the caller's handle immediately after wake releases `State`,
    /// fires `waker` once when `ready` flips true, and notifies `Image::wait` waiters strictly
    /// after `waker` returns.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn finish_from_worker(
        self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
        waker: &rune_core::Waker,
    ) {
        self.finish_from_worker_inner(decoded, waker, false);
    }

    /// Like [`Self::finish_from_worker`], storing the initial decode in
    /// [`DecodedSlot::Swappable`] so stale-while-revalidate drops it cleanly on replacement.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn finish_swappable_from_worker(
        self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
        waker: &rune_core::Waker,
    ) {
        self.finish_from_worker_inner(decoded, waker, true);
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn finish_from_worker_inner(
        self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
        waker: &rune_core::Waker,
        swappable: bool,
    ) {
        let pending = self.finish_inner(decoded, true, false, swappable);
        drop(self);
        match pending {
            FinishPending::None => {}
            FinishPending::Ready(pending) => pending.complete(Some(waker)),
            FinishPending::Deferred(deferred) => deferred.complete(),
        }
    }

    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
    fn finish_inner(
        &self,
        decoded: Result<Decoded, impl Into<DecodeFailure>>,
        on_worker: bool,
        defer_sync_tail: bool,
        swappable: bool,
    ) -> FinishPending {
        let reload = self.0.reload.lock().unwrap_or_else(|e| e.into_inner()).take();
        use crate::gpu_upload::BudgetTailPublish;
        let (slot, has_mips, still_non_empty, budget_outcome) = match (decoded, reload) {
            (Ok(decoded), Some(reload))
                if !swappable && decoded.motion.is_none() && decoded.is_non_empty() =>
            {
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
                let slot = if swappable {
                    DecodedSlot::Swappable(Arc::new(super::SwappableSlot::new(decoded)))
                } else {
                    DecodedSlot::Retained(decoded)
                };
                (Ok(slot), true, still, outcome)
            }
            (Err(err), reload) => {
                drop(reload);
                (Err(err.into()), false, false, BudgetTailPublish::NotBudgeted)
            }
        };
        if self.0.decoded.set(slot).is_err() {
            return FinishPending::None;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if still_non_empty && defer_sync_tail {
            self.0.notify_wait_deferred();
            return FinishPending::None;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if on_worker && still_non_empty && self.0.gpu_budget_active() {
            let tail = match budget_outcome {
                BudgetTailPublish::NoUploader | BudgetTailPublish::NotBudgeted => {
                    Some(DeferredTail::PreDevice(Arc::downgrade(&self.0)))
                }
                BudgetTailPublish::Rejected(rejected_gen) => {
                    Some(DeferredTail::Rejected(Arc::downgrade(&self.0), rejected_gen))
                }
                BudgetTailPublish::Published(_) => None,
            };
            if let Some(tail) = tail {
                let notify = self.0.begin_deferred_notify();
                let followers = self.notify_followers_decoded_pending();
                return FinishPending::Deferred(PendingDeferred { notify, followers, tail });
            }
        }
        let Some(notify) = self.0.begin_ready_notify() else {
            return FinishPending::None;
        };
        if has_mips {
            if let BudgetTailPublish::Published(plan) = budget_outcome {
                crate::gpu_upload::start_budget_heads_after_decode(&self.0, plan);
            } else if self.0.gpu.warm_requested() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
            }
        }
        let pixels = has_mips.then(|| PendingPixels::from_state(&self.0));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let (followers, first_panic) = self.drain_followers_pending();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let first_panic = None;
        FinishPending::Ready(PendingReady {
            notify,
            pixels,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            followers,
            first_panic,
        })
    }

    /// Transitions `followers` from `Decoding` -> `AwaitingTail` and transitively populates every
    /// follower's `pixels` & `decoded` immediately without invoking pixel subscribers, returning
    /// deferred notification handles so callers can drop all strong `Arc<State>` before notifying.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn notify_followers_decoded_pending(&self) -> PendingDeferredFollowers {
        let mut worklist = Vec::new();
        push_decoding_followers(&self.0, &mut worklist);
        drain_deferred_worklist(worklist)
    }

    /// Transitions `followers` from `Decoding` -> `AwaitingTail` and populates every follower's
    /// `pixels` & `decoded` immediately on CPU decode completion so pure-CPU `wait()` never
    /// deadlocks while tail publication is deferred before device registration.
    #[cfg(all(test, feature = "png", feature = "gif", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn notify_followers_decoded(&self) {
        self.notify_followers_decoded_pending().complete();
    }

    /// Transitions `followers` to `Done`, copies this canonical decode + published tails into
    /// every live follower `State` without invoking pixel subscribers or wakers, and returns each
    /// follower's pending notifications plus the first panic captured while populating.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn drain_followers_pending(&self) -> (Vec<PendingFollower>, Option<PanicPayload>) {
        let mut followers = Vec::new();
        let first_panic = self.drain_followers_into(&mut followers);
        (followers, first_panic)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn drain_followers_into(
        &self,
        pending_followers: &mut Vec<PendingFollower>,
    ) -> Option<PanicPayload> {
        let list = {
            let mut guard = self.0.followers.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *guard, crate::Followers::Done) {
                crate::Followers::Decoding(v) | crate::Followers::AwaitingTail(v) => v,
                crate::Followers::Done => return None,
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
                    pending_followers.extend(pending.followers);
                    pending_followers.push(PendingFollower {
                        notify: pending.notify,
                        pixels: pending.pixels,
                        waker,
                    });
                    if first_panic.is_none() {
                        first_panic = pending.first_panic;
                    }
                }
                Ok(None) => {}
                Err(panic) if first_panic.is_none() => first_panic = Some(panic),
                Err(_) => {}
            }
        }
        first_panic
    }

    /// Populates a follower's `pixels` and `decoded` from `canonical` (idempotently) while keeping
    /// a strong `Arc<State>` reference to `canonical` for the follower's lifetime so dropping the
    /// original handle never expires `level_id` dedup while any follower stays alive. Returns
    /// `(newly_set_with_mips, has_mips)`.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn populate_decoded_from_canonical_core(&self, canonical: &Arc<State>) -> (bool, bool) {
        self.0.set_following(Some(Arc::clone(canonical)));
        if self.0.decoded.get().is_some() {
            return (false, matches!(self.0.decoded.get(), Some(Ok(_))));
        }
        let _ = self.0.reload.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (slot, has_mips) = match canonical.decoded.get() {
            Some(Ok(DecodedSlot::Retained(decoded))) => {
                self.0.pixels.store_mips(Arc::clone(decoded));
                (Ok(DecodedSlot::Retained(Arc::clone(decoded))), true)
            }
            Some(Ok(DecodedSlot::Swappable(swappable))) => {
                self.0.pixels.store_mips(swappable.current());
                (Ok(DecodedSlot::Swappable(Arc::clone(swappable))), true)
            }
            Some(Ok(DecodedSlot::GpuOnly(handle))) => {
                handle.attach_follower_state(Arc::downgrade(&self.0));
                self.0
                    .pixels
                    .store_gpu_only_opt(Arc::clone(handle), handle.snapshot());
                (Ok(DecodedSlot::GpuOnly(Arc::clone(handle))), true)
            }
            Some(Err(f)) => (
                Err(DecodeFailure {
                    error: f.error.clone(),
                    not_found: f.not_found,
                }),
                false,
            ),
            None => (
                Err(DecodeFailure::from(crate::ImageError(
                    "canonical decode cancelled".into(),
                ))),
                false,
            ),
        };
        let set_ok = self.0.decoded.set(slot).is_ok();
        (set_ok && has_mips, matches!(self.0.decoded.get(), Some(Ok(_))))
    }

    /// Populates a deferred follower (and all transitive followers) from `canonical` without
    /// invoking pixel subscribers, returning their pending deferred notifications so callers can
    /// drop all strong `Arc<State>` before notifying.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn populate_decoded_from_canonical_deferred(
        &self,
        canonical: &Arc<State>,
    ) -> PendingDeferredFollowers {
        drain_deferred_worklist(vec![(Arc::downgrade(&self.0), Arc::clone(canonical))])
    }

    #[cfg(all(test, feature = "png", feature = "gif", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn populate_decoded_from_canonical(&self, canonical: &Arc<State>, deferred: bool) -> bool {
        if deferred {
            self.populate_decoded_from_canonical_deferred(canonical).complete();
            return matches!(self.0.decoded.get(), Some(Ok(_)));
        }
        self.populate_decoded_from_canonical_core(canonical).1
    }

    /// Finalizes a follower `State` (and all transitive followers) from a ready canonical `State`
    /// without invoking pixel subscribers or wakers, returning its [`PendingReady`] so worker
    /// callers can drop both follower and canonical `Arc<State>` before notifying.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn finish_from_canonical_pending(&self, canonical: &Arc<State>) -> Option<PendingReady> {
        let (_, has_mips) = self.populate_decoded_from_canonical_core(canonical);
        if has_mips {
            let pixel_gen = self.0.pixels.inner.generation.load(std::sync::atomic::Ordering::Acquire);
            for mut tail in canonical.gpu.clone_live_tails() {
                tail.generation = pixel_gen;
                self.0.gpu.publish_tail(tail);
            }
        }
        let notify = self.0.begin_ready_notify()?;
        if has_mips && self.0.gpu.warm_requested() {
            let _queued = crate::gpu_upload::dispatch_gpu_upload(&self.0, None);
        }
        let pixels = has_mips.then(|| PendingPixels::from_state(&self.0));
        let (followers, first_panic) = self.drain_followers_pending();
        Some(PendingReady { notify, pixels, followers, first_panic })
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
