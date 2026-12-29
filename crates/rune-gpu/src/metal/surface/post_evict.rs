//! One-shot macOS gate holding the second frame after a `CAMetalLayer` `1×1` drawable eviction
//! until the first post-eviction frame's `MTLDrawable::addPresentedHandler:` fires.
//!
//! After `CAMetalLayer` shrinks or cycles `drawableSize` through `1×1` (idle `Three -> Two`
//! demotion or hidden-window release/restore) and sits idle for a few hundred milliseconds, Core
//! Animation stops blocking the second post-wake `nextDrawable()` on the previous front buffer's
//! vsync release. Acquiring and presenting a second drawable before the first post-eviction
//! drawable lands causes the first drawable's presented handler to abort early with
//! `presentedTime == 0` and silently drops the newer frame, leaving the window stuck on the older
//! frame until another redraw arrives. Raising `maximumDrawableCount` to 3 only shifts the drop to
//! the third frame.
//!
//! The first post-eviction frame is never delayed. Only a subsequent `get_current_texture` call
//! yields `SlotBusy` (reusing the surface's existing non-blocking `PaceWake` path) until the first
//! frame's `addPresentedHandler:` runs or a bounded fallback deadline expires after GPU completion
//! for detached or uncomposited layers.

#[cfg(target_os = "macos")]
mod imp {
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use rune_core::sync::Mutex;
    use rune_core::time::Instant;
    use rune_objc::RcBlock;
    use rune_objc::metal::MTLDrawable;

    use super::super::super::submit::ArmedPaceWake;
    use super::super::{MetalSurface, PaceWake, Shared, TIMEOUT_SLOT_BUSY};

    /// Maximum wait after the first post-eviction frame completes on the GPU before releasing the
    /// gate anyway (covers multiple vsyncs down to 30–50 Hz while bounding detached layers whose
    /// `addPresentedHandler:` never fires).
    pub(in super::super) const POST_EVICT_WAIT_TIMEOUT: Duration = Duration::from_millis(120);

    /// Age after `present` (once GPU-idle) past which an unanswered `addPresentedHandler:` is
    /// treated as stale and cleared immediately without delaying a much later frame.
    pub(in super::super) const POST_EVICT_STALE_TIMEOUT: Duration = Duration::from_secs(2);

    #[derive(Debug)]
    enum State {
        Idle,
        Armed,
        Acquired {
            token: u64,
            wake: Option<ArmedPaceWake>,
        },
        Presented {
            token: u64,
            presented_at: Instant,
            wait_until: Option<Instant>,
            wake: Option<ArmedPaceWake>,
        },
    }

    impl State {
        fn take_wake(&mut self) -> Option<ArmedPaceWake> {
            match self {
                Self::Idle | Self::Armed => None,
                Self::Acquired { wake, .. } | Self::Presented { wake, .. } => wake.take(),
            }
        }
    }

    #[derive(Debug)]
    struct Inner {
        next_token: u64,
        state: State,
    }

    #[derive(Debug)]
    struct SharedGate {
        /// Mirrors `!matches!(inner.state, State::Idle)`; always updated while holding `inner`.
        active: AtomicBool,
        inner: Mutex<Inner>,
    }

    impl SharedGate {
        fn mark_presented(&self, token: u64, now: Instant) -> bool {
            let mut inner = self.inner.lock();
            let matches_token = matches!(inner.state, State::Acquired { token: t, .. } if t == token);
            if !matches_token {
                return false;
            }
            let wake = inner.state.take_wake();
            inner.state = State::Presented {
                token,
                presented_at: now,
                wait_until: None,
                wake,
            };
            true
        }

        fn release_unpresented(&self, token: u64) {
            let wake = {
                let mut inner = self.inner.lock();
                if !matches!(inner.state, State::Acquired { token: t, .. } if t == token) {
                    return;
                }
                let wake = inner.state.take_wake();
                inner.state = State::Armed;
                wake
            };
            if let Some(wake) = wake {
                wake.run();
            }
        }

        fn on_presented(&self, token: u64) {
            let wake = {
                let mut inner = self.inner.lock();
                if !matches!(inner.state, State::Presented { token: t, .. } if t == token) {
                    return;
                }
                let wake = inner.state.take_wake();
                inner.state = State::Idle;
                self.active.store(false, Ordering::Release);
                wake
            };
            if let Some(wake) = wake {
                wake.run();
            }
        }
    }

