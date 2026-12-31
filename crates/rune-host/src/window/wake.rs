//! What wakes the one event loop: `WakeEvent`, and what it needs of a host whatever its
//! state type (`AnyHost`).

use super::*;

// Slot indices on shared headless/desktop variants are only read by the native event loop;
// wasm32's virtual_desktop matches by variant.
/// Requested full-screen transition for [`WakeEvent::FullScreen`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub enum FullScreenTarget {
    Exit,
    Enter(Option<Box<crate::DisplayTarget>>),
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub enum WakeEvent {
    #[cfg(not(target_arch = "wasm32"))]
    DisplayTick(usize),
    #[cfg(not(target_arch = "wasm32"))]
    App(usize),
    #[cfg(not(target_arch = "wasm32"))]
    Live(usize),
    Window(usize, WindowRequest),
    /// Releases a window's deferred first presentation (`WindowOptions::defer_first_present`).
    ReleaseFirstPresent(usize),
    Focus(usize),
    #[cfg(not(target_arch = "wasm32"))]
    Flash(usize, Option<Attention>),
    Position(usize, (i32, i32)),
    LogicalPosition(usize, (f64, f64)),
    OuterFrame(usize, (f64, f64), (f32, f32)),
    Zoom(usize),
    Level(usize, bool),
    #[cfg(not(target_arch = "wasm32"))]
    ExcludeFromCapture(usize, bool),
    #[cfg(not(target_arch = "wasm32"))]
    ClickThrough(usize, bool),
    #[cfg(not(target_arch = "wasm32"))]
    CollectionBehavior(usize, Option<usize>),
    #[cfg(not(target_arch = "wasm32"))]
    ColorScheme(usize, crate::ColorScheme),
    #[cfg(not(target_arch = "wasm32"))]
    WindowBackdrop(usize, crate::WindowBackdrop),
    #[cfg(not(target_arch = "wasm32"))]
    WindowTransparent(usize, bool),
    ResizeAnchor(usize, crate::ResizeAnchor),
    SizeLimits(usize, crate::window::spec::WindowSizeLimits),
    AspectRatio(usize, Option<(f32, f32)>),
    KeepAwake(usize, bool),
    InhibitShortcuts(usize, bool),
    SystemChrome(usize, crate::SystemChrome),
    /// App-wide color scheme changed (`AppHandle::set_color_scheme`): every host syncs with
    /// `app_color_scheme()`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    AppColorScheme,
    /// Windows/Linux: process-wide app icon changed (`set_app_icon` / `set_app_icon_choice` /
    /// `set_app_icon_resource`); every open window applies the newest choice.
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    AppIconChanged,
    Place(usize, Box<crate::windows::PlaceRequest>),
    /// Enters or exits borderless full screen, optionally targeting a specific display.
    FullScreen(usize, FullScreenTarget),
    Frame(usize, crate::window::frame::FrameRequest),
    Opacity(usize, crate::window::opacity::OpacityRequest),
    BindOpacity(usize, Box<crate::live::Bound>),
    /// Windows/macOS: the window's or an overlay's swap chain / Metal frame slot can take the
    /// frame it waits for (`slot`, monotonic non-zero `ticket`).
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    FrameSlot(usize, u64),
    /// The app was reopened (macOS: its Dock icon clicked; Windows: launched again while it
    /// runs, see `single_instance`); for `Windows`, not one host.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    Reopen,
    /// The system asks the app to quit (`crate::quit`): every window's `App::on_quit` runs;
    /// with `true` the session ends now and the windows close.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Quit(bool),
    /// macOS `applicationShouldTerminate:` deferred to `App::on_quit_request` hooks.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    QuitRequest,
    /// The last outstanding `QuitCleanup` token finished or dropped during interactive quit cleanup.
    #[cfg(not(target_arch = "wasm32"))]
    QuitCleanup,
    /// An assistive client asked something of a surface's accessibility tree (`crate::a11y`):
    /// the host answers at the end of the turn this wakes.
    #[cfg_attr(not(feature = "accessibility"), allow(dead_code))]
    A11y(usize),
    /// A native menu's modal loop holds the event loop: run its idle turn (`Windows::turn`).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Turn,
    /// Windows: the GPU a CPU-drawn window was waiting for is made, or failed (`cpu_frame`).
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
    GpuReady(usize),
    /// Windows: `WM_EXITSIZEMOVE` arrived on a window using `RUNE_RESIZE_SYNC` (`resize_sync`).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    ResizeSync(usize),
    /// Windows: `WM_PASTE` (`0x0302`) arrived on a window (`platform::win32::wm_paste`).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Paste(usize),
    /// Wayland: native `wl_data_device` drop events or pipe reads are ready for `Host::flush_files`.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    FileDrop,
    /// Wayland: a live layer surface already has events queued in libwayland from a mid-turn read;
    /// wakes the immediate next turn so `about_to_wait` drains it without entering `ControlFlow::Poll`.
    #[cfg(not(target_arch = "wasm32"))]
    LayerPending,
    /// Session-lock command queued via `AppHandle::lock_session` / `unlock_session`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(target_os = "android", allow(dead_code))]
    SessionLock,
    /// Windows/macOS: the OS reported a display configuration change; re-query and notify `App::on_displays`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
    DisplaysChanged,
    /// macOS: the active Space changed (`NSWorkspaceActiveSpaceDidChangeNotification`); delivered
    /// to every live host's `on_active_space` hook.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ActiveSpaceChanged,
    /// macOS: coalesced screen-parameter or window-screen notification; re-check EDR headroom.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    EdrChanged(usize),
    /// System sleep, wake, or screen lock/unlock (`crate::power`); delivered to every live host's `App::on_power`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    Power(crate::app::shell_hooks::PowerEvent),
    /// OS clipboard changed (`crate::clipboard::watch`); delivered to every live host's `App::on_clipboard_change`.
    #[cfg(not(target_arch = "wasm32"))]
    ClipboardChange,
    /// Windows / X11: queued global desktop pointer samples are ready for UI-thread dispatch
    /// (`crate::desktop_pointer::drain`).
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", all(target_os = "linux", feature = "x11"))), allow(dead_code))]
    DesktopPointer,
    /// Desktop OS memory-pressure warning (`crate::platform::memory_pressure`); trims Rune's own
    /// caches and runs `App::on_rest` / `App::on_memory_warning` on every live host.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MemoryWarning,
    /// OS network reachability or path change (`crate::platform::network`); delivered to every
    /// live host's `Cx::network_status` and `App::on_network_change`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
    NetworkStatus(crate::NetworkStatus, u64),
    /// OS active keyboard input source or IME conversion mode change
    /// (`crate::platform::input_source`); refreshes and delivers to `Cx::input_source` and
    /// `App::on_input_source_change`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    InputSourceChanged,
    /// System wall-clock, time-zone, or sleep/wake change (`crate::clock`); updates
    /// `Cx::clock_generation`, invalidates views/memos, re-evaluates wall-clock deadlines, and
    /// runs `App::on_clock_change` on every live host.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
    ClockChange(crate::ClockChangeKind),
    /// Windows: system effects policy changed (Transparency effects, Energy/Battery Saver,
    /// `CompositionCapabilities`, High Contrast, or Remote Desktop); every host reconciles
    /// `El::system_material` native vs fallback state.
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    MaterialPolicyChanged,
    /// Windows: `WM_WTSSESSION_CHANGE` signalled a console/RDP attach or desktop unlock;
    /// revalidate live GPU/DirectComposition surfaces without unconditionally recreating healthy
    /// devices.
    #[cfg(target_os = "windows")]
    SessionRevalidate,
    /// Desktop dev restart handoff: run `App::dev_state` save hooks on the UI thread and write
    /// the snapshot off-thread, acknowledging on the optional channel once flushed.
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    SaveDevState(Option<std::sync::mpsc::Sender<bool>>),
    /// Desktop dev restart handoff (Unix `SIGTERM`): flush `App::dev_state` off-thread if not
    /// already saved for restart, then exit the event loop cleanly.
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    #[cfg_attr(not(unix), allow(dead_code))]
    SaveDevStateAndExit,
    /// `--inspect-socket`: one or more JSON-RPC 2.0 requests are queued for the UI thread.
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
    #[cfg_attr(not(unix), allow(dead_code))]
    InspectSocket,
}

