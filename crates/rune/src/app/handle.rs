//! Thread-safe handle for driving a running [`App`](super::App) from any thread.

use std::sync::Arc;

use crate::el::Tx;

use super::Shared;

/// Opens, focuses, closes and feeds a running `App` from any thread. Every call wakes the event
/// loop; nothing polls. Window requests collapse to the latest.
pub struct AppHandle<S: 'static> {
    pub(crate) shared: Arc<Shared<S>>,
}

impl<S: 'static> Clone for AppHandle<S> {
    fn clone(&self) -> Self {
        AppHandle {
            shared: self.shared.clone(),
        }
    }
}

impl<S: 'static> AppHandle<S> {
    /// Wake the event loop so `AppSpec::poll` runs, also while the window is hidden; for a
    /// background thread that queued work for `poll` to drain.
    #[inline]
    pub fn wake(&self) { self.shared.core.wake_app(); }

    /// Show the window (creating it if needed), restore it if minimized, and activate the app
    /// with it in front, including the first open of a window that doesn't exist yet. A
    /// nonactivating panel takes keys without activating. The window open at launch doesn't
    /// activate the app beyond what the platform does at launch.
    #[inline]
    pub fn open(&self) { self.shared.core.open(); }

    /// Show or recreate the window without requesting focus. A minimized window stays minimized;
    /// open() also restores and activates it. Window-manager policy still applies.
    #[inline]
    pub fn show(&self) { self.shared.core.show(); }

    /// Hide the window, retaining its host and state. Does not run the close callback.
    #[inline]
    pub fn hide(&self) { self.shared.core.hide(); }

    /// Focus/activate an already-visible window, restoring it if minimized.
    /// On Wayland this requests attention; use activate(token) for compositor-authorized focus.
    #[inline]
    pub fn focus(&self) { self.shared.core.focus(); }

    /// Set the outer position in physical desktop pixels (negative coordinates are valid).
    /// Retained across recreation. Wayland does not support application window placement.
    #[inline]
    pub fn set_position(&self, position: (i32, i32)) { self.shared.core.set_position(position); }

    /// Place in display-local points. UnderPointer samples the pointer at this call;
    /// disconnected displays fall back to primary when the UI thread applies the request.
    /// Wayland does not permit application placement.
    #[inline]
    pub fn place(&self, display: crate::DisplayTarget, placement: crate::OverlayPlacement) {
        self.shared.core.place(display, placement);
    }

    /// Show and focus the window with an activation token another process forwarded
    /// (`XDG_ACTIVATION_TOKEN` on Wayland, `DESKTOP_STARTUP_ID` on X11), so the compositor
    /// lets it take focus. Where tokens don't exist this is `open`.
    #[inline]
    pub fn activate(&self, token: impl Into<String>) { self.shared.core.activate(token.into()); }

    /// Close the window as the close button would (`App::on_close` runs; without
    /// `keep_running` the app quits).
    #[inline]
    pub fn close(&self) { self.shared.core.close(); }

    /// Minimize the window, as `Tx::minimize` does from a handler. Does nothing for a hidden
    /// window, a panel or launcher, or one that can't minimize. After a `show` it minimizes
    /// the shown window; a later `open`, `focus`, `hide` or `close` cancels it, and it cancels
    /// an earlier `focus`.
    #[inline]
    pub fn minimize(&self) { self.shared.core.minimize(); }

    /// Quit the app: every open window's `App::on_quit` runs, the window closes without
    /// `on_close`, and `run` returns.
    ///
    /// On web this unmounts the app: its loop stops, its GPU device is destroyed, its listeners
    /// come off the page, the body style and title it changed go back, and the canvas Rune made
    /// is removed, while one passed in with [`App::canvas_id`](crate::App::canvas_id) stays,
    /// restyled as it was, for its owner. Another app may start straight away; it mounts once this
    /// one has gone. An app quit before it mounts never does.
    #[inline]
    pub fn quit(&self) { self.shared.core.quit(); }

    /// Quit the app as [`AppHandle::quit`] does, then start it again with the same arguments
    /// once this process has exited ([`Tx::relaunch`]). Web: as `quit`.
    #[inline]
    pub fn relaunch(&self) { self.shared.core.relaunch(); }

    /// Request an application quit routed through every live window's
    /// [`App::on_quit_request`](crate::App::on_quit_request) hook with
    /// [`QuitReason::User`](crate::QuitReason::User).
    #[inline]
    pub fn request_quit(&self) { self.shared.core.request_quit(); }

    /// Request an application quit followed by a relaunch, routed through every live window's
    /// [`App::on_quit_request`](crate::App::on_quit_request) hook with
    /// [`QuitReason::User`](crate::QuitReason::User).
    #[inline]
    pub fn request_relaunch(&self) { self.shared.core.request_relaunch(); }

    /// Request application quit consent for `reason` (for example
    /// [`QuitReason::Update`](crate::QuitReason::Update)) and invoke `on_decision` once with
    /// `true` when all live windows allow (keeping windows live until the caller invokes
    /// [`AppHandle::quit`] or [`Tx::quit`]), or `false` on cancellation, OS session end, or a
    /// superseding request.
    pub fn request_quit_then(
        &self,
        reason: crate::QuitReason,
        on_decision: impl FnOnce(bool) + Send + 'static,
    ) {
        self.shared.core.request_quit_then(reason, Box::new(on_decision));
    }

    /// Cancel a pending deferred quit/relaunch/update-handoff request or an approved handoff,
    /// returning quit consent to idle and firing any pending [`Self::request_quit_then`] callback
    /// with `false`.
    #[inline]
    pub fn cancel_quit(&self) { self.shared.core.cancel_quit(); }

    /// macOS: show or hide the app's Dock icon (and app menu) while it runs, switching between
    /// the regular and accessory activation policies. Does nothing elsewhere.
    #[inline]
    pub fn set_dock_icon(&self, visible: bool) {
        #[cfg(target_os = "macos")]
        if visible {
            crate::native_menu::register_native_menu();
        }
        self.shared.core.set_dock_icon(visible);
    }

    /// Override the native light or dark appearance across the whole application.
    ///
    /// On macOS this sets `NSApplication.sharedApplication.appearance` (`nil` for
    /// [`ColorScheme::System`](crate::ColorScheme::System), `NSAppearanceNameAqua` for `Light`,
    /// `NSAppearanceNameDarkAqua` for `Dark`), so native menus, open/save panels, traffic lights,
    /// system materials, and windows with no per-window override follow it. On Windows and Linux
    /// this applies to every window whose own color scheme is `ColorScheme::System`, including
    /// windows created or recreated later. Windows with an explicit per-window `Light` or `Dark`
    /// override keep their own scheme. Safe to call from any thread; no-op on web and headless.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ColorScheme, el};
    ///
    /// let app = App::new(AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()));
    /// let handle = app.handle();
    /// handle.set_color_scheme(ColorScheme::Dark);
    /// app.run();
    /// ```
    #[inline]
    pub fn set_color_scheme(&self, scheme: crate::ColorScheme) { self.shared.core.set_color_scheme(scheme); }

    /// Whether the window is on screen (shown, not hidden or closed). Minimized and occluded
    /// windows count as shown.
    #[inline]
    pub fn is_visible(&self) -> bool { self.shared.core.is_visible() }

    /// Whether the window is currently minimized.
    ///
    /// Returns `Some(true)` when the window is shown and minimized, `Some(false)` when it is shown
    /// and not minimized, and `None` before the window is created, while hidden or closed, or on
    /// backends that cannot reliably report minimized state (Wayland, web, mobile, and headless).
    /// Safe to call from any thread.
    #[inline]
    pub fn is_minimized(&self) -> Option<bool> { self.shared.core.is_minimized() }

    /// Identity of the live GPU adapter currently backing this app's window, or `None` when
    /// drawing on `CpuPainter`, in headless runs, before a GPU attaches, or while the GPU is
    /// released or lost. Safe to call from any thread.
    #[inline]
    pub fn gpu_adapter_info(&self) -> Option<rune_gpu::AdapterInfo> {
        self.shared.core.gpu_adapter_info()
    }

    /// Why the window couldn't be created last time (no display, no GPU adapter or device),
    /// until a later creation succeeds. Needs `keep_running` or `windowless` to stay alive.
    #[inline]
    pub fn window_error(&self) -> Option<String> { self.shared.core.window_error() }

    /// Dynamically mount an additional web island sharing this app's state `S` into
    /// `<canvas id="…">` while the app is running (or at startup if called before `App::run`).
    ///
    /// Mutating `S` in any island or via [`Self::update`] marks all sibling islands dirty and
    /// schedules their redraws. Call [`super::IslandHandle::unmount`] on the returned handle to
    /// tear down only that island. Ignored on native.
    pub fn mount_web_island(&self, island: super::WebIsland<S>) -> super::IslandHandle {
        let handle = super::IslandHandle::new(island.canvas_id());
        self.shared.push_web_island(island, handle.clone());
        handle
    }

    /// Samples this app's primary web canvas memory footprint on demand (GPU resources,
    /// configured canvas surface, per-island CPU runtime estimate, sharing flags, and app-wide
    /// shared resources reported once).
    ///
    /// Returns `None` on native targets, before the primary web canvas starts, or after it closes
    /// or unmounts. Costs nothing on frames where it is not called. If called re-entrantly while a
    /// frame is actively drawing, falls back to the last published snapshot (if any).
    #[inline]
    pub fn memory(&self) -> Option<super::IslandMemory> {
        sample_primary_memory_core(&self.shared.core)
    }

    /// Requests an immediate WebGPU swap-buffer release on this app's primary web canvas.
    ///
    /// When the canvas is visible and currently holds multiple swap-chain buffers on a WebGPU
    /// surface, Rune schedules a single uncapped `requestAnimationFrame` that synchronously
    /// unconfigures, reconfigures, and repaints the canvas to drop spare swap buffers without
    /// waking [`AppSpec::poll`](crate::AppSpec::poll). When the canvas is already hidden,
    /// occluded, or zero-sized, its WebGPU surface is unconfigured directly without scheduling
    /// `requestAnimationFrame`. Safe no-op on native targets, after close/unmount, on WebGL2 or
    /// CPU 2D canvases, on single-buffer surfaces, or when
    /// `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` disables release.
    #[inline]
    pub fn release_surface_buffers(&self) {
        #[cfg(any(target_arch = "wasm32", test))]
        self.shared.core.request_release_surface_buffers();
    }

    /// Change the state from this thread: `f` runs on the UI thread, in call order, even while no
    /// window shows, and the next frame commits it with the motion its `Tx` asks for.
    pub fn update(&self, f: impl FnOnce(&mut S, &mut Tx) + Send + 'static) {
        self.update_if(move |s, tx| { f(s, tx); true });
    }

    /// `update` for a timer or feed that often finds nothing new: `f` returns whether it changed
    /// state the view reads, as `AppSpec::poll` does. On false the view doesn't re-run and the
    /// window doesn't redraw (a hidden one doesn't refresh), while what `f` asked of its `Tx`
    /// still happens: clipboard, close and quit, menus, `wake_after`, and scrolls, which take
    /// a frame. Several updates drained together commit once if any returned true.
    ///
    /// Returning false after changing state the view reads leaves the screen stale until the
    /// next change.
    pub fn update_if(&self, f: impl FnOnce(&mut S, &mut Tx) -> bool + Send + 'static) {
        self.shared.push_update(Box::new(f));
    }

    /// Captures the running app's current laid-out frame as a static `[data-rune-static]` HTML
    /// and CSS first-frame snapshot on the UI thread without mutating layout, scroll, or
    /// animations.
    ///
    /// Call [`Tx::live_only`](crate::Tx::live_only) inside `f` when persisting the snapshot
    /// without changing view state so no extra view rebuild is triggered.
    pub fn snapshot_static_html(
        &self,
        opts: crate::StaticHtmlOptions,
        f: impl FnOnce(&mut S, Result<crate::StaticHtmlSnapshot, crate::StaticHtmlError>, &mut Tx) + Send + 'static,
    ) {
        self.update_if(move |_, tx| {
            tx.snapshot_static_html(opts, f);
            false
        });
    }

    /// Requests a Wayland `ext_session_lock_v1` screen lock on this app's display session.
    ///
    /// Create one [`WaylandSurface::SessionLock`](crate::WaylandSurface::SessionLock) overlay per
    /// connected display immediately after calling this method so the compositor receives the first
    /// locked frame before sending [`SessionLockEvent::Locked`](crate::SessionLockEvent::Locked),
    /// and watch [`App::on_displays`](crate::App::on_displays) to cover displays hot-plugged while
    /// locked.
    ///
    /// Dropping the returned [`SessionLockHandle`](crate::SessionLockHandle), closing lock
    /// overlays, panicking, or exiting without calling [`Self::unlock_session`] or
    /// [`SessionLockHandle::unlock`](crate::SessionLockHandle::unlock) leaves the session locked
    /// (fail-closed). On platforms without Wayland `ext_session_lock_v1` (Windows, macOS, X11,
    /// Android, `wasm32`) or compositors without `ext_session_lock_manager_v1`, `on_event`
    /// receives [`SessionLockEvent::Unsupported`](crate::SessionLockEvent::Unsupported).
    #[inline]
    pub fn lock_session(
        &self,
        on_event: impl FnMut(crate::SessionLockEvent) + Send + 'static,
    ) -> crate::SessionLockHandle {
        lock_session_core(&self.shared.core, Box::new(on_event))
    }

    /// Unlocks the currently held Wayland session lock (`ext_session_lock_v1.unlock_and_destroy`)
    /// and waits for a `wl_display.sync` roundtrip before delivering
    /// [`SessionLockEvent::Unlocked`](crate::SessionLockEvent::Unlocked).
    ///
    /// Has effect only while the session is confirmed `Locked`; calling it before `Locked` or
    /// when no lock is active is a no-op.
    #[inline]
    pub fn unlock_session(&self) {
        unlock_session_core(&self.shared.core);
    }

    /// Opens a secondary native window sharing this app's state `S` from any thread and returns
    /// its [`WindowHandle`](crate::WindowHandle) immediately.
    ///
    /// The window starts on the UI thread in the next event-loop turn (or at startup if called
    /// before [`App::run`](crate::App::run)). Requests queued on the returned handle before it
    /// starts apply once the window opens. Mutating `S` in either window or via
    /// [`AppHandle::update`] automatically marks all windows sharing `S` dirty and wakes them
    /// for the next frame. On `wasm32` (single-canvas web), returns a handle without opening a
    /// window.
    pub fn open_shared_window(&self, spec: crate::SharedWindowSpec<S>) -> crate::WindowHandle {
        let handle = crate::WindowHandle::new(&spec.key);
        #[cfg(not(target_arch = "wasm32"))]
        if !self.shared.push_shared_window(spec, handle.clone()) {
            mark_parent_closed_core(&handle);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = spec;
        handle
    }

    /// Opts in to non-consuming desktop-wide pointer motion and mouse button observation while
    /// this app is running.
    ///
    /// Returns [`DesktopPointerError::NotRunning`](crate::DesktopPointerError::NotRunning) if this
    /// app has not started yet or has already closed. See
    /// [`observe_desktop_pointer`](crate::observe_desktop_pointer) for coordinate, threading, and
    /// platform details.
    #[inline]
    pub fn observe_desktop_pointer(
        &self,
        on_event: impl FnMut(crate::DesktopPointerEvent) + Send + 'static,
    ) -> Result<crate::DesktopPointerSubscription, crate::DesktopPointerError> {
        check_running_for_desktop_pointer(&self.shared.core)?;
        super::shell_hooks::observe_desktop_pointer(on_event)
    }
}

