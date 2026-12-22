//! Window chrome, backdrop, renderer, titlebar, accent and window-manager state accessors on [`Cx`].
use super::*;

/// Which axes of [`Cx::window_size`](crate::Cx::window_size) a view build observed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WindowSizeRead {
    pub width: bool,
    #[doc(hidden)] pub height: bool,
}

impl WindowSizeRead {
    #[doc(hidden)] pub const NONE: Self = Self { width: false, height: false };
    pub const WIDTH: Self = Self { width: true, height: false };
    #[doc(hidden)] pub const HEIGHT: Self = Self { width: false, height: true };
    pub const BOTH: Self = Self { width: true, height: true };

    #[inline]
    #[doc(hidden)] pub const fn both(self) -> bool { self.width && self.height }

    #[inline]
    #[doc(hidden)] pub const fn merge(self, other: Self) -> Self {
        Self { width: self.width || other.width, height: self.height || other.height }
    }

    #[inline]
    #[doc(hidden)] pub fn moved(self, was: (f32, f32), now: (f32, f32)) -> bool {
        (self.width && was.0 != now.0) || (self.height && was.1 != now.1)
    }
}

impl CxCore {
    #[inline]
    #[doc(hidden)] pub fn note_window_read(&self, read: WindowSizeRead) {
        self.window_size_read.set(self.window_size_read.get().merge(read));
    }

    #[doc(hidden)] pub fn window_size(&self) -> (f32, f32) {
        self.note_window_read(WindowSizeRead::BOTH);
        crate::memo::read_window_size(self.window_size);
        self.window_size
    }

    #[doc(hidden)] pub fn window_width(&self) -> f32 {
        self.note_window_read(WindowSizeRead::WIDTH);
        crate::memo::read_window_width(self.window_size.0);
        self.window_size.0
    }

    #[doc(hidden)] pub fn window_height(&self) -> f32 {
        self.note_window_read(WindowSizeRead::HEIGHT);
        crate::memo::read_window_height(self.window_size.1);
        self.window_size.1
    }

    #[inline(never)]
    #[doc(hidden)] pub fn popup_menu_fallback_open(&self) -> bool {
        let open = self.popup_fallback_open.get();
        crate::memo::read_popup_open(&self.popup_fallback_open, open);
        open
    }

    #[doc(hidden)] pub fn system_chrome(&self) -> crate::SystemChrome {
        let value = self.system_chrome.get();
        crate::memo::read_system_chrome(&self.system_chrome, value);
        value
    }

    #[inline]
    #[doc(hidden)] pub fn gpu_adapter_info(&self) -> Option<&rune_core::AdapterInfo> {
        self.gpu_adapter_info.as_deref()
    }

    #[inline]
    #[doc(hidden)] pub fn current_url(&self) -> Option<&str> {
        crate::memo::read_current_url(&self.current_url_gen, self.current_url_gen.get());
        self.current_url.as_deref()
    }

    #[inline]
    #[doc(hidden)] pub fn blur_allowed(&self) -> bool {
        let value = self.blur_allowed.get();
        self.blur_allowed_read.set(true);
        crate::memo::read_blur_allowed(&self.blur_allowed, value);
        value
    }
}

