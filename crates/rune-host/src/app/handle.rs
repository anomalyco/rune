//! Thread-safe handle for driving a running [`App`](super::App) from any thread.

use std::sync::{Arc, Mutex};

use rune_el::open_url::scheme::{
    Reply as UrlSchemeReply, Request as UrlSchemeRequest, Slot as UrlSchemeSlot,
    UrlSchemeRestoreToken, check as check_url_scheme,
};
use rune_el::shortcuts::{
    DoublePress, GlobalShortcutEvent, Shortcut, ShortcutError, ShortcutId, Trigger,
};

use crate::el::Tx;

use super::Shared;
use super::shell_hooks::{
    ClaimUrlScheme, RegisterUrlScheme, RestoreUrlScheme, SessionLockEvent, SessionLockHandle,
    UrlSchemeStatusFuture,
};

/// Opens, focuses, closes and feeds a running `App` from any thread. Every call wakes the event
/// loop; nothing polls. Window requests collapse to the latest.
pub struct AppHandle<S: 'static> {
    #[doc(hidden)] pub shared: Arc<Shared<S>>,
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

    /// Release the initial presentation hold configured by
    /// [`WindowOptions::defer_first_present`](crate::WindowOptions::defer_first_present),
    /// revealing the main window and scheduling a redraw with the latest application state.
    /// No-op when no hold is active, the window was already released or hidden, or on web, iOS,
    /// and Android.
    #[inline]
    pub fn release_first_present(&self) { self.shared.core.release_first_present(); }

    /// Hide the entire application, matching Command-H (`[NSApp hide:nil]`) on macOS: orders out
    /// every window of the app, resigns active status, and shows the app again when its Dock icon
    /// is clicked or [`Self::unhide_app`] is called. Applied on the main thread after the current
    /// handler, like [`Self::hide`]. Collapses with [`Self::unhide_app`] (last call wins). No-op
    /// on non-macOS platforms and `wasm32`; in [`App::headless_runtime`](crate::App::headless_runtime),
    /// latched for [`Runtime::take_app_hide_request`](crate::Runtime::take_app_hide_request).
    #[inline]
    pub fn hide_app(&self) { self.shared.core.set_app_hide(crate::AppHideRequest::Hide); }

    /// Unhide the entire application (`[NSApp unhide:nil]`) on macOS when it is hidden, restoring
    /// its windows and activating it. Applied on the main thread after the current handler, like
    /// [`Self::show`]. Collapses with [`Self::hide_app`] (last call wins). No-op on non-macOS
    /// platforms and `wasm32`; in [`App::headless_runtime`](crate::App::headless_runtime),
    /// latched for [`Runtime::take_app_hide_request`](crate::Runtime::take_app_hide_request).
    #[inline]
    pub fn unhide_app(&self) { self.shared.core.set_app_hide(crate::AppHideRequest::Unhide); }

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
            crate::overlay::runtime_hooks::shell_presenters::native_menu_register();
        }
        self.shared.core.set_dock_icon(visible);
    }

    /// Override the native light or dark appearance across the whole application.
    ///
    /// On macOS this sets `NSApplication.sharedApplication.appearance` (`nil` for
    /// [`ColorScheme::System`](crate::ColorScheme::System), `NSAppearanceNameAqua` for `Light`,
    /// `NSAppearanceNameDarkAqua` for `Dark`), so native menus, open/save panels, traffic lights,
    /// system materials, and windows with no per-window override follow it. On Windows, Linux, and Android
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
        #[cfg(target_arch = "wasm32")]
        super::web_island::rebind_direct_canvas_to_island(&island.canvas_id, handle.inner.id());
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
        #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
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

    /// Runs `f` on the UI thread against shared state `S` and a [`Tx`] scoped strictly to
    /// `window`, in call order.
    ///
    /// Unlike [`Self::update`], [`Tx`] operations such as [`Tx::focus`], [`Tx::focus_in`],
    /// [`Tx::focus_when_shown`], [`Tx::focus_next_in`], [`Tx::focus_previous_in`],
    /// [`Tx::blur`], [`Tx::scroll_into_view`], [`Tx::scroll_key_to`], [`Tx::announce`], and motion
    /// requests target `window`'s own retained tree, focus state, and accessibility tree without
    /// disturbing sibling windows. Mutating shared state `S` still marks and wakes every other
    /// window sharing `S`. Works for both the primary window and shared secondary windows opened
    /// via [`App::shared_window`](crate::App::shared_window), [`Self::open_shared_window`], or
    /// [`Tx::open_shared_window`].
    ///
    /// Updates queued before `window` starts drain in FIFO order once `window` attaches, so focus
    /// and scroll requests apply on its first frame. Ignored (dropping `f`) on `wasm32`, after
    /// `window` closes or fails to open, after the owning app closes, or when `window` belongs to
    /// a different [`App`](crate::App) (including independent [`App::window`](crate::App::window)
    /// and [`open_window`](crate::open_window) windows).
    pub fn update_window(
        &self,
        window: &crate::WindowHandle,
        f: impl FnOnce(&mut S, &mut Tx) + Send + 'static,
    ) {
        self.update_window_if(window, move |s, tx| {
            f(s, tx);
            true
        });
    }

    /// Conditional variant of [`Self::update_window`] matching [`Self::update_if`]: `f` returns
    /// whether it changed shared state `S` that views read.
    ///
    /// Returning `false` skips dirtying sibling windows while still applying any [`Tx`] requests
    /// made on `window` (such as [`Tx::focus`], [`Tx::blur`], [`Tx::scroll_into_view`], or
    /// [`Tx::announce`]). Ignored (dropping `f`) on `wasm32`, after `window` closes or fails to
    /// open, after the owning app closes, or when `window` belongs to a different
    /// [`App`](crate::App).
    pub fn update_window_if(
        &self,
        window: &crate::WindowHandle,
        f: impl FnOnce(&mut S, &mut Tx) -> bool + Send + 'static,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        window.push_window_update(&self.shared, Box::new(f));
        #[cfg(target_arch = "wasm32")]
        let _ = (window, f);
    }

    /// Runs `f` on the UI thread with the window's [`Runtime`](crate::Runtime), in call order
    /// after any [`Self::update`] or [`Self::update_if`] calls queued before it.
    ///
    /// Before `f` runs, earlier uncommitted updates and queued input are flushed with a zero-`dt`
    /// step so `f` sees the current view even while the window is covered and draws no frames.
    /// Input or state changes that `f` queues (such as `pointer_down` or `key`) are likewise
    /// handled before the next queued `inspect` runs, without waiting for a drawn frame. A call
    /// that only reads an up-to-date runtime asks for no frame; one that changes the runtime draws
    /// as [`Self::update`] does.
    ///
    /// Supported on native window hosts and headless runtimes. Hosts that cannot lend a
    /// `Runtime` (such as web) drop `f` without running it.
    pub fn inspect(&self, f: impl FnOnce(&mut crate::Runtime<S>) + Send + 'static) {
        self.shared.push_inspect(Box::new(f));
    }

    /// Captures the running app's current laid-out frame as a static `[data-rune-static]` HTML
    /// and CSS first-frame snapshot on the UI thread without mutating layout, scroll, or
    /// animations.
    ///
    /// Call [`Tx::live_only`](crate::Tx::live_only) inside `f` when persisting the snapshot
    /// without changing view state so no extra view rebuild is triggered.
    ///
    /// Requires the `static-html-snapshot` Cargo feature on `rune` (implied by `default`,
    /// `headless`, `devtools`, and `tooling`, and independent of `a11y-tree`). Otherwise, `f`
    /// receives `Err(StaticHtmlError::FeatureDisabled)`.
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
        on_event: impl FnMut(SessionLockEvent) + Send + 'static,
    ) -> SessionLockHandle {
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
    /// for the next frame. On `wasm32`, opens a same-origin browser popup window via `window.open`
    /// (subject to browser popup-blocker rules; blocked opens close the handle and invoke
    /// [`SharedWindowSpec::on_open_failed`](crate::SharedWindowSpec::on_open_failed)).
    pub fn open_shared_window(&self, spec: crate::SharedWindowSpec<S>) -> crate::WindowHandle {
        let handle = crate::WindowHandle::new(&spec.key);
        #[cfg(not(target_arch = "wasm32"))]
        handle.set_update_owner(self.shared.core.id());
        if !self.shared.push_shared_window(spec, handle.clone()) {
            mark_parent_closed_core(&handle);
        }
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
        on_event: impl FnMut(crate::window::desktop_pointer_types::DesktopPointerEvent)
        + Send
        + 'static,
    ) -> Result<
        crate::window::desktop_pointer_types::DesktopPointerSubscription,
        crate::window::desktop_pointer_types::DesktopPointerError,
    > {
        check_running_for_desktop_pointer(&self.shared.core)?;
        super::shell_hooks::observe_desktop_pointer(on_event)
    }

    /// Make this app the system's default handler for `scheme` (`"myapp"`, without `:` or `//`),
    /// so `myapp://` links reach [`App::on_open_url`](crate::App::on_open_url) even when another
    /// app handled the scheme before: for an app replacing another under the same scheme, or a
    /// "make this my default" setting. Callable from any thread; the request runs on the UI
    /// thread as an [`AppHandle::update`](crate::AppHandle::update) does, and the returned future
    /// answers it.
    ///
    /// - **macOS 12 and later**: `NSWorkspace` makes the running `.app` bundle the scheme's
    ///   default handler. The system may ask the user to confirm; the answer arrives once it's
    ///   settled. A binary not running from a bundle, or an older macOS, gets
    ///   [`UrlSchemeError::Unsupported`](crate::UrlSchemeError::Unsupported). Keep declaring the
    ///   scheme in `Info.plist`.
    /// - **Windows**: writes `HKEY_CURRENT_USER\Software\Classes\<scheme>` (`URL Protocol`, and
    ///   `shell\open\command` running this executable with the link), replacing what another app
    ///   wrote there for the user.
    /// - **Linux**: reuses an installed `<app-id>.desktop` declaring `x-scheme-handler/<scheme>`
    ///   when present, or atomically writes/updates `$XDG_DATA_HOME/applications/<app-id>.desktop`,
    ///   and sets `[Default Applications]` via `xdg-mime` with an atomic `mimeapps.list` fallback.
    /// - **Web, iOS, Android**:
    ///   [`UrlSchemeError::Unsupported`](crate::UrlSchemeError::Unsupported), so the app can fall
    ///   back.
    ///
    /// Headless runs and tests don't touch the system: they record the scheme for
    /// [`Runtime::take_url_scheme_requests`](crate::Runtime::take_url_scheme_requests) and answer
    /// `Ok(())`.
    ///
    /// To capture the previous handler so it can be restored later, prefer
    /// [`Self::claim_url_scheme`].
    #[inline]
    pub fn register_url_scheme(&self, scheme: &str) -> RegisterUrlScheme {
        register_url_scheme_core(scheme, &mut |req| enqueue_url_scheme(self, req))
    }

    /// Queries the system's current default handler for `scheme` (`"myapp"`, without `:` or `//`)
    /// and whether this build can claim the scheme at runtime.
    ///
    /// Callable from any thread; headless runs and tests answer from the runtime's in-memory
    /// handler map without touching the host OS.
    #[inline]
    pub fn url_scheme_status(&self, scheme: &str) -> UrlSchemeStatusFuture {
        url_scheme_status_core(scheme, &mut |req| enqueue_url_scheme(self, req))
    }

    /// Snapshots the prior default handler for `scheme` and makes this app the system's default
    /// handler, returning an opaque [`UrlSchemeRestoreToken`] that can be persisted (for example
    /// via `Display`/`FromStr`) and later passed to
    /// [`Self::restore_url_scheme`].
    ///
    /// Headless runs and tests record the scheme for
    /// [`Runtime::take_url_scheme_requests`](crate::Runtime::take_url_scheme_requests) and update
    /// the in-memory handler map without touching the host OS.
    #[inline]
    pub fn claim_url_scheme(&self, scheme: &str) -> ClaimUrlScheme {
        claim_url_scheme_core(scheme, &mut |req| enqueue_url_scheme(self, req))
    }

    /// Restores the previous default handler captured by [`Self::claim_url_scheme`], or removes
    /// this app's per-user registration when `previous` is `None`.
    ///
    /// Always checks whether this app is currently the default handler first: if another
    /// application has taken over `scheme`, returns
    /// `Ok(UrlSchemeRestore::NotCurrentDefault)` without modifying system registrations.
    #[inline]
    pub fn restore_url_scheme(
        &self,
        scheme: &str,
        previous: Option<&UrlSchemeRestoreToken>,
    ) -> RestoreUrlScheme {
        restore_url_scheme_core(scheme, previous, &mut |req| enqueue_url_scheme(self, req))
    }

    /// Removes this app's per-user default registration for `scheme` if this app is still the
    /// current default handler. Alias for `self.restore_url_scheme(scheme, None)`.
    pub fn unregister_url_scheme(&self, scheme: &str) -> RestoreUrlScheme {
        self.restore_url_scheme(scheme, None)
    }

    /// Register a shortcut and return the actual backend result. On the app thread this is
    /// immediate; on macOS/Windows other threads wait for the loop to process the request.
    /// Do not join such callers from the app thread. Linux registrations can run off-thread;
    /// use a worker for Wayland consent dialogs to keep the UI responsive. Portal consent is
    /// bounded to two minutes and the user may choose a different trigger.
    pub fn register_shortcut(
        &self,
        shortcut: Shortcut,
        handler: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        super::shell_hooks::shortcut_register_press(
            &self.shared.shortcuts,
            Trigger::Chord(shortcut),
            None,
            Arc::new(handler),
        )
    }

    /// Register a shortcut at runtime with a stable desktop `id` and user-facing `description`
    /// for Wayland's GlobalShortcuts portal. A blank `id` falls back to the canonical chord and
    /// a blank `description` falls back to `"Shortcut <chord>"`.
    pub fn register_shortcut_named(
        &self,
        shortcut: Shortcut,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        super::shell_hooks::shortcut_register_press(
            &self.shared.shortcuts,
            Trigger::Chord(shortcut),
            Some((id.into(), description.into())),
            Arc::new(handler),
        )
    }

    /// Register a global shortcut that delivers both
    /// [`ShortcutPhase::Pressed`](crate::ShortcutPhase::Pressed) on key-down and
    /// [`ShortcutPhase::Released`](crate::ShortcutPhase::Released) on key-up (for hold-to-talk).
    /// Unregistering while held synthesizes a clean `Released` event.
    pub fn register_hold_shortcut(
        &self,
        shortcut: Shortcut,
        handler: impl Fn(&mut S, GlobalShortcutEvent, &mut Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        super::shell_hooks::shortcut_register_phase(
            &self.shared.shortcuts,
            Trigger::Chord(shortcut),
            None,
            Arc::new(handler),
        )
    }

    /// Like [`Self::register_hold_shortcut`], with a stable desktop `id` and user-facing
    /// `description` for Wayland's GlobalShortcuts portal.
    pub fn register_hold_shortcut_named(
        &self,
        shortcut: Shortcut,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: impl Fn(&mut S, GlobalShortcutEvent, &mut Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        super::shell_hooks::shortcut_register_phase(
            &self.shared.shortcuts,
            Trigger::Chord(shortcut),
            Some((id.into(), description.into())),
            Arc::new(handler),
        )
    }

    /// Register a global modifier double-press shortcut (default 350 ms interval, configurable
    /// via [`DoublePress::within`]). Cancelled if another key is pressed in between.
    /// Returns `ShortcutError::Unsupported` on Wayland's GlobalShortcuts portal.
    pub fn register_double_press(
        &self,
        trigger: impl Into<DoublePress>,
        handler: impl Fn(&mut S, &mut Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        super::shell_hooks::shortcut_register_press(
            &self.shared.shortcuts,
            Trigger::DoublePress(trigger.into()),
            None,
            Arc::new(handler),
        )
    }

    /// Like [`Self::register_double_press`], delivering
    /// [`ShortcutPhase::Pressed`](crate::ShortcutPhase::Pressed) on the second modifier press and
    /// [`ShortcutPhase::Released`](crate::ShortcutPhase::Released) when that modifier is released
    /// (hold-to-talk after double-tap).
    pub fn register_double_press_hold(
        &self,
        trigger: impl Into<DoublePress>,
        handler: impl Fn(&mut S, GlobalShortcutEvent, &mut Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        super::shell_hooks::shortcut_register_phase(
            &self.shared.shortcuts,
            Trigger::DoublePress(trigger.into()),
            None,
            Arc::new(handler),
        )
    }

    /// Release a registration owned by this app. Already queued activations become no-ops.
    pub fn unregister_shortcut(&self, id: ShortcutId) -> Result<(), ShortcutError> {
        super::shell_hooks::shortcut_unregister(&self.shared.shortcuts, id)
    }

    /// Who holds `shortcut`, when Rune or the desktop can say: this App or another Rune App in
    /// the process (its title), or on macOS a system shortcut ("Spotlight", "Mission Control",
    /// "macOS" for others). None when unknown, including other apps' Carbon, Win32, X11 and
    /// portal grabs, before the app runs and for chords headless runs didn't register.
    /// Ask after `ShortcutError::Conflict` to name the owner in a message.
    pub fn shortcut_owner(&self, shortcut: &Shortcut) -> Option<String> {
        super::shell_hooks::shortcut_owner(&self.shared.shortcuts, shortcut)
    }

    /// Drain startup registration failures. Runtime methods return their errors directly.
    pub fn take_shortcut_errors(&self) -> Vec<ShortcutError> {
        super::shell_hooks::shortcut_errors(&self.shared.shortcuts)
    }
}

#[inline(never)]
fn sample_primary_memory_core(core: &super::SharedCore) -> Option<super::IslandMemory> {
    #[cfg(target_arch = "wasm32")]
    {
        if core.is_closed() {
            return None;
        }
        crate::platform::target_hooks::web_sample_primary_memory(core.id())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = core;
        None
    }
}

/// Holds a queued request inside an `AppHandle::update_if` closure; answers `Failed` if the
/// update is dropped without running.
struct PendingUrlScheme(Option<UrlSchemeRequest>);

impl Drop for PendingUrlScheme {
    fn drop(&mut self) {
        if let Some(request) = self.0.take() {
            request.fail_dropped();
        }
    }
}

fn prepare_url_scheme<T>(
    scheme: &str,
    enqueue: &mut dyn FnMut(UrlSchemeRequest),
    build: impl FnOnce(String, UrlSchemeReply<T>) -> UrlSchemeRequest,
) -> Arc<Mutex<UrlSchemeSlot<T>>> {
    let slot = Arc::new(Mutex::new(UrlSchemeSlot::default()));
    let reply = UrlSchemeReply(slot.clone());
    match check_url_scheme(scheme) {
        Err(e) => reply.send(Err(e)),
        Ok(scheme) => enqueue(build(scheme, reply)),
    }
    slot
}

#[inline(never)]
fn register_url_scheme_core(
    scheme: &str,
    enqueue: &mut dyn FnMut(UrlSchemeRequest),
) -> RegisterUrlScheme {
    RegisterUrlScheme {
        slot: prepare_url_scheme(scheme, enqueue, |scheme, reply| {
            UrlSchemeRequest::Register { scheme, reply }
        }),
    }
}

#[inline(never)]
fn url_scheme_status_core(
    scheme: &str,
    enqueue: &mut dyn FnMut(UrlSchemeRequest),
) -> UrlSchemeStatusFuture {
    UrlSchemeStatusFuture {
        slot: prepare_url_scheme(scheme, enqueue, |scheme, reply| {
            UrlSchemeRequest::Status { scheme, reply }
        }),
    }
}

#[inline(never)]
fn claim_url_scheme_core(
    scheme: &str,
    enqueue: &mut dyn FnMut(UrlSchemeRequest),
) -> ClaimUrlScheme {
    ClaimUrlScheme {
        slot: prepare_url_scheme(scheme, enqueue, |scheme, reply| {
            UrlSchemeRequest::Claim { scheme, reply }
        }),
    }
}

#[inline(never)]
fn restore_url_scheme_core(
    scheme: &str,
    previous: Option<&UrlSchemeRestoreToken>,
    enqueue: &mut dyn FnMut(UrlSchemeRequest),
) -> RestoreUrlScheme {
    RestoreUrlScheme {
        slot: prepare_url_scheme(scheme, enqueue, |scheme, reply| {
            UrlSchemeRequest::Restore { scheme, previous: previous.cloned(), reply }
        }),
    }
}

#[inline(never)]
fn enqueue_url_scheme<S: 'static>(handle: &AppHandle<S>, request: UrlSchemeRequest) {
    let mut pending = PendingUrlScheme(Some(request));
    handle.update_if(move |_, tx| {
        if let Some(req) = pending.0.take() {
            tx.cold_mut().url_schemes.push(req);
        }
        false
    });
}

#[inline(never)]
fn lock_session_core(
    core: &super::SharedCore,
    on_event: Box<dyn FnMut(SessionLockEvent) + Send + 'static>,
) -> SessionLockHandle {
    let handle = super::shell_hooks::session_lock_push_lock(on_event);
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    core.wake();
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    let _ = core;
    handle
}

#[inline(never)]
fn unlock_session_core(core: &super::SharedCore) {
    super::shell_hooks::session_lock_push_unlock();
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    core.wake();
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    let _ = core;
}

#[cold]
#[inline(never)]
fn mark_parent_closed_core(handle: &crate::WindowHandle) {
    handle.mark_closed(Some("parent window is closed".into()));
}

#[inline(never)]
fn check_running_for_desktop_pointer(
    core: &super::SharedCore,
) -> Result<(), crate::window::desktop_pointer_types::DesktopPointerError> {
    if !core.is_running() {
        return Err(crate::window::desktop_pointer_types::DesktopPointerError::NotRunning);
    }
    Ok(())
}