/// What `Windows` needs of a host, whatever its state type: an app window or an overlay.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub trait AnyHost {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, _cause: StartCause) {}
    fn wake_deadline(&self) -> Option<Instant> { None }
    fn resumed(&mut self, event_loop: &ActiveEventLoop);
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: WakeEvent);
    fn owns(&self, id: WindowId) -> bool;
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent);
    /// Raw relative mouse motion from the OS device while pointer lock may be active.
    fn pointer_motion(&mut self, _dx: f64, _dy: f64) {}
    /// Desktop pixel coordinates and OS topmost-window probe when this host owns an active in-app drag.
    fn app_drag_screen(&self, _pos: winit::dpi::PhysicalPosition<f64>) -> Option<crate::window::app_drag::AppDragScreenPoint> { None }
    /// Last desktop pixel coordinates and OS topmost-window probe when this host owns an active in-app drag.
    fn app_drag_last_screen(&self) -> Option<crate::window::app_drag::AppDragScreenPoint> { None }
    /// Candidate metadata for cross-window in-app drag z-order hit-testing at desktop pixels `(sx, sy)`.
    fn app_drag_target_candidate(&self, _slot: usize, _sx: i32, _sy: i32) -> Option<crate::window::app_drag::DragTargetCandidate> { None }
    /// Delivers a cross-window in-app drag move or release at desktop pixels `(sx, sy)`.
    fn deliver_cross_window_app_drag(&mut self, _sx: i32, _sy: i32, _release: bool) -> bool { false }
    /// Clears any stale cross-window in-app drag hover on this host.
    fn clear_cross_window_app_drag_hover(&mut self) {}
    /// Records pointer coordinates on the drag source while another window covers it, clearing local hover.
    fn track_covered_app_drag_move(&mut self, _pos: winit::dpi::PhysicalPosition<f64>) {}
    /// Attempts to hand off an active dual in-app drag owned by this host to an OS drag-out when
    /// the pointer moves outside every visible Rune window.
    fn handoff_app_drag_to_os(&mut self, _pos: winit::dpi::PhysicalPosition<f64>) -> bool { false }
    /// Notes that the active in-app drag is currently over a visible Rune window, re-arming
    /// window-exit handoff checks if the pointer later leaves again.
    fn note_app_drag_in_app(&mut self) {}
    /// Finishes an active in-app drag owned by this host when released outside or over own chrome.
    fn finish_covered_app_drag_release(&mut self, _outside: bool, _screen: Option<(i32, i32)>) -> bool { false }
    /// Requests a redraw if this host has pending cross-window in-app drag outcomes or stale hover.
    fn wake_if_app_drag_pending(&mut self) {}
    /// Whether this host is inside a Windows modal size-move loop
    /// (`WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`), where winit's `about_to_wait` does not run.
    fn is_in_win32_size_move(&self) -> bool { false }
    /// macOS CPU work-interval budget when this host is visible and unoccluded.
    #[cfg(target_os = "macos")]
    fn work_interval_budget(&self) -> Option<std::time::Duration> { None }
    /// Draws what has no redraw event (a layer surface); true while it needs more frames.
    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) -> bool { false }
    /// Whether this host owns a live Wayland layer-shell surface sharing winit's `wl_display`.
    fn has_live_wayland_layer(&self) -> bool { false }
    /// Whether this host has unread platform events already queued in memory (for example a
    /// Wayland layer surface whose queue filled during a mid-turn read).
    fn has_pending_platform_events(&self) -> bool { false }
    /// Reconciles an opt-in Wayland `flash(true)` close/quit wait; returns whether still blocking.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn reconcile_wayland_flash(&mut self, _event_loop: &ActiveEventLoop, _mode: crate::platform::wayland::flash::FlashReconcile) -> bool { false }
    /// Called when the Wayland compositor cancels our owned primary-selection source so the
    /// runtime clears its last claimed selection's key.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_selection_lost(&mut self) {}
    /// Called when a peer asks for the text of the backend's primary-selection `source`: the
    /// host whose runtime claimed it builds and hands it over in this turn, and returns true.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_text_wanted(&mut self, _source: u64) -> bool { false }
    /// The turn ends: the next frame it wants is asked for, or a paint put off runs (`redraw`).
    fn turn_ends(&mut self, _event_loop: &ActiveEventLoop, _now: Instant) {}
    fn finished(&self) -> bool { false }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { false }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32"), not(target_os = "android")))]
    fn save_dev_state(&mut self) -> Option<Vec<u8>> { None }
    /// Direct mutable access to a native window `Host` for `--inspect-socket` (overlays return `None`).
    fn as_inspect_host(&mut self) -> Option<&mut Host> { None }
    /// Direct shared access to a native window `Host` for `--inspect-socket` (overlays return `None`).
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
    fn as_inspect_host_ref(&self) -> Option<&Host> { None }
    /// Direct mutable access to a live [`OverlayHost`] for `--inspect-socket` (windows return `None`).
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn as_inspect_overlay(&mut self) -> Option<&mut crate::overlay::OverlayHost> { None }
    /// Direct shared access to a live [`OverlayHost`] for `--inspect-socket` (windows return `None`).
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn as_inspect_overlay_ref(&self) -> Option<&crate::overlay::OverlayHost> { None }
    /// Whether overlays were queued through this host's `AppHandle::overlay`.
    fn has_pending_overlays(&self) -> bool { false }
    /// Builds and returns any overlays queued through this host's `AppHandle::overlay`.
    fn take_pending_overlays(&mut self) -> Vec<Box<dyn crate::overlay::PendingOverlay>> { Vec::new() }
    /// For a `WaylandSurface::SessionLock` overlay, clears its coalesced `WakeEvent::App` gate
    /// and snapshots pending handle requests before polling the session lock, returning `true`
    /// when the caller should poll the session lock before resuming or delivering `WakeEvent::App`.
    fn prepare_session_lock_app_wake(&mut self) -> bool { false }
    /// Whether secondary shared windows were queued through `Tx::open_shared_window` or
    /// `AppHandle::open_shared_window` on this host.
    fn has_pending_shared_windows(&self) -> bool { false }
    /// Promotes this host to shared state if needed and returns queued shared secondary windows.
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> { Vec::new() }
    /// Whether this host has pending `Tx::in_window(key, f)` callbacks.
    fn has_pending_window_txs(&self) -> bool { false }
    /// Takes all pending `Tx::in_window(key, f)` callbacks queued on this host in call order.
    fn take_pending_window_txs(&mut self) -> Vec<crate::el::WindowTxRequest> { Vec::new() }
    /// Runs a `Tx::in_window` callback scoped to this host's runtime (overlays are no-ops).
    fn apply_window_tx(&mut self, _event_loop: &ActiveEventLoop, _f: Box<dyn FnOnce(&mut crate::Tx)>) {}
    /// Whether this host has a pending `Tx::focus_window(key)` request.
    fn has_pending_focus_window(&self) -> bool { false }
    /// Takes the latest `Tx::focus_window(key)` request and its monotonic call order.
    fn take_pending_focus_window(&mut self) -> Option<(std::num::NonZeroU64, String)> { None }
    /// Activates this host's live shown window (restoring minimized targets). Returns `true` when
    /// a shown window was targeted; overlays, hidden windows, and finished hosts return `false`.
    fn focus(&mut self, _event_loop: &ActiveEventLoop) -> bool { false }
    /// Whether this host has ever created a native window.
    fn has_shown(&self) -> bool { false }
    /// The error that finished this host when its first window couldn't be created.
    fn take_startup_error(&mut self) -> Option<String> { None }
    /// The OS is ending the app without Rune asking: run close hooks before the hosts drop.
    fn terminate(&mut self) {}
    /// Whether this live host has `App::on_quit_request` registered (overlays return false).
    fn has_quit_request(&self) -> bool { false }
    /// Asks `App::on_quit_request` / `App::on_quit_request_with_reason` inside a normal update
    /// transaction (overlays return None).
    fn quit_request_hook(&mut self, _event_loop: &ActiveEventLoop, _reason: crate::QuitReason) -> Option<crate::QuitResponse> { None }
    /// Whether this live host has `App::on_quit_key` registered (overlays return false).
    fn has_quit_key(&self) -> bool { false }
    /// Runs `App::on_quit_key` inside a normal update transaction (overlays return None).
    fn quit_key_hook(&mut self, _event_loop: &ActiveEventLoop, _event: crate::QuitKeyEvent) -> Option<crate::QuitKeyResponse> { None }
    /// The app starts to quit: runs `App::on_quit` (including in a window whose close ended the app).
    fn quit_hook(&mut self) {}
    /// Timeout registered via `App::on_quit_cleanup`, or `None` when this host has no cleanup hook.
    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration> { None }
    /// Whether this window opted to remain visible during an active quit cleanup phase.
    fn keep_visible_during_quit_cleanup(&self) -> bool { false }
    /// Runs `App::on_quit_cleanup` with its completion token (including in a window whose close ended the app).
    fn quit_cleanup_hook(&mut self, _event_loop: &ActiveEventLoop, _cleanup: crate::QuitCleanup) {}
    /// The app quits: off the screen now, before any hook runs.
    fn vanish(&mut self) {}
    /// Runs `App::on_window_released` once for this host's live native window before teardown or
    /// process exit destroys it. Overlays are no-ops.
    fn release_window_hook(&mut self) {}
    /// Releases this host's native Wayland surfaces (window or layer surface and attached GPU
    /// surface) without tearing down app state or the GPU device, so fast exit destroys every
    /// `wl_surface` cleanly before `_exit`.
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn release_wayland_surface(&mut self) {}
    /// The close about to come ends the app (`Host::close`).
    fn closing_ends_app(&mut self) {}
    /// Finishes a last-main-window close after `App::on_quit_request` allowed it.
    fn close_after_quit_consent(&mut self, _event_loop: &ActiveEventLoop) {}
    /// Ends a tracking pop-up menu and answers waiting ones `None`, before the host drops or
    /// the loop exits.
    fn cancel_menus(&mut self) {}
    /// Polls any in-flight native file dialog so completed dialogs clear before suspension
    /// reconciliation runs (ensuring suspended overlays restore before delivering `on_answer`).
    fn poll_file_dialog(&mut self) {}
    /// Whether this host currently owns an active native (or virtual `--inspect-socket`) file dialog.
    fn has_active_file_dialog(&self) -> bool { false }
    /// Reconciles opt-in overlay suspension against whether any host in the app currently has an
    /// active file dialog. Regular windows are no-ops.
    fn sync_file_dialog_suspension(&mut self, _event_loop: &ActiveEventLoop, _active: bool) {}
    /// Hard-stops an active or coasting display link / Win11 compositor clock immediately when a
    /// panic is caught so no further display ticks fire while the loop unwinds.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    fn stop_pacing(&mut self) {}
    /// False for hosts that must not keep the loop running alone (overlays).
    fn keeps_loop(&self) -> bool { true }
    /// Whether this host retired its native window while keep-alive shared peers continue.
    fn is_retired_owner(&self) -> bool { false }
    /// Finishes this host when it is a retired owner with no live shared peers left.
    fn reap_if_orphaned_owner(&mut self) -> bool { false }
    /// An app window's key; overlays have none.
    fn key(&self) -> Option<&str> { None }
    /// How reopening the app sees it; overlays never come back.
    fn reopen_candidate(&self) -> crate::platform::reopen::Candidate { Default::default() }
    /// Whether this host's shown window sits on the currently active macOS Space.
    #[cfg(target_os = "macos")]
    fn is_on_active_space(&self) -> bool { false }
    /// Runs `App::on_reopen` as an update; true when it handled the reopen.
    fn reopen_hook(&mut self, _event_loop: &ActiveEventLoop, _has_visible_windows: bool) -> bool { false }
    /// Whether this live host has `App::on_power` registered (overlays return false).
    fn has_power_hook(&self) -> bool { false }
    /// Runs `App::on_power` as an update.
    fn power_hook(&mut self, _event_loop: &ActiveEventLoop, _event: crate::app::shell_hooks::PowerEvent) {}
    /// Whether this live host has `App::on_clipboard_change` registered (overlays return false).
    fn has_clipboard_change_hook(&self) -> bool { false }
    /// Runs `App::on_clipboard_change` as an update.
    fn clipboard_change_hook(&mut self, _event_loop: &ActiveEventLoop) {}
    /// Trims caches and runs `App::on_rest` / `App::on_memory_warning` on desktop memory pressure.
    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {}
    /// Whether this live host watches network status (`App::on_network_change` or `Cx::network_status`).
    fn wants_network_watch(&self) -> bool { false }
    /// Delivers a host network reachability update to `Cx::network_status` and `App::on_network_change`.
    fn network_status_changed(&mut self, _event_loop: &ActiveEventLoop, _status: crate::NetworkStatus, _watch_gen: u64) {}
    /// Whether this live host watches the active keyboard input source (`App::on_input_source_change` or `Cx::input_source`).
    fn wants_input_source_watch(&self) -> bool { false }
    /// Delivers a host keyboard input source update to `Cx::input_source` and `App::on_input_source_change`.
    fn input_source_changed(&mut self, _event_loop: &ActiveEventLoop, _source: &crate::InputSource, _watch_gen: u64) {}
    /// Whether this live host watches wall-clock or time-zone changes (`App::on_clock_change`,
    /// `Cx::clock_generation`, or an armed wall-clock wake).
    fn wants_clock_watch(&self) -> bool { false }
    /// Quietly invalidates dormant `Cx::clock_generation`-dependent memos when desktop clock
    /// monitoring stops so cached views do not restore stale local times after an unmonitored gap.
    fn invalidate_dormant_clock_memos(&mut self) {}
    /// Delivers a system wall-clock, time-zone, or sleep/wake notification to this host.
    fn clock_change(&mut self, _event_loop: &ActiveEventLoop, _kind: crate::ClockChangeKind) {}
    /// Whether this live host watches display-change notifications (overlays with `on_displays`,
    /// or macOS windows with `App::on_placement`).
    fn wants_display_watch(&self) -> bool { false }
    /// Delivers a display change event to this host (used by `OverlaySpec::on_displays`).
    fn displays_changed(&mut self, _event_loop: &ActiveEventLoop, _event: &crate::DisplayEvent, _displays: &[crate::Display]) {}
    /// Whether this live host watches macOS active-Space changes (`on_active_space`).
    fn wants_active_space_watch(&self) -> bool { false }
    /// Delivers a macOS active-Space change notification to this host.
    fn active_space_changed(&mut self, _event_loop: &ActiveEventLoop) {}
    /// Applies what was asked of it through its handle since the last wake, now rather than
    /// when that wake arrives.
    fn apply_pending(&mut self, _event_loop: &ActiveEventLoop) {}
    /// Shows, restores and activates it as the default reopen.
    fn reopen(&mut self, _event_loop: &ActiveEventLoop) {}
    /// Syncs this host's native window theme with the current process-wide `app_color_scheme()`.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    fn apply_app_color_scheme(&mut self) {}
    /// Windows/Linux: applies the current process-wide app icon to this host's open window.
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn apply_app_icon(&mut self) {}
    /// Windows: reconciles `El::system_material` native vs fallback state after a system effects
    /// policy notification.
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    fn on_material_policy_changed(&mut self) {}
    /// Identity and health of a `release_gpu_when_closed` parked `Gpu` held by this host.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    fn parked_gpu_info(&self) -> Option<ParkedGpuInfo> { None }
    /// Drops any parked `(Arc<Gpu>, Renderer)` held by this host.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    fn drop_parked_gpu(&mut self) {}
}

