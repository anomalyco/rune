use super::*;

/// Non-generic shared state backing [`OverlayHandle<T>`] and [`OverlayCore`].
#[derive(Default)]
pub(in crate::overlay) struct SharedCore {
    pub(in crate::overlay) native: Mutex<(Option<u32>, crate::OverlayCapabilities)>,
    pub(in crate::overlay) requests: Mutex<Requests>,
    pub(in crate::overlay) availability: AtomicU8,
    /// Why the platform could not create or show the overlay, while it can't.
    pub(in crate::overlay) failure: Mutex<Option<String>>,
    /// What draws the overlay: backend, adapter and alpha mode, once its surface exists.
    pub(in crate::overlay) surface: Mutex<Option<String>>,
    /// The event loop's wake-up for this overlay; empty until the loop runs.
    pub(in crate::overlay) wake: Mutex<Option<Waker>>,
    /// What the overlay's meter last published.
    pub(in crate::overlay) stats: Arc<Mutex<crate::SurfaceStats>>,
    /// Bounded zero-allocation ring buffer of app-injected `PointerInput` events.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::overlay) pointers: Mutex<pointer_inject::PointerQueue>,
    /// Latest physical top-left origin and backing scale for `OverlayHandle::screen_to_local`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::overlay) screen_transform: Mutex<Option<((i32, i32), f32)>>,
    /// Latest requested `inhibit_idle` state (`OverlayOptions::inhibit_idle` or the most recent
    /// `OverlayHandle::set_inhibit_idle`), readable immediately before the event loop applies it.
    pub(in crate::overlay) inhibit_idle: AtomicBool,
    /// Latest requested `inhibit_shortcuts` state (`OverlayOptions::inhibit_shortcuts` or the most
    /// recent `OverlayHandle::set_inhibit_shortcuts`), readable immediately before the event loop
    /// applies it.
    pub(in crate::overlay) inhibit_shortcuts: AtomicBool,
    /// `OverlayHandle::close` was called; further calls on this handle neither queue nor wake.
    pub(in crate::overlay) closed: AtomicBool,
}