    #[derive(Debug)]
    pub(in super::super) struct PostEvictGate(Arc<SharedGate>);

    impl PostEvictGate {
        pub(in super::super) fn new() -> Self {
            Self(Arc::new(SharedGate {
                active: AtomicBool::new(false),
                inner: Mutex::new(Inner {
                    next_token: 1,
                    state: State::Idle,
                }),
            }))
        }

        #[inline]
        pub(in super::super) fn is_active(&self) -> bool {
            self.0.active.load(Ordering::Acquire)
        }

        #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
        pub(in super::super) fn arm(&self) {
            let displaced = {
                let mut inner = self.0.inner.lock();
                let displaced = inner.state.take_wake();
                inner.state = State::Armed;
                self.0.active.store(true, Ordering::Release);
                displaced
            };
            drop(displaced);
        }

        pub(in super::super) fn reset(&self) {
            if !self.is_active() {
                return;
            }
            let displaced = {
                let mut inner = self.0.inner.lock();
                let displaced = inner.state.take_wake();
                inner.state = State::Idle;
                self.0.active.store(false, Ordering::Release);
                displaced
            };
            drop(displaced);
        }

        pub(in super::super) fn clear_wake(&self) {
            if !self.is_active() {
                return;
            }
            let displaced = {
                let mut inner = self.0.inner.lock();
                inner.state.take_wake()
            };
            drop(displaced);
        }

        /// Returns `true` while a subsequent `nextDrawable()` must wait for the first
        /// post-eviction drawable to finish presenting.
        ///
        /// Passing `new_wake = None` (such as from an off-main-thread lease) leaves any already
        /// registered main-thread wake intact.
        pub(in super::super) fn check_busy_at(
            &self,
            now: Instant,
            gpu_idle: bool,
            new_wake: Option<ArmedPaceWake>,
        ) -> bool {
            if !self.is_active() {
                return false;
            }
            let (busy, displaced, unused) = {
                let mut inner = self.0.inner.lock();
                match &mut inner.state {
                    State::Idle | State::Armed => (false, None, new_wake),
                    State::Acquired { wake, .. } => {
                        let old = new_wake.and_then(|w| wake.replace(w));
                        (true, old, None)
                    }
                    State::Presented {
                        presented_at,
                        wait_until,
                        wake,
                        ..
                    } => {
                        if gpu_idle {
                            let stale = now.saturating_duration_since(*presented_at)
                                >= POST_EVICT_STALE_TIMEOUT;
                            let deadline =
                                *wait_until.get_or_insert(now + POST_EVICT_WAIT_TIMEOUT);
                            if stale || now >= deadline {
                                let old = wake.take();
                                inner.state = State::Idle;
                                self.0.active.store(false, Ordering::Release);
                                (false, old, new_wake)
                            } else {
                                let old = new_wake.and_then(|w| wake.replace(w));
                                (true, old, None)
                            }
                        } else {
                            let old = new_wake.and_then(|w| wake.replace(w));
                            (true, old, None)
                        }
                    }
                }
            };
            drop(displaced);
            drop(unused);
            busy
        }

        /// Claims the `Armed` gate for the first newly acquired post-eviction drawable.
        pub(in super::super) fn claim(&self) -> PostEvictLease {
            if !self.is_active() {
                return PostEvictLease::none();
            }
            let mut inner = self.0.inner.lock();
            if !matches!(inner.state, State::Armed) {
                return PostEvictLease::none();
            }
            let token = inner.next_token;
            let next = token.wrapping_add(1);
            inner.next_token = if next == 0 { 1 } else { next };
            inner.state = State::Acquired { token, wake: None };
            PostEvictLease(Some((Arc::clone(&self.0), token)))
        }

        #[cfg(test)]
        pub(in super::super) fn is_armed(&self) -> bool {
            matches!(self.0.inner.lock().state, State::Armed)
        }

        #[cfg(test)]
        pub(in super::super) fn is_presented(&self) -> bool {
            matches!(self.0.inner.lock().state, State::Presented { .. })
        }
    }

    #[derive(Debug)]
    pub(in crate::metal) struct PostEvictLease(Option<(Arc<SharedGate>, u64)>);

    impl PostEvictLease {
        #[inline]
        pub(in super::super) const fn none() -> Self {
            Self(None)
        }