/// Snapshot of a host's parked `(Arc<Gpu>, Renderer)` slot for multi-window reconciliation.
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ParkedGpuInfo {
    /// Raw pointer identity of the parked `Arc<Gpu>`.
    #[doc(hidden)] pub gpu_id: usize,
    /// Current `Arc::strong_count(&gpu)`.
    #[doc(hidden)] pub strong_count: usize,
    /// `true` when the parked device is lost or this host's terminal latch has failed.
    #[doc(hidden)] pub invalid: bool,
}

/// Coalesces repeated app-wake calls onto one in-flight event-loop wake until the UI thread clears
/// it before draining pending queues.
///
/// Both producer (`waker`) and consumer (`clear`) perform `AcqRel` read-modify-writes on `pending`,
/// giving a total order in its modification order:
/// - A producer whose `swap(true, AcqRel)` precedes `clear()` (`swap(false, AcqRel)`) synchronizes
///   its prior queue writes with the consumer's drain (zero lost wakes).
/// - The first producer whose `swap(true, AcqRel)` follows `clear()` sees `false` and posts a fresh
///   event-loop wake.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct WakeGate {
    #[doc(hidden)] pub pending: Arc<AtomicBool>,
}

impl WakeGate {
    #[doc(hidden)] pub fn new() -> Self {
        Self { pending: Arc::new(AtomicBool::new(false)) }
    }

    /// Returns whether a coalesced wake is currently in flight (sent and not yet cleared).
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// Clears the in-flight wake flag **before** draining pending app queues or calling `poll`.
    #[doc(hidden)] pub fn clear(&self) {
        self.pending.swap(false, Ordering::AcqRel);
    }

    /// Builds a `Waker` that invokes `send` at most once per `clear()` cycle.
    ///
    /// If `send` returns `false` (for example, `EventLoopProxy::send_event` returned `Err`),
    /// resets the flag so a later retry is not wedged.
    #[doc(hidden)] pub fn waker(&self, send: impl Fn() -> bool + Send + Sync + 'static) -> crate::runtime::Waker {
        let pending = Arc::clone(&self.pending);
        Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel) && !send() {
                pending.store(false, Ordering::Release);
            }
        })
    }
}