impl SharedCore {
    #[inline]
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn wake(&self) {
        if self.is_closed() {
            return;
        }
        let wake = self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(in crate::overlay) fn request(&self, f: impl FnOnce(&mut Requests)) {
        if self.is_closed() {
            return;
        }
        f(&mut self.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        self.wake();
    }

    fn mark_closed(&self) -> bool {
        !self.closed.swap(true, Ordering::AcqRel)
    }

    fn finish_close(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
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

    fn set_input(&self, input: OverlayInput) { self.request(|q| q.input = Some(input)); }
    fn set_follow_pointer(&self, follow: bool) { self.request(|q| q.follow_pointer = Some(follow)); }
    fn refollow_pointer(&self) { self.request(|q| q.refollow = true); }
    fn set_placement(&self, placement: Option<OverlayPlacement>) { self.request(|q| q.placement = Some(placement)); }
    fn set_display(&self, display: DisplayTarget) { self.request(|q| q.display = Some(display)); }
    fn request_keys(&self) { self.request(|q| q.keys = Some(KeyRequest::Take)); }
    fn release_keys(&self) { self.request(|q| q.keys = Some(KeyRequest::Release)); }
    #[cfg(not(target_arch = "wasm32"))]
    fn activation_token(&self, reply: requests::TokenReply) {
        let rejected = self.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).tokens.push(reply);
        if let Some(reply) = rejected {
            reply(None);
        } else {
            self.wake();
        }
    }
    fn window_number(&self) -> Option<u32> { crate::sync::lock_unpoisoned(&self.native).0 }
    fn capture_exclusion(&self) -> OverlaySupport { self.capabilities().capture_exclusion }
    fn capabilities(&self) -> crate::OverlayCapabilities { crate::sync::lock_unpoisoned(&self.native).1 }
    fn set_exclude_from_capture(&self, exclude: bool) { self.request(|q| q.exclude_from_capture = Some(exclude)); }
    fn set_xwayland_input(&self, allow: bool) { self.request(|q| q.xwayland_input = Some(allow)); }
    fn set_inhibit_idle(&self, inhibit: bool) {
        if self.is_closed() {
            return;
        }
        {
            let mut q = crate::sync::lock_unpoisoned(&self.requests);
            q.inhibit_idle = Some(inhibit);
            self.inhibit_idle.store(inhibit, Ordering::Release);
        }
        self.wake();
    }
    fn inhibits_idle(&self) -> bool { self.inhibit_idle.load(Ordering::Acquire) }
    fn set_inhibit_shortcuts(&self, inhibit: bool) {
        if self.is_closed() {
            return;
        }
        {
            let mut q = crate::sync::lock_unpoisoned(&self.requests);
            q.inhibit_shortcuts = Some(inhibit);
            self.inhibit_shortcuts.store(inhibit, Ordering::Release);
        }
        self.wake();
    }
    fn inhibits_shortcuts(&self) -> bool { self.inhibit_shortcuts.load(Ordering::Acquire) }
    fn set_outside(&self, area: Option<crate::OutsideArea>) { self.request(|q| q.outside = Some(area)); }
    fn set_wayland_layer(&self, layer: crate::WaylandLayer) { self.request(|q| q.wayland_layer = Some(layer)); }
    fn set_exclusive_zone(&self, zone: crate::ExclusiveZone) { self.request(|q| q.exclusive_zone = Some(zone)); }
    fn set_span_edge(&self, span: bool) { self.request(|q| q.span_edge = Some(span)); }
    fn set_span_insets(&self, insets: Option<(f32, f32)>) {
        let next = match insets {
            Some((start, end)) => match wayland_layer::sanitize_span_insets(start, end) {
                Some(pair) => Some(pair),
                None => return,
            },
            None => None,
        };
        self.request(|q| q.span_insets = Some(next));
    }
    fn surface_stats(&self) -> crate::SurfaceStats { crate::frame::surface_stats::read(&self.stats) }
    fn show(&self) { self.request(|q| q.visibility = Some(Visibility::Show(Duration::ZERO))); }
    fn hide(&self) { self.request(|q| q.visibility = Some(Visibility::Hide(Duration::ZERO))); }
    fn fade_in(&self, duration: Duration) { self.request(|q| q.visibility = Some(Visibility::Show(duration))); }
    fn fade_out(&self, duration: Duration) { self.request(|q| q.visibility = Some(Visibility::Hide(duration))); }
    fn set_macos_level(&self, level: isize) { self.request(|q| q.macos_level = Some(level)); }
    fn set_window_backdrop(&self, backdrop: crate::WindowBackdrop) { self.request(|q| q.window_backdrop = Some(backdrop)); }
    fn set_edge(&self, edge: ScreenEdge) { self.request(|q| q.edge = Some(edge)); }
    fn place(&self, edge: ScreenEdge, margin: f32) {
        self.request(|q| {
            q.edge = Some(edge);
            q.margin = Some(margin);
        });
    }
    fn set_align(&self, align: Align, inset: f32) { self.request(|q| q.align = Some((align, inset))); }
    fn resize(&self, size: (f32, f32)) { self.request(|q| q.size = Some(size)); }
    fn availability(&self) -> Availability {
        match self.availability.load(Ordering::Acquire) {
            1 => Availability::Available,
            2 => Availability::Unavailable,
            _ => Availability::Unknown,
        }
    }
    fn failure(&self) -> Option<String> { crate::sync::lock_unpoisoned(&self.failure).clone() }
    fn surface_description(&self) -> Option<String> { crate::sync::lock_unpoisoned(&self.surface).clone() }
    #[cfg(not(target_arch = "wasm32"))]
    fn send_pointer(&self, event: crate::PointerInput) {
        if self.is_closed() {
            return;
        }
        let should_wake = self.pointers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event);
        if should_wake { self.wake(); }
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn screen_to_local(&self, screen_px: (i32, i32)) -> Option<(f32, f32)> {
        let transform = *self.screen_transform.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        pointer_inject::screen_to_local(transform, screen_px)
    }
}

pub(in crate::overlay) struct Shared<T> {
    pub(in crate::overlay) core: Arc<SharedCore>,
    pub(in crate::overlay) updates: Mutex<requests::UpdateQueue<T>>,
    pub(in crate::overlay) after_hidden: Mutex<requests::AfterHiddenQueue<T>>,
    pub(in crate::overlay) after_presented: Mutex<requests::AfterPresentedQueue<T>>,
}

#[cfg(test)]
impl<T> Default for Shared<T> {
    fn default() -> Self {
        Self { core: Arc::default(), updates: Mutex::default(), after_hidden: Mutex::default(), after_presented: Mutex::default() }
    }
}

/// Shows, hides, moves and feeds an overlay from any thread; every call wakes the event loop.
pub struct OverlayHandle<T: 'static> {
    pub(in crate::overlay) shared: Arc<Shared<T>>,
}

impl<T> Clone for OverlayHandle<T> {
    fn clone(&self) -> Self {
        OverlayHandle { shared: self.shared.clone() }
    }
}

impl<T: 'static> OverlayHandle<T> {
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::overlay) fn pending() -> (Arc<Shared<T>>, Self) {
        let shared = Arc::new(Shared {
            core: Arc::default(),
            updates: Mutex::default(),
            after_hidden: Mutex::default(),
            after_presented: Mutex::default(),
        });
        (shared.clone(), Self { shared })
    }

    pub(crate) fn disconnected() -> Self {
        let core = Arc::new(SharedCore::default());
        core.closed.store(true, Ordering::Release);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = core.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).tokens.close();
        Self {
            shared: Arc::new(Shared {
                core,
                updates: Mutex::new(requests::UpdateQueue::Closed),
                after_hidden: Mutex::new(requests::AfterHiddenQueue::Closed),
                after_presented: Mutex::new(requests::AfterPresentedQueue::Closed),
            }),
        }
    }

    /// Takes effect on the next event-loop turn, or after the current owned drag releases.
    #[inline(always)]
    pub fn set_input(&self, input: OverlayInput) { self.shared.core.set_input(input); }
    #[inline(always)]
    pub fn set_follow_pointer(&self, follow: bool) { self.shared.core.set_follow_pointer(follow); }
    /// Moves a shown [`DisplayTarget::UnderPointer`] overlay to the display under the pointer
    /// when two calls in a row find it on the same other display; at once, without taking
    /// focus. A caller's own pace
    /// (a HUD's few checks a second) instead of `follow_pointer`'s pointer watch. Windows and
    /// X11; elsewhere it does nothing.
    #[inline(always)]
    pub fn refollow_pointer(&self) { self.shared.core.refollow_pointer(); }
    /// None restores the spec's legacy edge placement.
    #[inline(always)]
    pub fn set_placement(&self, placement: Option<OverlayPlacement>) { self.shared.core.set_placement(placement); }
    #[inline(always)]
    pub fn set_display(&self, display: DisplayTarget) { self.shared.core.set_display(display); }

    /// Request keyboard focus without application activation, for a shown `KeyPolicy::OnDemand`
    /// or `KeyPolicy::Exclusive` overlay where `capabilities().nonactivating_keys` is
    /// `Supported` (see `KeyPolicy`).
    #[inline(always)]
    pub fn request_keys(&self) { self.shared.core.request_keys(); }

    /// Gives the keys back without hiding: on Wayland layer-shell the surface's keyboard
    /// interactivity returns to none, the layer stays mapped, and the overlay hears a blur at
    /// once (compositors may send no `wl_keyboard.leave`). A later `request_keys` takes them
    /// again. Other hosts do nothing yet. The latest of `request_keys` and `release_keys` in
    /// one event-loop turn wins.
    #[inline(always)]
    pub fn release_keys(&self) { self.shared.core.release_keys(); }

    /// Asks for an XDG activation token to hand a program launched from the overlay (as
    /// `XDG_ACTIVATION_TOKEN`), so the compositor lets its window come to the front. Call it
    /// before hiding the overlay or releasing keyboard focus: the token request is committed on
    /// the event loop's next turn ahead of that turn's show, hide, or `release_keys` without
    /// blocking the event thread in a compositor roundtrip. On Wayland's layer shell, `reply`
    /// runs on the event thread once the compositor sends `done` (even after a same-turn hide or
    /// `release_keys`); elsewhere, while the overlay is not shown or has no live surface, or
    /// when the compositor gives no token, `reply` runs with `None`. Every request is answered
    /// once, including with `None` if the request times out or the overlay closes or drops first.
    ///
    /// ```no_run
    /// # fn launch(handle: &rune::OverlayHandle<()>) {
    /// handle.activation_token(|token| {
    ///     let mut cmd = std::process::Command::new("firefox");
    ///     if let Some(token) = token { cmd.env("XDG_ACTIVATION_TOKEN", token); }
    ///     let _ = cmd.spawn();
    /// });
    /// handle.hide();
    /// # }
    /// ```
    pub fn activation_token(&self, reply: impl FnOnce(Option<String>) + Send + 'static) {
        #[cfg(target_arch = "wasm32")]
        reply(None);
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.core.activation_token(Box::new(reply));
    }

    /// Injects a pointer event from an external source (such as a low-level hook or another
    /// thread) into this overlay's hit-testing, hover, press, drag, and wheel pipeline.
    ///
    /// Coordinates in `event` are overlay-local logical points from the top-left corner (as
    /// returned by [`Self::screen_to_local`]). Injected events bypass `OverlayInput::None` and
    /// `OverlayInput::Regions` OS click-through gating, are dropped while the overlay is hidden,
    /// fading out, or not yet created, never move or change the OS cursor, never activate or
    /// focus the overlay, and never start native `window_drag` or OS `drag_out` sessions.
    ///
    /// ```no_run
    /// # fn forward(overlay: &rune::OverlayHandle<()>, hook_x: i32, hook_y: i32) {
    /// use rune::{PointerButton, PointerInput};
    ///
    /// if let Some((x, y)) = overlay.screen_to_local((hook_x, hook_y)) {
    ///     overlay.send_pointer(PointerInput::move_to(x, y));
    ///     overlay.send_pointer(PointerInput::down(x, y, PointerButton::Primary));
    ///     overlay.send_pointer(PointerInput::up(x, y, PointerButton::Primary));
    /// }
    /// # }
    /// ```
    #[inline(always)]
    pub fn send_pointer(&self, event: crate::PointerInput) {
        #[cfg(target_arch = "wasm32")]
        let _ = event;
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.core.send_pointer(event);
    }

    /// Converts desktop physical screen pixels into overlay-local logical points suitable for
    /// [`Self::send_pointer`], using the overlay's last published position and backing scale
    /// with zero OS calls. Returns `None` while the overlay is hidden, fading out, not yet
    /// created, or on hosts without global window positions (Wayland).
    ///
    /// ```no_run
    /// # fn convert(overlay: &rune::OverlayHandle<()>) {
    /// if let Some((x, y)) = overlay.screen_to_local((320, 180)) {
    ///     overlay.send_pointer(rune::PointerInput::move_to(x, y));
    /// }
    /// # }
    /// ```
    #[inline(always)]
    pub fn screen_to_local(&self, screen_px: (i32, i32)) -> Option<(f32, f32)> {
        #[cfg(target_arch = "wasm32")]
        { let _ = screen_px; None }
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.core.screen_to_local(screen_px)
    }

    /// macOS panel CGWindowID for an explicit ScreenCaptureKit exclusion filter. Available
    /// at native creation (see `on_created`/`prewarm`); a new one with each window made.
    #[inline(always)]
    pub fn window_number(&self) -> Option<u32> { self.shared.core.window_number() }

    /// Result of the native capture-exclusion request. Linux reports Unsupported.
    #[inline(always)]
    pub fn capture_exclusion(&self) -> OverlaySupport { self.shared.core.capture_exclusion() }
    #[inline(always)]
    pub fn capabilities(&self) -> crate::OverlayCapabilities { self.shared.core.capabilities() }
    /// Changes `OverlayOptions::exclude_from_capture` on the live window. It applies only while
    /// the overlay is shown; set while hidden, it takes effect at the next show, so there is no
    /// need to toggle it around show and hide.
    #[inline(always)]
    pub fn set_exclude_from_capture(&self, exclude: bool) { self.shared.core.set_exclude_from_capture(exclude); }
    /// Changes `OverlayOptions::xwayland_input`. It applies when the surface is next made, so
    /// a call before `show` in the same turn covers that show.
    #[inline(always)]
    pub fn set_xwayland_input(&self, allow: bool) { self.shared.core.set_xwayland_input(allow); }
    /// Changes `OverlayOptions::inhibit_idle`, shown or not; the latest call in one event-loop
    /// turn wins. On Wayland layer-shell, a shown surface takes or lets go of its
    /// `zwp_idle_inhibitor_v1` at once without a frame and refreshes
    /// `OverlayCapabilities::idle_inhibit`; a call before the overlay's first surface is kept for
    /// it. Where `OverlayCapabilities::idle_inhibit` is `Unsupported`, nothing is sent.
    ///
    /// ```no_run
    /// # fn keep_awake(overlay: &rune::OverlayHandle<()>) {
    /// overlay.set_inhibit_idle(true);
    /// assert!(overlay.inhibits_idle());
    /// # }
    /// ```
    #[inline(always)]
    pub fn set_inhibit_idle(&self, inhibit: bool) { self.shared.core.set_inhibit_idle(inhibit); }
    /// Whether idle inhibition is currently requested: `OverlayOptions::inhibit_idle` as built, or
    /// the latest `OverlayHandle::set_inhibit_idle` call, before the event loop has applied it.
    #[inline(always)]
    pub fn inhibits_idle(&self) -> bool { self.shared.core.inhibits_idle() }
    /// Changes `OverlayOptions::inhibit_shortcuts`, shown or not; the latest call in one
    /// event-loop turn wins. On Wayland layer-shell for a key-taking overlay, a shown surface
    /// creates or destroys its `zwp_keyboard_shortcuts_inhibitor_v1` at once without a frame or
    /// commit and refreshes `OverlayCapabilities::shortcuts_inhibit`; a call before the overlay's
    /// first surface is kept for it. Where `OverlayCapabilities::shortcuts_inhibit` is
    /// `Unsupported`, nothing is sent.
    ///
    /// ```no_run
    /// # fn grab_shortcuts(overlay: &rune::OverlayHandle<()>) {
    /// overlay.set_inhibit_shortcuts(true);
    /// assert!(overlay.inhibits_shortcuts());
    /// # }
    /// ```
    #[inline(always)]
    pub fn set_inhibit_shortcuts(&self, inhibit: bool) { self.shared.core.set_inhibit_shortcuts(inhibit); }
    /// Whether compositor keyboard shortcut inhibition is currently requested:
    /// `OverlayOptions::inhibit_shortcuts` as built, or the latest
    /// `OverlayHandle::set_inhibit_shortcuts` call, before the event loop has applied it.
    #[inline(always)]
    pub fn inhibits_shortcuts(&self) -> bool { self.shared.core.inhibits_shortcuts() }
    /// Sets or clears the active outside-press catcher area (requires
    /// [`ConfiguredOverlay::outside`](crate::ConfiguredOverlay::outside)). The area is retained
    /// across hide/show until the next call, and the latest call in one event-loop turn wins.
    /// On Wayland layer-shell, updating holes or edge bands commits only the affected catcher
    /// surface(s) with no overlay redraw and does not affect an in-flight press outside the new
    /// exclusions; `None` destroys all catchers. Elsewhere this does nothing.
    #[inline(always)]
    pub fn set_outside(&self, area: Option<crate::OutsideArea>) { self.shared.core.set_outside(area); }
    /// Changes the Wayland `zwlr_layer_shell_v1` layer (`ConfiguredOverlay::wayland_layer`),
    /// shown or not. On layer-shell v2+ this updates in place via
    /// `zwlr_layer_surface_v1.set_layer` without recreating the surface; on v1 it recreates the
    /// layer surface cleanly. Any active outside-press catcher follows the new layer unless pinned
    /// with [`ConfiguredOverlay::outside_layer`](crate::ConfiguredOverlay::outside_layer). Ignored
    /// on other platforms.
    #[inline(always)]
    pub fn set_wayland_layer(&self, layer: crate::WaylandLayer) { self.shared.core.set_wayland_layer(layer); }
    /// Changes the Wayland `zwlr_layer_surface_v1.set_exclusive_zone` policy
    /// (`ConfiguredOverlay::exclusive_zone`) in place without recreating the surface (for example
    /// switching between `ExclusiveZone::Reserve(44)` and `ExclusiveZone::None` for auto-hide, or
    /// toggling `ExclusiveZone::Ignore`). Also updates an active outside-press catcher's exclusive
    /// zone (`0` when the overlay resolves to `>= 0`, `-1` when `< 0`) in place. Ignored on other
    /// platforms.
    #[inline(always)]
    pub fn set_exclusive_zone(&self, zone: crate::ExclusiveZone) { self.shared.core.set_exclusive_zone(zone); }
    /// Changes whether an edge-placed overlay spans the full length of its anchored
    /// [`ScreenEdge`] (`ConfiguredOverlay::span_edge`), updating anchors, margins, size, and
    /// per-axis content sizing in place.
    #[inline(always)]
    pub fn set_span_edge(&self, span: bool) { self.shared.core.set_span_edge(span); }
    /// Sets or clears independent perpendicular `(start, end)` margins (signed logical points) for
    /// a [`ConfiguredOverlay::span_edge`](crate::ConfiguredOverlay::span_edge) overlay, updating
    /// margins and any [`OutsideHoleFrame::Overlay`](crate::OutsideHoleFrame::Overlay) catcher
    /// region in place without recreating the layer surface.
    ///
    /// On `Top` and `Bottom` edges, `start` is `left` and `end` is `right`; on `Left` and `Right`
    /// edges, `start` is `top` and `end` is `bottom`. Signed negative values (such as
    /// `Some((-42.0, 0.0))`) are preserved and rounded to `i32` for
    /// `zwlr_layer_surface_v1.set_margin`. Pass `None` to reset both ends back to the edge
    /// placement's scalar `inset`. Calls where either value is non-finite (`NaN` or `±inf`) are
    /// ignored. Ignored on non-Wayland platforms and when `span_edge` is `false`.
    #[inline(always)]
    pub fn set_span_insets(&self, insets: Option<(f32, f32)>) { self.shared.core.set_span_insets(insets); }

    /// The overlay's frame counts: redraws, presents, failed drawable acquisitions, loop turns
    /// and pacing: current totals, and per-second rates updated once a second while it draws.
    #[inline(always)]
    pub fn surface_stats(&self) -> crate::SurfaceStats { self.shared.core.surface_stats() }

    /// Reveal the overlay. Prewarmed macOS overlays refresh hidden changes before reveal,
    /// preserving motion elapsed since each commit, even when show arrives in a later turn.
    /// Unretained hosts show settled, unless built with `ConfiguredOverlay::animate_reveal`.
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
    /// Like `show`, fading the window's alpha in from zero over `duration` on macOS
    /// (AppKit's default ease). Elsewhere the overlay appears at once.
    #[inline(always)]
    pub fn fade_in(&self, duration: Duration) { self.shared.core.fade_in(duration); }

    /// Like `hide`, fading the window's alpha out over `duration` on macOS and Windows before
    /// it goes. Input stops at once, but the overlay keeps drawing until the fade ends, so
    /// motion started in the same turn (an exit transition, a poll stepping its own animation)
    /// plays out during it, and frames still queued for the screen reach it. A GPU surface
    /// given back while hidden goes only once the fade ends. Showing again cancels the fade,
    /// and that motion carries on from where it is. Elsewhere the overlay hides at once.
    #[inline(always)]
    pub fn fade_out(&self, duration: Duration) { self.shared.core.fade_out(duration); }

    /// Change the macOS window level (`NSWindow.Level`, e.g. 3 for `.floating`), shown or not.
    /// Overrides `OverlayOptions::level`; other platforms ignore it.
    #[inline(always)]
    pub fn set_macos_level(&self, level: isize) { self.shared.core.set_macos_level(level); }

    /// Requests a whole-window system backdrop material ([`WindowBackdrop`](crate::WindowBackdrop))
    /// for this overlay at runtime, retained across hide/show and native recreation.
    ///
    /// On Windows 11 Build 22621+ DirectComposition GPU overlays, this updates
    /// `DWMWA_SYSTEMBACKDROP_TYPE` (and syncs `DWMWA_USE_IMMERSIVE_DARK_MODE` while active). On
    /// Linux Wayland GPU overlays (`zwlr_layer_shell_v1` and toplevel fallbacks),
    /// [`WindowBackdrop::Blur`](crate::WindowBackdrop::Blur) attaches a compositor blur region via
    /// `ext_background_effect_v1` (with `org_kde_kwin_blur_manager` fallback). Both report the
    /// OS-confirmed state through [`Cx::window_backdrop`](crate::Cx::window_backdrop). On Windows
    /// 11, DWM draws Mica, Mica Alt, and Desktop Acrylic only while the overlay is the foreground
    /// window and shows its own solid neutral fallback when unfocused, so a non-activating overlay
    /// (`KeyPolicy::None`) never shows the live material even while
    /// [`Cx::window_backdrop`](crate::Cx::window_backdrop) reports `is_active() == true`. On
    /// Wayland, neither blur protocol ties blur to focus, so compositors such as KWin blur
    /// non-activating layer-shell overlays subject to compositor policy. Safe to call from any
    /// thread; ignored on unsupported platforms.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, OverlaySpec, WindowBackdrop, el};
    ///
    /// let mut app = App::new(AppSpec::new("Host", (480.0, 320.0), || (), |_, _| el()));
    /// let overlay = app.overlay(OverlaySpec::new("hud", (240.0, 72.0), |_: &(), _| el()), ());
    /// overlay.set_window_backdrop(WindowBackdrop::Acrylic);
    /// ```
    #[inline(always)]
    pub fn set_window_backdrop(&self, backdrop: crate::WindowBackdrop) {
        self.shared.core.set_window_backdrop(backdrop);
    }

    #[inline(always)]
    pub fn set_edge(&self, edge: ScreenEdge) { self.shared.core.set_edge(edge); }

    /// Moves the overlay to `edge`, `margin` points in.
    #[inline(always)]
    pub fn place(&self, edge: ScreenEdge, margin: f32) { self.shared.core.place(edge, margin); }

    /// Moves the overlay along its edge: centred, or `inset` points from the start or end.
    #[inline(always)]
    pub fn set_align(&self, align: Align, inset: f32) { self.shared.core.set_align(align, inset); }

    /// Resizes the overlay (points), keeping its edge and alignment. An overlay that fits its
    /// content (`ConfiguredOverlay::fit_content_height`) takes only the width. On an axis the
    /// compositor sizes (`ConfiguredOverlay::span_edge`, `OverlayPlacement::FullScreen`), the
    /// value is ignored.
    #[inline(always)]
    pub fn resize(&self, size: (f32, f32)) { self.shared.core.resize(size); }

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