        /// Transitions the claimed gate to `Presented` and registers `addPresentedHandler:` on
        /// `drawable` immediately before `presentDrawable:` / `present`.
        #[allow(unsafe_code)]
        pub(in crate::metal) fn attach_before_present(&self, drawable: &MTLDrawable) {
            let Some((gate, token)) = &self.0 else {
                return;
            };
            if !gate.mark_presented(*token, rune_core::time::now()) {
                return;
            }
            let gate = Arc::clone(gate);
            let token = *token;
            // Captures only `Arc<SharedGate>` (align 8) and `u64` (align 8), so align <= 16.
            let handler: RcBlock<dyn Fn(NonNull<MTLDrawable>)> =
                RcBlock::new(move |_: NonNull<MTLDrawable>| {
                    gate.on_presented(token);
                });
            // SAFETY: `drawable` is a live, unpresented `MTLDrawable` and `handler` is a valid
            // `'static` Objective-C block copied by Metal.
            unsafe {
                drawable.add_presented_handler(handler.as_ptr());
            }
        }

        /// Returns an unpresented claimed drawable back to `Armed` so the next presented frame
        /// still carries the one-shot gate.
        pub(in super::super) fn release_unpresented(&mut self) {
            if let Some((gate, token)) = self.0.take() {
                gate.release_unpresented(token);
            }
        }

        #[cfg(test)]
        pub(in super::super) fn mark_presented_for_test(&self, now: Instant) -> bool {
            self.0
                .as_ref()
                .is_some_and(|(gate, token)| gate.mark_presented(*token, now))
        }

        #[cfg(test)]
        pub(in super::super) fn complete_for_test(&self) {
            if let Some((gate, token)) = &self.0 {
                gate.on_presented(*token);
            }
        }
    }

    impl MetalSurface {
        /// Returns `true` (after recording `TIMEOUT_SLOT_BUSY` and arming `pace_wake` when
        /// `!off_main`) while the first drawable after a `1×1` eviction has not yet presented.
        pub(in super::super) fn post_evict_busy(
            &self,
            shared: Option<&Shared>,
            off_main: bool,
        ) -> bool {
            if !self.post_evict.is_active() {
                return false;
            }
            let gpu_idle = shared.is_none_or(|s| s.oldest_in_flight_surface(self.id).is_none());
            // Snapshot `pace_wake` before locking `post_evict` so the two locks never nest.
            let wake = if off_main {
                None
            } else {
                self.pace_wake.lock().as_ref().map(PaceWake::arm)
            };
            if self.post_evict.check_busy_at(rune_core::time::now(), gpu_idle, wake) {
                self.last_timeout.store(TIMEOUT_SLOT_BUSY, Ordering::Release);
                return true;
            }
            false
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use rune_objc::metal::MTLDrawable;

    use super::super::{MetalSurface, Shared};

    #[derive(Debug)]
    pub(in super::super) struct PostEvictGate;

    impl PostEvictGate {
        #[inline]
        pub(in super::super) const fn new() -> Self {
            Self
        }
        #[inline]
        #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
        pub(in super::super) fn arm(&self) {}
        #[inline]
        pub(in super::super) fn reset(&self) {}
        #[inline]
        pub(in super::super) fn clear_wake(&self) {}
        #[inline]
        pub(in super::super) fn claim(&self) -> PostEvictLease {
            PostEvictLease
        }
    }

    #[derive(Debug)]
    pub(in crate::metal) struct PostEvictLease;

    impl PostEvictLease {
        #[inline]
        pub(in super::super) const fn none() -> Self {
            Self
        }
        #[inline]
        pub(in crate::metal) fn attach_before_present(&self, _drawable: &MTLDrawable) {}
        #[inline]
        pub(in super::super) fn release_unpresented(&mut self) {}
    }

    impl MetalSurface {
        #[inline]
        pub(in super::super) fn post_evict_busy(
            &self,
            _shared: Option<&Shared>,
            _off_main: bool,
        ) -> bool {
            false
        }
    }
}

pub(in crate::metal) use self::imp::PostEvictLease;
pub(super) use self::imp::PostEvictGate;
#[cfg(all(test, target_os = "macos"))]
pub(super) use self::imp::{POST_EVICT_STALE_TIMEOUT, POST_EVICT_WAIT_TIMEOUT};
