mod controls;
mod raw;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use raw::RawHandleSlot;

use super::*;

/// Non-generic shared state backing [`OverlayHandle<T>`] and [`OverlayCore`].
#[derive(Default)]
#[doc(hidden)] pub struct SharedCore {
    #[doc(hidden)] pub native: Mutex<(Option<u32>, crate::OverlayCapabilities)>,
    #[doc(hidden)] pub requests: Mutex<Requests>,
    #[doc(hidden)] pub availability: AtomicU8,
    /// Why the platform could not create or show the overlay, while it can't.
    #[doc(hidden)] pub failure: Mutex<Option<String>>,
    /// What draws the overlay: backend, adapter and alpha mode, once its surface exists.
    #[doc(hidden)] pub surface: Mutex<Option<String>>,
    /// The event loop's wake-up for this overlay; empty until the loop runs.
    #[doc(hidden)] pub wake: Mutex<Option<Waker>>,
    /// What the overlay's meter last published.
    #[doc(hidden)] pub stats: Arc<Mutex<crate::SurfaceStats>>,
    /// Bounded zero-allocation ring buffer of app-injected `PointerInput` events.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub pointers: Mutex<pointer_inject::PointerQueue>,
    /// Latest physical top-left origin and backing scale for `OverlayHandle::screen_to_local`.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub screen_transform: Mutex<Option<((i32, i32), f32)>>,
    /// Latest requested `inhibit_idle` state (`OverlayOptions::inhibit_idle` or the most recent
    /// `OverlayHandle::set_inhibit_idle`), readable immediately before the event loop applies it.
    #[doc(hidden)] pub inhibit_idle: AtomicBool,
    /// Latest requested `inhibit_shortcuts` state (`OverlayOptions::inhibit_shortcuts` or the most
    /// recent `OverlayHandle::set_inhibit_shortcuts`), readable immediately before the event loop
    /// applies it.
    #[doc(hidden)] pub inhibit_shortcuts: AtomicBool,
    /// Latest requested `suspend_during_file_dialog` policy
    /// (`OverlaySpec::suspend_during_file_dialog` or the most recent
    /// `OverlayHandle::set_suspend_during_file_dialog`), readable immediately before the event loop
    /// applies it.
    #[doc(hidden)] pub suspend_during_file_dialog: AtomicBool,
    /// Latest requested `pointer_edge` policy (`OverlaySpec::pointer_edge` or the most recent
    /// `OverlayHandle::set_pointer_edge`), readable immediately before the event loop applies it.
    #[doc(hidden)] pub pointer_edge: AtomicU8,
    /// Latest requested CSS-order `[top, right, bottom, left]` `pointer_insets`.
    #[doc(hidden)] pub pointer_insets: Mutex<[f32; 4]>,
    /// `OverlayHandle::close` was called; further calls on this handle neither queue nor wake.
    /// Live Wayland `zwlr_layer_surface_v1` popup-parent snapshot for `PopupHost::bind_overlay`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub wayland_layer_popup: crate::platform::layer_shell::role::LayerPopupSlot,
    /// Live native `(display, window)` handle snapshot for `with_raw_handle` /
    /// `with_raw_display_handle`, readable only on the owning UI thread.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub raw_handles: RawHandleSlot,
    #[doc(hidden)] pub closed: AtomicBool,
}

