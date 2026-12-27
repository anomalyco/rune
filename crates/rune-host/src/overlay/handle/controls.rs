use std::sync::atomic::Ordering;

use super::{
    Align, DisplayTarget, KeyRequest, OverlayHandle, OverlayInput, OverlayPlacement, OverlaySupport,
    ScreenEdge, SharedCore, wayland_layer,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::{pointer_inject, requests};

impl SharedCore {
    fn set_input(&self, input: OverlayInput) { self.request(|q| q.input = Some(input)); }
    fn set_follow_pointer(&self, follow: bool) { self.request(|q| q.follow_pointer = Some(follow)); }
    fn refollow_pointer(&self) { self.request(|q| q.refollow = true); }
    fn set_placement(&self, placement: Option<OverlayPlacement>) { self.request(|q| q.placement = Some(placement)); }
    fn set_pointer_edge(&self, policy: crate::PointerEdgePolicy) {
        if self.is_closed() {
            return;
        }
        {
            let mut q = crate::sync::lock_unpoisoned(&self.requests);
            q.pointer_edge = Some(policy);
            self.pointer_edge.store(policy.to_u8(), Ordering::Release);
        }
        self.wake();
    }
    fn pointer_edge(&self) -> crate::PointerEdgePolicy {
        crate::PointerEdgePolicy::from_u8(self.pointer_edge.load(Ordering::Acquire))
    }
    fn set_pointer_insets(&self, insets: [f32; 4]) {
        if self.is_closed() {
            return;
        }
        let insets = crate::overlay::options::sanitize_pointer_insets(insets);
        {
            let mut q = crate::sync::lock_unpoisoned(&self.requests);
            q.pointer_insets = Some(insets);
            *crate::sync::lock_unpoisoned(&self.pointer_insets) = insets;
        }
        self.wake();
    }
    fn pointer_insets(&self) -> [f32; 4] {
        *crate::sync::lock_unpoisoned(&self.pointer_insets)
    }
    fn set_display(&self, display: DisplayTarget) { self.request(|q| q.display = Some(display)); }
    fn request_keys(&self) { self.request(|q| q.keys = Some(KeyRequest::Take)); }
    fn release_keys(&self) { self.request(|q| q.keys = Some(KeyRequest::Release)); }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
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
    fn set_suspend_during_file_dialog(&self, suspend: bool) {
        if self.is_closed() {
            return;
        }
        {
            let mut q = crate::sync::lock_unpoisoned(&self.requests);
            q.suspend_during_file_dialog = Some(suspend);
            self.suspend_during_file_dialog.store(suspend, Ordering::Release);
        }
        self.wake();
    }
    fn suspends_during_file_dialog(&self) -> bool {
        self.suspend_during_file_dialog.load(Ordering::Acquire)
    }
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
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn send_pointer(&self, event: crate::PointerInput) {
        if self.is_closed() {
            return;
        }
        let should_wake = self.pointers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event);
        if should_wake { self.wake(); }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn screen_to_local(&self, screen_px: (i32, i32)) -> Option<(f32, f32)> {
        let transform = *self.screen_transform.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        pointer_inject::screen_to_local(transform, screen_px)
    }
}

impl<T: 'static> OverlayHandle<T> {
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
    /// Changes [`OverlaySpec::pointer_edge`](crate::OverlaySpec::pointer_edge) for
    /// [`OverlayPlacement::FollowPointer`] and [`OverlayPlacement::AtPointer`], shown or not;
    /// the latest call in one event-loop turn wins. Takes effect immediately without rebuilding
    /// or redrawing the view when [`OverlayInput::None`] is active. Ignored by non-pointer
    /// placements.
    #[inline(always)]
    pub fn set_pointer_edge(&self, policy: crate::PointerEdgePolicy) {
        self.shared.core.set_pointer_edge(policy);
    }
    /// The pointer edge policy currently requested:
    /// [`OverlaySpec::pointer_edge`](crate::OverlaySpec::pointer_edge) as built, or the latest
    /// [`Self::set_pointer_edge`] call, before the event loop has applied it.
    #[inline(always)]
    pub fn pointer_edge(&self) -> crate::PointerEdgePolicy {
        self.shared.core.pointer_edge()
    }
    /// Changes [`OverlaySpec::pointer_insets`](crate::OverlaySpec::pointer_insets) (CSS-order
    /// `[top, right, bottom, left]` in logical points) for `AtPointer` and `FollowPointer`.
    #[inline(always)]
    pub fn set_pointer_insets(&self, insets: [f32; 4]) {
        self.shared.core.set_pointer_insets(insets);
    }
    /// The pointer-clamping insets currently requested (CSS-order `[top, right, bottom, left]`).
    #[inline(always)]
    pub fn pointer_insets(&self) -> [f32; 4] {
        self.shared.core.pointer_insets()
    }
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
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        reply(None);
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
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
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let _ = event;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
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
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        { let _ = screen_px; None }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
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
    /// Changes [`OverlaySpec::suspend_during_file_dialog`](crate::OverlaySpec::suspend_during_file_dialog),
    /// shown or not; the latest call in one event-loop turn wins.
    ///
    /// Enabling it while a file dialog is already open suspends a shown overlay immediately;
    /// disabling it while suspended restores the overlay immediately without waiting for the
    /// dialog to close.
    #[inline(always)]
    pub fn set_suspend_during_file_dialog(&self, suspend: bool) {
        self.shared.core.set_suspend_during_file_dialog(suspend);
    }
    /// Whether this overlay is configured to temporarily hide while a native file dialog is open:
    /// [`OverlaySpec::suspend_during_file_dialog`](crate::OverlaySpec::suspend_during_file_dialog)
    /// as built, or the latest [`Self::set_suspend_during_file_dialog`] call, before the event
    /// loop has applied it.
    #[inline(always)]
    pub fn suspends_during_file_dialog(&self) -> bool {
        self.shared.core.suspends_during_file_dialog()
    }
    /// Sets or clears the active outside-press catcher area (requires
    /// [`OverlaySpec::outside`](crate::OverlaySpec::outside)). The area is retained
    /// across hide/show until the next call, and the latest call in one event-loop turn wins.
    /// On Wayland layer-shell, updating holes or edge bands commits only the affected catcher
    /// surface(s) with no overlay redraw and does not affect an in-flight press outside the new
    /// exclusions; `None` destroys all catchers. Elsewhere this does nothing.
    #[inline(always)]
    pub fn set_outside(&self, area: Option<crate::OutsideArea>) { self.shared.core.set_outside(area); }
    /// Changes the Wayland `zwlr_layer_shell_v1` layer (`OverlaySpec::wayland_layer`),
    /// shown or not. On layer-shell v2+ this updates in place via
    /// `zwlr_layer_surface_v1.set_layer` without recreating the surface; on v1 it recreates the
    /// layer surface cleanly. Any active outside-press catcher follows the new layer unless pinned
    /// with [`OverlaySpec::outside_layer`](crate::OverlaySpec::outside_layer). Ignored
    /// on other platforms.
    #[inline(always)]
    pub fn set_wayland_layer(&self, layer: crate::WaylandLayer) { self.shared.core.set_wayland_layer(layer); }
    /// Changes the Wayland `zwlr_layer_surface_v1.set_exclusive_zone` policy
    /// (`OverlaySpec::exclusive_zone`) in place without recreating the surface (for example
    /// switching between `ExclusiveZone::Reserve(44)` and `ExclusiveZone::None` for auto-hide, or
    /// toggling `ExclusiveZone::Ignore`). Also updates an active outside-press catcher's exclusive
    /// zone (`0` when the overlay resolves to `>= 0`, `-1` when `< 0`) in place. Ignored on other
    /// platforms.
    #[inline(always)]
    pub fn set_exclusive_zone(&self, zone: crate::ExclusiveZone) { self.shared.core.set_exclusive_zone(zone); }
    /// Changes whether an edge-placed overlay spans the full length of its anchored
    /// [`ScreenEdge`] (`OverlaySpec::span_edge`), updating anchors, margins, size, and
    /// per-axis content sizing in place.
    #[inline(always)]
    pub fn set_span_edge(&self, span: bool) { self.shared.core.set_span_edge(span); }
    /// Sets or clears independent perpendicular `(start, end)` margins (signed logical points) for
    /// a [`OverlaySpec::span_edge`](crate::OverlaySpec::span_edge) overlay, updating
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
    /// 11, Rune keeps the overlay's non-client frame marked active (`WS_ACTIVECAPTION`) while a
    /// backdrop is active so DWM draws live Mica, Mica Alt, and Desktop Acrylic on non-activating
    /// overlays (`KeyPolicy::None`) without stealing focus (system policies such as Battery Saver,
    /// High Contrast, or disabled Transparency Effects still show Windows' neutral fallback). On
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
    /// content (`OverlaySpec::fit_content_height`) takes only the width. On an axis the
    /// compositor sizes (`OverlaySpec::span_edge`, `OverlayPlacement::FullScreen`), the
    /// value is ignored.
    #[inline(always)]
    pub fn resize(&self, size: (f32, f32)) { self.shared.core.resize(size); }
}