impl<S> Cx<S> {
    /// The key of the window this view is building for: the key passed to
    /// [`SharedWindowSpec::new`](crate::SharedWindowSpec::new) or
    /// [`WindowSpec::new`](crate::WindowSpec::new), [`App::window_key`](crate::App::window_key)
    /// (defaulting to `"main"` for [`App::run`](crate::App::run), matching
    /// [`WindowHandle::key`](crate::WindowHandle::key) and
    /// [`FrameEncoded::window`](crate::FrameEncoded::window)), or the `canvas_id` of a shared
    /// [`WebIsland`](crate::WebIsland).
    ///
    /// Returns `None` for native overlays, staged playground subviews, and standalone headless
    /// [`Runtime`](crate::Runtime)s unless set with
    /// [`Runtime::set_window_key`](crate::Runtime::set_window_key). Handlers and window hooks
    /// (`on_key`, `on_close_request`, `poll`, etc.) read the same key from
    /// [`Tx::window_key`](crate::Tx::window_key).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().key(cx.window_key().unwrap_or("unbound")).w(100.0).h(20.0)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_window_key(Some("panel-2"));
    /// rt.frame(0.0);
    /// assert!(rt.find("panel-2").is_some());
    /// ```
    #[inline(always)]
    pub fn window_key(&self) -> Option<&str> { self.core.window_key() }
    /// The browser page's current URL (`window.location.href`) on web, seeded at startup before
    /// the first frame (for deep links) and kept synchronized across `popstate`, `hashchange`,
    /// [`Tx::push_url`](crate::Tx::push_url), and [`Tx::replace_url`](crate::Tx::replace_url).
    ///
    /// Returns `None` on native platforms and in standalone headless
    /// [`Runtime`](crate::Runtime)s until set via
    /// [`Runtime::set_current_url`](crate::Runtime::set_current_url),
    /// [`Runtime::notify_url_change`](crate::Runtime::notify_url_change), or
    /// [`Tx::push_url`](crate::Tx::push_url) / [`Tx::replace_url`](crate::Tx::replace_url).
    /// Views and memos that read this rebuild automatically whenever the current URL changes,
    /// while memos that do not stay cached.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let key = if cx.current_url() == Some("https://example.com/notes/42") { "note-42" } else { "other" };
    ///     el().key(key).w(100.0).h(20.0)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_current_url(Some("https://example.com/notes/42"));
    /// rt.frame(0.0);
    /// assert!(rt.find("note-42").is_some());
    /// ```
    #[inline(always)]
    pub fn current_url(&self) -> Option<&str> { self.core.current_url() }
    /// The window's content size in view points `(width, height)` that this commit lays out into
    /// (the headless viewport in headless runs, the stage size in an open playground, or the
    /// browser layout viewport in `App::web_document`, divided by [`Self::zoom`]).
    ///
    /// Available on the very first pass, so responsive layouts render correctly on pass 1 without
    /// an `El::on_layout` round trip or headless `--settle`. Views and `memo` closures that read
    /// this rebuild automatically when either axis resizes, while views and memos that do not keep
    /// fast resize relayout and cache reuse.
    ///
    /// When a view only branches on one axis (such as collapsing a side pane below a width
    /// threshold), prefer [`Self::window_width`] or [`Self::window_height`] instead of
    /// `cx.window_size().0` / `.1` so resizes along the unread axis stay on fast relayout without
    /// rerunning the view.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let (w, h) = cx.window_size();
    ///     col().child(el().key(if w < 600.0 && h < 900.0 { "compact" } else { "full" }).w(100.0).h(20.0))
    /// }
    /// let mut rt = Runtime::new((), view, (800.0, 870.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("full")));
    /// rt.set_viewport((400.0, 870.0), 1.0);
    /// rt.frame(1.0 / 60.0);
    /// assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("compact")));
    /// ```
    #[inline(always)]
    pub fn window_size(&self) -> (f32, f32) { self.core.window_size() }
    /// The width component of [`Self::window_size`] in view points.
    ///
    /// Prefer this over `cx.window_size().0` whenever the view or `memo` closure only depends on
    /// width (responsive breakpoints, column counts, collapsing side panes): pure height changes
    /// (dragging the window's bottom edge, vertical split resizes, mobile browser toolbar motion)
    /// stay on fast relayout without rerunning the view, while width changes still rebuild
    /// immediately.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let w = cx.window_width();
    ///     col().child(el().key(if w < 600.0 { "narrow" } else { "wide" }).w(100.0).h(20.0))
    /// }
    /// let mut rt = Runtime::new((), view, (800.0, 870.0), Env::default());
    /// rt.frame(0.0);
    /// let rebuilds = rt.stats.rebuilds;
    /// rt.set_viewport((800.0, 640.0), 1.0);
    /// rt.frame(1.0 / 60.0);
    /// assert_eq!(rt.stats.rebuilds, rebuilds);
    /// rt.set_viewport((400.0, 640.0), 1.0);
    /// rt.frame(1.0 / 60.0);
    /// assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("narrow")));
    /// ```
    #[inline(always)]
    pub fn window_width(&self) -> f32 { self.core.window_width() }
    /// The height component of [`Self::window_size`] in view points.
    ///
    /// Prefer this over `cx.window_size().1` whenever the view or `memo` closure only depends on
    /// height: pure width changes stay on fast relayout without rerunning the view, while height
    /// changes still rebuild immediately.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let h = cx.window_height();
    ///     col().child(el().key(if h < 600.0 { "short" } else { "tall" }).w(100.0).h(20.0))
    /// }
    /// let mut rt = Runtime::new((), view, (800.0, 870.0), Env::default());
    /// rt.frame(0.0);
    /// let rebuilds = rt.stats.rebuilds;
    /// rt.set_viewport((640.0, 870.0), 1.0);
    /// rt.frame(1.0 / 60.0);
    /// assert_eq!(rt.stats.rebuilds, rebuilds);
    /// rt.set_viewport((640.0, 500.0), 1.0);
    /// rt.frame(1.0 / 60.0);
    /// assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("short")));
    /// ```
    #[inline(always)]
    pub fn window_height(&self) -> f32 { self.core.window_height() }
    /// The currently visible, unoccluded viewport rectangle `[x, y, width, height]` in view
    /// points (same coordinate space as [`Self::window_size`], divided by [`Self::zoom`]).
    ///
    /// - **Desktop, headless defaults, and closed keyboards**: `[0.0, 0.0, w, h]` matching
    ///   [`Self::window_size`].
    /// - **Overlay keyboards on Android, iOS, and Web** (mobile Safari, Chrome Android
    ///   `resizes-visual`): tracks the unoccluded region inside [`Self::window_size`], including
    ///   any vertical `visualViewport.offsetTop` pan on Web and preserving keyboard overlap under
    ///   accessibility pinch-zoom while ignoring pure pinch-zoom.
    /// - **Layout-resizing mobile browsers** (Firefox Android, Chrome Android
    ///   `interactive-widget=resizes-content`): `[0.0, 0.0, w, h]` matching the already-shrunken
    ///   [`Self::window_size`]. Pair with [`Self::unoccluded_viewport_size`] for the stable
    ///   pre-keyboard height and [`Self::keyboard_resizes_viewport`] to detect resize mode.
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when the visible rect changes, while unrelated memos stay cached.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let [x, y, w, h] = cx.visible_viewport();
    ///     col().child(el().key(if [x, y, w, h] == [0.0, 0.0, 390.0, 544.0] { "ok" } else { "bad" }).size(10.0, 10.0))
    /// }
    /// let mut rt = Runtime::new((), view, (390.0, 844.0), Env::default());
    /// rt.set_keyboard_inset(300.0);
    /// rt.frame(0.0);
    /// assert!(rt.find("ok").is_some());
    /// ```
    #[inline(always)]
    pub fn visible_viewport(&self) -> [f32; 4] { self.core.visible_viewport() }
    /// Settled target of [`Self::keyboard_inset`] in logical points while a software-keyboard
    /// show or hide animation is in flight (equal to [`Self::keyboard_inset`] at rest). Views can
    /// read this to lay out against the keyboard's end state while padding with the animated
    /// [`Self::keyboard_inset`]. Marks keyboard-inset observation for this commit just like
    /// [`Self::keyboard_inset`] (override automatic web canvas shifting with
    /// [`Self::keyboard_shift`]).
    #[inline(always)]
    pub fn keyboard_inset_target(&self) -> f32 { self.core.keyboard_inset_target() }
    /// Sets how the mobile web shell handles automatic whole-canvas shifting when a software
    /// keyboard overlays the visual viewport (`resizes-visual`) for this commit.
    ///
    /// Defaults to [`crate::KeyboardShift::Auto`]: automatic shifting stays enabled unless this
    /// commit reads [`Self::keyboard_inset`], [`Self::keyboard_inset_target`], or
    /// [`Self::visible_viewport`] (including inside a reused `memo` or mounted
    /// `RetainedRegion`). Pass [`crate::KeyboardShift::Enabled`] to keep automatic shifting active
    /// while inspecting those metrics, or [`crate::KeyboardShift::Disabled`] to suppress it (and
    /// keep iOS Safari scroll-drift realignment active) without reading them. Set it on every
    /// commit that wants a non-default policy; omitting it returns to `Auto`. When called more
    /// than once in a commit, the last call wins (including an explicit `Auto` overriding an
    /// earlier `Enabled` or `Disabled`), and calls inside a `memo` or `region` replay in call
    /// order on cache hits. Ignored on native platforms, embedded/page canvases, and
    /// `resizes-content` browsers.
    #[inline(always)]
    pub fn keyboard_shift(&mut self, policy: crate::KeyboardShift) {
        self.core.keyboard_shift(policy);
    }
    /// The stable pre-keyboard layout viewport size `(width, height)` in view points (matching
    /// [`Self::window_size`], divided by [`Self::zoom`]).
    ///
    /// Equals [`Self::window_size`] on desktop, headless defaults, and overlay-keyboard hosts
    /// (Android `adjustNothing`, iOS, mobile Safari, Chrome Android `resizes-visual`). On mobile
    /// web browsers that shrink `window.innerHeight` when the software keyboard opens (such as
    /// Firefox Android or Chrome Android `interactive-widget=resizes-content`), this retains the
    /// pre-keyboard layout viewport size so responsive height breakpoints do not flip while
    /// typing. Resets cleanly on orientation / width changes, keyboard dismiss, and desktop
    /// window resizes.
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild only when the
    /// stable size itself changes.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let (w, h) = cx.unoccluded_viewport_size();
    ///     el().key(if h >= 700.0 { "tall" } else { "short" }).size(w, 10.0)
    /// }
    /// let mut rt = Runtime::new((), view, (390.0, 460.0), Env::default());
    /// rt.set_unoccluded_viewport_size(Some((390.0, 844.0)));
    /// rt.set_keyboard_resizes_viewport(true);
    /// rt.frame(0.0);
    /// assert!(rt.find("tall").is_some());
    /// ```
    #[inline(always)]
    pub fn unoccluded_viewport_size(&self) -> (f32, f32) { self.core.unoccluded_viewport_size() }
    /// Whether the host currently shrank the root layout viewport ([`Self::window_size`]) to make
    /// room for the software keyboard rather than overlaying it.
    ///
    /// Returns `true` while a layout-resizing mobile browser (Firefox Android or Chrome Android
    /// under `interactive-widget=resizes-content`) has shrunk `window.innerHeight` for the
    /// keyboard, or when set via
    /// [`Runtime::set_keyboard_resizes_viewport`](crate::Runtime::set_keyboard_resizes_viewport).
    /// In that mode [`Self::keyboard_inset`] stays `0.0` so existing views and bottom sheets never
    /// double-pad, while [`Self::unoccluded_viewport_size`] preserves the pre-keyboard size.
    /// Returns `false` on desktop, when the keyboard is closed, and on overlay hosts (iOS,
    /// Android `adjustNothing`, mobile Safari, Chrome Android `resizes-visual`).
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when it changes.
    #[inline(always)]
    pub fn keyboard_resizes_viewport(&self) -> bool { self.core.keyboard_resizes_viewport() }
    /// Points from the window's leading edge to the trailing edge of the macOS traffic lights
    /// drawn over the content, for a top bar's leading inset: 0 when nothing is drawn there (full
    /// screen, a titled window whose content starts below its titlebar, other platforms). On
    /// macOS it drops to 0 as soon as entering full screen begins
    /// (`NSWindowWillEnterFullScreenNotification`), and stays 0 while exiting until AppKit
    /// clears full screen and reattaches the traffic lights to the window. The view re-runs when
    /// it changes. Headless runs report [`Chrome::titlebar_inset`](crate::Chrome::titlebar_inset).
    /// A `memo` closure that reads it needs it in its version.
    #[inline(always)]
    pub fn titlebar_inset(&self) -> f32 { self.core.titlebar_inset() }
    /// What the window's own controls take of a titlebar the app draws (`App::titlebar`):
    /// the macOS traffic lights at the leading edge, the Windows caption buttons at the
    /// trailing edge, the band's height, and the revealed macOS full-screen menu bar and
    /// titlebar height at the top ([`Self::full_screen_top_inset`]). Zero where the native frame
    /// stays. Keep the titlebar's own controls clear of both ends. Headless runs report what
    /// this platform's window would (with `top: 0.0` unless set via
    /// [`Runtime::set_full_screen_top_inset`](crate::Runtime::set_full_screen_top_inset) or
    /// [`Runtime::set_chrome_insets`](crate::Runtime::set_chrome_insets)).
    #[inline(always)]
    pub fn chrome_insets(&self) -> crate::ChromeInsets { self.core.chrome_insets() }
    /// Height in view points (divided by [`Self::zoom`]) that the revealed macOS full-screen
    /// menu bar and titlebar currently cover at the top of the window's content.
    ///
    /// Matches `cx.chrome_insets().top`. Reports `0.0` while the menu bar is hidden, outside
    /// full screen, on non-macOS platforms, in overlays, adopted panels, staged playground
    /// subviews, and headless runs unless set via
    /// [`Runtime::set_full_screen_top_inset`](crate::Runtime::set_full_screen_top_inset) or
    /// [`Runtime::set_chrome_insets`](crate::Runtime::set_chrome_insets).
    ///
    /// The view and any `memo` closures rebuild automatically when this changes.
    #[inline(always)]
    pub fn full_screen_top_inset(&self) -> f32 { self.core.full_screen_top_inset() }
    /// Confirmed decoration mode reported by the window manager or compositor.
    ///
    /// - **Linux Wayland**: read directly from `xdg-decoration` / `xdg_toplevel` configure state
    ///   (`Unknown` before the initial configure, `Server` or `Client` afterwards; never inferred
    ///   from capabilities). Layer-shell overlays are not toplevels and stay `Unknown`.
    /// - **Linux X11**: read from `_NET_FRAME_EXTENTS` (any non-zero extent ->
    ///   [`DecorationMode::Server`](crate::DecorationMode::Server), all zeroes ->
    ///   [`DecorationMode::Client`](crate::DecorationMode::Client)), preserving the
    ///   non-fullscreen mode during full screen and across the asynchronous frame-restore
    ///   transition after leaving full screen. When absent, reports
    ///   [`DecorationMode::Client`](crate::DecorationMode::Client) only if the app requested no
    ///   native frame (`WindowOptions::default().borderless(true)`), an EWMH WM is managing the
    ///   window, and the WM did not reparent it into a frame (Mutter omits `_NET_FRAME_EXTENTS`
    ///   on frameless windows); otherwise
    ///   [`DecorationMode::Unknown`](crate::DecorationMode::Unknown). Never infers `Server` from
    ///   `is_decorated()` or missing actions.
    /// - **macOS, Windows, web, overlays, adopted macOS panels, staged playground subviews, and
    ///   headless runs**: [`DecorationMode::Unknown`](crate::DecorationMode::Unknown) unless set
    ///   in headless runs with [`Runtime::set_window_manager_state`].
    ///
    /// Views that read this accessor (and their `memo` closures) rebuild automatically when it
    /// changes.
    ///
    /// ```
    /// # use rune::{Cx, DecorationMode, El, text};
    /// fn header(_: &(), cx: &mut Cx<()>) -> El {
    ///     text(match cx.decoration_mode() {
    ///         DecorationMode::Client => "CSD",
    ///         DecorationMode::Server => "SSD",
    ///         _ => "Unknown",
    ///     })
    /// }
    /// ```
    #[inline(always)]
    pub fn decoration_mode(&self) -> crate::DecorationMode { self.core.decoration_mode() }
    /// Confirmed per-edge tiled state reported by the window manager or compositor.
    ///
    /// Returns `None` when unknown and `Some(TiledEdges::NONE)` when known untiled.
    ///
    /// - **Linux Wayland**: reports the exact `xdg_toplevel` `TILED_*` states sent by the
    ///   compositor when `xdg_toplevel.version() >= 2` (a desktop extension that half-tiles via
    ///   vertical maximize without horizontal constraints reports only top and bottom), and `None`
    ///   before initial configure, on v1 compositors, or for layer-shell overlays.
    /// - **Linux X11**: read from `_GTK_EDGE_CONSTRAINTS` (preferring the reparented parent frame
    ///   for server-decorated windows under Mutter; bits 0=top, 2=right, 4=bottom, 6=left), with
    ///   maximized windows reporting `Some(TiledEdges::ALL)` (matching GTK4 and Wayland) and
    ///   `_NET_WM_STATE_MAXIMIZED_VERT`/`HORZ` half-tiles refined against `_NET_WORKAREA`. Returns
    ///   `Some(TiledEdges::NONE)` when absent while advertised in `_NET_SUPPORTED`, and `None`
    ///   otherwise.
    /// - **macOS, Windows, web, overlays, adopted macOS panels, staged playground subviews, and
    ///   headless runs**: `None` unless set in headless runs with
    ///   [`Runtime::set_window_manager_state`].
    ///
    /// Views that read this accessor (and their `memo` closures) rebuild automatically when it
    /// changes.
    ///
    /// ```
    /// # use rune::{Cx, El, el};
    /// fn frame(_: &(), cx: &mut Cx<()>) -> El {
    ///     let tiled = cx.tiled_edges().is_some_and(|e| e.any());
    ///     el().radius(if tiled { 0.0 } else { 10.0 })
    /// }
    /// ```
    #[inline(always)]
    pub fn tiled_edges(&self) -> Option<crate::TiledEdges> { self.core.tiled_edges() }
    /// Window actions the window manager allows for this window, with `None` for any action the
    /// platform or window manager did not report.
    ///
    /// - **Linux Wayland**: `window_menu`, `minimize`, and `fullscreen` from
    ///   `xdg_toplevel::wm_capabilities` when `xdg_toplevel.version() >= 5` (`None` below v5 or
    ///   before initial configure); `maximize` combines `wm_capabilities` with window resizability
    ///   (reporting `Some(false)` for non-resizable windows, matching GTK4, while `fullscreen`
    ///   remains `Some(true)` where the compositor allows it); `close` reports `Some(true)` once
    ///   configured when the close button is enabled (matching GTK4's `deletable` property). All
    ///   `None` before initial configure or for layer-shell overlays.
    /// - **Linux X11**: `minimize`, `maximize` (`_NET_WM_ACTION_MAXIMIZE_HORZ` and
    ///   `_NET_WM_ACTION_MAXIMIZE_VERT`, including `Some(false)` in full screen or on non-resizable
    ///   windows when Mutter omits them), `fullscreen`, and `close` from per-window
    ///   `_NET_WM_ALLOWED_ACTIONS`; `window_menu` from `_GTK_SHOW_WINDOW_MENU` in root
    ///   `_NET_SUPPORTED`.
    /// - **macOS, Windows, web, overlays, adopted macOS panels, staged playground subviews, and
    ///   headless runs**: all `None` unless set in headless runs with
    ///   [`Runtime::set_window_manager_state`].
    ///
    /// Views that read this accessor (and their `memo` closures) rebuild automatically when it
    /// changes.
    ///
    /// ```
    /// # use rune::{Cx, El, text};
    /// fn buttons(_: &(), cx: &mut Cx<()>) -> El {
    ///     let can_max = cx.window_actions().maximize != Some(false);
    ///     text(if can_max { "Maximize" } else { "No maximize" })
    /// }
    /// ```
    #[inline(always)]
    pub fn window_actions(&self) -> crate::WindowActions { self.core.window_actions() }
    /// Whether the host window is currently maximized (zoomed on macOS), as confirmed by the
    /// window system. The view and any `memo` closures rebuild automatically when this changes;
    /// `Tx::toggle_maximized` never flips it optimistically before the OS confirms the change.
    /// Returns `false` in headless runs unless set with [`Runtime::set_maximized`], and for
    /// overlays, adopted macOS panels, and staged playground subviews. State code (`on_close`,
    /// `on_quit_request`, `poll`, handlers) reads the same state with
    /// [`Tx::window_maximized`](crate::Tx::window_maximized).
    ///
    /// ```
    /// # use rune::{Cx, El, text};
    /// fn titlebar(_: &(), cx: &mut Cx<()>) -> El {
    ///     text(if cx.is_maximized() { "Restore" } else { "Maximize" })
    /// }
    /// ```
    #[inline(always)]
    pub fn is_maximized(&self) -> bool { self.core.is_maximized() }
    /// Whether the host window is currently in full screen (a native full-screen Space on
    /// macOS, borderless full screen over its display on Windows and Linux).
    ///
    /// When the value changes by platform:
    /// - **macOS**: flips at the start of the native Space transition on AppKit's
    ///   `NSWindowWillEnterFullScreenNotification` and
    ///   `NSWindowWillExitFullScreenNotification` (matching Chrome's full-screen state), and
    ///   reconciles on `NSWindowDidEnterFullScreenNotification`,
    ///   `NSWindowDidExitFullScreenNotification`, or a failed transition.
    /// - **Windows and Linux**: updates when the window system confirms the borderless
    ///   full-screen state (on create, resize, scale change, or focus).
    /// - **Web**: updates strictly from the browser's `fullscreenchange` event (never
    ///   optimistically on request).
    /// - **Overlays, adopted macOS panels, and staged playground subviews**: always `false`.
    /// - **Headless runs**: `false` unless set with [`Runtime::set_full_screen`].
    ///
    /// The view and any `memo` closures rebuild automatically when this changes, including
    /// when the user enters or leaves full screen via the green button, Esc, keyboard
    /// shortcuts, the window manager, or [`Tx::set_full_screen`] / [`Tx::toggle_full_screen`].
    ///
    /// ```
    /// # use rune::{Cx, El, Tx, row, text};
    /// fn titlebar(_: &(), cx: &mut Cx<()>) -> El {
    ///     let full = cx.is_full_screen();
    ///     row()
    ///         .pl(cx.titlebar_inset())
    ///         .child(text(if full { "Exit full screen" } else { "Full screen" }))
    ///         .on_press(move |_: &mut (), tx: &mut Tx| tx.set_full_screen(!full))
    /// }
    /// ```
    #[inline(always)]
    pub fn is_full_screen(&self) -> bool { self.core.is_full_screen() }
    /// Whether the operating system currently displays a native application or window menu bar for
    /// this window.
    ///
    /// - **macOS**: `true` for desktop windows (the process-wide screen-top `NSMenu` bar).
    /// - **Windows**: `true` for standard OS-decorated windows where the Win32 menu bar is
    ///   attached; `false` for custom-titlebar (`App::titlebar`) and borderless windows.
    /// - **Linux (with the `dbus` feature)**: `true` only while a non-empty menu bar is exported
    ///   over `com.canonical.dbusmenu` to the window's compositor/WM and
    ///   `com.canonical.AppMenu.Registrar` is owned on the session bus (for example KDE Plasma
    ///   with a Global Menu panel applet); flips dynamically when the panel applet is added or
    ///   removed, and stays `false` on desktops without a global menu host (such as GNOME or
    ///   Sway).
    /// - **Web, Android, iOS, Linux without `dbus`, overlays, and staged playground subviews**: `false`.
    /// - **Headless runs**: `false` unless set with
    ///   [`Runtime::set_has_native_menubar`](crate::Runtime::set_has_native_menubar).
    ///
    /// Use `!cx.has_native_menubar()` (or `rune_kit::native_menu_bar`) to render an in-window
    /// fallback `Menubar` from the same [`MenuItem`](crate::MenuItem) tree installed via
    /// [`App::menu_item`](crate::App::menu_item) / [`AppHandle::set_menu`](crate::AppHandle::set_menu).
    /// Views and `memo` closures rebuild automatically when this changes.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().key(if cx.has_native_menubar() { "native" } else { "in-window" }).size(80.0, 24.0)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.find("in-window").is_some());
    /// ```
    #[inline(always)]
    pub fn has_native_menubar(&self) -> bool { self.core.has_native_menubar() }
    /// The opt-in title for the leftmost application menu (slot 0, ahead of `File` and `Edit`) on
    /// non-macOS/iOS platforms, set via [`App::app_menu_title`](crate::App::app_menu_title),
    /// [`AppHandle::set_app_menu_title`](crate::AppHandle::set_app_menu_title), or
    /// [`Runtime::set_app_menu_title`](crate::Runtime::set_app_menu_title).
    ///
    /// Defaults to `None` (preserving standard non-macOS menu bar ordering with
    /// [`MenuLocation::App`](crate::MenuLocation::App) omitted). Forwarded automatically by
    /// `rune_kit::native_menu_bar` so in-window fallback bars match native Windows and Linux menu
    /// bars. Views and `memo` closures rebuild automatically when this changes.
    #[inline(always)]
    pub fn app_menu_title(&self) -> Option<&str> { self.core.app_menu_title() }
    /// Whether this window currently requests keeping the display awake
    /// ([`App::keep_awake`](crate::App::keep_awake),
    /// [`Tx::set_keep_awake`](crate::Tx::set_keep_awake),
    /// [`WindowHandle::set_keep_awake`](crate::WindowHandle::set_keep_awake)).
    #[inline(always)]
    pub fn keep_awake(&self) -> bool { self.core.keep_awake() }
    /// Active per-screen mobile system chrome preferences
    /// ([`App::system_chrome`](crate::App::system_chrome),
    /// [`Tx::set_system_chrome`](crate::Tx::set_system_chrome),
    /// [`WindowHandle::set_system_chrome`](crate::WindowHandle::set_system_chrome)).
    ///
    /// Views and `memo` / `memo::region` scopes that read this rebuild automatically when
    /// preferences change; unrelated memos stay cached.
    #[inline(always)]
    pub fn system_chrome(&self) -> crate::SystemChrome { self.core.system_chrome() }
    /// The whole-window system backdrop material currently active behind this window or overlay,
    /// as confirmed by the operating system.
    ///
    /// On Windows 11, this reports that `DWMWA_SYSTEMBACKDROP_TYPE` was accepted by DWM, not that
    /// the dynamic material is visibly rendered in the current frame: for regular windows, Windows
    /// draws Mica, Mica Alt, and Desktop Acrylic only while the window is the foreground window
    /// and shows its own solid neutral fallback when unfocused (and for any window or overlay
    /// under system policies such as Battery Saver, High Contrast, or disabled Transparency
    /// Effects). For overlays, Rune keeps the non-client frame marked active (`WS_ACTIVECAPTION`)
    /// while a backdrop is active so non-activating overlays (`KeyPolicy::None`) render live
    /// material without stealing focus. Pair with [`App::on_focus`](crate::App::on_focus),
    /// [`OverlaySpec::on_focus`](crate::OverlaySpec::on_focus), or
    /// [`El::on_window_focus`](crate::El::on_window_focus) on a regular window if the view needs
    /// to tell "active and focused" from "active". On Linux Wayland, [`WindowBackdrop::Blur`](crate::WindowBackdrop::Blur)
    /// reports that a blur region is attached to the surface (`ext_background_effect_v1` with
    /// `Capability::Blur` or `org_kde_kwin_blur_manager`); neither Wayland protocol ties blur to
    /// focus, though visual appearance remains subject to compositor policy.
    ///
    /// Returns [`WindowBackdrop::None`](crate::WindowBackdrop::None) whenever no backdrop was
    /// requested or the platform cannot activate one (Windows builds before 22621, opaque
    /// windows, plain HWND swap chains, the CPU painter, software/WARP adapters, DWM error,
    /// X11/XWayland, unsupported Wayland compositors, macOS, web, staged playground subviews, and
    /// headless runs unless set via [`Runtime::set_window_backdrop`]). The view and any `memo`
    /// closures rebuild automatically when this changes.
    ///
    /// ```
    /// # use rune::{Color, Cx, El, WindowBackdrop, el};
    /// struct State { focused: bool }
    /// fn root(s: &State, cx: &mut Cx<State>) -> El {
    ///     let base = rune::tok::theme(cx.system_dark()).bg;
    ///     let bg = match cx.window_backdrop() {
    ///         WindowBackdrop::Blur => base.alpha(0.75),
    ///         b if b.is_active() && s.focused => Color::TRANSPARENT,
    ///         _ => base,
    ///     };
    ///     el().w_full().h_full().fill(bg)
    /// }
    /// ```
    #[inline(always)]
    pub fn window_backdrop(&self) -> crate::WindowBackdrop { self.core.window_backdrop() }
    /// Whether a fallback pop-up menu handed to
    /// [`App::on_popup_menu`](crate::App::on_popup_menu) is currently open and still waiting for
    /// [`Tx::resolve_popup_menu`](crate::Tx::resolve_popup_menu).
    ///
    /// Returns `false` before any menu is delivered, once answered via
    /// [`Tx::resolve_popup_menu`](crate::Tx::resolve_popup_menu) (including immediately while a
    /// closing modal waits for commit before executing a pick), or once Rune dismisses it (on
    /// window blur, anchor element removal, a superseding menu request, or window cancellation).
    /// For per-request liveness across superseding menus, see
    /// [`PopupMenuRequest::is_open`](crate::PopupMenuRequest::is_open).
    ///
    /// Views and `memo` / `memo::region` scopes that read this rebuild automatically when the
    /// open state changes; unrelated memos stay cached.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().key(if cx.popup_menu_fallback_open() { "open" } else { "closed" }).w(100.0).h(20.0)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.find("closed").is_some());
    /// ```
    #[inline]
    pub fn popup_menu_fallback_open(&self) -> bool { self.core.popup_menu_fallback_open() }
    /// Whether the active surface and OS/compositor can currently activate `backdrop`, even while
    /// [`WindowBackdrop::None`](crate::WindowBackdrop::None) is selected.
    ///
    /// [`WindowBackdrop::None`](crate::WindowBackdrop::None) always returns `true`. On Linux
    /// Wayland, [`WindowBackdrop::Blur`](crate::WindowBackdrop::Blur) returns `true` when the
    /// surface is transparent on a GPU swap chain and the compositor advertises
    /// `ext_background_effect_v1` with `Capability::Blur` or `org_kde_kwin_blur_manager`; on
    /// Windows 11 Build 22621+, `Mica`, `MicaAlt`, and `Acrylic` return `true` on eligible
    /// transparent DirectComposition hardware-GPU surfaces. Memo-tracked: views and `memo`
    /// closures rebuild automatically when compositor capabilities change at runtime.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, WindowBackdrop, el, text};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let label = if cx.window_backdrop_supported(WindowBackdrop::Blur) {
    ///         "Blur available"
    ///     } else {
    ///         "Blur unavailable"
    ///     };
    ///     el().child(text(label))
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 80.0), Env::default());
    /// rt.set_window_backdrop_supported(WindowBackdrop::Blur, true);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn window_backdrop_supported(&self, backdrop: crate::WindowBackdrop) -> bool {
        self.core.window_backdrop_supported(backdrop)
    }
    /// Which rendering backend is actively presenting this window or overlay
    /// ([`RendererKind::Gpu`](crate::RendererKind::Gpu) or
    /// [`RendererKind::Cpu`](crate::RendererKind::Cpu)).
    ///
    /// Reports [`RendererKind::Cpu`](crate::RendererKind::Cpu) for a Windows overlay running on
    /// the opt-in CPU layered path
    /// ([`OverlaySpec::renderer`](crate::OverlaySpec::renderer)) and for ordinary
    /// desktop windows while drawing on the CPU during [`CpuFirst`](crate::CpuFirst) startup.
    /// Defaults to [`RendererKind::Gpu`](crate::RendererKind::Gpu) elsewhere and in headless runs
    /// unless set via [`Runtime::set_renderer_kind`](crate::Runtime::set_renderer_kind). Changes
    /// invalidate the view and any `memo` scope that reads it.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, RendererKind, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     if cx.renderer_kind().is_cpu() { el() } else { el().blur(8.0) }
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_renderer_kind(RendererKind::Cpu);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn renderer_kind(&self) -> crate::RendererKind { self.core.renderer_kind() }
    /// Window-scoped settled rendering tier backing this window, or `None` while probing or
    /// awaiting CPU-first handover (and in unclassified headless/web runtimes until set via
    /// [`Runtime::set_render_tier`](crate::Runtime::set_render_tier)).
    ///
    /// Reports [`Some(RenderTier::HardwareGpu)`](crate::RenderTier::HardwareGpu) once a hardware
    /// GPU surface attaches, [`Some(RenderTier::SoftwareGpu)`](crate::RenderTier::SoftwareGpu)
    /// once a software GPU adapter (such as DX12 WARP or Vulkan `lavapipe`) attaches, and
    /// [`Some(RenderTier::SoftwareCpu)`](crate::RenderTier::SoftwareCpu) once the window settles
    /// on Rune's CPU painter (`CpuFirst::Only`, `SoftwareDeferred`, permanent handover failure,
    /// or macOS without Metal). Changes invalidate the view and memoized scopes once per real
    /// transition.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, RenderTier, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     if cx.render_tier().is_some_and(RenderTier::is_software) { el() } else { el().blur(8.0) }
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// assert_eq!(rt.render_tier(), None);
    /// rt.set_render_tier(Some(RenderTier::SoftwareCpu));
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn render_tier(&self) -> Option<crate::RenderTier> { self.core.render_tier() }
    /// Identity of the live GPU adapter backing this window or overlay, or `None` when drawing on
    /// `CpuPainter`, in headless runs, before a GPU attaches, or while the GPU is released.
    ///
    /// Changes invalidate the view and any `memo` scope that reads it.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     assert!(cx.gpu_adapter_info().is_none());
    ///     el()
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn gpu_adapter_info(&self) -> Option<&rune_core::AdapterInfo> { self.core.gpu_adapter_info() }
    /// Whether multi-pass blur effects (`El::blur`, `El::live_blur`, `El::backdrop_blur`,
    /// `Transition::blur`, `Transition::blur_replace`, and `ScrollFade::blur`) are currently
    /// allowed for this window under its configured [`BlurPolicy`](crate::BlurPolicy).
    ///
    /// Defaults to `true` (matching [`BlurPolicy::Always`](crate::BlurPolicy::Always)). Configure
    /// per app via [`App::blur_policy`](crate::App::blur_policy), override per window via
    /// [`WindowOptions::blur_policy`](crate::WindowOptions::blur_policy), or change in headless
    /// tests via [`Runtime::set_blur_policy`](crate::Runtime::set_blur_policy). When `false`,
    /// views can raise solid fallback fill opacity on translucent surfaces without sniffing
    /// backends.
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when the resolved value flips (for example on a policy change, CPU/GPU handover,
    /// render-tier change, adapter change, or Reduce Transparency toggle under
    /// [`BlurPolicy::Auto`](crate::BlurPolicy::Auto)), while unrelated memos and views that never
    /// call this stay cached.
    ///
    /// ```
    /// # use rune::{BlurPolicy, Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     if cx.blur_allowed() { el().blur(8.0) } else { el() }
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// assert!(rt.blur_allowed());
    /// rt.set_blur_policy(BlurPolicy::Disabled);
    /// assert!(!rt.blur_allowed());
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn blur_allowed(&self) -> bool { self.core.blur_allowed() }
    /// The colour of the own-frame caption buttons' symbols (Electron's `titleBarOverlay`
    /// `symbolColor`), for a titlebar whose colours differ from the window's resolved
    /// [`ColorScheme`](crate::ColorScheme): by default black in light mode, white in dark
    /// (falling back to `env.system_dark` under `ColorScheme::System`). Their hover and press
    /// washes derive from this colour; Windows close turns red either way.
    #[inline(always)]
    pub fn caption_color(&mut self, color: Color) { self.core.caption_color(color); }
    /// The height of the titlebar the app draws (`App::titlebar`), in window points, in place of
    /// `Titlebar::new`'s while the view keeps setting it: a band that scales with the app's UI
    /// zoom, as Electron's `setTitleBarOverlay({ height })` does. The Windows caption buttons
    /// take it (their width stays), macOS centres the traffic lights in it unless
    /// `Titlebar::traffic_lights` or `Chrome::traffic_lights` places them, and
    /// [`Self::chrome_insets`] reports it from the next frame on, so the buttons line up with
    /// the app's row at every zoom: for a 44 point row, `cx.titlebar_height(44.0 * zoom.max(1.0))`
    /// keeps the row 44 points tall zoomed out, as Electron apps size their `titleBarOverlay`.
    /// The height is in window points; [`Self::chrome_insets`] reports it in the view's, over
    /// [`Self::zoom`]. Over [`Self::set_titlebar`], it sets that titlebar's height.
    #[inline(always)]
    pub fn titlebar_height(&mut self, points: f32) { self.core.titlebar_height(points); }
    /// The titlebar the app draws (`App::titlebar`), in place of the app's while the view keeps
    /// setting it: its height, caption controls visibility (`Titlebar::controls`), and, on macOS,
    /// where the traffic lights sit (`Titlebar::traffic_lights`), for a switch between layouts
    /// whose titlebars differ. The window moves the traffic lights and resizes the caption buttons
    /// to it, and [`Self::chrome_insets`] and [`Self::titlebar_inset`] report the new controls
    /// from the next frame on. A window without `App::titlebar` keeps its native frame. On Linux,
    /// decorations are chosen when the window is created, so `set_titlebar` does not move an open
    /// window between native and Rune-drawn frames (`Titlebar::own_frame` is ignored here).
    #[inline(always)]
    pub fn set_titlebar(&mut self, titlebar: crate::Titlebar) { self.core.set_titlebar(titlebar); }
    /// The user's accent colour for this window's appearance: System Settings › Appearance on
    /// macOS, Settings › Personalization › Colors on Windows (`AccentDark1` light, `AccentLight2`
    /// dark via WinRT `UISettings::GetColorValue`), XDG Settings portal `accent-color` on Linux,
    /// `android.R.attr.colorAccent` on Android, UIKit `tintColor` on iOS, and
    /// [`SystemAccent::DEFAULT`](crate::SystemAccent::DEFAULT)'s blue elsewhere and headless. The
    /// view re-runs, memos included, when the user picks another accent.
    #[inline(always)]
    pub fn accent(&self) -> Color { self.core.accent() }
    /// The keyboard focus ring colour for this window's appearance: AppKit's
    /// `keyboardFocusIndicatorColor` on macOS, and the accent at 50% alpha elsewhere (including
    /// Windows, Linux, Android, iOS and headless runs). Elements with no ring of their own draw
    /// their default focus ring in it.
    #[inline(always)]
    pub fn focus_color(&self) -> Color { self.core.focus_color() }
    /// The standard (non-high-contrast) OS text selection highlight colour for this window's
    /// appearance: AppKit's `NSColor.selectedTextBackgroundColor` on macOS,
    /// `GetSysColor(COLOR_HIGHLIGHT)` on Windows, `android.R.attr.textColorHighlight` on Android
    /// when defined by the theme, and the accent at 30% alpha elsewhere (including Linux, iOS, web,
    /// and headless runs). The view re-runs, memos included, when it changes.
    #[inline(always)]
    pub fn selection_color(&self) -> Color { self.core.selection_color() }
}
