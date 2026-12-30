//! `Tx`'s asks of its window and the app: closing and quitting, minimizing, maximizing and
//! full screen, the title and chrome, resizing, keys sent as if typed, announcements and links.

use crate::Tx;

/// Conversion from a shared-window specification (such as
/// [`SharedWindowSpec<S>`](crate::SharedWindowSpec)) into its caller handle and optional queued
/// [`SharedWindowRequest`](super::SharedWindowRequest) payload.
#[doc(hidden)]
pub trait SharedWindowOpen: Sized {
    /// Handle returned synchronously by [`Tx::open_shared_window`].
    type Handle;

    /// Builds the caller handle and, when the target hosts secondary windows, the queued request.
    fn into_shared_window_open(self) -> (Self::Handle, Option<super::SharedWindowRequest>);
}

/// What a handler asks of the window and the app (`Tx::close_window`, `Tx::quit`); the later
/// variant wins when several handlers ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shell {
    /// Close the window as if the user had: `App::keep_running` keeps the app and its state.
    Close,
    Quit,
    /// Quit, then start the app again (`Tx::relaunch`).
    Relaunch,
}

impl Shell {
    /// What follows the app's exit for this request, when it quits.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn after(self) -> Option<crate::quit::After> {
        match self {
            Shell::Close => None,
            Shell::Quit => Some(crate::quit::After::Exit),
            Shell::Relaunch => Some(crate::quit::After::Relaunch),
        }
    }
}

/// What a handler asked of the window's full-screen state ([`Tx::toggle_full_screen`],
/// [`Tx::set_full_screen`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FullScreenRequest {
    Toggle,
    Set(bool),
}

impl Tx {
    /// Clears this window's panicked state after [`App::recover_panics`](crate::App::recover_panics),
    /// [`App::recover_panics_with`](crate::App::recover_panics_with), or
    /// [`App::on_panic`](crate::App::on_panic) caught a panic, so the next commit rebuilds the
    /// app's normal view from a fresh memo cache.
    ///
    /// Has no effect when the window is not currently in panic recovery.
    pub fn recover_panic(&mut self) {
        self.cold_mut().recover_panic = true;
    }

    /// Requests activation of the currently open window keyed `key` at the end of the turn,
    /// restoring a minimized target and respecting the platform's activation rules.
    ///
    /// Matches the primary window key (for example `"main"`) and any open secondary shared window
    /// key (from `App::shared_window`, `Tx::open_shared_window`, or `AppHandle::open_shared_window`).
    /// Calling this with the running window's own key focuses or restores that window. Unknown,
    /// empty, hidden, or already-closed keys are ignored as a no-op. When called more than once in
    /// the same turn, the last call wins.
    ///
    /// On `wasm32`, focuses the matching primary, in-canvas, or open shared popup window.
    pub fn focus_window(&mut self, key: impl Into<String>) {
        self.cold_mut().focus_window = Some((crate::app::window_request_order(), key.into()));
    }

    /// Close the window after this handler (`App::on_close` runs; bypasses
    /// `App::on_close_request` so an approved close completes without re-asking).
    pub fn close_window(&mut self) {
        let cold = self.cold_mut();
        cold.shell = cold.shell.max(Some(Shell::Close));
    }