#[inline(never)]
fn sample_primary_memory_core(core: &super::SharedCore) -> Option<super::IslandMemory> {
    #[cfg(target_arch = "wasm32")]
    {
        if core.is_closed() {
            return None;
        }
        crate::platform::web::sample_primary_memory(core.id())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = core;
        None
    }
}

#[inline(never)]
fn lock_session_core(
    core: &super::SharedCore,
    on_event: Box<dyn FnMut(crate::SessionLockEvent) + Send>,
) -> crate::SessionLockHandle {
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    {
        let _ = core;
        let mut on_event = on_event;
        on_event(crate::SessionLockEvent::Unsupported(
            "session lock requires Wayland (ext_session_lock_v1)".into(),
        ));
        crate::SessionLockHandle::disconnected()
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    {
        let handle = super::shell_hooks::session_lock_push_lock(on_event);
        core.wake();
        handle
    }
}

#[inline(never)]
fn unlock_session_core(core: &super::SharedCore) {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    {
        super::shell_hooks::session_lock_push_unlock();
        core.wake();
    }
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    {
        let _ = core;
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn mark_parent_closed_core(handle: &crate::WindowHandle) {
    handle.mark_closed(Some("parent window is closed".into()));
}

#[inline(never)]
fn check_running_for_desktop_pointer(
    core: &super::SharedCore,
) -> Result<(), crate::DesktopPointerError> {
    if !core.is_running() {
        return Err(crate::DesktopPointerError::NotRunning);
    }
    Ok(())
}
