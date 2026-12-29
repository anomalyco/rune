//! Lifecycle and event hook builders on [`App`].

use super::options::app_setters;
use super::*;

pub use rune_el::runtime_pods::app::CloseResponse;

#[doc(hidden)] pub use crate::runtime::api::TurnScope;

impl<S: 'static> App<S> {
    app_setters! { @set
        /// Opts this window into catching panics inside its `view`, virtual row builders, `poll`,
        /// event handlers, and update callbacks in both debug and release builds (off by default).
        ///
        /// When `enabled` is `true`, a panic in this window discards the failed view build or
        /// handler transaction without poisoning Rune's internal state, leaves the process's
        /// installed panic hook untouched, keeps other windows running, and shows Rune's built-in
        /// fallback UI (with Reload and Copy details buttons). Use [`Self::recover_panics_with`] to
        /// supply a custom fallback element and [`Self::on_panic`] to inspect or reset state when a
        /// panic is caught.
        ///
        /// In-canvas recovery requires `panic = "unwind"` (Rust's default on native targets). On
        /// `wasm32-unknown-unknown` (`panic = "abort"`), `catch_unwind` cannot resume execution or
        /// paint a fallback view inside the trapped WebAssembly instance; instead, Rune installs a
        /// web panic hook during startup (chaining any previously installed panic hook and logging
        /// to `console.error`) that latches the web host dead, sets `data-rune-panicked="true"` on
        /// active canvases (or `document.documentElement` before a canvas exists), dispatches a
        /// bubbling, cancelable `runepanic` DOM `CustomEvent` with
        /// `detail: { message, location, phase }` on `canvas[data-rune-canvas]` (falling back to
        /// `window`), and invokes any registered [`Self::on_panic`] callback when app state is not
        /// already borrowed on the panicking call stack.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
        ///     .recover_panics(true)
        ///     .run();
        /// ```
        recover_panics(enabled: bool) => runtime.recover_panics;
    }

    app_setters! { @opt_hook
        /// Called once per native focus transition, including while hidden or occluded.
        /// Headless scripts deliver the same callback with `{"focus": false}`.
        on_focus(f: fn(&mut S, bool, &mut Tx)) => runtime.on_focus; rune_core::render_used::mark_layer_isolation;
        /// Window-wide key-release hook: hears every non-IME key coming up before elements do,
        /// regardless of active modal scope, mirroring [`App::on_key_capture`]. Return `true` to
        /// consume the release (use [`Tx::live_only`] when the view need not rebuild); return `false`
        /// to observe and let normal element `El::on_key_up` dispatch continue.
        on_key_up_capture(f: fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool) => runtime.on_key_up_capture; rune_core::render_used::mark_layer_isolation;
        /// Hears the modifier keys held down (Shift, Control, Alt or Option, the logo key) each time
        /// they change, wherever focus is and whether or not anything takes the key, as a web page's
        /// window-level `keydown`/`keyup` for `Alt` hear it; and none held once the window loses
        /// focus (a `blur`). For a reveal while a modifier is held: Desktop's Home shows every
        /// session's worktree and branch while Alt is down. Return nothing: it can't take the key
        /// from anyone, and [`Tx::live_only`] says the view reads nothing that changed.
        ///
        /// ```
        /// # use rune::{AppSpec, el};
        /// # struct App { alt_held: bool }
        /// # let spec = AppSpec::new("App", (640.0, 480.0), || App { alt_held: false }, |_, _| el());
        /// # let app = rune::App::new(spec);
        /// # let _ =
        /// app.on_modifiers(|s: &mut App, mods, _| s.alt_held = mods.alt)
        /// # ;
        /// ```
        on_modifiers(f: fn(&mut S, crate::Mods, &mut Tx)) => runtime.on_mods; rune_core::render_used::mark_layer_isolation; } app_setters! { @opt
        /// Hears the window go off screen (minimised, hidden, or covered whole by other windows
        /// where the system says so) and come back, with whether it shows now, as a web page's
        /// `visibilitychange`, `pagehide`, and `freeze` report hiding: for work that should wait
        /// while no one can see it, such as a notification's timer. Called once per change after
        /// the first frame; a poll reads the same with [`Tx::window_visible`]. To flush unsaved
        /// state synchronously on web `pagehide` even when the tab was already backgrounded, use
        /// [`Self::on_quit`].
        on_visibility(f: fn(&mut S, bool, &mut Tx)) => runtime.on_visibility;
        /// Runs on the UI thread whenever the host's network reachability or active path properties
        /// change (online/offline transitions, transport kind changes such as Wi-Fi <-> Cellular,
        /// or metered/constrained flag changes).
        ///
        /// - **macOS & iOS:** `Network.framework` `nw_path_monitor` on a serial dispatch queue.
        /// - **Windows:** IP Helper `NotifyRouteChange2` / `NotifyIpInterfaceChange` with
        ///   `GetBestInterfaceEx` / `GetIfEntry2` and `GetNetworkConnectivityHint` when available.
        /// - **Linux:** non-blocking `AF_NETLINK` (`NETLINK_ROUTE`) listener probing `/proc/net/route`,
        ///   `/proc/net/ipv6_route`, and `/sys/class/net/*`.
        /// - **Android:** `ConnectivityManager.registerDefaultNetworkCallback` (`NetworkCapabilities`).
        /// - **Web:** `navigator.onLine`, `online`/`offline` window events, and `navigator.connection`.
        ///
        /// Fires on sanitized [`crate::NetworkStatus`] transitions and same-kind online path
        /// changes (identical events dedupe). Linux/Windows fingerprints cannot detect AP roaming
        /// when interface, gateway, and IP stay unchanged; WebAssembly remains status-only.
        /// Read reactively via [`Cx::network_status`](crate::Cx::network_status); drive tests via
        /// `Runtime::set_network_status` and `Runtime::notify_network_path_change`.
        ///
        /// ```
        /// use rune::{App, AppSpec, NetworkStatus, el};
        ///
        /// #[derive(Default)]
        /// struct State { last: NetworkStatus }
        /// let spec = AppSpec::new("Net", (480.0, 320.0), State::default, |_, _| el());
        /// let _app = App::new(spec).on_network_change(|s, status, _| {
        ///     s.last = status;
        /// });
        /// ```
        on_network_change(f: fn(&mut S, crate::NetworkStatus, &mut Tx)) => runtime.on_network_change;
        /// Runs when the host OS's active keyboard input source or IME conversion mode changes.
        ///
        /// Fires strictly on sanitized [`crate::InputSource`] transitions. Read reactively via
        /// [`Cx::input_source`](crate::Cx::input_source); drive headless tests via
        /// `Runtime::set_input_source`.
        on_input_source_change(f: fn(&mut S, crate::InputSource, &mut Tx)) => runtime.on_input_source_change;
        /// Runs when a window rests: it has drawn nothing for 10 s (1 s while the system says memory
        /// is low on macOS, Linux, or Windows), or it was hidden, minimised or covered whole (and on
        /// macOS, Linux, Windows, iOS, and Android when the OS reports memory pressure, on iOS when
        /// the app enters the background, and on Android when `ComponentCallbacks2.onTrimMemory`
        /// reports `TRIM_MEMORY_RUNNING_LOW` or `TRIM_MEMORY_UI_HIDDEN`). By then its renderer and
        /// Rune's own caches have given back what they keep for frames to come (`window::rest`); this
        /// is for the app's caches of what isn't on screen. Return whether state the view reads
        /// changed (normally false: nothing on screen should).
        on_rest(f: fn(&mut S, &mut Tx) -> bool) => on_rest;
        /// Runs when the operating system reports memory pressure — even while a window keeps
        /// drawing: macOS `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` (`WARN` / `CRITICAL`), Linux
        /// `/proc/pressure/memory` (PSI), `/proc/meminfo`, and cgroup v2 memory limits, Windows
        /// `LowMemoryResourceNotification`, iOS `UIApplicationDidReceiveMemoryWarningNotification`,
        /// and Android `ComponentCallbacks2.onTrimMemory` (`TRIM_MEMORY_RUNNING_CRITICAL`,
        /// `TRIM_MEMORY_BACKGROUND` or higher, or `onLowMemory`) — after Rune has trimmed its own
        /// image atlases, glyph/text caches, and GPU scratch buffers (and after [`Self::on_rest`] if
        /// registered). Drop non-essential app caches here and return whether visible state changed
        /// (normally `false`).
        on_memory_warning(f: fn(&mut S, &mut Tx) -> bool) => on_memory_warning;
    } app_setters! { @opt_hook
        /// Hear the input method for an editor the app draws itself, whose caret is marked with
        /// [`El::ime_cursor`](crate::El::ime_cursor): `Ime::Preedit` with its cursor range (draw it
        /// at the caret, not yet in the text; empty ends it), `Ime::Commit` (insert it) and
        /// `Ime::Enabled`/`Disabled`. Return true when the editor took the event. A focused
        /// `text_input` takes them instead, but a composition this hook has open ends here even
        /// after focus moved.
        ///
        /// Typing reaches the editor once: a plain character arrives as a key, `Key::Text` in
        /// `on_key`, and `Ime::Commit` carries only what an input method composed (⌥E E's `é`, a
        /// CJK conversion, the emoji picker, dictation), as for `text_input`. While a composition
        /// is open, Return and Escape go to the input method, not `on_key`. Supported on native
        /// windows, mobile, and Web (through the hidden textarea proxy while `El::ime_cursor` is drawn).
        /// Pair with [`Cx::keyboard_focus_only`](crate::Cx::keyboard_focus_only) (or
        /// [`El::keyboard_focus_only`](crate::El::keyboard_focus_only)) and [`Tx::blur`] so
        /// focusable toolbar controls stay reachable via `Tab` without stealing typing from
        /// unfocused `on_key` on click.
        on_ime(f: fn(&mut S, &crate::Ime, &mut Tx) -> bool) => runtime.on_ime; crate::runtime::hooks::register_edit;
    }
    app_setters! { @opt_hook
        /// iOS: fallback handler for VoiceOver's Magic Tap gesture (two-finger double tap,
        /// `accessibilityPerformMagicTap`) when no live, enabled, modal-allowed ancestor of the
        /// VoiceOver-focused element handles it via
        /// [`El::on_magic_tap`](crate::El::on_magic_tap).
        ///
        /// Return `true` when the app handled the gesture (for example toggling playback or
        /// recording); return `false` so UIKit runs its system default behavior. No-op on Android,
        /// desktop, and web; headless tests may invoke it via
        /// [`Runtime::perform_magic_tap`](crate::Runtime::perform_magic_tap).
        ///
        /// ```
        /// use rune::{App, AppSpec, el};
        ///
        /// struct Player { playing: bool }
        /// let spec = AppSpec::new("Player", (390.0, 844.0), || Player { playing: false }, |_, _| el());
        /// let _app = App::new(spec).on_magic_tap(|s, _| {
        ///     s.playing = !s.playing;
        ///     true
        /// });
        /// ```
        on_magic_tap(f: fn(&mut S, &mut Tx) -> bool) => runtime.on_magic_tap; rune_core::render_used::mark_layer_isolation;
        /// Window-level fallback handler for predictive back gestures (`Started`, `Progressed`,
        /// `Cancelled`, `Committed`) when no live, enabled, modal-allowed element handles the
        /// gesture via [`El::on_back_gesture`](crate::El::on_back_gesture).
        ///
        /// Active on Android 14+ (`OnBackAnimationCallback`, with `Committed` fallback on older
        /// Android versions) and testable off-device via
        /// [`Runtime::back_gesture`](crate::Runtime::back_gesture). Return `true` to consume the
        /// gesture (preventing fallback to `Key::Escape`, page pop, or system back on
        /// [`BackGestureEvent::Committed`](crate::BackGestureEvent::Committed)); return `false` to
        /// decline and let default back handling proceed.
        ///
        /// ```
        /// use rune::{App, AppSpec, BackGestureEvent, el};
        ///
        /// struct Nav { progress: f32, depth: usize }
        /// let spec = AppSpec::new("Nav", (360.0, 800.0), || Nav { progress: 0.0, depth: 2 }, |_, _| el());
        /// let _app = App::new(spec).on_back_gesture(|s, ev, _| match ev {
        ///     BackGestureEvent::Started { .. } => { s.progress = 0.0; s.depth > 1 }
        ///     BackGestureEvent::Progressed { progress, .. } => { s.progress = progress; s.depth > 1 }
        ///     BackGestureEvent::Cancelled => { s.progress = 0.0; true }
        ///     BackGestureEvent::Committed if s.depth > 1 => { s.progress = 0.0; s.depth -= 1; true }
        ///     BackGestureEvent::Committed => false,
        /// });
        /// ```
        on_back_gesture(f: fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool) => runtime.on_back_gesture; rune_core::render_used::mark_layer_isolation;
    } app_setters! { @opt
        /// Runs on the UI thread when the user shakes the device (for example to offer "Report a
        /// problem" alongside [`Tx::capture_frame`]).
        ///
        /// - **iOS:** `UIResponder.motionEnded:withEvent:` (`UIEventSubtypeMotionShake`), only when
        ///   no focused text field has undo or redo history so shake-to-undo keeps working.
        /// - **Android:** `SensorManager` accelerometer (`SENSOR_DELAY_UI`), registered only while
        ///   this callback is set and the view is resumed (unregistered on pause/stop/destroy).
        /// - **Desktop & web:** never called by the host. Drive tests with
        ///   [`Runtime::shake`](crate::Runtime::shake).
        on_shake(f: fn(&mut S, &mut Tx)) => runtime.on_shake;
        /// Runs on the UI thread when the user takes a screenshot while the app is visible.
        ///
        /// - **iOS:** `UIApplicationUserDidTakeScreenshotNotification`, observed only while this
        ///   callback is set and the view is visible.
        /// - **Android 14+ (API 34+):** `Activity.registerScreenCaptureCallback`, registered only
        ///   while this callback is set, the activity is started, and
        ///   `android.permission.DETECT_SCREEN_CAPTURE` is granted in `AndroidManifest.xml`
        ///   (no-op on older Android versions or when the permission is omitted).
        /// - **Desktop & web:** never called by the host. Drive tests with
        ///   [`Runtime::screenshot`](crate::Runtime::screenshot).
        on_screenshot(f: fn(&mut S, &mut Tx)) => runtime.on_screenshot;
    } app_setters! { @opt_hook
        /// In-window handler for a text field's context menu (right-click, Menu key, Shift+F10) on
        /// platforms where [`crate::popup_menu_supported`] is false (such as Linux), or on macOS
        /// and Windows when opted in via [`Self::in_window_popup_menus`].
        ///
        /// When active, Rune hands the ready-built [`crate::FieldMenuRequest`] to `f` (taking
        /// precedence over [`Self::on_popup_menu`] for text fields) instead of queuing a native
        /// pop-up menu, so the app can render it in-window (for example with `rune_kit::Menu`) and
        /// answer with [`Tx::resolve_field_menu`]. By default (`in_window_popup_menus(false)`),
        /// macOS and Windows continue to open native field menus and `f` is not called.
        ///
        /// ```
        /// use rune::{App, AppSpec, FieldMenuRequest, Tx, el};
        ///
        /// struct S { menu: Option<FieldMenuRequest> }
        /// let _app = App::new(AppSpec::new("Notes", (480.0, 320.0), || S { menu: None }, |_, _| el()))
        ///     .on_field_menu(|s: &mut S, req: FieldMenuRequest, _tx: &mut Tx| {
        ///         s.menu = Some(req);
        ///     });
        /// ```
        on_field_menu(f: fn(&mut S, FieldMenuRequest, &mut Tx)) => runtime.on_field_menu; crate::runtime::hooks::register_edit;
    }
    app_setters! { @opt_hook
        /// Intercepts a user-initiated window-close request (the native close button, Alt+F4, the
        /// window menu's Close, macOS unhandled ⌘W / Window › Close, and assistive activation of the
        /// custom close button) before the window hides, changes lifecycle or first-frame state, or
        /// runs [`App::on_close`].
        ///
        /// Runs inside a normal update transaction so the callback may update state or issue [`Tx`]
        /// requests (for example showing an unsaved-changes confirmation dialog). Returning
        /// [`CloseResponse::Defer`] keeps the window open, commits those changes, and requests a
        /// redraw; close the window later with [`Tx::close_window`], [`AppHandle::close`], or
        /// [`WindowHandle::close`](crate::WindowHandle::close). Returning [`CloseResponse::Close`]
        /// proceeds with closing as usual (running [`App::on_close`]).
        ///
        /// Programmatic close (`Tx::close_window`, `AppHandle::close`, `WindowHandle::close`),
        /// application quit/relaunch, teardown, and an already-exiting event loop bypass this hook
        /// so an approved close completes without re-asking. Apps that do not register this hook
        /// keep the existing close behaviour. Headless scripts deliver it with
        /// `{"close_request": true}`. Ignored on web.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, CloseResponse, el};
        ///
        /// struct Draft { dirty: bool, confirm_close: bool }
        ///
        /// let spec = AppSpec::new("Draft", (480.0, 320.0), || Draft { dirty: true, confirm_close: false }, |_, _| el());
        /// App::new(spec)
        ///     .on_close_request(|draft, _| {
        ///         if draft.dirty {
        ///             draft.confirm_close = true;
        ///             CloseResponse::Defer
        ///         } else {
        ///             CloseResponse::Close
        ///         }
        ///     })
        ///     .run();
        /// ```
        on_close_request(f: fn(&mut S, &mut Tx) -> CloseResponse) => on_close_request; rune_core::render_used::mark_layer_isolation; } app_setters! { @opt
        /// Runs once with the failure reason when initial native creation fails and the host finishes,
        /// immediately before [`Self::on_close`]. [`Self::on_ready`] never runs, and the window's
        /// [`WindowHandle`](crate::WindowHandle) is already closed with its `failure()` set.
        on_open_failed(f: fn(&mut S, &str, &mut Tx)) => on_open_failed;
        /// Runs whenever the window closes (close button, `Tx::close_window`, `AppHandle::close`,
        /// macOS Quit from the menu, Cmd-Q or the Dock), and once after [`Self::on_open_failed`] when
        /// initial native creation fails and the host finishes: flush drafts, stop previews.
        /// Its `Tx::quit` quits.
        on_close(f: fn(&mut S, &mut Tx)) => on_close;
        /// Runs once in every open window when the app starts to quit, before any window closes
        /// for it, and in the last main window whose close ends the app (after its `on_close`):
        /// `Tx::quit` or `AppHandle::quit` from any window, the last main window closing, macOS
        /// Quit (⌘Q, the Dock, logout, restart and shutdown), and a Windows logoff or shutdown
        /// (`WM_QUERYENDSESSION`, or `WM_ENDSESSION` when no query came first), as Electron's
        /// `before-quit` and `session-end` do between them. Save what must survive the quit here,
        /// synchronously: a Windows session may end the process once the hooks returned. From then
        /// on [`crate::quitting`] holds, so an `on_close` that follows (macOS, the end of a Windows
        /// session, or another window closing for the quit) can tell the app ending from its window
        /// closing alone. A Windows shutdown another app refuses clears it, and a later quit runs
        /// this again. What it asks of its `Tx` beyond state is moot once the loop ends.
        ///
        /// On web (`wasm32`), runs synchronously when the browser fires `pagehide` (tab close,
        /// reload, navigation away, or entering the back/forward cache) and on programmatic quit
        /// (`Tx::quit` / `AppHandle::quit`), guarded against double-firing across a single hide or
        /// quit cycle and re-armed if the page is restored from bfcache (`pageshow` with
        /// `persisted == true`). Use it to persist drafts synchronously (for example `localStorage`
        /// or `navigator.sendBeacon`); pair with [`Tx::set_confirm_leave`](crate::Tx::set_confirm_leave)
        /// or [`Self::confirm_leave`](Self::confirm_leave) to opt in to the browser's "Leave site?"
        /// prompt while unsaved state exists.
        on_quit(f: fn(&mut S, &mut Tx)) => on_quit;
        /// macOS: runs on the main thread when the app is reopened while it runs: its Dock icon
        /// clicked, or opened again from Finder, Spotlight or `open`, also in an accessory app.
        /// `has_visible_windows` says whether any Rune window that reopening could bring back is on
        /// screen and not minimized (launcher panels and overlays don't count). Return true when the
        /// hook handled it, which skips Rune's default; false lets the default run. When no
        /// such window shows, the default shows and activates a minimized window, else the window Rune
        /// hid last (closed with `keep_running`, or hidden), else the main window. It never brings
        /// back a launcher or other nonactivating panel, a window that closed for good, or anything
        /// in an accessory app. With several windows, every window's hook runs, in window order,
        /// and any true skips the default. Windows: runs when the app is launched again without a
        /// link while it runs, once `rune::single_instance` made it the app's one process; the
        /// default then also brings the front window forward, restored. Linux: the same, and on
        /// `org.freedesktop.Application.Activate`; the default uses the launch's activation token.
        /// Never called on other platforms. Headless scripts deliver it with `{"reopen": true}`.
        on_reopen(f: fn(&mut S, bool, &mut Tx) -> bool) => on_reopen;
        /// Runs on the UI thread when the system sleeps, wakes, locks/unlocks the screen, or changes
        /// the active console user session:
        /// [`PowerEvent::WillSleep`](crate::PowerEvent::WillSleep),
        /// [`PowerEvent::DidWake`](crate::PowerEvent::DidWake) (`user: false` for an automatic dark
        /// wake, `user: true` when the person is back),
        /// [`PowerEvent::ScreenLocked`](crate::PowerEvent::ScreenLocked),
        /// [`PowerEvent::ScreenUnlocked`](crate::PowerEvent::ScreenUnlocked),
        /// [`PowerEvent::SessionActive`](crate::PowerEvent::SessionActive), and
        /// [`PowerEvent::SessionInactive`](crate::PowerEvent::SessionInactive).
        ///
        /// - **macOS:** `NSWorkspaceWillSleepNotification`, `NSWorkspaceDidWakeNotification`
        ///   (combined with display sleep state and `NSWorkspaceScreensDidWakeNotification` to
        ///   separate dark wakes from interactive wakes),
        ///   `NSWorkspaceSessionDidBecomeActiveNotification` /
        ///   `NSWorkspaceSessionDidResignActiveNotification` (Fast User Switching), and
        ///   `com.apple.screenIsLocked` / `com.apple.screenIsUnlocked`.
        /// - **Windows:** `WM_POWERBROADCAST` (`PBT_APMSUSPEND`, `PBT_APMRESUMEAUTOMATIC`,
        ///   `PBT_APMRESUMESUSPEND`, using `IsSystemResumeAutomatic` for `user`) and
        ///   `WM_WTSSESSION_CHANGE` (`WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`). Does not currently
        ///   emit `SessionActive` or `SessionInactive`.
        /// - **Linux:** systemd-logind D-Bus `PrepareForSleep` and session `LockedHint` (when built
        ///   with the `dbus` feature and logind is reachable; no-op otherwise). Does not currently emit
        ///   `SessionActive` or `SessionInactive`.
        /// - **Web / mobile:** no-op.
        ///
        /// Runs inside a normal update transaction on every live window (including hidden and
        /// windowless apps). Headless scripts deliver it with `{"power": "sleep"}`,
        /// `{"power": "wake"}` (optional `"user": false`), `{"power": "dark-wake"}`,
        /// `{"power": "lock"}`, `{"power": "unlock"}`, `{"power": "session-active"}`, and
        /// `{"power": "session-inactive"}`.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, PowerEvent, el};
        ///
        /// struct Sync { needs_reconnect: bool }
        /// let spec = AppSpec::new("Sync", (480.0, 320.0), || Sync { needs_reconnect: false }, |_, _| el());
        /// let _app = App::new(spec).on_power(|s, event, _| {
        ///     if let PowerEvent::DidWake { user: true } = event {
        ///         s.needs_reconnect = true;
        ///     }
        /// });
        /// ```
        on_power(f: fn(&mut S, PowerEvent, &mut Tx)) => on_power;
        /// Runs on the UI thread when the system time zone, wall clock, or sleep/wake boundary
        /// changes ([`ClockChangeKind`](crate::ClockChangeKind)).
        ///
        /// Rune also increments [`Cx::clock_generation`](crate::Cx::clock_generation), invalidates
        /// views/memos, and automatically re-evaluates all armed wall-clock deadlines
        /// ([`Cx::wake_at_wall_time`](crate::Cx::wake_at_wall_time),
        /// [`Tx::wake_at_wall_time`](crate::Tx::wake_at_wall_time),
        /// [`Tx::wake_at_unix`](crate::Tx::wake_at_unix)) without polling.
        ///
        /// - **macOS:** `NSSystemTimeZoneDidChangeNotification`,
        ///   `NSSystemClockDidChangeNotification`, and `NSWorkspaceDidWakeNotification`.
        /// - **iOS:** `NSSystemTimeZoneDidChangeNotification`,
        ///   `NSSystemClockDidChangeNotification`, and
        ///   `UIApplicationSignificantTimeChangeNotification`.
        /// - **Windows:** `WM_TIMECHANGE`, `WM_SETTINGCHANGE`, and
        ///   `WM_POWERBROADCAST` (`PBT_APMRESUMEAUTOMATIC`).
        /// - **Linux:** `timerfd_create(CLOCK_REALTIME)` with `TFD_TIMER_CANCEL_ON_SET` plus
        ///   `/etc/localtime` / `TZ` change checks.
        /// - **Android:** `ACTION_TIMEZONE_CHANGED`, `ACTION_TIME_CHANGED`, and
        ///   `ACTION_DATE_CHANGED`.
        /// - **Web:** `visibilitychange` foreground resume with `Date.getTimezoneOffset()` and
        ///   coarse wall-clock drift detection.
        on_clock_change(f: fn(&mut S, crate::ClockChangeKind, &mut Tx)) => runtime.on_clock_change;
        /// macOS: runs on the UI thread when the active Space changes
        /// (`NSWorkspaceActiveSpaceDidChangeNotification`), including fullscreen Space transitions.
        ///
        /// Strictly opt-in: no `NSWorkspace` observer is registered unless at least one live window
        /// or overlay installs `on_active_space`. Runs inside a normal update transaction on every
        /// live subscriber (including hidden overlays and windowless apps). No-op on other
        /// platforms.
        on_active_space(f: fn(&mut S, &mut Tx)) => on_active_space;
    }
    /// Runs on the UI thread when the OS clipboard changes. Strictly opt-in: no listener or
    /// background watcher runs unless registered (Windows `WM_CLIPBOARDUPDATE`, macOS 250 ms
    /// `NSPasteboard.changeCount` poll, Linux Wayland/X11, iOS, Android; no-op on web).
    /// Headless scripts deliver it with `{"clipboard_change": true}`.
    pub fn on_clipboard_change(mut self, f: fn(&mut S, &mut Tx)) -> Self { #[cfg(not(target_arch = "wasm32"))] super::shell_hooks::clipboard_watch_register(); self.on_clipboard_change = Some(f); self }
    app_setters! { @opt /// macOS: runs on the main thread with each link the system opens with this app
        /// (`myapp://...`, from `open`, a browser or another app), including the one that launched
        /// it, which runs before the window's first frame. Each runs in arrival order as an
        /// `AppHandle::update`, so a window it opens through a handle opens in the same turn. The
        /// string is passed through as received; it comes from outside the app, so parse and
        /// validate it before acting on it. Bringing a window forward is up to the app
        /// (`AppHandle::open`). The app's bundle must declare the scheme (`CFBundleURLTypes`, see
        /// the README). With several windows whose apps have the hook, the first still running
        /// receives links.
        ///
        /// Windows: the links among the launch arguments (`scheme://…`), as Windows passes a link to
        /// the process it starts, and with `rune::single_instance` the links of every later launch,
        /// which that launch hands to this process instead of opening a window. The app registers its
        /// scheme itself (`HKEY_CURRENT_USER\Software\Classes\<scheme>`, usually at install), and
        /// names it with `rune::url_schemes` so only arguments on it are links: without that a flag's
        /// URL value (`--server http://localhost:4096`) is one too. Linux: the same (never a `file:`
        /// URI), and `org.freedesktop.Application.Open`'s links; see the README. iOS: custom URL
        /// schemes and universal links delivered to `RuneIosAppDelegate`, `RuneIosSceneDelegate`,
        /// embedded `RuneView`, or `rune::ios::handle_open_url` / `rune_ios_open_url`. Android:
        /// `Intent.ACTION_VIEW` data URIs forwarded by `RuneActivity` (the launch intent from
        /// `onCreate` when `savedInstanceState == null` and warm-launch intents from `onNewIntent`,
        /// skipping `Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`) or by `RuneView.handleViewIntent` /
        /// `RuneView.handleOpenUrl`; declare an `intent-filter` in `AndroidManifest.xml` (see
        /// `ANDROID.md`). Never called on other platforms.
        on_open_url(f: fn(&mut S, &str, &mut Tx)) => on_open_url;
        /// macOS: runs on the main thread with each batch of files the system opens with this app
        /// (Finder double-click or "Open With", files dropped on the Dock icon, or `open -a MyApp
        /// file.ext`), including the `kAEOpenDocuments` (`'odoc'`) Apple Event that launched it,
        /// which runs before the window's first frame. Each batch runs in arrival order as an
        /// `AppHandle::update`, so a window it opens through a handle opens in the same turn. Never
        /// called with an empty slice (non-file URLs in the event are skipped). Paths come from
        /// outside the app, so validate them before acting. Bringing a window forward is up to the app
        /// (`AppHandle::open`). The app's bundle must declare its document types
        /// (`CFBundleDocumentTypes`, see the README). With several windows whose apps have the hook,
        /// the first still running receives files.
        ///
        /// Linux: the `file://` URIs among the launch arguments (`Exec=myapp %U`, not `%F`), with
        /// `rune::single_instance` a later launch's too, and `org.freedesktop.Application.Open`'s;
        /// see the README. Never called on Windows, which passes opened files to a new process as
        /// launch arguments. Headless scripts deliver it with `{"open_files": ["a.torrent"]}`.
        ///
        /// ```no_run
        /// use std::path::PathBuf;
        /// use rune::{App, AppSpec, el};
        ///
        /// let spec = AppSpec::new("Viewer", (640.0, 420.0), Vec::<PathBuf>::new, |_, _| el());
        /// let app = App::new(spec).on_open_files(|opened, paths, _| {
        ///     opened.extend(paths.iter().cloned());
        /// });
        /// let _ = app;
        /// ```
        on_open_files(f: fn(&mut S, &[std::path::PathBuf], &mut Tx)) => on_open_files;
    }

    app_setters! { @rc
        /// Called once when a file drag from another app enters the window (`true`) and once when
        /// that drag leaves the window or drops (`false`).
        ///
        /// Runs before element hover/move callbacks on enter (with [`Tx::drag_id`],
        /// [`Tx::drag_paths`], [`Tx::drag_mods`], and [`Tx::drag_operations`] populated) and after
        /// element hover-end and drop/reject callbacks on leave or drop (with those drag fields
        /// cleared). Never fires duplicate `true` or `false` notifications for the same drag.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, FileDragId, el};
        ///
        /// #[derive(Default)]
        /// struct State { active_drag: Option<FileDragId> }
        ///
        /// let spec = AppSpec::new("Files", (640.0, 480.0), State::default, |_, _| el());
        /// let _app = App::new(spec).on_file_drag(|s, active, tx| {
        ///     s.active_drag = if active { tx.drag_id() } else { None };
        /// });
        /// ```
        on_file_drag(f: impl Fn(&mut S, bool, &mut Tx) + 'static) => runtime.on_file_drag;
        /// Maps pointer, wheel, and touch coordinates from logical window points (physical pixels
        /// divided by `window_scale`, independent of `Cx::zoom`) to logical view points before hit
        /// testing, returning `None` when the pointer is off the UI or occluded (for example, a UI
        /// textured onto a tilted 3D plane in a compositor scene).
        ///
        /// Moving off-plane leaves hover when idle without redundant redraws; active presses, drags,
        /// and touches release cleanly when released off-plane without sticking capture or firing
        /// spurious clicks. Non-finite inputs and outputs are rejected as `None`. `to_window` (IME
        /// rects, popups, menus, share anchors, hit regions), wheel deltas, and file drops continue
        /// to use `Zoom`.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("3D UI", (800.0, 600.0), || (), |_, _| el()))
        ///     .map_pointer(|_state, (x, y)| (x >= 100.0).then_some((x - 100.0, y)))
        ///     .run();
        /// ```
        map_pointer(f: impl Fn(&S, (f32, f32)) -> Option<(f32, f32)> + 'static) => runtime.map_pointer;
    }

    app_setters! { @panic_rc
        /// Opts this window into per-window panic recovery with a custom fallback view.
        ///
        /// Calls `fallback` whenever this window is in panic recovery; render a button that calls
        /// [`Tx::recover_panic`] (and optionally resets app state) to resume normal rendering. If
        /// `fallback` itself panics, Rune falls back to its built-in recovery UI. Requires
        /// `panic = "unwind"`; on `wasm32` (`panic = "abort"`), listen for the bubbling
        /// `runepanic` DOM `CustomEvent` (see [`Self::recover_panics`]) to render a host-page
        /// reload banner.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, TxHandler, col, el, text};
        ///
        /// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
        ///     .recover_panics_with(|_, report, _| {
        ///         col()
        ///             .child(text(report.details()))
        ///             .child(el().on_press(TxHandler::any(|tx| tx.recover_panic())).child(text("Reload")))
        ///     })
        ///     .run();
        /// ```
        recover_panics_with(fallback: impl Fn(&S, &crate::PanicReport, &mut crate::Cx<S>) -> crate::El + 'static) => panic_fallback;
        /// Registers a per-window callback invoked whenever opt-in panic recovery catches a panic
        /// in this window, enabling panic recovery if not already enabled.
        ///
        /// Runs with mutable access to the window's state and a fresh [`Tx`] so the app can record
        /// diagnostics, reset broken state, or announce recovery. If `f` itself panics, its
        /// transaction is dropped and the fallback UI stays visible. Full in-window recovery
        /// requires `panic = "unwind"`; on `wasm32` (`panic = "abort"`), Rune's web panic hook
        /// still invokes `f` before abort whenever the app state is not already borrowed on the
        /// panicking call stack, and always marks `data-rune-panicked="true"` and dispatches the
        /// bubbling `runepanic` DOM `CustomEvent` (see [`Self::recover_panics`]).
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// #[derive(Default)]
        /// struct State { last_error: Option<String> }
        ///
        /// App::new(AppSpec::new("Editor", (800.0, 600.0), State::default, |_, _| el()))
        ///     .on_panic(|state, report, _tx| {
        ///         state.last_error = Some(report.details());
        ///     })
        ///     .run();
        /// ```
        on_panic(f: impl Fn(&mut S, &crate::PanicReport, &mut Tx) + 'static) => on_panic;
    }

    app_setters! { @box
        /// Runs on the UI thread with the full raw command-line arguments and caller working directory
        /// ([`crate::LaunchArgs`]) of every secondary process handed off by
        /// [`crate::single_instance`] (Linux, Windows, unbundled macOS executables, and bundled
        /// macOS apps that opt in with [`crate::single_instance_with`] and
        /// [`crate::SingleInstanceOptions::macos_bundled`]).
        ///
        /// Preserves non-UTF-8 Unix filenames, arbitrary CLI flags, and relative paths alongside the
        /// invoking process's `cwd`. Deliveries that arrive before the first window starts run before
        /// its first frame; deliveries while running wake the event loop and run in a normal update
        /// transaction. With several windows whose apps have the hook, the first still running
        /// receives payloads.
        ///
        /// [`App::on_open_url`] and [`App::on_open_files`] continue to receive matching links and
        /// `file://` URIs independently when also registered. When this hook handles a secondary
        /// launch, Rune does not automatically fire [`App::on_reopen`]; bringing a window forward is
        /// up to the hook (for example via [`AppHandle::open`]). Never called on web or mobile.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, LaunchArgs, el};
        ///
        /// let spec = AppSpec::new("Files", (720.0, 480.0), Vec::<LaunchArgs>::new, |_, _| el());
        /// let _app = App::new(spec).on_open_args(|seen, launch, _| {
        ///     seen.push(launch);
        /// });
        /// ```
        on_open_args(f: impl Fn(&mut S, LaunchArgs, &mut Tx) + 'static) => on_open_args;
        /// macOS: runs on the UI thread with the unique identifier of each CoreSpotlight item the
        /// person opens from Spotlight (indexed with [`crate::spotlight_index`]).
        ///
        /// Handled through AppKit's `application:continueUserActivity:restorationHandler:` for
        /// `CSSearchableItemActionType` (`"com.apple.corespotlightitem"`), extracting
        /// `CSSearchableItemActivityIdentifier`. Launch-time opens arriving before the first window
        /// starts are buffered and delivered before its first frame; opens while running wake the
        /// event loop and run in a normal update transaction. With several windows whose apps have the
        /// hook, the first still running receives opens. Bringing a window forward is up to the app
        /// (for example via [`AppHandle::open`]). Never called on non-macOS platforms.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// let spec = AppSpec::new("Notes", (640.0, 420.0), Vec::<String>::new, |_, _| el());
        /// let _app = App::new(spec).on_spotlight_open(|opened, id, _| {
        ///     opened.push(id);
        /// });
        /// ```
        on_spotlight_open(f: impl Fn(&mut S, String, &mut Tx) + 'static) => on_spotlight_open;
        /// Runs on the UI thread when another app shares content with this app (for example
        /// Android's `Intent.ACTION_SEND` or `Intent.ACTION_SEND_MULTIPLE`).
        ///
        /// Delivers a [`crate::SharedContent`] containing any shared plain text, subject, HTML,
        /// MIME type, and readable [`crate::FileHandle`]s (backed on Android by read-only
        /// `content://` descriptors via `ContentResolver`). Shares arriving during cold launch
        /// are buffered in FIFO order and delivered before the first frame; warm shares arriving
        /// while running wake the host and run in a normal update transaction. With several
        /// windows whose apps have the hook, the first still running receives shares.
        ///
        /// Incoming content comes from outside the app: validate text, MIME types, and files
        /// before acting, and read [`crate::SharedContent::files`] asynchronously or on a worker
        /// thread rather than blocking the UI thread.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, SharedContent, el};
        ///
        /// let spec = AppSpec::new("Inbox", (390.0, 844.0), Vec::<SharedContent>::new, |_, _| el());
        /// let _app = App::new(spec).on_share(|received, content, _| {
        ///     received.push(content);
        /// });
        /// ```
        on_share(f: impl Fn(&mut S, SharedContent, &mut Tx) + 'static) => on_share;
        /// iOS and macOS: runs on the UI thread with the result of registering for remote (APNs)
        /// notifications via [`Tx::register_remote_notifications`] or `rune::ios::register_remote_notifications`.
        ///
        /// Wired to `UIApplicationDelegate` / `NSApplicationDelegate`'s `application:didRegisterForRemoteNotificationsWithDeviceToken:`
        /// (`Ok(raw_token_bytes)`) and `application:didFailToRegisterForRemoteNotificationsWithError:`
        /// (`Err(localized_description)`). Callbacks arriving before the first frame are buffered in
        /// arrival order and delivered before the first frame; callbacks arriving while running
        /// (including while backgrounded) wake the app and run in a normal update transaction.
        /// `UNUserNotificationCenter.delegate` is left untouched for the app to own. Never called on
        /// other platforms.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// let spec = AppSpec::new("Push", (390.0, 844.0), Vec::<Result<Vec<u8>, String>>::new, |_, _| el());
        /// let _app = App::new(spec).on_remote_notification_token(|seen, result, _| {
        ///     seen.push(result);
        /// });
        /// ```
        on_remote_notification_token(f: impl Fn(&mut S, Result<Vec<u8>, String>, &mut Tx) + 'static) => on_remote_notification_token;
        /// iOS and macOS: runs on the UI thread when UIKit or AppKit delivers a remote
        /// notification (`application:didReceiveRemoteNotification:fetchCompletionHandler:` on iOS,
        /// `application:didReceiveRemoteNotification:` on macOS).
        ///
        /// Receives the `userInfo` dictionary serialized as a JSON string alongside a `Send + Sync`
        /// [`crate::RemoteNotificationCompletion`] token. On iOS, call
        /// [`crate::RemoteNotificationCompletion::finish`] with a
        /// [`crate::RemoteNotificationFetchResult`] (on the UI thread or from a background worker)
        /// once refresh work finishes; dropping it without calling `finish` completes automatically
        /// with [`crate::RemoteNotificationFetchResult::NoData`]. On macOS, AppKit provides no
        /// fetch-completion handler so the token is a no-op. `UNUserNotificationCenter.delegate` is
        /// left untouched for the app to own.
        /// Never called on other platforms.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, RemoteNotificationFetchResult, el};
        ///
        /// let spec = AppSpec::new("Push", (390.0, 844.0), Vec::<String>::new, |_, _| el());
        /// let _app = App::new(spec).on_remote_notification(|payloads, user_info_json, done, _| {
        ///     payloads.push(user_info_json);
        ///     done.finish(RemoteNotificationFetchResult::NewData);
        /// });
        /// ```
        on_remote_notification(f: impl Fn(&mut S, String, crate::RemoteNotificationCompletion, &mut Tx) + 'static) => on_remote_notification;
        /// Runs on the UI thread each time the native window is created (again after a Wayland
        /// close or a GPU release): set its icon or native styles through
        /// `WindowHandle::with_raw_handle`.
        on_window(f: impl FnMut(&crate::WindowHandle) + 'static) => on_window;
        /// Runs synchronously on the UI thread immediately before each native window is destroyed or
        /// released, while its native handle (`WindowHandle::with_raw_handle`,
        /// `WindowHandle::with_raw_display_handle`) is still valid.
        ///
        /// Fires symmetrically 1:1 with [`App::on_window`] across every native teardown path
        /// (`release_gpu_when_closed`, unrecoverable GPU surface release, Wayland hide/unmap,
        /// permanent close, and app exit including fast exit), allowing external native hooks,
        /// Win32 subclasses, or composition targets attached in `on_window` to detach cleanly before
        /// the native window disappears. Ignored on headless runs; rejected on web alongside
        /// `on_window`.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Shell", (480.0, 320.0), || (), |_, _| el()))
        ///     .on_window(|window| {
        ///         let _ = window.with_raw_handle(|_| {});
        ///     })
        ///     .on_window_released(|window| {
        ///         // Detach external HWND / composition resources while the handle is still live.
        ///         let _ = window.with_raw_handle(|_| {});
        ///     })
        ///     .run();
        /// ```
        on_window_released(f: impl FnMut(&crate::WindowHandle) + 'static) => on_window_released;
        /// First-frame readiness, once per native creation.
        ///
        /// Runs at the first `AboutToWait` after the launch turn submits the window's first frame
        /// (or on Windows, in the idle turn right after) — **not** when the first pixels reach the
        /// display. To run code once a frame is actually confirmed on screen by the compositor or
        /// display system, use [`Tx::after_presented`](crate::Tx::after_presented) or
        /// [`App::on_frame_presented`](Self::on_frame_presented).
        ///
        /// Launcher panels call this while hidden, after GPU completion of their cached surface
        /// frame. A window that isn't on screen (covered, occluded, hidden or on another Space)
        /// doesn't wait to draw: this runs at its first frame skipped for that, or a second after it
        /// opens with no frame at all. Headless tooling skips this unless `--realtime` is passed,
        /// which runs it after the first frame; [`App::headless_runtime`] likewise skips it unless
        /// opted in with [`App::headless_runtime_with_on_ready`]. May queue a show through the
        /// supplied handle.
        on_ready(f: impl FnMut(&crate::WindowHandle) + 'static) => on_ready;
        /// Runs once on the UI thread immediately before the event loop drops windows and tears down
        /// the native display connection, after any `on_close` and `on_quit` hooks have run.
        ///
        /// Pair this with [`WindowHandle::with_raw_display_handle`](crate::WindowHandle::with_raw_display_handle)
        /// to destroy foreign protocol proxies or event queues bound on winit's display (such as
        /// Wayland objects created via `Backend::from_foreign_display`) before the display closes.
        /// Runs on normal quits, OS-initiated termination, fast exit, and display or startup error
        /// exits; closing one window while another window or `keep_running` keeps the event loop
        /// alive does not run it until the loop itself exits. Native windows only (ignored on
        /// headless and web).
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Display", (320.0, 200.0), || (), |_, _| el()))
        ///     .on_window(|window| {
        ///         let _ = window.with_raw_display_handle(|d| format!("{:?}", d.as_raw()));
        ///     })
        ///     .on_display_close(|| {
        ///         // Destroy foreign display proxies before the event loop closes the display.
        ///     })
        ///     .run();
        /// ```
        on_display_close(f: impl FnOnce() + 'static) => on_display_close;
        /// Runs on the UI thread whenever a display is added, removed, or changes geometry
        /// (including work area and macOS safe-area/auxiliary notch rects), scale, name, or primary
        /// status, with the [`DisplayEvent`](crate::DisplayEvent) and the updated
        /// list of connected displays.
        ///
        /// Multiple changes observed together are delivered in order: removals first, then changes,
        /// then additions. [`crate::displays`] already returns the updated list when `f` runs. Works
        /// in windowless apps (`.windowless().keep_running()`) as well as apps with windows. Native
        /// desktop runs only (ignored on headless and web).
        on_displays(f: impl FnMut(&crate::DisplayEvent, &[crate::Display]) + 'static) => on_displays;
    }

    /// Runs `enter` before each turn of the window's event handling that can reach its state
    /// (an event, a wake, a frame, a hook), and `leave` after it, so state the app's windows
    /// share can move into the state of the window whose turn it is and back. The windows of
    /// one event loop take turns, never two at once.
    ///
    /// Inherited by shared secondary windows ([App::shared_window], [Tx::open_shared_window])
    /// and run per call on headless [`Runtime`](crate::Runtime)s (including inside
    /// [`Runtime::with_window`](crate::Runtime::with_window)). Use [`Self::turn_scope_with_key`]
    /// to also receive the active window's key. Replaces any earlier `turn_scope` or
    /// `turn_scope_with_key` on this app.
    #[inline]
    pub fn turn_scope(mut self, enter: fn(&mut S), leave: fn(&mut S)) -> Self { self.runtime.turn_scope = Some(TurnScope::Simple { enter, leave }); self }

    /// Like [`Self::turn_scope`], but passes the active window's key (`Option<&str>`, matching
    /// [`Cx::window_key`](crate::Cx::window_key) and [`Tx::window_key`](crate::Tx::window_key))
    /// to both `enter` and `leave`.
    ///
    /// Lets an app with [`SharedWindowSpec`](crate::SharedWindowSpec) windows swap per-window
    /// state into `S` once on `enter` and put it back on `leave` so plain `&mut S` handlers
    /// without a [`Tx`] act on the right window, including during cross-window payload drags and
    /// headless [`Runtime::with_window`](crate::Runtime::with_window) tests. Scopes never nest
    /// across windows, and `leave` still runs with the same key when [`Self::recover_panics`]
    /// catches a panic. Replaces any earlier `turn_scope` or `turn_scope_with_key` on this app.
    ///
    /// ```
    /// use std::collections::HashMap;
    /// use rune::{App, AppSpec, el};
    ///
    /// #[derive(Default)]
    /// struct State { active: Option<u32>, per_window: HashMap<String, u32> }
    /// fn enter(s: &mut State, key: Option<&str>) {
    ///     if let Some(k) = key { s.active = s.per_window.remove(k).or(Some(0)); }
    /// }
    /// fn leave(s: &mut State, key: Option<&str>) {
    ///     if let (Some(k), Some(v)) = (key, s.active.take()) { s.per_window.insert(k.to_owned(), v); }
    /// }
    /// let _app = App::new(AppSpec::new("Main", (480.0, 320.0), State::default, |_, _| el()))
    ///     .turn_scope_with_key(enter, leave);
    /// ```
    #[inline]
    pub fn turn_scope_with_key(mut self, enter: fn(&mut S, Option<&str>), leave: fn(&mut S, Option<&str>)) -> Self { self.runtime.turn_scope = Some(TurnScope::WithKey { enter, leave }); self }
}

use rune_el::popup_menu::FieldMenuRequest;
use super::shell_hooks::{LaunchArgs, SharedContent};