    /// Requests closing the window on the user's behalf (macOS unhandled ⌘W / Window › Close,
    /// assistive activation of the custom caption close button), routing through
    /// `App::on_close_request` before closing. Programmatic app code calls `Self::close_window`.
    #[doc(hidden)] pub fn request_user_close(&mut self) {
        self.cold_mut().user_close_request = true;
    }

    /// Minimize this window after this handler, as its minimize button would (winit's
    /// `set_minimized` off macOS). On Windows and Linux, resizable borderless windows
    /// (`WindowOptions::default().borderless(true)`) minimize when
    /// `WindowButtons::MINIMIZE` is enabled; does nothing (logging in debug builds) for a
    /// hidden window, a panel or launcher, a click-through overlay, a non-resizable
    /// borderless window, a borderless window on macOS, or a window without a minimize button.
    /// A close or quit asked in the same change wins.
    pub fn minimize(&mut self) {
        self.cold_mut().minimize_order = Some(crate::app::window_request_order());
    }

    /// Maximize this window after this handler, or restore it when it is maximized, as its
    /// maximize button would (macOS zooms). Does nothing for overlays, macOS non-activating
    /// panels, and headless runs. Read the confirmed OS state with [`crate::Cx::is_maximized`]
    /// or [`Tx::window_maximized`].
    pub fn toggle_maximized(&mut self) {
        self.cold_mut().toggle_maximized = true;
    }

    /// Take this window full screen after this handler, or bring it back, as macOS's green
    /// button and Electron's `setFullScreen` do: on Windows and Linux a borderless window over
    /// its display, which hides a custom titlebar's caption buttons (`Cx::chrome_insets`).
    /// Does nothing for overlays, macOS non-activating panels, and headless runs. When both
    /// `toggle_full_screen` and [`Self::set_full_screen`] run in one turn, the last call wins.
    /// On web (`wasm32`), calls the browser Fullscreen API synchronously on input commits
    /// (targeting `document.documentElement` for full-window pages and the canvas container for
    /// inline `App::canvas_id` embeds); entering requires transient user activation.
    /// Read the current full-screen state with [`crate::Cx::is_full_screen`] (flips at transition
    /// start on macOS, on OS confirmation on Windows and Linux, and on `fullscreenchange` on web).
    pub fn toggle_full_screen(&mut self) {
        self.cold_mut().full_screen = Some(FullScreenRequest::Toggle);
    }

    /// Enter (`true`) or exit (`false`) full screen after this handler, as Electron's
    /// `BrowserWindow.setFullScreen(flag)` does: on Windows and Linux a borderless window over
    /// its display, on macOS a native full-screen Space. Does nothing for overlays, macOS
    /// non-activating panels, and headless runs, and is a no-op when the window is already in
    /// the requested state. When multiple calls to `set_full_screen` or
    /// [`Self::toggle_full_screen`] run in one turn, the last call wins. On web (`wasm32`),
    /// calls the browser Fullscreen API synchronously on input commits (targeting
    /// `document.documentElement` for full-window pages and the canvas container for inline
    /// `App::canvas_id` embeds); entering requires transient user activation. Read the current
    /// full-screen state with [`crate::Cx::is_full_screen`] (flips at transition start on macOS,
    /// on OS confirmation on Windows and Linux, and on `fullscreenchange` on web).
    ///
    /// ```
    /// # use rune::{el, Tx};
    /// let _button = el().on_press(|_: &mut (), tx: &mut Tx| tx.set_full_screen(true));
    /// ```
    pub fn set_full_screen(&mut self, full_screen: bool) {
        self.cold_mut().full_screen = Some(FullScreenRequest::Set(full_screen));
    }

    /// Deliver `ev` once this handler is done, as if it were typed: to the focused field, then
    /// the key handlers, as the keyboard routes it. For a menu the app draws itself, whose Edit
    /// items send Ctrl+C (⌘C) and the rest to the field that has focus, as AppKit's standard
    /// Edit items do. Keys sent in one handler arrive in order.
    pub fn send_key(&mut self, ev: crate::KeyEvent) {
        self.cold_mut().keys.push(ev);
    }

    /// Set this window's title after this handler, in its title bar and the Window menu. The
    /// window starts with `AppSpec`'s title and keeps the last one set when it's closed and
    /// opened again. Headless `--tree` output shows it as `"title"`. An overlay has no title.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.cold_mut().title = Some(title.into());
    }

    /// Override this window's native light or dark chrome after this handler, retained across
    /// native window recreation.
    ///
    /// On Windows this updates the native titlebar (`DWMWA_USE_IMMERSIVE_DARK_MODE`), on macOS
    /// `NSWindow.appearance`, on Wayland client-side decorations, on X11 `_GTK_THEME_VARIANT`, and
    /// on Android status and navigation bar icon contrast (`WindowInsetsController` on API 30+,
    /// `SYSTEM_UI_FLAG_LIGHT_*` on API 26–29).
    /// Passing [`ColorScheme::System`](crate::ColorScheme::System) clears the per-window override
    /// so the window inherits any app-wide override set via
    /// [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme) or the operating
    /// system's appearance. Ignored on overlays, web, and headless.
    ///
    /// ```no_run
    /// use rune::{ColorScheme, El, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| tx.set_color_scheme(ColorScheme::Dark));
    /// let _ = button;
    /// ```
    pub fn set_color_scheme(&mut self, scheme: crate::ColorScheme) {
        self.cold_mut().color_scheme = Some(scheme);
    }

    /// Requests a whole-window system backdrop material ([`WindowBackdrop`](crate::WindowBackdrop))
    /// after this handler, retained across native window recreation (last call in a turn wins).
    ///
    /// When a non-[`None`](crate::WindowBackdrop::None) backdrop is supported by the operating
    /// system or compositor and the window is currently opaque, Rune automatically switches the
    /// window to transparent (reconfiguring in place on Wayland, or recreating the cloaked native
    /// window under the same [`WindowHandle`](crate::WindowHandle) on Windows while preserving
    /// placement, maximized state, focus, and in-view keyboard focus). Calling this with an
    /// unsupported backdrop on an opaque window is a no-op. Passing
    /// [`WindowBackdrop::None`](crate::WindowBackdrop::None) clears the backdrop without switching
    /// a transparent window back to opaque; call [`Self::set_window_transparent`] with `false` to
    /// return to an opaque window and re-enable `ResizeSync`.
    ///
    /// Never flips [`Cx::window_backdrop`](crate::Cx::window_backdrop) optimistically: views
    /// observe the new backdrop only once the OS accepts the attribute (Windows draws the live
    /// material only while the window is the foreground window and shows a flat fallback while
    /// unfocused). Ignored on web and headless.
    ///
    /// ```no_run
    /// use rune::{El, Tx, WindowBackdrop, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.set_window_backdrop(WindowBackdrop::Mica);
    /// });
    /// let _ = button;
    /// ```
    pub fn set_window_backdrop(&mut self, backdrop: crate::WindowBackdrop) {
        self.cold_mut().window_backdrop = Some(backdrop);
    }

    /// Toggles this window's native surface transparency at runtime
    /// ([`WindowOptions::transparent`](crate::WindowOptions::transparent)) after this handler,
    /// retained across native window recreation (last call in a turn wins).
    ///
    /// A no-op when already in the requested state. On macOS and Linux Wayland GPU windows, the
    /// native window and swapchain alpha mode reconfigure in place. On Windows
    /// (`WS_EX_NOREDIRECTIONBITMAP`) and X11 (24-bit vs 32-bit visual depth), Rune recreates the
    /// native window under the same [`WindowHandle`](crate::WindowHandle)—firing
    /// `on_window_released` then `on_window` (never `on_close`), holding the replacement cloaked
    /// until its first frame, and preserving placement, maximized/full-screen state, window focus,
    /// and in-view keyboard focus. Switching back to opaque (`false`) on Windows restores
    /// `ResizeSync` eligibility.
    ///
    /// Ignored on overlays, web, and headless (use
    /// [`Runtime::set_transparent`](crate::Runtime::set_transparent) in headless tests).
    ///
    /// ```no_run
    /// use rune::{El, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.set_window_transparent(true);
    /// });
    /// let _ = button;
    /// ```
    pub fn set_window_transparent(&mut self, transparent: bool) {
        self.cold_mut().window_transparent = Some(transparent);
    }

    /// Sets this window's opacity (`0.0..=1.0`) on this change's spring (`Tx::motion`, else
    /// `Tx::color_motion`, else [`tok::motion::DEFAULT`](crate::tok::motion::DEFAULT));
    /// `Tx::instant`, Reduce Motion, and [`Spring::NONE`](crate::Spring::NONE) land in one frame.
    /// Clamps non-finite/`< 0.0`/`> 1.0` into `[0.0, 1.0]` (`NaN` -> `1.0`), clears any
    /// [`WindowHandle::bind_opacity`](crate::WindowHandle::bind_opacity) (last call wins), and
    /// passes pointer hits through at `0.0`. Applied on macOS (`NSWindow.alphaValue`), Windows
    /// (`SetLayeredWindowAttributes`), and `--desktop`; ignored on Linux, mobile, overlays, and web.
    pub fn set_window_opacity(&mut self, opacity: f32) {
        self.cold_mut().window_opacity = Some(crate::window::opacity::clamp_opacity(opacity));
    }

    /// Sets or clears this window's represented document path on macOS (`NSWindow.representedURL`),
    /// updating AppKit's titlebar proxy icon and path menu without performing filesystem I/O.
    /// Pass `None` (or an empty path) to clear the represented file. When the window opted into
    /// [`MacWindowOptions::title_from_file`](crate::MacWindowOptions::title_from_file), the
    /// native title updates to the file's final path component (and restores the window's
    /// configured title when cleared); calling [`Tx::set_title`](Self::set_title) in the same
    /// turn takes precedence. Retained across native window recreation. No-op off macOS, on
    /// overlays, and in headless runs.
    ///
    /// ```no_run
    /// use std::path::PathBuf;
    /// use rune::{El, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.set_represented_file(Some(PathBuf::from("/tmp/notes.md")));
    /// });
    /// let _ = button;
    /// ```
    pub fn set_represented_file(&mut self, path: Option<std::path::PathBuf>) {
        self.cold_mut().represented_file = Some(crate::window::spec::normalize_represented_file(path));
    }

    /// Sets this window's document-edited state on macOS (`NSWindow.documentEdited`), showing
    /// (`true`) or hiding (`false`) the unsaved-changes dot inside the close button. Retained
    /// across native window recreation. No-op off macOS, on overlays, and in headless runs.
    ///
    /// Following AppKit's default, marking a document as edited disables dragging its proxy icon
    /// until `set_document_edited(false)` is called.
    ///
    /// ```no_run
    /// use rune::{El, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| tx.set_document_edited(true));
    /// let _ = button;
    /// ```
    pub fn set_document_edited(&mut self, edited: bool) {
        self.cold_mut().document_edited = Some(edited);
    }

    /// On web (`wasm32`), arms (`true`) or disarms (`false`) the browser's native "Leave site?"
    /// confirmation prompt (`beforeunload` with `preventDefault()` and `returnValue = ""`) when
    /// the user closes, reloads, or navigates away from the tab.
    ///
    /// Rune attaches the `beforeunload` listener only while `confirm` is `true` and detaches it
    /// immediately when set back to `false` (or when the app quits or unmounts), so clean tabs
    /// keep full browser back/forward cache (bfcache) eligibility. Repeated calls with the same
    /// value are a no-op; multiple calls in one turn merge last-call-wins. Pair with
    /// [`App::on_quit`](crate::App::on_quit) to flush unsaved state synchronously on `pagehide`.
    /// No-op on native desktop, mobile, overlays, and headless runs.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, Tx, el};
    ///
    /// App::new(AppSpec::new("Draft", (640.0, 480.0), || false, |_, _| {
    ///     el().on_press(|dirty: &mut bool, tx: &mut Tx| {
    ///         *dirty = true;
    ///         tx.set_confirm_leave(true);
    ///     })
    /// }))
    /// .run();
    /// ```
    pub fn set_confirm_leave(&mut self, confirm: bool) {
        self.cold_mut().confirm_leave = Some(confirm);
    }

    /// Have a screen reader say `text` after this handler, without moving focus: a reply that
    /// finished, a request that arrived, an item that moved. `Polite` waits for the reader to
    /// finish what it's saying; `Assertive` interrupts it (errors and requests that block
    /// work). Calls with [`LiveRegion::Off`](crate::LiveRegion::Off) or blank text are ignored.
    ///
    /// Multiple announcements queued within the same frame or delivery cycle are retained in
    /// bounded per-politeness queues (oldest dropped per lane on overflow) and flushed with
    /// `Assertive` strictly ahead of `Polite`, so a later `Polite` update never overwrites or
    /// downgrades an undelivered `Assertive` alert. Saying the same words again says them again.
    /// With no assistive technology listening it costs only the queued string.
    #[inline]
    pub fn announce(&mut self, text: impl Into<String>, how: crate::LiveRegion) {
        if how == crate::LiveRegion::Off { return; }
        self.announce_text(text.into(), how);
    }

    /// The non-generic body of [`Tx::announce`], shared by every `text` type.
    fn announce_text(&mut self, text: String, how: crate::LiveRegion) {
        if text.trim().is_empty() { return; }
        self.cold_mut().announcements.push((text, how));
    }

    /// Open `url` in the system's default handler once this handler's frame is done: a browser
    /// for `http:` and `https:`, the mail app for `mailto:`, the dialer for `tel:`, and the
    /// messages app for `sms:`. Other schemes (`file:`, an app's
    /// own) and malformed links are refused here with the reason and nothing opens. Headless
    /// runs and tests open nothing; read the requests with `Runtime::take_url_requests`.
    /// [`Tx::open_url_then`] also says whether the open worked; failure logs strip userinfo,
    /// non-root paths, queries, fragments, and `mailto:`/`tel:`/`sms:` recipients, and
    /// [`Tx::open_url_redacted`] / [`Tx::open_url_redacted_then`] omit the URL completely.
    pub fn open_url(&mut self, url: &str) -> Result<(), crate::open_url::OpenUrlError> {
        let url = crate::open_url::check(url)?;
        self.cold_mut().open_urls.push(crate::open_url::Link { url, same_tab: false, in_app: false, redact_logs: false, opened: None });
        Ok(())
    }

    /// `open_url`, but on web the link replaces this page instead of opening a tab: the app's
    /// [`App::same_tab_router`](crate::App::same_tab_router) gets it first (a single-page app
    /// routes it with `history.pushState`), else the browser loads it with `location.assign`.
    /// On web a link without a scheme (`/notes/42`) is relative to the page. Native opens it as
    /// `open_url` does, and headless runs record it with the others. Use
    /// [`Tx::open_url_same_tab_redacted`] or [`Tx::open_url_same_tab_redacted_then`] to omit
    /// the URL completely from failure logs.
    pub fn open_url_same_tab(&mut self, url: &str) -> Result<(), crate::open_url::OpenUrlError> {
        let url = crate::open_url::check_same_tab(url)?;
        self.cold_mut().open_urls.push(crate::open_url::Link { url, same_tab: true, in_app: false, redact_logs: false, opened: None });
        Ok(())
    }

    /// On web, pushes a new browser history entry via `history.pushState` and updates
    /// [`Cx::current_url`](crate::Cx::current_url) without reloading the page or re-firing
    /// [`App::on_url_change`](crate::App::on_url_change).
    ///
    /// Accepts relative paths, queries, and fragments (`/notes/42`, `?tab=info`, `#top`) or
    /// same-origin `http:`/`https:` URLs. Malformed URLs, `mailto:`, and non-HTTP schemes are
    /// refused here with [`OpenUrlError`](crate::OpenUrlError); cross-origin targets and browser
    /// `SecurityError` rejections are caught cleanly without updating the cached URL.
    ///
    /// Headless runs resolve relative URLs against [`Runtime::current_url`](crate::Runtime::current_url),
    /// update it, and record the request for
    /// [`Runtime::take_history_requests`](crate::Runtime::take_history_requests). Clean no-op on
    /// live native windows.
    pub fn push_url(&mut self, url: &str) -> Result<(), crate::open_url::OpenUrlError> {
        let url = crate::open_url::check_history_url(url)?;
        self.cold_mut().history_urls.push(crate::open_url::HistoryRequest {
            url,
            action: crate::open_url::HistoryAction::Push,
        });
        Ok(())
    }

    /// On web, replaces the current browser history entry via `history.replaceState` and updates
    /// [`Cx::current_url`](crate::Cx::current_url) without pushing a new Back/Forward entry or
    /// re-firing [`App::on_url_change`](crate::App::on_url_change).
    ///
    /// Uses the same URL validation, cross-origin safety, headless recording, and native no-op
    /// behavior as [`Self::push_url`].
    pub fn replace_url(&mut self, url: &str) -> Result<(), crate::open_url::OpenUrlError> {
        let url = crate::open_url::check_history_url(url)?;
        self.cold_mut().history_urls.push(crate::open_url::HistoryRequest {
            url,
            action: crate::open_url::HistoryAction::Replace,
        });
        Ok(())
    }

    /// On web, steps back one entry in browser history via `history.back()`.
    /// Headless runs record calls for [`Runtime::take_history_back_requests`](crate::Runtime::take_history_back_requests); no-op on live native windows.
    pub fn history_back(&mut self) {
        let count = &mut self.cold_mut().history_backs;
        *count = count.saturating_add(1);
    }

    /// iOS and macOS: asks UIKit or AppKit to register for remote (APNs) notifications via
    /// `UIApplication` / `NSApplication` `registerForRemoteNotifications` once this handler's
    /// transaction commits.
    ///
    /// The resulting device token or error arrives asynchronously at
    /// [`App::on_remote_notification_token`](crate::App::on_remote_notification_token). On iOS,
    /// apps can also call `rune::ios::register_remote_notifications()` directly outside a
    /// transaction (for example inside `App::on_ready`). Safe no-op on other platforms and in
    /// headless runs.
    pub fn register_remote_notifications(&mut self) {
        self.cold_mut().register_remote_notifications = true;
    }

    /// Sets which edge or corner of this window stays fixed when Rune resizes it
    /// ([`App::fit_content_height`](crate::App::fit_content_height),
    /// [`Self::resize_window`], [`Self::resize_window_instant`],
    /// [`WindowHandle::resize`](crate::WindowHandle::resize)). Retained across native window
    /// recreation; last call in a turn wins. Applies before any resize queued in the same turn.
    ///
    /// ```no_run
    /// use rune::{El, ResizeAnchor, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.set_resize_anchor(ResizeAnchor::Bottom);
    /// });
    /// let _ = button;
    /// ```
    pub fn set_resize_anchor(&mut self, anchor: crate::ResizeAnchor) {
        self.cold_mut().resize_anchor = Some(anchor);
    }

    /// Updates this window's minimum and maximum content sizes in logical points while it runs
    /// (last call in a turn wins). Applies before any [`Self::resize_window`] or
    /// [`Self::resize_window_instant`] queued in the same turn, updates the OS window's resize
    /// constraints for user drags, and persists across native window recreation.
    ///
    /// Passing `None` (or non-positive / non-finite axes) for `min` removes the minimum floor;
    /// passing `None` (or a non-positive / non-finite axis) for `max` removes the maximum cap.
    /// When `min` exceeds `max` on an axis, `min` clamps to `max`. Ignored on overlays and web.
    ///
    /// ```no_run
    /// use rune::{El, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.set_window_size_limits(Some((200.0, 240.0)), None);
    ///     tx.resize_window((200.0, 240.0));
    /// });
    /// let _ = button;
    /// ```
    pub fn set_window_size_limits(&mut self, min: Option<(f32, f32)>, max: Option<(f32, f32)>) {
        self.cold_mut().window_size_limits = Some(crate::window::spec::WindowSizeLimits::new(min, max));
    }

    /// Constrains this window's content area to `ratio = Some((width, height))`, or clears the
    /// constraint with `None` (or any non-positive / non-finite ratio). Retained across native
    /// window recreation; last call in a turn wins, and applies before any
    /// [`Self::resize_window`] or [`Self::resize_window_instant`] queued in the same turn.
    ///
    /// During user edge/corner resizes, enforced on macOS (`NSWindow.contentAspectRatio`),
    /// Windows (`WM_SIZING` content-area adjustment, composing with `min_size`/`max_size`), and
    /// X11 (`WM_NORMAL_HINTS` `PAspect`); Wayland exposes no toplevel aspect-ratio protocol for
    /// user drags. During programmatic resizes ([`Self::resize_window`],
    /// [`Self::resize_window_instant`], [`WindowHandle::resize`](crate::WindowHandle::resize)),
    /// any request larger than the screen's usable area (or `max_size`) scales its content area
    /// down proportionally to preserve `ratio` without shrinking below `min_size`. Ignored on
    /// iOS, Android, web, overlays, and headless runs without a desktop.
    ///
    /// ```no_run
    /// use rune::{El, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.set_window_aspect_ratio(Some((9.0, 19.5)));
    /// });
    /// let _ = button;
    /// ```
    pub fn set_window_aspect_ratio(&mut self, ratio: Option<(f32, f32)>) {
        self.cold_mut().window_aspect_ratio = Some(crate::window::spec::sanitize_aspect_ratio(ratio));
    }

    /// Requests (`true`) or releases (`false`) display idle inhibition while this window is
    /// shown (last call in a turn wins; retained across native window recreation).
    ///
    /// See [`App::keep_awake`](crate::App::keep_awake) for platform backends; read the current
    /// requested state with [`crate::Cx::keep_awake`] or
    /// [`WindowHandle::keeps_awake`](crate::WindowHandle::keeps_awake).
    ///
    /// ```no_run
    /// use rune::{El, Tx, el};
    ///
    /// let button: El = el().on_press(|_: &mut (), tx: &mut Tx| tx.set_keep_awake(true));
    /// let _ = button;
    /// ```
    pub fn set_keep_awake(&mut self, keep_awake: bool) {
        self.cold_mut().keep_awake = Some(keep_awake);
    }
    /// Requests (`true`) or releases (`false`) system keyboard shortcut inhibition while this
    /// window is focused and visible (default `false`), overriding
    /// [`App::inhibit_shortcuts`](crate::App::inhibit_shortcuts).
    ///
    /// Observe the live platform status with
    /// [`crate::Cx::shortcuts_inhibit_status`] and read the requested toggle with
    /// [`WindowHandle::inhibits_shortcuts`](crate::WindowHandle::inhibits_shortcuts).
    pub fn set_inhibit_shortcuts(&mut self, inhibit: bool) {
        self.cold_mut().inhibit_shortcuts = Some(inhibit);
    }

    /// Updates per-screen mobile system chrome preferences (supported orientations, status bar
    /// visibility and style, home indicator auto-hide, and deferred system-gesture edges); the
    /// last call in a turn wins.
    ///
    /// Applied immediately on iOS via `UIViewController` appearance and orientation refresh hooks;
    /// tracked in [`Cx::system_chrome`](crate::Cx::system_chrome) and
    /// [`Runtime::system_chrome`](crate::Runtime::system_chrome) as a zero-overhead no-op on
    /// desktop and web.
    pub fn set_system_chrome(&mut self, chrome: crate::SystemChrome) {
        self.cold_mut().system_chrome = Some(chrome);
    }

    /// Resize this window's content to `size` points, as an onboarding window changes height
    /// per step. The edge selected by [`App::resize_anchor`](crate::App::resize_anchor)
    /// (default [`ResizeAnchor::TopLeft`](crate::ResizeAnchor::TopLeft)) stays put, and both
    /// the resulting frame size and position are clamped to the usable area of the window's
    /// screen (below the menu bar and above the Dock on macOS, inside the work area on Windows
    /// and X11) without shrinking below the window's minimum size. When an aspect ratio is
    /// active ([`App::aspect_ratio`](crate::App::aspect_ratio), [`Self::set_window_aspect_ratio`],
    /// or [`WindowHandle::set_aspect_ratio`](crate::WindowHandle::set_aspect_ratio)) and the
    /// requested frame overflows the usable area (or `max_size`), the content area scales down
    /// proportionally to fit inside the available content space at that ratio (still never below
    /// the minimum size) rather than clamping each axis independently. The frame moves
    /// on this change's spring (`Tx::motion`, else `tok::motion::DEFAULT`), so content laid
    /// out against the window's edges follows it frame by frame; `Tx::instant` or reduced
    /// motion jumps. On macOS it animates; Windows and Linux resize at once, and on Wayland
    /// the size is clamped to the current output while position stays compositor-owned.
    /// Headless runs resize the viewport on the virtual clock, so `--tree` and scripts see it;
    /// their frames keep the launch canvas size. Overlays ignore it: use `OverlayHandle::resize`.
    pub fn resize_window(&mut self, size: (f32, f32)) {
        self.frame_request(crate::window::frame::FrameRequest { size: Some(size), animate: true, ..Default::default() });
    }

    /// [`Tx::resize_window`] without the animation.
    pub fn resize_window_instant(&mut self, size: (f32, f32)) {
        self.frame_request(crate::window::frame::FrameRequest { size: Some(size), ..Default::default() });
    }

    /// Move and resize this window's content frame to `frame` (`[x, y, width, height]` in
    /// top-down logical desktop points) on this change's spring (`Tx::motion`, else
    /// `tok::motion::DEFAULT`). `Tx::instant`, `Spring::NONE`, and Reduce Motion jump.
    ///
    /// Negative `x`/`y` coordinates are valid for secondary displays left of or above the primary
    /// display; non-finite coordinates and non-finite or non-positive sizes are ignored. Size and
    /// position are clamped to the target display's usable work area without shrinking below the
    /// window's minimum size (respecting any active aspect ratio). A request issued while another
    /// frame move is in flight retargets the single four-component spring keeping its velocity,
    /// firing [`App::on_frame_landed`](crate::App::on_frame_landed) /
    /// [`WindowSpec::on_frame_landed`](crate::WindowSpec::on_frame_landed) with
    /// `superseded: true` for the replaced request and `superseded: false` once the new target
    /// lands. Multiple calls inside the same commit merge last-call-wins.
    ///
    /// - **macOS:** steps `NSWindow::setFrame:display:` each display frame on one spring.
    /// - **Windows / X11:** applies atomically (`SetWindowPos` on Windows) and notifies once
    ///   applied.
    /// - **Wayland:** position is compositor-owned; applies the clamped size, ignores origin, and
    ///   reports the applied frame.
    /// - **`--desktop` / headless:** animates all four components on the virtual clock and fires
    ///   `on_frame_landed` on the exact frame the spring settles.
    /// - **Overlays / embedded layers:** ignored.
    pub fn set_window_frame(&mut self, frame: [f32; 4]) {
        let Some([x, y, w, h]) = crate::window::frame::sanitize_frame(frame) else { return };
        self.frame_request(crate::window::frame::FrameRequest {
            origin: Some((x, y)),
            size: Some((w, h)),
            animate: true,
            ..Default::default()
        });
    }

    /// Centre the window on its screen as AppKit's `center` does: centred across, slightly
    /// above the middle. With [`Tx::resize_window`] in the same change it centres the new
    /// size, on the same spring; alone it jumps, or retargets a resize already moving.
    /// Wayland and headless runs ignore it.
    pub fn center_window(&mut self) {
        self.frame_request(crate::window::frame::FrameRequest { center: true, ..Default::default() });
    }

    /// Start an interactive OS/compositor-driven window resize from `edge` (winit's
    /// `Window::drag_resize_window`: Win32 sizing borders, X11 `_NET_WM_MOVERESIZE`, Wayland
    /// `xdg_toplevel.resize`). Call from a press or [`El::on_drag`](crate::El::on_drag)
    /// [`Phase::Down`](crate::Phase::Down) handler on a custom resize grip; for a plain resize
    /// edge or corner without custom logic, prefer
    /// [`El::window_resize`](crate::El::window_resize), which also supplies the matching resize
    /// cursor. Ignored on macOS, on the web, in overlays, and in headless runs.
    ///
    /// ```
    /// # use rune::{Cursor, Phase, ResizeEdge, el};
    /// # struct App;
    /// # let _ =
    /// el().size(12.0, 12.0).cursor(Cursor::ResizeNwse).on_drag(|_: &mut App, d, tx| {
    ///     if d.phase == Phase::Down {
    ///         tx.drag_resize_window(ResizeEdge::SouthEast);
    ///     }
    /// })
    /// # ;
    /// ```
    /// Start an interactive OS/compositor-driven window move (winit's `Window::drag_window`,
    /// or `NSPanel::drag_window` on adopted macOS panels).
    ///
    /// Inside [`App::on_window_event`](crate::App::on_window_event) (and pointer handlers
    /// running under [`PointerDispatch::Immediate`](crate::PointerDispatch::Immediate)), the
    /// drag begins synchronously during the triggering press event so Wayland press serials
    /// and AppKit `mouseDown:` drags remain valid. For static drag regions without custom
    /// hit-testing, prefer [`El::window_drag`](crate::El::window_drag). Ignored on the web
    /// and in headless runs.
    pub fn drag_window(&mut self) {
        self.cold_mut().drag_window = true;
    }

    /// Overrides this window's OS cursor shape programmatically (`Some(cursor)`), or clears
    /// the override (`None`) to resume normal [`El::cursor`](crate::El::cursor) resolution.
    ///
    /// Routed through Rune's per-window cursor tracker so subsequent frames keep the
    /// requested cursor (including macOS custom image cursors and Windows custom bitmaps)
    /// until cleared with `set_cursor(None)` or until the pointer leaves the window. When
    /// called multiple times in one turn, the last call wins.
    pub fn set_cursor(&mut self, cursor: Option<crate::Cursor>) {
        self.cold_mut().cursor_override = Some(cursor);
    }

    pub fn drag_resize_window(&mut self, edge: crate::ResizeEdge) {
        self.frame_request(crate::window::frame::FrameRequest { resize_drag: Some(edge), ..Default::default() });
    }

    fn frame_request(&mut self, request: crate::window::frame::FrameRequest) {
        let cold = self.cold_mut();
        cold.window_frame = Some(cold.window_frame.unwrap_or_default().merge(request));
    }

    /// Whether an assistive client (a screen reader, Voice Access, an automation tool) is
    /// reading this window's accessibility tree: the tree is built only then. Work done only for
    /// one, such as deciding what [`Tx::announce`] says, can wait for it and cost nothing without.
    /// In a browser it's always true: a page can't tell whether a screen reader reads it, and
    /// its mirror and live regions are always there. For OS screen-reader-only checks, use
    /// [`Self::system_screen_reader`].
    pub fn assistive_technology(&self) -> bool {
        self.assistive
    }

    /// Cached OS screen-reader state (VoiceOver on macOS, `SPI_GETSCREENREADER` on Windows,
    /// AT-SPI `ScreenReaderEnabled` on Linux, `isTouchExplorationEnabled` on Android). Unlike
    /// [`Self::assistive_technology`], Switch Control, `AXEnhancedUserInterface` /
    /// `AXManualAccessibility`-only tools, `wasm32`, iOS, and `Tx::default()` return `false`. Use
    /// `Runtime::set_system_screen_reader` in headless tests, and see
    /// [`Cx::system_screen_reader`](crate::Cx::system_screen_reader) for the view signal.
    #[inline]
    pub fn system_screen_reader(&self) -> bool {
        self.system_screen_reader
    }

    /// Whether the window is on screen as this handler or poll runs: false while it's hidden,
    /// minimised, covered whole by other windows where the system says so, or (in a browser) its
    /// tab is hidden. A window that isn't visible draws no frames; each change wakes `poll` once,
    /// so a poll can pause and resume work no one sees (as [`App::on_visibility`] hears it).
    ///
    /// [`App::on_visibility`]: crate::App::on_visibility
    pub fn window_visible(&self) -> bool {
        !self.window_hidden
    }

    /// The key of the window this handler or hook is running in: the key passed to
    /// [`SharedWindowSpec::new`](crate::SharedWindowSpec::new) or
    /// [`WindowSpec::new`](crate::WindowSpec::new), [`App::window_key`](crate::App::window_key)
    /// (defaulting to `"main"` for [`App::run`](crate::App::run), matching
    /// [`Cx::window_key`](crate::Cx::window_key) and
    /// [`WindowHandle::key`](crate::WindowHandle::key)), or the `canvas_id` of a shared
    /// [`WebIsland`](crate::WebIsland).
    ///
    /// Returns `None` for native overlays, standalone headless [`Runtime`](crate::Runtime)s
    /// unless set with [`Runtime::set_window_key`](crate::Runtime::set_window_key), and a
    /// standalone [`Tx::default`].
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// # fn view(_: &Option<String>, _: &mut Cx<Option<String>>) -> El { el() }
    /// let mut rt = Runtime::new(None, view, (200.0, 100.0), Env::default());
    /// rt.set_window_key(Some("inspector"));
    /// rt.update(|seen, tx| *seen = tx.window_key().map(str::to_owned));
    /// assert_eq!(rt.state.as_deref(), Some("inspector"));
    /// ```
    #[inline]
    pub fn window_key(&self) -> Option<&str> {
        self.window_key.as_deref()
    }

    /// Whether the host window is currently maximized (zoomed on macOS), as confirmed by the
    /// window system: the same state [`Cx::is_maximized`](crate::Cx::is_maximized) reports to
    /// views, for state code such as [`App::on_close`](crate::App::on_close),
    /// [`App::on_quit_request`](crate::App::on_quit_request), `poll`, and `Tx` handlers.
    ///
    /// [`Tx::toggle_maximized`] never flips this optimistically before the OS confirms the
    /// change. Returns `false` in headless runs unless set with
    /// [`Runtime::set_maximized`](crate::Runtime::set_maximized), and for overlays, adopted
    /// macOS panels, web, and a standalone [`Tx::default`].
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// # fn view(_: &bool, _: &mut Cx<bool>) -> El { el() }
    /// let mut rt = Runtime::new(false, view, (200.0, 100.0), Env::default());
    /// rt.set_maximized(true);
    /// rt.update(|saved, tx| *saved = tx.window_maximized());
    /// assert!(rt.state);
    /// ```
    pub fn window_maximized(&self) -> bool {
        self.window_maximized
    }

    /// Sets this window's programmatic pointer grab and cursor visibility mode
    /// ([`PointerMode`](crate::PointerMode)).
    ///
    /// Callable from `AppSpec::poll`, element handlers, or `Runtime::update`. Calling this with
    /// the same mode every frame is a no-op (no allocation, no view rebuild, and no OS call). When
    /// called multiple times in one turn, the last call wins.
    ///
    /// - **Focus:** Rune releases any active grab and cursor hide when the window loses focus and
    ///   automatically re-acquires the requested mode when focus returns.
    /// - **Escape:** unlike declarative [`El::pointer_lock`](crate::El::pointer_lock), programmatic
    ///   pointer mode does not consume Escape; key handlers still receive it so app code decides
    ///   when to release.
    /// - **Fallbacks & platforms:** on platforms where `PointerGrab::Locked` is unsupported (such
    ///   as X11), Rune falls back to `PointerGrab::Confined`. On macOS, `PointerGrab::Confined` is
    ///   unsupported and reports `PointerGrab::None`. On web (where browsers require a user gesture
    ///   for pointer lock), iOS, Android, native overlays, and headless `Runtime`s, this is a
    ///   no-op and [`Self::pointer_mode`] / [`crate::Cx::pointer_mode`] stay
    ///   [`PointerMode::FREE`](crate::PointerMode::FREE).
    ///
    /// Read the platform-applied mode back with [`Self::pointer_mode`] or
    /// [`crate::Cx::pointer_mode`].
    ///
    /// ```
    /// # use rune::{PointerMode, Tx};
    /// let mut tx = Tx::default();
    /// tx.set_pointer_mode(PointerMode::locked());
    /// assert_eq!(tx.pointer_mode(), PointerMode::FREE);
    /// ```
    pub fn set_pointer_mode(&mut self, mode: crate::PointerMode) {
        self.pointer_mode_set = Some(mode);
    }

    /// The programmatic pointer mode currently applied by the host window
    /// ([`PointerMode`](crate::PointerMode)), matching
    /// [`crate::Cx::pointer_mode`](crate::Cx::pointer_mode).
    ///
    /// Reports what the platform actually granted (for example `PointerGrab::Confined` when
    /// `PointerGrab::Locked` fell back on X11), and `PointerMode::FREE` while the window is
    /// unfocused, unsupported (web, iOS, Android, native overlays), in a headless `Runtime`, or on
    /// a standalone `Tx::default()`.
    #[inline]
    pub fn pointer_mode(&self) -> crate::PointerMode {
        self.pointer_mode
    }

    /// Drains the summed raw relative mouse motion `[dx, dy]` in logical points accumulated while
    /// programmatic pointer mode was grabbed or hidden, resetting the accumulator to `[0.0, 0.0]`.
    ///
    /// Returns `[0.0, 0.0]` when no raw motion arrived or when programmatic pointer mode is free.
    #[inline]
    pub fn take_raw_pointer_motion(&mut self) -> [f32; 2] {
        self.raw_pointer.as_ref().map_or([0.0, 0.0], |raw| raw.borrow_mut().take_motion())
    }

    /// Drains all mouse button press and release events recorded while programmatic pointer mode
    /// was grabbed or hidden, in arrival order.
    ///
    /// Every button change is recorded regardless of what element is under the pointer (including a
    /// second button pressed during a drag). Under `PointerGrab::Locked`, button events are
    /// diverted from elements; under `PointerGrab::Confined` or cursor-hidden-only mode, normal
    /// element hit-testing and handlers continue alongside this stream.
    #[inline]
    pub fn take_raw_pointer_buttons(&mut self) -> Vec<crate::PointerButtonEvent> {
        self.raw_pointer.as_ref().map_or_else(Vec::new, |raw| raw.borrow_mut().take_buttons())
    }

    /// Opens a secondary native window sharing this window's app state `S`, with its own
    /// view function, retained tree, focus, clocks, and accessibility tree.
    ///
    /// The window starts at the end of the turn. Mutating `S` in either window automatically
    /// marks the other dirty and wakes it for the next frame. Closing the secondary window drops
    /// only that window without dropping `S` or closing the primary window, so the same key can
    /// be opened again later. Its key must differ from every currently open window's key.
    ///
    /// On `wasm32`, opens a same-origin popup via `window.open` (`on_open_failed` if blocked).
    pub fn open_shared_window<W: SharedWindowOpen>(&mut self, spec: W) -> W::Handle {
        let (handle, request) = spec.into_shared_window_open();
        if let Some(request) = request {
            self.cold_mut().shared_windows.push(request);
        }
        handle
    }
}