impl SharedCore {
    #[inline]
    #[doc(hidden)] pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    #[doc(hidden)] pub fn wake(&self) {
        if self.is_closed() {
            return;
        }
        let wake = self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Wakes the overlay to run its `poll` callback without invalidating or redrawing its view
    /// unless `poll` itself reports a change. Repeated calls before the loop drains coalesce.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn wake_poll(&self) {
        if self.is_closed() {
            return;
        }
        let first = !std::mem::replace(
            &mut self.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).poll,
            true,
        );
        if first {
            self.wake();
        }
    }

    #[doc(hidden)] pub fn request(&self, f: impl FnOnce(&mut Requests)) {
        if self.is_closed() {
            return;
        }
        f(&mut self.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        self.wake();
    }

    #[doc(hidden)] pub fn init_pointer_edge(&self, policy: crate::PointerEdgePolicy) {
        let q = crate::sync::lock_unpoisoned(&self.requests);
        if q.pointer_edge.is_none() {
            self.pointer_edge.store(policy.to_u8(), Ordering::Release);
        }
    }

    #[doc(hidden)] pub fn init_pointer_insets(&self, insets: [f32; 4]) {
        let q = crate::sync::lock_unpoisoned(&self.requests);
        if q.pointer_insets.is_none() {
            *crate::sync::lock_unpoisoned(&self.pointer_insets) = insets;
        }
    }

    fn mark_closed(&self) -> bool {
        !self.closed.swap(true, Ordering::AcqRel)
    }

    #[doc(hidden)] pub fn finish_close(&self) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            self.raw_handles.clear();
            let pending = self
                .requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .tokens
                .close();
            for reply in pending {
                reply(None);
            }
        }
        let wake = self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(wake) = wake {
            wake();
        }
    }

    fn surface_stats(&self) -> crate::SurfaceStats { crate::frame::surface_stats::read(&self.stats) }
    fn show(&self) { self.request(|q| q.visibility = Some(Visibility::Show(Duration::ZERO))); }
    fn hide(&self) { self.request(|q| q.visibility = Some(Visibility::Hide(Duration::ZERO))); }
    fn fade_in(&self, duration: Duration) { self.request(|q| q.visibility = Some(Visibility::Show(duration))); }
    fn fade_out(&self, duration: Duration) { self.request(|q| q.visibility = Some(Visibility::Hide(duration))); }
    fn availability(&self) -> Availability {
        match self.availability.load(Ordering::Acquire) {
            1 => Availability::Available,
            2 => Availability::Unavailable,
            _ => Availability::Unknown,
        }
    }
    fn failure(&self) -> Option<String> { crate::sync::lock_unpoisoned(&self.failure).clone() }
    fn surface_description(&self) -> Option<String> { crate::sync::lock_unpoisoned(&self.surface).clone() }
}

#[doc(hidden)] pub struct Shared<T> {
    #[doc(hidden)] pub core: Arc<SharedCore>,
    #[doc(hidden)] pub updates: Mutex<requests::UpdateQueue<T>>,
    #[doc(hidden)] pub after_hidden: Mutex<requests::AfterHiddenQueue<T>>,
    #[doc(hidden)] pub after_presented: Mutex<requests::AfterPresentedQueue<T>>,
    #[doc(hidden)] pub after_committed: Mutex<requests::AfterCommittedQueue<T>>,
}

#[cfg(any(test, feature = "test-hooks"))]
impl<T> Default for Shared<T> {
    fn default() -> Self {
        Self {
            core: Arc::default(),
            updates: Mutex::default(),
            after_hidden: Mutex::default(),
            after_presented: Mutex::default(),
            after_committed: Mutex::default(),
        }
    }
}

/// Shows, hides, moves and feeds an overlay from any thread; every call wakes the event loop.
pub struct OverlayHandle<T: 'static> {
    #[doc(hidden)] pub shared: Arc<Shared<T>>,
}

impl<T> Clone for OverlayHandle<T> {
    fn clone(&self) -> Self {
        OverlayHandle { shared: self.shared.clone() }
    }
}

impl<T: 'static> OverlayHandle<T> {
    #[doc(hidden)] pub fn pending() -> (Arc<Shared<T>>, Self) {
        let shared = Arc::new(Shared {
            core: Arc::default(),
            updates: Mutex::default(),
            after_hidden: Mutex::default(),
            after_presented: Mutex::default(),
            after_committed: Mutex::default(),
        });
        (shared.clone(), Self { shared })
    }

    #[doc(hidden)] pub fn disconnected() -> Self {
        let core = Arc::new(SharedCore::default());
        core.closed.store(true, Ordering::Release);
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let _ = core.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).tokens.close();
        Self {
            shared: Arc::new(Shared {
                core,
                updates: Mutex::new(requests::UpdateQueue::Closed),
                after_hidden: Mutex::new(requests::AfterHiddenQueue::Closed),
                after_presented: Mutex::new(requests::AfterPresentedQueue::Closed),
                after_committed: Mutex::new(requests::AfterCommittedQueue::Closed),
            }),
        }
    }

    /// The overlay's frame counts: redraws, presents, failed drawable acquisitions, loop turns
    /// and pacing: current totals, and per-second rates updated once a second while it draws.
    #[inline(always)]
    pub fn surface_stats(&self) -> crate::SurfaceStats { self.shared.core.surface_stats() }

    /// Reveal the overlay. Prewarmed macOS overlays refresh hidden changes before reveal,
    /// preserving motion elapsed since each commit, even when show arrives in a later turn.
    /// Unretained hosts show settled, unless built with `OverlaySpec::animate_reveal`.
    #[inline(always)]
    pub fn show(&self) { self.shared.core.show(); }

    #[inline(always)]
    pub fn hide(&self) { self.shared.core.hide(); }

    /// Closes this overlay so the event loop hides its surface and drops its host on the next
    /// turn. Pending `activation_token` replies answer `None`, pending `after_hidden` callbacks
    /// are dropped unrun, and further calls on this handle or its clones do not wake the loop.
    pub fn close(&self) {
        let first = self.shared.core.mark_closed();
        let pending = self.shared.after_hidden.lock().unwrap_or_else(std::sync::PoisonError::into_inner).close();
        let updates = self.shared.updates.lock().unwrap_or_else(std::sync::PoisonError::into_inner).close();
        drop((pending, updates));
        if first {
            self.shared.core.finish_close();
        }
    }

    /// Runs `f` once on the event thread after the overlay is hidden and the hide took effect.
    ///
    /// On Wayland this waits for a `wl_display.sync` roundtrip after the surface is destroyed,
    /// so the compositor has handled the destroy and moved focus on before `f` runs. Asked while
    /// shown (or fading out), `f` waits for the next hide; asked while already hidden, the sync
    /// is sent at once. If the overlay is shown again before the answer arrives, `f` waits for
    /// the next hide. Elsewhere `f` runs in the event-loop turn after the hide. Closing the
    /// overlay or ending the app drops pending callbacks unrun.
    ///
    /// ```no_run
    /// # fn pick_entry(overlay: &rune::OverlayHandle<()>) {
    /// overlay.hide();
    /// overlay.after_hidden(|_state, _tx| {
    ///     // The compositor has processed the hide and moved focus back to the window below.
    /// });
    /// # }
    /// ```
    pub fn after_hidden(&self, f: impl FnOnce(&mut T, &mut Tx) + Send + 'static) {
        let rejected = self
            .shared
            .after_hidden
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Box::new(f));
        if let Some(f) = rejected {
            drop(f);
        } else {
            self.shared.core.wake();
        }
    }

    /// Runs `f` once on the UI thread after the next frame this overlay draws has been shown by
    /// the compositor, or with [`PresentedOutcome::Discarded`](crate::PresentedOutcome::Discarded)
    /// if the overlay hides, closes, or loses its surface or GPU before presenting (on Wayland,
    /// superseding commits while the overlay stays shown carry `f` forward rather than reporting
    /// `Discarded`).
    ///
    /// Designed to pair with [`show`](Self::show) without an extra [`update`](Self::update):
    /// calling `overlay.show(); overlay.after_presented(f)` binds `f` to the show's frame. Queued
    /// while the overlay is already hidden (with no `show` in the same turn), `f` waits for the
    /// next `show()`. Queued while shown, it forces a present even if the frame's pixels are
    /// unchanged. Ordinary frames with no callback pay zero cost.
    ///
    /// ```no_run
    /// # fn reveal(overlay: &rune::OverlayHandle<()>) {
    /// overlay.show();
    /// overlay.after_presented(|_state, outcome, _tx| {
    ///     if outcome.is_presented() {
    ///         // Safe to start a screen capture or answer a waiting peer process.
    ///     }
    /// });
    /// # }
    /// ```
    pub fn after_presented(
        &self,
        f: impl FnOnce(&mut T, crate::PresentedOutcome, &mut Tx) + Send + 'static,
    ) {
        if self.shared.core.is_closed() {
            return;
        }
        let rejected = self
            .shared
            .after_presented
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Box::new(f));
        if let Some(f) = rejected {
            drop(f);
        } else {
            self.shared.core.wake();
        }
    }

    /// Runs `f` once on the UI thread once the overlay's latest state has been committed to its
    /// native surface, or with
    /// [`CommittedOutcome::NotCommitted`](crate::CommittedOutcome::NotCommitted) if the overlay
    /// hides, closes, becomes occluded, loses its surface or GPU, or cannot commit without
    /// blocking while covered on Wayland.
    ///
    /// If the overlay is already shown, clean, idle, and committed, `f` runs on the next
    /// event-loop turn with [`CommittedOutcome::Committed`](crate::CommittedOutcome::Committed)
    /// without forcing a redraw. On Wayland layer-shell surfaces whose compositor stops sending
    /// `wl_surface.frame` callbacks while covered, `Mailbox` and `Immediate` surfaces perform one
    /// non-blocking commit without keeping animations spinning, while blocking FIFO presentation
    /// modes answer [`CommittedOutcome::NotCommitted`](crate::CommittedOutcome::NotCommitted)
    /// immediately instead of stalling the event loop.
    ///
    /// ```no_run
    /// # fn publish_hud(overlay: &rune::OverlayHandle<()>) {
    /// overlay.update(|_state, _tx| {});
    /// overlay.after_committed(|_state, outcome, _tx| {
    ///     if outcome.is_committed() {
    ///         // The latest overlay state has been committed to the native surface.
    ///     }
    /// });
    /// # }
    /// ```
    pub fn after_committed(
        &self,
        f: impl FnOnce(&mut T, crate::CommittedOutcome, &mut Tx) + Send + 'static,
    ) {
        if self.shared.core.is_closed() {
            return;
        }
        let rejected = self
            .shared
            .after_committed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Box::new(f));
        if let Some(f) = rejected {
            drop(f);
        } else {
            self.shared.core.wake();
        }
    }

    /// Like `show`, fading the window's alpha in from zero over `duration` on macOS
    /// (AppKit's default ease). Elsewhere the overlay appears at once.
    #[inline(always)]
    pub fn fade_in(&self, duration: Duration) {
        rune_core::render_used::mark_layer_isolation();
        self.shared.core.fade_in(duration);
    }

    /// Like `hide`, fading the window's alpha out over `duration` on macOS and Windows before
    /// it goes. Input stops at once, but the overlay keeps drawing until the fade ends, so
    /// motion started in the same turn (an exit transition, a poll stepping its own animation)
    /// plays out during it, and frames still queued for the screen reach it. A GPU surface
    /// given back while hidden goes only once the fade ends. Showing again cancels the fade,
    /// and that motion carries on from where it is. Elsewhere the overlay hides at once.
    #[inline(always)]
    pub fn fade_out(&self, duration: Duration) {
        rune_core::render_used::mark_layer_isolation();
        self.shared.core.fade_out(duration);
    }

    /// Change the overlay's state on the UI thread, in call order, shown or not.
    /// `Tx::wake_after` invokes the configured poll at its deadline, including while hidden.
    /// A hidden overlay's view doesn't run for it: the frame that shows the overlay builds it
    /// once, with the latest state. A prewarmed macOS overlay commits hidden changes at most
    /// every 250 ms to keep its retained frame close.
    pub fn update(&self, f: impl FnOnce(&mut T, &mut Tx) + Send + 'static) {
        self.update_if(move |s, tx| { f(s, tx); true });
    }

    /// Like [`update`](Self::update), and arms one-shot urgent frame admission on macOS so
    /// the next drawn frame may bypass display-link `Wait` once by advancing its target
    /// to now. Duplicate requests before that frame claims pacing coalesce into one admission,
    /// and normal pacing resumes immediately after. No-op for pacing off macOS.
    pub fn update_urgent(&self, f: impl FnOnce(&mut T, &mut Tx) + Send + 'static) {
        self.update_if(move |s, tx| { f(s, tx); tx.request_urgent_frame(); true });
    }

    /// `update` for a timer or feed that often finds nothing new: `f` returns whether it changed
    /// state the view reads, as `OverlayOptions::poll` does. On false the view doesn't re-run
    /// and the overlay neither draws nor refreshes while hidden, while what `f` asked of its
    /// `Tx` still happens: clipboard, menus, `wake_after`, and scrolls, which take a frame.
    ///
    /// Returning false after changing state the view reads leaves the screen stale until the
    /// next change.
    pub fn update_if(&self, f: impl FnOnce(&mut T, &mut Tx) -> bool + Send + 'static) {
        if self.shared.core.is_closed() {
            return;
        }
        let rejected = self.shared.updates.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(Box::new(f));
        if let Some(f) = rejected { drop(f); } else { self.shared.core.wake(); }
    }

    #[inline(always)]
    pub fn availability(&self) -> Availability { self.shared.core.availability() }

    /// Why the overlay is `Unavailable`: the window, its GPU surface, or showing it failed.
    #[inline(always)]
    pub fn failure(&self) -> Option<String> { self.shared.core.failure() }

    /// What draws the overlay, such as `Dx12 on Intel(R) UHD Graphics (IntegratedGpu),
    /// PreMultiplied`, once its surface exists; for logs.
    #[inline(always)]
    pub fn surface_description(&self) -> Option<String> { self.shared.core.surface_description() }
}
